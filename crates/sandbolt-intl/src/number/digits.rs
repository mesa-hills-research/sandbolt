use std::fmt;

use crate::packed::{table, text};
use crate::{Locale, loop_lookup};

#[cfg_attr(not(feature = "intl-number"), allow(dead_code, unreachable_pub))]
#[path = "generated.rs"]
pub(crate) mod generated;
use generated::{NUMBER_LOCALES, SYSTEMS};

const LAYOUTS: &[u8] = include_bytes!("../../data/number_layouts.bin");

type LocaleRow = (
    &'static str,
    &'static str,
    u8,
    &'static [&'static str],
    &'static [(u8, u16)],
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NumberingSystem(u8);

impl NumberingSystem {
    pub fn lookup(name: &str) -> Option<Self> {
        SYSTEMS
            .binary_search_by_key(&name, |row| row.0)
            .ok()
            .map(|i| Self(i as u8))
    }

    pub fn name(self) -> &'static str {
        SYSTEMS[usize::from(self.0)].0
    }

    pub fn digit(self, digit: u8) -> char {
        SYSTEMS[usize::from(self.0)].1[usize::from(digit)]
    }

    pub fn write_unsigned(
        self,
        mut value: u64,
        min_width: u8,
        out: &mut impl fmt::Write,
    ) -> fmt::Result {
        let mut digits = [0; 20];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        for _ in digits.len() - start..usize::from(min_width) {
            out.write_char(self.digit(0))?;
        }
        for &digit in &digits[start..] {
            out.write_char(self.digit(digit))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NumberLocale(u16);

impl NumberLocale {
    pub fn lookup(locale: &Locale) -> Option<Self> {
        lookup_locale(locale).map(|i| Self(i as u16))
    }

    pub fn fallback() -> Self {
        Self(fallback_locale() as u16)
    }

    pub fn name(self) -> &'static str {
        NUMBER_LOCALES[usize::from(self.0)].1
    }

    pub fn data_name(self) -> &'static str {
        NUMBER_LOCALES[usize::from(self.0)].3[0]
    }

    pub fn numbering_system(self) -> NumberingSystem {
        locale_numbering_system(usize::from(self.0))
    }

    pub fn decimal_separator(self, system: NumberingSystem) -> &'static str {
        self.layout(system).get(0)
    }

    #[cfg(feature = "intl-number")]
    pub(crate) fn parents(self) -> impl Iterator<Item = &'static str> {
        NUMBER_LOCALES[usize::from(self.0)].3.iter().copied()
    }

    pub(crate) fn layout(self, system: NumberingSystem) -> Layout {
        let overrides = NUMBER_LOCALES[usize::from(self.0)].4;
        let row = |system: NumberingSystem| {
            overrides
                .binary_search_by_key(&system.0, |r| r.0)
                .ok()
                .map(|i| overrides[i].1)
        };
        Layout::new(
            row(system).unwrap_or_else(|| row(NumberingSystem::lookup("latn").unwrap()).unwrap()),
        )
    }
}

fn lookup_locale(locale: &Locale) -> Option<usize> {
    loop_lookup(&locale.base_name().to_ascii_lowercase(), |key| {
        if key == "root" {
            return None;
        }
        NUMBER_LOCALES.binary_search_by_key(&key, |r| r.0).ok()
    })
}

fn fallback_locale() -> usize {
    lookup_locale(&Locale::parse("en-US").unwrap()).unwrap()
}

fn locale_numbering_system(index: usize) -> NumberingSystem {
    NumberingSystem(NUMBER_LOCALES[index].2)
}

pub(crate) struct Layout {
    row: &'static [u8; 105],
    pool: &'static [u8],
}

impl Layout {
    fn new(id: u16) -> Self {
        let (rows, pool) = table::<105>(LAYOUTS);
        Self {
            row: &rows[usize::from(id)],
            pool,
        }
    }
    pub(crate) fn get(&self, field: usize) -> &'static str {
        text(self.pool, &self.row[field * 4..][..4])
    }
    #[cfg(feature = "intl-number")]
    pub(crate) fn grouping(&self, currency: bool) -> (usize, usize, usize) {
        let i = if currency { 103 } else { 100 };
        (
            usize::from(self.row[i]),
            usize::from(self.row[i + 1]),
            usize::from(self.row[102]),
        )
    }
}
