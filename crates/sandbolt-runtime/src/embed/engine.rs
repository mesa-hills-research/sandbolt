use std::sync::Arc;

use crate::api;
use crate::host::HostData;
use crate::{EngineError, EngineLimits};

use super::{Clock, ConsoleLevel, JsResult, Scope};
#[cfg(feature = "_intl")]
use crate::LocaleError;
use crate::api::{InterruptHandle, TimeZoneError};
use crate::embed::ModuleLoader;

/// An embedded JavaScript engine. Move it between threads between calls,
/// and use its [`InterruptHandle`] to stop it from another thread.
///
/// A panic inside the engine is a bug in Sandbolt, and it poisons the
/// engine. The call returns [`EngineError::Internal`] with the panic's
/// message, and so does every later call, without running anything. A
/// [`Scope`] method that runs into it returns the interrupted error to the
/// host code that called it. The setters do nothing on a poisoned engine,
/// so it keeps the state, clock and callbacks it had, and the only promise
/// left is that it can be dropped. A panic in host code still resumes in
/// the host with its own payload, and the engine stays usable unless it
/// panicked in the same call too.
pub struct Engine(pub(crate) api::JsEngine);

impl Engine {
    /// Starts an engine with a 64 MiB heap, a 1 MiB stack budget and the
    /// system's clock. Use [`Self::builder`] for other settings, and for a
    /// clock on wasm32-unknown-unknown, where this fails for want of one.
    pub fn new() -> Result<Self, EngineError> {
        Self::builder().build()
    }

    /// Starts the settings for an engine, with the defaults of [`Self::new`].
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

    /// Applies the settlements that [`PromiseResolver`]s made from other
    /// threads, delivers `Atomics.waitAsync` results, and runs the jobs
    /// they and earlier calls left, until none is left. Each call into the
    /// engine already ends by running the jobs it left, unless
    /// [`EngineBuilder::auto_jobs`] turned that off, so a host calls this
    /// to deliver work that finished between calls.
    ///
    /// [`PromiseResolver`]: crate::embed::PromiseResolver
    pub fn run_jobs(&mut self) -> Result<(), EngineError> {
        self.0.run_jobs()
    }

    /// Whether an `Atomics.waitAsync` result is still waiting to be queued.
    /// Keep polling [`Self::run_jobs`] to deliver notifications and timeouts.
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

    /// Makes a handle any thread can use to stop this engine.
    pub fn interrupt_handle(&mut self) -> InterruptHandle {
        self.0.interrupt_handle()
    }

    /// Clears a standing stop request and disarms all older handles.
    pub fn clear_interrupt(&mut self) {
        self.0.clear_interrupt();
    }

    /// Stops calls once `after` has passed from now on the engine's clock.
    /// A script past the deadline stops as an interrupt stops it, with no
    /// `catch` or `finally`, and the call returns
    /// [`EngineError::DeadlineExceeded`]. The deadline stands for later calls,
    /// which also return that error, until the host sets another or calls
    /// [`Self::clear_deadline`]. The engine judges it at the polls an
    /// interrupt uses, so it needs no thread, and a call that blocks on a
    /// promise, such as a module's top-level await, polls for it as it
    /// waits. A zero deadline has passed by the next call. Under a clock
    /// that stands still, such as [`FixedClock`](super::FixedClock), a
    /// positive one never comes.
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

    /// Removes the deadline, so calls run without one.
    pub fn clear_deadline(&mut self) {
        self.0.clear_deadline();
    }

    /// Sets the function polled while code runs, in place of any set before.
    /// Returning `true` stops execution. The engine polls it every thousand
    /// backward jumps or calls, after each garbage collection, within long
    /// built-ins, and every 10 ms while the engine waits in `Atomics.wait` or
    /// synchronously on a promise, as on a module's top-level await. A host
    /// function that blocks isn't polled until it returns. It runs on the thread running
    /// JavaScript, and a panic in it stops the script and resumes in the
    /// host.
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

    /// Removes the function [`Self::set_interrupt_handler`] set.
    pub fn clear_interrupt_handler(&mut self) {
        self.0.set_interrupt_handler(None);
    }

    /// Replaces the loader that [`EngineBuilder::module_loader`] set. The
    /// modules the engine already holds stay as they are. The new loader
    /// names each import from then on, and loads only names the engine
    /// doesn't hold.
    pub fn set_module_loader(&mut self, loader: impl ModuleLoader) {
        self.0.set_module_loader(Arc::new(loader));
    }

    /// Sets whether JavaScript may block this thread with `Atomics.wait`. On
    /// wasm32-unknown-unknown without threads nothing could wake it, so it
    /// stays off there.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.0.set_can_block(can_block);
    }

    /// Reports whether JavaScript may block this thread with `Atomics.wait`.
    pub fn can_block(&self) -> bool {
        self.0.can_block()
    }

    /// The bytes the engine's heap holds now.
    pub fn heap_used(&self) -> usize {
        self.0.heap_bytes() as usize
    }

    /// The most bytes the engine's heap may hold.
    pub fn heap_limit(&self) -> usize {
        self.0.runtime().vm.limits.heap_bytes
    }

    /// The seed of the engine's hashing, which [`EngineBuilder::hash_seed`]
    /// set or the engine drew as it started. A host can log it and give it
    /// to that method again to replay a run with the same table layouts.
    /// Keep it secret from scripts, as a `Math.random` seed is, since a
    /// script that knows it can choose keys that collide.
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

    /// Counts the times the engine ran out of memory since it started. Each
    /// allocation, large request or compile that the heap cap or the system
    /// allocator refused, and that ended in the "out of memory" error or
    /// [`EngineError::OutOfMemory`], counts once, whether a script caught
    /// the error or not. Throwing the same error again doesn't count.
    /// Compare the count before and after a call to learn whether the call
    /// ran out of memory.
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

    /// Collects objects that are no longer reachable and runs their Rust
    /// finalizers. The `FinalizationRegistry` callbacks it queues run as
    /// jobs, before it returns unless [`EngineBuilder::auto_jobs`] turned
    /// that off, and an error one of them throws is the call's error.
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

    /// Replaces the clock the engine reads, which [`EngineBuilder::clock`]
    /// set or which is the system's. The engine's own monotonic time, which
    /// `performance.now` and timeouts read, goes on from the last time the
    /// engine read it, without asking the old clock, which may be broken.
    /// Time the old clock counted since that reading doesn't count, so a
    /// pending `Atomics.waitAsync` timeout waits that much longer. The time
    /// zone comes from
    /// [`Self::set_time_zone`]. The clock is called on the thread running
    /// JavaScript, as often as scripts ask for the time, and a panic in it
    /// stops the script and resumes in the host.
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

    /// Seeds the engine's own `Math.random` stream, as
    /// [`EngineBuilder::random_seed`] does, in place of the generator or
    /// seed it had. Reseeding before each run of a reused engine makes the
    /// runs repeat.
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

    /// Sets where `Math.random` draws from, as [`EngineBuilder::random`]
    /// does, in place of the generator or seed it had.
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

    /// Sets the engine's Rust state, replacing any state it held.
    pub fn set_state<T: HostData>(&mut self, state: T) {
        self.0.set_state(state);
    }
}

/// The settings an [`Engine`] starts with, from [`Engine::builder`]. A
/// setting the engine reads as it starts, such as the clock, can only be
/// given here.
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
    /// Caps the bytes the heap may hold, 64 MiB unless set. Strings, objects,
    /// compiled code and buffers all count, and so do host charges. A call
    /// that runs out ends with [`EngineError::OutOfMemory`], with no `catch`
    /// or `finally` run, unless [`Self::catchable_out_of_memory`] says so.
    pub fn heap_limit(mut self, bytes: usize) -> Self {
        self.limits.heap_bytes = bytes;
        self
    }

    /// Caps the stack that calls and RegExp backtracking use, 1 MiB unless
    /// set. A script that runs past it gets a RangeError.
    pub fn stack_limit(mut self, bytes: usize) -> Self {
        self.limits.stack_bytes = bytes;
        self
    }

    /// Lets scripts catch the error for running out of memory, as
    /// `InternalError: out of memory`, rather than ending the call with
    /// [`EngineError::OutOfMemory`]. A script can then recover, and
    /// [`Engine::out_of_memory_count`] still tells the host it happened.
    pub fn catchable_out_of_memory(mut self, catchable: bool) -> Self {
        self.catchable_out_of_memory = catchable;
        self
    }

    /// Caps the native stack the engine's own recursion may use below the
    /// host's call into it: built-ins calling back into script, such as a
    /// getter or an array callback, and the parsing and compiling of nested
    /// source. Callbacks past it get a RangeError instead of overflowing the
    /// thread. Source that nests deeper than it allows is parsed again on a
    /// helper thread with its own stack, up to the depth limit, except on
    /// wasm, where there is no helper-thread fallback and the source gets the
    /// RangeError. The default is 768 KiB, or 576 KiB on wasm with debug
    /// assertions on.
    ///
    /// Size it to the stack that is left where the host calls the engine,
    /// with room for the host's own frames. The default suits a call near the
    /// top of a 1 MiB stack, such as wasm32's default, or of a 2 MiB thread.
    /// Lower it when less is left, and raise it when more is, for deeper
    /// nesting. A level takes more stack in an unoptimized build, so callbacks
    /// and nested source stop sooner there. One x86-64 debug build stopped a
    /// recursion through `Array.prototype.map` 35 deep at the default, where
    /// an optimized build reaches the limit of 64. [`Self::stack_limit`] is a
    /// different budget, of the engine's own stacks for script calls, and
    /// doesn't measure the native stack.
    pub fn native_stack_limit(mut self, bytes: usize) -> Self {
        self.native_stack = Some(bytes);
        self
    }

    /// Sets the clock the engine reads instead of the system's. The engine
    /// reads it as it starts, for its realm's `performance.timeOrigin`. On
    /// wasm32-unknown-unknown, which has no system clock, an engine starts
    /// only with one, such as a clock that asks the page for `Date.now()`
    /// and `performance.now()`.
    pub fn clock(mut self, clock: impl Clock) -> Self {
        self.clock = Some(Box::new(clock));
        self
    }

    /// Seeds the engine's own `Math.random` stream, so scripts draw the same
    /// numbers on every run. Without a seed or [`Self::random`], each engine
    /// seeds its stream from the standard library's hash keys. This seed
    /// never seeds the engine's hash tables, since tests often fix it and
    /// `Math.random`'s numbers reveal it. [`Self::hash_seed`] does that.
    pub fn random_seed(mut self, seed: u64) -> Self {
        self.random = Some(Random::Seed(seed));
        self
    }

    /// Sets where `Math.random` draws from. Each call takes 64 bits and keeps
    /// the top 53. The source is called on the thread running JavaScript,
    /// and a panic in it stops the script and resumes in the host. On
    /// wasm32-unknown-unknown, [`Self::build`] also calls it once for the
    /// hash seed, unless [`Self::hash_seed`] sets one.
    pub fn random(mut self, source: impl FnMut() -> u64 + Send + 'static) -> Self {
        self.random = Some(Random::Source(Box::new(source)));
        self
    }

    /// Seeds the hashing of the engine's tables of keys, such as an object's
    /// properties, Map, Set and WeakMap, the strings it keeps as property
    /// names, and the names in the source and RegExp patterns it compiles. A
    /// script that can't learn the seed can't choose keys that all collide,
    /// which would make each new key search all the others. The same seed
    /// gives the same table layouts, for a host that replays a run. The
    /// order in which properties and entries iterate doesn't depend on it.
    ///
    /// Unless this sets one, native targets draw a seed from the operating
    /// system. wasm32-unknown-unknown has no randomness of its own, so there
    /// [`Self::build`] draws the seed once from the source [`Self::random`]
    /// gives, before any script runs. With neither set it uses a fixed seed,
    /// and a script can then predict the hashes and pick keys that collide.
    /// [`Self::random_seed`] never seeds hashing.
    pub fn hash_seed(mut self, seed: u64) -> Self {
        self.hash_seed = Some(seed);
        self
    }

    /// Sets the time zone for Date and Temporal, an IANA identifier or a
    /// signed `±HH:MM` offset, in place of the host's.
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

    /// Gives scripts a `console` whose `log`, `info`, `warn`, `error` and
    /// `debug` send each line to `sink`. A line is the call's arguments
    /// converted as `String(value)` converts them, joined by spaces, so
    /// `console.log(Symbol('tag'))` writes `Symbol(tag)`. Without a sink,
    /// scripts have no `console`. The sink is called on the thread running
    /// JavaScript, and a panic in it stops the script and resumes in the
    /// host.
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

    /// Sets the loader that names and supplies the modules scripts import.
    /// Without one, an import of a module the engine doesn't hold throws a
    /// ReferenceError.
    pub fn module_loader(mut self, loader: impl ModuleLoader) -> Self {
        self.module_loader = Some(Arc::new(loader));
        self
    }

    /// Sets whether each call into the engine ends by running the jobs it
    /// left, such as promise reactions, as a browser runs them when a task
    /// ends. It's on unless set. Turned off, jobs run only in
    /// [`Engine::run_jobs`], for a host that orders its own queue against
    /// them or attaches handlers over several calls before they run.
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

    /// Sets whether a rejected promise that nothing handled is an error.
    /// It's on unless set. When the jobs run dry, as a call ends or in
    /// [`Engine::run_jobs`], the first such rejection fails that call as
    /// [`EngineError::Thrown`], even when the call had computed a value, as
    /// a throw late in a script replaces it. Later ones in the same call
    /// are dropped, and so are all of them when the call fails for another
    /// reason, so none fails a later call. A handler attached before the
    /// jobs run dry handles a rejection, and so does reading it from a
    /// promise the host awaits. Turned off, such rejections pass silently.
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

    /// Starts the engine. A heap limit too small for the built-ins, or for
    /// the time zone's or locale's data, gives [`EngineError::OutOfMemory`],
    /// and an unknown time zone or locale gives [`EngineError::Failed`]. A
    /// panic in the engine as it starts gives [`EngineError::Internal`].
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
