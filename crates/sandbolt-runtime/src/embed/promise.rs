//! Promises made and settled from Rust, and promises awaited as futures.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Wake, Waker};

use crate::api::ReadBy;
use crate::builtins::family;
use crate::builtins::promise_json_extras::new_promise_capability;
use crate::object::ObjectData;
use crate::ops::call;
use crate::root::{Handle, Persistent};
use crate::value::{Abrupt, Value};

use super::scope::load_persistent;
use super::value::{FromJs, IntoJs, expected};
use super::{Engine, EngineError, JsError, JsResult, Scope};

/// The state of a promise.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, PromiseState};
///
/// let mut engine = Engine::new().unwrap();
/// let source = "const failed = Promise.reject(7); failed.catch(() => {}); failed";
/// let state = engine.eval_with(source, |scope, promise| {
///     Ok(match scope.promise_state(promise)? {
///         PromiseState::Rejected(reason) => scope.from_js::<u8>(reason)?,
///         _ => 0,
///     })
/// });
/// assert_eq!(state, Ok(7));
/// ```
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum PromiseState<'s> {
    /// Not settled yet.
    Pending,
    /// Fulfilled with this value.
    Fulfilled(Handle<'s>),
    /// Rejected with this reason.
    Rejected(Handle<'s>),
}

/// Makes the JavaScript value a queued settlement resolves or rejects with.
type Make = Box<dyn for<'s> FnOnce(&mut Scope<'s>) -> JsResult<Handle<'s>> + Send>;

/// A settlement made away from the engine, applied when it next runs jobs.
pub(crate) struct Settlement {
    functions: Functions,
    reject: bool,
    make: Make,
}

/// A promise's own resolving functions.
struct Functions {
    resolve: Persistent,
    reject: Persistent,
}

/// What resolvers and wakers share with their engine. The lock guards only
/// pushes and takes, never JavaScript or a call to a waker.
#[derive(Default)]
pub(crate) struct Settlements {
    pending: Vec<Settlement>,
    /// Resolvers made and neither settled nor dropped.
    live: usize,
    /// The waker of the future awaiting a promise, if one is waiting.
    waker: Option<Waker>,
}

impl std::fmt::Debug for Settlements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settlements")
            .field("pending", &self.pending.len())
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

impl Settlements {
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn live(&self) -> usize {
        self.live
    }

    /// Stores the waker of a waiting future, handing back the one it
    /// replaces so the caller drops it outside the lock.
    pub(crate) fn wait(&mut self, waker: Waker) -> Option<Waker> {
        self.waker.replace(waker)
    }
}

pub(crate) type SharedSettlements = Arc<Mutex<Settlements>>;

/// Takes the settlements no job applied and the waiting future's waker,
/// both the host's, for a dropping engine to drop as host code.
pub(crate) fn take_settlements(
    settlements: &Mutex<Settlements>,
) -> (Vec<Settlement>, Option<Waker>) {
    // The engine is going, so whatever the lock guards is taken as it is.
    let mut shared = settlements
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (std::mem::take(&mut shared.pending), shared.waker.take())
}

/// Takes the stored waker and wakes it, outside the lock. A lock a panic
/// poisoned belongs to an engine that refuses every call, so nothing wakes.
pub(crate) fn wake(settlements: &Mutex<Settlements>) {
    let waker = settlements
        .lock()
        .ok()
        .and_then(|mut shared| shared.waker.take());
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Settles one promise made by [`Scope::new_promise`]. Settling consumes
/// it, so a promise settles once.
///
/// Settle in a scope with [`Scope::resolve`] and [`Scope::reject`], or
/// from anywhere, without the engine, with [`PromiseResolver::resolve`] and
/// the others, which take effect when the engine next runs jobs, as its
/// next call ends or in [`Engine::run_jobs`]. A resolver can move to
/// another thread, which
/// makes it the way back from work a host does asynchronously. A dropped
/// resolver leaves its promise pending, as a JavaScript promise that is
/// never resolved stays.
///
/// ```
/// use sandbolt_runtime::embed::{Engine};
///
/// let mut engine = Engine::new().unwrap();
/// let resolver = engine.scope(|scope| {
///     let (promise, resolver) = scope.new_promise()?;
///     scope.define_global("ready", promise)?;
///     Ok(resolver)
/// }).unwrap();
/// engine.run("ready.then(n => globalThis.got = n)").unwrap();
///
/// std::thread::spawn(move || resolver.resolve(42)).join().unwrap();
/// engine.run_jobs().unwrap();
/// assert_eq!(engine.eval_to_string("got").unwrap(), "42");
/// ```
///
/// A resolver is `Send` but not `Sync`, so one thread at a time holds it:
///
/// ```compile_fail
/// fn shared<T: Sync>() {}
/// shared::<sandbolt_runtime::embed::PromiseResolver>();
/// ```
pub struct PromiseResolver {
    functions: Option<Functions>,
    settlements: Weak<Mutex<Settlements>>,
}

impl std::fmt::Debug for PromiseResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromiseResolver").finish_non_exhaustive()
    }
}

impl PromiseResolver {
    /// Resolves the promise with `value` when the engine next runs jobs. A
    /// thenable is adopted, as JavaScript's `resolve` does. If the engine is
    /// gone, nothing happens.
    pub fn resolve<T: for<'s> IntoJs<'s> + Send + 'static>(self, value: T) {
        self.resolve_with(move |scope| value.into_js(scope));
    }

    /// Rejects the promise with `reason` when the engine next runs jobs.
    pub fn reject<T: for<'s> IntoJs<'s> + Send + 'static>(self, reason: T) {
        self.reject_with(move |scope| reason.into_js(scope));
    }

    /// Resolves the promise with the value `make` returns, run in the
    /// engine's scope when it next runs jobs. A throw from `make` rejects
    /// the promise instead, so a value that needs JavaScript objects can be
    /// made where they live.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let resolver = engine.scope(|scope| {
    ///     let (promise, resolver) = scope.new_promise()?;
    ///     scope.define_global("response", promise)?;
    ///     Ok(resolver)
    /// }).unwrap();
    /// engine.run("response.then(r => globalThis.status = r.status)").unwrap();
    /// resolver.resolve_with(|scope| {
    ///     let response = scope.new_object()?;
    ///     scope.set(response, "status", 200)?;
    ///     Ok(response)
    /// });
    /// engine.run_jobs().unwrap();
    /// assert_eq!(engine.eval_to_string("status").unwrap(), "200");
    /// ```
    pub fn resolve_with(
        self,
        make: impl for<'s> FnOnce(&mut Scope<'s>) -> JsResult<Handle<'s>> + Send + 'static,
    ) {
        self.queue(false, Box::new(make));
    }

    /// Rejects the promise with the value `make` returns, as
    /// [`Self::resolve_with`] resolves.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let resolver = engine.scope(|scope| {
    ///     let (promise, resolver) = scope.new_promise()?;
    ///     scope.define_global("saved", promise)?;
    ///     Ok(resolver)
    /// }).unwrap();
    /// engine.run("saved.catch(e => globalThis.why = e.message)").unwrap();
    /// resolver.reject_with(|scope| scope.new_error("disk full"));
    /// engine.run_jobs().unwrap();
    /// assert_eq!(engine.eval_to_string("why").unwrap(), "disk full");
    /// ```
    pub fn reject_with(
        self,
        make: impl for<'s> FnOnce(&mut Scope<'s>) -> JsResult<Handle<'s>> + Send + 'static,
    ) {
        self.queue(true, Box::new(make));
    }

    fn queue(mut self, reject: bool, make: Make) {
        let Some(functions) = self.functions.take() else {
            return;
        };
        let Some(settlements) = self.settlements.upgrade() else {
            return;
        };
        let settlement = Settlement {
            functions,
            reject,
            make,
        };
        // A lock a panic poisoned belongs to an engine that refuses every
        // call, and the settlement drops here.
        let Ok(mut shared) = settlements.lock() else {
            return;
        };
        shared.pending.push(settlement);
        let waker = shared.waker.take();
        drop(shared);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Drop for PromiseResolver {
    fn drop(&mut self) {
        let Some(settlements) = self.settlements.upgrade() else {
            return;
        };
        // A lock a panic poisoned belongs to an engine that refuses every
        // call, and there's nothing to count.
        let Ok(mut shared) = settlements.lock() else {
            return;
        };
        shared.live -= 1;
        // With the last resolver gone, a waiting future may have nothing
        // left to wait for, so it looks again.
        let waker = if shared.live == 0 {
            shared.waker.take()
        } else {
            None
        };
        // The waker is the host's, so it runs outside the lock.
        drop(shared);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<'s> Scope<'s> {
    /// Makes a pending promise and the resolver that settles it.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let delay = scope.new_raw_function("ready", 0, |scope, _| {
    ///         let (promise, resolver) = scope.new_promise()?;
    ///         scope.resolve(resolver, "done")?;
    ///         Ok(promise)
    ///     })?;
    ///     scope.define_global("ready", delay)
    /// }).unwrap();
    /// engine.run("ready().then(v => globalThis.result = v)").unwrap();
    /// assert_eq!(engine.eval_to_string("result").unwrap(), "done");
    /// ```
    pub fn new_promise(&mut self) -> JsResult<(Handle<'s>, PromiseResolver)> {
        self.engine(|ctx| {
            let constructor = ctx.intrinsic(family::PROMISE_CTOR)?;
            let constructor = ctx.root(Value::object(constructor))?;
            let capability = new_promise_capability(ctx, constructor)?;
            let functions = Functions {
                resolve: ctx.persist(capability.resolve)?,
                reject: ctx.persist(capability.reject)?,
            };
            let settlements = ctx.runtime.adapters.settlements();
            settlements.lock().unwrap().live += 1;
            let resolver = PromiseResolver {
                functions: Some(functions),
                settlements: Arc::downgrade(&settlements),
            };
            Ok((capability.promise, resolver))
        })
    }

    /// Resolves a promise now, as JavaScript's `resolve` would. A thenable
    /// is adopted through a job, and a promise resolved with itself rejects.
    /// A resolver from another engine throws a TypeError.
    pub fn resolve(&mut self, resolver: PromiseResolver, value: impl IntoJs<'s>) -> JsResult<()> {
        self.settle(resolver, value, false)
    }

    /// Rejects a promise now with `reason`.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let resolver = engine.scope(|scope| {
    ///     let (promise, resolver) = scope.new_promise()?;
    ///     scope.define_global("lookup", promise)?;
    ///     Ok(resolver)
    /// }).unwrap();
    /// engine.run("lookup.catch(e => globalThis.why = e.message)").unwrap();
    /// engine.scope(|scope| {
    ///     let error = scope.new_error("not found")?;
    ///     scope.reject(resolver, error)
    /// }).unwrap();
    /// assert_eq!(engine.eval_to_string("why").unwrap(), "not found");
    /// ```
    pub fn reject(&mut self, resolver: PromiseResolver, reason: impl IntoJs<'s>) -> JsResult<()> {
        self.settle(resolver, reason, true)
    }

    fn settle(
        &mut self,
        mut resolver: PromiseResolver,
        value: impl IntoJs<'s>,
        reject: bool,
    ) -> JsResult<()> {
        // The resolver drops in this frame, as its drop may wake the host's
        // waker.
        let function = self.engine(|ctx| {
            let functions = resolver.functions.take().expect("an unsettled resolver");
            let function = if reject {
                &functions.reject
            } else {
                &functions.resolve
            };
            load_persistent(ctx, function)
        })?;
        self.call::<()>(function, (), (value,))
    }

    /// The state of a promise, and its value or reason once it has settled.
    /// A value that isn't a promise throws a TypeError.
    pub fn promise_state(&mut self, promise: Handle<'s>) -> JsResult<PromiseState<'s>> {
        self.engine(|ctx| {
            let id = ctx.get(promise).as_object();
            let settled = match id.map(|id| &ctx.heap().object(id).data) {
                Some(ObjectData::Promise(data)) => data.result.map(|value| (value, data.rejected)),
                _ => return Err(expected(ctx, "a promise", promise)),
            };
            Ok(match settled {
                None => PromiseState::Pending,
                Some((value, false)) => PromiseState::Fulfilled(ctx.root(value)?),
                Some((value, true)) => PromiseState::Rejected(ctx.root(value)?),
            })
        })
    }

    /// Makes an `Error` with `message` through the realm's own `Error`
    /// constructor, as `new Error(message)` does, with its stack, without
    /// throwing it.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let fail = scope.new_raw_function("fail", 0, |scope, _| {
    ///         let error = scope.new_error("quota exceeded")?;
    ///         Err(scope.throw(error))
    ///     })?;
    ///     scope.define_global("fail", fail)
    /// }).unwrap();
    /// let source = "try { fail(); } catch (e) { e instanceof Error && e.message }";
    /// assert_eq!(engine.eval_to_string(source).unwrap(), "quota exceeded");
    /// ```
    pub fn new_error(&mut self, message: &str) -> JsResult<Handle<'s>> {
        self.engine(|ctx| {
            let constructor = ctx.realm().error_ctor;
            let constructor = ctx.root(Value::object(constructor))?;
            let message = ctx.new_string(message)?;
            let args = ctx.args(&[message])?;
            let error = call::construct(ctx, constructor, args, constructor)?;
            ctx.root(error)
        })
    }
}

impl crate::host::Adapters {
    /// The settlement queue, made on first use.
    pub(crate) fn settlements(&mut self) -> SharedSettlements {
        self.settlements
            .get_or_insert_with(SharedSettlements::default)
            .clone()
    }
}

/// Whether settlements wait in `settlements`.
pub(crate) fn has_pending(settlements: Option<&SharedSettlements>) -> bool {
    settlements.is_some_and(|settlements| settlements.lock().unwrap().has_pending())
}

/// Applies every queued settlement in `scope`. A throw from a settlement's
/// value rejects its promise instead. An error that stops the run puts back
/// the settlements not yet tried, ahead of any queued since.
pub(crate) fn apply_settlements(scope: &mut Scope<'_>) -> JsResult<()> {
    let Some(settlements) = scope.engine_frame().runtime.adapters.settlements.clone() else {
        return Ok(());
    };
    let mut shared = settlements.lock().unwrap();
    #[cfg(any(test, feature = "internal"))]
    crate::panics::reach(crate::panics::PanicPoint::HeldLock);
    let pending = std::mem::take(&mut shared.pending);
    drop(shared);
    let mut pending = pending.into_iter();
    while let Some(settlement) = pending.next() {
        let applied = scope.with_scope([], |scope, []| apply(scope, settlement));
        if let Err(error) = applied {
            let mut shared = settlements.lock().unwrap();
            let later = std::mem::take(&mut shared.pending);
            shared.pending.extend(pending);
            shared.pending.extend(later);
            return Err(error);
        }
    }
    Ok(())
}

fn apply(scope: &mut Scope<'_>, settlement: Settlement) -> JsResult<()> {
    let Settlement {
        functions,
        reject,
        make,
    } = settlement;
    // `make` runs in a scope of its own, so one that fills the root stack
    // leaves room to reject with what it threw.
    let made = crate::panics::host(|| scope.with_scope_escape([], |scope, []| make(scope)));
    // It returns as any host code does, so a stop it requested, or one that
    // stands, ends the run before anything else is applied.
    let made = made.map(|made| made.map_err(|e| e.0));
    let made = crate::host::host_returned(scope.engine_frame(), made);
    let (value, reject) = match made {
        Ok(value) => (value, reject),
        Err(Abrupt::Thrown) => match scope.take_exception()? {
            Some(reason) => (reason, true),
            None => (
                scope.new_error("a settlement threw without an exception")?,
                true,
            ),
        },
        Err(error) => return Err(JsError(error)),
    };
    let function = if reject {
        &functions.reject
    } else {
        &functions.resolve
    };
    let function = load_persistent(scope.engine_frame(), function).map_err(JsError)?;
    scope.call::<()>(function, (), &[value])
}

/// Waits for a promise to settle, driving its engine, and reads its value.
/// [`Engine::await_promise`] and [`Engine::await_promise_with`] make one.
/// Call `wait()` to block the thread until the promise settles, on targets
/// with threads, or `.await` it in async Rust on any executor.
///
/// Each poll applies queued settlements and runs pending jobs, as
/// [`Engine::run_jobs`] does, until the promise settles or nothing is
/// left to run. Then it waits for a [`PromiseResolver`] to settle something
/// or a stop to be requested, and either wakes it. While `Atomics.waitAsync`
/// waits are pending it asks to be polled again at once, since those settle
/// only by polling. A promise that nothing can settle any more, with no job,
/// live resolver or wait left, ends the future with
/// [`EngineError::Failed`]. Dropping the future leaves the engine usable.
///
/// A poll also judges the deadline and asks the interrupt handler, and
/// neither wakes a future that waits. `wait()` polls for them every 10 ms.
/// Under `.await` they end the future at its next poll, so bound the wait
/// with the executor's timer, or stop it with an
/// [`InterruptHandle`](super::InterruptHandle), whose request wakes it.
///
/// The future holds the engine until it's dropped:
///
/// ```compile_fail
/// use sandbolt_runtime::embed::{Engine};
///
/// let mut engine = Engine::new().unwrap();
/// let promise = engine.eval_with("Promise.resolve(1)", |scope, p| scope.persist(p)).unwrap();
/// let future = engine.await_promise::<u32>(promise);
/// engine.run_jobs().unwrap();
/// drop(future);
/// ```
///
/// `T` is the type the value is read as. `F` is the reader that
/// [`Engine::await_promise_with`] took, and the future is `Send` when it is.
#[must_use = "a future does nothing unless polled or waited on"]
pub struct PromiseFuture<'e, T, F = for<'s> fn(&mut Scope<'s>, Handle<'s>) -> JsResult<T>> {
    engine: &'e mut Engine,
    promise: Persistent,
    read: Option<F>,
    /// Whether the reader is the host's or the engine's.
    by: ReadBy,
    value: PhantomData<fn() -> T>,
}

// A future that reads a Rust type can move to another executor's thread.
const _: () = {
    const fn send<T: Send>() {}
    send::<PromiseFuture<'static, u32>>();
};

impl<T, F> Drop for PromiseFuture<'_, T, F> {
    /// Gives up the stored waker, since nothing waits on it any more.
    fn drop(&mut self) {
        let settlements = self.engine.0.runtime().adapters.settlements.clone();
        if let Some(settlements) = settlements {
            let waker = settlements
                .lock()
                .ok()
                .and_then(|mut shared| shared.waker.take());
            drop(waker);
        }
    }
}

impl<T, F> std::fmt::Debug for PromiseFuture<'_, T, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromiseFuture").finish_non_exhaustive()
    }
}

// The future never pins the reader in place, so it can move between polls.
impl<T, F> Unpin for PromiseFuture<'_, T, F> {}

impl<T, F> Future for PromiseFuture<'_, T, F>
where
    F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<T>,
{
    type Output = Result<T, EngineError>;

    /// # Panics
    ///
    /// If polled after it has returned `Ready`.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(
            this.read.is_some(),
            "a PromiseFuture polled after completion"
        );
        // The value stays in this frame if the poll fails after reading it,
        // so the engine never drops a host value.
        let mut out = None;
        let (read, by) = (&mut this.read, this.by);
        let polled = this
            .engine
            .0
            .poll_promise(&mut this.promise, cx.waker(), read, &mut out, by);
        polled.map(|done| done.map(|()| out.take().expect("the reader's result")))
    }
}

impl<T, F> PromiseFuture<'_, T, F>
where
    F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<T>,
{
    /// Blocks the thread until the promise settles, and returns its value
    /// or its rejection. While nothing is left to run it parks the thread
    /// until a [`PromiseResolver`] on another thread settles something or
    /// a stop is requested. While the engine has a deadline or an interrupt
    /// handler, it also polls every 10 ms, so either ends the wait as it
    /// ends a script. It isn't there on WebAssembly without threads, where
    /// no other thread could settle the promise.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let resolver = engine.scope(|scope| {
    ///     let (input, resolver) = scope.new_promise()?;
    ///     scope.define_global("input", input)?;
    ///     Ok(resolver)
    /// }).unwrap();
    /// let source = "(async () => (await input) * 2)()";
    /// let doubled = engine.eval_with(source, |scope, promise| scope.persist(promise)).unwrap();
    ///
    /// let worker = std::thread::spawn(move || resolver.resolve(21));
    /// let result = engine.await_promise::<f64>(doubled).wait();
    /// worker.join().unwrap();
    /// assert_eq!(result, Ok(42.0));
    /// ```
    #[cfg(not(all(
        target_family = "wasm",
        target_os = "unknown",
        not(target_feature = "atomics")
    )))]
    pub fn wait(self) -> Result<T, EngineError> {
        self.block()
    }

    /// Polls until the promise settles, parking the thread while it waits.
    /// On WebAssembly without threads, where nothing could settle the
    /// promise while this thread waits, a wait gives [`EngineError::Failed`].
    pub(crate) fn block(mut self) -> Result<T, EngineError> {
        let signal = Arc::new(Signal {
            woken: AtomicBool::new(false),
            #[cfg(not(all(
                target_family = "wasm",
                target_os = "unknown",
                not(target_feature = "atomics")
            )))]
            thread: std::thread::current(),
        });
        let waker = Waker::from(signal.clone());
        let mut context = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(result) = Pin::new(&mut self).poll(&mut context) {
                return result;
            }
            if signal.woken.swap(false, Ordering::Acquire) {
                continue;
            }
            #[cfg(all(
                target_family = "wasm",
                target_os = "unknown",
                not(target_feature = "atomics")
            ))]
            return Err(EngineError::Failed(
                "the promise waits for a resolver, and this target has no thread to settle it"
                    .into(),
            ));
            #[cfg(not(all(
                target_family = "wasm",
                target_os = "unknown",
                not(target_feature = "atomics")
            )))]
            {
                // A resolver or a request wakes the thread, while only a
                // poll sees the deadline pass or the handler ask to stop,
                // so with either the thread polls again soon, as
                // `Atomics.wait` does.
                if self.engine.0.runtime().vm.interrupts.seen_by_polls() {
                    std::thread::park_timeout(POLL_EVERY);
                    continue;
                }
                while !signal.woken.swap(false, Ordering::Acquire) {
                    std::thread::park();
                }
            }
        }
    }
}

/// How long a blocked wait sleeps between polls while the engine has a
/// deadline or an interrupt handler.
#[cfg(not(all(
    target_family = "wasm",
    target_os = "unknown",
    not(target_feature = "atomics")
)))]
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(10);

/// Wakes a thread blocked on a [`PromiseFuture`].
struct Signal {
    woken: AtomicBool,
    #[cfg(not(all(
        target_family = "wasm",
        target_os = "unknown",
        not(target_feature = "atomics")
    )))]
    thread: std::thread::Thread,
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        #[cfg(not(all(
            target_family = "wasm",
            target_os = "unknown",
            not(target_feature = "atomics")
        )))]
        self.thread.unpark();
    }
}

impl Engine {
    /// Returns a future that drives the engine until `promise` settles and
    /// reads its value as `T`. `PromiseFuture::wait` blocks for it, and
    /// `.await` waits in async Rust. A rejection becomes
    /// [`EngineError::Thrown`] with the reason's message and frames. A value
    /// that isn't a promise is resolved into one first, as `await` does, so
    /// a thenable is adopted and any other value is the result.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "(async () => (await Promise.resolve(21)) * 2)()";
    /// let promise = engine.eval_with(source, |scope, p| scope.persist(p)).unwrap();
    /// let n: u32 = engine.await_promise(promise).wait().unwrap();
    /// assert_eq!(n, 42);
    /// ```
    pub fn await_promise<T: for<'s> FromJs<'s>>(
        &mut self,
        promise: Persistent,
    ) -> PromiseFuture<'_, T> {
        PromiseFuture {
            engine: self,
            promise,
            read: Some(read_as::<T>),
            by: ReadBy::Engine,
            value: PhantomData,
        }
    }

    /// Returns a future that drives the engine until `promise` settles and
    /// passes its value to `read` in a scope, as [`Self::await_promise`]
    /// reads it as a Rust type.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "Promise.resolve({ items: [3, 4] })";
    /// let promise = engine.eval_with(source, |scope, p| scope.persist(p)).unwrap();
    /// let items = engine
    ///     .await_promise_with(promise, |scope, order| scope.get::<Vec<u32>>(order, "items"))
    ///     .wait();
    /// assert_eq!(items, Ok(vec![3, 4]));
    /// ```
    pub fn await_promise_with<T, F>(
        &mut self,
        promise: Persistent,
        read: F,
    ) -> PromiseFuture<'_, T, F>
    where
        F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<T>,
    {
        PromiseFuture {
            engine: self,
            promise,
            read: Some(read),
            by: ReadBy::Host,
            value: PhantomData,
        }
    }
}

/// Reads a value as `T`, the reader of [`Engine::await_promise`], with
/// Sandbolt's own conversion as engine code and a host's as a host call.
fn read_as<'s, T: for<'a> FromJs<'a>>(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<T> {
    scope.dispatch_from_js(value)
}
