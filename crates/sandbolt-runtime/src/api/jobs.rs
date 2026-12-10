//! Checkpoints, where the engine runs the jobs a host call left until none
//! is left, as a browser runs microtasks when a task ends, and then reports
//! a rejected promise that nothing handled.
//!
//! Every host call goes through the gate, and every one whose outcome is a
//! `Result` ends at a checkpoint in [`Outcome::end_call`], after any Rust
//! reader it ran, so jobs a reader queued run too. A call that hands a
//! result to a Rust reader passes one more before the reader sees it, in
//! [`read_settled`], so the reader sees what the jobs left. Awaiting a
//! promise runs the jobs as it polls, whatever `auto_jobs` says, and ends
//! at a checkpoint once its reader has run. Builders and setters don't run
//! JavaScript and aren't checkpoints.

use super::*;

impl JsEngine {
    /// Sets whether each host call ends by running the jobs it left, as
    /// `run_jobs` would.
    pub fn set_auto_jobs(&mut self, auto: bool) {
        self.runtime.enter(|runtime| runtime.auto_jobs = auto);
    }

    /// Sets whether the jobs running dry report a rejected promise that
    /// nothing handled, as the error of the call that ran them.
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
    /// Ends a host call at a checkpoint, when the engine runs jobs itself.
    /// A call that threw runs them too, as a browser runs microtasks after
    /// a script that threw, and keeps its own error unless the jobs hit a
    /// limit. A call that a limit or a stop ended leaves them for the next
    /// call, and its unhandled rejections go with its error.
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

    /// Runs jobs until none is left, then reports a rejection nothing
    /// handled. See [`drain`].
    pub(super) fn drive_jobs(&mut self) -> Result<(), EvalFailure> {
        let realm = self.default_realm();
        self.with_scope(realm, drain)
            .map_err(|error| failure(self, error, EvalPhase::Runtime))
    }

    /// Whether anything is left for [`drain`] to do.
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

/// Applies queued promise settlements and runs jobs until neither is left,
/// checks the modules the jobs evaluated, and then throws the first
/// rejected promise that nothing handled, once. Every tracked rejection
/// goes either way, as consequences of the first error, so a later call
/// never reports one an earlier call left. The promise a host is awaiting
/// stays out of it until the host reads it.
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

/// Passes a call's result to a Rust reader once the jobs have run, when the
/// engine runs them itself, so the reader sees what they left. A throw the
/// reader dropped ends with it when it returns normally. The reader comes
/// from its slot and its result goes to `out`, both in the host's frame, so
/// the engine never drops either.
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

/// Forgets the tracked rejections, when the engine reports them.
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
