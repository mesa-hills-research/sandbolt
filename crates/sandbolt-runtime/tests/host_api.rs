//! The embedder's view of the engine: moving it between threads, roots,
//! host functions and host objects.

#![deny(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use sandbolt_runtime::embed::{ModuleLoader, ModuleSource};
use sandbolt_runtime::internal::api::{EvalOptions, JsEngine};
use sandbolt_runtime::internal::gc::{Trace, Tracer};
use sandbolt_runtime::internal::host::{HostData, Stored};
use sandbolt_runtime::internal::ledger::HeapCharge;
use sandbolt_runtime::internal::ledger::HeapLedger;
use sandbolt_runtime::internal::ops::property::get_property;
use sandbolt_runtime::internal::{
    Abrupt, Args, EngineError, EngineLimits, ExecCtx, JsResult, Persistent, Value,
};

fn eval(engine: &mut JsEngine, source: &str) -> String {
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap()
}

#[test]
fn an_engine_runs_on_the_thread_it_moves_to() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    eval(&mut engine, "var made = [1, 2, 3].map(x => x * 2)");
    let (engine, answer) = std::thread::spawn(move || {
        let answer = eval(&mut engine, "made.join()");
        (engine, answer)
    })
    .join()
    .unwrap();
    assert_eq!(answer, "2,4,6");
    let mut engine = engine;
    assert_eq!(eval(&mut engine, "made.length"), "3");
}

/// Starts a thread that interrupts `engine` once `started` says the script
/// is under way, and returns the sender the script signals on.
fn interrupt_once_started(engine: &mut JsEngine) -> mpsc::Sender<()> {
    let stop = engine.interrupt_handle();
    let (started, wait) = mpsc::channel();
    std::thread::spawn(move || {
        if wait.recv().is_ok() {
            std::thread::sleep(Duration::from_millis(10));
            stop.interrupt();
        }
    });
    started
}

#[test]
fn another_thread_stops_a_loop_past_catch_and_finally() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let started = interrupt_once_started(&mut engine);
    engine.set_print_callback(Box::new(move |_| started.send(()).unwrap()));
    let result = engine.eval(
        "var after = 'nothing';
         try { print('go'); for (;;) {} } catch { after = 'catch'; } finally { after = 'finally'; }",
        EvalOptions::default(),
    );
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn a_moved_engine_is_stopped_from_the_thread_it_left() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let stop = engine.interrupt_handle();
    let (started, wait) = mpsc::channel();
    engine.set_print_callback(Box::new(move |_| started.send(()).unwrap()));
    let worker = std::thread::spawn(move || {
        let result = engine.eval("print(); while (true) {}", EvalOptions::default());
        (engine, result)
    });
    wait.recv().unwrap();
    stop.interrupt();
    let (mut engine, result) = worker.join().unwrap();
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "1 + 1"), "2");
}

#[test]
fn a_request_stands_until_cleared_and_clearing_disarms_old_handles() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let old = engine.interrupt_handle();
    eval(
        &mut engine,
        "var jobs = 0; Promise.resolve().then(() => { for (;;) jobs++; })",
    );
    // A request made between a script and its jobs still stops the jobs.
    old.interrupt();
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::Interrupted { .. })
    ));
    assert!(matches!(
        engine.eval("1", EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "jobs"), "0");
    // A handle made before the clear can't stop a later task.
    old.interrupt();
    let sum = "let n = 0; for (let i = 0; i < 100000; i++) n += i; n";
    assert_eq!(eval(&mut engine, sum), "4999950000");
    let new = engine.interrupt_handle();
    new.interrupt();
    assert!(matches!(
        engine.eval(sum, EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
}

#[test]
fn a_panic_in_the_host_bridge_reaches_the_host_and_leaves_the_engine_usable() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .install_host_bridge(Box::new(|_| panic!("bridge panic")))
        .unwrap();
    let first = catch_unwind(AssertUnwindSafe(|| {
        engine.eval(
            "var after = 'nothing';
             (function () {
                 let captured = 41;
                 globalThis.saved = () => captured;
                 try { __host('x'); } finally { after = 'finally'; }
             })();",
            EvalOptions::default(),
        )
    }));
    let payload = first.expect_err("the panic reaches the host");
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"bridge panic"));
    assert_eq!(eval(&mut engine, "saved() + 1"), "42");
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn a_panicking_interrupt_handler_or_print_callback_unwinds_the_script_first() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        assert!(polls < 3, "handler panic");
        false
    })));
    let script = "(function () { let x = 1; globalThis.f = () => x; for (;;) {} })()";
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.eval(script, EvalOptions::default())
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"handler panic"));
    engine.set_interrupt_handler(None);
    assert_eq!(eval(&mut engine, "f()"), "1");

    engine.set_print_callback(Box::new(|_| panic!("print panic")));
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.eval("try { print(1) } catch {}", EvalOptions::default())
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"print panic"));
    assert_eq!(eval(&mut engine, "f() + 1"), "2");
}

#[test]
fn the_callback_adapters_install_ordinary_host_functions() {
    use sandbolt_runtime::internal::object::ObjectData;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_print_callback(Box::new(|_| {}));
    engine.install_host_bridge(Box::new(str::to_owned)).unwrap();
    engine
        .scope(|ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            for name in ["print", "__host"] {
                let key = ctx.intern_str(name)?;
                let function = get_property(ctx, global, key)?.as_object().unwrap();
                assert!(
                    matches!(
                        ctx.heap().object(function).data,
                        ObjectData::HostFunction(_)
                    ),
                    "{name}"
                );
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn print_converts_arguments_before_borrowing_its_callback() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(eval(&mut engine, "typeof print"), "undefined");
    let lines = Arc::new(Mutex::new(Vec::new()));
    engine.set_print_callback(Box::new({
        let lines = lines.clone();
        move |line| lines.lock().unwrap().push(line.to_owned())
    }));
    eval(
        &mut engine,
        "const savedPrint = print; print({ toString() { print('inner'); return 'outer'; } }, 42)",
    );
    engine.set_print_callback(Box::new({
        let lines = lines.clone();
        move |line| lines.lock().unwrap().push(format!("new: {line}"))
    }));
    eval(&mut engine, "savedPrint('same function')");
    assert_eq!(
        *lines.lock().unwrap(),
        ["inner", "outer 42", "new: same function"]
    );
}

#[test]
fn the_host_bridge_polls_the_handler_before_resuming_javascript() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let returned = Arc::new(AtomicBool::new(false));
    engine
        .install_host_bridge(Box::new({
            let returned = returned.clone();
            move |_| {
                returned.store(true, Ordering::Relaxed);
                "done".into()
            }
        }))
        .unwrap();
    engine.set_interrupt_handler(Some(Box::new(move || returned.load(Ordering::Relaxed))));
    let result = engine.eval(
        "var after = false; try { __host(''); } finally { after = true; }",
        EvalOptions::default(),
    );
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    engine.set_interrupt_handler(None);
    assert_eq!(eval(&mut engine, "after"), "false");
}

#[test]
fn a_request_made_inside_host_code_stops_the_script_as_it_returns() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let stop = engine.interrupt_handle();
    engine.set_print_callback(Box::new(move |_| stop.interrupt()));
    let printed = engine.eval(
        "var after = 'nothing'; try { print(1); after = 'print'; } finally { after = 'finally'; }",
        EvalOptions::default(),
    );
    assert!(matches!(printed, Err(EngineError::Interrupted { .. })));
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "after"), "nothing");

    struct Refusing(sandbolt_runtime::internal::api::InterruptHandle);
    impl ModuleLoader for Refusing {
        fn resolve(&self, _: &str, _: &str) -> Result<String, String> {
            self.0.interrupt();
            Err("no modules".into())
        }

        fn load(&self, _: &str, _: Option<&str>) -> Result<ModuleSource, String> {
            unreachable!("resolve refuses every module")
        }
    }
    let stop = engine.interrupt_handle();
    engine.set_module_loader(Arc::new(Refusing(stop)));
    eval(
        &mut engine,
        "import('m').then(() => { after = 'then'; }, () => { after = 'catch'; })",
    );
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::Interrupted { .. })
    ));
    engine.clear_interrupt();
    engine.run_jobs().unwrap();
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn two_engines_can_share_the_same_module_loader() {
    #[derive(Default)]
    struct Loader(AtomicUsize);
    impl ModuleLoader for Loader {
        fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
            assert_eq!((specifier, referrer), ("./note", "entry.js"));
            Ok("note.txt".into())
        }

        fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
            assert_eq!((name, module_type), ("note.txt", Some("text")));
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(ModuleSource::text("hello"))
        }
    }
    let loader = Arc::new(Loader::default());
    let threads = [0, 1].map(|_| {
        let loader = loader.clone();
        std::thread::spawn(move || {
            let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
            engine.set_module_loader(loader);
            engine
                .eval(
                    "import text from './note' with {type: 'text'}; globalThis.answer = text;",
                    EvalOptions {
                        filename: "entry.js".into(),
                        module: true,
                        ..EvalOptions::default()
                    },
                )
                .unwrap();
            engine.run_jobs().unwrap();
            eval(&mut engine, "answer")
        })
    });
    for thread in threads {
        assert_eq!(thread.join().unwrap(), "hello");
    }
    assert_eq!(loader.0.load(Ordering::Relaxed), 2);
}

#[test]
fn a_panicking_module_loader_reaches_the_host_and_leaves_the_engine_usable() {
    struct Panicking;
    impl ModuleLoader for Panicking {
        fn load(&self, _: &str, _: Option<&str>) -> Result<ModuleSource, String> {
            panic!("loader panic")
        }
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(Arc::new(Panicking));
    let options = EvalOptions {
        module: true,
        ..EvalOptions::default()
    };
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.eval("import 'm'; globalThis.after = 'body';", options)
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"loader panic"));
    assert_eq!(eval(&mut engine, "typeof after"), "undefined");
}

#[test]
fn an_engine_cannot_adopt_another_engines_dedicated_ledger() {
    let limits = EngineLimits::default();
    let engine = JsEngine::new(limits).unwrap();
    let ledger = engine.runtime().heap().ledger.clone();
    assert!(matches!(
        JsEngine::new_with_ledger(limits, ledger),
        Err(EngineError::Failed(_))
    ));
}

#[test]
fn an_outer_engine_can_allocate_during_another_engine_scope() {
    let mut outer = JsEngine::new(EngineLimits::default()).unwrap();
    let mut inner = JsEngine::new(EngineLimits::default()).unwrap();
    outer
        .scope(|outer| {
            inner
                .scope(|_| {
                    let charge = outer.charge_bytes(64).unwrap();
                    assert_eq!(charge.bytes(), 64);
                    Ok(())
                })
                .unwrap();
            Ok(())
        })
        .unwrap();
}

#[test]
fn engines_sharing_a_ledger_pace_collections_separately() {
    let limits = EngineLimits::default();
    let ledger = HeapLedger::new(limits.heap_bytes, 4096).unwrap();
    let mut a = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
    let mut b = JsEngine::new_with_ledger(limits, ledger).unwrap();
    #[cfg(feature = "gc_stress")]
    for engine in [&mut a, &mut b] {
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    }
    let _charge = a.scope(|ctx| ctx.charge_bytes(3 * 1024 * 1024)).unwrap();
    let before = b.runtime().heap().collection_count();
    b.scope(|ctx| ctx.new_object().map(drop)).unwrap();
    assert_eq!(b.runtime().heap().collection_count(), before);

    let b_threshold = b.runtime().heap().ledger.gc_threshold();
    a.scope(|ctx| ctx.new_object().map(drop)).unwrap();
    a.runtime().heap().ledger.set_gc_threshold(1);
    assert_eq!(b.runtime().heap().ledger.gc_threshold(), b_threshold);
    let a_before = a.runtime().heap().collection_count();
    a.scope(|ctx| ctx.new_object().map(drop)).unwrap();
    assert_eq!(a.runtime().heap().collection_count(), a_before + 1);
    assert_eq!(b.runtime().heap().collection_count(), before);
}

#[test]
fn engines_sharing_a_ledger_keep_their_roots_apart() {
    let limits = EngineLimits::default();
    let ledger = HeapLedger::new(limits.heap_bytes, 4096).unwrap();
    let mut a = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
    let mut b = JsEngine::new_with_ledger(limits, ledger).unwrap();
    let (a_realm, b_realm) = (a.default_realm(), b.default_realm());
    let a_root = a.runtime_mut().with_scope(a_realm, |ctx| {
        let value = ctx.root(Value::int32(111)).unwrap();
        ctx.persist(value).unwrap()
    });
    let b_root = b.runtime_mut().with_scope(b_realm, |ctx| {
        let value = ctx.root(Value::int32(222)).unwrap();
        ctx.persist(value).unwrap()
    });
    let read = |engine: &mut JsEngine, root| {
        let realm = engine.default_realm();
        engine.runtime_mut().with_scope(realm, |ctx| {
            ctx.get_persistent(root)
                .unwrap()
                .map(|value| ctx.get(value))
        })
    };
    assert_eq!(read(&mut b, &a_root), None);
    assert_eq!(read(&mut a, &b_root), None);
    assert_eq!(read(&mut a, &a_root), Some(Value::int32(111)));
    assert_eq!(b.runtime_mut().release_persistent(a_root), None);
    assert_eq!(
        a.runtime_mut().release_persistent(b_root),
        None,
        "a root goes back only to its own engine"
    );
}

fn define(
    engine: &mut JsEngine,
    define: impl for<'s> FnOnce(&mut ExecCtx<'_, 's>) -> JsResult<()>,
) {
    engine.scope(define).unwrap();
}

#[test]
fn a_host_function_gets_this_and_its_arguments() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let add = ctx.new_function("add", 2, |ctx, call| {
            let mut sum = 0;
            for (index, arg) in call.args.iter().enumerate() {
                let value = ctx.get(arg);
                assert_eq!(value, ctx.get(call.args.get(index).unwrap()));
                sum += value.as_number().unwrap() as i32;
            }
            let this = ctx.get(call.this);
            let sum = if this.as_object().is_some() {
                -sum
            } else {
                sum
            };
            ctx.root(Value::int32(sum))
        })?;
        ctx.define_global("add", add)
    });
    assert_eq!(eval(&mut engine, "add(1, 2, 3)"), "6");
    assert_eq!(eval(&mut engine, "add.call({}, 4, 5)"), "-9");
    assert_eq!(
        eval(&mut engine, "[1, 2].map(x => add(x, 1)).join()"),
        "2,3"
    );
    assert_eq!(
        eval(
            &mut engine,
            "[typeof add, add.name, add.length, String(add), Object.prototype.toString.call(add),
              Object.getPrototypeOf(add) === Function.prototype, Object.keys(globalThis).includes('add')]"
        ),
        "function,add,2,function add() { [native code] },[object Function],true,false"
    );
    assert!(
        engine
            .eval("new add()", EvalOptions::default())
            .is_err_and(|error| matches!(error, EngineError::Thrown(exception) if exception.message.contains("not a constructor")))
    );
}

#[test]
fn a_host_constructor_gets_new_target_and_must_return_an_object() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let proto = ctx.new_object()?;
        let point = ctx.new_constructor("Point", 2, proto, |ctx, call| {
            let Some(new_target) = call.new_target else {
                return Err(ctx.throw_type_error("Point needs new"));
            };
            assert_eq!(ctx.get(call.this), Value::UNDEFINED);
            let key = ctx.intern_str("prototype")?;
            let proto = get_property(ctx, new_target, key)?;
            let proto = ctx.root(proto)?;
            let point = ctx.new_object_with_proto(Some(proto))?;
            let x = call.args.get(0).unwrap();
            ctx.define(point, "x", x)?;
            Ok(point)
        })?;
        ctx.define_global("Point", point)?;
        let proto = ctx.new_object()?;
        let bad = ctx.new_constructor("Bad", 0, proto, |ctx, _| ctx.root(Value::int32(1)))?;
        ctx.define_global("Bad", bad)
    });
    assert_eq!(
        eval(
            &mut engine,
            "const p = new Point(3, 4);
             class Point3 extends Point { constructor() { super(5); this.z = 6; } }
             const q = new Point3();
             [p.x, p instanceof Point, Point.prototype.constructor === Point,
              q.x, q.z, q instanceof Point3, q instanceof Point,
              Object.getOwnPropertyDescriptor(Point, 'prototype').writable,
              Reflect.construct(Point, [7], Point3) instanceof Point3]"
        ),
        "3,true,true,5,6,true,true,false,true"
    );
    assert_eq!(
        eval(&mut engine, "try { Point(1) } catch (e) { e.message }"),
        "Point needs new"
    );
    assert_eq!(
        eval(
            &mut engine,
            "try { new Bad() } catch (e) { e instanceof TypeError }"
        ),
        "true"
    );
}

#[test]
fn a_host_function_throws_and_reenters_itself_through_js() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let apply = ctx.new_function("apply", 2, |ctx, call| {
            let callee = call.args.get(0).unwrap();
            let args = Args::empty();
            let result = sandbolt_runtime::internal::ops::call::call(ctx, callee, call.this, args)?;
            ctx.root(result)
        })?;
        ctx.define_global("apply", apply)?;
        let fail = ctx.new_function("fail", 0, |ctx, call| {
            if call.args.is_empty() {
                Err(ctx.throw_type_error("failed on purpose"))
            } else {
                Err(Abrupt::Thrown)
            }
        })?;
        ctx.define_global("fail", fail)
    });
    assert_eq!(
        eval(
            &mut engine,
            "let depth = 0; function down() { return ++depth < 50 ? apply(down) : depth; } apply(down)"
        ),
        "50"
    );
    assert_eq!(
        eval(
            &mut engine,
            "try { fail() } catch (e) { e.constructor.name + ': ' + e.message }"
        ),
        "TypeError: failed on purpose"
    );
    assert_eq!(
        eval(
            &mut engine,
            "try { fail(1) } catch (e) { e instanceof TypeError }"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            "function loop() { return apply(loop); } try { loop() } catch (e) { e instanceof RangeError }"
        ),
        "true"
    );
}

#[test]
fn a_panicking_host_function_reaches_the_host_and_leaves_the_engine_usable() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let boom = ctx.new_function("boom", 0, |_, _| panic!("host function panic"))?;
        ctx.define_global("boom", boom)
    });
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.eval(
            "var after = 'nothing';
             (function () {
                 let kept = 41;
                 globalThis.kept = () => kept;
                 try { boom(); } catch { after = 'catch'; } finally { after = 'finally'; }
             })();",
            EvalOptions::default(),
        )
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"host function panic"));
    assert_eq!(
        eval(&mut engine, "[after, kept() + 1].join()"),
        "nothing,42"
    );
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.scope(|ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            let key = ctx.intern_str("boom")?;
            let boom = get_property(ctx, global, key)?;
            let boom = ctx.root(boom)?;
            sandbolt_runtime::internal::ops::call::call(ctx, boom, global, Args::empty())?;
            Ok(())
        })
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"host function panic"));
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn a_host_function_that_swallows_an_interrupt_still_ends_the_script() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let stop = engine.interrupt_handle();
    define(&mut engine, move |ctx| {
        let swallow = ctx.new_function("swallow", 1, |ctx, call| {
            let callee = call.args.get(0).unwrap();
            let result =
                sandbolt_runtime::internal::ops::call::call(ctx, callee, call.this, Args::empty());
            assert_eq!(result, Err(Abrupt::Interrupted));
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("swallow", swallow)?;
        let stop_now = ctx.new_function("stopNow", 0, move |ctx, _| {
            stop.interrupt();
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("stopNow", stop_now)
    });
    let result = engine.eval(
        "var after = 'nothing'; try { swallow(() => { stopNow(); after = 'inner'; }); after = 'outer'; } finally { after = 'finally'; }",
        EvalOptions::default(),
    );
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn a_dead_host_function_drops_its_closure() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let held = Arc::new(());
    let captured = held.clone();
    define(&mut engine, move |ctx| {
        let keep = ctx.new_function("keep", 0, move |ctx, _| {
            let _ = &captured;
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("keep", keep)
    });
    eval(&mut engine, "keep()");
    engine.collect_garbage();
    assert_eq!(Arc::strong_count(&held), 2);
    eval(&mut engine, "delete globalThis.keep");
    engine.collect_garbage();
    assert_eq!(Arc::strong_count(&held), 1);
}

#[test]
fn host_functions_count_toward_the_heap_cap() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 4 * 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    define(&mut engine, |ctx| {
        let make = ctx.new_function("make", 0, |ctx, _| {
            let block = [0_u8; 4096];
            ctx.new_function("made", 0, move |ctx, _| {
                ctx.root(Value::int32(i32::from(block[0])))
            })
        })?;
        ctx.define_global("make", make)
    });
    assert_eq!(
        eval(
            &mut engine,
            "const made = []; try { for (;;) made.push(make()); } catch (e) { made.length < 1000 }"
        ),
        "true"
    );
}

#[test]
fn a_throw_in_a_scope_becomes_an_engine_error() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let answer = engine.scope(|ctx| {
        let value = ctx.root(Value::int32(42))?;
        Ok(ctx.get(value).as_number())
    });
    assert_eq!(answer, Ok(Some(42.0)));
    let thrown = engine
        .scope(|ctx| -> JsResult<()> { Err(ctx.throw_type_error("from the host")) })
        .unwrap_err();
    assert!(matches!(thrown, EngineError::Thrown(_)));
    let error: &dyn std::error::Error = &thrown;
    assert_eq!(error.to_string(), "TypeError: from the host");
    let stop = engine.interrupt_handle();
    stop.interrupt();
    assert!(matches!(
        engine.scope(|_| Ok(())),
        Err(EngineError::Interrupted { .. })
    ));
}

/// Counts the finalizers run, through the `Finalized` it hands out.
#[derive(Clone, Default)]
struct Drops(Arc<AtomicUsize>);

impl Drops {
    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    fn track(&self) -> Finalized {
        Finalized(self.0.clone())
    }
}

/// Counts its drop, as part of host data.
struct Finalized(Arc<AtomicUsize>);

impl Drop for Finalized {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

struct Counter {
    ticks: i32,
    on_tick: Option<Stored>,
    _drops: Finalized,
}

impl HostData for Counter {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.on_tick.trace(tracer);
    }
}

fn define_counter(engine: &mut JsEngine, drops: &Drops) {
    let drops = drops.clone();
    define(engine, move |ctx| {
        let proto = ctx.new_object()?;
        let tick = ctx.new_function("tick", 0, |ctx, call| {
            let counter = ctx.host_data_mut::<Counter>(call.this)?;
            counter.ticks += 1;
            let (ticks, on_tick) = (counter.ticks, counter.on_tick);
            if let Some(on_tick) = on_tick {
                let on_tick = ctx.load(on_tick)?;
                let ticks = ctx.root(Value::int32(ticks))?;
                let args = ctx.args(&[ticks])?;
                sandbolt_runtime::internal::ops::call::call(ctx, on_tick, call.this, args)?;
            }
            ctx.root(Value::int32(ticks))
        })?;
        ctx.define(proto, "tick", tick)?;
        let counter = ctx.new_constructor("Counter", 1, proto, move |ctx, call| {
            let on_tick = match call.args.get(0) {
                Some(value) if ctx.get(value).as_object().is_some() => Some(ctx.store(value)),
                _ => None,
            };
            let counter = Counter {
                ticks: 0,
                on_tick,
                _drops: drops.track(),
            };
            ctx.new_instance(&call, counter)
        })?;
        ctx.define_global("Counter", counter)
    });
}

#[test]
fn a_host_object_carries_data_that_host_functions_change() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    define_counter(&mut engine, &drops);
    assert_eq!(
        eval(
            &mut engine,
            "const seen = [];
             const c = new Counter(n => seen.push(n));
             c.tick(); c.tick();
             class Loud extends Counter { tick() { return super.tick() * 10; } }
             const loud = new Loud();
             [c.tick(), seen.join(':'), loud.tick(), loud instanceof Counter,
              Object.getPrototypeOf(Counter()) === Counter.prototype,
              Object.getPrototypeOf(Reflect.construct(Counter, [], function () {}.bind())) === Counter.prototype]"
        ),
        "3,1:2:3,10,true,true,true"
    );
    assert_eq!(
        eval(
            &mut engine,
            "try { Counter.prototype.tick.call({}) } catch (e) { e instanceof TypeError }"
        ),
        "true"
    );
    drop(engine);
    assert_eq!(
        drops.count(),
        4,
        "each counter is finalized when the engine drops"
    );
}

#[test]
fn a_value_held_in_host_data_lives_as_long_as_the_object() {
    struct Holder {
        traced: Stored,
        untraced: Stored,
    }
    impl HostData for Holder {
        fn trace(&self, tracer: &Tracer<'_>) {
            self.traced.trace(tracer);
        }
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let traced = ctx.new_object()?;
        let untraced = ctx.new_object()?;
        let holder = Holder {
            traced: ctx.store(traced),
            untraced: ctx.store(untraced),
        };
        let holder = ctx.new_host_object(None, holder)?;
        ctx.define_global("holder", holder)
    });
    engine.collect_garbage();
    let loaded = engine.scope(|ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object))?;
        let key = ctx.intern_str("holder")?;
        let holder = get_property(ctx, global, key)?;
        let holder = ctx.root(holder)?;
        let (traced, untraced) = {
            let holder = ctx.host_data::<Holder>(holder)?;
            (holder.traced, holder.untraced)
        };
        let traced = ctx.load(traced).is_ok();
        ctx.take_exception();
        let untraced = ctx.load(untraced).is_ok();
        ctx.take_exception();
        Ok((traced, untraced))
    });
    assert_eq!(loaded, Ok((true, false)));
}

#[test]
fn a_replacement_in_host_data_is_traced_after_a_collection() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define_counter(&mut engine, &Drops::default());
    define(&mut engine, |ctx| {
        let replace = ctx.new_function("replace", 2, |ctx, call| {
            let counter = call.args.get(0).unwrap();
            let callback = ctx.store(call.args.get(1).unwrap());
            ctx.host_data_mut::<Counter>(counter)?.on_tick = Some(callback);
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("replace", replace)
    });
    eval(
        &mut engine,
        "let seen = 0; const counter = new Counter(() => { seen = -1 });
         replace(counter, n => { seen = n + 10 });",
    );
    engine.collect_garbage();
    assert_eq!(eval(&mut engine, "counter.tick(); seen"), "11");
}

#[test]
fn a_dead_or_foreign_stored_value_throws_rather_than_panics() {
    let mut first = JsEngine::new(EngineLimits::default()).unwrap();
    let mut second = JsEngine::new(EngineLimits::default()).unwrap();
    let stored = first
        .scope(|ctx| {
            let object = ctx.new_object()?;
            Ok(ctx.store(object))
        })
        .unwrap();
    let message = |result: Result<(), EngineError>| match result {
        Err(EngineError::Thrown(exception)) => exception.to_string(),
        other => panic!("{other:?}"),
    };
    let foreign = second.scope(|ctx| ctx.load(stored).map(drop));
    assert!(message(foreign).contains("another engine"));
    first.collect_garbage();
    let dead = first.scope(|ctx| ctx.load(stored).map(drop));
    assert!(message(dead).contains("collected"));
}

#[test]
fn a_persistent_dropped_on_another_thread_releases_the_root() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    let root = engine
        .scope(|ctx| {
            let value = ctx.new_host_object(
                None,
                Counter {
                    ticks: 0,
                    on_tick: None,
                    _drops: drops.track(),
                },
            )?;
            ctx.persist(value)
        })
        .unwrap();
    engine.collect_garbage();
    assert_eq!(drops.count(), 0);
    std::thread::spawn(move || drop(root)).join().unwrap();
    engine.collect_garbage();
    assert_eq!(drops.count(), 1);
}

#[test]
fn dropping_many_persistent_roots_preserves_the_ones_still_live() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    let mut roots = engine
        .scope(|ctx| {
            let object = ctx.new_host_object(
                None,
                Counter {
                    ticks: 0,
                    on_tick: None,
                    _drops: drops.track(),
                },
            )?;
            (0..65)
                .map(|_| ctx.persist(object))
                .collect::<JsResult<Vec<_>>>()
        })
        .unwrap();
    let retained = roots.pop().unwrap();
    std::thread::spawn(move || drop(roots)).join().unwrap();
    engine.collect_garbage();
    assert_eq!(drops.count(), 0);
    engine
        .scope(|ctx| {
            assert!(ctx.get_persistent(&retained)?.is_some());
            Ok(())
        })
        .unwrap();
    drop(engine);
    assert_eq!(drops.count(), 1);
    drop(retained);
}

#[test]
fn finalizers_run_once_when_the_object_dies_or_the_engine_drops() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    define_counter(&mut engine, &drops);
    eval(
        &mut engine,
        "var kept = []; for (let i = 0; i < 10; i++) { const c = new Counter(); if (i % 3 == 0) kept.push(c); }",
    );
    engine.collect_garbage();
    assert_eq!(drops.count(), 6);
    engine.collect_garbage();
    assert_eq!(drops.count(), 6);
    let engine = std::thread::spawn(move || {
        let mut engine = engine;
        eval(&mut engine, "kept.pop()");
        engine.collect_garbage();
        engine
    })
    .join()
    .unwrap();
    assert_eq!(drops.count(), 7);
    drop(engine);
    assert_eq!(drops.count(), 10);
}

/// Host data whose finalizer or trace panics on request.
struct Touchy {
    panic_in_drop: bool,
    panic_in_trace: Arc<AtomicBool>,
    child: Option<Stored>,
    _drops: Finalized,
}

impl HostData for Touchy {
    fn trace(&self, tracer: &Tracer<'_>) {
        if self.panic_in_trace.load(Ordering::Relaxed) {
            panic!("trace panic");
        }
        self.child.trace(tracer);
    }
}

impl Drop for Touchy {
    fn drop(&mut self) {
        if self.panic_in_drop {
            panic!("finalizer panic");
        }
    }
}

/// Defines `touchy(panicInDrop, child)`, which makes a `Touchy` holding
/// `child`, and `gc()`, which collects.
fn define_touchy(engine: &mut JsEngine, drops: &Drops, panic_in_trace: &Arc<AtomicBool>) {
    let (drops, panic_in_trace) = (drops.clone(), panic_in_trace.clone());
    define(engine, move |ctx| {
        let touchy = ctx.new_function("touchy", 2, move |ctx, call| {
            let panic_in_drop = call
                .args
                .get(0)
                .is_some_and(|value| ctx.get(value) == Value::bool(true));
            let child = call.args.get(1).map(|child| ctx.store(child));
            let data = Touchy {
                panic_in_drop,
                panic_in_trace: panic_in_trace.clone(),
                child,
                _drops: drops.track(),
            };
            ctx.new_host_object(None, data)
        })?;
        ctx.define_global("touchy", touchy)?;
        let gc = ctx.new_function("gc", 0, |ctx, _| {
            ctx.collect();
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("gc", gc)
    });
}

/// Makes `count` touchy objects that only the host keeps alive, until it
/// releases them.
fn touchy_held_by_host(
    engine: &mut JsEngine,
    count: usize,
    panic_in_drop: bool,
) -> Vec<Persistent> {
    engine
        .scope(|ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            let key = ctx.intern_str("touchy")?;
            let touchy = get_property(ctx, global, key)?;
            let touchy = ctx.root(touchy)?;
            let panic_in_drop = ctx.root(Value::bool(panic_in_drop))?;
            let mut held = Vec::new();
            for _ in 0..count {
                let args = ctx.args(&[panic_in_drop])?;
                let object =
                    sandbolt_runtime::internal::ops::call::call(ctx, touchy, global, args)?;
                let object = ctx.root(object)?;
                held.push(ctx.persist(object)?);
            }
            Ok(held)
        })
        .unwrap()
}

fn release(engine: &mut JsEngine, held: Vec<Persistent>) {
    for root in held {
        engine.runtime_mut().release_persistent(root).unwrap();
    }
}

#[test]
fn a_panicking_finalizer_reaches_the_host_and_the_others_still_run() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    let never = Arc::new(AtomicBool::new(false));
    define_touchy(&mut engine, &drops, &never);
    let mut dead = touchy_held_by_host(&mut engine, 1, true);
    dead.extend(touchy_held_by_host(&mut engine, 5, false));
    eval(
        &mut engine,
        "var after = 'nothing'; var live = []; for (let i = 0; i < 50; i++) live.push(touchy(false, { i })); 0",
    );
    release(&mut engine, dead);
    let payload = catch_unwind(AssertUnwindSafe(|| engine.collect_garbage())).unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"finalizer panic"));
    assert_eq!(drops.count(), 6);
    // Objects reached only through live host data survive this collection
    // and the next, so the sweep left no stale marks behind.
    engine.collect_garbage();
    let live = engine.scope(|ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object))?;
        let key = ctx.intern_str("live")?;
        let live = get_property(ctx, global, key)?;
        let live = ctx.root(live)?;
        let mut loaded = 0;
        for index in 0..50 {
            let key = ctx.intern_str(&index.to_string())?;
            let holder = get_property(ctx, live, key)?;
            let holder = ctx.root(holder)?;
            let child = ctx.host_data::<Touchy>(holder)?.child.unwrap();
            ctx.load(child)?;
            loaded += 1;
        }
        Ok(loaded)
    });
    assert_eq!(live, Ok(50));

    // A finalizer that panics in a collection a script runs stops the script.
    let dead = touchy_held_by_host(&mut engine, 1, true);
    release(&mut engine, dead);
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.eval(
            "try { gc(); after = 'gc'; } finally { after = 'finally'; }",
            EvalOptions::default(),
        )
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"finalizer panic"));
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn a_panicking_trace_frees_nothing_and_reaches_the_host() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    let panic_in_trace = Arc::new(AtomicBool::new(false));
    define_touchy(&mut engine, &drops, &panic_in_trace);
    eval(&mut engine, "var kept = touchy(false, { value: 1 }); 0");
    let dead = touchy_held_by_host(&mut engine, 5, false);
    release(&mut engine, dead);
    panic_in_trace.store(true, Ordering::Relaxed);
    let payload = catch_unwind(AssertUnwindSafe(|| engine.collect_garbage())).unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"trace panic"));
    assert_eq!(drops.count(), 0, "the collection freed nothing");
    panic_in_trace.store(false, Ordering::Relaxed);
    engine.collect_garbage();
    assert_eq!(drops.count(), 5);
    let kept = engine.scope(|ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object))?;
        let key = ctx.intern_str("kept")?;
        let kept = get_property(ctx, global, key)?;
        let kept = ctx.root(kept)?;
        let child = ctx.host_data::<Touchy>(kept)?.child.unwrap();
        ctx.load(child).map(drop)
    });
    assert_eq!(kept, Ok(()));
}

#[test]
fn host_data_survives_a_retried_allocation_and_drops_once_when_never_placed() {
    struct Big {
        bytes: [u8; 64 * 1024],
        _drops: Finalized,
    }
    impl HostData for Big {}
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 2 * 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    let drops = Drops::default();
    eval(
        &mut engine,
        "var junk = []; try { for (;;) junk.push(new Array(64).fill(0)); } catch {} junk = null; 0",
    );
    let before = engine.runtime().heap().collection_count();
    let placed = engine.scope(|ctx| {
        let big = Big {
            bytes: [7; 64 * 1024],
            _drops: drops.track(),
        };
        let object = ctx.new_host_object(None, big)?;
        ctx.define_global("big", object)?;
        Ok(ctx.host_data::<Big>(object)?.bytes[100])
    });
    assert_eq!(placed, Ok(7));
    assert!(engine.runtime().heap().collection_count() > before);
    assert_eq!(
        drops.count(),
        0,
        "the retry placed the data the first try handed back"
    );

    engine.runtime().heap().ledger.fail_after(Some(0));
    let refused = engine.scope(|ctx| {
        let big = Big {
            bytes: [0; 64 * 1024],
            _drops: drops.track(),
        };
        ctx.new_host_object(None, big).map(drop)
    });
    assert!(matches!(refused, Err(EngineError::OutOfMemory { .. })));
    assert_eq!(drops.count(), 1);
}

#[test]
fn a_heap_charge_counts_toward_the_cap_until_it_drops() {
    struct Buffer {
        data: Vec<u8>,
        charge: HeapCharge,
    }
    impl HostData for Buffer {}
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 8 * 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    let settled = |engine: &mut JsEngine| {
        engine.collect_garbage();
        engine.heap_bytes()
    };
    let base = settled(&mut engine);
    define(&mut engine, |ctx| {
        let charge = ctx.charge_bytes(1024 * 1024)?;
        let buffer = Buffer {
            data: vec![0; 1024 * 1024],
            charge,
        };
        let buffer = ctx.new_host_object(None, buffer)?;
        ctx.define_global("buffer", buffer)
    });
    let charged = settled(&mut engine) - base;
    assert!(
        (1024 * 1024..1024 * 1024 + 64 * 1024).contains(&charged),
        "{charged}"
    );
    define(&mut engine, |ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object))?;
        let key = ctx.intern_str("buffer")?;
        let buffer = get_property(ctx, global, key)?;
        let buffer = ctx.root(buffer)?;
        let extra = ctx.charge_bytes(1024 * 1024)?;
        let buffer = ctx.host_data_mut::<Buffer>(buffer)?;
        buffer.data.resize(2 * 1024 * 1024, 0);
        buffer.charge.merge(extra);
        assert_eq!(buffer.charge.bytes(), 2 * 1024 * 1024);
        assert!(buffer.charge.resize(64 * 1024 * 1024).is_err());
        buffer.charge.resize(1024 * 1024).unwrap();
        buffer.data.truncate(1024 * 1024);
        Ok(())
    });
    assert_eq!(settled(&mut engine) - base, charged);
    let refused = engine.scope(|ctx| ctx.charge_bytes(64 * 1024 * 1024).map(drop));
    assert!(matches!(refused, Err(EngineError::OutOfMemory { .. })));
    eval(&mut engine, "delete globalThis.buffer");
    assert!(settled(&mut engine) < base + 64 * 1024);
}

#[test]
fn a_host_function_reaches_its_own_data() {
    struct Greeting(String);
    impl HostData for Greeting {}
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let greet =
            ctx.new_function_with_data("greet", 0, Greeting("hello".into()), |ctx, call| {
                let text = ctx.host_data::<Greeting>(call.callee)?.0.clone();
                ctx.new_string(&text)
            })?;
        ctx.define_global("greet", greet)
    });
    assert_eq!(
        eval(&mut engine, "greet() + ', ' + greet.name"),
        "hello, greet"
    );
}

#[test]
fn a_host_function_returning_normally_drops_a_throw_it_caught() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 2 * 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    define(&mut engine, |ctx| {
        let ignore = ctx.new_function("ignore", 1, |ctx, call| {
            let callee = call.args.get(0).unwrap();
            let _ =
                sandbolt_runtime::internal::ops::call::call(ctx, callee, call.this, Args::empty());
            let _ = ctx.new_string(&"a".repeat(3 * 1024 * 1024));
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("ignore", ignore)?;
        let bare = ctx.new_function("bare", 0, |_, _| Err(Abrupt::Thrown))?;
        ctx.define_global("bare", bare)
    });
    assert_eq!(
        eval(
            &mut engine,
            "ignore(() => { throw Error('stale'); }); try { bare() } catch (e) { e.constructor.name + ': ' + e.message }"
        ),
        "TypeError: a host function threw without an exception"
    );
    assert!(!engine.runtime().is_oom());
    assert_eq!(engine.runtime().pending_exception(), None);
}

#[test]
fn a_host_function_keeps_a_length_past_i32() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    define(&mut engine, |ctx| {
        let wide = ctx.new_function("wide", 3_000_000_000, |ctx, _| ctx.root(Value::UNDEFINED))?;
        ctx.define_global("wide", wide)
    });
    assert_eq!(eval(&mut engine, "wide.length"), "3000000000");
}

#[test]
fn a_scope_asks_the_interrupt_handler_once_as_it_starts() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let counted = polls.clone();
    engine.set_interrupt_handler(Some(Box::new(move || {
        counted.fetch_add(1, Ordering::Relaxed);
        false
    })));
    engine.scope(|_| Ok(())).unwrap();
    assert_eq!(polls.load(Ordering::Relaxed), 1);
}

#[test]
fn matches_with_many_captures_ask_the_interrupt_handler_as_they_are_read() {
    // Room on the stack for a callback with 32,770 arguments.
    let mut engine = JsEngine::new(EngineLimits {
        stack_bytes: 8 << 20,
        ..EngineLimits::default()
    })
    .unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let counted = polls.clone();
    engine.set_interrupt_handler(Some(Box::new(move || {
        counted.fetch_add(1, Ordering::Relaxed);
        false
    })));
    eval(
        &mut engine,
        "var re = new RegExp('(?<a0>)' + '()'.repeat(32766), 'd');
         var plain = new RegExp('()'.repeat(32767))",
    );
    // Results of 32,768 captures each, read in chunks of 256 between polls.
    for (script, length) in [
        ("re.exec('').length", "32768"),
        ("Object.keys(re.exec('').indices).length", "32769"),
        ("'xy'.split(plain).length", "32769"),
        ("'x'.replace(plain, (...args) => args.length)", "32770x"),
    ] {
        let before = polls.load(Ordering::Relaxed);
        assert_eq!(eval(&mut engine, script), length, "{script}");
        let asked = polls.load(Ordering::Relaxed) - before;
        assert!(asked >= 120, "{script}: {asked} polls");
    }
}

#[test]
fn engine_state_is_shared_by_host_functions_and_traced_as_a_root() {
    struct Registry {
        callbacks: Vec<Stored>,
        _drops: Finalized,
    }
    impl HostData for Registry {
        fn trace(&self, tracer: &Tracer<'_>) {
            self.callbacks
                .iter()
                .for_each(|callback| callback.trace(tracer));
        }
    }
    let drops = Drops::default();
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_state(Registry {
        callbacks: Vec::new(),
        _drops: drops.track(),
    });
    define(&mut engine, |ctx| {
        let register = ctx.new_function("register", 1, |ctx, call| {
            let callback = ctx.store(call.args.get(0).unwrap());
            let registry = ctx.state_mut::<Registry>().unwrap();
            registry.callbacks.push(callback);
            let count = registry.callbacks.len() as i32;
            ctx.root(Value::int32(count))
        })?;
        ctx.define_global("register", register)?;
        let fire = ctx.new_function("fire", 0, |ctx, call| {
            let count = ctx.state::<Registry>().unwrap().callbacks.len();
            for index in 0..count {
                let callback = ctx.state::<Registry>().unwrap().callbacks[index];
                let callback = ctx.load(callback)?;
                sandbolt_runtime::internal::ops::call::call(
                    ctx,
                    callback,
                    call.this,
                    Args::empty(),
                )?;
            }
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define_global("fire", fire)
    });
    eval(
        &mut engine,
        "var log = []; register(() => log.push('a')); register(() => log.push('b'))",
    );
    engine.collect_garbage();
    assert_eq!(eval(&mut engine, "fire(); fire(); log.join('')"), "abab");
    engine.set_state(Registry {
        callbacks: Vec::new(),
        _drops: drops.track(),
    });
    assert_eq!(drops.count(), 1, "the state it replaced dropped");
    assert_eq!(eval(&mut engine, "fire(); log.length"), "4");
    struct Unset;
    impl HostData for Unset {}
    let missing = engine.scope(|ctx| Ok(ctx.state::<Unset>().is_none()));
    assert_eq!(missing, Ok(true));
    drop(engine);
    assert_eq!(drops.count(), 2);
}

#[test]
fn a_host_panic_in_a_collection_an_allocation_needed_stops_the_script_uncatchably() {
    for (panic_in_drop, panic_in_trace, expected) in [
        (true, false, "finalizer panic"),
        (false, true, "trace panic"),
    ] {
        let mut engine = JsEngine::new(EngineLimits {
            heap_bytes: 4 * 1024 * 1024,
            ..EngineLimits::default()
        })
        .unwrap();
        let drops = Drops::default();
        let trace = Arc::new(AtomicBool::new(false));
        define_touchy(&mut engine, &drops, &trace);
        eval(
            &mut engine,
            "var after = 'nothing'; var kept = touchy(false); 0",
        );
        let dead = touchy_held_by_host(&mut engine, 1, panic_in_drop);
        release(&mut engine, dead);
        trace.store(panic_in_trace, Ordering::Relaxed);
        let payload = catch_unwind(AssertUnwindSafe(|| {
            engine.eval(
                "try { 'a'.repeat(8 * 1024 * 1024); after = 'allocated'; }
                 catch (e) { after = 'caught'; } finally { after += ':finally'; }",
                EvalOptions::default(),
            )
        }))
        .unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&expected));
        trace.store(false, Ordering::Relaxed);
        assert_eq!(eval(&mut engine, "after"), "nothing", "{expected}");
    }
}

#[test]
fn installing_the_host_bridge_resumes_a_panic_from_its_collection() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    let never = Arc::new(AtomicBool::new(false));
    define_touchy(&mut engine, &drops, &never);
    let dead = touchy_held_by_host(&mut engine, 1, true);
    release(&mut engine, dead);
    engine.runtime().heap().ledger.set_gc_threshold(1);
    let payload = catch_unwind(AssertUnwindSafe(|| {
        engine.install_host_bridge(Box::new(|text| text.to_owned()))
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"finalizer panic"));
    assert_eq!(drops.count(), 1);
}

#[test]
fn dropping_the_engine_resumes_a_finalizer_panic_unless_already_unwinding() {
    let drops = Drops::default();
    let never = Arc::new(AtomicBool::new(false));
    let make = || {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        define_touchy(&mut engine, &drops, &never);
        eval(
            &mut engine,
            "var kept = [touchy(false), touchy(true), touchy(false)]; 0",
        );
        engine
    };
    let engine = make();
    let payload = catch_unwind(AssertUnwindSafe(move || drop(engine))).unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"finalizer panic"));
    assert_eq!(drops.count(), 3, "every finalizer runs");

    // Dropped while the host is already unwinding, the engine drops the
    // finalizer's panic rather than abort the process.
    let engine = make();
    let payload = catch_unwind(AssertUnwindSafe(move || {
        let _engine = engine;
        panic!("host panic");
    }))
    .unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"host panic"));
    assert_eq!(drops.count(), 6);
}

#[test]
fn a_host_finalizer_runs_before_a_finalization_registry_callback() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let drops = Drops::default();
    define_counter(&mut engine, &drops);
    let seen = drops.clone();
    define(&mut engine, move |ctx| {
        let finalized = ctx.new_function("finalized", 0, move |ctx, _| {
            ctx.root(Value::int32(seen.count() as i32))
        })?;
        ctx.define_global("finalized", finalized)
    });
    eval(
        &mut engine,
        "var seen = 'not yet'; var registry = new FinalizationRegistry(() => { seen = finalized(); });
         registry.register(new Counter(), 0); 0",
    );
    engine.collect_garbage();
    assert_eq!(drops.count(), 1);
    assert_eq!(eval(&mut engine, "seen"), "not yet");
    engine.run_jobs().unwrap();
    assert_eq!(eval(&mut engine, "seen"), "1");
}

#[test]
fn a_heap_charge_dropped_on_another_thread_returns_its_bytes() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.collect_garbage();
    let base = engine.heap_bytes();
    let charge = engine.scope(|ctx| ctx.charge_bytes(1 << 20)).unwrap();
    assert!(engine.heap_bytes() >= base + (1 << 20));
    std::thread::spawn(move || drop(charge)).join().unwrap();
    engine.collect_garbage();
    assert!(
        engine.heap_bytes() < base + (1 << 16),
        "{base} {}",
        engine.heap_bytes()
    );
}
