use std::fmt;
use std::rc::Rc;

use super::*;

const SECOND: i128 = 1_000_000_000;
const ID_LIMIT: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimeZoneError {
    InvalidIdentifier,
    Unavailable,
    HeapLimit,
    #[doc(hidden)]
    Interrupted,
}

impl fmt::Display for TimeZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidIdentifier => "Invalid time zone identifier",
            Self::Unavailable => "Time zone data is unavailable",
            Self::HeapLimit => "Can't allocate time zone data",
            Self::Interrupted => "Time zone lookup was interrupted",
        })
    }
}

impl std::error::Error for TimeZoneError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ZoneId {
    bytes: [u8; ID_LIMIT],
    len: u8,
}

impl ZoneId {
    pub(crate) const LIMIT: usize = ID_LIMIT;

    pub(crate) fn from_text(name: &str) -> Option<Self> {
        let mut bytes = [0; ID_LIMIT];
        bytes
            .get_mut(..name.len())?
            .copy_from_slice(name.as_bytes());
        Some(Self {
            bytes,
            len: name.len() as u8,
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap()
    }

    fn offset(seconds: i32) -> Self {
        let mut id = Self::from_text("+00:00").unwrap();
        let minutes = seconds.unsigned_abs() / 60;
        if seconds < 0 {
            id.bytes[0] = b'-';
        }
        for (i, n) in [
            (1, minutes / 600),
            (2, minutes / 60 % 10),
            (4, minutes / 10 % 6),
            (5, minutes % 10),
        ] {
            id.bytes[i] += n as u8;
        }
        id
    }
}

pub(crate) fn write_offset(f: &mut impl fmt::Write, ns: i128) -> fmt::Result {
    let sign = if ns < 0 { '-' } else { '+' };
    let ns = ns.abs();
    let seconds = ns / SECOND;
    write!(f, "{sign}{:02}:{:02}", seconds / 3600, seconds / 60 % 60)?;
    if ns % (60 * SECOND) != 0 {
        write!(f, ":{:02}", seconds % 60)?;
        let mut fraction = ns % SECOND;
        if fraction != 0 {
            let mut width = 9;
            while fraction % 10 == 0 {
                width -= 1;
                fraction /= 10;
            }
            write!(f, ".{fraction:0width$}")?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Disambiguation {
    Compatible,
    Earlier,
    Later,
    Reject,
}

#[derive(Clone)]
pub(crate) enum TimeZone {
    Utc,
    Fixed(i32),
    Named(Rc<Named>),
}

impl fmt::Debug for TimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.id().as_str().fmt(f)
    }
}

pub(crate) struct Named {
    rules: Zone,
    id: ZoneId,
    primary: ZoneId,
    ledger: HeapLedger,
}

impl Drop for Named {
    fn drop(&mut self) {
        self.ledger.release_bytes(Self::SIZE);
    }
}

impl Named {
    const SIZE: usize = size_of::<Self>() + 2 * size_of::<usize>();

    pub(super) fn shared(
        rules: Zone,
        id: ZoneId,
        primary: ZoneId,
        ledger: &HeapLedger,
    ) -> Result<TimeZone, TimeZoneError> {
        ledger
            .charge_bytes(Self::SIZE)
            .map_err(|_| TimeZoneError::HeapLimit)?;
        Ok(TimeZone::Named(Rc::new(Self {
            rules,
            id,
            primary,
            ledger: ledger.clone(),
        })))
    }
}

impl TimeZone {
    pub(crate) fn id(&self) -> ZoneId {
        match self {
            Self::Utc => ZoneId::from_text("UTC").unwrap(),
            Self::Fixed(seconds) => ZoneId::offset(*seconds),
            Self::Named(zone) => zone.id,
        }
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Fixed(a), Self::Fixed(b)) => a == b,
            (Self::Fixed(_), _) | (_, Self::Fixed(_)) => false,
            _ => {
                let primary = |zone: &Self| match zone {
                    Self::Named(zone) => zone.primary,
                    _ => zone.id(),
                };
                primary(self) == primary(other)
            }
        }
    }

    pub(crate) fn get(
        name: &str,
        ledger: &HeapLedger,
        mut poll: impl FnMut() -> Result<(), TimeZoneError>,
    ) -> Result<Self, TimeZoneError> {
        if let Some(minutes) = offset_minutes(name) {
            return Ok(Self::Fixed(minutes * 60));
        }
        if !valid_name(name) {
            return Err(TimeZoneError::InvalidIdentifier);
        }
        if [
            "UTC",
            "Etc/UTC",
            "Etc/GMT",
            "GMT",
            "Etc/GMT+0",
            "Etc/GMT-0",
            "Etc/GMT0",
            "GMT+0",
            "GMT-0",
            "GMT0",
            "Greenwich",
            "Etc/Greenwich",
            "UCT",
            "Etc/UCT",
            "Universal",
            "Etc/Universal",
            "Zulu",
            "Etc/Zulu",
        ]
        .iter()
        .any(|x| x.eq_ignore_ascii_case(name))
        {
            return Ok(Self::Utc);
        }
        lookup(name, ledger, &mut poll)
    }

    pub(crate) fn offset_seconds(&self, utc: i64) -> i32 {
        match self {
            Self::Utc => 0,
            Self::Fixed(seconds) => *seconds,
            Self::Named(zone) => zone.rules.offset(utc),
        }
    }

    pub(crate) fn offset(&self, ns: i128) -> i128 {
        i128::from(self.offset_seconds(ns.div_euclid(SECOND) as i64)) * SECOND
    }

    pub(crate) fn transition(
        &self,
        ns: i128,
        next: bool,
        poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
    ) -> Result<Option<i128>, TimeZoneError> {
        let Self::Named(zone) = self else {
            return Ok(None);
        };
        let sec = ns.div_euclid(SECOND) as i64;
        let bound = if !next && ns.rem_euclid(SECOND) == 0 {
            sec - 1
        } else {
            sec
        };
        let bound = if next { sec + 1 } else { bound };
        let explicit = &zone.rules.transitions;
        let mut i = explicit.partition_point(|&(t, _)| if next { t < bound } else { t <= bound });
        let mut best = loop {
            let index = if next {
                let index = i;
                i += 1;
                index
            } else {
                if i == 0 {
                    break None;
                }
                i -= 1;
                i
            };
            let Some(&(at, offset)) = explicit.get(index) else {
                break None;
            };
            poll()?;
            let previous = index
                .checked_sub(1)
                .map_or(zone.rules.initial, |i| explicit[i].1);
            if offset != previous {
                break Some(at);
            }
        };
        if let Some(rule) = &zone.rules.future {
            let tail = explicit.last().map_or(i64::MIN, |&(at, _)| at);
            let year = year_from_days(sec.max(tail).div_euclid(DAY));
            for y in year - 1..=year + 1 {
                for at in rule.transitions(y).into_iter().flatten() {
                    if at > tail
                        && (if next { at >= bound } else { at <= bound })
                        && best.is_none_or(|b| if next { at < b } else { at > b })
                    {
                        best = Some(at);
                    }
                }
            }
        }
        Ok(best.map(|n| i128::from(n) * SECOND))
    }

    /// Visit candidate instants for a wall time, and return the transition
    /// and offsets on each side of a gap, if any.
    fn candidates(
        &self,
        wall: i128,
        mut candidate: impl FnMut(i128, i128),
        poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
    ) -> Result<Option<(i128, i128, i128)>, TimeZoneError> {
        let margin = 2 * i128::from(DAY) * SECOND;
        let mut start = wall - margin;
        let end = wall + margin;
        let mut offset = self.offset(start);
        let mut gap = None;
        loop {
            let next = self.transition(start, true, poll)?.filter(|&at| at <= end);
            let instant = wall - offset;
            if instant >= start && next.is_none_or(|at| instant < at) {
                candidate(instant, offset);
            }
            let Some(at) = next else { return Ok(gap) };
            let new = self.offset(at);
            if at + offset <= wall && wall < at + new {
                gap = Some((at, offset, new));
            }
            start = at;
            offset = new;
        }
    }

    pub(crate) fn match_offset(
        &self,
        wall: i128,
        mut matches: impl FnMut(i128) -> bool,
        poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
    ) -> Result<Option<i128>, TimeZoneError> {
        let mut result = None;
        self.candidates(
            wall,
            |at, offset| {
                if result.is_none() && matches(offset) {
                    result = Some(at);
                }
            },
            poll,
        )?;
        Ok(result)
    }

    pub(crate) fn resolve(
        &self,
        wall: i128,
        how: Disambiguation,
        start_of_day: bool,
        poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
    ) -> Result<Option<i128>, TimeZoneError> {
        let mut first = None;
        let mut last = None;
        let gap = self.candidates(
            wall,
            |at, _| {
                first.get_or_insert(at);
                last = Some(at);
            },
            poll,
        )?;
        Ok(match (first, last, gap) {
            (Some(a), Some(b), _) if a == b => Some(a),
            (Some(a), Some(b), _) => match how {
                Disambiguation::Compatible | Disambiguation::Earlier => Some(a),
                Disambiguation::Later => Some(b),
                Disambiguation::Reject => None,
            },
            (_, _, Some((at, _, _))) if start_of_day => Some(at),
            (_, _, Some((_, before, after))) => match how {
                Disambiguation::Compatible | Disambiguation::Later => Some(wall - before),
                Disambiguation::Earlier => Some(wall - after),
                Disambiguation::Reject => None,
            },
            _ => None,
        })
    }
}

fn offset_minutes(name: &str) -> Option<i32> {
    fn pair(a: u8, b: u8) -> Option<i32> {
        Some(i32::try_from(char::from(a).to_digit(10)? * 10 + char::from(b).to_digit(10)?).unwrap())
    }
    let bytes = name.as_bytes();
    let (&sign, digits) = bytes.split_first()?;
    let sign = match sign {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (hours, minutes) = match *digits {
        [a, b] => (pair(a, b)?, 0),
        [a, b, c, d] | [a, b, b':', c, d] => (pair(a, b)?, pair(c, d)?),
        _ => return None,
    };
    (hours < 24 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= ID_LIMIT
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.contains("..")
                && part != "."
                && part
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        })
        && !["posix", "right", "localtime", "posixrules"]
            .iter()
            .any(|x| name.split('/').next().unwrap().eq_ignore_ascii_case(x))
}

#[cfg(unix)]
fn zoneinfo() -> PathBuf {
    std::env::var_os("TZDIR").map_or_else(|| PathBuf::from("/usr/share/zoneinfo"), PathBuf::from)
}

#[cfg(unix)]
fn lookup(
    name: &str,
    ledger: &HeapLedger,
    poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    use TimeZoneError::Unavailable;
    let root = zoneinfo().canonicalize().map_err(|_| Unavailable)?;
    let mut path = root.clone();
    for part in name.split('/') {
        let next = path.join(part);
        if next.exists() {
            path = next;
            continue;
        }
        let mut found = None;
        for entry in path.read_dir().map_err(|_| Unavailable)? {
            poll()?;
            let entry = entry.map_err(|_| Unavailable)?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|actual| part.eq_ignore_ascii_case(actual))
            {
                found = Some(entry.path());
                break;
            }
        }
        path = found.ok_or(Unavailable)?;
    }
    let absolute = path.canonicalize().map_err(|_| Unavailable)?;
    let id = path
        .strip_prefix(&root)
        .ok()
        .and_then(Path::to_str)
        .and_then(ZoneId::from_text)
        .ok_or(Unavailable)?;
    let primary = absolute
        .strip_prefix(&root)
        .ok()
        .and_then(Path::to_str)
        .and_then(ZoneId::from_text)
        .ok_or(Unavailable)?;
    let primary = if primary.as_str() == "Etc/UTC" || primary.as_str() == "Etc/GMT" {
        ZoneId::from_text("UTC").unwrap()
    } else {
        primary
    };
    Named::shared(Zone::read(&absolute, ledger, poll)?, id, primary, ledger)
}

#[cfg(any(not(unix), test))]
#[path = "tzdb/index.rs"]
mod tzdb;

#[cfg(not(unix))]
use embedded as lookup;

#[cfg(any(not(unix), test))]
fn embedded(
    name: &str,
    ledger: &HeapLedger,
    poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    static DATA: &[u8] = include_bytes!("tzdb/zones.bin");
    fn lower(s: &str) -> impl Iterator<Item = u8> + '_ {
        s.bytes().map(|b| b.to_ascii_lowercase())
    }
    let i = tzdb::INDEX
        .binary_search_by(|&(id, _, _, _)| lower(id).cmp(lower(name)))
        .map_err(|_| TimeZoneError::Unavailable)?;
    let (id, primary, start, len) = tzdb::INDEX[i];
    Named::shared(
        Zone::tzif(&DATA[start..start + len], ledger, poll)?,
        ZoneId::from_text(id).unwrap(),
        ZoneId::from_text(primary).unwrap(),
        ledger,
    )
}

thread_local! {
    static LOCAL: TimeZone = load_platform();
}

pub(crate) fn platform() -> TimeZone {
    LOCAL.with(Clone::clone)
}

pub(crate) fn with_default<T>(
    overridden: Option<&TimeZone>,
    use_zone: impl FnOnce(&TimeZone) -> T,
) -> T {
    if let Some(zone) = overridden {
        use_zone(zone)
    } else {
        LOCAL.with(use_zone)
    }
}

#[cfg(unix)]
fn load_platform() -> TimeZone {
    let ledger = HeapLedger::new(4 * MAX_FILE, 0).unwrap();
    let mut poll = || Ok(());
    let tz = std::env::var_os("TZ");
    let mut path = PathBuf::from("/etc/localtime");
    if let Some(tz) = &tz {
        if let Some(text) = tz.to_str() {
            let text = text.strip_prefix(':').unwrap_or(text);
            if text.is_empty() {
                return TimeZone::Utc;
            }
            if let Ok(zone) = TimeZone::get(text, &ledger, &mut poll) {
                return zone;
            }
            if let Some(rule) = Rule::parse(text) {
                let id = ZoneId::from_text("UTC").unwrap();
                let zone = Zone {
                    future: Some(rule),
                    ..Zone::default()
                };
                return Named::shared(zone, id, id, &ledger).unwrap_or(TimeZone::Utc);
            }
            path = zoneinfo().join(text);
        } else {
            path = zoneinfo().join(tz);
        }
    }
    if let Ok(id) = path.canonicalize()
        && let Ok(root) = zoneinfo().canonicalize()
        && let Ok(name) = id.strip_prefix(root)
        && let Some(name) = name.to_str()
        && let Ok(zone) = TimeZone::get(name, &ledger, &mut poll)
    {
        return zone;
    }
    // A copied localtime file and a POSIX rule have no IANA name.
    let id = ZoneId::from_text("UTC").unwrap();
    Zone::read(&path, &ledger, &mut poll)
        .and_then(|rules| Named::shared(rules, id, id, &ledger))
        .unwrap_or(TimeZone::Utc)
}

#[cfg(not(unix))]
fn load_platform() -> TimeZone {
    TimeZone::Utc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_tzif_covers_links_and_named_zones() {
        let ledger = HeapLedger::new(65_536, 0).unwrap();
        let mut poll = || Ok(());
        let left = embedded("us/Eastern", &ledger, &mut poll).unwrap();
        let right = embedded("AMERICA/NEW_YORK", &ledger, &mut poll).unwrap();
        assert!(left.same(&right));
        assert_eq!(left.id().as_str(), "US/Eastern");
        assert_eq!(right.offset_seconds(0), -18_000);
        assert_eq!(right.offset_seconds(2_540_246_400), -14_400);
        for &(name, _, _, _) in tzdb::INDEX {
            assert!(embedded(name, &ledger, &mut poll).is_ok(), "{name}");
        }
    }
}
