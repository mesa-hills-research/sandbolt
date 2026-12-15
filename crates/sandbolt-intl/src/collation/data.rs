use super::{COMMON, Element, HAN_REF, HAN_START, Point, STEP, tables};

// Give all collation readers the same allocation across codegen units.
static BLOB: &[u8] = include_bytes!("../../data/collation.bin");
// Offsets in the header are lengths of the consecutive pools. All weights,
// indexes, and context code points use little-endian fields of fixed width.
const INDEX: usize = 32;
const ROW_WIDTH: usize = 25;
const CE_WIDTH: usize = 5;
const STROKE_TOKEN: u32 = 0x9fff00;
const STROKE_SHIFT: u32 = 25;
const ELEMENTS: usize = INDEX + ROW_WIDTH * read32(BLOB, 0);
const EXPANSIONS: usize = ELEMENTS + read32(BLOB, 4);
const CONTEXTS: usize = EXPANSIONS + read32(BLOB, 8);
const STRENGTHS: usize = CONTEXTS + read32(BLOB, 12);
const RADICALS: usize = STRENGTHS + read32(BLOB, 16);
const PRIMARY: usize = RADICALS + read32(BLOB, 20);
const TOKENS: usize = PRIMARY + read32(BLOB, 24);
const TABLES: usize = TOKENS + read32(BLOB, 28);

const fn read32(buf: &[u8], at: usize) -> usize {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize
}

fn read24(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], 0])
}

fn read64(buf: &[u8], pos: usize, count: usize) -> u64 {
    let mut bytes = [0; 8];
    bytes[..count].copy_from_slice(&buf[pos..pos + count]);
    u64::from_le_bytes(bytes)
}

#[derive(Clone, Copy)]
pub(super) struct Data {
    flags: u8,
    singles: &'static [u8],
    heads: &'static [u8],
    items: &'static [u8],
    ranks: &'static [u8],
    suppressed: &'static [u8],
}

impl Data {
    pub(super) fn get(index: u16) -> Self {
        let at = INDEX + usize::from(index) * ROW_WIDTH;
        let mut pos = TABLES + read32(BLOB, at + 21);
        let mut field = |index| {
            let len = read32(BLOB, at + index);
            let result = &BLOB[pos..pos + len];
            pos += len;
            result
        };
        Self {
            flags: BLOB[at],
            singles: field(1),
            heads: field(5),
            items: field(9),
            ranks: field(13),
            suppressed: field(17),
        }
    }

    pub(super) fn upper_first(self) -> bool {
        self.flags & 1 != 0
    }

    pub(super) fn case_level(self) -> bool {
        self.flags & 2 != 0
    }

    pub(super) fn shifted(self) -> bool {
        self.flags & 4 != 0
    }

    pub(super) fn backwards(self) -> bool {
        self.flags & 8 != 0
    }

    pub(super) fn tertiary_only(self) -> bool {
        self.flags & 32 != 0
    }

    pub(super) fn radical(self, cp: u32) -> Option<u64> {
        if self.flags & 16 == 0 {
            return None;
        }
        radical_rank(cp).map(|rank| (0x83_00_00 + u64::from(rank)) * STEP)
    }

    pub(super) fn single(self, cp: u32) -> Option<Weights> {
        let token = page_value(self.singles, cp)?;
        if (STROKE_TOKEN..0xa00000).contains(&token) {
            let bucket = u64::from(token - STROKE_TOKEN);
            let radical = u64::from(radical_rank(cp).expect("stroke weight for unified ideograph"));
            let p = HAN_START * STEP + (bucket << STROKE_SHIFT) + ((radical + 1) << 8);
            return Some(Weights::One(Element { p, ..COMMON }));
        }
        Some(Weights::from_id(token))
    }

    pub(super) fn contractions(self, cp: u32) -> impl Iterator<Item = Context> {
        let items = match index_of(self.heads, 6, cp) {
            Some(i) => {
                let start = read24(self.heads, i * 6 + 3) as usize * 6;
                let end = read24(self.heads, i * 6 + 9) as usize * 6;
                &self.items[start..end]
            }
            None => &[],
        };
        items.chunks_exact(6).map(|row| {
            let at = CONTEXTS + read24(row, 0) as usize;
            let pre = usize::from(BLOB[at]) * 3;
            let end = usize::from(BLOB[at + 1]) * 3 + at + 2 + pre;
            Context {
                prefix: &BLOB[at + 2..at + 2 + pre],
                suffix: &BLOB[at + 2 + pre..end],
                id: read24(row, 3),
            }
        })
    }

    pub(super) fn suppresses(self, cp: u32) -> bool {
        index_of(self.suppressed, 3, cp).is_some()
    }

    pub(super) fn reordered(self, p: u64) -> u64 {
        let at = tables::GROUPS.partition_point(|&bound| u64::from(bound) * STEP <= p);
        let group = at.saturating_sub(1);
        let rank = usize::from(self.ranks.get(group).copied().unwrap_or(group as u8));
        ((rank as u64) << 52) | p
    }
}

fn radical_rank(cp: u32) -> Option<u32> {
    page_value(&BLOB[RADICALS..PRIMARY], cp)
}

fn read16(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

fn page_value(table: &[u8], cp: u32) -> Option<u32> {
    let end = 2 + usize::from(read16(table, 0)) * 5;
    let (rows, rest) = table[2..end].as_chunks::<5>();
    debug_assert!(rest.is_empty());
    let page = (cp >> 6) as u16;
    let pos = rows
        .binary_search_by_key(&page, |row| read16(row, 0))
        .ok()?;
    let start = end + read24(&rows[pos], 2) as usize;
    let mode = table[start];
    let (rank, at) = if mode & 0x80 != 0 {
        ((cp & 63) as usize, start + 1)
    } else {
        let mask = read64(table, start + 1, 8);
        let bit = 1u64 << (cp & 63);
        if mask & bit == 0 {
            return None;
        }
        ((mask & (bit - 1)).count_ones() as usize, start + 9)
    };
    Some(match mode & 0x7f {
        0 => read24(table, at).wrapping_add_signed(i32::from(table[at + 3] as i8) * rank as i32),
        24 => read24(table, at + rank * 3),
        width => {
            let width = usize::from(width);
            let bit = rank * width;
            let offset = bit / 8;
            let shift = bit % 8;
            let count = (width + shift).div_ceil(8);
            let bits = read64(table, at + 3 + offset, count) >> shift;
            read24(table, at) + (bits as u32 & ((1 << width) - 1))
        }
    })
}

fn index_of(rows: &[u8], stride: usize, key: u32) -> Option<usize> {
    let mut lo = 0;
    let mut hi = rows.len() / stride;
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        match read24(rows, m * stride).cmp(&key) {
            std::cmp::Ordering::Equal => return Some(m),
            std::cmp::Ordering::Less => lo = m + 1,
            std::cmp::Ordering::Greater => hi = m,
        }
    }
    None
}

pub(super) struct Context {
    prefix: &'static [u8],
    suffix: &'static [u8],
    id: u32,
}

impl Context {
    pub(super) fn rank(&self) -> (usize, usize) {
        (self.suffix.len(), self.prefix.len())
    }

    pub(super) fn prefix_matches(&self, input: &[Point]) -> bool {
        let len = self.prefix.len() / 3;
        input.len() >= len
            && self
                .prefix
                .chunks_exact(3)
                .zip(&input[input.len() - len..])
                .all(|(c, &point)| read24(c, 0) == point.code())
    }

    pub(super) fn suffix(&self) -> impl Iterator<Item = u32> {
        self.suffix.chunks_exact(3).map(|c| read24(c, 0))
    }

    pub(super) fn weights(&self) -> Weights {
        Weights::from_id(self.id)
    }
}

pub(super) enum Weights {
    None,
    One(Element),
    Many(&'static [u8]),
}

impl Weights {
    fn from_id(id: u32) -> Self {
        match id {
            0 => Self::None,
            1..0xc00000 => Self::One(element(id)),
            n => {
                let at = EXPANSIONS + (n - 0xc00000) as usize;
                let len = usize::from(BLOB[at]);
                Self::Many(&BLOB[at + 1..at + 1 + 2 * len])
            }
        }
    }
}

impl Iterator for Weights {
    type Item = Element;

    fn next(&mut self) -> Option<Self::Item> {
        match *self {
            Self::None => None,
            Self::One(ce) => {
                *self = Self::None;
                Some(ce)
            }
            Self::Many([]) => None,
            Self::Many(data) => {
                *self = Self::Many(&data[2..]);
                let token = TOKENS + 3 * usize::from(read16(data, 0));
                Some(element(read24(BLOB, token)))
            }
        }
    }
}

fn element(id: u32) -> Element {
    if id < 0x900000 {
        return Element {
            p: u64::from(id) * STEP,
            ..COMMON
        };
    }
    if id < 0xa00000 {
        return Element {
            p: HAN_START * STEP + u64::from(id - 0x900000),
            ..COMMON
        };
    }
    let at = ELEMENTS + (id - 0xa00000) as usize * CE_WIDTH;
    let token = read24(BLOB, at);
    let p = match token {
        0..0xf00000 => u64::from(token) * STEP,
        0xf00000..0xf40000 => HAN_REF + u64::from(token - 0xf00000) * STEP,
        _ => read64(BLOB, PRIMARY + 6 * (token - 0xf40000) as usize, 6),
    };
    let weak = STRENGTHS + 4 * usize::from(read16(BLOB, at + 3));
    let weak = read32(BLOB, weak) as u32;
    Element {
        p,
        s: u64::from(weak & 0x1fff),
        t: u64::from((weak >> 13) & 0x3ff),
        c: ((weak >> 23) & 3) as u8,
        q: (weak >> 25) as u8,
    }
}
