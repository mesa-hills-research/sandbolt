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
    ClassBuilder, Clock, Engine, FixedClock, FromJs, Handle, HostData, IntoJs, JsResult, Module,
    ModuleSource, PropertyDescriptor, Scope, Script, TimeZoneError, TypedArrayKind,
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
fn a_script_that_host_code_runs_is_contained_like_the_engines_own() {
    // A collection that a script runs into faults, and the host code that
    // ran the script with `Scope::call` gets the interrupted error.
    let churn = "function churn() { for (let i = 0; i < 1e5; i++) [i, i, i, i]; }";
    let mut engine = Engine::builder().heap_limit(4 << 20).build().unwrap();
    engine.run(churn).unwrap();
    let mut seen = None;
    let ran = engine.scope(|scope| {
        let global = scope.global()?;
        let churn = scope.get(global, "churn")?;
        panic_at(Some(PanicPoint::Collection));
        let called = scope.call::<()>(churn, (), ());
        seen = Some(called.map_err(|error| error.is_interrupted()));
        Ok(())
    });
    panic_at(None);
    assert_eq!(seen, Some(Err(true)));
    assert_eq!(ran, Err(internal(PanicPoint::Collection)));
    refuses_every_call(&mut engine, &internal(PanicPoint::Collection));

    // The same in a host function, whose script ends there.
    let mut engine = Engine::builder().heap_limit(4 << 20).build().unwrap();
    engine.run(churn).unwrap();
    let after = Arc::new(AtomicUsize::new(0));
    let counter = after.clone();
    engine
        .define_function("tick", move || {
            counter.fetch_add(1, Relaxed);
        })
        .unwrap();
    engine
        .scope(|scope| {
            let host = scope.new_raw_function("host", 0, |scope, call| {
                let global = scope.global()?;
                let churn = scope.get(global, "churn")?;
                panic_at(Some(PanicPoint::Collection));
                let called = scope.call::<()>(churn, (), ());
                assert!(called.unwrap_err().is_interrupted());
                Ok(call.this)
            })?;
            scope.define_global("host", host)
        })
        .unwrap();
    let ran = engine.run("host(); tick()");
    panic_at(None);
    assert_eq!(ran, Err(internal(PanicPoint::Collection)));
    assert_eq!(after.load(Relaxed), 0);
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

/// Plants a fault at the next engine work a `Scope` method does.
fn arm() {
    panic_at(Some(PanicPoint::Scope));
}

/// Host data with nothing in it.
struct Plain;

impl HostData for Plain {}

/// A host's type whose conversions call `Scope` methods.
struct Quiet;

impl<'s> IntoJs<'s> for Quiet {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        scope.undefined()
    }
}

impl<'s> FromJs<'s> for Quiet {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        scope.to_string(value).map(|_| Quiet)
    }
}

/// A `Scope` method that can fail, called on `object`, an ordinary object.
/// Each plants the fault with [`arm`] right before the call it stands for,
/// after anything it needs first.
type GatedCall = (
    &'static str,
    for<'s> fn(&mut Scope<'s>, Handle<'s>) -> JsResult<()>,
);

/// Every `Scope` method that can fail, which runs its engine work behind
/// the gate.
fn gated_calls() -> Vec<GatedCall> {
    vec![
        ("undefined", |s, _| {
            arm();
            s.undefined().map(drop)
        }),
        ("null", |s, _| {
            arm();
            s.null().map(drop)
        }),
        ("boolean", |s, _| {
            arm();
            s.boolean(true).map(drop)
        }),
        ("number", |s, _| {
            arm();
            s.number(1.0).map(drop)
        }),
        ("new_string", |s, _| {
            arm();
            s.new_string("x").map(drop)
        }),
        ("new_utf16", |s, _| {
            arm();
            s.new_utf16(&[120]).map(drop)
        }),
        ("to_string", |s, o| {
            arm();
            s.to_string(o).map(drop)
        }),
        ("new_object", |s, _| {
            arm();
            s.new_object().map(drop)
        }),
        ("global", |s, _| {
            arm();
            s.global().map(drop)
        }),
        ("define_method", |s, o| {
            arm();
            s.define_method(o, "m", 1.0)
        }),
        ("define_global", |s, _| {
            arm();
            s.define_global("g", 1.0)
        }),
        ("throw", |s, o| {
            arm();
            Err(s.throw(o))
        }),
        ("throw_error", |s, _| {
            arm();
            Err(s.throw_error("x"))
        }),
        ("throw_type_error", |s, _| {
            arm();
            Err(s.throw_type_error("x"))
        }),
        ("throw_range_error", |s, _| {
            arm();
            Err(s.throw_range_error("x"))
        }),
        ("catch", |s, o| {
            let thrown = Err::<(), _>(s.throw(o));
            arm();
            s.catch(thrown).map(drop)
        }),
        ("check_interrupt", |s, _| {
            arm();
            s.check_interrupt()
        }),
        ("persist", |s, o| {
            arm();
            s.persist(o).map(drop)
        }),
        ("load a Persistent", |s, o| {
            let kept = s.persist(o)?;
            arm();
            s.load(&kept).map(drop)
        }),
        ("load a Stored", |s, o| {
            let stored = s.store(o);
            arm();
            s.load(stored).map(drop)
        }),
        ("host_data", |s, o| {
            arm();
            s.host_data::<Plain>(o).map(drop)
        }),
        ("host_data_mut", |s, o| {
            arm();
            s.host_data_mut::<Plain>(o).map(drop)
        }),
        ("charge_bytes", |s, _| {
            arm();
            s.charge_bytes(8).map(drop)
        }),
        ("with_scope_escape", |s, _| {
            arm();
            s.with_scope_escape([], |s, []| Ok(s.global().unwrap()))
                .map(drop)
        }),
        ("to_js", |s, _| {
            arm();
            s.to_js(1.0).map(drop)
        }),
        ("to_js of a host's type", |s, _| {
            arm();
            s.to_js(Quiet).map(drop)
        }),
        ("from_js", |s, o| {
            arm();
            s.from_js::<f64>(o).map(drop)
        }),
        ("from_js of a host's type", |s, o| {
            arm();
            s.from_js::<Quiet>(o).map(drop)
        }),
        ("into_js", |s, _| {
            arm();
            "x".into_js(s).map(drop)
        }),
        ("from_js of Sandbolt's type", |s, o| {
            arm();
            String::from_js(s, o).map(drop)
        }),
        ("get", |s, o| {
            arm();
            s.get::<f64>(o, "x").map(drop)
        }),
        ("get of a host's type", |s, o| {
            arm();
            s.get::<Quiet>(o, "x").map(drop)
        }),
        ("set", |s, o| {
            arm();
            s.set(o, "x", 1.0)
        }),
        ("set of a host's type", |s, o| {
            arm();
            s.set(o, "x", Quiet)
        }),
        ("has", |s, o| {
            arm();
            s.has(o, "x").map(drop)
        }),
        ("has_own", |s, o| {
            arm();
            s.has_own(o, "x").map(drop)
        }),
        ("delete", |s, o| {
            arm();
            s.delete(o, "x")
        }),
        ("define_property", |s, o| {
            arm();
            s.define_property(o, "x", PropertyDescriptor::new())
        }),
        ("own_property_descriptor", |s, o| {
            arm();
            s.own_property_descriptor(o, "x").map(drop)
        }),
        ("own_keys", |s, o| {
            arm();
            s.own_keys(o).map(drop)
        }),
        ("keys", |s, o| {
            arm();
            s.keys(o).map(drop)
        }),
        ("construct", |s, o| {
            arm();
            s.construct(o, ()).map(drop)
        }),
        ("call", |s, o| {
            arm();
            s.call::<()>(o, (), ())
        }),
        ("call with a host's arguments", |s, o| {
            arm();
            s.call::<()>(o, (), (Quiet,))
        }),
        ("new_array", |s, _| {
            arm();
            s.new_array().map(drop)
        }),
        ("new_array_from", |s, o| {
            arm();
            s.new_array_from(&[o]).map(drop)
        }),
        ("is_array", |s, o| {
            arm();
            s.is_array(o).map(drop)
        }),
        ("new_array_buffer", |s, _| {
            arm();
            s.new_array_buffer(b"x").map(drop)
        }),
        ("array_buffer_bytes", |s, o| {
            arm();
            s.array_buffer_bytes(o).map(drop)
        }),
        ("array_buffer_bytes_mut", |s, o| {
            arm();
            s.array_buffer_bytes_mut(o).map(drop)
        }),
        ("new_typed_array", |s, o| {
            arm();
            s.new_typed_array(TypedArrayKind::Uint8, o, 0, None)
                .map(drop)
        }),
        ("new_typed_array_from", |s, _| {
            arm();
            s.new_typed_array_from(&[1_u8]).map(drop)
        }),
        ("view_bytes", |s, o| {
            arm();
            s.view_bytes(o).map(drop)
        }),
        ("view_bytes_mut", |s, o| {
            arm();
            s.view_bytes_mut(o).map(drop)
        }),
        ("typed_array_to_vec", |s, o| {
            arm();
            s.typed_array_to_vec::<u8>(o).map(drop)
        }),
        ("to_js of a Vec", |s, _| {
            arm();
            s.to_js(vec![1.0]).map(drop)
        }),
        ("from_js of a Vec", |s, o| {
            arm();
            s.from_js::<Vec<f64>>(o).map(drop)
        }),
        ("new_promise", |s, _| {
            arm();
            s.new_promise().map(drop)
        }),
        ("resolve", |s, _| {
            let (_, resolver) = s.new_promise()?;
            arm();
            s.resolve(resolver, 1.0)
        }),
        ("reject", |s, _| {
            let (_, resolver) = s.new_promise()?;
            arm();
            s.reject(resolver, 1.0)
        }),
        ("promise_state", |s, o| {
            arm();
            s.promise_state(o).map(drop)
        }),
        ("new_error", |s, _| {
            arm();
            s.new_error("x").map(drop)
        }),
        ("new_raw_function", |s, _| {
            arm();
            s.new_raw_function("f", 0, |s, _| s.undefined()).map(drop)
        }),
        ("new_raw_function_with_data", |s, _| {
            arm();
            s.new_raw_function_with_data("f", 0, Plain, |s, _| s.undefined())
                .map(drop)
        }),
        ("new_constructor", |s, o| {
            arm();
            s.new_constructor("F", 0, o, |s, _| s.new_object())
                .map(drop)
        }),
        ("new_function", |s, _| {
            arm();
            s.new_function("f", || 1.0).map(drop)
        }),
        ("new_host_object", |s, _| {
            arm();
            s.new_host_object(Plain).map(drop)
        }),
        ("new_host_object_with_prototype", |s, o| {
            arm();
            s.new_host_object_with_prototype(o, Plain).map(drop)
        }),
        ("class", |s, _| {
            arm();
            s.class::<Plain>().map(drop)
        }),
    ]
}

/// Runs `call` under host code that goes on after the error it gets, and
/// checks that the error is the interrupted one and that the host's call
/// returns the fault, with the engine poisoned.
fn faults_through_the_gate(
    name: &str,
    run: impl FnOnce(&mut Engine, &mut Option<Result<(), bool>>) -> Result<(), EngineError>,
) {
    let mut engine = Engine::new().unwrap();
    let mut seen = None;
    let ran = run(&mut engine, &mut seen);
    panic_at(None);
    assert_eq!(seen, Some(Err(true)), "{name}");
    let error = internal(PanicPoint::Scope);
    assert_eq!(ran, Err(error.clone()), "{name}");
    assert_eq!(engine.run("1"), Err(error), "{name}");
}

#[test]
fn each_fallible_scope_method_is_a_gate() {
    for (name, call) in gated_calls() {
        // Under the host's scope closure.
        faults_through_the_gate(name, |engine, seen| {
            engine.scope(|scope| {
                let object = scope.new_object()?;
                *seen = Some(call(scope, object).map_err(|error| error.is_interrupted()));
                Ok(())
            })
        });
        // Under a host function, which returns normally.
        faults_through_the_gate(name, |engine, seen| {
            let slot = Arc::new(std::sync::Mutex::new(None));
            let kept = slot.clone();
            engine
                .scope(|scope| {
                    let host = scope.new_raw_function("host", 0, move |scope, call_| {
                        let object = scope.new_object()?;
                        let result = call(scope, object).map_err(|error| error.is_interrupted());
                        *kept.lock().unwrap() = Some(result);
                        Ok(call_.this)
                    })?;
                    scope.define_global("host", host)
                })
                .unwrap();
            let ran = engine.run("host()");
            *seen = slot.lock().unwrap().take();
            ran
        });
        // Under a reader.
        faults_through_the_gate(name, |engine, seen| {
            engine.eval_with("({})", |scope, object| {
                *seen = Some(call(scope, object).map_err(|error| error.is_interrupted()));
                Ok(())
            })
        });
    }
}

#[test]
fn a_module_export_is_a_gate() {
    let loader = |name: &str| -> Result<ModuleSource, String> {
        match name {
            "host:values" => Ok(ModuleSource::host(|scope, exports| {
                arm();
                let exported = exports.export(scope, "value", 1);
                assert!(exported.unwrap_err().is_interrupted());
                Ok(())
            })),
            _ => Err(format!("no module {name}")),
        }
    };
    let mut engine = Engine::builder().module_loader(loader).build().unwrap();
    let ran = engine.eval_module("main.js", "import { value } from 'host:values';");
    panic_at(None);
    assert_eq!(ran, Err(internal(PanicPoint::Scope)));
}

/// Host data whose class the host can't describe.
struct Classless;

impl HostData for Classless {
    fn class(_: &mut ClassBuilder<Self>) {
        panic!("class bug")
    }
}

#[test]
fn host_code_that_goes_on_after_a_fault_does_nothing_in_the_engine() {
    let lines = Arc::new(AtomicUsize::new(0));
    let count = lines.clone();
    let mut engine = Engine::builder()
        .console(move |_, _| {
            count.fetch_add(1, Relaxed);
        })
        .build()
        .unwrap();
    let queue = "globalThis.queue = () => { Promise.resolve().then(() => console.log('job')) }";
    engine.run(queue).unwrap();
    let mut called = (false, false);
    let ran = engine.scope(|scope| {
        // A job waits for the call to end.
        let global = scope.global()?;
        let queue = scope.get(global, "queue")?;
        scope.call::<()>(queue, (), ())?;
        let object = scope.new_object()?;
        arm();
        assert!(scope.new_object().unwrap_err().is_interrupted());
        // Refused before the host's conversion, which would panic.
        assert!(scope.set(object, "x", Bomb).unwrap_err().is_interrupted());
        assert!(scope.to_js(Bomb).unwrap_err().is_interrupted());
        // Refused before the host describes its class, which would panic.
        let made = scope.new_host_object(Classless);
        assert!(made.unwrap_err().is_interrupted());
        // `with_scope` can't fail, so its closure runs, and what it does
        // there that can fail is refused.
        let inner = scope.with_scope([], |scope, []| {
            called.0 = true;
            scope.undefined().map(drop)
        });
        assert!(inner.unwrap_err().is_interrupted());
        // `with_scope_escape` can, and its closure never runs.
        let escaped = scope.with_scope_escape([], |scope, []| {
            called.1 = true;
            scope.undefined()
        });
        assert!(escaped.unwrap_err().is_interrupted());
        Ok(())
    });
    panic_at(None);
    assert_eq!(ran, Err(internal(PanicPoint::Scope)));
    assert_eq!(called, (true, false));
    // The job never ran, nor its console line.
    assert_eq!(lines.load(Relaxed), 0);
}

#[test]
fn a_host_that_runs_sandbolts_own_conversion_gets_the_interrupted_error() {
    let mut engine = Engine::new().unwrap();
    let mut seen = None;
    let ran = engine.scope(|scope| {
        panic_at(Some(PanicPoint::Conversion));
        let made = "abc".to_string().into_js(scope);
        seen = Some(made.map(drop).map_err(|error| error.is_interrupted()));
        Ok(())
    });
    panic_at(None);
    assert_eq!(seen, Some(Err(true)));
    assert_eq!(ran, Err(internal(PanicPoint::Conversion)));
}

#[test]
fn a_host_catches_its_own_conversions_panic_through_a_scope_method() {
    let mut engine = Engine::new().unwrap();
    let caught = engine.scope(|scope| {
        let object = scope.new_object()?;
        let made = catch_unwind(AssertUnwindSafe(|| scope.to_js(Bomb).map(drop)));
        let set = catch_unwind(AssertUnwindSafe(|| scope.set(object, "x", Bomb)));
        let read = catch_unwind(AssertUnwindSafe(|| {
            scope.get::<Bomb>(object, "x").map(drop)
        }));
        let called = catch_unwind(AssertUnwindSafe(|| {
            let global = scope.global()?;
            let function = scope.get(global, "Object")?;
            scope.call::<()>(function, (), (Bomb,))
        }));
        Ok([made, set, read, called].map(|caught| text(caught.unwrap_err())))
    });
    let expected = ["into bug", "into bug", "from bug", "into bug"];
    assert_eq!(caught, Ok(expected));
    assert_eq!(engine.eval::<f64>("1").unwrap(), 1.0);
}

/// Each place outside tests that catches a panic, by file and function.
fn catches(dir: &std::path::Path, root: &std::path::Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "tests") {
                catches(&path, root, found);
            }
            continue;
        }
        let parts = path.strip_prefix(root).unwrap().components();
        let parts: Vec<_> = parts
            .map(|part| part.as_os_str().to_string_lossy())
            .collect();
        let file = parts.join("/");
        if !file.ends_with(".rs") || path.file_name().is_some_and(|name| name == "tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let source = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        let mut function = String::new();
        for line in source.lines().map(str::trim_start) {
            if line.starts_with("//") {
                continue;
            }
            if let Some((_, rest)) = format!(" {line}").split_once(" fn ") {
                function = rest
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap()
                    .to_owned();
            }
            if line.contains("catch_unwind(") {
                found.push((file.clone(), function.clone()));
            }
        }
    }
}

#[test]
fn only_the_gates_and_host_calls_catch_panics() {
    let root = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    let mut found = Vec::new();
    catches(root, root, &mut found);
    found.sort();
    found.dedup();
    let expected = [
        ("api/gate.rs", "drop"),
        ("api/gate.rs", "enter"),
        ("embed/scope.rs", "engine"),
        ("panics.rs", "contain"),
        ("panics.rs", "host"),
    ];
    let expected: Vec<_> = expected
        .iter()
        .map(|(file, function)| (file.to_string(), function.to_string()))
        .collect();
    assert_eq!(found, expected);
}

/// A host's type whose conversions meet a fault, swallow the error, and
/// return normally.
struct Swallows;

impl<'s> IntoJs<'s> for Swallows {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        let earlier = scope.undefined()?;
        arm();
        assert!(scope.number(1.0).unwrap_err().is_interrupted());
        Ok(earlier)
    }
}

impl<'s> FromJs<'s> for Swallows {
    fn from_js(scope: &mut Scope<'s>, _: Handle<'s>) -> JsResult<Self> {
        arm();
        assert!(scope.number(1.0).unwrap_err().is_interrupted());
        Ok(Swallows)
    }
}

/// A host's type that counts its conversions.
struct Counts(Arc<AtomicUsize>);

impl<'s> IntoJs<'s> for Counts {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        self.0.fetch_add(1, Relaxed);
        scope.undefined()
    }
}

/// How many times [`Built`]'s constructor ran.
static BUILT: AtomicUsize = AtomicUsize::new(0);

/// Host data whose constructor takes an argument that swallows a fault.
struct Built;

impl HostData for Built {
    fn class(class: &mut ClassBuilder<Self>) {
        class.constructor(|_: Swallows| {
            BUILT.fetch_add(1, Relaxed);
            Built
        });
    }
}

#[test]
fn host_code_after_a_swallowed_fault_never_runs() {
    // The next conversion of an argument pack, from Engine::call and from
    // Scope::call.
    let mut engine = Engine::new().unwrap();
    engine.run("function id(x) { return x }").unwrap();
    let conversions = Arc::new(AtomicUsize::new(0));
    let pack = (Swallows, Counts(conversions.clone()));
    assert_eq!(
        engine.call::<()>("id", pack),
        Err(internal(PanicPoint::Scope))
    );
    let mut engine = Engine::new().unwrap();
    let ran = engine.scope(|scope| {
        let global = scope.global()?;
        let object = scope.get(global, "Object")?;
        let pack = (Swallows, Counts(conversions.clone()));
        assert!(
            scope
                .call::<()>(object, (), pack)
                .unwrap_err()
                .is_interrupted()
        );
        Ok(())
    });
    assert_eq!(ran, Err(internal(PanicPoint::Scope)));
    assert_eq!(conversions.load(Relaxed), 0);

    // A typed host function's closure.
    let mut engine = Engine::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    engine
        .define_function("typed", move |_: Swallows| {
            counter.fetch_add(1, Relaxed);
        })
        .unwrap();
    assert_eq!(engine.run("typed(0)"), Err(internal(PanicPoint::Scope)));
    assert_eq!(calls.load(Relaxed), 0);

    // A host constructor's closure.
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            let class = scope.class::<Built>()?;
            scope.define_global("Built", class)
        })
        .unwrap();
    assert_eq!(engine.run("new Built(0)"), Err(internal(PanicPoint::Scope)));
    assert_eq!(BUILT.load(Relaxed), 0);
}

#[test]
fn a_receiver_that_throws_does_before_a_hosts_argument_converts() {
    let mut engine = Engine::new().unwrap();
    let conversions = Arc::new(AtomicUsize::new(0));
    engine
        .scope(|scope| {
            let global = scope.global()?;
            let function = scope.get(global, "Object")?;
            let pack = (Counts(conversions.clone()),);
            let called = scope.call::<()>(function, u128::MAX, pack);
            assert!(scope.catch(called)?.is_err());
            Ok(())
        })
        .unwrap();
    assert_eq!(conversions.load(Relaxed), 0);
}

#[test]
fn sandbolts_trivial_conversions_and_catch_refuse_after_a_fault() {
    let mut engine = Engine::new().unwrap();
    let conversions = Arc::new(AtomicUsize::new(0));
    let mut refused = [false; 6];
    let ran = engine.scope(|scope| {
        let value = scope.undefined()?;
        arm();
        assert!(scope.undefined().unwrap_err().is_interrupted());
        refused = [
            scope.catch(Ok(42)).is_err(),
            value.into_js(scope).is_err(),
            <Handle<'_> as FromJs>::from_js(scope, value).is_err(),
            <() as FromJs>::from_js(scope, value).is_err(),
            <Option<String> as FromJs>::from_js(scope, value).is_err(),
            Some(Counts(conversions.clone())).into_js(scope).is_err(),
        ];
        Ok(())
    });
    assert_eq!(ran, Err(internal(PanicPoint::Scope)));
    assert_eq!(refused, [true; 6]);
    assert_eq!(conversions.load(Relaxed), 0);
}

/// How many times [`Sample`]'s method ran, and how many times its closure
/// dropped.
static SAMPLE_RUNS: AtomicUsize = AtomicUsize::new(0);
static SAMPLE_DROPS: AtomicUsize = AtomicUsize::new(0);

/// Counts its drops in [`SAMPLE_DROPS`].
struct SampleHeld;

impl Drop for SampleHeld {
    fn drop(&mut self) {
        SAMPLE_DROPS.fetch_add(1, Relaxed);
    }
}

/// Host data whose class plants a fault for the engine's work on it.
struct Sample;

impl HostData for Sample {
    fn class(class: &mut ClassBuilder<Self>) {
        let held = SampleHeld;
        class.method("touch", move |_: &mut Sample| {
            let _held = &held;
            SAMPLE_RUNS.fetch_add(1, Relaxed);
        });
        panic_at(Some(PanicPoint::Registration));
    }
}

#[test]
fn building_a_class_from_its_description_is_engine_code() {
    let mut engine = Engine::new().unwrap();
    let made = engine.scope(|scope| scope.class::<Sample>().map(drop));
    assert_eq!(made, Err(internal(PanicPoint::Registration)));
    // The closure never ran and dropped once, in the host's frame.
    assert_eq!(
        (SAMPLE_RUNS.load(Relaxed), SAMPLE_DROPS.load(Relaxed)),
        (0, 1)
    );
}
