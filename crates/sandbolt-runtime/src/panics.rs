//! Panics in host code and panics in the engine.
//!
//! A panic in host code is the host's own, and it resumes in the host with
//! its own payload. Any other panic during a call is a bug in the engine.
//! The call returns it as [`EngineError::Internal`] instead of unwinding
//! into the host, and the engine refuses every later call.
//!
//! Where a panic is caught says whose it is. Host code runs in [`host`],
//! a catch tight around that one call, whose panic
//! `Interrupts::keep` stores untouched and turns into a stop, so the engine
//! unwinds as it does for an interrupt and the gate resumes the payload
//! once it has. A panic that reaches a gate's catch came from engine code.
//! The outer gate is the public call (see `Gated::enter`), and the inner
//! gate is a `Scope` method that host code called (see `Scope::engine`),
//! which records the fault and hands the host code the interrupted error.
//! A panic that reaches [`contain`], the catch of engine work that runs no
//! host code at all, is the engine's too.
//!
//! A `Scope` method that can't fail has no gate, so a panic in one unwinds
//! into the host code that called it, as the host's.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::EngineError;

/// Runs host code under its own catch. The caller hands a panic to
/// `Interrupts::keep` or `Interrupts::keep_panic`, which keep it for the
/// gate to resume.
pub(crate) fn host<R>(run: impl FnOnce() -> R) -> std::thread::Result<R> {
    catch_unwind(AssertUnwindSafe(run))
}

/// Keeps `payload` in `slot` unless an earlier one is there. A later one is
/// forgotten, since dropping it would run the host's code where nothing
/// catches it.
pub(crate) fn keep_first(slot: &mut Option<Box<dyn Any + Send>>, payload: Box<dyn Any + Send>) {
    match slot {
        None => *slot = Some(payload),
        Some(_) => std::mem::forget(payload),
    }
}

/// Resumes a host panic kept while an engine dropped, unless the thread is
/// already unwinding, when a second panic would abort and it's forgotten.
pub(crate) fn resume_unless_unwinding(payload: Option<Box<dyn Any + Send>>) {
    if let Some(payload) = payload {
        if std::thread::panicking() {
            std::mem::forget(payload);
        } else {
            std::panic::resume_unwind(payload);
        }
    }
}

/// The message of an engine panic, for the error the call returns. The
/// payload is forgotten rather than dropped, as nothing more is known of it.
pub(crate) fn message(payload: Box<dyn Any + Send>) -> String {
    let message = if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic without a message".to_owned()
    };
    std::mem::forget(payload);
    message
}

/// Runs engine work that runs no host code, such as building an engine or
/// compiling without one, so a panic in it is the engine's and becomes
/// [`EngineError::Internal`].
pub(crate) fn contain<R>(run: impl FnOnce() -> R) -> Result<R, EngineError> {
    let run = || {
        #[cfg(any(test, feature = "internal"))]
        reach(PanicPoint::Contained);
        run()
    };
    catch_unwind(AssertUnwindSafe(run)).map_err(|payload| EngineError::Internal {
        message: message(payload),
    })
}

/// Places in the engine that a test can make panic, to check that a call
/// contains the panic.
#[cfg(any(test, feature = "internal"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanicPoint {
    /// Inside a call, before it runs anything.
    Call,
    /// Partway through a garbage collection, after marking.
    Collection,
    /// Inside engine work outside a call, such as building an engine,
    /// compiling without one, or a setter that does engine work.
    Contained,
    /// As a new engine makes its default realm and built-ins, after it read
    /// the clock.
    Start,
    /// As `console.log` and its kin format their arguments, before the sink.
    ConsoleLine,
    /// As `Engine::define_function` registers a function, or a class wraps
    /// a member's closure, before the closure moves in.
    Registration,
    /// As a `Scope` method that host code called starts its engine work.
    Scope,
    /// As Sandbolt's own conversion reads or makes a string.
    Conversion,
    /// As a host data cell gives back its charge, once the data dropped.
    CellCharge,
    /// As a dropping engine starts to find the host's values.
    Release,
    /// As an engine drops its own state, once the host's values are gone.
    Teardown,
    /// As a heap ledger's account activates for a call, holding its lock.
    LedgerActivate,
    /// As a heap ledger's account stores its counts, holding its lock.
    LedgerLeave,
    /// While a lock that handles share is held: the settlements' as the
    /// engine applies them, the persistent roots' as a collection drains
    /// their releases, or a shared buffer's as a wait starts.
    HeldLock,
}

#[cfg(any(test, feature = "internal"))]
thread_local! {
    static ARMED: std::cell::Cell<Option<PanicPoint>> = const { std::cell::Cell::new(None) };
}

/// Makes the engine panic the next time this thread reaches `point`, or
/// disarms the point set before with `None`.
#[cfg(any(test, feature = "internal"))]
pub fn panic_at(point: Option<PanicPoint>) {
    ARMED.set(point);
}

/// Panics if a test armed `point` on this thread.
#[cfg(any(test, feature = "internal"))]
pub(crate) fn reach(point: PanicPoint) {
    if ARMED.get() == Some(point) {
        ARMED.set(None);
        panic!("a planted panic at {point:?}");
    }
}

#[cfg(test)]
mod tests;
