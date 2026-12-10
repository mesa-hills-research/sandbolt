//! The jobs a host call leaves, run as the call ends, and the rejections
//! nothing handled once they run dry.

use super::*;

impl JsEngine {
    /// Sets whether each host call ends by running the jobs it left, as
    /// `run_jobs` would.
    pub fn set_auto_jobs(&mut self, auto: bool) {
        self.runtime.auto_jobs = auto;
    }

    /// Sets whether the jobs running dry report a rejected promise that
    /// nothing handled, as the error of the call that ran them.
    pub fn set_report_unhandled_rejections(&mut self, report: bool) {
        if report {
            self.runtime
                .unhandled_rejections
                .get_or_insert_with(Default::default);
        }
        self.runtime.report_rejections = report;
    }

    /// Ends a host call by running the jobs it left, when the engine runs
    /// them itself. A call that threw runs them too, as a browser runs
    /// microtasks after a script that threw, and keeps its own error unless
    /// the jobs hit a limit. A call that a limit or a stop ended leaves them
    /// for the next call, and its unhandled rejections go with its error.
    pub(super) fn end_call<T>(&mut self, result: Result<T, EvalFailure>) -> Result<T, EvalFailure> {
        if !self.runtime.auto_jobs {
            return result;
        }
        let limited = self.runtime.vm.interrupts.raised()
            || result
                .as_ref()
                .is_err_and(|failure| !thrown(&failure.error));
        if limited {
            self.forget_rejections();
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
            || (runtime.report_rejections
                && runtime
                    .unhandled_rejections
                    .as_ref()
                    .is_some_and(|pending| !pending.is_empty()))
            || runtime.modules.iter().any(|&id| {
                runtime
                    .heap
                    .modules
                    .get(id)
                    .is_some_and(|module| module.waiting_host)
            })
    }

    /// Ends a run of the jobs. A run that `drained` without an error
    /// reports the first rejected promise that nothing handled, once. Every
    /// tracked rejection goes either way, so a later call never reports one
    /// an earlier call left.
    pub(super) fn report_rejection(
        &mut self,
        drained: Result<(), EvalFailure>,
    ) -> Result<(), EvalFailure> {
        if !self.runtime.report_rejections {
            return drained;
        }
        let first = self
            .runtime
            .unhandled_rejections
            .as_ref()
            .and_then(|pending| pending.first().copied());
        let reason = first.map(|id| match &self.runtime.heap.object(id).data {
            ObjectData::Promise(data) => data.result.expect("a rejected promise"),
            _ => unreachable!("only promises are tracked"),
        });
        // The pending exception roots the reason once the list lets go.
        if drained.is_ok()
            && let Some(reason) = reason
        {
            self.runtime.vm.exception = Some(reason);
            self.runtime.vm.oom_thrown = false;
            self.runtime.vm.thrown_frames.clear();
        }
        self.forget_rejections();
        drained?;
        match reason {
            Some(_) => Err(failure(
                &mut self.runtime,
                Abrupt::Thrown,
                EvalPhase::Runtime,
            )),
            None => Ok(()),
        }
    }

    /// Forgets the tracked rejections, when the engine reports them.
    fn forget_rejections(&mut self) {
        if self.runtime.report_rejections
            && let Some(pending) = &mut self.runtime.unhandled_rejections
        {
            pending.clear();
        }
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
