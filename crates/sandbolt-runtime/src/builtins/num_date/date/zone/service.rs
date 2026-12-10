use std::fmt;
use std::sync::Arc;

use crate::root::ExecCtx;
use crate::value::{Abrupt, JsResult};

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
    /// The engine panicked, which is a bug in Sandbolt. Every later call
    /// returns [`EngineError::Internal`](crate::EngineError::Internal) with
    /// the panic's message.
    Internal,
}

impl fmt::Display for TimeZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidIdentifier => "Invalid time zone identifier",
            Self::Unavailable => "Time zone data is unavailable",
            Self::HeapLimit => "Can't allocate time zone data",
            Self::Interrupted => "Time zone lookup was interrupted",
            Self::Internal => "Internal error in Sandbolt",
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
    Utc(&'static str),
    Fixed(i32),
    Named(Arc<Named>),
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
        Ok(TimeZone::Named(Arc::new(Self {
            rules,
            id,
            primary,
            ledger: ledger.clone(),
        })))
    }
}

impl TimeZone {
    pub(crate) const UTC: Self = Self::Utc("UTC");

    pub(crate) fn id(&self) -> ZoneId {
        match self {
            Self::Utc(name) => ZoneId::from_text(name).unwrap(),
            Self::Fixed(seconds) => ZoneId::offset(*seconds),
            Self::Named(zone) => zone.id,
        }
    }

    #[cfg(feature = "intl-datetime")]
    pub(crate) fn primary_id(&self) -> ZoneId {
        match self {
            Self::Utc(_) => Self::UTC.id(),
            Self::Fixed(_) => self.id(),
            Self::Named(zone) => zone.primary,
        }
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Fixed(a), Self::Fixed(b)) => a == b,
            (Self::Fixed(_), _) | (_, Self::Fixed(_)) => false,
            _ => {
                let primary = |zone: &Self| match zone {
                    Self::Named(zone) => zone.primary,
                    _ => Self::UTC.id(),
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
        if let Some(&utc) = [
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
        .find(|x| x.eq_ignore_ascii_case(name))
        {
            return Ok(Self::Utc(utc));
        }
        let zone = lookup(name, ledger, &mut poll);
        #[cfg(all(unix, feature = "_intl"))]
        if matches!(zone, Err(TimeZoneError::Unavailable)) {
            return embedded(name, ledger, &mut poll);
        }
        zone
    }

    pub(crate) fn offset_seconds(&self, utc: i64) -> i32 {
        match self {
            Self::Utc(_) => 0,
            Self::Fixed(seconds) => *seconds,
            Self::Named(zone) => zone.rules.offset(utc),
        }
    }

    #[cfg(feature = "intl-datetime")]
    pub(crate) fn offset_and_daylight(&self, utc: i64) -> (i32, bool) {
        match self {
            Self::Utc(_) => (0, false),
            Self::Fixed(seconds) => (*seconds, false),
            Self::Named(zone) => zone.rules.offset_and_daylight(utc),
        }
    }

    #[cfg(feature = "intl-datetime")]
    pub(crate) fn has_stable_standard_time(&self, utc: i64) -> bool {
        matches!(self, Self::Named(zone) if !zone.rules.has_nearby_daylight(utc))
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
    let entry = tzdb_entry(name);
    let (path, id) = if let Some((id, _, target, ..)) = entry {
        let path = path_in(&root, id)
            .or_else(|| (target != id).then(|| path_in(&root, target)).flatten())
            .ok_or(Unavailable)?;
        (path, ZoneId::from_text(id).unwrap())
    } else {
        find_system_name(&root, name, poll)?
    };
    let primary = if let Some((_, primary, ..)) = entry {
        primary
    } else {
        path.strip_prefix(&root)
            .ok()
            .and_then(Path::to_str)
            .ok_or(Unavailable)?
    };
    Named::shared(
        Zone::read(&path, ledger, poll)?,
        id,
        primary_zone(primary).ok_or(Unavailable)?,
        ledger,
    )
}

#[cfg(unix)]
fn path_in(root: &Path, name: &str) -> Option<PathBuf> {
    let path = root.join(name).canonicalize().ok()?;
    path.starts_with(root).then_some(path)
}

#[cfg(unix)]
fn find_system_name(
    root: &Path,
    name: &str,
    poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<(PathBuf, ZoneId), TimeZoneError> {
    use TimeZoneError::Unavailable;
    let mut path = root.to_owned();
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
    if !absolute.starts_with(root) {
        return Err(Unavailable);
    }
    let id = path
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .and_then(ZoneId::from_text)
        .ok_or(Unavailable)?;
    Ok((absolute, id))
}

#[path = "tzdb/index.rs"]
mod tzdb;

fn primary_zone(name: &str) -> Option<ZoneId> {
    ZoneId::from_text(match name {
        "Etc/UTC" | "Etc/GMT" => "UTC",
        _ => name,
    })
}

fn tzdb_entry(name: &str) -> Option<tzdb::Entry> {
    fn lower(s: &str) -> impl Iterator<Item = u8> + '_ {
        s.bytes().map(|b| b.to_ascii_lowercase())
    }
    let i = tzdb::INDEX
        .binary_search_by(|&(id, ..)| lower(id).cmp(lower(name)))
        .ok()?;
    Some(tzdb::INDEX[i])
}

#[cfg(any(test, feature = "_intl"))]
pub(crate) fn primary_identifiers() -> impl Iterator<Item = &'static str> {
    tzdb::INDEX.iter().filter_map(|&(id, primary, ..)| {
        (id == "UTC" || id == primary && !matches!(id, "Etc/UTC" | "Etc/GMT")).then_some(id)
    })
}

#[cfg(not(unix))]
use embedded as lookup;

#[cfg(any(not(unix), test, feature = "_intl"))]
fn embedded(
    name: &str,
    ledger: &HeapLedger,
    poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    static DATA: &[u8] = include_bytes!("tzdb/zones.bin");
    let (id, primary, _, start, len) = tzdb_entry(name).ok_or(TimeZoneError::Unavailable)?;
    Named::shared(
        Zone::tzif(&DATA[start..start + len], ledger, poll)?,
        ZoneId::from_text(id).unwrap(),
        primary_zone(primary).unwrap(),
        ledger,
    )
}

pub(crate) fn poll(ctx: &mut ExecCtx<'_, '_>) -> Result<(), TimeZoneError> {
    ctx.check_interrupt()
        .map_err(|_| TimeZoneError::Interrupted)
}

pub(crate) fn zone_error(ctx: &mut ExecCtx<'_, '_>, error: TimeZoneError) -> Abrupt {
    match error {
        TimeZoneError::InvalidIdentifier | TimeZoneError::Unavailable => {
            ctx.throw_range_error("Unknown or invalid time zone")
        }
        TimeZoneError::HeapLimit => ctx.throw_oom(),
        // Only the host's setter reports Internal, and a lookup never does.
        TimeZoneError::Interrupted | TimeZoneError::Internal => Abrupt::Interrupted,
    }
}

fn load_in_context(
    ctx: &mut ExecCtx<'_, '_>,
    mut load: impl FnMut(&mut ExecCtx<'_, '_>, &HeapLedger) -> Result<TimeZone, TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    let ledger = ctx.heap().ledger.clone();
    let failpoint = ledger.failpoint_armed();
    let result = load(ctx, &ledger);
    if matches!(result, Err(TimeZoneError::HeapLimit)) && !failpoint {
        if ctx.collect_or_stop().is_err() {
            return Err(TimeZoneError::Interrupted);
        }
        load(ctx, &ledger)
    } else {
        result
    }
}

pub(crate) fn load_name(ctx: &mut ExecCtx<'_, '_>, name: &str) -> Result<TimeZone, TimeZoneError> {
    load_in_context(ctx, |ctx, ledger| TimeZone::get(name, ledger, || poll(ctx)))
}

#[cfg(feature = "intl-datetime")]
pub(crate) fn reference_offset(
    ctx: &mut ExecCtx<'_, '_>,
    name: &str,
    wall: i128,
) -> JsResult<(i64, i32, bool)> {
    // CLDR reference zones use the bundled rules and require no file access.
    let reference = load_in_context(ctx, |ctx, ledger| embedded(name, ledger, &mut || poll(ctx)))
        .map_err(|error| zone_error(ctx, error))?;
    let mut instant = None;
    let gap = reference
        .candidates(wall, |at, _| instant = Some(at), &mut || poll(ctx))
        .map_err(|error| zone_error(ctx, error))?;
    // Use the later offset in an overlap and the offset before a gap.
    let instant = instant
        .or_else(|| gap.map(|(at, _, _)| at - 1))
        .expect("reference zone wall time");
    let seconds = instant.div_euclid(SECOND) as i64;
    let (offset, daylight) = reference.offset_and_daylight(seconds);
    Ok((seconds, offset, daylight))
}

pub(crate) fn default_zone(ctx: &mut ExecCtx<'_, '_>) -> JsResult<TimeZone> {
    if let Some(zone) = ctx
        .runtime
        .time_zone
        .as_ref()
        .or(ctx.runtime.platform_time_zone.as_ref())
    {
        return Ok(zone.clone());
    }
    let zone = load_in_context(ctx, |ctx, ledger| load_platform(ledger, &mut || poll(ctx)))
        .map_err(|error| zone_error(ctx, error))?;
    ctx.runtime.platform_time_zone = Some(zone.clone());
    Ok(zone)
}

#[cfg(unix)]
fn load_platform(
    ledger: &HeapLedger,
    poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    load_selected(std::env::var_os("TZ").as_deref(), ledger, poll)
}

#[cfg(unix)]
fn load_selected(
    tz: Option<&std::ffi::OsStr>,
    ledger: &HeapLedger,
    poll: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    fn available<T>(result: Result<T, TimeZoneError>) -> Result<Option<T>, TimeZoneError> {
        match result {
            Err(TimeZoneError::InvalidIdentifier | TimeZoneError::Unavailable) => Ok(None),
            result => result.map(Some),
        }
    }

    poll()?;
    let mut path = PathBuf::from("/etc/localtime");
    let fallback_id = TimeZone::UTC.id();
    if let Some(tz) = tz {
        if let Some(text) = tz.to_str() {
            let text = text.strip_prefix(':').unwrap_or(text);
            if text.is_empty() {
                return Ok(TimeZone::UTC);
            }
            path = zoneinfo().join(text);
            if !path.is_file()
                && text.len() <= 1024
                && let Some(rule) = Rule::parse(text)
            {
                let zone = Zone {
                    future: Some(rule),
                    ..Zone::default()
                };
                return Named::shared(zone, fallback_id, fallback_id, ledger);
            }
            if let Some(zone) = available(TimeZone::get(text, ledger, &mut *poll))? {
                return Ok(zone);
            }
        } else {
            path = zoneinfo().join(tz);
        }
    }
    if let Ok(id) = path.canonicalize()
        && let Ok(root) = zoneinfo().canonicalize()
        && let Ok(name) = id.strip_prefix(root)
        && let Some(name) = name.to_str()
        && let Some(zone) = available(TimeZone::get(name, ledger, &mut *poll))?
    {
        return Ok(zone);
    }
    // A copied localtime file and a POSIX rule have no IANA name.
    let Some(rules) = available(Zone::read(&path, ledger, poll))? else {
        return Ok(TimeZone::UTC);
    };
    Named::shared(rules, fallback_id, fallback_id, ledger)
}

#[cfg(not(unix))]
fn load_platform(
    _: &HeapLedger,
    _: &mut impl FnMut() -> Result<(), TimeZoneError>,
) -> Result<TimeZone, TimeZoneError> {
    Ok(TimeZone::UTC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn platform_zone_reads_can_be_stopped_and_use_the_supplied_ledger() {
        use std::ffi::OsStr;

        let ledger = HeapLedger::new(65_536, 0).unwrap();
        let baseline = ledger.used_bytes();
        let mut calls = 0;
        let input = Some(OsStr::new("America/New_York"));
        let result = load_selected(input, &ledger, &mut || {
            calls += 1;
            if calls == 2 {
                Err(TimeZoneError::Interrupted)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(TimeZoneError::Interrupted)));
        assert_eq!(ledger.used_bytes(), baseline);
        let zone = load_selected(input, &ledger, &mut || Ok(())).unwrap();
        assert_eq!(zone.id().as_str(), "America/New_York");
        assert!(ledger.used_bytes() > baseline);
        drop(zone);
        assert_eq!(ledger.used_bytes(), baseline);

        let input = Some(OsStr::new("EST5EDT,M3.2.0,M11.1.0"));
        let zone = load_selected(input, &ledger, &mut || Ok(())).unwrap();
        assert_eq!(zone.id().as_str(), "UTC");
        assert_eq!(zone.offset_seconds(2_540_246_400), -14_400);
    }

    #[test]
    fn platform_zone_is_loaded_only_when_the_engine_needs_local_time() {
        use crate::{
            EngineLimits,
            api::{EvalOptions, JsEngine},
        };

        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        assert!(engine.runtime().platform_time_zone.is_none());
        engine
            .eval(
                "new Date(0).getUTCHours(); Temporal.Instant.fromEpochMilliseconds(0);",
                EvalOptions::default(),
            )
            .unwrap();
        assert!(engine.runtime().platform_time_zone.is_none());
        engine
            .eval("new Date(0).getHours()", EvalOptions::default())
            .unwrap();
        assert!(engine.runtime().platform_time_zone.is_some());
    }

    #[test]
    fn a_posix_tail_beyond_the_epoch_range_does_not_supply_a_transition() {
        let ledger = HeapLedger::new(65_536, 0).unwrap();
        let mut rules = Zone {
            future: Rule::parse("EST5EDT,M3.2.0,M11.1.0"),
            ..Zone::default()
        };
        rules.transitions.push(&ledger, (i64::MAX, 0)).unwrap();
        let id = ZoneId::from_text("Example/City").unwrap();
        let zone = Named::shared(rules, id, id, &ledger).unwrap();
        assert!(zone.transition(0, true, &mut || Ok(())).unwrap().is_none());
    }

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
        for &(name, ..) in tzdb::INDEX {
            assert!(embedded(name, &ledger, &mut poll).is_ok(), "{name}");
        }
    }
}
