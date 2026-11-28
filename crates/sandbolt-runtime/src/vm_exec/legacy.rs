use sandbolt_bytecode::FunctionKind;

use crate::object::ObjectData;
use crate::root::{ExecCtx, Handle};
use crate::value::{JsResult, Value};
use crate::vm::CompiledFunc;

use super::{NativeForward, bindings, compiled};

pub(super) fn eligible(code: &CompiledFunc) -> bool {
    !code.is_entry && !code.strict && code.kind == FunctionKind::Normal && code.flags.has_prototype
}

fn innermost_activation(ctx: &mut ExecCtx<'_, '_>, receiver: Value) -> JsResult<Option<usize>> {
    if let Some(id) = receiver.as_object()
        && let ObjectData::BytecodeFunction(data) = &ctx.heap().object(id).data
        && data.realm == ctx.realm_id()
        && let Some(code) = &ctx.heap().bytecode.get(data.code).unwrap().compiled
        && eligible(code)
    {
        return Ok(ctx
            .runtime
            .vm
            .frames
            .iter()
            .rposition(|frame| frame.callee == id));
    }
    Err(ctx.throw_type_error("access to caller or arguments is restricted"))
}

pub(crate) fn arguments<'s>(ctx: &mut ExecCtx<'_, 's>, receiver: Handle<'s>) -> JsResult<Value> {
    let Some(index) = innermost_activation(ctx, ctx.get(receiver))? else {
        return Ok(Value::NULL);
    };
    let frame = ctx.runtime.vm.frames[index];
    let code = frame.code.unwrap();
    let simple = compiled(ctx, code).flags.has_simple_parameter_list;
    let kind = if simple {
        bindings::ArgumentsKind::Snapshot
    } else {
        bindings::ArgumentsKind::Unmapped
    };
    bindings::arguments(ctx, frame, code, kind)
}

pub(crate) fn caller<'s>(ctx: &mut ExecCtx<'_, 's>, receiver: Handle<'s>) -> JsResult<Value> {
    let Some(index) = innermost_activation(ctx, ctx.get(receiver))? else {
        return Ok(Value::NULL);
    };
    for frame in ctx.runtime.vm.frames[..index].iter().rev() {
        let Some(code) = frame.code else {
            // The call and apply helpers forward calls without keeping a caller frame.
            if let ObjectData::NativeFunction(native) = &ctx.heap().object(frame.callee).data
                && NativeForward::from_id(native.function.0).is_some()
            {
                continue;
            }
            break;
        };
        let Some(code) = ctx.heap().bytecode.get(code).unwrap().compiled.as_ref() else {
            break;
        };
        // Direct eval runs on behalf of the activation that entered it.
        if code.is_entry && code.eval.as_ref().is_some_and(|env| env.special.is_some()) {
            continue;
        }
        if code.is_entry
            || frame.realm != ctx.realm_id()
            || code.kind != FunctionKind::Normal
            || code.strict_at(frame.last_pc)
        {
            break;
        }
        return Ok(Value::object(frame.callee));
    }
    Ok(Value::NULL)
}
