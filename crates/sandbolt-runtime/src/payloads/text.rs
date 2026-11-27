use std::sync::Arc;

use sandbolt_regexp::CompiledRegExp;

use crate::gc::{Trace, Tracer};
use crate::ledger::HeapLedger;
use crate::value::{RealmId, Value};

payloads!(StringObjectData { value: Value });

#[derive(Debug)]
pub struct RegExpData {
    pub(crate) program: Arc<RegExpProgram>,
    pub(crate) realm: RealmId,
}

impl Trace for RegExpData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.program.source.trace(tracer);
        self.realm.trace(tracer);
    }
}

#[derive(Debug)]
pub(crate) struct RegExpProgram {
    pub source: Value,
    pub compiled: CompiledRegExp,
    /// The source string is also the text of each match.
    pub literal_source: bool,
    pub ledger: HeapLedger,
    pub bytes: usize,
}

impl Drop for RegExpProgram {
    fn drop(&mut self) {
        self.ledger.release_bytes(self.bytes);
    }
}

#[derive(Debug)]
pub struct StringIteratorData {
    pub string: Value,
    pub index: usize,
}

impl Trace for StringIteratorData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.string.trace(tracer);
    }
}

#[derive(Debug)]
pub struct RegExpStringIteratorData {
    pub matcher: Value,
    pub string: Value,
    pub global: bool,
    pub unicode: bool,
    pub done: bool,
}

impl Trace for RegExpStringIteratorData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.matcher.trace(tracer);
        self.string.trace(tracer);
    }
}
