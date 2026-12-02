//! Fixed-layout construction: constructors whose whole effect is to store
//! fields on `this`, recognized in their verified bytecode, so a `new` site
//! can build the finished object in one step (`templates`).
//!
//! A recognized body is `if (!arg) arg = n;` statements for distinct
//! arguments, then a run of `this.key = rhs` stores with distinct named keys,
//! then `return undefined`. A right-hand side is an argument, `arg ? arg : n`,
//! an integer, or at most once `new A.B.C(args)` with such arguments, where
//! `A` is a global name. Only that `new` can call anything, and the template
//! builds it only where it would itself be built from a template.

// Builds without the templates use only the test counters.
#![cfg_attr(not(feature = "ctor-templates"), allow(dead_code))]

use sandbolt_bytecode::{FunctionKind, Instruction, Opcode, Operands, UnitAtom};

use crate::vm::CompiledFunc;

#[cfg(feature = "ctor-templates")]
pub(crate) mod templates;
#[cfg(feature = "ctor-templates")]
pub(crate) use templates::Site;

#[cfg(all(test, feature = "ctor-templates"))]
thread_local! {
    pub(crate) static SKIP_TEMPLATES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Adds made by the add cache across a second prototype, and fills that
    /// shadow an inherited property.
    pub(crate) static CONTROL_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Objects built at a `new` site without entering the constructor.
    pub(crate) static TEMPLATE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Of those, objects whose field was itself built from a template.
    pub(crate) static NESTED_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Template fills tried.
    pub(crate) static FILLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Template objects built after a collection.
    pub(crate) static COLD_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn bump(counter: &'static std::thread::LocalKey<std::cell::Cell<usize>>) {
    counter.with(|c| c.set(c.get() + 1));
}

/// The most fields one template stores.
pub(crate) const MAX_FIELDS: usize = 8;
/// The most arguments a nested `new` passes.
pub(crate) const MAX_NESTED_ARGS: usize = 4;
/// The most property reads after the global name in a nested `new`'s callee.
pub(crate) const MAX_CALLEE_READS: usize = 2;
/// The longest body the recognizer reads.
const MAX_BODY: usize = 128;

/// Where a field's value comes from. Arguments past the actual count read as
/// `undefined`, as the frame's padded formals do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Source {
    Arg(u16),
    /// `arg ? arg : n`, by the engine's ToBoolean, which calls nothing.
    TruthyOr(u16, i32),
    Int(i32),
    /// The object the body's nested `new` builds.
    Nested,
}

/// A nested `new A.B.C(args)`: the global name, the property reads after it,
/// and the arguments.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NestedNew {
    pub global: UnitAtom,
    pub reads: [UnitAtom; MAX_CALLEE_READS],
    pub read_count: u8,
    pub args: [Source; MAX_NESTED_ARGS],
    pub argc: u8,
}

/// A recognized body: its fields in order, and its nested `new`, if any.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Body {
    pub keys: [UnitAtom; MAX_FIELDS],
    pub sources: [Source; MAX_FIELDS],
    pub len: u8,
    pub nested: Option<NestedNew>,
}

impl Body {
    pub(crate) fn keys(&self) -> &[UnitAtom] {
        &self.keys[..usize::from(self.len)]
    }

    #[cfg(test)]
    pub(crate) fn sources(&self) -> &[Source] {
        &self.sources[..usize::from(self.len)]
    }
}

fn get_loc(inst: Instruction) -> Option<u16> {
    use Opcode::*;
    match inst {
        Instruction {
            opcode: GetLoc | GetLoc8 | GetLoc0 | GetLoc1 | GetLoc2 | GetLoc3,
            operands: Operands::Local(n),
        } => Some(n),
        _ => None,
    }
}

fn put_loc(inst: Instruction) -> Option<u16> {
    use Opcode::*;
    match inst {
        Instruction {
            opcode: PutLoc | PutLoc8 | PutLoc0 | PutLoc1 | PutLoc2 | PutLoc3,
            operands: Operands::Local(n),
        } => Some(n),
        _ => None,
    }
}

fn get_arg(inst: Instruction) -> Option<u16> {
    use Opcode::*;
    match inst {
        Instruction {
            opcode: GetArg | GetArg0 | GetArg1 | GetArg2 | GetArg3,
            operands: Operands::Argument(n),
        } => Some(n),
        _ => None,
    }
}

fn put_arg(inst: Instruction) -> Option<u16> {
    use Opcode::*;
    match inst {
        Instruction {
            opcode: PutArg | PutArg0 | PutArg1 | PutArg2 | PutArg3,
            operands: Operands::Argument(n),
        } => Some(n),
        _ => None,
    }
}

fn push_int(inst: Instruction) -> Option<i32> {
    use Opcode::*;
    match inst {
        Instruction {
            opcode:
                PushI32 | PushI16 | PushI8 | PushMinus1 | Push0 | Push1 | Push2 | Push3 | Push4 | Push5
                | Push6 | Push7,
            operands: Operands::Signed(n),
        } => Some(n),
        _ => None,
    }
}

fn atom_operand(inst: Instruction, opcode: Opcode) -> Option<UnitAtom> {
    match inst {
        Instruction {
            opcode: op,
            operands: Operands::Atom(atom),
        } if op == opcode => Some(atom),
        _ => None,
    }
}

/// The local that holds `this`: the body starts `push_this; put_loc n`, and
/// nothing else references that local except plain reads.
fn this_local(raw: &[(u32, Instruction)]) -> Option<u16> {
    if raw.first()?.1.opcode != Opcode::PushThis {
        return None;
    }
    let local = put_loc(raw.get(1)?.1)?;
    let other_use = raw[2..].iter().any(|&(_, inst)| {
        let uses = match inst.operands {
            Operands::Local(n) => n == local,
            Operands::Locals(a, b) => a == local || b == local,
            Operands::AtomU16(_, n) => n == local,
            _ => false,
        };
        uses && get_loc(inst).is_none()
    });
    (!other_use).then_some(local)
}

/// A plain argument source at `raw[i]`: an argument or an integer.
fn plain_source(raw: &[(u32, Instruction)], i: usize) -> Option<Source> {
    let inst = raw.get(i)?.1;
    get_arg(inst)
        .map(Source::Arg)
        .or_else(|| push_int(inst).map(Source::Int))
}

/// Parses one `this.key = rhs` store at `raw[i]`, returning its key, its
/// source, its nested `new` if it has one, and the index after it.
fn store(
    raw: &[(u32, Instruction)],
    i: usize,
    this: u16,
) -> Option<(UnitAtom, Source, Option<NestedNew>, usize)> {
    use Opcode::*;
    let at = |k: usize| raw.get(i + k).map(|&(_, inst)| inst);
    let pc = |k: usize| raw.get(i + k).map(|&(pc, _)| i64::from(pc));
    if get_loc(at(0)?)? != this {
        return None;
    }
    let mut nested = None;
    let (source, tail) = if let Some(n) = get_arg(at(1)?) {
        let branch = at(2)?;
        if matches!(branch.opcode, IfFalse | IfFalse8) {
            // arg ? arg : n
            let skip = branch.branch_target(pc(2)? as u32)?;
            let join = at(4)?.branch_target(pc(4)? as u32)?;
            let default = push_int(at(5)?)?;
            if get_arg(at(3)?)? != n
                || !matches!(at(4)?.opcode, Goto | Goto8)
                || skip != pc(5)?
                || join != pc(6)?
            {
                return None;
            }
            (Source::TruthyOr(n, default), 6)
        } else {
            (Source::Arg(n), 2)
        }
    } else if let Some(global) = atom_operand(at(1)?, GetVar) {
        // new A.B.C(args): get_var, get_field*, dup, args, call_constructor
        let mut spec = NestedNew {
            global,
            reads: [UnitAtom(0); MAX_CALLEE_READS],
            read_count: 0,
            args: [Source::Int(0); MAX_NESTED_ARGS],
            argc: 0,
        };
        let mut k = 2;
        while let Some(atom) = atom_operand(at(k)?, GetField) {
            *spec.reads.get_mut(usize::from(spec.read_count))? = atom;
            spec.read_count += 1;
            k += 1;
        }
        if at(k)?.opcode != Dup {
            return None;
        }
        k += 1;
        while let Some(source) = plain_source(raw, i + k) {
            *spec.args.get_mut(usize::from(spec.argc))? = source;
            spec.argc += 1;
            k += 1;
        }
        let Instruction {
            opcode: CallConstructor,
            operands: Operands::Call(argc),
        } = at(k)?
        else {
            return None;
        };
        if argc != u16::from(spec.argc) {
            return None;
        }
        nested = Some(spec);
        (Source::Nested, k + 1)
    } else {
        (Source::Int(push_int(at(1)?)?), 2)
    };
    let key = atom_operand(at(tail + 1)?, PutField)?;
    (at(tail)?.opcode == Insert2 && at(tail + 2)?.opcode == Drop).then_some((
        key,
        source,
        nested,
        i + tail + 3,
    ))
}

/// Recognizes a constructor's or initializer's body.
pub(crate) fn recognize(function: &CompiledFunc) -> Option<Body> {
    use Opcode::*;
    if function.kind != FunctionKind::Normal
        || function.needs_arguments
        || function.needs_captures
        || function.eval.is_some()
        || !function.handlers.is_empty()
        || !function.hoisted.is_empty()
        || function.class_field_context
    {
        return None;
    }
    let code = &function.code[..];
    let first = Instruction::decode(code, 0).ok()?;
    let mut raw = [(0u32, first); MAX_BODY];
    let mut len = 0;
    let mut pc = 0usize;
    while pc < code.len() {
        let inst = Instruction::decode(code, pc).ok()?;
        *raw.get_mut(len)? = (pc as u32, inst);
        len += 1;
        pc += usize::from(inst.opcode.info().size);
    }
    let raw = &raw[..len];
    let this = this_local(raw)?;
    // if (!arg) arg = n;  is  get_arg, lnot, if_false L, n, dup, put_arg, drop, goto L, L:
    let mut defaults: [Option<i32>; 256] = [None; 256];
    let mut i = 2;
    while let Some(n) = raw.get(i).and_then(|&(_, inst)| get_arg(inst)) {
        let at = |k: usize| raw.get(i + k).map(|&(_, inst)| inst);
        let pc = |k: usize| raw.get(i + k).map(|&(pc, _)| pc);
        let target = |k: usize| at(k)?.branch_target(pc(k)?);
        let normalizes = at(1).is_some_and(|inst| inst.opcode == Lnot)
            && at(2).is_some_and(|inst| matches!(inst.opcode, IfFalse | IfFalse8))
            && at(4).is_some_and(|inst| inst.opcode == Dup)
            && at(5).and_then(put_arg) == Some(n)
            && at(6).is_some_and(|inst| inst.opcode == Drop)
            && at(7).is_some_and(|inst| matches!(inst.opcode, Goto | Goto8))
            && pc(8).is_some()
            && target(2) == pc(8).map(i64::from)
            && target(7) == pc(8).map(i64::from);
        let value = at(3).and_then(push_int);
        let slot = defaults.get_mut(usize::from(n))?;
        if !normalizes || value.is_none() || slot.is_some() {
            break;
        }
        *slot = value;
        i += 8;
    }
    // Every instruction is accounted for, so the only jumps are the
    // statements' and the stores' own.
    let mut body = Body {
        keys: [UnitAtom(0); MAX_FIELDS],
        sources: [Source::Int(0); MAX_FIELDS],
        len: 0,
        nested: None,
    };
    while let Some((key, source, nested, next)) = store(raw, i, this) {
        let len = usize::from(body.len);
        if len == MAX_FIELDS
            || body.keys().contains(&key)
            || (nested.is_some() && body.nested.is_some())
        {
            return None;
        }
        body.keys[len] = key;
        body.sources[len] = source;
        body.len += 1;
        body.nested = body.nested.or(nested);
        i = next;
    }
    match raw[i..] {
        [(_, a), (_, b)] if body.len > 0 && a.opcode == Undefined && b.opcode == Return => {}
        [(_, a)] if body.len > 0 && a.opcode == ReturnUndef => {}
        _ => return None,
    }
    let default = |n: u16| defaults.get(usize::from(n)).copied().flatten();
    let resolve = |source: Source| match source {
        Source::Arg(n) => Some(default(n).map_or(Source::Arg(n), |d| Source::TruthyOr(n, d))),
        Source::TruthyOr(n, d) => default(n).is_none().then_some(Source::TruthyOr(n, d)),
        other => Some(other),
    };
    for source in body.sources.iter_mut().take(usize::from(body.len)) {
        *source = resolve(*source)?;
    }
    if let Some(nested) = &mut body.nested {
        for arg in nested.args.iter_mut().take(usize::from(nested.argc)) {
            *arg = resolve(*arg)?;
        }
    }
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{EvalOptions, JsEngine};
    use crate::object::ObjectData;

    fn recognized(text: &str) -> Option<String> {
        let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
        engine
            .eval(&format!("var f = {text};"), EvalOptions::default())
            .unwrap();
        let heap = engine.runtime().heap();
        let global = heap.object(heap.realm(engine.default_realm()).global_object);
        let key = heap.atoms.find_str(&heap.strings, "f").unwrap();
        let (slot, _) = heap.shape(global.shape).find(key).unwrap();
        let ObjectData::BytecodeFunction(function) =
            &heap.object(global.props()[slot].as_object()?).data
        else {
            return None;
        };
        let code = heap.bytecode.get(function.code)?.compiled.as_ref()?;
        let body = recognize(code)?;
        Some(format!(
            "{:?} {:?}",
            body.sources(),
            body.nested.map(|n| n.argc)
        ))
    }

    #[test]
    fn recognizes_quiet_field_bodies() {
        assert_eq!(
            recognized("(function (a, b) { this.car = a; this.cdr = b; })").as_deref(),
            Some("[Arg(0), Arg(1)] None")
        );
        assert_eq!(
            recognized(
                "(function (r, g, b) { if (!r) r = 0.0; if (!g) g = 0.0; if (!b) b = 0.0; \
                 this.red = r; this.green = g; this.blue = b; })"
            )
            .as_deref(),
            Some("[TruthyOr(0, 0), TruthyOr(1, 0), TruthyOr(2, 0)] None")
        );
        assert_eq!(
            recognized("(function (x) { this.x = (x ? x : 0); this.y = 1; })").as_deref(),
            Some("[TruthyOr(0, 0), Int(1)] None")
        );
        assert_eq!(
            recognized("(function () { this.color = new A.B.Color(0, 0, 0); })").as_deref(),
            Some("[Nested] Some(3)")
        );
        for text in [
            "(function (a) { this.a = a; this.a = a; })",
            "(function (a) { this.a = f(a); })",
            "(function (a) { this.a = a; return 7; })",
            "(function (a) { this.a = arguments[0]; })",
            "(function (a) { this.a = new A(new B()); })",
            "(function () { this.a = new A(); this.b = new B(); })",
            "(function (a) { g(); this.a = a; })",
        ] {
            assert_eq!(recognized(text), None, "{text}");
        }
    }
}
