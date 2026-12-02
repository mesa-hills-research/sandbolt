use super::{MIN_MS, MONTHS, clip, make_time};
use crate::root::ExecCtx;
use crate::value::JsResult;

struct Parsed {
    fields: [i32; 7],
    offset: Option<i32>,
}

pub(super) fn parse(ctx: &mut ExecCtx<'_, '_>, text: &str) -> JsResult<f64> {
    let text = text.trim_matches(' ');
    let Some(date) = iso(text.as_bytes()).or_else(|| legacy(text.as_bytes())) else {
        return Ok(f64::NAN);
    };
    let [_, month, day, hour, minute, second, millisecond] = date.fields;
    if !(0..=11).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 24
        || minute > 59
        || second > 59
        || hour == 24 && (minute | second | millisecond) != 0
    {
        return Ok(f64::NAN);
    }
    let t = make_time(ctx, date.fields.map(f64::from), date.offset.is_none())?;
    Ok(clip(
        t - f64::from(date.offset.unwrap_or(0)) * MIN_MS as f64,
    ))
}

fn iso(text: &[u8]) -> Option<Parsed> {
    let mut s = Cursor(text);
    let year = match s.peek() {
        b'+' | b'-' => {
            let negative = s.peek() == b'-';
            s.advance();
            let year = s.digits(6, 6)?;
            if negative && year == 0 {
                return None;
            }
            if negative { -year } else { year }
        }
        _ => s.digits(4, 4)?,
    };
    let mut fields = [year, 0, 1, 0, 0, 0, 0];
    if s.eat(b'-') {
        fields[1] = s.digits(2, 2)? - 1;
        if s.eat(b'-') {
            fields[2] = s.digits(2, 2)?;
        }
    }
    let mut offset = Some(0);
    if s.eat(b'T') {
        offset = None;
        fields[3] = s.digits(2, 2)?;
        s.eat(b':').then_some(())?;
        fields[4] = s.digits(2, 2)?;
        if s.eat(b':') {
            fields[5] = s.digits(2, 2)?;
            fields[6] = s.milliseconds();
        }
    }
    if !s.0.is_empty() {
        offset = Some(s.offset(true)?);
    }
    s.0.is_empty().then_some(Parsed { fields, offset })
}

const OFFSETS: &[(&[u8], i32)] = &[
    (b"GMT", 0),
    (b"UTC", 0),
    (b"UT", 0),
    (b"Z", 0),
    (b"EDT", -240),
    (b"EST", -300),
    (b"CDT", -300),
    (b"CST", -360),
    (b"MDT", -360),
    (b"MST", -420),
    (b"PDT", -420),
    (b"PST", -480),
    (b"WET", 0),
    (b"WEST", 60),
    (b"CET", 60),
    (b"CEST", 120),
    (b"EET", 120),
    (b"EEST", 180),
];

#[derive(Clone, Copy, Default)]
struct DateNumber {
    value: i32,
    literal_year: bool,
}

impl DateNumber {
    fn leads_with_year(self) -> bool {
        self.literal_year || !(1..=31).contains(&self.value)
    }

    fn year(self) -> i32 {
        match self.value {
            _ if self.literal_year => self.value,
            0..=49 => 2000 + self.value,
            50..=99 => 1900 + self.value,
            _ => self.value,
        }
    }
}

fn legacy(text: &[u8]) -> Option<Parsed> {
    let mut s = Cursor(text);
    let mut fields = [2001, 1, 1, 0, 0, 0, 0];
    let mut offset = None;
    let mut month = None;
    let mut has_time = false;
    let mut numbers = [DateNumber::default(); 3];
    let mut n = 0;
    while !s.0.is_empty() {
        s.skip(|c| c == b' ');
        if s.0.is_empty() {
            break;
        }
        match s.peek() {
            b'+' | b'-' if has_time => offset = Some(s.offset(false)?),
            b'+' | b'-' | b'0'..=b'9' => {
                let negative = s.eat(b'-');
                let signed = negative || s.eat(b'+');
                let start = s.0.len();
                let value = s.digits(1, usize::MAX)?;
                let width = start - s.0.len();
                if !signed && s.eat(b':') {
                    if has_time || width > 2 {
                        return None;
                    }
                    has_time = true;
                    fields[3] = value;
                    fields[4] = s.digits(1, 2)?;
                    let mut fraction = false;
                    if s.eat(b':') {
                        fields[5] = s.digits(1, 2)?;
                        let before = s.0.len();
                        fields[6] = s.milliseconds();
                        fraction = s.0.len() != before;
                    }
                    // As in V8, only a zone or an offset may directly follow whole minutes
                    // or seconds, so `1:30PM` and `1:30(comment)` are rejected.
                    if !fraction && !matches!(s.peek(), 0 | b' ' | b'Z' | b'z' | b'+' | b'-') {
                        return None;
                    }
                } else {
                    if negative && value == 0 {
                        return None;
                    }
                    *numbers.get_mut(n)? = DateNumber {
                        value: if negative { -value } else { value },
                        literal_year: signed || width > 2,
                    };
                    n += 1;
                    // A hyphen following a date field separates fields. After a time it
                    // starts a UTC offset instead.
                    s.skip(|c| b"-/.".contains(&c));
                }
            }
            b',' => s.advance(),
            b'(' => {
                // A comment ends at its matching parenthesis or at the end of the text.
                s.advance();
                let mut depth = 1;
                while depth != 0 {
                    let Some(&c) = s.0.first() else {
                        break;
                    };
                    match c {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    s.advance();
                }
            }
            b')' => return None,
            _ => {
                if let Some(index) = MONTHS.iter().position(|name| s.word(name.as_bytes())) {
                    if month.replace(index as i32 + 1).is_some() {
                        return None;
                    }
                    s.skip(|c| c.is_ascii_alphabetic());
                    s.skip(|c| b"-/.".contains(&c));
                } else if has_time && s.word(b"PM") {
                    if fields[3] != 12 {
                        fields[3] += 12;
                    }
                    continue;
                } else if has_time && s.word(b"AM") {
                    if fields[3] > 12 {
                        return None;
                    }
                    if fields[3] == 12 {
                        fields[3] = 0;
                    }
                    continue;
                } else if let Some((_, value)) = OFFSETS.iter().find(|(name, _)| s.word(name)) {
                    offset = Some(*value);
                    continue;
                } else if month.is_none() && !has_time && n == 0 && s.peek().is_ascii_alphabetic() {
                    // Weekday names may precede the date.
                    s.skip(|c| c.is_ascii_alphabetic());
                } else {
                    return None;
                }
            }
        }
    }
    let [year, month, day] = match (month, &numbers[..n]) {
        (None, [a]) if a.leads_with_year() => [a.year(), 1, 1],
        (None, [a]) => [2001, a.value, 1],
        (None, [a, b]) if a.leads_with_year() => [a.year(), b.value, 1],
        (None, [a, b]) => [2001, a.value, b.value],
        (None, [a, b, c]) if a.leads_with_year() => [a.year(), b.value, c.value],
        (None, [a, b, c]) => [c.year(), a.value, b.value],
        (Some(month), [a]) if a.leads_with_year() => [a.year(), month, 1],
        (Some(month), [a]) => [2001, month, a.value],
        (Some(month), [a, b]) if a.leads_with_year() => [a.year(), month, b.value],
        (Some(month), [a, b]) => [b.year(), month, a.value],
        _ => return None,
    };
    fields[..3].copy_from_slice(&[year, month - 1, day]);
    Some(Parsed { fields, offset })
}

#[derive(Clone, Copy)]
struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    fn peek(&self) -> u8 {
        self.0.first().copied().unwrap_or(0)
    }
    fn advance(&mut self) {
        self.0 = &self.0[1..];
    }
    fn eat(&mut self, byte: u8) -> bool {
        if self.0.first() == Some(&byte) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn skip(&mut self, test: impl Fn(u8) -> bool) {
        while self.0.first().is_some_and(|&byte| test(byte)) {
            self.advance();
        }
    }
    fn word(&mut self, word: &[u8]) -> bool {
        if self
            .0
            .get(..word.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
        {
            self.0 = &self.0[word.len()..];
            true
        } else {
            false
        }
    }
    fn digits(&mut self, min: usize, max: usize) -> Option<i32> {
        let mut count = 0;
        let mut value = 0;
        while count < max && self.peek().is_ascii_digit() {
            if value >= 100_000_000 {
                return None;
            }
            value = value * 10 + i32::from(self.peek() - b'0');
            count += 1;
            self.advance();
        }
        (count >= min).then_some(value)
    }
    fn milliseconds(&mut self) -> i32 {
        let saved = *self;
        if !self.eat(b'.') && !self.eat(b',') {
            return 0;
        }
        let mut ms = 0;
        let mut scale = 100;
        if !self.peek().is_ascii_digit() {
            *self = saved;
            return 0;
        }
        while self.peek().is_ascii_digit() {
            let digit = self.peek();
            ms += i32::from(digit - b'0') * scale;
            scale /= 10;
            self.advance();
        }
        ms
    }
    fn offset(&mut self, strict: bool) -> Option<i32> {
        if self.eat(b'Z') {
            return Some(0);
        }
        let sign = if self.eat(b'+') {
            1
        } else if self.eat(b'-') {
            -1
        } else {
            return None;
        };
        let start = self.0.len();
        let mut hours = self.digits(1, usize::MAX)?;
        let mut count = start - self.0.len();
        if strict && !matches!(count, 2 | 4) {
            return None;
        }
        while count > 4 {
            hours /= 100;
            count -= 2;
        }
        let minutes = if count > 2 {
            let min = hours % 100;
            hours /= 100;
            min
        } else if self.eat(b':') {
            self.digits(2, 2)?
        } else if strict {
            return None;
        } else {
            0
        };
        (hours <= 23 && minutes <= 59).then_some(sign * (hours * 60 + minutes))
    }
}
