//! Types for embedding Sandbolt without using the runtime directly.

mod scope;

pub use scope::{HeapCharge, HeapChargeError, JsError, JsResult, Scope};
