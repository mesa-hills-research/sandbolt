//! Locale identifiers and locale data for Sandbolt.

#![deny(unsafe_code)]
#![cfg(feature = "_intl")]

#[cfg(any(feature = "intl-calendars", feature = "intl-datetime"))]
pub mod calendar;
#[cfg(feature = "intl-collator")]
pub mod collation;
#[cfg(any(feature = "intl-number", feature = "intl-displaynames"))]
mod currency_names;
#[cfg(feature = "intl-datetime")]
pub mod datetime;
#[cfg(feature = "intl-number")]
pub mod decimal;
#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
#[path = "number/digits.rs"]
mod digits;
#[cfg(feature = "intl-displaynames")]
pub mod display_names;
#[cfg(feature = "intl-displaynames")]
mod display_names_locales;
#[cfg(feature = "intl-number")]
pub mod duration;
#[cfg(feature = "intl-segmenter")]
pub mod greek_case;
mod locale;
#[cfg(feature = "intl-number")]
pub mod number;
mod packed;
#[cfg(feature = "intl-number")]
pub mod plural;
#[cfg(feature = "intl-number")]
pub mod relative_time;
#[cfg(feature = "intl-segmenter")]
pub mod segment;
mod tables;

use std::fmt;

#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
pub use digits::{NumberLocale, NumberingSystem, generated::SUPPORTED_NUMBERING_SYSTEMS};
pub use locale::Locale;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocaleError;

impl fmt::Display for LocaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid locale identifier")
    }
}

impl std::error::Error for LocaleError {}

fn lookup<T: Copy>(table: &[(&str, T)], key: &str) -> Option<T> {
    table
        .binary_search_by_key(&key, |r| r.0)
        .ok()
        .map(|i| table[i].1)
}

fn lookup_prefix<T: Copy>(table: &[(&'static str, T)], mut key: &str) -> Option<(&'static str, T)> {
    loop {
        if let Ok(i) = table.binary_search_by_key(&key, |r| r.0) {
            return Some(table[i]);
        }
        key = key.rsplit_once('-')?.0;
    }
}

#[cfg(feature = "intl-segmenter")]
pub fn segmenter_locale(locale: &Locale) -> Option<&'static str> {
    match tables::SUBSET_LOCALES {
        Some(locales) => {
            lookup_prefix(locales, &locale.base_name().to_ascii_lowercase()).map(|(_, name)| name)
        }
        None => {
            let alias = if locale.region().is_some() {
                lookup_prefix(
                    tables::SEGMENTER_REGION_ALIASES,
                    &locale.base_name().to_ascii_lowercase(),
                )
            } else {
                None
            };
            alias
                .map(|(_, name)| name)
                .or_else(|| segment::lookup_locale(locale))
        }
    }
}

/// Converts the locale names used in Unix environment variables to locale tags.
/// `None` selects the engine's English fallback.
pub fn posix_locale(name: &str) -> Option<Locale> {
    let (base, modifier) = name.split_once('@').unwrap_or((name, ""));
    let base = base.split('.').next()?;
    if base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    let mut locale = Locale::parse(&base.replace('_', "-")).ok()?;
    match modifier {
        "latin" => locale.set_script("Latn").ok()?,
        "cyrillic" => locale.set_script("Cyrl").ok()?,
        _ => {}
    }
    Some(locale)
}

/// A formatter's locale index and data index. The locale name has no extensions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListLocale(u16);

impl ListLocale {
    pub fn lookup(locale: &Locale) -> Option<Self> {
        let key = locale.base_name().to_ascii_lowercase();
        loop_lookup(&key, |key| {
            tables::LIST_LOCALES
                .binary_search_by_key(&key, |r| r.0)
                .ok()
        })
        .map(|i| Self(u16::try_from(i).expect("list locale index")))
    }

    pub fn fallback() -> Self {
        Self::lookup(&Locale::parse("en-US").unwrap()).expect("en-US list patterns")
    }

    #[cfg(feature = "intl-number")]
    pub fn for_number(locale: NumberLocale) -> Self {
        // In a subset, the resolved tag carries the data locale's list patterns.
        let name = if tables::SUBSET_LOCALES.is_some() {
            locale.name()
        } else {
            locale.data_name()
        };
        Self::lookup(&Locale::parse(name).unwrap()).unwrap_or_else(Self::fallback)
    }

    pub fn name(self) -> &'static str {
        tables::LIST_LOCALES[usize::from(self.0)].0
    }

    pub fn pattern(self, kind: ListType, style: ListStyle, part: ListPart) -> ListPattern {
        let (_, data) = tables::LIST_LOCALES[usize::from(self.0)];
        let index = (kind as usize * 3 + style as usize) * 4 + part as usize;
        packed::list_pattern(usize::from(data) * 36 + index)
    }
}

/// Looks for a base locale by removing the least significant subtags one at
/// a time.
pub fn loop_lookup<T>(mut key: &str, mut find: impl FnMut(&str) -> Option<T>) -> Option<T> {
    loop {
        if let Some(found) = find(key) {
            return Some(found);
        }
        key = key.rsplit_once('-')?.0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListType {
    Conjunction,
    Disjunction,
    Unit,
}

impl ListType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Conjunction => "conjunction",
            Self::Disjunction => "disjunction",
            Self::Unit => "unit",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListStyle {
    Long,
    Short,
    Narrow,
}

impl ListStyle {
    pub fn name(self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Short => "short",
            Self::Narrow => "narrow",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListPart {
    Pair,
    Start,
    Middle,
    End,
}

/// Literals before, between, and after the two arguments. The last field says
/// whether the second argument comes first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListPattern(
    pub &'static str,
    pub &'static str,
    pub &'static str,
    pub bool,
);

impl ListPattern {
    pub fn for_following(self, locale: ListLocale, units: impl Iterator<Item = u16>) -> Self {
        let name = locale.name();
        let language = name.split('-').next().unwrap();
        let mut units = units;
        let mut chars = (&mut units).map(|u| u8::try_from(u).map_or(0, |u| u.to_ascii_lowercase()));
        if language == "es" && self.1 == " y " {
            let a = chars.next();
            let b = chars.next();
            let c = chars.next();
            if a == Some(b'i')
                || a == Some(b'h') && b == Some(b'i') && !matches!(c, Some(b'a' | b'e'))
            {
                return Self(self.0, " e ", self.2, self.3);
            }
        } else if language == "es" && self.1.ends_with(" o ") {
            let a = chars.next();
            let b = chars.next();
            let c = chars.next();
            if matches!(a, Some(b'o' | b'8'))
                || a == Some(b'h') && b == Some(b'o')
                || [a, b] == [Some(b'1'), Some(b'1')] && matches!(c, None | Some(b' '))
            {
                let join = if self.1.starts_with(',') {
                    ", u "
                } else {
                    " u "
                };
                return Self(self.0, join, self.2, self.3);
            }
        } else if language == "he" && self.1.ends_with(" ו") {
            // Hebrew joins the conjunction to a Hebrew word and hyphenates
            // it before a word in another script.
            if units
                .next()
                .is_some_and(|u| !(0x0590..=0x05ff).contains(&u) && !(0xfb1d..=0xfb4f).contains(&u))
            {
                return Self(
                    self.0,
                    if self.1.starts_with(',') {
                        ", ו-"
                    } else {
                        " ו-"
                    },
                    self.2,
                    self.3,
                );
            }
        }
        self
    }
}

impl Locale {
    pub fn calendars(&self) -> impl Iterator<Item = &str> {
        let keyword = self.keyword("ca");
        let defaults = if keyword.is_some() {
            &[]
        } else {
            let region =
                self.effective_region(|region| lookup(tables::CALENDARS, region).is_some());
            lookup(tables::CALENDARS, &region).unwrap_or(&["gregory"])
        };
        keyword.into_iter().chain(defaults.iter().copied())
    }

    pub fn hour_cycles(&self) -> impl Iterator<Item = &str> {
        let keyword = self.keyword("hc");
        let defaults = if keyword.is_some() {
            &[]
        } else {
            let region = self.effective_region(|region| lookup(tables::HOURS, region).is_some());
            let key = format!("{}-{region}", self.language());
            lookup(tables::HOURS, &key)
                .or_else(|| lookup(tables::HOURS, &region))
                .or_else(|| lookup(tables::HOURS, "001"))
                .unwrap()
        };
        keyword.into_iter().chain(defaults.iter().copied())
    }

    pub fn numbering_system(&self) -> &str {
        if let Some(value) = self.keyword("nu") {
            return value;
        }
        let key = self.base_name().to_ascii_lowercase();
        lookup_prefix(tables::NUMBERING, &key).map_or("latn", |r| r.1)
    }

    pub fn collations(&self) -> impl Iterator<Item = &str> {
        #[cfg(feature = "intl-collator")]
        let values = match self.keyword("co") {
            Some(value) => vec![value],
            None => collation::CollationLocale::lookup(self).map_or_else(
                || vec!["emoji", "eor"],
                |locale| locale.sort_collations().collect(),
            ),
        };
        #[cfg(not(feature = "intl-collator"))]
        let values = Vec::new();
        values.into_iter()
    }

    pub fn direction(&self) -> Option<&'static str> {
        let mut copy;
        let script = if let Some(script) = self.script() {
            script
        } else {
            copy = self.clone();
            copy.maximize();
            copy.script()?
        };
        match lookup(tables::SCRIPT_DIRECTIONS, &script.to_ascii_lowercase()) {
            Some("yes") => Some("rtl"),
            Some("no") => Some("ltr"),
            _ => None,
        }
    }

    pub fn time_zones(&self) -> Option<&'static [&'static str]> {
        let region = self.region()?.to_ascii_lowercase();
        Some(lookup(tables::ZONES, &region).unwrap_or_default())
    }

    fn week_region(&self) -> String {
        self.effective_region(|region| {
            [tables::FIRSTDAY, tables::WEEKENDSTART, tables::WEEKENDEND]
                .into_iter()
                .any(|table| lookup(table, region).is_some())
        })
    }

    fn first_day_of_week(&self, region: &str) -> u8 {
        self.keyword("fw")
            .and_then(|s| {
                ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
                    .iter()
                    .position(|&v| v == s)
                    .map(|i| i as u8 + 1)
            })
            .unwrap_or_else(|| self.week_data(tables::FIRSTDAY, region))
    }

    fn week_data(&self, table: &[(&str, u8)], region: &str) -> u8 {
        lookup(table, region)
            .or_else(|| lookup(table, "001"))
            .unwrap()
    }

    #[cfg(feature = "intl-datetime")]
    fn week_rules(&self) -> (u8, u8) {
        let region = self.week_region();
        (
            self.first_day_of_week(&region),
            self.week_data(tables::MINDAYS, &region),
        )
    }

    pub fn week(&self) -> (u8, impl Iterator<Item = u8>) {
        let region = self.week_region();
        let first = self.first_day_of_week(&region);
        let start = self.week_data(tables::WEEKENDSTART, &region);
        let end = self.week_data(tables::WEEKENDEND, &region);
        let weekend = (1..=7).filter(move |day| {
            if start <= end {
                (start..=end).contains(day)
            } else {
                *day >= start || *day <= end
            }
        });
        (first, weekend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_language_and_extension_aliases() {
        for (tag, expected) in [
            ("sh-Cyrl-SU", "sr-Cyrl-RU"),
            ("und-Armn-SU", "und-Armn-AM"),
            ("sgn-Latn-GR", "gss-Latn"),
            ("hy-arevela", "hy"),
            ("ja-Latn-hepburn-heploc", "ja-Latn-alalc97"),
            (
                "EN-u-NU-LATN-KN-TRUE-CA-ISLAMICC",
                "en-u-ca-islamic-civil-kn-nu-latn",
            ),
            (
                "de-t-IW-m0-names-x-PRIVATE",
                "de-t-he-m0-prprname-x-private",
            ),
        ] {
            assert_eq!(Locale::parse(tag).unwrap().to_string(), expected);
        }
        for tag in [
            "x-private",
            "en-ca-CA",
            "en-oxendict-OXENDICT",
            "en-t-m0",
            "en-u-77",
            "en-u-aa-u-bb",
        ] {
            assert_eq!(Locale::parse(tag), Err(LocaleError), "{tag}");
        }
    }

    #[test]
    fn canonicalization_rechecks_compound_aliases_after_subtag_replacement() {
        for (tag, want) in [
            ("hye-arevmda", "hyw"),
            ("aar-Adlm-AC-fonipa-saaho", "ssy-Adlm-AC-fonipa"),
            ("sgn-Latn-276-fonipa", "gsg-Latn-fonipa"),
            ("cmn-guoyu-hakka-xiang", "hak"),
        ] {
            assert_eq!(Locale::parse(tag).unwrap().to_string(), want, "{tag}");
        }
    }

    #[test]
    fn maximizes_and_minimizes_without_losing_extensions() {
        let mut locale = Locale::parse("und-419-u-kn-x-abc").unwrap();
        locale.maximize();
        assert_eq!(locale.to_string(), "es-Latn-419-u-kn-x-abc");
        locale.minimize();
        assert_eq!(locale.to_string(), "es-419-u-kn-x-abc");
        let mut locale = Locale::parse("abcdefgh").unwrap();
        locale.maximize();
        assert_eq!(locale.to_string(), "abcdefgh");
    }

    #[test]
    fn likely_subtags_prefer_script_over_region() {
        for (tag, maximal, minimal) in [
            ("und-Adlm-BF", "ff-Adlm-BF", "ff-Adlm-BF"),
            ("und-Arab-IL", "ar-Arab-IL", "ar-IL"),
        ] {
            let mut locale = Locale::parse(tag).unwrap();
            locale.maximize();
            assert_eq!(locale.to_string(), maximal);
            locale.minimize();
            assert_eq!(locale.to_string(), minimal);
        }
    }

    #[test]
    fn regional_time_zones_follow_cldr_region_attributes() {
        for (tag, expected) in [
            ("und-CW", &["America/Curacao"][..]),
            ("und-FI", &["Europe/Helsinki"]),
            ("und-GM", &["Africa/Banjul"]),
            ("und-IL", &["Asia/Jerusalem"]),
            ("und-PS", &["Asia/Gaza", "Asia/Hebron"]),
        ] {
            assert_eq!(
                Locale::parse(tag).unwrap().time_zones(),
                Some(expected),
                "{tag}"
            );
        }
    }

    #[test]
    fn time_zone_lists_distinguish_an_empty_region_from_no_region() {
        assert_eq!(Locale::parse("en-001").unwrap().time_zones(), Some(&[][..]));
        assert_eq!(Locale::parse("en-u-rg-uszzzz").unwrap().time_zones(), None);
    }

    #[test]
    fn region_overrides_need_data_for_the_service() {
        let th = Locale::parse("th-TH-u-rg-uszzzz").unwrap();
        let us = Locale::parse("en-US-u-rg-zzzzzz").unwrap();
        let af = Locale::parse("en-AF-u-rg-zzzzzz").unwrap();
        let (first, weekend) = af.week();
        assert_eq!(
            (
                th.calendars().collect::<Vec<_>>(),
                us.hour_cycles().next(),
                first,
                weekend.collect::<Vec<_>>(),
            ),
            (vec!["buddhist", "gregory"], Some("h12"), 6, vec![4, 5]),
        );
    }

    #[test]
    fn matches_covered_locales_and_inherits_list_patterns() {
        let locale = ListLocale::lookup(&Locale::parse("es-MX-u-kn").unwrap()).unwrap();
        assert_eq!(locale.name(), "es-mx");
        let pattern = locale.pattern(ListType::Conjunction, ListStyle::Long, ListPart::End);
        assert_eq!(pattern.1, " y ");
        assert_eq!(
            pattern.for_following(locale, "higos".encode_utf16()).1,
            " e "
        );
        assert_eq!(
            pattern.for_following(locale, "hielo".encode_utf16()).1,
            " y "
        );
        assert!(ListLocale::lookup(&Locale::parse("qfz").unwrap()).is_none());
    }

    #[test]
    fn reads_posix_locales() {
        assert!(posix_locale("C.UTF-8").is_none());
        assert_eq!(
            posix_locale("sr_RS.UTF-8@latin").unwrap().to_string(),
            "sr-Latn-RS"
        );
    }
}
