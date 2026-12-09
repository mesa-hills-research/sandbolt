//! Each call into the engine ends by running the jobs it left, unless the
//! host turns that off and runs them itself.

use std::time::Duration;

use sandbolt::{Engine, EngineError, EvalOptions};

fn read(engine: &mut Engine, expression: &str) -> String {
    engine
        .eval_to_string(expression, EvalOptions::default())
        .unwrap()
}

fn run(engine: &mut Engine, source: &str) -> Result<(), EngineError> {
    engine.eval(source, EvalOptions::default())
}

#[test]
fn a_call_ends_by_running_the_jobs_it_left() {
    let mut engine = Engine::new().unwrap();
    run(
        &mut engine,
        "globalThis.log = []; Promise.resolve(1).then(n => log.push(n)).then(() => log.push(2));",
    )
    .unwrap();
    assert_eq!(read(&mut engine, "log.join()"), "1,2");

    let pending = engine.scope(|scope| {
        let (promise, resolver) = scope.new_promise()?;
        scope.define_global("ready", promise)?;
        scope.resolve(resolver, "ready")
    });
    pending.unwrap();
    run(&mut engine, "ready.then(v => log.push(v));").unwrap();
    assert_eq!(read(&mut engine, "log.join()"), "1,2,ready");
}

#[test]
fn without_auto_jobs_they_wait_for_run_jobs() {
    let mut engine = Engine::builder().auto_jobs(false).build().unwrap();
    run(
        &mut engine,
        "globalThis.log = []; Promise.resolve(1).then(n => log.push(n));",
    )
    .unwrap();
    assert_eq!(read(&mut engine, "log.join()"), "");
    engine.run_jobs().unwrap();
    assert_eq!(read(&mut engine, "log.join()"), "1");
}

#[test]
fn a_call_that_threw_runs_its_jobs_and_keeps_its_error() {
    let mut engine = Engine::new().unwrap();
    let error = run(
        &mut engine,
        "Promise.resolve().then(() => globalThis.ran = true); throw new Error('late');",
    )
    .unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception) if exception.message == "late"),
        "{error:?}"
    );
    assert_eq!(read(&mut engine, "ran"), "true");
}

#[test]
fn jobs_a_stopped_call_left_run_as_the_next_call_ends() {
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        stop.interrupt();
    });
    let looped = run(
        &mut engine,
        "Promise.resolve().then(() => globalThis.ran = true); for (;;) {}",
    );
    watchdog.join().unwrap();
    assert!(
        matches!(looped, Err(EngineError::Interrupted { .. })),
        "{looped:?}"
    );
    engine.clear_interrupt();
    assert_eq!(read(&mut engine, "typeof ran"), "undefined");
    assert_eq!(read(&mut engine, "typeof ran"), "boolean");
}
