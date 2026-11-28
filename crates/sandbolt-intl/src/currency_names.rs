//! Currency names shared by DisplayNames and NumberFormat.

use crate::packed::{read_u32, text};

const DATA: &[u8] = include_bytes!("../data/currency-names.bin");
const NUMBER_ONLY: u16 = 0x8000;

const fn count(at: usize) -> usize {
    u32::from_le_bytes([DATA[at], DATA[at + 1], DATA[at + 2], DATA[at + 3]]) as usize
}

const LOCALE_START: usize = 12 + 3 * count(0);
const ROW_START: usize = LOCALE_START + 12 * count(4);
const POOL_START: usize = ROW_START + 6 * count(8);

fn u16_at(bytes: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([bytes[i], bytes[i + 1]])
}

fn codes() -> &'static [[u8; 3]] {
    DATA[12..LOCALE_START].as_chunks().0
}

fn locales() -> &'static [[u8; 12]] {
    DATA[LOCALE_START..ROW_START].as_chunks().0
}

fn find_code(code: &str) -> Option<u16> {
    let key = <[u8; 3]>::try_from(code.as_bytes()).ok()?;
    codes()
        .binary_search(&key.map(|b| b.to_ascii_uppercase()))
        .ok()
        .map(|i| i as u16)
}

fn name(mut locale: u16, key: u16, include_number_only: bool) -> Option<&'static str> {
    let rows = DATA[ROW_START..POOL_START].as_chunks::<6>().0;
    let pool = &DATA[POOL_START..];
    while locale != u16::MAX {
        let entry = &locales()[usize::from(locale)];
        let start = read_u32(&entry[4..8]) as usize;
        let end = start + usize::from(u16_at(entry, 8));
        let names = &rows[start..end];
        if let Ok(i) = names.binary_search_by_key(&key, |row| u16_at(row, 0) & !NUMBER_ONLY) {
            let row = &names[i];
            if include_number_only || u16_at(row, 0) & NUMBER_ONLY == 0 {
                return Some(text(pool, &row[2..]));
            }
        }
        locale = u16_at(entry, 10);
    }
    None
}

#[cfg(feature = "intl-displaynames")]
pub(crate) fn for_display(locale: u16, code: &str) -> Option<&'static str> {
    name(locale, find_code(code)?, false)
}

#[cfg(feature = "intl-number")]
pub(crate) fn for_number(locale: &str, code: &str) -> Option<&'static str> {
    let pool = &DATA[POOL_START..];
    let locale = locales()
        .binary_search_by(|r| text(pool, &r[..4]).cmp(locale))
        .ok()? as u16;
    name(locale, find_code(code)?, true)
}

// The highest offset bit selects the currency pool instead of the number pool.
#[cfg(feature = "intl-number")]
pub(crate) fn number_text(pool: &'static [u8], mut reference: [u8; 4]) -> &'static str {
    if reference[2] & 0x80 == 0 {
        return text(pool, &reference);
    }
    reference[2] &= 0x7f;
    text(&DATA[POOL_START..], &reference)
}

#[cfg(feature = "intl-displaynames")]
pub(crate) fn display_codes(locale: u16) -> impl Iterator<Item = &'static str> {
    codes().iter().enumerate().filter_map(move |(i, code)| {
        name(locale, i as u16, false)?;
        Some(std::str::from_utf8(code).expect("CLDR currency code"))
    })
}

#[cfg(all(test, feature = "intl-number", feature = "intl-displaynames"))]
mod tests {
    use super::*;

    #[test]
    fn display_skips_currency_names_with_xml_attributes() {
        let pool = &DATA[POOL_START..];
        let locale = locales()
            .binary_search_by(|r| text(pool, &r[..4]).cmp("af"))
            .unwrap() as u16;
        assert_eq!(for_display(locale, "ITL"), None);
        assert_eq!(for_number("af", "ITL"), Some("Italiaanse lier"));
        assert!(!display_codes(locale).any(|code| code == "ITL"));
    }
}
