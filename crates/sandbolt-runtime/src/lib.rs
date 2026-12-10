//! Sandbolt's ECMAScript runtime and interpreter.
//!
//! The runtime provides:
//! - Safe 8-byte NaN-boxed `Value(u64)` with generational arena handles.
//! - Precise stop-the-world tracing Mark-and-Sweep GC with ephemeron `WeakMap`,
//!   ECMA `KeepDuringJob` `WeakRef`, queued `FinalizationRegistry`, and `gc_stress`.
//! - Capacity-charged `HeapLedger` enforcing hard `heap_bytes` caps before allocation.
//! - Explicit heap-backed VM operand/call stacks with deterministic `stack_bytes`,
//!   unified coroutines, catchable OOM, and uncatchable host `Interrupted`.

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
/// Dispatch counts on this thread, for fixed-work comparisons.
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
    /// The script or module name. A longer one is cut to its first 1024
    /// UTF-16 units, without splitting a character.
    pub file: String,
    /// The function's name, cut as `file` is.
    pub function: String,
    /// The source line.
    pub line: u32,
    /// The source column.
    pub column: u32,
}

/// A value a script threw and didn't catch.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Exception {
    /// The error's `name`, such as `TypeError`, or empty when the value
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
/// A limit's variant carries the JavaScript frames where the script stopped,
/// innermost first and at most ten. They're empty where no script was
/// running, as when a source was too big to compile or host code ran out of
/// memory outside any call into JavaScript.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineError {
    /// An uncaught JavaScript exception.
    Thrown(Exception),
    /// An allocation could not fit in the heap or in the available memory.
    OutOfMemory {
        /// Where the script ran out. Where scripts can catch the error, it's
        /// where the error was last thrown and not caught, which a script
        /// that caught it and threw it again moves.
        frames: Vec<Frame>,
    },
    /// The stack budget ran out, and the script didn't catch the RangeError
    /// that reports it.
    StackOverflow {
        /// Where the stack ran out.
        frames: Vec<Frame>,
    },
    /// The deadline passed before the call finished.
    DeadlineExceeded {
        /// Where the script was when the engine saw the deadline had passed.
        frames: Vec<Frame>,
    },
    /// The interrupt handler or an interrupt handle stopped the call.
    Interrupted {
        /// Where the script was when the engine saw the stop.
        frames: Vec<Frame>,
    },
    /// The engine could not complete the operation for another reason.
    Failed(String),
    /// The engine panicked, which is a bug in Sandbolt. Please report it
    /// with the message and, if you can, the script that caused it.
    ///
    /// The engine's state can't be trusted after a panic partway through
    /// its work, so every later call on the same [`Engine`] returns this
    /// error again and runs nothing. The only promise left is that the
    /// engine can be dropped. Host code that was running at the time, such
    /// as a host function whose [`Scope::call`] ran into the panic, gets the
    /// interrupted error from the [`Scope`] method, and so does every
    /// fallible `Scope` method it calls after that. [`Scope::with_scope`]
    /// can't fail, so it still runs its closure. The call returns this error
    /// once that host code returns.
    ///
    /// A panic in the host's own code, such as a host function, a
    /// conversion of the host's type, the clock, a module loader or a
    /// `Drop` of a host value, isn't this error. It resumes in the host with
    /// its own payload, and the engine stays usable unless the engine
    /// panicked in the same call too.
    ///
    /// Some panics can't become this error:
    ///
    /// - A panic in a [`Scope`] method that can't fail, such as
    ///   [`Scope::as_f64`], unwinds into the host code that called it, as
    ///   the host's own.
    /// - A panic that escapes a `Drop` while its thread is already
    ///   unwinding aborts the process, as Rust defines.
    /// - A build with `panic = "abort"` aborts at the panic, and so does
    ///   WebAssembly without unwinding, such as wasm32-unknown-unknown,
    ///   where a panic traps.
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
