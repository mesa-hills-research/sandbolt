use std::time::Duration;

use super::*;
use crate::builtins::promise_json_extras::new_promise_capability;
use crate::object::{SharedBufferBacking, WaitResult};
use crate::realm::PendingAsyncWait;

const ADD: u16 = 0;
const AND: u16 = 1;
const COMPARE: u16 = 2;
const EXCHANGE: u16 = 3;
const LOCK_FREE: u16 = 4;
const LOAD: u16 = 5;
const NOTIFY: u16 = 6;
const OR: u16 = 7;
const PAUSE: u16 = 8;
const STORE: u16 = 9;
const SUB: u16 = 10;
const WAIT: u16 = 11;
const XOR: u16 = 12;
const WAIT_ASYNC: u16 = 13;

pub(crate) fn create(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let atomics = family::new_namespace(ctx, family::ATOMICS)?;
    tag(ctx, atomics, "Atomics")?;
    methods(
        ctx,
        atomics,
        ATOMIC_START,
        &[
            ("add", 3),
            ("and", 3),
            ("compareExchange", 4),
            ("exchange", 3),
            ("isLockFree", 1),
            ("load", 2),
            ("notify", 3),
            ("or", 3),
            ("pause", 0),
            ("store", 3),
            ("sub", 3),
            ("wait", 4),
            ("xor", 3),
            ("waitAsync", 4),
        ],
    )
}

pub(super) fn dispatch<'s>(op: u16, ctx: &mut ExecCtx<'_, 's>, args: Args<'s>) -> JsResult<Value> {
    let first = item(ctx, args, 0)?;
    if op == PAUSE {
        let n = ctx.get(first);
        if n != Value::UNDEFINED
            && !n
                .as_number()
                .is_some_and(|n| n.is_finite() && n.fract() == 0.0)
        {
            return Err(ctx.throw_type_error("Expected an integral number"));
        }
        std::hint::spin_loop();
        return Ok(Value::UNDEFINED);
    }
    if op == LOCK_FREE {
        return Ok(Value::bool(matches!(
            convert::to_number(ctx, first)?,
            1.0 | 2.0 | 4.0 | 8.0
        )));
    }
    let obj = ctx.object_id(first)?;
    let (view, initial_len) = typed::validate(ctx, obj)?;
    let waiting = matches!(op, WAIT | WAIT_ASYNC);
    if !waiting && !matches!(op, LOAD | NOTIFY) {
        buffer::require_mutable(ctx, view.buffer)?;
    }
    let waitable = waiting || op == NOTIFY;
    use TypedArrayKind::*;
    if (waitable && !matches!(view.kind, Int32 | BigInt64))
        || matches!(view.kind, Uint8Clamped | Float16 | Float32 | Float64)
    {
        return Err(ctx.throw_type_error("Expected an integer TypedArray"));
    }
    let shared = buffer::shared(ctx.heap(), view.buffer).cloned();
    if waiting && shared.is_none() {
        return Err(ctx.throw_type_error(if op == WAIT_ASYNC {
            "Atomics.waitAsync requires a SharedArrayBuffer"
        } else {
            "Atomics.wait requires a SharedArrayBuffer"
        }));
    }
    let index = item(ctx, args, 1)?;
    let index = index_arg(ctx, index)?;
    if index >= initial_len {
        return Err(ctx.throw_range_error("Atomic index is out of bounds"));
    }
    let size = view.kind.size();
    let offset = view.byte_offset + size * index;
    if op == NOTIFY {
        let count = item(ctx, args, 2)?;
        let count = if ctx.get(count) == Value::UNDEFINED {
            usize::MAX
        } else {
            convert::to_integer_or_infinity(ctx, count)? as usize
        };
        return Ok(number(
            shared.map_or(0, |backing| backing.notify(offset, count)),
        ));
    }
    let mut stored = Value::UNDEFINED;
    let bits = if op == LOAD {
        0
    } else {
        let value = item(ctx, args, 2)?;
        if op == STORE {
            if view.kind.is_bigint() {
                stored = elements::to_bigint(ctx, value)?;
                elements::bigint_bits(ctx.heap(), stored)
            } else {
                let n = convert::to_integer_or_infinity(ctx, value)?;
                stored = Value::number(n);
                elements::number_bits(view.kind, n)
            }
        } else {
            elements::encode(ctx, view.kind, value)?
        }
    };
    if waiting {
        let timeout = item(ctx, args, 3)?;
        let timeout = convert::to_number(ctx, timeout)?;
        let timeout = if timeout.is_nan() {
            None
        } else {
            Duration::try_from_secs_f64(timeout.max(0.0) / 1000.0).ok()
        };
        if op == WAIT && !ctx.can_block() {
            return Err(ctx.throw_type_error("This agent cannot block"));
        }
        let backing = shared.unwrap();
        if op == WAIT_ASYNC {
            return wait_async(ctx, view, &backing, offset, bits, timeout);
        }
        let ledger = ctx.heap().ledger.clone();
        let status = backing
            .wait(&ledger, offset, size, bits, timeout, |read_time| {
                ctx.check_interrupt().ok()?;
                if read_time {
                    ctx.runtime.vm.engine_time().ok()
                } else {
                    Some(Duration::ZERO)
                }
            })
            .map_err(|_| ctx.throw_oom())?;
        let result = status.text().ok_or(crate::Abrupt::Interrupted)?;
        return ctx.new_string(result).map(|s| ctx.get(s));
    }
    let replacement = if op == COMPARE {
        let replacement = item(ctx, args, 3)?;
        elements::encode(ctx, view.kind, replacement)?
    } else {
        0
    };
    // Coercion can detach or shrink the buffer. An out-of-bounds view
    // throws before we check whether the element still fits.
    let (_, len) = typed::validate(ctx, obj)?;
    if index >= len {
        return Err(ctx.throw_range_error("Atomic index is out of bounds"));
    }
    let update = |old: u64| match op {
        ADD => Some(old.wrapping_add(bits)),
        AND => Some(old & bits),
        COMPARE if old == bits => Some(replacement),
        COMPARE | LOAD => None,
        EXCHANGE | STORE => Some(bits),
        OR => Some(old | bits),
        SUB => Some(old.wrapping_sub(bits)),
        XOR => Some(old ^ bits),
        _ => unreachable!(),
    };
    let old = if let Some(backing) = shared {
        backing.update_word(offset, size, update)
    } else {
        let old = typed::raw(ctx.heap(), view, index);
        if let Some(bits) = update(old) {
            typed::write_raw(ctx, view, index, bits);
        }
        old
    };
    if op == STORE {
        Ok(stored)
    } else {
        elements::decode(ctx, view.kind, old)
    }
}

fn wait_async<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    view: TypedArrayData,
    backing: &Arc<SharedBufferBacking>,
    offset: usize,
    bits: u64,
    timeout: Option<Duration>,
) -> JsResult<Value> {
    // The deadline is in this engine's time, which only it reads.
    let deadline = match timeout {
        Some(delay) if !delay.is_zero() => ctx.runtime.vm.engine_time()?.checked_add(delay),
        _ => None,
    };
    let wait = ctx.allocate(|rt| {
        backing.wait_async(
            &rt.heap.ledger,
            offset,
            view.kind.size(),
            bits,
            timeout,
            deadline,
        )
    })?;
    let (asynchronous, value, pending) = match wait {
        Ok(wait) => {
            let constructor = ctx.intrinsic(family::PROMISE_CTOR)?;
            let constructor = ctx.root(Value::object(constructor))?;
            let capability = new_promise_capability(ctx, constructor)?;
            let pending = PendingAsyncWait {
                wait,
                realm: ctx.realm_id(),
                buffer: view.buffer,
                resolve: ctx.get(capability.resolve),
            };
            (true, capability.promise, Some(pending))
        }
        Err(status @ (WaitResult::NotEqual | WaitResult::TimedOut)) => {
            (false, ctx.new_string(status.text().unwrap())?, None)
        }
        Err(_) => unreachable!(),
    };
    let result = ctx.new_object()?;
    put(
        ctx,
        result,
        "async",
        Value::bool(asynchronous),
        PropFlags::DEFAULT_DATA,
    )?;
    put(
        ctx,
        result,
        "value",
        ctx.get(value),
        PropFlags::DEFAULT_DATA,
    )?;
    if let Some(pending) = pending {
        ctx.allocate(|rt| rt.async_waits.try_reserve(&rt.heap.ledger, 1))?;
        ctx.runtime.async_waits.push_reserved(pending);
    }
    Ok(ctx.get(result))
}
