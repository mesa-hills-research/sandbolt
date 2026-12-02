use sandbolt_bytecode::{
    BuiltinAtom, FunctionBytecode, FunctionKind, Instruction, Opcode, Operands, UnitAtom,
};

use crate::atom::{KeyKind, PropKey};
use crate::heap::Heap;
use crate::object::{ObjectData, ObjectFlags};
use crate::root::ExecCtx;
use crate::shape::PropFlags;
use crate::symbol::WellKnown;
use crate::value::{BcId, JsResult, ObjId, Value};
use crate::vm::CallFrame;

use super::{NativeForward, compiled, compiled_key, well_known};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ForwardArguments {
    target: UnitAtom,
    arguments_pc: u8,
    call_pc: u8,
}

impl ForwardArguments {
    /// The atom of the method the wrapper forwards to.
    #[cfg(feature = "ctor-templates")]
    pub(super) fn target(&self) -> UnitAtom {
        self.target
    }
}

fn take(code: &mut &[u8]) -> Option<Instruction> {
    let op = Instruction::decode(code, 0).ok()?;
    *code = code.get(usize::from(op.opcode.info().size)..)?;
    Some(op)
}

fn expect(code: &mut &[u8], opcode: Opcode, operands: Operands) -> Option<()> {
    (take(code)? == Instruction { opcode, operands }).then_some(())
}

pub(super) fn recognize(f: &FunctionBytecode) -> Option<ForwardArguments> {
    use Opcode::*;
    use Operands::{Atom, Call, Local, None as NoOperands, Unsigned};

    // Every instruction is accounted for. In particular, nothing can expose or
    // rebind arguments between its initializer and the call.
    if f.arg_count != 0
        || f.var_count != 4
        || f.strict
        || !f.flags.has_simple_parameter_list
        || !f.flags.has_prototype
        || f.kind.unwrap_or_default() != FunctionKind::Normal
        || f.var_ref_count != 0
        || !f.closure_vars.is_empty()
        || !f.exception_handlers.is_empty()
    {
        return None;
    }
    let mut code = f.code.as_slice();
    expect(&mut code, PushThis, NoOperands)?;
    expect(&mut code, PutLoc0, Local(0))?;
    for (selector, put, slot) in [(3, PutLoc1, 1), (2, PutLoc2, 2)] {
        if Instruction::decode(code, 0).ok()?.operands == Unsigned(selector) {
            expect(&mut code, SpecialObject, Unsigned(selector))?;
            expect(&mut code, put, Local(slot))?;
        }
    }
    let arguments_pc = u8::try_from(f.code.len() - code.len()).ok()?;
    expect(&mut code, SpecialObject, Unsigned(1))?;
    expect(&mut code, PutLoc3, Local(3))?;
    expect(&mut code, GetLoc0, Local(0))?;
    let Instruction {
        opcode: GetField,
        operands: Atom(target),
    } = take(&mut code)?
    else {
        return None;
    };
    expect(&mut code, Dup, NoOperands)?;
    expect(&mut code, GetField, Atom(BuiltinAtom::Apply.id()))?;
    expect(&mut code, GetLoc0, Local(0))?;
    expect(&mut code, GetLoc3, Local(3))?;
    let call_pc = u8::try_from(f.code.len() - code.len()).ok()?;
    expect(&mut code, CallMethod, Call(2))?;
    expect(&mut code, Drop, NoOperands)?;
    expect(&mut code, Undefined, NoOperands)?;
    expect(&mut code, Return, NoOperands)?;
    code.is_empty().then_some(ForwardArguments {
        target,
        arguments_pc,
        call_pc,
    })
}

fn data_property(
    heap: &Heap,
    mut object: ObjId,
    key: PropKey,
    max_hops: usize,
) -> Option<(ObjId, Value)> {
    for _ in 0..=max_hops {
        let obj = heap.object(object);
        // The only exotic receiver admitted is the array prototype for its
        // symbol-keyed iterator. Its indexed storage cannot shadow that key.
        let array_symbol =
            matches!(obj.data, ObjectData::Array(_)) && matches!(key.decode(), KeyKind::Symbol(_));
        let ordinary = !obj.flags.contains(ObjectFlags::IS_EXOTIC)
            && matches!(
                obj.data,
                ObjectData::Ordinary { .. }
                    | ObjectData::OrdinarySpilled(_)
                    | ObjectData::BytecodeFunction(_)
                    | ObjectData::NativeFunction(_)
            );
        if !ordinary && !array_symbol {
            return None;
        }
        let shape = heap.shape(obj.shape);
        if let Some((slot, flags)) = shape.find(key) {
            let value = obj.props()[slot];
            return (!flags.contains(PropFlags::ACCESSOR) && !value.is_auto_native())
                .then_some((object, value));
        }
        object = shape.proto?;
    }
    None
}

#[inline(never)]
fn select(
    ctx: &ExecCtx<'_, '_>,
    frame: &CallFrame,
    code: BcId,
    proof: ForwardArguments,
) -> Option<(ObjId, ObjId)> {
    let heap = ctx.heap();
    let realm = heap.realm(frame.realm);

    // This read comes before the first body instruction, even if apply was
    // replaced. Fall back for a getter or a lazy property that needs resolving.
    data_property(
        heap,
        realm.array_proto,
        well_known(ctx, WellKnown::Iterator),
        0,
    )?;

    let var_base = frame.base as usize + 2 + frame.arg_slots as usize;
    let receiver = ctx.runtime.vm.stack[var_base].as_object()?;
    if !heap.object(receiver).data.is_ordinary() {
        return None;
    }
    let key = compiled_key(heap, compiled(ctx, code), proof.target);
    let target = data_property(heap, receiver, key, 2)?.1.as_object()?;
    let ObjectData::BytecodeFunction(function) = &heap.object(target).data else {
        return None;
    };
    if function.realm != frame.realm || function.is_class_constructor {
        return None;
    }
    let apply_key = PropKey::atom(crate::atom::Atom(BuiltinAtom::Apply as u32));
    let (holder, apply) = data_property(heap, target, apply_key, 1)?;
    if holder != realm.function_proto {
        return None;
    }
    let ObjectData::NativeFunction(native) = &heap.object(apply.as_object()?).data else {
        return None;
    };
    (native.realm == frame.realm
        && matches!(
            NativeForward::from_id(native.function.0),
            Some(NativeForward::Apply)
        ))
    .then_some((target, receiver))
}

pub(super) fn try_call(
    ctx: &mut ExecCtx<'_, '_>,
    frame: &CallFrame,
    code: BcId,
    index: usize,
) -> JsResult<bool> {
    let function = compiled(ctx, code);
    let Some(proof) = function.forward_arguments else {
        return Ok(false);
    };
    if frame.pc != u32::from(proof.arguments_pc)
        || function.eval.is_some()
        || ctx.runtime.vm.reentry_depth != 0
        || ctx.runtime.vm.interrupts.active()
        || ctx.heap().ledger.failpoint_armed()
        || frame.arg_count > 8
    {
        return Ok(false);
    }
    let Some((target, receiver)) = select(ctx, frame, code, proof) else {
        return Ok(false);
    };
    let entered = crate::ops::call::enter_forwarded_arguments(
        ctx,
        frame,
        index,
        target,
        receiver,
        u32::from(proof.call_pc),
    )?;
    #[cfg(test)]
    if entered {
        HITS.set(HITS.get() + 1);
    }
    Ok(entered)
}

#[cfg(test)]
thread_local! {
    pub(super) static HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn recognize_requires_an_unexposed_arguments_binding() {
    use sandbolt_syntax::{ParseOptions, SourceText};

    let accepts = |text| {
        let source = SourceText::from_utf8("wrapper.js", text);
        let image = sandbolt_compiler::compile_source(&source, ParseOptions::default()).unwrap();
        recognize(&image.functions[1]).is_some()
    };
    assert!(accepts(
        "(function () { this.method.apply(this, arguments); })"
    ));
    for text in [
        "(function (a) { this.method.apply(this, arguments); })",
        "(function () { return this.method.apply(this, arguments); })",
        "(function () { (function () { return arguments; })(); this.method.apply(this, arguments); })",
        "(function () { (() => arguments)(); this.method.apply(this, arguments); })",
        "(function () { eval('arguments'); this.method.apply(this, arguments); })",
        "(function () { arguments = []; this.method.apply(this, arguments); })",
    ] {
        assert!(!accepts(text), "{text}");
    }
}
