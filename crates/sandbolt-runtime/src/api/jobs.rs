//! At a checkpoint the engine runs all jobs left by a host call until the
//! queue is empty, just as a browser runs microtasks when a task ends. It
//! then reports any unhandled promise rejection.
//!
//! Every host call goes through the gate. A call that returns a `Result`
//! ends at a checkpoint in [`Outcome::end_call`]. This happens after any
//! Rust reader has run so the engine can run jobs queued by the reader too.
//!
//! A call that passes its result to a Rust reader has an extra checkpoint
//! in [`read_settled`]. That way the reader sees the effects of the jobs.
//! Awaiting a promise runs jobs on each poll regardless of `auto_jobs` and
//! ends at a checkpoint after the reader runs. Builders and setters don't
//! run JavaScript and aren't checkpoints.

use super::*;

impl JsEngine {
    /// Sets whether each host call runs its queued jobs before returning,
    /// as `run_jobs` would.
    pub fn set_auto_jobs(&mut self, auto: bool) {
        self.runtime.enter(|runtime| runtime.auto_jobs = auto);
    }

    /// Sets whether the call reports an unhandled promise rejection as an
    /// error once the job queue is empty.
    pub fn set_report_unhandled_rejections(&mut self, report: bool) {
        self.runtime.enter(|runtime| {
            if report {
                runtime
                    .unhandled_rejections
                    .get_or_insert_with(Default::default);
            }
            runtime.report_rejections = report;
        });
    }
}

impl Runtime {
    /// Ends a host call at a checkpoint if automatic job execution is
    /// enabled. Even a call that threw runs its jobs, just as a browser
    /// runs microtasks after a script throws. The call keeps its own error
    /// unless the jobs hit a limit.
    ///
    /// If a limit or a stop ended the call, the engine leaves its jobs for
    /// the next call. It returns the error and discards any unhandled
    /// rejections from the failed call.
    pub(super) fn end_call<T>(&mut self, result: Result<T, EvalFailure>) -> Result<T, EvalFailure> {
        if !self.auto_jobs {
            return result;
        }
        let limited = self.vm.interrupts.raised()
            || result
                .as_ref()
                .is_err_and(|failure| !thrown(&failure.error));
        if limited {
            forget_rejections(self);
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

    /// Runs jobs until the queue is empty and reports an unhandled
    /// rejection. See [`drain`].
    pub(super) fn drive_jobs(&mut self) -> Result<(), EvalFailure> {
        let realm = self.default_realm();
        self.with_scope(realm, drain)
            .map_err(|error| failure(self, error, EvalPhase::Runtime))
    }

    /// Checks whether [`drain`] has any work to do.
    fn has_jobs(&self) -> bool {
        let runtime = self;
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
}

/// Applies queued promise settlements and runs jobs until both queues are
/// empty, then checks the modules evaluated by the jobs. If rejection
/// reporting is enabled, throws the reason for the first unhandled
/// rejection once. A promise the host is awaiting is excluded until the
/// host reads it.
///
/// The engine treats other tracked rejections as consequences of the first
/// error. It clears the list whether draining failed or it reported a
/// rejection, so later calls don't report earlier rejections.
pub(crate) fn drain(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let drained = run_dry(ctx);
    if !ctx.runtime.report_rejections {
        return drained;
    }
    if drained.is_err() {
        forget_rejections(ctx.runtime);
        return drained;
    }
    let awaited = ctx.runtime.awaited;
    let first = ctx
        .runtime
        .unhandled_rejections
        .as_ref()
        .and_then(|pending| pending.iter().copied().find(|&id| Some(id) != awaited));
    let Some(first) = first else {
        return Ok(());
    };
    let reason = match &ctx.heap().object(first).data {
        ObjectData::Promise(data) => data.result.expect("a rejected promise"),
        _ => unreachable!("only promises are tracked"),
    };
    let reason = ctx.root(reason)?;
    forget_rejections(ctx.runtime);
    ctx.runtime.vm.thrown_frames.clear();
    Err(ctx.throw_value(ctx.get(reason), false))
}

fn run_dry(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let realm = ctx.realm_id();
    loop {
        RootScope::new(ctx.runtime, realm)
            .run_scope(|scope| crate::embed::apply_settlements(scope).map_err(|e| e.0))?;
        ctx.runtime.run_jobs()?;
        // A job may have settled a promise from its host function.
        if !crate::embed::has_pending(ctx.runtime.adapters.settlements.as_ref()) {
            break;
        }
    }
    exec::modules::check_host_modules(ctx)
}

/// Passes a call's result to a Rust reader. With automatic job execution
/// enabled, the jobs run first so the reader sees their effects. A normal
/// return clears any throw the reader didn't propagate. The host's frame
/// holds both the reader's slot and its output slot `out` so the engine
/// never drops either the reader or its result.
pub(crate) fn read_settled<R, F>(
    ctx: &mut ExecCtx<'_, '_>,
    value: Value,
    read: &mut Option<F>,
    out: &mut Option<R>,
    by: ReadBy,
) -> JsResult<()>
where
    F: for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> ScopedResult<R>,
{
    let realm = ctx.realm_id();
    RootScope::new(ctx.runtime, realm).run_scope(|scope| {
        let result = scope.engine_frame().root(value)?;
        if scope.engine_frame().runtime.auto_jobs {
            drain(scope.engine_frame())?;
        }
        let read = read.take().expect("a reader reads once");
        let run = || read(scope, result).map(|value| *out = Some(value));
        let read = match by {
            ReadBy::Host => {
                let read = crate::panics::host(run);
                scope.engine_frame().runtime.vm.interrupts.keep(read)?
            }
            ReadBy::Engine => run(),
        };
        scope.end(read).map_err(|error| error.0)
    })
}

/// Clears tracked rejections if unhandled rejection reporting is enabled.
fn forget_rejections(runtime: &mut Runtime) {
    if runtime.report_rejections
        && let Some(pending) = &mut runtime.unhandled_rejections
    {
        pending.clear();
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
