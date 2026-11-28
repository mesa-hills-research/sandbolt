//! Decimal values and rounding shared by the number formatters.

use std::borrow::Cow;
use std::cmp::Ordering;

#[derive(Clone, Debug)]
pub struct Decimal<'a> {
    pub negative: bool,
    digits: Cow<'a, [u8]>,
    exponent: i64,
}

#[derive(Clone, Debug)]
pub enum MathematicalValue<'a> {
    Finite(Decimal<'a>),
    Infinity { negative: bool },
    Nan,
}

impl<'a> MathematicalValue<'a> {
    /// Parses a trimmed decimal literal. The caller handles non-decimal radix prefixes.
    pub fn parse(text: &'a str, is_bigint: bool) -> Self {
        let (negative, unsigned) = if let Some(s) = text.strip_prefix('-') {
            (true, s)
        } else {
            (false, text.strip_prefix('+').unwrap_or(text))
        };
        if unsigned == "Infinity" {
            return Self::Infinity { negative };
        }
        let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
            Some((mantissa, expr)) => {
                let (negative, expr) = match expr.strip_prefix('-') {
                    Some(expr) => (true, expr),
                    None => (false, expr.strip_prefix('+').unwrap_or(expr)),
                };
                if expr.is_empty() || !expr.bytes().all(|d| d.is_ascii_digit()) {
                    return Self::Nan;
                }
                let exponent = expr.bytes().fold(0_i64, |n, d| {
                    n.saturating_mul(10).saturating_add(i64::from(d - b'0'))
                });
                (mantissa, if negative { -exponent } else { exponent })
            }
            None => (unsigned, 0),
        };
        let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if (integer.is_empty() && fraction.is_empty() && !text.is_empty())
            || !integer
                .bytes()
                .chain(fraction.bytes())
                .all(|d| d.is_ascii_digit())
        {
            return Self::Nan;
        }
        let (digits, exponent) = if fraction.is_empty() {
            (Cow::Borrowed(integer.as_bytes()), exponent)
        } else if integer.is_empty() {
            (
                Cow::Borrowed(fraction.as_bytes()),
                exponent.saturating_sub(fraction.len() as i64),
            )
        } else {
            let mut digits = Vec::with_capacity(integer.len() + fraction.len());
            digits.extend_from_slice(integer.as_bytes());
            digits.extend_from_slice(fraction.as_bytes());
            (
                Cow::Owned(digits),
                exponent.saturating_sub(fraction.len() as i64),
            )
        };
        let decimal = Decimal::normalized(negative, digits, exponent);
        if !is_bigint && !decimal.is_zero() {
            let magnitude = decimal.magnitude();
            if magnitude > 308
                || magnitude == 308 && text.parse::<f64>().is_ok_and(f64::is_infinite)
            {
                return Self::Infinity { negative };
            }
            if magnitude < -324 || magnitude == -324 && text.parse::<f64>().is_ok_and(|n| n == 0.0)
            {
                return Self::Finite(Decimal::zero(negative));
            }
        }
        Self::Finite(decimal)
    }
}

impl<'a> Decimal<'a> {
    /// Borrows the digits of an integer coefficient stored in the caller's buffer.
    pub fn from_scaled(
        value: i128,
        exponent: i64,
        negative_zero: bool,
        buffer: &'a mut [u8; 39],
    ) -> Self {
        let negative = value < 0 || value == 0 && negative_zero;
        let mut magnitude = value.unsigned_abs();
        let mut start = buffer.len();
        while magnitude != 0 {
            start -= 1;
            buffer[start] = b'0' + (magnitude % 10) as u8;
            magnitude /= 10;
        }
        Self::normalized(negative, Cow::Borrowed(&buffer[start..]), exponent)
    }

    pub fn zero(negative: bool) -> Self {
        Self {
            negative,
            digits: Cow::Borrowed(b""),
            exponent: 0,
        }
    }

    fn normalized(negative: bool, mut digits: Cow<'a, [u8]>, mut exponent: i64) -> Self {
        let Some(first) = digits.iter().position(|&d| d != b'0') else {
            return Self::zero(negative);
        };
        let end = digits.iter().rposition(|&d| d != b'0').unwrap() + 1;
        exponent = exponent.saturating_add((digits.len() - end) as i64);
        match &mut digits {
            Cow::Borrowed(bytes) => *bytes = &bytes[first..end],
            Cow::Owned(bytes) => {
                bytes.truncate(end);
                bytes.drain(..first);
            }
        }
        Self {
            negative,
            digits,
            exponent,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    pub(crate) fn is_abs_one(&self) -> bool {
        self.exponent == 0 && &*self.digits == b"1"
    }

    pub fn magnitude(&self) -> i64 {
        if self.is_zero() {
            0
        } else {
            self.exponent.saturating_add(self.digits.len() as i64 - 1)
        }
    }

    pub fn shifted(&self, exponent: i64) -> Decimal<'_> {
        Decimal {
            negative: self.negative,
            digits: Cow::Borrowed(&self.digits),
            exponent: if self.is_zero() {
                0
            } else {
                self.exponent + exponent
            },
        }
    }

    pub fn digit(&self, position: i64) -> u8 {
        if let Ok(index) = usize::try_from(self.magnitude() - position)
            && let Some(&digit) = self.digits.get(index)
        {
            return digit - b'0';
        }
        0
    }

    pub fn cmp_abs(&self, other: &Decimal<'_>) -> Ordering {
        if self.is_zero() || other.is_zero() {
            return other.is_zero().cmp(&self.is_zero());
        }
        self.magnitude()
            .cmp(&other.magnitude())
            .then_with(|| self.digits.cmp(&other.digits))
    }

    fn quantize<'b, E>(
        &'b self,
        power: i64,
        increment: u16,
        mode: RoundingMode,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Decimal<'b>, E> {
        if self.is_zero() || increment == 1 && self.exponent >= power {
            return Ok(self.shifted(0));
        }
        let keep = self.magnitude() + 1 - power;
        let kept = keep.max(0) as usize;
        let step = u32::from(increment);
        let mut remainder = 0;
        if step != 1 {
            for i in 0..kept {
                if i % 1024 == 0 {
                    poll()?;
                }
                let digit = u32::from(self.digits.get(i).copied().unwrap_or(b'0') - b'0');
                remainder = (remainder * 10 + digit) % (step * 2);
            }
        } else if kept != 0 {
            remainder = u32::from(self.digits.get(kept - 1).copied().unwrap_or(b'0') - b'0') % 2;
        }
        let lower_is_odd = remainder >= step;
        let remainder = remainder % step;
        let has_fraction = self.exponent < power;
        if remainder == 0 && !has_fraction {
            return Ok(self.shifted(0));
        }
        let fraction_vs_half = || {
            let first = self.digit(power - 1);
            first
                .cmp(&5)
                .then_with(|| (self.exponent < power - 1).cmp(&false))
        };
        let half = match (remainder * 2).cmp(&step) {
            Ordering::Greater => Ordering::Greater,
            Ordering::Equal if has_fraction => Ordering::Greater,
            Ordering::Equal => Ordering::Equal,
            Ordering::Less if step - remainder * 2 == 1 => fraction_vs_half(),
            Ordering::Less => Ordering::Less,
        };
        let delta = if mode.up(self.negative, half, lower_is_odd) {
            step as i32 - remainder as i32
        } else {
            -(remainder as i32)
        };
        let mut digits = Vec::with_capacity(kept + 5);
        let mut carry = delta;
        for i in (0..kept).rev() {
            if i % 1024 == 0 {
                poll()?;
            }
            let digit = i32::from(self.digits.get(i).copied().unwrap_or(b'0') - b'0') + carry;
            digits.push(b'0' + digit.rem_euclid(10) as u8);
            carry = digit.div_euclid(10);
        }
        while carry > 0 {
            digits.push(b'0' + (carry % 10) as u8);
            carry /= 10;
        }
        debug_assert_eq!(carry, 0);
        digits.reverse();
        Ok(Decimal::normalized(
            self.negative,
            Cow::Owned(digits),
            power,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoundingMode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl RoundingMode {
    pub const NAMES: &[(&str, Self)] = &[
        ("ceil", Self::Ceil),
        ("floor", Self::Floor),
        ("expand", Self::Expand),
        ("trunc", Self::Trunc),
        ("halfCeil", Self::HalfCeil),
        ("halfFloor", Self::HalfFloor),
        ("halfExpand", Self::HalfExpand),
        ("halfTrunc", Self::HalfTrunc),
        ("halfEven", Self::HalfEven),
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }

    fn up(self, negative: bool, half: Ordering, lower_is_odd: bool) -> bool {
        match self {
            Self::Ceil => !negative,
            Self::Floor => negative,
            Self::Expand => true,
            Self::Trunc => false,
            _ => match half {
                Ordering::Less => false,
                Ordering::Greater => true,
                Ordering::Equal => match self {
                    Self::HalfCeil => !negative,
                    Self::HalfFloor => negative,
                    Self::HalfExpand => true,
                    Self::HalfTrunc => false,
                    Self::HalfEven => lower_is_odd,
                    _ => unreachable!(),
                },
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoundingPriority {
    Auto,
    More,
    Less,
}

impl RoundingPriority {
    pub const NAMES: &[(&str, Self)] = &[
        ("auto", Self::Auto),
        ("morePrecision", Self::More),
        ("lessPrecision", Self::Less),
    ];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize].0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DigitOptions {
    pub min_integer: u8,
    pub fraction: Option<(u8, u8)>,
    pub significant: Option<(u8, u8)>,
    pub increment: u16,
    pub mode: RoundingMode,
    pub priority: RoundingPriority,
    pub strip_if_integer: bool,
}

impl Default for DigitOptions {
    fn default() -> Self {
        Self {
            min_integer: 1,
            fraction: Some((0, 3)),
            significant: None,
            increment: 1,
            mode: RoundingMode::HalfExpand,
            priority: RoundingPriority::Auto,
            strip_if_integer: false,
        }
    }
}

#[derive(Debug)]
pub struct Rounded<'a> {
    pub decimal: Decimal<'a>,
    pub fraction_len: usize,
}

impl DigitOptions {
    pub fn round<'a, E>(
        &self,
        input: &'a Decimal<'_>,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Rounded<'a>, E> {
        let frac = self
            .fraction
            .map(|(min, max)| (i64::from(min), -i64::from(max)));
        let sig = self
            .significant
            .map(|(min, max)| (i64::from(min), input.magnitude() + 1 - i64::from(max)));
        let power = match (frac, sig) {
            (Some((_, f)), Some((_, s))) => match self.priority {
                RoundingPriority::More => f.min(s),
                RoundingPriority::Less => f.max(s),
                RoundingPriority::Auto => unreachable!(),
            },
            (None, Some((_, s))) => s,
            _ => frac.unwrap().1,
        };
        let decimal = input.quantize(power, self.increment, self.mode, poll)?;
        let significant = match (frac, sig) {
            (Some((_, f)), Some((_, s))) => {
                // ToRawPrecision compares the exponent after rounding. A carry
                // can break a tie without changing the rounded value.
                let s = s + i64::from(s == f && decimal.magnitude() > input.magnitude());
                match self.priority {
                    RoundingPriority::More => s <= f,
                    RoundingPriority::Less => s > f,
                    RoundingPriority::Auto => unreachable!(),
                }
            }
            (None, Some(_)) => true,
            _ => false,
        };
        let min = if significant {
            sig.unwrap().0
        } else {
            frac.unwrap().0
        };
        let integral = decimal.exponent >= 0;
        let displayed_min = if significant {
            min - 1 - decimal.magnitude()
        } else {
            min
        };
        let fraction_len = if integral && self.strip_if_integer {
            0
        } else {
            (-decimal.exponent).max(displayed_min).max(0) as usize
        };
        Ok(Rounded {
            decimal,
            fraction_len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(text: &str, options: DigitOptions) -> String {
        let MathematicalValue::Finite(decimal) = MathematicalValue::parse(text, false) else {
            panic!("{text}")
        };
        let result = options
            .round(&decimal, &mut || Ok::<_, std::convert::Infallible>(()))
            .unwrap();
        let decimal = &result.decimal;
        let mut text = if decimal.negative {
            "-".to_owned()
        } else {
            String::new()
        };
        for i in (0..=decimal.magnitude().max(0)).rev() {
            text.push(char::from(b'0' + decimal.digit(i)));
        }
        if result.fraction_len != 0 {
            text.push('.');
            for i in 1..=result.fraction_len {
                text.push(char::from(b'0' + decimal.digit(-(i as i64))));
            }
        }
        text
    }

    #[test]
    fn exact_ties_and_carry() {
        let options = DigitOptions {
            fraction: Some((2, 2)),
            ..DigitOptions::default()
        };
        assert_eq!(round("1.005", options), "1.01");
        assert_eq!(round("-9.995", options), "-10.00");
        assert_eq!(
            round("987654321987654321.00499999999999999", options),
            "987654321987654321.00"
        );
        let options = DigitOptions {
            increment: 25,
            mode: RoundingMode::HalfEven,
            ..options
        };
        assert_eq!(round("1.125", options), "1.00");
        assert_eq!(round("1.375", options), "1.50");
        assert_eq!(round("-1.625000000000000001", options), "-1.75");
        assert_eq!(round("-0.124999999999999999", options), "-0.00");
    }

    #[test]
    fn rounding_carry_changes_significant_magnitude_at_a_precision_tie() {
        let options = DigitOptions {
            fraction: Some((1, 1)),
            significant: Some((3, 3)),
            priority: RoundingPriority::More,
            mode: RoundingMode::HalfEven,
            ..DigitOptions::default()
        };
        assert_eq!(round("99.999", options), "100.0");
        assert_eq!(
            round(
                "99.999",
                DigitOptions {
                    priority: RoundingPriority::Less,
                    ..options
                }
            ),
            "100"
        );
    }

    #[test]
    fn padding_and_precision_priority() {
        let options = DigitOptions {
            fraction: None,
            significant: Some((3, 3)),
            ..DigitOptions::default()
        };
        assert_eq!(round("9.995", options), "10.0");
        assert_eq!(round("0.09995", options), "0.100");
        assert_eq!(round("0", options), "0.00");
        let options = DigitOptions {
            fraction: Some((2, 3)),
            priority: RoundingPriority::More,
            ..options
        };
        assert_eq!(round("0.1251", options), "0.125");
        assert_eq!(round("123.1251", options), "123.125");
        assert_eq!(
            round(
                "123.1251",
                DigitOptions {
                    priority: RoundingPriority::Less,
                    ..options
                }
            ),
            "123"
        );
    }
}
