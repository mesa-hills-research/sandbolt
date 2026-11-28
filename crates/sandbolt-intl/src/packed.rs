use crate::ListPattern;

const LIKELY: &[u8] = include_bytes!("../data/likely.bin");
const LISTS: &[u8] = include_bytes!("../data/lists.bin");

// The header holds the length of the fixed-width rows. A string reference
// holds a byte offset in the pool and its length in the high byte.
pub(crate) fn table<const N: usize>(blob: &'static [u8]) -> (&'static [[u8; N]], &'static [u8]) {
    let length = read_u32(&blob[..4]) as usize;
    let (rows, pool) = blob[4..].split_at(length);
    let (rows, rest) = rows.as_chunks::<N>();
    assert!(rest.is_empty());
    (rows, pool)
}

pub(crate) fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("packed locale table field"))
}

pub(crate) fn text(pool: &'static [u8], reference: &[u8]) -> &'static str {
    let reference = read_u32(reference);
    let offset = (reference & 0x00ff_ffff) as usize;
    let length = (reference >> 24) as usize;
    std::str::from_utf8(&pool[offset..offset + length]).expect("CLDR UTF-8 text")
}

pub(crate) fn likely(key: &str) -> Option<&'static str> {
    let (rows, pool) = table::<8>(LIKELY);
    let i = rows
        .binary_search_by(|row| text(pool, &row[..4]).cmp(key))
        .ok()?;
    Some(text(pool, &rows[i][4..]))
}

pub(crate) fn list_pattern(index: usize) -> ListPattern {
    let (rows, pool) = table::<13>(LISTS);
    let row = &rows[index];
    ListPattern(
        text(pool, &row[..4]),
        text(pool, &row[4..8]),
        text(pool, &row[8..12]),
        row[12] != 0,
    )
}

#[cfg(test)]
mod tests {
    use crate::{ListLocale, Locale, tables};

    use super::*;

    #[test]
    fn generated_tables_have_valid_sorted_keys_and_string_references() {
        let (rows, pool) = table::<8>(LIKELY);
        let mut last = "";
        for row in rows {
            let from = text(pool, &row[..4]);
            let to = text(pool, &row[4..]);
            Locale::parse(from).unwrap_or_else(|_| panic!("{from}"));
            Locale::parse(to).unwrap_or_else(|_| panic!("{to}"));
            assert!(from > last);
            assert_eq!(likely(from), Some(to));
            last = from;
        }
        let (rows, _) = table::<13>(LISTS);
        for i in 0..rows.len() {
            list_pattern(i);
        }
        for &(name, index) in tables::LIST_LOCALES {
            assert!(ListLocale::lookup(&Locale::parse(name).unwrap()).is_some());
            assert!(usize::from(index) * 36 + 35 < rows.len());
        }
    }
}
