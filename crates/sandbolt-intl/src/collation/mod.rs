//! CLDR collation over UTF-16, with canonical ordering before weight lookup.

mod data;
mod tables;
#[cfg(test)]
mod tests;

use std::cmp::Ordering;

use sandbolt_unicode::canonical_decompose;

use crate::{Locale, loop_lookup};
use data::{Context, Data, Weights};
pub use tables::SUPPORTED_COLLATIONS;

const STEP: u64 = 1 << 20;
const HAN_START: u64 = 0x82_02_02;
const HAN_REF: u64 = 0x0100_0000 * STEP;
const IMPLICIT: u64 = 0xd0_00_00;
const MERGE: u64 = 0x02_00_00 * STEP;
const NUMERIC: u64 = 0x10_00_00 * STEP;
const VARIABLE_END: u64 = 0x0c_02_02 * STEP;
const COMMON: Element = Element {
    p: 0,
    s: tables::COMMON_S,
    t: tables::COMMON_T,
    c: 0,
    q: 0,
};
const INSERTION_LIMIT: usize = 24;

#[derive(Clone, Copy)]
struct Element {
    p: u64,
    s: u64,
    t: u64,
    c: u8,
    q: u8,
}

/// The resolved locale before applying Unicode extensions and options.
#[derive(Clone, Copy, Debug)]
pub struct CollationLocale(usize);

type LocaleData = (u16, u16, &'static [(&'static str, u16)]);

impl CollationLocale {
    pub fn lookup(locale: &Locale) -> Option<Self> {
        let key = locale.base_name().to_ascii_lowercase();
        loop_lookup(&key, |key| {
            tables::LOCALES.binary_search_by_key(&key, |r| r.0).ok()
        })
        .map(Self)
    }

    pub fn fallback() -> Self {
        Self(
            tables::LOCALES
                .binary_search_by_key(&"en-us", |r| r.0)
                .unwrap(),
        )
    }

    pub fn name(self) -> &'static str {
        tables::LOCALES[self.0].0
    }

    fn data(self) -> LocaleData {
        tables::LOCALE_DATA[usize::from(tables::LOCALES[self.0].1)]
    }

    pub(crate) fn sort_collations(self) -> impl Iterator<Item = &'static str> {
        self.data().2.iter().map(|&(name, _)| name)
    }

    pub fn collation(self, name: &str) -> Option<(&'static str, Tailoring)> {
        let variants = self.data().2;
        let index = variants.binary_search_by_key(&name, |r| r.0).ok()?;
        let (name, id) = variants[index];
        Some((name, Tailoring(id)))
    }

    pub fn default_collation(self, search: bool) -> Tailoring {
        let (standard, searching, _) = self.data();
        Tailoring(if search { searching } else { standard })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Tailoring(u16);

impl Tailoring {
    pub fn upper_first(self) -> bool {
        Data::get(self.0).upper_first()
    }

    pub fn ignores_punctuation(self) -> bool {
        Data::get(self.0).shifted()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sensitivity {
    Base,
    Accent,
    Case,
    Variant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaseFirst {
    Off,
    Upper,
    Lower,
}

#[derive(Clone, Copy, Debug)]
pub struct Collation {
    pub tailoring: Tailoring,
    pub sensitivity: Sensitivity,
    pub case_first: CaseFirst,
    pub ignore_punctuation: bool,
    pub numeric: bool,
}

/// An allocator supplied by the caller for normalization and backwards accents.
pub trait Workspace<T> {
    type Error;

    fn push(&mut self, item: T) -> Result<(), Self::Error>;
    fn clear(&mut self);
    fn slice(&mut self) -> &mut [T];
}

/// A decomposed code point with its canonical combining class.
#[derive(Clone, Copy)]
pub struct Point(u32);

impl Point {
    fn new(cp: u32) -> Self {
        Self(cp | (u32::from(canonical_combining_class(cp)) << 24))
    }

    fn code(self) -> u32 {
        self.0 & 0xff_ffff
    }

    fn class(self) -> u8 {
        (self.0 >> 24) as u8
    }
}

struct Work<F> {
    remaining: u16,
    poll: F,
}

impl<E, F: FnMut() -> Result<(), E>> Work<F> {
    fn new(poll: F) -> Self {
        Self { remaining: 1, poll }
    }

    fn step(&mut self) -> Result<(), E> {
        self.remaining -= 1;
        if self.remaining == 0 {
            (self.poll)()?;
            self.remaining = 1024;
        }
        Ok(())
    }
}

/// Decomposes UTF-16 and orders nonstarters stably by combining class.
/// Unpaired surrogates retain their code units.
pub fn prepare<E>(
    input: impl Iterator<Item = u16>,
    dest: &mut impl Workspace<Point, Error = E>,
    scratch: &mut impl Workspace<Point, Error = E>,
    poll: impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let mut work = Work::new(poll);
    for cp in char::decode_utf16(input) {
        work.step()?;
        let cp = cp.map_or_else(|e| u32::from(e.unpaired_surrogate()), u32::from);
        canonical_decompose(cp, |c| dest.push(Point::new(c)))?;
    }
    let dest = dest.slice();
    let mut start = 0;
    let mut ordered = true;
    let mut prev = 0;
    for end in 0..=dest.len() {
        work.step()?;
        let class = dest.get(end).map_or(0, |p| p.class());
        if class == 0 {
            if !ordered {
                sort_marks(&mut dest[start..end], scratch, &mut work)?;
            }
            ordered = true;
            start = end + 1;
        } else {
            ordered &= prev <= class;
        }
        prev = class;
    }
    Ok(())
}

fn sort_marks<E>(
    marks: &mut [Point],
    scratch: &mut impl Workspace<Point, Error = E>,
    work: &mut Work<impl FnMut() -> Result<(), E>>,
) -> Result<(), E> {
    if marks.len() <= INSERTION_LIMIT {
        for i in 1..marks.len() {
            let point = marks[i];
            let j = marks[..i].partition_point(|x| x.class() <= point.class());
            marks.copy_within(j..i, j + 1);
            marks[j] = point;
        }
        return Ok(());
    }
    // A long sequence of nonstarters is legal. Counting sort keeps the work
    // linear and leaves time to poll during both passes.
    scratch.clear();
    let mut counts = [0; 256];
    for &point in marks.iter() {
        work.step()?;
        counts[usize::from(point.class())] += 1;
        scratch.push(point)?;
    }
    let mut offset = 0;
    for count in &mut counts {
        offset += *count;
        *count = offset - *count;
    }
    for &point in scratch.slice().iter() {
        work.step()?;
        let i = &mut counts[usize::from(point.class())];
        marks[*i] = point;
        *i += 1;
    }
    Ok(())
}

fn han_or_implicit(cp: u32) -> u64 {
    let i = tables::UNIFIED.partition_point(|&(lo, _)| lo <= cp);
    let p = if i != 0 && cp <= tables::UNIFIED[i - 1].1 {
        let core = (0x4e00..=0x9fff).contains(&cp) || (0xfa0e..=0xfa29).contains(&cp);
        0x83_00_00 + u64::from(cp) + if core { 0 } else { 0x11_00_00 }
    } else {
        IMPLICIT + u64::from(cp)
    };
    p * STEP
}

fn canonical_combining_class(cp: u32) -> u8 {
    let ranges = tables::COMBINING_CLASSES;
    let i = ranges.partition_point(|&(lo, _, _)| lo <= cp);
    if i == 0 || cp > ranges[i - 1].1 {
        0
    } else {
        ranges[i - 1].2
    }
}

fn digit(cp: u32) -> Option<u64> {
    let i = tables::DIGITS.partition_point(|&base| base <= cp);
    if i == 0 {
        return None;
    }
    let n = cp - tables::DIGITS[i - 1];
    (n < 10).then_some(u64::from(n))
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Level {
    Primary,
    Secondary,
    Case,
    Tertiary,
    Quaternary,
}

/// Absolute positions of matched suffix characters. Intervening marks retain
/// their weights and are consumed after the contraction.
#[derive(Clone, Copy)]
struct Matched {
    positions: [usize; 32],
    len: usize,
    end: usize,
}

impl Matched {
    fn new(head: usize) -> Self {
        Self {
            positions: [0; 32],
            len: 0,
            end: head + 1,
        }
    }

    fn push(&mut self, pos: usize) {
        self.positions[self.len] = pos;
        self.len += 1;
        self.end = pos + 1;
    }

    fn contains(&self, pos: usize) -> bool {
        self.positions[..self.len].contains(&pos)
    }
}

fn match_suffix<E>(
    input: &[Point],
    mut matched: Matched,
    context: &Context,
    work: &mut Work<impl FnMut() -> Result<(), E>>,
) -> Result<Option<Matched>, E> {
    for wanted in context.suffix() {
        let class = canonical_combining_class(wanted);
        let mut found = false;
        for (i, point) in input.iter().copied().enumerate().skip(matched.end) {
            work.step()?;
            if point.code() == wanted {
                matched.push(i);
                found = true;
                break;
            }
            if point.class() == 0 || point.class() >= class {
                break;
            }
        }
        if !found {
            return Ok(None);
        }
    }
    Ok(Some(matched))
}

struct Cursor<'a> {
    input: &'a [Point],
    pos: usize,
    matched: Matched,
    current: Weights,
    numeric_pos: usize,
    numeric_end: usize,
    numeric_length: bool,
    shifted: bool,
    tailoring: Data,
    root: Data,
    options: Collation,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a [Point], options: Collation) -> Self {
        Self {
            input,
            pos: 0,
            matched: Matched::new(0),
            current: Weights::None,
            numeric_pos: 0,
            numeric_end: 0,
            numeric_length: false,
            shifted: false,
            tailoring: Data::get(options.tailoring.0),
            root: Data::get(0),
            options,
        }
    }

    fn single(&self, cp: u32) -> Weights {
        self.tailoring
            .single(cp)
            .or_else(|| self.root.single(cp))
            .unwrap_or_else(|| {
                Weights::One(Element {
                    p: self.implicit(cp),
                    ..COMMON
                })
            })
    }

    fn implicit(&self, cp: u32) -> u64 {
        self.tailoring
            .radical(cp)
            .unwrap_or_else(|| han_or_implicit(cp))
    }

    fn resolve_han(&self, mut ce: Element) -> Element {
        if ce.p >= HAN_REF {
            let cp = ((ce.p - HAN_REF) / STEP) as u32;
            ce.p = self
                .tailoring
                .single(cp)
                .and_then(|mut w| w.next())
                .map_or_else(|| self.implicit(cp), |han| han.p);
        }
        ce
    }

    fn next<E>(
        &mut self,
        level: Level,
        work: &mut Work<impl FnMut() -> Result<(), E>>,
    ) -> Result<Option<u64>, E> {
        loop {
            work.step()?;
            if let Some(ce) = self.current.next() {
                let ce = self.resolve_han(ce);
                if let Some(value) = self.level(ce, level) {
                    return Ok(Some(value));
                }
                continue;
            }
            if self.numeric_length {
                self.numeric_length = false;
                return Ok(Some((self.numeric_end - self.numeric_pos) as u64 + 1));
            }
            if self.numeric_pos < self.numeric_end {
                let n = digit(self.input[self.numeric_pos].code()).unwrap();
                self.numeric_pos += 1;
                return Ok(Some(n + 1));
            }
            let Some(point) = self.input.get(self.pos).copied() else {
                return Ok(None);
            };
            let cp = point.code();
            if self.pos < self.matched.end && self.pos != 0 {
                if !self.matched.contains(self.pos) {
                    self.current = self.single(cp);
                }
                self.pos += 1;
                continue;
            }
            if self.options.numeric && digit(cp).is_some() {
                let mut end = self.pos + 1;
                while self
                    .input
                    .get(end)
                    .is_some_and(|p| digit(p.code()).is_some())
                {
                    work.step()?;
                    end += 1;
                }
                if level == Level::Primary {
                    while self.pos + 1 < end && digit(self.input[self.pos].code()) == Some(0) {
                        work.step()?;
                        self.pos += 1;
                    }
                    self.numeric_pos = self.pos;
                    self.numeric_end = end;
                    self.numeric_length = true;
                }
                self.pos = end;
                self.current = Weights::One(Element {
                    p: NUMERIC,
                    ..COMMON
                });
                continue;
            }
            let pos = self.pos;
            let mut best = (0, 0);
            let mut matched = Matched::new(pos);
            let mut current = None;
            let local = self.tailoring.contractions(cp);
            let root = self
                .root
                .contractions(cp)
                .filter(|_| !self.tailoring.suppresses(cp));
            for context in local.chain(root) {
                work.step()?;
                let rank = context.rank();
                if rank > best
                    && context.prefix_matches(&self.input[..pos])
                    && let Some(found) =
                        match_suffix(self.input, Matched::new(pos), &context, work)?
                {
                    best = rank;
                    current = Some(context.weights());
                    matched = found;
                }
            }
            self.matched = matched;
            self.pos += 1;
            self.current = current.unwrap_or_else(|| self.single(cp));
        }
    }

    fn level(&mut self, ce: Element, level: Level) -> Option<u64> {
        if self.options.ignore_punctuation {
            if ce.p > MERGE && ce.p < VARIABLE_END {
                self.shifted = true;
                return (level == Level::Quaternary).then(|| self.tailoring.reordered(ce.p));
            }
            if ce.p != 0 {
                self.shifted = false;
            } else if self.shifted {
                return None;
            }
        }
        let upper = self.options.case_first == CaseFirst::Upper;
        let case = match ce.c {
            1 => 2,
            2 if !upper => 3,
            2 => 1,
            _ if !upper => 1,
            _ => 3,
        };
        let w = match level {
            Level::Primary if ce.p != 0 => self.tailoring.reordered(ce.p),
            Level::Secondary if ce.p == MERGE => 1,
            Level::Secondary => ce.s,
            Level::Case
                if ce.p != 0 || (self.options.sensitivity != Sensitivity::Case && ce.s != 0) =>
            {
                case
            }
            Level::Tertiary if ce.t != 0 => {
                if self.options.case_first == CaseFirst::Off || self.tailoring.case_level() {
                    ce.t
                } else if ce.s == 0 {
                    (3 << 36) | ce.t
                } else {
                    (case << 36) | ce.t
                }
            }
            Level::Quaternary if ce.t != 0 => u64::MAX - u64::from(u8::MAX - ce.q),
            _ => 0,
        };
        (w != 0).then_some(w)
    }
}

impl Collation {
    pub fn compare<E>(
        self,
        left: &[Point],
        right: &[Point],
        buffers: &mut [impl Workspace<u64, Error = E>; 2],
        poll: impl FnMut() -> Result<(), E>,
    ) -> Result<Ordering, E> {
        self.compare_inner(left, right, buffers, poll, false)
    }

    fn compare_inner<E>(
        self,
        left: &[Point],
        right: &[Point],
        buffers: &mut [impl Workspace<u64, Error = E>; 2],
        poll: impl FnMut() -> Result<(), E>,
        shifted_quaternary: bool,
    ) -> Result<Ordering, E> {
        let mut work = Work::new(poll);
        let data = Data::get(self.tailoring.0);
        for level in [
            Level::Primary,
            Level::Secondary,
            Level::Case,
            Level::Tertiary,
            Level::Quaternary,
        ] {
            let include = match level {
                Level::Primary => true,
                Level::Case => {
                    self.sensitivity == Sensitivity::Case
                        || self.sensitivity == Sensitivity::Variant && data.case_level()
                }
                Level::Secondary => {
                    matches!(self.sensitivity, Sensitivity::Accent | Sensitivity::Variant)
                }
                Level::Tertiary => self.sensitivity == Sensitivity::Variant,
                Level::Quaternary => {
                    self.sensitivity == Sensitivity::Variant
                        && (shifted_quaternary || !self.ignore_punctuation && !data.tertiary_only())
                }
            };
            if !include {
                continue;
            }
            let mut a = Cursor::new(left, self);
            let mut b = Cursor::new(right, self);
            if level == Level::Secondary && data.backwards() {
                let [l, r] = buffers;
                secondary_backwards(&mut a, l, &mut work)?;
                secondary_backwards(&mut b, r, &mut work)?;
                let l = l.slice();
                let r = r.slice();
                for (a, b) in l.iter().zip(r.iter()) {
                    work.step()?;
                    if a != b {
                        return Ok(a.cmp(b));
                    }
                }
                let cmp = l.len().cmp(&r.len());
                if cmp != Ordering::Equal {
                    return Ok(cmp);
                }
            } else {
                loop {
                    let l = a.next(level, &mut work)?;
                    let r = b.next(level, &mut work)?;
                    match l.cmp(&r) {
                        Ordering::Equal if l.is_some() => (),
                        ord if ord != Ordering::Equal => return Ok(ord),
                        _ => break,
                    }
                }
            }
        }
        Ok(Ordering::Equal)
    }
}

fn secondary_backwards<E>(
    cursor: &mut Cursor<'_>,
    buffer: &mut impl Workspace<u64, Error = E>,
    work: &mut Work<impl FnMut() -> Result<(), E>>,
) -> Result<(), E> {
    buffer.clear();
    let mut start = 0;
    while let Some(value) = cursor.next(Level::Secondary, work)? {
        if value == 1 {
            reverse(&mut buffer.slice()[start..], work)?;
            start = buffer.slice().len() + 1;
        }
        buffer.push(value)?;
    }
    reverse(&mut buffer.slice()[start..], work)
}

fn reverse<E>(values: &mut [u64], work: &mut Work<impl FnMut() -> Result<(), E>>) -> Result<(), E> {
    for i in 0..values.len() / 2 {
        work.step()?;
        values.swap(i, values.len() - 1 - i);
    }
    Ok(())
}
