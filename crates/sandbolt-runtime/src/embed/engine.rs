use std::sync::Arc;

use crate::api;
use crate::host::HostData;
use crate::{EngineError, EngineLimits};

use super::{JsResult, Scope};
#[cfg(feature = "_intl")]
use crate::LocaleError;
use crate::api::{
    HostCallback, InterruptHandle, InterruptHandler, ModuleLoader, PrintCallback, TimeZoneError,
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
            matches!(error, EngineError::Thrown { ref message, ref frames }
            if message == "2" && frames.is_empty()),
            "{error:?}"
        );
    }
}
