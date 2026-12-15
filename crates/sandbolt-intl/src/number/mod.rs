//! Positional digits, number patterns, and formatting from CLDR.

use crate::currency_names;
use crate::decimal::{DigitOptions, MathematicalValue, Rounded};
use crate::digits::Layout;
use crate::digits::generated::{CURRENCY_FRACTIONS, NAME_LOCALES};
use crate::packed::{table, text};
use crate::plural::{Category, PluralRules};

pub use crate::digits::generated::{
    SUPPORTED_CURRENCIES, SUPPORTED_NUMBERING_SYSTEMS, SUPPORTED_UNITS,
};
pub use crate::digits::{NumberLocale, NumberingSystem};

const NAMES: &[u8] = include_bytes!("../../data/number_names.bin");
const NAME_KEYS: &[u8] = include_bytes!("../../data/number_name_keys.bin");
const COMPACT: &[u8] = include_bytes!("../../data/number_compact.bin");

const VALUE: char = '\x01';
const PLUS: char = '\x02';
const MINUS: char = '\x03';
const PERCENT: char = '\x04';
const CURRENCY: char = '\x05';
const ANNOTATION: char = '\x06';
const LITERAL: char = '\x07';
const SECOND: char = '\x08';

impl NumberLocale {
    fn name_field(self, name: &str, field: &str) -> Option<&'static str> {
        self.parents()
            .find_map(|locale| named(locale, &[name, "|", field]))
    }

    fn unit_field(self, unit: &str, width: Width, field: &str) -> Option<&'static str> {
        self.unit_pattern(unit, None, width, field)
    }

    fn unit_pattern(
        self,
        unit: &str,
        per: Option<&str>,
        width: Width,
        field: &str,
    ) -> Option<&'static str> {
        let (separator, denominator) = per.map_or(("", ""), |per| ("-per-", per));
        for locale in self.parents() {
            if let Some(name) = named(
                locale,
                &[
                    width.initial(),
                    "|",
                    unit,
                    separator,
                    denominator,
                    "|",
                    field,
                ],
            ) {
                return Some(name);
            }
            if let Some(alias) = named(locale, &[width.initial(), "|"]) {
                let width = if alias == "s" {
                    Width::Short
                } else {
                    Width::Long
                };
                return self.unit_pattern(unit, per, width, field);
            }
        }
        None
    }

    fn compact(
        self,
        system: NumberingSystem,
        width: Width,
        magnitude: i64,
        category: &str,
    ) -> Option<(i64, &'static str)> {
        if magnitude < 1 {
            return None;
        }
        let (rows, pool) = table::<9>(COMPACT);
        let magnitude = magnitude.min(14) as u8;
        let mag = [b'0' + magnitude / 10, b'0' + magnitude % 10];
        let mag = std::str::from_utf8(&mag).unwrap();
        let system = system.name();
        let get = |system, locale| {
            let key = [
                locale,
                "|",
                system,
                "|",
                width.initial(),
                "|",
                mag,
                "|",
                category,
            ];
            rows.binary_search_by(|r| compare_key(text(pool, &r[..4]), &key))
                .ok()
                .map(|i| {
                    let row = &rows[i];
                    (i64::from(row[8]), text(pool, &row[4..8]))
                })
        };
        self.parents()
            .find_map(|locale| get(system, locale))
            .or_else(|| {
                (system != "latn")
                    .then(|| self.parents().find_map(|locale| get("latn", locale)))
                    .flatten()
            })
            .or_else(|| {
                (width == Width::Long)
                    .then(|| {
                        self.compact(
                            NumberingSystem::lookup(system).unwrap(),
                            Width::Short,
                            i64::from(magnitude),
                            category,
                        )
                    })
                    .flatten()
            })
    }
}

fn compare_key(candidate: &str, key: &[&str]) -> std::cmp::Ordering {
    candidate.bytes().cmp(key.iter().flat_map(|s| s.bytes()))
}

fn named(locale: &str, key: &[&str]) -> Option<&'static str> {
    let locale = NAME_LOCALES.binary_search(&locale).ok()? as u16;
    let (keys, pool) = table::<4>(NAME_KEYS);
    let key = keys
        .binary_search_by(|r| compare_key(text(pool, r), key))
        .ok()? as u16;
    let (rows, pool) = table::<8>(NAMES);
    rows.binary_search_by_key(&(locale, key), |row| {
        (
            u16::from_le_bytes([row[0], row[1]]),
            u16::from_le_bytes([row[2], row[3]]),
        )
    })
    .ok()
    .map(|i| {
        let [.., a, b, c, d] = rows[i];
        currency_names::number_text(pool, [a, b, c, d])
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Width {
    Long,
    Short,
    Narrow,
}
impl Width {
    pub const NAMES: &[(&str, Self)] = &[
        ("long", Self::Long),
        ("short", Self::Short),
        ("narrow", Self::Narrow),
    ];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
    fn initial(self) -> &'static str {
        &self.name()[..1]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignDisplay {
    Auto,
    Never,
    Always,
    ExceptZero,
    Negative,
}
impl SignDisplay {
    pub const NAMES: &[(&str, Self)] = &[
        ("auto", Self::Auto),
        ("never", Self::Never),
        ("always", Self::Always),
        ("exceptZero", Self::ExceptZero),
        ("negative", Self::Negative),
    ];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Grouping {
    Auto,
    Always,
    Min2,
    Never,
}
impl Grouping {
    pub const NAMES: &[(&str, Self)] = &[
        ("auto", Self::Auto),
        ("always", Self::Always),
        ("min2", Self::Min2),
    ];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Notation {
    Standard,
    Scientific,
    Engineering,
    Compact,
}
impl Notation {
    pub const NAMES: &[(&str, Self)] = &[
        ("standard", Self::Standard),
        ("scientific", Self::Scientific),
        ("engineering", Self::Engineering),
        ("compact", Self::Compact),
    ];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurrencyDisplay {
    Code,
    Symbol,
    NarrowSymbol,
    Name,
}
impl CurrencyDisplay {
    pub const NAMES: &[(&str, Self)] = &[
        ("code", Self::Code),
        ("symbol", Self::Symbol),
        ("narrowSymbol", Self::NarrowSymbol),
        ("name", Self::Name),
    ];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Unit {
    numerator: &'static str,
    denominator: Option<&'static str>,
}
impl Unit {
    pub fn parse(name: &str) -> Option<Self> {
        let simple = |name: &str| {
            SUPPORTED_UNITS
                .binary_search(&name)
                .ok()
                .map(|i| SUPPORTED_UNITS[i])
        };
        if let Some((a, b)) = name.split_once("-per-") {
            Some(Self {
                numerator: simple(a)?,
                denominator: Some(simple(b)?),
            })
        } else {
            Some(Self {
                numerator: simple(name)?,
                denominator: None,
            })
        }
    }
    pub fn write_name(self, out: &mut String) {
        out.push_str(self.numerator);
        if let Some(b) = self.denominator {
            out.push_str("-per-");
            out.push_str(b);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Style {
    Decimal,
    Percent,
    Currency {
        code: [u8; 3],
        display: CurrencyDisplay,
        accounting: bool,
    },
    Unit {
        unit: Unit,
        width: Width,
    },
}
impl Style {
    pub fn name(self) -> &'static str {
        match self {
            Self::Decimal => "decimal",
            Self::Percent => "percent",
            Self::Currency { .. } => "currency",
            Self::Unit { .. } => "unit",
        }
    }
}

pub fn currency_digits(code: &[u8; 3]) -> u8 {
    let code = std::str::from_utf8(code).unwrap();
    crate::lookup(CURRENCY_FRACTIONS, code).unwrap_or(2)
}

#[derive(Clone, Copy, Debug)]
pub struct NumberFormat {
    pub locale: NumberLocale,
    pub system: NumberingSystem,
    pub style: Style,
    pub notation: Notation,
    pub digits: DigitOptions,
    pub sign: SignDisplay,
    pub grouping: Grouping,
    pub compact_display: Width,
}

#[derive(Clone, Copy, Debug)]
pub enum RangeLayer {
    Number,
    Exponent,
    Affix,
    Unit,
}

pub trait Sink {
    type Error;
    fn part(&mut self, kind: &'static str, value: &str) -> Result<(), Self::Error>;
    fn poll(&mut self) -> Result<(), Self::Error>;
    fn range_layer(&mut self, _: RangeLayer) {}
}

#[derive(Clone, Copy, Default)]
struct RangeRender {
    unit_plural: Option<Category>,
    approximate: bool,
}

impl NumberFormat {
    pub fn new(locale: NumberLocale, system: NumberingSystem) -> Self {
        Self {
            locale,
            system,
            style: Style::Decimal,
            notation: Notation::Standard,
            digits: DigitOptions::default(),
            sign: SignDisplay::Auto,
            grouping: Grouping::Auto,
            compact_display: Width::Short,
        }
    }

    pub fn time_separator(self) -> &'static str {
        self.locale.layout(self.system).get(7)
    }

    pub fn range_pattern(self) -> &'static str {
        self.locale.layout(self.system).get(24)
    }

    fn approximate<S: Sink>(self, sink: &mut S) -> Result<(), S::Error> {
        emit_symbol(
            self.locale.layout(self.system).get(11),
            ANNOTATION,
            "approximatelySign",
            sink,
        )
    }

    pub fn for_each_range_token(self, mut f: impl FnMut(Option<bool>, &str)) {
        let pattern = self.range_pattern();
        let mut start = 0;
        for (i, ch) in pattern.char_indices() {
            if matches!(ch, VALUE | SECOND) {
                if start < i {
                    f(None, &pattern[start..i]);
                }
                f(Some(ch == SECOND), "");
                start = i + 1;
            }
        }
        if start < pattern.len() {
            f(None, &pattern[start..]);
        }
    }

    fn exponent(self, magnitude: i64) -> i64 {
        match self.notation {
            Notation::Standard => 0,
            Notation::Scientific => magnitude,
            Notation::Engineering => magnitude.div_euclid(3) * 3,
            Notation::Compact => self
                .locale
                .compact(self.system, self.compact_display, magnitude, "other")
                .map_or(0, |row| row.0),
        }
    }

    pub fn with_rounded<S, T, E>(
        self,
        value: &MathematicalValue<'_>,
        state: &mut S,
        mut poll: impl FnMut(&mut S) -> Result<(), E>,
        use_rounded: impl FnOnce(&mut S, i64, i64, Option<&Rounded<'_>>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut exponent = 0;
        let mut magnitude = 0;
        let mut rounded = None;
        let scaled;
        let shifted;
        let shifted_again;
        if let MathematicalValue::Finite(value) = value {
            scaled = value.shifted(if matches!(self.style, Style::Percent) {
                2
            } else {
                0
            });
            magnitude = scaled.magnitude();
            exponent = self.exponent(magnitude);
            shifted = scaled.shifted(-exponent);
            let initial = self.digits.round(&shifted, &mut || poll(state))?;
            let new_magnitude = initial.decimal.magnitude() + exponent;
            if !initial.decimal.is_zero() && new_magnitude != magnitude {
                magnitude = new_magnitude;
                let new = self.exponent(magnitude);
                if new != exponent {
                    exponent = new;
                    shifted_again = scaled.shifted(-exponent);
                    rounded = Some(self.digits.round(&shifted_again, &mut || poll(state))?);
                }
            }
            if rounded.is_none() {
                rounded = Some(initial);
            }
        }
        use_rounded(state, magnitude, exponent, rounded.as_ref())
    }

    pub fn format<S: Sink>(
        self,
        value: &MathematicalValue<'_>,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        self.format_with(value, RangeRender::default(), sink)
    }

    pub fn format_approximate<S: Sink>(
        self,
        value: &MathematicalValue<'_>,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        self.format_with(
            value,
            RangeRender {
                approximate: true,
                ..RangeRender::default()
            },
            sink,
        )
    }

    pub fn format_with_range_plural<S: Sink>(
        self,
        value: &MathematicalValue<'_>,
        category: Category,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        self.format_with(
            value,
            RangeRender {
                unit_plural: Some(category),
                approximate: false,
            },
            sink,
        )
    }

    pub fn range_plural<E>(
        self,
        a: &MathematicalValue<'_>,
        b: &MathematicalValue<'_>,
        mut poll: impl FnMut() -> Result<(), E>,
    ) -> Result<Option<Category>, E> {
        if !matches!(
            self.style,
            Style::Unit { .. }
                | Style::Currency {
                    display: CurrencyDisplay::Name,
                    ..
                }
        ) {
            return Ok(None);
        }
        let rules = PluralRules::new(self.locale, false);
        let mut select = |value| {
            self.with_rounded(
                value,
                &mut poll,
                |poll| poll(),
                |_, _, _, r| Ok(r.map_or(Category::Other, |r| rules.select(r, 0))),
            )
        };
        let a = select(a)?;
        let b = select(b)?;
        let range = rules.range(a, b);
        Ok((range != a || range != b).then_some(range))
    }

    fn format_with<S: Sink>(
        self,
        value: &MathematicalValue<'_>,
        range: RangeRender,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        self.with_rounded(
            value,
            sink,
            S::poll,
            |sink, magnitude, exponent, rounded| {
                self.render_rounded(value, magnitude, exponent, rounded, range, sink)
            },
        )
    }

    fn render_rounded<S: Sink>(
        self,
        value: &MathematicalValue<'_>,
        magnitude: i64,
        exponent: i64,
        rounded: Option<&Rounded<'_>>,
        range: RangeRender,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        let layout = self.locale.layout(self.system);
        let (minus, zero, finite) = match value {
            MathematicalValue::Finite(_) => {
                let n = rounded.unwrap();
                (n.decimal.negative, n.decimal.is_zero(), true)
            }
            MathematicalValue::Infinity { negative } => (*negative, false, false),
            MathematicalValue::Nan => (false, false, false),
        };
        let negative = minus
            && match self.sign {
                SignDisplay::Never => false,
                SignDisplay::ExceptZero | SignDisplay::Negative => !zero,
                _ => true,
            };
        let positive = !minus
            && match self.sign {
                SignDisplay::Always => true,
                SignDisplay::ExceptZero => !zero && !matches!(value, MathematicalValue::Nan),
                _ => false,
            };
        let category = || {
            rounded.map_or(Category::Other, |r| {
                PluralRules::new(self.locale, false).select(r, 0)
            })
        };
        let unit_category = || range.unit_plural.unwrap_or_else(category);
        let compact = if finite && matches!(self.notation, Notation::Compact) && exponent != 0 {
            let lookup = |category| {
                self.locale
                    .compact(self.system, self.compact_display, magnitude, category)
            };
            rounded
                .is_some_and(|r| r.decimal.is_abs_one())
                .then(|| lookup("1"))
                .flatten()
                .or_else(|| lookup(category().name()))
                .or_else(|| {
                    self.locale
                        .compact(self.system, self.compact_display, magnitude, "other")
                })
                .map_or("", |row| row.1)
        } else {
            ""
        };
        let mut currency = "";
        let mut wrapper = "";
        let mut base = match self.style {
            Style::Decimal | Style::Unit { .. } => 12,
            Style::Percent => 14,
            Style::Currency {
                ref code,
                display,
                accounting,
            } => {
                let code = std::str::from_utf8(code).unwrap();
                currency = match display {
                    CurrencyDisplay::Name => self
                        .locale
                        .name_field(code, unit_category().name())
                        .or_else(|| self.locale.name_field(code, "other"))
                        .or_else(|| currency_names::for_number(self.locale.data_name(), code))
                        .unwrap_or(code),
                    CurrencyDisplay::Code => code,
                    CurrencyDisplay::Symbol | CurrencyDisplay::NarrowSymbol => (display
                        == CurrencyDisplay::NarrowSymbol)
                        .then(|| self.locale.name_field(code, "n"))
                        .flatten()
                        .or_else(|| self.locale.name_field(code, "s"))
                        .unwrap_or(code),
                };
                if display == CurrencyDisplay::Name {
                    wrapper = "\x01 \x05";
                    12
                } else if accounting {
                    18
                } else {
                    16
                }
            }
        };
        if base >= 16 {
            let alpha = if layout.get(base).starts_with(CURRENCY) {
                currency.ends_with(char::is_alphabetic)
            } else {
                currency.starts_with(char::is_alphabetic)
            };
            if alpha && !layout.get(base + 4 + usize::from(negative)).is_empty() {
                base += 4;
            }
        }
        let mut body = |sink: &mut S| {
            let mut digits = |sink: &mut S| {
                sink.range_layer(RangeLayer::Number);
                match rounded {
                    Some(r) => self.digits(r, exponent, &layout, sink)?,
                    None => match value {
                        MathematicalValue::Infinity { .. } => {
                            sink.part("infinity", layout.get(5))?
                        }
                        MathematicalValue::Nan => sink.part("nan", layout.get(4))?,
                        _ => unreachable!(),
                    },
                }
                sink.range_layer(RangeLayer::Affix);
                Ok(())
            };
            if compact.is_empty() {
                digits(sink)
            } else {
                emit(
                    compact,
                    "compact",
                    sink,
                    &mut digits,
                    |_| Ok(()),
                    |_, _| Ok(()),
                )
            }
        };
        let mut number = |sink: &mut S| {
            sink.range_layer(RangeLayer::Affix);
            let sign_in_pattern = layout.get(base + 1).contains(MINUS);
            let use_negative = negative || sign_in_pattern && (positive || range.approximate);
            if !sign_in_pattern && range.approximate {
                self.approximate(sink)?;
            }
            if positive && !sign_in_pattern {
                emit_symbol(layout.get(8), PLUS, "plusSign", sink)?;
            }
            emit(
                layout.get(base + usize::from(use_negative)),
                "literal",
                sink,
                &mut body,
                |_| Ok(()),
                |op, sink| match op {
                    MINUS => {
                        if range.approximate {
                            self.approximate(sink)?;
                        }
                        if positive {
                            emit_symbol(layout.get(8), PLUS, "plusSign", sink)
                        } else if negative {
                            emit_symbol(layout.get(9), MINUS, "minusSign", sink)
                        } else {
                            Ok(())
                        }
                    }
                    PLUS => emit_symbol(layout.get(8), PLUS, "plusSign", sink),
                    PERCENT => emit_symbol(layout.get(10), PERCENT, "percentSign", sink),
                    CURRENCY => sink.part("currency", currency),
                    _ => unreachable!(),
                },
            )?;
            sink.range_layer(RangeLayer::Unit);
            Ok(())
        };
        sink.range_layer(RangeLayer::Unit);
        match self.style {
            Style::Unit { unit, width } => {
                self.unit(unit, width, unit_category(), &mut number, sink)
            }
            _ if !wrapper.is_empty() => emit(
                wrapper,
                "literal",
                sink,
                &mut number,
                |_| Ok(()),
                |_, sink| sink.part("currency", currency),
            ),
            _ => number(sink),
        }
    }

    fn digits<S: Sink>(
        self,
        value: &Rounded<'_>,
        exponent: i64,
        layout: &Layout,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        let decimal = &value.decimal;
        let count = (decimal.magnitude() + 1).max(i64::from(self.digits.min_integer)) as usize;
        let currency = matches!(
            self.style,
            Style::Currency {
                display: CurrencyDisplay::Code
                    | CurrencyDisplay::Symbol
                    | CurrencyDisplay::NarrowSymbol,
                ..
            }
        );
        let (primary, secondary, minimum) = layout.grouping(currency);
        let grouping = primary > 0
            && match self.grouping {
                Grouping::Never => false,
                Grouping::Always => count > primary,
                Grouping::Auto => count >= primary + minimum,
                Grouping::Min2 => count >= primary + minimum.max(2),
            }
            && !matches!(self.notation, Notation::Scientific | Notation::Engineering);
        let mut rest = count;
        let mut buffer = String::new();
        let symbol = |kind, currency_index, standard| {
            if let Style::Currency { ref code, .. } = self.style
                && let Some(override_symbol) = self
                    .locale
                    .name_field(std::str::from_utf8(code).unwrap(), kind)
            {
                return override_symbol;
            }
            let alternative = layout.get(currency_index);
            if currency && !alternative.is_empty() {
                alternative
            } else {
                layout.get(standard)
            }
        };
        let group_symbol = grouping.then(|| symbol("group", 3, 1));
        while rest > 0 {
            let chunk = if !grouping || rest <= primary {
                rest
            } else {
                (rest - primary - 1) % secondary + 1
            };
            buffer.clear();
            for i in (rest - chunk..rest).rev() {
                if i % 1024 == 0 {
                    sink.poll()?;
                }
                buffer.push(self.system.digit(decimal.digit(i as i64)));
            }
            sink.part("integer", &buffer)?;
            rest -= chunk;
            if rest > 0 {
                sink.part("group", group_symbol.unwrap())?;
            }
        }
        if value.fraction_len != 0 {
            buffer.clear();
            for i in 1..=value.fraction_len {
                buffer.push(self.system.digit(decimal.digit(-(i as i64))));
            }
            sink.part("decimal", symbol("decimal", 2, 0))?;
            sink.part("fraction", &buffer)?;
        }
        if matches!(self.notation, Notation::Scientific | Notation::Engineering) {
            sink.range_layer(RangeLayer::Exponent);
            sink.part("exponentSeparator", layout.get(6))?;
            if exponent < 0 {
                emit_symbol(layout.get(9), MINUS, "exponentMinusSign", sink)?;
            }
            buffer.clear();
            self.system
                .write_unsigned(exponent.unsigned_abs(), 1, &mut buffer)
                .expect("writes to a string");
            sink.part("exponentInteger", &buffer)?;
        }
        Ok(())
    }

    fn unit<S: Sink>(
        self,
        unit: Unit,
        width: Width,
        category: Category,
        number: &mut dyn FnMut(&mut S) -> Result<(), S::Error>,
        sink: &mut S,
    ) -> Result<(), S::Error> {
        let numerator = self
            .locale
            .unit_field(unit.numerator, width, category.name())
            .or_else(|| self.locale.unit_field(unit.numerator, width, "other"));
        let simple = |number: &mut dyn FnMut(&mut S) -> Result<(), S::Error>, sink: &mut S| {
            match numerator {
                Some(pattern) => emit(pattern, "unit", sink, number, |_| Ok(()), |_, _| Ok(())),
                None => {
                    number(sink)?;
                    sink.part("literal", " ")?;
                    sink.part("unit", unit.numerator)
                }
            }
        };
        if let Some(denominator) = unit.denominator {
            if let Some(pattern) = self
                .locale
                .unit_pattern(unit.numerator, Some(denominator), width, category.name())
                .or_else(|| {
                    self.locale
                        .unit_pattern(unit.numerator, Some(denominator), width, "other")
                })
            {
                return emit(pattern, "unit", sink, number, |_| Ok(()), |_, _| Ok(()));
            }
            if let Some(per) = self.locale.unit_field(denominator, width, "per") {
                emit(
                    per,
                    "unit",
                    sink,
                    &mut |sink| simple(number, sink),
                    |_| Ok(()),
                    |_, _| Ok(()),
                )
            } else {
                let denominator = self
                    .locale
                    .unit_field(denominator, width, "one")
                    .or_else(|| self.locale.unit_field(denominator, width, "other"))
                    .and_then(|s| s.split_once(ANNOTATION)?.1.split_once(LITERAL).map(|t| t.0))
                    .unwrap_or(denominator);
                let pair = self
                    .locale
                    .parents()
                    .find_map(|locale| named(locale, &[width.initial(), "|per"]))
                    .unwrap_or("\x01/\x08");
                emit(
                    pair,
                    "unit",
                    sink,
                    &mut |sink| simple(number, sink),
                    |sink| sink.part("unit", denominator),
                    |_, _| Ok(()),
                )
            }
        } else {
            simple(number, sink)
        }
    }
}

fn emit_symbol<S: Sink>(
    pattern: &str,
    op: char,
    kind: &'static str,
    sink: &mut S,
) -> Result<(), S::Error> {
    let mut chars = pattern.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        let (start, kind) = if c == op {
            (chars.next().unwrap().0, kind)
        } else {
            (start, "literal")
        };
        let end = chars.peek().map_or(pattern.len(), |p| p.0);
        sink.part(kind, &pattern[start..end])?;
    }
    Ok(())
}

fn emit<S: Sink>(
    pattern: &str,
    annotation: &'static str,
    sink: &mut S,
    number: &mut dyn FnMut(&mut S) -> Result<(), S::Error>,
    mut second: impl FnMut(&mut S) -> Result<(), S::Error>,
    mut field: impl FnMut(char, &mut S) -> Result<(), S::Error>,
) -> Result<(), S::Error> {
    let mut kind = "literal";
    let mut start = 0;
    for (i, ch) in pattern.char_indices().filter(|p| p.1 <= SECOND) {
        if start < i {
            sink.part(kind, &pattern[start..i])?;
        }
        match ch {
            VALUE => number(sink)?,
            SECOND => second(sink)?,
            ANNOTATION => kind = annotation,
            LITERAL => kind = "literal",
            _ => field(ch, sink)?,
        }
        start = i + 1;
    }
    if start < pattern.len() {
        sink.part(kind, &pattern[start..])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_patterns_keep_direction_marks_outside_the_annotation() {
        let locale = NumberLocale::lookup(&crate::Locale::parse("he").unwrap()).unwrap();
        let latin = NumberingSystem::lookup("latn").unwrap();
        assert_eq!(
            locale.compact(latin, Width::Long, 3, "other"),
            Some((3, "\u{200f}\x01 \x06אלף\x07"))
        );
    }

    #[test]
    fn standalone_unit_patterns_do_not_take_an_inflected_form() {
        let locale = NumberLocale::lookup(&crate::Locale::parse("el-GR").unwrap()).unwrap();
        assert_eq!(
            locale.unit_field("second", Width::Long, "one"),
            Some("\x01 \x06δευτερόλεπτο\x07")
        );
    }

    #[test]
    fn a_plural_currency_name_can_reuse_the_unqualified_name() {
        let plural = named("fr", &["USD", "|", "one"]).unwrap();
        let base = currency_names::for_number("fr", "USD").unwrap();
        assert_eq!(plural, "dollar des États-Unis");
        assert!(std::ptr::eq(plural, base));
    }
}
