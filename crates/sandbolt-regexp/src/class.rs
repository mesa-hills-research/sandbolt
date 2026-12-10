use crate::alloc::Budget;
use crate::compiler::{Compiler, Result, syntax};
use crate::escape::{parse_escape, wtf8};
use crate::hash::mix64;
use crate::{RegExpError, canonicalize};
use sandbolt_unicode::{CharRange, CharRangeOp, UnicodeError, cr_op};
use std::mem::size_of;

pub(crate) enum Atom {
    Char(u32),
    Set(Set, Option<u8>),
}

#[derive(Default)]
pub(crate) struct Set {
    pub(crate) chars: CharRange,
    pub(crate) strings: Strings,
    /// Whether the syntax allows the set strings longer or shorter than one
    /// character, the specification's MayContainStrings. A negated class
    /// that may contain strings is an error even if none are left in it.
    pub(crate) may_contain_strings: bool,
}

/// Steps that canonicalizing a set's characters costs besides its own
/// ranges, since it maps each code point that case folding changes.
const CANONICALIZE_STEPS: usize = 8192;

impl Set {
    fn canonicalize_chars(&mut self, budget: &mut Budget<'_>, unicode: bool) -> Result<()> {
        let old = self.chars.points.capacity();
        let len = self.chars.points.len();
        self.chars.regexp_canonicalize(unicode);
        range_charge(budget, old, self.chars.points.capacity())?;
        budget.steps(len + self.chars.points.len() + CANONICALIZE_STEPS)
    }

    fn invert(&mut self, budget: &mut Budget<'_>) -> Result<()> {
        budget.reserve(&mut self.chars.points, 2)?;
        budget.steps(self.chars.points.len())?;
        self.chars.invert();
        Ok(())
    }

    fn interval(&mut self, budget: &mut Budget<'_>, low: u32, high: u32) -> Result<()> {
        let mut out = CharRange::new();
        union_points(budget, &mut out, &self.chars.points, &[low, high + 1])?;
        budget.free(std::mem::replace(&mut self.chars.points, out.points));
        Ok(())
    }

    fn add(&mut self, budget: &mut Budget<'_>, seq: &[u32]) -> Result<()> {
        match seq {
            &[ch] => self.interval(budget, ch, ch),
            _ => self.strings.add(budget, seq),
        }
    }

    fn canonicalize(&mut self, budget: &mut Budget<'_>, unicode: bool) -> Result<()> {
        self.canonicalize_chars(budget, unicode)?;
        let mut old = std::mem::take(&mut self.strings);
        for &head in &old.heads {
            let mut i = head.get();
            while let Some(index) = i {
                let entry = &mut old.entries[index];
                i = entry.next.get();
                for c in &mut entry.points {
                    *c = canonicalize(*c, unicode);
                }
                self.strings.add(budget, &entry.points)?;
                budget.free(std::mem::take(&mut entry.points));
            }
        }
        budget.free(old.heads);
        budget.free(old.index);
        budget.free(old.entries);
        Ok(())
    }

    fn op(&mut self, budget: &mut Budget<'_>, mut other: Self, op: CharRangeOp) -> Result<()> {
        let mut out = CharRange::new();
        range_op(
            budget,
            &mut out,
            &self.chars.points,
            &other.chars.points,
            op,
        )?;
        budget.free(std::mem::replace(&mut self.chars.points, out.points));
        match op {
            CharRangeOp::Union => {
                let strings = std::mem::take(&mut other.strings);
                self.strings.absorb(budget, strings)?;
            }
            CharRangeOp::Inter | CharRangeOp::Sub => {
                let seed = budget.hash_seed();
                self.strings.retain(budget, |seq| {
                    other.strings.contains(seed, seq) == matches!(op, CharRangeOp::Inter)
                })?;
            }
            CharRangeOp::Xor => unreachable!(),
        }
        other.free(budget);
        Ok(())
    }

    pub(crate) fn free(self, budget: &mut Budget<'_>) {
        budget.free(self.chars.points);
        self.strings.free(budget);
    }
}

fn range_charge(budget: &mut Budget<'_>, old: usize, new: usize) -> Result<()> {
    if let Some(growth) = new.checked_sub(old) {
        budget.charge(growth * size_of::<u32>())?;
    } else {
        budget.release((old - new) * size_of::<u32>());
    }
    Ok(())
}

fn union_points(budget: &mut Budget<'_>, out: &mut CharRange, a: &[u32], b: &[u32]) -> Result<()> {
    range_op(budget, out, a, b, CharRangeOp::Union)
}

fn range_op(
    budget: &mut Budget<'_>,
    out: &mut CharRange,
    a: &[u32],
    b: &[u32],
    op: CharRangeOp,
) -> Result<()> {
    let endpoints = a
        .len()
        .checked_add(b.len())
        .ok_or(RegExpError::OutOfMemory)?;
    budget.reserve(&mut out.points, endpoints)?;
    budget.steps(endpoints)?;
    cr_op(out, a, b, op);
    Ok(())
}

struct Sequence {
    points: Vec<u32>,
    /// libregexp's hash of the points, which only places them in `heads`.
    order: u32,
    /// The hash under the compile's seed, which finds them.
    hash: u32,
    next: Link,
}

/// A string's entry number plus one, in four bytes, with zero for none,
/// which keeps the chains small in the cache.
#[derive(Clone, Copy)]
struct Link(Option<std::num::NonZeroU32>);

impl Link {
    const NONE: Self = Self(None);

    fn to(index: usize) -> Self {
        Self(std::num::NonZeroU32::new(index as u32 + 1))
    }

    fn of(index: Option<usize>) -> Self {
        index.map_or(Self::NONE, Self::to)
    }

    fn get(self) -> Option<usize> {
        self.0.map(|link| link.get() as usize - 1)
    }
}

/// A class's strings. Lookups go through `index`, a table under the
/// compile's seed. `heads` chains the strings by libregexp's hash, newest
/// first, only so they come out in libregexp's order and the code matches
/// its byte for byte. Nothing searches a chain, so strings a pattern picks
/// to share one cost no more than others.
#[derive(Default)]
pub(crate) struct Strings {
    heads: Vec<Link>,
    entries: Vec<Sequence>,
    count: usize,
    /// Each string's seeded hash and its entry plus one, with linear probing
    /// and at most half full.
    index: Vec<(u32, u32)>,
}

impl Strings {
    /// The hash of `points` under the compile's `seed`. It mixes two points
    /// a word, with the length in the top 11 bits of the last word, which
    /// code points below 2^21 never reach, so a string of one or two points
    /// takes one mix.
    fn hash(seed: u64, points: &[u32]) -> u32 {
        let mut state = seed;
        let mut rest = points;
        while let [a, b, more @ ..] = rest
            && !more.is_empty()
        {
            state = mix64(state ^ u64::from(*a) ^ (u64::from(*b) << 32));
            rest = more;
        }
        let last = match *rest {
            [a, b] => u64::from(a) | (u64::from(b) << 32),
            [a] => u64::from(a),
            _ => 0,
        };
        let length = (points.len() as u64) << 53;
        (mix64(state ^ last ^ length) >> 32) as u32
    }

    /// libregexp's hash, which orders the strings.
    fn order(points: &[u32]) -> u32 {
        points
            .iter()
            .fold(1u32, |h, &c| h.wrapping_mul(263).wrapping_add(c))
            .wrapping_mul(0x61c88647)
    }

    fn bucket(&self, order: u32) -> usize {
        (order >> (32 - self.heads.len().ilog2())) as usize
    }

    /// Finds `points`, whose hash is `hash`, or gives the empty slot where
    /// they would go, if the index has any.
    fn find(&self, points: &[u32], hash: u32) -> std::result::Result<(), Option<usize>> {
        if self.index.is_empty() {
            return Err(None);
        }
        let mask = self.index.len() - 1;
        let mut slot = hash as usize & mask;
        loop {
            let (held, entry) = self.index[slot];
            let Some(entry) = entry.checked_sub(1) else {
                return Err(Some(slot));
            };
            if held == hash && points == self.entries[entry as usize].points {
                return Ok(());
            }
            crate::hash::count_probe();
            slot = (slot + 1) & mask;
        }
    }

    fn contains(&self, seed: u64, points: &[u32]) -> bool {
        self.find(points, Self::hash(seed, points)).is_ok()
    }

    fn place(index: &mut [(u32, u32)], hash: u32, entry: u32) {
        let mask = index.len() - 1;
        let mut slot = hash as usize & mask;
        while index[slot].1 != 0 {
            slot = (slot + 1) & mask;
        }
        index[slot] = (hash, entry);
    }

    /// An empty index with room for `room` strings.
    fn empty_index(budget: &mut Budget<'_>, room: usize) -> Result<Vec<(u32, u32)>> {
        let size = room
            .checked_mul(2)
            .ok_or(RegExpError::OutOfMemory)?
            .next_power_of_two()
            .max(16);
        let mut index = Vec::new();
        budget.reserve(&mut index, size)?;
        index.resize(size, (0, 0));
        budget.steps(size)?;
        Ok(index)
    }

    /// Makes the index room for `room` strings, moving what it holds.
    fn grow_index(&mut self, budget: &mut Budget<'_>, room: usize) -> Result<()> {
        let mut index = Self::empty_index(budget, room)?;
        for &(hash, entry) in self.index.iter().filter(|&&(_, entry)| entry != 0) {
            Self::place(&mut index, hash, entry);
        }
        budget.free(std::mem::replace(&mut self.index, index));
        Ok(())
    }

    /// Builds the index again from the strings in the chains.
    fn reindex(&mut self, budget: &mut Budget<'_>) -> Result<()> {
        let mut index = Self::empty_index(budget, self.count)?;
        budget.steps(self.count)?;
        for &head in &self.heads {
            let mut i = head.get();
            while let Some(entry) = i {
                Self::place(&mut index, self.entries[entry].hash, entry as u32 + 1);
                i = self.entries[entry].next.get();
            }
        }
        budget.free(std::mem::replace(&mut self.index, index));
        Ok(())
    }

    /// The head of the chain for `order`, if the chains have buckets yet.
    /// Reading it before the index's search lets the two loads overlap.
    fn head(&self, order: u32) -> Option<Link> {
        (!self.heads.is_empty()).then(|| self.heads[self.bucket(order)])
    }

    fn add(&mut self, budget: &mut Budget<'_>, points: &[u32]) -> Result<()> {
        budget.steps(points.len() + 1)?;
        let hash = Self::hash(budget.hash_seed(), points);
        let order = Self::order(points);
        let head = self.head(order);
        let Err(slot) = self.find(points, hash) else {
            return Ok(());
        };
        self.insert(budget, (hash, order), head, slot, |budget| {
            let mut stored = Vec::new();
            budget.extend(&mut stored, points)?;
            Ok(stored)
        })
    }

    /// Adds the strings of `other`, in the order it gives them, as adding
    /// each with [`Self::add`] would. Both sets hash under the compile's
    /// seed, so each string keeps its hashes, and its points move.
    fn absorb(&mut self, budget: &mut Budget<'_>, mut other: Self) -> Result<()> {
        // Room for them all at once, rather than by doubling as they come.
        let room = self.count + other.count;
        if room * 2 > self.index.len() {
            self.grow_index(budget, room)?;
        }
        for bucket in 0..other.heads.len() {
            let mut i = other.heads[bucket].get();
            while let Some(index) = i {
                let entry = &mut other.entries[index];
                i = entry.next.get();
                let points = std::mem::take(&mut entry.points);
                let hashes = (entry.hash, entry.order);
                budget.steps(points.len() + 1)?;
                let head = self.head(hashes.1);
                match self.find(&points, hashes.0) {
                    Ok(()) => budget.free(points),
                    Err(slot) => self.insert(budget, hashes, head, slot, |_| Ok(points))?,
                }
            }
        }
        other.free(budget);
        Ok(())
    }

    /// Links a new string with seeded hash and order `hashes` at the head
    /// of its chain and into the index. `head` is the chain's head read
    /// before, and `slot` the index's empty slot the search found, either
    /// of which growth makes stale. `stored` gives the points to keep.
    fn insert(
        &mut self,
        budget: &mut Budget<'_>,
        (hash, order): (u32, u32),
        mut head: Option<Link>,
        mut slot: Option<usize>,
        stored: impl FnOnce(&mut Budget<'_>) -> Result<Vec<u32>>,
    ) -> Result<()> {
        if self.count == self.heads.len() {
            let mut heads = Vec::new();
            let count = (self.heads.len() * 2).max(16);
            budget.reserve(&mut heads, count)?;
            heads.resize(count, Link::NONE);
            let old = std::mem::replace(&mut self.heads, heads);
            budget.steps(old.len() + self.entries.len())?;
            for &head in &old {
                let mut i = head.get();
                while let Some(index) = i {
                    let bucket = self.bucket(self.entries[index].order);
                    i = self.entries[index].next.get();
                    self.entries[index].next =
                        std::mem::replace(&mut self.heads[bucket], Link::to(index));
                }
            }
            budget.free(old);
            head = None;
        }
        if (self.count + 1) * 2 > self.index.len() {
            self.grow_index(budget, self.index.len().max(8))?;
            slot = None;
        }
        let bucket = self.bucket(order);
        let index = self.entries.len();
        if index >= u32::MAX as usize - 1 {
            return Err(RegExpError::OutOfMemory);
        }
        let points = stored(budget)?;
        budget.push(
            &mut self.entries,
            Sequence {
                points,
                order,
                hash,
                next: head.unwrap_or_else(|| self.heads[bucket]),
            },
        )?;
        self.heads[bucket] = Link::to(index);
        match slot {
            Some(slot) => self.index[slot] = (hash, index as u32 + 1),
            None => Self::place(&mut self.index, hash, index as u32 + 1),
        }
        self.count += 1;
        Ok(())
    }

    fn retain(&mut self, budget: &mut Budget<'_>, f: impl Fn(&[u32]) -> bool) -> Result<()> {
        for head in &mut self.heads {
            let mut previous: Option<usize> = None;
            let mut i = head.get();
            while let Some(index) = i {
                budget.steps(self.entries[index].points.len() + 1)?;
                i = self.entries[index].next.get();
                if f(&self.entries[index].points) {
                    previous = Some(index);
                } else {
                    if let Some(previous) = previous {
                        self.entries[previous].next = Link::of(i);
                    } else {
                        *head = Link::of(i);
                    }
                    budget.free(std::mem::take(&mut self.entries[index].points));
                    self.count -= 1;
                }
            }
        }
        self.reindex(budget)
    }

    fn free(self, budget: &mut Budget<'_>) {
        budget.free(self.heads);
        budget.free(self.index);
        let mut entries = self.entries;
        for entry in &mut entries {
            budget.free(std::mem::take(&mut entry.points));
        }
        budget.free(entries);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &[u32]> {
        self.heads.iter().flat_map(|&head| {
            std::iter::successors(head.get(), |&i| self.entries[i].next.get())
                .map(|i| self.entries[i].points.as_slice())
        })
    }
}

const DIGITS: &[u32] = &[0x30, 0x3a];
const SPACE: &[u32] = &[
    9, 14, 0x20, 0x21, 0xa0, 0xa1, 0x1680, 0x1681, 0x2000, 0x200b, 0x2028, 0x202a, 0x202f, 0x2030,
    0x205f, 0x2060, 0x3000, 0x3001, 0xfeff, 0xff00,
];
const WORD: &[u32] = &[0x30, 0x3a, 0x41, 0x5b, 0x5f, 0x60, 0x61, 0x7b];

#[derive(Clone, Copy)]
enum Mode {
    First,
    Union,
    Inter,
    Sub,
}

struct Class {
    set: Set,
    invert: bool,
    mode: Mode,
}

impl<'p> Compiler<'p, '_> {
    pub(crate) fn class(&mut self) -> Result<Set> {
        let mut stack = Vec::new();
        self.open_class(&mut stack)?;
        loop {
            self.budget.step()?;
            let frame = stack.last_mut().expect("class frame");
            if self.at(0) == b']' {
                self.pos += 1;
                let mut frame = stack.pop().expect("class frame");
                if frame.invert {
                    if frame.set.may_contain_strings {
                        return Err(syntax(
                            "negated character class with strings in regular expression debugger eval code",
                        ));
                    }
                    if !self.check {
                        frame.set.invert(&mut self.budget)?;
                    }
                }
                if let Some(parent) = stack.last_mut() {
                    self.apply_operand(parent, frame.set)?;
                } else {
                    self.budget.free(stack);
                    return Ok(frame.set);
                }
                continue;
            }
            let operator = match frame.mode {
                Mode::Inter => Some(self.intersection()),
                Mode::Sub => Some(self.at(0) == b'-' && self.at(1) == b'-'),
                _ => None,
            };
            if let Some(found) = operator {
                if !found {
                    return Err(syntax("invalid operation in regular expression"));
                }
                self.pos += 2;
            }
            if self.sets() && self.at(0) == b'[' {
                self.open_class(&mut stack)?;
                continue;
            }
            let atom = self.atom(true, true)?;
            if operator.is_some() {
                let atom = match atom {
                    Atom::Char(c) => {
                        let mut set = Set::default();
                        self.add_char(&mut set, c)?;
                        set
                    }
                    Atom::Set(set, _) => set,
                };
                self.apply_operand(frame, atom)?;
                continue;
            }
            if self.at(0) == b'-'
                && self.at(1) != b']'
                && !(self.sets() && self.at(1) == b'-' && matches!(frame.mode, Mode::First))
            {
                if let Atom::Char(low) = atom {
                    let dash = self.pos;
                    self.pos += 1;
                    match self.atom(true, true)? {
                        Atom::Char(high) => {
                            if low > high {
                                return Err(syntax("invalid class range"));
                            }
                            self.add_range(&mut frame.set, low, high)?;
                            frame.mode = Mode::Union;
                            continue;
                        }
                        Atom::Set(set, _) => {
                            set.free(&mut self.budget);
                            if self.unicode() {
                                return Err(syntax("invalid class range"));
                            }
                            self.pos = dash;
                        }
                    }
                } else if self.unicode() {
                    return Err(syntax("invalid class range"));
                }
            }
            match atom {
                Atom::Char(c) => {
                    self.add_char(&mut frame.set, c)?;
                    self.after_operand(frame);
                }
                Atom::Set(set, _) => self.apply_operand(frame, set)?,
            }
        }
    }

    fn add_char(&mut self, set: &mut Set, c: u32) -> Result<()> {
        if self.check {
            return Ok(());
        }
        let c = self.fold(c);
        set.interval(&mut self.budget, c, c)
    }

    fn add_range(&mut self, set: &mut Set, low: u32, high: u32) -> Result<()> {
        if self.check {
            Ok(())
        } else if self.ignore_case() {
            let unicode = self.unicode();
            let mut range = Set::default();
            self.budget
                .extend(&mut range.chars.points, &[low, high + 1])?;
            range.canonicalize_chars(&mut self.budget, unicode)?;
            set.op(&mut self.budget, range, CharRangeOp::Union)
        } else {
            set.interval(&mut self.budget, low, high)
        }
    }

    fn open_class(&mut self, stack: &mut Vec<Class>) -> Result<()> {
        self.check_depth((stack.len() + 1).saturating_mul(size_of::<Class>()))?;
        self.pos += 1;
        let invert = self.eat(b'^');
        self.budget.push(
            stack,
            Class {
                set: Set::default(),
                invert,
                mode: Mode::First,
            },
        )
    }

    fn intersection(&self) -> bool {
        self.at(0) == b'&' && self.at(1) == b'&' && self.at(2) != b'&'
    }

    fn after_operand(&self, frame: &mut Class) {
        if matches!(frame.mode, Mode::First) {
            frame.mode = if self.sets() && self.intersection() {
                Mode::Inter
            } else if self.sets() && self.at(0) == b'-' && self.at(1) == b'-' {
                Mode::Sub
            } else {
                Mode::Union
            };
        }
    }

    fn apply_operand(&mut self, frame: &mut Class, set: Set) -> Result<()> {
        let may = frame.set.may_contain_strings;
        let (op, strings) = match frame.mode {
            Mode::First | Mode::Union => (CharRangeOp::Union, may || set.may_contain_strings),
            Mode::Inter => (CharRangeOp::Inter, may && set.may_contain_strings),
            Mode::Sub => (CharRangeOp::Sub, may),
        };
        if self.check {
            set.free(&mut self.budget);
        } else {
            frame.set.op(&mut self.budget, set, op)?;
        }
        frame.set.may_contain_strings = strings;
        self.after_operand(frame);
        Ok(())
    }

    pub(crate) fn atom(&mut self, in_class: bool, allow_set: bool) -> Result<Atom> {
        let c = self.at(0);
        if self.pos == self.pattern.len() {
            return Err(syntax("unexpected end"));
        }
        match c {
            b'\\' => {
                self.pos += 1;
                if self.pos == self.pattern.len() {
                    return Err(syntax("unexpected end"));
                }
                let escaped = self.at(0);
                let range = match escaped | 32 {
                    b'd' => DIGITS,
                    b's' => SPACE,
                    b'w' => WORD,
                    _ => &[],
                };
                if allow_set && !range.is_empty() {
                    self.pos += 1;
                    let mut set = Set::default();
                    if !in_class && escaped.eq_ignore_ascii_case(&b's') {
                        return Ok(Atom::Set(set, Some(escaped)));
                    }
                    if !self.check {
                        self.budget.extend(&mut set.chars.points, range)?;
                        if escaped.is_ascii_uppercase() {
                            set.invert(&mut self.budget)?;
                        }
                    }
                    return Ok(Atom::Set(set, None));
                }
                match escaped {
                    b'c' => {
                        let next = self.at(1);
                        if next.is_ascii_alphabetic()
                            || (in_class
                                && !self.unicode()
                                && (next.is_ascii_digit() || next == b'_'))
                        {
                            self.pos += 2;
                            return Ok(Atom::Char(u32::from(next & 31)));
                        }
                        if !self.unicode() {
                            return Ok(Atom::Char(u32::from(b'\\')));
                        }
                    }
                    b'-' if in_class || !self.unicode() => {
                        self.pos += 1;
                        return Ok(Atom::Char(u32::from(escaped)));
                    }
                    b'&' | b'!' | b'#' | b'%' | b',' | b':' | b';' | b'<' | b'=' | b'>' | b'@'
                    | b'`' | b'~'
                        if !self.unicode() || (in_class && self.sets()) =>
                    {
                        self.pos += 1;
                        return Ok(Atom::Char(u32::from(escaped)));
                    }
                    b'^' | b'$' | b'\\' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']'
                    | b'{' | b'}' | b'|' | b'/' => {
                        self.pos += 1;
                        return Ok(Atom::Char(u32::from(escaped)));
                    }
                    b'p' | b'P' if self.unicode() && allow_set => {
                        self.pos += 1;
                        return Ok(Atom::Set(self.property(escaped == b'P')?, None));
                    }
                    b'q' if self.sets() && allow_set && in_class => {
                        self.pos += 1;
                        return Ok(Atom::Set(self.string_disjunction()?, None));
                    }
                    _ => {}
                }
                if let Ok((point, used)) =
                    parse_escape(&self.pattern[self.pos..], u8::from(self.unicode()) * 2)
                {
                    self.pos += used;
                    return Ok(Atom::Char(point));
                }
                // A pattern with a group name is parsed with NamedCaptureGroups, where `\k`
                // is no identity escape (Annex B.1.2), in a class as well.
                if self.unicode() || (escaped == b'k' && self.has_named()?) {
                    return Err(syntax("invalid escape sequence in regular expression"));
                }
            }
            b'&' | b'!' | b'#' | b'$' | b'%' | b'*' | b'+' | b',' | b'.' | b':' | b';' | b'<'
            | b'=' | b'>' | b'?' | b'@' | b'^' | b'`' | b'~'
                if in_class && self.sets() && self.at(1) == c =>
            {
                return Err(syntax("invalid class set operation in regular expression"));
            }
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'/' | b'-' | b'|'
                if in_class && self.sets() =>
            {
                return Err(syntax("invalid character in class in regular expression"));
            }
            _ => {}
        }
        let (point, used) = wtf8(&self.pattern[self.pos..]);
        self.pos += used;
        if !self.unicode() && point > 0xffff {
            return Err(syntax("malformed unicode char"));
        }
        Ok(Atom::Char(point))
    }

    fn property(&mut self, invert: bool) -> Result<Set> {
        if !self.eat(b'{') {
            return Err(syntax("expecting '{' after \\p"));
        }
        let name = self.property_word("unknown unicode property name")?;
        let value = if self.eat(b'=') {
            self.property_word("unknown unicode property value")?
        } else {
            ""
        };
        self.expect(b'}')?;
        if self.check {
            return self.check_property(name, value, invert);
        }
        let mut set = Set::default();
        let mut error = "unknown unicode property name";
        let result = match name {
            "Script" | "sc" | "Script_Extensions" | "scx" => {
                error = "unknown unicode script";
                sandbolt_unicode::unicode_script(
                    &mut set.chars,
                    value,
                    matches!(name, "Script_Extensions" | "scx"),
                )
            }
            "General_Category" | "gc" => {
                error = "unknown unicode general category";
                sandbolt_unicode::unicode_general_category(&mut set.chars, value)
            }
            _ if value.is_empty() => {
                let mut result = sandbolt_unicode::unicode_general_category(&mut set.chars, name);
                if result == Err(UnicodeError::InvalidProperty) {
                    result = sandbolt_unicode::unicode_prop(&mut set.chars, name);
                }
                if result == Err(UnicodeError::InvalidProperty) && !invert && self.sets() {
                    self.budget
                        .charge(set.chars.points.capacity() * size_of::<u32>())?;
                    let mut scratch = CharRange::new();
                    let mut failure = None;
                    let result = sandbolt_unicode::unicode_sequence_prop(
                        name,
                        &mut |seq| {
                            if failure.is_none() {
                                failure = set.add(&mut self.budget, seq).err();
                            }
                        },
                        &mut scratch,
                    );
                    let scratch_bytes = scratch.points.capacity() * size_of::<u32>();
                    self.budget.charge(scratch_bytes)?;
                    drop(scratch);
                    self.budget.release(scratch_bytes);
                    if let Some(err) = failure {
                        return Err(err);
                    }
                    set.may_contain_strings = result.is_ok();
                    return self.finish_property(set, result, error, invert);
                }
                result
            }
            _ => Err(UnicodeError::InvalidProperty),
        };
        self.budget
            .charge(set.chars.points.capacity() * size_of::<u32>())?;
        self.budget.steps(set.chars.points.len())?;
        self.finish_property(set, result, error, invert)
    }

    /// Finds the property `name`, with `value`, as [`Self::property`] does,
    /// without building its set.
    fn check_property(&mut self, name: &str, value: &str, invert: bool) -> Result<Set> {
        use sandbolt_unicode::{
            is_unicode_general_category, is_unicode_prop, is_unicode_script,
            is_unicode_sequence_prop,
        };
        let mut set = Set::default();
        let (known, error) = match name {
            "Script" | "sc" | "Script_Extensions" | "scx" => {
                (is_unicode_script(value), "unknown unicode script")
            }
            "General_Category" | "gc" => (
                is_unicode_general_category(value),
                "unknown unicode general category",
            ),
            _ if value.is_empty() => {
                let chars = is_unicode_general_category(name) || is_unicode_prop(name);
                set.may_contain_strings =
                    !chars && !invert && self.sets() && is_unicode_sequence_prop(name);
                (
                    chars || set.may_contain_strings,
                    "unknown unicode property name",
                )
            }
            _ => (false, "unknown unicode property name"),
        };
        if known { Ok(set) } else { Err(syntax(error)) }
    }

    fn finish_property(
        &mut self,
        mut set: Set,
        result: std::result::Result<(), UnicodeError>,
        error: &str,
        invert: bool,
    ) -> Result<Set> {
        result.map_err(|e| match e {
            UnicodeError::InvalidProperty => syntax(error),
            UnicodeError::OutOfMemory => RegExpError::OutOfMemory,
        })?;
        if self.ignore_case() && self.sets() {
            set.canonicalize(&mut self.budget, true)?;
        }
        if invert {
            set.invert(&mut self.budget)?;
        }
        if self.ignore_case() && !self.sets() {
            let unicode = self.unicode();
            set.canonicalize(&mut self.budget, unicode)?;
        }
        Ok(set)
    }

    fn property_word(&mut self, error: &str) -> Result<&'p str> {
        let start = self.pos;
        while self.at(0).is_ascii_alphanumeric() || self.at(0) == b'_' {
            if self.pos - start == 63 {
                return Err(syntax(error));
            }
            self.pos += 1;
        }
        Ok(str::from_utf8(&self.pattern[start..self.pos]).expect("ASCII property"))
    }

    fn string_disjunction(&mut self) -> Result<Set> {
        if !self.eat(b'{') {
            return Err(syntax("expecting '{' after \\q"));
        }
        let mut set = Set::default();
        let mut seq = Vec::new();
        loop {
            seq.clear();
            let mut len = 0;
            while !matches!(self.at(0), b'}' | b'|') {
                let Atom::Char(c) = self.atom(true, false)? else {
                    unreachable!()
                };
                len += 1;
                if !self.check {
                    self.budget.push(&mut seq, c)?;
                }
            }
            set.may_contain_strings |= len != 1;
            if !self.check {
                set.add(&mut self.budget, &seq)?;
            }
            if self.eat(b'}') {
                break;
            }
            self.pos += 1;
        }
        self.budget.free(seq);
        if self.ignore_case() && !self.check {
            set.canonicalize(&mut self.budget, true)?;
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RegExpHost;

    /// Counts the bytes charged and not released.
    struct Counting(isize);

    impl RegExpHost for Counting {
        fn poll_interrupt(&mut self) -> bool {
            false
        }
        fn charge(&mut self, bytes: usize) -> Result<()> {
            self.0 += bytes as isize;
            Ok(())
        }
        fn release(&mut self, bytes: usize) {
            self.0 -= bytes as isize;
        }
        fn check_stack(&mut self, _: usize) -> bool {
            true
        }
        fn hash_seed(&mut self) -> u64 {
            7
        }
    }

    #[test]
    fn absorbing_strings_leaves_what_adding_them_one_by_one_does() {
        let mut host = Counting(0);
        let mut budget = Budget::new(&mut host);
        let points: Vec<Vec<u32>> = (0..300u32).map(|i| vec![0x61 + i % 26, i, i / 7]).collect();
        let make = |budget: &mut Budget<'_>, from: &[Vec<u32>]| {
            let mut strings = Strings::default();
            for seq in from {
                strings.add(budget, seq).unwrap();
            }
            strings
        };
        // The target holds some of the strings already.
        let mut added = make(&mut budget, &points[..120]);
        let mut absorbed = make(&mut budget, &points[..120]);
        let other = make(&mut budget, &points[80..]);
        for seq in other.iter() {
            added.add(&mut budget, seq).unwrap();
        }
        absorbed.absorb(&mut budget, other).unwrap();
        let order = |strings: &Strings| strings.iter().map(<[u32]>::to_vec).collect::<Vec<_>>();
        assert_eq!(order(&absorbed), order(&added));
        assert_eq!(absorbed.count, 300);
        for seq in &points {
            assert!(absorbed.contains(7, seq));
        }
        added.free(&mut budget);
        absorbed.free(&mut budget);
        assert_eq!(budget.charged(), 0);
        drop(budget);
        assert_eq!(host.0, 0);
    }
}
