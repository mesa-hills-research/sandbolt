//! A rejected promise that nothing handles is an error from the call that
//! ran the jobs dry, once.

use sandbolt::{Engine, EngineError, EvalOptions, Persistent};

fn run(engine: &mut Engine, source: &str) -> Result<(), EngineError> {
    engine.eval(source, EvalOptions::default())
}

fn read(engine: &mut Engine, expression: &str) -> String {
    engine
        .eval_to_string(expression, EvalOptions::default())
        .unwrap()
}

fn persist(engine: &mut Engine, source: &str) -> Result<Persistent, EngineError> {
    engine.eval_with(source, EvalOptions::default(), |scope, value| {
        scope.persist(value)
    })
}

#[track_caller]
fn assert_thrown(result: Result<impl std::fmt::Debug, EngineError>, expected: &str) {
    match result {
        Err(EngineError::Thrown(exception)) => assert_eq!(exception.to_string(), expected),
        other => panic!("expected {expected:?} thrown, got {other:?}"),
    }
}

#[test]
fn an_async_function_that_throws_fails_the_call() {
    let mut engine = Engine::new().unwrap();
    let source =
        "async function main() { throw new Error('boom') } main(); globalThis.after = 'ran'";
    assert_thrown(run(&mut engine, source), "Error: boom");
    assert_eq!(read(&mut engine, "after"), "ran");
    engine.run_jobs().unwrap();
}

#[test]
fn a_throw_inside_a_job_fails_the_call() {
    let mut engine = Engine::new().unwrap();
    let source = "Promise.resolve().then(() => { undefinedFunction() })";
    assert_thrown(
        run(&mut engine, source),
        "ReferenceError: undefinedFunction is not defined",
    );
}

#[test]
fn promise_reject_fails_the_call_and_replaces_its_value() {
    let mut engine = Engine::new().unwrap();
    assert_thrown(
        run(&mut engine, "Promise.reject(new Error('lost'))"),
        "Error: lost",
    );
    let value = engine.eval_to_string("Promise.reject(3); 'value'", EvalOptions::default());
    assert_thrown(value, "3");
}

#[test]
fn a_failed_top_level_await_fails_its_module_once() {
    let mut engine = Engine::new().unwrap();
    let module = engine.eval_module::<()>("tla.js", "await Promise.reject(new Error('tla'));");
    assert_thrown(module, "Error: tla");
    engine.run_jobs().unwrap();
}

#[test]
fn a_rejection_is_reported_once_and_others_with_it_go() {
    let mut engine = Engine::new().unwrap();
    assert_thrown(
        run(&mut engine, "Promise.reject(1); Promise.reject(2);"),
        "1",
    );
    engine.run_jobs().unwrap();
    run(&mut engine, "globalThis.fine = true").unwrap();
}

#[test]
fn a_handler_attached_before_the_jobs_run_dry_handles_it() {
    let mut engine = Engine::new().unwrap();
    let source = "const p = Promise.reject(new Error('late')); \
                  Promise.resolve().then(() => p.catch(e => globalThis.caught = e.message));";
    run(&mut engine, source).unwrap();
    assert_eq!(read(&mut engine, "caught"), "late");
}

#[test]
fn reporting_can_be_turned_off() {
    let mut engine = Engine::builder()
        .report_unhandled_rejections(false)
        .build()
        .unwrap();
    run(&mut engine, "Promise.reject(new Error('quiet'))").unwrap();
    engine.run_jobs().unwrap();
}

#[test]
fn without_auto_jobs_run_jobs_reports_it() {
    let mut engine = Engine::builder().auto_jobs(false).build().unwrap();
    run(
        &mut engine,
        "Promise.resolve().then(() => { throw new Error('in a job') })",
    )
    .unwrap();
    assert_thrown(engine.run_jobs(), "Error: in a job");
    engine.run_jobs().unwrap();
}

#[test]
fn a_rejection_from_another_thread_is_reported() {
    let mut engine = Engine::new().unwrap();
    let resolver = engine.scope(|scope| Ok(scope.new_promise()?.1)).unwrap();
    std::thread::spawn(move || resolver.reject("from a worker"))
        .join()
        .unwrap();
    assert_thrown(engine.run_jobs(), "from a worker");
}

#[test]
fn a_promise_the_host_awaits_is_handled() {
    let mut engine = Engine::builder().auto_jobs(false).build().unwrap();
    let promise = persist(&mut engine, "Promise.reject(new Error('awaited'))").unwrap();
    assert_thrown(engine.await_promise::<()>(promise).wait(), "Error: awaited");
    engine.run_jobs().unwrap();

    let mut engine = Engine::new().unwrap();
    let resolver = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            scope.define_global("input", promise)?;
            Ok(resolver)
        })
        .unwrap();
    let promise = persist(
        &mut engine,
        "(async () => { await input; throw new Error('after') })()",
    )
    .unwrap();
    let worker = std::thread::spawn(move || resolver.resolve(1));
    assert_thrown(engine.await_promise::<()>(promise).wait(), "Error: after");
    worker.join().unwrap();
    engine.run_jobs().unwrap();
}

#[test]
fn a_promise_whose_wait_was_dropped_is_reported() {
    use std::future::Future;
    use std::task::{Context, Waker};

    let mut engine = Engine::new().unwrap();
    let (promise, resolver) = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            Ok((scope.persist(promise)?, resolver))
        })
        .unwrap();
    let mut future = engine.await_promise::<()>(promise);
    let polled = std::pin::Pin::new(&mut future).poll(&mut Context::from_waker(Waker::noop()));
    assert!(polled.is_pending());
    drop(future);
    resolver.reject("abandoned");
    assert_thrown(engine.run_jobs(), "abandoned");
}
