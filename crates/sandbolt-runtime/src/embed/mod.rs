//! Types for embedding Sandbolt without using the runtime directly.

mod engine;
mod scope;

pub use engine::{EvalOptions, JsEngine};
pub use scope::{HeapCharge, HeapChargeError, JsError, JsResult, Scope};

#[cfg(feature = "_intl")]
pub use crate::LocaleError;
pub use crate::api::{
    HostCallback, InterruptHandle, InterruptHandler, ModuleLoader, ModuleRequest, PrintCallback,
    ResolvedModule, TimeZoneError,
};
pub use crate::gc::Tracer;
pub use crate::host::{HostCall, HostData, Stored};
pub use crate::root::{Args, Handle, Persistent};
pub use crate::{EngineError, EngineLimits, Frame};
