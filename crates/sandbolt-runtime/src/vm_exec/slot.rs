//! A tier for numeric loops, with three-operand instructions over the
//! frame's slots and one dispatch per JavaScript operation.
//!
//! A loop that calls nothing and whose every instruction the lowerer knows
//! becomes a region of a [`SlotProgram`]. The fast program's op at the loop
//! head turns into [`FastOp::EnterSlot`], and the original op is kept to undo
//! the patch. A region is entered only at its head, with an empty operand
//! stack and no surplus arguments, so the fixed slot offsets hold.
//!
//! Inside a region, arguments and locals are read where they live. The
//! operand stack is a list of sources known at translation time, and results
//! go to temporaries in the frame's operand area. A local is written at the
//! operation that writes it, after any copy of its old value still on the
//! virtual stack has been saved to a temporary. A join takes the canonical
//! stack (the value at depth `k` in operand slot `k`), moved there in
//! parallel on the edge.
//!
//! A guard that fails rebuilds the operand stack its raw instruction expects
//! from the recipe kept for that slot instruction, and the raw machine runs
//! the instruction once before the fast tier carries on. An edge out of the
//! region rebuilds the stack at its target and the fast tier carries on there.

use std::cell::Cell;

use sandbolt_bytecode::{BuiltinAtom, FunctionKind, Instruction, Opcode, Operands, UnitAtom};

use super::fast::{FastOp, FastProgram};
use super::numeric;
use crate::ledger::{AllocResult, HeapLedger, TrackedVec};
use crate::object::{ObjectData, ObjectFlags};
use crate::root::ExecCtx;
use crate::value::*;
use crate::vm::{CompiledFunc, VarRefState};

/// The deepest operand stack an exit rebuilds.
const MAX_EXIT_DEPTH: usize = 32;
/// The most closure variables a region reads.
const MAX_REFS: usize = 16;
/// The most raw instructions a function may have for regions to be built.
const MAX_CODE: usize = 4096;
/// The most regions in one function.
const MAX_REGIONS: usize = 64;
const NO_EXIT: u16 = u16::MAX;
/// Runs in a row that miss before going round the loop, after which an
/// entry is given back.
const SHORT_STREAK: u32 = 16;
/// Runs in each window in which at most half may end before going round the
/// loop, which costs more to enter and leave than it saves.
const WINDOW: u32 = 256;
/// Refusals after which an entry is given back.
const MAX_REFUSALS: u32 = 16;

/// A source of a value on the virtual operand stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Src {
    /// A slot of the frame, counted from its callee slot.
    Slot(u8),
    /// An entry of the literal table, a number, boolean, `undefined` or `null`.
    Lit(u16),
}

/// One slot instruction. `d` is the destination slot, `a`, `b`, `o`
/// (object), `k` (key) and `v` (value) are source slots, `k` in the `K`
/// forms is a literal, and `t` is the target slot instruction.
#[derive(Clone, Copy, Debug)]
#[rustfmt::skip]
pub(crate) enum SlotOp {
    Mov { d: u8, s: u8 },
    Lit { d: u8, k: u16 },
    /// Moves `len` sources in parallel from the move table.
    Par { start: u16, len: u16 },
    Jmp { t: u16 },
    /// A backward jump, which ticks toward an interrupt poll.
    Loop { t: u16 },
    Exit { e: u16 },
    JTrue { a: u8, t: u16 },
    JFalse { a: u8, t: u16 },
    Add { d: u8, a: u8, b: u8 },
    Sub { d: u8, a: u8, b: u8 },
    Mul { d: u8, a: u8, b: u8 },
    Div { d: u8, a: u8, b: u8 },
    Mod { d: u8, a: u8, b: u8 },
    And { d: u8, a: u8, b: u8 },
    Or { d: u8, a: u8, b: u8 },
    Xor { d: u8, a: u8, b: u8 },
    Shl { d: u8, a: u8, b: u8 },
    Sar { d: u8, a: u8, b: u8 },
    Shr { d: u8, a: u8, b: u8 },
    AddK { d: u8, a: u8, k: u16 },
    SubK { d: u8, a: u8, k: u16 },
    MulK { d: u8, a: u8, k: u16 },
    DivK { d: u8, a: u8, k: u16 },
    ModK { d: u8, a: u8, k: u16 },
    AndK { d: u8, a: u8, k: u16 },
    OrK { d: u8, a: u8, k: u16 },
    XorK { d: u8, a: u8, k: u16 },
    ShlK { d: u8, a: u8, k: u16 },
    SarK { d: u8, a: u8, k: u16 },
    ShrK { d: u8, a: u8, k: u16 },
    /// `k - a`.
    KSub { d: u8, a: u8, k: u16 },
    /// `k / a`.
    KDiv { d: u8, a: u8, k: u16 },
    // Jumps on a comparison, `N` when it's false.
    JLt { a: u8, b: u8, t: u16 },
    JNlt { a: u8, b: u8, t: u16 },
    JLe { a: u8, b: u8, t: u16 },
    JNle { a: u8, b: u8, t: u16 },
    JGt { a: u8, b: u8, t: u16 },
    JNgt { a: u8, b: u8, t: u16 },
    JGe { a: u8, b: u8, t: u16 },
    JNge { a: u8, b: u8, t: u16 },
    JEq { a: u8, b: u8, t: u16 },
    JNeq { a: u8, b: u8, t: u16 },
    JLtK { a: u8, k: u16, t: u16 },
    JNltK { a: u8, k: u16, t: u16 },
    JLeK { a: u8, k: u16, t: u16 },
    JNleK { a: u8, k: u16, t: u16 },
    JGtK { a: u8, k: u16, t: u16 },
    JNgtK { a: u8, k: u16, t: u16 },
    JGeK { a: u8, k: u16, t: u16 },
    JNgeK { a: u8, k: u16, t: u16 },
    JEqK { a: u8, k: u16, t: u16 },
    JNeqK { a: u8, k: u16, t: u16 },
    Lt { d: u8, a: u8, b: u8 },
    Le { d: u8, a: u8, b: u8 },
    Gt { d: u8, a: u8, b: u8 },
    Ge { d: u8, a: u8, b: u8 },
    Eq { d: u8, a: u8, b: u8 },
    Ne { d: u8, a: u8, b: u8 },
    Neg { d: u8, a: u8 },
    Plus { d: u8, a: u8 },
    Not { d: u8, a: u8 },
    Inc { d: u8, a: u8 },
    Dec { d: u8, a: u8 },
    LNot { d: u8, a: u8 },
    /// Copies number `x` to `d`, then adds one to `x`.
    PostInc { d: u8, x: u8 },
    PostDec { d: u8, x: u8 },
    GetEl { d: u8, o: u8, k: u8 },
    /// An element at index `i`.
    GetElI { d: u8, o: u8, i: u16 },
    PutEl { o: u8, k: u8, v: u8 },
    PutElK { o: u8, k: u8, lit: u16 },
    PutElI { o: u8, i: u16, v: u8 },
    /// `to_propkey2`'s checks for an index key on a value with properties.
    KeyGuard { o: u8, k: u8 },
    /// The `length` of an array or a string.
    Len { d: u8, o: u8 },
    /// A property read through the fast program's read cache `ic`.
    GetField { d: u8, o: u8, ic: u16 },
    /// A global variable read through the fast program's cache `ic`.
    GetVar { d: u8, ic: u16 },
    /// `this` in a sloppy function, an object or the global object.
    This { d: u8 },
    /// Reads closure variable `n`, which must be closed.
    GetRef { d: u8, n: u8 },
    GetRefCheck { d: u8, n: u8 },
}

const _: () = assert!(size_of::<SlotOp>() <= 8);

#[derive(Clone, Copy, Debug)]
pub(crate) struct ExitRec {
    /// The raw instruction to run (a miss) or to continue at (an edge).
    pc: u32,
    /// The fast instruction at `pc` for an edge, or `u32::MAX`.
    fast_ip: u32,
    start: u32,
    depth: u8,
    /// Whether the exit is an edge, rather than a miss.
    edge: bool,
    /// Whether the edge is a backward jump, which ticks.
    tick: bool,
}

#[derive(Debug)]
pub(crate) struct Region {
    /// The slot instruction this entry starts at, a loop head or the
    /// instruction after a call.
    entry: u16,
    /// The entry's raw and fast instruction.
    head_pc: u32,
    fast_ip: u32,
    /// The fast op the patch replaced.
    original: FastOp,
    /// The operand depth the entry expects.
    depth: u8,
    /// Closure variables read, `0..refs`.
    refs: u8,
    runs: Cell<u32>,
    short_runs: Cell<u32>,
    streak: Cell<u32>,
    refusals: Cell<u32>,
}

#[derive(Debug)]
pub(crate) struct SlotProgram {
    ops: TrackedVec<SlotOp>,
    lits: TrackedVec<Value>,
    moves: TrackedVec<(u8, Src)>,
    exits: TrackedVec<ExitRec>,
    srcs: TrackedVec<Src>,
    /// The miss exit of each slot instruction, or `NO_EXIT`.
    exit_of: TrackedVec<u16>,
    /// The exit for an interrupt at each backward jump, by slot instruction.
    ticks: TrackedVec<(u16, u16)>,
    regions: TrackedVec<Region>,
    /// Arguments the frame layout expects.
    args: u32,
    /// The first operand slot and the frame's slots, from the callee slot.
    floor: u8,
    slots: u8,
}

// --- Values -----------------------------------------------------------------

const TAG_BASE: u64 = 0xfff8_0000_0000_0000;
const INT_HIGH: u64 = 0xfff8_0000;

#[inline(always)]
fn int(v: Value) -> Option<i32> {
    let bits = v.bits();
    (bits >> 32 == INT_HIGH).then_some(bits as u32 as i32)
}

#[inline(always)]
fn num(v: Value) -> Option<f64> {
    let bits = v.bits();
    if bits < TAG_BASE {
        Some(f64::from_bits(bits))
    } else if bits >> 32 == INT_HIGH {
        Some(f64::from(bits as u32 as i32))
    } else {
        None
    }
}

/// An array index held in a number, integral and in range.
#[inline(always)]
fn key(v: Value) -> Option<usize> {
    let bits = v.bits();
    if bits >> 32 == INT_HIGH {
        return usize::try_from(bits as u32 as i32).ok();
    }
    if bits < TAG_BASE {
        let n = f64::from_bits(bits);
        let i = n as u32;
        if n == f64::from(i) && i != u32::MAX {
            return Some(i as usize);
        }
    }
    None
}

// Each operation gives the fast loop's result (`fast_binary`), or `None`
// where the fast loop would leave the operation to the raw machine.

#[inline(always)]
fn add(x: Value, y: Value) -> Option<Value> {
    if let (Some(a), Some(b)) = (int(x), int(y)) {
        return Some(
            a.checked_add(b)
                .map_or_else(|| Value::number(f64::from(a) + f64::from(b)), Value::int32),
        );
    }
    Some(Value::number(num(x)? + num(y)?))
}

#[inline(always)]
fn sub(x: Value, y: Value) -> Option<Value> {
    if let (Some(a), Some(b)) = (int(x), int(y)) {
        return Some(
            a.checked_sub(b)
                .map_or_else(|| Value::number(f64::from(a) - f64::from(b)), Value::int32),
        );
    }
    Some(Value::number(num(x)? - num(y)?))
}

#[inline(always)]
fn mul(x: Value, y: Value) -> Option<Value> {
    if let (Some(a), Some(b)) = (int(x), int(y)) {
        if (a != 0 || b >= 0)
            && (b != 0 || a >= 0)
            && let Some(c) = a.checked_mul(b)
        {
            return Some(Value::int32(c));
        }
        return Some(Value::number(f64::from(a) * f64::from(b)));
    }
    Some(Value::number(num(x)? * num(y)?))
}

#[inline(always)]
fn div(x: Value, y: Value) -> Option<Value> {
    Some(Value::number(num(x)? / num(y)?))
}

#[inline(always)]
fn rem(x: Value, y: Value) -> Option<Value> {
    if let (Some(a), Some(b)) = (int(x), int(y))
        && b > 0
    {
        let r = a % b;
        if r != 0 || a >= 0 {
            return Some(Value::int32(r));
        }
    }
    Some(Value::number(num(x)? % num(y)?))
}

macro_rules! int_op {
    ($name:ident, $op:expr, |$a:ident, $b:ident| $int:expr) => {
        #[inline(always)]
        fn $name(x: Value, y: Value) -> Option<Value> {
            if let (Some($a), Some($b)) = (int(x), int(y)) {
                return Some($int);
            }
            Some(numeric::number_binary($op, num(x)?, num(y)?))
        }
    };
}

int_op!(and, Opcode::And, |a, b| Value::int32(a & b));
int_op!(or, Opcode::Or, |a, b| Value::int32(a | b));
int_op!(xor, Opcode::Xor, |a, b| Value::int32(a ^ b));
int_op!(shl, Opcode::Shl, |a, b| Value::int32(
    a.wrapping_shl(b as u32)
));
int_op!(sar, Opcode::Sar, |a, b| Value::int32(
    a.wrapping_shr(b as u32)
));
int_op!(shr, Opcode::Shr, |a, b| Value::number(f64::from(
    (a as u32) >> (b as u32 & 31)
)));

macro_rules! compare {
    ($name:ident, $op:tt) => {
        #[inline(always)]
        fn $name(x: Value, y: Value) -> Option<bool> {
            if let (Some(a), Some(b)) = (int(x), int(y)) {
                return Some(a $op b);
            }
            Some(num(x)? $op num(y)?)
        }
    };
}

compare!(lt, <);
compare!(le, <=);
compare!(gt, >);
compare!(ge, >=);
compare!(eq, ==);

#[inline(always)]
fn inc(x: Value) -> Option<Value> {
    if let Some(a) = int(x) {
        return Some(
            a.checked_add(1)
                .map_or_else(|| Value::number(f64::from(a) + 1.0), Value::int32),
        );
    }
    Some(Value::number(num(x)? + 1.0))
}

#[inline(always)]
fn dec(x: Value) -> Option<Value> {
    if let Some(a) = int(x) {
        return Some(
            a.checked_sub(1)
                .map_or_else(|| Value::number(f64::from(a) - 1.0), Value::int32),
        );
    }
    Some(Value::number(num(x)? - 1.0))
}

#[inline(always)]
fn neg(x: Value) -> Option<Value> {
    Some(Value::number(-num(x)?))
}

#[inline(always)]
fn plus(x: Value) -> Option<Value> {
    num(x).map(|_| x)
}

#[inline(always)]
fn not(x: Value) -> Option<Value> {
    if let Some(a) = int(x) {
        return Some(Value::int32(!a));
    }
    Some(numeric::number_unary(Opcode::Not, num(x)?).1)
}

#[inline]
fn truthy(x: Value) -> Option<bool> {
    if x.bits() < TAG_BASE {
        let n = f64::from_bits(x.bits());
        return Some(n != 0.0 && !n.is_nan());
    }
    match x.decode() {
        ValueKind::Int32(n) => Some(n != 0),
        ValueKind::Bool(b) => Some(b),
        ValueKind::Undefined | ValueKind::Null => Some(false),
        _ => None,
    }
}

#[inline(always)]
fn lnot(x: Value) -> Option<Value> {
    truthy(x).map(|b| Value::bool(!b))
}

// --- Running ----------------------------------------------------------------

/// What the frame driver does after a region ran.
pub(super) enum Outcome {
    /// Carry on in the fast tier at `pc` (at fast instruction `ip` if known),
    /// after running the raw instruction there once if `raw`.
    Resume {
        pc: u32,
        ip: Option<usize>,
        raw: bool,
    },
}

enum Stop {
    Exit(u16),
    Miss(usize),
    Tick(usize),
}

#[cold]
#[inline(never)]
fn par(r: &mut [Value], lits: &[Value], moves: &[(u8, Src)]) {
    let mut buf = [Value::UNDEFINED; MAX_EXIT_DEPTH];
    for (slot, &(_, src)) in buf.iter_mut().zip(moves) {
        *slot = match src {
            Src::Slot(s) => r[usize::from(s)],
            Src::Lit(k) => lits[usize::from(k)],
        };
    }
    for (&value, &(d, _)) in buf.iter().zip(moves) {
        r[usize::from(d)] = value;
    }
}

/// Runs region `region` of the frame at `index`, which the fast loop left at
/// the region's head with operand top `sp`.
pub(super) fn run(
    ctx: &mut ExecCtx<'_, '_>,
    index: usize,
    code: BcId,
    region: u16,
    sp: &mut usize,
) -> JsResult<Outcome> {
    let frame = ctx.runtime.vm.frames[index];
    let heap = &mut ctx.runtime.heap;
    let vm = &mut ctx.runtime.vm;
    let modules = &ctx.runtime.modules;
    let function = heap.bytecode.get(code).unwrap().compiled.as_ref().unwrap();
    let fast = function.fast.as_deref().unwrap();
    let prog = fast.slot.as_deref().unwrap();
    let reg = &prog.regions[usize::from(region)];
    let base = frame.base as usize;
    let floor = usize::from(prog.floor);
    let end = base + usize::from(prog.slots);

    // The layout the slot offsets were fixed for, entered at an empty stack.
    let mut refs = [VarRefId::from_parts(0, 0); MAX_REFS];
    let mut admitted = frame.arg_slots == prog.args
        && frame.floor as usize == base + floor
        && *sp == base + floor + usize::from(reg.depth)
        && vm.stack.len() >= end;
    if admitted && reg.refs > 0 {
        let callee = heap.objects.get(frame.callee).map(|o| &o.data);
        if let Some(ObjectData::BytecodeFunction(data)) = callee {
            for (n, slot) in refs.iter_mut().enumerate().take(usize::from(reg.refs)) {
                match data.closure.get(n).map(|v| v.decode()) {
                    Some(ValueKind::VarRef(id)) => *slot = id,
                    _ => admitted = false,
                }
            }
        } else {
            admitted = false;
        }
    }
    if !admitted {
        let refusals = reg.refusals.get() + 1;
        reg.refusals.set(refusals);
        let pc = reg.head_pc;
        if refusals >= MAX_REFUSALS {
            unpatch(ctx, code, region);
        }
        return Ok(Outcome::Resume {
            pc,
            ip: None,
            raw: true,
        });
    }

    #[cfg(test)]
    tests::RUNS.set(tests::RUNS.get() + 1);
    let global = heap.realm(frame.realm).global_object;
    let epoch = vm.global_lexical_epoch;
    let caches = &fast.caches[..];
    let atoms = &fast.ic_atoms[..];
    let r = &mut vm.stack[base..end];
    let ops = &prog.ops[..];
    let lits = &prog.lits[..];
    let interrupts = &mut vm.interrupts;
    let mut ip = usize::from(reg.entry);
    let mut loops = 0u32;

    macro_rules! miss {
        ($cur:expr) => {
            break Stop::Miss($cur)
        };
    }
    macro_rules! set {
        ($d:expr, $value:expr, $cur:expr) => {
            match $value {
                Some(v) => r[usize::from($d)] = v,
                None => miss!($cur),
            }
        };
    }
    macro_rules! jump {
        ($t:expr, $cur:expr) => {{
            let t = usize::from($t);
            if t <= $cur {
                if interrupts.tick(1) {
                    break Stop::Tick($cur);
                }
                loops += 1;
            }
            ip = t;
        }};
    }
    macro_rules! branch {
        ($test:expr, $want:expr, $t:expr, $cur:expr) => {
            match $test {
                Some(c) => {
                    if c == $want {
                        jump!($t, $cur);
                    }
                }
                None => miss!($cur),
            }
        };
    }

    let stop = loop {
        let cur = ip;
        let op = ops[cur];
        ip = cur + 1;
        #[cfg(feature = "dispatch-count")]
        super::dispatch_count::slot();
        match op {
            SlotOp::Mov { d, s } => r[usize::from(d)] = r[usize::from(s)],
            SlotOp::Lit { d, k } => r[usize::from(d)] = lits[usize::from(k)],
            SlotOp::Par { start, len } => {
                let start = usize::from(start);
                par(r, lits, &prog.moves[start..start + usize::from(len)]);
            }
            SlotOp::Jmp { t } => ip = usize::from(t),
            SlotOp::Loop { t } => {
                if interrupts.tick(1) {
                    break Stop::Tick(cur);
                }
                loops += 1;
                ip = usize::from(t);
            }
            SlotOp::Exit { e } => break Stop::Exit(e),
            SlotOp::JTrue { a, t } => branch!(truthy(r[usize::from(a)]), true, t, cur),
            SlotOp::JFalse { a, t } => branch!(truthy(r[usize::from(a)]), false, t, cur),
            SlotOp::Add { d, a, b } => set!(d, add(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Sub { d, a, b } => set!(d, sub(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Mul { d, a, b } => set!(d, mul(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Div { d, a, b } => set!(d, div(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Mod { d, a, b } => set!(d, rem(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::And { d, a, b } => set!(d, and(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Or { d, a, b } => set!(d, or(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Xor { d, a, b } => set!(d, xor(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Shl { d, a, b } => set!(d, shl(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Sar { d, a, b } => set!(d, sar(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::Shr { d, a, b } => set!(d, shr(r[usize::from(a)], r[usize::from(b)]), cur),
            SlotOp::AddK { d, a, k } => {
                set!(d, add(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::SubK { d, a, k } => {
                set!(d, sub(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::MulK { d, a, k } => {
                set!(d, mul(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::DivK { d, a, k } => {
                set!(d, div(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::ModK { d, a, k } => {
                set!(d, rem(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::AndK { d, a, k } => {
                set!(d, and(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::OrK { d, a, k } => set!(d, or(r[usize::from(a)], lits[usize::from(k)]), cur),
            SlotOp::XorK { d, a, k } => {
                set!(d, xor(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::ShlK { d, a, k } => {
                set!(d, shl(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::SarK { d, a, k } => {
                set!(d, sar(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::ShrK { d, a, k } => {
                set!(d, shr(r[usize::from(a)], lits[usize::from(k)]), cur)
            }
            SlotOp::KSub { d, a, k } => {
                set!(d, sub(lits[usize::from(k)], r[usize::from(a)]), cur)
            }
            SlotOp::KDiv { d, a, k } => {
                set!(d, div(lits[usize::from(k)], r[usize::from(a)]), cur)
            }
            SlotOp::JLt { a, b, t } => {
                branch!(lt(r[usize::from(a)], r[usize::from(b)]), true, t, cur)
            }
            SlotOp::JNlt { a, b, t } => {
                branch!(lt(r[usize::from(a)], r[usize::from(b)]), false, t, cur)
            }
            SlotOp::JLe { a, b, t } => {
                branch!(le(r[usize::from(a)], r[usize::from(b)]), true, t, cur)
            }
            SlotOp::JNle { a, b, t } => {
                branch!(le(r[usize::from(a)], r[usize::from(b)]), false, t, cur)
            }
            SlotOp::JGt { a, b, t } => {
                branch!(gt(r[usize::from(a)], r[usize::from(b)]), true, t, cur)
            }
            SlotOp::JNgt { a, b, t } => {
                branch!(gt(r[usize::from(a)], r[usize::from(b)]), false, t, cur)
            }
            SlotOp::JGe { a, b, t } => {
                branch!(ge(r[usize::from(a)], r[usize::from(b)]), true, t, cur)
            }
            SlotOp::JNge { a, b, t } => {
                branch!(ge(r[usize::from(a)], r[usize::from(b)]), false, t, cur)
            }
            SlotOp::JEq { a, b, t } => {
                branch!(eq(r[usize::from(a)], r[usize::from(b)]), true, t, cur)
            }
            SlotOp::JNeq { a, b, t } => {
                branch!(eq(r[usize::from(a)], r[usize::from(b)]), false, t, cur)
            }
            SlotOp::JLtK { a, k, t } => {
                branch!(lt(r[usize::from(a)], lits[usize::from(k)]), true, t, cur)
            }
            SlotOp::JNltK { a, k, t } => {
                branch!(lt(r[usize::from(a)], lits[usize::from(k)]), false, t, cur)
            }
            SlotOp::JLeK { a, k, t } => {
                branch!(le(r[usize::from(a)], lits[usize::from(k)]), true, t, cur)
            }
            SlotOp::JNleK { a, k, t } => {
                branch!(le(r[usize::from(a)], lits[usize::from(k)]), false, t, cur)
            }
            SlotOp::JGtK { a, k, t } => {
                branch!(gt(r[usize::from(a)], lits[usize::from(k)]), true, t, cur)
            }
            SlotOp::JNgtK { a, k, t } => {
                branch!(gt(r[usize::from(a)], lits[usize::from(k)]), false, t, cur)
            }
            SlotOp::JGeK { a, k, t } => {
                branch!(ge(r[usize::from(a)], lits[usize::from(k)]), true, t, cur)
            }
            SlotOp::JNgeK { a, k, t } => {
                branch!(ge(r[usize::from(a)], lits[usize::from(k)]), false, t, cur)
            }
            SlotOp::JEqK { a, k, t } => {
                branch!(eq(r[usize::from(a)], lits[usize::from(k)]), true, t, cur)
            }
            SlotOp::JNeqK { a, k, t } => {
                branch!(eq(r[usize::from(a)], lits[usize::from(k)]), false, t, cur)
            }
            SlotOp::Lt { d, a, b } => set!(
                d,
                lt(r[usize::from(a)], r[usize::from(b)]).map(Value::bool),
                cur
            ),
            SlotOp::Le { d, a, b } => set!(
                d,
                le(r[usize::from(a)], r[usize::from(b)]).map(Value::bool),
                cur
            ),
            SlotOp::Gt { d, a, b } => set!(
                d,
                gt(r[usize::from(a)], r[usize::from(b)]).map(Value::bool),
                cur
            ),
            SlotOp::Ge { d, a, b } => set!(
                d,
                ge(r[usize::from(a)], r[usize::from(b)]).map(Value::bool),
                cur
            ),
            SlotOp::Eq { d, a, b } => set!(
                d,
                eq(r[usize::from(a)], r[usize::from(b)]).map(Value::bool),
                cur
            ),
            SlotOp::Ne { d, a, b } => set!(
                d,
                eq(r[usize::from(a)], r[usize::from(b)]).map(|e| Value::bool(!e)),
                cur
            ),
            SlotOp::Neg { d, a } => set!(d, neg(r[usize::from(a)]), cur),
            SlotOp::Plus { d, a } => set!(d, plus(r[usize::from(a)]), cur),
            SlotOp::Not { d, a } => set!(d, not(r[usize::from(a)]), cur),
            SlotOp::Inc { d, a } => set!(d, inc(r[usize::from(a)]), cur),
            SlotOp::Dec { d, a } => set!(d, dec(r[usize::from(a)]), cur),
            SlotOp::LNot { d, a } => set!(d, lnot(r[usize::from(a)]), cur),
            SlotOp::PostInc { d, x } => {
                let old = r[usize::from(x)];
                let Some(new) = inc(old) else { miss!(cur) };
                r[usize::from(d)] = old;
                r[usize::from(x)] = new;
            }
            SlotOp::PostDec { d, x } => {
                let old = r[usize::from(x)];
                let Some(new) = dec(old) else { miss!(cur) };
                r[usize::from(d)] = old;
                r[usize::from(x)] = new;
            }
            SlotOp::GetEl { d, o, k } => set!(
                d,
                get_element(heap, r[usize::from(o)], r[usize::from(k)]),
                cur
            ),
            SlotOp::GetElI { d, o, i } => set!(
                d,
                get_element(heap, r[usize::from(o)], Value::int32(i32::from(i))),
                cur
            ),
            SlotOp::PutEl { o, k, v } => {
                let value = r[usize::from(v)];
                if !put_element(
                    &mut heap.objects,
                    r[usize::from(o)],
                    r[usize::from(k)],
                    value,
                ) {
                    miss!(cur);
                }
            }
            SlotOp::PutElK { o, k, lit } => {
                let value = lits[usize::from(lit)];
                if !put_element(
                    &mut heap.objects,
                    r[usize::from(o)],
                    r[usize::from(k)],
                    value,
                ) {
                    miss!(cur);
                }
            }
            SlotOp::PutElI { o, i, v } => {
                let (index, value) = (Value::int32(i32::from(i)), r[usize::from(v)]);
                if !put_element(&mut heap.objects, r[usize::from(o)], index, value) {
                    miss!(cur);
                }
            }
            SlotOp::Len { d, o } => {
                let value = r[usize::from(o)];
                let length = match value.decode() {
                    ValueKind::Object(id) => match heap.objects.get(id).map(|o| &o.data) {
                        Some(ObjectData::Array(array)) => {
                            Some(super::cache::length_value(array.length))
                        }
                        _ => None,
                    },
                    ValueKind::String(id) => {
                        heap.strings.get(id).map(|s| Value::int32(s.len() as i32))
                    }
                    _ => None,
                };
                set!(d, length, cur);
            }
            SlotOp::GetField { d, o, ic } => {
                let ic = usize::from(ic);
                let value = read_field(
                    heap,
                    function,
                    &caches[ic],
                    atoms[ic],
                    r[usize::from(o)],
                    frame.realm,
                );
                set!(d, value, cur);
            }
            SlotOp::GetVar { d, ic } => {
                let ic = usize::from(ic);
                let value = read_global(
                    heap,
                    function,
                    &caches[ic],
                    atoms[ic],
                    global,
                    epoch,
                    modules,
                    frame.realm,
                );
                set!(d, value, cur);
            }
            SlotOp::This { d } => {
                let this = r[1];
                let value = if this.as_object().is_some() {
                    Some(this)
                } else if this == Value::NULL || this == Value::UNDEFINED {
                    Some(Value::object(global))
                } else {
                    None
                };
                set!(d, value, cur);
            }
            SlotOp::KeyGuard { o, k } => {
                let object = r[usize::from(o)];
                if object == Value::NULL
                    || object == Value::UNDEFINED
                    || key(r[usize::from(k)]).is_none()
                {
                    miss!(cur);
                }
            }
            SlotOp::GetRef { d, n } => match heap.var_refs.get(refs[usize::from(n)]) {
                Some(var_ref) => match var_ref.state {
                    VarRefState::Closed(value) => r[usize::from(d)] = value,
                    _ => miss!(cur),
                },
                None => miss!(cur),
            },
            SlotOp::GetRefCheck { d, n } => match heap.var_refs.get(refs[usize::from(n)]) {
                Some(var_ref) => match var_ref.state {
                    VarRefState::Closed(value) if value != Value::UNINITIALIZED => {
                        r[usize::from(d)] = value;
                    }
                    _ => miss!(cur),
                },
                None => miss!(cur),
            },
        }
    };

    // Rebuild the operand stack the raw machine expects.
    let (exit, missed) = match stop {
        Stop::Exit(e) => (e, false),
        Stop::Miss(at) => (prog.exit_of[at], true),
        Stop::Tick(at) => {
            let i = prog
                .ticks
                .binary_search_by_key(&(at as u16), |&(ip, _)| ip)
                .expect("backward jump with an exit");
            (prog.ticks[i].1, false)
        }
    };
    let rec = prog.exits[usize::from(exit)];
    let depth = usize::from(rec.depth);
    let start = rec.start as usize;
    let mut buf = [Value::UNDEFINED; MAX_EXIT_DEPTH];
    for (slot, &src) in buf.iter_mut().zip(&prog.srcs[start..start + depth]) {
        *slot = match src {
            Src::Slot(s) => r[usize::from(s)],
            Src::Lit(k) => lits[usize::from(k)],
        };
    }
    r[floor..floor + depth].copy_from_slice(&buf[..depth]);

    // A region that rarely goes round its loop, as when it misses early,
    // costs more to enter than it saves.
    // A run that ends before going round the loop costs more to enter and
    // leave than it saves. A streak of them that miss, as on a type the
    // loop never handles, or half of a window, gives the entry back. Runs
    // that leave by an edge, as at a call or a short loop's end, count only
    // in the window.
    let short = loops == 0;
    let streak = if short && missed {
        reg.streak.get() + 1
    } else {
        0
    };
    reg.streak.set(streak);
    let runs = reg.runs.get() + 1;
    let short_runs = reg.short_runs.get() + u32::from(short);
    let undo = streak >= SHORT_STREAK || (runs == WINDOW && short_runs * 2 > WINDOW);
    if runs == WINDOW {
        reg.runs.set(0);
        reg.short_runs.set(0);
    } else {
        reg.runs.set(runs);
        reg.short_runs.set(short_runs);
    }
    #[cfg(feature = "dispatch-count")]
    super::dispatch_count::slot_exit(missed);

    let top = base + floor + depth;
    ctx.runtime.vm.stack.truncate(top);
    *sp = top;
    if undo {
        unpatch(ctx, code, region);
    }
    if let Stop::Tick(_) = stop {
        ctx.runtime.vm.frames[index].last_pc = rec.pc;
        ctx.take_exception();
        return Err(Abrupt::Interrupted);
    }
    if rec.tick {
        ctx.runtime.vm.frames[index].last_pc = rec.pc;
        ctx.tick_interrupt(1)?;
    }
    Ok(Outcome::Resume {
        pc: rec.pc,
        ip: (rec.fast_ip != u32::MAX).then_some(rec.fast_ip as usize),
        raw: missed && rec.fast_ip == u32::MAX,
    })
}

/// A property read through a fast program's read cache, kept out of the
/// dispatch loop.
#[inline(never)]
fn read_field(
    heap: &crate::heap::Heap,
    function: &CompiledFunc,
    cell: &Cell<crate::vm::InlineCache>,
    atom: UnitAtom,
    object: Value,
    realm: RealmId,
) -> Option<Value> {
    super::cache::get_field(heap, function, cell, atom, object, realm)
}

/// A global variable read through a fast program's global cache, kept out
/// of the dispatch loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn read_global(
    heap: &crate::heap::Heap,
    function: &CompiledFunc,
    cell: &Cell<crate::vm::InlineCache>,
    atom: UnitAtom,
    global: ObjId,
    epoch: usize,
    modules: &[ModId],
    realm: RealmId,
) -> Option<Value> {
    let object = heap.object(global);
    match super::cache::global_slot(
        heap, function, cell, atom, object, false, false, epoch, modules, realm,
    )? {
        super::cache::GlobalBinding::Property { slot, .. } => Some(object.props[slot]),
        super::cache::GlobalBinding::Lexical { binding, .. } => {
            match heap.var_refs.get(binding)?.state {
                VarRefState::Closed(v) if v != Value::UNINITIALIZED => Some(v),
                _ => None,
            }
        }
    }
}

/// An element of a dense array or a typed array, as the fast loop's
/// `get_array_el` reads it, or `None`.
#[inline(always)]
fn get_element(heap: &crate::heap::Heap, object: Value, index: Value) -> Option<Value> {
    let object = heap.objects.get(object.as_object()?)?;
    match &object.data {
        ObjectData::Array(array) if object.flags.contains(ObjectFlags::FAST_ARRAY) => array
            .elements
            .get(key(index)?)
            .copied()
            .filter(|&v| v != Value::EMPTY),
        ObjectData::TypedArray(view) => {
            let i = usize::try_from(int(index)?).ok()?;
            crate::builtins::typed_atomics::fast_typed_array_get(heap, **view, i)
        }
        _ => None,
    }
}

/// Stores `value` at an existing element of a dense array or a typed array,
/// as the fast loop's `put_array_el` does, or returns false.
#[inline(always)]
fn put_element(
    objects: &mut crate::arena::Arena<crate::object::JsObject>,
    object: Value,
    index: Value,
    value: Value,
) -> bool {
    let Some(id) = object.as_object() else {
        return false;
    };
    let Some(target) = objects.get(id) else {
        return false;
    };
    match &target.data {
        ObjectData::Array(array) => {
            let Some(i) = key(index) else {
                return false;
            };
            let fits = target
                .flags
                .contains(ObjectFlags::FAST_ARRAY | ObjectFlags::EXTENSIBLE)
                && !target.flags.contains(ObjectFlags::IS_PROTOTYPE)
                && array.elements.get(i).is_some_and(|&v| v != Value::EMPTY);
            if !fits {
                return false;
            }
            let ObjectData::Array(array) = &mut objects.write(id).unwrap().data else {
                unreachable!()
            };
            array.elements[i] = value;
            true
        }
        ObjectData::TypedArray(view) => {
            let view = **view;
            let Some(i) = int(index).and_then(|i| usize::try_from(i).ok()) else {
                return false;
            };
            crate::builtins::typed_atomics::fast_typed_array_set(objects, view, i, value).is_some()
        }
        _ => false,
    }
}

/// Puts the original fast op back at a region's head.
#[cold]
fn unpatch(ctx: &mut ExecCtx<'_, '_>, code: BcId, region: u16) {
    let record = ctx.runtime.heap.bytecode.write(code).unwrap();
    let fast = record.compiled.as_mut().unwrap().fast.as_mut().unwrap();
    let Some(prog) = fast.slot.as_deref() else {
        return;
    };
    let reg = &prog.regions[usize::from(region)];
    let (ip, original) = (reg.fast_ip as usize, reg.original);
    fast.ops[ip] = original;
}

// --- Lowering ---------------------------------------------------------------

/// Builds the slot program for `function`'s eligible loops and patches their
/// heads in `fast`. A function with none, or a failed allocation, leaves
/// `fast` as it was.
pub(super) fn attach(
    ledger: &HeapLedger,
    function: &CompiledFunc,
    constants: &[Value],
    fast: &mut FastProgram,
) {
    #[cfg(test)]
    if tests::OFF.get() {
        return;
    }
    if let Ok(Some(prog)) = build(ledger, function, constants, fast)
        && let Ok(prog) = crate::ledger::TrackedBox::new(ledger, prog)
    {
        for (i, region) in prog.regions.iter().enumerate() {
            fast.ops[region.fast_ip as usize] = FastOp::EnterSlot(i as u16);
        }
        fast.slot = Some(prog);
    }
}

fn eligible(function: &CompiledFunc) -> bool {
    function.kind == FunctionKind::Normal
        && !function.needs_arguments
        && !function.needs_captures
        && function.eval.is_none()
        && function.hoisted.is_empty()
}

fn build(
    ledger: &HeapLedger,
    function: &CompiledFunc,
    constants: &[Value],
    fast: &FastProgram,
) -> AllocResult<Option<SlotProgram>> {
    if !eligible(function) {
        return Ok(None);
    }
    let floor = 2 + usize::from(function.arg_count) + usize::from(function.var_count);
    let slots = floor + usize::from(function.stack_size);
    if slots > usize::from(u8::MAX) {
        return Ok(None);
    }
    let bytes = &function.code;
    let mut raw: Vec<(u32, Instruction)> = Vec::new();
    let mut pc = 0usize;
    while pc < bytes.len() {
        let inst = Instruction::decode(bytes, pc).expect("verified instruction");
        raw.push((pc as u32, inst));
        pc += usize::from(inst.opcode.info().size);
        if raw.len() > MAX_CODE {
            return Ok(None);
        }
    }
    // Each loop as the instruction indices of its head and of its backward
    // jump, the latch.
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for (i, &(at, inst)) in raw.iter().enumerate() {
        if matches!(
            inst.opcode,
            Opcode::Goto
                | Opcode::Goto8
                | Opcode::Goto16
                | Opcode::IfFalse
                | Opcode::IfFalse8
                | Opcode::IfTrue
                | Opcode::IfTrue8
        ) && let Some(target) = inst.branch_target(at)
            && target <= i64::from(at)
            && let Ok(head) = raw.binary_search_by_key(&(target as u32), |&(p, _)| p)
        {
            loops.push((head, i));
        }
    }
    if loops.is_empty() {
        return Ok(None);
    }
    loops.sort_by_key(|&(head, latch)| (head, std::cmp::Reverse(latch)));

    let mut lower = Lowering::new(function, constants, &raw, floor as u8);
    lower.sites = ic_sites(&raw, fast);
    let mut regions: Vec<Region> = Vec::new();
    let mut covered = 0usize;
    for &(head, latch) in &loops {
        if head < covered || regions.len() >= MAX_REGIONS {
            continue;
        }
        let Ok(fast_ip) = fast.orig_pcs.binary_search(&raw[head].0) else {
            continue;
        };
        let mark = lower.mark();
        match lower.region(head, latch, fast) {
            Some(entry) => {
                let refs = lower.refs;
                let new = |entry, pc, fast_ip: usize, depth| Region {
                    entry,
                    head_pc: pc,
                    fast_ip: fast_ip as u32,
                    original: fast.ops[fast_ip],
                    depth,
                    refs,
                    runs: Cell::new(0),
                    short_runs: Cell::new(0),
                    streak: Cell::new(0),
                    refusals: Cell::new(0),
                };
                regions.push(new(entry, raw[head].0, fast_ip, 0));
                // The fast loop runs each call, then comes back at the fast
                // op after it.
                for &(entry, pc, depth) in &lower.resumes {
                    if let Ok(ip) = fast.orig_pcs.binary_search(&pc)
                        && regions.len() < MAX_REGIONS
                    {
                        regions.push(new(entry, pc, ip, depth));
                    }
                }
                covered = latch + 1;
            }
            None => lower.reset(mark),
        }
    }
    if regions.is_empty() {
        return Ok(None);
    }
    lower.ticks.sort_unstable_by_key(|&(ip, _)| ip);
    Ok(Some(SlotProgram {
        ops: TrackedVec::from_slice(ledger, &lower.ops)?,
        lits: TrackedVec::from_slice(ledger, &lower.lits)?,
        moves: TrackedVec::from_slice(ledger, &lower.moves)?,
        exits: TrackedVec::from_slice(ledger, &lower.exits)?,
        srcs: TrackedVec::from_slice(ledger, &lower.srcs)?,
        exit_of: TrackedVec::from_slice(ledger, &lower.exit_of)?,
        ticks: TrackedVec::from_slice(ledger, &lower.ticks)?,
        regions: {
            let mut tracked = TrackedVec::new();
            tracked.try_reserve_exact(ledger, regions.len())?;
            for region in regions {
                tracked.push_reserved(region);
            }
            tracked
        },
        args: u32::from(function.arg_count),
        floor: floor as u8,
        slots: slots as u8,
    }))
}

/// Why a region was not built. The lowering gives up on the region and
/// keeps the fast program there.
struct Reject;

type Lowered<T> = Result<T, Reject>;

/// A comparison a branch can test.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

impl Cmp {
    /// The comparison with its operands exchanged.
    fn flip(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Gt => Self::Lt,
            Self::Ge => Self::Le,
            Self::Eq => Self::Eq,
        }
    }
}

/// An edge that needs code after the region's body, a way out of the region
/// or a join whose stack needs moving first.
struct Stub {
    from: usize,
    vs: Vec<Src>,
    kind: StubKind,
}

enum StubKind {
    Exit { pc: u32, tick: bool },
    Join { target: usize },
}

#[derive(Clone, Copy)]
struct Mark {
    ops: usize,
    lits: usize,
    moves: usize,
    exits: usize,
    srcs: usize,
    ticks: usize,
}

struct Lowering<'a> {
    function: &'a CompiledFunc,
    constants: &'a [Value],
    raw: &'a [(u32, Instruction)],
    args: u16,
    floor: u8,
    cap: u8,
    /// Locals that hold only a postfix operator's old value, written once
    /// and read once, as the fast compiler's `is_dead_temp` finds them.
    dead_temp: Vec<bool>,
    /// The read caches of the fast program, by the raw instruction they
    /// serve.
    sites: Vec<(u32, u16)>,
    /// Entries after calls: slot instruction, raw instruction and depth.
    resumes: Vec<(u16, u32, u8)>,
    /// The depth after a call just lowered, when the next instruction starts
    /// an entry.
    resume: Option<u8>,
    ops: Vec<SlotOp>,
    exit_of: Vec<u16>,
    exits: Vec<ExitRec>,
    srcs: Vec<Src>,
    lits: Vec<Value>,
    moves: Vec<(u8, Src)>,
    ticks: Vec<(u16, u16)>,
    // State of the region being lowered.
    vs: Vec<Src>,
    last_def: Option<(usize, u8)>,
    refs: u8,
    first: usize,
    depth: Vec<Option<u16>>,
    join: Vec<bool>,
    label: Vec<Option<u16>>,
    fixups: Vec<(usize, usize)>,
    stubs: Vec<Stub>,
}

impl<'a> Lowering<'a> {
    fn new(
        function: &'a CompiledFunc,
        constants: &'a [Value],
        raw: &'a [(u32, Instruction)],
        floor: u8,
    ) -> Self {
        let vars = usize::from(function.var_count);
        let mut refs = vec![0u32; vars];
        for &(_, inst) in raw {
            match inst.operands {
                Operands::Local(n) => {
                    if let Some(c) = refs.get_mut(usize::from(n)) {
                        *c += 1;
                    }
                    if matches!(
                        inst.opcode,
                        Opcode::UsingDispose | Opcode::UsingDisposeAsync
                    ) && let Some(c) = refs.get_mut(usize::from(n) + 1)
                    {
                        *c += 1;
                    }
                }
                Operands::Locals(a, b) => {
                    for n in [a, b] {
                        if let Some(c) = refs.get_mut(usize::from(n)) {
                            *c += 1;
                        }
                    }
                }
                Operands::AtomU16(_, n) => {
                    if let Some(c) = refs.get_mut(usize::from(n)) {
                        *c += 1;
                    }
                }
                _ => {}
            }
        }
        let dead_temp = (0..vars)
            .map(|n| {
                function.eval.is_none()
                    && refs[n] == 2
                    && function
                        .vars
                        .get(usize::from(function.arg_count) + n)
                        .is_some_and(|v| v.name == UnitAtom::NONE && !v.captured)
            })
            .collect();
        Self {
            function,
            constants,
            raw,
            args: function.arg_count,
            floor,
            cap: function.stack_size as u8,
            dead_temp,
            sites: Vec::new(),
            resumes: Vec::new(),
            resume: None,
            ops: Vec::new(),
            exit_of: Vec::new(),
            exits: Vec::new(),
            srcs: Vec::new(),
            lits: Vec::new(),
            moves: Vec::new(),
            ticks: Vec::new(),
            vs: Vec::new(),
            last_def: None,
            refs: 0,
            first: 0,
            depth: Vec::new(),
            join: Vec::new(),
            label: Vec::new(),
            fixups: Vec::new(),
            stubs: Vec::new(),
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            ops: self.ops.len(),
            lits: self.lits.len(),
            moves: self.moves.len(),
            exits: self.exits.len(),
            srcs: self.srcs.len(),
            ticks: self.ticks.len(),
        }
    }

    fn reset(&mut self, mark: Mark) {
        self.ops.truncate(mark.ops);
        self.exit_of.truncate(mark.ops);
        self.lits.truncate(mark.lits);
        self.moves.truncate(mark.moves);
        self.exits.truncate(mark.exits);
        self.srcs.truncate(mark.srcs);
        self.ticks.truncate(mark.ticks);
    }

    // Slots and literals.

    fn local(&self, n: u16) -> Lowered<u8> {
        if n >= self.function.var_count {
            return Err(Reject);
        }
        u8::try_from(2 + usize::from(self.args) + usize::from(n)).map_err(|_| Reject)
    }

    fn arg(&self, n: u16) -> Lowered<u8> {
        if n >= self.args {
            return Err(Reject);
        }
        u8::try_from(2 + usize::from(n)).map_err(|_| Reject)
    }

    fn lit(&mut self, value: Value) -> Lowered<u16> {
        if let Some(i) = self.lits.iter().position(|v| v.bits() == value.bits()) {
            return Ok(i as u16);
        }
        let i = u16::try_from(self.lits.len()).map_err(|_| Reject)?;
        self.lits.push(value);
        Ok(i)
    }

    /// The fast program's cache for the read at raw instruction `pc`.
    fn site(&self, pc: u32) -> Lowered<u16> {
        self.sites
            .binary_search_by_key(&pc, |&(p, _)| p)
            .map(|i| self.sites[i].1)
            .map_err(|_| Reject)
    }

    /// A literal index that fits an instruction.
    fn small_index(&self, src: Src) -> Option<u16> {
        match src {
            Src::Lit(k) => int(self.lits[usize::from(k)]).and_then(|i| u16::try_from(i).ok()),
            Src::Slot(_) => None,
        }
    }

    fn uses(&self, slot: u8) -> bool {
        self.vs.contains(&Src::Slot(slot))
    }

    /// A temporary no source on the stack names, at depth `hint` if free.
    fn temp(&self, hint: usize) -> Lowered<u8> {
        let cap = usize::from(self.cap);
        if hint < cap {
            let slot = self.floor + hint as u8;
            if !self.uses(slot) {
                return Ok(slot);
            }
        }
        (0..cap)
            .map(|k| self.floor + k as u8)
            .find(|&slot| !self.uses(slot))
            .ok_or(Reject)
    }

    fn pop(&mut self) -> Lowered<Src> {
        self.vs.pop().ok_or(Reject)
    }

    fn top(&self, n: usize) -> Lowered<usize> {
        self.vs.len().checked_sub(n).ok_or(Reject)
    }

    // Emitting.

    fn emit(&mut self, op: SlotOp) -> Lowered<usize> {
        if self.ops.len() >= usize::from(u16::MAX) - 1 {
            return Err(Reject);
        }
        self.ops.push(op);
        self.exit_of.push(NO_EXIT);
        self.last_def = None;
        Ok(self.ops.len() - 1)
    }

    fn exit(&mut self, pc: u32, vs: &[Src], edge: bool, tick: bool) -> Lowered<u16> {
        if vs.len() > MAX_EXIT_DEPTH || self.exits.len() >= usize::from(NO_EXIT) {
            return Err(Reject);
        }
        let id = self.exits.len() as u16;
        self.exits.push(ExitRec {
            pc,
            fast_ip: u32::MAX,
            start: self.srcs.len() as u32,
            depth: vs.len() as u8,
            edge,
            tick,
        });
        self.srcs.extend_from_slice(vs);
        Ok(id)
    }

    /// Emits `op`, which misses to raw instruction `pc` with stack `pre`.
    fn guarded(&mut self, op: SlotOp, pc: u32, pre: &[Src]) -> Lowered<usize> {
        let ip = self.emit(op)?;
        self.exit_of[ip] = self.exit(pc, pre, false, false)?;
        Ok(ip)
    }

    /// The slot of stack entry `at`, after loading a literal there into a
    /// temporary no other entry names.
    fn materialize(&mut self, at: usize) -> Lowered<u8> {
        match self.vs[at] {
            Src::Slot(s) => Ok(s),
            Src::Lit(k) => {
                let d = self.temp(at)?;
                self.emit(SlotOp::Lit { d, k })?;
                self.vs[at] = Src::Slot(d);
                Ok(d)
            }
        }
    }

    /// Saves the value of `home` for every source on the stack that names it,
    /// before `home` is written.
    fn snapshot(&mut self, home: u8) -> Lowered<()> {
        if !self.uses(home) {
            return Ok(());
        }
        let t = self.temp(self.vs.len())?;
        self.emit(SlotOp::Mov { d: t, s: home })?;
        for src in &mut self.vs {
            if *src == Src::Slot(home) {
                *src = Src::Slot(t);
            }
        }
        Ok(())
    }

    /// Writes `value` to local or argument slot `home`.
    fn write(&mut self, home: u8, value: Src) -> Lowered<()> {
        if value == Src::Slot(home) {
            return Ok(());
        }
        if self.uses(home) {
            // The value stays on the stack while the old one is saved, so
            // the saved copy can't take the value's temporary.
            self.vs.push(value);
            self.snapshot(home)?;
            self.vs.pop();
        } else if let (Src::Slot(t), Some((ip, d))) = (value, self.last_def)
            && t == d
            && t >= self.floor
            && ip + 1 == self.ops.len()
        {
            // The last operation can write the home itself.
            retarget(&mut self.ops[ip], home);
            for src in &mut self.vs {
                if *src == Src::Slot(t) {
                    *src = Src::Slot(home);
                }
            }
            self.last_def = None;
            return Ok(());
        }
        match value {
            Src::Slot(s) => self.emit(SlotOp::Mov { d: home, s })?,
            Src::Lit(k) => self.emit(SlotOp::Lit { d: home, k })?,
        };
        Ok(())
    }

    /// Moves the stack into its canonical slots, in parallel.
    fn canonicalize(&mut self) -> Lowered<()> {
        let moves: Vec<(u8, Src)> = self
            .vs
            .iter()
            .enumerate()
            .filter_map(|(k, &src)| {
                let d = self.floor + k as u8;
                (src != Src::Slot(d)).then_some((d, src))
            })
            .collect();
        self.emit_moves(&moves)?;
        let floor = self.floor;
        for (k, src) in self.vs.iter_mut().enumerate() {
            *src = Src::Slot(floor + k as u8);
        }
        Ok(())
    }

    fn canonical(&self) -> bool {
        self.vs
            .iter()
            .enumerate()
            .all(|(k, &src)| src == Src::Slot(self.floor + k as u8))
    }

    fn emit_moves(&mut self, moves: &[(u8, Src)]) -> Lowered<()> {
        if conflicts(moves) {
            if moves.len() > MAX_EXIT_DEPTH {
                return Err(Reject);
            }
            let start = u16::try_from(self.moves.len()).map_err(|_| Reject)?;
            self.moves.extend_from_slice(moves);
            self.emit(SlotOp::Par {
                start,
                len: moves.len() as u16,
            })?;
        } else {
            for &(d, src) in moves {
                match src {
                    Src::Slot(s) => self.emit(SlotOp::Mov { d, s })?,
                    Src::Lit(k) => self.emit(SlotOp::Lit { d, k })?,
                };
            }
        }
        Ok(())
    }

    fn index_of(&self, pc: i64) -> Option<usize> {
        let pc = u32::try_from(pc).ok()?;
        self.raw.binary_search_by_key(&pc, |&(p, _)| p).ok()
    }

    /// Lowers the loop from instruction `head` to `latch`, giving its entry.
    fn region(&mut self, head: usize, latch: usize, fast: &FastProgram) -> Option<u16> {
        self.first = head;
        self.refs = 0;
        self.vs.clear();
        self.fixups.clear();
        self.stubs.clear();
        self.resumes.clear();
        self.resume = None;
        self.last_def = None;
        if self.depths(head, latch).is_err() {
            return None;
        }
        let entry = self.ops.len() as u16;
        let first_exit = self.exits.len();
        self.body(head, latch).ok()?;
        // An edge continues in the fast program at its target, and so does a
        // miss, which runs the missed instruction there. The fast ops at the
        // entries become EnterSlot, so a miss at one runs the raw instruction
        // instead, and an edge there would come straight back.
        let head_pc = self.raw[head].0;
        let entry_pc = |pc: u32| pc == head_pc || self.resumes.iter().any(|&(_, at, _)| at == pc);
        for rec in &mut self.exits[first_exit..] {
            if entry_pc(rec.pc) {
                if rec.edge {
                    return None;
                }
            } else if let Ok(ip) = fast.orig_pcs.binary_search(&rec.pc) {
                rec.fast_ip = ip as u32;
            }
        }
        Some(entry)
    }

    /// The operand depth at each instruction reached from the head, which
    /// must agree on every path, and the joins.
    fn depths(&mut self, head: usize, latch: usize) -> Lowered<()> {
        let n = latch + 1 - head;
        self.depth.clear();
        self.depth.resize(n, None);
        self.join.clear();
        self.join.resize(n, false);
        self.join[0] = true;
        self.depth[0] = Some(0);
        let mut work = vec![0usize];
        let cap = u16::from(self.cap);
        while let Some(i) = work.pop() {
            let d = self.depth[i].unwrap();
            let (at, inst) = self.raw[head + i];
            let (pop, push) = effect(inst).ok_or(Reject)?;
            let after = d.checked_sub(u16::from(pop)).ok_or(Reject)? + u16::from(push);
            if after > cap {
                return Err(Reject);
            }
            let set = |depths: &mut [Option<u16>], j: usize, work: &mut Vec<usize>| match depths[j]
            {
                None => {
                    depths[j] = Some(after);
                    work.push(j);
                    Ok(())
                }
                Some(known) if known == after => Ok(()),
                Some(_) => Err(Reject),
            };
            if falls_through(inst.opcode) && i + 1 < n {
                set(&mut self.depth, i + 1, &mut work)?;
            }
            if let Some(target) = inst.branch_target(at)
                && let Some(j) = self.index_of(target)
                && j >= head
                && j <= latch
            {
                let j = j - head;
                self.join[j] = true;
                set(&mut self.depth, j, &mut work)?;
            }
        }
        Ok(())
    }

    fn body(&mut self, head: usize, latch: usize) -> Lowered<()> {
        let n = latch + 1 - head;
        self.label.clear();
        self.label.resize(n, None);
        let mut live = false;
        let mut i = 0;
        while i < n {
            let Some(depth) = self.depth[i] else {
                i += 1;
                continue;
            };
            if self.join[i] {
                if live {
                    if self.vs.len() != usize::from(depth) {
                        return Err(Reject);
                    }
                    self.canonicalize()?;
                }
                self.vs.clear();
                for k in 0..depth {
                    self.vs.push(Src::Slot(self.floor + k as u8));
                }
                self.label[i] = Some(u16::try_from(self.ops.len()).map_err(|_| Reject)?);
                self.last_def = None;
            } else if !live {
                return Err(Reject);
            }
            let step = self.lower(head + i)?;
            live = falls_through(self.raw[head + i + step - 1].1.opcode);
            // A call right after a call leaves the slot program at once, so
            // it isn't an entry.
            if let Some(depth) = self.resume.take()
                && i + step < n
                && !is_call(self.raw[head + i + step].1.opcode)
            {
                let ip = u16::try_from(self.ops.len()).map_err(|_| Reject)?;
                self.resumes.push((ip, self.raw[head + i + step].0, depth));
            }
            i += step;
        }
        if live {
            // The latch falls through out of the loop.
            let (at, inst) = self.raw[latch];
            let next = at + u32::from(inst.opcode.info().size);
            let vs = self.vs.clone();
            let e = self.exit(next, &vs, true, false)?;
            self.emit(SlotOp::Exit { e })?;
        }
        // After the body go the ways out and the joins that need moves.
        let stubs = std::mem::take(&mut self.stubs);
        for stub in stubs {
            let ip = u16::try_from(self.ops.len()).map_err(|_| Reject)?;
            set_target(&mut self.ops[stub.from], ip);
            match stub.kind {
                StubKind::Exit { pc, tick } => {
                    let e = self.exit(pc, &stub.vs, true, tick)?;
                    self.emit(SlotOp::Exit { e })?;
                }
                StubKind::Join { target } => {
                    self.vs = stub.vs;
                    self.canonicalize()?;
                    let t = self.label[target].ok_or(Reject)?;
                    self.emit(SlotOp::Jmp { t })?;
                }
            }
        }
        for &(from, target) in &self.fixups {
            let t = self.label[target].ok_or(Reject)?;
            set_target(&mut self.ops[from], t);
        }
        Ok(())
    }

    /// Points jump `from`, taken with the current stack, at raw `target`.
    /// `branch` is the jump's own raw instruction.
    fn edge(&mut self, from: usize, target: i64, branch: u32) -> Lowered<()> {
        let backward = target <= i64::from(branch);
        let inside = self
            .index_of(target)
            .filter(|&j| j >= self.first && j - self.first < self.depth.len());
        match inside {
            Some(j) => {
                let j = j - self.first;
                if self.depth[j] != Some(self.vs.len() as u16) {
                    return Err(Reject);
                }
                if self.canonical() {
                    if backward {
                        let t = self.label[j].ok_or(Reject)?;
                        set_target(&mut self.ops[from], t);
                    } else {
                        self.fixups.push((from, j));
                    }
                } else if backward {
                    return Err(Reject);
                } else {
                    self.stubs.push(Stub {
                        from,
                        vs: self.vs.clone(),
                        kind: StubKind::Join { target: j },
                    });
                }
            }
            None => {
                let pc = u32::try_from(target).map_err(|_| Reject)?;
                self.stubs.push(Stub {
                    from,
                    vs: self.vs.clone(),
                    kind: StubKind::Exit { pc, tick: backward },
                });
            }
        }
        Ok(())
    }

    fn next_is(&self, i: usize, ops: &[Opcode]) -> bool {
        let j = i + 1;
        j < self.first + self.depth.len()
            && !self.join[j - self.first]
            && ops.contains(&self.raw[j].1.opcode)
    }

    /// Lowers raw instruction `i`, and any that it fuses with, giving how
    /// many it took.
    fn lower(&mut self, i: usize) -> Lowered<usize> {
        use Opcode::*;
        let (at, inst) = self.raw[i];
        let op = inst.opcode;
        match (op, inst.operands) {
            (
                PushI32 | PushI16 | PushI8 | PushMinus1 | Push0 | Push1 | Push2 | Push3 | Push4
                | Push5 | Push6 | Push7,
                Operands::Signed(n),
            ) => {
                let k = self.lit(Value::int32(n))?;
                self.vs.push(Src::Lit(k));
            }
            (PushConst | PushConst8, Operands::Constant(c)) => {
                let value = *self.constants.get(c as usize).ok_or(Reject)?;
                if !value.is_number() {
                    return Err(Reject);
                }
                let k = self.lit(value)?;
                self.vs.push(Src::Lit(k));
            }
            (Undefined | Null | PushTrue | PushFalse, _) => {
                let value = match op {
                    Undefined => Value::UNDEFINED,
                    Null => Value::NULL,
                    PushTrue => Value::bool(true),
                    _ => Value::bool(false),
                };
                let k = self.lit(value)?;
                self.vs.push(Src::Lit(k));
            }
            (GetLoc | GetLoc8 | GetLoc0 | GetLoc1 | GetLoc2 | GetLoc3, Operands::Local(n)) => {
                let s = self.local(n)?;
                self.vs.push(Src::Slot(s));
            }
            (GetLoc0Loc1, _) => {
                let (a, b) = (self.local(0)?, self.local(1)?);
                self.vs.push(Src::Slot(a));
                self.vs.push(Src::Slot(b));
            }
            (GetArg | GetArg0 | GetArg1 | GetArg2 | GetArg3, Operands::Argument(n)) => {
                let s = self.arg(n)?;
                self.vs.push(Src::Slot(s));
            }
            (PutLoc | PutLoc8 | PutLoc0 | PutLoc1 | PutLoc2 | PutLoc3, Operands::Local(n)) => {
                let home = self.local(n)?;
                let value = self.pop()?;
                self.write(home, value)?;
            }
            (PutArg | PutArg0 | PutArg1 | PutArg2 | PutArg3, Operands::Argument(n)) => {
                let home = self.arg(n)?;
                let value = self.pop()?;
                self.write(home, value)?;
            }
            (SetLoc | SetLoc8 | SetLoc0 | SetLoc1 | SetLoc2 | SetLoc3, Operands::Local(n)) => {
                let home = self.local(n)?;
                let value = *self.vs.last().ok_or(Reject)?;
                self.vs.pop();
                self.write(home, value)?;
                self.vs.push(Src::Slot(home));
            }
            (SetArg | SetArg0 | SetArg1 | SetArg2 | SetArg3, Operands::Argument(n)) => {
                let home = self.arg(n)?;
                let value = *self.vs.last().ok_or(Reject)?;
                self.vs.pop();
                self.write(home, value)?;
                self.vs.push(Src::Slot(home));
            }
            (Nop, _) => {}
            (Drop, _) => {
                self.pop()?;
            }
            (Nip | Nip1 | Dup | Dup1 | Dup2 | Dup3 | Insert2 | Insert3 | Insert4, _)
            | (Perm3 | Perm4 | Perm5 | Swap | Swap2 | Rot3l | Rot3r | Rot4l | Rot5l, _) => {
                shuffle(&mut self.vs, op)?;
            }
            (IncLoc | DecLoc, Operands::Local(n)) => {
                let home = self.local(n)?;
                let pre = self.vs.clone();
                self.snapshot(home)?;
                let op = if op == IncLoc {
                    SlotOp::Inc { d: home, a: home }
                } else {
                    SlotOp::Dec { d: home, a: home }
                };
                self.guarded(op, at, &pre)?;
            }
            (AddLoc, Operands::Local(n)) => {
                let home = self.local(n)?;
                let pre = self.vs.clone();
                // Saving the old value of `home` first keeps the operand's
                // temporary, and an operand that names `home` then reads the
                // saved copy.
                let top = self.top(1)?;
                self.materialize(top)?;
                self.snapshot(home)?;
                let Src::Slot(b) = self.pop()? else {
                    return Err(Reject);
                };
                self.guarded(
                    SlotOp::Add {
                        d: home,
                        a: home,
                        b,
                    },
                    at,
                    &pre,
                )?;
            }
            (Add | Sub | Mul | Div | Mod | And | Or | Xor | Shl | Sar | Shr, _) => {
                let pre = self.vs.clone();
                let top = self.top(2)?;
                let commutes = matches!(op, Add | Mul | And | Or | Xor | Sub | Div);
                if matches!(self.vs[top], Src::Lit(_))
                    && (!commutes || matches!(self.vs[top + 1], Src::Lit(_)))
                {
                    self.materialize(top)?;
                }
                let b = self.pop()?;
                let a = self.pop()?;
                let d = self.temp(self.vs.len())?;
                let op = binary(op, d, a, b)?;
                let ip = self.guarded(op, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (Neg | Plus | Not | Inc | Dec | Lnot, _) => {
                let pre = self.vs.clone();
                let a = self.materialize(self.top(1)?)?;
                self.pop()?;
                let d = self.temp(self.vs.len())?;
                let op = match op {
                    Neg => SlotOp::Neg { d, a },
                    Plus => SlotOp::Plus { d, a },
                    Not => SlotOp::Not { d, a },
                    Inc => SlotOp::Inc { d, a },
                    Dec => SlotOp::Dec { d, a },
                    _ => SlotOp::LNot { d, a },
                };
                let ip = self.guarded(op, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (PostInc | PostDec, _) => return self.postfix(i),
            (Lt | Lte | Gt | Gte | Eq | Neq | StrictEq | StrictNeq, _) => {
                return self.compare(i);
            }
            (IfFalse | IfFalse8 | IfTrue | IfTrue8, _) => {
                let pre = self.vs.clone();
                let a = self.materialize(self.top(1)?)?;
                self.pop()?;
                let op = if matches!(op, IfTrue | IfTrue8) {
                    SlotOp::JTrue { a, t: 0 }
                } else {
                    SlotOp::JFalse { a, t: 0 }
                };
                let ip = self.guarded(op, at, &pre)?;
                let target = inst.branch_target(at).ok_or(Reject)?;
                self.tick_exit(ip, target, at)?;
                self.edge(ip, target, at)?;
            }
            (Goto | Goto8 | Goto16, _) => {
                let target = inst.branch_target(at).ok_or(Reject)?;
                let backward = target <= i64::from(at);
                let inside = self
                    .index_of(target)
                    .filter(|&j| j >= self.first && j - self.first < self.depth.len());
                match inside {
                    Some(j) => {
                        self.canonicalize()?;
                        if backward {
                            let t = self.label[j - self.first].ok_or(Reject)?;
                            let ip = self.emit(SlotOp::Loop { t })?;
                            let vs = self.vs.clone();
                            let e = self.exit(at, &vs, false, false)?;
                            self.ticks.push((ip as u16, e));
                        } else {
                            let ip = self.emit(SlotOp::Jmp { t: 0 })?;
                            self.fixups.push((ip, j - self.first));
                        }
                    }
                    None => {
                        let pc = u32::try_from(target).map_err(|_| Reject)?;
                        let vs = self.vs.clone();
                        let e = self.exit(pc, &vs, true, backward)?;
                        self.emit(SlotOp::Exit { e })?;
                    }
                }
            }
            (GetArrayEl | GetArrayEl2, _) => {
                let pre = self.vs.clone();
                let top = self.top(2)?;
                let o = self.materialize(top)?;
                let imm = self.small_index(self.vs[top + 1]);
                let k = match imm {
                    Some(_) => 0,
                    None => self.materialize(top + 1)?,
                };
                self.vs.truncate(top);
                if op == GetArrayEl2 {
                    self.vs.push(Src::Slot(o));
                }
                let d = self.temp(self.vs.len())?;
                let op = match imm {
                    Some(i) => SlotOp::GetElI { d, o, i },
                    None => SlotOp::GetEl { d, o, k },
                };
                let ip = self.guarded(op, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (PutArrayEl, _) => {
                let pre = self.vs.clone();
                let top = self.top(3)?;
                let o = self.materialize(top)?;
                let op = match (self.small_index(self.vs[top + 1]), self.vs[top + 2]) {
                    (Some(i), Src::Slot(v)) => SlotOp::PutElI { o, i, v },
                    (_, v) => {
                        let k = self.materialize(top + 1)?;
                        match v {
                            Src::Slot(v) => SlotOp::PutEl { o, k, v },
                            Src::Lit(lit) => SlotOp::PutElK { o, k, lit },
                        }
                    }
                };
                self.vs.truncate(top);
                self.guarded(op, at, &pre)?;
            }
            (ToPropkey2, _) => {
                // With an index key the conversion keeps the key's value,
                // when only element reads and stores read the key.
                if !key_only_indexes(self.raw, i) {
                    return Err(Reject);
                }
                let pre = self.vs.clone();
                let top = self.top(2)?;
                let o = self.materialize(top)?;
                let k = self.materialize(top + 1)?;
                if self.next_is(i, &[Dup2]) && self.next_is(i + 1, &[GetArrayEl]) {
                    // `to_propkey2`, `dup2` and `get_array_el` become one read,
                    // which misses before the conversion. The stack keeps the object and
                    // key under the element.
                    let d = self.temp(self.vs.len())?;
                    let ip = self.guarded(SlotOp::GetEl { d, o, k }, at, &pre)?;
                    self.last_def = Some((ip, d));
                    self.vs.push(Src::Slot(d));
                    return Ok(3);
                }
                self.guarded(SlotOp::KeyGuard { o, k }, at, &pre)?;
            }
            (GetField | GetField2, Operands::Atom(_)) if !(op == GetField && is_length(inst)) => {
                let ic = self.site(at)?;
                let pre = self.vs.clone();
                let o = self.materialize(self.top(1)?)?;
                if op == GetField {
                    self.pop()?;
                }
                let d = self.temp(self.vs.len())?;
                let ip = self.guarded(SlotOp::GetField { d, o, ic }, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (GetVar | GetVarUndef, Operands::Atom(_)) => {
                let ic = self.site(at)?;
                let pre = self.vs.clone();
                let d = self.temp(self.vs.len())?;
                let ip = self.guarded(SlotOp::GetVar { d, ic }, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (PushThis, _) if self.function.strict => self.vs.push(Src::Slot(1)),
            (PushThis, _) => {
                let pre = self.vs.clone();
                let d = self.temp(self.vs.len())?;
                let ip = self.guarded(SlotOp::This { d }, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (
                Call | Call0 | Call1 | Call2 | Call3 | CallMethod | CallConstructor,
                Operands::Call(n),
            ) => {
                // The fast loop makes the call from the canonical stack, and
                // the slot program comes back at the next instruction.
                let pops = usize::from(op.info().n_pop) + usize::from(n);
                let after = self.vs.len().checked_sub(pops).ok_or(Reject)? + 1;
                self.canonicalize()?;
                let vs = self.vs.clone();
                let e = self.exit(at, &vs, true, false)?;
                self.emit(SlotOp::Exit { e })?;
                self.vs.clear();
                for k in 0..after {
                    self.vs.push(Src::Slot(self.floor + k as u8));
                }
                self.resume = Some(u8::try_from(after).map_err(|_| Reject)?);
            }
            (GetLength, _) | (GetField, Operands::Atom(_)) => {
                let pre = self.vs.clone();
                let o = self.materialize(self.top(1)?)?;
                self.pop()?;
                let d = self.temp(self.vs.len())?;
                let ip = self.guarded(SlotOp::Len { d, o }, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            (
                GetVarRef | GetVarRef0 | GetVarRef1 | GetVarRef2 | GetVarRef3 | GetVarRefCheck,
                Operands::VarRef(n),
            ) => {
                if usize::from(n) >= MAX_REFS {
                    return Err(Reject);
                }
                self.refs = self.refs.max(n as u8 + 1);
                let pre = self.vs.clone();
                let d = self.temp(self.vs.len())?;
                let op = if op == GetVarRefCheck {
                    SlotOp::GetRefCheck { d, n: n as u8 }
                } else {
                    SlotOp::GetRef { d, n: n as u8 }
                };
                let ip = self.guarded(op, at, &pre)?;
                self.last_def = Some((ip, d));
                self.vs.push(Src::Slot(d));
            }
            _ => return Err(Reject),
        }
        Ok(1)
    }

    /// Records the stack an interrupt at backward jump `ip` leaves.
    fn tick_exit(&mut self, ip: usize, target: i64, branch: u32) -> Lowered<()> {
        let inside = self
            .index_of(target)
            .is_some_and(|j| j >= self.first && j - self.first < self.depth.len());
        if inside && target <= i64::from(branch) {
            let vs = self.vs.clone();
            let e = self.exit(branch, &vs, false, false)?;
            self.ticks.push((ip as u16, e));
        }
        Ok(())
    }
}

/// A binary operation on two sources, the first a slot unless a `K` form
/// takes the literal.
fn binary(op: Opcode, d: u8, a: Src, b: Src) -> Lowered<SlotOp> {
    use Opcode::*;
    let (a, b) = match (a, b) {
        (Src::Lit(k), Src::Slot(a)) if op == Sub => return Ok(SlotOp::KSub { d, a, k }),
        (Src::Lit(k), Src::Slot(a)) if op == Div => return Ok(SlotOp::KDiv { d, a, k }),
        (Src::Lit(_), Src::Slot(_)) if matches!(op, Add | Mul | And | Or | Xor) => (b, a),
        _ => (a, b),
    };
    let Src::Slot(a) = a else {
        return Err(Reject);
    };
    Ok(match b {
        Src::Slot(b) => match op {
            Add => SlotOp::Add { d, a, b },
            Sub => SlotOp::Sub { d, a, b },
            Mul => SlotOp::Mul { d, a, b },
            Div => SlotOp::Div { d, a, b },
            Mod => SlotOp::Mod { d, a, b },
            And => SlotOp::And { d, a, b },
            Or => SlotOp::Or { d, a, b },
            Xor => SlotOp::Xor { d, a, b },
            Shl => SlotOp::Shl { d, a, b },
            Sar => SlotOp::Sar { d, a, b },
            _ => SlotOp::Shr { d, a, b },
        },
        Src::Lit(k) => match op {
            Add => SlotOp::AddK { d, a, k },
            Sub => SlotOp::SubK { d, a, k },
            Mul => SlotOp::MulK { d, a, k },
            Div => SlotOp::DivK { d, a, k },
            Mod => SlotOp::ModK { d, a, k },
            And => SlotOp::AndK { d, a, k },
            Or => SlotOp::OrK { d, a, k },
            Xor => SlotOp::XorK { d, a, k },
            Shl => SlotOp::ShlK { d, a, k },
            Sar => SlotOp::SarK { d, a, k },
            _ => SlotOp::ShrK { d, a, k },
        },
    })
}

impl Lowering<'_> {
    /// A comparison, with the branch that tests it when one follows.
    fn compare(&mut self, i: usize) -> Lowered<usize> {
        use Opcode::*;
        let (at, inst) = self.raw[i];
        let (cmp, negate) = match inst.opcode {
            Lt => (Cmp::Lt, false),
            Lte => (Cmp::Le, false),
            Gt => (Cmp::Gt, false),
            Gte => (Cmp::Ge, false),
            Eq | StrictEq => (Cmp::Eq, false),
            _ => (Cmp::Eq, true),
        };
        let pre = self.vs.clone();
        let top = self.top(2)?;
        if self.next_is(i, &[IfFalse, IfFalse8, IfTrue, IfTrue8]) {
            let (bat, binst) = self.raw[i + 1];
            let on_true = matches!(binst.opcode, IfTrue | IfTrue8);
            // Jump when the comparison is `want`.
            let want = on_true != negate;
            if matches!(self.vs[top], Src::Lit(_)) && matches!(self.vs[top + 1], Src::Lit(_)) {
                self.materialize(top)?;
            }
            let b = self.pop()?;
            let a = self.pop()?;
            let (cmp, a, b) = match (a, b) {
                (Src::Lit(_), Src::Slot(_)) => (cmp.flip(), b, a),
                _ => (cmp, a, b),
            };
            let Src::Slot(a) = a else {
                return Err(Reject);
            };
            let op = branch_op(cmp, want, a, b);
            let ip = self.guarded(op, at, &pre)?;
            let target = binst.branch_target(bat).ok_or(Reject)?;
            self.tick_exit(ip, target, bat)?;
            self.edge(ip, target, bat)?;
            return Ok(2);
        }
        let a = self.materialize(top)?;
        let b = self.materialize(top + 1)?;
        self.vs.truncate(top);
        let d = self.temp(top)?;
        let op = match (cmp, negate) {
            (Cmp::Lt, _) => SlotOp::Lt { d, a, b },
            (Cmp::Le, _) => SlotOp::Le { d, a, b },
            (Cmp::Gt, _) => SlotOp::Gt { d, a, b },
            (Cmp::Ge, _) => SlotOp::Ge { d, a, b },
            (Cmp::Eq, false) => SlotOp::Eq { d, a, b },
            (Cmp::Eq, true) => SlotOp::Ne { d, a, b },
        };
        let ip = self.guarded(op, at, &pre)?;
        self.last_def = Some((ip, d));
        self.vs.push(Src::Slot(d));
        Ok(1)
    }

    /// `post_inc` and `post_dec`, with the stores of `x++` when they follow.
    fn postfix(&mut self, i: usize) -> Lowered<usize> {
        use Opcode::*;
        let (at, inst) = self.raw[i];
        let up = inst.opcode == PostInc;
        let pre = self.vs.clone();
        let top = self.top(1)?;
        let x = self.vs[top];
        // x, post_inc, swap, put_loc tmp, put_{loc,arg} x, get_loc tmp, where
        // `tmp` is the compiler's temporary for the old value.
        let span = self.first + self.depth.len();
        let fused = (|| {
            if i + 4 >= span
                || (1..=4).any(|k| self.join[i + k - self.first])
                || self.raw[i + 1].1.opcode != Swap
            {
                return false;
            }
            let (Some(tmp), Some(home)) = (
                as_put_loc(self.raw[i + 2].1),
                self.as_put_home(self.raw[i + 3].1),
            ) else {
                return false;
            };
            self.dead_temp.get(usize::from(tmp)).copied() == Some(true)
                && as_get_loc(self.raw[i + 4].1) == Some(tmp)
                && x == Src::Slot(home)
                && self.local(tmp).is_ok_and(|t| t != home)
        })();
        if fused {
            self.vs.truncate(top);
            let home = match x {
                Src::Slot(s) => s,
                Src::Lit(_) => unreachable!(),
            };
            // The rest of the stack may name `home`, which then means the
            // old value.
            if i + 5 < span
                && !self.join[i + 5 - self.first]
                && self.raw[i + 5].1.opcode == Drop
                && !self.uses(home)
            {
                let op = if up {
                    SlotOp::Inc { d: home, a: home }
                } else {
                    SlotOp::Dec { d: home, a: home }
                };
                self.guarded(op, at, &pre)?;
                return Ok(6);
            }
            let d = self.temp(self.vs.len())?;
            let op = if up {
                SlotOp::PostInc { d, x: home }
            } else {
                SlotOp::PostDec { d, x: home }
            };
            self.guarded(op, at, &pre)?;
            for src in &mut self.vs {
                if *src == Src::Slot(home) {
                    *src = Src::Slot(d);
                }
            }
            self.vs.push(Src::Slot(d));
            return Ok(5);
        }
        // The old value stays on the stack, under the new one.
        let a = self.materialize(top)?;
        let d = self.temp(top + 1)?;
        let op = if up {
            SlotOp::Inc { d, a }
        } else {
            SlotOp::Dec { d, a }
        };
        let ip = self.guarded(op, at, &pre)?;
        self.last_def = Some((ip, d));
        self.vs.push(Src::Slot(d));
        Ok(1)
    }

    fn as_put_home(&self, inst: Instruction) -> Option<u8> {
        use Opcode::*;
        match (inst.opcode, inst.operands) {
            (PutLoc | PutLoc8 | PutLoc0 | PutLoc1 | PutLoc2 | PutLoc3, Operands::Local(n)) => {
                self.local(n).ok()
            }
            (PutArg | PutArg0 | PutArg1 | PutArg2 | PutArg3, Operands::Argument(n)) => {
                self.arg(n).ok()
            }
            _ => None,
        }
    }
}

fn as_put_loc(inst: Instruction) -> Option<u16> {
    use Opcode::*;
    match (inst.opcode, inst.operands) {
        (PutLoc | PutLoc8 | PutLoc0 | PutLoc1 | PutLoc2 | PutLoc3, Operands::Local(n)) => Some(n),
        _ => None,
    }
}

fn as_get_loc(inst: Instruction) -> Option<u16> {
    use Opcode::*;
    match (inst.opcode, inst.operands) {
        (GetLoc | GetLoc8 | GetLoc0 | GetLoc1 | GetLoc2 | GetLoc3, Operands::Local(n)) => Some(n),
        _ => None,
    }
}

fn branch_op(cmp: Cmp, want: bool, a: u8, b: Src) -> SlotOp {
    let t = 0;
    match (b, cmp, want) {
        (Src::Slot(b), Cmp::Lt, true) => SlotOp::JLt { a, b, t },
        (Src::Slot(b), Cmp::Lt, false) => SlotOp::JNlt { a, b, t },
        (Src::Slot(b), Cmp::Le, true) => SlotOp::JLe { a, b, t },
        (Src::Slot(b), Cmp::Le, false) => SlotOp::JNle { a, b, t },
        (Src::Slot(b), Cmp::Gt, true) => SlotOp::JGt { a, b, t },
        (Src::Slot(b), Cmp::Gt, false) => SlotOp::JNgt { a, b, t },
        (Src::Slot(b), Cmp::Ge, true) => SlotOp::JGe { a, b, t },
        (Src::Slot(b), Cmp::Ge, false) => SlotOp::JNge { a, b, t },
        (Src::Slot(b), Cmp::Eq, true) => SlotOp::JEq { a, b, t },
        (Src::Slot(b), Cmp::Eq, false) => SlotOp::JNeq { a, b, t },
        (Src::Lit(k), Cmp::Lt, true) => SlotOp::JLtK { a, k, t },
        (Src::Lit(k), Cmp::Lt, false) => SlotOp::JNltK { a, k, t },
        (Src::Lit(k), Cmp::Le, true) => SlotOp::JLeK { a, k, t },
        (Src::Lit(k), Cmp::Le, false) => SlotOp::JNleK { a, k, t },
        (Src::Lit(k), Cmp::Gt, true) => SlotOp::JGtK { a, k, t },
        (Src::Lit(k), Cmp::Gt, false) => SlotOp::JNgtK { a, k, t },
        (Src::Lit(k), Cmp::Ge, true) => SlotOp::JGeK { a, k, t },
        (Src::Lit(k), Cmp::Ge, false) => SlotOp::JNgeK { a, k, t },
        (Src::Lit(k), Cmp::Eq, true) => SlotOp::JEqK { a, k, t },
        (Src::Lit(k), Cmp::Eq, false) => SlotOp::JNeqK { a, k, t },
    }
}

fn set_target(op: &mut SlotOp, ip: u16) {
    match op {
        SlotOp::Jmp { t }
        | SlotOp::Loop { t }
        | SlotOp::JTrue { t, .. }
        | SlotOp::JFalse { t, .. }
        | SlotOp::JLt { t, .. }
        | SlotOp::JNlt { t, .. }
        | SlotOp::JLe { t, .. }
        | SlotOp::JNle { t, .. }
        | SlotOp::JGt { t, .. }
        | SlotOp::JNgt { t, .. }
        | SlotOp::JGe { t, .. }
        | SlotOp::JNge { t, .. }
        | SlotOp::JEq { t, .. }
        | SlotOp::JNeq { t, .. }
        | SlotOp::JLtK { t, .. }
        | SlotOp::JNltK { t, .. }
        | SlotOp::JLeK { t, .. }
        | SlotOp::JNleK { t, .. }
        | SlotOp::JGtK { t, .. }
        | SlotOp::JNgtK { t, .. }
        | SlotOp::JGeK { t, .. }
        | SlotOp::JNgeK { t, .. }
        | SlotOp::JEqK { t, .. }
        | SlotOp::JNeqK { t, .. } => *t = ip,
        _ => unreachable!("not a jump"),
    }
}

/// Points the result of the operation at `home` instead of its temporary.
fn retarget(op: &mut SlotOp, home: u8) {
    match op {
        SlotOp::Add { d, .. }
        | SlotOp::Sub { d, .. }
        | SlotOp::Mul { d, .. }
        | SlotOp::Div { d, .. }
        | SlotOp::Mod { d, .. }
        | SlotOp::And { d, .. }
        | SlotOp::Or { d, .. }
        | SlotOp::Xor { d, .. }
        | SlotOp::Shl { d, .. }
        | SlotOp::Sar { d, .. }
        | SlotOp::Shr { d, .. }
        | SlotOp::AddK { d, .. }
        | SlotOp::SubK { d, .. }
        | SlotOp::MulK { d, .. }
        | SlotOp::DivK { d, .. }
        | SlotOp::ModK { d, .. }
        | SlotOp::AndK { d, .. }
        | SlotOp::OrK { d, .. }
        | SlotOp::XorK { d, .. }
        | SlotOp::ShlK { d, .. }
        | SlotOp::SarK { d, .. }
        | SlotOp::ShrK { d, .. }
        | SlotOp::KSub { d, .. }
        | SlotOp::KDiv { d, .. }
        | SlotOp::Lt { d, .. }
        | SlotOp::Le { d, .. }
        | SlotOp::Gt { d, .. }
        | SlotOp::Ge { d, .. }
        | SlotOp::Eq { d, .. }
        | SlotOp::Ne { d, .. }
        | SlotOp::Neg { d, .. }
        | SlotOp::Plus { d, .. }
        | SlotOp::Not { d, .. }
        | SlotOp::Inc { d, .. }
        | SlotOp::Dec { d, .. }
        | SlotOp::LNot { d, .. }
        | SlotOp::GetEl { d, .. }
        | SlotOp::GetElI { d, .. }
        | SlotOp::Len { d, .. }
        | SlotOp::GetField { d, .. }
        | SlotOp::GetVar { d, .. }
        | SlotOp::This { d }
        | SlotOp::GetRef { d, .. }
        | SlotOp::GetRefCheck { d, .. }
        | SlotOp::Mov { d, .. }
        | SlotOp::Lit { d, .. } => *d = home,
        _ => unreachable!("no single result"),
    }
}

/// The stack effect of a raw instruction the lowerer knows, or `None`.
fn effect(inst: Instruction) -> Option<(u8, u8)> {
    use Opcode::*;
    let supported = matches!(
        inst.opcode,
        PushI32
            | PushI16
            | PushI8
            | PushMinus1
            | Push0
            | Push1
            | Push2
            | Push3
            | Push4
            | Push5
            | Push6
            | Push7
            | PushConst
            | PushConst8
            | Undefined
            | Null
            | PushTrue
            | PushFalse
            | GetLoc
            | GetLoc8
            | GetLoc0
            | GetLoc1
            | GetLoc2
            | GetLoc3
            | GetLoc0Loc1
            | PutLoc
            | PutLoc8
            | PutLoc0
            | PutLoc1
            | PutLoc2
            | PutLoc3
            | SetLoc
            | SetLoc8
            | SetLoc0
            | SetLoc1
            | SetLoc2
            | SetLoc3
            | GetArg
            | GetArg0
            | GetArg1
            | GetArg2
            | GetArg3
            | PutArg
            | PutArg0
            | PutArg1
            | PutArg2
            | PutArg3
            | SetArg
            | SetArg0
            | SetArg1
            | SetArg2
            | SetArg3
            | Nop
            | Drop
            | Nip
            | Nip1
            | Dup
            | Dup1
            | Dup2
            | Dup3
            | Insert2
            | Insert3
            | Insert4
            | Perm3
            | Perm4
            | Perm5
            | Swap
            | Swap2
            | Rot3l
            | Rot3r
            | Rot4l
            | Rot5l
            | IncLoc
            | DecLoc
            | AddLoc
            | Add
            | Sub
            | Mul
            | Div
            | Mod
            | And
            | Or
            | Xor
            | Shl
            | Sar
            | Shr
            | Neg
            | Plus
            | Not
            | Inc
            | Dec
            | PostInc
            | PostDec
            | Lnot
            | Lt
            | Lte
            | Gt
            | Gte
            | Eq
            | Neq
            | StrictEq
            | StrictNeq
            | IfFalse
            | IfFalse8
            | IfTrue
            | IfTrue8
            | Goto
            | Goto8
            | Goto16
            | GetArrayEl
            | GetArrayEl2
            | PutArrayEl
            | ToPropkey2
            | GetLength
            | GetField
            | GetField2
            | GetVar
            | GetVarUndef
            | PushThis
            | Call
            | Call0
            | Call1
            | Call2
            | Call3
            | CallMethod
            | CallConstructor
            | GetVarRef
            | GetVarRef0
            | GetVarRef1
            | GetVarRef2
            | GetVarRef3
            | GetVarRefCheck
    );
    let info = inst.opcode.info();
    let args = match inst.operands {
        Operands::Call(n) => u8::try_from(n).ok()?,
        _ => 0,
    };
    supported.then_some((info.n_pop.checked_add(args)?, info.n_push))
}

/// Whether moves done one by one would differ from the same moves done in
/// parallel, which happens when a move reads a slot an earlier one wrote.
fn conflicts(moves: &[(u8, Src)]) -> bool {
    moves
        .iter()
        .enumerate()
        .any(|(i, &(_, src))| moves[..i].iter().any(|&(d, _)| src == Src::Slot(d)))
}

/// Whether every copy of the key that `to_propkey2` at raw instruction `at`
/// leaves on the stack is read only as the key of `get_array_el`,
/// `get_array_el2` or `put_array_el`, or dropped. Those take an index and
/// its decimal string alike, so the key can keep its number. The search
/// follows both ways of a branch and gives up after 256 instructions.
fn key_only_indexes(raw: &[(u32, Instruction)], at: usize) -> bool {
    use Opcode::*;
    let index_of = |pc: i64| {
        u32::try_from(pc)
            .ok()
            .and_then(|pc| raw.binary_search_by_key(&pc, |&(p, _)| p).ok())
    };
    let mut budget = 256usize;
    // The stack from the object up, with `true` for a copy of the key.
    let mut work = vec![(at + 1, vec![false, true])];
    while let Some((mut i, mut stack)) = work.pop() {
        while stack.contains(&true) {
            if budget == 0 {
                return false;
            }
            budget -= 1;
            let Some(&(pc, inst)) = raw.get(i) else {
                return false;
            };
            let op = inst.opcode;
            let info = op.info();
            let args = match inst.operands {
                Operands::Call(n) => usize::from(n),
                _ => 0,
            };
            let pops = usize::from(info.n_pop) + args;
            let need = shuffle_need(op).unwrap_or(pops);
            while stack.len() < need {
                stack.insert(0, false);
            }
            let n = stack.len();
            match op {
                GetArrayEl | GetArrayEl2 => {
                    if stack[n - 2] {
                        return false;
                    }
                    stack.truncate(n - if op == GetArrayEl { 2 } else { 1 });
                    stack.push(false);
                }
                PutArrayEl => {
                    if stack[n - 3] || stack[n - 1] {
                        return false;
                    }
                    stack.truncate(n - 3);
                }
                Drop => {
                    stack.pop();
                }
                _ if shuffle_need(op).is_some() => {
                    if shuffle(&mut stack, op).is_err() {
                        return false;
                    }
                }
                IfFalse | IfFalse8 | IfTrue | IfTrue8 | Goto | Goto8 | Goto16 => {
                    if op != Goto && op != Goto8 && op != Goto16 {
                        if stack[n - 1] {
                            return false;
                        }
                        stack.pop();
                    }
                    let Some(target) = inst.branch_target(pc).and_then(index_of) else {
                        return false;
                    };
                    if matches!(op, Goto | Goto8 | Goto16) {
                        i = target;
                        continue;
                    }
                    work.push((target, stack.clone()));
                }
                // Leaving the function drops whatever is left on the stack.
                Return | ReturnUndef | ReturnAsync | Throw | TailCall | TailCallMethod => {
                    if stack[n - pops..].contains(&true) {
                        return false;
                    }
                    break;
                }
                // These read below what they pop, or take an unusual count.
                Catch | Gosub | Ret | ThrowError | CopyDataProperties | ForOfNext
                | IteratorGetValueDone | Eval | ApplyEval => return false,
                _ => {
                    if stack[n - pops..].contains(&true) || inst.branch_target(pc).is_some() {
                        return false;
                    }
                    stack.truncate(n - pops);
                    stack.extend(std::iter::repeat_n(false, usize::from(info.n_push)));
                }
            }
            i += 1;
        }
    }
    true
}

/// The fast program's read caches, by the raw instruction each serves.
fn ic_sites(raw: &[(u32, Instruction)], fast: &FastProgram) -> Vec<(u32, u16)> {
    let mut sites = Vec::new();
    for (ip, op) in fast.ops.iter().enumerate() {
        let (ic, field) = match *op {
            FastOp::GetField(ic)
            | FastOp::GetField2(ic)
            | FastOp::GetField2CallMethod0(ic)
            | FastOp::GetLocGetField { ic, .. }
            | FastOp::GetLocGetFieldAddLoc { ic, .. } => (ic, true),
            FastOp::GetVar(ic)
            | FastOp::GetVarUndef(ic)
            | FastOp::GetLocGetVarAddLoc { ic, .. } => (ic, false),
            _ => continue,
        };
        let (start, end) = (fast.orig_pcs[ip], fast.orig_pcs[ip + 1]);
        let first = raw.partition_point(|&(pc, _)| pc < start);
        let site = raw[first..]
            .iter()
            .take_while(|&&(pc, _)| pc < end)
            .find(|&&(_, inst)| {
                if field {
                    matches!(inst.opcode, Opcode::GetField | Opcode::GetField2)
                } else {
                    matches!(inst.opcode, Opcode::GetVar | Opcode::GetVarUndef)
                }
            });
        if let Some(&(pc, _)) = site {
            sites.push((pc, ic));
        }
    }
    sites.sort_unstable();
    sites
}

fn is_call(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        Call | Call0 | Call1 | Call2 | Call3 | CallMethod | CallConstructor
    )
}

/// Whether `inst` reads property `length`.
fn is_length(inst: Instruction) -> bool {
    matches!(inst.operands, Operands::Atom(atom) if atom.raw() == BuiltinAtom::Length as u32)
}

fn falls_through(op: Opcode) -> bool {
    !matches!(op, Opcode::Goto | Opcode::Goto8 | Opcode::Goto16)
}

/// The stack entries a shuffle reads, or `None` for another instruction.
fn shuffle_need(op: Opcode) -> Option<usize> {
    use Opcode::*;
    Some(match op {
        Dup => 1,
        Nip | Dup1 | Dup2 | Insert2 | Swap => 2,
        Nip1 | Dup3 | Insert3 | Perm3 | Rot3l | Rot3r => 3,
        Insert4 | Perm4 | Swap2 | Rot4l => 4,
        Perm5 | Rot5l => 5,
        _ => return None,
    })
}

/// Applies a stack shuffle to a model of the stack.
fn shuffle<T: Copy>(vs: &mut Vec<T>, op: Opcode) -> Lowered<()> {
    use Opcode::*;
    let need = shuffle_need(op).ok_or(Reject)?;
    let n = vs.len();
    if n < need {
        return Err(Reject);
    }
    let at = n - need;
    let s: Vec<T> = vs[at..].to_vec();
    vs.truncate(at);
    let out: Vec<T> = match op {
        Dup => vec![s[0], s[0]],
        Nip => vec![s[1]],
        Nip1 => vec![s[1], s[2]],
        Dup1 => vec![s[0], s[0], s[1]],
        Dup2 => vec![s[0], s[1], s[0], s[1]],
        Dup3 => vec![s[0], s[1], s[2], s[0], s[1], s[2]],
        Insert2 => vec![s[1], s[0], s[1]],
        Insert3 => vec![s[2], s[0], s[1], s[2]],
        Insert4 => vec![s[3], s[0], s[1], s[2], s[3]],
        Perm3 => vec![s[1], s[0], s[2]],
        Perm4 => vec![s[2], s[0], s[1], s[3]],
        Perm5 => vec![s[3], s[0], s[1], s[2], s[4]],
        Swap => vec![s[1], s[0]],
        Swap2 => vec![s[2], s[3], s[0], s[1]],
        Rot3l => vec![s[1], s[2], s[0]],
        Rot3r => vec![s[2], s[0], s[1]],
        Rot4l => vec![s[1], s[2], s[3], s[0]],
        _ => vec![s[1], s[2], s[3], s[4], s[0]],
    };
    vs.extend(out);
    Ok(())
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;
