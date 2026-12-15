//! Every call that runs code enters the runtime through this gate.

use super::*;

/// The engine's runtime and the error that poisoned it, if any.
pub(crate) struct Gated {
    runtime: Option<Runtime>,
    /// The error from a panic that left the engine in an unreliable state.
    /// Every later call returns this error without running anything.
    poisoned: Option<EngineError>,
}

impl Gated {
    pub(super) fn new(runtime: Runtime) -> Self {
        Self {
            runtime: Some(runtime),
            poisoned: None,
        }
    }

    pub(crate) fn runtime(&self) -> &Runtime {
        self.runtime.as_ref().expect("a live engine")
    }

    /// Gives tests and tools direct access to the runtime.
    #[cfg(any(test, feature = "internal"))]
    pub(crate) fn runtime_mut(&mut self) -> &mut Runtime {
        self.live()
    }

    fn live(&mut self) -> &mut Runtime {
        self.runtime.as_mut().expect("a live engine")
    }

    /// Returns the error that a poisoned engine reports on every call.
    pub(crate) fn poisoned(&self) -> Option<&EngineError> {
        self.poisoned.as_ref()
    }

    /// Uses the clock's `readings` to initialize the engine's time, default
    /// realm, and built-ins. No host code runs here, so any panic comes from
    /// the engine.
    pub(super) fn start(&mut self, readings: StartReadings) -> Result<(), EngineError> {
        let runtime = self.live();
        let ledger = runtime.heap.ledger.clone();
        panics::contain(|| {
            ledger.with_local_counts(|| {
                #[cfg(any(test, feature = "internal"))]
                panics::reach(panics::PanicPoint::Start);
                runtime
                    .start(readings, true)
                    .map_err(|_| EngineError::out_of_memory())?;
                let realm = runtime.default_realm();
                runtime
                    .install_builtins(realm)
                    .map_err(|error| failure(runtime, error, EvalPhase::Runtime).error)
            })
        })?
    }

    /// Runs a host call and determines its final outcome. A poisoned engine
    /// returns its error without running anything. Otherwise the engine
    /// clears any stop from an earlier call.
    ///
    /// Where a panic is caught identifies its source (see
    /// [`crate::panics`]). A host call catches and saves host panics. Once
    /// the engine has unwound, a saved panic resumes here with its original
    /// payload and the engine stays usable.
    ///
    /// A panic caught here or recorded as a fault by an inner handler comes
    /// from the engine. It poisons the engine, so this call and all later
    /// calls return [`EngineError::Internal`]. A saved host panic still
    /// resumes first.
    ///
    /// If there was no panic, a stop at any poll during the call takes
    /// precedence even if the code finished. The call returns
    /// [`EngineError::Interrupted`] or [`EngineError::DeadlineExceeded`].
    pub(super) fn enter<T: Outcome>(&mut self, run: impl FnOnce(&mut Runtime) -> T) -> T {
        if let Some(error) = &self.poisoned {
            return T::failed(error.clone());
        }
        let runtime = self.runtime.as_mut().expect("a live engine");
        runtime.vm.interrupts.begin();
        let ledger = runtime.heap.ledger.clone();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ledger.with_local_counts(|| {
                #[cfg(any(test, feature = "internal"))]
                panics::reach(panics::PanicPoint::Call);
                run(runtime).end_call(runtime)
            })
        }));
        let interrupts = &mut runtime.vm.interrupts;
        interrupts.end_run();
        let result = caught.map_err(|payload| interrupts.fault(payload)).ok();
        if let Some(message) = interrupts.take_fault() {
            self.poisoned = Some(EngineError::Internal { message });
        }
        if let Some(payload) = interrupts.take_panic() {
            std::panic::resume_unwind(payload);
        }
        if let Some(error) = &self.poisoned {
            return T::failed(error.clone());
        }
        let result = result.expect("a panic the gate caught poisons the engine");
        let stop = interrupts.stop();
        let frames = std::mem::take(&mut runtime.vm.stop_frames);
        match stop {
            Some(stop) => result.stopped(stop.error(frames)),
            None => result,
        }
    }
}

impl Drop for Gated {
    /// Drops the engine even if it's poisoned. The engine drops host values
    /// first and catches panics from each destructor separately. This
    /// covers the host's state, objects, and functions as well as the clock,
    /// interrupt handler, random source, module loader, and console sink. It
    /// also covers pending settlements from promise resolvers and the waker
    /// of any waiting future.
    ///
    /// If the engine panics while locating host values, some may remain in
    /// the runtime. The engine then leaks the runtime rather than run their
    /// destructors without a catch. Otherwise the engine drops its own
    /// state under a single catch. A panic during this drop can't be
    /// reported, so its payload is forgotten. After teardown the first host
    /// panic resumes unless the thread is already unwinding. In that case
    /// its payload is forgotten instead.
    fn drop(&mut self) {
        let Some(mut runtime) = self.runtime.take() else {
            return;
        };
        let mut first = None;
        let released = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            release_host_values(&mut runtime, &mut first);
        }));
        match released {
            Ok(()) => {
                let own = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    #[cfg(any(test, feature = "internal"))]
                    panics::reach(panics::PanicPoint::Teardown);
                    drop(runtime);
                }));
                if let Err(payload) = own {
                    std::mem::forget(payload);
                }
            }
            Err(payload) => {
                std::mem::forget(payload);
                std::mem::forget(runtime);
            }
        }
        panics::resume_unless_unwinding(first);
    }
}

/// Removes the host values from `runtime` and drops each one separately.
/// Catches any panics and stores the first in `first`.
fn release_host_values(runtime: &mut Runtime, first: &mut Option<Box<dyn std::any::Any + Send>>) {
    #[cfg(any(test, feature = "internal"))]
    panics::reach(panics::PanicPoint::Release);
    let mut release = |value: Box<dyn FnOnce()>| {
        if let Err(payload) = panics::host(value) {
            panics::keep_first(first, payload);
        }
    };
    let (clock, handler) = runtime.vm.interrupts.take_host_values();
    release(Box::new(move || drop(clock)));
    release(Box::new(move || drop(handler)));
    let random = runtime.vm.random_source.take();
    release(Box::new(move || drop(random)));
    let loader = runtime.vm.module_loader.take();
    release(Box::new(move || drop(loader)));
    let sink = runtime.adapters.console.take();
    release(Box::new(move || drop(sink)));
    if let Some(settlements) = runtime.adapters.settlements.take() {
        let (pending, waker) = crate::embed::take_settlements(&settlements);
        for settlement in pending {
            release(Box::new(move || drop(settlement)));
        }
        release(Box::new(move || drop(waker)));
    }
    runtime.heap.release_host_values(first);
}
