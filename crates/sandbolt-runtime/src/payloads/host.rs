use crate::atom::PropKey;
use crate::gc::{Trace, Tracer};
use crate::value::{ModId, Value};

#[derive(Debug, Default)]
pub struct ModuleNamespaceData {
    pub module: Option<ModId>,
    pub deferred: bool,
}

impl Trace for ModuleNamespaceData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.module.trace(tracer);
    }
}

payloads!(ModuleSourceData { class_name: Value });

#[derive(Debug, Default)]
pub struct DomExceptionData {
    pub(crate) name: Value,
    pub(crate) message: Value,
    pub(crate) code: i32,
}

impl Trace for DomExceptionData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.name.trace(tracer);
        self.message.trace(tracer);
    }
}

#[derive(Debug)]
pub struct PerformanceData {
    /// The engine time `performance.now` counts from.
    pub(crate) start: std::time::Duration,
}

impl Trace for PerformanceData {
    fn trace(&self, _: &Tracer<'_>) {}
}

#[derive(Clone, Copy, Debug)]
pub enum InternalData {
    ResolvingPair {
        promise: Value,
        resolved: bool,
    },
    CapabilityExecutor {
        resolve: Value,
        reject: Value,
    },
    ReactionJob {
        handler: Value,
        resolve: Value,
        reject: Value,
    },
    ThenableJob {
        value: Value,
        then: Value,
        promise: Value,
    },
    FinallyHandler {
        constructor: Value,
        callback: Value,
    },
    AggregateState {
        values: Value,
        settle: Value,
        remaining: u64,
    },
    ModuleImportWait {
        promise: Value,
        remaining: usize,
    },
    AggregateElement {
        state: Value,
        key: PropKey,
        called: bool,
    },
    RawJson(Value),
    JsonParseNode {
        value: Value,
        start: usize,
        end: usize,
    },
}

impl Trace for InternalData {
    fn trace(&self, tracer: &Tracer<'_>) {
        match *self {
            Self::ResolvingPair { promise, .. } | Self::ModuleImportWait { promise, .. } => {
                promise.trace(tracer);
            }
            Self::CapabilityExecutor { resolve, reject } => {
                resolve.trace(tracer);
                reject.trace(tracer);
            }
            Self::ReactionJob {
                handler,
                resolve,
                reject,
            } => {
                handler.trace(tracer);
                resolve.trace(tracer);
                reject.trace(tracer);
            }
            Self::ThenableJob {
                value,
                then,
                promise,
            } => {
                value.trace(tracer);
                then.trace(tracer);
                promise.trace(tracer);
            }
            Self::FinallyHandler {
                constructor,
                callback,
            } => {
                constructor.trace(tracer);
                callback.trace(tracer);
            }
            Self::AggregateState { values, settle, .. } => {
                values.trace(tracer);
                settle.trace(tracer);
            }
            Self::AggregateElement { state, key, .. } => {
                state.trace(tracer);
                key.trace(tracer);
            }
            Self::RawJson(value) | Self::JsonParseNode { value, .. } => value.trace(tracer),
        }
    }
}
