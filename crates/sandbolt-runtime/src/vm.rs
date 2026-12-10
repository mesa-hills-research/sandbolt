use std::any::Any;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use crate::EngineLimits;
use crate::arena::ArenaItem;
use crate::gc::{Trace, Tracer};
use crate::ledger::{HeapCharge, TrackedBox, TrackedDeque, TrackedVec};
use crate::payloads::KeyIndex;
use crate::value::*;

#[path = "vm_exec/mod.rs"]
pub(crate) mod exec;

use crate::atom::PropKey;
use crate::shape::PropFlags;
use sandbolt_bytecode::{
    ClosureVarDef, ExceptionHandler, FunctionFlags, FunctionKind, PcSourceMap, VarDef,
};

pub const REENTRY_COST: usize = 1024;
pub const MAX_REENTRY_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug)]
// The diagnostic bytecode is read by the VM but only constructed by tools and tests.
#[cfg_attr(not(feature = "internal"), allow(dead_code))]
pub enum MiniOp {
    Push(Value),
    Constant(u16),
    This,
    Arg(u16),
    Capture(u16),
    Callee,
    Pop,
    Dup,
    Call(u16),
    Return,
    Jump(u32),
    Try { target: u32, finally: bool },
    EndTry,
    ResumeThrow,
    Throw,
}

impl Trace for MiniOp {
    fn trace(&self, tracer: &Tracer<'_>) {
        if let Self::Push(value) = self {
            value.trace(tracer);
        }
    }
}

#[derive(Debug)]
pub struct BytecodeFunc {
    pub code: TrackedVec<MiniOp>,
    pub constants: TrackedVec<Value>,
    pub(crate) compiled: Option<CompiledFunc>,
}

#[derive(Debug)]
pub(crate) struct ProgramMetadata {
    pub(crate) atoms: TrackedVec<PropKey>,
    pub(crate) line_starts: TrackedVec<u32>,
    // The functions of one compiled unit share this table and trace it once per collection.
    pub(crate) last_trace: AtomicU64,
    pub(crate) _charge: HeapCharge,
}

impl Trace for ProgramMetadata {
    fn trace(&self, tracer: &Tracer<'_>) {
        let epoch = tracer.epoch();
        if self.last_trace.load(Relaxed) != epoch {
            self.last_trace.store(epoch, Relaxed);
            self.atoms.trace(tracer);
        }
    }
}

#[derive(Debug)]
pub(crate) struct CompiledFunc {
    pub code: TrackedVec<u8>,
    pub(crate) fast: Option<TrackedBox<exec::FastProgram>>,
    pub(crate) metadata: Arc<ProgramMetadata>,
    pub name: Option<PropKey>,
    pub flags: FunctionFlags,
    pub kind: FunctionKind,
    pub(crate) needs_arguments: bool,
    pub(crate) forward_arguments: Option<exec::ForwardArguments>,
    pub(crate) needs_captures: bool,
    pub(crate) is_entry: bool,
    pub strict: bool,
    pub strict_ranges: TrackedVec<(u32, u32)>,
    pub arg_count: u16,
    pub var_count: u16,
    pub defined_arg_count: u16,
    pub stack_size: u16,
    pub vars: TrackedVec<VarDef>,
    pub closures: TrackedVec<ClosureVarDef>,
    pub handlers: TrackedVec<ExceptionHandler>,
    pub filename: TrackedVec<u8>,
    pub pc_map: TrackedVec<PcSourceMap>,
    pub source: Option<StrId>,
    pub source_start: u32,
    pub regex_constants: TrackedVec<u32>,
    pub module: Option<ModId>,
    pub hoisted: TrackedVec<(u32, u32)>,
    pub eval: Option<EvalEnvironment>,
    pub class_field_context: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrimCacheTag {
    String,
    Number,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum InlineCache {
    #[default]
    Empty,
    Own {
        shape: ShapeId,
        slot: u32,
        flags: PropFlags,
    },
    Transition {
        from_shape: ShapeId,
        to_shape: ShapeId,
        slot: u32,
        proto: Option<ObjId>,
        proto_shape: ShapeId,
    },
    Proto1 {
        shape: ShapeId,
        holder: ObjId,
        holder_shape: ShapeId,
        slot: u32,
    },
    Proto2 {
        shape: ShapeId,
        middle: ObjId,
        middle_shape: ShapeId,
        holder: ObjId,
        holder_shape: ShapeId,
        slot: u32,
    },
    Primitive {
        tag: PrimCacheTag,
        realm: RealmId,
        holder: ObjId,
        holder_shape: ShapeId,
        slot: u32,
    },
    ArrayLength,
    StringLength,
    Global {
        realm: RealmId,
        shape: ShapeId,
        slot: u32,
        flags: PropFlags,
        epoch: usize,
        key: Value,
    },
    GlobalDict {
        realm: RealmId,
        shape: ShapeId,
        slot: u32,
        prop_key: PropKey,
        epoch: usize,
        key: Value,
    },
    ResolvedRef {
        realm: RealmId,
        shape: ShapeId,
        slot: u32,
        flags: PropFlags,
        key: Value,
    },
    ResolvedRefDict {
        realm: RealmId,
        shape: ShapeId,
        slot: u32,
        prop_key: PropKey,
        key: Value,
    },
    /// A global `let`, `const` or `class` binding, with the name a
    /// reference to it carries.
    GlobalLexical {
        realm: RealmId,
        epoch: usize,
        binding: VarRefId,
        writable: bool,
        key: Value,
    },
    /// An `Own` read entry for a key an exotic object can answer itself (see
    /// `cache::exotic_key`). Exotic objects can share an ordinary object's
    /// shape, so this entry answers only for an ordinary receiver. A variant
    /// of its own keeps that check off the hits for every other key. Writes
    /// need no such entry (see `cache::exotic_write_key`).
    OwnExoticKey {
        shape: ShapeId,
        slot: u32,
    },
    /// A `Proto1` entry for a key an exotic object can answer itself, which
    /// answers only for an ordinary receiver, as `OwnExoticKey` does. The fill
    /// checked the holder for the key, and the holder can't change kind.
    Proto1ExoticKey {
        shape: ShapeId,
        holder: ObjId,
        holder_shape: ShapeId,
        slot: u32,
    },
    // Last, so the other entries keep their tags.
    /// An add whose key is missing from the receiver's prototype `middle`.
    /// The next prototype, `middle_shape`'s, ends the chain or holds the key
    /// as writable data. Its identity follows from `middle_shape`, which is
    /// immutable, so only its shape is kept.
    #[cfg(feature = "inherited-adds")]
    TransitionChain {
        from_shape: ShapeId,
        to_shape: ShapeId,
        slot: u32,
        middle: ObjId,
        middle_shape: ShapeId,
        holder_shape: ShapeId,
    },
}

impl CompiledFunc {
    pub(crate) fn strict_at(&self, pc: u32) -> bool {
        self.strict
            || self
                .strict_ranges
                .iter()
                .any(|&(start, end)| start <= pc && pc < end)
    }

    pub(crate) fn key(&self, atom: sandbolt_bytecode::UnitAtom) -> PropKey {
        if let Some(index) = atom.dynamic_index() {
            self.metadata.atoms[index as usize]
        } else {
            PropKey::atom(crate::atom::Atom(atom.raw()))
        }
    }
}

impl Trace for CompiledFunc {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.metadata.trace(tracer);
        self.name.trace(tracer);
        self.source.trace(tracer);
        self.module.trace(tracer);
        self.eval.trace(tracer);
    }
}

#[derive(Debug)]
pub(crate) struct EvalEnvironment {
    pub bindings: TrackedVec<EvalBinding>,
    pub declarations: Option<EvalDeclarations>,
    pub special: Option<[Value; 3]>,
}

impl Trace for EvalEnvironment {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.bindings.trace(tracer);
        if let Some(declarations) = self.declarations {
            declarations.object.trace(tracer);
        }
        if let Some(special) = &self.special {
            special.as_slice().trace(tracer);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct EvalDeclarations {
    // Only this prefix can conflict with a sloppy eval declaration.
    pub end: usize,
    // `None` selects the global variable environment.
    pub object: Option<ObjId>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum EvalBinding {
    Cell {
        name: PropKey,
        id: VarRefId,
        kind: sandbolt_bytecode::VarKind,
        lexical: bool,
        writable: bool,
    },
    Object {
        id: ObjId,
        with: bool,
    },
}
impl Trace for EvalBinding {
    fn trace(&self, tracer: &Tracer<'_>) {
        match *self {
            Self::Cell { name, id, .. } => {
                name.trace(tracer);
                id.trace(tracer);
            }
            Self::Object { id, .. } => id.trace(tracer),
        }
    }
}
impl ArenaItem for BytecodeFunc {
    type Id = BcId;
}
impl Trace for BytecodeFunc {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.code.trace(tracer);
        self.constants.trace(tracer);
        self.compiled.trace(tracer);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
    pub callee: ObjId,
    pub realm: RealmId,
    pub(crate) caller_realm: RealmId,
    pub code: Option<BcId>,
    pub new_target: Option<ObjId>,
    pub pc: u32,
    pub base: u32,
    pub arg_count: u32,
    pub(crate) arg_slots: u32,
    pub(crate) capture_base: u32,
    pub(crate) floor: u32,
    pub(crate) last_pc: u32,
    pub(crate) fast_ip: u32,
    pub(crate) return_call: bool,
    pub(crate) require_object: bool,
    pub(crate) coroutine: Option<CoroId>,
}
impl Trace for CallFrame {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.callee.trace(tracer);
        self.realm.trace(tracer);
        self.caller_realm.trace(tracer);
        self.code.trace(tracer);
        self.new_target.trace(tracer);
        self.coroutine.trace(tracer);
    }
}

/// A call in tail position whose caller's frame is gone. The callee, `this`
/// and the arguments wait on the stack at `base`, where the caller's frame
/// started, and the callee is entered in `realm`, the caller's, which errors
/// thrown on entry belong to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TailCall {
    pub base: usize,
    pub count: usize,
    pub realm: RealmId,
}

/// The construction checks left after a tail call replaces a constructor or
/// a proxy's construct trap. A live `this` binding may be a varref if the
/// callee can initialize it by calling an escaped `super()` closure.
#[derive(Clone, Copy)]
pub(crate) enum ConstructionResult {
    Base(Value),
    Derived { this: Value, caller: RealmId },
    Proxy(RealmId),
}

impl Trace for ConstructionResult {
    fn trace(&self, tracer: &Tracer<'_>) {
        match *self {
            Self::Base(this) => this.trace(tracer),
            Self::Derived { this, caller } => {
                this.trace(tracer);
                caller.trace(tracer);
            }
            Self::Proxy(realm) => realm.trace(tracer),
        }
    }
}

#[derive(Debug)]
pub struct CoroutineState {
    pub realm: RealmId,
    pub frames: TrackedVec<CallFrame>,
    pub stack: TrackedVec<Value>,
    pub open_vars: TrackedVec<VarRefId>,
    pub(crate) owner: Option<ObjId>,
    pub(crate) kind: FunctionKind,
    pub(crate) status: CoroStatus,
    pub(crate) initial_call: bool,
    pub(crate) capability: [Value; 3],
    pub(crate) requests: TrackedDeque<CoroRequest>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CoroStatus {
    Running,
    Start,
    Yield,
    YieldStar,
    Await,
    AwaitReturn,
    Done,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CoroRequest {
    pub mode: u16,
    pub value: Value,
    pub capability: [Value; 3],
}

impl Trace for CoroRequest {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.value.trace(tracer);
        self.capability.as_slice().trace(tracer);
    }
}

impl ArenaItem for CoroutineState {
    type Id = CoroId;
}
impl Trace for CoroutineState {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.realm.trace(tracer);
        self.frames.trace(tracer);
        self.stack.trace(tracer);
        self.open_vars.trace(tracer);
        self.owner.trace(tracer);
        self.capability.as_slice().trace(tracer);
        self.requests.trace(tracer);
    }
}

#[derive(Debug, Default)]
pub struct ModuleRecord {
    pub realm: Option<RealmId>,
    pub namespace: Option<ObjId>,
    pub dependencies: TrackedVec<ModId>,
    pub exports: TrackedVec<Value>,
    pub(crate) lexical: TrackedVec<(PropKey, (VarRefId, bool))>,
    pub(crate) global_scope: bool,
    pub(crate) name: Option<PropKey>,
    pub(crate) attributes: u8,
    pub(crate) code: Option<BcId>,
    pub(crate) requests: TrackedVec<ModuleRequest>,
    pub(crate) imports: TrackedVec<ModuleImport>,
    pub(crate) export_bindings: TrackedVec<ModuleExport>,
    /// Built from `export_bindings` the first time an export is resolved.
    pub(crate) export_index: Option<ExportIndex>,
    pub(crate) namespace_bindings: TrackedVec<(PropKey, VarRefId)>,
    /// Finds a row of `namespace_bindings` by its key, once they are linked.
    pub(crate) namespace_index: Option<KeyIndex>,
    pub(crate) namespace_ref: Option<VarRefId>,
    pub(crate) deferred_namespace: Option<(ObjId, VarRefId)>,
    pub(crate) source_ref: Option<VarRefId>,
    pub(crate) meta: Option<ObjId>,
    pub(crate) status: ModuleStatus,
    pub(crate) has_await: bool,
    pub(crate) capability: Option<(Value, (Value, Value))>,
    pub(crate) evaluation_error: Option<Value>,
    pub(crate) pending_dependencies: usize,
    pub(crate) waiting_host: bool,
    pub(crate) eval_index: Option<usize>,
    pub(crate) eval_ancestor: usize,
    pub(crate) cycle_root: Option<ModId>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModuleStatus {
    #[default]
    Unlinked,
    Linking,
    Linked,
    Visiting,
    Waiting,
    Async,
    Evaluated,
    Error,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ModuleRequest {
    pub name: PropKey,
    pub attributes: u8,
    pub phase: sandbolt_bytecode::ImportPhase,
}
impl Trace for ModuleRequest {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.name.trace(tracer);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ModuleImport {
    pub name: Option<PropKey>,
    pub dependency: usize,
    pub slot: usize,
}
impl Trace for ModuleImport {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.name.trace(tracer);
    }
}

/// Where a module's `export_bindings` hold each name and each `export *`.
#[derive(Debug)]
pub(crate) struct ExportIndex {
    /// Finds the row of the local or indirect export with a name, the first if two share it.
    pub(crate) names: KeyIndex,
    pub(crate) stars: TrackedVec<usize>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ModuleExport {
    Local {
        name: PropKey,
        slot: usize,
    },
    Indirect {
        name: PropKey,
        dependency: usize,
        import_name: Option<PropKey>,
    },
    Star(usize),
}
impl ModuleExport {
    pub(crate) fn name(self) -> Option<PropKey> {
        match self {
            Self::Local { name, .. } | Self::Indirect { name, .. } => Some(name),
            Self::Star(_) => None,
        }
    }
}
impl Trace for ModuleExport {
    fn trace(&self, tracer: &Tracer<'_>) {
        match *self {
            Self::Local { name, .. } => name.trace(tracer),
            Self::Indirect {
                name, import_name, ..
            } => {
                name.trace(tracer);
                import_name.trace(tracer);
            }
            Self::Star(_) => {}
        }
    }
}
impl ArenaItem for ModuleRecord {
    type Id = ModId;
}
impl Trace for ModuleRecord {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.realm.trace(tracer);
        self.namespace.trace(tracer);
        self.dependencies.trace(tracer);
        self.exports.trace(tracer);
        self.name.trace(tracer);
        self.code.trace(tracer);
        self.requests.trace(tracer);
        self.imports.trace(tracer);
        self.export_bindings.trace(tracer);
        self.namespace_bindings.trace(tracer);
        self.namespace_ref.trace(tracer);
        self.deferred_namespace.trace(tracer);
        self.source_ref.trace(tracer);
        self.meta.trace(tracer);
        self.capability.trace(tracer);
        self.evaluation_error.trace(tracer);
        self.cycle_root.trace(tracer);
        for (key, (reference, _)) in self.lexical.iter() {
            key.trace(tracer);
            reference.trace(tracer);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum VarRefState {
    OpenStack(u32),
    OpenCoro { coro: CoroId, local: u32 },
    Closed(Value),
}

#[derive(Debug)]
pub struct VarRef {
    pub state: VarRefState,
}
impl ArenaItem for VarRef {
    type Id = VarRefId;
}
impl Trace for VarRef {
    fn trace(&self, tracer: &Tracer<'_>) {
        match self.state {
            VarRefState::OpenStack(_) => {}
            VarRefState::OpenCoro { coro, .. } => coro.trace(tracer),
            VarRefState::Closed(value) => value.trace(tracer),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Job {
    pub callback: ObjId,
    pub argument: Value,
    pub realm: RealmId,
}
impl Trace for Job {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.callback.trace(tracer);
        self.argument.trace(tracer);
        self.realm.trace(tracer);
    }
}

/// Backward jumps and calls between two polls of the interrupt handler. As
/// in QuickJS-ng, a hot loop polls it every so often rather than at every
/// iteration, which would cost more than the iteration. Each full collection
/// also ends with a poll.
pub(crate) const INTERRUPT_TICKS: u32 = 1000;

/// What a promise job or a resumed generator or async function counts
/// toward [`INTERRUPT_TICKS`], since each costs many backward jumps.
pub(crate) const HEAVY_TICKS: u32 = 50;

/// Why a running script stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The interrupt handler, an interrupt handle or a host panic.
    Interrupt,
    /// The engine's deadline passed.
    Deadline,
    /// The heap cap or the system allocator refused memory, and the engine
    /// ends the call rather than throw an error a script could catch.
    OutOfMemory,
}

impl Stop {
    /// What the host call that stopped returns, with where the script was.
    pub(crate) fn error(self, frames: Vec<crate::Frame>) -> crate::EngineError {
        match self {
            Self::Interrupt => crate::EngineError::Interrupted { frames },
            Self::Deadline => crate::EngineError::DeadlineExceeded { frames },
            Self::OutOfMemory => crate::EngineError::OutOfMemory { frames },
        }
    }
}

/// What stops a running script: the host's interrupt handler, a request
/// through an [`crate::api::InterruptHandle`], the engine's deadline, and a
/// host panic waiting to be resumed. Once one of them stops the script,
/// every poll reports it until the next entry point, so the stop passes
/// through host code that would swallow it. The engine's clock lives here
/// too, since the deadline is judged on it at each poll.
pub(crate) struct Interrupts {
    handler: Option<crate::api::InterruptHandler>,
    /// The handles' generation shifted left by one, with the low bit set
    /// while a request stands.
    requests: Option<Arc<AtomicU64>>,
    /// The first host panic of the call, kept for the gate to resume. It's
    /// a cell, so code that holds only a shared borrow, such as a tracer,
    /// stores a panic here the moment it catches it.
    panic: Cell<Option<Box<dyn Any + Send>>>,
    /// The message of a panic in the engine's own code during this call,
    /// which poisons the engine as the call ends.
    fault: Option<String>,
    raised: Option<Stop>,
    /// When calls stop, in the engine's time, until the host clears it.
    deadline: Option<Duration>,
    /// The host's clock, when it gave one, else the standard library's.
    clock: Option<Box<dyn crate::embed::Clock>>,
    /// The engine's own monotonic time, measured from the clock's.
    timeline: Timeline,
    /// Whether polls can report a stop, so ticks are counted at all.
    active: bool,
    /// Ticks left before [`Interrupts::tick`] polls.
    ticks: u32,
    /// Whether a host call is running code, which a stop can end. A
    /// collection polls only then. The call's entry point clears it
    /// however the call ends, unwinding included.
    running: bool,
}

impl Interrupts {
    pub(crate) fn new() -> Self {
        Self {
            handler: None,
            requests: None,
            panic: Cell::new(None),
            fault: None,
            raised: None,
            deadline: None,
            clock: None,
            timeline: Timeline::default(),
            active: false,
            ticks: INTERRUPT_TICKS,
            running: false,
        }
    }

    fn refresh(&mut self) {
        self.active = self.handler.is_some()
            || self.requests.is_some()
            || self.raised.is_some()
            || self.deadline.is_some();
        // A new source of stops is polled at the next tick.
        self.ticks = 1;
    }

    #[cfg(any(test, feature = "internal"))]
    pub(crate) fn set_handler(&mut self, handler: Option<crate::api::InterruptHandler>) {
        let mut handler = handler;
        self.swap_handler(&mut handler);
    }

    /// Replaces the handler, handing the one it replaces back through the
    /// slot, so the host's handler drops in the host's frame.
    pub(crate) fn swap_handler(&mut self, handler: &mut Option<crate::api::InterruptHandler>) {
        std::mem::swap(&mut self.handler, handler);
        self.raised = None;
        self.refresh();
    }

    /// The request word behind the engine's interrupt handles, made on
    /// first use, and its current generation.
    pub(crate) fn requests(&mut self) -> (Arc<AtomicU64>, u64) {
        if self.requests.is_none() {
            self.requests = Some(Arc::default());
            self.refresh();
        }
        let requests = self.requests.clone().unwrap();
        let generation = requests.load(Relaxed) >> 1;
        (requests, generation)
    }

    /// Drops a standing request and starts a new generation, so handles
    /// made before can't make another.
    pub(crate) fn clear_requests(&mut self) {
        if let Some(requests) = &self.requests {
            let next = (requests.load(Relaxed) >> 1).wrapping_add(1);
            requests.store(next << 1, Relaxed);
        }
        self.begin();
    }

    /// Forgets that the last run was stopped, as an entry point starts. A
    /// standing request still stops the new run.
    pub(crate) fn begin(&mut self) {
        if self.raised.is_some() {
            self.raised = None;
            self.refresh();
        }
    }

    /// Marks a host call as running code.
    pub(crate) fn start_run(&mut self) {
        self.running = true;
    }

    /// Marks the end of a host call, after which collections, such as one
    /// the host asks for, poll no more.
    pub(crate) fn end_run(&mut self) {
        self.running = false;
    }

    /// Whether a host call is running code.
    #[inline]
    pub(crate) fn running(&self) -> bool {
        self.running
    }

    /// Whether the code a host call runs must stop.
    #[inline]
    pub(crate) fn stopping(&self) -> bool {
        self.running && self.raised.is_some()
    }

    /// Polls once a full collection has finished, while a host call runs
    /// code. A collection costs far more than a poll, and a script can run
    /// many of them between two ticks, as when each statement or each round
    /// of a loop catches the out-of-memory error. The operation that
    /// collected checks [`Self::stopping`] afterwards and ends.
    pub(crate) fn after_collection(&mut self) {
        if self.running {
            self.poll();
        }
    }

    /// Whether a poll can report a stop. Code that would poll in a loop
    /// takes a faster path when it can't.
    #[inline]
    pub(crate) fn active(&self) -> bool {
        self.active
    }

    /// Whether a stop can come that only a poll sees, from the deadline or
    /// the interrupt handler. A request needs no poll, since it wakes a
    /// thread that waits for it.
    #[cfg(not(all(
        target_family = "wasm",
        target_os = "unknown",
        not(target_feature = "atomics")
    )))]
    pub(crate) fn seen_by_polls(&self) -> bool {
        self.deadline.is_some() || self.handler.is_some()
    }

    /// Whether a stop was reported since the last entry point.
    #[inline]
    pub(crate) fn raised(&self) -> bool {
        self.raised.is_some()
    }

    /// Why the running script stopped, if it did since the last entry point.
    pub(crate) fn stop(&self) -> Option<Stop> {
        self.raised
    }

    /// Records a stop that came from elsewhere.
    pub(crate) fn raise(&mut self) {
        self.raise_for(Stop::Interrupt);
    }

    /// Records a stop and why, unless one was already recorded.
    pub(crate) fn raise_for(&mut self, stop: Stop) {
        if self.raised.is_none() {
            self.raised = Some(stop);
            self.refresh();
        }
    }

    /// Keeps a host panic, untouched, for the gate to resume, and stops the
    /// script. The first panic is the one that resumes. A later one is
    /// forgotten, since dropping it would run the host's code.
    pub(crate) fn keep_panic(&mut self, payload: Box<dyn Any + Send>) {
        crate::panics::keep_first(self.panic.get_mut(), payload);
        self.raise();
    }

    /// What host code that ran under [`crate::panics::host`] returned: its
    /// value, or the interrupted error with its panic kept. Host code that
    /// went on after an engine fault ends the call here, however it
    /// returned, and what it returned drops as host code.
    pub(crate) fn keep<R>(&mut self, result: std::thread::Result<R>) -> JsResult<R> {
        match result {
            Err(payload) => {
                self.keep_panic(payload);
                Err(Abrupt::Interrupted)
            }
            Ok(value) if self.fault.is_some() => {
                if let Err(payload) = crate::panics::host(move || drop(value)) {
                    self.keep_panic(payload);
                }
                Err(Abrupt::Interrupted)
            }
            Ok(value) => Ok(value),
        }
    }

    pub(crate) fn take_panic(&mut self) -> Option<Box<dyn Any + Send>> {
        self.panic.take()
    }

    /// Where a host panic is kept, for code that holds only a shared
    /// borrow of the engine.
    pub(crate) fn kept(&self) -> &Cell<Option<Box<dyn Any + Send>>> {
        &self.panic
    }

    /// Where a host panic is kept.
    pub(crate) fn kept_mut(&mut self) -> &mut Option<Box<dyn Any + Send>> {
        self.panic.get_mut()
    }

    /// Records a panic in the engine's own code, which the gate turns into
    /// the call's error, and stops the script. The first one's message is
    /// the error's.
    pub(crate) fn fault(&mut self, payload: Box<dyn Any + Send>) {
        let message = crate::panics::message(payload);
        self.fault.get_or_insert(message);
        self.raise();
    }

    /// Whether a panic in the engine's own code stopped this call.
    #[inline]
    pub(crate) fn faulted(&self) -> bool {
        self.fault.is_some()
    }

    pub(crate) fn take_fault(&mut self) -> Option<String> {
        self.fault.take()
    }

    /// Runs host code. A panic in it stops the script uncatchably, so the
    /// VM unwinds its own frames, and the panic resumes when the engine
    /// returns to the host. A stop requested while the host code ran stops
    /// the script as it returns, and the value the host code returned drops
    /// as host code too.
    pub(crate) fn run_host<R>(&mut self, host: impl FnOnce() -> R) -> JsResult<R> {
        let result = crate::panics::host(host);
        let result = self.keep(result)?;
        if self.after_host() {
            let dropped = crate::panics::host(move || drop(result));
            self.keep(dropped)?;
            return Err(Abrupt::Interrupted);
        }
        Ok(result)
    }

    /// Whether the script must stop as host code returns. A request or an
    /// earlier stop counts at once, and the handler is ticked as for a call,
    /// so a costly handler isn't asked after every short host call.
    pub(crate) fn after_host(&mut self) -> bool {
        if self.raised.is_some() || self.requested() {
            self.raise();
            return true;
        }
        self.tick(1)
    }

    #[cfg(feature = "internal")]
    pub(crate) fn poll_after_host_return(&mut self) {
        // Returning from the host callback consumes one tick.
        self.ticks = 2;
    }

    /// Whether `weight` ticks can be counted without reaching a poll.
    #[inline]
    #[cfg(feature = "ctor-templates")]
    pub(crate) fn can_tick(&self, weight: u32) -> bool {
        !self.active || self.ticks > weight
    }

    /// Counts `weight` ticks that `can_tick` allowed, as `tick` would
    /// without polling.
    #[cfg(feature = "ctor-templates")]
    pub(crate) fn consume(&mut self, weight: u32) {
        if self.active {
            debug_assert!(self.ticks > weight);
            self.ticks -= weight;
        }
    }

    /// Counts `weight` ticks, a backward jump or a call being one, and polls
    /// every [`INTERRUPT_TICKS`] of them. Once a poll says stop, the next
    /// tick polls too.
    pub(crate) fn tick(&mut self, weight: u32) -> bool {
        if !self.active {
            return false;
        }
        if self.ticks > weight {
            self.ticks -= weight;
            return false;
        }
        let stop = self.poll();
        self.ticks = if stop { 1 } else { INTERRUPT_TICKS };
        stop
    }

    /// Whether the script must stop now.
    pub(crate) fn poll(&mut self) -> bool {
        if !self.active {
            return false;
        }
        if self.raised.is_some() {
            return true;
        }
        let stop = if self.requested() {
            Some(Stop::Interrupt)
        } else if self.past_deadline() {
            Some(Stop::Deadline)
        } else if self.ask_handler() {
            Some(Stop::Interrupt)
        } else {
            None
        };
        // A panic in the clock or the handler has raised its own stop.
        if let Some(stop) = stop {
            self.raise_for(stop);
        }
        stop.is_some()
    }

    /// Whether the deadline has passed on the engine's clock.
    fn past_deadline(&mut self) -> bool {
        let Some(deadline) = self.deadline else {
            return false;
        };
        let clock: &mut dyn crate::embed::Clock = match self.clock.as_mut() {
            Some(clock) => clock.as_mut(),
            None => &mut crate::embed::StdClock,
        };
        match crate::panics::host(|| clock.monotonic()) {
            Ok(reading) => self.timeline.at(reading) >= deadline,
            Err(payload) => {
                self.keep_panic(payload);
                true
            }
        }
    }

    /// Stops calls once `after` has passed on the engine's clock, from now
    /// until the host clears or moves it. A deadline too far off to count
    /// is none.
    pub(crate) fn set_deadline(&mut self, after: Duration) {
        // A clock that panics leaves the deadline as it was, and the gate
        // resumes the panic.
        let Ok(now) = self.engine_time() else {
            return;
        };
        self.deadline = now.checked_add(after);
        self.refresh();
    }

    pub(crate) fn clear_deadline(&mut self) {
        self.deadline = None;
        self.refresh();
    }

    /// Reads the clock, or the standard library's without one. The clock is
    /// host code, so a panic in it is kept for the gate to resume and stops
    /// the script, and while code runs a stop requested meanwhile stops it
    /// as the clock returns.
    pub(crate) fn read_clock<R>(
        &mut self,
        read: impl FnOnce(&mut dyn crate::embed::Clock) -> R,
    ) -> JsResult<R> {
        let clock: &mut dyn crate::embed::Clock = match self.clock.as_mut() {
            Some(clock) => clock.as_mut(),
            None => &mut crate::embed::StdClock,
        };
        let read = crate::panics::host(|| read(clock));
        let value = self.keep(read)?;
        if self.running && self.after_host() {
            return Err(Abrupt::Interrupted);
        }
        Ok(value)
    }

    /// Whether the engine reads the standard library's clock.
    #[inline]
    pub(crate) fn std_clock(&self) -> bool {
        self.clock.is_none()
    }

    /// The engine's monotonic time: the clock's, counted from where it
    /// stood when the engine started or took the clock, and never going
    /// back, even if the clock does.
    pub(crate) fn engine_time(&mut self) -> JsResult<Duration> {
        let reading = self.read_clock(|clock| clock.monotonic())?;
        Ok(self.timeline.at(reading))
    }

    /// Starts the engine's time at zero from `base`, the reading of the
    /// clock it starts with.
    pub(crate) fn start_timeline(&mut self, base: Duration) {
        self.timeline = Timeline {
            base,
            offset: Duration::ZERO,
            last: Duration::ZERO,
        };
    }

    /// The engine's time at a reading the clock already gave.
    pub(crate) fn time_at(&mut self, reading: Duration) -> Duration {
        self.timeline.at(reading)
    }

    /// Takes out the host's clock and interrupt handler, for the engine to
    /// drop each as host code.
    pub(crate) fn take_host_values(
        &mut self,
    ) -> (
        Option<Box<dyn crate::embed::Clock>>,
        Option<crate::api::InterruptHandler>,
    ) {
        (self.clock.take(), self.handler.take())
    }

    /// Takes the clock the engine started with, whose readings it already
    /// has, without reading it again. The slot gets back the clock it
    /// replaces, so the host's clock drops in the host's frame.
    pub(crate) fn install_clock(&mut self, clock: &mut Option<Box<dyn crate::embed::Clock>>) {
        std::mem::swap(&mut self.clock, clock);
    }

    /// Replaces the clock, or returns to the standard library's with `None`.
    /// The engine's time goes on from the last time it read, without asking
    /// the old clock, which may be why the host replaces it. The new clock is
    /// read before it's in place, so a panic in it leaves the old one. The
    /// slot gets back the clock it replaces, so the host's clock drops in
    /// the host's frame.
    pub(crate) fn set_clock(&mut self, clock: &mut Option<Box<dyn crate::embed::Clock>>) {
        let base = crate::panics::host(|| match clock.as_mut() {
            Some(clock) => clock.monotonic(),
            None => crate::embed::Clock::monotonic(&mut crate::embed::StdClock),
        });
        let Ok(base) = self.keep(base) else {
            return;
        };
        std::mem::swap(&mut self.clock, clock);
        let now = self.timeline.last;
        self.timeline = Timeline {
            base,
            offset: now,
            last: now,
        };
    }

    pub(crate) fn requested(&self) -> bool {
        self.requests
            .as_ref()
            .is_some_and(|requests| requests.load(Relaxed) & 1 != 0)
    }

    fn ask_handler(&mut self) -> bool {
        let Some(handler) = self.handler.as_mut() else {
            return false;
        };
        match crate::panics::host(handler) {
            Ok(stop) => stop,
            Err(payload) => {
                self.keep_panic(payload);
                true
            }
        }
    }
}

/// How the engine's monotonic time follows the clock's: `offset` plus what
/// the clock has counted since `base`, and never less than `last`.
#[derive(Clone, Copy, Debug, Default)]
struct Timeline {
    base: Duration,
    offset: Duration,
    last: Duration,
}

impl Timeline {
    fn at(&mut self, reading: Duration) -> Duration {
        let now = self
            .offset
            .saturating_add(reading.saturating_sub(self.base))
            .max(self.last);
        self.last = now;
        now
    }
}

/// Where pending exceptions were thrown, each record innermost frame first.
/// Code that runs script while an exception waits, such as closing an
/// iterator, sets the waiting record aside and keeps its own above it, so
/// the collector sees both.
#[derive(Debug, Default)]
pub(crate) struct ThrownFrames {
    frames: Vec<crate::object::ErrorFrame>,
    /// Where the current record starts.
    base: usize,
}

impl ThrownFrames {
    pub(crate) fn current(&self) -> &[crate::object::ErrorFrame] {
        &self.frames[self.base..]
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.frames.len() == self.base
    }

    pub(crate) fn clear(&mut self) {
        self.frames.truncate(self.base);
    }

    pub(crate) fn record(&mut self, frames: impl Iterator<Item = crate::object::ErrorFrame>) {
        self.clear();
        self.frames.extend(frames);
    }

    /// Sets the current record aside and starts an empty one, until
    /// [`Self::restore`] with the mark this returns.
    pub(crate) fn set_aside(&mut self) -> usize {
        std::mem::replace(&mut self.base, self.frames.len())
    }

    pub(crate) fn restore(&mut self, mark: usize) {
        self.frames.truncate(self.base);
        self.base = mark;
    }
}

impl Trace for ThrownFrames {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.frames.as_slice().trace(tracer);
    }
}

pub struct VmState {
    pub(crate) stack: TrackedVec<Value>,
    pub(crate) frames: TrackedVec<CallFrame>,
    /// The values behind the dynamic property keys in lists that native code
    /// holds, so a collection keeps those keys. A list can be as long as an
    /// object has properties, so these roots count against the heap, where
    /// the stack's would count against its budget for calls. A
    /// [`crate::root::RootScope`] drops the ones made inside it.
    pub(crate) key_roots: TrackedVec<Value>,
    /// A call in tail position that has replaced the frame that made it, for
    /// [`crate::ops::call::drive`] to enter.
    pub(crate) tail_call: Option<TailCall>,
    /// Pending construction results, keyed by operand base and frame index.
    /// Ordinary calls and tail calls outside construction need no entry.
    pub(crate) construction_results: TrackedVec<((u32, usize), ConstructionResult)>,
    pub(crate) reentry_depth: usize,
    /// The native stack address where the outermost call from the host
    /// into the engine began, while one runs.
    pub(crate) native_base: Option<usize>,
    /// The bytes of native stack the engine's own recursion may use below
    /// that call: callbacks from built-ins into script, and parsing and
    /// compiling nested source.
    pub(crate) native_stack: usize,
    pub(crate) exception: Option<Value>,
    pub(crate) oom_thrown: bool,
    /// How many refused allocations or compiles have ended in the
    /// out-of-memory error since the engine started.
    pub(crate) oom_count: u64,
    /// Whether running out of memory ends the call, as an interrupt does,
    /// rather than throwing the out-of-memory error.
    pub(crate) oom_stops: bool,
    pub(crate) stack_capture: Option<(Value, Option<Value>)>,
    pub(crate) interrupts: Interrupts,
    pub can_block: bool,
    pub limits: EngineLimits,
    /// Where the pending exception was thrown, innermost first and at most
    /// as many frames as an error's stack keeps. Each holds a code position
    /// and a name, and the host's error turns them into text.
    pub(crate) thrown_frames: ThrownFrames,
    /// Where the script was when a stop reached it, for the host's error.
    pub(crate) stop_frames: Vec<crate::Frame>,
    pub(crate) module_loader: Option<Arc<dyn crate::embed::ModuleLoader>>,
    pub(crate) resolution_failed: bool,
    pub(crate) global_lexical_epoch: usize,
    pub(crate) random: crate::builtins::num_date::math::RandomStream,
    /// The host's random source, when it set one, for `Math.random`.
    pub(crate) random_source: Option<crate::api::RandomSource>,
}

impl VmState {
    pub(crate) fn new(limits: EngineLimits) -> Self {
        Self {
            stack: TrackedVec::new(),
            frames: TrackedVec::new(),
            key_roots: TrackedVec::new(),
            tail_call: None,
            construction_results: TrackedVec::new(),
            reentry_depth: 0,
            native_base: None,
            native_stack: sandbolt_syntax::DEFAULT_NATIVE_STACK,
            exception: None,
            oom_thrown: false,
            oom_count: 0,
            oom_stops: false,
            stack_capture: None,
            interrupts: Interrupts::new(),
            can_block: false,
            limits,
            thrown_frames: ThrownFrames::default(),
            stop_frames: Vec::new(),
            module_loader: None,
            resolution_failed: false,
            global_lexical_epoch: 0,
            random: crate::builtins::num_date::math::RandomStream::new(),
            random_source: None,
        }
    }

    /// Reads the engine's clock, see [`Interrupts::read_clock`].
    pub(crate) fn read_clock<R>(
        &mut self,
        read: impl FnOnce(&mut dyn crate::embed::Clock) -> R,
    ) -> JsResult<R> {
        self.interrupts.read_clock(read)
    }

    /// The engine's monotonic time, see [`Interrupts::engine_time`].
    pub(crate) fn engine_time(&mut self) -> JsResult<Duration> {
        self.interrupts.engine_time()
    }

    /// Counts a refused allocation or compile that ends in the out-of-memory
    /// error. Once the running code is stopping, the stop replaces the
    /// error, which then doesn't count.
    pub(crate) fn count_oom(&mut self) {
        if !self.interrupts.raised() {
            self.oom_count += 1;
        }
    }

    pub(crate) fn take_construction_result(
        &mut self,
        base: u32,
        index: usize,
    ) -> Option<ConstructionResult> {
        if self
            .construction_results
            .last()
            .is_some_and(|&(key, _)| key == (base, index))
        {
            return self.construction_results.pop().map(|(_, result)| result);
        }
        None
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn stack_len(&self) -> usize {
        self.stack.len()
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn reentry_depth(&self) -> usize {
        self.reentry_depth
    }

    pub(crate) fn check_budget(&self, values: usize, frames: usize, reentries: usize) -> bool {
        self.check_budget_at(self.stack.len(), values, frames, reentries)
    }

    #[inline]
    pub(crate) fn check_budget_at(
        &self,
        stack_len: usize,
        values: usize,
        frames: usize,
        reentries: usize,
    ) -> bool {
        let usage = stack_len
            .saturating_add(values)
            .saturating_mul(size_of::<Value>())
            .saturating_add(
                self.frames
                    .len()
                    .saturating_add(frames)
                    .saturating_mul(size_of::<CallFrame>()),
            )
            .saturating_add(
                self.reentry_depth
                    .saturating_add(reentries)
                    .saturating_mul(REENTRY_COST),
            );
        usage <= self.limits.stack_bytes
            && self.reentry_depth.saturating_add(reentries) <= MAX_REENTRY_DEPTH
            && (reentries == 0 || self.native_room() > 0)
    }

    /// The bytes of native stack the engine's recursion has left below the
    /// outermost call from the host, or all of them outside one.
    pub(crate) fn native_room(&self) -> usize {
        let used = self.native_base.map_or(0, |base| {
            base.saturating_sub(sandbolt_syntax::stack_address())
        });
        self.native_stack.saturating_sub(used)
    }
}
