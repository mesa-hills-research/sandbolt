//! Panics in host code and panics in the engine.
//!
//! A panic in host code resumes in the host with its original payload. Any
//! other panic during a call is an engine bug. The call returns
//! [`EngineError::Internal`] instead of unwinding into the host. The engine
//! refuses all later calls.
//!
//! Where the engine catches a panic identifies its source. Each host call
//! runs inside [`host`]. If it panics, `Interrupts::keep` saves the payload
//! unchanged and stops execution. The engine unwinds as for an interrupt,
//! then the gate resumes the panic.
//!
//! A panic that reaches either gate comes from engine code. The public call
//! is the outer gate (see `Gated::enter`). A `Scope` method called by the
//! host is the inner gate (see `Scope::engine`). It records the fault and
//! returns the interrupted error to the host. A panic caught by [`contain`]
//! also comes from the engine because it runs no host code.
//!
//! An infallible `Scope` method has no gate. A panic in one unwinds into
//! the calling host code like a host panic.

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

/// Runs engine operations that call no host code, for example building an
/// engine or compiling without one. Any panic comes from the engine and
/// becomes [`EngineError::Internal`].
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
    /// While holding a lock shared by handles. This can be the settlement
    /// lock while applying settlements, the persistent root lock while
    /// draining releases during collection, or a shared buffer's lock when
    /// starting a wait.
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
