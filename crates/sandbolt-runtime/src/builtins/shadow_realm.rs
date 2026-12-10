use crate::atom::{Atom, PropKey};
use crate::ledger::TrackedBox;
use crate::object::{ObjectData, ObjectFlags, ObjectKind, ShadowRealmData, WrappedFunctionData};
use crate::ops::{call, convert, property};
use crate::root::{Args, ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::symbol::WellKnown;
use crate::value::{Abrupt, JsResult, ObjId, RealmId, Value, ValueKind};
use crate::vm::exec::{eval, modules};

use super::family::{self, Native, SHADOW_REALM_CTOR, SHADOW_REALM_PROTO};
use super::promise_json_extras::{fulfill_promise, new_promise_capability, perform_promise_then};

pub(super) static METHODS: [Native; 3] = [
    Native::constructor("ShadowRealm", 0, constructor),
    Native::method("evaluate", 1, evaluate),
    Native::method("importValue", 2, import_value),
];

const IMPORT: usize = 0;
const FULFILL_NAMESPACE: usize = 1;
const GET_EXPORT: usize = 2;
const REJECT_IMPORT: usize = 3;

pub(super) static JOBS: [Native; 4] = [
    Native::method("", 0, import_job),
    Native::method("", 0, fulfill_namespace),
    Native::method("", 1, get_export),
    Native::method("", 0, reject_import),
];

pub(super) fn install(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    family::define_lazy_global(
        ctx,
        "ShadowRealm",
        SHADOW_REALM_CTOR,
        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
    )
}

pub(super) fn create(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let proto = family::new_prototype(ctx, SHADOW_REALM_PROTO, Some(ctx.realm().object_proto))?;
    family::new_constructor(
        ctx,
        SHADOW_REALM_CTOR,
        family::native_id(&METHODS, 0),
        "ShadowRealm",
        0,
        Some(proto),
    )?;
    family::install_natives(ctx, proto, &METHODS)?;
    let symbol = ctx
        .heap()
        .symbol_registry
        .well_known(WellKnown::ToStringTag);
    let tag_key = ctx.heap().symbols.get(symbol).unwrap().key();
    let name = ctx.new_string("ShadowRealm")?;
    super::define_data(ctx, proto, tag_key, name, PropFlags::CONFIGURABLE)
}

fn constructor<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("ShadowRealm requires new"))?;
    let realm = ctx
        .runtime
        .create_realm_for_builtins()
        .map_err(|_| ctx.throw_oom())?;
    let result = (|| {
        ctx.runtime.install_builtins(realm)?;
        let object = ctx.ordinary_create_from_intrinsic(
            target,
            SHADOW_REALM_PROTO,
            ObjectFlags::EXTENSIBLE,
            |heap| {
                Ok(ObjectKind::ShadowRealm(TrackedBox::new(
                    &heap.ledger,
                    ShadowRealmData(realm),
                )?))
            },
        )?;
        Ok(ctx.get(object))
    })();
    ctx.runtime.unroot_realm(realm);
    result
}

fn target_realm<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<RealmId> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::ShadowRealm(data) = &ctx.heap().object(id).data
    {
        return Ok(data.0);
    }
    Err(ctx.throw_type_error("expected a ShadowRealm"))
}

fn evaluate<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let realm = target_realm(ctx, this)?;
    let Some(ValueKind::String(text)) = args.get(0).map(|arg| ctx.get(arg).decode()) else {
        return Err(ctx.throw_type_error("ShadowRealm.evaluate expects a string"));
    };
    let (source, image, _charge) = eval::compile_indirect(ctx, text)?;
    let result = ctx.with_realm(realm, |ctx| {
        eval::execute_indirect_image(ctx, &source, &image)
    });
    let value = boundary_result(ctx, result, "ShadowRealm evaluation threw")?;
    wrap_value(ctx, ctx.realm_id(), value)
}

fn boundary_result<T>(
    ctx: &mut ExecCtx<'_, '_>,
    result: JsResult<T>,
    message: &str,
) -> JsResult<T> {
    match result {
        Err(Abrupt::Thrown) if !ctx.is_oom() => {
            ctx.take_exception();
            ctx.runtime.vm.thrown_frames.clear();
            Err(ctx.throw_type_error(message))
        }
        other => other,
    }
}

fn wrap_value(ctx: &mut ExecCtx<'_, '_>, realm: RealmId, value: Value) -> JsResult<Value> {
    let Some(target) = value.as_object() else {
        return Ok(value);
    };
    if !call::is_callable(ctx.heap(), target) {
        return Err(
            ctx.throw_type_error("only functions and primitives can cross a ShadowRealm boundary")
        );
    }
    let result = ctx.with_realm(realm, |ctx| {
        let target_root = ctx.root(value)?;
        let length_key = PropKey::atom(Atom::LENGTH);
        let length =
            if property::get_own_property_attributes(ctx, target_root, length_key)?.is_some() {
                property::get_property(ctx, target_root, length_key)?
                    .as_number()
                    .map_or(0.0, |n| n.trunc().max(0.0))
            } else {
                0.0
            };
        let name_key = PropKey::atom(Atom::NAME);
        let name = property::get_property(ctx, target_root, name_key)?;
        let name = if matches!(name.decode(), ValueKind::String(_)) {
            ctx.root(name)?
        } else {
            ctx.new_string("")?
        };
        let wrapped = ctx.make_object(
            Some(ctx.realm().function_proto),
            ObjectFlags::EXTENSIBLE,
            |ledger| {
                Ok(ObjectKind::WrappedFunction(TrackedBox::new(
                    ledger,
                    WrappedFunctionData { target, realm },
                )?))
            },
        )?;
        let length = ctx.root(Value::number(length))?;
        super::define_data(ctx, wrapped, length_key, length, PropFlags::CONFIGURABLE)?;
        super::define_data(ctx, wrapped, name_key, name, PropFlags::CONFIGURABLE)?;
        Ok(ctx.get(wrapped))
    });
    boundary_result(ctx, result, "could not wrap a ShadowRealm function")
}

pub(crate) fn call_wrapped<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    target: ObjId,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let realm = call::get_function_realm(ctx, target)?;
    let this = wrap_value(ctx, realm, ctx.get(this))?;
    let this = ctx.root(this)?;
    let base = ctx.runtime.vm.stack.len();
    ctx.reserve_stack(args.len())?;
    for _ in 0..args.len() {
        ctx.runtime.vm.stack.push_reserved(Value::UNDEFINED);
    }
    for i in 0..args.len() {
        ctx.check_interrupt()?;
        let value = ctx.get(args.get(i).unwrap());
        ctx.runtime.vm.stack[base + i] = ctx.with_scope(|ctx| wrap_value(ctx, realm, value))?;
    }
    let target = ctx.root(Value::object(target))?;
    let result = call::call(ctx, target, this, Args::new(base, args.len()));
    let value = boundary_result(ctx, result, "ShadowRealm function threw")?;
    wrap_value(ctx, ctx.realm_id(), value)
}

fn import_value<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    target_realm(ctx, this)?;
    let Some(specifier) = args.get(0) else {
        return Err(ctx.throw_type_error("ShadowRealm.importValue expects a string export name"));
    };
    let specifier = convert::to_string(ctx, specifier)?;
    let Some(name) = args
        .get(1)
        .filter(|arg| matches!(ctx.get(*arg).decode(), ValueKind::String(_)))
    else {
        return Err(ctx.throw_type_error("ShadowRealm.importValue expects a string export name"));
    };
    let ctor = ctx.rooted_intrinsic(family::PROMISE_CTOR)?;
    let outer = new_promise_capability(ctx, ctor)?;
    let inner = new_promise_capability(ctx, ctor)?;
    let getter = new_job(ctx, GET_EXPORT)?;
    let getter = ctx.bind_function(getter, name, Args::empty())?;
    let reject = new_job(ctx, REJECT_IMPORT)?;
    perform_promise_then(ctx, inner.promise, getter, reject, Some(outer))?;
    let import = new_job(ctx, IMPORT)?;
    let args = ctx.args(&[specifier, inner.promise, inner.reject])?;
    let import = ctx.bind_function(import, this, args)?;
    let undefined = ctx.root(Value::UNDEFINED)?;
    ctx.enqueue_job(import, undefined)?;
    Ok(ctx.get(outer.promise))
}

fn new_job<'s>(ctx: &mut ExecCtx<'_, 's>, index: usize) -> JsResult<Handle<'s>> {
    ctx.new_native(family::native_id(&JOBS, index), false)
}

fn import_job<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let realm = target_realm(ctx, this)?;
    let specifier = ctx.get(args.get(0).unwrap());
    let promise = args.get(1).unwrap();
    let reject = args.get(2).unwrap();
    match ctx.with_realm(realm, |ctx| {
        let specifier = ctx.root(specifier)?;
        modules::import_namespace(ctx, "<ShadowRealm>", specifier)
    }) {
        Ok((evaluation, namespace)) => {
            let namespace = ctx.root(namespace)?;
            if evaluation == Value::UNDEFINED {
                fulfill_promise(ctx, promise, namespace)?;
            } else {
                let evaluation = ctx.root(evaluation)?;
                let fulfill = new_job(ctx, FULFILL_NAMESPACE)?;
                let args = ctx.args(&[namespace])?;
                let fulfill = ctx.bind_function(fulfill, promise, args)?;
                perform_promise_then(ctx, evaluation, fulfill, reject, None)?;
            }
        }
        Err(Abrupt::Thrown) if !ctx.is_oom() => {
            let reason = ctx.take_exception().unwrap().0;
            ctx.runtime.vm.thrown_frames.clear();
            let reason = ctx.root(reason)?;
            let undefined = ctx.root(Value::UNDEFINED)?;
            let args = ctx.args(&[reason])?;
            call::call(ctx, reject, undefined, args)?;
        }
        Err(error) => return Err(error),
    }
    Ok(Value::UNDEFINED)
}

fn fulfill_namespace<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    promise: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    fulfill_promise(ctx, promise, args.get(0).unwrap())?;
    Ok(Value::UNDEFINED)
}

fn get_export<'s>(ctx: &mut ExecCtx<'_, 's>, name: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let namespace = args.get(0).unwrap();
    let name = convert::to_property_key(ctx, name)?;
    if property::get_own_property_attributes(ctx, namespace, name)?.is_none() {
        return Err(ctx.throw_type_error("ShadowRealm module does not export that name"));
    }
    let result = property::get_property(ctx, namespace, name);
    let value = boundary_result(ctx, result, "could not read a ShadowRealm export")?;
    wrap_value(ctx, ctx.realm_id(), value)
}

fn reject_import<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Err(ctx.throw_type_error("ShadowRealm import failed"))
}

#[cfg(test)]
mod tests {
    use crate::api::{EvalOptions, JsEngine, ModuleLoader, ModuleRequest, ResolvedModule};

    #[test]
    fn shadow_realm_indexed_stores_resolve_changed_prototypes() {
        let mut engine = JsEngine::new(Default::default()).unwrap();
        for prototype in ["Array.prototype", "Object.prototype"] {
            let script = format!(
                r#"
                var wrapped = new ShadowRealm().evaluate(`(function () {{
                    const pushed = [0, 1], stored = [0, 1];
                    pushed.pop();
                    stored.pop();
                    let seen = 0;
                    Object.defineProperty({prototype}, '1', {{ set(value) {{ seen = seen * 10 + value; }} }});
                    const length = pushed.push(3);
                    stored[1] = 4;
                    return seen + ':' + length + ':' + Object.hasOwn(pushed, '1') + ':' + stored.length;
                }})`);
            "#
            );
            engine.eval(&script, EvalOptions::default()).unwrap();
            engine.collect_garbage();
            assert_eq!(
                engine
                    .eval_to_string("wrapped()", EvalOptions::default())
                    .unwrap(),
                "34:2:false:1",
                "{prototype}"
            );
        }
    }

    #[test]
    fn shadow_realm_iteration_and_regexp_resolve_changed_intrinsics() {
        let mut engine = JsEngine::new(Default::default()).unwrap();
        let source = r#"
            new ShadowRealm().evaluate(`
                Object.defineProperty(Array.prototype, Symbol.iterator, {
                    value: function* () { yield 9; }
                });
                Object.defineProperty(RegExp.prototype, 'exec', { value() { return null; } });
                let iterated;
                for (const value of [1]) iterated = value;
                iterated + ':' + /a/.test('a');
            `);
        "#;
        assert_eq!(
            engine
                .eval_to_string(source, EvalOptions::default())
                .unwrap(),
            "9:false"
        );
    }

    #[test]
    fn wrapper_keeps_its_target_alive_after_the_realm_object_dies() {
        let mut engine = JsEngine::new(Default::default()).unwrap();
        engine.eval("var wrapped = new ShadowRealm().evaluate('(function () { return globalThis.Math.sqrt(49); })');", EvalOptions::default()).unwrap();
        engine.collect_garbage();
        assert_eq!(engine.runtime().heap().realms.len(), 2);
        assert_eq!(
            engine
                .eval_to_string(
                    "Object.prototype.toString.call(wrapped)",
                    EvalOptions::default()
                )
                .unwrap(),
            "[object Function]"
        );
        assert_eq!(
            engine
                .eval_to_string("wrapped()", EvalOptions::default())
                .unwrap(),
            "7"
        );
        engine
            .eval("wrapped = undefined;", EvalOptions::default())
            .unwrap();
        engine.collect_garbage();
        assert_eq!(engine.runtime().heap().realms.len(), 1);
    }

    struct Loader;

    impl ModuleLoader for Loader {
        fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
            let referrer = request.referrer();
            let specifier = request.specifier();
            let attributes = request.module_type();
            assert_eq!(
                (referrer, specifier, attributes),
                ("<ShadowRealm>", "example", None)
            );
            Ok(ResolvedModule::Source {
                name: "example".into(),
                source: "export let x = await 42; export function then() { throw 'namespace was assimilated'; }".into(),
            })
        }
    }

    #[test]
    fn import_value_waits_for_module_evaluation_without_assimilating_the_namespace() {
        let mut engine = JsEngine::new(Default::default()).unwrap();
        engine.set_module_loader(std::sync::Arc::new(Loader));
        engine.eval("var x = 'waiting'; new ShadowRealm().importValue('example', 'x').then(v => x = v, e => x = e.name);", EvalOptions::default()).unwrap();
        engine.collect_garbage();
        engine.run_jobs().unwrap();
        assert_eq!(
            engine.eval_to_string("x", EvalOptions::default()).unwrap(),
            "42"
        );
        engine.collect_garbage();
        assert_eq!(engine.runtime().heap().realms.len(), 1);
    }
}
