use crate::decimal::Rounded;
use crate::number::NumberLocale;
use crate::packed::{table, text};
use crate::{Locale, loop_lookup};

const RULES: &[u8] = include_bytes!("../data/plural_rules.bin");
const RANGES: &[u8] = include_bytes!("../data/plural_ranges.bin");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Category {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Category {
    const ALL: [Self; 6] = [
        Self::Zero,
        Self::One,
        Self::Two,
        Self::Few,
        Self::Many,
        Self::Other,
    ];
    pub fn name(self) -> &'static str {
        ["zero", "one", "two", "few", "many", "other"][self as usize]
    }
    fn decode(byte: u8) -> Self {
        Self::ALL[usize::from(byte - b'0')]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PluralRules {
    row: Option<&'static [u8; 32]>,
    pool: &'static [u8],
    ranges: Option<&'static str>,
}

impl PluralRules {
    pub fn new(locale: NumberLocale, ordinal: bool) -> Self {
        Self::select_rules(locale.data_name(), ordinal)
    }

    fn select_rules(locale: &str, ordinal: bool) -> Self {
        let (rows, pool) = table::<32>(RULES);
        let (ranges, rp) = table::<8>(RANGES);
        let mut row = None;
        let mut range = None;
        // Supplemental plural data has its own CLDR parent component.
        // Its fallback strips subtags even if main data changes script or region.
        let names = std::iter::successors(Some(locale), |name| name.rsplit_once('-').map(|x| x.0));
        for name in names.chain(std::iter::once("root")) {
            row = row.or_else(|| search(rows, pool, name, ordinal));
            range = range.or_else(|| {
                ranges
                    .binary_search_by(|r| text(rp, &r[..4]).cmp(name))
                    .ok()
                    .map(|i| text(rp, &ranges[i][4..]))
            });
        }
        Self {
            row,
            pool,
            ranges: range,
        }
    }

    fn labels(&self) -> &'static str {
        self.row.map_or("5", |r| text(self.pool, &r[4..8]))
    }

    pub fn categories(&self) -> impl Iterator<Item = Category> {
        let labels = self.labels();
        Category::ALL
            .into_iter()
            .filter(move |c| labels.as_bytes().contains(&(b'0' + *c as u8)))
    }

    pub fn select(&self, rounded: &Rounded<'_>, compact_exponent: i64) -> Category {
        let Some(row) = self.row else {
            return Category::Other;
        };
        for (i, category) in self.labels().bytes().map(Category::decode).enumerate() {
            let rule = text(self.pool, &row[(i + 2) * 4..(i + 3) * 4]);
            if rule.is_empty()
                || rule.split('|').any(|group| {
                    group
                        .split('&')
                        .all(|clause| matches(clause, rounded, compact_exponent))
                })
            {
                return category;
            }
        }
        Category::Other
    }

    pub fn range(&self, start: Category, end: Category) -> Category {
        self.ranges.map_or(Category::Other, |range| {
            Category::decode(range.as_bytes()[start as usize * 6 + end as usize])
        })
    }
}

fn search(
    rows: &'static [[u8; 32]],
    pool: &'static [u8],
    name: &str,
    ordinal: bool,
) -> Option<&'static [u8; 32]> {
    let prefix = if ordinal { b'o' } else { b'c' };
    rows.binary_search_by(|r| {
        let key = text(pool, &r[..4]);
        key.as_bytes()[0]
            .cmp(&prefix)
            .then_with(|| key[1..].cmp(name))
    })
    .ok()
    .map(|i| &rows[i])
}

#[derive(Clone, Copy, Debug)]
pub enum PluralLocale {
    Number(NumberLocale),
    Supplemental(&'static str),
}

impl PluralLocale {
    pub fn lookup(locale: &Locale) -> Option<Self> {
        if let Some(locale) = NumberLocale::lookup(locale) {
            return Some(Self::Number(locale));
        }
        if crate::tables::SUBSET_LOCALES.is_some() {
            return None;
        }
        let (rows, pool) = table::<32>(RULES);
        loop_lookup(&locale.base_name().to_ascii_lowercase(), |key| {
            if key == "root" {
                return None;
            }
            let row = search(rows, pool, key, false)?;
            Some(Self::Supplemental(&text(pool, &row[..4])[1..]))
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Number(locale) => locale.name(),
            Self::Supplemental(name) => name,
        }
    }

    pub fn rules(self, ordinal: bool) -> PluralRules {
        match self {
            Self::Number(locale) => PluralRules::new(locale, ordinal),
            Self::Supplemental(name) => PluralRules::select_rules(name, ordinal),
        }
    }

    pub fn number_locale(self) -> NumberLocale {
        match self {
            Self::Number(locale) => locale,
            Self::Supplemental(_) => NumberLocale::fallback(),
        }
    }
}

fn matches(clause: &str, rounded: &Rounded<'_>, compact_exponent: i64) -> bool {
    let operand = clause.as_bytes()[0];
    let (head, ranges) = clause[1..].split_once('=').unwrap();
    let (modulo, negate) = head.strip_suffix('!').map_or((head, false), |n| (n, true));
    let modulus = modulo.parse::<u64>().ok();
    let decimal = rounded.decimal.shifted(compact_exponent);
    let visible = (rounded.fraction_len as i64 - compact_exponent).max(0);
    let trimmed = (1..=visible)
        .rev()
        .find(|i| decimal.digit(-i) != 0)
        .unwrap_or(0);
    let within = match operand {
        b'v' => Some(visible as u64),
        b'w' => Some(trimmed as u64),
        b'c' | b'e' => Some(compact_exponent as u64),
        b'n' if trimmed > 0 => None,
        b'f' | b't' | b'i' | b'n' => {
            let (top, bottom) = match operand {
                b'f' => (-1, -visible),
                b't' => (-1, -trimmed),
                _ => (decimal.magnitude().max(0), 0),
            };
            // The packed moduli are powers of ten. Higher positions cannot change the remainder.
            let top = modulus.map_or(top, |n| top.min(bottom + i64::from(n.ilog10()) - 1));
            let value = if top - bottom >= 19 {
                u64::MAX
            } else {
                (bottom..=top).rev().fold(0_u64, |r, pos| {
                    r.saturating_mul(10)
                        .saturating_add(u64::from(decimal.digit(pos)))
                })
            };
            Some(value)
        }
        _ => unreachable!(),
    };
    let present = within.is_some_and(|n| {
        let n = modulus.map_or(n, |m| n % m);
        ranges.split(',').any(|range| {
            if let Some((start, end)) = range.split_once("..") {
                (start.parse().unwrap()..=end.parse().unwrap()).contains(&n)
            } else {
                n == range.parse::<u64>().unwrap()
            }
        })
    });
    present != negate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Locale;
    use crate::decimal::{DigitOptions, MathematicalValue};

    fn select(locale: &str, ordinal: bool, text: &str, digits: DigitOptions) -> Category {
        let locale = NumberLocale::lookup(&Locale::parse(locale).unwrap()).unwrap();
        let MathematicalValue::Finite(input) = MathematicalValue::parse(text, true) else {
            panic!("{text}");
        };
        let rounded = digits
            .round(&input, &mut || Ok::<_, std::convert::Infallible>(()))
            .unwrap();
        PluralRules::new(locale, ordinal).select(&rounded, 0)
    }

    #[test]
    fn supplemental_rules_inherit_by_locale_subtag() {
        let digits = DigitOptions::default();
        assert_eq!(select("sr-Latn", false, "2", digits), Category::Few);
        assert_eq!(select("pt-AO", false, "0", digits), Category::One);
        assert_eq!(select("pt-PT", false, "0", digits), Category::Other);
        let sr = NumberLocale::lookup(&Locale::parse("sr-Latn").unwrap()).unwrap();
        assert_eq!(
            PluralRules::new(sr, false).range(Category::One, Category::Few),
            Category::Few
        );
    }

    #[test]
    fn preserves_visible_zeroes_and_large_integer_remainders() {
        let digits = DigitOptions::default();
        assert_eq!(select("en", false, "1", digits), Category::One);
        assert_eq!(
            select(
                "en",
                false,
                "1",
                DigitOptions {
                    fraction: Some((1, 3)),
                    ..digits
                }
            ),
            Category::Other
        );
        assert_eq!(select("en", true, "101", digits), Category::One);
        assert_eq!(select("en", true, "111", digits), Category::Other);
        assert_eq!(
            select("ru", false, "1234567890123456789012345678901232", digits),
            Category::Few
        );
        assert_eq!(select("ru", false, "12.32", digits), Category::Other);
    }
}
