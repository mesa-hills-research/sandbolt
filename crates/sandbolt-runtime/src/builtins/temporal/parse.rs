use std::iter::Peekable;
use std::ops::Range;

use crate::root::ExecCtx;
use crate::value::{Abrupt, JsResult, StrId};

use super::iso::{Date, Time, month_days};
use super::round::{HOUR, MINUTE, SECOND, Unit};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Offset {
    Z,
    Numeric { nanos: i64, has_seconds: bool },
}

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub date: Option<Date>,
    pub time: Option<Time>,
    pub offset: Option<Offset>,
    pub zone: Option<Range<usize>>,
    pub calendar: Option<Range<usize>>,
    pub partial: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Goal {
    DateTime,
    Time,
    YearMonth,
    MonthDay,
    Calendar,
}

pub(super) fn read<T>(
    ctx: &mut ExecCtx<'_, '_>,
    id: StrId,
    parse: impl FnOnce(&mut dyn Iterator<Item = u8>) -> Option<T>,
) -> JsResult<Option<T>> {
    let runtime = &mut *ctx.runtime;
    let mut interrupted = false;
    let mut iter = runtime
        .heap
        .string_units(id)
        .enumerate()
        .map_while(|(i, unit)| {
            if i != 0
                && i % 1024 == 0
                && runtime
                    .vm
                    .interrupt_handler
                    .as_mut()
                    .is_some_and(|handler| handler())
            {
                interrupted = true;
                return None;
            }
            Some(if unit <= 127 { unit as u8 } else { 0xff })
        })
        .fuse();
    let result = parse(&mut iter);
    if interrupted {
        ctx.take_exception();
        return Err(Abrupt::Interrupted);
    }
    Ok(result)
}

pub(super) fn iso(goal: Goal, input: impl Iterator<Item = u8>) -> Option<Parsed> {
    let mut cursor = Cursor::new(input);
    // The date, time and offset have a fixed maximum width. Annotations do not.
    let mut first = [0; 13 + 1 + 18 + 19];
    while let Some(b) = cursor.peek().filter(|&b| b != b'[') {
        *first.get_mut(cursor.position)? = b;
        cursor.next();
    }
    let core = &first[..cursor.position];
    let full = date_and_time(core);
    let parsed = match goal {
        Goal::DateTime => full,
        Goal::Time => full
            .filter(|p| p.time.is_some())
            .or_else(|| time_only(core)),
        Goal::YearMonth | Goal::MonthDay => full,
        Goal::Calendar => full.or_else(|| time_only(core)),
    };
    if let Some(parsed) = parsed {
        return annotations(&mut cursor, parsed);
    }
    let date = match goal {
        Goal::YearMonth => year_month(core),
        Goal::MonthDay => month_day(core),
        Goal::Calendar => month_day(core).or_else(|| year_month(core)),
        _ => None,
    }?;
    annotations(
        &mut cursor,
        Parsed {
            date: Some(date),
            partial: true,
            ..Parsed::default()
        },
    )
}

fn date_year(c: &mut Cursor<impl Iterator<Item = u8>>) -> Option<i64> {
    let sign = c.sign();
    let year = i64::from(c.digits(if sign.is_some() { 6 } else { 4 })?);
    if sign == Some(-1) && year == 0 {
        return None;
    }
    Some(year * i64::from(sign.unwrap_or(1)))
}

fn year_month(bytes: &[u8]) -> Option<Date> {
    let mut c = Cursor::new(bytes.iter().copied());
    let year = date_year(&mut c)?;
    c.eat(b'-');
    let month = i64::from(c.digits(2)?);
    if c.peek().is_some() {
        return None;
    }
    Date::new(year, month, 1, false)
}

fn month_day(bytes: &[u8]) -> Option<Date> {
    let mut c = Cursor::new(bytes.strip_prefix(b"--").unwrap_or(bytes).iter().copied());
    let month = i64::from(c.digits(2)?);
    c.eat(b'-');
    let day = i64::from(c.digits(2)?);
    if c.peek().is_some() {
        return None;
    }
    Date::new(
        i64::from(super::month_day::REFERENCE_YEAR),
        month,
        day,
        false,
    )
}

fn date_and_time(bytes: &[u8]) -> Option<Parsed> {
    let mut c = Cursor::new(bytes.iter().copied());
    let year = date_year(&mut c)?;
    let extended = c.eat(b'-');
    let month = c.digits(2)? as i64;
    if extended && !c.eat(b'-') {
        return None;
    }
    let date = Date::new(year, month, c.digits(2)? as i64, false)?;
    let mut result = Parsed {
        date: Some(date),
        ..Parsed::default()
    };
    if matches!(c.peek(), Some(b'T' | b't' | b' ')) {
        c.next();
        result.time = Some(clock(&mut c)?);
        result.offset = offset(&mut c)?;
    }
    c.peek().is_none().then_some(result)
}

fn time_only(bytes: &[u8]) -> Option<Parsed> {
    let mut c = Cursor::new(bytes.iter().copied());
    if !c.eat_ci(b'T') && resembles_calendar_date(bytes) {
        return None;
    }
    let time = clock(&mut c)?;
    let offset = offset(&mut c)?;
    c.peek().is_none().then_some(Parsed {
        time: Some(time),
        offset,
        ..Parsed::default()
    })
}

fn resembles_calendar_date(bytes: &[u8]) -> bool {
    fn number(bytes: &[u8]) -> Option<u8> {
        let [a, b] = *bytes else {
            return None;
        };
        (a.is_ascii_digit() && b.is_ascii_digit()).then(|| (a - b'0') * 10 + b - b'0')
    }
    match bytes.len() {
        4 | 5 => {
            let Some(month @ 1..=12) = number(&bytes[..2]) else {
                return false;
            };
            (bytes.len() == 4 || bytes[2] == b'-')
                && number(&bytes[bytes.len() - 2..]).is_some_and(|day| {
                    (1..=month_days(super::month_day::REFERENCE_YEAR, month)).contains(&day)
                })
        }
        6 | 7 => {
            bytes[..4].iter().all(u8::is_ascii_digit)
                && (bytes.len() == 6 || bytes[4] == b'-')
                && number(&bytes[bytes.len() - 2..]).is_some_and(|m| (1..=12).contains(&m))
        }
        _ => false,
    }
}

fn clock(input: &mut Cursor<impl Iterator<Item = u8>>) -> Option<Time> {
    let (hour, minute, second, fraction) = clock_parts(input, true)?;
    let ns = i128::from(hour) * HOUR
        + i128::from(minute) * MINUTE
        + i128::from(second.min(59)) * SECOND
        + i128::from(fraction);
    Some(Time(ns as i64))
}

fn clock_parts(
    input: &mut Cursor<impl Iterator<Item = u8>>,
    leap_second: bool,
) -> Option<(u32, u32, u32, u32)> {
    let (hour, minute, second, fraction, _) = clock_digits(input, leap_second)?;
    Some((hour, minute, second, fraction))
}

fn clock_digits(
    input: &mut Cursor<impl Iterator<Item = u8>>,
    leap_second: bool,
) -> Option<(u32, u32, u32, u32, bool)> {
    let hour = input.digits(2)?;
    if hour > 23 {
        return None;
    }
    let colon = input.eat(b':');
    if !colon && !input.has_digit() {
        return Some((hour, 0, 0, 0, false));
    }
    let minute = input.digits(2)?;
    let has_seconds = if colon {
        input.eat(b':')
    } else {
        input.has_digit()
    };
    let second = if has_seconds { input.digits(2)? } else { 0 };
    if minute > 59 || second > 59 + u32::from(leap_second) {
        return None;
    }
    let fraction = if has_seconds {
        input.fraction()?.unwrap_or(0)
    } else {
        0
    };
    Some((hour, minute, second, fraction, has_seconds))
}

pub(super) fn numeric_offset(input: impl Iterator<Item = u8>) -> Option<Offset> {
    let mut input = Cursor::new(input);
    let value = offset(&mut input)??;
    if !matches!(value, Offset::Numeric { .. }) || input.peek().is_some() {
        return None;
    }
    Some(value)
}

fn offset(input: &mut Cursor<impl Iterator<Item = u8>>) -> Option<Option<Offset>> {
    if input.eat_ci(b'Z') {
        return Some(Some(Offset::Z));
    }
    let Some(sign) = input.sign() else {
        return Some(None);
    };
    let (hour, minute, second, fraction, has_seconds) = clock_digits(input, false)?;
    let nanos = i128::from(hour) * HOUR
        + i128::from(minute) * MINUTE
        + i128::from(second) * SECOND
        + i128::from(fraction);
    Some(Some(Offset::Numeric {
        nanos: nanos as i64 * i64::from(sign),
        has_seconds,
    }))
}

fn annotations(input: &mut Cursor<impl Iterator<Item = u8>>, mut parsed: Parsed) -> Option<Parsed> {
    let mut had_pair = false;
    let mut critical_calendar = false;
    while input.eat(b'[') {
        let critical = input.eat(b'!');
        let start = input.position;
        let mut key = true;
        let mut calendar_key = true;
        let mut zone = true;
        let mut zone_start = true;
        let mut offset_bytes = [0; 6];
        let mut len = 0;
        while let Some(b) = input.peek().filter(|&b| !matches!(b, b']' | b'=')) {
            input.next();
            key &=
                b.is_ascii_lowercase() || b == b'_' || len > 0 && (b.is_ascii_digit() || b == b'-');
            calendar_key &= b"u-ca".get(len) == Some(&b);
            zone &= if b == b'/' {
                !zone_start
            } else {
                b.is_ascii_alphabetic()
                    || matches!(b, b'.' | b'_')
                    || !zone_start && (b.is_ascii_digit() || matches!(b, b'-' | b'+'))
            };
            zone_start = b == b'/';
            if let Some(slot) = offset_bytes.get_mut(len) {
                *slot = b;
            }
            len += 1;
        }
        if len == 0 {
            return None;
        }
        if input.eat(b'=') {
            if !key {
                return None;
            }
            had_pair = true;
            let value_start = input.position;
            let mut needs_alphanumeric = true;
            while let Some(b) = input.peek().filter(|&b| b != b']') {
                if !(b.is_ascii_alphanumeric() || b == b'-' && !needs_alphanumeric) {
                    return None;
                }
                needs_alphanumeric = b == b'-';
                input.next();
            }
            if needs_alphanumeric {
                return None;
            }
            if calendar_key && len == 4 {
                if parsed.calendar.is_some() && (critical || critical_calendar) {
                    return None;
                }
                parsed.calendar.get_or_insert(value_start..input.position);
                critical_calendar = critical;
            } else if critical {
                return None;
            }
        } else {
            if had_pair || parsed.zone.is_some() {
                return None;
            }
            if matches!(offset_bytes[0], b'+' | b'-') {
                let mut offset_input = Cursor::new(offset_bytes.get(..len)?.iter().copied());
                if !matches!(
                    offset(&mut offset_input)?,
                    Some(Offset::Numeric {
                        has_seconds: false,
                        ..
                    })
                ) || offset_input.peek().is_some()
                {
                    return None;
                }
            } else if !zone || zone_start {
                return None;
            }
            parsed.zone = Some(start..input.position);
        }
        if !input.eat(b']') {
            return None;
        }
    }
    input.peek().is_none().then_some(parsed)
}

pub(super) fn duration(input: impl Iterator<Item = u8>) -> Option<[i128; 10]> {
    let mut input = Cursor::new(input);
    let sign = i128::from(input.sign().unwrap_or(1));
    if !input.eat_ci(b'P') {
        return None;
    }
    let mut fields = [0; 10];
    let mut next = 0;
    let mut any = false;
    let mut time = false;
    while input.peek().is_some() {
        if !time && input.eat_ci(b'T') {
            time = true;
            if !input.has_digit() {
                return None;
            }
            next = Unit::Hour as usize;
        }
        let mut n = 0_i128;
        if !input.has_digit() {
            return None;
        }
        while let Some(d) = input.digit() {
            n = n.checked_mul(10)?.checked_add(i128::from(d))?;
        }
        let fraction = input.fraction()?;
        let index = match (time, input.next()?.to_ascii_uppercase()) {
            (false, b'Y') => 0,
            (false, b'M') => 1,
            (false, b'W') => 2,
            (false, b'D') => 3,
            (true, b'H') => 4,
            (true, b'M') => 5,
            (true, b'S') => 6,
            _ => return None,
        };
        if index < next {
            return None;
        }
        fields[index] = n;
        next = index + 1;
        any = true;
        if let Some(fraction) = fraction {
            if !time || input.peek().is_some() {
                return None;
            }
            let mut nanos = i128::from(fraction) * Unit::ALL[index].nanos()? / SECOND;
            for (&unit, field) in Unit::ALL[next..].iter().zip(&mut fields[next..]) {
                let size = unit.nanos()?;
                *field = nanos / size;
                nanos %= size;
            }
        }
    }
    any.then(|| fields.map(|v| v * sign))
}

struct Cursor<I: Iterator<Item = u8>> {
    input: Peekable<I>,
    position: usize,
}

impl<I: Iterator<Item = u8>> Cursor<I> {
    fn new(input: I) -> Self {
        Self {
            input: input.peekable(),
            position: 0,
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.input.peek().copied()
    }
    fn next(&mut self) -> Option<u8> {
        let b = self.input.next()?;
        self.position += 1;
        Some(b)
    }
    fn eat(&mut self, token: u8) -> bool {
        if self.peek() != Some(token) {
            return false;
        }
        self.next();
        true
    }
    fn eat_ci(&mut self, upper: u8) -> bool {
        self.eat(upper) || self.eat(upper.to_ascii_lowercase())
    }
    fn sign(&mut self) -> Option<i8> {
        if self.eat(b'-') {
            Some(-1)
        } else if self.eat(b'+') {
            Some(1)
        } else {
            None
        }
    }
    fn has_digit(&mut self) -> bool {
        self.peek().is_some_and(|b| b.is_ascii_digit())
    }
    fn digit(&mut self) -> Option<u8> {
        self.has_digit().then(|| self.next().unwrap() - b'0')
    }
    fn digits(&mut self, count: usize) -> Option<u32> {
        (0..count).try_fold(0, |n, _| Some(n * 10 + u32::from(self.digit()?)))
    }
    fn fraction(&mut self) -> Option<Option<u32>> {
        if !self.eat(b'.') && !self.eat(b',') {
            return Some(None);
        }
        let mut n = u32::from(self.digit()?);
        for _ in 1..9 {
            n = n * 10 + u32::from(self.digit().unwrap_or(0));
        }
        (!self.has_digit()).then_some(Some(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_keeps_the_offset_and_annotation_ranges() {
        let text = "+0019761118t152330,12+023001.1[!Europe/Vienna][u-ca=iso8601]";
        let p = iso(Goal::DateTime, text.bytes()).unwrap();
        assert_eq!(p.date, Date::new(1976, 11, 18, false));
        assert_eq!(p.time, Time::new([15, 23, 30, 120, 0, 0], false));
        assert_eq!(
            p.offset,
            Some(Offset::Numeric {
                nanos: 9_001_100_000_000,
                has_seconds: true
            })
        );
        assert_eq!(&text[p.zone.unwrap()], "Europe/Vienna");
        assert_eq!(&text[p.calendar.unwrap()], "iso8601");
    }

    #[test]
    fn ambiguous_times_need_the_designator() {
        for text in ["2021-12", "0229", "12-14", "202112[UTC]"] {
            assert!(iso(Goal::Time, text.bytes()).is_none());
            assert!(iso(Goal::Time, std::iter::once(b'T').chain(text.bytes())).is_some());
        }
        for text in ["0000", "1314", "0230", "202113[-13:00]"] {
            assert!(iso(Goal::Time, text.bytes()).is_some());
        }
    }

    #[test]
    fn malformed_iso_and_critical_annotations_fail() {
        for text in [
            "2020-02-30",
            "-000000-01-01",
            "2020-01-01T1230:00",
            "2020-01-01T12:30.1",
            "2020-01-01[U-CA=iso8601]",
            "2020-01-01[!x=y]",
            "2020-01-01[u-ca=iso8601][!u-ca=iso8601]",
            "2020-01-01[UTC][GMT]",
        ] {
            assert!(iso(Goal::DateTime, text.bytes()).is_none(), "{text}");
        }
    }

    #[test]
    fn reading_long_annotations_polls_the_interrupt_handler() {
        use crate::EngineLimits;
        use crate::api::JsEngine;
        use crate::value::ValueKind;

        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine.set_interrupt_handler(Some(Box::new(|| true)));
        let realm = engine.default_realm();
        engine.runtime_mut().with_scope(realm, |ctx| {
            let source = format!("2024-02-29[x={}]", "x".repeat(2048));
            let value = ctx.new_string(&source).unwrap();
            let ValueKind::String(id) = ctx.get(value).decode() else {
                unreachable!()
            };
            assert!(matches!(
                read(ctx, id, |input| iso(Goal::DateTime, input)),
                Err(Abrupt::Interrupted)
            ));
        });
    }

    #[test]
    fn duration_fractions_split_into_exact_fields() {
        assert_eq!(
            duration("-pt0.999999999h".bytes()),
            Some([0, 0, 0, 0, 0, -59, -59, -999, -996, -400])
        );
        for text in [
            "P",
            "PT",
            "P1DT",
            "PT1.5H0S",
            "P0.5D",
            "PT1M1H",
            "PT.5S",
            "PT0.0000000001S",
        ] {
            assert_eq!(duration(text.bytes()), None, "{text}");
        }
    }
}
