//! The program the VM runs, lowered once from validated bytecode.
//!
//! Script images store bytecode and tests compare it byte for byte with
//! libregexp's output, so bytecode remains the storage format. Lowering
//! decodes operands, converts jump offsets to instruction indices, and
//! builds a bitmap for the Latin-1 part of each class. It fuses character
//! runs and loops over a single character into single instructions.
//!
//! The VM handles the loop over starting positions using the constraints
//! [`analyze`] establishes on where a match can start.

use crate::alloc::Budget;
use crate::bytecode::{Header, Op, jump, read16, read32};
use crate::{RegExpError, RegExpFlags, canonicalize};

type Result<T> = std::result::Result<T, RegExpError>;

/// A test of one character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum One {
    Char(u32),
    CharI(u32),
    Dot,
    Any,
    Space,
    NotSpace,
    Class(u32),
    ClassI(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inst {
    Char(u32),
    CharI(u32),
    /// The code units in `units[at..at + len]`. Each matches like `Char`.
    Str {
        at: u32,
        len: u32,
    },
    Dot,
    Any,
    Space,
    NotSpace,
    Class(u32),
    ClassI(u32),
    LineStart,
    LineStartM,
    LineEnd,
    LineEndM,
    Goto(u32),
    /// The next instruction is tried first and the target is the
    /// alternative.
    SplitNext(u32),
    /// The target is tried first and the next instruction is the
    /// alternative.
    SplitGoto(u32),
    Look(u32),
    NegLook(u32),
    LookMatch,
    NegLookMatch,
    Save(u32),
    /// Clears slots `from..to`.
    SaveReset {
        from: u32,
        to: u32,
    },
    SetI32 {
        slot: u32,
        value: u32,
    },
    SetCharPos(u32),
    CheckAdvance(u32),
    Loop {
        slot: u32,
        target: u32,
    },
    LoopSplit {
        slot: u32,
        limit: u32,
        target: u32,
        goto_first: bool,
        check_advance: bool,
    },
    WordBoundary {
        ignore: bool,
        negate: bool,
    },
    BackRef {
        at: u32,
        count: u16,
        backward: bool,
        ignore: bool,
    },
    Prev,
    /// A greedy repeat of one character (`x*`). The bytecode is
    /// `SplitNext end; x; Goto start`.
    Star(One),
    /// A lazy repeat of one character (`x*?`). The bytecode is
    /// `SplitGoto end; x; Goto start`.
    LazyStar(One),
    Match,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Class {
    /// Membership of the units below 256, after case folding for `ClassI`.
    pub(crate) latin1: [u64; 4],
    /// `ranges[start..end]`, sorted inclusive intervals.
    pub(crate) start: u32,
    pub(crate) end: u32,
}

/// Where a match can start, as far as [`analyze`] could tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// Anywhere.
    Any,
    /// Only at position 0.
    Anchored,
    /// Starting positions where the first unit is below 256 and in
    /// `latin1`, or at least 256 if `wide` is set. `at_zero` also allows
    /// position 0 and `at_end` allows the end of the input.
    Units {
        latin1: [u64; 4],
        wide: bool,
        at_zero: bool,
        at_end: bool,
    },
}

/// A string required in every match. `units[at..at + len]` starts between
/// `min` and `max` units from the start of the match. A `max` of `None`
/// means there's no upper bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Needle {
    pub(crate) at: u32,
    pub(crate) len: u32,
    pub(crate) min: u32,
    pub(crate) max: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Program {
    pub(crate) insts: Vec<Inst>,
    pub(crate) classes: Vec<Class>,
    pub(crate) ranges: Vec<(u32, u32)>,
    pub(crate) units: Vec<u16>,
    /// The captures of each `BackRef`, `refs[at..at + count]`.
    pub(crate) refs: Vec<u16>,
    /// Whether the VM tries each starting position itself. In that case the
    /// bytecode began with libregexp's `SplitGoto; Any; Goto` loop and
    /// lowering omitted it from the program.
    pub(crate) search: bool,
    pub(crate) unicode: bool,
    pub(crate) captures: usize,
    pub(crate) registers: usize,
    pub(crate) start: Start,
    pub(crate) needle: Option<Needle>,
}

impl Program {
    pub(crate) fn heap_bytes(&self) -> usize {
        self.insts.capacity() * size_of::<Inst>()
            + self.classes.capacity() * size_of::<Class>()
            + self.ranges.capacity() * size_of::<(u32, u32)>()
            + self.units.capacity() * size_of::<u16>()
            + self.refs.capacity() * size_of::<u16>()
    }

    #[inline]
    pub(crate) fn in_class(&self, class: u32, c: u32) -> bool {
        let class = &self.classes[class as usize];
        if c < 256 {
            return class.latin1[(c >> 6) as usize] & (1 << (c & 63)) != 0;
        }
        in_ranges(&self.ranges[class.start as usize..class.end as usize], c)
    }

    #[inline]
    pub(crate) fn in_class_i(&self, class: u32, c: u32) -> bool {
        if c < 256 {
            let class = &self.classes[class as usize];
            return class.latin1[(c >> 6) as usize] & (1 << (c & 63)) != 0;
        }
        let class = &self.classes[class as usize];
        in_ranges(
            &self.ranges[class.start as usize..class.end as usize],
            canonicalize(c, self.unicode),
        )
    }

    /// Whether `one` accepts the character `c`.
    #[inline]
    pub(crate) fn test(&self, one: One, c: u32) -> bool {
        match one {
            One::Char(v) => c == v,
            One::CharI(v) => canonicalize(c, self.unicode) == v,
            One::Dot => !is_line(c),
            One::Any => true,
            One::Space => is_space(c),
            One::NotSpace => !is_space(c),
            One::Class(class) => self.in_class(class, c),
            One::ClassI(class) => self.in_class_i(class, c),
        }
    }
}

fn in_ranges(ranges: &[(u32, u32)], c: u32) -> bool {
    let (mut lo, mut hi) = (0, ranges.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (low, high) = ranges[mid];
        if c < low {
            hi = mid;
        } else if c > high {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    false
}

pub(crate) fn is_line(c: u32) -> bool {
    matches!(c, 10 | 13 | 0x2028 | 0x2029)
}

pub(crate) fn is_space(c: u32) -> bool {
    if c < 256 {
        matches!(c, 9..=13 | 32 | 0xa0)
    } else {
        sandbolt_unicode::is_space(c)
    }
}

pub(crate) fn is_word(c: u32, ignore: bool) -> bool {
    matches!(c, 0x30..=0x39 | 0x41..=0x5a | 0x5f | 0x61..=0x7a)
        || (ignore && matches!(c, 0x017f | 0x212a))
}

/// Checks whether the bytecode starts with the loop over starting positions
/// (`SplitGoto 11; Any; Goto 0`).
fn has_search_prefix(body: &[u8]) -> bool {
    body.len() >= 11
        && Op::decode(body[0]) == Some(Op::SplitGoto)
        && jump(body, 1) == Some(11)
        && Op::decode(body[5]) == Some(Op::Any)
        && Op::decode(body[6]) == Some(Op::Goto)
        && jump(body, 7) == Some(0)
}

struct Lowering<'a> {
    body: &'a [u8],
    unicode: bool,
    captures: usize,
    ops: Vec<(usize, Op)>,
    target: Vec<bool>,
    program: Program,
    /// The instruction each op starts, by byte offset.
    index: Vec<u32>,
    /// Instructions whose operand is still a byte offset.
    fixups: Vec<u32>,
}

/// Lowers bytecode that `bytecode::validate` accepted.
pub(crate) fn lower(h: &Header<'_>, budget: &mut Budget<'_>) -> Result<Program> {
    let body = h.body;
    let unicode = h
        .flags
        .contains(RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS);
    let mut ops = Vec::new();
    let mut pc = 0;
    while pc < body.len() {
        budget.step()?;
        let op = Op::decode(body[pc]).expect("validated opcode");
        budget.push(&mut ops, (pc, op))?;
        pc = op.end(body, pc).expect("validated operands");
    }
    let mut target = Vec::new();
    budget.reserve(&mut target, body.len() + 1)?;
    target.resize(body.len() + 1, false);
    for &(pc, op) in &ops {
        if let Some(operand) = op.jump_operand(pc) {
            target[jump(body, operand).expect("validated jump")] = true;
        }
    }
    let mut first = 0;
    let search = !h.flags.contains(RegExpFlags::STICKY)
        && has_search_prefix(body)
        && !target[5]
        && !target[6]
        && ops.len() > 3;
    if search {
        // Only the prefix's own jumps reach its ops.
        let others = ops[3..].iter().any(|&(pc, op)| {
            op.jump_operand(pc)
                .is_some_and(|operand| jump(body, operand).expect("validated jump") < 11)
        });
        if !others {
            first = 3;
        }
    }
    let search = first == 3;
    let mut index = Vec::new();
    budget.reserve(&mut index, body.len())?;
    index.resize(body.len(), u32::MAX);
    let mut lowering = Lowering {
        body,
        unicode,
        captures: h.captures,
        ops,
        target,
        program: Program {
            insts: Vec::new(),
            classes: Vec::new(),
            ranges: Vec::new(),
            units: Vec::new(),
            refs: Vec::new(),
            search,
            unicode,
            captures: h.captures,
            registers: h.registers,
            start: Start::Any,
            needle: None,
        },
        index,
        fixups: Vec::new(),
    };
    let result = lowering.run(first, budget);
    let Lowering {
        ops,
        target,
        index,
        fixups,
        mut program,
        ..
    } = lowering;
    budget.free(ops);
    budget.free(target);
    budget.free(index);
    budget.free(fixups);
    result?;
    let (start, needle) = analyze(&program, budget)?;
    program.start = start;
    program.needle = needle;
    Ok(program)
}

impl Lowering<'_> {
    fn run(&mut self, first: usize, budget: &mut Budget<'_>) -> Result<()> {
        let mut i = first;
        while i < self.ops.len() {
            budget.step()?;
            i = self.lower_at(i, budget)?;
        }
        for k in 0..self.fixups.len() {
            budget.step()?;
            let at = self.fixups[k] as usize;
            let map = |t: u32| {
                let target = self.index[t as usize];
                debug_assert_ne!(target, u32::MAX, "jump into a fused instruction");
                target
            };
            let inst = &mut self.program.insts[at];
            match inst {
                Inst::Goto(t)
                | Inst::SplitNext(t)
                | Inst::SplitGoto(t)
                | Inst::Look(t)
                | Inst::NegLook(t)
                | Inst::Loop { target: t, .. }
                | Inst::LoopSplit { target: t, .. } => *t = map(*t),
                _ => unreachable!("fixup without a jump"),
            }
        }
        Ok(())
    }

    fn pc(&self, i: usize) -> usize {
        self.ops.get(i).map_or(self.body.len(), |&(pc, _)| pc)
    }

    fn op(&self, i: usize) -> Option<Op> {
        self.ops.get(i).map(|&(_, op)| op)
    }

    fn jump_of(&self, i: usize) -> usize {
        let (pc, op) = self.ops[i];
        jump(self.body, op.jump_operand(pc).expect("a jump")).expect("validated jump")
    }

    fn targeted(&self, i: usize) -> bool {
        self.target[self.pc(i)]
    }

    fn emit(&mut self, inst: Inst, budget: &mut Budget<'_>) -> Result<()> {
        budget.push(&mut self.program.insts, inst)
    }

    fn emit_jump(&mut self, inst: Inst, budget: &mut Budget<'_>) -> Result<()> {
        let at = self.program.insts.len() as u32;
        budget.push(&mut self.fixups, at)?;
        self.emit(inst, budget)
    }

    /// The one-character test op `i` makes, if it makes one.
    fn one(&mut self, i: usize, budget: &mut Budget<'_>) -> Result<Option<One>> {
        let (pc, op) = self.ops[i];
        let body = self.body;
        Ok(Some(match op {
            Op::Char => One::Char(u32::from(read16(body, pc + 1))),
            Op::CharI => One::CharI(u32::from(read16(body, pc + 1))),
            Op::Char32 => One::Char(read32(body, pc + 1)),
            Op::Char32I => One::CharI(read32(body, pc + 1)),
            Op::Dot => One::Dot,
            Op::Any => One::Any,
            Op::Space => One::Space,
            Op::NotSpace => One::NotSpace,
            Op::Range | Op::RangeI | Op::Range32 | Op::Range32I => {
                let fold = matches!(op, Op::RangeI | Op::Range32I);
                let class = self.class(pc, op, fold, budget)?;
                if fold {
                    One::ClassI(class)
                } else {
                    One::Class(class)
                }
            }
            _ => return Ok(None),
        }))
    }

    fn class(&mut self, pc: usize, op: Op, fold: bool, budget: &mut Budget<'_>) -> Result<u32> {
        let body = self.body;
        let wide = matches!(op, Op::Range32 | Op::Range32I);
        let count = usize::from(read16(body, pc + 1));
        let start = self.program.ranges.len();
        budget.reserve(&mut self.program.ranges, count)?;
        budget.steps(count)?;
        for k in 0..count {
            let (low, high) = if wide {
                (read32(body, pc + 3 + k * 8), read32(body, pc + 7 + k * 8))
            } else {
                (
                    u32::from(read16(body, pc + 3 + k * 4)),
                    u32::from(read16(body, pc + 5 + k * 4)),
                )
            };
            // A 16-bit table whose last interval ends at 0xFFFF goes on forever.
            let high = if !wide && k + 1 == count && high == 0xffff {
                u32::MAX
            } else {
                high
            };
            self.program.ranges.push((low, high));
        }
        let end = self.program.ranges.len();
        let ranges = &self.program.ranges[start..end];
        let mut latin1 = [0u64; 4];
        for c in 0..256u32 {
            let c2 = if fold {
                canonicalize(c, self.unicode)
            } else {
                c
            };
            if in_ranges(ranges, c2) {
                latin1[(c >> 6) as usize] |= 1 << (c & 63);
            }
        }
        let class = self.program.classes.len() as u32;
        budget.push(
            &mut self.program.classes,
            Class {
                latin1,
                start: start as u32,
                end: end as u32,
            },
        )?;
        Ok(class)
    }

    fn inst_for(one: One) -> Inst {
        match one {
            One::Char(c) => Inst::Char(c),
            One::CharI(c) => Inst::CharI(c),
            One::Dot => Inst::Dot,
            One::Any => Inst::Any,
            One::Space => Inst::Space,
            One::NotSpace => Inst::NotSpace,
            One::Class(k) => Inst::Class(k),
            One::ClassI(k) => Inst::ClassI(k),
        }
    }

    /// Returns the exact code units matched by the operation if a `Str` can
    /// replace it.
    fn literal_units(&self, i: usize) -> Option<([u16; 2], usize)> {
        let (pc, op) = self.ops[i];
        match op {
            Op::Char => {
                let c = read16(self.body, pc + 1);
                (!self.unicode || !(0xd800..=0xdfff).contains(&c)).then_some(([c, 0], 1))
            }
            Op::Char32 if self.unicode => {
                let c = read32(self.body, pc + 1);
                if (0x10000..=0x10ffff).contains(&c) {
                    let v = c - 0x10000;
                    Some(([0xd800 | (v >> 10) as u16, 0xdc00 | (v & 0x3ff) as u16], 2))
                } else if c <= 0xffff && !(0xd800..=0xdfff).contains(&c) {
                    Some(([c as u16, 0], 1))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Lowers the operation at `i` and any operations fused with it.
    /// Returns the index of the next operation.
    fn lower_at(&mut self, i: usize, budget: &mut Budget<'_>) -> Result<usize> {
        let (pc, op) = self.ops[i];
        self.index[pc] = self.program.insts.len() as u32;
        // `SplitNext end; x; Goto start` and `SplitGoto end; x; Goto start`.
        if matches!(op, Op::SplitNext | Op::SplitGoto)
            && self.op(i + 2) == Some(Op::Goto)
            && self.jump_of(i) == self.pc(i + 3)
            && self.jump_of(i + 2) == pc
            && !self.targeted(i + 1)
            && !self.targeted(i + 2)
            && let Some(one) = self.one(i + 1, budget)?
        {
            let inst = if op == Op::SplitNext {
                Inst::Star(one)
            } else {
                Inst::LazyStar(one)
            };
            self.emit(inst, budget)?;
            return Ok(i + 3);
        }
        // `x; SplitGoto x` and `x; SplitNext x`.
        if matches!(self.op(i + 1), Some(Op::SplitGoto | Op::SplitNext))
            && self.jump_of(i + 1) == pc
            && !self.targeted(i + 1)
            && let Some(one) = self.one(i, budget)?
        {
            self.emit(Self::inst_for(one), budget)?;
            self.emit(
                if self.op(i + 1) == Some(Op::SplitGoto) {
                    Inst::Star(one)
                } else {
                    Inst::LazyStar(one)
                },
                budget,
            )?;
            return Ok(i + 2);
        }
        if let Some((units, n)) = self.literal_units(i) {
            let mut end = i + 1;
            while end < self.ops.len() && !self.targeted(end) && self.literal_units(end).is_some() {
                end += 1;
            }
            if end > i + 1 {
                let at = self.program.units.len() as u32;
                for k in i..end {
                    let (units, n) = self.literal_units(k).expect("literal op");
                    budget.extend(&mut self.program.units, &units[..n])?;
                }
                let len = self.program.units.len() as u32 - at;
                self.emit(Inst::Str { at, len }, budget)?;
                return Ok(end);
            }
            let _ = (units, n);
        }
        if let Some(one) = self.one(i, budget)? {
            self.emit(Self::inst_for(one), budget)?;
            return Ok(i + 1);
        }
        let body = self.body;
        let reg = |k: usize| (self.captures * 2 + usize::from(body[pc + 1]) + k) as u32;
        let inst = match op {
            Op::LineStart => Inst::LineStart,
            Op::LineStartM => Inst::LineStartM,
            Op::LineEnd => Inst::LineEnd,
            Op::LineEndM => Inst::LineEndM,
            Op::Goto | Op::SplitGoto | Op::SplitNext | Op::Look | Op::NegLook => {
                let t = self.jump_of(i) as u32;
                let inst = match op {
                    Op::Goto => Inst::Goto(t),
                    Op::SplitGoto => Inst::SplitGoto(t),
                    Op::SplitNext => Inst::SplitNext(t),
                    Op::Look => Inst::Look(t),
                    _ => Inst::NegLook(t),
                };
                self.emit_jump(inst, budget)?;
                return Ok(i + 1);
            }
            Op::Match => Inst::Match,
            Op::LookMatch => Inst::LookMatch,
            Op::NegLookMatch => Inst::NegLookMatch,
            Op::SaveStart | Op::SaveEnd => {
                Inst::Save(u32::from(body[pc + 1]) * 2 + u32::from(op == Op::SaveEnd))
            }
            Op::SaveStart16 | Op::SaveEnd16 => {
                Inst::Save(u32::from(read16(body, pc + 1)) * 2 + u32::from(op == Op::SaveEnd16))
            }
            Op::SaveReset => Inst::SaveReset {
                from: u32::from(body[pc + 1]) * 2,
                to: (u32::from(body[pc + 2]) + 1) * 2,
            },
            Op::SaveReset16 => Inst::SaveReset {
                from: u32::from(read16(body, pc + 1)) * 2,
                to: (u32::from(read16(body, pc + 3)) + 1) * 2,
            },
            Op::SetI32 => Inst::SetI32 {
                slot: reg(0),
                value: read32(body, pc + 2),
            },
            Op::SetCharPos => Inst::SetCharPos(reg(0)),
            Op::CheckAdvance => Inst::CheckAdvance(reg(0)),
            Op::Loop => {
                let inst = Inst::Loop {
                    slot: reg(0),
                    target: self.jump_of(i) as u32,
                };
                self.emit_jump(inst, budget)?;
                return Ok(i + 1);
            }
            Op::LoopSplitGoto | Op::LoopSplitNext | Op::LoopAdvGoto | Op::LoopAdvNext => {
                let inst = Inst::LoopSplit {
                    slot: reg(0),
                    limit: read32(body, pc + 2),
                    target: self.jump_of(i) as u32,
                    goto_first: matches!(op, Op::LoopSplitGoto | Op::LoopAdvGoto),
                    check_advance: matches!(op, Op::LoopAdvGoto | Op::LoopAdvNext),
                };
                self.emit_jump(inst, budget)?;
                return Ok(i + 1);
            }
            Op::WordBoundary | Op::WordBoundaryI | Op::NotWordBoundary | Op::NotWordBoundaryI => {
                Inst::WordBoundary {
                    ignore: matches!(op, Op::WordBoundaryI | Op::NotWordBoundaryI),
                    negate: matches!(op, Op::NotWordBoundary | Op::NotWordBoundaryI),
                }
            }
            Op::BackRef | Op::BackRefI | Op::BackwardRef | Op::BackwardRefI => {
                let count = u16::from(body[pc + 1]);
                let at = self.program.refs.len() as u32;
                let refs = &body[pc + 2..pc + 2 + usize::from(count)];
                budget.reserve(&mut self.program.refs, refs.len())?;
                self.program.refs.extend(refs.iter().map(|&i| u16::from(i)));
                Inst::BackRef {
                    at,
                    count,
                    backward: matches!(op, Op::BackwardRef | Op::BackwardRefI),
                    ignore: matches!(op, Op::BackRefI | Op::BackwardRefI),
                }
            }
            Op::BackRef16 | Op::BackRefI16 | Op::BackwardRef16 | Op::BackwardRefI16 => {
                let count = read16(body, pc + 1);
                let at = self.program.refs.len() as u32;
                budget.reserve(&mut self.program.refs, usize::from(count))?;
                for k in 0..usize::from(count) {
                    budget.step()?;
                    self.program.refs.push(read16(body, pc + 3 + 2 * k));
                }
                Inst::BackRef {
                    at,
                    count,
                    backward: matches!(op, Op::BackwardRef16 | Op::BackwardRefI16),
                    ignore: matches!(op, Op::BackRefI16 | Op::BackwardRefI16),
                }
            }
            Op::Prev => Inst::Prev,
            Op::Invalid
            | Op::Char
            | Op::CharI
            | Op::Char32
            | Op::Char32I
            | Op::Dot
            | Op::Any
            | Op::Space
            | Op::NotSpace
            | Op::Range
            | Op::RangeI
            | Op::Range32
            | Op::Range32I => unreachable!("handled above"),
        };
        self.emit(inst, budget)?;
        Ok(i + 1)
    }
}

/// Determines whether matches must start at position 0 or with particular
/// code units. Follows every path from the first instruction through
/// instructions that consume no input. Returns `Start::Any` if a path could
/// match without consuming input or consume an unpredictable unit.
pub(crate) fn analyze(
    program: &Program,
    budget: &mut Budget<'_>,
) -> Result<(Start, Option<Needle>)> {
    if !program.search {
        return Ok((Start::Any, None));
    }
    let insts = &program.insts;
    let mut seen = Vec::new();
    budget.reserve(&mut seen, insts.len())?;
    seen.resize(insts.len(), false);
    let mut work = Vec::new();
    budget.push(&mut work, 0u32)?;
    let mut first = FirstUnits::default();
    let mut known = true;
    while let Some(pc) = work.pop() {
        budget.step()?;
        let pc = pc as usize;
        if seen[pc] {
            continue;
        }
        seen[pc] = true;
        let next: &[u32] = match insts[pc] {
            Inst::Save(_)
            | Inst::SaveReset { .. }
            | Inst::SetI32 { .. }
            | Inst::SetCharPos(_)
            | Inst::CheckAdvance(_)
            | Inst::LineStartM
            | Inst::WordBoundary { .. } => &[pc as u32 + 1],
            Inst::Goto(t) | Inst::Look(t) | Inst::NegLook(t) => &[t],
            Inst::SplitNext(t)
            | Inst::SplitGoto(t)
            | Inst::Loop { target: t, .. }
            | Inst::LoopSplit { target: t, .. } => &[pc as u32 + 1, t],
            Inst::LineStart => {
                first.at_zero = true;
                &[]
            }
            Inst::LineEnd => {
                first.at_end = true;
                &[]
            }
            Inst::LineEndM => {
                first.at_end = true;
                first.add(10);
                first.add(13);
                first.wide = true;
                &[]
            }
            Inst::Str { at, .. } => {
                first.add(u32::from(program.units[at as usize]));
                &[]
            }
            Inst::Char(c) => {
                first.one(program, One::Char(c));
                &[]
            }
            Inst::CharI(c) => {
                first.one(program, One::CharI(c));
                &[]
            }
            Inst::Dot => {
                first.one(program, One::Dot);
                &[]
            }
            Inst::Any => {
                first.one(program, One::Any);
                &[]
            }
            Inst::Space => {
                first.one(program, One::Space);
                &[]
            }
            Inst::NotSpace => {
                first.one(program, One::NotSpace);
                &[]
            }
            Inst::Class(k) => {
                first.one(program, One::Class(k));
                &[]
            }
            Inst::ClassI(k) => {
                first.one(program, One::ClassI(k));
                &[]
            }
            Inst::Star(one) | Inst::LazyStar(one) => {
                first.one(program, one);
                &[pc as u32 + 1]
            }
            Inst::Match
            | Inst::LookMatch
            | Inst::NegLookMatch
            | Inst::Prev
            | Inst::BackRef { .. } => {
                known = false;
                break;
            }
        };
        for &t in next {
            budget.push(&mut work, t)?;
        }
    }
    budget.free(seen);
    budget.free(work);
    let start = if !known || (first.wide && first.latin1 == [u64::MAX; 4]) {
        Start::Any
    } else if !first.consumes && !first.at_end {
        Start::Anchored
    } else {
        Start::Units {
            latin1: first.latin1,
            wide: first.wide,
            at_zero: first.at_zero,
            at_end: first.at_end,
        }
    };
    let needle = if start == Start::Anchored {
        None
    } else {
        find_needle(program, budget)?
    };
    Ok((start, needle))
}

/// Distances from the start of a match, in code units.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Span {
    min: u32,
    /// `None` for no bound.
    max: Option<u32>,
}

impl Span {
    fn add(self, min: u32, max: Option<u32>) -> Self {
        Self {
            min: self.min.saturating_add(min),
            max: self.max.zip(max).map(|(a, b)| a.saturating_add(b)),
        }
    }

    fn merge(into: &mut Option<Self>, span: Self) {
        *into = Some(match *into {
            None => span,
            Some(old) => Self {
                min: old.min.min(span.min),
                max: old.max.zip(span.max).map(|(a, b)| a.max(b)),
            },
        });
    }
}

/// Returns the minimum and maximum units consumed at `pc`, whether
/// execution can continue to the next instruction, and the possible jump
/// target. Returns `None` if the analysis can't track the instruction's
/// effect on position.
fn effect(program: &Program, pc: usize) -> Option<(u32, Option<u32>, bool, Option<u32>)> {
    let char_width = if program.unicode { Some(2) } else { Some(1) };
    Some(match program.insts[pc] {
        Inst::Char(c) => {
            let width = if program.unicode && c > 0xffff { 2 } else { 1 };
            (width, Some(width), true, None)
        }
        Inst::Str { len, .. } => (len, Some(len), true, None),
        Inst::CharI(_)
        | Inst::Dot
        | Inst::Any
        | Inst::Space
        | Inst::NotSpace
        | Inst::Class(_)
        | Inst::ClassI(_) => (1, char_width, true, None),
        Inst::LineStart
        | Inst::LineStartM
        | Inst::LineEnd
        | Inst::LineEndM
        | Inst::Save(_)
        | Inst::SaveReset { .. }
        | Inst::SetI32 { .. }
        | Inst::SetCharPos(_)
        | Inst::CheckAdvance(_)
        | Inst::WordBoundary { .. } => (0, Some(0), true, None),
        Inst::Goto(t) => (0, Some(0), false, Some(t)),
        Inst::SplitNext(t)
        | Inst::SplitGoto(t)
        | Inst::Look(t)
        | Inst::NegLook(t)
        | Inst::Loop { target: t, .. }
        | Inst::LoopSplit { target: t, .. } => (0, Some(0), true, Some(t)),
        Inst::Star(_) | Inst::LazyStar(_) | Inst::BackRef { .. } => (0, None, true, None),
        Inst::LookMatch | Inst::NegLookMatch | Inst::Match | Inst::Prev => return None,
    })
}

/// Finds a literal required in every match and computes its possible
/// distances from the start of the match. Prefers a bounded distance and
/// breaks ties in favor of the longer literal. The literal must be a `Str`
/// or a single-unit `Char` at an instruction on every path to `Match`.
fn find_needle(program: &Program, budget: &mut Budget<'_>) -> Result<Option<Needle>> {
    let insts = &program.insts;
    let n = insts.len();
    // Instructions inside a lookaround, which no path to `Match` runs as such.
    let mut inner = Vec::new();
    budget.reserve(&mut inner, n + 1)?;
    inner.resize(n + 1, 0i32);
    // Instructions a forward jump or a `Match` lets a path skip.
    let mut skipped = Vec::new();
    budget.reserve(&mut skipped, n + 1)?;
    skipped.resize(n + 1, 0i32);
    let mut looped = Vec::new();
    budget.reserve(&mut looped, n)?;
    looped.resize(n, false);
    for (pc, inst) in insts.iter().enumerate() {
        budget.step()?;
        match *inst {
            Inst::Look(t) | Inst::NegLook(t) => {
                inner[pc + 1] += 1;
                inner[t as usize] -= 1;
            }
            Inst::Match if pc + 1 < n => {
                skipped[pc + 1] += 1;
                skipped[n] -= 1;
            }
            _ => {}
        }
        if let Some((_, _, _, Some(t))) = effect(program, pc) {
            let t = t as usize;
            if t > pc + 1 {
                skipped[pc + 1] += 1;
                skipped[t] -= 1;
            } else if t <= pc {
                looped[t] = true;
            }
        }
    }
    let mut spans: Vec<Option<Span>> = Vec::new();
    budget.reserve(&mut spans, n + 1)?;
    spans.resize(n + 1, None);
    spans[0] = Some(Span {
        min: 0,
        max: Some(0),
    });
    let (mut depth, mut skip) = (0i32, 0i32);
    let mut best: Option<Needle> = None;
    let mut sound = true;
    for pc in 0..n {
        budget.step()?;
        depth += inner[pc];
        skip += skipped[pc];
        if depth > 0 {
            continue;
        }
        let Some(mut span) = spans[pc] else {
            continue;
        };
        if looped[pc] {
            span.max = None;
            spans[pc] = Some(span);
        }
        let Some((min, max, falls, jump)) = effect(program, pc) else {
            if !matches!(insts[pc], Inst::Match) {
                sound = false;
            }
            continue;
        };
        if skip == 0 {
            let found = match insts[pc] {
                Inst::Str { at, len } => Some((at, len)),
                _ => None,
            };
            if let Some((at, len)) = found {
                let candidate = Needle {
                    at,
                    len,
                    min: span.min,
                    max: span.max,
                };
                let better = best.is_none_or(|b| {
                    (candidate.max.is_some(), candidate.len) > (b.max.is_some(), b.len)
                });
                if better {
                    best = Some(candidate);
                }
            }
        }
        if falls {
            Span::merge(&mut spans[pc + 1], span.add(min, max));
        }
        if let Some(t) = jump {
            let t = t as usize;
            if t > pc {
                Span::merge(&mut spans[t], span);
            } else if spans[t].is_none_or(|target| target.min > span.min) {
                // A loop could reach this point by a shorter path than
                // expected. Stop the analysis rather than overestimate the
                // distance.
                sound = false;
            }
        }
    }
    budget.free(inner);
    budget.free(skipped);
    budget.free(looped);
    budget.free(spans);
    Ok(best.filter(|_| sound))
}

#[derive(Default)]
struct FirstUnits {
    latin1: [u64; 4],
    wide: bool,
    consumes: bool,
    at_zero: bool,
    at_end: bool,
}

impl FirstUnits {
    fn add(&mut self, unit: u32) {
        self.consumes = true;
        if unit < 256 {
            self.latin1[(unit >> 6) as usize] |= 1 << (unit & 63);
        } else {
            self.wide = true;
        }
    }

    /// Adds the first units of the characters `one` accepts.
    fn one(&mut self, program: &Program, one: One) {
        self.consumes = true;
        match one {
            One::Char(c) => self.add(c),
            One::Class(k) => {
                let class = &program.classes[k as usize];
                for (dst, src) in self.latin1.iter_mut().zip(class.latin1) {
                    *dst |= src;
                }
                if class.end > class.start && program.ranges[class.end as usize - 1].1 >= 256 {
                    self.wide = true;
                }
            }
            One::CharI(_) | One::Dot | One::Any | One::Space | One::NotSpace | One::ClassI(_) => {
                // Characters from 256 on can fold to or pass all of these.
                self.wide = true;
                for c in 0..256 {
                    if program.test(one, c) {
                        self.add(c);
                    }
                }
            }
        }
    }
}
