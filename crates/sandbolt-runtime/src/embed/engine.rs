use std::sync::Arc;

use crate::api;
use crate::host::HostData;
use crate::{EngineError, EngineLimits};

use super::{Clock, ConsoleLevel, JsResult, Scope};
#[cfg(feature = "_intl")]
use crate::LocaleError;
use crate::api::{InterruptHandle, TimeZoneError};
use crate::embed::ModuleLoader;

/// An embedded JavaScript engine. You can move an engine to another thread
/// between calls. Use its [`InterruptHandle`] to stop it from another
/// thread.
///
/// A panic inside the engine is a bug in Sandbolt. It poisons the engine
/// and the call returns [`EngineError::Internal`] with the panic message.
/// If a fallible [`Scope`] method encounters the panic, it returns an
/// interrupted error to the calling host code.
///
/// All later calls return the same internal error without running anything.
/// Setters have no effect, so the engine retains its state, clock, and
/// callbacks. The only remaining guarantee is that you can drop it.
///
/// A panic in host code resumes in the host with its original payload. The
/// engine stays usable unless it also panicked during the same call.
pub struct Engine(pub(crate) api::JsEngine);

impl Engine {
    /// Starts an engine with a 64 MiB heap, a 1 MiB stack budget, and the
    /// system clock. Use [`Self::builder`] for other settings. On
    /// wasm32-unknown-unknown this call fails because there is no system
    /// clock. Supply a clock through the builder instead.
    pub fn new() -> Result<Self, EngineError> {
        Self::builder().build()
    }

    /// Returns a builder with the defaults of [`Self::new`].
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::builder()
    ///     .heap_limit(16 << 20)
    ///     .stack_limit(256 << 10)
    ///     .random_seed(42)
    ///     .time_zone("UTC")
    ///     .build()
    ///     .unwrap();
    /// assert_eq!(engine.heap_limit(), 16 << 20);
    /// assert_eq!(engine.eval::<f64>("new Date(0).getHours()"), Ok(0.0));
    /// ```
    pub fn builder() -> EngineBuilder {
        EngineBuilder::default()
    }

    /// Applies promise settlements from [`PromiseResolver`]s on other
    /// threads and delivers `Atomics.waitAsync` results. Runs jobs until
    /// the queue is empty, including jobs from earlier calls and any new
    /// jobs queued in the process.
    ///
    /// Unless you disable [`EngineBuilder::auto_jobs`], each call already
    /// runs the jobs it queues. Use this method to deliver work that
    /// finished between calls.
    ///
    /// [`PromiseResolver`]: crate::embed::PromiseResolver
    pub fn run_jobs(&mut self) -> Result<(), EngineError> {
        self.0.run_jobs()
    }

    /// Returns whether any `Atomics.waitAsync` results still need to be
    /// queued. Keep polling [`Self::run_jobs`] to deliver notifications and
    /// timeouts.
    pub fn has_pending_async_waits(&self) -> bool {
        self.0.runtime().has_pending_async_waits()
    }

    /// Enters the default realm to create or work with JavaScript values.
    pub fn scope<R>(
        &mut self,
        run: impl for<'s> FnOnce(&mut Scope<'s>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        self.0.scope_public(run)
    }

    /// Returns a handle that can stop this engine from any thread.
    pub fn interrupt_handle(&mut self) -> InterruptHandle {
        self.0.interrupt_handle()
    }

    /// Clears a pending stop request and disarms all older handles.
    pub fn clear_interrupt(&mut self) {
        self.0.clear_interrupt();
    }

    /// Sets a deadline relative to the current time on the engine's clock.
    /// Once `after` elapses, the script stops without running `catch` or
    /// `finally`, just as it would on an interrupt. The call returns
    /// [`EngineError::DeadlineExceeded`]. Later calls return the same error
    /// until you set another deadline or call [`Self::clear_deadline`].
    ///
    /// The engine checks the deadline when it polls for interrupts, so it
    /// needs no extra thread. Calls that block on a promise also poll while
    /// waiting. This includes a module's top-level await.
    ///
    /// A zero deadline expires before the next call. A positive deadline
    /// never expires if the clock stands still, as
    /// [`FixedClock`](super::FixedClock) does.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use sandbolt_runtime::embed::{Engine, EngineError};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.set_deadline(Duration::from_millis(20));
    /// let looped = engine.run("for (;;) {}");
    /// assert!(matches!(looped, Err(EngineError::DeadlineExceeded { .. })));
    /// engine.clear_deadline();
    /// assert_eq!(engine.eval_to_string("1 + 1").unwrap(), "2");
    /// ```
    pub fn set_deadline(&mut self, after: std::time::Duration) {
        self.0.set_deadline(after);
    }

    /// Removes the deadline for subsequent calls.
    pub fn clear_deadline(&mut self) {
        self.0.clear_deadline();
    }

    /// Sets the interrupt handler and replaces any previous handler.
    /// Returning `true` stops execution. The engine polls the handler every
    /// thousand backward jumps or calls, after each garbage collection, and
    /// during long built-ins. It also polls every 10 ms during
    /// `Atomics.wait` or a synchronous wait for a promise, including a
    /// module's top-level await.
    ///
    /// The handler runs on the JavaScript thread. If a host function
    /// blocks, polling resumes only when it returns. A panic in the handler
    /// stops the script and resumes in the host.
    ///
    /// ```
    /// use std::time::{Duration, Instant};
    ///
    /// use sandbolt_runtime::embed::{Engine, EngineError};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let until = Instant::now() + Duration::from_millis(20);
    /// engine.set_interrupt_handler(move || Instant::now() >= until);
    /// assert!(matches!(engine.run("for (;;) {}"), Err(EngineError::Interrupted { .. })));
    /// engine.clear_interrupt_handler();
    /// assert_eq!(engine.eval::<f64>("1 + 1"), Ok(2.0));
    /// ```
    pub fn set_interrupt_handler(&mut self, handler: impl FnMut() -> bool + Send + 'static) {
        self.0.set_interrupt_handler(Some(Box::new(handler)));
    }

    /// Removes the handler set by [`Self::set_interrupt_handler`].
    pub fn clear_interrupt_handler(&mut self) {
        self.0.set_interrupt_handler(None);
    }

    /// Replaces the loader set by [`EngineBuilder::module_loader`] without
    /// affecting modules already in the engine. The new loader resolves
    /// each subsequent import but loads only modules the engine doesn't
    /// already have.
    pub fn set_module_loader(&mut self, loader: impl ModuleLoader) {
        self.0.set_module_loader(Arc::new(loader));
    }

    /// Sets whether JavaScript can block this thread with `Atomics.wait`.
    /// On wasm32-unknown-unknown without threads this stays disabled
    /// because no other thread can wake it.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.0.set_can_block(can_block);
    }

    /// Reports whether JavaScript may block this thread with `Atomics.wait`.
    pub fn can_block(&self) -> bool {
        self.0.can_block()
    }

    /// Returns current heap usage in bytes.
    pub fn heap_used(&self) -> usize {
        self.0.heap_bytes() as usize
    }

    /// Returns the heap cap in bytes.
    pub fn heap_limit(&self) -> usize {
        self.0.runtime().vm.limits.heap_bytes
    }

    /// Returns the hash seed set by [`EngineBuilder::hash_seed`] or chosen
    /// at startup. To replay a run with the same table layouts, record the
    /// seed and pass it back to that method. Keep it secret like a
    /// `Math.random` seed because a script that knows the hash seed can
    /// choose keys that collide.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let engine = Engine::builder().hash_seed(7).build().unwrap();
    /// assert_eq!(engine.hash_seed(), 7);
    /// let replay = Engine::builder().hash_seed(engine.hash_seed()).build().unwrap();
    /// assert_eq!(replay.hash_seed(), 7);
    /// ```
    pub fn hash_seed(&self) -> u64 {
        self.0.hash_seed()
    }

    /// Counts out-of-memory errors since engine startup. Compare the count
    /// before and after a call to see if the call ran out of memory.
    ///
    /// Each allocation, large request, or compilation refused by the heap
    /// cap or system allocator counts once if it results in an "out of
    /// memory" error or [`EngineError::OutOfMemory`]. Catching the error
    /// doesn't prevent it from counting. Rethrowing it doesn't increment
    /// the count.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::builder().catchable_out_of_memory(true).build().unwrap();
    /// let before = engine.out_of_memory_count();
    /// let script = "try { new ArrayBuffer(1e9); } catch { 'caught' }";
    /// assert_eq!(engine.eval_to_string(script).unwrap(), "caught");
    /// assert_eq!(engine.out_of_memory_count(), before + 1);
    /// ```
    pub fn out_of_memory_count(&self) -> u64 {
        self.0.out_of_memory_count()
    }

    /// Collects unreachable objects and runs their Rust finalizers. The
    /// engine queues `FinalizationRegistry` callbacks as jobs and runs them
    /// before returning unless you disable [`EngineBuilder::auto_jobs`]. An
    /// exception from a callback becomes the call's error.
    pub fn collect_garbage(&mut self) -> Result<(), EngineError> {
        self.0.collect_garbage_public()
    }

    /// Overrides the default time zone for Date and Temporal in every realm.
    /// Accepts an IANA identifier or a signed `±HH:MM` offset. An error leaves
    /// the previous setting in place.
    pub fn set_time_zone(&mut self, zone: &str) -> Result<(), TimeZoneError> {
        self.0.set_time_zone(zone)
    }

    /// Restores the platform's default time zone.
    pub fn clear_time_zone(&mut self) {
        self.0.clear_time_zone();
    }

    /// Replaces the system clock or the clock set by
    /// [`EngineBuilder::clock`]. The engine uses monotonic time for
    /// `performance.now` and timeouts. This time continues from the last
    /// reading without consulting the old clock because that clock may be
    /// broken. Time elapsed on the old clock since that reading doesn't
    /// count, so pending `Atomics.waitAsync` timeouts wait that much
    /// longer.
    ///
    /// Use [`Self::set_time_zone`] to set the time zone. The engine reads
    /// the clock on the JavaScript thread as often as scripts request the
    /// time. A panic in the clock stops the script and resumes in the host.
    ///
    /// ```
    /// use std::time::{Duration, SystemTime, UNIX_EPOCH};
    ///
    /// use sandbolt_runtime::embed::{Clock, Engine, SystemClock};
    ///
    /// struct Stopped(SystemTime);
    /// impl Clock for Stopped {
    ///     fn system_time(&mut self) -> SystemTime {
    ///         self.0
    ///     }
    ///     fn monotonic(&mut self) -> Duration {
    ///         Duration::ZERO
    ///     }
    /// }
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.set_clock(Stopped(UNIX_EPOCH + Duration::from_secs(1_700_000_000)));
    /// let iso = engine.eval_to_string("new Date().toISOString()");
    /// assert_eq!(iso.unwrap(), "2023-11-14T22:13:20.000Z");
    /// engine.set_clock(SystemClock);
    /// ```
    pub fn set_clock(&mut self, clock: impl Clock) {
        self.0.set_clock(Some(Box::new(clock)));
    }

    /// Seeds the engine's `Math.random` generator as
    /// [`EngineBuilder::random_seed`] does. This replaces the previous
    /// generator or seed. To repeat the sequence when reusing an engine,
    /// reseed it before each run.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let mut draw = |engine: &mut Engine| {
    ///     engine.set_random_seed(42);
    ///     engine.eval_to_string("Math.random()").unwrap()
    /// };
    /// assert_eq!(draw(&mut engine), draw(&mut engine));
    /// ```
    pub fn set_random_seed(&mut self, seed: u64) {
        self.0.set_random_source(None);
        self.0.seed_random(seed);
    }

    /// Sets the generator for `Math.random` as [`EngineBuilder::random`]
    /// does. This replaces the previous generator or seed.
    pub fn set_random(&mut self, source: impl FnMut() -> u64 + Send + 'static) {
        self.0.set_random_source(Some(Box::new(source)));
    }

    /// Sets the locale used by new Intl objects. An invalid tag leaves the previous setting in place.
    #[cfg(feature = "_intl")]
    pub fn set_locale(&mut self, locale: &str) -> Result<(), LocaleError> {
        self.0.set_locale(locale)
    }

    /// Restores the platform's default locale.
    #[cfg(feature = "_intl")]
    pub fn clear_locale(&mut self) {
        self.0.clear_locale();
    }

    /// Replaces the engine's Rust state.
    pub fn set_state<T: HostData>(&mut self, state: T) {
        self.0.set_state(state);
    }
}

/// The initial settings for an [`Engine`]. Use [`Engine::builder`] to
/// configure them. Settings the engine reads at startup, such as the
/// initial clock, can only be set here.
#[must_use]
#[derive(Default)]
pub struct EngineBuilder {
    limits: EngineLimits,
    native_stack: Option<usize>,
    clock: Option<Box<dyn Clock>>,
    random: Option<Random>,
    hash_seed: Option<u64>,
    catchable_out_of_memory: bool,
    time_zone: Option<String>,
    #[cfg(feature = "_intl")]
    locale: Option<String>,
    console: Option<super::console::ConsoleSink>,
    module_loader: Option<Arc<dyn ModuleLoader>>,
    manual_jobs: bool,
    quiet_rejections: bool,
}

/// Where `Math.random` draws from.
enum Random {
    Seed(u64),
    Source(Box<dyn FnMut() -> u64 + Send>),
}

impl std::fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("heap_limit", &self.limits.heap_bytes)
            .field("stack_limit", &self.limits.stack_bytes)
            .field("native_stack_limit", &self.native_stack)
            .field("time_zone", &self.time_zone)
            .finish_non_exhaustive()
    }
}

impl EngineBuilder {
    /// Caps heap usage in bytes. The default is 64 MiB. Strings, objects,
    /// compiled code, buffers, and host charges all count. Unless you enable
    /// [`Self::catchable_out_of_memory`], running out of memory ends the
    /// call with [`EngineError::OutOfMemory`] without running `catch` or
    /// `finally`.
    pub fn heap_limit(mut self, bytes: usize) -> Self {
        self.limits.heap_bytes = bytes;
        self
    }

    /// Caps the stack used by calls and RegExp backtracking. The default is
    /// 1 MiB. A script that exceeds the limit gets a RangeError.
    pub fn stack_limit(mut self, bytes: usize) -> Self {
        self.limits.stack_bytes = bytes;
        self
    }

    /// Lets scripts catch `InternalError: out of memory` instead of ending
    /// the call with [`EngineError::OutOfMemory`]. Scripts can then
    /// recover. The host can still detect the error through
    /// [`Engine::out_of_memory_count`].
    pub fn catchable_out_of_memory(mut self, catchable: bool) -> Self {
        self.catchable_out_of_memory = catchable;
        self
    }

    /// Caps how much native stack the engine's recursive calls can use
    /// below the host's call. The default is 768 KiB (576 KiB on wasm with
    /// debug assertions enabled).
    ///
    /// Built-ins use the native stack to call back into JavaScript.
    /// Examples include getters and array callbacks. A callback that
    /// exceeds the limit throws a RangeError instead of overflowing the
    /// thread's stack.
    ///
    /// The engine also uses the native stack to parse and compile nested
    /// source. If the source exceeds the native stack limit, the engine
    /// retries parsing on a helper thread with its own stack. The depth
    /// limit still applies. On wasm there's no helper thread, so the engine
    /// throws a RangeError instead.
    ///
    /// Set the cap to fit the stack available where the host calls the
    /// engine. Leave room for the host's own frames. The default works well
    /// for calls near the top of a 1 MiB stack (the wasm32 default) or a 2
    /// MiB thread stack. Lower the cap if less stack is available. If you
    /// have more room, raise it to allow deeper nesting.
    ///
    /// Unoptimized builds use more stack per level, so callbacks and nested
    /// source reach the cap sooner. With the default cap, one x86-64 debug
    /// build stopped recursive `Array.prototype.map` calls at a depth of
    /// 35. An optimized build reaches the limit of 64.
    ///
    /// [`Self::stack_limit`] sets a separate budget for the engine's own
    /// script call stacks. It doesn't measure native stack use.
    pub fn native_stack_limit(mut self, bytes: usize) -> Self {
        self.native_stack = Some(bytes);
        self
    }

    /// Sets the clock to use instead of the system clock. The engine reads
    /// it at startup to set `performance.timeOrigin` for its realm. On
    /// wasm32-unknown-unknown you must provide a clock because the target
    /// has no system clock. For example, your clock can read `Date.now()`
    /// and `performance.now()` from the page.
    pub fn clock(mut self, clock: impl Clock) -> Self {
        self.clock = Some(Box::new(clock));
        self
    }

    /// Seeds the engine's `Math.random` generator so scripts get the same
    /// sequence on each run. Without a seed or [`Self::random`], each
    /// engine uses the standard library's hash keys to seed the generator.
    ///
    /// The engine doesn't use this seed for hash tables because tests often
    /// fix it and the output of `Math.random` reveals it. Use
    /// [`Self::hash_seed`] for those tables.
    pub fn random_seed(mut self, seed: u64) -> Self {
        self.random = Some(Random::Seed(seed));
        self
    }

    /// Sets the generator for `Math.random`. Each call takes 64 bits and
    /// keeps the top 53. The generator runs on the JavaScript thread. A
    /// panic in the generator stops the script and resumes in the host.
    ///
    /// On wasm32-unknown-unknown, [`Self::build`] also calls the generator
    /// once for the hash seed unless you set [`Self::hash_seed`].
    pub fn random(mut self, source: impl FnMut() -> u64 + Send + 'static) -> Self {
        self.random = Some(Random::Source(Box::new(source)));
        self
    }

    /// Sets the seed for the engine's hash tables. The engine uses these
    /// tables for object properties and for entries in Map, Set, WeakMap,
    /// and WeakSet. It also uses them for strings stored as property names
    /// and for names in compiled source and RegExp patterns.
    ///
    /// A script that doesn't know the seed can't choose keys that all
    /// collide. If it could, each insertion would have to check every
    /// earlier key. To replay a run with the same table layouts, use the
    /// same seed. The seed doesn't affect the iteration order of properties
    /// or entries.
    ///
    /// On native targets the default seed comes from the operating system.
    /// The wasm32-unknown-unknown target has no randomness of its own.
    /// Unless you set the seed here, [`Self::build`] on that target draws
    /// it once from the generator supplied to [`Self::random`] before any
    /// script runs. With neither option set, the seed is fixed and scripts
    /// can predict hashes and choose keys that collide.
    /// [`Self::random_seed`] doesn't affect hashing.
    pub fn hash_seed(mut self, seed: u64) -> Self {
        self.hash_seed = Some(seed);
        self
    }

    /// Overrides the host's time zone for Date and Temporal. Accepts an
    /// IANA identifier or a signed `±HH:MM` offset.
    pub fn time_zone(mut self, zone: impl Into<String>) -> Self {
        self.time_zone = Some(zone.into());
        self
    }

    /// Sets the locale for new Intl objects in place of the host's.
    #[cfg(feature = "_intl")]
    pub fn locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = Some(locale.into());
        self
    }

    /// Gives scripts a `console`. Each call to `log`, `info`, `warn`,
    /// `error`, or `debug` sends one line to `sink`. The engine converts
    /// each argument as `String(value)` would and joins the results with
    /// spaces. For example, `console.log(Symbol('tag'))` writes
    /// `Symbol(tag)`. Without a sink, scripts have no `console`.
    ///
    /// The sink runs on the JavaScript thread. A panic in the sink stops
    /// the script and resumes in the host.
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    ///
    /// use sandbolt_runtime::embed::{ConsoleLevel, Engine};
    ///
    /// let lines = Arc::new(Mutex::new(Vec::new()));
    /// let mut engine = Engine::builder()
    ///     .console({
    ///         let lines = lines.clone();
    ///         move |level: ConsoleLevel, line: &str| lines.lock().unwrap().push(format!("{} {line}", level.name()))
    ///     })
    ///     .build()
    ///     .unwrap();
    /// engine.run("console.log('total', 6 * 7); console.warn({ toString: () => 'low' })").unwrap();
    /// assert_eq!(*lines.lock().unwrap(), ["log total 42", "warn low"]);
    /// ```
    pub fn console(mut self, sink: impl FnMut(ConsoleLevel, &str) + Send + 'static) -> Self {
        self.console = Some(Box::new(sink));
        self
    }

    /// Sets the loader that resolves imports and supplies modules. Without
    /// a loader, importing a module the engine doesn't already have throws
    /// a ReferenceError.
    pub fn module_loader(mut self, loader: impl ModuleLoader) -> Self {
        self.module_loader = Some(Arc::new(loader));
        self
    }

    /// Sets whether the engine runs queued jobs such as promise reactions
    /// at the end of each call. By default it runs them just as a browser
    /// runs microtasks at the end of a task.
    ///
    /// Disable automatic processing and use [`Engine::run_jobs`] to control
    /// when jobs run relative to the host's own queue or to attach handlers
    /// over several calls before running the jobs.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::builder().auto_jobs(false).build().unwrap();
    /// engine.run("Promise.resolve().then(() => globalThis.ran = true)").unwrap();
    /// assert_eq!(engine.eval_to_string("typeof ran").unwrap(), "undefined");
    /// engine.run_jobs().unwrap();
    /// assert_eq!(engine.eval_to_string("ran").unwrap(), "true");
    /// ```
    pub fn auto_jobs(mut self, auto: bool) -> Self {
        self.manual_jobs = !auto;
        self
    }

    /// Sets whether unhandled promise rejections count as errors. This is
    /// enabled by default. When the job queue empties at the end of a call
    /// or during [`Engine::run_jobs`], the first unhandled rejection fails
    /// that call with [`EngineError::Thrown`]. This replaces any computed
    /// value just as a throw at the end of a script would.
    ///
    /// The engine discards later unhandled rejections from the same call.
    /// If the call fails for another reason, it discards them all. None can
    /// fail a later call.
    ///
    /// A rejection counts as handled if you attach a handler before the
    /// queue empties or read the rejection from a promise the host awaits.
    /// Disable this setting to ignore unhandled rejections.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, EngineError};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "async function main() { throw new Error('boom') } main()";
    /// let error = engine.run(source).unwrap_err();
    /// assert!(matches!(error, EngineError::Thrown(exception) if exception.message == "boom"));
    ///
    /// let mut quiet = Engine::builder().report_unhandled_rejections(false).build().unwrap();
    /// quiet.run(source).unwrap();
    /// ```
    pub fn report_unhandled_rejections(mut self, report: bool) -> Self {
        self.quiet_rejections = !report;
        self
    }

    /// Starts the engine. Returns [`EngineError::OutOfMemory`] if the
    /// built-ins, time-zone data, or locale data won't fit under the heap
    /// cap. An unknown time zone or locale returns [`EngineError::Failed`].
    /// A panic in the engine during startup returns
    /// [`EngineError::Internal`].
    pub fn build(mut self) -> Result<Engine, EngineError> {
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        if self.clock.is_none() {
            return Err(EngineError::Failed(
                "wasm32-unknown-unknown has no system clock, so give the engine one with \
                 EngineBuilder::clock"
                    .into(),
            ));
        }
        // This target has no randomness of its own for the hash seed, so the
        // host's generator gives it.
        if cfg!(all(target_family = "wasm", target_os = "unknown"))
            && self.hash_seed.is_none()
            && let Some(Random::Source(source)) = &mut self.random
        {
            self.hash_seed = Some(source());
        }
        let mut engine = api::JsEngine::with_clock(self.limits, self.clock, self.hash_seed)?;
        engine.set_out_of_memory_stops(!self.catchable_out_of_memory);
        if let Some(bytes) = self.native_stack {
            engine.set_native_stack_limit(bytes);
        }
        match self.random {
            Some(Random::Seed(seed)) => engine.seed_random(seed),
            Some(Random::Source(source)) => engine.set_random_source(Some(source)),
            None => {}
        }
        if let Some(zone) = self.time_zone {
            engine.set_time_zone(&zone).map_err(|error| match error {
                TimeZoneError::HeapLimit => EngineError::out_of_memory(),
                error => engine
                    .poisoned()
                    .cloned()
                    .unwrap_or_else(|| EngineError::Failed(format!("time zone {zone:?}: {error}"))),
            })?;
        }
        #[cfg(feature = "_intl")]
        if let Some(locale) = self.locale {
            engine.set_locale(&locale).map_err(|error| match error {
                LocaleError::OutOfMemory => EngineError::out_of_memory(),
                error => engine
                    .poisoned()
                    .cloned()
                    .unwrap_or_else(|| EngineError::Failed(format!("locale {locale:?}: {error}"))),
            })?;
        }
        if let Some(loader) = self.module_loader {
            engine.set_module_loader(loader);
        }
        engine.set_auto_jobs(!self.manual_jobs);
        engine.set_report_unhandled_rejections(!self.quiet_rejections);
        if let Some(sink) = self.console {
            super::console::install(&mut engine, sink)?;
        }
        engine.built().map(Engine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::Source;

    #[test]
    fn eval_with_reads_a_rooted_result() {
        let mut engine = Engine::new().unwrap();
        let result = engine.eval_with("6 * 7", |scope, value| Ok(scope.as_f64(value)));
        assert_eq!(result, Ok(Some(42.0)));
    }

    #[test]
    fn catching_an_exception_leaves_no_frames_on_the_next_throw() {
        let mut engine = Engine::new().unwrap();
        let error = engine
            .eval_with(
                Source::new("(function firstThrow() { throw 1; })").name("caught.js"),
                |scope, function| -> JsResult<()> {
                    let this = scope.undefined()?;
                    let called = scope.call::<()>(function, this, ());
                    let first = scope.catch(called)?.unwrap_err();
                    assert_eq!(scope.as_f64(first), Some(1.0));
                    let second = scope.number(2.0)?;
                    Err(scope.throw(second))
                },
            )
            .unwrap_err();
        assert!(
            matches!(error, EngineError::Thrown(ref exception)
            if exception.to_string() == "2" && exception.frames.is_empty()),
            "{error:?}"
        );
    }

    #[test]
    fn the_native_stack_limit_bounds_callbacks_into_script() {
        let depth = |engine: &mut Engine| -> usize {
            let script =
                "var d = 0; function f() { d++; return [0].map(f) } try { f() } catch (e) {} d";
            let depth = engine.eval_to_string(script);
            depth.unwrap().parse().unwrap()
        };
        let mut small = Engine::builder()
            .native_stack_limit(32 * 1024)
            .build()
            .unwrap();
        let shallow = depth(&mut small);
        assert!(shallow < 32, "{shallow}");
        assert!(depth(&mut Engine::new().unwrap()) > shallow);
    }

    #[test]
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    fn only_hash_seed_seeds_hashing_where_the_system_has_randomness() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

        let seeded = |seed| Engine::builder().random_seed(seed).build().unwrap();
        assert_ne!(seeded(1).hash_seed(), seeded(1).hash_seed());
        let calls = Arc::new(AtomicUsize::new(0));
        let source = {
            let calls = calls.clone();
            move || {
                calls.fetch_add(1, SeqCst);
                4
            }
        };
        let drawn = Engine::builder().random(source).build().unwrap();
        assert_eq!(calls.load(SeqCst), 0);
        assert_ne!(drawn.hash_seed(), 4);
        let set = Engine::builder().random_seed(1).hash_seed(5).build();
        assert_eq!(set.unwrap().hash_seed(), 5);
    }
}
