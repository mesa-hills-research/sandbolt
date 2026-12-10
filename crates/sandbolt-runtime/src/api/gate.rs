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

    /// The runtime past the gate, which setters take until they go through
    /// it.
    pub(super) fn bypass(&mut self) -> &mut Runtime {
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

    /// Runs engine work for a host call that runs no script, such as a
    /// setter that reads the clock or the time zone data. A host panic
    /// resumes in the host, and an engine panic poisons the engine as one in
    /// a call does, so the next call returns its error. A poisoned engine
    /// runs nothing and returns that error.
    pub(super) fn work<R>(
        &mut self,
        run: impl FnOnce(&mut Runtime) -> R,
    ) -> Result<R, EngineError> {
        if let Some(error) = &self.poisoned {
            let error = error.clone();
            panics::drop_host(run);
            return Err(error);
        }
        let runtime = self.live();
        let done = panics::contain(|| run(runtime));
        if let Err(error) = &done {
            self.poisoned = Some(error.clone());
        }
        done
    }

    /// Runs one call from the host, the only place that settles how it
    /// ends. A stop left from an earlier call is forgotten. A host panic
    /// resumes here with its own payload, after the VM has unwound, so the
    /// engine stays usable. A panic in the engine's own code poisons the
    /// engine, and this call and every later one return
    /// [`EngineError::Internal`] (see [`crate::panics`]). Otherwise a stop
    /// raised during the call, at any poll, makes the call return its
    /// error, [`EngineError::Interrupted`] or
    /// [`EngineError::DeadlineExceeded`], even if the code it ran finished.
    pub(super) fn enter<T: Outcome>(&mut self, run: impl FnOnce(&mut Runtime) -> T) -> T {
        if let Some(error) = &self.poisoned {
            let error = error.clone();
            // The call's closure may own host values, whose drop is host code.
            panics::drop_host(run);
            return T::failed(error);
        }
        let runtime = self.live();
        runtime.vm.interrupts.begin();
        let ledger = runtime.heap.ledger.clone();
        // A host closure can unwind through here, and an embedder that
        // catches it may call again. The engine leaves its run either way.
        let result = panics::catch(|| {
            ledger.with_local_counts(|| {
                #[cfg(any(test, feature = "internal"))]
                panics::reach(panics::PanicPoint::Call);
                run(runtime).end_call(runtime)
            })
        });
        let interrupts = &mut runtime.vm.interrupts;
        interrupts.end_run();
        // A panic that host code raised first resumes, whatever followed.
        let kept = interrupts.take_panic().map(panics::untagged);
        let result = match result.map_err(Caught::new) {
            Ok(result) => result,
            Err(Caught::Host(payload)) => std::panic::resume_unwind(kept.unwrap_or(payload)),
            Err(Caught::Engine(error)) => {
                self.poisoned = Some(error.clone());
                match kept {
                    Some(payload) => std::panic::resume_unwind(payload),
                    None => return T::failed(error),
                }
            }
        };
        if let Some(payload) = kept {
            std::panic::resume_unwind(payload);
        }
        let stop = runtime.vm.interrupts.stop();
        let frames = std::mem::take(&mut runtime.vm.stop_frames);
        match stop {
            Some(stop) => result.stopped(stop.error(frames)),
            None => result,
        }
    }
}
