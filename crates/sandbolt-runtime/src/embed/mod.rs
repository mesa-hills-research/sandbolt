//! Types for embedding Sandbolt without using the runtime directly.

mod buffers;
mod call;
mod class;
mod clock;
mod console;
mod engine;
mod function;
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
pub use call::IntoArgs;
pub use class::{ClassBuilder, HostConstructor, HostMethod};
pub(crate) use clock::StdClock;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub use clock::SystemClock;
pub use clock::{Clock, FixedClock};
pub use console::ConsoleLevel;
pub(crate) use console::ConsoleSink;
pub use engine::{Engine, EngineBuilder};
pub use function::{HostFunction, HostReturn};
pub(crate) use module::{Build, Content};
pub use module::{Module, ModuleExports, ModuleLoader, ModuleSource};
pub use promise::{PromiseFuture, PromiseResolver, PromiseState};
pub(crate) use promise::{
    Settlements, SharedSettlements, apply_settlements, has_pending, take_settlements, wake,
};
pub use property::{IntoKey, PropertyDescriptor};
pub(crate) use scope::load_persistent;
pub use scope::{HeapCharge, HeapChargeError, JsError, JsResult, Kept, Scope};
pub use script::{Code, Script, Source};
pub use value::{FromJs, IntoJs, ValueType};

#[cfg(feature = "_intl")]
pub use crate::LocaleError;
pub use crate::api::{InterruptHandle, TimeZoneError};
pub use crate::gc::Tracer;
pub use crate::host::{HostCall, HostData, Stored};
pub use crate::root::{Args, Handle, Persistent};
pub use crate::{EngineError, Exception, Frame};
