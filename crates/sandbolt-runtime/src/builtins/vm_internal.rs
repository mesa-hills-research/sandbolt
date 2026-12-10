use sandbolt_bytecode::FunctionKind;
use sandbolt_compiler::CompileError;
use sandbolt_syntax::{ParseErrorKind, SourceText, dynamic_function_frame, parse_dynamic_function};

use crate::api::{EvalOptions, parse_options, throw_compile_error};
use crate::atom::{Atom, PropKey};
use crate::ledger::TrackedVec;
use crate::ops::property;
use crate::realm::NativeFnId;
use crate::root::{Args, ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::value::*;
use crate::vm::exec;

use super::{
    VM_INTERNAL_BASE as BASE, configure_ctor, define_data, install_method, make_native_fn,
};

pub(crate) const EVAL: NativeFnId = NativeFnId(BASE);
const FUNCTION: NativeFnId = NativeFnId(BASE + 1);
const GENERATOR_FUNCTION: NativeFnId = NativeFnId(BASE + 2);
const ASYNC_FUNCTION: NativeFnId = NativeFnId(BASE + 3);
const ASYNC_GENERATOR_FUNCTION: NativeFnId = NativeFnId(BASE + 4);
const GENERATOR_NEXT: NativeFnId = NativeFnId(BASE + 8);
const GENERATOR_RETURN: NativeFnId = NativeFnId(BASE + 9);
const GENERATOR_THROW: NativeFnId = NativeFnId(BASE + 10);
const ASYNC_GENERATOR_NEXT: NativeFnId = NativeFnId(BASE + 11);
const ASYNC_GENERATOR_RETURN: NativeFnId = NativeFnId(BASE + 12);
const ASYNC_GENERATOR_THROW: NativeFnId = NativeFnId(BASE + 13);
const ASYNC_FROM_SYNC_NEXT: NativeFnId = NativeFnId(BASE + 14);
const ASYNC_FROM_SYNC_RETURN: NativeFnId = NativeFnId(BASE + 15);
const ASYNC_FROM_SYNC_THROW: NativeFnId = NativeFnId(BASE + 16);
const FOR_IN_NEXT: NativeFnId = NativeFnId(BASE + 17);
pub(crate) const AWAIT_FULFILLED: NativeFnId = NativeFnId(BASE + 21);
pub(crate) const AWAIT_REJECTED: NativeFnId = NativeFnId(BASE + 22);
pub(crate) const ASYNC_UNWRAP: NativeFnId = NativeFnId(BASE + 23);
pub(crate) const ASYNC_CLOSE_REJECT: NativeFnId = NativeFnId(BASE + 24);
pub(crate) const SYNC_DISPOSER: NativeFnId = NativeFnId(BASE + 25);
pub(crate) const DYNAMIC_IMPORT_JOB: NativeFnId = NativeFnId(BASE + 26);
pub(crate) const MODULE_DONE: NativeFnId = NativeFnId(BASE + 27);
pub(crate) const MODULE_READY: NativeFnId = NativeFnId(BASE + 28);
pub(crate) const MODULE_FAILED: NativeFnId = NativeFnId(BASE + 29);
pub(crate) const MODULE_IMPORT_DONE: NativeFnId = NativeFnId(BASE + 30);
pub(crate) const MODULE_IMPORT_FAILED: NativeFnId = NativeFnId(BASE + 31);
const SELF: NativeFnId = NativeFnId(BASE + 32);
pub(crate) const MODULE_IMPORT_READY: NativeFnId = NativeFnId(BASE + 33);
pub(crate) const MODULE_IMPORT_REJECT: NativeFnId = NativeFnId(BASE + 34);

pub fn install(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let global = ctx.root(Value::object(ctx.realm().global_object))?;
    let ctor = configure_ctor(ctx, ctx.realm().function_ctor, FUNCTION, "Function", 1)?;
    define_data(
        ctx,
        global,
        Atom::get("Function"),
        ctor,
        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
    )?;
    install_method(ctx, global, Atom::get("eval"), EVAL, "eval", 1)?;
    install_function_kinds(ctx)?;
    let async_iterator = ctx.root(Value::object(ctx.realm().async_iterator_proto))?;
    let async_iterator_key = symbol(ctx, crate::symbol::WellKnown::AsyncIterator);
    install_method(
        ctx,
        async_iterator,
        async_iterator_key,
        SELF,
        "[Symbol.asyncIterator]",
        0,
    )?;
    for (proto, ids) in [
        (
            ctx.realm().generator_proto,
            [GENERATOR_NEXT, GENERATOR_RETURN, GENERATOR_THROW],
        ),
        (
            ctx.realm().async_generator_proto,
            [
                ASYNC_GENERATOR_NEXT,
                ASYNC_GENERATOR_RETURN,
                ASYNC_GENERATOR_THROW,
            ],
        ),
        (
            ctx.realm().async_from_sync_iterator_proto,
            [
                ASYNC_FROM_SYNC_NEXT,
                ASYNC_FROM_SYNC_RETURN,
                ASYNC_FROM_SYNC_THROW,
            ],
        ),
    ] {
        let proto = ctx.root(Value::object(proto))?;
        for (name, id) in ["next", "return", "throw"].into_iter().zip(ids) {
            install_method(ctx, proto, Atom::get(name), id, name, 1)?;
        }
    }
    let proto = ctx.root(Value::object(ctx.realm().for_in_iterator_proto))?;
    install_method(ctx, proto, Atom::get("next"), FOR_IN_NEXT, "next", 0)?;
    Ok(())
}

fn symbol(ctx: &ExecCtx<'_, '_>, symbol: crate::symbol::WellKnown) -> PropKey {
    let symbol = ctx.heap().symbol_registry.well_known(symbol);
    ctx.heap().symbols.get(symbol).unwrap().key()
}

fn install_function_kinds(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let function_proto = ctx.root(Value::object(ctx.realm().function_proto))?;
    let function_ctor = ctx.root(Value::object(ctx.realm().function_ctor))?;
    let tuple = ctx.new_object_with_proto(None)?;
    let tag = symbol(ctx, crate::symbol::WellKnown::ToStringTag);
    for (index, (name, id, instance)) in [
        (
            "GeneratorFunction",
            GENERATOR_FUNCTION,
            Some((ctx.realm().generator_proto, "Generator")),
        ),
        ("AsyncFunction", ASYNC_FUNCTION, None),
        (
            "AsyncGeneratorFunction",
            ASYNC_GENERATOR_FUNCTION,
            Some((ctx.realm().async_generator_proto, "AsyncGenerator")),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let proto = ctx.new_object_with_proto(Some(function_proto))?;
        let ctor = make_native_fn(ctx, id, name, 1, true)?;
        property::set_prototype_of(ctx, ctor, Some(function_ctor))?;
        define_data(
            ctx,
            ctor,
            Atom::get("prototype"),
            proto,
            PropFlags::default(),
        )?;
        define_data(
            ctx,
            proto,
            Atom::get("constructor"),
            ctor,
            PropFlags::CONFIGURABLE,
        )?;
        let name = ctx.new_string(name)?;
        define_data(ctx, proto, tag, name, PropFlags::CONFIGURABLE)?;
        if let Some((instance, name)) = instance {
            let instance = ctx.root(Value::object(instance))?;
            define_data(
                ctx,
                proto,
                Atom::get("prototype"),
                instance,
                PropFlags::CONFIGURABLE,
            )?;
            define_data(
                ctx,
                instance,
                Atom::get("constructor"),
                proto,
                PropFlags::CONFIGURABLE,
            )?;
            let name = ctx.new_string(name)?;
            define_data(ctx, instance, tag, name, PropFlags::CONFIGURABLE)?;
        }
        define_data(
            ctx,
            tuple,
            PropKey::index(index as u32).unwrap(),
            proto,
            PropFlags::default(),
        )?;
    }
    property::private_define(
        ctx,
        ctx.realm().function_proto,
        exec::brand_key(),
        ctx.get(tuple),
    )
}

pub(crate) fn function_prototype(ctx: &ExecCtx<'_, '_>, kind: FunctionKind) -> ObjId {
    function_prototype_for(ctx, ctx.realm_id(), kind)
}

fn function_prototype_for(ctx: &ExecCtx<'_, '_>, realm: RealmId, kind: FunctionKind) -> ObjId {
    let normal = ctx.heap().realm(realm).function_proto;
    let index = match kind {
        FunctionKind::Normal => return normal,
        FunctionKind::Generator => 0,
        FunctionKind::Async => 1,
        FunctionKind::AsyncGenerator => 2,
    };
    property::private_own(ctx, normal, exec::brand_key())
        .and_then(Value::as_object)
        .and_then(|tuple| {
            property::private_own(ctx, tuple, PropKey::index(index).unwrap())?.as_object()
        })
        .unwrap_or(normal)
}

pub fn dispatch<'s>(
    id: NativeFnId,
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    use exec::decorators;
    match id {
        decorators::ADD_INITIALIZER | decorators::GET | decorators::SET | decorators::HAS => {
            decorators::callback(ctx, id, args)
        }
        EVAL => {
            let Some(arg) = args.get(0) else {
                return Ok(Value::UNDEFINED);
            };
            exec::eval::execute_indirect(ctx, arg)
        }
        FUNCTION | GENERATOR_FUNCTION | ASYNC_FUNCTION | ASYNC_GENERATOR_FUNCTION => {
            function_constructor(ctx, id, args)
        }
        GENERATOR_NEXT
        | GENERATOR_RETURN
        | GENERATOR_THROW
        | ASYNC_GENERATOR_NEXT
        | ASYNC_GENERATOR_RETURN
        | ASYNC_GENERATOR_THROW => exec::resume_generator(ctx, this, args, id.0 - GENERATOR_NEXT.0),
        ASYNC_FROM_SYNC_NEXT | ASYNC_FROM_SYNC_RETURN | ASYNC_FROM_SYNC_THROW => {
            exec::async_from_sync_call(ctx, this, args, id.0 - ASYNC_FROM_SYNC_NEXT.0)
        }
        AWAIT_FULFILLED | AWAIT_REJECTED => {
            exec::coroutines::resume_await(ctx, this, args, id == AWAIT_REJECTED)
        }
        ASYNC_UNWRAP => {
            let arg = match args.get(0) {
                Some(arg) => arg,
                None => ctx.root(Value::UNDEFINED)?,
            };
            exec::iterator_result(ctx, arg, ctx.get(this) == Value::bool(true))
        }
        ASYNC_CLOSE_REJECT => {
            let error = args.get(0).map_or(Value::UNDEFINED, |arg| ctx.get(arg));
            exec::close_original(ctx, this, error).map(|()| Value::UNDEFINED)
        }
        SYNC_DISPOSER => {
            let undefined = ctx.root(Value::UNDEFINED)?;
            match crate::ops::call::call(ctx, this, undefined, Args::empty()) {
                Ok(_) => Ok(Value::UNDEFINED),
                Err(Abrupt::Thrown) => {
                    let reason = ctx.take_exception().unwrap().0;
                    let reason = ctx.root(reason)?;
                    let ctor = ctx.rooted_intrinsic(crate::builtins::family::PROMISE_CTOR)?;
                    let cap =
                        crate::builtins::promise_json_extras::new_promise_capability(ctx, ctor)?;
                    let args = ctx.args(&[reason])?;
                    crate::ops::call::call(ctx, cap.reject, undefined, args)?;
                    Ok(ctx.get(cap.promise))
                }
                Err(error) => Err(error),
            }
        }
        DYNAMIC_IMPORT_JOB => exec::modules::dynamic_job(ctx, args),
        MODULE_DONE | MODULE_READY | MODULE_FAILED => {
            exec::modules::module_job(ctx, id, this, args)
        }
        MODULE_IMPORT_DONE | MODULE_IMPORT_FAILED => exec::modules::finish_import(ctx, this, args),
        MODULE_IMPORT_READY | MODULE_IMPORT_REJECT => {
            exec::modules::import_dependency_job(ctx, id, this, args)
        }
        FOR_IN_NEXT => {
            let [value, done] = exec::for_in_next(ctx, this)?;
            let value = ctx.root(value)?;
            exec::iterator_result(ctx, value, done == Value::bool(true))
        }
        SELF => Ok(ctx.get(this)),
        _ => Err(ctx.throw_type_error("unknown runtime builtin")),
    }
}

fn function_constructor<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: NativeFnId,
    args: Args<'s>,
) -> JsResult<Value> {
    let new_target = ctx.new_target();
    let (kind, is_async, is_generator) = match id {
        GENERATOR_FUNCTION => (FunctionKind::Generator, false, true),
        ASYNC_FUNCTION => (FunctionKind::Async, true, false),
        ASYNC_GENERATOR_FUNCTION => (FunctionKind::AsyncGenerator, true, true),
        _ => (FunctionKind::Normal, false, false),
    };
    let parameter_count = args.len().saturating_sub(1);
    // Each argument becomes a string first, and the source is built once
    // from those strings, so a string given many times is copied only if
    // the source fits.
    let mut texts = TrackedVec::new();
    ctx.allocate(|runtime| texts.try_reserve_exact(&runtime.heap.ledger, args.len()))?;
    for i in 0..args.len() {
        let text = crate::ops::convert::to_string(ctx, args.get(i).unwrap())?;
        let ValueKind::String(id) = ctx.get(text).decode() else {
            unreachable!()
        };
        texts.push_reserved(id);
    }
    let length = |ctx: &ExecCtx<'_, 's>, id: StrId| ctx.heap().string(id).len() as usize;
    let frame = dynamic_function_frame(is_async, is_generator);
    let mut parameters_len = parameter_count.saturating_sub(1);
    for &id in &texts[..parameter_count] {
        parameters_len = parameters_len.saturating_add(length(ctx, id));
    }
    let body_len = texts.get(parameter_count).map_or(0, |&id| length(ctx, id));
    let frame_len = frame.iter().map(|text| text.len()).sum::<usize>();
    let units = parameters_len
        .saturating_add(body_len)
        .saturating_add(frame_len);
    // The frame and the commas between parameters are ASCII.
    let ascii = frame_len + parameter_count.saturating_sub(1);
    let mut parse = parse_options(ctx.runtime, &EvalOptions::default());
    // The frame's own lines take their place in the line table too.
    let frame_lines = frame
        .iter()
        .map(|text| text.matches('\n').count())
        .sum::<usize>();
    let other = frame_lines * size_of::<u32>();
    exec::eval::check_source_size(ctx, &texts, ascii, other, &mut parse)?;
    let (mut text, _charge) = ctx.charged_units(units)?;
    parse.max_bytes = ctx.heap_room();
    text.extend(frame[0].encode_utf16());
    for (i, &id) in texts[..parameter_count].iter().enumerate() {
        if i != 0 {
            text.push(u16::from(b','));
        }
        ctx.copy_string_units(id, &mut text)?;
    }
    text.extend(frame[1].encode_utf16());
    if let Some(&body) = texts.get(parameter_count) {
        ctx.copy_string_units(body, &mut text)?;
    }
    text.extend(frame[2].encode_utf16());
    let source = SourceText::from_utf16("<Function>", text).map_err(|_| ctx.throw_oom())?;
    ctx.check_interrupt()?;
    let image = crate::api::within_budget(ctx, &mut parse, |ctx, parse| {
        let parsed =
            parse_dynamic_function(&source, parameters_len, is_async, is_generator, *parse);
        let program = match parsed {
            Ok(program) => program,
            Err(error) => {
                return match error.kind {
                    ParseErrorKind::Syntax => Err(exec::stack::throw_syntax_error(
                        ctx,
                        &error.message,
                        "<Function>",
                        error.line,
                        error.col,
                    )),
                    ParseErrorKind::OutOfMemory => Ok(None),
                    ParseErrorKind::StackOverflow => Err(ctx.stack_overflow()),
                };
            }
        };
        match sandbolt_compiler::compile_program(&source, &program, *parse) {
            Ok(image) => Ok(Some(image)),
            Err(CompileError::OutOfMemory) => Ok(None),
            Err(error) => Err(throw_compile_error(ctx, &source, error)),
        }
    })?;
    let function = exec::execute_image(ctx, &image, Some(&source), exec::Origin::Compiler)?;
    let function = ctx.root(function)?;
    let name = ctx.new_string("anonymous")?;
    define_data(
        ctx,
        function,
        Atom::get("name"),
        name,
        PropFlags::CONFIGURABLE,
    )?;
    if let Some(new_target) = new_target {
        let target = ctx.root(Value::object(new_target))?;
        let prototype = property::get_property(ctx, target, Atom::get("prototype"))?;
        let prototype = if let Some(prototype) = prototype.as_object() {
            prototype
        } else {
            let realm = crate::ops::call::get_function_realm(ctx, new_target)?;
            function_prototype_for(ctx, realm, kind)
        };
        let prototype = ctx.root(Value::object(prototype))?;
        property::set_prototype_of(ctx, function, Some(prototype))?;
    }
    Ok(ctx.get(function))
}
