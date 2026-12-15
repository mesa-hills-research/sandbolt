// The dictionary algorithms follow Ekuma 0.2.0 (0BSD) and ICU4C.

use sandbolt_unicode::{UnicodeNormalization, canonical_combining_class, normalize};

use super::data::{Compatibility, Dictionary, Word};
use super::{Boundary, Text, WordPoint, class, word};

/// A code point in a dictionary run and its UTF-16 offset in the source.
#[derive(Clone, Copy, Debug)]
pub struct DictionaryPoint {
    cp: u32,
    start: u32,
    last_word: u8,
}

/// Text and fallible scratch storage for a rule word and its dictionary breaks.
/// The caller supplies empty buffers and can charge them to its own allocator.
pub trait WordSource {
    type Error;

    fn unit(&mut self, i: u32) -> Result<Option<u16>, Self::Error>;
    fn tick(&mut self) -> Result<(), Self::Error>;
    fn push_point(&mut self, point: DictionaryPoint) -> Result<(), Self::Error>;
    fn points(&mut self) -> &mut [DictionaryPoint];
    fn clear_points(&mut self);
    fn push_break(&mut self, end: u32) -> Result<(), Self::Error>;
    fn breaks(&mut self) -> &mut [u32];
    fn out_of_memory(&self) -> Self::Error;
}

/// Finds the next rule word and adds its internal dictionary breaks in order.
/// The subdivisions inherit the rule word's `word_like` status.
pub fn word_boundaries<S: WordSource>(
    source: &mut S,
    start: u32,
) -> Result<Option<Boundary>, S::Error> {
    let mut text = Text(|i| source.unit(i));
    let Some((first, next)) = text.at(start)? else {
        return Ok(None);
    };
    let rule = word(&mut text, start, first, next, true)?;
    if let Some(mut i) = rule.dictionary_start {
        while i < rule.boundary.end {
            let (first, next) = at(source, i)?;
            let point = WordPoint::of(first, true);
            if !point.starts_dictionary() {
                i = next;
                continue;
            }
            let engine = point.dictionary.engine();
            if !engine.has_trie() {
                // ICU's fallback consumes the script of the character that
                // needed a dictionary, including any continuation characters.
                let script = script_of(first);
                i = next;
                while i < rule.boundary.end {
                    let (cp, next) = at(source, i)?;
                    if script_of(cp) != script {
                        break;
                    }
                    i = next;
                }
                continue;
            }
            let mut end = next;
            let is_cj = engine == Dictionary::Cj;
            let mut normalize_run = is_cj && Compatibility::of(first) == Compatibility::No;
            while end < rule.boundary.end {
                let (cp, next) = at(source, end)?;
                if Dictionary::of(cp).engine() != engine {
                    break;
                }
                normalize_run |= is_cj && Compatibility::of(cp) == Compatibility::No;
                end = next;
            }
            source.clear_points();
            if normalize_run {
                normalized_points(source, i, end)?;
            } else {
                let mut j = i;
                while j < end {
                    let (cp, next) = at(source, j)?;
                    push_point(source, cp, j)?;
                    j = next;
                }
            }
            if is_cj {
                cj_breaks(source, i)?;
            } else {
                southeast_asian_breaks(source, engine)?;
            }
            i = end;
        }
    }
    Ok(Some(rule.boundary))
}

fn script_of(cp: u32) -> usize {
    class(include_bytes!("../../data/segment-script.bin"), cp)
}

fn at<S: WordSource>(source: &mut S, i: u32) -> Result<(u32, u32), S::Error> {
    Ok(Text(|j| source.unit(j)).at(i)?.expect("within rule word"))
}

fn push_point<S: WordSource>(source: &mut S, cp: u32, start: u32) -> Result<(), S::Error> {
    source.push_point(DictionaryPoint {
        cp,
        start,
        last_word: 0,
    })
}

impl Dictionary {
    fn engine(self) -> Self {
        match self {
            Self::Han => Self::Cj,
            Self::Complex => Self::Other,
            _ => self,
        }
    }

    pub(super) fn has_trie(self) -> bool {
        matches!(
            self,
            Self::Han | Self::Cj | Self::Thai | Self::Burmese | Self::Khmer
        )
    }

    pub(super) fn complex(self) -> bool {
        matches!(
            self,
            Self::Thai | Self::Burmese | Self::Khmer | Self::Complex
        )
    }

    fn trie(self) -> Trie {
        Trie {
            weighted: self == Self::Cj,
            bytes: match self {
                Self::Cj => include_bytes!("../../data/segment-dict-cj.bin"),
                Self::Thai => include_bytes!("../../data/segment-dict-thai.bin"),
                Self::Khmer => include_bytes!("../../data/segment-dict-khmer.bin"),
                Self::Burmese => include_bytes!("../../data/segment-dict-burmese.bin"),
                _ => unreachable!("script without a dictionary"),
            },
        }
    }
}

#[derive(Clone, Copy)]
struct Trie {
    weighted: bool,
    bytes: &'static [u8],
}

#[derive(Clone, Copy)]
enum Node {
    Leaf(u8),
    Branch(usize),
}

fn little(bytes: &[u8]) -> usize {
    let mut value = [0; 4];
    value[..bytes.len()].copy_from_slice(bytes);
    u32::from_le_bytes(value) as usize
}

impl Trie {
    fn root(self) -> Node {
        Node::Branch(little(&self.bytes[self.bytes.len() - 4..]))
    }

    fn value(self, node: Node) -> u8 {
        let Node::Branch(offset) = node else {
            let Node::Leaf(cost) = node else {
                unreachable!()
            };
            return cost;
        };
        let header = self.bytes[offset];
        if header & 1 == 0 {
            0
        } else if self.weighted {
            self.bytes[offset + if header >> 3 == 31 { 3 } else { 1 }]
        } else {
            1
        }
    }

    fn child(self, node: Node, cp: u32) -> Option<Node> {
        let Node::Branch(offset) = node else {
            return None;
        };
        let label = if self.weighted {
            usize::from(u16::try_from(cp).ok()?)
        } else {
            let count = little(&self.bytes[..2]);
            self.bytes[2..2 + 2 * count]
                .as_chunks::<2>()
                .0
                .binary_search_by_key(&cp, |&label| u32::from(u16::from_le_bytes(label)))
                .ok()?
        };
        let header = self.bytes[offset];
        let mut count = usize::from(header >> 3);
        let mut start = offset + 1;
        if count == 31 {
            count = little(&self.bytes[start..start + 2]);
            start += 2;
        }
        start += usize::from(self.weighted && header & 1 != 0);
        let width = usize::from((header >> 1) & 3) + 1;
        let label_bytes = if self.weighted { 2 } else { 1 };
        let stride = label_bytes + width;
        let label_at =
            |i| little(&self.bytes[start + i * stride..start + i * stride + label_bytes]);
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match label_at(mid).cmp(&label) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let start = start + mid * stride + label_bytes;
                    let target = little(&self.bytes[start..start + width]);
                    let inline = if self.weighted { 256 } else { 2 };
                    return Some(if target < inline {
                        Node::Leaf(target as u8)
                    } else {
                        Node::Branch(offset - (target - inline))
                    });
                }
            }
        }
        None
    }
}

fn cj_mark(cp: u32) -> Option<u8> {
    match cp {
        0x16ff0 | 0x16ff1 => Some(6),
        0xff9e | 0xff9f => Some(8),
        _ => None,
    }
}

fn normalized_points<S: WordSource>(source: &mut S, mut i: u32, end: u32) -> Result<(), S::Error> {
    while i < end {
        let start = i;
        let (cp, next) = at(source, i)?;
        let starter = cj_mark(cp).is_none().then_some(cp);
        let marks = if starter.is_some() { next } else { i };
        i = marks;
        let mut reading_marks = false;
        let mut first_voicing = None;
        while i < end {
            let (cp, next) = at(source, i)?;
            match cj_mark(cp) {
                Some(6) => reading_marks = true,
                Some(_) => {
                    first_voicing.get_or_insert((i, cp));
                }
                None => break,
            }
            i = next;
        }
        // A CJ starter normalizes to starters. Only the first voicing mark can
        // compose with the last one. Vietnamese reading marks cannot compose.
        let mut composed_at = None;
        if let Some(cp) = starter {
            let mut input = [cp, 0];
            let mut len = 1;
            if let Some((_, mark)) = first_voicing {
                input[1] = mark;
                len = 2;
            }
            if len == 2 || Compatibility::of(cp) == Compatibility::No {
                let mut normalized = normalize(&input[..len], UnicodeNormalization::Nfkc)
                    .map_err(|_| source.out_of_memory())?;
                if let Some((offset, _)) = first_voicing {
                    if canonical_combining_class(*normalized.last().unwrap()) == 0 {
                        composed_at = Some(offset);
                    } else {
                        normalized.pop();
                    }
                }
                for cp in normalized {
                    push_point(source, cp, start)?;
                }
            } else {
                push_point(source, cp, start)?;
            }
        }
        // Read marks in canonical order without an unbounded normalization buffer.
        // All points in the chunk map to its first source offset.
        for (class, present) in [(6, reading_marks), (8, first_voicing.is_some())] {
            if !present {
                continue;
            }
            let mut j = marks;
            while j < i {
                let (cp, next) = at(source, j)?;
                if cj_mark(cp) == Some(class) && Some(j) != composed_at {
                    let cp = if class == 8 { cp - 0xff9e + 0x3099 } else { cp };
                    push_point(source, cp, start)?;
                }
                j = next;
            }
        }
    }
    Ok(())
}

fn katakana(cp: u32) -> bool {
    (0x30a1..=0x30fe).contains(&cp) && cp != 0x30fb || (0xff66..=0xff9f).contains(&cp)
}

fn cj_breaks<S: WordSource>(source: &mut S, start: u32) -> Result<(), S::Error> {
    // Keep the best path to each position. Only the next twenty positions
    // need costs, but their final word lengths are needed to walk the path back.
    const MAX: usize = 20;
    let mut costs = [0u64; MAX + 1];
    let trie = Dictionary::Cj.trie();
    let len = source.points().len();
    for i in 0..len {
        source.tick()?;
        let points = source.points();
        let cp = points[i].cp;
        let run = if katakana(cp) && (i == 0 || !katakana(points[i - 1].cp)) {
            points[i..]
                .iter()
                .take(MAX)
                .take_while(|p| katakana(p.cp))
                .count()
        } else {
            0
        };
        let cost = costs[i % costs.len()];
        let mut add = |points: &mut [DictionaryPoint], n: usize, extra: u64| {
            let end = i + n;
            let old = &mut costs[end % costs.len()];
            if points[end - 1].last_word == 0 || cost + extra < *old {
                points[end - 1].last_word = n as u8;
                *old = cost + extra;
            }
        };
        let mut node = trie.root();
        for n in 1..=(len - i).min(MAX) {
            let next = trie.child(node, points[i + n - 1].cp);
            let value = next.map_or(0, |node| trie.value(node));
            if value != 0 {
                add(points, n, u64::from(value));
            } else if n == 1 {
                add(points, 1, 255);
            }
            let Some(next) = next else { break };
            node = next;
        }
        if (1..MAX).contains(&run) {
            const SHORT: [u64; 9] = [0, 984, 408, 240, 204, 252, 300, 372, 480];
            add(points, run, SHORT.get(run).copied().unwrap_or(8192));
        }
    }
    let first_break = source.breaks().len();
    let mut previous = u32::MAX;
    let mut end = len;
    while end > 0 {
        source.tick()?;
        end -= usize::from(source.points()[end - 1].last_word);
        let offset = source.points()[end].start;
        if offset > start && offset != previous {
            source.push_break(offset)?;
            previous = offset;
        }
    }
    let last_break = source.breaks().len();
    for i in 0..(last_break - first_break) / 2 {
        source.tick()?;
        source.breaks().swap(first_break + i, last_break - 1 - i);
    }
    Ok(())
}

const MAX_MATCHES: usize = 20;

impl Trie {
    // ICU counts the first unmatched code point toward the prefix length.
    fn candidates(
        self,
        points: &[DictionaryPoint],
        lengths: &mut [usize; MAX_MATCHES],
    ) -> (usize, usize) {
        let mut node = self.root();
        let mut count = 0;
        for (i, point) in points.iter().enumerate() {
            let Some(next) = self.child(node, point.cp) else {
                return (count, i + 1);
            };
            node = next;
            if self.value(node) != 0 && count < lengths.len() {
                lengths[count] = i + 1;
                count += 1;
            }
            if matches!(node, Node::Leaf(_)) {
                return (count, i + 1);
            }
        }
        (count, points.len())
    }

    fn choose(self, points: &[DictionaryPoint], scratch: &mut [usize; MAX_MATCHES]) -> usize {
        let (mut words, mut following) = ([0; MAX_MATCHES], [0; MAX_MATCHES]);
        let (count, _) = self.candidates(points, &mut words);
        if count == 0 {
            return 0;
        }
        let mut best = words[count - 1];
        if count == 1 || best == points.len() {
            return best;
        }
        // Prefer a first word that can finish a chain of two or three words.
        for &first in words[..count].iter().rev() {
            let (count, _) = self.candidates(&points[first..], &mut following);
            if count != 0 {
                best = first;
            }
            for &second in following[..count].iter().rev() {
                let end = first + second;
                if end == points.len() || self.candidates(&points[end..], scratch).0 != 0 {
                    return first;
                }
            }
        }
        best
    }
}

fn southeast_asian_breaks<S: WordSource>(
    source: &mut S,
    script: Dictionary,
) -> Result<(), S::Error> {
    let len = source.points().len();
    if len < 4 || script == Dictionary::Thai && len == 4 {
        return Ok(());
    }
    let trie = script.trie();
    let mut scratch = [0; MAX_MATCHES];
    let mut i = 0;
    while i < len {
        source.tick()?;
        let n = trie.choose(&source.points()[i..], &mut scratch);
        let mut end = i + n;
        if n < 3 && end < len {
            let (count, prefix) = trie.candidates(&source.points()[end..], &mut scratch);
            if count == 0 && (n == 0 || prefix < 3) {
                end += 1;
                while end < len {
                    source.tick()?;
                    let points = source.points();
                    if can_resume(script, points[end - 1].cp, points[end].cp)
                        && trie.candidates(&points[end..], &mut scratch).0 != 0
                    {
                        break;
                    }
                    end += 1;
                }
            }
        }
        while end < len && Word::of(source.points()[end].cp) == Word::Extend {
            source.tick()?;
            end += 1;
        }
        if script == Dictionary::Thai && end < len {
            let points = source.points();
            if matches!(points[end].cp, 0x0e2f | 0x0e46)
                && trie.candidates(&points[end..], &mut scratch).0 == 0
            {
                if points[end].cp == 0x0e2f && !matches!(points[end - 1].cp, 0x0e2f | 0x0e46) {
                    end += 1;
                }
                if end < len && points[end].cp == 0x0e46 && points[end - 1].cp != 0x0e46 {
                    end += 1;
                }
            }
        }
        if end < len {
            let index = source.points()[end].start;
            source.push_break(index)?;
        }
        i = end;
    }
    Ok(())
}

fn can_resume(script: Dictionary, prev: u32, next: u32) -> bool {
    match script {
        Dictionary::Thai => {
            !matches!(prev, 0x0e31 | 0x0e40..=0x0e44)
                && matches!(next, 0x0e01..=0x0e2e | 0x0e40..=0x0e44)
        }
        Dictionary::Khmer => prev != 0x17d2 && (0x1780..=0x17b3).contains(&next),
        _ => (0x1000..=0x102a).contains(&next),
    }
}
