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

#[test]
fn a_reader_sees_what_the_jobs_left_and_its_own_jobs_run() {
    let mut engine = Engine::new().unwrap();
    let price = engine.eval_with(
        "const shelf = { price: 1 }; Promise.resolve().then(() => shelf.price++); shelf",
        EvalOptions::default(),
        |scope, shelf| scope.get::<u32>(shelf, "price"),
    );
    assert_eq!(price, Ok(2));

    let queued = engine.eval_with(
        "globalThis.count = 0; () => Promise.resolve().then(() => count++)",
        EvalOptions::default(),
        |scope, queue| {
            let this = scope.undefined()?;
            scope.call(queue, this, &[]).map(drop)
        },
    );
    queued.unwrap();
    assert_eq!(read(&mut engine, "count"), "1");

    let mut manual = Engine::builder().auto_jobs(false).build().unwrap();
    let price = manual.eval_with(
        "const shelf = { price: 1 }; Promise.resolve().then(() => shelf.price++); shelf",
        EvalOptions::default(),
        |scope, shelf| scope.get::<u32>(shelf, "price"),
    );
    assert_eq!(price, Ok(1));
}

#[test]
fn a_module_reader_sees_what_the_jobs_left_and_its_own_jobs_run() {
    let mut engine = Engine::new().unwrap();
    let source = "export let score = 1; Promise.resolve().then(() => { score = 2 }); \
                  export const later = () => Promise.resolve().then(() => { score = 3 });";
    let score = engine.eval_module_with("scores.js", source, |scope, exports| {
        let score = scope.get::<u32>(exports, "score")?;
        let later = scope.get(exports, "later")?;
        let this = scope.undefined()?;
        scope.call(later, this, &[])?;
        Ok(score)
    });
    assert_eq!(score, Ok(2));
    let score = engine.eval_module_with(
        "check.js",
        "import { score } from 'scores.js'; export { score };",
        |scope, exports| scope.get::<u32>(exports, "score"),
    );
    assert_eq!(score, Ok(3));
}

#[test]
fn an_awaited_value_s_reader_has_its_jobs_run_before_wait_returns() {
    let mut engine = Engine::new().unwrap();
    let promise = engine
        .eval_with(
            "globalThis.n = 0; Promise.resolve(() => Promise.resolve().then(() => n++))",
            EvalOptions::default(),
            |scope, promise| scope.persist(promise),
        )
        .unwrap();
    engine
        .await_promise_with(promise, |scope, next| {
            let this = scope.undefined()?;
            scope.call(next, this, &[]).map(drop)
        })
        .wait()
        .unwrap();
    assert_eq!(read(&mut engine, "n"), "1");
}

#[test]
fn collecting_garbage_runs_the_finalizers_it_queues() {
    let mut engine = Engine::new().unwrap();
    run(
        &mut engine,
        "globalThis.n = 0; \
         globalThis.registry = new FinalizationRegistry(v => { n += v }); \
         registry.register({}, 3);",
    )
    .unwrap();
    engine.collect_garbage().unwrap();
    assert_eq!(read(&mut engine, "n"), "3");

    let mut manual = Engine::builder().auto_jobs(false).build().unwrap();
    run(
        &mut manual,
        "globalThis.n = 0; \
         globalThis.registry = new FinalizationRegistry(v => { n += v }); \
         registry.register({}, 3);",
    )
    .unwrap();
    manual.collect_garbage().unwrap();
    assert_eq!(read(&mut manual, "n"), "0");
    manual.run_jobs().unwrap();
    assert_eq!(read(&mut manual, "n"), "3");

    run(
        &mut engine,
        "globalThis.failing = new FinalizationRegistry(() => { throw new Error('cleanup') }); \
         failing.register({}, 0);",
    )
    .unwrap();
    let error = engine.collect_garbage().unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception) if exception.message == "cleanup"),
        "{error:?}"
    );
}

#[test]
fn a_module_body_runs_before_the_jobs_left_from_earlier() {
    let mut engine = Engine::new().unwrap();
    let resolver = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            scope.define_global("input", promise)?;
            Ok(resolver)
        })
        .unwrap();
    run(&mut engine, "globalThis.n = 0; input.then(() => n++);").unwrap();
    resolver.resolve(1);
    let initial =
        engine.eval_module_with("main.js", "export const initial = n;", |scope, exports| {
            scope.get::<u32>(exports, "initial")
        });
    assert_eq!(initial, Ok(0));
    assert_eq!(read(&mut engine, "n"), "1");

    // A module that fails to compile ends its call at the same checkpoint.
    let resolver = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            scope.define_global("next", promise)?;
            Ok(resolver)
        })
        .unwrap();
    run(&mut engine, "next.then(() => n++);").unwrap();
    resolver.resolve(2);
    let broken = engine.eval_module("broken.js", "export const = ;");
    assert!(
        matches!(broken, Err(EngineError::Thrown(ref exception)) if exception.name == "SyntaxError"),
        "{broken:?}"
    );
    assert_eq!(read(&mut engine, "n"), "2");
}
