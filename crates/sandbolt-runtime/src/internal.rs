//! Runtime access for the conformance harness and diagnostic tools. These
//! interfaces are not part of the embedding API.

macro_rules! modules {
    ($($name:ident),+ $(,)?) => {$(
        pub mod $name {
            pub use crate::$name::*;
        }
    )+};
}

modules!(
    api, arena, atom, builtins, gc, heap, host, ledger, object, ops, panics, realm, root, shape,
    string, symbol, value, vm,
);

pub use crate::realm::{NativeFnId, Runtime};
pub use crate::root::{Args, ExecCtx, Handle, Persistent};
pub use crate::value::{Abrupt, JsResult, Value, ValueKind};
pub use crate::{EngineError, EngineLimits, Frame};

/// The prelude used by the sandboxed host integration suite and benchmark.
pub const SANDBOX_PRELUDE: &str = include_str!("../fixtures/sandbox-prelude.js");
