use crate::number::{NumberLocale, Width};
use crate::packed::{table, text};
use crate::plural::Category;

const LOCALES: &[u8] = include_bytes!("../data/relative_time_locales.bin");
const PATTERNS: &[u8] = include_bytes!("../data/relative_time_patterns.bin");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl Unit {
    pub const NAMES: &[(&str, Self)] = &[
        ("second", Self::Second),
        ("minute", Self::Minute),
        ("hour", Self::Hour),
        ("day", Self::Day),
        ("week", Self::Week),
        ("month", Self::Month),
        ("quarter", Self::Quarter),
        ("year", Self::Year),
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RelativeTimePatterns(u16);

impl RelativeTimePatterns {
    pub fn new(locale: NumberLocale) -> Self {
        let name = locale.name();
        let (rows, pool) = table::<6>(LOCALES);
        let i = rows
            .binary_search_by(|row| text(pool, &row[..4]).cmp(name))
            .unwrap();
        Self(u16::from_le_bytes(rows[i][4..6].try_into().unwrap()))
    }

    fn pattern(self, unit: Unit, width: Width, index: usize) -> &'static str {
        let (rows, pool) = table::<4>(PATTERNS);
        let base = usize::from(self.0) * 8 * 3 * 17 + (unit as usize * 3 + width as usize) * 17;
        text(pool, &rows[base + index])
    }

    pub fn relative(self, unit: Unit, width: Width, value: i8) -> Option<&'static str> {
        let index = (value + 2) as usize;
        let pattern = self.pattern(unit, width, index);
        (!pattern.is_empty()).then_some(pattern)
    }

    pub fn numeric(self, unit: Unit, width: Width, past: bool, category: Category) -> &'static str {
        let base = if past { 5 } else { 11 };
        let pattern = self.pattern(unit, width, base + category as usize);
        if pattern.is_empty() {
            self.pattern(unit, width, base + Category::Other as usize)
        } else {
            pattern
        }
    }
}
