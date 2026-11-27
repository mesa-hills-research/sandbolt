//! The embedder's view of the engine: moving it between threads, roots,
//! host functions and host objects.

#![deny(unsafe_code)]

use sandbolt_runtime::api::{EvalOptions, JsEngine};
use sandbolt_runtime::ledger::HeapLedger;
use sandbolt_runtime::{EngineLimits, Value};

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
