use crate::alloc::Budget;
use crate::bytecode::FastMatch;
use crate::escape::{is_high, is_low, join_surrogates};
use crate::program::{Inst, Program, Start, is_line, is_space, is_word};
use crate::{
    CaptureSpans, CompiledRegExp, INLINE_CAPTURES, MatchResult, MatchSpans, RegExpError,
    RegExpFlags, RegExpHost, RegExpInput, canonicalize,
};
use std::mem::size_of;

type Result<T> = std::result::Result<T, RegExpError>;
const POLL_INTERVAL: u32 = 512;
const SCAN_POLL_CHUNK: usize = 4096;
const MISSING: usize = usize::MAX;
const INLINE_SLOTS: usize = 16;
const INLINE_FRAMES: usize = 16;
const INLINE_UNDO: usize = 16;
/// Slots a `SaveReset` clears, or captures a `BackRef` looks through, between
/// polls of the host. Instructions over fewer than 255 captures never reach
/// them.
const SLOTS_PER_POLL: u32 = 512;
const REFS_PER_POLL: usize = 256;

// Charge the host's stack for matching state using libregexp's layout. A
// slot costs one word, a choice point costs five, and an undo entry costs
// two.
const SLOT_COST: usize = size_of::<usize>();
const FRAME_COST: usize = 5 * size_of::<usize>();
const UNDO_COST: usize = 2 * size_of::<usize>();
/// How much more stack one check asks for, so that most pushes need none.
const STACK_SLACK: usize = 64 * FRAME_COST;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Resume at `pc`.
    Split,
    /// Resume at `pc`. Keep a choice one character back until `aux`, the
    /// run's first position.
    Run,
    /// A `LazyStar` at `pc` that matches one more character before resuming
    /// at `pc + 1`.
    Lazy,
    Positive,
    Negative,
}

#[derive(Clone, Copy)]
struct Frame {
    pc: u32,
    pos: u32,
    undo: u32,
    aux: u32,
    kind: Kind,
}

impl Frame {
    const ZERO: Self = Self {
        pc: 0,
        pos: 0,
        undo: 0,
        aux: 0,
        kind: Kind::Split,
    };
}

#[derive(Clone, Copy)]
struct Undo {
    index: u32,
    old: usize,
}

impl Undo {
    const ZERO: Self = Self { index: 0, old: 0 };
}

/// A stack that starts in place and moves to the heap, charged, once it outgrows that.
struct SmallBuf<T: Copy, const N: usize> {
    inline: [T; N],
    heap: Vec<T>,
    len: usize,
}

impl<T: Copy, const N: usize> SmallBuf<T, N> {
    fn new(fill: T) -> Self {
        Self {
            inline: [fill; N],
            heap: Vec::new(),
            len: 0,
        }
    }

    fn filled(count: usize, fill: T, budget: &mut Budget<'_>) -> Result<Self> {
        let mut buf = Self::new(fill);
        if count > N {
            budget.reserve(&mut buf.heap, count)?;
            buf.heap.resize(count, fill);
        }
        buf.len = count;
        Ok(buf)
    }

    #[inline]
    fn spilled(&self) -> bool {
        self.len > N || !self.heap.is_empty()
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn as_slice(&self) -> &[T] {
        if self.spilled() {
            &self.heap[..self.len]
        } else {
            &self.inline[..self.len]
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        if self.spilled() {
            &mut self.heap[..self.len]
        } else {
            &mut self.inline[..self.len]
        }
    }

    #[inline]
    fn last(&self) -> Option<&T> {
        self.as_slice().last()
    }

    #[inline]
    fn push(&mut self, value: T, budget: &mut Budget<'_>) -> Result<()> {
        if self.heap.is_empty() {
            if self.len < N {
                self.inline[self.len] = value;
                self.len += 1;
                return Ok(());
            }
            budget.reserve(&mut self.heap, N * 2)?;
            self.heap.extend_from_slice(&self.inline);
        } else if self.len == self.heap.len() {
            budget.reserve(&mut self.heap, 1)?;
            self.heap.push(value);
            self.len += 1;
            return Ok(());
        }
        if self.len == self.heap.len() {
            self.heap.push(value);
        } else {
            self.heap[self.len] = value;
        }
        self.len += 1;
        Ok(())
    }

    /// Pushes back what a pop just took off.
    #[inline]
    fn repush(&mut self, value: T) {
        if self.heap.is_empty() {
            self.inline[self.len] = value;
        } else {
            self.heap[self.len] = value;
        }
        self.len += 1;
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(if self.heap.is_empty() {
            self.inline[self.len]
        } else {
            self.heap[self.len]
        })
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
}

pub(crate) fn exec(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<MatchResult>> {
    let Some(spans) = exec_spans(re, input, start, usize::MAX, host)? else {
        return Ok(None);
    };
    let captures = match spans {
        MatchSpans::Heap(captures) => captures,
        MatchSpans::Inline { len, captures } => {
            let mut budget = Budget::new(host);
            let mut out = Vec::new();
            budget.reserve(&mut out, usize::from(len))?;
            out.extend_from_slice(&captures[..usize::from(len)]);
            out
        }
    };
    Ok(Some(MatchResult { captures }))
}

/// Moves a start inside a surrogate pair back to the pair, in Unicode mode.
fn adjust_start(re: &CompiledRegExp, input: RegExpInput<'_>, start: usize) -> usize {
    let unicode = re
        .plan
        .flags
        .contains(RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS);
    if unicode
        && start > 0
        && input.unit(start).is_some_and(is_low)
        && input.unit(start - 1).is_some_and(is_high)
    {
        start - 1
    } else {
        start
    }
}

fn literal_depth(re: &CompiledRegExp, host: &mut dyn RegExpHost) -> Result<()> {
    let depth = re
        .plan
        .captures
        .saturating_mul(2)
        .saturating_mul(size_of::<usize>());
    if host.check_stack(depth) {
        Ok(())
    } else {
        Err(RegExpError::StackOverflow)
    }
}

pub(crate) fn exec_single(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start: usize,
    last: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<(usize, usize)>> {
    if start > input.len() || start > last {
        return Ok(None);
    }
    let start = adjust_start(re, input, start);
    match &re.plan.fast {
        FastMatch::LiteralLatin1 { bytes, len, sticky } => {
            literal_depth(re, host)?;
            exec_literal_latin1_span(
                &bytes[..usize::from(*len)],
                *sticky,
                input,
                start,
                last,
                host,
            )
        }
        FastMatch::LiteralUtf16 { units, len, sticky } => {
            literal_depth(re, host)?;
            exec_literal_utf16_span(
                &units[..usize::from(*len)],
                *sticky,
                input,
                start,
                last,
                host,
            )
        }
        FastMatch::None => {
            run(re, input, start, last, host, |vm| Ok(vm.span())).map(Option::flatten)
        }
    }
}

pub(crate) fn exec_spans(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start: usize,
    last: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<MatchSpans>> {
    if start > input.len() || start > last {
        return Ok(None);
    }
    let start = adjust_start(re, input, start);
    let found = match &re.plan.fast {
        FastMatch::LiteralLatin1 { bytes, len, sticky } => {
            literal_depth(re, host)?;
            exec_literal_latin1_span(
                &bytes[..usize::from(*len)],
                *sticky,
                input,
                start,
                last,
                host,
            )?
        }
        FastMatch::LiteralUtf16 { units, len, sticky } => {
            literal_depth(re, host)?;
            exec_literal_utf16_span(
                &units[..usize::from(*len)],
                *sticky,
                input,
                start,
                last,
                host,
            )?
        }
        FastMatch::None => return run(re, input, start, last, host, |vm| vm.result()),
    };
    Ok(found.map(|(s, e)| MatchSpans::single(s, e)))
}

pub(crate) fn visit_spans<R>(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start: usize,
    last: usize,
    host: &mut dyn RegExpHost,
    visit: impl FnOnce(CaptureSpans<'_>) -> R,
) -> Result<Option<R>> {
    if matches!(re.plan.fast, FastMatch::None) {
        if start > input.len() || start > last {
            return Ok(None);
        }
        let start = adjust_start(re, input, start);
        return run(re, input, start, last, host, |vm| {
            let slots = &vm.slots.as_slice()[..vm.program.captures * 2];
            Ok(visit(CaptureSpans(slots)))
        });
    }
    exec_single(re, input, start, last, host)
        .map(|span| span.map(|(s, e)| visit(CaptureSpans(&[s, e]))))
}

/// Runs the VM and reads what `output` takes from a match.
/// Keep the VM's stack buffers out of the literal path.
#[inline(never)]
fn run<R>(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start: usize,
    last: usize,
    host: &mut dyn RegExpHost,
    output: impl FnOnce(&mut Vm<'_, '_>) -> Result<R>,
) -> Result<Option<R>> {
    let program = &re.plan.program;
    if input.len() >= u32::MAX as usize {
        return Err(RegExpError::OutOfMemory);
    }
    let slot_count = program.captures * 2 + program.registers;
    let depth = slot_count.saturating_mul(SLOT_COST);
    if !host.check_stack(depth) {
        return Err(RegExpError::StackOverflow);
    }
    let mut budget = Budget::new(host);
    let slots = SmallBuf::filled(slot_count, MISSING, &mut budget)?;
    let mut vm = Vm {
        program,
        slots,
        frames: SmallBuf::new(Frame::ZERO),
        undo: SmallBuf::new(Undo::ZERO),
        budget,
        remaining: POLL_INTERVAL,
        base: program.search,
        stack_ok: depth,
    };
    let matched = match input {
        RegExpInput::Latin1(bytes) => vm.exec(Latin1(bytes), start, last)?,
        RegExpInput::Utf16(units) if program.unicode => vm.exec(Utf16Pairs(units), start, last)?,
        RegExpInput::Utf16(units) => vm.exec(Utf16(units), start, last)?,
    };
    if matched {
        output(&mut vm).map(Some)
    } else {
        Ok(None)
    }
}

/// The subject, read one character at a time.
trait Text: Copy {
    fn len(self) -> usize;
    /// Returns the unit at `at`. The index must be below the length.
    fn unit(self, at: usize) -> u32;
    /// Returns the character at `at` and the next position without reading
    /// past `end`.
    fn next_in(self, at: usize, end: usize) -> Option<(u32, usize)>;
    /// Returns the character before `at` and its position without reading
    /// before `start`.
    fn prev(self, at: usize, start: usize) -> Option<(u32, usize)>;
    /// Whether the units at `at` are `literal`.
    fn starts_with(self, at: usize, literal: &[u16]) -> bool;
    /// Whether a match can't start at `at`, inside a surrogate pair.
    fn mid_pair(self, at: usize) -> bool;
    /// The first position in `from..to` holding `unit`.
    fn find_unit(self, from: usize, to: usize, unit: u16) -> Option<usize>;

    #[inline]
    fn next(self, at: usize) -> Option<(u32, usize)> {
        self.next_in(at, self.len())
    }
}

#[derive(Clone, Copy)]
struct Latin1<'a>(&'a [u8]);

impl Text for Latin1<'_> {
    #[inline]
    fn len(self) -> usize {
        self.0.len()
    }

    #[inline]
    fn unit(self, at: usize) -> u32 {
        u32::from(self.0[at])
    }

    #[inline]
    fn next_in(self, at: usize, end: usize) -> Option<(u32, usize)> {
        if at < end {
            Some((u32::from(self.0[at]), at + 1))
        } else {
            None
        }
    }

    #[inline]
    fn prev(self, at: usize, start: usize) -> Option<(u32, usize)> {
        if at > start {
            Some((u32::from(self.0[at - 1]), at - 1))
        } else {
            None
        }
    }

    #[inline]
    fn starts_with(self, at: usize, literal: &[u16]) -> bool {
        self.0
            .get(at..at + literal.len())
            .is_some_and(|units| units.iter().zip(literal).all(|(&a, &b)| u16::from(a) == b))
    }

    #[inline]
    fn mid_pair(self, _at: usize) -> bool {
        false
    }

    fn find_unit(self, from: usize, to: usize, unit: u16) -> Option<usize> {
        let byte = u8::try_from(unit).ok()?;
        self.0[from..to]
            .iter()
            .position(|&b| b == byte)
            .map(|i| from + i)
    }
}

/// UTF-16 read unit by unit, outside Unicode mode.
#[derive(Clone, Copy)]
struct Utf16<'a>(&'a [u16]);

impl Text for Utf16<'_> {
    #[inline]
    fn len(self) -> usize {
        self.0.len()
    }

    #[inline]
    fn unit(self, at: usize) -> u32 {
        u32::from(self.0[at])
    }

    #[inline]
    fn next_in(self, at: usize, end: usize) -> Option<(u32, usize)> {
        if at < end {
            Some((u32::from(self.0[at]), at + 1))
        } else {
            None
        }
    }

    #[inline]
    fn prev(self, at: usize, start: usize) -> Option<(u32, usize)> {
        if at > start {
            Some((u32::from(self.0[at - 1]), at - 1))
        } else {
            None
        }
    }

    #[inline]
    fn starts_with(self, at: usize, literal: &[u16]) -> bool {
        self.0
            .get(at..at + literal.len())
            .is_some_and(|units| units == literal)
    }

    #[inline]
    fn mid_pair(self, _at: usize) -> bool {
        false
    }

    fn find_unit(self, from: usize, to: usize, unit: u16) -> Option<usize> {
        self.0[from..to]
            .iter()
            .position(|&u| u == unit)
            .map(|i| from + i)
    }
}

/// UTF-16 read by code point, in Unicode mode.
#[derive(Clone, Copy)]
struct Utf16Pairs<'a>(&'a [u16]);

impl Text for Utf16Pairs<'_> {
    #[inline]
    fn len(self) -> usize {
        self.0.len()
    }

    #[inline]
    fn unit(self, at: usize) -> u32 {
        u32::from(self.0[at])
    }

    #[inline]
    fn next_in(self, at: usize, end: usize) -> Option<(u32, usize)> {
        if at >= end {
            return None;
        }
        let c = u32::from(self.0[at]);
        if is_high(c) && at + 1 < end {
            let low = u32::from(self.0[at + 1]);
            if is_low(low) {
                return Some((join_surrogates(c, low), at + 2));
            }
        }
        Some((c, at + 1))
    }

    #[inline]
    fn prev(self, at: usize, start: usize) -> Option<(u32, usize)> {
        if at <= start {
            return None;
        }
        let prior = at - 1;
        let c = u32::from(self.0[prior]);
        if is_low(c) && prior > start {
            let high = u32::from(self.0[prior - 1]);
            if is_high(high) {
                return Some((join_surrogates(high, c), prior - 1));
            }
        }
        Some((c, prior))
    }

    #[inline]
    fn starts_with(self, at: usize, literal: &[u16]) -> bool {
        self.0
            .get(at..at + literal.len())
            .is_some_and(|units| units == literal)
    }

    #[inline]
    fn mid_pair(self, at: usize) -> bool {
        at > 0
            && at < self.0.len()
            && is_low(u32::from(self.0[at]))
            && is_high(u32::from(self.0[at - 1]))
    }

    fn find_unit(self, from: usize, to: usize, unit: u16) -> Option<usize> {
        Utf16(self.0).find_unit(from, to, unit)
    }
}

struct Vm<'p, 'h> {
    program: &'p Program,
    slots: SmallBuf<usize, INLINE_SLOTS>,
    frames: SmallBuf<Frame, INLINE_FRAMES>,
    undo: SmallBuf<Undo, INLINE_UNDO>,
    budget: Budget<'h>,
    remaining: u32,
    /// The VM runs the bytecode's loop over starting positions itself. It
    /// logs writes as if the loop's choice point were below every frame.
    base: bool,
    /// The depth the host has already allowed.
    stack_ok: usize,
}

impl Vm<'_, '_> {
    #[inline]
    fn tick(&mut self) -> Result<()> {
        self.remaining -= 1;
        if self.remaining == 0 {
            return self.poll();
        }
        Ok(())
    }

    /// Charges one tick per 64 units of a literal comparison so long
    /// literals cost as much as many instructions.
    #[inline]
    fn compared(&mut self, units: usize) -> Result<()> {
        let ticks = u32::try_from(units / 64).unwrap_or(u32::MAX);
        if ticks < self.remaining {
            self.remaining -= ticks;
            return Ok(());
        }
        self.poll()
    }

    /// Asks the host whether to stop, and starts the next interval of ticks.
    #[cold]
    fn poll(&mut self) -> Result<()> {
        self.remaining = POLL_INTERVAL;
        if self.budget.host.poll_interrupt() {
            Err(RegExpError::Interrupted)
        } else {
            Ok(())
        }
    }

    #[inline]
    fn check_depth(&mut self, frames: usize, undo: usize) -> Result<()> {
        let depth = self
            .slots
            .len()
            .saturating_mul(SLOT_COST)
            .saturating_add((frames + usize::from(self.base)).saturating_mul(FRAME_COST))
            .saturating_add(undo.saturating_mul(UNDO_COST));
        if depth <= self.stack_ok {
            Ok(())
        } else {
            self.check_depth_slow(depth)
        }
    }

    #[cold]
    fn check_depth_slow(&mut self, depth: usize) -> Result<()> {
        let host = &mut self.budget.host;
        if host.check_stack(depth.saturating_add(STACK_SLACK)) {
            self.stack_ok = depth.saturating_add(STACK_SLACK);
            Ok(())
        } else if host.check_stack(depth) {
            self.stack_ok = depth;
            Ok(())
        } else {
            Err(RegExpError::StackOverflow)
        }
    }

    #[inline]
    fn push_split<T: Text>(&mut self, text: T, pc: usize, pos: usize) -> Result<()> {
        // Consecutive choices can share one frame if they restore the same slots.
        let undo = self.undo.len();
        if let Some(frame) = self.frames.as_mut_slice().last_mut()
            && frame.pc as usize == pc
            && frame.undo as usize == undo
        {
            let first = match frame.kind {
                Kind::Split => Some(frame.pos),
                Kind::Run => Some(frame.aux),
                _ => None,
            };
            if let Some(first) = first
                && text.prev(pos, first as usize).map(|(_, prev)| prev) == Some(frame.pos as usize)
            {
                frame.pos = pos as u32;
                frame.aux = first;
                frame.kind = Kind::Run;
                return Ok(());
            }
        }
        self.push(pc, pos, Kind::Split, 0)
    }

    #[inline]
    fn push(&mut self, pc: usize, pos: usize, kind: Kind, aux: usize) -> Result<()> {
        self.check_depth(self.frames.len() + 1, self.undo.len())?;
        let undo = u32::try_from(self.undo.len()).map_err(|_| RegExpError::OutOfMemory)?;
        self.frames.push(
            Frame {
                pc: pc as u32,
                pos: pos as u32,
                undo,
                aux: aux as u32,
                kind,
            },
            &mut self.budget,
        )
    }

    #[inline]
    fn write(&mut self, index: usize, value: usize, dedup: bool) -> Result<()> {
        let logged = match self.frames.last() {
            Some(frame) => Some(frame.undo as usize),
            None if self.base => Some(0),
            None => None,
        };
        if let Some(from) = logged
            && (!dedup
                || !self.undo.as_slice()[from..]
                    .iter()
                    .rev()
                    .any(|u| u.index as usize == index))
        {
            self.check_depth(self.frames.len(), self.undo.len() + 1)?;
            let old = self.slots.as_slice()[index];
            self.undo.push(
                Undo {
                    index: index as u32,
                    old,
                },
                &mut self.budget,
            )?;
        }
        self.slots.as_mut_slice()[index] = value;
        Ok(())
    }

    #[inline]
    fn restore(&mut self, to: usize) {
        while self.undo.len() > to {
            let saved = self.undo.pop().expect("pending undo");
            self.slots.as_mut_slice()[saved.index as usize] = saved.old;
        }
    }

    fn reg_value(&self, i: usize) -> Result<usize> {
        let value = self.slots.as_slice()[i];
        if value == MISSING {
            Err(RegExpError::InvalidBytecode)
        } else {
            Ok(value)
        }
    }

    /// Pops choice points until one gives a place to resume.
    fn backtrack<T: Text>(&mut self, text: T) -> Result<Option<(usize, usize)>> {
        while let Some(mut frame) = self.frames.pop() {
            self.tick()?;
            self.restore(frame.undo as usize);
            let (pc, pos) = (frame.pc as usize, frame.pos as usize);
            match frame.kind {
                Kind::Split | Kind::Negative => return Ok(Some((pc, pos))),
                Kind::Run => {
                    let first = frame.aux as usize;
                    if pos > first {
                        let (_, prev) = text.prev(pos, first).expect("previous character in run");
                        frame.pos = prev as u32;
                        self.frames.repush(frame);
                    }
                    return Ok(Some((pc, pos)));
                }
                Kind::Lazy => {
                    let Inst::LazyStar(one) = self.program.insts[pc] else {
                        unreachable!("lazy frame without its loop")
                    };
                    if let Some((c, next)) = text.next(pos)
                        && self.program.test(one, c)
                    {
                        frame.pos = next as u32;
                        self.frames.repush(frame);
                        return Ok(Some((pc + 1, next)));
                    }
                }
                Kind::Positive => {}
            }
        }
        Ok(None)
    }

    fn finish_look(&mut self, kind: Kind) -> Result<(usize, usize)> {
        loop {
            self.tick()?;
            let frame = self.frames.pop().ok_or(RegExpError::InvalidBytecode)?;
            if kind == Kind::Negative {
                self.restore(frame.undo as usize);
            }
            if frame.kind == kind {
                if self.frames.is_empty() && !self.base {
                    self.undo.truncate(0);
                }
                return Ok((frame.pc as usize, frame.pos as usize));
            }
            if !matches!(frame.kind, Kind::Split | Kind::Run | Kind::Lazy) {
                return Err(RegExpError::InvalidBytecode);
            }
        }
    }

    /// Tries start positions from `start` to `last`, or only `start` if the
    /// program has no start-position loop.
    fn exec<T: Text>(&mut self, text: T, start: usize, last: usize) -> Result<bool> {
        if !self.program.search {
            return self.attempt(text, start);
        }
        let len = text.len();
        let last = last.min(len);
        // Skip an unbounded needle if it could scan for matches we cannot try.
        let needle = self.program.needle.filter(|needle| {
            needle.max.is_some() || last >= len.saturating_sub(needle.len as usize)
        });
        let mut pos = start;
        // With a needle, the last start its current occurrence allows.
        let mut window = None;
        while pos <= last {
            if let Some(needle) = needle
                && window.is_none_or(|end| pos > end)
            {
                let literal =
                    &self.program.units[needle.at as usize..(needle.at + needle.len) as usize];
                let from = pos.saturating_add(needle.min as usize);
                let through = needle
                    .max
                    .map_or(len, |max| last.saturating_add(max as usize));
                let Some(found) = self.find(text, from, through, literal)? else {
                    return Ok(false);
                };
                let end = found - needle.min as usize;
                if let Some(max) = needle.max {
                    pos = pos.max(found.saturating_sub(max as usize));
                }
                window = Some(end);
            }
            let limit = window.map_or(last, |end| end.min(last));
            let Some(at) = self.candidate(text, pos, limit)? else {
                pos = limit + 1;
                continue;
            };
            pos = at;
            self.tick()?;
            if self.attempt(text, pos)? {
                return Ok(true);
            }
            self.restore(0);
            match text.next(pos) {
                Some((_, next)) => pos = next,
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// The first position in `from..=through` where `literal` occurs.
    fn find<T: Text>(
        &mut self,
        text: T,
        mut from: usize,
        through: usize,
        literal: &[u16],
    ) -> Result<Option<usize>> {
        let len = text.len();
        let Some(last) = len.checked_sub(literal.len()) else {
            return Ok(None);
        };
        let last = last.min(through);
        // Positions scanned and units compared since the last poll. A
        // failed start can compare the whole literal.
        let mut work = 0;
        while from <= last {
            let start = from;
            let end = (from + SCAN_POLL_CHUNK).min(last + 1);
            match text.find_unit(from, end, literal[0]) {
                Some(at) if text.starts_with(at, literal) => return Ok(Some(at)),
                Some(at) => {
                    from = at + 1;
                    work += literal.len();
                }
                None => from = end,
            }
            work += from - start;
            if work >= SCAN_POLL_CHUNK {
                work = 0;
                if self.budget.host.poll_interrupt() {
                    return Err(RegExpError::Interrupted);
                }
            }
        }
        Ok(None)
    }

    /// The first position in `pos..=last` where a match may start.
    fn candidate<T: Text>(
        &mut self,
        text: T,
        mut pos: usize,
        last: usize,
    ) -> Result<Option<usize>> {
        if pos > last {
            return Ok(None);
        }
        let len = text.len();
        match &self.program.start {
            Start::Any => {
                while text.mid_pair(pos) {
                    pos += 1;
                }
                Ok((pos <= last).then_some(pos))
            }
            Start::Anchored => Ok((pos == 0).then_some(0)),
            Start::Units {
                latin1,
                wide,
                at_zero,
                at_end,
            } => {
                if pos == 0 && *at_zero {
                    return Ok(Some(0));
                }
                let (latin1, wide, at_end) = (*latin1, *wide, *at_end);
                let mut polled = pos;
                loop {
                    while pos <= last && pos < len {
                        let unit = text.unit(pos);
                        if if unit < 256 {
                            latin1[(unit >> 6) as usize] & (1 << (unit & 63)) != 0
                        } else {
                            wide
                        } {
                            break;
                        }
                        pos += 1;
                        if pos - polled >= SCAN_POLL_CHUNK {
                            polled = pos;
                            if self.budget.host.poll_interrupt() {
                                return Err(RegExpError::Interrupted);
                            }
                        }
                    }
                    if pos > last {
                        return Ok(None);
                    }
                    if pos == len {
                        return Ok(at_end.then_some(len));
                    }
                    if !text.mid_pair(pos) {
                        return Ok(Some(pos));
                    }
                    pos += 1;
                }
            }
        }
    }

    /// Runs the program from its first instruction at `pos`.
    fn attempt<T: Text>(&mut self, text: T, mut pos: usize) -> Result<bool> {
        let program = self.program;
        let insts = &program.insts[..];
        let len = text.len();
        let mut pc = 0usize;
        loop {
            let ok = match insts[pc] {
                Inst::Char(v) => match text.next(pos) {
                    Some((c, next)) if c == v => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::CharI(v) => match text.next(pos) {
                    Some((c, next)) if canonicalize(c, program.unicode) == v => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::Str { at, len: n } => {
                    let literal = &program.units[at as usize..(at + n) as usize];
                    self.compared(literal.len())?;
                    if text.starts_with(pos, literal) {
                        pos += literal.len();
                        true
                    } else {
                        false
                    }
                }
                Inst::Dot => match text.next(pos) {
                    Some((c, next)) if !is_line(c) => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::Any => match text.next(pos) {
                    Some((_, next)) => {
                        pos = next;
                        true
                    }
                    None => false,
                },
                Inst::Space | Inst::NotSpace => match text.next(pos) {
                    Some((c, next)) if is_space(c) == matches!(insts[pc], Inst::Space) => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::Class(k) => match text.next(pos) {
                    Some((c, next)) if program.in_class(k, c) => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::ClassI(k) => match text.next(pos) {
                    Some((c, next)) if program.in_class_i(k, c) => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::LineStart => pos == 0,
                Inst::LineStartM => pos == 0 || text.prev(pos, 0).is_some_and(|(c, _)| is_line(c)),
                Inst::LineEnd => pos == len,
                Inst::LineEndM => pos == len || text.next(pos).is_some_and(|(c, _)| is_line(c)),
                Inst::Goto(target) => {
                    let target = target as usize;
                    if target <= pc {
                        self.tick()?;
                    }
                    pc = target;
                    continue;
                }
                Inst::SplitNext(target) => {
                    self.push_split(text, target as usize, pos)?;
                    true
                }
                Inst::SplitGoto(target) => {
                    self.push_split(text, pc + 1, pos)?;
                    if target as usize <= pc {
                        self.tick()?;
                    }
                    pc = target as usize;
                    continue;
                }
                Inst::Look(target) => {
                    self.push(target as usize, pos, Kind::Positive, 0)?;
                    true
                }
                Inst::NegLook(target) => {
                    self.push(target as usize, pos, Kind::Negative, 0)?;
                    true
                }
                Inst::LookMatch => {
                    (pc, pos) = self.finish_look(Kind::Positive)?;
                    continue;
                }
                Inst::NegLookMatch => {
                    (pc, pos) = self.finish_look(Kind::Negative)?;
                    false
                }
                Inst::Save(slot) => {
                    self.write(slot as usize, pos, false)?;
                    true
                }
                Inst::SaveReset { from, to } => {
                    let mut at = from;
                    loop {
                        let end = to.min(at.saturating_add(SLOTS_PER_POLL));
                        for i in at..end {
                            self.write(i as usize, MISSING, false)?;
                        }
                        if end == to {
                            break;
                        }
                        at = end;
                        self.poll()?;
                    }
                    true
                }
                Inst::SetI32 { slot, value } => {
                    self.write(slot as usize, value as usize, true)?;
                    true
                }
                Inst::SetCharPos(slot) => {
                    self.write(slot as usize, pos, true)?;
                    true
                }
                Inst::CheckAdvance(slot) => self.reg_value(slot as usize)? != pos,
                Inst::Loop { slot, target } => {
                    let slot = slot as usize;
                    let counter = (self.reg_value(slot)? as u32).wrapping_sub(1);
                    self.write(slot, counter as usize, true)?;
                    if counter != 0 {
                        self.tick()?;
                        pc = target as usize;
                        continue;
                    }
                    true
                }
                Inst::LoopSplit {
                    slot,
                    limit,
                    target,
                    goto_first,
                    check_advance,
                } => {
                    let slot = slot as usize;
                    let counter = (self.reg_value(slot)? as u32).wrapping_sub(1);
                    self.write(slot, counter as usize, true)?;
                    if counter > limit {
                        self.tick()?;
                        pc = target as usize;
                        continue;
                    }
                    if check_advance && counter != limit && self.reg_value(slot + 1)? == pos {
                        false
                    } else if counter == 0 {
                        true
                    } else if goto_first {
                        self.push_split(text, pc + 1, pos)?;
                        self.tick()?;
                        pc = target as usize;
                        continue;
                    } else {
                        self.push_split(text, target as usize, pos)?;
                        true
                    }
                }
                Inst::WordBoundary { ignore, negate } => {
                    let previous = text.prev(pos, 0).is_some_and(|(c, _)| is_word(c, ignore));
                    let current = text.next(pos).is_some_and(|(c, _)| is_word(c, ignore));
                    (previous != current) != negate
                }
                Inst::BackRef {
                    at,
                    count,
                    backward,
                    ignore,
                } => {
                    let refs = &program.refs[at as usize..at as usize + usize::from(count)];
                    match self.backrefs(text, refs, pos, backward, ignore)? {
                        Some(next) => {
                            pos = next;
                            true
                        }
                        None => false,
                    }
                }
                Inst::Prev => match text.prev(pos, 0) {
                    Some((_, prev)) => {
                        pos = prev;
                        true
                    }
                    None => false,
                },
                Inst::Star(one) => {
                    // As libregexp's split frame for the loop would be.
                    self.check_depth(self.frames.len() + 1, self.undo.len())?;
                    let first = pos;
                    let mut last = pos;
                    let mut polled = pos;
                    while let Some((c, next)) = text.next(pos) {
                        if !program.test(one, c) {
                            break;
                        }
                        last = pos;
                        pos = next;
                        if pos - polled >= SCAN_POLL_CHUNK {
                            polled = pos;
                            if self.budget.host.poll_interrupt() {
                                return Err(RegExpError::Interrupted);
                            }
                        }
                    }
                    if pos != first {
                        self.push(pc + 1, last, Kind::Run, first)?;
                    }
                    true
                }
                Inst::LazyStar(_) => {
                    self.push(pc, pos, Kind::Lazy, 0)?;
                    true
                }
                Inst::Match => return Ok(true),
            };
            if ok {
                pc += 1;
                continue;
            }
            match self.backtrack(text)? {
                Some((resume, at)) => {
                    pc = resume;
                    pos = at;
                }
                None => return Ok(false),
            }
        }
    }

    /// Matches the first set capture of `refs` at `pos`, and returns the position after it.
    fn backrefs<T: Text>(
        &mut self,
        text: T,
        refs: &[u16],
        mut pos: usize,
        backward: bool,
        ignore: bool,
    ) -> Result<Option<usize>> {
        let unicode = self.program.unicode;
        for (k, &capture) in refs.iter().enumerate() {
            if k != 0 && k.is_multiple_of(REFS_PER_POLL) {
                self.poll()?;
            }
            let i = usize::from(capture) * 2;
            let slots = self.slots.as_slice();
            let lo = slots[i];
            let hi = slots[i + 1];
            if lo == MISSING || hi == MISSING {
                continue;
            }
            let mut at = if backward { hi } else { lo };
            while if backward { at > lo } else { at < hi } {
                self.tick()?;
                let (left, right) = if backward {
                    (text.prev(at, lo), text.prev(pos, 0))
                } else {
                    (text.next_in(at, hi), text.next(pos))
                };
                let (Some((a, next_a)), Some((b, next_b))) = (left, right) else {
                    return Ok(None);
                };
                if a != b && (!ignore || canonicalize(a, unicode) != canonicalize(b, unicode)) {
                    return Ok(None);
                }
                at = next_a;
                pos = next_b;
            }
            break;
        }
        Ok(Some(pos))
    }

    /// The span of the whole match.
    fn span(&self) -> Option<(usize, usize)> {
        let slots = self.slots.as_slice();
        (slots[0] != MISSING && slots[1] != MISSING).then_some((slots[0], slots[1]))
    }

    fn result(&mut self) -> Result<MatchSpans> {
        let captures = self.program.captures;
        let slots = &self.slots.as_slice()[..captures * 2];
        if captures <= INLINE_CAPTURES {
            let mut spans = [None; INLINE_CAPTURES];
            for (dst, pair) in spans.iter_mut().zip(slots.chunks_exact(2)) {
                *dst = (pair[0] != MISSING && pair[1] != MISSING).then_some((pair[0], pair[1]));
            }
            return Ok(MatchSpans::Inline {
                len: captures as u8,
                captures: spans,
            });
        }
        let mut spans = Vec::new();
        self.budget.reserve(&mut spans, captures)?;
        for pair in slots.chunks_exact(2) {
            spans.push((pair[0] != MISSING && pair[1] != MISSING).then_some((pair[0], pair[1])));
        }
        Ok(MatchSpans::Heap(spans))
    }
}

impl RegExpInput<'_> {
    #[inline]
    fn unit(self, at: usize) -> Option<u32> {
        match self {
            Self::Latin1(bytes) => bytes.get(at).copied().map(u32::from),
            Self::Utf16(units) => units.get(at).copied().map(u32::from),
        }
    }
}

fn exec_literal_latin1_span(
    pat: &[u8],
    sticky: bool,
    input: RegExpInput<'_>,
    start: usize,
    last: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<(usize, usize)>> {
    let pat_len = pat.len();
    match input {
        RegExpInput::Latin1(hay) => {
            if sticky {
                return Ok(hay
                    .get(start..start.saturating_add(pat_len))
                    .is_some_and(|slice| slice == pat)
                    .then_some((start, start + pat_len)));
            }
            if start.saturating_add(pat_len) > hay.len() {
                return Ok(None);
            }
            let first = pat[0];
            let tail = &pat[1..];
            let limit = (hay.len() - pat_len).min(last);
            let mut pos = start;
            let mut polled_until = start.saturating_add(SCAN_POLL_CHUNK);
            while pos <= limit {
                if pos >= polled_until {
                    if host.poll_interrupt() {
                        return Err(RegExpError::Interrupted);
                    }
                    polled_until = pos.saturating_add(SCAN_POLL_CHUNK);
                }
                let scan_end = polled_until.min(limit + 1);
                if let Some(rel) = hay[pos..scan_end].iter().position(|&b| b == first) {
                    pos += rel;
                    if hay[pos + 1..pos + pat_len] == *tail {
                        return Ok(Some((pos, pos + pat_len)));
                    }
                    pos += 1;
                } else {
                    pos = scan_end;
                }
            }
            Ok(None)
        }
        RegExpInput::Utf16(hay) => {
            if sticky {
                let matched = hay
                    .get(start..start.saturating_add(pat_len))
                    .is_some_and(|slice| {
                        slice
                            .iter()
                            .zip(pat.iter())
                            .all(|(&u, &b)| u == u16::from(b))
                    });
                return Ok(matched.then_some((start, start + pat_len)));
            }
            if start.saturating_add(pat_len) > hay.len() {
                return Ok(None);
            }
            let first = u16::from(pat[0]);
            let tail = &pat[1..];
            let limit = (hay.len() - pat_len).min(last);
            let mut pos = start;
            let mut polled_until = start.saturating_add(SCAN_POLL_CHUNK);
            while pos <= limit {
                if pos >= polled_until {
                    if host.poll_interrupt() {
                        return Err(RegExpError::Interrupted);
                    }
                    polled_until = pos.saturating_add(SCAN_POLL_CHUNK);
                }
                let scan_end = polled_until.min(limit + 1);
                if let Some(rel) = hay[pos..scan_end].iter().position(|&u| u == first) {
                    pos += rel;
                    if hay[pos + 1..pos + pat_len]
                        .iter()
                        .zip(tail.iter())
                        .all(|(&u, &b)| u == u16::from(b))
                    {
                        return Ok(Some((pos, pos + pat_len)));
                    }
                    pos += 1;
                } else {
                    pos = scan_end;
                }
            }
            Ok(None)
        }
    }
}
fn exec_literal_utf16_span(
    pat: &[u16],
    sticky: bool,
    input: RegExpInput<'_>,
    start: usize,
    last: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<(usize, usize)>> {
    let RegExpInput::Utf16(hay) = input else {
        return Ok(None);
    };
    let pat_len = pat.len();
    if sticky {
        return Ok(hay
            .get(start..start.saturating_add(pat_len))
            .is_some_and(|slice| slice == pat)
            .then_some((start, start + pat_len)));
    }
    if start.saturating_add(pat_len) > hay.len() {
        return Ok(None);
    }
    let first = pat[0];
    let tail = &pat[1..];
    let limit = (hay.len() - pat_len).min(last);
    let mut pos = start;
    let mut polled_until = start.saturating_add(SCAN_POLL_CHUNK);
    while pos <= limit {
        if pos >= polled_until {
            if host.poll_interrupt() {
                return Err(RegExpError::Interrupted);
            }
            polled_until = pos.saturating_add(SCAN_POLL_CHUNK);
        }
        let scan_end = polled_until.min(limit + 1);
        if let Some(rel) = hay[pos..scan_end].iter().position(|&u| u == first) {
            pos += rel;
            if hay[pos + 1..pos + pat_len] == *tail {
                return Ok(Some((pos, pos + pat_len)));
            }
            pos += 1;
        } else {
            pos = scan_end;
        }
    }
    Ok(None)
}
