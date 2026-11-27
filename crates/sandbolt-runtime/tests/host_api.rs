//! The embedder's view of the engine: moving it between threads, roots,
//! host functions and host objects.

#![deny(unsafe_code)]

use sandbolt_runtime::api::{EvalOptions, JsEngine};
use sandbolt_runtime::EngineLimits;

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
