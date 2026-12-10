use crate::arena::{Arena, ArenaItem};
use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedVec};
use crate::value::StrId;
use crate::vm::Interrupts;
use std::ops::ControlFlow;

pub const MAX_ROPE_DEPTH: u8 = 32;

/// The two sides of a rope are never both ropes longer than this many
/// units, since joining two such ropes flattens the shorter one first. So a
/// rope has at most `MAX_ROPE_DEPTH + 2` times this many pieces, and code
/// that reads a string a piece at a time costs about what reading a flat
/// string does.
pub(crate) const LONG_ROPE: usize = 1 << 16;
pub(crate) const INLINE_LATIN1_CAPACITY: usize = 30;
pub(crate) const INLINE_UTF16_CAPACITY: usize = 15;

/// The most code units a string holds, 2^30 - 1 as in QuickJS. No string in
/// the heap is longer, so a length always fits an `i32` and the sum of two
/// lengths a `u32`. Making a longer string fails with
/// [`AllocError::StringLength`], which scripts see as a RangeError.
pub const MAX_STRING_LEN: usize = (1 << 30) - 1;

/// `len` as a string's length, or [`AllocError::StringLength`] if a string
/// can't be that long.
#[inline]
pub(crate) fn string_len(len: usize) -> AllocResult<u32> {
    if len > MAX_STRING_LEN {
        return Err(AllocError::StringLength);
    }
    Ok(len as u32)
}

/// The most code units a string holds under `ledger`'s cap: as many as the
/// cap could hold flat, at a byte a unit or two bytes when `wide`, and at
/// most [`MAX_STRING_LEN`]. It follows from the cap, whatever room is left,
/// so a longer string fails as [`MAX_STRING_LEN`] does, with
/// [`AllocError::StringLength`]. No string is longer, so code that reads
/// every unit of one does work bounded by the cap, though ropes that share
/// sides, as `s + s` does, stand for far more units than the heap holds.
pub(crate) fn max_string_len(ledger: &HeapLedger, wide: bool) -> usize {
    let unit = if wide { size_of::<u16>() } else { 1 };
    (ledger.limit_bytes() / unit).min(MAX_STRING_LEN)
}

/// `len` as the length of a string held at a byte a unit, or two bytes when
/// `wide`, or [`AllocError::StringLength`] if `ledger`'s cap doesn't allow
/// a string that long, as [`max_string_len`] says.
#[inline]
pub(crate) fn string_len_in(ledger: &HeapLedger, len: usize, wide: bool) -> AllocResult<u32> {
    if len > max_string_len(ledger, wide) {
        return Err(AllocError::StringLength);
    }
    Ok(len as u32)
}

#[derive(Debug)]
pub enum JsString {
    Latin1 {
        data: TrackedVec<u8>,
        is_ascii: bool,
    },
    InlineLatin1 {
        len: u8,
        is_ascii: bool,
        data: [u8; INLINE_LATIN1_CAPACITY],
    },
    Utf16(TrackedVec<u16>),
    InlineUtf16 {
        len: u8,
        data: [u16; INLINE_UTF16_CAPACITY],
    },
    Slice {
        base: StrId,
        start: u32,
        len: u32,
        is_wide: bool,
    },
    Rope {
        left: StrId,
        right: StrId,
        len: u32,
        is_wide: bool,
        depth: u8,
    },
}

impl ArenaItem for JsString {
    type Id = StrId;

    fn debug_check(&self) {
        debug_assert!(
            self.len() as usize <= MAX_STRING_LEN,
            "a string of {} units, past the limit",
            self.len()
        );
    }
}

impl Trace for JsString {
    fn trace(&self, tracer: &Tracer<'_>) {
        match self {
            Self::Rope { left, right, .. } => {
                left.trace(tracer);
                right.trace(tracer);
            }
            Self::Slice { base, .. } => base.trace(tracer),
            Self::Latin1 { .. }
            | Self::InlineLatin1 { .. }
            | Self::Utf16(_)
            | Self::InlineUtf16 { .. } => {}
        }
    }
}

impl JsString {
    pub fn from_str(ledger: &HeapLedger, text: &str) -> AllocResult<Self> {
        if text.is_ascii() {
            return Self::from_latin1(ledger, text.as_bytes());
        }
        if text.chars().all(|c| c <= '\u{ff}') {
            Self::from_units(
                ledger,
                text.chars().count(),
                false,
                text.chars().map(|c| c as u16),
            )
        } else {
            Self::from_units(
                ledger,
                text.encode_utf16().count(),
                true,
                text.encode_utf16(),
            )
        }
    }

    pub fn from_latin1(ledger: &HeapLedger, bytes: &[u8]) -> AllocResult<Self> {
        string_len_in(ledger, bytes.len(), false)?;
        let is_ascii = bytes.is_ascii();
        if bytes.len() <= INLINE_LATIN1_CAPACITY {
            let mut data = [0; INLINE_LATIN1_CAPACITY];
            data[..bytes.len()].copy_from_slice(bytes);
            Ok(Self::InlineLatin1 {
                len: bytes.len() as u8,
                is_ascii,
                data,
            })
        } else {
            Ok(Self::Latin1 {
                data: TrackedVec::from_slice(ledger, bytes)?,
                is_ascii,
            })
        }
    }

    pub fn from_utf16(ledger: &HeapLedger, units: &[u16]) -> AllocResult<Self> {
        Self::from_units(
            ledger,
            units.len(),
            units.iter().any(|&u| u > 255),
            units.iter().copied(),
        )
    }

    pub(crate) fn from_units(
        ledger: &HeapLedger,
        len: usize,
        wide: bool,
        units: impl Iterator<Item = u16>,
    ) -> AllocResult<Self> {
        string_len_in(ledger, len, wide)?;
        if wide && len <= INLINE_UTF16_CAPACITY {
            let mut data = [0; INLINE_UTF16_CAPACITY];
            for (i, unit) in units.enumerate() {
                data[i] = unit;
            }
            Ok(Self::InlineUtf16 {
                len: len as u8,
                data,
            })
        } else if wide {
            let mut data = TrackedVec::new();
            data.try_reserve_exact(ledger, len)?;
            for unit in units {
                data.push_reserved(unit);
            }
            Ok(Self::Utf16(data))
        } else {
            Self::from_latin1_iter(
                ledger,
                len,
                units.map(|unit| u8::try_from(unit).expect("wide code unit in Latin-1 string")),
            )
        }
    }

    pub(crate) fn from_latin1_iter(
        ledger: &HeapLedger,
        len: usize,
        bytes: impl Iterator<Item = u8>,
    ) -> AllocResult<Self> {
        string_len_in(ledger, len, false)?;
        if len <= INLINE_LATIN1_CAPACITY {
            let mut data = [0; INLINE_LATIN1_CAPACITY];
            for (i, byte) in bytes.enumerate() {
                data[i] = byte;
            }
            Ok(Self::InlineLatin1 {
                len: len as u8,
                is_ascii: data[..len].is_ascii(),
                data,
            })
        } else {
            let mut data = TrackedVec::new();
            data.try_reserve_exact(ledger, len)?;
            let mut is_ascii = true;
            for byte in bytes {
                is_ascii &= byte.is_ascii();
                data.push_reserved(byte);
            }
            Ok(Self::Latin1 { data, is_ascii })
        }
    }

    /// A Latin-1 string that takes `data`, whose bytes are all ASCII when
    /// `is_ascii` says.
    pub(crate) fn from_latin1_vec(data: TrackedVec<u8>, is_ascii: bool) -> AllocResult<Self> {
        string_len(data.len())?;
        Ok(Self::Latin1 { data, is_ascii })
    }

    /// The string's length, whether it's wide and its depth as a rope, as
    /// [`Self::len`], [`Self::is_wide`] and [`Self::depth`] give them, read
    /// in one match.
    #[inline]
    pub(crate) fn extent(&self) -> (u32, bool, u8) {
        match self {
            Self::Latin1 { data, .. } => (data.len() as u32, false, 0),
            Self::InlineLatin1 { len, .. } => (u32::from(*len), false, 0),
            Self::Utf16(data) => (data.len() as u32, true, 0),
            Self::InlineUtf16 { len, .. } => (u32::from(*len), true, 0),
            Self::Rope {
                len,
                is_wide,
                depth,
                ..
            } => (*len, *is_wide, *depth),
            Self::Slice { len, is_wide, .. } => (*len, *is_wide, 1),
        }
    }

    pub fn len(&self) -> u32 {
        match self {
            Self::Latin1 { data, .. } => data.len() as u32,
            Self::InlineLatin1 { len, .. } | Self::InlineUtf16 { len, .. } => u32::from(*len),
            Self::Utf16(data) => data.len() as u32,
            Self::Rope { len, .. } | Self::Slice { len, .. } => *len,
        }
    }

    pub fn as_latin1(&self) -> Option<&[u8]> {
        match self {
            Self::Latin1 { data, .. } => Some(data),
            Self::InlineLatin1 { len, data, .. } => Some(&data[..usize::from(*len)]),
            _ => None,
        }
    }

    pub fn as_utf16(&self) -> Option<&[u16]> {
        match self {
            Self::Utf16(data) => Some(data),
            Self::InlineUtf16 { len, data } => Some(&data[..usize::from(*len)]),
            _ => None,
        }
    }

    /// Reports whether this is a flat ASCII string stored in Latin-1.
    pub fn is_ascii(&self) -> bool {
        match self {
            Self::Latin1 { is_ascii, .. } | Self::InlineLatin1 { is_ascii, .. } => *is_ascii,
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn is_wide(&self) -> bool {
        match self {
            Self::Latin1 { .. } | Self::InlineLatin1 { .. } => false,
            Self::Utf16(_) | Self::InlineUtf16 { .. } => true,
            Self::Rope { is_wide, .. } | Self::Slice { is_wide, .. } => *is_wide,
        }
    }
    pub fn depth(&self) -> u8 {
        match self {
            Self::Rope { depth, .. } => *depth,
            Self::Slice { .. } => 1,
            _ => 0,
        }
    }

    pub(crate) fn unit_at(arena: &Arena<Self>, mut id: StrId, mut index: u32) -> Option<u16> {
        loop {
            match arena.get(id).expect("missing string") {
                Self::Latin1 { data, .. } => {
                    return data.get(index as usize).copied().map(u16::from);
                }
                Self::InlineLatin1 { data, len, .. } => {
                    return data[..usize::from(*len)]
                        .get(index as usize)
                        .copied()
                        .map(u16::from);
                }
                Self::Utf16(data) => return data.get(index as usize).copied(),
                Self::InlineUtf16 { len, data } => {
                    return data[..usize::from(*len)].get(index as usize).copied();
                }
                Self::Slice {
                    base, start, len, ..
                } => {
                    if index >= *len {
                        return None;
                    }
                    id = *base;
                    index += *start;
                }
                Self::Rope { left, right, .. } => {
                    let left_len = arena.get(*left).expect("missing string").len();
                    if index < left_len {
                        id = *left;
                    } else {
                        id = *right;
                        index -= left_len;
                    }
                }
            }
        }
    }
}

/// Code units gathered for a new string. They take a byte each until a unit
/// above 0xFF comes, as in a Latin-1 string, and the string takes the buffer.
#[derive(Debug)]
pub(crate) enum UnitBuffer {
    Latin1(TrackedVec<u8>),
    Utf16(TrackedVec<u16>),
}

impl Default for UnitBuffer {
    fn default() -> Self {
        Self::Latin1(TrackedVec::new())
    }
}

impl UnitBuffer {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.len(),
            Self::Utf16(units) => units.len(),
        }
    }

    fn capacity(&self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.capacity(),
            Self::Utf16(units) => units.capacity(),
        }
    }

    /// Whether `additional` more units fit, units above 0xFF among them
    /// when `wide` says.
    pub(crate) fn has_room(&self, additional: usize, wide: bool) -> bool {
        let wide_enough = !wide || matches!(self, Self::Utf16(_));
        wide_enough && self.capacity() - self.len() >= additional
    }

    /// Makes room for `additional` more units, units above 0xFF among them
    /// when `wide` says. A buffer that grows takes half its size again at
    /// least, so many small writes copy it a few times only. It never holds
    /// room for more than a string's most units, so what fits in it fits in
    /// a string.
    pub(crate) fn reserve(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
        wide: bool,
    ) -> AllocResult<()> {
        if self.has_room(additional, wide) {
            return Ok(());
        }
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(AllocError::StringLength)?;
        string_len_in(ledger, required, wide || matches!(self, Self::Utf16(_)))?;
        let capacity = self.capacity();
        let target = if required <= capacity {
            capacity
        } else {
            required.max(capacity.saturating_add(capacity / 2).min(MAX_STRING_LEN))
        };
        match self.grow(ledger, target, wide) {
            Err(AllocError::Limit) if target > required => {
                // The old buffer stays charged until the copy finishes. Take
                // the room that fits beside it, as other heap buffers do,
                // rather than copy the whole buffer again for each write.
                let ceiling = ledger.limit_bytes() - ledger.reserve_bytes();
                let available = ceiling.saturating_sub(ledger.used_bytes());
                let unit = if wide || matches!(self, Self::Utf16(_)) {
                    size_of::<u16>()
                } else {
                    1
                };
                let room = (available / unit).min(MAX_STRING_LEN).min(target);
                self.grow(ledger, room.max(required), wide)
            }
            result => result,
        }
    }

    fn grow(&mut self, ledger: &HeapLedger, capacity: usize, wide: bool) -> AllocResult<()> {
        match self {
            Self::Latin1(bytes) if wide => {
                let mut units = TrackedVec::new();
                units.try_reserve_exact(ledger, capacity)?;
                for &byte in bytes.iter() {
                    units.push_reserved(u16::from(byte));
                }
                *self = Self::Utf16(units);
                Ok(())
            }
            Self::Latin1(bytes) => bytes.try_reserve_exact(ledger, capacity - bytes.len()),
            Self::Utf16(units) => units.try_reserve_exact(ledger, capacity - units.len()),
        }
    }

    /// Adds `unit`, which [`Self::reserve`] made room for.
    #[inline]
    pub(crate) fn push_reserved(&mut self, unit: u16) {
        match self {
            Self::Latin1(bytes) => {
                bytes.push_reserved(u8::try_from(unit).expect("a unit above 0xFF in Latin-1"));
            }
            Self::Utf16(units) => units.push_reserved(unit),
        }
    }

    /// Adds Latin-1 `byte`, which [`Self::reserve`] made room for.
    #[inline]
    pub(crate) fn push_byte_reserved(&mut self, byte: u8) {
        match self {
            Self::Latin1(bytes) => bytes.push_reserved(byte),
            Self::Utf16(units) => units.push_reserved(u16::from(byte)),
        }
    }

    /// Adds Latin-1 `slice`, which [`Self::reserve`] made room for.
    #[inline]
    pub(crate) fn push_latin1_reserved(&mut self, slice: &[u8]) {
        match self {
            Self::Latin1(bytes) => bytes.extend_from_slice_reserved(slice),
            Self::Utf16(units) => {
                for &byte in slice {
                    units.push_reserved(u16::from(byte));
                }
            }
        }
    }

    /// Adds UTF-16 `slice`, which [`Self::reserve`] made room for (with `wide = true`
    /// if any unit is above 0xFF).
    #[inline]
    pub(crate) fn push_utf16_reserved(&mut self, slice: &[u16]) {
        match self {
            Self::Latin1(bytes) => {
                for &unit in slice {
                    bytes.push_reserved(u8::try_from(unit).expect("a unit above 0xFF in Latin-1"));
                }
            }
            Self::Utf16(units) => units.extend_from_slice_reserved(slice),
        }
    }

    pub(crate) fn get(&self, index: usize) -> Option<u16> {
        match self {
            Self::Latin1(bytes) => bytes.get(index).copied().map(u16::from),
            Self::Utf16(units) => units.get(index).copied(),
        }
    }

    /// The string of the units, in the buffer. A buffer with room for more
    /// than a quarter of its length again is copied to fit first, since the
    /// copy holds both for a moment.
    pub(crate) fn into_string(self, ledger: &HeapLedger) -> JsString {
        match self {
            Self::Latin1(bytes) if bytes.len() <= INLINE_LATIN1_CAPACITY => {
                let mut data = [0; INLINE_LATIN1_CAPACITY];
                data[..bytes.len()].copy_from_slice(&bytes);
                JsString::InlineLatin1 {
                    len: bytes.len() as u8,
                    is_ascii: bytes.is_ascii(),
                    data,
                }
            }
            Self::Utf16(units) if units.len() <= INLINE_UTF16_CAPACITY => {
                let mut data = [0; INLINE_UTF16_CAPACITY];
                data[..units.len()].copy_from_slice(&units);
                JsString::InlineUtf16 {
                    len: units.len() as u8,
                    data,
                }
            }
            Self::Latin1(mut bytes) => {
                fit(&mut bytes, ledger);
                let is_ascii = bytes.is_ascii();
                JsString::Latin1 {
                    data: bytes,
                    is_ascii,
                }
            }
            Self::Utf16(mut units) => {
                fit(&mut units, ledger);
                JsString::Utf16(units)
            }
        }
    }
}

fn fit<T>(buffer: &mut TrackedVec<T>, ledger: &HeapLedger) {
    if buffer.capacity() - buffer.len() > buffer.len() / 4 {
        buffer.shrink_to(ledger, buffer.len());
    }
}

/// The units copied or compared between two polls for a stop by code that
/// walks a whole string.
pub(crate) const POLL_UNITS: usize = 1 << 16;

/// A run of a string's units that sit together in memory.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Chunk<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

impl Chunk<'_> {
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.len(),
            Self::Utf16(units) => units.len(),
        }
    }
}

/// A string's units in order, one [`Chunk`] for each flat string or slice
/// that a rope joins.
pub(crate) struct StringChunks<'a> {
    arena: &'a Arena<JsString>,
    pending: [Option<StrId>; MAX_ROPE_DEPTH as usize + 1],
    count: usize,
}

impl<'a> StringChunks<'a> {
    pub(crate) fn new(arena: &'a Arena<JsString>, id: StrId) -> Self {
        let mut result = Self {
            arena,
            pending: [None; MAX_ROPE_DEPTH as usize + 1],
            count: 0,
        };
        result.push(id);
        result
    }

    fn push(&mut self, id: StrId) {
        self.pending[self.count] = Some(id);
        self.count += 1;
    }

    fn flat(s: &'a JsString, start: usize, len: usize) -> Chunk<'a> {
        let range = start..start + len;
        if let Some(bytes) = s.as_latin1() {
            Chunk::Latin1(&bytes[range])
        } else {
            Chunk::Utf16(&s.as_utf16().unwrap()[range])
        }
    }
}

impl<'a> Iterator for StringChunks<'a> {
    type Item = Chunk<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.count = self.count.checked_sub(1)?;
            let id = self.pending[self.count].take().unwrap();
            match self.arena.get(id).expect("missing string") {
                JsString::Slice {
                    base, start, len, ..
                } => {
                    let base = self.arena.get(*base).expect("missing string slice base");
                    return Some(Self::flat(base, *start as usize, *len as usize));
                }
                JsString::Rope { left, right, .. } => {
                    self.push(*right);
                    self.push(*left);
                }
                flat => return Some(Self::flat(flat, 0, flat.len() as usize)),
            }
        }
    }
}

/// The units of string `id` when they sit together in memory, as in a flat
/// string or a slice, and `None` for a rope.
pub(crate) fn flat_chunk(arena: &Arena<JsString>, id: StrId) -> Option<Chunk<'_>> {
    match arena.get(id).expect("missing string") {
        JsString::Rope { .. } => None,
        JsString::Slice {
            base, start, len, ..
        } => {
            let base = arena.get(*base).expect("missing string slice base");
            Some(StringChunks::flat(base, *start as usize, *len as usize))
        }
        flat => Some(StringChunks::flat(flat, 0, flat.len() as usize)),
    }
}

/// How the units of `a` and `b` compare, unit by unit, where they overlap.
fn compare_runs(a: Chunk<'_>, b: Chunk<'_>) -> std::cmp::Ordering {
    match (a, b) {
        (Chunk::Latin1(a), Chunk::Latin1(b)) => a.cmp(b),
        (Chunk::Utf16(a), Chunk::Utf16(b)) => a.cmp(b),
        (Chunk::Latin1(a), Chunk::Utf16(b)) => {
            a.iter().map(|&unit| u16::from(unit)).cmp(b.iter().copied())
        }
        (Chunk::Utf16(a), Chunk::Latin1(b)) => {
            a.iter().copied().cmp(b.iter().map(|&unit| u16::from(unit)))
        }
    }
}

fn split_chunk(chunk: Chunk<'_>, at: usize) -> (Chunk<'_>, Chunk<'_>) {
    match chunk {
        Chunk::Latin1(bytes) => {
            let (head, tail) = bytes.split_at(at);
            (Chunk::Latin1(head), Chunk::Latin1(tail))
        }
        Chunk::Utf16(units) => {
            let (head, tail) = units.split_at(at);
            (Chunk::Utf16(head), Chunk::Utf16(tail))
        }
    }
}

fn runs_equal(a: Chunk<'_>, b: Chunk<'_>) -> bool {
    match (a, b) {
        (Chunk::Latin1(a), Chunk::Latin1(b)) => a == b,
        (Chunk::Utf16(a), Chunk::Utf16(b)) => a == b,
        _ => compare_runs(a, b).is_eq(),
    }
}

/// Passes `each` the runs of `a` and `b` side by side, cut where either
/// string's pieces meet, until `each` says they differ. Then, or when one
/// string ends, it gives how the strings compare.
fn zip_runs(
    arena: &Arena<JsString>,
    a: StrId,
    b: StrId,
    mut each: impl FnMut(Chunk<'_>, Chunk<'_>) -> std::cmp::Ordering,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if let (Some(x), Some(y)) = (flat_chunk(arena, a), flat_chunk(arena, b)) {
        let shared = x.len().min(y.len());
        return each(split_chunk(x, shared).0, split_chunk(y, shared).0)
            .then(x.len().cmp(&y.len()));
    }
    let (mut left, mut right) = (StringChunks::new(arena, a), StringChunks::new(arena, b));
    let (mut x, mut y) = (left.next(), right.next());
    loop {
        let (run_x, run_y) = match (x, y) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(run_x), Some(run_y)) => (run_x, run_y),
        };
        let shared = run_x.len().min(run_y.len());
        let (head_x, rest_x) = split_chunk(run_x, shared);
        let (head_y, rest_y) = split_chunk(run_y, shared);
        let order = each(head_x, head_y);
        if order.is_ne() {
            return order;
        }
        x = if rest_x.len() == 0 {
            left.next()
        } else {
            Some(rest_x)
        };
        y = if rest_y.len() == 0 {
            right.next()
        } else {
            Some(rest_y)
        };
    }
}

/// How strings `a` and `b` compare in code unit order, a run at a time.
/// Joining keeps the runs of any string few, so this costs about what
/// comparing two flat strings does.
pub(crate) fn compare_strings(arena: &Arena<JsString>, a: StrId, b: StrId) -> std::cmp::Ordering {
    zip_runs(arena, a, b, compare_runs)
}

/// Whether strings `a` and `b` hold the same units, compared a run at a
/// time.
pub(crate) fn strings_equal(arena: &Arena<JsString>, a: StrId, b: StrId) -> bool {
    use std::cmp::Ordering;
    let len = |id| arena.get(id).expect("missing string").len();
    a == b
        || (len(a) == len(b)
            && zip_runs(arena, a, b, |x, y| {
                if runs_equal(x, y) {
                    Ordering::Equal
                } else {
                    Ordering::Less
                }
            })
            .is_eq())
}

/// Calls `each` with the chunks of string `id` in order, as
/// [`StringChunks`] yields them, until `each` fails. It recurses into left
/// sides only, so no deeper than [`MAX_ROPE_DEPTH`].
pub(crate) fn try_for_each_chunk<'a, E>(
    arena: &'a Arena<JsString>,
    mut id: StrId,
    each: &mut impl FnMut(Chunk<'a>) -> Result<(), E>,
) -> Result<(), E> {
    loop {
        match arena.get(id).expect("missing string") {
            JsString::Rope { left, right, .. } => {
                try_for_each_chunk(arena, *left, each)?;
                id = *right;
            }
            JsString::Slice {
                base, start, len, ..
            } => {
                let base = arena.get(*base).expect("missing string slice base");
                return each(StringChunks::flat(base, *start as usize, *len as usize));
            }
            flat => return each(StringChunks::flat(flat, 0, flat.len() as usize)),
        }
    }
}

/// Passes the units of string `id` to `each` in order, in runs of at most
/// [`POLL_UNITS`], and polls `interrupts` for a stop after every
/// [`POLL_UNITS`] units. Fails with [`AllocError::Interrupted`] once a poll
/// says stop.
pub(crate) fn for_each_run(
    strings: &Arena<JsString>,
    interrupts: &mut Interrupts,
    id: StrId,
    mut each: impl FnMut(Chunk<'_>),
) -> AllocResult<()> {
    for_each_run_until(strings, interrupts, id, |run| {
        each(run);
        ControlFlow::Continue(())
    })
    .map(drop)
}

/// Does as [`for_each_run`] does, counting toward the next poll from
/// `since_poll`, the units read since the last one, which it updates. Work
/// that spans several strings carries its count from one to the next.
pub(crate) fn for_each_run_counted(
    strings: &Arena<JsString>,
    interrupts: &mut Interrupts,
    id: StrId,
    since_poll: &mut usize,
    mut each: impl FnMut(Chunk<'_>),
) -> AllocResult<()> {
    walk_runs(strings, interrupts, id, since_poll, |run| {
        each(run);
        ControlFlow::Continue(())
    })
    .map(drop)
}

/// Does as [`for_each_run`] does until `each` breaks, and tells whether it
/// did.
pub(crate) fn for_each_run_until(
    strings: &Arena<JsString>,
    interrupts: &mut Interrupts,
    id: StrId,
    each: impl FnMut(Chunk<'_>) -> ControlFlow<()>,
) -> AllocResult<bool> {
    walk_runs(strings, interrupts, id, &mut 0, each)
}

fn walk_runs(
    strings: &Arena<JsString>,
    interrupts: &mut Interrupts,
    id: StrId,
    since_poll: &mut usize,
    mut each: impl FnMut(Chunk<'_>) -> ControlFlow<()>,
) -> AllocResult<bool> {
    enum End {
        Early,
        Stopped,
    }
    let walked = try_for_each_chunk(strings, id, &mut |chunk| {
        if *since_poll + chunk.len() < POLL_UNITS {
            *since_poll += chunk.len();
            return match each(chunk) {
                ControlFlow::Continue(()) => Ok(()),
                ControlFlow::Break(()) => Err(End::Early),
            };
        }
        let mut rest = chunk;
        loop {
            let room = POLL_UNITS - *since_poll;
            let (run, more) = match rest {
                Chunk::Latin1(bytes) if bytes.len() > room => {
                    let (run, more) = bytes.split_at(room);
                    (Chunk::Latin1(run), Some(Chunk::Latin1(more)))
                }
                Chunk::Utf16(units) if units.len() > room => {
                    let (run, more) = units.split_at(room);
                    (Chunk::Utf16(run), Some(Chunk::Utf16(more)))
                }
                whole => (whole, None),
            };
            if each(run).is_break() {
                return Err(End::Early);
            }
            *since_poll += run.len();
            if *since_poll == POLL_UNITS {
                *since_poll = 0;
                if interrupts.poll() {
                    return Err(End::Stopped);
                }
            }
            match more {
                Some(more) => rest = more,
                None => return Ok(()),
            }
        }
    });
    match walked {
        Ok(()) => Ok(false),
        Err(End::Early) => Ok(true),
        Err(End::Stopped) => Err(AllocError::Interrupted),
    }
}

pub struct StringUnits<'a> {
    chunks: StringChunks<'a>,
    leaf: Leaf<'a>,
}

enum Leaf<'a> {
    Empty,
    Latin1(std::slice::Iter<'a, u8>),
    Utf16(std::slice::Iter<'a, u16>),
}

impl<'a> StringUnits<'a> {
    pub fn new(arena: &'a Arena<JsString>, id: StrId) -> Self {
        Self {
            chunks: StringChunks::new(arena, id),
            leaf: Leaf::Empty,
        }
    }
}

impl Iterator for StringUnits<'_> {
    type Item = u16;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let next = match &mut self.leaf {
                Leaf::Empty => None,
                Leaf::Latin1(iter) => iter.next().map(|&b| u16::from(b)),
                Leaf::Utf16(iter) => iter.next().copied(),
            };
            if next.is_some() {
                return next;
            }
            self.leaf = match self.chunks.next()? {
                Chunk::Latin1(bytes) => Leaf::Latin1(bytes.iter()),
                Chunk::Utf16(units) => Leaf::Utf16(units.iter()),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_latin1_fits_without_a_buffer_charge() {
        assert!(size_of::<JsString>() <= 40);
        let ledger = HeapLedger::new(4096, 0).unwrap();
        let baseline = ledger.used_bytes();
        let small = [0xff; INLINE_LATIN1_CAPACITY];
        let string = JsString::from_latin1(&ledger, &small).unwrap();
        assert_eq!(string.as_latin1(), Some(small.as_slice()));
        assert!(!string.is_ascii());
        assert_eq!(ledger.used_bytes(), baseline);

        let wide = [0xd800; INLINE_UTF16_CAPACITY];
        let string = JsString::from_utf16(&ledger, &wide).unwrap();
        assert_eq!(string.as_utf16(), Some(wide.as_slice()));
        assert_eq!(ledger.used_bytes(), baseline);

        let large = [b'x'; INLINE_LATIN1_CAPACITY + 1];
        let string = JsString::from_latin1(&ledger, &large).unwrap();
        assert_eq!(string.as_latin1(), Some(large.as_slice()));
        assert!(string.is_ascii());
        assert_eq!(ledger.used_bytes() - baseline, large.len());
        drop(string);
        assert_eq!(ledger.used_bytes(), baseline);
    }

    #[test]
    fn a_strings_extent_is_its_length_width_and_depth() {
        let ledger = HeapLedger::new(4096, 0).unwrap();
        let id = StrId::from_parts(0, 0);
        let strings = [
            JsString::from_latin1(&ledger, b"ab").unwrap(),
            JsString::from_latin1(&ledger, &[b'x'; INLINE_LATIN1_CAPACITY + 1]).unwrap(),
            JsString::from_utf16(&ledger, &[0x100]).unwrap(),
            JsString::from_utf16(&ledger, &[0x100; INLINE_UTF16_CAPACITY + 1]).unwrap(),
            JsString::Rope {
                left: id,
                right: id,
                len: 70,
                is_wide: true,
                depth: 5,
            },
            JsString::Slice {
                base: id,
                start: 3,
                len: 2000,
                is_wide: false,
            },
        ];
        for string in &strings {
            let extent = (string.len(), string.is_wide(), string.depth());
            assert_eq!(string.extent(), extent, "{string:?}");
        }
    }

    #[test]
    fn lengths_past_the_limit_fail_before_any_charge() {
        let ledger = HeapLedger::new(4096, 0).unwrap();
        let baseline = ledger.used_bytes();
        assert_eq!(string_len(MAX_STRING_LEN), Ok(MAX_STRING_LEN as u32));
        assert_eq!(
            string_len(MAX_STRING_LEN + 1),
            Err(AllocError::StringLength)
        );
        let past = MAX_STRING_LEN + 1;
        let result = JsString::from_latin1_iter(&ledger, past, std::iter::empty());
        assert_eq!(result.unwrap_err(), AllocError::StringLength);
        let result = JsString::from_units(&ledger, past, true, std::iter::empty());
        assert_eq!(result.unwrap_err(), AllocError::StringLength);

        let mut buffer = UnitBuffer::default();
        buffer.reserve(&ledger, 2, false).unwrap();
        buffer.push_latin1_reserved(b"ab");
        let used = ledger.used_bytes();
        for (additional, wide) in [(MAX_STRING_LEN - 1, false), (usize::MAX, true)] {
            let result = buffer.reserve(&ledger, additional, wide);
            assert_eq!(result, Err(AllocError::StringLength));
        }
        assert_eq!(ledger.used_bytes(), used);
        assert!(used - baseline < 64);
    }

    /// Near the cap, a buffer that can't grow by half again takes the room
    /// left beside it, so writing a unit at a time copies it a few times
    /// only, as far from the cap.
    #[test]
    fn unit_buffers_take_the_room_left_near_the_cap() {
        for wide in [false, true] {
            let ledger = HeapLedger::new(1 << 20, 0).unwrap();
            let mut buffer = UnitBuffer::default();
            let mut grows = 0;
            let mut capacity = 0;
            while buffer.reserve(&ledger, 1, wide).is_ok() {
                buffer.push_reserved(if wide { 0x100 } else { 0x78 });
                if buffer.capacity() != capacity {
                    grows += 1;
                    capacity = buffer.capacity();
                }
            }
            assert!(grows < 64, "{grows} grows");
            // The last growth held both buffers, so about half the cap.
            let bytes = buffer.len() * if wide { 2 } else { 1 };
            assert!(bytes > (1 << 20) / 2 - 4096, "{bytes} bytes");
        }
    }

    /// A buffer never has room past the limit, so the writes that check
    /// `has_room` instead of calling `reserve` can't pass it either.
    #[test]
    fn unit_buffers_grow_to_the_limit_at_most() {
        let ledger = HeapLedger::new(2 << 30, 0).unwrap();
        let mut buffer = UnitBuffer::default();
        // Reserving leaves the pages untouched, so this costs no memory.
        let most = MAX_STRING_LEN * 2 / 3 + 1;
        buffer.reserve(&ledger, most, false).unwrap();
        assert_eq!(buffer.capacity(), most);
        buffer.reserve(&ledger, most + 1, false).unwrap();
        assert_eq!(buffer.capacity(), MAX_STRING_LEN);
        assert!(!buffer.has_room(MAX_STRING_LEN + 1, false));
    }
}
