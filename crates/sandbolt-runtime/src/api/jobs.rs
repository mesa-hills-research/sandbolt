//! The jobs a host call leaves, run as the call ends.

use super::*;

impl JsEngine {
    /// Sets whether each host call ends by running the jobs it left, as
    /// `run_jobs` would.
    pub fn set_auto_jobs(&mut self, auto: bool) {
        self.runtime.auto_jobs = auto;
    }

    /// Ends a host call by running the jobs it left, when the engine runs
    /// them itself. A call that threw runs them too, as a browser runs
    /// microtasks after a script that threw, and keeps its own error unless
    /// the jobs hit a limit. A call that a limit or a stop ended leaves them
    /// for the next call.
    pub(super) fn end_call<T>(&mut self, result: Result<T, EvalFailure>) -> Result<T, EvalFailure> {
        if !self.runtime.auto_jobs || self.runtime.vm.interrupts.raised() {
            return result;
        }
        if let Err(failure) = &result
            && !thrown(&failure.error)
        {
            return result;
        }
        if !self.has_jobs() {
            return result;
        }
        match (result, self.drive_jobs()) {
            (result, Ok(())) => result,
            (Ok(_), Err(failure)) => Err(failure),
            (Err(own), Err(failure)) if thrown(&failure.error) => Err(own),
            (Err(_), Err(failure)) => Err(failure),
        }
    }

    /// Whether anything is left for `drive_jobs` to do.
    fn has_jobs(&self) -> bool {
        let runtime = &self.runtime;
        !runtime.job_queue.is_empty()
            || runtime.has_pending_async_waits()
            || crate::embed::has_pending(runtime.adapters.settlements.as_ref())
            || runtime.modules.iter().any(|&id| {
                runtime
                    .heap
                    .modules
                    .get(id)
                    .is_some_and(|module| module.waiting_host)
            })
    }
}

/// Whether `error` is one that JavaScript threw, rather than a limit or a
/// stop.
fn thrown(error: &EngineError) -> bool {
    matches!(
        error,
        EngineError::Thrown(_) | EngineError::StackOverflow { .. }
    )
}
