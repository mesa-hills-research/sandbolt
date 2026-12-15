//! JavaScript embedding and host callbacks.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Poll, Waker};

use sandbolt_bytecode::ProgramImage;
use sandbolt_compiler::CompileError;
use sandbolt_syntax::{ParseGoal, ParseOptions, SourceText};

use crate::embed::{JsError as ScopedError, JsResult as ScopedResult, Scope};
use crate::host::HostData;
#[cfg(feature = "internal")]
use crate::object::ObjectFlags;
use crate::object::{ErrorKind, ObjectData};
use crate::ops::{convert, property};
use crate::panics;
use crate::realm::StartReadings;
use crate::root::{ExecCtx, Handle, Persistent, RootScope};
use crate::value::*;
use crate::vm::exec;
use crate::{EngineError, EngineLimits, Exception, Frame, Runtime};

pub use crate::builtins::time_zone::TimeZoneError;
use crate::embed::ModuleLoader;

mod gate;
mod jobs;
mod modules;

use gate::Gated;

pub(crate) use modules::ModuleCode;

#[derive(Debug, Clone)]
pub struct EvalOptions {
    pub filename: String,
    pub strict: bool,
    pub module: bool,
    pub annex_b: bool,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            filename: "<eval>".into(),
            strict: false,
            module: false,
            annex_b: true,
        }
    }
}

/// Polled while a script runs. Returning `true` stops it uncatchably.
pub(crate) type InterruptHandler = Box<dyn FnMut() -> bool + Send>;
/// Gives 64 random bits for each `Math.random` call, in place of the
/// engine's own stream.
pub(crate) type RandomSource = Box<dyn FnMut() -> u64 + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalPhase {
    Parse,
    Resolution,
    Runtime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalFailure {
    pub error: EngineError,
    pub phase: EvalPhase,
    pub error_kind: Option<ErrorKind>,
    pub error_name: Option<String>,
}

/// The result of a host call. A stop during the call replaces the result
/// with the corresponding error.
trait Outcome: Sized {
    fn stopped(self, error: EngineError) -> Self;

    /// Returns the outcome of a call that ran nothing or didn't finish, for
    /// example because the engine panicked.
    fn failed(error: EngineError) -> Self;

    /// Returns the outcome after running any jobs the call queued.
    fn end_call(self, _: &mut Runtime) -> Self {
        self
    }
}

/// The source of a call's reader. A host reader runs as a host call and an
/// engine reader runs as engine code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadBy {
    Host,
    Engine,
}

/// An engine value that a call can return through the gate. Public methods
/// keep host values in their own stack frames so those values never cross
/// the gate's panic handler.
trait EngineValue {}

impl EngineValue for () {}
impl EngineValue for String {}
impl EngineValue for Persistent {}
impl EngineValue for (Option<Persistent>, Persistent) {}

impl Outcome for () {
    fn stopped(self, _: EngineError) {}

    fn failed(_: EngineError) {}
}

/// A setter that can fail runs no script, so no stop ends it.
impl Outcome for Result<(), TimeZoneError> {
    fn stopped(self, _: EngineError) -> Self {
        self
    }

    fn failed(_: EngineError) -> Self {
        Err(TimeZoneError::Internal)
    }
}

#[cfg(feature = "_intl")]
impl Outcome for Result<(), crate::LocaleError> {
    fn stopped(self, _: EngineError) -> Self {
        self
    }

    fn failed(_: EngineError) -> Self {
        Err(crate::LocaleError::Internal)
    }
}

/// Handles from a poisoned engine have no target and can't stop anything.
impl Outcome for InterruptHandle {
    fn stopped(self, _: EngineError) -> Self {
        self
    }

    fn failed(_: EngineError) -> Self {
        Self {
            requests: Arc::default(),
            generation: 0,
            settlements: Weak::new(),
        }
    }
}

impl<T: EngineValue> Outcome for Result<T, EngineError> {
    fn stopped(self, error: EngineError) -> Self {
        Err(error)
    }

    fn failed(error: EngineError) -> Self {
        Err(error)
    }

    fn end_call(self, runtime: &mut Runtime) -> Self {
        let result = self.map_err(|error| eval_failure(error, EvalPhase::Runtime, None, None));
        runtime.end_call(result).map_err(|failure| failure.error)
    }
}

impl<T: EngineValue> Outcome for Result<T, EvalFailure> {
    fn stopped(self, error: EngineError) -> Self {
        let phase = self.as_ref().err().map_or(EvalPhase::Runtime, |e| e.phase);
        Err(eval_failure(error, phase, None, None))
    }

    fn failed(error: EngineError) -> Self {
        Err(eval_failure(error, EvalPhase::Runtime, None, None))
    }

    fn end_call(self, runtime: &mut Runtime) -> Self {
        runtime.end_call(self)
    }
}

/// A future awaiting a promise runs jobs on each poll.
impl<T: EngineValue> Outcome for Poll<Result<T, EngineError>> {
    fn stopped(self, error: EngineError) -> Self {
        Poll::Ready(Err(error))
    }

    fn failed(error: EngineError) -> Self {
        Poll::Ready(Err(error))
    }
}

/// A JavaScript engine with its heap, realms, and callbacks. It can move to
/// another thread between calls, but two threads can't use it at once.
pub struct JsEngine {
    runtime: Gated,
}

/// A handle for requesting that the engine stop its current script. Any
/// thread can hold one. It grants no other access to the engine.
///
/// Like the interrupt handler, a request stops the script at the next poll.
/// The engine skips `catch` and `finally` and returns
/// [`EngineError::Interrupted`] to the caller.
///
/// The request stays active until
/// [`clear_interrupt`](crate::embed::Engine::clear_interrupt), so it also
/// stops later calls and any jobs queued by a script. Clearing it disarms
/// older handles so a watchdog from one task can't stop the next.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, EngineError};
///
/// let mut engine = Engine::new().unwrap();
/// let stop = engine.interrupt_handle();
/// let watchdog = std::thread::spawn(move || {
///     std::thread::sleep(std::time::Duration::from_millis(20));
///     stop.interrupt();
/// });
/// let looped = engine.run("for (;;) {}");
/// assert!(matches!(looped, Err(EngineError::Interrupted { .. })));
/// watchdog.join().unwrap();
/// ```
#[derive(Clone, Debug)]
pub struct InterruptHandle {
    requests: Arc<AtomicU64>,
    generation: u64,
    /// A future awaiting a promise stores its waker here so a stop can end
    /// the wait.
    settlements: Weak<Mutex<crate::embed::Settlements>>,
}

impl InterruptHandle {
    /// Requests a stop unless this handle was disarmed by clearing an interrupt.
    pub fn interrupt(&self) {
        let armed = self.generation << 1;
        // Fails once the engine has cleared requests since this handle was made.
        let requested = self
            .requests
            .compare_exchange(armed, armed | 1, Relaxed, Relaxed);
        // The request is set before the waker is taken, and a future stores
        // its waker before it checks for a request, so one of them sees the
        // other.
        if requested.is_ok()
            && let Some(settlements) = self.settlements.upgrade()
        {
            crate::embed::wake(&settlements);
        }
    }
}

const _: () = {
    const fn send<T: Send>() {}
    const fn send_and_sync<T: Send + Sync>() {}
    send::<JsEngine>();
    send_and_sync::<InterruptHandle>();
};

impl JsEngine {
    /// Sets the default time zone for every realm in this engine.
    /// An error leaves the previous setting in place.
    pub fn set_time_zone(&mut self, id: &str) -> Result<(), TimeZoneError> {
        self.runtime.enter(|runtime| {
            let ledger = &runtime.heap.ledger;
            let zone = crate::builtins::time_zone::TimeZone::get(id, ledger, || Ok(()))?;
            runtime.time_zone = Some(zone);
            runtime.clear_local_zone_names();
            Ok(())
        })
    }

    /// Restores the platform time zone.
    pub fn clear_time_zone(&mut self) {
        self.runtime.enter(|runtime| {
            runtime.time_zone = None;
            runtime.clear_local_zone_names();
        });
    }

    /// Sets the clock the engine reads the current time from, or the
    /// system clock again with `None`. The engine's time goes on from the
    /// last time it read.
    pub fn set_clock(&mut self, clock: Option<Box<dyn crate::embed::Clock>>) {
        // The clock comes in through this slot, and the one it replaces
        // leaves through it, so the host's clock drops in this frame.
        let mut clock = clock;
        self.runtime
            .enter(|runtime| runtime.vm.interrupts.set_clock(&mut clock));
    }

    /// Sets where `Math.random` draws from, or the engine's own stream again
    /// with `None`.
    pub fn set_random_source(&mut self, source: Option<RandomSource>) {
        let mut source = source;
        self.runtime
            .enter(|runtime| std::mem::swap(&mut runtime.vm.random_source, &mut source));
    }

    /// Seeds the engine's own `Math.random` stream.
    pub fn seed_random(&mut self, seed: u64) {
        self.runtime.enter(|runtime| {
            runtime.vm.random = crate::builtins::num_date::math::RandomStream::from_seed(seed);
        });
    }

    /// Caps the native stack the engine's own recursion may use below a
    /// call from the host.
    pub fn set_native_stack_limit(&mut self, bytes: usize) {
        self.runtime
            .enter(|runtime| runtime.vm.native_stack = bytes);
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn new(limits: EngineLimits) -> Result<Self, EngineError> {
        Self::with_clock(limits, None, None)
    }

    /// Creates an engine that uses `clock` from startup and `hash_seed` for
    /// its hash tables. Pass `None` for the standard library's clocks or
    /// for the target's default hash seed.
    pub fn with_clock(
        limits: EngineLimits,
        clock: Option<Box<dyn crate::embed::Clock>>,
        hash_seed: Option<u64>,
    ) -> Result<Self, EngineError> {
        let ledger = || {
            crate::ledger::HeapLedger::new_seeded(
                limits.heap_bytes,
                (limits.heap_bytes / 32).min(4096),
                hash_seed.unwrap_or_else(crate::hash::default_seed),
            )
        };
        Self::from_ledger(limits, ledger, clock)
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn new_with_ledger(
        limits: EngineLimits,
        ledger: crate::ledger::HeapLedger,
    ) -> Result<Self, EngineError> {
        if !ledger.is_shared() {
            return Err(EngineError::Failed(
                "A dedicated ledger belongs to one engine".into(),
            ));
        }
        Self::from_ledger(limits, || Ok(ledger), None)
    }

    /// An engine on the ledger `ledger` makes. The ledger and the bare heap
    /// come first, under a catch, and they can fail before the clock is
    /// read. A fault anywhere in building gives its Internal error.
    fn from_ledger(
        limits: EngineLimits,
        ledger: impl FnOnce() -> crate::ledger::AllocResult<crate::ledger::HeapLedger>,
        mut clock: Option<Box<dyn crate::embed::Clock>>,
    ) -> Result<Self, EngineError> {
        let runtime = panics::contain(|| {
            let ledger = ledger()?;
            let owner = ledger.clone();
            owner.with_local_counts(|| Runtime::bare(limits, ledger))
        })?
        .map_err(|_| EngineError::out_of_memory())?;
        // The engine is whole from here, so one that fails drops here, with
        // the clock still in this frame.
        let mut engine = Self {
            runtime: Gated::new(runtime),
        };
        // The clock is the host's, so it's read here, outside any catch, in
        // the order the engine always read it.
        let readings = match clock.as_deref_mut() {
            Some(clock) => StartReadings::take(clock),
            None => StartReadings::take(&mut crate::embed::StdClock),
        };
        engine.runtime.start(readings)?;
        engine
            .runtime
            .enter(|runtime| runtime.vm.interrupts.install_clock(&mut clock));
        engine.built()
    }

    /// The engine a build made, or the error of a fault that poisoned it in
    /// a step whose own result couldn't carry it.
    pub(crate) fn built(self) -> Result<Self, EngineError> {
        match self.poisoned() {
            Some(error) => Err(error.clone()),
            None => Ok(self),
        }
    }

    /// An engine whose realms also define the families kept for tests.
    #[cfg(test)]
    pub(crate) fn new_with_test_families(limits: EngineLimits) -> Result<Self, EngineError> {
        Self::new_with_test_builtins(limits, true, false)
    }

    #[cfg(test)]
    pub(crate) fn new_with_test_builtins(
        limits: EngineLimits,
        test_families: bool,
        skip_temporal: bool,
    ) -> Result<Self, EngineError> {
        let ledger =
            crate::ledger::HeapLedger::new(limits.heap_bytes, (limits.heap_bytes / 32).min(4096))
                .map_err(|_| EngineError::out_of_memory())?;
        let mut runtime =
            Runtime::bare(limits, ledger).map_err(|_| EngineError::out_of_memory())?;
        runtime.test_families = test_families;
        runtime.test_skip_temporal = skip_temporal;
        runtime
            .start(StartReadings::take(&mut crate::embed::StdClock), true)
            .map_err(|_| EngineError::out_of_memory())?;
        let realm = runtime.default_realm();
        runtime
            .install_builtins(realm)
            .map_err(|error| failure(&mut runtime, error, EvalPhase::Runtime).error)?;
        Ok(Self {
            runtime: Gated::new(runtime),
        })
    }

    /// Sets the default locale for new Intl objects in every realm.
    #[cfg(feature = "_intl")]
    pub fn set_locale(&mut self, locale: &str) -> Result<(), crate::LocaleError> {
        self.runtime
            .enter(|runtime| crate::builtins::intl::set_locale(runtime, locale))
    }

    /// Restores the platform's default locale.
    #[cfg(feature = "_intl")]
    pub fn clear_locale(&mut self) {
        self.runtime.enter(|runtime| {
            runtime.locale = None;
            runtime.clear_local_zone_names();
        });
    }

    pub fn runtime(&self) -> &Runtime {
        self.runtime.runtime()
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn runtime_mut(&mut self) -> &mut Runtime {
        self.runtime.runtime_mut()
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn default_realm(&self) -> RealmId {
        self.runtime.runtime().default_realm()
    }

    pub fn set_interrupt_handler(&mut self, handler: Option<InterruptHandler>) {
        let mut handler = handler;
        self.runtime
            .enter(|runtime| runtime.vm.interrupts.swap_handler(&mut handler));
    }

    /// A handle that another thread can use to stop the running script. The
    /// engine polls for requests from the first call on, beside any
    /// interrupt handler. A poisoned engine gives a handle tied to nothing.
    pub fn interrupt_handle(&mut self) -> InterruptHandle {
        self.runtime.enter(|runtime| {
            let (requests, generation) = runtime.vm.interrupts.requests();
            let settlements = runtime.adapters.settlements();
            InterruptHandle {
                requests,
                generation,
                settlements: Arc::downgrade(&settlements),
            }
        })
    }

    /// Drops a standing interrupt request, so the next call runs, and
    /// disarms every [`InterruptHandle`] made before.
    pub fn clear_interrupt(&mut self) {
        self.runtime
            .enter(|runtime| runtime.vm.interrupts.clear_requests());
    }

    /// Sets whether running out of memory ends the call without letting
    /// scripts catch the error. Otherwise the engine throws the
    /// out-of-memory error.
    pub fn set_out_of_memory_stops(&mut self, stops: bool) {
        self.runtime.enter(|runtime| runtime.vm.oom_stops = stops);
    }

    /// Stops calls once `after` has passed on the engine's clock.
    pub fn set_deadline(&mut self, after: std::time::Duration) {
        self.runtime
            .enter(|runtime| runtime.vm.interrupts.set_deadline(after));
    }

    pub fn clear_deadline(&mut self) {
        self.runtime
            .enter(|runtime| runtime.vm.interrupts.clear_deadline());
    }

    /// The error a poisoned engine returns from every call.
    pub(crate) fn poisoned(&self) -> Option<&EngineError> {
        self.runtime.poisoned()
    }

    pub fn set_module_loader(&mut self, loader: Arc<dyn ModuleLoader>) {
        let mut loader = Some(loader);
        self.runtime
            .enter(|runtime| std::mem::swap(&mut runtime.vm.module_loader, &mut loader));
    }

    pub fn set_can_block(&mut self, can_block: bool) {
        self.runtime
            .enter(|runtime| runtime.set_can_block(can_block));
    }
    pub fn can_block(&self) -> bool {
        self.runtime.runtime().can_block()
    }
    pub fn heap_bytes(&self) -> u64 {
        self.runtime.runtime().heap().ledger.used_bytes() as u64
    }

    /// The seed the heap's hash tables draw their seeds from.
    pub fn hash_seed(&self) -> u64 {
        self.runtime.runtime().heap().ledger.hash_seed()
    }

    /// Counts allocations and compilations that failed with an
    /// out-of-memory error because the heap cap or system allocator refused
    /// them. The count starts when the engine starts.
    pub fn out_of_memory_count(&self) -> u64 {
        self.runtime.runtime().vm.oom_count
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn eval(&mut self, source: &str, options: EvalOptions) -> Result<(), EngineError> {
        self.eval_detailed(source, options).map_err(|e| e.error)
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn eval_detailed(&mut self, source: &str, options: EvalOptions) -> Result<(), EvalFailure> {
        self.runtime
            .enter(|runtime| runtime.eval_source(source, options, |_, _| Ok(())))
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn eval_to_string(
        &mut self,
        source: &str,
        options: EvalOptions,
    ) -> Result<String, EngineError> {
        fn display<'s>(scope: &mut Scope<'s>, value: Handle<'s>) -> ScopedResult<String> {
            display_value(scope.engine_frame(), value).map_err(ScopedError)
        }
        let (mut read, mut out) = (Some(display), None);
        self.runtime
            .enter(|runtime| {
                runtime.eval_source(source, options, |ctx, value| {
                    jobs::read_settled(ctx, value, &mut read, &mut out, ReadBy::Engine)
                })
            })
            .map_err(|e| e.error)?;
        Ok(out.expect("the reader's result"))
    }

    pub(crate) fn eval_public<R>(
        &mut self,
        source: &str,
        options: EvalOptions,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
        by: ReadBy,
    ) -> Result<R, EngineError> {
        // The reader and its result stay in this frame, so the engine never
        // drops a host value.
        let (mut read, mut out) = (Some(read), None);
        self.runtime
            .enter(|runtime| {
                runtime.eval_source(source, options, |ctx, value| {
                    jobs::read_settled(ctx, value, &mut read, &mut out, by)
                })
            })
            .map_err(|failure| failure.error)?;
        Ok(out.expect("the reader's result"))
    }

    /// Runs a script or module that [`compile_script`] compiled and reads
    /// its result in a scope.
    pub(crate) fn execute_compiled<R>(
        &mut self,
        image: &ProgramImage,
        source: &SourceText,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
        by: ReadBy,
    ) -> Result<R, EngineError> {
        let (mut read, mut out) = (Some(read), None);
        self.runtime
            .enter(|runtime| {
                runtime.begin_eval()?;
                runtime.run_image(image, source, |ctx, value| {
                    jobs::read_settled(ctx, value, &mut read, &mut out, by)
                })
            })
            .map_err(|failure| failure.error)?;
        Ok(out.expect("the reader's result"))
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn execute_image(
        &mut self,
        image: &ProgramImage,
        source: Option<&SourceText>,
    ) -> Result<(), EngineError> {
        self.runtime.enter(|runtime| {
            runtime.begin_eval().map_err(|e| e.error)?;
            let realm = runtime.default_realm();
            let result = runtime.with_scope(realm, |ctx| {
                exec::execute_image(ctx, image, source, exec::Origin::Caller)
            });
            runtime.clear_kept_objects();
            result
                .map(|_| ())
                .map_err(|e| failure(runtime, e, EvalPhase::Runtime).error)
        })
    }

    pub fn run_jobs(&mut self) -> Result<(), EngineError> {
        self.run_jobs_detailed().map_err(|e| e.error)
    }

    /// Whether an `Atomics.waitAsync` can finish on its own without another agent.
    #[cfg(feature = "internal")]
    pub fn has_pending_async_deadlines(&self) -> bool {
        self.runtime
            .runtime()
            .async_waits
            .iter()
            .any(|pending| pending.wait.has_deadline())
    }

    /// Whether a module started by the host is still evaluating.
    #[cfg(feature = "internal")]
    pub fn has_pending_module_evaluations(&self) -> bool {
        self.runtime.runtime().modules.iter().any(|&id| {
            let record = self
                .runtime
                .runtime()
                .heap
                .modules
                .get(id)
                .expect("rooted module");
            record.waiting_host
                && !matches!(
                    record.status,
                    crate::vm::ModuleStatus::Evaluated | crate::vm::ModuleStatus::Error
                )
        })
    }

    pub fn run_jobs_detailed(&mut self) -> Result<(), EvalFailure> {
        self.runtime.enter(|runtime| {
            runtime.begin_eval()?;
            runtime.drive_jobs()
        })
    }

    /// One poll of a future awaiting `promise`, as `PromiseFuture` makes it.
    pub(crate) fn poll_promise<R, F>(
        &mut self,
        promise: &mut Persistent,
        waker: &Waker,
        read: &mut Option<F>,
        out: &mut Option<R>,
        by: ReadBy,
    ) -> Poll<Result<(), EngineError>>
    where
        F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
    {
        self.runtime.enter(|runtime| {
            if let Err(failure) = runtime.begin_eval() {
                return Poll::Ready(Err(failure.error));
            }
            let awaited = match runtime.adopt(promise) {
                Ok(awaited) => awaited,
                Err(error) => return Poll::Ready(Err(error)),
            };
            // The drains leave the awaited promise's rejection to the read.
            runtime.awaited = Some(awaited);
            let polled = runtime.poll_adopted(promise, waker, read, out, by);
            runtime.awaited = None;
            polled
        })
    }

    /// Collects garbage and leaves the finalization callbacks it queues for
    /// the next run of the jobs.
    #[cfg(any(test, feature = "internal"))]
    pub fn collect_garbage(&mut self) {
        self.runtime.enter(|runtime| runtime.collect());
    }

    /// Collects garbage as a call that ends at a checkpoint, so the
    /// finalization callbacks the collection queued run before it returns.
    pub(crate) fn collect_garbage_public(&mut self) -> Result<(), EngineError> {
        self.runtime
            .enter(|runtime| {
                runtime.collect();
                runtime.begin_eval()
            })
            .map_err(|failure| failure.error)
    }

    /// Keep rejected promises without handlers for the harness to check.
    #[cfg(feature = "internal")]
    pub fn track_promise_rejections(&mut self) {
        self.runtime.enter(|runtime| {
            runtime
                .unhandled_rejections
                .get_or_insert_with(Default::default);
        });
    }

    /// Checks for an unhandled rejection without running JavaScript to format it.
    #[cfg(feature = "internal")]
    pub fn has_unhandled_rejections(&self) -> bool {
        self.runtime
            .runtime()
            .unhandled_rejections
            .as_ref()
            .is_some_and(|pending| !pending.is_empty())
    }

    /// Report the first remaining rejection after the host has run its tasks.
    #[cfg(feature = "internal")]
    pub fn check_unhandled_rejections(&mut self) -> Result<(), EngineError> {
        self.scope(|ctx| {
            let Some(&id) = ctx
                .runtime
                .unhandled_rejections
                .as_ref()
                .and_then(|pending| pending.first())
            else {
                return Ok(());
            };
            let ObjectData::Promise(data) = &ctx.heap().object(id).data else {
                unreachable!();
            };
            let reason = ctx.root(data.result.expect("rejected promise"))?;
            Err(ctx.throw(reason))
        })
    }

    /// Sets the engine state of type `T` and drops any previous state. Host
    /// functions can access it through `ctx.state::<T>()` and
    /// `ctx.state_mut::<T>()`. The collector traces it at every collection.
    /// The state drops with the engine.
    pub fn set_state<T: HostData>(&mut self, state: T) {
        // The state comes in through this slot, and the state it replaces
        // leaves through the other, so a host value drops in this frame.
        let (mut state, mut replaced) = (Some(state), None);
        self.runtime.enter(|runtime| {
            if let Some(state) = state.take() {
                replaced = runtime.heap.state.set(state);
            }
        });
        drop((state, replaced));
    }

    /// Runs `run` in the default realm, as the host's own entry into the
    /// engine. It defines host functions and globals, and it can call into
    /// JS. A throw becomes an [`EngineError`], a host panic kept while it ran
    /// resumes here, and a standing interrupt request stops it as it does a
    /// script.
    #[cfg(feature = "internal")]
    pub fn scope<R>(
        &mut self,
        run: impl for<'s> FnOnce(&mut ExecCtx<'_, 's>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        let (mut run, mut out) = (Some(run), None);
        self.scope_entry(|runtime, realm| {
            runtime.with_scope(realm, |ctx| {
                let run = run.take().expect("a scope runs once");
                let ran = panics::host(|| run(ctx).map(|value| out = Some(value)));
                ctx.runtime.vm.interrupts.keep(ran)?
            })
        })?;
        Ok(out.expect("the scope's result"))
    }

    pub(crate) fn scope_public<R>(
        &mut self,
        run: impl for<'s> FnOnce(&mut Scope<'s>) -> ScopedResult<R>,
    ) -> Result<R, EngineError> {
        // The closure and its result stay in this frame, so the engine never
        // drops a host value.
        let (mut run, mut out) = (Some(run), None);
        self.scope_entry(|runtime, realm| {
            RootScope::new(runtime, realm)
                .run_scope(|scope| {
                    let run = run.take().expect("a scope runs once");
                    let ran = panics::host(|| run(scope).map(|value| out = Some(value)));
                    let interrupts = &mut scope.engine_frame().runtime.vm.interrupts;
                    let ran = interrupts.keep(ran).map_err(ScopedError)?;
                    scope.end(ran)
                })
                .map_err(|error| error.0)
        })?;
        Ok(out.expect("the scope's result"))
    }

    /// Runs engine code `run` in a scope, for example to register a
    /// function. This makes no host call of its own, so any panic here
    /// comes from the engine. Any host value it uses stays in a slot in the
    /// caller's frame.
    pub(crate) fn scope_engine(
        &mut self,
        run: impl for<'s> FnOnce(&mut Scope<'s>) -> ScopedResult<()>,
    ) -> Result<(), EngineError> {
        self.scope_entry(|runtime, realm| {
            RootScope::new(runtime, realm)
                .run_scope(|scope| {
                    let result = run(scope);
                    scope.end(result)
                })
                .map_err(|error| error.0)
        })
    }

    /// Runs `call` in a scope, then hands the value it returns to `read`
    /// once the jobs have run, as a script's result reaches its reader.
    pub(crate) fn call_public<R>(
        &mut self,
        call: impl for<'s> FnOnce(&mut Scope<'s>) -> ScopedResult<Handle<'s>>,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
    ) -> Result<R, EngineError> {
        let (mut call, mut read, mut out) = (Some(call), Some(read), None);
        self.scope_entry(|runtime, realm| {
            RootScope::new(runtime, realm)
                .run_scope(|scope| {
                    let call = call.take().expect("a call runs once");
                    let called = call(scope);
                    // The result stays rooted here while the jobs run.
                    let result = scope.end(called)?;
                    let result = scope.engine_frame().get(result);
                    let by = ReadBy::Engine;
                    jobs::read_settled(scope.engine_frame(), result, &mut read, &mut out, by)
                        .map_err(ScopedError)
                })
                .map_err(|error| error.0)
        })?;
        Ok(out.expect("the reader's result"))
    }

    fn scope_entry(
        &mut self,
        run: impl FnOnce(&mut Runtime, RealmId) -> JsResult<()>,
    ) -> Result<(), EngineError> {
        self.runtime.enter(|runtime| {
            runtime.begin_eval().map_err(|e| e.error)?;
            let realm = runtime.default_realm();
            let result = run(runtime, realm);
            runtime.clear_kept_objects();
            result.map_err(|e| failure(runtime, e, EvalPhase::Runtime).error)
        })
    }

    #[cfg(feature = "internal")]
    pub fn new_shared_bytes(len: usize) -> Arc<Vec<std::sync::atomic::AtomicU8>> {
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push(std::sync::atomic::AtomicU8::new(0));
        }
        Arc::new(buf)
    }
}

/// The engine runs this part of a call only through the gate.
impl Runtime {
    pub(super) fn eval_source<T>(
        &mut self,
        source: &str,
        options: EvalOptions,
        finish: impl FnOnce(&mut ExecCtx<'_, '_>, Value) -> JsResult<T>,
    ) -> Result<T, EvalFailure> {
        self.begin_eval()?;
        let (image, source) = self.compile_within_cap(source, &options)?;
        self.run_image(&image, &source, finish)
    }
    /// Compiles `source` as `options` say, within the room the heap cap
    /// leaves, after a collection if it needs more.
    pub(super) fn compile_within_cap(
        &mut self,
        source: &str,
        options: &EvalOptions,
    ) -> Result<(ProgramImage, SourceText), EvalFailure> {
        let mut parse = parse_options(self, options);
        if source.len() > parse.max_bytes {
            // Collect, as an allocation would, before the source fails to fit.
            self.collect_before_compile()?;
            parse = parse_options(self, options);
        }
        if source.len() > parse.max_bytes {
            self.vm.count_oom();
            return Err(eval_failure(
                EngineError::out_of_memory(),
                EvalPhase::Parse,
                None,
                None,
            ));
        }
        let source = SourceText::from_utf8(options.filename.clone(), source);
        let mut compiled = sandbolt_compiler::compile_source(&source, parse);
        if matches!(compiled, Err(CompileError::OutOfMemory)) {
            self.collect_before_compile()?;
            parse = parse_options(self, options);
            compiled = sandbolt_compiler::compile_source(&source, parse);
            if matches!(compiled, Err(CompileError::OutOfMemory)) {
                self.vm.count_oom();
            }
        }
        let image = compiled.map_err(|error| compile_failure(&source, error))?;
        Ok((image, source))
    }
    /// Collects to make room for a compile, unless the poll at the
    /// collection's end says stop.
    pub(super) fn collect_before_compile(&mut self) -> Result<(), EvalFailure> {
        self.collect();
        if self.vm.interrupts.stopping() {
            return Err(eval_failure(
                EngineError::interrupted(),
                EvalPhase::Parse,
                None,
                None,
            ));
        }
        Ok(())
    }
    /// Runs an image this runtime's compiler made, after `begin_eval`.
    pub(super) fn run_image<T>(
        &mut self,
        image: &ProgramImage,
        source: &SourceText,
        finish: impl FnOnce(&mut ExecCtx<'_, '_>, Value) -> JsResult<T>,
    ) -> Result<T, EvalFailure> {
        if !image.modules.is_empty() {
            self.refuse_held_module(&source.filename)?;
        }
        let realm = self.default_realm();
        let result = self.with_scope(realm, |ctx| {
            let value = exec::execute_image(ctx, image, Some(source), exec::Origin::Compiler)?;
            finish(ctx, value)
        });
        self.clear_kept_objects();
        let phase = if self.vm.resolution_failed {
            EvalPhase::Resolution
        } else {
            EvalPhase::Runtime
        };
        result.map_err(|e| failure(self, e, phase))
    }
    pub(super) fn begin_eval(&mut self) -> Result<(), EvalFailure> {
        self.vm.interrupts.start_run();
        self.vm.stop_frames.clear();
        self.vm.exception = None;
        self.vm.oom_thrown = false;
        self.vm.thrown_frames.clear();
        self.vm.resolution_failed = false;
        let realm = self.default_realm();
        self.with_scope(realm, |ctx| ctx.check_interrupt())
            .map_err(|e| failure(self, e, EvalPhase::Runtime))
    }
    /// Polls an adopted promise once. `poll_promise` marks it as awaited.
    pub(super) fn poll_adopted<R, F>(
        &mut self,
        promise: &Persistent,
        waker: &Waker,
        read: &mut Option<F>,
        out: &mut Option<R>,
        by: ReadBy,
    ) -> Poll<Result<(), EngineError>>
    where
        F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
    {
        enum Next {
            Again,
            Yield,
            Stuck,
            Wait,
        }
        loop {
            if let Err(failure) = self.drive_jobs() {
                return Poll::Ready(Err(failure.error));
            }
            if let Poll::Ready(result) = self.read_promise(promise, read, out, by) {
                // Jobs the reader queued run as the call ends.
                return Poll::Ready(result.end_call(self));
            }
            let waits = self.has_pending_async_waits();
            let settlements = self.adapters.settlements();
            // The waker is the host's, and so is its code.
            let cloned = panics::host(|| waker.clone());
            let Ok(cloned) = self.vm.interrupts.keep(cloned) else {
                return Poll::Ready(Err(EngineError::interrupted()));
            };
            let mut stored = Some(cloned);
            // The resolvers' lock, held only to look and to swap wakers.
            let next = {
                let mut shared = settlements.lock().unwrap();
                if shared.has_pending() {
                    Next::Again
                } else if waits {
                    Next::Yield
                } else if shared.live() == 0 {
                    Next::Stuck
                } else {
                    stored = shared.wait(stored.take().unwrap());
                    Next::Wait
                }
            };
            // An old waker drops here, outside the lock.
            let dropped = panics::host(|| drop(stored));
            if self.vm.interrupts.keep(dropped).is_err() {
                return Poll::Ready(Err(EngineError::interrupted()));
            }
            let woken = match next {
                Next::Again => continue,
                // `Atomics.waitAsync` waits settle only when polled.
                Next::Yield => panics::host(|| waker.wake_by_ref()),
                Next::Stuck => {
                    return Poll::Ready(Err(EngineError::Failed(
                        "the promise can't settle: no job, resolver or wait is left".into(),
                    )));
                }
                // A stop requested before the waker was stored found
                // nothing to wake, so this looks for one after.
                Next::Wait if self.vm.interrupts.requested() => {
                    panics::host(|| waker.wake_by_ref())
                }
                Next::Wait => Ok(()),
            };
            if self.vm.interrupts.keep(woken).is_err() {
                return Poll::Ready(Err(EngineError::interrupted()));
            }
            return Poll::Pending;
        }
    }
    /// Returns the promise's ID. If the value isn't a promise, replaces it
    /// with the promise `await` would create for it. A job handles adoption
    /// of a thenable.
    pub(super) fn adopt(&mut self, promise: &mut Persistent) -> Result<ObjId, EngineError> {
        let realm = self.default_realm();
        let adopted = RootScope::new(self, realm).run_scope(|scope| {
            let value = crate::embed::load_persistent(scope.engine_frame(), promise);
            let value = value.map_err(ScopedError)?;
            let id = scope.engine_frame().get(value).as_object();
            if let Some(id) = id
                && matches!(
                    scope.engine_frame().heap().object(id).data,
                    ObjectData::Promise(_)
                )
            {
                return Ok::<_, ScopedError>((id, None));
            }
            let ctx = scope.engine_frame();
            let constructor = ctx
                .intrinsic(crate::builtins::family::PROMISE_CTOR)
                .map_err(ScopedError)?;
            let constructor = ctx.root(Value::object(constructor)).map_err(ScopedError)?;
            let made =
                crate::builtins::promise_json_extras::promise_resolve(ctx, constructor, value);
            let made = made.map_err(ScopedError)?;
            let id = scope.engine_frame().object_id(made).map_err(ScopedError)?;
            Ok((id, Some(scope.persist(made)?)))
        });
        match adopted {
            Ok((id, made)) => {
                if let Some(made) = made {
                    *promise = made;
                }
                Ok(id)
            }
            Err(error) => Err(failure(self, error.0, EvalPhase::Runtime).error),
        }
    }
    /// Passes a fulfilled promise's value to `read`. For a rejected
    /// promise, returns the same error as throwing the rejection reason.
    pub(super) fn read_promise<R, F>(
        &mut self,
        promise: &Persistent,
        read: &mut Option<F>,
        out: &mut Option<R>,
        by: ReadBy,
    ) -> Poll<Result<(), EngineError>>
    where
        F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
    {
        enum Found {
            Pending,
            Fulfilled,
            Rejected(Value),
        }
        let realm = self.default_realm();
        let found = RootScope::new(self, realm).run_scope(|scope| {
            let value = crate::embed::load_persistent(scope.engine_frame(), promise);
            let value = value.map_err(ScopedError)?;
            let id = scope
                .engine_frame()
                .get(value)
                .as_object()
                .expect("an adopted promise");
            let settled = match &scope.engine_frame().heap().object(id).data {
                ObjectData::Promise(data) => data.result.map(|result| (result, data.rejected)),
                _ => unreachable!("an adopted promise"),
            };
            match settled {
                None => Ok(Found::Pending),
                // The host takes the rejection, so it's handled. The
                // promise, rooted by `promise`, keeps the reason alive.
                Some((reason, true)) => {
                    crate::builtins::promise_json_extras::mark_handled(
                        scope.engine_frame().runtime,
                        id,
                    );
                    Ok(Found::Rejected(reason))
                }
                Some((result, false)) => {
                    let result = scope.engine_frame().root(result).map_err(ScopedError)?;
                    let read = read.take().expect("a promise read once");
                    let run = || read(scope, result).map(|value| *out = Some(value));
                    let read = match by {
                        ReadBy::Host => {
                            let read = panics::host(run);
                            let interrupts = &mut scope.engine_frame().runtime.vm.interrupts;
                            interrupts.keep(read).map_err(ScopedError)?
                        }
                        ReadBy::Engine => run(),
                    };
                    scope.end(read).map(|()| Found::Fulfilled)
                }
            }
        });
        self.clear_kept_objects();
        match found {
            Ok(Found::Pending) => Poll::Pending,
            Ok(Found::Fulfilled) => Poll::Ready(Ok(())),
            Ok(Found::Rejected(reason)) => {
                self.vm.exception = Some(reason);
                self.vm.oom_thrown = false;
                let error = failure(self, Abrupt::Thrown, EvalPhase::Runtime);
                Poll::Ready(Err(error.error))
            }
            Err(error) => {
                let error = failure(self, error.0, EvalPhase::Runtime);
                Poll::Ready(Err(error.error))
            }
        }
    }
}

impl<'s> ExecCtx<'_, 's> {
    /// Exposes the current realm's `%AbstractModuleSource%` on a host object.
    #[cfg(any(test, feature = "internal"))]
    pub fn define_abstract_module_source(&mut self, target: Handle<'s>) -> JsResult<()> {
        let target = self.object_id(target)?;
        crate::builtins::family::define_lazy_property(
            self,
            target,
            "AbstractModuleSource",
            crate::builtins::family::MODULE_SOURCE_CTOR,
            crate::shape::PropFlags::WRITABLE | crate::shape::PropFlags::CONFIGURABLE,
        )
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn create_realm_with_builtins(&mut self) -> JsResult<RealmId> {
        let realm = self
            .runtime
            .create_realm_for_builtins()
            .map_err(|_| self.throw_oom())?;
        let setup = self.runtime.install_builtins(realm);
        if let Err(error) = setup {
            let oom = self.is_oom();
            self.runtime.unroot_realm(realm);
            if oom {
                return Err(self.rethrow_oom());
            }
            return Err(error);
        }
        Ok(realm)
    }

    /// The realm of the caller of the current host function.
    #[cfg(feature = "internal")]
    pub fn host_caller_realm(&self) -> RealmId {
        self.runtime
            .vm
            .frames
            .last()
            .map_or(self.realm, |frame| frame.caller_realm)
    }

    /// The realm used when this callable is entered.
    #[cfg(feature = "internal")]
    pub fn host_function_realm(&self, value: Handle<'s>) -> Option<RealmId> {
        let id = self.get(value).as_object()?;
        crate::ops::call::function_realm(self.heap(), id)
    }

    /// Stops rooting a realm that the host created. Live values still keep it alive.
    #[cfg(feature = "internal")]
    pub fn unroot_host_realm(&mut self, realm: RealmId) {
        self.runtime.unroot_realm(realm);
    }

    pub fn with_realm<R>(
        &mut self,
        realm: RealmId,
        run: impl for<'a> FnOnce(&mut ExecCtx<'_, 'a>) -> R,
    ) -> R {
        self.runtime.with_scope(realm, run)
    }

    #[cfg(feature = "internal")]
    pub fn set_is_html_dda(&mut self, object: Handle<'s>) -> JsResult<()> {
        let id = self.object_id(object)?;
        self.runtime.heap.objects.write(id).unwrap().flags |= ObjectFlags::IS_HTML_DDA;
        Ok(())
    }

    #[cfg(feature = "internal")]
    pub fn release_persistent(&mut self, root: Persistent) -> Option<Value> {
        self.runtime.release_persistent(root)
    }
}

#[cfg(any(test, feature = "internal"))]
pub fn eval_script(
    ctx: &mut ExecCtx<'_, '_>,
    source: &str,
    options: EvalOptions,
) -> JsResult<Value> {
    let mut parse = parse_options(ctx.runtime, &options);
    within_budget(ctx, &mut parse, |_, parse| {
        Ok((source.len() <= parse.max_bytes).then_some(()))
    })?;
    let source = SourceText::from_utf8(options.filename, source);
    eval_text(ctx, &source, parse)
}

#[cfg(any(test, feature = "internal"))]
pub(crate) fn eval_text(
    ctx: &mut ExecCtx<'_, '_>,
    source: &SourceText,
    parse: ParseOptions,
) -> JsResult<Value> {
    ctx.check_interrupt()?;
    let image = compile_text(ctx, source, parse)?;
    exec::execute_image(ctx, &image, Some(source), exec::Origin::Compiler)
}

pub(crate) fn compile_text(
    ctx: &mut ExecCtx<'_, '_>,
    source: &SourceText,
    mut parse: ParseOptions,
) -> JsResult<ProgramImage> {
    within_budget(
        ctx,
        &mut parse,
        |ctx, parse| match sandbolt_compiler::compile_source(source, *parse) {
            Ok(image) => Ok(Some(image)),
            Err(CompileError::OutOfMemory) => Ok(None),
            Err(error) => Err(throw_compile_error(ctx, source, error)),
        },
    )
}

/// Runs `step` with a budget of `parse.max_bytes` (the free heap space when
/// the options were set). If `step` runs out of space it returns `None`,
/// and the engine collects garbage as it would for a failed allocation. If
/// the collection frees any space, the budget grows by that amount and
/// `step` runs once more. Throws the out-of-memory error if the collection
/// frees nothing or the retry runs out of space.
pub(crate) fn within_budget<'p, T>(
    ctx: &mut ExecCtx<'_, '_>,
    parse: &mut ParseOptions<'p>,
    mut step: impl FnMut(&mut ExecCtx<'_, '_>, &ParseOptions<'p>) -> JsResult<Option<T>>,
) -> JsResult<T> {
    if let Some(done) = step(ctx, parse)? {
        return Ok(done);
    }
    let used = ctx.heap().ledger.used_bytes();
    ctx.collect_or_stop()?;
    let freed = used.saturating_sub(ctx.heap().ledger.used_bytes());
    if freed > 0 {
        parse.max_bytes = parse.max_bytes.saturating_add(freed);
        if let Some(done) = step(ctx, parse)? {
            return Ok(done);
        }
    }
    Err(ctx.throw_oom())
}

pub(crate) fn throw_compile_error(
    ctx: &mut ExecCtx<'_, '_>,
    source: &SourceText,
    error: CompileError,
) -> Abrupt {
    match error {
        CompileError::Syntax { message, line, col } => {
            exec::stack::throw_syntax_error(ctx, &message, &source.filename, line, col)
        }
        CompileError::OutOfMemory => ctx.throw_oom(),
        CompileError::StackOverflow => ctx.stack_overflow(),
        #[allow(unreachable_patterns)]
        other => ctx.throw_error(ErrorKind::Internal, &format!("{other:?}")),
    }
}

/// The default budget for compiling without an engine. It matches the heap
/// size of a default engine. The host can override it.
pub(crate) const COMPILE_BYTES: usize = EngineLimits::DEFAULT_HEAP_BYTES;

/// Compiles a script or module independently of any engine. The parser uses
/// the default engine's depth limit. The parser and compiler count the
/// source and their output against `max_bytes` just as an engine counts
/// them against its free heap space. Each engine that loads the image
/// charges it to its own heap.
pub(crate) fn compile_script(
    source: &str,
    options: &EvalOptions,
    max_bytes: usize,
) -> Result<(ProgramImage, SourceText), EngineError> {
    // Text past the budget fails before the compiler copies it.
    if source.len() > max_bytes {
        return Err(EngineError::out_of_memory());
    }
    let parse = ParseOptions::default()
        .with_goal(if options.module {
            ParseGoal::Module
        } else {
            ParseGoal::Script
        })
        .with_strict(options.strict)
        .with_annex_b(options.annex_b)
        .with_max_depth((EngineLimits::default().stack_bytes / 1024).clamp(1, 512))
        .with_max_bytes(max_bytes);
    let source = SourceText::from_utf8(options.filename.clone(), source);
    match sandbolt_compiler::compile_source(&source, parse) {
        Ok(image) => Ok((image, source)),
        Err(error) => Err(compile_failure(&source, error).error),
    }
}

pub(crate) fn parse_options(runtime: &Runtime, options: &EvalOptions) -> ParseOptions<'static> {
    ParseOptions::default()
        .with_goal(if options.module {
            ParseGoal::Module
        } else {
            ParseGoal::Script
        })
        .with_strict(options.strict)
        .with_annex_b(options.annex_b)
        .with_max_depth((runtime.vm.limits.stack_bytes / 1024).clamp(1, 512))
        .with_max_bytes(
            runtime
                .heap()
                .ledger
                .limit_bytes()
                .saturating_sub(runtime.heap().ledger.used_bytes()),
        )
        .with_native_stack(runtime.vm.native_room())
        .with_hash_seed(runtime.heap().ledger.table_seed())
}

fn compile_failure(source: &SourceText, error: CompileError) -> EvalFailure {
    let (error, kind, name) = match error {
        CompileError::Syntax { message, line, col } => (
            EngineError::Thrown(Exception {
                name: "SyntaxError".into(),
                message,
                frames: vec![Frame {
                    file: exec::host_name(&source.filename),
                    function: String::new(),
                    line,
                    column: col,
                }],
            }),
            Some(ErrorKind::Syntax),
            Some("SyntaxError".into()),
        ),
        CompileError::OutOfMemory => (EngineError::out_of_memory(), None, None),
        CompileError::StackOverflow => (
            EngineError::StackOverflow { frames: Vec::new() },
            Some(ErrorKind::Range),
            Some("RangeError".into()),
        ),
        #[allow(unreachable_patterns)]
        other => (EngineError::Failed(format!("{other:?}")), None, None),
    };
    eval_failure(error, EvalPhase::Parse, kind, name)
}

fn eval_failure(
    error: EngineError,
    phase: EvalPhase,
    error_kind: Option<ErrorKind>,
    error_name: Option<String>,
) -> EvalFailure {
    EvalFailure {
        error,
        phase,
        error_kind,
        error_name,
    }
}

fn failure(runtime: &mut Runtime, error: Abrupt, phase: EvalPhase) -> EvalFailure {
    if error == Abrupt::Interrupted {
        // The host call's entry point reports the stop with its frames.
        return eval_failure(EngineError::interrupted(), phase, None, None);
    }
    if runtime.is_oom() {
        runtime.vm.exception = None;
        runtime.vm.oom_thrown = false;
        let mut frames = exec::take_thrown_frames(runtime);
        frames.truncate(crate::LIMIT_FRAMES);
        return eval_failure(
            EngineError::OutOfMemory { frames },
            phase,
            Some(ErrorKind::Internal),
            Some("InternalError".into()),
        );
    }
    let value = runtime.pending_exception().unwrap_or(Value::UNDEFINED);
    // A realm's own stack error reaches the host as the limit, rather than
    // as a RangeError a script could have thrown itself.
    let overflow = runtime.heap.emergency_kind(value) == Some(ErrorKind::Range);
    let mut frames = exec::take_thrown_frames(runtime);
    let result = runtime.with_scope(runtime.default_realm(), |ctx| {
        let handle = ctx.root(value)?;
        // The limit keeps where the stack ran out, which the error saved with
        // as many frames as the engine reports, whatever
        // `Error.stackTraceLimit` says.
        if overflow {
            if let Some(saved) = exec::saved_frames(ctx, value) {
                frames = saved;
            }
            frames.truncate(crate::LIMIT_FRAMES);
            return Ok(None);
        }
        // An error keeps the frames its capture saved, even none, as when
        // `Error.stackTraceLimit` is 0.
        if let Some(saved) = exec::saved_frames(ctx, value) {
            frames = saved;
        }
        let kind = value
            .as_object()
            .and_then(|id| match &ctx.heap().object(id).data {
                ObjectData::Error(error) => Some(error.kind),
                _ => None,
            });
        let name = if value.as_object().is_some() {
            let key = crate::atom::PropKey::atom(crate::atom::Atom::NAME);
            match property::get_property(ctx, handle, key) {
                Ok(value) => match value.decode() {
                    ValueKind::String(id) => Some(exec::utf16_lossy(ctx.heap(), id)),
                    _ => None,
                },
                Err(Abrupt::Interrupted) => return Err(Abrupt::Interrupted),
                Err(Abrupt::Thrown) => None,
            }
        } else {
            None
        };
        let (error_name, message) = if let Some(kind) = kind {
            let value = property::get_property(
                ctx,
                handle,
                crate::atom::PropKey::atom(crate::atom::Atom::MESSAGE),
            )?;
            let text = if value == Value::UNDEFINED {
                String::new()
            } else {
                let value = ctx.root(value)?;
                display_value(ctx, value)?
            };
            (name.clone().unwrap_or_else(|| kind.name().into()), text)
        } else {
            (String::new(), display_exception(ctx, handle)?)
        };
        let exception = Exception {
            name: error_name,
            message,
            frames: Vec::new(),
        };
        let class = if let Some(kind) = kind {
            Some(kind.name().into())
        } else if value.as_object().is_some() {
            let key = crate::atom::Atom::get("constructor");
            match property::get_property(ctx, handle, key) {
                Ok(constructor) if constructor.as_object().is_some() => {
                    let constructor = ctx.root(constructor)?;
                    match property::get_property(ctx, constructor, crate::atom::Atom::get("name")) {
                        Ok(value) => match value.decode() {
                            ValueKind::String(id) => Some(exec::utf16_lossy(ctx.heap(), id)),
                            _ => name,
                        },
                        Err(Abrupt::Interrupted) => return Err(Abrupt::Interrupted),
                        Err(Abrupt::Thrown) => name,
                    }
                }
                Err(Abrupt::Interrupted) => return Err(Abrupt::Interrupted),
                _ => name,
            }
        } else {
            None
        };
        Ok(Some((exception, kind, class)))
    });
    runtime.vm.exception = None;
    runtime.vm.oom_thrown = false;
    match result {
        Ok(None) => eval_failure(
            EngineError::StackOverflow { frames },
            phase,
            Some(ErrorKind::Range),
            Some("RangeError".into()),
        ),
        Ok(Some((exception, kind, name))) => eval_failure(
            EngineError::Thrown(Exception {
                frames,
                ..exception
            }),
            phase,
            kind,
            name,
        ),
        Err(Abrupt::Interrupted) => eval_failure(EngineError::interrupted(), phase, None, None),
        Err(Abrupt::Thrown) => eval_failure(
            EngineError::Thrown(Exception {
                name: String::new(),
                message: "JavaScript exception".into(),
                frames,
            }),
            phase,
            None,
            None,
        ),
    }
}

fn display_exception<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<String> {
    if ctx.get(value).as_object().is_none() {
        return display_value(ctx, value);
    }
    let fallback = match display_value(ctx, value) {
        Ok(text) if !text.starts_with("[object ") => return Ok(text),
        Ok(text) => Some(text),
        Err(Abrupt::Interrupted) => return Err(Abrupt::Interrupted),
        Err(Abrupt::Thrown) => {
            ctx.take_exception();
            None
        }
    };
    let this = ctx.root(Value::UNDEFINED)?;
    let args = ctx.args(&[value])?;
    let id = crate::NativeFnId(crate::builtins::PROMISE_JSON_EXTRAS_BASE + 0x81);
    match crate::builtins::promise_json_extras::dispatch(id, ctx, this, args) {
        Ok(value) => Ok(match value.decode() {
            ValueKind::String(id) => exec::utf16_lossy(ctx.heap(), id),
            _ => fallback.unwrap_or_else(|| "JavaScript exception".into()),
        }),
        Err(Abrupt::Interrupted) => Err(Abrupt::Interrupted),
        Err(Abrupt::Thrown) => {
            ctx.take_exception();
            Ok(fallback.unwrap_or_else(|| "JavaScript exception".into()))
        }
    }
}

pub(crate) fn display_value<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<String> {
    let value = convert::to_string(ctx, value)?;
    let ValueKind::String(id) = ctx.get(value).decode() else {
        unreachable!()
    };
    Ok(exec::utf16_lossy(ctx.heap(), id))
}
