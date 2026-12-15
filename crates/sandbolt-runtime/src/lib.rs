//! Sandbolt's ECMAScript runtime and interpreter.
//!
//! - A safe, NaN-boxed `Value(u64)` that takes eight bytes and uses
//!   generational arena handles.
//! - A precise stop-the-world mark-and-sweep collector. It traces `WeakMap`
//!   entries as ephemerons, implements ECMA `KeepDuringJob` for `WeakRef`,
//!   queues `FinalizationRegistry` callbacks, and supports `gc_stress`.
//! - A `HeapLedger` that charges capacity against a hard `heap_bytes` cap
//!   before allocation.
//! - Explicit heap-backed VM operand and call stacks with a deterministic
//!   `stack_bytes` budget.
//! - Unified coroutines, catchable out-of-memory errors, and host interrupts
//!   (`Interrupted`) that JavaScript can't catch.

#![deny(unsafe_code)]
// Runtime items that tools use are reachable only through the internal feature.
#![cfg_attr(not(feature = "internal"), allow(unreachable_pub))]

mod api;
mod arena;
mod atom;
mod builtins;
#[cfg(feature = "ctor-counts")]
#[doc(hidden)]
pub mod ctor_count;
pub mod embed;
mod gc;
mod hash;
mod heap;
mod host;
#[cfg(feature = "internal")]
#[doc(hidden)]
pub mod internal;
mod ledger;
mod object;
mod ops;
mod panics;
mod payloads;
mod realm;
mod root;
mod shape;
mod string;
mod symbol;
mod value;
mod vm;

#[cfg(feature = "_intl")]
pub use builtins::intl::LocaleError;
use realm::{NativeFnId, Runtime};
#[cfg(test)]
use root::{Args, ExecCtx, Handle, Persistent};
use value::Abrupt;
#[cfg(test)]
use value::{JsResult, Value, ValueKind};
/// Returns this thread's dispatch counts for fixed-work comparisons.
#[cfg(feature = "dispatch-count")]
pub use vm::exec::dispatch_count::counts as dispatch_counts;

#[cfg(test)]
mod tests;

/// Resource limits configured before any script executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineLimits {
    /// Hard cap on owned heap capacity in bytes.
    pub heap_bytes: usize,
    /// Hard cap on deterministic VM stack + re-entrancy budget in bytes.
    pub stack_bytes: usize,
}

impl EngineLimits {
    /// The heap cap of an engine whose host doesn't set one.
    pub(crate) const DEFAULT_HEAP_BYTES: usize = 64 * 1024 * 1024;
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            heap_bytes: Self::DEFAULT_HEAP_BYTES,
            stack_bytes: 1024 * 1024,
        }
    }
}

/// A JavaScript stack frame.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Frame {
    /// The script or module name. Longer names are truncated to the first
    /// 1024 UTF-16 units without splitting a character.
    pub file: String,
    /// The function name. The same length limit applies as for `file`.
    pub function: String,
    /// The source line.
    pub line: u32,
    /// The source column.
    pub column: u32,
}

/// An uncaught JavaScript exception.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Exception {
    /// The error's `name` (for example, `TypeError`). Empty if the value
    /// isn't an `Error`.
    pub name: String,
    /// The error's `message`, or the value as text when it isn't an `Error`.
    pub message: String,
    /// The JavaScript frames, innermost first.
    pub frames: Vec<Frame>,
}

impl std::fmt::Display for Exception {
    /// Writes `TypeError: bad input`, as `String(error)` does.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.name.is_empty(), self.message.is_empty()) {
            (true, _) => f.write_str(&self.message),
            (false, true) => f.write_str(&self.name),
            (false, false) => write!(f, "{}: {}", self.name, self.message),
        }
    }
}

/// The most frames a limit's error keeps, innermost first. The engine owns
/// the number, so a script can't hide where it stopped by changing
/// `Error.stackTraceLimit`.
pub(crate) const LIMIT_FRAMES: usize = 10;

/// A failure reported when control returns to the embedder.
///
/// Limit errors include up to ten JavaScript frames from the point where
/// the script stopped. The innermost frame comes first. If no script was
/// running, the list is empty. This can happen if the source was too large
/// to compile or host code ran out of memory outside a JavaScript call.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineError {
    /// An uncaught JavaScript exception.
    Thrown(Exception),
    /// An allocation could not fit in the heap or in the available memory.
    OutOfMemory {
        /// The stack frames where the script ran out of memory. When
        /// scripts can catch this error, the frames reflect the last
        /// uncaught throw. Catching and rethrowing the error changes that
        /// location.
        frames: Vec<Frame>,
    },
    /// The script exhausted its stack budget and didn't catch the resulting
    /// RangeError.
    StackOverflow {
        /// The frames at the point of stack overflow.
        frames: Vec<Frame>,
    },
    /// The deadline passed before the call finished.
    DeadlineExceeded {
        /// The frames when the engine detected the expired deadline.
        frames: Vec<Frame>,
    },
    /// The interrupt handler or an interrupt handle stopped the call.
    Interrupted {
        /// The frames when the engine detected the interrupt.
        frames: Vec<Frame>,
    },
    /// The engine could not complete the operation for another reason.
    Failed(String),
    /// A panic in the engine. This is a bug in Sandbolt. Please report the
    /// panic message and, if possible, the script that caused it.
    ///
    /// A panic can leave the engine in an inconsistent state, so every
    /// later call on the same [`Engine`] returns this error without running
    /// anything. The only remaining guarantee is that you can drop the
    /// engine.
    ///
    /// If the engine panics during a fallible [`Scope`] method such as
    /// [`Scope::call`], the host code receives an interrupted error. Every
    /// subsequent fallible `Scope` method it calls returns that error too.
    /// [`Scope::with_scope`] can't fail, so it still runs its closure. The
    /// engine call returns this internal error once the host code returns.
    ///
    /// Panics in host code resume in the host with the original payload
    /// instead of returning this error. This applies to host functions,
    /// conversions of host types, the clock, module loaders, and `Drop`
    /// implementations for host values. The engine remains usable unless it
    /// also panicked during the same call.
    ///
    /// Some panics can't become this error:
    ///
    /// - A panic in an infallible [`Scope`] method such as
    ///   [`Scope::as_f64`] unwinds into the calling host code like a host
    ///   panic.
    /// - Rust aborts the process if a panic escapes `Drop` while the thread
    ///   is already unwinding.
    /// - Builds with `panic = "abort"` abort immediately on panic.
    ///   WebAssembly targets without unwinding, including
    ///   wasm32-unknown-unknown, abort with a trap.
    ///
    /// [`Engine`]: crate::embed::Engine
    /// [`Scope`]: crate::embed::Scope
    /// [`Scope::call`]: crate::embed::Scope::call
    /// [`Scope::with_scope`]: crate::embed::Scope::with_scope
    /// [`Scope::as_f64`]: crate::embed::Scope::as_f64
    Internal {
        /// The panic's message.
        message: String,
    },
}

impl EngineError {
    /// Running out of memory where no script was running.
    pub(crate) fn out_of_memory() -> Self {
        Self::OutOfMemory { frames: Vec::new() }
    }

    /// A stop that no script was running to see.
    pub(crate) fn interrupted() -> Self {
        Self::Interrupted { frames: Vec::new() }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Thrown(exception) => exception.fmt(f),
            Self::Failed(message) => f.write_str(message),
            Self::OutOfMemory { .. } => f.write_str("JavaScript ran out of memory"),
            Self::StackOverflow { .. } => f.write_str("JavaScript ran out of stack"),
            Self::DeadlineExceeded { .. } => f.write_str("JavaScript ran past its deadline"),
            Self::Interrupted { .. } => f.write_str("JavaScript execution was interrupted"),
            Self::Internal { message } => write!(f, "internal error in Sandbolt: {message}"),
        }
    }
}

impl std::error::Error for EngineError {}
