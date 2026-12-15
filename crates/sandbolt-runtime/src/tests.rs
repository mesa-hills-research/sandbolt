use std::cell::Cell;

use crate::atom::{Atom, PropKey};
use crate::object::{ErrorKind, ObjectData, ObjectKind};
use crate::ops::{call, compare, convert, property::*, weak::*};
use crate::realm::NativeFn;
use crate::value::StrId;
use crate::vm::MiniOp as Op;
use crate::*;

/// A value that callbacks share with the test that installs them. Callbacks
/// are `Send`, so this stands in for `Rc<Cell<T>>`.
pub(crate) struct Shared<T>(std::sync::Arc<std::sync::Mutex<T>>);

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Copy> Shared<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(value)))
    }
    pub(crate) fn get(&self) -> T {
        *self.0.lock().unwrap()
    }
    pub(crate) fn set(&self, value: T) {
        *self.0.lock().unwrap() = value;
    }
    pub(crate) fn replace(&self, value: T) -> T {
        std::mem::replace(&mut *self.0.lock().unwrap(), value)
    }
}

const LENGTH: PropKey = PropKey::atom(Atom::LENGTH);
const MESSAGE: PropKey = PropKey::atom(Atom::MESSAGE);
const INDEX_0: PropKey = PropKey::index(0).unwrap();
const INDEX_3: PropKey = PropKey::index(3).unwrap();

fn string_id(value: Value) -> StrId {
    let ValueKind::String(id) = value.decode() else {
        panic!("expected a string, got {value:?}")
    };
    id
}

fn error_is(ctx: &mut ExecCtx<'_, '_>, error: Value, kind: ErrorKind, text: &str) {
    let error = ctx.root(error).unwrap();
    let id = ctx.get(error).as_object().unwrap();
    let ObjectData::Error(data) = &ctx.heap().object(id).data else {
        panic!("expected an Error")
    };
    assert_eq!(data.kind, kind);
    let text_id = string_id(get_property(ctx, error, MESSAGE).unwrap());
    assert!(ctx.heap().string_units(text_id).eq(text.encode_utf16()));
}

fn outer<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let callback = args.get(0).unwrap();
    let argument = args.get(1).unwrap();
    let forwarded = ctx.args(&[argument])?;
    let result = call::call(ctx, callback, this, forwarded)?;
    ctx.new_object()?;
    assert_eq!(result, ctx.get(argument));
    assert_eq!(get_property(ctx, this, LENGTH)?, Value::number(1.0));
    assert_eq!(get_property(ctx, this, INDEX_3)?, Value::UNDEFINED);
    Ok(result)
}

fn inner<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let one = ctx.root(Value::int32(1))?;
    assert!(set_property(ctx, this, LENGTH, one)?);
    let marker = ctx.intern_str("marker")?;
    assert!(set_property(ctx, this, marker, one)?);
    let wide = ctx.new_utf16(&[0xd800, 0xe000])?;
    assert_eq!(ctx.heap().string(string_id(ctx.get(wide))).len(), 2);
    let arg = args.get(0).unwrap();
    assert!(args.iter().map(|item| ctx.get(item)).eq([ctx.get(arg)]));
    Ok(ctx.get(arg))
}

static CALLBACKS: [NativeFn; 2] = [outer, inner];

#[test]
fn native_bytecode_native_reentry_keeps_arguments_and_mutated_receiver() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&CALLBACKS);
    let realm = runtime.default_realm();
    let before = runtime.heap().collection_count();
    runtime.with_scope(realm, |ctx| {
        let array = ctx.new_array().unwrap();
        let value = ctx.new_object().unwrap();
        assert!(set_property(ctx, array, INDEX_3, value).unwrap());
        let outer = ctx.new_native(NativeFnId(0), false).unwrap();
        let inner = ctx.new_native(NativeFnId(1), false).unwrap();
        let closure = ctx.args(&[inner]).unwrap();
        let script = ctx
            .new_bytecode(
                &[
                    Op::Capture(0),
                    Op::This,
                    Op::Arg(0),
                    Op::Call(1),
                    Op::Return,
                ],
                Args::empty(),
                closure,
                false,
            )
            .unwrap();
        let args = ctx.args(&[script, value]).unwrap();
        assert_eq!(call::call(ctx, outer, array, args).unwrap(), ctx.get(value));
        let marker = ctx.intern_str("marker").unwrap();
        assert_eq!(get_property(ctx, array, marker).unwrap(), Value::int32(1));
    });
    assert_eq!(runtime.vm.stack_len(), 0);
    assert_eq!(runtime.vm.frame_count(), 0);
    assert_eq!(runtime.vm.reentry_depth(), 0);
    #[cfg(feature = "gc_stress")]
    assert!(runtime.heap().collection_count() - before >= 12);
    #[cfg(not(feature = "gc_stress"))]
    assert_eq!(runtime.heap().collection_count(), before);
}

static TOO_LARGE: [u16; 256 * 1024] = [0xe000; 256 * 1024];
fn too_large(ctx: &mut ExecCtx<'_, '_>, _: Handle<'_>, _: Args<'_>) -> JsResult<Value> {
    ctx.charge_bytes(size_of_val(&TOO_LARGE))?;
    Ok(Value::UNDEFINED)
}
static OOM_NATIVE: [NativeFn; 1] = [too_large];

#[test]
fn hard_cap_oom_is_catchable_and_classification_is_not_the_message() {
    let limits = EngineLimits {
        heap_bytes: 96 * 1024,
        ..EngineLimits::default()
    };
    let mut runtime = Runtime::new(limits).unwrap();
    runtime.set_native_dispatch(&OOM_NATIVE);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let native = ctx.new_native(NativeFnId(0), false).unwrap();
        let this = ctx.root(Value::UNDEFINED).unwrap();
        let constants = ctx.args(&[native]).unwrap();
        let script = ctx
            .new_bytecode(
                &[
                    Op::Try {
                        target: 8,
                        finally: false,
                    },
                    Op::Constant(0),
                    Op::This,
                    Op::Call(0),
                    Op::Pop,
                    Op::EndTry,
                    Op::Push(Value::NULL),
                    Op::Return,
                    Op::Return,
                ],
                constants,
                Args::empty(),
                false,
            )
            .unwrap();
        assert_eq!(
            call::call(ctx, native, this, Args::empty()),
            Err(Abrupt::Thrown)
        );
        assert!(ctx.is_oom());
        let caught = call::call(ctx, script, this, Args::empty()).unwrap();
        assert!(!ctx.is_oom());
        error_is(ctx, caught, ErrorKind::Internal, "out of memory");
        let caught = ctx.root(caught).unwrap();
        let changed = ctx.new_string("changed").unwrap();
        assert!(set_property(ctx, caught, MESSAGE, changed).unwrap());
        assert_eq!(ctx.throw(caught), Abrupt::Thrown);
        assert!(ctx.is_oom());
        assert_eq!(
            get_property(ctx, caught, MESSAGE).unwrap(),
            ctx.get(changed)
        );
        assert!(delete_property(ctx, caught, MESSAGE).unwrap());
        assert!(prevent_extensions(ctx, caught).unwrap());
        assert_eq!(
            call::call(ctx, native, this, Args::empty()),
            Err(Abrupt::Thrown)
        );
        assert!(ctx.is_oom());
        error_is(
            ctx,
            ctx.pending_exception().unwrap(),
            ErrorKind::Internal,
            "out of memory",
        );
        assert!(ctx.heap().ledger.peak_bytes() <= limits.heap_bytes);
    });
}

#[test]
fn failpoint_sweep_reports_oom_until_every_growth_succeeds() {
    let limits = EngineLimits::default();
    let mut successes = 0;
    let mut failures = 0;
    for fail_at in 0..24 {
        let mut runtime = Runtime::new(limits).unwrap();
        let realm = runtime.default_realm();
        runtime.with_scope(realm, |ctx| {
            ctx.heap().ledger.fail_after(Some(fail_at));
            let result = (|| {
                let object = ctx.new_object()?;
                let key = ctx.intern_str("fresh key")?;
                let value = ctx.new_utf16(&[0x1337; 100])?;
                assert!(define_own_property(
                    ctx,
                    object,
                    key,
                    PropertyDescriptor::data(value)
                )?);
                let value = ctx.concat_strings(value, value)?;
                ctx.flatten_string(value)?;
                let retained = ctx.persist(object)?;
                assert_eq!(
                    ctx.runtime.release_persistent(retained),
                    Some(ctx.get(object))
                );
                Ok(())
            })();
            ctx.heap().ledger.fail_after(None);
            match result {
                Ok(()) => successes += 1,
                Err(Abrupt::Thrown) => {
                    failures += 1;
                    assert!(ctx.is_oom());
                    error_is(
                        ctx,
                        ctx.pending_exception().unwrap(),
                        ErrorKind::Internal,
                        "out of memory",
                    );
                    ctx.collect();
                }
                Err(Abrupt::Interrupted) => panic!("unexpected interruption"),
            }
            assert!(ctx.heap().ledger.peak_bytes() <= limits.heap_bytes);
        });
    }
    assert!(
        failures >= 8 && successes != 0,
        "{failures} failpoints, {successes} completions"
    );
}

thread_local! { static HITS: Cell<usize> = const { Cell::new(0) }; }
fn hit<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    HITS.with(|hits| hits.set(hits.get() + 1));
    Ok(args.get(0).map_or(Value::UNDEFINED, |arg| ctx.get(arg)))
}
static HIT_NATIVE: [NativeFn; 1] = [hit];

#[test]
fn interrupted_loop_bypasses_catch_and_finally() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&HIT_NATIVE);
    let mut polls = 0;
    runtime.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        polls == 30
    })));
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let native = ctx.new_native(NativeFnId(0), false).unwrap();
        let constants = ctx.args(&[native]).unwrap();
        let script = ctx
            .new_bytecode(
                &[
                    Op::Try {
                        target: 7,
                        finally: true,
                    },
                    Op::Try {
                        target: 3,
                        finally: false,
                    },
                    Op::Jump(2),
                    Op::Constant(0),
                    Op::This,
                    Op::Call(0),
                    Op::Throw,
                    Op::Constant(0),
                    Op::This,
                    Op::Call(0),
                    Op::Return,
                ],
                constants,
                Args::empty(),
                false,
            )
            .unwrap();
        let this = ctx.root(Value::UNDEFINED).unwrap();
        HITS.set(0);
        assert_eq!(
            call::call(ctx, script, this, Args::empty()),
            Err(Abrupt::Interrupted)
        );
        assert_eq!(HITS.get(), 0);
        assert!(ctx.pending_exception().is_none());
    });
    assert_eq!(runtime.vm.frame_count(), 0);
    assert_eq!(runtime.vm.stack_len(), 0);
}

#[test]
fn thrown_values_run_finally_and_propagate_to_catch() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&HIT_NATIVE);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let native = ctx.new_native(NativeFnId(0), false).unwrap();
        let constants = ctx.args(&[native]).unwrap();
        let script = ctx
            .new_bytecode(
                &[
                    Op::Try {
                        target: 10,
                        finally: false,
                    },
                    Op::Try {
                        target: 4,
                        finally: true,
                    },
                    Op::Push(Value::int32(42)),
                    Op::Throw,
                    Op::Constant(0),
                    Op::This,
                    Op::Call(0),
                    Op::Pop,
                    Op::ResumeThrow,
                    Op::Jump(9),
                    Op::Return,
                ],
                constants,
                Args::empty(),
                false,
            )
            .unwrap();
        let this = ctx.root(Value::UNDEFINED).unwrap();
        HITS.set(0);
        assert_eq!(
            call::call(ctx, script, this, Args::empty()),
            Ok(Value::int32(42))
        );
        assert_eq!(HITS.get(), 1);
    });
}

#[test]
fn javascript_recursion_hits_the_vm_stack_limit() {
    let limits = EngineLimits {
        stack_bytes: 512,
        ..EngineLimits::default()
    };
    let mut runtime = Runtime::new(limits).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let script = ctx
            .new_bytecode(
                &[Op::Callee, Op::This, Op::Call(0), Op::Return],
                Args::empty(),
                Args::empty(),
                false,
            )
            .unwrap();
        let this = ctx.root(Value::UNDEFINED).unwrap();
        assert_eq!(
            call::call(ctx, script, this, Args::empty()),
            Err(Abrupt::Thrown)
        );
        assert!(!ctx.is_oom());
        error_is(
            ctx,
            ctx.pending_exception().unwrap(),
            ErrorKind::Range,
            "Maximum call stack size exceeded",
        );
    });
    assert_eq!(runtime.vm.frame_count(), 0);
    assert_eq!(runtime.vm.stack_len(), 0);
}

fn make_object(ctx: &mut ExecCtx<'_, '_>, _: Handle<'_>, _: Args<'_>) -> JsResult<Value> {
    let object = ctx.new_object()?;
    Ok(ctx.get(object))
}
static MAKE_NATIVE: [NativeFn; 1] = [make_object];

#[test]
fn bytecode_native_and_construct_use_the_callee_realm() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&MAKE_NATIVE);
    let first = runtime.default_realm();
    let second = runtime.create_realm().unwrap();
    let first_proto = runtime.heap().realm(first).object_proto;
    let second_proto = runtime.heap().realm(second).object_proto;
    assert_ne!(first_proto, second_proto);
    assert_ne!(
        runtime.heap().realm(first).global_object,
        runtime.heap().realm(second).global_object
    );
    let function = runtime.with_scope(second, |ctx| {
        let native = ctx.new_native(NativeFnId(0), false).unwrap();
        let constants = ctx.args(&[native]).unwrap();
        let script = ctx
            .new_bytecode(
                &[Op::Constant(0), Op::This, Op::Call(0), Op::Return],
                constants,
                Args::empty(),
                true,
            )
            .unwrap();
        ctx.persist(script).unwrap()
    });
    runtime.with_scope(first, |ctx| {
        let script = ctx.get_persistent(&function).unwrap().unwrap();
        let this = ctx.root(Value::UNDEFINED).unwrap();
        let object = call::call(ctx, script, this, Args::empty()).unwrap();
        let object = ctx.root(object).unwrap();
        assert_eq!(get_prototype_of(ctx, object).unwrap(), Some(second_proto));
        let bound = ctx.bind_function(script, this, Args::empty()).unwrap();
        let constructed = call::construct(ctx, bound, Args::empty(), bound).unwrap();
        let constructed = ctx.root(constructed).unwrap();
        assert_eq!(
            get_prototype_of(ctx, constructed).unwrap(),
            Some(second_proto)
        );
        let local = ctx.new_object().unwrap();
        assert_eq!(get_prototype_of(ctx, local).unwrap(), Some(first_proto));
    });
    runtime.release_persistent(function).unwrap();
}

#[test]
fn weak_maps_reach_ephemeron_fixpoint_and_drop_unreachable_cycles() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let first = ctx.mut_root(Value::UNDEFINED).unwrap();
        let map_b = new_weak_map(ctx).unwrap();
        let map_a = new_weak_map(ctx).unwrap();
        let (map_a, map_b) = (ctx.get(map_a), ctx.get(map_b));
        let (a, b, c) = ctx.with_scope(|ctx| {
            let map_a = ctx.root(map_a).unwrap();
            let map_b = ctx.root(map_b).unwrap();
            let a = ctx.new_object().unwrap();
            let b = ctx.new_object().unwrap();
            let c = ctx.new_object().unwrap();
            weak_map_set(ctx, map_b, b, c).unwrap();
            weak_map_set(ctx, map_a, a, b).unwrap();
            weak_map_set(ctx, map_b, c, a).unwrap();
            (
                ctx.get(a).as_object().unwrap(),
                ctx.get(b).as_object().unwrap(),
                ctx.get(c).as_object().unwrap(),
            )
        });
        ctx.set(&first, Value::object(a));
        ctx.collect();
        assert!(ctx.heap().objects.get_weak(b).is_some());
        assert!(ctx.heap().objects.get_weak(c).is_some());
        ctx.set(&first, Value::UNDEFINED);
        ctx.collect();
        for id in [a, b, c] {
            assert!(ctx.heap().objects.get_weak(id).is_none());
        }
    });
}

#[test]
fn symbols_are_weak_keys_and_deref_keeps_the_target_for_the_job() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let map = new_weak_map(ctx).unwrap();
        let map = ctx.get(map);
        let (reference, sym) = ctx.with_scope(|ctx| {
            let map = ctx.root(map).unwrap();
            let symbol = ctx.new_symbol(None, false).unwrap();
            let reference = new_weak_ref(ctx, symbol).unwrap();
            let value = ctx.root(Value::int32(7)).unwrap();
            weak_map_set(ctx, map, symbol, value).unwrap();
            assert_eq!(weak_map_get(ctx, map, symbol).unwrap(), Value::int32(7));
            (ctx.get(reference), ctx.get(symbol))
        });
        let reference = ctx.root(reference).unwrap();
        ctx.collect();
        assert_eq!(weak_ref_deref(ctx, reference).unwrap(), sym);
        ctx.clear_kept_objects();
        assert_eq!(weak_ref_deref(ctx, reference).unwrap(), sym);
        ctx.collect();
        assert_eq!(weak_ref_deref(ctx, reference).unwrap(), sym);
        ctx.clear_kept_objects();
        ctx.collect();
        assert_eq!(weak_ref_deref(ctx, reference).unwrap(), Value::UNDEFINED);
        let name = ctx.new_string("registered").unwrap();
        let registered = ctx.symbol_for(name).unwrap();
        let again = ctx.symbol_for(name).unwrap();
        assert_eq!(ctx.get(again), ctx.get(registered));
        let map = ctx.root(map).unwrap();
        let value = ctx.root(Value::int32(7)).unwrap();
        assert_eq!(
            weak_map_set(ctx, map, registered, value),
            Err(Abrupt::Thrown)
        );
        assert_eq!(new_weak_ref(ctx, registered).err(), Some(Abrupt::Thrown));
    });
}

#[test]
fn many_weak_refs_in_one_job_take_time_linear_in_their_number() {
    use std::time::{Duration, Instant};

    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    // It needs collections only at their normal pace.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let started = Instant::now();
    let result = engine.eval_to_string(
        "var refs = 0;\n\
         for (let i = 0; i < 80000; i++) if (new WeakRef({}).deref()) refs++;\n\
         refs",
        crate::api::EvalOptions::default(),
    );
    assert_eq!(result, Ok("80000".into()));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    // The job's end let the targets go.
    assert!(engine.runtime().heap().kept_objects.is_empty());
}

#[test]
fn finalization_queues_cleanup_without_allocating_or_calling_javascript() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&HIT_NATIVE);
    HITS.set(0);
    let registry = runtime.with_scope(runtime.default_realm(), |ctx| {
        let callback = ctx.new_native(NativeFnId(0), false).unwrap();
        let registry = new_finalization_registry(ctx, callback).unwrap();
        let persistent = ctx.persist(registry).unwrap();
        let raw = ctx.get(registry);
        ctx.with_scope(|ctx| {
            let registry = ctx.root(raw).unwrap();
            let target = ctx.new_object().unwrap();
            let held = ctx.new_string("hold me").unwrap();
            finalization_register(ctx, registry, target, held, None).unwrap();
        });
        persistent
    });
    runtime.heap().ledger.fail_after(Some(0));
    runtime.collect();
    assert_eq!(runtime.queued_jobs(), 1);
    assert_eq!(HITS.get(), 0);
    let job = runtime.job_queue[0];
    assert!(
        runtime
            .heap()
            .string_units(string_id(job.argument))
            .eq("hold me".encode_utf16())
    );
    assert_eq!(
        runtime.heap().ledger.charge_bytes(1),
        Err(crate::ledger::AllocError::Failpoint)
    );
    runtime.release_persistent(registry).unwrap();
    runtime.collect();
    assert_eq!(runtime.run_one_job(), Ok(true));
    assert_eq!(runtime.run_one_job(), Ok(false));
    assert_eq!(HITS.get(), 1);
}

#[test]
fn registrations_follow_register_unregister_and_collection() {
    use crate::api::{EvalOptions, JsEngine};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    engine.runtime().heap().ledger.set_gc_threshold(usize::MAX);
    engine
        .eval(
            "var registry = new FinalizationRegistry(() => {});\n\
             var dropped = new FinalizationRegistry(() => {});\n\
             var token = {}, kept = {};\n\
             registry.register(kept, 1, token);\n\
             registry.register({}, 2);\n\
             registry.register(kept, 3);\n\
             dropped.register(kept, 4);\n\
             dropped.register(kept, 5);\n\
             dropped = null;\n\
             registry.unregister(token);",
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(engine.runtime().heap().registrations, 4);
    engine.collect_garbage();
    // The dropped registry took its entries along, and the lost target's
    // entry became a job.
    assert_eq!(engine.runtime().heap().registrations, 1);
    assert_eq!(engine.runtime().queued_jobs(), 1);
}

#[test]
fn queueing_a_job_takes_no_longer_with_many_live_objects() {
    use std::time::{Duration, Instant};

    let limits = EngineLimits {
        heap_bytes: 256 << 20,
        ..EngineLimits::default()
    };
    let mut engine = crate::api::JsEngine::new(limits).unwrap();
    // It needs collections only at their normal pace.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let started = Instant::now();
    let result = engine.eval_to_string(
        "var live = [];\n\
         for (let i = 0; i < 200000; i++) live.push({});\n\
         var ran = 0;\n\
         for (let i = 0; i < 5000; i++) {\n\
             queueMicrotask(() => ran++);\n\
             Promise.resolve(i).then(() => ran++);\n\
         }\n\
         live.length",
        crate::api::EvalOptions::default(),
    );
    assert_eq!(result, Ok("200000".into()));
    engine.run_jobs().unwrap();
    let ran = engine.eval_to_string("ran", crate::api::EvalOptions::default());
    assert_eq!(ran, Ok("10000".into()));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn a_long_job_queue_runs_in_time_linear_in_its_length() {
    use std::time::{Duration, Instant};

    // Taking each job from the front of a million used to move the rest.
    const JOBS: usize = 1_000_000;
    let limits = EngineLimits {
        heap_bytes: 256 << 20,
        ..EngineLimits::default()
    };
    let mut runtime = Runtime::new(limits).unwrap();
    // It needs collections only at their normal pace.
    #[cfg(feature = "gc_stress")]
    runtime.set_gc_stress_interval(usize::MAX);
    runtime.set_native_dispatch(&HIT_NATIVE);
    HITS.set(0);
    let started = Instant::now();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let callback = ctx.new_native(NativeFnId(0), false).unwrap();
        let argument = ctx.root(Value::UNDEFINED).unwrap();
        for _ in 0..JOBS {
            ctx.enqueue_job(callback, argument).unwrap();
        }
    });
    assert_eq!(runtime.queued_jobs(), JOBS);
    runtime.run_jobs().unwrap();
    assert_eq!(HITS.get(), JOBS);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
}

#[test]
fn ropes_flatten_in_place_without_losing_surrogates() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let head = ctx.new_string("e\u{e9}").unwrap();
        let tail = ctx.new_utf16(&[0xd800, 0xdc00, 0xdfff]).unwrap();
        let string = ctx.concat_strings(head, tail).unwrap();
        let id = string_id(ctx.get(string));
        assert_eq!(ctx.heap().string(id).depth(), 1);
        for (index, unit) in [101, 233, 0xd800, 0xdc00, 0xdfff].into_iter().enumerate() {
            assert_eq!(
                crate::string::JsString::unit_at(&ctx.heap().strings, id, index as u32),
                Some(unit)
            );
        }
        ctx.flatten_string(string).unwrap();
        assert_eq!(ctx.heap().string(id).depth(), 0);
        assert!(
            ctx.heap()
                .string_units(id)
                .eq([101, 233, 0xd800, 0xdc00, 0xdfff])
        );
        let mut rope = tail;
        for _ in 0..80 {
            rope = ctx.concat_strings(head, rope).unwrap();
        }
        assert_eq!(ctx.heap().string(string_id(ctx.get(rope))).len(), 163);
    });
}

/// No string is longer than the heap cap could hold flat, so these tests of
/// the longest strings take a cap that could hold the longest wide one.
/// Ropes allocate no buffers of that size.
const ROOM_FOR_THE_LONGEST_STRINGS: usize = 2 * crate::string::MAX_STRING_LEN;

#[test]
fn ropes_stop_at_the_string_length_limit() {
    let max = crate::string::MAX_STRING_LEN;
    let mut runtime = Runtime::new(EngineLimits {
        heap_bytes: ROOM_FOR_THE_LONGEST_STRINGS,
        ..EngineLimits::default()
    })
    .unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        // Reach the maximum string length without allocating a buffer that
        // long. Build a rope of up to 32 flat pieces of 2^25 units and
        // slice one piece a unit short.
        let x = ctx.new_string("x").unwrap();
        let piece = ctx.new_latin1(&vec![b'x'; 1 << 25]).unwrap();
        let mut longest = ctx.string_slice(piece, 1, 1 << 25).unwrap();
        let mut half = piece;
        for i in 0..31 {
            longest = ctx.concat_strings(piece, longest).unwrap();
            if i < 15 {
                half = ctx.concat_strings(piece, half).unwrap();
            }
        }
        assert_eq!(
            ctx.heap().string(string_id(ctx.get(half))).len() as usize,
            1 << 29
        );
        assert_eq!(
            ctx.heap().string(string_id(ctx.get(longest))).len() as usize,
            max
        );

        let empty = ctx.new_string("").unwrap();
        let same = ctx.concat_strings(longest, empty).unwrap();
        assert_eq!(ctx.get(same), ctx.get(longest));
        for (left, right) in [(longest, x), (x, longest), (half, half), (longest, longest)] {
            assert!(matches!(
                ctx.concat_strings(left, right),
                Err(Abrupt::Thrown)
            ));
            assert!(!ctx.is_oom());
            let error = ctx.pending_exception().unwrap();
            error_is(ctx, error, ErrorKind::Range, "invalid string length");
            ctx.take_exception();
        }
    });
}

/// Every way a script joins strings throws the same RangeError past the
/// limit, and a string at the limit reads its length right.
#[test]
fn scripts_get_a_range_error_past_the_string_length_limit() {
    let mut engine = crate::api::JsEngine::new(EngineLimits {
        heap_bytes: ROOM_FOR_THE_LONGEST_STRINGS,
        ..EngineLimits::default()
    })
    .unwrap();
    let script = r#"
        // Ropes of up to 32 flat pieces of 2^25 units, one of them a slice
        // a unit short, without buffers that long.
        const piece = 'x'.repeat(2 ** 25), widePiece = '\u0100'.repeat(2 ** 25);
        let half = piece, longest = piece.slice(1), longestWide = widePiece.slice(1);
        for (let i = 0; i < 31; i++) {
            if (i < 15) half = piece + half;
            longest = piece + longest;
            longestWide = widePiece + longestWide;
        }
        const named = function () {};
        Object.defineProperty(named, 'name', { value: longest });
        const tagged = { [Symbol.toStringTag]: longest };
        const failed = [];
        const cases = {
            plus: () => longest + 'y',
            plusLeft: () => 'y' + longest,
            plusWide: () => longestWide + 'y',
            plusNumber: () => longest + 1,
            doubled: () => half + half,
            template: () => `${longest}y`,
            templateParts: () => `a${half}b${half}`,
            addAssign: () => { let s = longest; s += 'y'; return s; },
            concatOne: () => longest.concat('y'),
            concatTwo: () => longest.concat('y', 'z'),
            concatCall: () => String.prototype.concat.call(longest, 'y'),
            join: () => ['ab', longest].join(''),
            joinSeparator: () => ['a', 'b'].join(longest),
            typedJoin: () => new Uint8Array(2).join(longest),
            iteratorJoin: () => ['ab', longest].values().join(''),
            replaceCallback: () => 'ba'.replace('a', () => longest),
            raw: () => String.raw({ raw: ['a', 'b'] }, longest),
            objectTag: () => Object.prototype.toString.call(tagged),
            symbol: () => Symbol(longest).toString(),
            error: () => String(new Error(longest)),
            errorName: () => { const e = new Error('x'); e.name = longest; return e.toString(); },
            bound: () => named.bind().name,
            regexpSource: () => RegExp.prototype.toString.call({ source: longest, flags: 'g' }),
            repeat: () => 'ab'.repeat(2 ** 29),
            padEnd: () => 'a'.padEnd(2 ** 30),
        };
        for (const [name, make] of Object.entries(cases)) {
            try {
                const s = make();
                failed.push(name + ' made ' + s.length);
            } catch (e) {
                if (!(e instanceof RangeError) || e.message !== 'invalid string length') {
                    failed.push(name + ' threw ' + e);
                }
            }
        }
        [longest.length, longestWide.length, failed.join('; ')].join('|');
    "#;
    assert_eq!(
        engine
            .eval_to_string(script, crate::api::EvalOptions::default())
            .unwrap(),
        "1073741823|1073741823|"
    );
}

/// However ropes share their sides, no string is longer than the heap cap
/// could hold flat, so reading every unit of a string costs work bounded by
/// the cap. A join past that throws the RangeError for a string's length.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn rope_lengths_are_bounded_by_the_heap_cap() {
    let heap_bytes = 8 << 20;
    let mut engine = crate::api::JsEngine::new(EngineLimits {
        heap_bytes,
        ..EngineLimits::default()
    })
    .unwrap();
    // Each way catches its error and the next goes on.
    engine.set_out_of_memory_stops(false);
    let script = r#"
        const side = 65536;
        const long = 'p'.repeat(side), under = 'q'.repeat(side - 1);
        const wide = '\u0100'.repeat(side), slicing = 'y'.repeat(2 * side + 2);
        let longest;
        const see = s => { if (s.length > longest) longest = s.length; return s; };
        const ways = {
            doubling() { let t = long; for (;;) t = see(t + t); },
            doublingSmall() { let t = 'x'; for (;;) t = see(t + t); },
            fibonacci() { let a = long, b = long + 'x'; for (;;) [a, b] = [b, see(a + b)]; },
            append() { let t = long; for (;;) t = see(t + long); },
            prepend() { let t = long; for (;;) t = see(long + t); },
            alternate() { let t = long; for (let i = 0; ; i++) t = see(i & 1 ? t + long : long + t); },
            appendUnder() { let t = under; for (;;) t = see(t + under); },
            appendWide() { let t = long; for (;;) t = see(t + wide); },
            mixedDoubling() { let t = wide; for (let i = 0; ; i++) t = see(i % 3 ? t + t : long + t); },
            sharedSide() {
                let base = long;
                for (;;) { const a = see(base + under), b = see(under + base); base = see(a + b); }
            },
            slices() { let t = slicing.slice(1); for (;;) t = see(t + slicing.slice(2)); },
            shortSlices() { let t = slicing.slice(1, side); for (;;) t = see(t + slicing.slice(2, side + 1)); },
        };
        const results = [];
        for (const [name, grow] of Object.entries(ways)) {
            longest = 0;
            try {
                grow();
            } catch (e) {
                results.push(name + ' ' + e + ' ' + longest);
            }
        }
        results.join('\n');
    "#;
    let results = engine
        .eval_to_string(script, crate::api::EvalOptions::default())
        .unwrap();
    let lines: Vec<_> = results.lines().collect();
    assert_eq!(lines.len(), 12, "{results}");
    // Appending short pieces flattens the string every 33 joins. The
    // previous copy is still live, so memory runs out before the length
    // limit.
    let runs_out = [
        "append",
        "prepend",
        "alternate",
        "appendUnder",
        "shortSlices",
    ];
    for line in lines {
        let (way, longest) = line.rsplit_once(' ').unwrap();
        let error = if runs_out.contains(&way.split_once(' ').unwrap().0) {
            "InternalError: out of memory"
        } else {
            "RangeError: invalid string length"
        };
        assert!(way.ends_with(error), "{line}");
        let bound = if way.contains("Wide") || way.starts_with("mixed") {
            heap_bytes / 2
        } else {
            heap_bytes
        };
        assert!(longest.parse::<usize>().unwrap() <= bound, "{line}");
    }
    assert_eq!(engine.out_of_memory_count(), runs_out.len() as u64);
}

/// Repeating, padding, and joining throw a RangeError before copying their
/// inputs if the result would exceed the heap cap as a flat string. Each
/// code unit costs one byte unless any unit exceeds 0xFF. In that case
/// every unit costs two bytes. A Latin-1 string can still fit past half the
/// cap even when polling for a stop.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn string_builders_throw_a_range_error_past_the_cap() {
    let heap_bytes = 8 << 20;
    let mut engine = crate::api::JsEngine::new(EngineLimits {
        heap_bytes,
        ..EngineLimits::default()
    })
    .unwrap();
    // An out-of-memory error would be caught and shown too.
    engine.set_out_of_memory_stops(false);
    engine.set_interrupt_handler(Some(Box::new(|| false)));
    let script = format!(
        r#"
        const cap = {heap_bytes}, mib = 'x'.repeat(1 << 20), wide = '\u0100'.repeat(1 << 19);
        const tries = [
            () => 'x'.repeat(cap + 1),
            () => '\u0100'.repeat(cap / 2 + 1),
            () => 'x'.padEnd(cap + 1),
            () => 'x'.padStart(cap / 2 + 1, '\u0100'),
            () => '\u0100'.padEnd(cap / 2 + 1),
            () => mib.concat(mib, mib, mib, mib, mib, mib, mib, mib),
            () => wide.concat(wide, wide, wide, wide, wide, wide, wide, wide),
            () => mib + mib + mib + mib + mib + mib + mib + mib + mib,
            () => {{ const half = 'x'.repeat(cap / 2); return ['x', half + half].join(''); }},
            () => ['\u0100', 'x'.repeat(cap / 2)].join(''),
            () => {{ const column = 'x'.repeat(cap / 2); return column.repeat(3); }},
            () => {{ const column = 'x'.repeat(cap / 2); return column.padEnd(cap + 1); }},
            () => {{ const column = 'x'.repeat(cap / 2); return '\u0100'.padEnd(cap / 2 + 1, column); }},
            () => 'x'.repeat(cap * 5 / 8).length,
            () => 'x'.padStart(cap * 5 / 8).length,
        ];
        tries.map(f => {{ try {{ return String(f()); }} catch (e) {{ return String(e); }} }}).join('\n');
    "#
    );
    let results = engine
        .eval_to_string(&script, crate::api::EvalOptions::default())
        .unwrap();
    let too_long = "RangeError: invalid string length";
    let fits = (heap_bytes * 5 / 8).to_string();
    let mut expected = vec![too_long; 13];
    expected.extend([fits.as_str(), fits.as_str()]);
    assert_eq!(results.lines().collect::<Vec<_>>(), expected);
    assert_eq!(engine.out_of_memory_count(), 0);
}

/// Strings compare and hash by their units, however ropes split them into
/// pieces and whatever width each piece is stored in.
#[test]
fn strings_compare_and_hash_by_units_across_pieces() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let script = r#"
        const parts = ['ab', 'c\u0100d', 'efgh'.repeat(40), '\u00e9xyz', 'q'.repeat(70000), 'w\u0101'];
        const flat = parts.join('');
        let left = '';
        for (const part of parts) left = left + part;
        let right = '';
        for (let i = parts.length - 1; i >= 0; i--) right = parts[i] + right;
        const sliced = ('#' + flat + '#').slice(1, -1);
        const ways = [flat, left, right, sliced];
        const pairs = [];
        for (const a of ways) {
            for (const b of ways) {
                pairs.push([a === b, a < b, a + '\u00ff' < b + '\u0100', a + 'b' > b + 'a',
                            new Set([a]).has(b), new Map([[a, 1]]).get(b) === 1,
                            ({ [a]: 1 })[b] === 1].join());
            }
        }
        const wrong = pairs.filter(pair => pair !== 'true,false,true,true,true,true,true');
        const shorter = flat.slice(0, -1);
        [wrong.length, shorter < left, left > shorter, shorter !== left,
         new Set([shorter]).has(left)].join();
    "#;
    assert_eq!(
        engine
            .eval_to_string(script, crate::api::EvalOptions::default())
            .unwrap(),
        "0,true,true,true,false"
    );
}

/// However ropes share their sides, a string has at most
/// `(MAX_ROPE_DEPTH + 2) * LONG_ROPE` pieces, so code that reads it a piece
/// at a time costs about what reading its units does.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn ropes_hold_few_pieces() {
    use crate::string::{LONG_ROPE, MAX_ROPE_DEPTH, StringChunks};

    let mut engine = crate::api::JsEngine::new(EngineLimits {
        heap_bytes: 256 << 20,
        ..EngineLimits::default()
    })
    .unwrap();
    let script = r#"
        var built = [];
        // Joined wide strings stay ropes, so these pieces hold a unit each.
        let wide = '\u0100';
        for (let i = 0; i < 22; i++) wide = wide + wide;
        built.push(wide);
        let narrow = 'x';
        for (let i = 0; i < 24; i++) narrow = narrow + narrow;
        built.push(narrow);
        // A long piece and 31 one-unit pieces, doubled.
        let chain = 'y'.repeat(70000);
        for (let i = 0; i < 31; i++) chain += '\u0101';
        for (let i = 0; i < 6; i++) chain = chain + chain;
        built.push(chain);
        let [a, b] = ['\u0102', '\u0103' + '\u0104'];
        for (let i = 0; i < 30; i++) [a, b] = [b, a + b];
        built.push(b);
        let mixed = '\u0105';
        for (let i = 0; i < 20; i++) mixed = i % 2 ? mixed + mixed : 'z' + mixed + mixed;
        built.push(mixed);
    "#;
    engine
        .eval(script, crate::api::EvalOptions::default())
        .unwrap();
    let runtime = engine.runtime_mut();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
        let key = ctx.intern_str("built").unwrap();
        let built = get_property(ctx, global, key).unwrap();
        let built = ctx.root(built).unwrap();
        for index in 0..5 {
            let value = get_property(ctx, built, PropKey::index(index).unwrap()).unwrap();
            let id = string_id(value);
            let pieces = StringChunks::new(&ctx.heap().strings, id).count();
            let len = ctx.heap().string(id).len();
            assert!(len > 1 << 20, "string {index} has {len} units");
            assert!(
                pieces <= (usize::from(MAX_ROPE_DEPTH) + 2) * LONG_ROPE,
                "string {index} of {len} units has {pieces} pieces"
            );
        }
    });
}

/// Flattening a long rope copies it a run at a time and polls for a stop
/// as it goes, Latin-1 or wide.
#[test]
fn flattening_a_long_rope_polls() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let options = crate::api::EvalOptions::default();
    let units = 32 << 16;
    for piece in ["'a'", "'\\u0100'"] {
        engine
            .eval(
                &format!(
                    "var piece = {piece}.repeat(1 << 16), s = piece;
                     for (var i = 1; i < 32; i++) s += piece;"
                ),
                options.clone(),
            )
            .unwrap();
        let polls = Shared::new(0usize);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                false
            }
        })));
        assert_eq!(
            engine
                .eval_to_string("s.slice(1, 3000).length + s.length", options.clone())
                .unwrap(),
            (2999 + units).to_string()
        );
        assert!(
            polls.get() >= units / crate::string::POLL_UNITS,
            "{piece}: {} polls",
            polls.get()
        );
        engine.set_interrupt_handler(None);
    }
}

#[test]
fn template_substitutions_stay_out_of_the_atom_table() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let script = r#"
        var text = 'fresh ' + Math.random();
        var joined = `<${text}>${7}${{ toString: () => 'o' }}`;
        var key = 'key ' + Math.random();
        var object = { [key]: 1 };
    "#;
    engine
        .eval(script, crate::api::EvalOptions::default())
        .unwrap();
    let runtime = engine.runtime_mut();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
        let mut string = |name| {
            let key = ctx.intern_str(name).unwrap();
            string_id(get_property(ctx, global, key).unwrap())
        };
        let (text, joined, key) = (string("text"), string("joined"), string("key"));
        let heap = ctx.heap();
        let units = |id| String::from_utf16(&heap.string_units(id).collect::<Vec<_>>()).unwrap();
        assert_eq!(units(joined), format!("<{}>7o", units(text)));
        assert_eq!(heap.atoms.find(&heap.strings, text), None);
        assert!(heap.atoms.find(&heap.strings, key).is_some());
    });
}

#[test]
fn deletes_turn_a_shape_to_dictionary_mode_on_the_fourth() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let object = ctx.new_object().unwrap();
        let mut keys = Vec::new();
        for i in 0..12 {
            let key = ctx.intern_str(&format!("k{i}")).unwrap();
            let value = ctx.root(Value::int32(i)).unwrap();
            assert!(
                define_own_property(ctx, object, key, PropertyDescriptor::data(value)).unwrap()
            );
            keys.push(key);
        }
        let id = ctx.get(object).as_object().unwrap();
        for (deleted, &key) in keys.iter().take(4).enumerate() {
            let before = ctx.heap().object(id).shape;
            assert!(delete_property(ctx, object, key).unwrap());
            let after = ctx.heap().object(id).shape;
            assert_ne!(after, before);
            assert_eq!(ctx.heap().shape(after).is_dictionary(), deleted == 3);
        }
        assert_eq!(
            ctx.heap().shape(ctx.heap().object(id).shape).live_count(),
            8
        );
    });
}

#[test]
fn primitive_string_length_read_does_not_allocate_a_wrapper() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let string = ctx.new_string("😀").unwrap();
        let objects = ctx.heap().objects.len();
        assert_eq!(
            get_property(ctx, string, LENGTH).unwrap().as_number(),
            Some(2.0)
        );
        assert_eq!(ctx.heap().objects.len(), objects);
    });
}

#[test]
fn numeric_inline_keys_do_not_allocate_strings() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        for (number, index) in [(Value::int32(3), 3), (Value::number(-0.0), 0)] {
            let value = ctx.root(number).unwrap();
            let strings = ctx.heap().strings.len();
            assert_eq!(
                convert::to_property_key(ctx, value).unwrap(),
                PropKey::index(index).unwrap()
            );
            assert_eq!(ctx.heap().strings.len(), strings);
        }
    });
}

#[test]
fn ordered_keys_fast_array_downgrade_and_prototype_invalidation() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    let realm = runtime.default_realm();
    let other = runtime.create_realm().unwrap();
    runtime.with_scope(realm, |ctx| {
        let array = ctx.new_array().unwrap();
        let value = ctx.root(Value::int32(42)).unwrap();
        let name = ctx.intern_str("named").unwrap();
        let sym = ctx.new_symbol(None, false).unwrap();
        let sym = convert::to_property_key(ctx, sym).unwrap();
        let large = ctx.intern_str("2147483648").unwrap();
        for key in [INDEX_3, sym, name, INDEX_0, large] {
            assert!(set_property(ctx, array, key, value).unwrap());
        }
        let keys = own_property_keys(ctx, array).unwrap();
        assert_eq!(&*keys, &[INDEX_0, INDEX_3, large, LENGTH, name, sym]);
        let id = ctx.get(array).as_object().unwrap();
        assert!(
            !ctx.heap()
                .object(id)
                .flags
                .contains(crate::object::ObjectFlags::FAST_ARRAY)
        );
        let proto = ctx.root(Value::object(ctx.realm().array_proto)).unwrap();
        assert!(set_property(ctx, proto, INDEX_0, value).unwrap());
        assert!(!ctx.realm().std_array_prototype_intact);
        assert!(ctx.heap().realm(other).std_array_prototype_intact);
    });
}

#[test]
fn numeric_abstract_operations_keep_signed_zero_and_bigint_precision() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let neg_zero = ctx.root(Value::number(-0.0)).unwrap();
        let zero = ctx.root(Value::int32(0)).unwrap();
        assert!(!compare::same_value(ctx, neg_zero, zero));
        assert!(compare::same_value_zero(ctx, neg_zero, zero));
        let bigint = ctx.root(Value::short_bigint(0x1234).unwrap()).unwrap();
        let text = ctx.new_string(" \u{feff}0x1234\n").unwrap();
        assert!(compare::abstract_eq(ctx, bigint, text).unwrap());
        assert_eq!(convert::to_number(ctx, text).unwrap(), 0x1234 as f64);
        let fractional = ctx.root(Value::number(-0.5)).unwrap();
        assert_eq!(
            compare::abstract_relational(ctx, zero, fractional, false).unwrap(),
            Some(false)
        );
        let rest = ctx.root(Value::number(-1.0)).unwrap();
        assert_eq!(convert::to_uint32(ctx, rest).unwrap(), u32::MAX);
        let boxed = convert::to_object(ctx, rest).unwrap();
        assert_eq!(convert::to_number(ctx, boxed).unwrap(), -1.0);
        let object = ctx.new_object().unwrap();
        let text = convert::to_string(ctx, object).unwrap();
        assert!(
            ctx.heap()
                .string_units(string_id(ctx.get(text)))
                .eq("[object Object]".encode_utf16())
        );
    });
}

#[test]
fn promise_fulfillment_keeps_its_callback_and_argument_until_the_job() {
    use crate::ops::promise::*;
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&HIT_NATIVE);
    HITS.set(0);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let promise = new_promise(ctx).unwrap();
        let raw_promise = ctx.get(promise);
        ctx.with_scope(|ctx| {
            let promise = ctx.root(raw_promise).unwrap();
            let callback = ctx.new_native(NativeFnId(0), false).unwrap();
            react_to_fulfillment(ctx, promise, callback).unwrap();
        });
        ctx.collect();
        let result = ctx.new_string("ready").unwrap();
        fulfill(ctx, promise, result).unwrap();
        fulfill(ctx, promise, result).unwrap();
    });
    assert_eq!(runtime.queued_jobs(), 1);
    assert_eq!(HITS.get(), 0);
    runtime.collect();
    assert!(
        runtime
            .heap()
            .string_units(string_id(runtime.job_queue[0].argument))
            .eq("ready".encode_utf16())
    );
    assert_eq!(runtime.run_one_job(), Ok(true));
    assert_eq!(HITS.get(), 1);
}

fn reenter<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let self_ref = args.get(0).unwrap();
    call::call(ctx, self_ref, self_ref, args)
}
static REENTER_NATIVE: [NativeFn; 1] = [reenter];

#[test]
fn native_recursion_hits_the_reentry_limit() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&REENTER_NATIVE);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let native = ctx.new_native(NativeFnId(0), false).unwrap();
        let args = ctx.args(&[native]).unwrap();
        assert_eq!(call::call(ctx, native, native, args), Err(Abrupt::Thrown));
        error_is(
            ctx,
            ctx.pending_exception().unwrap(),
            ErrorKind::Range,
            "Maximum call stack size exceeded",
        );
    });
    assert_eq!(runtime.vm.reentry_depth(), 0);
}

fn get_trap<'s>(ctx: &mut ExecCtx<'_, 's>, _this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let key = string_id(ctx.get(args.get(1).unwrap()));
    assert!(ctx.heap().string_units(key).eq("read me".encode_utf16()));
    let receiver = args.get(2).unwrap();
    let id = ctx.object_id(receiver)?;
    assert!(matches!(ctx.heap().object(id).data, ObjectData::Proxy(_)));
    ctx.new_string("allocation inside trap")?;
    Ok(Value::int32(42))
}
static GET_NATIVE: [NativeFn; 1] = [get_trap];

#[test]
fn proxy_get_trap_receives_the_original_receiver_and_cannot_change_frozen_data() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&GET_NATIVE);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let target = ctx.new_object().unwrap();
        let handler = ctx.new_object().unwrap();
        let trap = ctx.new_native(NativeFnId(0), false).unwrap();
        let get = ctx.intern_str("get").unwrap();
        assert!(set_property(ctx, handler, get, trap).unwrap());
        let key = ctx.intern_str("read me").unwrap();
        let proxy = new_proxy(ctx, target, handler).unwrap();
        assert_eq!(get_property(ctx, proxy, key).unwrap(), Value::int32(42));
        let other = ctx.root(Value::int32(1)).unwrap();
        assert!(
            define_own_property(
                ctx,
                target,
                key,
                PropertyDescriptor {
                    value: Some(other),
                    ..PropertyDescriptor::default()
                }
            )
            .unwrap()
        );
        assert_eq!(get_property(ctx, proxy, key), Err(Abrupt::Thrown));
        revoke_proxy(ctx, proxy).unwrap();
        assert_eq!(get_property(ctx, proxy, key), Err(Abrupt::Thrown));
    });
}

#[test]
fn html_dda_is_falsy_and_loosely_equal_to_nullish_values() {
    use crate::object::ObjectFlags;
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let object = ctx
            .make_object(
                Some(ctx.realm().object_proto),
                ObjectFlags::IS_HTML_DDA,
                |_| Ok(ObjectKind::Ordinary),
            )
            .unwrap();
        assert!(!convert::to_boolean(ctx, object));
        assert_eq!(convert::typeof_str(ctx, object), "undefined");
        for nullish in [Value::NULL, Value::UNDEFINED] {
            let nullish = ctx.root(nullish).unwrap();
            assert!(compare::abstract_eq(ctx, object, nullish).unwrap());
            assert!(compare::abstract_eq(ctx, nullish, object).unwrap());
            assert!(!compare::strict_eq(ctx, object, nullish));
        }
    });
}

#[test]
fn proxy_handler_lookup_uses_the_reentry_limit() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let target = ctx.new_object().unwrap();
        let mut handler = ctx.new_object().unwrap();
        for _ in 0..crate::vm::MAX_REENTRY_DEPTH + 3 {
            handler = new_proxy(ctx, target, handler).unwrap();
        }
        assert_eq!(get_property(ctx, handler, MESSAGE), Err(Abrupt::Thrown));
        error_is(
            ctx,
            ctx.pending_exception().unwrap(),
            ErrorKind::Range,
            "Maximum call stack size exceeded",
        );
    });
}

#[test]
fn unchanged_accessor_does_not_allocate() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let object = ctx.new_object().unwrap();
        let getter = ctx.root(Value::UNDEFINED).unwrap();
        let key = ctx.intern_str("accessor").unwrap();
        let desc = PropertyDescriptor {
            get: Some(getter),
            ..PropertyDescriptor::default()
        };
        assert!(define_own_property(ctx, object, key, desc).unwrap());
        while ctx.heap().accessors.len() < ctx.heap().accessors.capacity() {
            let other = ctx.new_object().unwrap();
            assert!(define_own_property(ctx, other, key, desc).unwrap());
        }
        ctx.heap().ledger.fail_after(Some(0));
        assert_eq!(define_own_property(ctx, object, key, desc), Ok(true));
        assert_eq!(
            ctx.heap().ledger.charge_bytes(1),
            Err(crate::ledger::AllocError::Failpoint)
        );
    });
}

#[test]
fn allocation_retries_after_collecting_at_the_cap() {
    let limits = EngineLimits {
        heap_bytes: 96 * 1024,
        ..EngineLimits::default()
    };
    let mut runtime = Runtime::new(limits).unwrap();
    #[cfg(feature = "gc_stress")]
    runtime.set_gc_stress_interval(usize::MAX);
    runtime.heap().ledger.set_gc_threshold(usize::MAX);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let ledger = &ctx.heap().ledger;
        let remaining = limits.heap_bytes - ledger.reserve_bytes() - ledger.used_bytes();
        let units = &TOO_LARGE[..remaining * 3 / 8];
        let dead = ctx.with_scope(|ctx| {
            let value = ctx.new_utf16(units).unwrap();
            string_id(ctx.get(value))
        });
        let before = ctx.heap().collection_count();
        assert!(ctx.heap().strings.get_weak(dead).is_some());
        let live = ctx.new_utf16(units).unwrap();
        assert_eq!(ctx.heap().collection_count(), before + 1);
        assert!(ctx.heap().strings.get_weak(dead).is_none());
        assert_eq!(
            ctx.heap().string(string_id(ctx.get(live))).len() as usize,
            units.len()
        );
        assert!(ctx.heap().ledger.peak_bytes() <= limits.heap_bytes);
    });
}

#[test]
fn collection_prunes_weak_atoms_and_shape_transitions() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let anchor = ctx.new_object().unwrap();
        let anchor_id = ctx.object_id(anchor).unwrap();
        let base = ctx.heap().object(anchor_id).shape;
        let (atom, evolved) = ctx.with_scope(|ctx| {
            let object = ctx.new_object().unwrap();
            let key = ctx.intern_str("temporary key").unwrap();
            let value = ctx.root(Value::NULL).unwrap();
            assert!(set_property(ctx, object, key, value).unwrap());
            let crate::atom::KeyKind::String(atom) = key.decode() else {
                panic!("expected atom")
            };
            let id = ctx.object_id(object).unwrap();
            (atom, ctx.heap().object(id).shape)
        });
        assert_eq!(ctx.heap().shape(base).transitions_len(), 1);
        assert!(ctx.heap().atoms.dynamic_string(atom).is_some());
        ctx.collect();
        assert_eq!(ctx.heap().shape(base).transitions_len(), 0);
        assert!(ctx.heap().shapes.get_weak(evolved).is_none());
        assert!(ctx.heap().atoms.dynamic_string(atom).is_none());
    });
}

#[test]
fn lazy_auto_native_methods_materialize_once_in_owner_realm() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let count_auto_natives = |rt: &Runtime| -> usize {
        rt.heap
            .objects
            .iter()
            .flat_map(|(_, obj)| obj.props().iter())
            .filter(|v| v.is_auto_native())
            .count()
    };
    // Families created on first use bring their methods when they are created.
    let initial_lazy = count_auto_natives(engine.runtime());
    assert!(
        initial_lazy > 200,
        "expected >200 lazy builtin methods, got {initial_lazy}"
    );

    // Key enumeration and `in` checks should not eagerly materialize builtin methods.
    engine
        .eval(
            "const before = Object.getOwnPropertyNames(Math).length;\n\
             const hasSin = 'sin' in Math;\n\
             if (!(before > 10 && hasSin)) throw new Error('expected Math keys');",
            crate::api::EvalOptions::default(),
        )
        .unwrap();
    assert!(count_auto_natives(engine.runtime()) >= initial_lazy - 5);

    // First property read / partial defineProperty materializes once with exact metadata.
    engine
        .eval(
            "const a = Math.sin;\n\
             const b = Math.sin;\n\
             Object.defineProperty(Math, 'cos', { enumerable: true });\n\
             const desc = Object.getOwnPropertyDescriptor(Math, 'cos');\n\
             if (!(a === b && a.name === 'sin' && a.length === 1\n\
               && typeof desc.value === 'function' && desc.value.name === 'cos'\n\
               && desc.value.length === 1 && desc.enumerable === true)) {\n\
               throw new Error('auto-native metadata mismatch');\n\
             }",
            crate::api::EvalOptions::default(),
        )
        .unwrap();

    // Cross-realm materialization uses the owning realm's Function.prototype.
    let default_realm = engine.default_realm();
    let other_realm = engine
        .runtime_mut()
        .with_scope(default_realm, |ctx| ctx.create_realm_with_builtins())
        .unwrap();
    let other_global = engine.runtime().heap().realm(other_realm).global_object;
    let other_fn_proto = engine.runtime().heap().realm(other_realm).function_proto;
    let same_proto = engine.runtime_mut().with_scope(default_realm, |ctx| {
        let other = ctx.root(Value::object(other_global)).unwrap();
        let math_key = ctx.intern_str("Math").unwrap();
        let math = get_property(ctx, other, math_key).unwrap();
        let math = ctx.root(math).unwrap();
        let sin_key = ctx.intern_str("sin").unwrap();
        let sin = get_property(ctx, math, sin_key).unwrap();
        let sin_id = sin.as_object().unwrap();
        ctx.heap().shape(ctx.heap().object(sin_id).shape).proto == Some(other_fn_proto)
    });
    assert!(same_proto);
}

#[test]
fn dictionary_shapes_preserve_key_order_across_in_place_deletes_and_reinsertion() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "const obj = {};\n\
             for (let i = 0; i < 200; i++) obj['k' + i] = i;\n\
             for (let i = 0; i < 180; i++) delete obj['k' + i];\n\
             obj.k5 = 500;\n\
             obj.k0 = 999;\n\
             const keys = Object.keys(obj);\n\
             if (!(keys.length === 22 && keys[0] === 'k180' && keys[19] === 'k199'\n\
               && keys[20] === 'k5' && keys[21] === 'k0'\n\
               && obj.k5 === 500 && obj.k0 === 999 && obj.k1 === undefined)) {\n\
               throw new Error('dictionary key order mismatch');\n\
             }",
            crate::api::EvalOptions::default(),
        )
        .unwrap();
}

#[test]
fn lazy_auto_native_accessors_materialize_independently_in_owner_realm() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let count_lazy_accessors = |rt: &Runtime| -> usize {
        rt.heap
            .accessors
            .iter()
            .map(|(_, acc)| {
                usize::from(acc.getter.is_auto_native()) + usize::from(acc.setter.is_auto_native())
            })
            .sum()
    };
    // Families created on first use, such as the typed arrays, bring theirs
    // when they are created.
    let initial_lazy = count_lazy_accessors(engine.runtime());
    assert!(
        initial_lazy >= 20,
        "expected >=20 lazy builtin accessors, got {initial_lazy}"
    );

    // Invoking a getter materializes only that getter, keeping its setter and other accessors lazy.
    engine
        .eval(
            "const m = new Map([['a', 1]]);\n\
             if (m.size !== 1) throw new Error('bad size');\n\
             const d1 = Object.getOwnPropertyDescriptor(Object.prototype, '__proto__');\n\
             const d2 = Object.getOwnPropertyDescriptor(Object.prototype, '__proto__');\n\
             if (!(d1.get === d2.get && d1.set === d2.set\n\
               && d1.get.name === 'get __proto__' && d1.get.length === 0\n\
               && d1.set.name === 'set __proto__' && d1.set.length === 1)) {\n\
               throw new Error('__proto__ accessor metadata mismatch');\n\
             }\n\
             const sp = Object.getOwnPropertyDescriptor(RegExp, Symbol.species);\n\
             if (!(sp.get.name === 'get [Symbol.species]' && sp.get.length === 0 && sp.set === undefined)) {\n\
               throw new Error('species accessor metadata mismatch');\n\
             }\n\
             Object.defineProperty(Map.prototype, 'size', { enumerable: true });\n\
             const sz = Object.getOwnPropertyDescriptor(Map.prototype, 'size');\n\
             if (!(sz.enumerable === true && sz.get.name === 'get size' && sz.get.length === 0)) {\n\
               throw new Error('partial redefine accessor mismatch');\n\
             }",
            crate::api::EvalOptions::default(),
        )
        .unwrap();
    assert!(count_lazy_accessors(engine.runtime()) < initial_lazy);

    // Cross-realm accessor materialization uses the owning realm's Function.prototype.
    let default_realm = engine.default_realm();
    let other_realm = engine
        .runtime_mut()
        .with_scope(default_realm, |ctx| ctx.create_realm_with_builtins())
        .unwrap();
    let other_map_proto = engine
        .runtime_mut()
        .with_scope(other_realm, |ctx| {
            ctx.intrinsic(crate::builtins::family::MAP_PROTO)
        })
        .unwrap();
    let other_fn_proto = engine.runtime().heap().realm(other_realm).function_proto;
    let same_proto = engine.runtime_mut().with_scope(default_realm, |ctx| {
        let proto = ctx.root(Value::object(other_map_proto)).unwrap();
        let size_key = ctx.intern_str("size").unwrap();
        let desc = get_own_property_descriptor(ctx, proto, size_key)
            .unwrap()
            .unwrap();
        let getter_id = desc.get.unwrap().as_object().unwrap();
        ctx.heap().shape(ctx.heap().object(getter_id).shape).proto == Some(other_fn_proto)
    });
    assert!(same_proto);
}

#[test]
fn fast_regexp_concat_and_null_proto_object_literals() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "const o1 = { __proto__: null };\n\
             const o2 = { __proto__: null, a: 1 };\n\
             if (!(Object.getPrototypeOf(o1) === null && Object.getPrototypeOf(o2) === null && o2.a === 1)) {\n\
               throw new Error('null proto mismatch');\n\
             }\n\
             const s = 'the quick brown fox jumped over the lazy dog';\n\
             const m1 = /the quick brown fox/.exec(s);\n\
             if (!(m1 && m1[0] === 'the quick brown fox' && m1.index === 0 && m1.input === s && m1.groups === undefined)) {\n\
               throw new Error('ascii regexp mismatch');\n\
             }\n\
             const su = 'the quick brown ᶠᵒˣ jumped over the lazy ᵈᵒᵍ';\n\
             const m2 = /the quick brown ᶠᵒˣ/.exec(su);\n\
             if (!(m2 && m2[0] === 'the quick brown ᶠᵒˣ' && m2.index === 0 && m2.input === su)) {\n\
               throw new Error('utf16 regexp mismatch');\n\
             }\n\
             const re = /fox/gy;\n\
             re.lastIndex = 16;\n\
             const m3 = re.exec(s);\n\
             if (!(m3 && m3[0] === 'fox' && m3.index === 16 && re.lastIndex === 19)) {\n\
               throw new Error('sticky regexp mismatch');\n\
             }\n\
             if ('a'.concat('b', 'c', 'd') !== 'abcd') throw new Error('inline concat');\n\
             const long = 'x'.concat(...Array(40).fill('y'));\n\
             if (!(long.length === 41 && long[0] === 'x' && long[40] === 'y')) throw new Error('long concat');\n\
             if ('a'.concat('ᶠ', 'z') !== 'aᶠz') throw new Error('wide concat');\n\
             const order = [];\n\
             const res = 's'.concat({ toString() { order.push(1); return '1'; } }, '2', { toString() { order.push(2); return '3'; } });\n\
             if (!(res === 's123' && order.join(',') === '1,2')) throw new Error('concat coercion order');",
            crate::api::EvalOptions::default(),
        )
        .unwrap();
}

fn host_first<'s>(_: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(Value::int32(1))
}
fn host_last<'s>(_: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(Value::int32(2))
}
const HOST_IDS: usize = realm::HOST_NATIVE_LIMIT as usize;
static FULL_HOST_TABLE: [NativeFn; HOST_IDS] = {
    let mut table: [NativeFn; HOST_IDS] = [host_first; HOST_IDS];
    table[HOST_IDS - 1] = host_last;
    table
};
static OVERSIZED_HOST_TABLE: [NativeFn; HOST_IDS + 1] = [host_first; HOST_IDS + 1];

#[test]
fn an_embedder_table_covers_ids_below_the_builtins_only() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&FULL_HOST_TABLE);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let this = ctx.root(Value::UNDEFINED).unwrap();
        let last = realm::HOST_NATIVE_LIMIT - 1;
        for (id, expected) in [(0, 1), (last, 2)] {
            let native = ctx.new_native(NativeFnId(id), false).unwrap();
            let result = call::call(ctx, native, this, Args::empty());
            assert_eq!(result, Ok(Value::int32(expected)));
        }
        // The family tables' ids never reach the embedder's table, installed or not.
        let native = ctx.new_native(NativeFnId(0x2fff), false).unwrap();
        assert_eq!(
            call::call(ctx, native, this, Args::empty()),
            Err(Abrupt::Thrown)
        );
        ctx.take_exception();
    });
}

#[test]
#[should_panic(expected = "an embedder has native ids 0..0x1000")]
fn an_embedder_table_over_the_limit_is_refused() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&OVERSIZED_HOST_TABLE);
}

/// Scripts that recurse through built-ins calling back into script.
const CALLBACK_RECURSION: &[&str] = &[
    "var o = { get x() { return this.x } }; o.x",
    "var o = { toString() { return String(this) } }; '' + o",
    "var p = new Proxy({}, { get(t, k, r) { return r[k] } }); p.x",
    "function f() { return [0].map(f) } f()",
    "function g() { return [3, 2, 1].sort(g) } g()",
    "function h() { return 'a'.replace(/a/, h) } h()",
    "function j() { return JSON.parse('[1]', j) } j()",
    "function m() { return eval('m()') } m()",
    "function n() { return new Function('return n()')() } n()",
];

fn outcome(engine: &mut crate::api::JsEngine, script: &str) -> String {
    let guarded = format!(
        "try {{ {script}; 'finished' }} catch (e) {{ e instanceof RangeError ? 'RangeError' : String(e) }}"
    );
    engine
        .eval_to_string(&guarded, crate::api::EvalOptions::default())
        .unwrap()
}

#[test]
fn callbacks_into_script_stop_within_the_native_stack_budget() {
    let depth = |engine: &mut crate::api::JsEngine| -> usize {
        let script =
            "var d = 0; function f() { d++; return [0].map(f) } try { f() } catch (e) {} d";
        engine
            .eval_to_string(script, crate::api::EvalOptions::default())
            .unwrap()
            .parse()
            .unwrap()
    };
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    if !cfg!(debug_assertions) {
        assert_eq!(depth(&mut engine), crate::vm::MAX_REENTRY_DEPTH + 1);
    }
    engine.runtime_mut().vm.native_stack = 32 * 1024;
    assert!(depth(&mut engine) < crate::vm::MAX_REENTRY_DEPTH / 2);
    assert_eq!(engine.runtime().vm.native_base, None);
    for script in CALLBACK_RECURSION {
        assert_eq!(outcome(&mut engine, script), "RangeError", "{script}");
    }
    // On a host's small stack the default budget holds, optimized or not.
    for size in [1024 * 1024, 2 * 1024 * 1024] {
        std::thread::Builder::new()
            .stack_size(size)
            .spawn(|| {
                let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
                for script in CALLBACK_RECURSION {
                    assert_eq!(outcome(&mut engine, script), "RangeError", "{script}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[test]
fn eval_inside_callbacks_parses_within_the_stack_they_leave() {
    let script = |parse: &str, levels: usize, callbacks: usize| {
        format!(
            "var text = '('.repeat({levels}) + '1' + ')'.repeat({levels}); \
             function f(n) {{ return n ? [0].map(() => f(n - 1))[0] : {parse} }} f({callbacks})"
        )
    };
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
            for parse in ["eval('x=' + text)", "new Function('return ' + text)()"] {
                for callbacks in [0, 8, 16, 24, 30, 63] {
                    let deep = script(parse, 5000, callbacks);
                    assert_eq!(
                        outcome(&mut engine, &deep),
                        "RangeError",
                        "{parse} {callbacks}"
                    );
                }
                for callbacks in [0, 8] {
                    let fits = script(parse, 300, callbacks);
                    assert_eq!(
                        outcome(&mut engine, &fits),
                        "finished",
                        "{parse} {callbacks}"
                    );
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn panics<'s>(_: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    panic!("example host panic");
}
static PANICS_NATIVE: [NativeFn; 1] = [panics];

#[test]
fn a_panic_in_host_code_leaves_no_native_stack_base() {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.set_native_dispatch(&PANICS_NATIVE);
    let realm = runtime.default_realm();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.with_scope(realm, |ctx| {
            let native = ctx.new_native(NativeFnId(0), false).unwrap();
            let _ = call::call(ctx, native, native, Args::empty());
        });
    }));
    assert!(result.is_err());
    assert_eq!(runtime.vm.native_base, None);
}

#[test]
fn chains_to_the_left_and_else_ifs_run_at_any_length() {
    let branches: String = (0..5000)
        .map(|i| format!(" else if (n == {i}) r = {i};"))
        .collect();
    let cases = [
        (format!("1{}", "+1".repeat(5000)), "5001".to_owned()),
        (
            format!("var b = 'b'; ('a'{}).length", "+b".repeat(5000)),
            "5001".to_owned(),
        ),
        (
            format!("var u; u{} ?? 7", " ?? u".repeat(5000)),
            "7".to_owned(),
        ),
        (
            format!("var t = 1, f = 0; t{} && f || 'last'", " && t".repeat(5000)),
            "last".to_owned(),
        ),
        (
            format!("var n = 4321, r; if (n < 0) r = -1;{branches} else r = 'none'; r"),
            "4321".to_owned(),
        ),
    ];
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
            for (script, expected) in cases {
                let result = engine.eval_to_string(&script, crate::api::EvalOptions::default());
                assert_eq!(result.unwrap(), expected, "{}", &script[..30]);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
