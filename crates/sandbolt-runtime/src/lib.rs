//! Pure-Rust ECMAScript runtime targeting QuickJS-ng v0.17.0 parity.
//!
//! Architecture overview (see `DESIGN.md`):
//! - Safe 8-byte NaN-boxed `Value(u64)` with generational arena handles.
//! - Precise stop-the-world tracing Mark-and-Sweep GC with ephemeron `WeakMap`,
//!   ECMA `KeepDuringJob` `WeakRef`, queued `FinalizationRegistry`, and `gc_stress`.
//! - Capacity-charged `HeapLedger` enforcing hard `heap_bytes` caps before allocation.
//! - Explicit heap-backed VM operand/call stacks with deterministic `stack_bytes`,
//!   unified coroutines, catchable OOM, and uncatchable host `Interrupted`.

#![deny(unsafe_code)]

pub mod api;
pub mod arena;
pub mod atom;
pub mod builtins;
pub mod embed;
pub mod gc;
pub mod heap;
pub mod host;
#[cfg(feature = "internal")]
#[doc(hidden)]
pub mod internal;
pub mod ledger;
pub mod object;
pub mod ops;
mod payloads;
pub mod realm;
pub mod root;
pub mod shape;
pub mod string;
pub mod symbol;
pub mod value;
pub mod vm;

#[cfg(feature = "_intl")]
pub use builtins::intl::LocaleError;
pub use realm::{NativeFnId, Runtime};
pub use root::{Args, ExecCtx, Handle, MutRoot, Persistent};
pub use value::{Abrupt, JsResult, Value, ValueKind};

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

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            heap_bytes: 64 * 1024 * 1024,
            stack_bytes: 1024 * 1024,
        }
    }
}

/// A JavaScript stack frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The script or module name.
    pub file: String,
    /// The function's name.
    pub function: String,
    /// The source line.
    pub line: u32,
    /// The source column.
    pub column: u32,
}

/// A failure reported when control returns to the embedder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// An uncaught JavaScript exception.
    Thrown {
        /// A description of the thrown value.
        message: String,
        /// The JavaScript frames, innermost first.
        frames: Vec<Frame>,
    },
    /// An allocation could not fit in the heap or in the available memory.
    OutOfMemory,
    /// A stop reached the engine before execution finished.
    Interrupted,
    /// The engine could not complete the operation for another reason.
    Failed(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Thrown { message, .. } | Self::Failed(message) => f.write_str(message),
            Self::OutOfMemory => f.write_str("JavaScript ran out of memory"),
            Self::Interrupted => f.write_str("JavaScript execution was interrupted"),
        }
    }
}

impl std::error::Error for EngineError {}
