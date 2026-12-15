//! Localized names from CLDR 49.

use crate::{Locale, LocaleError, currency_names, display_names_locales::LOCALES, loop_lookup};

const DATA: &[u8] = include_bytes!("../data/display-names.bin");

const fn u32_at(data: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]])
}

fn u16_at(data: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([data[i], data[i + 1]])
}

const KEYS: usize = u32_at(DATA, 0) as usize;
const LOCALE_START: usize = 12 + 4 * KEYS;
const RECORD_START: usize = LOCALE_START + 8 * u32_at(DATA, 4) as usize;
const TEXT_START: usize = RECORD_START + u32_at(DATA, 8) as usize;
const DENSE: u16 = 0x8000;
const MASK_BYTES: usize = KEYS.div_ceil(64) * 10;

fn keys() -> &'static [[u8; 4]] {
    DATA[12..LOCALE_START].as_chunks::<4>().0
}

fn text(pointer: u32) -> &'static str {
    let start = TEXT_START + (pointer & ((1 << 23) - 1)) as usize;
    let len = (pointer >> 23) as usize;
    std::str::from_utf8(&DATA[start..start + len]).expect("CLDR UTF-8")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameType {
    Language,
    Region,
    Script,
    Currency,
    Calendar,
    DateTimeField,
}

impl NameType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Language => "language",
            Self::Region => "region",
            Self::Script => "script",
            Self::Currency => "currency",
            Self::Calendar => "calendar",
            Self::DateTimeField => "dateTimeField",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameStyle {
    Long,
    Short,
    Narrow,
}

impl NameStyle {
    pub fn name(self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Short => "short",
            Self::Narrow => "narrow",
        }
    }
}

fn local_name(rows: &[u8], layout: u16, key: u16) -> Option<&'static str> {
    let count = usize::from(layout & !DENSE);
    if layout & DENSE == 0 {
        let names = rows[..count * 6].as_chunks::<6>().0;
        let i = names
            .binary_search_by_key(&key, |row| u16_at(row, 0))
            .ok()?;
        return Some(text(u32_at(&names[i], 2)));
    }

    let (blocks, names) = rows.split_at(MASK_BYTES);
    let block = &blocks.as_chunks::<10>().0[usize::from(key / 64)];
    let mask = u64::from_le_bytes(block[2..].try_into().unwrap());
    let bit = 1 << (key % 64);
    if mask & bit == 0 {
        return None;
    }
    let rank = usize::from(u16_at(block, 0)) + (mask & (bit - 1)).count_ones() as usize;
    Some(text(u32_at(&names[..count * 4], rank * 4)))
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayLocale(u16);

impl DisplayLocale {
    pub fn lookup(locale: &Locale) -> Option<Self> {
        let key = locale.base_name().to_ascii_lowercase();
        loop_lookup(&key, |key| LOCALES.binary_search_by_key(&key, |r| r.0).ok())
            .map(|i| Self(u16::try_from(i).expect("display locale index")))
    }

    pub fn fallback() -> Self {
        Self(LOCALES.binary_search_by_key(&"en-us", |r| r.0).unwrap() as u16)
    }

    pub fn name(self) -> &'static str {
        LOCALES[usize::from(self.0)].1
    }

    fn data_index(self) -> u16 {
        LOCALES[usize::from(self.0)].2
    }

    fn record(self, kind: u8, width: u8, code: &str) -> Option<&'static str> {
        let key = [kind, width];
        let needle = code.bytes().map(|b| b.to_ascii_lowercase());
        let key_id = keys()
            .binary_search_by(|&entry| {
                let k = text(u32::from_le_bytes(entry)).as_bytes();
                k[..2]
                    .cmp(&key)
                    .then_with(|| k[2..].iter().copied().cmp(needle.clone()))
            })
            .ok()? as u16;
        let mut locale = self.data_index();
        loop {
            let i = LOCALE_START + usize::from(locale) * 8;
            let start = RECORD_START + u32_at(DATA, i) as usize;
            if let Some(name) = local_name(&DATA[start..TEXT_START], u16_at(DATA, i + 4), key_id) {
                return Some(name);
            }
            locale = u16_at(DATA, i + 6);
            if locale == u16::MAX {
                return None;
            }
        }
    }

    fn styled(self, kind: u8, code: &str, style: NameStyle) -> Option<&'static str> {
        let width = match (kind, style) {
            (_, NameStyle::Long) | (b'v', _) => b'0',
            (b'd', NameStyle::Narrow) => b'2',
            _ => b'1',
        };
        (b'0'..=width)
            .rev()
            .find_map(|width| self.record(kind, width, code))
    }

    pub fn name_for(self, kind: NameType, code: &str, style: NameStyle) -> Option<&'static str> {
        let (kind, code) = match kind {
            NameType::Language => (b'l', code),
            NameType::Region => (b'r', code),
            NameType::Script => (b's', code),
            NameType::Currency => return currency_names::for_display(self.data_index(), code),
            NameType::Calendar => (b'a', code),
            NameType::DateTimeField => (b'd', field_code(code)?),
        };
        self.styled(kind, code, style)
    }

    /// Writes a localized language name and its script, region, and variant labels.
    /// Returns false when some required name is missing and code fallback is off.
    pub fn write_language_name<E>(
        self,
        locale: &Locale,
        style: NameStyle,
        dialect: bool,
        fallback: bool,
        mut append: impl FnMut(&str) -> Result<(), E>,
    ) -> Result<bool, E> {
        let mut script = locale.script();
        let mut region = locale.region();
        let language = locale.language();
        let mut base = None;
        if dialect && (script.is_some() || region.is_some()) {
            let mut key = language.to_owned();
            let partial_script = script.filter(|_| region.is_some());
            let partial_region = region.filter(|_| script.is_some());
            for (s, r) in [
                (script, region),
                (partial_script, None),
                (None, partial_region),
            ] {
                if s.is_none() && r.is_none() {
                    continue;
                }
                key.truncate(language.len());
                for part in s.into_iter().chain(r) {
                    key.push('-');
                    key.push_str(part);
                }
                base = self.styled(b'l', &key, style);
                if base.is_some() {
                    if s.is_some() {
                        script = None;
                    }
                    if r.is_some() {
                        region = None;
                    }
                    break;
                }
            }
        }
        let base = base.or_else(|| self.styled(b'l', language, style));
        let Some(base) = base.or(fallback.then_some(language)) else {
            return Ok(false);
        };
        let mut qualifiers = script
            .into_iter()
            .map(|s| (b's', s))
            .chain(region.into_iter().map(|s| (b'r', s)))
            .chain(locale.variants().map(|s| (b'v', s)))
            .peekable();
        let localize = |(kind, code)| self.styled(kind, code, style).or(fallback.then_some(code));
        if !fallback && qualifiers.clone().any(|part| localize(part).is_none()) {
            return Ok(false);
        }
        let pattern = self
            .record(b'p', b'0', "locale")
            .expect("locale display pattern");
        let (open, close) = pattern[3..]
            .split_once("{1}")
            .expect("locale display pattern");
        let parentheses = if open.contains('（') {
            ('（', '）', "［", "］")
        } else {
            ('(', ')', "[", "]")
        };
        write_nested(base, parentheses, &mut append)?;
        if qualifiers.peek().is_none() {
            return Ok(true);
        }
        let separator = self
            .record(b'p', b'0', "separator")
            .expect("locale separator");
        let joiner = &separator[3..separator.len() - 3];
        append(open)?;
        for (i, part) in qualifiers.enumerate() {
            if i != 0 {
                append(joiner)?;
            }
            write_nested(localize(part).unwrap(), parentheses, &mut append)?;
        }
        append(close)?;
        Ok(true)
    }
}

fn write_nested<E>(
    mut name: &str,
    (open, close, new_open, new_close): (char, char, &str, &str),
    append: &mut impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    while let Some(i) = name.find([open, close]) {
        append(&name[..i])?;
        let bracket = name[i..].chars().next().unwrap();
        append(if bracket == open { new_open } else { new_close })?;
        name = &name[i + bracket.len_utf8()..];
    }
    append(name)
}

pub fn currency_codes() -> impl Iterator<Item = &'static str> {
    currency_names::display_codes(DisplayLocale::fallback().data_index())
}

pub fn canonical_language(code: &str) -> Result<Locale, LocaleError> {
    Locale::parse_base(code)
}

fn field_code(code: &str) -> Option<&str> {
    Some(match code {
        "era" | "year" | "quarter" | "month" | "weekday" | "day" | "hour" | "minute" | "second" => {
            code
        }
        "dayPeriod" => "dayperiod",
        "weekOfYear" => "week",
        "timeZoneName" => "zone",
        _ => return None,
    })
}

/// Validates and regularizes a name code other than a language tag.
pub fn canonical_code(kind: NameType, code: &mut str) -> bool {
    let alpha = |len| code.len() == len && code.bytes().all(|b| b.is_ascii_alphabetic());
    match kind {
        NameType::Region if code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()) => true,
        NameType::Region if alpha(2) => {
            code.make_ascii_uppercase();
            true
        }
        NameType::Currency if alpha(3) => {
            code.make_ascii_uppercase();
            true
        }
        NameType::Script if alpha(4) => {
            code[..1].make_ascii_uppercase();
            code[1..].make_ascii_lowercase();
            true
        }
        NameType::Calendar
            if code.split('-').all(|p| {
                (3..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric())
            }) =>
        {
            code.make_ascii_lowercase();
            true
        }
        NameType::DateTimeField => field_code(code).is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_names_can_absorb_only_one_qualifier() {
        let af = DisplayLocale::lookup(&Locale::parse("af").unwrap()).unwrap();
        let mut name = String::new();
        let found = af
            .write_language_name(
                &Locale::parse("nl-Latn-BE").unwrap(),
                NameStyle::Long,
                true,
                true,
                |part| {
                    name.push_str(part);
                    Ok::<_, std::convert::Infallible>(())
                },
            )
            .unwrap();
        assert!(found);
        assert_eq!(name, "Vlaams (Latyn)");
    }

    #[test]
    fn display_names_replace_brackets_in_a_complete_dialect_name() {
        let af = DisplayLocale::lookup(&Locale::parse("af").unwrap()).unwrap();
        let mut name = String::new();
        assert!(
            af.write_language_name(
                &Locale::parse("hi-Latn").unwrap(),
                NameStyle::Long,
                true,
                true,
                |part| {
                    name.push_str(part);
                    Ok::<_, std::convert::Infallible>(())
                },
            )
            .unwrap()
        );
        assert_eq!(name, "Hindi [Latynse alfabet]");
    }

    #[test]
    fn sparse_names_override_dense_parent_names() {
        let en_gb = DisplayLocale::lookup(&Locale::parse("en-GB").unwrap()).unwrap();
        assert_eq!(
            en_gb.name_for(NameType::Language, "ff", NameStyle::Long),
            Some("Fulah")
        );
        assert_eq!(
            en_gb.name_for(NameType::Region, "US", NameStyle::Long),
            Some("United States")
        );
        assert_eq!(
            en_gb.name_for(NameType::Region, "QQ", NameStyle::Long),
            None
        );
    }
}
