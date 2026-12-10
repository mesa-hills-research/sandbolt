use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::task::{Context, Poll, Wake, Waker};

use super::{PanicPoint, panic_at};
use crate::EngineError;
use crate::embed::{
    Clock, Engine, FixedClock, FromJs, Handle, IntoJs, JsResult, Module, ModuleSource, Scope,
    Script, TimeZoneError,
};

fn internal(point: PanicPoint) -> EngineError {
    EngineError::Internal {
        message: format!("a planted panic at {point:?}"),
    }
}

/// The text a panic's payload holds, as `panic!` with a literal makes it.
fn text(payload: Box<dyn Any + Send>) -> &'static str {
    *payload
        .downcast::<&str>()
        .expect("a panic with a literal message")
}

/// Runs `call`, which must panic, and returns the text of its payload.
fn panics<R>(call: impl FnOnce() -> R) -> &'static str {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(_) => panic!("the call returned"),
        Err(payload) => text(payload),
    }
}

/// Every call that runs code returns `error` without running anything.
fn refuses_every_call(engine: &mut Engine, error: &EngineError) {
    let ran = Arc::new(AtomicBool::new(false));
    assert_eq!(engine.run("1"), Err(error.clone()));
    assert_eq!(engine.eval::<f64>("1"), Err(error.clone()));
    assert_eq!(engine.eval_to_string("1"), Err(error.clone()));
    let flag = ran.clone();
    let read = engine.eval_with("1", move |_, _| {
        flag.store(true, Relaxed);
        Ok(())
    });
    assert_eq!(read, Err(error.clone()));
    let flag = ran.clone();
    let scoped = engine.scope(move |_| {
        flag.store(true, Relaxed);
        Ok(())
    });
    assert_eq!(scoped, Err(error.clone()));
    assert_eq!(engine.call::<f64>("Number", (1,)), Err(error.clone()));
    assert_eq!(engine.run_jobs(), Err(error.clone()));
    assert_eq!(engine.collect_garbage(), Err(error.clone()));
    assert_eq!(engine.eval_module("m.js", "1"), Err(error.clone()));
    assert_eq!(engine.define_function("f", |n: f64| n), Err(error.clone()));
    assert!(!ran.load(Relaxed), "a refused call ran host code");
}

#[test]
fn an_engine_panic_is_the_calls_error_and_poisons_the_engine() {
    let mut engine = Engine::new().unwrap();
    let kept = engine
        .eval_with("({})", |scope, value| scope.persist(value))
        .unwrap();
    let stop = engine.interrupt_handle();
    panic_at(Some(PanicPoint::Call));
    let error = engine.eval_to_string("1 + 1").unwrap_err();
    assert_eq!(error, internal(PanicPoint::Call));
    assert_eq!(
        error.to_string(),
        "internal error in Sandbolt: a planted panic at Call"
    );
    refuses_every_call(&mut engine, &error);
    let awaited = engine.await_promise::<f64>(kept);
    assert_eq!(awaited.wait(), Err(error));
    // A handle the host holds still works and drops after the engine.
    stop.interrupt();
    drop(engine);
    stop.interrupt();
}

#[test]
fn a_panic_partway_through_a_collection_poisons_the_engine() {
    let mut engine = Engine::new().unwrap();
    engine
        .run("globalThis.keep = []; for (let i = 0; i < 1000; i++) keep.push({ i });")
        .unwrap();
    let kept = engine
        .eval_with("keep", |scope, keep| scope.persist(keep))
        .unwrap();
    panic_at(Some(PanicPoint::Collection));
    let error = engine.collect_garbage().unwrap_err();
    assert_eq!(error, internal(PanicPoint::Collection));
    refuses_every_call(&mut engine, &error);
    // The engine drops with its marks half made, and then the host's handle.
    drop(engine);
    drop(kept);
}

#[test]
fn a_poisoned_engine_leaves_other_engines_alone() {
    let mut poisoned = Engine::new().unwrap();
    let mut healthy = Engine::new().unwrap();
    panic_at(Some(PanicPoint::Call));
    assert!(poisoned.run("1").is_err());
    assert_eq!(healthy.eval::<f64>("[1, 2].length").unwrap(), 2.0);
    drop(poisoned);
    assert_eq!(healthy.eval::<f64>("3").unwrap(), 3.0);
}

#[test]
fn an_engine_poisoned_inside_another_engines_scope_leaves_the_outer_alone() {
    let mut engine = Engine::new().unwrap();
    let mut inner = Engine::new().unwrap();
    let error = engine
        .scope(|_| {
            panic_at(Some(PanicPoint::Call));
            Ok(inner.run("1"))
        })
        .unwrap();
    assert_eq!(error, Err(internal(PanicPoint::Call)));
    assert_eq!(engine.eval::<f64>("2").unwrap(), 2.0);
}

#[test]
fn an_engine_panic_under_host_code_resumes_as_the_hosts() {
    // A panic that unwinds out of host code counts as the host's, even when
    // it began in a collection that a script the host called ran into.
    let mut engine = Engine::builder().heap_limit(4 << 20).build().unwrap();
    engine
        .run("function churn() { for (let i = 0; i < 1e5; i++) [i, i, i, i]; }")
        .unwrap();
    let run = catch_unwind(AssertUnwindSafe(|| {
        engine.scope(|scope| {
            let global = scope.global()?;
            let churn = scope.get(global, "churn")?;
            panic_at(Some(PanicPoint::Collection));
            scope.call::<()>(churn, (), ())
        })
    }));
    let payload = run.unwrap_err();
    let message = payload.downcast_ref::<String>().map(String::as_str);
    assert_eq!(message, Some("a planted panic at Collection"));
    panic_at(None);
}

struct Bomb;

impl<'s> IntoJs<'s> for Bomb {
    fn into_js(self, _: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        panic!("into bug")
    }
}

impl<'s> FromJs<'s> for Bomb {
    fn from_js(_: &mut Scope<'s>, _: Handle<'s>) -> JsResult<Self> {
        panic!("from bug")
    }
}

/// A host panic resumes with its own payload and leaves the engine usable.
fn resumes<R>(engine: &mut Engine, expected: &str, call: impl FnOnce(&mut Engine) -> R) {
    assert_eq!(panics(|| call(engine)), expected);
    assert_eq!(engine.eval_to_string("1 + 1").unwrap(), "2");
}

#[test]
fn host_panics_resume_with_their_own_payload() {
    let mut engine = Engine::new().unwrap();
    engine.run("function id(x) { return x }").unwrap();
    resumes(&mut engine, "scope bug", |engine| {
        engine.scope(|_| -> JsResult<()> { panic!("scope bug") })
    });
    resumes(&mut engine, "reader bug", |engine| {
        engine.eval_with("1", |_, _| -> JsResult<()> { panic!("reader bug") })
    });
    resumes(&mut engine, "from bug", |engine| engine.eval::<Bomb>("1"));
    resumes(&mut engine, "into bug", |engine| {
        engine.call::<f64>("id", (Bomb,))
    });
    resumes(&mut engine, "from bug", |engine| {
        engine.call::<Bomb>("id", (1,))
    });
    resumes(&mut engine, "module bug", |engine| {
        engine.eval_module_with("panics.js", "export const a = 1", |_, _| -> JsResult<()> {
            panic!("module bug")
        })
    });
    let promise = engine
        .eval_with("Promise.resolve(1)", |scope, p| scope.persist(p))
        .unwrap();
    resumes(&mut engine, "future bug", |engine| {
        let future =
            engine.await_promise_with(promise, |_, _| -> JsResult<()> { panic!("future bug") });
        future.wait()
    });
    resumes(&mut engine, "function bug", |engine| {
        engine.define_function("bug", || -> f64 { panic!("function bug") })?;
        engine.run("bug()")
    });
}

#[test]
fn a_panic_in_a_scope_after_a_host_function_panicked_resumes_the_first() {
    let mut engine = Engine::new().unwrap();
    engine
        .define_function("bug", || -> f64 { panic!("first") })
        .unwrap();
    resumes(&mut engine, "first", |engine| {
        engine.scope(|scope| -> JsResult<()> {
            let global = scope.global()?;
            let bug = scope.get(global, "bug")?;
            let called = scope.call::<()>(bug, (), ());
            assert!(called.is_err());
            panic!("second")
        })
    });
}

struct PanickingWaker;

impl Wake for PanickingWaker {
    fn wake(self: Arc<Self>) {
        panic!("waker bug")
    }

    fn wake_by_ref(self: &Arc<Self>) {
        panic!("waker bug")
    }
}

#[test]
fn a_panicking_waker_resumes_in_the_host() {
    let mut engine = Engine::new().unwrap();
    // A waitAsync that can time out makes the future ask to be polled again.
    let source = "Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1e6).value";
    let promise = engine
        .eval_with(source, |scope, p| scope.persist(p))
        .unwrap();
    let waker = Waker::from(Arc::new(PanickingWaker));
    let mut context = Context::from_waker(&waker);
    let mut future = engine.await_promise::<String>(promise);
    let payload = catch_unwind(AssertUnwindSafe(|| {
        Future::poll(Pin::new(&mut future), &mut context)
    }));
    assert_eq!(text(payload.unwrap_err()), "waker bug");
    drop(future);
    assert_eq!(engine.eval_to_string("1 + 1").unwrap(), "2");
}

#[test]
fn a_poll_of_a_poisoned_engine_is_ready_with_the_error() {
    let mut engine = Engine::new().unwrap();
    let promise = engine
        .eval_with("new Promise(() => {})", |scope, p| scope.persist(p))
        .unwrap();
    panic_at(Some(PanicPoint::Call));
    let error = engine.run("1").unwrap_err();
    let waker = Waker::from(Arc::new(PanickingWaker));
    let mut context = Context::from_waker(&waker);
    let mut future = engine.await_promise::<f64>(promise);
    let polled = Future::poll(Pin::new(&mut future), &mut context);
    assert_eq!(polled, Poll::Ready(Err(error)));
}

#[test]
fn a_panic_building_an_engine_is_its_error() {
    panic_at(Some(PanicPoint::Contained));
    let built = Engine::builder().time_zone("UTC").build();
    assert_eq!(built.err(), Some(internal(PanicPoint::Contained)));
    assert!(Engine::new().is_ok());
}

#[test]
fn a_panic_compiling_without_an_engine_is_the_compiles_error() {
    panic_at(Some(PanicPoint::Contained));
    let error = Script::compile("1 + 1").unwrap_err();
    assert_eq!(error, internal(PanicPoint::Contained));
    panic_at(Some(PanicPoint::Contained));
    let error = Module::compile("m.js", "export default 1").unwrap_err();
    assert_eq!(error, internal(PanicPoint::Contained));
    assert!(Script::compile("1 + 1").is_ok());
}

/// A clock that counts its reads and panics once it has given `left`.
#[derive(Clone)]
struct Counted {
    reads: Arc<AtomicUsize>,
    left: usize,
}

impl Counted {
    fn new(left: usize) -> Self {
        Self {
            reads: Arc::default(),
            left,
        }
    }

    fn read(&mut self) {
        self.reads.fetch_add(1, Relaxed);
        if self.left == 0 {
            panic!("clock bug");
        }
        self.left -= 1;
    }
}

impl Clock for Counted {
    fn system_time(&mut self) -> std::time::SystemTime {
        self.read();
        std::time::UNIX_EPOCH
    }

    fn monotonic(&mut self) -> std::time::Duration {
        self.read();
        std::time::Duration::ZERO
    }
}

/// A method that changes an engine, named, ignoring what it returns.
type Mutator = (&'static str, Box<dyn Fn(&mut Engine)>);

/// Every method that changes an engine.
fn mutators() -> Vec<Mutator> {
    let list: Vec<Mutator> = vec![
        ("set_time_zone", Box::new(|e| _ = e.set_time_zone("UTC"))),
        ("clear_time_zone", Box::new(|e| e.clear_time_zone())),
        (
            "set_clock",
            Box::new(|e| e.set_clock(FixedClock::new(std::time::UNIX_EPOCH))),
        ),
        (
            "set_deadline",
            Box::new(|e| e.set_deadline(std::time::Duration::from_secs(1))),
        ),
        ("clear_deadline", Box::new(|e| e.clear_deadline())),
        (
            "set_interrupt_handler",
            Box::new(|e| e.set_interrupt_handler(|| false)),
        ),
        (
            "clear_interrupt_handler",
            Box::new(|e| e.clear_interrupt_handler()),
        ),
        ("clear_interrupt", Box::new(|e| e.clear_interrupt())),
        ("interrupt_handle", Box::new(|e| drop(e.interrupt_handle()))),
        (
            "set_module_loader",
            Box::new(|e| {
                e.set_module_loader(|_: &str| -> Result<ModuleSource, String> {
                    Err("none".into())
                })
            }),
        ),
        ("set_can_block", Box::new(|e| e.set_can_block(false))),
        ("set_random_seed", Box::new(|e| e.set_random_seed(7))),
        ("set_random", Box::new(|e| e.set_random(|| 7))),
        ("set_state", Box::new(|e| e.set_state(Kept(Arc::default())))),
    ];
    #[cfg(feature = "_intl")]
    let list = {
        let mut list = list;
        list.push(("set_locale", Box::new(|e| _ = e.set_locale("de"))));
        list.push(("clear_locale", Box::new(|e| e.clear_locale())));
        list
    };
    list
}

#[test]
fn a_panic_in_any_mutator_poisons_the_engine() {
    for (name, mutate) in mutators() {
        let mut engine = Engine::new().unwrap();
        panic_at(Some(PanicPoint::Call));
        mutate(&mut engine);
        // A mutator that skipped the gate leaves the point armed.
        panic_at(None);
        let ran = engine.run("1");
        assert_eq!(ran, Err(internal(PanicPoint::Call)), "{name}");
    }
}

#[test]
fn a_poisoned_engine_refuses_every_mutator() {
    for (name, mutate) in mutators() {
        let mut engine = Engine::new().unwrap();
        panic_at(Some(PanicPoint::Call));
        let error = engine.run("1").unwrap_err();
        mutate(&mut engine);
        assert_eq!(engine.run("1"), Err(error), "{name}");
    }
}

/// Counts the drops of the host value it rides in.
struct Dropped(Arc<AtomicUsize>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Relaxed);
    }
}

#[test]
fn a_poisoned_engine_keeps_none_of_the_host_values_it_is_given() {
    let mut engine = Engine::new().unwrap();
    let blocks = engine.can_block();
    panic_at(Some(PanicPoint::Call));
    assert!(engine.run("1").is_err());
    let drops = Arc::new(AtomicUsize::new(0));
    let (clock, reads, clock_drops) = Watched::new();
    engine.set_clock(clock);
    let token = Dropped(drops.clone());
    engine.set_interrupt_handler(move || {
        let _token = &token;
        true
    });
    let token = Dropped(drops.clone());
    engine.set_random(move || {
        let _token = &token;
        0
    });
    let token = Dropped(drops.clone());
    engine.set_module_loader(move |_: &str| -> Result<ModuleSource, String> {
        let _token = &token;
        Err("none".into())
    });
    engine.set_state(Kept(drops.clone()));
    engine.set_can_block(!blocks);
    // Each value dropped in its setter's frame, and none was read or kept.
    assert_eq!(drops.load(Relaxed), 4);
    assert_eq!((reads.load(Relaxed), clock_drops.load(Relaxed)), (0, 1));
    assert_eq!(engine.can_block(), blocks);
}

#[test]
fn a_fault_in_a_build_step_with_no_result_of_its_own_fails_the_build() {
    panic_at(Some(PanicPoint::Call));
    let built = Engine::builder().build();
    assert_eq!(built.err(), Some(internal(PanicPoint::Call)));
}

#[test]
fn a_poisoned_engines_setters_report_the_fault() {
    let mut engine = Engine::new().unwrap();
    panic_at(Some(PanicPoint::Call));
    assert!(engine.run("1").is_err());
    assert_eq!(engine.set_time_zone("UTC"), Err(TimeZoneError::Internal));
    #[cfg(feature = "_intl")]
    assert_eq!(engine.set_locale("de"), Err(crate::LocaleError::Internal));
}

#[test]
fn a_poisoned_engine_does_no_setter_work() {
    let mut engine = Engine::new().unwrap();
    panic_at(Some(PanicPoint::Call));
    let error = engine.run("1").unwrap_err();
    let clock = Counted::new(usize::MAX);
    engine.set_clock(clock.clone());
    engine.set_deadline(std::time::Duration::from_secs(1));
    assert_eq!(clock.reads.load(Relaxed), 0);
    assert_eq!(engine.set_time_zone("UTC"), Err(TimeZoneError::Internal));
    assert_eq!(engine.run("1"), Err(error));
}

#[test]
fn a_panicking_clock_resumes_from_building_and_setters() {
    assert_eq!(
        panics(|| Engine::builder().clock(Counted::new(0)).build()),
        "clock bug"
    );
    let mut engine = Engine::new().unwrap();
    resumes(&mut engine, "clock bug", |engine| {
        engine.set_clock(Counted::new(0))
    });
    // The clock is read as it's set, and again for the deadline.
    resumes(&mut engine, "clock bug", |engine| {
        engine.set_clock(Counted::new(1));
        engine.set_deadline(std::time::Duration::from_secs(1));
    });
}

/// A host value whose drop panics.
struct DropBomb;

impl Drop for DropBomb {
    fn drop(&mut self) {
        panic!("drop bug")
    }
}

impl<'s> IntoJs<'s> for DropBomb {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        std::mem::forget(self);
        scope.undefined()
    }
}

/// Leaves a rejection that nothing handles, so the call fails as it ends.
fn reject(scope: &mut Scope<'_>) -> JsResult<()> {
    let (_, resolver) = scope.new_promise()?;
    scope.reject(resolver, 1)
}

#[test]
fn a_host_value_the_engine_drops_resumes_its_drops_panic() {
    let mut engine = Engine::new().unwrap();
    // A result the call drops when the jobs it left fail.
    resumes(&mut engine, "drop bug", |engine| {
        engine.scope(|scope| {
            reject(scope)?;
            Ok(DropBomb)
        })
    });
    resumes(&mut engine, "drop bug", |engine| {
        engine.eval_with("1", |scope, _| {
            reject(scope)?;
            Ok(DropBomb)
        })
    });
    let promise = engine
        .eval_with("Promise.resolve(1)", |scope, p| scope.persist(p))
        .unwrap();
    resumes(&mut engine, "drop bug", |engine| {
        let future = engine.await_promise_with(promise, |scope, _| {
            reject(scope)?;
            Ok(DropBomb)
        });
        future.wait()
    });
    // A reader the call drops without calling, as the source doesn't parse.
    resumes(&mut engine, "drop bug", |engine| {
        let bomb = DropBomb;
        engine.eval_with("let = ;", move |_, _| {
            let _bomb = &bomb;
            Ok(())
        })
    });
    resumes(&mut engine, "drop bug", |engine| {
        let bomb = DropBomb;
        engine.eval_module_with("broken.js", "export = ;", move |_, _| {
            let _bomb = &bomb;
            Ok(())
        })
    });
    // Arguments a call drops, as there is no function to take them.
    resumes(&mut engine, "drop bug", |engine| {
        let bomb = Some(DropBomb);
        engine.call::<()>("missing", (bomb,))
    });
}

struct DropClock;

impl Clock for DropClock {
    fn system_time(&mut self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH
    }

    fn monotonic(&mut self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

impl Drop for DropClock {
    fn drop(&mut self) {
        panic!("clock drop")
    }
}

#[test]
fn a_clock_the_engine_drops_resumes_its_drops_panic() {
    let mut engine = Engine::new().unwrap();
    engine.set_clock(DropClock);
    resumes(&mut engine, "clock drop", |engine| {
        engine.set_clock(FixedClock::new(std::time::UNIX_EPOCH))
    });
    assert_eq!(engine.eval::<f64>("Date.now()").unwrap(), 0.0);
}

#[test]
fn a_module_the_loader_built_drops_as_host_code() {
    let loader = |name: &str| -> Result<ModuleSource, String> {
        let bomb = DropBomb;
        match name {
            "host:bomb" => Ok(ModuleSource::host(move |scope, exports| {
                let _bomb = &bomb;
                exports.export(scope, "value", 1)
            })),
            _ => {
                std::mem::forget(bomb);
                Err(format!("no module {name}"))
            }
        }
    };
    let mut engine = Engine::builder().module_loader(loader).build().unwrap();
    resumes(&mut engine, "drop bug", |engine| {
        engine.eval_module("main.js", "import { value } from 'host:bomb';")
    });
}

/// Host state that counts its drops.
struct Kept(Arc<AtomicUsize>);

impl crate::embed::HostData for Kept {}

impl Drop for Kept {
    fn drop(&mut self) {
        self.0.fetch_add(1, Relaxed);
    }
}

#[test]
fn a_poisoned_engine_keeps_what_it_holds() {
    let old = Arc::new(AtomicUsize::new(0));
    let new = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::new().unwrap();
    engine.set_state(Kept(old.clone()));
    panic_at(Some(PanicPoint::Call));
    assert!(engine.run("1").is_err());
    engine.set_state(Kept(new.clone()));
    engine.set_interrupt_handler(|| true);
    engine.set_random(|| 0);
    engine.set_can_block(false);
    assert_eq!((old.load(Relaxed), new.load(Relaxed)), (0, 1));
    drop(engine);
    assert_eq!(old.load(Relaxed), 1);
}

#[test]
fn a_fault_as_a_ledger_activates_leaves_other_engines_on_the_thread_alone() {
    let mut faulty = Engine::new().unwrap();
    let mut healthy = Engine::new().unwrap();
    panic_at(Some(PanicPoint::LedgerActivate));
    let error = faulty.run("1").unwrap_err();
    assert_eq!(error, internal(PanicPoint::LedgerActivate));
    assert_eq!(healthy.eval::<f64>("[1, 2].length").unwrap(), 2.0);
    assert_eq!(healthy.heap_used(), healthy.heap_used());
    drop(faulty);
    assert_eq!(healthy.eval::<f64>("3").unwrap(), 3.0);
}

#[test]
fn a_fault_as_an_inner_ledger_activates_gives_the_outer_engine_its_account_back() {
    let mut outer = Engine::new().unwrap();
    let mut inner = Engine::new().unwrap();
    let length = outer
        .scope(|scope| {
            panic_at(Some(PanicPoint::LedgerActivate));
            assert!(inner.run("1").is_err());
            // The outer engine's account is active again, so its scope
            // allocates and charges as before.
            let list = scope.new_array()?;
            scope.set(list, 0, "x".repeat(1000))?;
            scope.get::<u32>(list, "length")
        })
        .unwrap();
    assert_eq!(length, 1);
    assert_eq!(outer.eval::<f64>("[1, 2].length").unwrap(), 2.0);
}

#[test]
fn handles_do_nothing_once_the_settlements_lock_is_poisoned() {
    let mut engine = Engine::new().unwrap();
    let (first, second, third, promise) = engine
        .scope(|scope| {
            let (_, first) = scope.new_promise()?;
            let (_, second) = scope.new_promise()?;
            let (_, third) = scope.new_promise()?;
            let (promise, _) = scope.new_promise()?;
            Ok((first, second, third, scope.persist(promise)?))
        })
        .unwrap();
    let stop = engine.interrupt_handle();
    first.resolve(1);
    panic_at(Some(PanicPoint::HeldLock));
    let error = engine.await_promise::<f64>(promise).wait().unwrap_err();
    assert_eq!(error, internal(PanicPoint::HeldLock));
    second.resolve(2);
    drop(third);
    stop.interrupt();
    let _ = engine.heap_used();
    drop(engine);
    stop.interrupt();
}

#[test]
fn a_persistent_drops_once_the_roots_lock_is_poisoned() {
    let mut engine = Engine::new().unwrap();
    let persist = |engine: &mut Engine| {
        engine
            .eval_with("({})", |scope, value| scope.persist(value))
            .unwrap()
    };
    let (first, second) = (persist(&mut engine), persist(&mut engine));
    drop(first);
    panic_at(Some(PanicPoint::HeldLock));
    let error = engine.collect_garbage().unwrap_err();
    assert_eq!(error, internal(PanicPoint::HeldLock));
    drop(second);
    let _ = engine.heap_used();
}

#[test]
fn an_engine_drops_once_a_shared_buffers_lock_is_poisoned() {
    let mut engine = Engine::new().unwrap();
    engine
        .run(
            "globalThis.cells = new Int32Array(new SharedArrayBuffer(4)); \
             Atomics.waitAsync(cells, 0, 0, 1e6);",
        )
        .unwrap();
    panic_at(Some(PanicPoint::HeldLock));
    let error = engine
        .run("Atomics.waitAsync(cells, 0, 0, 1e6)")
        .unwrap_err();
    assert_eq!(error, internal(PanicPoint::HeldLock));
    drop(engine);
}

/// A clock that counts its reads and its drops.
struct Watched {
    reads: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
}

impl Watched {
    fn new() -> (Self, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (reads, drops) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let clock = Self {
            reads: reads.clone(),
            drops: drops.clone(),
        };
        (clock, reads, drops)
    }
}

impl Clock for Watched {
    fn system_time(&mut self) -> std::time::SystemTime {
        self.reads.fetch_add(1, Relaxed);
        std::time::UNIX_EPOCH
    }

    fn monotonic(&mut self) -> std::time::Duration {
        self.reads.fetch_add(1, Relaxed);
        std::time::Duration::ZERO
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Relaxed);
    }
}

#[test]
fn building_reads_the_clock_three_times_outside_any_catch() {
    for left in 0..3 {
        let clock = Counted::new(left);
        let reads = clock.reads.clone();
        assert_eq!(
            panics(|| Engine::builder().clock(clock).build()),
            "clock bug"
        );
        assert_eq!(reads.load(Relaxed), left + 1);
    }
    let (clock, reads, drops) = Watched::new();
    let engine = Engine::builder().clock(clock).build().unwrap();
    assert_eq!(reads.load(Relaxed), 3);
    drop(engine);
    assert_eq!(drops.load(Relaxed), 1);
}

#[test]
fn a_heap_too_small_fails_before_the_clock_is_read() {
    let (clock, reads, drops) = Watched::new();
    let built = Engine::builder().heap_limit(0).clock(clock).build();
    assert!(matches!(built, Err(EngineError::OutOfMemory { .. })));
    assert_eq!((reads.load(Relaxed), drops.load(Relaxed)), (0, 1));
}

#[test]
fn a_fault_in_either_step_of_building_gives_internal() {
    for (point, read) in [(PanicPoint::Contained, 0), (PanicPoint::Start, 3)] {
        let (clock, reads, drops) = Watched::new();
        panic_at(Some(point));
        let built = Engine::builder().clock(clock).build();
        assert_eq!(built.err(), Some(internal(point)));
        assert_eq!((reads.load(Relaxed), drops.load(Relaxed)), (read, 1));
    }
}

#[test]
fn a_build_that_fails_after_the_clock_is_in_drops_the_engine_whole() {
    let (clock, reads, drops) = Watched::new();
    let built = Engine::builder()
        .clock(clock)
        .time_zone("Mars/Olympus")
        .build();
    assert!(matches!(built, Err(EngineError::Failed(_))));
    assert_eq!((reads.load(Relaxed), drops.load(Relaxed)), (3, 1));
}

/// A payload whose identity a test checks, and which counts its drops.
#[derive(Clone)]
struct Token(Arc<AtomicUsize>);

impl Drop for Token {
    fn drop(&mut self) {
        self.0.fetch_add(1, Relaxed);
    }
}

/// The token a panic carried, by identity.
fn token(payload: Box<dyn Any + Send>) -> Arc<AtomicUsize> {
    let token = payload.downcast::<Token>().expect("a token");
    let inner = token.0.clone();
    std::mem::forget(token);
    inner
}

#[test]
fn a_second_host_panic_in_a_call_is_forgotten_and_the_first_resumes() {
    let (first, second) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mut engine = Engine::new().unwrap();
    let thrown = Token(first.clone());
    engine
        .define_function("bug", move || -> f64 {
            std::panic::panic_any(thrown.clone())
        })
        .unwrap();
    let late = Token(second.clone());
    let run = catch_unwind(AssertUnwindSafe(|| {
        engine.scope(|scope| -> JsResult<()> {
            let global = scope.global()?;
            let bug = scope.get(global, "bug")?;
            let _ = scope.call::<()>(bug, (), ());
            std::panic::panic_any(late)
        })
    }));
    assert!(Arc::ptr_eq(&token(run.unwrap_err()), &first));
    // The second payload was forgotten, never dropped.
    assert_eq!(second.load(Relaxed), 0);
    assert_eq!(engine.eval::<f64>("1").unwrap(), 1.0);
}

/// A clock whose drop panics with a token.
struct TokenClock(Arc<AtomicUsize>);

impl Clock for TokenClock {
    fn system_time(&mut self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH
    }

    fn monotonic(&mut self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

impl Drop for TokenClock {
    fn drop(&mut self) {
        std::panic::panic_any(Token(self.0.clone()))
    }
}

#[test]
fn a_host_catch_around_an_inner_engine_sees_its_own_payload() {
    let count = Arc::new(AtomicUsize::new(0));
    let inner = Engine::builder()
        .clock(TokenClock(count.clone()))
        .build()
        .unwrap();
    let mut outer = Engine::new().unwrap();
    let caught = outer
        .scope(|_| Ok(catch_unwind(AssertUnwindSafe(move || drop(inner))).map_err(token)))
        .unwrap();
    assert!(Arc::ptr_eq(&caught.unwrap_err(), &count));
    assert_eq!(outer.eval::<f64>("2").unwrap(), 2.0);
}

#[test]
fn console_formatting_is_engine_code_and_its_sink_host_code() {
    let lines = Arc::new(AtomicUsize::new(0));
    let count = lines.clone();
    let mut engine = Engine::builder()
        .console(move |_, _| {
            count.fetch_add(1, Relaxed);
        })
        .build()
        .unwrap();
    panic_at(Some(PanicPoint::ConsoleLine));
    let error = engine.run("console.log('x')").unwrap_err();
    assert_eq!(error, internal(PanicPoint::ConsoleLine));
    assert_eq!(lines.load(Relaxed), 0);
    assert_eq!(engine.run("1"), Err(error));

    let thrown = Arc::new(AtomicUsize::new(0));
    let sink_token = thrown.clone();
    let mut engine = Engine::builder()
        .console(move |_, _| std::panic::panic_any(Token(sink_token.clone())))
        .build()
        .unwrap();
    let run = catch_unwind(AssertUnwindSafe(|| engine.run("console.log('x')")));
    assert!(Arc::ptr_eq(&token(run.unwrap_err()), &thrown));
    assert_eq!(engine.eval::<f64>("1").unwrap(), 1.0);
}

#[test]
fn registering_a_function_is_engine_code() {
    let mut engine = Engine::new().unwrap();
    let (calls, drops) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (counter, held) = (calls.clone(), Dropped(drops.clone()));
    panic_at(Some(PanicPoint::Registration));
    let defined = engine.define_function("f", move || {
        let _held = &held;
        counter.fetch_add(1, Relaxed);
    });
    assert_eq!(defined, Err(internal(PanicPoint::Registration)));
    // The closure never ran and dropped once, in the host's frame.
    assert_eq!((calls.load(Relaxed), drops.load(Relaxed)), (0, 1));
}

#[test]
fn a_registration_without_room_leaves_the_closure_with_the_host() {
    let mut engine = Engine::new().unwrap();
    // The next charge fails, as one the heap cap refuses does.
    engine.0.runtime_mut().heap.ledger.fail_after(Some(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let held = Dropped(drops.clone());
    let defined = engine.define_function("f", move || {
        let _held = &held;
    });
    assert!(matches!(defined, Err(EngineError::OutOfMemory { .. })));
    assert_eq!(drops.load(Relaxed), 1);
    assert_eq!(engine.eval::<f64>("1").unwrap(), 1.0);
}

/// Host data that counts its drops and may panic with a token as it drops.
struct Finalized {
    drops: Arc<AtomicUsize>,
    panics_with: Option<Token>,
}

impl crate::embed::HostData for Finalized {}

impl Drop for Finalized {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Relaxed);
        if let Some(token) = self.panics_with.take() {
            std::panic::panic_any(token);
        }
    }
}

/// An engine holding `data` as globals.
fn holding(data: Vec<Finalized>) -> Engine {
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            for (index, data) in data.into_iter().enumerate() {
                let object = scope.new_host_object(data)?;
                scope.define_global(&format!("held{index}"), object)?;
            }
            Ok(())
        })
        .unwrap();
    engine
}

#[test]
fn a_poisoned_engine_runs_each_finalizer_once_and_resumes_the_first_panic() {
    let drops = Arc::new(AtomicUsize::new(0));
    let (first, second) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let finalized = |panics_with| Finalized {
        drops: drops.clone(),
        panics_with,
    };
    let mut engine = holding(vec![
        finalized(Some(Token(first.clone()))),
        finalized(None),
        finalized(Some(Token(second.clone()))),
    ]);
    panic_at(Some(PanicPoint::Call));
    assert!(engine.run("1").is_err());
    let dropped = catch_unwind(AssertUnwindSafe(move || drop(engine)));
    let resumed = token(dropped.unwrap_err());
    assert!(Arc::ptr_eq(&resumed, &first) || Arc::ptr_eq(&resumed, &second));
    assert_eq!(drops.load(Relaxed), 3);
    // The other token's payload was forgotten, never dropped.
    assert_eq!(first.load(Relaxed) + second.load(Relaxed), 0);
}

#[test]
fn a_fault_as_an_engine_drops_its_own_state_is_swallowed() {
    let drops = Arc::new(AtomicUsize::new(0));
    let engine = holding(vec![Finalized {
        drops: drops.clone(),
        panics_with: None,
    }]);
    panic_at(Some(PanicPoint::Teardown));
    drop(engine);
    assert_eq!(drops.load(Relaxed), 1);
}

#[test]
fn an_engine_dropped_while_its_thread_unwinds_resumes_nothing() {
    let (drops, suppressed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let engine = holding(vec![Finalized {
        drops: drops.clone(),
        panics_with: Some(Token(suppressed.clone())),
    }]);
    /// Drops the engine as its thread unwinds.
    struct DropsLate(Option<Engine>);
    impl Drop for DropsLate {
        fn drop(&mut self) {
            drop(self.0.take());
        }
    }
    let outer = Arc::new(AtomicUsize::new(0));
    let thrown = Token(outer.clone());
    let unwound = catch_unwind(AssertUnwindSafe(move || {
        let _late = DropsLate(Some(engine));
        std::panic::panic_any(thrown)
    }));
    assert!(Arc::ptr_eq(&token(unwound.unwrap_err()), &outer));
    assert_eq!(drops.load(Relaxed), 1);
    assert_eq!(suppressed.load(Relaxed), 0);
}

#[test]
fn a_function_that_isnt_published_leaves_its_closure_with_the_host() {
    let mut engine = Engine::new().unwrap();
    engine
        .run("Object.defineProperty(globalThis, 'locked', { value: 1, configurable: false })")
        .unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let held = Dropped(drops.clone());
    let defined = engine.define_function("locked", move || {
        let _held = &held;
    });
    assert!(defined.is_err());
    assert_eq!(drops.load(Relaxed), 1);
}

#[test]
fn a_raw_function_that_cant_be_rooted_leaves_its_closure_with_the_host() {
    let mut engine = Engine::builder().stack_limit(4 << 10).build().unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let made = engine.scope(|scope| {
        // Fill the scope's root slots, so the function can't be rooted.
        while scope.undefined().is_ok() {}
        let held = Dropped(drops.clone());
        let made = scope.new_raw_function("f", 0, move |scope, _| {
            let _held = &held;
            scope.undefined()
        });
        Ok((made.is_err(), drops.load(Relaxed)))
    });
    // A failed root may stop the scope too, and either way the closure is
    // gone by the time the function returns.
    if let Ok((failed, dropped)) = made {
        assert!(failed);
        assert_eq!(dropped, 1);
    }
    assert_eq!(drops.load(Relaxed), 1);
}

/// Records whether its drop ran while the thread unwound.
struct Observer(Arc<AtomicUsize>, Arc<AtomicBool>);

impl crate::embed::HostData for Observer {}

impl Drop for Observer {
    fn drop(&mut self) {
        self.0.fetch_add(1, Relaxed);
        if std::thread::panicking() {
            self.1.store(true, Relaxed);
        }
    }
}

fn observer() -> (Observer, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let (drops, unwinding) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    (Observer(drops.clone(), unwinding.clone()), drops, unwinding)
}

/// A host value whose drop panics with a token.
struct PanicOnDrop(Arc<AtomicUsize>);

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        std::panic::panic_any(Token(self.0.clone()))
    }
}

#[test]
fn each_host_value_an_engine_drops_has_a_catch_of_its_own() {
    let (late, late_drops, late_unwinding) = observer();
    let (data, data_drops, data_unwinding) = observer();
    let thrown = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::new().unwrap();
    // A function whose closure panics as it drops and whose data watches.
    let bomb = PanicOnDrop(thrown.clone());
    let (first, second) = engine
        .scope(|scope| {
            let function = scope.new_raw_function_with_data("f", 0, data, move |scope, _| {
                let _bomb = &bomb;
                scope.undefined()
            })?;
            scope.define_global("f", function)?;
            let (_, first) = scope.new_promise()?;
            let (_, second) = scope.new_promise()?;
            Ok((first, second))
        })
        .unwrap();
    // Two queued settlements, the first panicking as it drops.
    let bomb = PanicOnDrop(thrown.clone());
    first.resolve_with(move |scope| {
        let _bomb = &bomb;
        scope.undefined()
    });
    second.resolve_with(move |scope| {
        let _late = &late;
        scope.undefined()
    });
    let dropped = catch_unwind(AssertUnwindSafe(move || drop(engine)));
    assert!(Arc::ptr_eq(&token(dropped.unwrap_err()), &thrown));
    assert_eq!((late_drops.load(Relaxed), data_drops.load(Relaxed)), (1, 1));
    assert!(!late_unwinding.load(Relaxed));
    assert!(!data_unwinding.load(Relaxed));
}

#[test]
fn a_constructor_a_proxy_prototype_sees_is_already_whole() {
    let mut engine = Engine::new().unwrap();
    engine
        .run(
            "globalThis.proto = new Proxy({}, { defineProperty(target, key, desc) { \
             globalThis.seen = desc.value; return Reflect.defineProperty(target, key, desc); } })",
        )
        .unwrap();
    engine
        .scope(|scope| {
            let global = scope.global()?;
            let prototype = scope.get(global, "proto")?;
            scope.new_constructor("Made", 0, prototype, |scope, _| scope.new_object())?;
            Ok(())
        })
        .unwrap();
    // The trap saw the constructor, and calling it runs the host's closure.
    assert_eq!(
        engine.eval_to_string("typeof new seen()").unwrap(),
        "object"
    );
}

#[test]
fn a_fault_as_an_engine_finds_the_host_values_leaves_it_undropped() {
    let (data, drops, _) = observer();
    let mut engine = Engine::new().unwrap();
    engine.set_state(data);
    panic_at(Some(PanicPoint::Release));
    drop(engine);
    // The engine leaked with its state, rather than drop it unguarded.
    assert_eq!(drops.load(Relaxed), 0);
}

#[test]
fn a_constructor_a_proxy_kept_and_declined_keeps_its_closure() {
    let mut engine = Engine::new().unwrap();
    engine
        .run(
            "globalThis.proto = new Proxy({}, { defineProperty(target, key, desc) { \
             globalThis.observed = desc.value; return false; } })",
        )
        .unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let held = Dropped(drops.clone());
    let made = engine.scope(|scope| {
        let global = scope.global()?;
        let prototype = scope.get(global, "proto")?;
        let made = scope.new_constructor("Made", 0, prototype, move |scope, _| {
            let _held = &held;
            scope.new_object()
        });
        Ok(made.is_err())
    });
    assert_eq!(made, Ok(true));
    // The function the trap kept is whole, and its closure is alive.
    assert_eq!(drops.load(Relaxed), 0);
    assert_eq!(
        engine.eval_to_string("typeof new observed()").unwrap(),
        "object"
    );
}

#[test]
fn giving_back_host_datas_charge_is_engine_code() {
    let (data, drops, _) = observer();
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            scope.new_host_object(data)?;
            Ok(())
        })
        .unwrap();
    panic_at(Some(PanicPoint::CellCharge));
    let collected = engine.collect_garbage();
    assert_eq!(collected, Err(internal(PanicPoint::CellCharge)));
    assert_eq!(drops.load(Relaxed), 1);
}

#[test]
fn a_host_drop_panic_resumes_first_when_the_engine_faults_right_after() {
    let thrown = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::new().unwrap();
    let data = Finalized {
        drops: drops.clone(),
        panics_with: Some(Token(thrown.clone())),
    };
    engine
        .scope(|scope| {
            scope.new_host_object(data)?;
            Ok(())
        })
        .unwrap();
    // The cell's charge faults as soon as the host's data has dropped.
    panic_at(Some(PanicPoint::CellCharge));
    let collected = catch_unwind(AssertUnwindSafe(|| engine.collect_garbage()));
    assert!(Arc::ptr_eq(&token(collected.unwrap_err()), &thrown));
    assert_eq!(drops.load(Relaxed), 1);
    assert_eq!(engine.run("1"), Err(internal(PanicPoint::CellCharge)));
}

#[test]
fn sandbolts_own_conversions_are_engine_code() {
    // A typed read.
    let mut engine = Engine::new().unwrap();
    panic_at(Some(PanicPoint::Conversion));
    let read = engine.eval::<String>("'x'");
    assert_eq!(read, Err(internal(PanicPoint::Conversion)));

    // A typed host function's argument.
    let mut engine = Engine::new().unwrap();
    engine
        .define_function("length", |text: String| text.len() as f64)
        .unwrap();
    panic_at(Some(PanicPoint::Conversion));
    let called = engine.eval::<f64>("length('abc')");
    assert_eq!(called, Err(internal(PanicPoint::Conversion)));

    // Engine::call's argument pack, which faults before the callee runs.
    let mut engine = Engine::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    engine
        .define_function("tick", move || {
            counter.fetch_add(1, Relaxed);
        })
        .unwrap();
    engine.run("function count(x) { tick() }").unwrap();
    panic_at(Some(PanicPoint::Conversion));
    let called = engine.call::<()>("count", ("abc".to_string(),));
    assert_eq!(called, Err(internal(PanicPoint::Conversion)));
    assert_eq!(calls.load(Relaxed), 0);
}

/// A host's type whose conversion throws.
struct Refused;

impl<'s> IntoJs<'s> for Refused {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        Err(scope.throw_error("refused"))
    }
}

/// A host's type that converts to `undefined` and whose drop panics.
struct LastBomb(Arc<AtomicUsize>);

impl<'s> IntoJs<'s> for LastBomb {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        scope.undefined()
    }
}

impl Drop for LastBomb {
    fn drop(&mut self) {
        std::panic::panic_any(Token(self.0.clone()))
    }
}

#[test]
fn a_partly_converted_argument_pack_drops_as_host_code() {
    let mut engine = Engine::new().unwrap();
    engine.run("function f() {}").unwrap();
    let thrown = Arc::new(AtomicUsize::new(0));
    let pack = (1.0, Refused, LastBomb(thrown.clone()));
    let called = catch_unwind(AssertUnwindSafe(|| engine.call::<()>("f", pack)));
    assert!(Arc::ptr_eq(&token(called.unwrap_err()), &thrown));
    assert_eq!(engine.eval::<f64>("1").unwrap(), 1.0);

    let drops = Arc::new(AtomicUsize::new(0));
    let pack = (Refused, Dropped(drops.clone()));
    let called = engine.call::<()>("f", pack);
    assert!(matches!(called, Err(EngineError::Thrown(_))));
    assert_eq!(drops.load(Relaxed), 1);
}

impl<'s> IntoJs<'s> for Dropped {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        scope.undefined()
    }
}
