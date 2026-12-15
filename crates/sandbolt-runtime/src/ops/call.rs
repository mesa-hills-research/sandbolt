use sandbolt_bytecode::FunctionKind;

use crate::atom::Atom;
use crate::heap::Heap;
use crate::object::{ObjectData, ObjectFlags, ObjectKind};
use crate::realm::NativeFnId;
use crate::root::{Args, ExecCtx, Handle, RootScope};
use crate::value::*;
use crate::vm::{CallFrame, CompiledFunc, MiniOp, TailCall, VmState, exec};

const FINALLY: u32 = 1 << 31;

pub fn is_callable(heap: &Heap, id: ObjId) -> bool {
    match &heap.object(id).data {
        ObjectData::BytecodeFunction(_)
        | ObjectData::NativeFunction(_)
        | ObjectData::HostFunction(_)
        | ObjectData::BoundFunction(_)
        | ObjectData::WrappedFunction(_) => true,
        ObjectData::Proxy(data) => data.callable,
        _ => false,
    }
}

pub fn call<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    callee: Handle<'s>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    invoke(ctx, ctx.get(callee), ctx.get(this), args, None)
}

pub fn construct<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    callee: Handle<'s>,
    args: Args<'s>,
    new_target: Handle<'s>,
) -> JsResult<Value> {
    let id = ctx.object_id(new_target)?;
    invoke(ctx, ctx.get(callee), ctx.get(new_target), args, Some(id))
}

fn lookup_function_realm(heap: &Heap, mut id: ObjId) -> Result<Option<RealmId>, ()> {
    loop {
        match &heap.object(id).data {
            ObjectData::NativeFunction(f) => return Ok(Some(f.realm)),
            ObjectData::BytecodeFunction(f) => return Ok(Some(f.realm)),
            ObjectData::HostFunction(f) => return Ok(Some(f.realm)),
            ObjectData::WrappedFunction(f) => return Ok(Some(f.realm)),
            ObjectData::BoundFunction(f) => id = f.target,
            ObjectData::Proxy(p) => id = p.target.ok_or(())?,
            _ => return Ok(None),
        }
    }
}

pub(crate) fn function_realm(heap: &Heap, id: ObjId) -> Option<RealmId> {
    lookup_function_realm(heap, id).ok().flatten()
}

pub(crate) fn get_function_realm(ctx: &mut ExecCtx<'_, '_>, id: ObjId) -> JsResult<RealmId> {
    lookup_function_realm(ctx.heap(), id)
        .map(|realm| realm.unwrap_or(ctx.realm_id()))
        .map_err(|()| ctx.throw_type_error("Proxy is revoked"))
}

fn invoke<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    callee: Value,
    this: Value,
    args: Args<'s>,
    new_target: Option<ObjId>,
) -> JsResult<Value> {
    let depth = ctx.runtime.vm.frames.len();
    let base = ctx.runtime.vm.stack.len();
    let caller = ctx.realm;
    let reentry = usize::from(depth != 0 || ctx.runtime.vm.reentry_depth != 0);
    if depth == 0 && reentry == 0 {
        ctx.runtime.vm.thrown_frames.clear();
    }
    if !ctx
        .runtime
        .vm
        .check_budget(args.len().saturating_add(2), 1, reentry)
    {
        return Err(ctx.stack_overflow());
    }
    let outermost = ctx.runtime.vm.native_base.is_none();
    if outermost {
        ctx.runtime.vm.native_base = Some(sandbolt_syntax::stack_address());
    }
    ctx.runtime.vm.reentry_depth += reentry;
    let result = (|| {
        ctx.reserve_stack(args.len() + 2)?;
        ctx.runtime.vm.stack.push_reserved(callee);
        ctx.runtime.vm.stack.push_reserved(this);
        for index in 0..args.len() {
            let value = ctx.get(args.get(index).unwrap());
            ctx.runtime.vm.stack.push_reserved(value);
        }
        enter(ctx, base, args.len(), new_target)?;
        drive(ctx, depth)?;
        Ok(ctx.runtime.vm.stack[base])
    })();
    while ctx.runtime.vm.frames.len() > depth {
        let frame = ctx.runtime.vm.frames.pop().unwrap();
        exec::coroutines::abort_frame(ctx, frame);
    }
    ctx.runtime.vm.stack.truncate(base);
    ctx.runtime.vm.reentry_depth -= reentry;
    if outermost {
        ctx.runtime.vm.native_base = None;
    }
    ctx.realm = caller;
    result
}

#[derive(Clone, Copy)]
struct FrameLayout {
    base: usize,
    count: usize,
    arg_slots: usize,
    capture_base: usize,
    floor: usize,
    operands: usize,
}

impl FrameLayout {
    #[inline]
    fn new(base: usize, count: usize, function: Option<&CompiledFunc>) -> Self {
        let (arg_slots, locals, operands, capture_slots) = function.map_or((count, 0, 0, 0), |f| {
            let slots = count.max(f.arg_count as usize);
            let captures = if f.needs_captures || f.eval.is_some() {
                slots + f.var_count as usize
            } else {
                0
            };
            (slots, f.var_count as usize, f.stack_size as usize, captures)
        });
        let capture_base = base + 2 + arg_slots + locals;
        Self {
            base,
            count,
            arg_slots,
            capture_base,
            floor: capture_base + capture_slots,
            operands,
        }
    }

    #[inline]
    fn storage(self) -> usize {
        self.floor - (self.base + 2 + self.count)
    }

    #[inline]
    fn needed(self) -> usize {
        self.storage() + self.operands
    }

    #[inline(always)]
    fn frame(
        self,
        callee: ObjId,
        realm: RealmId,
        caller_realm: RealmId,
        code: Option<BcId>,
        new_target: Option<ObjId>,
        require_object: bool,
    ) -> CallFrame {
        CallFrame {
            callee,
            realm,
            caller_realm,
            code,
            new_target,
            pc: 0,
            base: self.base as u32,
            arg_count: self.count as u32,
            arg_slots: self.arg_slots as u32,
            capture_base: self.capture_base as u32,
            floor: self.floor as u32,
            last_pc: 0,
            fast_ip: u32::MAX,
            return_call: false,
            require_object,
            coroutine: None,
        }
    }
}

/// Where the frame `enter_call` lays out for `function` with `count`
/// arguments puts its floor, past the call's base, and how many values it
/// checks for past the arguments.
#[cfg(feature = "ctor-templates")]
pub(crate) fn frame_extent(count: usize, function: &CompiledFunc) -> (usize, usize) {
    let layout = FrameLayout::new(0, count, Some(function));
    (layout.floor, layout.needed())
}

pub(crate) struct PlainCall {
    layout: FrameLayout,
    callee: ObjId,
    realm: RealmId,
    caller: RealmId,
    code: Option<BcId>,
    builtin: Option<NativeFnId>,
    method: bool,
}

impl PlainCall {
    #[inline]
    pub(crate) fn enter(self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<Option<BcId>> {
        let vm = &mut ctx.runtime.vm;
        let base = self.layout.base;
        if self.method {
            vm.stack.swap(base, base + 1);
        } else {
            vm.stack.push_reserved(Value::UNDEFINED);
            vm.stack[base + 1..].rotate_right(1);
        }
        ctx.tick_interrupt(1)?;
        let vm = &mut ctx.runtime.vm;
        while vm.stack.len() < self.layout.floor {
            vm.stack.push_reserved(Value::UNDEFINED);
        }
        vm.frames.push_reserved_with(|| {
            self.layout
                .frame(self.callee, self.realm, self.caller, self.code, None, false)
        });
        ctx.realm = self.realm;
        if let Some(id) = self.builtin {
            finish_builtin(ctx, id, self.realm, self.caller, base, self.layout.count)?;
        }
        Ok(self.code)
    }
}

#[inline]
pub(crate) fn prepare_plain(
    heap: &Heap,
    vm: &VmState,
    caller: RealmId,
    count: usize,
    method: bool,
) -> Option<PlainCall> {
    prepare_plain_at(heap, vm, vm.stack.len(), caller, count, method)
}

#[inline]
pub(crate) fn prepare_plain_at(
    heap: &Heap,
    vm: &VmState,
    tail: usize,
    caller: RealmId,
    count: usize,
    method: bool,
) -> Option<PlainCall> {
    if vm.frames.len() == vm.frames.capacity() {
        return None;
    }
    let inserted = usize::from(!method);
    let base = tail - (count + 2 - inserted);
    let callee = vm.stack[base + usize::from(method)].as_object()?;
    let (realm, code, function, builtin) = match &heap.object(callee).data {
        ObjectData::BytecodeFunction(data) if !data.is_class_constructor => {
            let code = data.code;
            let function = heap.bytecode.get(code).unwrap().compiled.as_ref()?;
            if function.kind != FunctionKind::Normal || function.needs_arguments {
                return None;
            }
            (data.realm, Some(code), Some(function), None)
        }
        ObjectData::NativeFunction(data)
            if crate::builtins::is_builtin(data.function)
                && exec::NativeForward::from_id(data.function.0).is_none() =>
        {
            (data.realm, None, None, Some(data.function))
        }
        _ => return None,
    };
    let layout = FrameLayout::new(base, count, function);
    let needed = layout.needed() + inserted;
    // Always preserve the spare root slot required by ExecCtx::root at peak operand height.
    if vm.stack.capacity() - tail < needed + 1
        || (!method && tail + 1 >= u32::MAX as usize)
        || !vm.check_budget_at(tail, needed, 1, 0)
    {
        return None;
    }
    Some(PlainCall {
        layout,
        callee,
        realm,
        caller,
        code,
        builtin,
        method,
    })
}

pub(crate) fn enter_forwarded_arguments(
    ctx: &mut ExecCtx<'_, '_>,
    wrapper: &CallFrame,
    index: usize,
    target: ObjId,
    receiver: ObjId,
    call_pc: u32,
) -> JsResult<bool> {
    let heap = ctx.heap();
    let ObjectData::BytecodeFunction(data) = &heap.object(target).data else {
        return Ok(false);
    };
    let Some(function) = heap.bytecode.get(data.code).unwrap().compiled.as_ref() else {
        return Ok(false);
    };
    if function.kind != FunctionKind::Normal {
        return Ok(false);
    }
    let count = wrapper.arg_count as usize;
    let base = wrapper.floor as usize;
    // The original call has four operands, a callee and receiver in its
    // expanded window, and roots for the argument list and property read.
    let original_peak = base + 8 + count;
    let callee_top = base + 2 + count;
    let needed = FrameLayout::new(base, count, Some(function)).needed();
    let peak = original_peak.max(callee_top + needed);
    let vm = &mut ctx.runtime.vm;
    // Allow room for the original apply frame, argument window, and roots.
    // The shortcut also needs enough room to enter the target without growth.
    if vm.stack.len() != base
        || vm.frames.len() == vm.frames.capacity()
        || peak >= u32::MAX as usize
        || vm.stack.capacity() <= peak
        || !vm.check_budget_at(original_peak, 0, 1, 0)
        || !vm.check_budget_at(callee_top, needed, 1, 0)
    {
        return Ok(false);
    }

    vm.stack.push_reserved(Value::object(target));
    vm.stack.push_reserved(Value::object(receiver));
    let start = wrapper.base as usize + 2;
    for slot in start..start + count {
        let arg = vm.stack[slot];
        vm.stack.push_reserved(arg);
    }
    let caller = &mut vm.frames[index];
    caller.last_pc = call_pc;
    caller.pc = call_pc + u32::from(sandbolt_bytecode::Opcode::CallMethod.info().size);
    enter(ctx, base, count, None)?;
    #[cfg(feature = "ctor-counts")]
    crate::ctor_count::note(crate::ctor_count::Event::ForwardedCall);
    Ok(true)
}

pub(crate) fn enter(
    ctx: &mut ExecCtx<'_, '_>,
    base: usize,
    count: usize,
    new_target: Option<ObjId>,
) -> JsResult<()> {
    let realm = ctx.realm;
    let result = enter_call(ctx, base, count, new_target);
    ctx.realm = realm;
    result
}

/// Enters the call in tail position that replaced its caller. Errors thrown
/// on entry belong to the replaced function's realm.
fn enter_tail(ctx: &mut ExecCtx<'_, '_>, call: TailCall) -> JsResult<()> {
    ctx.realm = call.realm;
    let index = ctx.runtime.vm.frames.len();
    let result = enter_call(ctx, call.base, call.count, None);
    if result.is_err() && ctx.runtime.vm.frames.len() == index {
        ctx.runtime
            .vm
            .take_construction_result(call.base as u32, index);
    }
    result
}

fn enter_call(
    ctx: &mut ExecCtx<'_, '_>,
    base: usize,
    mut count: usize,
    mut new_target: Option<ObjId>,
) -> JsResult<()> {
    ctx.tick_interrupt(1)?;
    let mut require_object = false;
    let mut callee = ctx.runtime.vm.stack[base]
        .as_object()
        .ok_or_else(|| ctx.throw_type_error("not a function"))?;
    loop {
        if let Some(target) = new_target {
            for id in [callee, target] {
                if !ctx
                    .heap()
                    .object(id)
                    .flags
                    .contains(ObjectFlags::IS_CONSTRUCTOR)
                {
                    return Err(not_a_constructor(ctx, id));
                }
            }
        }
        let object = ctx.heap().object(callee);
        match &object.data {
            ObjectData::BoundFunction(_) => {
                // The whole chain of bound functions is unwrapped here, so each argument moves
                // once however many layers add arguments. The first walk settles the receiver
                // or new.target and counts the bound arguments.
                let mut extra = 0;
                let mut layer = callee;
                while let ObjectData::BoundFunction(bound) = &ctx.heap().object(layer).data {
                    let (target, this) = (bound.target, bound.this_value);
                    extra += bound.args.len();
                    if layer != callee
                        && let Some(new_target) = new_target
                    {
                        for id in [layer, new_target] {
                            if !ctx
                                .heap()
                                .object(id)
                                .flags
                                .contains(ObjectFlags::IS_CONSTRUCTOR)
                            {
                                return Err(not_a_constructor(ctx, id));
                            }
                        }
                    }
                    let stack = &mut ctx.runtime.vm.stack;
                    if new_target.is_none() {
                        stack[base + 1] = this;
                    }
                    if new_target == Some(layer) {
                        new_target = Some(target);
                        stack[base + 1] = Value::object(target);
                    }
                    layer = target;
                    ctx.tick_interrupt(1)?;
                }
                // The second walk puts the innermost layer's arguments first, ahead of the
                // arguments of the call.
                ctx.reserve_stack(extra)?;
                let stack = &mut ctx.runtime.vm.stack;
                let args = base + 2;
                let len = stack.len();
                for _ in 0..extra {
                    stack.push_reserved(Value::UNDEFINED);
                }
                stack.copy_within(args..len, args + extra);
                let mut end = args + extra;
                let mut outer = callee;
                while let ObjectData::BoundFunction(bound) = &ctx.runtime.heap.object(outer).data {
                    stack[end - bound.args.len()..end].copy_from_slice(&bound.args);
                    end -= bound.args.len();
                    outer = bound.target;
                }
                callee = layer;
                stack[base] = Value::object(layer);
                count += extra;
            }
            ObjectData::Proxy(proxy) => {
                if !proxy.callable && new_target.is_none() {
                    return Err(ctx.throw_type_error("not a function"));
                }
                let (target, handler) = super::property::proxy_parts(ctx, callee)?;
                if let Some(trap) = proxy_call(ctx, base, count, target, handler, new_target)? {
                    require_object |= new_target.is_some();
                    new_target = None;
                    callee = trap;
                    count = ctx.runtime.vm.stack.len() - base - 2;
                } else {
                    callee = target;
                    ctx.runtime.vm.stack[base] = Value::object(target);
                }
            }
            ObjectData::NativeFunction(native) if new_target.is_none() => {
                let Some(forward) = exec::NativeForward::from_id(native.function.0) else {
                    break;
                };
                let realm = native.realm;
                if !ctx.runtime.vm.check_budget(0, 1, 0) {
                    return Err(ctx.stack_overflow());
                }
                push_forwarding_frame(ctx, callee, realm, base)?;
                ctx.realm = realm;
                (count, new_target) = exec::transform_native_call(ctx, forward, base, count)?;
                callee = ctx.runtime.vm.stack[base]
                    .as_object()
                    .ok_or_else(|| ctx.throw_type_error("not a function"))?;
                // Validation and argument getters run in the builtin's frame.
                // The forwarded call replaces it, except for Reflect.construct.
                if !matches!(forward, exec::NativeForward::ReflectConstruct) {
                    ctx.runtime.vm.frames.pop();
                }
                ctx.check_interrupt()?;
            }
            ObjectData::BytecodeFunction(_)
            | ObjectData::NativeFunction(_)
            | ObjectData::HostFunction(_)
            | ObjectData::WrappedFunction(_) => break,
            _ => return Err(ctx.throw_type_error("not a function")),
        }
    }
    let (realm, code, preallocate) = match &ctx.heap().object(callee).data {
        ObjectData::NativeFunction(f) => (f.realm, None, !crate::builtins::is_builtin(f.function)),
        ObjectData::WrappedFunction(f) => (f.realm, None, false),
        ObjectData::BytecodeFunction(f) => {
            if f.is_class_constructor && new_target.is_none() {
                let realm = f.realm;
                return Err(ctx.with_realm(realm, |ctx| {
                    ctx.throw_type_error("class constructors must be invoked with 'new'")
                }));
            }
            (f.realm, Some(f.code), !f.is_derived_constructor)
        }
        // A host constructor makes its own instance.
        ObjectData::HostFunction(f) => (f.realm, None, false),
        _ => unreachable!(),
    };
    let compiled = code.and_then(|id| ctx.heap().bytecode.get(id).unwrap().compiled.as_ref());
    let layout = FrameLayout::new(base, count, compiled);
    let needed = layout.needed();
    if !ctx.runtime.vm.check_budget(needed, 1, 0) {
        return Err(ctx.stack_overflow());
    }
    let this = if let Some(new_target) = new_target {
        if preallocate {
            ctx.with_scope(|ctx| {
                let object = ctx.ordinary_create_from_constructor(
                    new_target,
                    |realm| realm.object_proto,
                    ObjectFlags::EXTENSIBLE,
                    |_| Ok(ObjectKind::Ordinary),
                )?;
                Ok(ctx.get(object))
            })?
        } else {
            Value::UNDEFINED
        }
    } else {
        ctx.runtime.vm.stack[base + 1]
    };
    if ctx.runtime.vm.stack.capacity() - ctx.runtime.vm.stack.len() < needed + 1 {
        ctx.root(this)?;
        ctx.reserve_stack(needed)?;
        ctx.runtime.vm.stack.pop();
    }
    for _ in 0..layout.storage() {
        ctx.runtime.vm.stack.push_reserved(Value::UNDEFINED);
    }
    // The original call operands still contain new.target until the frame is live.
    if ctx.runtime.vm.frames.len() == ctx.runtime.vm.frames.capacity() {
        ctx.root(this)?;
        ctx.allocate(|runtime| runtime.vm.frames.try_reserve(&runtime.heap.ledger, 1))?;
        ctx.runtime.vm.stack.pop();
    }
    #[cfg(feature = "ctor-counts")]
    if new_target.is_some() {
        use crate::ctor_count::{Event, note};
        note(Event::Construct);
        if code.is_some() {
            note(Event::ConstructFrame);
        }
    }
    ctx.runtime.vm.frames.push_reserved_with(|| {
        layout.frame(callee, realm, ctx.realm, code, new_target, require_object)
    });
    ctx.runtime.vm.stack[base + 1] = this;
    let kind = code
        .and_then(|code| ctx.heap().bytecode.get(code).unwrap().compiled.as_ref())
        .map(|function| function.kind);
    if let Some(kind) = kind {
        exec::coroutines::enter(ctx, ctx.runtime.vm.frames.len() - 1, kind)?;
    }
    Ok(())
}

fn push_forwarding_frame(
    ctx: &mut ExecCtx<'_, '_>,
    callee: ObjId,
    realm: RealmId,
    base: usize,
) -> JsResult<()> {
    if ctx.runtime.vm.frames.len() == ctx.runtime.vm.frames.capacity() {
        ctx.allocate(|runtime| runtime.vm.frames.try_reserve(&runtime.heap.ledger, 1))?;
    }
    ctx.runtime.vm.frames.push_reserved_with(|| CallFrame {
        callee,
        realm,
        caller_realm: ctx.realm,
        code: None,
        new_target: None,
        pc: 0,
        base: base as u32,
        arg_count: 0,
        arg_slots: 0,
        capture_base: 0,
        floor: 0,
        last_pc: 0,
        fast_ip: u32::MAX,
        return_call: true,
        require_object: false,
        coroutine: None,
    });
    Ok(())
}

pub(crate) fn not_a_constructor(ctx: &mut ExecCtx<'_, '_>, id: ObjId) -> Abrupt {
    if let ObjectData::BytecodeFunction(f) = &ctx.heap().object(id).data
        && let Some(function) = &ctx.heap().bytecode.get(f.code).unwrap().compiled
        && !function.flags.name_is_inferred
        && let Some(name) = function.name
    {
        let name = super::property::key_text(ctx.heap(), name);
        ctx.throw_type_error(&format!("{name} is not a constructor"))
    } else {
        ctx.throw_type_error("not a constructor")
    }
}

fn proxy_call(
    ctx: &mut ExecCtx<'_, '_>,
    base: usize,
    count: usize,
    target: ObjId,
    handler: ObjId,
    new_target: Option<ObjId>,
) -> JsResult<Option<ObjId>> {
    ctx.reserve_stack(5)?;
    let args = ctx.with_scope(|ctx| {
        let target = ctx.root(Value::object(target))?;
        let handler = ctx.root(Value::object(handler))?;
        let Some(trap) = super::property::lookup_proxy_trap(
            ctx,
            handler,
            Atom::get(if new_target.is_some() {
                "construct"
            } else {
                "apply"
            }),
        )?
        else {
            return Ok(None);
        };
        let array = exec::array_from_stack(ctx, base + 2, count)?;
        let last = new_target.map_or(ctx.runtime.vm.stack[base + 1], Value::object);
        let (arg1, arg2) = if new_target.is_some() {
            (ctx.get(array), last)
        } else {
            (last, ctx.get(array))
        };
        Ok(Some([
            ctx.get(trap),
            ctx.get(handler),
            ctx.get(target),
            arg1,
            arg2,
        ]))
    })?;
    if let Some(args) = args {
        ctx.runtime.vm.stack.truncate(base);
        for value in args {
            ctx.runtime.vm.stack.push_reserved(value);
        }
        Ok(args[0].as_object())
    } else {
        Ok(None)
    }
}

pub(crate) fn drive(ctx: &mut ExecCtx<'_, '_>, depth: usize) -> JsResult<()> {
    let results = ctx.runtime.vm.construction_results.len();
    let status = drive_frames(ctx, depth);
    if status.is_err() {
        ctx.runtime.vm.construction_results.truncate(results);
    } else {
        debug_assert_eq!(ctx.runtime.vm.construction_results.len(), results);
    }
    status
}

fn drive_frames(ctx: &mut ExecCtx<'_, '_>, depth: usize) -> JsResult<()> {
    while ctx.runtime.vm.frames.len() > depth {
        let index = ctx.runtime.vm.frames.len() - 1;
        let frame = ctx.runtime.vm.frames[index];
        ctx.realm = frame.realm;
        let step = if frame.return_call {
            Ok(ctx.runtime.vm.stack.last().copied())
        } else if let Some(code) = frame.code {
            if ctx.heap().bytecode.get(code).unwrap().compiled.is_some() {
                exec::run_frame(ctx, index, code)
            } else {
                ctx.check_interrupt()
                    .and_then(|()| execute_mini(ctx, frame, index, code))
            }
        } else {
            native_or_host(ctx, frame)
                .and_then(|value| exec::native_stack(ctx, value))
                .map(Some)
        };
        let step = match step {
            Ok(Some(value)) => complete_return(ctx, frame, index, value),
            // A call in tail position has replaced the frame that made it.
            Ok(None) => match ctx.runtime.vm.tail_call.take() {
                Some(call) => enter_tail(ctx, call),
                None => Ok(()),
            },
            Err(error) => Err(error),
        };
        debug_assert!(ctx.runtime.vm.tail_call.is_none());
        match step {
            Ok(()) => {}
            Err(Abrupt::Interrupted) => {
                ctx.take_exception();
                exec::capture_stop(ctx);
                return Err(Abrupt::Interrupted);
            }
            Err(Abrupt::Thrown) => {
                if let Err(Abrupt::Interrupted) = exec::capture_throw(ctx) {
                    ctx.take_exception();
                    exec::capture_stop(ctx);
                    return Err(Abrupt::Interrupted);
                }
                if !unwind(ctx, depth)? {
                    return Err(Abrupt::Thrown);
                }
            }
        }
    }
    Ok(())
}

/// Finishes the call in the top frame `frame` at `index` after it returned
/// `value`. A step can only return a value for the frame it was asked to
/// step, so this finishes just that frame. It checks constructor returns,
/// settles coroutines, pops the frame, and puts the result in the callee's
/// slot.
pub(crate) fn complete_return(
    ctx: &mut ExecCtx<'_, '_>,
    frame: CallFrame,
    index: usize,
    mut value: Value,
) -> JsResult<()> {
    debug_assert_eq!(ctx.runtime.vm.frames.len(), index + 1);
    if value.as_object().is_none() {
        if frame.require_object {
            return Err(ctx.throw_type_error("Proxy construct trap must return an object"));
        }
        if frame.new_target.is_some() {
            let this = ctx.runtime.vm.stack[frame.base as usize + 1];
            if this.as_object().is_some() {
                value = this;
            }
        }
    }
    let value = exec::coroutines::finish(ctx, frame, value)?;
    let vm = &mut ctx.runtime.vm;
    vm.frames.pop();
    let result = match vm.take_construction_result(frame.base, index) {
        Some(action) => exec::finish_construction(ctx, action, value),
        None => Ok(value),
    };
    let stack = &mut ctx.runtime.vm.stack;
    stack.truncate(frame.base as usize);
    result.map(|value| stack.push_reserved(value))
}

fn native_or_host(ctx: &mut ExecCtx<'_, '_>, frame: CallFrame) -> JsResult<Value> {
    if let ObjectData::HostFunction(_) = &ctx.heap().object(frame.callee).data {
        return crate::host::call(ctx, frame);
    }
    native(ctx, frame)
}

fn native(ctx: &mut ExecCtx<'_, '_>, frame: CallFrame) -> JsResult<Value> {
    let id = match &ctx.heap().object(frame.callee).data {
        ObjectData::NativeFunction(data) => data.function,
        ObjectData::WrappedFunction(data) => {
            let target = data.target;
            let base = frame.base as usize;
            return RootScope::new(ctx.runtime, frame.realm).run(|ctx| {
                crate::builtins::shadow_realm::call_wrapped(
                    ctx,
                    target,
                    Handle::at(base + 1),
                    Args::new(base + 2, frame.arg_count as usize),
                )
            });
        }
        _ => unreachable!(),
    };
    if crate::builtins::is_builtin(id) {
        return builtin(
            ctx,
            id,
            frame.realm,
            frame.base as usize,
            frame.arg_count as usize,
        );
    }
    let base = frame.base as usize;
    let function = super::convert::builtin_native(id).or_else(|| {
        (id.0 < crate::realm::HOST_NATIVE_LIMIT)
            .then(|| ctx.runtime.native_dispatch.get(id.0 as usize).copied())
            .flatten()
    });
    let Some(function) = function else {
        return Err(ctx.throw_type_error("native function is not installed"));
    };
    RootScope::new(ctx.runtime, frame.realm).run(|ctx| {
        function(
            ctx,
            Handle::at(base + 1),
            Args::new(base + 2, frame.arg_count as usize),
        )
    })
}

fn builtin(
    ctx: &mut ExecCtx<'_, '_>,
    id: NativeFnId,
    realm: RealmId,
    base: usize,
    count: usize,
) -> JsResult<Value> {
    RootScope::new(ctx.runtime, realm).run(|ctx| {
        crate::builtins::dispatch(id, ctx, Handle::at(base + 1), Args::new(base + 2, count))
            .unwrap()
    })
}

#[inline(never)]
fn finish_builtin(
    ctx: &mut ExecCtx<'_, '_>,
    id: NativeFnId,
    realm: RealmId,
    caller: RealmId,
    base: usize,
    count: usize,
) -> JsResult<()> {
    let value = builtin(ctx, id, realm, base, count)?;
    let value = exec::native_stack(ctx, value)?;
    ctx.realm = caller;
    let vm = &mut ctx.runtime.vm;
    vm.frames.pop();
    vm.stack.truncate(base);
    vm.stack.push_reserved(value);
    Ok(())
}

fn execute_mini(
    ctx: &mut ExecCtx<'_, '_>,
    frame: CallFrame,
    index: usize,
    code: BcId,
) -> JsResult<Option<Value>> {
    let func = ctx.heap().bytecode.get(code).unwrap();
    let Some(op) = func.code.get(frame.pc as usize).copied() else {
        return Err(ctx.throw_type_error("invalid bytecode offset"));
    };
    let constant = match op {
        MiniOp::Constant(i) => func.constants.get(i as usize).copied(),
        _ => None,
    };
    ctx.runtime.vm.frames[index].pc += 1;
    let base = frame.base as usize;
    let floor = frame.floor as usize;
    let value = match op {
        MiniOp::Push(value) => value,
        MiniOp::Constant(_) => {
            constant.ok_or_else(|| ctx.throw_type_error("invalid constant index"))?
        }
        MiniOp::This => ctx.runtime.vm.stack[base + 1],
        MiniOp::Arg(arg) => {
            if u32::from(arg) < frame.arg_count {
                ctx.runtime.vm.stack[base + 2 + arg as usize]
            } else {
                Value::UNDEFINED
            }
        }
        MiniOp::Capture(i) => {
            let ObjectData::BytecodeFunction(f) = &ctx.heap().object(frame.callee).data else {
                unreachable!()
            };
            f.closure
                .get(i as usize)
                .copied()
                .ok_or_else(|| ctx.throw_type_error("invalid closure index"))?
        }
        MiniOp::Callee => Value::object(frame.callee),
        MiniOp::Pop => {
            pop(ctx, floor)?;
            return Ok(None);
        }
        MiniOp::Dup => ctx
            .runtime
            .vm
            .stack
            .get(floor..)
            .and_then(|slice| slice.last())
            .copied()
            .ok_or_else(|| ctx.throw_type_error("bytecode stack underflow"))?,
        MiniOp::Call(count) => {
            let values = count as usize + 2;
            let len = ctx.runtime.vm.stack.len();
            if len - floor < values {
                return Err(ctx.throw_type_error("bytecode stack underflow"));
            }
            enter(ctx, len - values, count as usize, None)?;
            return Ok(None);
        }
        MiniOp::Return => return pop(ctx, floor).map(Some),
        MiniOp::Jump(target) => {
            ctx.runtime.vm.frames[index].pc = target;
            return Ok(None);
        }
        MiniOp::Try { target, finally } => {
            if target >= FINALLY {
                return Err(ctx.throw_type_error("invalid handler offset"));
            }
            Value::catch_offset(target | if finally { FINALLY } else { 0 })
        }
        MiniOp::EndTry => {
            if !matches!(pop(ctx, floor)?.decode(), ValueKind::CatchOffset(_)) {
                return Err(ctx.throw_type_error("invalid handler stack"));
            }
            return Ok(None);
        }
        MiniOp::Throw | MiniOp::ResumeThrow => {
            let value = pop(ctx, floor)?;
            return Err(ctx.throw_value(value, false));
        }
    };
    ctx.root(value)?;
    Ok(None)
}

fn pop(ctx: &mut ExecCtx<'_, '_>, floor: usize) -> JsResult<Value> {
    if ctx.runtime.vm.stack.len() <= floor {
        return Err(ctx.throw_type_error("bytecode stack underflow"));
    }
    Ok(ctx.runtime.vm.stack.pop().unwrap())
}

pub(crate) fn unwind(ctx: &mut ExecCtx<'_, '_>, depth: usize) -> JsResult<bool> {
    while ctx.runtime.vm.frames.len() > depth {
        let index = ctx.runtime.vm.frames.len() - 1;
        let frame = ctx.runtime.vm.frames[index];
        if let Some(code) = frame.code {
            let floor = frame.floor as usize;
            let compiled = ctx.heap().bytecode.get(code).unwrap().compiled.as_ref();
            let handler = compiled.and_then(|f| {
                f.handlers
                    .iter()
                    .copied()
                    .filter(|h| h.start_pc <= frame.last_pc && frame.last_pc < h.end_pc)
                    .min_by_key(|h| h.end_pc - h.start_pc)
            });
            let caught = if compiled.is_some() {
                exec::unwind_frame(ctx, frame, index, handler)?
            } else if let Some((offset, target)) = ctx.runtime.vm.stack[floor..]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(offset, value)| match value.decode() {
                    ValueKind::CatchOffset(target) => Some((offset, target)),
                    _ => None,
                })
            {
                let (exception, _) = ctx.take_exception().unwrap_or((Value::UNDEFINED, false));
                ctx.runtime.vm.stack.truncate(floor + offset);
                ctx.runtime.vm.stack.push_reserved(exception);
                ctx.runtime.vm.frames[index].pc = target & !FINALLY;
                true
            } else {
                false
            };
            if caught {
                ctx.runtime.vm.frames[index].return_call = false;
                ctx.runtime.vm.thrown_frames.clear();
                return Ok(true);
            }
        }
        // An async function rejects its promise with the exception it
        // threw. If rejection fails (for example because there's no room to
        // call the reject function), the call throws that failure instead.
        // The frames below handle it.
        let handled = match exec::coroutines::reject_if_async(ctx, frame) {
            Err(Abrupt::Thrown) => None,
            result => result?,
        };
        ctx.runtime.vm.frames.pop();
        ctx.runtime.vm.take_construction_result(frame.base, index);
        exec::coroutines::abort_frame(ctx, frame);
        ctx.runtime.vm.stack.truncate(frame.base as usize);
        if let Some(result) = handled {
            ctx.runtime.vm.stack.push_reserved(result);
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::EngineLimits;
    use crate::api::{EvalOptions, JsEngine};

    #[test]
    fn builtin_calls_resume_the_caller_after_reentry_and_throw() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let js = r#"
            function run() {
                const value = { valueOf() { return Math.max(1, 4); } };
                const error = { valueOf() { throw 'coercion'; } };
                let log = '';
                try { Math.min(value, error); } catch (e) { log += e; }
                return log + ':' + Math.min(value, 9);
            }
            run();
        "#;
        assert_eq!(
            engine.eval_to_string(js, EvalOptions::default()).unwrap(),
            "coercion:4"
        );
    }

    #[test]
    fn bound_chains_keep_receivers_arguments_and_new_target() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let js = r#"
            function F(...args) {
                const target = new.target === undefined ? 'call'
                    : new.target === F ? 'F' : new.target.name;
                return { text: [this?.tag ?? 'new', target, ...args].join(' ') };
            }
            const inner = F.bind({ tag: 'inner' }, 1, 2);
            const middle = inner.bind({ tag: 'middle' });
            const outer = middle.bind({ tag: 'outer' }, 3);
            const plain = F.bind({ tag: 'plain' });
            function Other() {}
            [outer(4, 5), middle(), plain(6), new outer(4), new middle(),
             Reflect.construct(outer, [4], middle), Reflect.construct(outer, [4], Other),
             Reflect.construct(F, [7], outer), Reflect.apply(outer, { tag: 'ignored' }, [8]),
            ].map(result => result.text).join('|');
        "#;
        assert_eq!(
            engine.eval_to_string(js, EvalOptions::default()).unwrap(),
            "inner call 1 2 3 4 5|inner call 1 2|plain call 6|new F 1 2 3 4|new F 1 2|\
             new F 1 2 3 4|new Other 1 2 3 4|new bound bound bound F 7|inner call 1 2 3 8"
        );
    }

    // Runs `build`, then returns what `call` gives, how many times the interrupt handler was asked
    // while it ran, and how long it took.
    fn polls_during(limits: EngineLimits, build: &str, call: &str) -> (String, u32, Duration) {
        let mut engine = JsEngine::new(limits).unwrap();
        // Collecting at each allocation would make these long builds and timings measure the
        // collector.
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        let polls = crate::tests::Shared::new(0u32);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                false
            }
        })));
        engine
            .eval_to_string(build, EvalOptions::default())
            .unwrap();
        let before = polls.get();
        let start = Instant::now();
        let result = engine.eval_to_string(call, EvalOptions::default()).unwrap();
        (result, polls.get() - before, start.elapsed())
    }

    #[test]
    fn calling_a_long_bound_chain_polls_for_a_stop() {
        // Deleting each layer's name keeps the next one's name short.
        let build = "
            var f = function () { return arguments.length; };
            for (var i = 0; i < 30000; i++) {
                f = f.bind(null);
                delete f.name;
            }
        ";
        let (result, polls, _) = polls_during(EngineLimits::default(), build, "f(1, 2)");
        assert_eq!(result, "2");
        assert!(polls >= 25, "the call polled {polls} times");
    }

    #[test]
    fn each_argument_of_a_bound_chain_moves_once() {
        let limits = EngineLimits {
            heap_bytes: 256 << 20,
            stack_bytes: 64 << 20,
        };
        let build = "
            var f = function (first) { return first; };
            for (var i = 0; i < 100000; i++) {
                f = f.bind(null, i, i, i, i, i, i, i, i, i, i);
                delete f.name;
            }
        ";
        let (result, _, elapsed) = polls_during(limits, build, "f()");
        assert_eq!(result, "0");
        // Moving the whole list once per layer took seconds here.
        assert!(elapsed.as_secs() < 1, "{elapsed:?}");
    }
}
