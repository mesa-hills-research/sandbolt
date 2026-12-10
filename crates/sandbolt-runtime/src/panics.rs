//! Panics in host code and panics in the engine.
//!
//! A panic in host code is the host's own, and it resumes in the host with
//! its own payload. Any other panic during a call is a bug in the engine.
//! The call returns it as [`EngineError::Internal`] instead of unwinding
//! into the host, and the engine refuses every later call (see
//! `JsEngine::entry`).
//!
//! Host code that the engine calls while a script runs, such as a host
//! function, the clock or a module loader, runs under a catch that keeps
//! its panic and stops the script (`Interrupts::keep_panic`), so the VM
//! unwinds its own frames as it does for an interrupt. Host code that the
//! engine calls outside a script, such as a scope's closure, a result's
//! reader or a waker, runs in [`host`], which tags its panic as it unwinds
//! through the engine. An entry point, or [`contain`] for engine work
//! outside one, resumes a tagged panic with the host's payload and turns
//! any other into the error.
//!
//! A value the host owns, such as a closure it passed or a value its
//! closure returned, may drop inside the engine when a call fails. Its drop
//! is host code too, so it travels as a [`HostOwned`].
//!
//! A panic that unwinds out of host code counts as the host's even when it
//! began in engine code the host code called, such as a script that a host
//! function runs with `Scope::call`.

use std::any::Any;
use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use crate::EngineError;

/// A panic from host code on its way out through the engine.
struct HostPanic(Box<dyn Any + Send>);

thread_local! {
    /// How many catches that take the tag off run on this thread.
    static CATCHES: Cell<u32> = const { Cell::new(0) };
}

/// Catches a panic in `run` where control goes back to the host, as an
/// entry point and [`contain`] do. Host code under it tags its panic, and
/// the caller takes the tag off with [`Caught::new`] or [`untagged`].
pub(crate) fn catch<R>(run: impl FnOnce() -> R) -> std::thread::Result<R> {
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            CATCHES.set(CATCHES.get() - 1);
        }
    }
    CATCHES.set(CATCHES.get() + 1);
    let _leave = Leave;
    catch_unwind(AssertUnwindSafe(run))
}

/// Runs host code that has no catch of its own, so that a panic in it
/// unwinds tagged as the host's. Outside any [`catch`] it runs as it is,
/// since nothing there would take the tag off.
pub(crate) fn host<R>(run: impl FnOnce() -> R) -> R {
    if CATCHES.get() == 0 {
        return run();
    }
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(value) => value,
        Err(payload) => resume_unwind(tagged(payload)),
    }
}

/// Drops `value`, which may own host values, where no engine work runs, so
/// a panic in its drop resumes with the host's own payload.
pub(crate) fn drop_host<T>(value: T) {
    if let Err(payload) = catch(move || drop(value)) {
        resume_unwind(untagged(payload));
    }
}

/// A value the host owns on its way through the engine, whose drop runs as
/// host code if the engine drops it instead of handing it on.
pub(crate) struct HostOwned<T> {
    value: Option<T>,
}

impl<T> HostOwned<T> {
    pub(crate) fn new(value: T) -> Self {
        Self { value: Some(value) }
    }

    /// The value, to call or to hand back to the host.
    pub(crate) fn take(mut self) -> T {
        self.value.take().expect("a host value is taken once")
    }
}

impl<T> Deref for HostOwned<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value.as_ref().expect("a host value is taken once")
    }
}

impl<T> DerefMut for HostOwned<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value.as_mut().expect("a host value is taken once")
    }
}

impl<T> Drop for HostOwned<T> {
    fn drop(&mut self) {
        if let Some(value) = self.value.take() {
            host(|| drop(value));
        }
    }
}

fn tagged(payload: Box<dyn Any + Send>) -> Box<dyn Any + Send> {
    if payload.is::<HostPanic>() {
        payload
    } else {
        Box::new(HostPanic(payload))
    }
}

/// The host's own payload of a panic that host code raised.
pub(crate) fn untagged(payload: Box<dyn Any + Send>) -> Box<dyn Any + Send> {
    match payload.downcast::<HostPanic>() {
        Ok(host) => host.0,
        Err(payload) => payload,
    }
}

/// A panic caught where control goes back to the host.
pub(crate) enum Caught {
    /// The host's own panic, with its payload, to resume.
    Host(Box<dyn Any + Send>),
    /// A bug in the engine, as the error the call returns.
    Engine(EngineError),
}

impl Caught {
    pub(crate) fn new(payload: Box<dyn Any + Send>) -> Self {
        match payload.downcast::<HostPanic>() {
            Ok(host) => Self::Host(host.0),
            Err(payload) => Self::Engine(EngineError::Internal {
                message: message(&*payload),
            }),
        }
    }
}

fn message(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic without a message".to_owned()
    }
}

/// Runs engine work outside an entry point. A host panic resumes as the
/// host's, and an engine panic becomes [`EngineError::Internal`].
pub(crate) fn contain<R>(run: impl FnOnce() -> R) -> Result<R, EngineError> {
    let run = || {
        #[cfg(any(test, feature = "internal"))]
        reach(PanicPoint::Contained);
        run()
    };
    catch(run).map_err(|payload| match Caught::new(payload) {
        Caught::Host(payload) => resume_unwind(payload),
        Caught::Engine(error) => error,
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
