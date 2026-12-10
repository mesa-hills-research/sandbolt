//! The one way into an engine's runtime.

use super::*;

/// An engine's runtime behind its gate, which every call that runs code
/// goes through, and the error that poisoned it, if one did.
pub(crate) struct Gated {
    runtime: Option<Runtime>,
    /// The error of the panic that left the engine's state untrustworthy,
    /// which every later call returns without running anything.
    poisoned: Option<EngineError>,
}

impl Gated {
    pub(super) fn new(runtime: Runtime) -> Self {
        Self {
            runtime: Some(runtime),
            poisoned: None,
        }
    }

    /// The runtime, to read.
    pub(crate) fn runtime(&self) -> &Runtime {
        self.runtime.as_ref().expect("a live engine")
    }

    /// The runtime past the gate, for tests and tools.
    #[cfg(any(test, feature = "internal"))]
    pub(crate) fn runtime_mut(&mut self) -> &mut Runtime {
        self.live()
    }

    fn live(&mut self) -> &mut Runtime {
        self.runtime.as_mut().expect("a live engine")
    }

    /// The error a poisoned engine returns from every call.
    pub(crate) fn poisoned(&self) -> Option<&EngineError> {
        self.poisoned.as_ref()
    }

    /// Finishes building the engine from the clock's `readings`: its time,
    /// the default realm and the built-ins. No host code runs here, so a
    /// panic is the engine's.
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

    /// Runs one call from the host, the only place that settles how it
    /// ends. A poisoned engine runs nothing and returns its error. A stop
    /// left from an earlier call is forgotten. Where a panic is caught says
    /// whose it is (see [`crate::panics`]). A host panic, which the host
    /// call that caught it kept, resumes here with its own payload once the
    /// engine has unwound, so the engine stays usable. A panic that reaches
    /// this catch, or that an inner catch recorded as a fault, came from the
    /// engine's own code, so the engine is poisoned and this call and every
    /// later one return [`EngineError::Internal`]. A kept host panic still
    /// resumes first. Otherwise a stop raised during the call, at any poll,
    /// makes the call return its error, [`EngineError::Interrupted`] or
    /// [`EngineError::DeadlineExceeded`], even if the code it ran finished.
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
    /// Drops an engine, poisoned or not. The host's values go first, each
    /// under a catch of its own: the state, the host objects and functions,
    /// the clock, the interrupt handler, the random source, the module
    /// loader, the console sink, and the settlements and waker resolvers
    /// left. The first of their panics resumes once the engine is gone,
    /// unless the thread is already unwinding, when it's forgotten. Then the
    /// engine's own state drops under one catch, and a panic there, which
    /// nothing could report, is forgotten. A panic while the engine finds
    /// the host's values may leave some in it, whose drops would then run
    /// with nothing to catch them, so the engine is left undropped.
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

/// Takes the host's values out of `runtime` and drops each under a catch of
/// its own, keeping the first panic in `first`.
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
