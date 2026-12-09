use std::sync::Arc;

use crate::api;
use crate::host::HostData;
use crate::{EngineError, EngineLimits};

use super::{JsResult, Scope};
#[cfg(feature = "_intl")]
use crate::LocaleError;
use crate::api::{
    Clock, HostCallback, InterruptHandle, InterruptHandler, ModuleLoader, PrintCallback,
    RandomSource, TimeZoneError,
};
use crate::root::Handle;

/// Settings for evaluating a script or module.
#[derive(Clone, Debug, Default)]
pub struct EvalOptions(pub(crate) api::EvalOptions);

impl EvalOptions {
    /// Names the source for diagnostics and as a referrer for imports.
    pub fn with_filename(mut self, name: impl Into<String>) -> Self {
        self.0.filename = name.into();
        self
    }

    /// Sets whether a script runs in strict mode. Modules are always strict.
    pub fn with_strict(mut self, strict: bool) -> Self {
        self.0.strict = strict;
        self
    }

    /// Evaluates the source as a module when enabled, rather than a script.
    pub fn with_module(mut self, module: bool) -> Self {
        self.0.module = module;
        self
    }

    /// Sets whether Annex B web-compatibility syntax is accepted.
    pub fn with_annex_b(mut self, annex_b: bool) -> Self {
        self.0.annex_b = annex_b;
        self
    }
}

/// An embedded JavaScript engine. Move it between threads between calls,
/// and use its [`InterruptHandle`] to stop it from another thread.
pub struct JsEngine(pub(crate) api::JsEngine);

impl JsEngine {
    /// Starts an engine with the given heap and stack limits.
    pub fn new(limits: EngineLimits) -> Result<Self, EngineError> {
        api::JsEngine::new(limits).map(Self)
    }

    /// Evaluates a script or module, discarding its result. Call [`Self::run_jobs`]
    /// separately to run pending jobs.
    pub fn eval(&mut self, source: &str, options: EvalOptions) -> Result<(), EngineError> {
        self.0.eval(source, options.0)
    }

    /// Evaluates a script or module and reads its result as text.
    pub fn eval_to_string(
        &mut self,
        source: &str,
        options: EvalOptions,
    ) -> Result<String, EngineError> {
        self.0.eval_to_string(source, options.0)
    }

    /// Evaluates a script or module and passes its result to `read` in a scope.
    pub fn eval_with<R>(
        &mut self,
        source: &str,
        options: EvalOptions,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        self.0.eval_public(source, options.0, read)
    }

    /// Runs pending jobs, such as promise reactions.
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

    /// Calls a named global function with one string argument, discarding its result.
    pub fn call_global(&mut self, name: &str, argument: &str) -> Result<(), EngineError> {
        self.0.call_global(name, argument)
    }

    /// Makes a handle any thread can use to stop this engine.
    pub fn interrupt_handle(&mut self) -> InterruptHandle {
        self.0.interrupt_handle()
    }

    /// Clears a standing stop request and disarms all older handles.
    pub fn clear_interrupt(&mut self) {
        self.0.clear_interrupt();
    }

    /// Sets the function polled while code runs. Returning `true` stops execution.
    /// The engine polls it every thousand backward jumps or calls, after each
    /// garbage collection, and within long built-ins.
    pub fn set_interrupt_handler(&mut self, handler: Option<InterruptHandler>) {
        self.0.set_interrupt_handler(handler);
    }

    /// Installs `__host`, a JavaScript function that takes and returns a string.
    pub fn install_host_bridge(&mut self, callback: HostCallback) -> Result<(), EngineError> {
        self.0.install_host_bridge(callback)
    }

    /// Installs `print` at the next engine entry and directs its output to `callback`.
    pub fn set_print_callback(&mut self, callback: PrintCallback) {
        self.0.set_print_callback(callback);
    }

    /// Sets the loader that supplies imported modules.
    pub fn set_module_loader(&mut self, loader: Arc<dyn ModuleLoader>) {
        self.0.set_module_loader(loader);
    }

    /// Sets whether JavaScript may block this thread with `Atomics.wait`.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.0.set_can_block(can_block);
    }

    /// Reports whether JavaScript may block this thread with `Atomics.wait`.
    pub fn can_block(&self) -> bool {
        self.0.can_block()
    }

    /// Reports the engine's current heap use in bytes.
    pub fn heap_bytes(&self) -> u64 {
        self.0.heap_bytes()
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
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let before = engine.out_of_memory_count();
    /// let script = "try { new ArrayBuffer(1e9); } catch { 'caught' }";
    /// assert_eq!(engine.eval_to_string(script, EvalOptions::default()).unwrap(), "caught");
    /// assert_eq!(engine.out_of_memory_count(), before + 1);
    /// ```
    pub fn out_of_memory_count(&self) -> u64 {
        self.0.out_of_memory_count()
    }

    /// Collects objects that are no longer reachable and runs their Rust finalizers.
    /// JavaScript finalization callbacks run as jobs instead.
    pub fn collect_garbage(&mut self) {
        self.0.collect_garbage();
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

    /// Sets the clock that `Date.now`, `Date()`, `new Date()`, the default
    /// date of `Intl.DateTimeFormat` and `Temporal.Now` read, or the system
    /// clock again with `None`. Only the instant counts; the time zone comes
    /// from [`Self::set_time_zone`]. `performance.now` and the timeouts of
    /// `Atomics.wait` and `Atomics.waitAsync` keep measuring real time. The
    /// clock is called on the thread running JavaScript, as often as scripts
    /// ask for the time, and a panic in it stops the script and resumes in
    /// the host.
    ///
    /// ```
    /// use std::time::{Duration, UNIX_EPOCH};
    ///
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let start = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    /// let mut ticks = 0;
    /// engine.set_clock(Some(Box::new(move || {
    ///     ticks += 1;
    ///     start + Duration::from_millis(ticks)
    /// })));
    /// let options = EvalOptions::default;
    /// assert_eq!(engine.eval_to_string("Date.now()", options()).unwrap(), "1700000000001");
    /// let iso = engine.eval_to_string("new Date().toISOString()", options()).unwrap();
    /// assert_eq!(iso, "2023-11-14T22:13:20.002Z");
    /// ```
    pub fn set_clock(&mut self, clock: Option<Clock>) {
        self.0.set_clock(clock);
    }

    /// Sets where `Math.random` draws from, or the engine's own randomly
    /// seeded stream again with `None`. Each call takes 64 bits and keeps the
    /// top 53, so a seeded generator makes scripts repeatable. The source is
    /// called on the thread running JavaScript, and a panic in it stops the
    /// script and resumes in the host.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let mut state = 42_u64;
    /// engine.set_random_source(Some(Box::new(move || {
    ///     // SplitMix64, enough for a repeatable test.
    ///     state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    ///     let z = (state ^ (state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    ///     let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ///     z ^ (z >> 31)
    /// })));
    /// let first = engine.eval_to_string("Math.random()", EvalOptions::default()).unwrap();
    /// assert_eq!(first, "0.7415648787718233");
    /// engine.set_random_source(Some(Box::new(|| u64::MAX)));
    /// let top = engine.eval_to_string("Math.random()", EvalOptions::default()).unwrap();
    /// assert_eq!(top, "0.9999999999999999");
    /// ```
    pub fn set_random_source(&mut self, source: Option<RandomSource>) {
        self.0.set_random_source(source);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_with_reads_a_rooted_result() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let result = engine.eval_with("6 * 7", EvalOptions::default(), |scope, value| {
            Ok(scope.as_f64(value))
        });
        assert_eq!(result, Ok(Some(42.0)));
    }

    #[test]
    fn taking_an_exception_leaves_no_frames_on_the_next_throw() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let error = engine
            .eval_with(
                "(function firstThrow() { throw 1; })",
                EvalOptions::default().with_filename("caught.js"),
                |scope, function| -> JsResult<()> {
                    let this = scope.undefined()?;
                    let error = scope.call(function, this, &[]).unwrap_err();
                    assert!(error.is_thrown());
                    let first = scope.take_exception()?.unwrap();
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
}
