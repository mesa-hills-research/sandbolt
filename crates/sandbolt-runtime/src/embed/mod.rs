//! Types for embedding Sandbolt without using the runtime directly.

mod buffers;
mod clock;
mod engine;
mod module;
mod promise;
mod property;
mod scope;
mod script;
mod sealed;
#[cfg(test)]
mod tests;
mod value;

pub use buffers::{TypedArrayElement, TypedArrayKind};
pub(crate) use clock::StdClock;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub use clock::SystemClock;
pub use clock::{Clock, FixedClock};
pub use engine::{Engine, EngineBuilder, EvalOptions};
pub(crate) use module::{Build, Content};
pub use module::{Module, ModuleExports, ModuleLoader, ModuleSource};
pub use promise::{PromiseFuture, PromiseResolver, PromiseState};
pub(crate) use promise::{Settlements, SharedSettlements, apply_settlements, has_pending, wake};
pub use property::{IntoKey, PropertyDescriptor};
pub use scope::{HeapCharge, HeapChargeError, JsError, JsResult, Scope};
pub use script::CompiledScript;
pub use value::{FromJs, IntoJs, ValueType};

#[cfg(feature = "_intl")]
pub use crate::LocaleError;
pub use crate::api::{
    HostCallback, InterruptHandle, InterruptHandler, PrintCallback, TimeZoneError,
};
pub use crate::gc::Tracer;
pub use crate::host::{HostCall, HostData, Stored};
pub use crate::root::{Args, Handle, Persistent};
pub use crate::{EngineError, Exception, Frame};
