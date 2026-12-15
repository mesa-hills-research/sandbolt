use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, Weak};

use crate::arena::{Arena, ArenaItem};
use crate::atom::{AtomTable, KeyKind, PropKey};
use crate::gc::{Trace, Tracer};
use crate::hash::mix64;
use crate::ledger::{AllocResult, HeapCharge, HeapLedger, TrackedVec};
use crate::object::{Accessor, HashIndex, JsObject, ObjectFlags, ObjectKind, PropSlots, WeakKey};
use crate::realm::Realm;
use crate::shape::Shape;
use crate::string::{JsString, StringUnits};
use crate::symbol::{SymbolData, SymbolDescription, SymbolRegistry, WellKnown};
use crate::value::*;
use crate::vm::{BytecodeFunc, CoroutineState, ModuleRecord, VarRef};

#[derive(Debug, Default)]
pub struct BigIntData {
    pub negative: bool,
    pub limbs: BigIntLimbs,
}
impl ArenaItem for BigIntData {
    type Id = BigIntId;
}
impl Trace for BigIntData {
    fn trace(&self, _: &Tracer<'_>) {}
}

pub enum BigIntLimbs {
    Inline {
        len: u8,
        words: [u32; Self::INLINE_LEN],
    },
    Heap(TrackedVec<u32>),
}

impl BigIntLimbs {
    pub(crate) const INLINE_LEN: usize = 8;

    pub(crate) fn inline(words: &[u32]) -> Self {
        let mut inline = [0; Self::INLINE_LEN];
        inline[..words.len()].copy_from_slice(words);
        Self::Inline {
            len: words.len() as u8,
            words: inline,
        }
    }
}

impl Default for BigIntLimbs {
    fn default() -> Self {
        Self::inline(&[])
    }
}

impl std::fmt::Debug for BigIntLimbs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

impl std::ops::Deref for BigIntLimbs {
    type Target = [u32];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Inline { len, words } => &words[..usize::from(*len)],
            Self::Heap(words) => words,
        }
    }
}

impl From<TrackedVec<u32>> for BigIntLimbs {
    fn from(words: TrackedVec<u32>) -> Self {
        if words.len() <= Self::INLINE_LEN {
            Self::inline(&words)
        } else {
            Self::Heap(words)
        }
    }
}

pub(crate) struct PersistentRoot(pub Value);
impl ArenaItem for PersistentRoot {
    type Id = PersistentId;
    const ROOTS: bool = true;
}
impl Trace for PersistentRoot {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.0.trace(tracer);
    }
}

pub(crate) struct PersistentReleases {
    pending: TrackedVec<PersistentId>,
    live: usize,
    _charge: HeapCharge,
}

impl PersistentReleases {
    pub(crate) fn release(&mut self, pending: Option<PersistentId>) {
        self.live -= 1;
        if let Some(id) = pending {
            self.pending.push_reserved(id);
        }
    }
}

#[derive(Clone, Copy)]
struct EmptyShape {
    proto: ObjId,
    id: ShapeId,
    hash: u64,
}

struct EmptyShapeCache {
    null: Option<ShapeId>,
    entries: TrackedVec<EmptyShape>,
    index: HashIndex,
    seed: u64,
}

impl EmptyShapeCache {
    fn new(ledger: &HeapLedger) -> Self {
        Self {
            null: None,
            entries: TrackedVec::new(),
            index: HashIndex::default(),
            seed: ledger.table_seed(),
        }
    }

    fn hash(&self, proto: ObjId) -> u64 {
        mix64(self.seed ^ (u64::from(proto.index()) << 16) ^ u64::from(proto.generation()))
    }
}

#[derive(Clone, Copy)]
struct RopeJoin {
    operands: (StrId, StrId),
    result: StrId,
}

/// Tells heaps apart, even heaps that share a ledger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HeapId(u64);

impl HeapId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Relaxed))
    }

    /// The id with a slot's recycle count in the top byte, which ids leave clear until the
    /// process has made 2^56 heaps.
    pub(crate) fn with_count(self, recycled: u8) -> u64 {
        self.0 | (u64::from(recycled) << 56)
    }

    /// The recycle count in `word` if it holds this id.
    pub(crate) fn count_in(self, word: u64) -> Option<u8> {
        (word & ((1 << 56) - 1) == self.0).then_some((word >> 56) as u8)
    }
}

/// A heap's allocation account and collection schedule. Heaps may share the
/// account, but each heap decides when to collect.
pub struct HeapBudget {
    ledger: HeapLedger,
    ceiling: usize,
    dedicated: bool,
    gc_threshold: Cell<usize>,
    gc_allocated: Cell<usize>,
}

impl HeapBudget {
    const DEDICATED_GROWTH: usize = 1024 * 1024;

    pub(crate) fn new(ledger: HeapLedger) -> Self {
        let ceiling = ledger.limit_bytes() - ledger.reserve_bytes();
        let dedicated = !ledger.is_shared();
        let (used, initial_budget) = if dedicated {
            // Limit arena growth before the first full trace, too.
            (ledger.used_bytes(), Self::DEDICATED_GROWTH)
        } else {
            (0, 2 * 1024 * 1024)
        };
        Self {
            ledger,
            ceiling,
            dedicated,
            gc_threshold: Cell::new(ceiling.min(initial_budget)),
            gc_allocated: Cell::new(used),
        }
    }

    #[cfg(feature = "internal")]
    pub fn gc_threshold(&self) -> usize {
        self.gc_threshold.get()
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn set_gc_threshold(&self, bytes: usize) {
        self.gc_threshold.set(bytes);
    }

    #[inline]
    pub(crate) fn note_slot_allocation(&self, bytes: usize) {
        self.gc_allocated
            .set(self.gc_allocated.get().saturating_add(bytes));
    }

    #[inline]
    pub(crate) fn should_collect(&self) -> bool {
        let threshold = self.gc_threshold.get();
        threshold < self.ceiling
            && (self.gc_allocated.get() >= threshold
                || self.dedicated && self.ledger.used_bytes() >= threshold)
    }

    pub(crate) fn after_collection(&self, slack: usize) {
        // A shared account counts bytes from other heaps too. Use this
        // heap's arena activity to pace collection. A failed charge still
        // requests a collection.
        let (used, min_growth) = if self.dedicated {
            // A small live heap still needs enough work to amortize a full trace.
            (self.ledger.used_bytes(), Self::DEDICATED_GROWTH)
        } else {
            (0, 512 * 1024)
        };
        let live = used.saturating_sub(slack);
        self.gc_threshold
            .set(used.saturating_add(live.max(min_growth)).min(self.ceiling));
        self.gc_allocated.set(used);
    }
}

impl Deref for HeapBudget {
    type Target = HeapLedger;

    fn deref(&self) -> &Self::Target {
        &self.ledger
    }
}

pub struct Heap {
    pub ledger: HeapBudget,
    pub(crate) id: HeapId,
    pub objects: Arena<JsObject>,
    pub strings: Arena<JsString>,
    pub shapes: Arena<Shape>,
    pub symbols: Arena<SymbolData>,
    pub bigints: Arena<BigIntData>,
    pub bytecode: Arena<BytecodeFunc>,
    pub modules: Arena<ModuleRecord>,
    pub var_refs: Arena<VarRef>,
    pub accessors: Arena<Accessor>,
    pub coroutines: Arena<CoroutineState>,
    pub realms: Arena<Realm>,
    pub atoms: AtomTable,
    pub symbol_registry: SymbolRegistry,
    pub(crate) persistent_roots: Arena<PersistentRoot>,
    persistent_releases: Option<Arc<Mutex<PersistentReleases>>>,
    /// The targets of `WeakRef`s made or read during the running job.
    pub(crate) kept_objects: crate::payloads::WeakEntries<WeakKey>,
    /// The entries of every FinalizationRegistry not yet swept, each of
    /// which a collection may turn into a cleanup job.
    pub(crate) registrations: usize,
    pub(crate) collections: usize,
    pub(crate) trace_epoch: u64,
    empty_shapes: EmptyShapeCache,
    // Weak IDs, newest first. The collector does not trace these.
    rope_joins: [Option<RopeJoin>; 2],
    pub(crate) building_shapes: bool,
    /// Code units that comparisons and hashes read since the last tick
    /// toward a poll for a stop, which counts them as work.
    read_units: Cell<usize>,
    /// The content hashes of long strings, once computed.
    pub(crate) long_hashes: RefCell<LongHashes>,
    /// The host's state, set through `JsEngine::set_state`.
    pub(crate) state: crate::host::EngineState,
}

impl Drop for Heap {
    /// Runs the remaining host object finalizers and drops the host's
    /// state. Each runs under a separate panic handler. The first panic
    /// resumes afterward unless the thread is already unwinding. In that
    /// case the payload is forgotten. This handles a bare runtime. An
    /// engine has already released these values (see `Gated`).
    fn drop(&mut self) {
        let mut first = None;
        self.release_host_values(&mut first);
        crate::panics::resume_unless_unwinding(first);
    }
}

impl Heap {
    /// Drops the host's state and the host objects and functions still
    /// alive, each under its own catch, keeping the first panic in `first`.
    pub(crate) fn release_host_values(
        &mut self,
        first: &mut Option<Box<dyn std::any::Any + Send>>,
    ) {
        self.state.clear(first);
        self.objects.remove_where(
            |object| object.data.runs_host_code(),
            |object| crate::host::release_host_object(object, first),
        );
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn new(limit: usize) -> AllocResult<Self> {
        let ledger = HeapLedger::new(limit, (limit / 32).min(4096))?;
        Self::with_ledger(ledger)
    }

    pub fn with_ledger(ledger: HeapLedger) -> AllocResult<Self> {
        let kept_objects = crate::payloads::WeakEntries::new(&ledger);
        let empty_shapes = EmptyShapeCache::new(&ledger);
        let long_hashes = RefCell::new(LongHashes::new(&ledger));
        let atoms = AtomTable::new(&ledger);
        let symbol_registry = SymbolRegistry::new(&ledger);
        let mut heap = Self {
            ledger: HeapBudget::new(ledger),
            id: HeapId::next(),
            objects: Arena::new(),
            strings: Arena::new(),
            shapes: Arena::new(),
            symbols: Arena::new(),
            bigints: Arena::new(),
            bytecode: Arena::new(),
            modules: Arena::new(),
            var_refs: Arena::new(),
            accessors: Arena::new(),
            coroutines: Arena::new(),
            realms: Arena::new(),
            atoms,
            symbol_registry,
            persistent_roots: Arena::new(),
            persistent_releases: None,
            kept_objects,
            registrations: 0,
            collections: 0,
            trace_epoch: 0,
            empty_shapes,
            rope_joins: [None; 2],
            building_shapes: false,
            read_units: Cell::new(0),
            long_hashes,
            state: Default::default(),
        };
        for symbol in WellKnown::ALL {
            heap.symbol_registry.insert(
                &mut heap.symbols,
                &heap.strings,
                &heap.ledger,
                SymbolDescription::WellKnown(symbol),
                false,
                false,
            )?;
        }
        Ok(heap)
    }

    pub(crate) fn persist(
        &mut self,
        value: Value,
    ) -> AllocResult<(PersistentId, Weak<Mutex<PersistentReleases>>)> {
        self.persistent_roots.try_reserve_slot(&self.ledger)?;
        if self.persistent_releases.is_none() {
            let bytes = size_of::<Mutex<PersistentReleases>>() + 2 * size_of::<usize>();
            let charge = HeapCharge::new(&self.ledger, bytes)?;
            self.persistent_releases = Some(Arc::new(Mutex::new(PersistentReleases {
                pending: TrackedVec::new(),
                live: 0,
                _charge: charge,
            })));
        }
        let owner = self.persistent_releases.as_ref().unwrap();
        let mut queue = owner.lock().unwrap();
        // Every live token has a reserved place for its id when dropped.
        let additional = queue.live + 1;
        queue.pending.try_reserve(&self.ledger, additional)?;
        let id = self.persistent_roots.insert_reserved(PersistentRoot(value));
        queue.live += 1;
        Ok((id, Arc::downgrade(owner)))
    }

    pub(crate) fn drain_persistent_releases(&mut self) {
        if let Some(owner) = &self.persistent_releases {
            let mut queue = owner.lock().unwrap();
            #[cfg(any(test, feature = "internal"))]
            crate::panics::reach(crate::panics::PanicPoint::HeldLock);
            while let Some(id) = queue.pending.pop() {
                self.persistent_roots.remove(id);
            }
        }
    }

    /// Whether every cell `value` names is alive.
    pub(crate) fn holds(&self, value: Value) -> bool {
        match value.decode() {
            ValueKind::Object(id) => self.objects.get_weak(id).is_some(),
            ValueKind::String(id) => self.strings.get_weak(id).is_some(),
            ValueKind::Symbol(id) => self.symbols.get_weak(id).is_some(),
            ValueKind::BigInt(id) => self.bigints.get_weak(id).is_some(),
            ValueKind::Bytecode(id) => self.bytecode.get_weak(id).is_some(),
            ValueKind::Module(id) => self.modules.get_weak(id).is_some(),
            ValueKind::VarRef(id) => self.var_refs.get_weak(id).is_some(),
            ValueKind::Accessor(id) => self.accessors.get_weak(id).is_some(),
            ValueKind::BindingKey(_, _) => false,
            ValueKind::Float64(_)
            | ValueKind::Int32(_)
            | ValueKind::Bool(_)
            | ValueKind::Null
            | ValueKind::Undefined
            | ValueKind::Uninitialized
            | ValueKind::Empty
            | ValueKind::ShortBigInt(_)
            | ValueKind::CatchOffset(_) => true,
        }
    }

    /// Whether `value` still names the cell it named when its slot had been recycled `recycled`
    /// times. A dead cell's id fails on its generation, and a recycled slot on its count.
    pub(crate) fn still_holds(&self, value: Value, recycled: u8) -> bool {
        self.holds(value) && self.recycled(value) == recycled
    }

    /// How many times the slot of the cell `value` names came back from retirement.
    pub(crate) fn recycled(&self, value: Value) -> u8 {
        match value.decode() {
            ValueKind::Object(id) => self.objects.recycled(id),
            ValueKind::String(id) => self.strings.recycled(id),
            ValueKind::Symbol(id) => self.symbols.recycled(id),
            ValueKind::BigInt(id) => self.bigints.recycled(id),
            ValueKind::Bytecode(id) => self.bytecode.recycled(id),
            ValueKind::Module(id) => self.modules.recycled(id),
            ValueKind::VarRef(id) => self.var_refs.recycled(id),
            ValueKind::Accessor(id) => self.accessors.recycled(id),
            _ => 0,
        }
    }

    /// Returns the error kind if `value` is a realm's own out-of-memory or
    /// stack-overflow error ([`ErrorKind::Internal`] or
    /// [`ErrorKind::Range`]).
    pub(crate) fn emergency_kind(&self, value: Value) -> Option<crate::object::ErrorKind> {
        let object = self.objects.get_weak(value.as_object()?)?;
        if !object.flags.contains(ObjectFlags::EMERGENCY) {
            return None;
        }
        match &object.data {
            crate::object::ObjectData::Error(error) => Some(error.kind),
            _ => None,
        }
    }

    pub fn collection_count(&self) -> usize {
        self.collections
    }
    #[inline]
    pub fn object(&self, id: ObjId) -> &JsObject {
        self.objects.get(id).expect("missing object")
    }
    #[inline]
    pub fn string(&self, id: StrId) -> &JsString {
        self.strings.get(id).expect("missing string")
    }
    pub(crate) fn recent_rope_join(&mut self, left: StrId, right: StrId) -> Option<StrId> {
        let operands = (left, right);
        let index = self
            .rope_joins
            .iter()
            .position(|entry| entry.is_some_and(|join| join.operands == operands))?;
        let result = self.rope_joins[index].unwrap().result;
        self.strings.get_weak(result)?;
        self.rope_joins.swap(0, index);
        Some(result)
    }

    pub(crate) fn remember_rope_join(&mut self, left: StrId, right: StrId, result: StrId) {
        self.rope_joins[1] = self.rope_joins[0];
        self.rope_joins[0] = Some(RopeJoin {
            operands: (left, right),
            result,
        });
    }

    pub(crate) fn clear_rope_joins(&mut self) {
        self.rope_joins = [None; 2];
    }

    pub fn shape(&self, id: ShapeId) -> &Shape {
        self.shapes.get(id).expect("missing shape")
    }
    pub fn realm(&self, id: RealmId) -> &Realm {
        self.realms.get(id).expect("missing realm")
    }
    /// Returns the atom table's content hash for a string longer than
    /// [`crate::string::POLL_UNITS`] units. Later requests for the same
    /// string use the cached hash if it's still available. This method
    /// doesn't poll while hashing, so callers that can poll compute the
    /// hash first with `ExecCtx::long_string_hash`.
    pub(crate) fn long_string_hash(&self, id: StrId) -> u64 {
        if let Some(hash) = self.long_hashes.borrow().get(id) {
            return hash;
        }
        self.note_reads(self.string(id).len() as usize);
        #[cfg(test)]
        LONG_HASH_UNITS.with(|units| units.set(units.get() + self.string(id).len() as usize));
        let hash = self.atoms.string_hash(&self.strings, id);
        self.remember_long_hash(id, hash);
        hash
    }

    /// Returns the same content hash as [`Self::long_string_hash`]. On a
    /// cache miss, reads the string one run at a time and polls
    /// `interrupts` every 64 K units. The number of polls stays
    /// proportional to the work even if the table can't keep the hash.
    #[cold]
    #[inline(never)]
    pub(crate) fn long_string_hash_polled(
        &self,
        id: StrId,
        interrupts: &mut crate::vm::Interrupts,
    ) -> AllocResult<u64> {
        if let Some(hash) = self.long_hashes.borrow().get(id) {
            return Ok(hash);
        }
        #[cfg(test)]
        LONG_HASH_UNITS.with(|units| units.set(units.get() + self.string(id).len() as usize));
        let mut hasher = self.atoms.content_hasher(self.string(id).len());
        crate::string::for_each_run(&self.strings, interrupts, id, |run| hasher.chunk(run))?;
        let hash = hasher.finish();
        self.remember_long_hash(id, hash);
        Ok(hash)
    }

    /// Keeps `hash` as long string `id`'s content hash. Where the heap has
    /// no room for another, it takes the place of one kept already.
    pub(crate) fn remember_long_hash(&self, id: StrId, hash: u64) {
        self.long_hashes
            .borrow_mut()
            .insert_or_replace(&self.ledger, id, hash);
    }

    /// Counts `units` that a comparison or a hash read toward the next poll
    /// for a stop.
    pub(crate) fn note_reads(&self, units: usize) {
        self.read_units
            .set(self.read_units.get().saturating_add(units));
    }

    /// Whether enough units were read since the last tick to count.
    #[inline]
    pub(crate) fn reads_due(&self) -> bool {
        self.read_units.get() >= 64
    }

    /// Counts one tick per 64 units read since the last call. This gives
    /// roughly one poll per 64 K units.
    pub(crate) fn take_read_ticks(&self) -> u32 {
        u32::try_from(self.read_units.take() / 64).unwrap_or(u32::MAX)
    }

    pub fn string_units(&self, id: StrId) -> StringUnits<'_> {
        StringUnits::new(&self.strings, id)
    }
    pub fn array_index(&self, key: PropKey) -> Option<u32> {
        self.atoms.array_index(&self.strings, key)
    }

    pub fn weak_key(&self, value: Value) -> Option<WeakKey> {
        match value.decode() {
            ValueKind::Object(id) => {
                self.object(id);
                Some(WeakKey::Object(id))
            }
            ValueKind::Symbol(id) => {
                (!self.symbols.get(id)?.is_registered).then_some(WeakKey::Symbol(id))
            }
            _ => None,
        }
    }

    pub(crate) fn empty_shape(&mut self, proto: Option<ObjId>) -> AllocResult<ShapeId> {
        let cache = &mut self.empty_shapes;
        let Some(proto) = proto else {
            if let Some(id) = cache.null {
                return Ok(id);
            }
            let id = self.shapes.insert(&self.ledger, Shape::empty(None))?;
            cache.null = Some(id);
            return Ok(id);
        };
        let hash = cache.hash(proto);
        if let Some(row) = cache
            .index
            .find(hash, |row| cache.entries[row].proto == proto)
        {
            return Ok(cache.entries[row].id);
        }
        cache.entries.try_reserve(&self.ledger, 1)?;
        cache.index.reserve(&self.ledger)?;
        let id = self
            .shapes
            .insert(&self.ledger, Shape::empty(Some(proto)))?;
        cache.index.insert(hash, cache.entries.len());
        cache.entries.push_reserved(EmptyShape { proto, id, hash });
        Ok(id)
    }

    /// The live empty shape objects with this prototype share, if there is one.
    #[cfg(feature = "ctor-templates")]
    pub(crate) fn existing_empty_shape(&self, proto: ObjId) -> Option<ShapeId> {
        let cache = &self.empty_shapes;
        let hash = cache.hash(proto);
        let row = cache
            .index
            .find(hash, |row| cache.entries[row].proto == proto)?;
        let id = cache.entries[row].id;
        self.shapes.get_weak(id).is_some().then_some(id)
    }

    pub(crate) fn prune_empty_shapes(&mut self) {
        let cache = &mut self.empty_shapes;
        if cache.null.is_some_and(|id| !self.shapes.is_marked(id)) {
            cache.null = None;
        }
        let mut to = 0;
        for from in 0..cache.entries.len() {
            let entry = cache.entries[from];
            if self.shapes.is_marked(entry.id) && self.objects.is_marked(entry.proto) {
                if from != to {
                    cache.index.relocate(entry.hash, from, to);
                    cache.entries[to] = entry;
                }
                to += 1;
            } else {
                cache.index.remove(entry.hash, |row| row == from);
            }
        }
        cache.entries.truncate(to);
    }

    pub(crate) fn insert_object(
        &mut self,
        proto: Option<ObjId>,
        flags: ObjectFlags,
        kind: ObjectKind,
    ) -> AllocResult<ObjId> {
        let shape = self.empty_shape(proto)?;
        self.objects.insert(
            &self.ledger,
            JsObject::new(shape, PropSlots::new(), flags, kind),
        )
    }

    pub(crate) fn finish_bootstrap_shapes(&mut self) {
        self.building_shapes = false;
        let ledger = self.ledger.clone();
        self.shapes
            .for_each_live_mut(|shape, _| shape.clear_building(&ledger));
        self.objects.for_each_live_mut(|object, _| {
            let len = object.props().len();
            object.props_mut().shrink_to(&ledger, len);
        });
    }

    pub(crate) fn ensure_bootstrap_lookups(&mut self) -> AllocResult<()> {
        let ledger = self.ledger.clone();
        let mut error = None;
        self.shapes.for_each_live_mut(|shape, _| {
            if error.is_none()
                && let Err(err) = shape.ensure_lookup(&ledger)
            {
                error = Some(err);
            }
        });
        match error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub(crate) fn dynamic_key_value(&self, key: PropKey) -> Option<Value> {
        match key.decode() {
            KeyKind::Index(_) => None,
            KeyKind::String(atom) => self.atoms.dynamic_string(atom).map(Value::string),
            KeyKind::Symbol(token) => self.symbol_registry.lookup_token(token).map(Value::symbol),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The units of long strings this thread hashed for [`LongHashes`].
    pub(crate) static LONG_HASH_UNITS: Cell<usize> = const { Cell::new(0) };
    /// Whether [`LongHashes`] refuses to keep hashes on this thread, as a
    /// heap with no room left does.
    pub(crate) static REFUSE_LONG_HASHES: Cell<bool> = const { Cell::new(false) };
}

/// The content hashes of strings longer than [`crate::string::POLL_UNITS`]
/// units, kept by string id once computed. The collector drops the entries
/// of the strings that died.
#[derive(Debug)]
pub(crate) struct LongHashes {
    entries: TrackedVec<(StrId, u64)>,
    index: HashIndex,
    seed: u64,
}

impl LongHashes {
    pub(crate) fn new(ledger: &HeapLedger) -> Self {
        Self {
            entries: TrackedVec::new(),
            index: HashIndex::default(),
            seed: ledger.table_seed(),
        }
    }

    fn key(&self, id: StrId) -> u64 {
        mix64(self.seed ^ (u64::from(id.index()) << 16) ^ u64::from(id.generation()))
    }

    pub(crate) fn get(&self, id: StrId) -> Option<u64> {
        self.index
            .find(self.key(id), |row| self.entries[row].0 == id)
            .map(|row| self.entries[row].1)
    }

    /// Makes room for one more hash, so the next insertion needs none.
    pub(crate) fn reserve_one(&mut self, ledger: &HeapLedger) -> AllocResult<()> {
        self.entries.try_reserve(ledger, 1)?;
        self.index.reserve(ledger)
    }

    /// Caches `hash` for `id`. If the heap has no room for another hash and
    /// the cache has at least one entry, `id` selects the row to replace.
    /// That way a frequently requested hash can stay cached even when space
    /// is tight.
    fn insert_or_replace(&mut self, ledger: &HeapLedger, id: StrId, hash: u64) {
        #[cfg(test)]
        if REFUSE_LONG_HASHES.with(Cell::get) {
            return;
        }
        let key = self.key(id);
        if self.reserve_one(ledger).is_ok() {
            let row = self.entries.len();
            self.entries.push_reserved((id, hash));
            self.index.insert(key, row);
        } else if !self.entries.is_empty() {
            let row = key as usize % self.entries.len();
            let old = self.entries[row].0;
            self.index.remove(self.key(old), |found| found == row);
            self.entries[row] = (id, hash);
            self.index.insert(key, row);
        }
    }

    /// Drops the entries of the strings the collector didn't mark.
    pub(crate) fn prune(&mut self, strings: &Arena<JsString>) {
        let mut to = 0;
        for from in 0..self.entries.len() {
            let entry = self.entries[from];
            let key = self.key(entry.0);
            if strings.is_marked(entry.0) {
                if from != to {
                    self.index.relocate(key, from, to);
                    self.entries[to] = entry;
                }
                to += 1;
            } else {
                self.index.remove(key, |row| row == from);
            }
        }
        self.entries.truncate(to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineLimits, Runtime};

    /// Where the heap refuses the table more room, a new hash takes the
    /// place of one kept already, so a string looked up again stays kept.
    #[test]
    fn long_hashes_replace_one_when_the_heap_is_full() {
        let ledger = HeapLedger::new(1 << 20, 0).unwrap();
        let mut hashes = LongHashes::new(&ledger);
        let id = |index| StrId::from_parts(index, 1);
        hashes.insert_or_replace(&ledger, id(1), 11);
        hashes.insert_or_replace(&ledger, id(2), 22);
        assert_eq!((hashes.get(id(1)), hashes.get(id(2))), (Some(11), Some(22)));
        // Fill the table's room, then refuse it any more.
        let mut next = 3;
        while hashes.entries.len() < hashes.entries.capacity() {
            hashes.insert_or_replace(&ledger, id(next), u64::from(next));
            next += 1;
        }
        ledger.fail_after(Some(0));
        hashes.insert_or_replace(&ledger, id(100), 100);
        ledger.fail_after(None);
        assert_eq!(hashes.get(id(100)), Some(100));
        assert_eq!(hashes.entries.len(), next as usize - 1);
        let kept = (1..next).filter(|&i| hashes.get(id(i)).is_some()).count();
        assert_eq!(kept, next as usize - 2);
    }

    #[test]
    fn dedicated_heaps_start_with_one_mib_before_collection() {
        const MIB: usize = 1024 * 1024;
        let dedicated = HeapBudget::new(HeapLedger::new_local(8 * MIB, 4096).unwrap());
        let shared = HeapBudget::new(HeapLedger::new(8 * MIB, 4096).unwrap());
        let limited = HeapBudget::new(HeapLedger::new_local(MIB / 2, 4096).unwrap());
        assert_eq!(dedicated.gc_threshold.get(), MIB);
        assert_eq!(shared.gc_threshold.get(), 2 * MIB);
        assert_eq!(limited.gc_threshold.get(), MIB / 2 - 4096);
    }

    #[test]
    fn dedicated_heaps_allow_one_mib_of_small_heap_growth_between_collections() {
        const MIB: usize = 1024 * 1024;
        let dedicated = HeapLedger::new_local(8 * MIB, 4096).unwrap();
        let shared = HeapLedger::new(8 * MIB, 4096).unwrap();
        for (ledger, min_growth) in [(dedicated, MIB), (shared, MIB / 2)] {
            let budget = HeapBudget::new(ledger);
            budget.after_collection(0);
            budget.note_slot_allocation(min_growth - 1);
            assert!(!budget.should_collect());
            budget.note_slot_allocation(1);
            assert!(budget.should_collect());
        }

        let budget = HeapBudget::new(HeapLedger::new_local(MIB / 2, 4096).unwrap());
        budget.after_collection(0);
        assert_eq!(budget.gc_threshold.get(), MIB / 2 - 4096);
    }

    #[test]
    fn empty_shape_cache_shares_live_shapes_without_rooting_them() {
        let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
        let ordinary = ObjectFlags::EXTENSIBLE;
        let proto = runtime
            .heap
            .insert_object(None, ordinary, ObjectKind::Ordinary)
            .unwrap();
        runtime.vm.stack.push_reserved(Value::object(proto));
        let first = runtime.heap.empty_shape(Some(proto)).unwrap();
        assert_eq!(runtime.heap.empty_shape(Some(proto)), Ok(first));
        runtime.collect();
        assert!(runtime.heap.objects.get_weak(proto).is_some());
        assert!(runtime.heap.shapes.get_weak(first).is_none());

        let child = runtime
            .heap
            .insert_object(Some(proto), ordinary, ObjectKind::Ordinary)
            .unwrap();
        let next = runtime.heap.object(child).shape;
        assert_ne!(first, next);
        runtime.vm.stack.push_reserved(Value::object(child));
        runtime.collect();
        assert_eq!(runtime.heap.empty_shape(Some(proto)), Ok(next));
        runtime.vm.stack.clear();
        runtime.collect();
        assert!(runtime.heap.shapes.get_weak(next).is_none());
        assert!(runtime.heap.objects.get_weak(proto).is_none());
        assert!(
            runtime
                .heap
                .empty_shapes
                .entries
                .iter()
                .all(|entry| entry.proto != proto)
        );
    }
}
