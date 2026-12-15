use std::cmp::Ordering;

use crate::props::{byte, indexed_offset};
use crate::tables::{
    UNICODE_CC_INDEX, UNICODE_CC_TABLE, UNICODE_COMP_TABLE, UNICODE_DECOMP_DATA,
    UNICODE_DECOMP_TABLE1, UNICODE_DECOMP_TABLE2,
};
use crate::{UnicodeError, UnicodeNormalization};

const DECOMP_LEN_MAX: usize = 18;
const HANGUL: u32 = 0xac00;
const HANGUL_END: u32 = 0xd7a4;
const JAMO_LEADING: u32 = 0x1100;
const JAMO_VOWEL: u32 = 0x1161;
const JAMO_TRAILING: u32 = 0x11a7;
const JAMO_VOWEL_COUNT: u32 = 21;
const JAMO_TRAILING_COUNT: u32 = 28;
const JAMO_BLOCK: u32 = JAMO_VOWEL_COUNT * JAMO_TRAILING_COUNT;

fn short_code(c: u8) -> u32 {
    match c {
        0..=0x7f => c.into(),
        0x80..=0xcf => u32::from(c) - 0x80 + 0x300,
        0xd0 => 0x2044,
        0xd1 => 0x2215,
        _ => unreachable!("invalid short code in decomposition table"),
    }
}

fn le16(data: &[u8], offset: usize) -> u32 {
    u16::from_le_bytes([data[offset], data[offset + 1]]).into()
}

#[derive(Clone, Copy)]
struct Entry(u32);

impl Entry {
    fn start(self) -> u32 {
        self.0 >> 14
    }

    fn len(self) -> usize {
        ((self.0 >> 7) & 0x7f) as usize
    }

    fn kind(self) -> usize {
        ((self.0 >> 1) & 0x3f) as usize
    }

    fn is_compat(self) -> bool {
        self.0 & 1 != 0
    }

    fn expand(self, result: &mut [u32; DECOMP_LEN_MAX], idx: usize, offset: usize) -> usize {
        let base = usize::from(UNICODE_DECOMP_TABLE2[idx]);
        let kind = self.kind();
        if kind == 0 {
            result[0] = base as u32;
            return 1;
        }
        let data = &UNICODE_DECOMP_DATA[base..];
        match kind {
            // Arrays of 16-bit, 18-bit, or short code points. A zero marks a hole.
            1..=14 => {
                let len = match kind {
                    1..=7 => kind,
                    8..=9 => kind - 7,
                    _ => kind - 9,
                };
                let upper = self.len() * len * 2;
                for (i, dst) in result[..len].iter_mut().enumerate() {
                    let k = offset * len + i;
                    *dst = match kind {
                        1..=7 => le16(data, 2 * k),
                        8..=9 => {
                            le16(data, 2 * k)
                                | (u32::from((data[upper + k / 4] >> (2 * (k % 4))) & 3) << 16)
                        }
                        _ => short_code(data[k]),
                    };
                    if *dst == 0 {
                        return 0;
                    }
                }
                len
            }
            // A fixed sequence with one code point incremented by the offset.
            15..=21 => {
                let (len, pos) = if kind == 15 {
                    (1, 0)
                } else {
                    let len = 2 + ((kind - 16) >> 1);
                    (len, ((kind - 16) & 1) + usize::from(len > 2))
                };
                for (i, dst) in result[..len].iter_mut().enumerate() {
                    *dst = le16(data, 2 * i) + if i == pos { offset as u32 } else { 0 };
                }
                len
            }
            // Bytes relative to a 16-bit base, with 0xff reserved for space.
            22..=30 => {
                let len = if kind == 30 { 18 } else { kind - 21 };
                let base = le16(data, 0);
                let data = &data[2 + offset * len..];
                for (dst, &b) in result[..len].iter_mut().zip(data) {
                    *dst = if b == 0xff { 0x20 } else { base + u32::from(b) };
                }
                len
            }
            31 => {
                let pos = 3 * offset;
                result[0] = le16(data, pos);
                if result[0] == 0 {
                    return 0;
                }
                result[1] = short_code(data[pos + 2]);
                2
            }
            32 => {
                result[0] = le16(data, 0);
                result[1] = le16(data, 4 + 2 * offset);
                result[2] = le16(data, 2);
                3
            }
            33 | 34 => {
                // The same entry encodes both upper and lower case.
                let (mut c, pos) = if kind == 33 {
                    let p = offset & !1;
                    (short_code(data[p]), p + 1)
                } else {
                    let p = 3 * (offset >> 1);
                    (le16(data, p), p + 2)
                };
                if offset & 1 != 0 {
                    c += if c < 0x100 || (0x410..=0x42f).contains(&c) {
                        0x20
                    } else {
                        1
                    };
                }
                result[0] = c;
                result[1] = short_code(data[pos]);
                2
            }
            _ => unreachable!("invalid decomposition kind"),
        }
    }
}

fn decompose_char(c: u32, compat: bool, result: &mut [u32; DECOMP_LEN_MAX]) -> usize {
    let idx = UNICODE_DECOMP_TABLE1.binary_search_by(|&entry| {
        let entry = Entry(entry);
        if c < entry.start() {
            Ordering::Greater
        } else if c >= entry.start() + entry.len() as u32 {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    });
    let Ok(idx) = idx else {
        return 0;
    };
    let entry = Entry(UNICODE_DECOMP_TABLE1[idx]);
    if !compat && entry.is_compat() {
        return 0;
    }
    entry.expand(result, idx, (c - entry.start()) as usize)
}

/// Emits the recursive canonical decomposition of one code point in source order.
pub fn canonical_decompose<E>(c: u32, mut emit: impl FnMut(u32) -> Result<(), E>) -> Result<(), E> {
    fn visit<E>(c: u32, emit: &mut impl FnMut(u32) -> Result<(), E>) -> Result<(), E> {
        if (HANGUL..HANGUL_END).contains(&c) {
            let offset = c - HANGUL;
            let trailing = offset % JAMO_TRAILING_COUNT;
            emit(JAMO_LEADING + offset / JAMO_BLOCK)?;
            emit(JAMO_VOWEL + (offset % JAMO_BLOCK) / JAMO_TRAILING_COUNT)?;
            if trailing != 0 {
                emit(JAMO_TRAILING + trailing)?;
            }
        } else {
            let mut result = [0; DECOMP_LEN_MAX];
            let len = decompose_char(c, false, &mut result);
            if len != 0 {
                for &item in &result[..len] {
                    visit(item, emit)?;
                }
            } else {
                emit(c)?;
            }
        }
        Ok(())
    }
    visit(c, &mut emit)
}

#[cfg(test)]
thread_local! {
    /// How many times [`ccc`] ran on this thread.
    pub(crate) static CCC_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The largest capacity the sort's scratch took on this thread.
    pub(crate) static SCRATCH_PEAK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns the canonical combining class of a code point.
pub fn ccc(c: u32) -> u32 {
    #[cfg(test)]
    CCC_LOOKUPS.with(|lookups| lookups.set(lookups.get() + 1));
    let Some((mut start, pos)) = indexed_offset(c, &UNICODE_CC_INDEX) else {
        return 0;
    };
    let mut data = &UNICODE_CC_TABLE[pos..];
    loop {
        let b = byte(&mut data);
        let kind = b >> 6;
        let len = match b & 0x3f {
            n @ 0..=47 => n,
            n @ 48..=55 => 48 + (((n - 48) << 8) | byte(&mut data)),
            n => 48 + (1 << 11) + (((n - 56) << 8) | (byte(&mut data) << 8) | byte(&mut data)),
        } + 1;
        let class = match kind {
            0 | 1 => byte(&mut data),
            2 => 0,
            _ => 230,
        };
        let end = start + len;
        if c < end {
            return class + if kind == 1 { c - start } else { 0 };
        }
        start = end;
    }
}

/// The work between two calls of a caller's poll.
const POLL_WORK: usize = 1 << 16;

/// Counts work toward the caller's poll and stops once it says to.
struct Poll<'a> {
    poll: &'a mut dyn FnMut() -> bool,
    work: usize,
}

/// The caller's poll said stop.
struct Stopped;

impl Poll<'_> {
    fn work(&mut self, units: usize) -> Result<(), Stopped> {
        self.work += units;
        if self.work >= POLL_WORK {
            self.work = 0;
            if (self.poll)() {
                return Err(Stopped);
            }
        }
        Ok(())
    }
}

/// Sorts each run of combining marks by canonical combining class. The sort
/// is stable and looks up each mark's class only once.
///
/// Runs of up to 32 marks are sorted on the stack. Longer runs use a
/// counting sort. A code point needs only 21 bits, so the high byte of each
/// mark is free to hold its class. The sort uses one `scratch` slot per
/// mark to stay within the memory bound of [`normalize_polled`].
fn sort_cc(
    buf: &mut [u32],
    scratch: &mut Vec<u32>,
    poll: &mut Poll<'_>,
) -> Result<Result<(), UnicodeError>, Stopped> {
    let mut i = 0;
    while i < buf.len() {
        poll.work(1)?;
        let class = ccc(buf[i]);
        if class == 0 {
            i += 1;
            continue;
        }
        let start = i;
        let mut small = [(0u32, 0u32); 32];
        let mut marks = 0;
        let mut class = class;
        while class != 0 {
            if let Some(slot) = small.get_mut(marks) {
                *slot = (class, buf[i]);
            }
            buf[i] |= class << 24;
            marks += 1;
            i += 1;
            poll.work(1)?;
            class = buf.get(i).map_or(0, |&c| ccc(c));
        }
        let run = &mut buf[start..i];
        if marks <= small.len() {
            let small = &mut small[..marks];
            for k in 1..small.len() {
                let mut j = k;
                while j > 0 && small[j].0 < small[j - 1].0 {
                    small.swap(j, j - 1);
                    j -= 1;
                }
            }
            for (slot, &(_, c)) in run.iter_mut().zip(small.iter()) {
                *slot = c;
            }
            continue;
        }
        let mut starts = [0usize; 256];
        for &c in run.iter() {
            starts[(c >> 24) as usize] += 1;
            poll.work(1)?;
        }
        let mut next = 0;
        for start in &mut starts {
            let count = *start;
            *start = next;
            next += count;
        }
        if scratch.capacity() < marks {
            *scratch = Vec::new();
            if let Err(error) = scratch.try_reserve_exact(marks) {
                return Ok(Err(error.into()));
            }
            #[cfg(test)]
            SCRATCH_PEAK.with(|peak| peak.set(peak.get().max(scratch.capacity())));
        }
        scratch.clear();
        scratch.resize(marks, 0);
        for &c in run.iter() {
            let class = (c >> 24) as usize;
            scratch[starts[class]] = c & 0x00ff_ffff;
            starts[class] += 1;
            poll.work(1)?;
        }
        run.copy_from_slice(scratch);
    }
    Ok(Ok(()))
}

fn decompose(buf: &mut Vec<u32>, src: &[u32], compat: bool) -> Result<(), UnicodeError> {
    let mut result = [0; DECOMP_LEN_MAX];
    for &c in src {
        if (HANGUL..HANGUL_END).contains(&c) {
            let offset = c - HANGUL;
            let trailing = offset % JAMO_TRAILING_COUNT;
            buf.try_reserve(2 + usize::from(trailing != 0))?;
            buf.push(JAMO_LEADING + offset / JAMO_BLOCK);
            buf.push(JAMO_VOWEL + (offset % JAMO_BLOCK) / JAMO_TRAILING_COUNT);
            if trailing != 0 {
                buf.push(JAMO_TRAILING + trailing);
            }
        } else {
            let len = decompose_char(c, compat, &mut result);
            if len != 0 {
                decompose(buf, &result[..len], compat)?;
            } else {
                buf.try_reserve(1)?;
                buf.push(c);
            }
        }
    }
    Ok(())
}

fn compose_pair(c0: u32, c1: u32) -> Option<u32> {
    if (JAMO_LEADING..JAMO_LEADING + 19).contains(&c0)
        && (JAMO_VOWEL..JAMO_VOWEL + JAMO_VOWEL_COUNT).contains(&c1)
    {
        return Some(
            HANGUL + (c0 - JAMO_LEADING) * JAMO_BLOCK + (c1 - JAMO_VOWEL) * JAMO_TRAILING_COUNT,
        );
    }
    if (HANGUL..HANGUL_END).contains(&c0)
        && (c0 - HANGUL).is_multiple_of(JAMO_TRAILING_COUNT)
        && (JAMO_TRAILING..JAMO_TRAILING + JAMO_TRAILING_COUNT).contains(&c1)
    {
        return Some(c0 + c1 - JAMO_TRAILING);
    }
    let mut result = [0; DECOMP_LEN_MAX];
    let mut composed = None;
    UNICODE_COMP_TABLE
        .binary_search_by(|&packed| {
            let idx = usize::from(packed >> 6);
            let offset = usize::from(packed & 0x3f);
            let entry = Entry(UNICODE_DECOMP_TABLE1[idx]);
            entry.expand(&mut result, idx, offset);
            let cmp = (c0.wrapping_sub(result[0]) as i32)
                .cmp(&0)
                .then_with(|| (c1.wrapping_sub(result[1]) as i32).cmp(&0));
            if cmp == Ordering::Equal {
                composed = Some(entry.start() + offset as u32);
            }
            cmp.reverse()
        })
        .ok()?;
    composed
}

fn compose(buf: &mut Vec<u32>, poll: &mut Poll<'_>) -> Result<(), Stopped> {
    let mut out_len = 1;
    'next: for i in 1..buf.len() {
        poll.work(1)?;
        let c = buf[i];
        let mut last_class = ccc(c);
        for j in (0..out_len).rev() {
            poll.work(1)?;
            let class = ccc(buf[j]);
            if class == 0 {
                if let Some(composed) = compose_pair(buf[j], c) {
                    buf[j] = composed;
                    continue 'next;
                }
                break;
            }
            if class >= last_class {
                break;
            }
            last_class = 256;
        }
        buf[out_len] = c;
        out_len += 1;
    }
    buf.truncate(out_len);
    Ok(())
}

/// Returns an upper bound on the number of code points after normalizing
/// `src` to `form`. Each ASCII code point or surrogate contributes one. For
/// other code points the bound uses the longest possible decomposition.
/// That's four code points for canonical decomposition and 18 for
/// compatibility decomposition (U+FDFA).
pub fn normalized_len_bound(src: &[u32], form: UnicodeNormalization) -> usize {
    use UnicodeNormalization::{Nfc, Nfd};
    let longest = if matches!(form, Nfc | Nfd) { 4 } else { 18 };
    src.iter().fold(0usize, |sum, &c| {
        let len = if c < 128 || (0xd800..0xe000).contains(&c) {
            1
        } else {
            longest
        };
        sum.saturating_add(len)
    })
}

/// Normalizes code points and preserves values such as unpaired UTF-16
/// surrogates.
pub fn normalize(src: &[u32], form: UnicodeNormalization) -> Result<Vec<u32>, UnicodeError> {
    Ok(normalize_polled(src, form, &mut || false)?.expect("a poll that never stops"))
}

/// Normalizes code points as [`normalize`] does and calls `poll` about once
/// per 64 K steps. Returns `None` when `poll` returns true. The work grows
/// with the input. The buffers use at most two four-byte units per code
/// point in [`normalized_len_bound`].
pub fn normalize_polled(
    src: &[u32],
    form: UnicodeNormalization,
    poll: &mut dyn FnMut() -> bool,
) -> Result<Option<Vec<u32>>, UnicodeError> {
    use UnicodeNormalization::{Nfc, Nfd, Nfkc, Nfkd};
    let mut poll = Poll { poll, work: 0 };
    let mut bound = 0usize;
    for part in src.chunks(POLL_WORK) {
        bound = bound.saturating_add(normalized_len_bound(part, form));
        if poll.work(part.len()).is_err() {
            return Ok(None);
        }
    }
    if form == Nfc {
        // Latin-1 text is already in NFC. Checking and copying it polls too.
        let mut latin1 = true;
        for part in src.chunks(POLL_WORK) {
            if !part.iter().all(|&c| c < 0x100) {
                latin1 = false;
                break;
            }
            if poll.work(part.len()).is_err() {
                return Ok(None);
            }
        }
        if latin1 {
            let mut buf = Vec::new();
            buf.try_reserve_exact(src.len())?;
            for part in src.chunks(POLL_WORK) {
                buf.extend_from_slice(part);
                if poll.work(part.len()).is_err() {
                    return Ok(None);
                }
            }
            return Ok(Some(buf));
        }
    }
    // Decomposing never grows the buffer past this, so it never moves.
    let mut buf = Vec::new();
    buf.try_reserve_exact(bound)?;
    for part in src.chunks(POLL_WORK) {
        decompose(&mut buf, part, matches!(form, Nfkc | Nfkd))?;
        if poll.work(part.len()).is_err() {
            return Ok(None);
        }
    }
    let mut scratch = Vec::new();
    match sort_cc(&mut buf, &mut scratch, &mut poll) {
        Ok(result) => result?,
        Err(Stopped) => return Ok(None),
    }
    drop(scratch);
    if buf.len() > 1 && !matches!(form, Nfd | Nfkd) && compose(&mut buf, &mut poll).is_err() {
        return Ok(None);
    }
    Ok(Some(buf))
}
