//! A host whose functions return promises that worker threads settle, and
//! that awaits a script's async result as a Rust future.

#![deny(unsafe_code)]

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use sandbolt::{EngineError, EngineLimits, EvalOptions, JsEngine};

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park_timeout(Duration::from_secs(1)),
        }
    }
}

fn engine_with_fetch() -> JsEngine {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .scope(|scope| {
            let fetch = scope.new_function("fetchText", 1, |scope, call| {
                let url: String = scope.arg(call.args, 0)?;
                let (promise, resolver) = scope.new_promise()?;
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(5));
                    match url.strip_prefix("https://example.test/") {
                        Some(path) => resolver.resolve(format!("body of {path}")),
                        None => resolver.reject_with(move |scope| {
                            scope.new_error(&format!("no route to {url}"))
                        }),
                    }
                });
                Ok(promise)
            })?;
            scope.define_global("fetchText", fetch)
        })
        .unwrap();
    engine
}

#[test]
fn a_script_awaits_host_work_and_the_host_awaits_the_script() {
    let mut engine = engine_with_fetch();
    let source = "(async () => { \
                    const [a, b] = await Promise.all([fetchText('https://example.test/a'), \
                                                      fetchText('https://example.test/b')]); \
                    return a + ' / ' + b; })()";
    let main = engine
        .eval_with(source, EvalOptions::default(), |scope, promise| {
            scope.persist(promise)
        })
        .unwrap();
    let text = block_on(engine.await_promise(main, |scope, value| scope.from_js::<String>(value)));
    assert_eq!(text.as_deref(), Ok("body of a / body of b"));
}

#[test]
fn a_rejection_from_host_work_reaches_the_host_as_an_error() {
    let mut engine = engine_with_fetch();
    let main = engine
        .eval_with(
            "fetchText('ftp://elsewhere')",
            EvalOptions::default(),
            |scope, promise| scope.persist(promise),
        )
        .unwrap();
    let error = block_on(engine.await_promise(main, |_, _| Ok(()))).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
            if exception.to_string() == "Error: no route to ftp://elsewhere"),
        "{error:?}"
    );
}
