//! Date and time patterns, names, and localized decimal digits.

use std::fmt::{self, Write};

use crate::Locale;
use crate::NumberingSystem;
use crate::calendar::Calendar;
use crate::packed::{read_u32, text};

// Both tables share locale IDs and parent links but use separate string pools.
static DATES: DateTable = DateTable::new(include_bytes!("../data/datetime.bin"));
static LOCATIONS: DateTable = DateTable::new(include_bytes!("../data/zone-locations.bin"));

const PARENT_ONLY: u16 = 0x8000;
const NO_PARENT: u16 = 0x7fff;

struct DateTable {
    index: &'static [[u8; 14]],
    rows: &'static [u8],
    references: &'static [[u8; 4]],
    pool: &'static [u8],
}

impl DateTable {
    const fn new(data: &'static [u8]) -> Self {
        const fn length(bytes: &[u8], i: usize) -> usize {
            u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize
        }
        let (header, data) = data.split_at(12);
        let (index, data) = data.split_at(length(header, 0));
        let (rows, data) = data.split_at(length(header, 4));
        let (references, pool) = data.split_at(length(header, 8));
        Self {
            index: index.as_chunks().0,
            rows,
            references: references.as_chunks().0,
            pool,
        }
    }

    fn name(&self, row: &[u8; 14]) -> &'static str {
        text(self.pool, &row[..4])
    }

    fn find(&self, name: &str) -> Option<DateLocale> {
        let row = self
            .index
            .binary_search_by(|r| self.name(r).cmp(name))
            .ok()?;
        Some(DateLocale(u16::try_from(row).expect("date locale index")))
    }

    fn rows(&self, locale: DateLocale) -> &'static [[u8; 4]] {
        let row = &self.index[usize::from(locale.0)];
        let start = read_u32(&row[4..8]) as usize;
        let end = read_u32(&row[8..12]) as usize;
        self.rows[start..end].as_chunks().0
    }

    fn indexed_text(&self, id: [u8; 2]) -> &'static str {
        text(
            self.pool,
            &self.references[usize::from(u16::from_le_bytes(id))],
        )
    }

    fn key(&self, &[a, b, ..]: &[u8; 4]) -> &'static str {
        self.indexed_text([a, b])
    }

    fn value(&self, &[.., a, b]: &[u8; 4]) -> &'static str {
        self.indexed_text([a, b])
    }

    fn local_value(&self, locale: DateLocale, name: &str) -> Option<&'static str> {
        let rows = self.rows(locale);
        let i = rows.binary_search_by(|r| self.key(r).cmp(name)).ok()?;
        Some(self.value(&rows[i]))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DateLocale(u16);

impl DateLocale {
    fn find(name: &str) -> Option<Self> {
        DATES.find(name)
    }

    pub fn lookup(locale: &Locale) -> Option<Self> {
        crate::loop_lookup(&locale.base_name().to_ascii_lowercase(), |key| {
            Self::find(key).filter(|l| !l.parent_only())
        })
    }

    pub fn fallback() -> Self {
        Self::find("en-us").expect("English date patterns")
    }

    pub fn name(self) -> &'static str {
        DATES.name(self.entry())
    }

    fn zone_label(self, kind: &str, id: &str, long: bool, variant: &str) -> Option<&'static str> {
        let size = if long { "long" } else { "short" };
        let mut key = Text::<160>::default();
        write!(key, "{kind}/{id}/{size}/{variant}").unwrap();
        self.value(key.as_str()).filter(|name| !name.is_empty())
    }

    /// Looks up a standard or daylight name for a named zone at an instant.
    pub fn specific_zone_name(
        self,
        id: &str,
        epoch_seconds: i64,
        offset: i32,
        daylight: bool,
        long: bool,
    ) -> Option<&'static str> {
        self.specific_zone_name_span(id, epoch_seconds, offset, daylight, long)
            .name()
    }

    pub fn specific_zone_name_span(
        self,
        id: &str,
        epoch_seconds: i64,
        offset: i32,
        daylight: bool,
        long: bool,
    ) -> SpecificZoneName {
        let (meta, span) = metazone_span(id, epoch_seconds);
        let daylight = zone_daylight(meta, offset, daylight);
        let variant = if daylight { "daylight" } else { "standard" };
        let name = self
            .zone_label("z", id, long, variant)
            .or_else(|| self.zone_label("m", meta?.name, long, variant));
        SpecificZoneName { name, span }
    }

    fn entry(self) -> &'static [u8; 14] {
        &DATES.index[usize::from(self.0)]
    }

    fn parent_field(self) -> u16 {
        let row = self.entry();
        u16::from_le_bytes([row[12], row[13]])
    }

    fn parent_only(self) -> bool {
        self.parent_field() & PARENT_ONLY != 0
    }

    fn rows(self) -> &'static [[u8; 4]] {
        DATES.rows(self)
    }

    fn local_value(self, name: &str) -> Option<&'static str> {
        DATES.local_value(self, name)
    }

    fn ancestors(self) -> impl Iterator<Item = Self> {
        std::iter::successors(Some(self), |l| {
            let parent = l.parent_field() & !PARENT_ONLY;
            (parent != NO_PARENT).then_some(Self(parent))
        })
    }

    fn value(self, key: &str) -> Option<&'static str> {
        self.ancestors().find_map(|l| l.local_value(key))
    }

    fn location_value(self, key: &str) -> Option<&'static str> {
        self.ancestors().find_map(|l| LOCATIONS.local_value(l, key))
    }

    fn territory_name(self, region: &str) -> &str {
        let mut key = Text::<8>::default();
        write!(key, "t/{region}").unwrap();
        self.location_value(key.as_str()).unwrap_or(region)
    }

    fn city_name<'a>(self, id: &'a str, buf: &'a mut Text<128>) -> &'a str {
        let mut key = Text::<132>::default();
        write!(key, "c/{id}").unwrap();
        if let Some(name) = self.location_value(key.as_str()) {
            return name;
        }
        let city = id.rsplit('/').next().unwrap();
        for (i, word) in city.split('_').enumerate() {
            if i > 0 {
                buf.write_char(' ').unwrap();
            }
            buf.write_str(word).unwrap();
        }
        buf.as_str()
    }

    fn patterns(self, calendar: Calendar) -> impl Iterator<Item = (&'static str, Pattern)> {
        self.ancestors().flat_map(move |l| {
            let rows = l.rows();
            let mut prefix = Text::<32>::default();
            write!(prefix, "{}p/", calendar_prefix(calendar)).unwrap();
            let start = rows.partition_point(|r| DATES.key(r) < prefix.as_str());
            rows[start..].iter().map_while(move |row| {
                Some((
                    DATES.key(row).strip_prefix(prefix.as_str())?,
                    Pattern(DATES.value(row)),
                ))
            })
        })
    }

    fn calendar_value(self, calendar: Calendar, key: &str) -> Option<&'static str> {
        if calendar == Calendar::Gregorian {
            return self.value(key);
        }
        let mut local = Text::<64>::default();
        write!(local, "{}{key}", calendar_prefix(calendar)).unwrap();
        self.value(local.as_str())
    }

    fn style(self, calendar: Calendar, kind: &str, style: Style) -> Pattern {
        let mut key = Text::<24>::default();
        write!(key, "#{kind}/{}", style.name()).unwrap();
        Pattern(
            self.calendar_value(calendar, key.as_str())
                .or_else(|| self.value(key.as_str()))
                .expect("CLDR date style"),
        )
    }

    fn name_for(
        self,
        calendar: Calendar,
        field: u8,
        width: u8,
        key: impl fmt::Display,
    ) -> Option<&'static str> {
        let mut buf = Text::<32>::default();
        write!(buf, "n/{}/{width}/{key}", char::from(field)).unwrap();
        self.calendar_value(calendar, buf.as_str())
            .or_else(|| self.value(buf.as_str()))
    }

    fn period(self, date: DateFields) -> &'static str {
        let minute = date.hour * 60 + date.minute;
        let english = self.name().split('-').next() == Some("en");
        self.value("#periods")
            .unwrap_or("")
            .split_ascii_whitespace()
            .find_map(|rule| {
                let mut parts = rule.split('/');
                let label = parts.next().unwrap();
                // English uses the morning period at 00:00, including when it stands alone.
                if english && label == "midnight" {
                    return None;
                }
                let start: u32 = parts.next().unwrap().parse().unwrap();
                let end: u32 = parts.next().unwrap().parse().unwrap();
                let matches = if start == end {
                    minute == start && date.second == 0 && date.nanosecond == 0
                } else if start < end {
                    (start..end).contains(&minute)
                } else {
                    minute >= start || minute < end
                };
                matches.then_some(label)
            })
            .unwrap_or(if date.hour < 12 { "am" } else { "pm" })
    }

    fn intervals(
        self,
        calendar: Calendar,
        difference: u8,
    ) -> impl Iterator<Item = (&'static str, Pattern, bool)> {
        self.ancestors().flat_map(move |locale| {
            let rows = locale.rows();
            let mut prefix = Text::<32>::default();
            write!(prefix, "{}r/", calendar_prefix(calendar)).unwrap();
            let start = rows.partition_point(|row| DATES.key(row) < prefix.as_str());
            rows[start..]
                .iter()
                .map_while(move |row| {
                    let name = DATES.key(row).strip_prefix(prefix.as_str())?;
                    let (skeleton, field) = name.rsplit_once('/').unwrap();
                    Some((skeleton, field.as_bytes(), Pattern(DATES.value(row))))
                })
                .filter_map(move |(skeleton, field, pattern)| match field {
                    [field] if *field == difference => Some((skeleton, pattern, false)),
                    [field, b'!'] if *field == difference => Some((skeleton, pattern, true)),
                    _ => None,
                })
        })
    }

    fn interval(
        self,
        calendar: Calendar,
        skeleton: &str,
        difference: u8,
    ) -> Option<(Pattern, bool)> {
        let mut key = Text::<48>::default();
        write!(key, "r/{skeleton}/{}", char::from(difference)).unwrap();
        if let Some(value) = self.calendar_value(calendar, key.as_str()) {
            return Some((Pattern(value), false));
        }
        key.write_char('!').unwrap();
        self.calendar_value(calendar, key.as_str())
            .map(|p| (Pattern(p), true))
    }
}

fn calendar_prefix(calendar: Calendar) -> &'static str {
    match calendar {
        Calendar::Gregorian => "",
        Calendar::Iso => "c/iso8601/",
        Calendar::Buddhist => "c/buddhist/",
        Calendar::Chinese => "c/chinese/",
        Calendar::Coptic => "c/coptic/",
        Calendar::Dangi => "c/dangi/",
        Calendar::Ethioaa => "c/ethioaa/",
        Calendar::Ethiopic => "c/ethiopic/",
        Calendar::Hebrew => "c/hebrew/",
        Calendar::Indian => "c/indian/",
        Calendar::IslamicCivil | Calendar::IslamicTabular | Calendar::IslamicUmmAlQura => {
            "c/islamic/"
        }
        Calendar::Japanese => "c/japanese/",
        Calendar::Persian => "c/persian/",
        Calendar::Roc => "c/roc/",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HourCycle {
    H11,
    H12,
    H23,
    H24,
}

impl HourCycle {
    pub const OPTIONS: [(&'static str, Self); 4] = [
        ("h11", Self::H11),
        ("h12", Self::H12),
        ("h23", Self::H23),
        ("h24", Self::H24),
    ];

    pub fn name(self) -> &'static str {
        Self::OPTIONS[self as usize].0
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::OPTIONS
            .iter()
            .find_map(|&(name, cycle)| (text == name).then_some(cycle))
    }

    pub fn twelve(self) -> bool {
        matches!(self, Self::H11 | Self::H12)
    }

    fn hour(self, hour: u32) -> u32 {
        match self {
            Self::H11 => hour % 12,
            Self::H12 => (hour + 11) % 12 + 1,
            Self::H23 => hour,
            Self::H24 => (hour + 23) % 24 + 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Style {
    Full,
    Long,
    Medium,
    Short,
}

impl Style {
    pub const OPTIONS: [(&'static str, Self); 4] = [
        ("full", Self::Full),
        ("long", Self::Long),
        ("medium", Self::Medium),
        ("short", Self::Short),
    ];

    pub fn name(self) -> &'static str {
        Self::OPTIONS[self as usize].0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Width {
    Numeric,
    TwoDigit,
    Narrow,
    Short,
    Long,
    ShortOffset,
    LongOffset,
    ShortGeneric,
    LongGeneric,
}

impl Width {
    pub fn name(self) -> &'static str {
        match self {
            Self::Numeric => "numeric",
            Self::TwoDigit => "2-digit",
            Self::Short => "short",
            Self::Long => "long",
            Self::Narrow => "narrow",
            Self::ShortOffset => "shortOffset",
            Self::LongOffset => "longOffset",
            Self::ShortGeneric => "shortGeneric",
            Self::LongGeneric => "longGeneric",
        }
    }

    fn textual(self) -> u8 {
        match self {
            Self::Long => 4,
            Self::Narrow => 5,
            _ => 3,
        }
    }

    fn number(self) -> u8 {
        if self == Self::TwoDigit { 2 } else { 1 }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Field {
    Weekday,
    Era,
    Year,
    Month,
    Day,
    DayPeriod,
    Hour,
    Minute,
    Second,
    Fraction,
    Zone,
}

impl Field {
    pub const ALL: [Self; 11] = [
        Self::Weekday,
        Self::Era,
        Self::Year,
        Self::Month,
        Self::Day,
        Self::DayPeriod,
        Self::Hour,
        Self::Minute,
        Self::Second,
        Self::Fraction,
        Self::Zone,
    ];
    const DATE: [Self; 5] = [Self::Weekday, Self::Era, Self::Year, Self::Month, Self::Day];
    const TIME: [Self; 6] = [
        Self::DayPeriod,
        Self::Hour,
        Self::Minute,
        Self::Second,
        Self::Fraction,
        Self::Zone,
    ];
    const DIFFERENCE: [(Self, u8); 10] = [
        (Self::Era, b'G'),
        (Self::Year, b'y'),
        (Self::Month, b'M'),
        (Self::Day, b'd'),
        (Self::Weekday, b'd'),
        (Self::DayPeriod, b'a'),
        (Self::Hour, b'h'),
        (Self::Minute, b'm'),
        (Self::Second, b's'),
        (Self::Fraction, b'S'),
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Weekday => "weekday",
            Self::Era => "era",
            Self::Year => "year",
            Self::Month => "month",
            Self::Day => "day",
            Self::DayPeriod => "dayPeriod",
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
            Self::Fraction => "fractionalSecondDigits",
            Self::Zone => "timeZoneName",
        }
    }

    fn of(letter: u8) -> Option<Self> {
        Some(match letter {
            b'E' | b'e' | b'c' => Self::Weekday,
            b'G' => Self::Era,
            b'y' | b'Y' | b'f' | b'r' | b'U' => Self::Year,
            b'M' | b'L' => Self::Month,
            b'd' | b'n' => Self::Day,
            b'a' | b'b' | b'B' => Self::DayPeriod,
            b'H' | b'k' | b'h' | b'K' => Self::Hour,
            b'm' => Self::Minute,
            b's' => Self::Second,
            b'S' => Self::Fraction,
            b'v' | b'z' | b'O' | b'V' | b'X' | b'x' => Self::Zone,
            _ => return None,
        })
    }

    fn bit(self) -> u16 {
        1 << self as u8
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Components {
    pub widths: [Option<Width>; 11],
    pub fraction: u8,
}

impl Components {
    pub fn get(self, field: Field) -> Option<Width> {
        self.widths[field as usize]
    }

    pub fn set(&mut self, field: Field, width: Width) {
        self.widths[field as usize] = Some(width);
    }

    pub fn has(self, fields: &[Field]) -> bool {
        fields.iter().any(|&f| self.get(f).is_some())
    }
}

#[derive(Clone, Copy, Debug)]
struct Pattern(&'static str);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Op {
    Literal(&'static str),
    Field(u8, u8),
}

impl Pattern {
    fn ops(self) -> impl Iterator<Item = Op> {
        let mut tail = self.0;
        std::iter::from_fn(move || {
            if tail.is_empty() {
                None
            } else if tail.starts_with('\0') {
                let bytes = tail.as_bytes();
                let op = Op::Field(bytes[1], bytes[2] - 32);
                tail = &tail[3..];
                Some(op)
            } else {
                let (literal, rest) = tail.split_at(tail.find('\0').unwrap_or(tail.len()));
                tail = rest;
                Some(Op::Literal(literal))
            }
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    pattern: Pattern,
    skeleton: &'static str,
    additions: u16,
    adjusted: bool,
    omit_zone: bool,
}

impl Layout {
    const EMPTY: Self = Self {
        pattern: Pattern(""),
        skeleton: "",
        additions: 0,
        adjusted: true,
        omit_zone: false,
    };

    fn style(pattern: Pattern) -> Self {
        Self {
            pattern,
            adjusted: false,
            ..Self::EMPTY
        }
    }

    fn is_empty(self) -> bool {
        self.pattern.0.is_empty() && self.additions == 0
    }
}

fn requested_letter(field: Field, cycle: HourCycle, width: Width) -> (u8, u8) {
    match field {
        Field::Weekday => (b'E', width.textual()),
        Field::Era => (b'G', width.textual()),
        Field::Year => (b'y', width.number()),
        Field::Month => (
            b'M',
            if matches!(width, Width::Numeric | Width::TwoDigit) {
                width.number()
            } else {
                width.textual()
            },
        ),
        Field::Day => (b'd', width.number()),
        Field::DayPeriod => (b'B', width.textual()),
        Field::Hour => (if cycle.twelve() { b'h' } else { b'H' }, width.number()),
        Field::Minute => (b'm', width.number()),
        Field::Second => (b's', width.number()),
        Field::Fraction => (b'S', 1),
        Field::Zone => match width {
            Width::Long => (b'z', 4),
            Width::LongOffset => (b'O', 4),
            Width::LongGeneric => (b'v', 4),
            Width::ShortOffset => (b'O', 1),
            Width::ShortGeneric => (b'v', 1),
            _ => (b'z', 1),
        },
    }
}

fn score(
    fields: impl Iterator<Item = (u8, u8)>,
    request: Components,
    cycle: HourCycle,
    wanted: u16,
    basic: bool,
    calendar: Calendar,
) -> Option<(i32, u16)> {
    let mut found = 0;
    let mut cost = 0;
    for (letter, mut width) in fields {
        let field = Field::of(letter)?;
        if field == Field::Era
            && calendar != Calendar::Gregorian
            && wanted & Field::Year.bit() != 0
            && request.get(field).is_none()
        {
            cost += 1;
            continue;
        }
        if letter == b'a' && cycle.twelve() && request.get(Field::Hour).is_some() {
            continue;
        }
        if field == Field::Hour && cycle.twelve() != matches!(letter, b'h' | b'K') {
            return None;
        }
        if field == Field::DayPeriod
            && matches!(letter, b'a' | b'b')
            && request.get(field).is_some()
        {
            return None;
        }
        if wanted & field.bit() == 0 || found & field.bit() != 0 {
            return None;
        }
        found |= field.bit();
        let style = request.get(field).unwrap();
        let (requested, length) = requested_letter(field, cycle, style);
        if field == Field::Zone && requested != letter {
            cost += 10;
        }
        if field == Field::Month && (width <= 2) != (length <= 2) {
            cost += 20;
        }
        if letter == b'U' {
            cost += 20;
        }
        if field == Field::Year && width > 2 {
            width = 1;
        }
        // E, EE, and EEE all stand for an abbreviated weekday in LDML.
        if letter == b'E' && width < 3 {
            width = 3;
        }
        let distance = i32::from(length) - i32::from(width);
        cost += if basic {
            match distance.clamp(-2, 2) {
                -2 => 6,
                -1 => 3,
                1 => 6,
                2 => 8,
                _ => 0,
            }
        } else {
            distance.abs()
        };
    }
    (found != 0).then_some((
        cost + 120 * (wanted & !found).count_ones() as i32,
        wanted & !found,
    ))
}

const WEEK_YEAR_SLOT: u16 = 1 << (Field::ALL.len() + 2);

fn interval_slot(letter: u8) -> Option<u16> {
    // Year fields have the same rank but occupy different slots.
    match letter {
        b'r' => Some(1 << Field::ALL.len()),
        b'U' => Some(1 << (Field::ALL.len() + 1)),
        b'Y' => Some(WEEK_YEAR_SLOT),
        _ => Field::of(letter).map(Field::bit),
    }
}

// CLDR range skeletons may use different widths from the single-date pattern.
// Keep the same fields, and never match a numeric month to a month name.
fn interval_width_distance(letter: u8, a: usize, b: usize) -> Option<usize> {
    if a != b {
        match letter {
            b'M' | b'L' if (a <= 2) == (b <= 2) => (),
            b'd' | b'y' | b'E' | b'G' => (),
            _ => return None,
        }
    }
    Some(a.abs_diff(b))
}

fn interval_distance(origin: &str, candidate: &str) -> Option<usize> {
    let mut candidate = candidate.as_bytes().chunk_by(|a, b| a == b);
    let mut cost = 0;
    for a in origin.as_bytes().chunk_by(|a, b| a == b) {
        let b = candidate.next()?;
        if a[0] != b[0] {
            return None;
        }
        cost += interval_width_distance(a[0], a.len(), b.len())?;
    }
    candidate.next().is_none().then_some(cost)
}

fn interval_pattern_distance(pattern: Pattern, skeleton: &str) -> Option<usize> {
    let mut fields = [None; Field::ALL.len()];
    for op in pattern.ops() {
        if let Op::Field(letter, width) = op {
            let field = Field::of(letter)?;
            let letter = if letter == b'f' { b'y' } else { letter };
            if fields[field as usize].replace((letter, width)).is_some() {
                return None;
            }
        }
    }
    let mut cost = 0;
    for run in skeleton.as_bytes().chunk_by(|a, b| a == b) {
        let field = Field::of(run[0])?;
        let (letter, width) = fields[field as usize].take()?;
        if letter != run[0] {
            return None;
        }
        cost += interval_width_distance(letter, usize::from(width), run.len())?;
    }
    fields
        .into_iter()
        .all(|field| field.is_none())
        .then_some(cost)
}

fn choose<E>(
    locale: DateLocale,
    calendar: Calendar,
    request: Components,
    cycle: HourCycle,
    fields: &[Field],
    basic: bool,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Layout, E> {
    let mut wanted = 0;
    for &field in fields {
        if request.get(field).is_some() {
            wanted |= field.bit();
        }
    }
    if wanted == 0 {
        return Ok(Layout::EMPTY);
    }
    let mut best = None;
    for (skeleton, pattern) in locale.patterns(calendar) {
        poll()?;
        let fields = skeleton
            .as_bytes()
            .chunk_by(|a, b| a == b)
            .map(|run| (run[0], run.len() as u8));
        if let Some((cost, additions)) = score(fields, request, cycle, wanted, basic, calendar)
            && best.is_none_or(|(lowest, _)| cost < lowest)
        {
            best = Some((
                cost,
                Layout {
                    pattern,
                    skeleton,
                    additions,
                    adjusted: true,
                    omit_zone: false,
                },
            ));
        }
    }
    // A locale may supply an exact date format only in its style patterns.
    if fields == Field::DATE && best.is_none_or(|(cost, _)| cost != 0) {
        for (_, style) in Style::OPTIONS {
            poll()?;
            let pattern = locale.style(calendar, "date", style);
            let fields = pattern.ops().filter_map(|op| match op {
                Op::Field(letter, width) => Some((letter, width)),
                _ => None,
            });
            if score(fields, request, cycle, wanted, basic, calendar) == Some((0, 0)) {
                return Ok(Layout {
                    pattern,
                    adjusted: true,
                    ..Layout::EMPTY
                });
            }
        }
    }
    Ok(best.map_or(
        Layout {
            additions: wanted,
            ..Layout::EMPTY
        },
        |(_, layout)| layout,
    ))
}

#[derive(Clone, Copy, Debug)]
pub struct Format {
    pub locale: DateLocale,
    pub calendar: Calendar,
    pub digits: NumberingSystem,
    decimal: &'static str,
    pub cycle: HourCycle,
    request: Components,
    date: Layout,
    time: Layout,
    join: Pattern,
    week_rules: (u8, u8),
}

impl Format {
    pub fn new<E>(
        config: FormatOptions,
        mut poll: impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        let FormatOptions {
            locale,
            calendar,
            digits,
            decimal,
            cycle,
            mut request,
            date_style,
            time_style,
            basic,
        } = config;
        // In a clock with minutes the fraction belongs to a seconds field.
        if request.get(Field::Minute).is_some()
            && request.get(Field::Fraction).is_some()
            && request.get(Field::Second).is_none()
        {
            request.set(Field::Second, Width::TwoDigit);
        }
        let date = if let Some(style) = date_style {
            Layout::style(locale.style(calendar, "date", style))
        } else {
            choose(
                locale,
                calendar,
                request,
                cycle,
                &Field::DATE,
                basic,
                &mut poll,
            )?
        };
        let time = if let Some(style) = time_style {
            let pattern = locale.style(Calendar::Gregorian, "time", style);
            let twelve = pattern
                .ops()
                .any(|op| matches!(op, Op::Field(b'h' | b'K', _)));
            if cycle.twelve() == twelve {
                Layout::style(pattern)
            } else {
                let mut request = Components::default();
                request.set(Field::Hour, Width::Numeric);
                request.set(Field::Minute, Width::TwoDigit);
                if style != Style::Short {
                    request.set(Field::Second, Width::TwoDigit);
                }
                let mut layout = choose(
                    locale,
                    Calendar::Gregorian,
                    request,
                    cycle,
                    &Field::TIME,
                    basic,
                    &mut poll,
                )?;
                if matches!(style, Style::Full | Style::Long) {
                    layout.additions |= Field::Zone.bit();
                }
                layout
            }
        } else {
            choose(
                locale,
                Calendar::Gregorian,
                request,
                cycle,
                &Field::TIME,
                basic,
                &mut poll,
            )?
        };
        if let Some(style @ (Style::Full | Style::Long)) = time_style {
            request.set(
                Field::Zone,
                if style == Style::Full {
                    Width::Long
                } else {
                    Width::Short
                },
            );
        }
        let join_style = date_style.unwrap_or(match request.get(Field::Month) {
            Some(Width::Numeric | Width::TwoDigit) => Style::Short,
            Some(Width::Long) if request.get(Field::Day).is_some() => {
                if request.get(Field::Weekday).is_some() {
                    Style::Full
                } else {
                    Style::Long
                }
            }
            _ => Style::Medium,
        });
        let week_rules = if calendar == Calendar::Iso {
            (1, 4)
        } else if date
            .pattern
            .ops()
            .any(|op| matches!(op, Op::Field(b'Y', _)))
        {
            Locale::parse(locale.name())
                .expect("CLDR locale")
                .week_rules()
        } else {
            (1, 1)
        };
        Ok(Self {
            locale,
            calendar,
            digits,
            decimal,
            cycle,
            request,
            date,
            time,
            join: locale.style(Calendar::Gregorian, "join", join_style),
            week_rules,
        })
    }

    fn adjust(self, op: Op, layout: Layout) -> Op {
        let Op::Field(mut letter, mut width) = op else {
            return op;
        };
        if !layout.adjusted {
            return op;
        }
        let Some(field) = Field::of(letter) else {
            return op;
        };
        if let Some(request) = self.request.get(field) {
            let (target, length) = requested_letter(field, self.cycle, request);
            match field {
                Field::Weekday => width = length,
                Field::Era if letter == b'G' => width = length,
                Field::Year if matches!(letter, b'y' | b'Y' | b'f') => width = length,
                Field::Month if width >= 3 && length >= 3 => width = length,
                Field::Month | Field::Day | Field::Hour | Field::Minute | Field::Second
                    if length == 2 =>
                {
                    width = 2
                }
                Field::Zone => {
                    letter = target;
                    width = length;
                }
                Field::DayPeriod if letter == b'B' => width = length,
                Field::Fraction => width = self.request.fraction,
                _ => {}
            }
        }
        Op::Field(letter, width)
    }

    fn generic_zone_length(self) -> Option<bool> {
        if self.time.omit_zone {
            return None;
        }
        match self.request.get(Field::Zone) {
            Some(Width::ShortGeneric) => Some(false),
            Some(Width::LongGeneric) => Some(true),
            _ => self
                .time
                .pattern
                .ops()
                .find_map(|op| match self.adjust(op, self.time) {
                    Op::Field(b'v' | b'V', width) => Some(width >= 4),
                    _ => None,
                }),
        }
    }

    pub fn uses_generic_zone(self) -> bool {
        self.generic_zone_length().is_some()
    }

    pub fn generic_zone_reference(
        self,
        zone: ZoneFields<'_>,
        region: &str,
    ) -> Option<&'static str> {
        let long = self.generic_zone_length()?;
        let meta = metazone(zone.id, zone.epoch_seconds)?;
        if self
            .locale
            .zone_label("z", zone.id, long, "generic")
            .is_some()
            || self.stable_zone_name(zone, zone.id, meta, long).is_some()
        {
            return None;
        }
        self.locale.zone_label("m", meta.name, long, "generic")?;
        metazone_reference(meta.name, region)
            .filter(|reference| *reference != canonical_zone(zone.id))
    }

    pub fn without_zone(mut self) -> Self {
        self.time.omit_zone = true;
        self.time.additions &= !Field::Zone.bit();
        self
    }

    fn layout<E>(self, layout: Layout, mut emit: impl FnMut(Op) -> Result<(), E>) -> Result<(), E> {
        let mut empty = true;
        let mut remaining = layout.additions;
        let mut emit_field = |op, remaining: &mut u16| {
            emit(op)?;
            if matches!(op, Op::Field(b's', _)) && *remaining & Field::Fraction.bit() != 0 {
                emit(Op::Literal(self.decimal))?;
                emit(Op::Field(b'S', self.request.fraction))?;
                *remaining &= !Field::Fraction.bit();
            }
            Ok(())
        };
        let mut ops = layout.pattern.ops().peekable();
        let is_zone =
            |op| matches!(op, Op::Field(letter, _) if Field::of(letter) == Some(Field::Zone));
        while let Some(mut op) = ops.next() {
            if layout.omit_zone && is_zone(op) {
                if matches!(ops.peek(), Some(Op::Literal(_))) {
                    ops.next();
                }
                continue;
            }
            if layout.omit_zone
                && let Op::Literal(text) = op
                && ops.peek().is_some_and(|&op| is_zone(op))
            {
                let text =
                    text.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '[' | '('));
                if text.is_empty() {
                    continue;
                }
                op = Op::Literal(text);
            }
            let op = self.adjust(op, layout);
            emit_field(op, &mut remaining)?;
            empty = false;
        }
        for field in Field::ALL {
            if remaining & field.bit() != 0 {
                if !empty {
                    emit_field(Op::Literal(" "), &mut remaining)?;
                }
                let (letter, width) =
                    requested_letter(field, self.cycle, self.request.get(field).unwrap());
                let width = if field == Field::Fraction {
                    self.request.fraction
                } else {
                    width
                };
                emit_field(Op::Field(letter, width), &mut remaining)?;
                empty = false;
            }
        }
        Ok(())
    }

    fn ops<E>(self, mut emit: impl FnMut(Op) -> Result<(), E>) -> Result<(), E> {
        if self.time.is_empty() {
            self.layout(self.date, emit)
        } else if self.date.is_empty() {
            self.layout(self.time, emit)
        } else {
            for op in self.join.ops() {
                match op {
                    Op::Field(b'0', _) => self.layout(self.time, &mut emit)?,
                    Op::Field(b'1', _) => self.layout(self.date, &mut emit)?,
                    _ => emit(op)?,
                }
            }
            Ok(())
        }
    }

    pub fn resolved(self) -> Components {
        let mut result = Components::default();
        self.ops(|op| {
            if let Op::Field(letter, width) = op
                && let Some(field) = Field::of(letter)
            {
                let style = match field {
                    Field::Fraction => {
                        result.fraction = width;
                        Width::Numeric
                    }
                    Field::Era if self.request.get(field).is_none() => return Ok(()),
                    Field::DayPeriod if letter == b'a' || self.request.get(field).is_none() => {
                        return Ok(());
                    }
                    Field::Zone => match (letter, width >= 4) {
                        (b'O', false) => Width::ShortOffset,
                        (b'O', true) => Width::LongOffset,
                        (b'v' | b'V', false) => Width::ShortGeneric,
                        (b'v' | b'V', true) => Width::LongGeneric,
                        (_, false) => Width::Short,
                        (_, true) => Width::Long,
                    },
                    Field::Weekday | Field::Era | Field::DayPeriod => text_width(width),
                    Field::Month if width >= 3 => text_width(width),
                    _ if width == 2 => Width::TwoDigit,
                    _ => Width::Numeric,
                };
                result.set(field, style);
            }
            Ok::<(), std::convert::Infallible>(())
        })
        .unwrap();
        result
    }

    pub fn parts<E>(
        self,
        date: DateFields,
        mut emit: impl FnMut(&'static str, &str, Source) -> Result<(), E>,
    ) -> Result<(), E> {
        self.ops(|op| self.part(op, date, Source::Shared, &mut emit))
    }

    pub fn range<E>(
        mut self,
        start: DateFields,
        end: DateFields,
        mut emit: impl FnMut(&'static str, &str, Source) -> Result<(), E>,
    ) -> Result<(), E> {
        // A clock alone cannot distinguish times on different local dates.
        if self.date.is_empty() && !start.same_day(end) {
            let date = self
                .locale
                .calendar_value(self.calendar, "p/yMd")
                .map(Pattern)
                .unwrap_or_else(|| self.locale.style(self.calendar, "date", Style::Short));
            self.date = Layout::style(date);
            self.join = self.locale.style(Calendar::Gregorian, "join", Style::Short);
            return self.fallback_range(self.calendar, None, start, end, &mut emit);
        }
        let mut used = 0;
        let mut changed = 0;
        let mut changed_slots = 0;
        let mut smallest_clock = None;
        let mut flexible_period = false;
        self.ops(|op| {
            if let Op::Field(letter, _) = op
                && let Some(field) = Field::of(letter)
            {
                used |= field.bit();
                flexible_period |= letter == b'B';
                if matches!(
                    field,
                    Field::Hour | Field::Minute | Field::Second | Field::Fraction
                ) {
                    smallest_clock = smallest_clock.max(Some(field));
                }
                let differs = match field {
                    Field::Era => start.era != end.era,
                    Field::Year if letter == b'Y' => self.week_year(start) != self.week_year(end),
                    Field::Year => start.year != end.year,
                    Field::Month => (start.month, start.month_leap) != (end.month, end.month_leap),
                    Field::Day => start.day != end.day,
                    Field::Weekday => start.weekday != end.weekday,
                    _ => {
                        let mut text = Text::<384>::default();
                        self.part(op, start, Source::Shared, &mut |_, value, _| {
                            text.write_str(value)
                        })
                        .unwrap();
                        let mut differs = false;
                        self.part(op, end, Source::Shared, &mut |_, value, _| {
                            differs = value != text.as_str();
                            Ok::<(), std::convert::Infallible>(())
                        })
                        .unwrap();
                        differs
                    }
                };
                if differs {
                    changed |= field.bit();
                    changed_slots |= interval_slot(letter).unwrap();
                }
            }
            Ok::<(), std::convert::Infallible>(())
        })
        .unwrap();
        if let Some(with_context) = self.day_range_context(used, start, end) {
            return with_context.fallback_range(self.calendar, None, start, end, &mut emit);
        }
        // Identical clock text can represent different times. A displayed
        // field can repeat when an undisplayed hour, minute, or second
        // changes.
        let clock_changed =
            smallest_clock.is_some_and(|field| start.clock_at(field) != end.clock_at(field));
        let date_changed = if changed_slots & WEEK_YEAR_SLOT != 0 {
            true
        } else if used & (Field::Day.bit() | Field::Weekday.bit()) != 0 {
            !start.same_day(end)
        } else if used & Field::Month.bit() != 0 {
            (start.era, start.year, start.month, start.month_leap)
                != (end.era, end.year, end.month, end.month_leap)
        } else if used & Field::Year.bit() != 0 {
            (start.era, start.year) != (end.era, end.year)
        } else {
            changed & Field::Era.bit() != 0
        };
        if changed == 0 && !clock_changed && !date_changed {
            return self.parts(start, emit);
        }
        let difference = Field::DIFFERENCE
            .iter()
            .find_map(|(f, letter)| (changed & f.bit() != 0).then_some(*letter));
        let candidate = |calendar, layout: Layout| {
            if layout.additions != 0 || layout.skeleton.is_empty() && !layout.adjusted {
                return None;
            }
            let difference = match difference? {
                b'h' if !self.cycle.twelve() => b'H',
                b'a' if flexible_period => b'B',
                letter => letter,
            };
            // An unrequested era may be implicit in the single date but
            // absent from the calendar's interval for dates in the same era.
            let optional_era = calendar != Calendar::Gregorian
                && self.request.get(Field::Era).is_none()
                && start.era == end.era;
            let usable = |p: Pattern, reverse| {
                let mut fields = 0;
                let mut repeated = 0;
                for op in p.ops() {
                    if let Op::Field(letter, _) = op
                        && let Some(slot) = interval_slot(letter)
                    {
                        repeated |= fields & slot;
                        fields |= slot;
                    }
                }
                let has_all = layout.pattern.ops().all(|op| match op {
                    Op::Field(letter, _) => {
                        letter == b'G' && optional_era
                            || interval_slot(letter).is_some_and(|slot| fields & slot != 0)
                    }
                    _ => true,
                });
                (has_all && changed_slots & !repeated == 0).then_some((p, reverse, repeated))
            };
            let exact = |skeleton| {
                self.locale
                    .interval(calendar, skeleton, difference)
                    .and_then(|(p, reverse)| usable(p, reverse))
            };
            let bare = layout.skeleton.trim_start_matches('G');
            (optional_era && bare != layout.skeleton)
                .then(|| exact(bare))
                .flatten()
                .or_else(|| exact(layout.skeleton))
                .or_else(|| {
                    self.locale
                        .intervals(calendar, difference)
                        .filter_map(|(skeleton, pattern, reverse)| {
                            let cost = if layout.skeleton.is_empty() {
                                interval_pattern_distance(layout.pattern, skeleton)
                            } else {
                                interval_distance(layout.skeleton, skeleton)
                            }?;
                            let range = usable(pattern, reverse)?;
                            Some((cost, range))
                        })
                        .min_by_key(|(cost, _)| *cost)
                        .map(|(_, range)| range)
                })
        };
        if date_changed
            && self.time.is_empty()
            && let Some((p, reverse, repeated)) = candidate(self.calendar, self.date)
        {
            return self.interval_parts(p, repeated, self.date, start, end, reverse, &mut emit);
        }
        if !date_changed {
            let clock = candidate(Calendar::Gregorian, self.time);
            if self.date.is_empty() {
                if let Some((p, reverse, repeated)) = clock {
                    return self
                        .interval_parts(p, repeated, self.time, start, end, reverse, &mut emit);
                }
            } else if start.same_day(end) {
                // A shared date and a clock interval use the standard join,
                // not the atTime pattern for a single clock reading.
                let join = Pattern(
                    self.locale
                        .value("#join/interval")
                        .expect("CLDR date interval join"),
                );
                for op in join.ops() {
                    match op {
                        Op::Field(b'0', _) => {
                            if let Some((p, reverse, repeated)) = clock {
                                self.interval_parts(
                                    p, repeated, self.time, start, end, reverse, &mut emit,
                                )?;
                            } else {
                                self.fallback_range(
                                    Calendar::Gregorian,
                                    Some(self.time),
                                    start,
                                    end,
                                    &mut emit,
                                )?;
                            }
                        }
                        Op::Field(b'1', _) => self.layout(self.date, |op| {
                            self.part(op, start, Source::Shared, &mut emit)
                        })?,
                        _ => self.part(op, start, Source::Shared, &mut emit)?,
                    }
                }
                return Ok(());
            }
        }
        let range_calendar = if date_changed {
            self.calendar
        } else {
            Calendar::Gregorian
        };
        self.fallback_range(range_calendar, None, start, end, &mut emit)
    }

    fn day_range_context(mut self, used: u16, start: DateFields, end: DateFields) -> Option<Self> {
        // Day-with-weekday and day-with-year patterns can keep those
        // contextual fields without introducing a month for the range.
        if used & Field::Day.bit() == 0
            || used & Field::Month.bit() == 0
                && used & (Field::Weekday.bit() | Field::Year.bit()) != 0
        {
            return None;
        }
        let year_changed = (start.era, start.year) != (end.era, end.year);
        let month_changed = (start.month, start.month_leap) != (end.month, end.month_leap);
        let add_year = year_changed && used & Field::Year.bit() == 0;
        let add_month = (year_changed || month_changed) && used & Field::Month.bit() == 0;
        if !add_year && !add_month {
            return None;
        }
        if add_year {
            self.request.set(Field::Year, Width::Numeric);
        }
        if add_month {
            self.request.set(Field::Month, Width::Numeric);
        }
        self.date = choose(
            self.locale,
            self.calendar,
            self.request,
            self.cycle,
            &Field::DATE,
            false,
            &mut || Ok::<(), std::convert::Infallible>(()),
        )
        .unwrap();
        Some(self)
    }

    fn fallback_range<E>(
        self,
        calendar: Calendar,
        layout: Option<Layout>,
        start: DateFields,
        end: DateFields,
        emit: &mut impl FnMut(&'static str, &str, Source) -> Result<(), E>,
    ) -> Result<(), E> {
        let range = Pattern(
            self.locale
                .calendar_value(calendar, "#range")
                .or_else(|| self.locale.value("#range"))
                .expect("CLDR interval fallback"),
        );
        for op in range.ops() {
            let (date, source) = match op {
                Op::Field(b'0', _) => (start, Source::Start),
                Op::Field(b'1', _) => (end, Source::End),
                _ => {
                    self.part(op, start, Source::Shared, emit)?;
                    continue;
                }
            };
            let operation = |op| self.part(op, date, source, emit);
            if let Some(layout) = layout {
                self.layout(layout, operation)?;
            } else {
                self.ops(operation)?;
            }
        }
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    fn interval_parts<E>(
        self,
        pattern: Pattern,
        repeated: u16,
        layout: Layout,
        start: DateFields,
        end: DateFields,
        reverse: bool,
        emit: &mut impl FnMut(&'static str, &str, Source) -> Result<(), E>,
    ) -> Result<(), E> {
        let (first, second) = if reverse {
            (Source::End, Source::Start)
        } else {
            (Source::Start, Source::End)
        };
        let mut seen = 0;
        let mut previous = Source::Shared;
        let mut literal = None;
        for op in pattern.ops() {
            if let Op::Field(letter, _) = op
                && let Some(slot) = interval_slot(letter)
            {
                let source = if repeated & slot == 0 {
                    Source::Shared
                } else if seen & slot == 0 {
                    first
                } else {
                    second
                };
                seen |= slot;
                if let Some(text) = literal.take() {
                    emit(
                        "literal",
                        text,
                        if previous == source {
                            source
                        } else {
                            Source::Shared
                        },
                    )?;
                }
                let date = if source == Source::End { end } else { start };
                // Numeric months and days keep the interval pattern's
                // padding, which can differ from a single endpoint's.
                let op = match op {
                    Op::Field(b'M' | b'L', 1 | 2) | Op::Field(b'd', _) => op,
                    _ => self.adjust(op, layout),
                };
                self.part(op, date, source, emit)?;
                previous = source;
            } else if let Op::Literal(text) = op {
                literal = Some(text);
            }
        }
        if let Some(text) = literal {
            emit("literal", text, Source::Shared)?;
        }
        Ok(())
    }

    fn part<E>(
        self,
        op: Op,
        date: DateFields,
        source: Source,
        emit: &mut impl FnMut(&'static str, &str, Source) -> Result<(), E>,
    ) -> Result<(), E> {
        let Op::Field(letter, width) = op else {
            let Op::Literal(text) = op else {
                unreachable!()
            };
            return emit("literal", text, source);
        };
        let Some(field) = Field::of(letter) else {
            return Ok(());
        };
        let mut buf = Text::<384>::default();
        let text = match letter {
            b'G' => {
                let Some(era) = date.era else { return Ok(()) };
                let width = text_width(width).textual();
                self.locale
                    .name_for(self.calendar, b'G', width, era)
                    .or_else(|| self.locale.name_for(self.calendar, b'G', 3, era))
                    .unwrap_or(era)
            }
            b'E' | b'c' | b'e' => self
                .locale
                .name_for(
                    Calendar::Gregorian,
                    if letter == b'c' { b'c' } else { b'E' },
                    text_width(width).textual(),
                    date.weekday,
                )
                .unwrap_or(""),
            b'M' | b'L' => self.month_name(date, letter, width, &mut buf),
            b'n' => {
                // CLDR hanidays names the days of a lunar month.
                const DAYS: [&str; 30] = [
                    "初一", "初二", "初三", "初四", "初五", "初六", "初七", "初八", "初九", "初十",
                    "十一", "十二", "十三", "十四", "十五", "十六", "十七", "十八", "十九", "二十",
                    "廿一", "廿二", "廿三", "廿四", "廿五", "廿六", "廿七", "廿八", "廿九", "三十",
                ];
                DAYS[date.day as usize - 1]
            }
            // In CLDR's jpanyear notation, the first era year has a name,
            // and later years use Latin digits independently of other fields.
            b'f' => {
                if date.year == 1 {
                    self.locale
                        .value("#first-year")
                        .expect("CLDR Japanese first year")
                } else {
                    write!(buf, "{}", date.year).unwrap();
                    buf.as_str()
                }
            }
            b'U' => {
                let cycle = (date.year - 4).rem_euclid(60) + 1;
                self.locale
                    .name_for(self.calendar, b'U', 3, cycle)
                    .unwrap_or("")
            }
            b'a' | b'b' | b'B' => {
                let simple = if date.hour < 12 { "am" } else { "pm" };
                let name = if letter == b'B' {
                    self.locale.period(date)
                } else {
                    simple
                };
                let width = text_width(width).textual();
                self.locale
                    .name_for(Calendar::Gregorian, letter, width, name)
                    .or_else(|| {
                        self.locale
                            .name_for(Calendar::Gregorian, b'a', width, simple)
                    })
                    .unwrap_or("")
            }
            b'z' | b'v' | b'O' | b'V' | b'X' | b'x' => {
                self.zone_name(date, letter, width, &mut buf)
            }
            _ => {
                let value = match letter {
                    b'y' if width == 2 => date.year.unsigned_abs() as i64 % 100,
                    b'y' | b'r' => date.year,
                    b'Y' if width == 2 => self.week_year(date) % 100,
                    b'Y' => self.week_year(date),
                    b'd' => i64::from(date.day),
                    b'H' | b'h' | b'K' | b'k' => i64::from(self.cycle.hour(date.hour)),
                    b'm' => i64::from(date.minute),
                    b's' => i64::from(date.second),
                    b'S' => i64::from(date.nanosecond / 10u32.pow(u32::from(9 - width))),
                    _ => unreachable!(),
                };
                if value < 0 {
                    buf.write_char('-').unwrap();
                }
                self.digits
                    .write_unsigned(value.unsigned_abs(), width, &mut buf)
                    .unwrap();
                buf.as_str()
            }
        };
        let kind = match letter {
            b'r' => "relatedYear",
            b'U' => "yearName",
            b'S' => "fractionalSecond",
            _ => field.name(),
        };
        emit(kind, text, source)
    }

    fn month_name<'a>(
        self,
        date: DateFields,
        letter: u8,
        width: u8,
        buf: &'a mut Text<384>,
    ) -> &'a str {
        let width = if self.calendar == Calendar::Hebrew && width <= 2 {
            4
        } else {
            width
        };
        let name = if self.calendar == Calendar::Hebrew && date.month == 6 && date.in_leap_year {
            self.locale
                .name_for(self.calendar, letter, width.min(5), "7L")
        } else if width >= 3 {
            let index = date.month
                + u32::from(
                    self.calendar == Calendar::Hebrew && (date.month > 5 || date.month_leap),
                );
            self.locale
                .name_for(self.calendar, letter, width.min(5), index)
        } else {
            None
        };
        let lunar = matches!(self.calendar, Calendar::Chinese | Calendar::Dangi);
        if lunar
            && date.month_leap
            && let Some(template) = self.locale.name_for(
                self.calendar,
                letter,
                if width <= 2 { 1 } else { width.min(5) },
                "leap",
            )
        {
            let (prefix, suffix) = template.split_once("{0}").unwrap();
            buf.write_str(prefix).unwrap();
            self.write_month(date.month, name, width, buf);
            buf.write_str(suffix).unwrap();
            return buf.as_str();
        }
        if let Some(name) = name {
            return name;
        }
        self.write_month(date.month, None, width, buf);
        buf.as_str()
    }

    fn week_year(self, date: DateFields) -> i64 {
        let (first, minimum) = self.week_rules;
        let days_since_start = (i64::from(date.weekday) - i64::from(first)).rem_euclid(7);
        // Use the day that gives the first week enough days in its new year.
        let day = date.epoch_day + 7 - i64::from(minimum) - days_since_start;
        let calendar = match self.calendar {
            Calendar::Buddhist | Calendar::Roc => Calendar::Gregorian,
            calendar => calendar,
        };
        i64::from(calendar.fields(day).year)
    }

    fn write_month(self, number: u32, name: Option<&str>, width: u8, buf: &mut impl Write) {
        if let Some(name) = name {
            buf.write_str(name).unwrap();
        } else {
            self.digits
                .write_unsigned(u64::from(number), if width == 2 { 2 } else { 1 }, buf)
                .unwrap();
        }
    }

    fn stable_zone_name(
        self,
        zone: ZoneFields<'_>,
        id: &str,
        meta: Metazone,
        long: bool,
    ) -> Option<&'static str> {
        if !zone.stable_standard || zone_daylight(Some(meta), zone.offset, zone.daylight) {
            return None;
        }
        let standard = self
            .locale
            .zone_label("z", id, long, "standard")
            .or_else(|| self.locale.zone_label("m", meta.name, long, "standard"))?;
        // A shared label still needs the metazone's regional reference check.
        let shared = self
            .locale
            .zone_label("m", meta.name, long, "generic")
            .is_some_and(|generic| {
                standard
                    .chars()
                    .flat_map(char::to_lowercase)
                    .eq(generic.chars().flat_map(char::to_lowercase))
            });
        (!shared).then_some(standard)
    }

    fn write_generic_location(self, id: &str, buf: &mut Text<384>) -> bool {
        let id = canonical_zone(id);
        if zone_location_row("t", id).is_none() {
            return false;
        }
        let mut city = Text::<128>::default();
        let place = if let Some(region) = zone_location_row("p", id) {
            self.locale.territory_name(region)
        } else {
            self.locale.city_name(id, &mut city)
        };
        let pattern = self.locale.value("z/regionFormat").unwrap_or("{0}");
        write_zone_pattern(buf, pattern, place, "");
        true
    }

    fn partial_location<'a>(
        self,
        id: &str,
        meta: Metazone,
        name: &str,
        buf: &'a mut Text<384>,
    ) -> &'a str {
        let id = canonical_zone(id);
        let mut city = Text::<128>::default();
        let place = if let Some(region) = zone_location_row("t", id)
            && metazone_reference(meta.name, region) == Some(id)
        {
            self.locale.territory_name(region)
        } else {
            self.locale.city_name(id, &mut city)
        };
        let pattern = self
            .locale
            .location_value("#fallback")
            .expect("CLDR zone fallback pattern");
        write_zone_pattern(buf, pattern, place, name);
        buf.as_str()
    }

    fn zone_name<'a>(
        self,
        date: DateFields,
        letter: u8,
        width: u8,
        buf: &'a mut Text<384>,
    ) -> &'a str {
        let long = width >= 4;
        if letter != b'O' && !date.zone.id.is_empty() {
            let id = if date.zone.utc {
                "Etc/UTC"
            } else {
                date.zone.id
            };
            if matches!(letter, b'v' | b'V') {
                if let Some(name) = self.locale.zone_label("z", id, long, "generic") {
                    return name;
                }
                if let Some(meta) = metazone(id, date.zone.epoch_seconds) {
                    if let Some(name) = self.stable_zone_name(date.zone, id, meta, long) {
                        return name;
                    }
                    if let Some(name) = self.locale.zone_label("m", meta.name, long, "generic") {
                        return if date.zone.partial_location {
                            self.partial_location(id, meta, name, buf)
                        } else {
                            name
                        };
                    }
                }
                if self.write_generic_location(id, buf) {
                    return buf.as_str();
                }
            } else if let Some(name) = self.locale.specific_zone_name(
                id,
                date.zone.epoch_seconds,
                date.zone.offset,
                date.zone.daylight,
                long,
            ) {
                return name;
            }
        }
        let template = self.locale.value("z/gmtFormat").unwrap_or("GMT{0}");
        let (prefix, suffix) = template.split_once("{0}").unwrap();
        buf.write_str(prefix).unwrap();
        // An anonymous zero-offset zone's short or long name is the GMT
        // label itself. Explicit offset fields still include the digits.
        if letter == b'z' && date.zone.id.is_empty() && date.zone.offset == 0 {
            buf.write_str(suffix).unwrap();
            return buf.as_str();
        }
        let min = date.zone.offset.unsigned_abs() / 60;
        let format = self.locale.value("z/hourFormat").unwrap_or("+HH:mm;-HH:mm");
        let (pos, neg) = format.split_once(';').unwrap();
        let format = if date.zone.offset < 0 { neg } else { pos };
        let start = format.find('H').unwrap();
        let tail = format[start..].trim_start_matches('H');
        let split = tail.find('m').unwrap();
        buf.write_str(&format[..start]).unwrap();
        self.digits
            .write_unsigned(u64::from(min / 60), if long { 2 } else { 1 }, buf)
            .unwrap();
        if long || !min.is_multiple_of(60) {
            buf.write_str(&tail[..split]).unwrap();
            self.digits
                .write_unsigned(u64::from(min % 60), 2, buf)
                .unwrap();
        }
        buf.write_str(tail[split..].trim_start_matches('m'))
            .unwrap();
        buf.write_str(suffix).unwrap();
        buf.as_str()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FormatOptions {
    pub locale: DateLocale,
    pub calendar: Calendar,
    pub digits: NumberingSystem,
    pub decimal: &'static str,
    pub cycle: HourCycle,
    pub request: Components,
    pub date_style: Option<Style>,
    pub time_style: Option<Style>,
    pub basic: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DateFields<'a> {
    pub epoch_day: i64,
    pub era: Option<&'static str>,
    pub year: i64,
    pub month: u32,
    pub month_leap: bool,
    pub in_leap_year: bool,
    pub day: u32,
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub nanosecond: u32,
    pub zone: ZoneFields<'a>,
}

impl DateFields<'_> {
    fn clock_at(self, field: Field) -> u32 {
        match field {
            Field::Hour => self.hour,
            Field::Minute => self.hour * 60 + self.minute,
            Field::Second => (self.hour * 60 + self.minute) * 60 + self.second,
            Field::Fraction => self.clock_at(Field::Second) * 1_000 + self.nanosecond / 1_000_000,
            _ => unreachable!(),
        }
    }

    fn same_day(self, other: Self) -> bool {
        (self.era, self.year, self.month, self.month_leap, self.day)
            == (
                other.era,
                other.year,
                other.month,
                other.month_leap,
                other.day,
            )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ZoneFields<'a> {
    pub id: &'a str,
    pub utc: bool,
    pub offset: i32,
    pub daylight: bool,
    pub stable_standard: bool,
    pub partial_location: bool,
    pub epoch_seconds: i64,
}

impl ZoneFields<'_> {
    pub fn reference_differs(self, id: &str, time: i64, offset: i32, daylight: bool) -> bool {
        self.offset != offset
            || zone_daylight(
                metazone(self.id, self.epoch_seconds),
                self.offset,
                self.daylight,
            ) != zone_daylight(metazone(id, time), offset, daylight)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Shared,
    Start,
    End,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Start => "startRange",
            Self::End => "endRange",
        }
    }
}

fn text_width(width: u8) -> Width {
    match width {
        4 => Width::Long,
        5 => Width::Narrow,
        _ => Width::Short,
    }
}

/// A specific name and the interval where the same offset and daylight state use it.
#[derive(Clone, Copy, Debug)]
pub struct SpecificZoneName {
    name: Option<&'static str>,
    span: [i64; 2],
}

impl SpecificZoneName {
    #[inline]
    pub fn name(self) -> Option<&'static str> {
        self.name
    }

    #[inline]
    pub fn covers(self, time: i64) -> bool {
        (self.span[0]..=self.span[1]).contains(&time)
    }
}

#[derive(Clone, Copy)]
struct Metazone {
    name: &'static str,
    offsets: Option<(i32, i32)>,
}

impl Metazone {
    fn daylight(self, offset: i32) -> Option<bool> {
        let (standard, daylight) = self.offsets?;
        if offset == standard {
            Some(false)
        } else if offset == daylight {
            Some(true)
        } else {
            None
        }
    }
}

fn zone_daylight(meta: Option<Metazone>, offset: i32, daylight: bool) -> bool {
    meta.and_then(|meta| meta.daylight(offset))
        .unwrap_or(daylight)
}

fn zone_location_row(kind: &str, id: &str) -> Option<&'static str> {
    let table = LOCATIONS.find("#zones").unwrap();
    let mut key = Text::<132>::default();
    write!(key, "{kind}/{id}").unwrap();
    LOCATIONS.local_value(table, key.as_str())
}

fn canonical_zone(id: &str) -> &str {
    zone_location_row("a", id).unwrap_or(id)
}

fn metazone_reference(name: &str, region: &str) -> Option<&'static str> {
    let table = LOCATIONS.find("#zones").unwrap();
    let mut key = Text::<64>::default();
    write!(key, "m/{name}/{region}").unwrap();
    LOCATIONS.local_value(table, key.as_str()).or_else(|| {
        key.clear();
        write!(key, "m/{name}/001").unwrap();
        LOCATIONS.local_value(table, key.as_str())
    })
}

fn write_zone_pattern(out: &mut impl Write, pattern: &str, location: &str, metazone: &str) {
    for part in pattern.split_inclusive('}') {
        if let Some(prefix) = part.strip_suffix("{0}") {
            write!(out, "{prefix}{location}").unwrap();
        } else if let Some(prefix) = part.strip_suffix("{1}") {
            write!(out, "{prefix}{metazone}").unwrap();
        } else {
            out.write_str(part).unwrap();
        }
    }
}

fn metazone(id: &str, time: i64) -> Option<Metazone> {
    metazone_span(id, time).0
}

fn metazone_span(id: &str, time: i64) -> (Option<Metazone>, [i64; 2]) {
    let table = DateLocale::find("#zones").unwrap();
    let mut gap_start = i64::MIN;
    for i in 0.. {
        let mut key = Text::<128>::default();
        write!(key, "{id}/{i}").unwrap();
        let Some(value) = table.local_value(key.as_str()) else {
            return (None, [gap_start, i64::MAX]);
        };
        let (start, rest) = value.split_once('/').unwrap();
        let (end, rest) = rest.split_once('/').unwrap();
        let start = start.parse::<i64>().unwrap_or(i64::MIN);
        let last = end.parse::<i64>().map_or(i64::MAX, |end| end - 1);
        if time < start {
            return (None, [gap_start, start - 1]);
        }
        if time <= last {
            let (name, offsets) = rest
                .split_once('/')
                .map_or((rest, None), |(name, offsets)| {
                    let (standard, daylight) = offsets.split_once('/').unwrap();
                    (
                        name,
                        Some((standard.parse().unwrap(), daylight.parse().unwrap())),
                    )
                });
            return (Some(Metazone { name, offsets }), [start, last]);
        }
        gap_start = last + 1;
    }
    unreachable!()
}

struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for Text<N> {
    fn default() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }
}

impl<const N: usize> Text<N> {
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap()
    }
    fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> Write for Text<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> DateFields<'static> {
        DateFields {
            epoch_day: Calendar::Iso.date(2024, 3, 17, false).unwrap(),
            year: 2024,
            era: Some("ce"),
            month: 3,
            month_leap: false,
            in_leap_year: true,
            day: 17,
            weekday: 0,
            hour: 22,
            minute: 43,
            second: 20,
            nanosecond: 875_000_000,
            zone: ZoneFields {
                id: "",
                utc: false,
                offset: -5 * 3600 - 30 * 60,
                daylight: false,
                stable_standard: false,
                partial_location: false,
                epoch_seconds: 0,
            },
        }
    }

    #[test]
    fn date_rows_have_sorted_keys_and_valid_strings() {
        assert_eq!(DATES.index.len(), LOCATIONS.index.len());
        for (i, (date, location)) in DATES.index.iter().zip(LOCATIONS.index).enumerate() {
            assert_eq!(DATES.name(date), LOCATIONS.name(location));
            assert_eq!(date[12..], location[12..]);
            let locale = DateLocale(u16::try_from(i).unwrap());
            for table in [&DATES, &LOCATIONS] {
                let rows = table.rows(locale);
                assert!(rows.is_sorted_by_key(|row| table.key(row)));
                for row in rows {
                    table.value(row);
                }
            }
        }
    }

    #[test]
    fn regional_aliases_keep_the_likely_script() {
        let locale = DateLocale::lookup(&Locale::parse("zh-TW").unwrap()).unwrap();
        assert_eq!(locale.name(), "zh-tw");
        assert_eq!(
            locale.calendar_value(Calendar::Roc, "n/G/3/roc"),
            Some("民國")
        );
    }

    #[test]
    fn parent_only_locales_are_not_resolved() {
        let parent_only = DateLocale::find("zh-latn").unwrap();
        assert!(parent_only.parent_only());
        assert_eq!(
            parent_only
                .ancestors()
                .map(DateLocale::name)
                .collect::<Vec<_>>(),
            ["zh-latn", "zh", "root"]
        );
        let request = Locale::parse("zh-Latn").unwrap();
        assert_eq!(DateLocale::lookup(&request).unwrap().name(), "zh");
    }

    #[test]
    fn formats_styles_for_every_covered_locale() {
        for row in DATES.index {
            let name = DATES.name(row);
            if name.starts_with('#') || name == "root" {
                continue;
            }
            let date_locale = DateLocale::find(name).unwrap();
            if date_locale.parent_only() {
                continue;
            }
            let locale = Locale::parse(name).unwrap();
            let digits = NumberingSystem::lookup(locale.numbering_system()).unwrap();
            for (_, cycle) in HourCycle::OPTIONS {
                for (_, style) in Style::OPTIONS {
                    let format = Format::new(
                        FormatOptions {
                            locale: date_locale,
                            calendar: Calendar::Gregorian,
                            digits,
                            decimal: ".",
                            cycle,
                            request: Components::default(),
                            date_style: Some(style),
                            time_style: Some(style),
                            basic: false,
                        },
                        || Ok::<_, std::convert::Infallible>(()),
                    )
                    .unwrap();
                    let mut seen = 0;
                    format
                        .parts(example(), |kind, text, _| {
                            assert!(!text.is_empty(), "{name} {style:?} {kind}");
                            if kind == "year" || kind == "hour" {
                                seen += 1;
                            }
                            Ok::<_, std::convert::Infallible>(())
                        })
                        .unwrap();
                    assert_eq!(seen, 2, "{name} {style:?}");
                }
            }
        }
    }

    #[test]
    fn metazones_follow_historical_intervals_and_aliases() {
        let name = |id, time| metazone(id, time).map(|meta| meta.name);
        assert_eq!(name("Africa/Algiers", 0), Some("Europe_Western"));
        assert_eq!(
            name("Africa/Algiers", 1_710_700_998),
            Some("Europe_Central")
        );
        assert_eq!(name("Asia/Calcutta", 0), name("Asia/Kolkata", 0));
        assert_eq!(name("Africa/Bissau", 0), None);
    }

    #[test]
    fn metazone_gaps_bound_the_interval_without_a_name() {
        let zone = "Africa/Casablanca";
        let gap_start = 1_540_692_000;
        let gap_end = 1_789_866_000;
        assert!(metazone(zone, gap_start - 1).is_some());
        assert!(metazone(zone, gap_end).is_some());
        for time in [gap_start, gap_end - 1] {
            let (meta, span) = metazone_span(zone, time);
            assert!(meta.is_none());
            assert_eq!(span, [gap_start, gap_end - 1]);
        }
    }

    #[test]
    fn interval_uses_the_matching_skeleton_at_a_different_text_width() {
        let mut request = Components::default();
        request.set(Field::Year, Width::Numeric);
        request.set(Field::Month, Width::Long);
        request.set(Field::Day, Width::Numeric);
        let format = Format::new(
            FormatOptions {
                locale: DateLocale::lookup(&Locale::parse("fr").unwrap()).unwrap(),
                calendar: Calendar::Gregorian,
                digits: NumberingSystem::lookup("latn").unwrap(),
                decimal: ",",
                cycle: HourCycle::H23,
                request,
                date_style: None,
                time_style: None,
                basic: false,
            },
            || Ok::<_, std::convert::Infallible>(()),
        )
        .unwrap();
        let start = DateFields {
            month: 9,
            day: 17,
            ..example()
        };
        let end = DateFields { day: 23, ..start };
        let mut text = String::new();
        format
            .range(start, end, |_, value, _| {
                text.push_str(value);
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(text, "17–23 septembre 2024");
    }

    #[test]
    fn fraction_uses_decimal_separator_when_seconds_are_added() {
        let mut request = Components::default();
        request.set(Field::Second, Width::Numeric);
        request.set(Field::Fraction, Width::Numeric);
        request.fraction = 3;
        let format = Format::new(
            FormatOptions {
                locale: DateLocale::lookup(&Locale::parse("fr").unwrap()).unwrap(),
                calendar: Calendar::Gregorian,
                digits: NumberingSystem::lookup("latn").unwrap(),
                decimal: ",",
                cycle: HourCycle::H23,
                request,
                date_style: None,
                time_style: None,
                basic: false,
            },
            || Ok::<_, std::convert::Infallible>(()),
        )
        .unwrap();
        let mut parts = Vec::new();
        format
            .parts(example(), |kind, value, _| {
                parts.push((kind, value.to_owned()));
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            parts,
            [
                ("second", "20".into()),
                ("literal", ",".into()),
                ("fractionalSecond", "875".into())
            ]
        );
    }

    #[test]
    fn skeleton_selection_can_be_interrupted() {
        let mut request = Components::default();
        request.set(Field::Month, Width::Long);
        let mut polls = 0;
        let result = Format::new(
            FormatOptions {
                locale: DateLocale::fallback(),
                calendar: Calendar::Gregorian,
                digits: NumberingSystem::lookup("latn").unwrap(),
                decimal: ".",
                cycle: HourCycle::H12,
                request,
                date_style: None,
                time_style: None,
                basic: false,
            },
            || {
                polls += 1;
                if polls == 5 { Err("stop") } else { Ok(()) }
            },
        );
        assert_eq!(result.unwrap_err(), "stop");
        assert_eq!(polls, 5);
    }
}
