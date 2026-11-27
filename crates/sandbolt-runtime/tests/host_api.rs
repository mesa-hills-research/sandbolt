//! The embedder's view of the engine: moving it between threads, roots,
//! host functions and host objects.

#![deny(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::Duration;

use sandbolt_runtime::api::{EvalOptions, JsEngine, ModuleLoader, ResolvedModule};
use sandbolt_runtime::ledger::HeapLedger;
use sandbolt_runtime::{EngineError, EngineLimits, Value};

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
