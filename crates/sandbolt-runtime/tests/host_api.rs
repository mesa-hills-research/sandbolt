//! The embedder's view of the engine: moving it between threads, roots,
//! host functions and host objects.

#![deny(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use sandbolt_runtime::api::{EvalOptions, JsEngine, ModuleLoader, ResolvedModule};
use sandbolt_runtime::ledger::HeapLedger;
use sandbolt_runtime::ops::property::get_property;
use sandbolt_runtime::{Abrupt, Args, EngineError, EngineLimits, ExecCtx, JsResult, Value};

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
    assert_eq!(result, Err(EngineError::Interrupted));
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
    assert_eq!(result, Err(EngineError::Interrupted));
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
    assert_eq!(engine.run_jobs(), Err(EngineError::Interrupted));
    assert_eq!(
        engine.eval("1", EvalOptions::default()),
        Err(EngineError::Interrupted)
    );
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "jobs"), "0");
    // A handle made before the clear can't stop a later task.
    old.interrupt();
    let sum = "let n = 0; for (let i = 0; i < 100000; i++) n += i; n";
    assert_eq!(eval(&mut engine, sum), "4999950000");
    let new = engine.interrupt_handle();
    new.interrupt();
    assert_eq!(
        engine.eval(sum, EvalOptions::default()),
        Err(EngineError::Interrupted)
    );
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
fn a_request_made_inside_host_code_stops_the_script_as_it_returns() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let stop = engine.interrupt_handle();
    engine.set_print_callback(Box::new(move |_| stop.interrupt()));
    let printed = engine.eval(
        "var after = 'nothing'; try { print(1); after = 'print'; } finally { after = 'finally'; }",
        EvalOptions::default(),
    );
    assert_eq!(printed, Err(EngineError::Interrupted));
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "after"), "nothing");

    struct Refusing(sandbolt_runtime::api::InterruptHandle);
    impl ModuleLoader for Refusing {
        fn resolve(&mut self, _: &str, _: &str, _: Option<&str>) -> Result<ResolvedModule, String> {
            self.0.interrupt();
            Err("no modules".into())
        }
    }
    let stop = engine.interrupt_handle();
    engine.set_module_loader(Box::new(Refusing(stop)));
    eval(
        &mut engine,
        "import('m').then(() => { after = 'then'; }, () => { after = 'catch'; })",
    );
    assert_eq!(engine.run_jobs(), Err(EngineError::Interrupted));
    engine.clear_interrupt();
    engine.run_jobs().unwrap();
    assert_eq!(eval(&mut engine, "after"), "nothing");
}

#[test]
fn a_panicking_module_loader_reaches_the_host_and_leaves_the_engine_usable() {
    struct Panicking;
    impl ModuleLoader for Panicking {
        fn resolve(&mut self, _: &str, _: &str, _: Option<&str>) -> Result<ResolvedModule, String> {
            panic!("loader panic")
        }
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(Box::new(Panicking));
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
            for index in 0..call.args.len() {
                sum += ctx.get(call.args.get(index).unwrap()).as_number().unwrap() as i32;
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
            .is_err_and(|error| matches!(error, EngineError::Thrown { message, .. } if message.contains("not a constructor")))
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
            let result = sandbolt_runtime::ops::call::call(ctx, callee, call.this, args)?;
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
            sandbolt_runtime::ops::call::call(ctx, boom, global, Args::empty())?;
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
            let result = sandbolt_runtime::ops::call::call(ctx, callee, call.this, Args::empty());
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
    assert_eq!(result, Err(EngineError::Interrupted));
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
    let thrown = engine.scope(|ctx| -> JsResult<()> { Err(ctx.throw_type_error("from the host")) });
    assert!(
        matches!(thrown, Err(EngineError::Thrown { message, .. }) if message.contains("from the host"))
    );
    let stop = engine.interrupt_handle();
    stop.interrupt();
    assert_eq!(engine.scope(|_| Ok(())), Err(EngineError::Interrupted));
}
