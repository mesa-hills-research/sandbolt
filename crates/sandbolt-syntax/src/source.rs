use std::convert::Infallible;

use crate::{ParseError, ParseErrorKind};

/// A half-open range in the source's byte encoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// UTF-8 for file input, or CESU-8 for UTF-16 input. Both retain the original UTF-16 units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceText {
    pub filename: String,
    pub units: Vec<u16>,
    pub line_starts: Vec<u32>,
    bytes: Vec<u8>,
}

impl SourceText {
    pub fn from_utf8(filename: impl Into<String>, src: &str) -> Self {
        let bytes = src.as_bytes().to_vec();
        let mut line_starts = Vec::with_capacity(count_lines(&bytes));
        let scanned: Result<(), Infallible> = scan_lines(&bytes, |start| {
            line_starts.push(start);
            Ok(())
        });
        let Ok(()) = scanned;
        Self {
            filename: filename.into(),
            units: src.encode_utf16().collect(),
            line_starts,
            bytes,
        }
    }

    /// Creates source text from `units` and takes ownership of the vector.
    /// Returns the parser's out-of-memory error if reserving memory for the
    /// encoded text or line table fails.
    pub fn from_utf16(filename: impl Into<String>, units: Vec<u16>) -> Result<Self, ParseError> {
        let filename = filename.into();
        let out_of_memory = |filename: &str| {
            ParseError::new(
                &Self::from_utf8(filename, ""),
                ParseErrorKind::OutOfMemory,
                Span::default(),
                "Not enough memory for the source text",
            )
        };
        let len = units
            .iter()
            .map(|unit| match unit {
                0..=0x7f => 1,
                0x80..=0x7ff => 2,
                _ => 3,
            })
            .sum();
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(len).is_err() {
            return Err(out_of_memory(&filename));
        }
        for &unit in &units {
            push_encoded(&mut bytes, u32::from(unit));
        }
        let mut line_starts = Vec::new();
        if line_starts.try_reserve_exact(count_lines(&bytes)).is_err() {
            return Err(out_of_memory(&filename));
        }
        let scanned: Result<(), Infallible> = scan_lines(&bytes, |start| {
            line_starts.push(start);
            Ok(())
        });
        let Ok(()) = scanned;
        Ok(Self {
            filename,
            units,
            line_starts,
            bytes,
        })
    }

    pub const fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// Returns the bytes reserved for the encoded text and line table.
    /// Parsing and compilation count these bytes against their budgets.
    pub fn budget_bytes(&self) -> usize {
        self.bytes
            .capacity()
            .saturating_add(self.line_starts.capacity().saturating_mul(size_of::<u32>()))
    }

    /// Returns the exact bytes in the span, including line endings and
    /// encoded lone surrogates.
    pub fn slice(&self, span: Span) -> &[u8] {
        &self.bytes[span.start as usize..span.end as usize]
    }

    /// Decode a byte span back to its original UTF-16 units.
    pub fn slice_utf16(&self, span: Span) -> Vec<u16> {
        let bytes = self.slice(span);
        let mut units = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let (c, n) = decode(bytes, i);
            push_utf16(&mut units, c);
            i += n;
        }
        units
    }

    /// One-based line and byte column.
    pub fn line_col(&self, byte_offset: u32) -> (u32, u32) {
        let idx = self
            .line_starts
            .partition_point(|&start| start <= byte_offset)
            .saturating_sub(1);
        (
            idx as u32 + 1,
            byte_offset.saturating_sub(self.line_starts[idx]) + 1,
        )
    }
}

/// The lines of `bytes`, as [`scan_lines`] finds them.
fn count_lines(bytes: &[u8]) -> usize {
    let mut lines = 0;
    let scanned: Result<(), Infallible> = scan_lines(bytes, |_| {
        lines += 1;
        Ok(())
    });
    let Ok(()) = scanned;
    lines
}

/// Passes `push` the byte offset of each line's start, the first included.
fn scan_lines<E>(bytes: &[u8], mut push: impl FnMut(u32) -> Result<(), E>) -> Result<(), E> {
    push(0)?;
    let mut i = 0;
    while i < bytes.len() {
        let (c, n) = decode(bytes, i);
        i += n;
        if c == 13 && bytes.get(i) == Some(&b'\n') {
            i += 1;
        }
        if is_line(c) {
            push(i as u32)?;
        }
    }
    Ok(())
}

pub(crate) fn is_line(c: u32) -> bool {
    matches!(c, 10 | 13 | 0x2028 | 0x2029)
}

pub(crate) fn decode(bytes: &[u8], at: usize) -> (u32, usize) {
    let b = bytes[at];
    let (mut value, n) = match b {
        0..=0x7f => return (u32::from(b), 1),
        0xc0..=0xdf => (u32::from(b & 31), 2),
        0xe0..=0xef => (u32::from(b & 15), 3),
        _ => (u32::from(b & 7), 4),
    };
    for &b in &bytes[at + 1..at + n] {
        value = (value << 6) | u32::from(b & 63);
    }
    (value, n)
}

pub(crate) fn push_encoded(out: &mut Vec<u8>, c: u32) {
    match c {
        0..=0x7f => out.push(c as u8),
        0x80..=0x7ff => out.extend([(0xc0 | (c >> 6)) as u8, (0x80 | (c & 63)) as u8]),
        0x800..=0xffff => out.extend([
            (0xe0 | (c >> 12)) as u8,
            (0x80 | ((c >> 6) & 63)) as u8,
            (0x80 | (c & 63)) as u8,
        ]),
        _ => out.extend([
            (0xf0 | (c >> 18)) as u8,
            (0x80 | ((c >> 12) & 63)) as u8,
            (0x80 | ((c >> 6) & 63)) as u8,
            (0x80 | (c & 63)) as u8,
        ]),
    }
}

pub(crate) fn push_utf16(out: &mut Vec<u16>, c: u32) {
    if c <= 0xffff {
        out.push(c as u16);
    } else {
        out.push((0xd800 + ((c - 0x10000) >> 10)) as u16);
        out.push((0xdc00 + ((c - 0x10000) & 1023)) as u16);
    }
}
