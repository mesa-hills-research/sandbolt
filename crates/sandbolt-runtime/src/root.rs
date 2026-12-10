use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::{Mutex, Weak};

use crate::atom::PropKey;
use crate::embed::{JsResult as ScopedResult, Scope};
use crate::heap::{Heap, HeapId, PersistentReleases};
use crate::ledger::{AllocError, AllocResult, HeapCharge, HeapLedger, TrackedBox, TrackedVec};
use crate::object::*;
use crate::realm::{NativeFnId, Realm, Runtime, bootstrap_error_message};
use crate::string::{
    Chunk, INLINE_LATIN1_CAPACITY, JsString, LONG_ROPE, MAX_ROPE_DEPTH, UnitBuffer, for_each_run,
    for_each_run_counted, for_each_run_until, max_string_len,
};
use crate::symbol::SymbolDescription;
use crate::value::*;
use crate::vm::Job;
#[cfg(any(test, feature = "internal"))]
use crate::vm::{BytecodeFunc, MiniOp};

type Brand<'s> = PhantomData<fn(&'s ()) -> &'s ()>;

/// Appends the bytes of Latin-1 string `id` to `out`, which has room for
/// them, a run at a time, and says whether they're all ASCII. Flat strings
/// say so themselves, so only a slice of a string that isn't is read for
/// it. It recurses into both sides of a rope, so no deeper than the rope.
pub(crate) fn append_latin1_bytes(heap: &Heap, id: StrId, out: &mut TrackedVec<u8>) -> bool {
    match heap.string(id) {
        JsString::Rope { left, right, .. } => {
            let left = append_latin1_bytes(heap, *left, out);
            append_latin1_bytes(heap, *right, out) && left
        }
        JsString::Slice {
            base, start, len, ..
        } => {
            let base = heap.string(*base);
            let start = *start as usize;
            let bytes = &base.as_latin1().expect("a Latin-1 slice")[start..start + *len as usize];
            out.extend_from_slice_reserved(bytes);
            base.is_ascii() || bytes.is_ascii()
        }
        &JsString::InlineLatin1 {
            len: 1,
            data: [byte, ..],
            is_ascii,
        } => {
            out.push_reserved(byte);
            is_ascii
        }
        flat => {
            out.extend_from_slice_reserved(flat.as_latin1().expect("a Latin-1 string"));
            flat.is_ascii()
        }
    }
}

/// A flat string of the units of `parts` in order, `len` in all, stored wide
/// when `wide` says. It charges the whole string before it copies a unit,
/// copies a run at a time, and polls for a stop every
/// [`crate::string::POLL_UNITS`] units.
fn flat_string(
    runtime: &mut Runtime,
    parts: &[StrId],
    len: usize,
    wide: bool,
) -> AllocResult<JsString> {
    let heap = &runtime.heap;
    let interrupts = &mut runtime.vm.interrupts;
    if len <= INLINE_LATIN1_CAPACITY {
        let units = parts.iter().flat_map(|&id| heap.string_units(id));
        return JsString::from_units(&heap.ledger, len, wide, units);
    }
    if wide {
        let mut data = TrackedVec::new();
        data.try_reserve_exact(&heap.ledger, len)?;
        for &id in parts {
            for_each_run(&heap.strings, interrupts, id, |run| match run {
                Chunk::Latin1(&[byte]) => data.push_reserved(u16::from(byte)),
                Chunk::Latin1(bytes) => data.extend_reserved(bytes.iter().map(|&b| u16::from(b))),
                Chunk::Utf16(&[unit]) => data.push_reserved(unit),
                Chunk::Utf16(units) => data.extend_from_slice_reserved(units),
            })?;
        }
        return Ok(JsString::Utf16(data));
    }
    let mut data = TrackedVec::new();
    data.try_reserve_exact(&heap.ledger, len)?;
    if len < crate::string::POLL_UNITS {
        let mut is_ascii = true;
        for &id in parts {
            is_ascii &= append_latin1_bytes(heap, id, &mut data);
        }
        return JsString::from_latin1_vec(data, is_ascii);
    }
    let mut is_ascii = true;
    for &id in parts {
        for_each_run(&heap.strings, interrupts, id, |run| match run {
            Chunk::Latin1(&[byte]) => {
                is_ascii &= byte.is_ascii();
                data.push_reserved(byte);
            }
            Chunk::Latin1(bytes) => {
                is_ascii &= bytes.is_ascii();
                data.extend_from_slice_reserved(bytes);
            }
            Chunk::Utf16(_) => panic!("a wide run in a Latin-1 string"),
        })?;
    }
    JsString::from_latin1_vec(data, is_ascii)
}

impl crate::vm::VmState {
    pub(crate) fn can_root_without_growing(&self, count: usize) -> bool {
        let tail = self.stack.len();
        self.stack.capacity() - tail > count
            && tail.saturating_add(count) < u32::MAX as usize
            && self.check_budget(count, 0, 0)
    }
}

/// A rooted JavaScript value. It cannot leave the scope that made it.
#[derive(Clone, Copy, Debug)]
pub struct Handle<'s> {
    index: u32,
    brand: Brand<'s>,
}

impl Handle<'_> {
    pub(crate) fn at(index: usize) -> Self {
        Self {
            index: u32::try_from(index).expect("root stack index"),
            brand: PhantomData,
        }
    }
    pub(crate) fn index(self) -> usize {
        self.index as usize
    }
}

pub struct MutRoot<'s>(Handle<'s>);
impl<'s> MutRoot<'s> {
    pub fn handle(&self) -> Handle<'s> {
        self.0
    }
}

/// The arguments of a host call, in their original order.
#[derive(Clone, Copy, Debug)]
pub struct Args<'s> {
    pub(crate) start: u32,
    pub(crate) len: u32,
    brand: Brand<'s>,
}

impl<'s> Args<'s> {
    pub(crate) fn new(start: usize, len: usize) -> Self {
        Self {
            start: u32::try_from(start).expect("args start"),
            len: u32::try_from(len).expect("args length"),
            brand: PhantomData,
        }
    }
    /// An empty argument list.
    pub const fn empty() -> Self {
        Self {
            start: 0,
            len: 0,
            brand: PhantomData,
        }
    }
    /// The number of arguments supplied by the caller.
    pub const fn len(self) -> usize {
        self.len as usize
    }
    /// Whether the caller supplied no arguments.
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
    /// Gets the argument at a zero-based index, if present.
    pub fn get(self, index: usize) -> Option<Handle<'s>> {
        (index < self.len()).then(|| Handle::at(self.start as usize + index))
    }
    /// Iterates over handles to the arguments.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = Handle<'s>> + ExactSizeIterator {
        let start = self.start as usize;
        (start..start + self.len()).map(Handle::at)
    }
}

/// A root that keeps a JavaScript value alive outside a scope.
/// Dropping it lets the owning engine collect the value, even if the root
/// is dropped on another thread. The root can outlive the engine.
pub struct Persistent {
    id: PersistentId,
    heap: HeapId,
    releases: Weak<Mutex<PersistentReleases>>,
    not_sync: PhantomData<Cell<()>>,
}
impl Persistent {
    #[cfg(any(test, feature = "internal"))]
    pub(crate) fn id(&self) -> PersistentId {
        self.id
    }
    pub(crate) fn belongs_to(&self, heap: &Heap) -> bool {
        self.heap == heap.id
    }

    #[cfg(any(test, feature = "internal"))]
    pub(crate) fn release_now(&mut self) {
        self.release(None);
    }

    /// Queues the root for its engine to remove. A lock a panic poisoned
    /// belongs to an engine that refuses every call, so nothing is queued.
    fn release(&mut self, pending: Option<PersistentId>) {
        if let Some(owner) = std::mem::take(&mut self.releases).upgrade()
            && let Ok(mut queue) = owner.lock()
        {
            queue.release(pending);
        }
    }
}

impl Drop for Persistent {
    fn drop(&mut self) {
        self.release(Some(self.id));
    }
}

pub(crate) struct RootScope<'rt> {
    runtime: &'rt mut Runtime,
    base: usize,
    key_roots: usize,
    frames: usize,
    reentry_depth: usize,
    native_base: Option<usize>,
    realm: RealmId,
}

impl<'rt> RootScope<'rt> {
    pub(crate) fn new(runtime: &'rt mut Runtime, realm: RealmId) -> Self {
        Self {
            base: runtime.vm.stack.len(),
            key_roots: runtime.vm.key_roots.len(),
            frames: runtime.vm.frames.len(),
            reentry_depth: runtime.vm.reentry_depth,
            native_base: runtime.vm.native_base,
            runtime,
            realm,
        }
    }

    pub(crate) fn run<R>(&mut self, f: impl for<'s> FnOnce(&mut ExecCtx<'_, 's>) -> R) -> R {
        f(&mut ExecCtx {
            runtime: self.runtime,
            realm: self.realm,
            brand: PhantomData,
        })
    }

    pub(crate) fn run_scope<R>(&mut self, f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R {
        f(&mut Scope::new(ExecCtx {
            runtime: self.runtime,
            realm: self.realm,
            brand: PhantomData,
        }))
    }

    pub(crate) fn run_escaping(
        &mut self,
        f: impl for<'s> FnOnce(&mut Scope<'s>) -> ScopedResult<Handle<'s>>,
    ) -> ScopedResult<usize> {
        let slot = self.base;
        self.run_scope(|scope| {
            let reserved = scope.reserve_result()?;
            let handle = f(scope)?;
            scope.fill_result(&reserved, handle)
        })?;
        // The scope retains the result slot only on success. Drop still
        // removes every temporary root, including on an error or panic.
        self.base += 1;
        Ok(slot)
    }
}

impl Drop for RootScope<'_> {
    fn drop(&mut self) {
        self.runtime.vm.stack.truncate(self.base);
        self.runtime.vm.key_roots.truncate(self.key_roots);
        self.runtime.vm.frames.truncate(self.frames);
        self.runtime.vm.reentry_depth = self.reentry_depth;
        self.runtime.vm.native_base = self.native_base;
    }
}

pub struct ExecCtx<'rt, 's> {
    pub(crate) runtime: &'rt mut Runtime,
    pub(crate) realm: RealmId,
    brand: Brand<'s>,
}

impl<'s> ExecCtx<'_, 's> {
    pub fn heap(&self) -> &Heap {
        &self.runtime.heap
    }
    pub fn realm(&self) -> &Realm {
        self.heap().realm(self.realm)
    }
    pub fn realm_id(&self) -> RealmId {
        self.realm
    }
    pub fn new_target(&self) -> Option<ObjId> {
        self.runtime
            .vm
            .frames
            .last()
            .and_then(|frame| frame.new_target)
    }
    pub fn can_block(&self) -> bool {
        self.runtime.vm.can_block
    }
    pub fn ordinary_create_from_constructor(
        &mut self,
        new_target: ObjId,
        default_proto: impl FnOnce(&Realm) -> ObjId,
        flags: ObjectFlags,
        make_data: impl FnMut(&Heap) -> crate::ledger::AllocResult<ObjectKind>,
    ) -> JsResult<Handle<'s>> {
        self.ordinary_create_with(
            new_target,
            |ctx, realm| Ok(default_proto(ctx.heap().realm(realm))),
            flags,
            make_data,
        )
    }

    /// [`Self::ordinary_create_from_constructor`] with an intrinsic of a family
    /// created on first use as the default prototype.
    pub(crate) fn ordinary_create_from_intrinsic(
        &mut self,
        new_target: ObjId,
        default_proto: crate::builtins::family::Intrinsic,
        flags: ObjectFlags,
        make_data: impl FnMut(&Heap) -> crate::ledger::AllocResult<ObjectKind>,
    ) -> JsResult<Handle<'s>> {
        self.ordinary_create_with(
            new_target,
            |ctx, realm| ctx.intrinsic_in(realm, default_proto),
            flags,
            make_data,
        )
    }

    fn ordinary_create_with(
        &mut self,
        new_target: ObjId,
        default_proto: impl FnOnce(&mut Self, RealmId) -> JsResult<ObjId>,
        flags: ObjectFlags,
        mut make_data: impl FnMut(&Heap) -> crate::ledger::AllocResult<ObjectKind>,
    ) -> JsResult<Handle<'s>> {
        let rooted_nt = self.root(Value::object(new_target))?;
        let proto = crate::ops::property::get_property(
            self,
            rooted_nt,
            PropKey::atom(crate::atom::Atom::PROTOTYPE),
        )?;
        let proto_id = if let Some(obj) = proto.as_object() {
            obj
        } else {
            let realm_id = crate::ops::call::get_function_realm(self, new_target)?;
            default_proto(self, realm_id)?
        };
        let rooted_proto = self.root(Value::object(proto_id))?;
        let id = self.allocate(|runtime| {
            let proto = runtime.vm.stack[rooted_proto.index()].as_object();
            let payload = make_data(&runtime.heap)?;
            runtime.heap.insert_object(proto, flags, payload)
        })?;
        self.root(Value::object(id))
    }

    pub fn with_scope<R>(&mut self, f: impl for<'a> FnOnce(&mut ExecCtx<'_, 'a>) -> R) -> R {
        RootScope::new(self.runtime, self.realm).run(f)
    }

    pub fn root(&mut self, value: Value) -> JsResult<Handle<'s>> {
        let index = self.runtime.vm.stack.len();
        self.check_stack(1)?;
        self.runtime.vm.stack.push_reserved(value);
        // Use the spare slot to keep the value visible if stack growth collects.
        if let Err(error) = self.grow_stack(1) {
            self.runtime.vm.stack.pop();
            return Err(error);
        }
        Ok(Handle::at(index))
    }

    pub fn mut_root(&mut self, value: Value) -> JsResult<MutRoot<'s>> {
        self.root(value).map(MutRoot)
    }
    pub fn get(&self, handle: Handle<'s>) -> Value {
        self.runtime.vm.stack[handle.index()]
    }
    pub fn set(&mut self, handle: &MutRoot<'s>, value: Value) {
        self.runtime.vm.stack[handle.0.index()] = value;
    }

    pub fn args(&mut self, handles: &[Handle<'s>]) -> JsResult<Args<'s>> {
        let start = self.runtime.vm.stack.len();
        self.reserve_stack(handles.len())?;
        for handle in handles {
            let value = self.get(*handle);
            self.runtime.vm.stack.push_reserved(value);
        }
        Ok(Args::new(start, handles.len()))
    }

    /// Keeps the dynamic keys among `keys` until this scope ends, at a cost
    /// to the heap rather than to the stack's budget. A collection while it
    /// makes room keeps them only if something else holds them, such as the
    /// object they're the keys of.
    pub(crate) fn root_keys(&mut self, keys: &[PropKey]) -> JsResult<()> {
        self.reserve_key_roots(keys)?;
        self.push_key_roots(keys);
        Ok(())
    }

    /// Makes room for [`Self::push_key_roots`] of `keys`, which then can't
    /// collect.
    pub(crate) fn reserve_key_roots(&mut self, keys: &[PropKey]) -> JsResult<()> {
        let heap = &self.runtime.heap;
        let count = keys
            .iter()
            .filter(|&&key| heap.dynamic_key_value(key).is_some())
            .count();
        self.allocate(|runtime| {
            runtime
                .vm
                .key_roots
                .try_reserve(&runtime.heap.ledger, count)
        })
    }

    /// Keeps the dynamic keys among `keys` until this scope ends, in room
    /// [`Self::reserve_key_roots`] made.
    pub(crate) fn push_key_roots(&mut self, keys: &[PropKey]) {
        for &key in keys {
            if let Some(value) = self.runtime.heap.dynamic_key_value(key) {
                self.runtime.vm.key_roots.push_reserved(value);
            }
        }
    }

    pub(crate) fn reserve_stack(&mut self, additional: usize) -> JsResult<()> {
        self.check_stack(additional)?;
        self.grow_stack(additional + 1)
    }

    fn check_stack(&mut self, additional: usize) -> JsResult<()> {
        if !self.runtime.vm.check_budget(additional, 0, 0)
            || self.runtime.vm.stack.len().saturating_add(additional) >= u32::MAX as usize
        {
            return Err(self.stack_overflow());
        }
        Ok(())
    }

    fn grow_stack(&mut self, additional: usize) -> JsResult<()> {
        let stack = &self.runtime.vm.stack;
        if stack.capacity() - stack.len() >= additional {
            return Ok(());
        }
        self.allocate(|runtime| {
            runtime
                .vm
                .stack
                .try_reserve(&runtime.heap.ledger, additional)
        })
    }

    pub fn collect(&mut self) {
        self.runtime.collect();
    }

    /// Collects, as code that ran out of room does before it tries again,
    /// and is interrupted if the poll at the collection's end says stop.
    pub(crate) fn collect_or_stop(&mut self) -> JsResult<()> {
        self.runtime.collect();
        self.stop_if_raised()
    }

    /// Collects if the heap's schedule asks for it before code allocates
    /// outside [`Self::allocate`], and is interrupted as that is.
    pub(crate) fn allocation_point(&mut self) -> JsResult<()> {
        self.runtime
            .allocation_point()
            .map_err(|error| self.throw_alloc_error(error))
    }

    /// Ends the running code if a poll at a collection said stop.
    fn stop_if_raised(&mut self) -> JsResult<()> {
        if self.runtime.vm.interrupts.stopping() {
            self.take_exception();
            return Err(Abrupt::Interrupted);
        }
        Ok(())
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn clear_kept_objects(&mut self) {
        self.runtime.clear_kept_objects();
    }

    /// Counts `weight` ticks toward a poll for a stop, see
    /// [`crate::vm::Interrupts::tick`], and is interrupted once one says stop.
    pub(crate) fn tick_interrupt(&mut self, weight: u32) -> JsResult<()> {
        let weight = weight.saturating_add(self.runtime.heap.take_read_ticks());
        if self.runtime.vm.interrupts.tick(weight) {
            self.take_exception();
            Err(Abrupt::Interrupted)
        } else {
            Ok(())
        }
    }

    /// Stops uncatchably if the interrupt handler or an interrupt handle
    /// asks to, or a stop was already reported. Long host code calls it to
    /// end early.
    pub fn check_interrupt(&mut self) -> JsResult<()> {
        self.runtime.heap.take_read_ticks();
        if self.runtime.vm.interrupts.poll() {
            self.take_exception();
            Err(Abrupt::Interrupted)
        } else {
            Ok(())
        }
    }

    /// Polls the interrupt handler at the first VM tick after this host callback returns.
    #[cfg(feature = "internal")]
    pub fn poll_interrupt_after_host_return(&mut self) {
        self.runtime.vm.interrupts.poll_after_host_return();
    }

    pub fn throw(&mut self, value: Handle<'s>) -> Abrupt {
        self.throw_value(self.get(value), false)
    }
    /// Throws the realm's out-of-memory error for an allocation the heap cap
    /// or the system allocator refused, and counts it toward
    /// [`crate::api::JsEngine::out_of_memory_count`].
    /// Where the engine ends calls on running out of memory, this raises
    /// that stop instead, which no script can catch, and leaves no exception
    /// pending.
    pub fn throw_oom(&mut self) -> Abrupt {
        self.runtime.vm.count_oom();
        if self.runtime.vm.oom_stops && self.runtime.vm.interrupts.running() {
            self.runtime
                .vm
                .interrupts
                .raise_for(crate::vm::Stop::OutOfMemory);
            self.take_exception();
            return Abrupt::Interrupted;
        }
        self.rethrow_oom()
    }

    /// Throws the out-of-memory error again for a refusal already counted,
    /// as after cleanup that took the first throw.
    pub(crate) fn rethrow_oom(&mut self) -> Abrupt {
        let value = self.realm().oom_error.prepare(&mut self.runtime.heap);
        self.throw_value(value, true)
    }

    pub(crate) fn stack_overflow(&mut self) -> Abrupt {
        let value = self.realm().stack_error.prepare(&mut self.runtime.heap);
        self.throw_value(value, false)
    }

    pub fn throw_type_error(&mut self, text: &str) -> Abrupt {
        self.throw_error(ErrorKind::Type, text)
    }
    pub fn throw_range_error(&mut self, text: &str) -> Abrupt {
        self.throw_error(ErrorKind::Range, text)
    }

    pub fn throw_error(&mut self, kind: ErrorKind, text: &str) -> Abrupt {
        self.throw_error_with(kind, |heap| JsString::from_str(&heap.ledger, text))
    }

    pub(crate) fn throw_uri_error(&mut self) -> Abrupt {
        let realm = self.realm_id();
        match self.allocate(|runtime| crate::realm::new_uri_error(&mut runtime.heap, realm)) {
            Ok(id) => self.throw_value(Value::object(id), false),
            Err(error) => error,
        }
    }

    pub(crate) fn throw_error_with(
        &mut self,
        kind: ErrorKind,
        message: impl Fn(&Heap) -> AllocResult<JsString>,
    ) -> Abrupt {
        let proto = self.realm().error_prototype(kind);
        match self.runtime.allocate(|runtime| {
            let message = message(&runtime.heap)?;
            bootstrap_error_message(&mut runtime.heap, proto, kind, message)
        }) {
            Ok(id) => self.throw_value(Value::object(id), false),
            Err(error) => self.throw_alloc_error(error),
        }
    }

    /// Throws what a failed allocation means to scripts: a RangeError for a
    /// string longer than [`crate::string::max_string_len`] allows, and the
    /// realm's out-of-memory error for the rest. It stays out of line, so every
    /// inlined [`Self::allocate`] keeps a single call on its error path.
    ///
    /// A stop that the poll after a collection saw, or running out of memory
    /// where that ends the call, returns [`Abrupt::Interrupted`] with no
    /// exception pending. So does every throw that makes its error, such as
    /// [`Self::throw_type_error`], when that happens while the error is made,
    /// and only [`Abrupt::Thrown`] promises an exception to take.
    #[cold]
    #[inline(never)]
    pub(crate) fn throw_alloc_error(&mut self, error: AllocError) -> Abrupt {
        match error {
            AllocError::StringLength => self.throw_string_length(),
            AllocError::Limit | AllocError::Failpoint | AllocError::Allocator => self.throw_oom(),
            AllocError::Interrupted => {
                self.take_exception();
                Abrupt::Interrupted
            }
        }
    }

    /// Throws the RangeError for a string longer than
    /// [`crate::string::max_string_len`] allows.
    #[cold]
    #[inline(never)]
    pub(crate) fn throw_string_length(&mut self) -> Abrupt {
        self.throw_range_error("invalid string length")
    }

    pub(crate) fn throw_value(&mut self, value: Value, oom: bool) -> Abrupt {
        self.runtime.vm.exception = Some(value);
        self.runtime.vm.oom_thrown =
            oom || self.runtime.heap.emergency_kind(value) == Some(ErrorKind::Internal);
        // Once the script is stopping, as after a host panic in a collection,
        // nothing it throws can be caught.
        if self.runtime.vm.interrupts.raised() {
            return Abrupt::Interrupted;
        }
        Abrupt::Thrown
    }

    pub fn take_exception(&mut self) -> Option<(Value, bool)> {
        let oom = std::mem::take(&mut self.runtime.vm.oom_thrown);
        self.runtime.vm.exception.take().map(|value| (value, oom))
    }

    pub fn pending_exception(&self) -> Option<Value> {
        self.runtime.vm.exception
    }
    pub fn is_oom(&self) -> bool {
        self.runtime.vm.oom_thrown
    }

    pub(crate) fn allocate<T>(
        &mut self,
        f: impl FnMut(&mut Runtime) -> AllocResult<T>,
    ) -> JsResult<T> {
        self.runtime
            .allocate(f)
            .map_err(|error| self.throw_alloc_error(error))
    }

    pub fn persist(&mut self, root: Handle<'s>) -> JsResult<Persistent> {
        let value = self.get(root);
        let (id, releases) = self.allocate(|runtime| runtime.heap.persist(value))?;
        Ok(Persistent {
            id,
            heap: self.heap().id,
            releases,
            not_sync: PhantomData,
        })
    }

    pub fn get_persistent(&mut self, root: &Persistent) -> JsResult<Option<Handle<'s>>> {
        if !root.belongs_to(self.heap()) {
            return Ok(None);
        }
        self.heap()
            .persistent_roots
            .get_weak(root.id)
            .map(|value| value.0)
            .map(|value| self.root(value))
            .transpose()
    }

    pub fn new_string(&mut self, text: &str) -> JsResult<Handle<'s>> {
        if text.is_ascii() {
            return self.new_latin1(text.as_bytes());
        }
        self.make_string(|heap| JsString::from_str(&heap.ledger, text))
    }

    pub fn new_utf16(&mut self, units: &[u16]) -> JsResult<Handle<'s>> {
        match units {
            [] => self.new_latin1(&[]),
            [unit] if *unit <= 255 => self.new_latin1(&[*unit as u8]),
            _ => self.make_string(|heap| JsString::from_utf16(&heap.ledger, units)),
        }
    }

    pub(crate) fn new_latin1(&mut self, bytes: &[u8]) -> JsResult<Handle<'s>> {
        let slot = match bytes {
            [] => Some(128),
            [byte] if byte.is_ascii() => Some(usize::from(*byte)),
            _ => None,
        };
        if let Some(id) = slot.and_then(|slot| self.heap().atoms.ascii_string(slot)) {
            return self.root(Value::string(id));
        }
        let string = self.make_string(|heap| JsString::from_latin1(&heap.ledger, bytes))?;
        if let Some(slot) = slot {
            let ValueKind::String(id) = self.get(string).decode() else {
                unreachable!()
            };
            self.runtime.heap.atoms.cache_ascii_string(slot, id);
        }
        Ok(string)
    }

    /// A string of `units`, which takes their buffer.
    pub(crate) fn new_string_from_units(&mut self, units: UnitBuffer) -> JsResult<Handle<'s>> {
        match units.len() {
            0 => return self.new_latin1(&[]),
            1 => return self.new_utf16(&[units.get(0).unwrap_or_default()]),
            _ => (),
        }
        let mut string = Some(units.into_string(&self.heap().ledger));
        let id = self.allocate(|runtime| {
            runtime
                .heap
                .strings
                .try_reserve_slot(&runtime.heap.ledger)?;
            Ok(runtime
                .heap
                .strings
                .insert_reserved(string.take().expect("the string goes in once")))
        })?;
        self.root(Value::string(id))
    }

    pub(crate) fn make_string(
        &mut self,
        f: impl Fn(&Heap) -> AllocResult<JsString>,
    ) -> JsResult<Handle<'s>> {
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let string = f(heap)?;
            heap.strings.insert(&heap.ledger, string)
        })?;
        self.root(Value::string(id))
    }

    pub(crate) fn string_slice(
        &mut self,
        source: Handle<'s>,
        start: usize,
        end: usize,
    ) -> JsResult<Handle<'s>> {
        let ValueKind::String(id) = self.get(source).decode() else {
            unreachable!()
        };
        if start == 0 && end == self.heap().string(id).len() as usize {
            return Ok(source);
        }
        match end - start {
            0 => return self.new_latin1(&[]),
            1 => {
                let unit = JsString::unit_at(&self.heap().strings, id, start as u32).unwrap();
                return self.new_utf16(&[unit]);
            }
            _ => (),
        }
        if matches!(self.heap().string(id), JsString::Rope { .. }) {
            self.flatten_string(source)?;
        }
        let (base, offset) = match self.heap().string(id) {
            JsString::Slice { base, start, .. } => (*base, *start as usize),
            _ => (id, 0),
        };
        let len = end - start;
        let backing = self.heap().string(base);
        // A bounded backing also serves medium slices without pinning arbitrarily large strings.
        if len >= 1024
            && (backing.len() <= 262_144 || backing.len() as usize <= len.saturating_mul(4))
        {
            let is_wide = backing.is_wide();
            return self.make_string(|_| {
                Ok(JsString::Slice {
                    base,
                    start: (offset + start) as u32,
                    len: len as u32,
                    is_wide,
                })
            });
        }
        let range = offset + start..offset + end;
        self.make_string(|heap| {
            let s = heap.string(base);
            if let Some(bytes) = s.as_latin1() {
                let bytes = &bytes[range.clone()];
                if bytes.len() > INLINE_LATIN1_CAPACITY && s.is_ascii() {
                    JsString::from_latin1_vec(TrackedVec::from_slice(&heap.ledger, bytes)?, true)
                } else {
                    JsString::from_latin1(&heap.ledger, bytes)
                }
            } else {
                JsString::from_utf16(&heap.ledger, &s.as_utf16().unwrap()[range.clone()])
            }
        })
    }

    pub fn concat_strings(&mut self, left: Handle<'s>, right: Handle<'s>) -> JsResult<Handle<'s>> {
        let (ValueKind::String(a), ValueKind::String(b)) =
            (self.get(left).decode(), self.get(right).decode())
        else {
            return Err(self.throw_type_error("expected strings"));
        };
        let id = self.concat_string_ids(a, b)?;
        if id == b {
            Ok(right)
        } else if id == a {
            Ok(left)
        } else {
            self.root(Value::string(id))
        }
    }

    // Both operands must be rooted. The caller stores the result before it allocates again.
    pub(crate) fn concat_string_ids(&mut self, a: StrId, b: StrId) -> JsResult<StrId> {
        let (left, right) = (self.heap().string(a), self.heap().string(b));
        let (l_len, l_wide, l_depth) = left.extent();
        let (r_len, r_wide, r_depth) = right.extent();
        if l_len == 0 {
            return Ok(b);
        }
        if r_len == 0 {
            return Ok(a);
        }
        // No string is longer than the heap cap could hold flat, as
        // `max_string_len` says, and this is the only place a rope is made.
        // It's checked before the shorter side is flattened below, so a join
        // past the limit throws the RangeError, not out of memory.
        let is_wide = l_wide || r_wide;
        let len = l_len + r_len;
        if len as usize > max_string_len(&self.heap().ledger, is_wide) {
            return Err(self.throw_string_length());
        }
        // Without this, ropes that share sides, as `s + s` does, could hold
        // a piece for every few units, and reading them would cost far more
        // than reading the units. With it, at each level of a rope one side
        // is flat or holds at most LONG_ROPE units, and so pieces.
        let depth = if let (JsString::Rope { .. }, JsString::Rope { .. }) = (left, right)
            && l_len.min(r_len) as usize > LONG_ROPE
        {
            let shorter = if l_len <= r_len { a } else { b };
            self.flatten_string_id(shorter)?;
            self.heap()
                .string(a)
                .depth()
                .max(self.heap().string(b).depth())
                + 1
        } else {
            l_depth.max(r_depth) + 1
        };
        self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            if !is_wide
                && len as usize <= INLINE_LATIN1_CAPACITY
                && let (left, right) = (heap.string(a), heap.string(b))
                && let (Some(head), Some(tail)) = (left.as_latin1(), right.as_latin1())
            {
                let mut bytes = [0; INLINE_LATIN1_CAPACITY];
                bytes[..head.len()].copy_from_slice(head);
                bytes[head.len()..len as usize].copy_from_slice(tail);
                let string = JsString::InlineLatin1 {
                    len: len as u8,
                    is_ascii: left.is_ascii() && right.is_ascii(),
                    data: bytes,
                };
                return heap.strings.insert(&heap.ledger, string);
            }
            let memoize = len <= 64 && depth <= MAX_ROPE_DEPTH;
            // Allocation may collect on entry or retry. A hit returns without allocating.
            if memoize && let Some(id) = heap.recent_rope_join(a, b) {
                return Ok(id);
            }
            let string = if depth > MAX_ROPE_DEPTH {
                flat_string(runtime, &[a, b], len as usize, is_wide)?
            } else {
                JsString::Rope {
                    left: a,
                    right: b,
                    len,
                    is_wide,
                    depth,
                }
            };
            let heap = &mut runtime.heap;
            let result = heap.strings.insert(&heap.ledger, string)?;
            if memoize {
                heap.remember_rope_join(a, b, result);
            }
            Ok(result)
        })
    }

    pub fn flatten_string(&mut self, value: Handle<'s>) -> JsResult<()> {
        let ValueKind::String(id) = self.get(value).decode() else {
            return Err(self.throw_type_error("expected a string"));
        };
        self.flatten_string_id(id)
    }

    /// Makes string `id`, which is rooted, flat in place.
    pub(crate) fn flatten_string_id(&mut self, id: StrId) -> JsResult<()> {
        if self.heap().string(id).depth() == 0 {
            return Ok(());
        }
        self.allocate(|runtime| {
            let string = runtime.heap.string(id);
            let (len, wide) = (string.len() as usize, string.is_wide());
            let flat = flat_string(runtime, &[id], len, wide)?;
            *runtime.heap.strings.write(id).unwrap() = flat;
            Ok(())
        })
    }

    /// Whether a unit of `units` is above 0xFF, polling for a stop between
    /// runs of [`crate::string::POLL_UNITS`].
    pub(crate) fn has_wide_unit(&mut self, units: &[u16]) -> JsResult<bool> {
        for (index, run) in units.chunks(crate::string::POLL_UNITS).enumerate() {
            if index != 0 {
                self.check_interrupt()?;
            }
            if run.iter().any(|&unit| unit > 0xff) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether one of the first `len` units of string `id` is above 0xFF,
    /// read in place with polls for a stop.
    pub(crate) fn has_wide_prefix(&mut self, id: StrId, len: usize) -> JsResult<bool> {
        if !self.heap().string(id).is_wide() {
            return Ok(false);
        }
        let runtime = &mut *self.runtime;
        let (mut left, mut wide) = (len, false);
        for_each_run_until(
            &runtime.heap.strings,
            &mut runtime.vm.interrupts,
            id,
            |run| {
                let take = run.len().min(left);
                if let Chunk::Utf16(units) = run {
                    wide = units[..take].iter().any(|&unit| unit > 0xff);
                }
                left -= take;
                if wide || left == 0 {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            },
        )
        .map_err(|error| self.throw_alloc_error(error))?;
        Ok(wide)
    }

    /// Throws the RangeError for a string's length if `len` units are more
    /// than [`max_string_len`] allows a string that is made Latin-1 when
    /// none of its units is above 0xFF. `wide` says one is known to be, and
    /// otherwise `gathered`, the units so far, are looked through, but only
    /// when the length is past what the cap could hold as UTF-16.
    pub(crate) fn check_gathered_len(
        &mut self,
        len: usize,
        wide: bool,
        gathered: &[u16],
    ) -> JsResult<()> {
        let ledger = &self.heap().ledger;
        let (narrow_most, wide_most) =
            (max_string_len(ledger, false), max_string_len(ledger, true));
        if len > narrow_most || (len > wide_most && (wide || self.has_wide_unit(gathered)?)) {
            return Err(self.throw_string_length());
        }
        Ok(())
    }

    /// The bytes the heap cap leaves free, the budget a parse starts from.
    pub(crate) fn heap_room(&self) -> usize {
        let ledger = &self.heap().ledger;
        ledger.limit_bytes().saturating_sub(ledger.used_bytes())
    }

    /// An empty buffer with room for `units` code units, charged to the heap
    /// until the returned charge drops, for a copy that lives outside it.
    /// Charging may collect, so a parse budget taken before it is stale.
    pub(crate) fn charged_units(&mut self, units: usize) -> JsResult<(Vec<u16>, HeapCharge)> {
        let charge = self.charge_bytes(units.saturating_mul(size_of::<u16>()))?;
        let mut buffer = Vec::new();
        if buffer.try_reserve_exact(units).is_err() {
            return Err(self.throw_oom());
        }
        Ok((buffer, charge))
    }

    /// Appends the units of string `id` to `out`, which has room for them,
    /// and polls for a stop as it copies.
    pub(crate) fn copy_string_units(&mut self, id: StrId, out: &mut Vec<u16>) -> JsResult<()> {
        let runtime = &mut *self.runtime;
        let strings = &runtime.heap.strings;
        for_each_run(strings, &mut runtime.vm.interrupts, id, |run| match run {
            Chunk::Latin1(bytes) => out.extend(bytes.iter().map(|&byte| u16::from(byte))),
            Chunk::Utf16(units) => out.extend_from_slice(units),
        })
        .map_err(|error| self.throw_alloc_error(error))
    }

    /// The most bytes [`Self::push_utf8_lossy`] adds for string `id`, which
    /// it reaches unless the string holds surrogate pairs. Counting polls for
    /// a stop.
    pub(crate) fn utf8_len_bound(&mut self, id: StrId) -> JsResult<usize> {
        self.utf8_len_bound_counted(id, &mut 0)
    }

    /// Does as [`Self::utf8_len_bound`] does, counting toward the next poll
    /// from `since_poll`, which it updates.
    pub(crate) fn utf8_len_bound_counted(
        &mut self,
        id: StrId,
        since_poll: &mut usize,
    ) -> JsResult<usize> {
        let runtime = &mut *self.runtime;
        let mut bytes = 0usize;
        for_each_run_counted(
            &runtime.heap.strings,
            &mut runtime.vm.interrupts,
            id,
            since_poll,
            |run| {
                bytes += match run {
                    Chunk::Latin1(latin1) => {
                        latin1.len() + latin1.iter().filter(|byte| !byte.is_ascii()).count()
                    }
                    Chunk::Utf16(units) => units
                        .iter()
                        .map(|&unit| match unit {
                            0..=0x7f => 1,
                            0x80..=0x7ff => 2,
                            _ => 3,
                        })
                        .sum(),
                };
            },
        )
        .map_err(|error| self.throw_alloc_error(error))?;
        Ok(bytes)
    }

    /// The units of string `id` that may end a line of source text, at
    /// least as many as its line table holds past its first line, since a
    /// CR LF pair counts twice. Counting polls for a stop.
    pub(crate) fn line_breaks(&mut self, id: StrId) -> JsResult<usize> {
        let runtime = &mut *self.runtime;
        let mut breaks = 0usize;
        for_each_run(
            &runtime.heap.strings,
            &mut runtime.vm.interrupts,
            id,
            |run| {
                breaks += match run {
                    Chunk::Latin1(bytes) => {
                        bytes.iter().filter(|&&b| b == b'\n' || b == b'\r').count()
                    }
                    Chunk::Utf16(units) => units
                        .iter()
                        .filter(|&&u| matches!(u, 0x0a | 0x0d | 0x2028 | 0x2029))
                        .count(),
                };
            },
        )
        .map_err(|error| self.throw_alloc_error(error))?;
        Ok(breaks)
    }

    /// Appends string `id` to `out` as UTF-8, with U+FFFD for each lone
    /// surrogate, counting toward the next poll from `since_poll`, which it
    /// updates. `out` has room for [`Self::utf8_len_bound`] more bytes, so it
    /// doesn't grow.
    pub(crate) fn push_utf8_lossy(
        &mut self,
        id: StrId,
        out: &mut String,
        since_poll: &mut usize,
    ) -> JsResult<()> {
        fn push(out: &mut String, high: &mut Option<u16>, unit: u16) {
            match unit {
                0xd800..=0xdbff => {
                    if high.replace(unit).is_some() {
                        out.push(char::REPLACEMENT_CHARACTER);
                    }
                }
                0xdc00..=0xdfff => {
                    let pair = high.take().and_then(|high| {
                        char::decode_utf16([high, unit]).next().and_then(Result::ok)
                    });
                    out.push(pair.unwrap_or(char::REPLACEMENT_CHARACTER));
                }
                _ => {
                    if high.take().is_some() {
                        out.push(char::REPLACEMENT_CHARACTER);
                    }
                    out.push(char::from_u32(u32::from(unit)).unwrap());
                }
            }
        }
        let runtime = &mut *self.runtime;
        let mut high = None;
        for_each_run_counted(
            &runtime.heap.strings,
            &mut runtime.vm.interrupts,
            id,
            since_poll,
            |run| match run {
                Chunk::Latin1(bytes) if high.is_none() && bytes.is_ascii() => {
                    out.push_str(std::str::from_utf8(bytes).expect("ASCII is UTF-8"));
                }
                Chunk::Latin1(bytes) => {
                    for &byte in bytes {
                        push(out, &mut high, u16::from(byte));
                    }
                }
                Chunk::Utf16(units) => {
                    for &unit in units {
                        push(out, &mut high, unit);
                    }
                }
            },
        )
        .map_err(|error| self.throw_alloc_error(error))?;
        if high.is_some() {
            out.push(char::REPLACEMENT_CHARACTER);
        }
        Ok(())
    }

    pub fn intern(&mut self, value: Handle<'s>) -> JsResult<PropKey> {
        let ValueKind::String(id) = self.get(value).decode() else {
            return Err(self.throw_type_error("expected a string"));
        };
        let heap = self.heap();
        // A long key is hashed here, where reading it can poll for a stop.
        let hash = if heap.string(id).len() as usize > crate::string::POLL_UNITS {
            Some(self.long_string_hash(id)?)
        } else {
            None
        };
        let heap = self.heap();
        if let Some(key) = heap.atoms.find_hashed(&heap.strings, id, hash) {
            if let Some(backing) = heap.dynamic_key_value(key) {
                self.root(backing)?;
            }
            return Ok(key);
        }
        self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            heap.atoms
                .insert_hashed(&heap.ledger, &heap.strings, id, hash)
        })
    }

    /// Long string `id`'s content hash, as `Heap::long_string_hash` keeps
    /// it, read a run at a time with a poll for a stop every 64 K units the
    /// first time.
    pub(crate) fn long_string_hash(&mut self, id: StrId) -> JsResult<u64> {
        if let Some(hash) = self.heap().long_hashes.borrow().get(id) {
            return Ok(hash);
        }
        // Room first, so the hash is kept once it is computed.
        self.allocate(|runtime| {
            let heap = &runtime.heap;
            heap.long_hashes.borrow_mut().reserve_one(&heap.ledger)
        })?;
        let hash = self.atom_hash(id)?;
        #[cfg(test)]
        crate::heap::LONG_HASH_UNITS
            .with(|units| units.set(units.get() + self.heap().string(id).len() as usize));
        self.heap().remember_long_hash(id, hash);
        Ok(hash)
    }

    /// String `id`'s content hash in the atom table, read a run at a time
    /// with a poll for a stop every 64 K units.
    fn atom_hash(&mut self, id: StrId) -> JsResult<u64> {
        let runtime = &mut *self.runtime;
        let len = runtime.heap.string(id).len();
        let mut hasher = runtime.heap.atoms.content_hasher(len);
        for_each_run(
            &runtime.heap.strings,
            &mut runtime.vm.interrupts,
            id,
            |run| hasher.chunk(run),
        )
        .map_err(|error| self.throw_alloc_error(error))?;
        Ok(hasher.finish())
    }

    pub fn intern_str(&mut self, text: &str) -> JsResult<PropKey> {
        let heap = self.heap();
        if let Some(key) = heap.atoms.find_str(&heap.strings, text) {
            if let Some(backing) = heap.dynamic_key_value(key) {
                self.root(backing)?;
            }
            return Ok(key);
        }
        let string = self.new_string(text)?;
        self.intern(string)
    }

    pub fn new_symbol(
        &mut self,
        description: Option<Handle<'s>>,
        private: bool,
    ) -> JsResult<Handle<'s>> {
        let desc = match description.map(|s| self.get(s).decode()) {
            None => SymbolDescription::None,
            Some(ValueKind::String(id)) => SymbolDescription::String(id),
            _ => return Err(self.throw_type_error("expected a symbol description")),
        };
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            heap.symbol_registry.insert(
                &mut heap.symbols,
                &heap.strings,
                &heap.ledger,
                desc,
                false,
                private,
            )
        })?;
        self.root(Value::symbol(id))
    }

    pub fn symbol_for(&mut self, name: Handle<'s>) -> JsResult<Handle<'s>> {
        let ValueKind::String(id) = self.get(name).decode() else {
            return Err(self.throw_type_error("expected a string"));
        };
        let heap = self.heap();
        let symbol = if let Some(existing) = heap.symbol_registry.find_registered(&heap.strings, id)
        {
            existing
        } else {
            self.allocate(|runtime| {
                let heap = &mut runtime.heap;
                heap.symbol_registry.insert(
                    &mut heap.symbols,
                    &heap.strings,
                    &heap.ledger,
                    SymbolDescription::String(id),
                    true,
                    false,
                )
            })?
        };
        self.root(Value::symbol(symbol))
    }

    pub fn new_object(&mut self) -> JsResult<Handle<'s>> {
        let proto = self.realm().object_proto;
        self.make_object(Some(proto), ObjectFlags::EXTENSIBLE, |_| {
            Ok(ObjectKind::Ordinary)
        })
    }

    pub fn new_object_with_proto(&mut self, proto: Option<Handle<'s>>) -> JsResult<Handle<'s>> {
        let proto = match proto {
            Some(handle) => Some(self.object_id(handle)?),
            None => None,
        };
        self.make_object(proto, ObjectFlags::EXTENSIBLE, |_| Ok(ObjectKind::Ordinary))
    }

    pub(crate) fn make_object(
        &mut self,
        proto: Option<ObjId>,
        flags: ObjectFlags,
        f: impl Fn(&HeapLedger) -> AllocResult<ObjectKind>,
    ) -> JsResult<Handle<'s>> {
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let data = f(&heap.ledger)?;
            heap.insert_object(proto, flags, data)
        })?;
        self.root(Value::object(id))
    }

    pub fn object_id(&mut self, handle: Handle<'s>) -> JsResult<ObjId> {
        self.get(handle)
            .as_object()
            .ok_or_else(|| self.throw_type_error("expected an object"))
    }

    pub fn new_array(&mut self) -> JsResult<Handle<'s>> {
        let proto = self.realm().array_proto;
        let realm = self.realm;
        self.make_object(
            Some(proto),
            ObjectFlags::EXTENSIBLE | ObjectFlags::FAST_ARRAY | ObjectFlags::IS_EXOTIC,
            |ledger| {
                Ok(ObjectKind::Array(TrackedBox::new(
                    ledger,
                    ArrayData {
                        elements: TrackedVec::new(),
                        length: 0,
                        length_writable: true,
                        realm,
                    },
                )?))
            },
        )
    }

    pub fn new_native(&mut self, function: NativeFnId, constructor: bool) -> JsResult<Handle<'s>> {
        let proto = self.realm().function_proto;
        let realm = self.realm;
        let mut flags = ObjectFlags::EXTENSIBLE;
        flags.set(ObjectFlags::IS_CONSTRUCTOR, constructor);
        self.make_object(Some(proto), flags, |_| {
            Ok(ObjectKind::NativeFunction(NativeFunctionData {
                function,
                realm,
            }))
        })
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn new_bytecode(
        &mut self,
        ops: &[MiniOp],
        constants: Args<'s>,
        closure: Args<'s>,
        constructor: bool,
    ) -> JsResult<Handle<'s>> {
        assert!(
            ops.iter()
                .all(|op| !matches!(op, MiniOp::Push(value) if value.is_gc())),
            "use the constant pool for GC values"
        );
        let realm = self.realm;
        let proto = self.realm().function_proto;
        let mut flags = ObjectFlags::EXTENSIBLE;
        flags.set(ObjectFlags::IS_CONSTRUCTOR, constructor);
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let stack = &runtime.vm.stack;
            let copy_args = |args: Args<'_>| {
                TrackedVec::from_slice(
                    &heap.ledger,
                    &stack[args.start as usize..args.start as usize + args.len()],
                )
            };
            let function = BytecodeFunc {
                code: TrackedVec::from_slice(&heap.ledger, ops)?,
                constants: copy_args(constants)?,
                compiled: None,
            };
            let code = heap.bytecode.insert(&heap.ledger, function)?;
            let data = TrackedBox::new(
                &heap.ledger,
                BytecodeFunctionData {
                    code,
                    realm,
                    closure: copy_args(closure)?,
                    home_object: None,
                    is_class_constructor: false,
                    is_arrow: false,
                    is_derived_constructor: false,
                },
            )?;
            heap.insert_object(Some(proto), flags, ObjectKind::BytecodeFunction(data))
        })?;
        self.root(Value::object(id))
    }

    pub fn bind_function(
        &mut self,
        target: Handle<'s>,
        this: Handle<'s>,
        args: Args<'s>,
    ) -> JsResult<Handle<'s>> {
        let target = self.object_id(target)?;
        if !crate::ops::call::is_callable(self.heap(), target) {
            return Err(self.throw_type_error("not a function"));
        }
        let value = self.get(this);
        let proto = self.heap().shape(self.heap().object(target).shape).proto;
        let mut flags = ObjectFlags::EXTENSIBLE;
        flags.set(
            ObjectFlags::IS_CONSTRUCTOR,
            self.heap()
                .object(target)
                .flags
                .contains(ObjectFlags::IS_CONSTRUCTOR),
        );
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let args = TrackedVec::from_slice(
                &heap.ledger,
                &runtime.vm.stack[args.start as usize..args.start as usize + args.len()],
            )?;
            let bound = TrackedBox::new(
                &heap.ledger,
                BoundFunctionData {
                    target,
                    this_value: value,
                    args,
                },
            )?;
            heap.insert_object(proto, flags, ObjectKind::BoundFunction(bound))
        })?;
        self.root(Value::object(id))
    }

    pub fn enqueue_job(&mut self, callback: Handle<'s>, argument: Handle<'s>) -> JsResult<()> {
        let callback = self.object_id(callback)?;
        if !crate::ops::call::is_callable(self.heap(), callback) {
            return Err(self.throw_type_error("job callback is not callable"));
        }
        let job = Job {
            callback,
            argument: self.get(argument),
            realm: self.realm,
        };
        self.allocate(|runtime| {
            runtime.reserve_jobs(1)?;
            runtime.job_queue.push_reserved(job);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handles_are_four_bytes() {
        assert_eq!(size_of::<Handle<'_>>(), 4);
    }

    fn str_id(value: Value) -> StrId {
        let ValueKind::String(id) = value.decode() else {
            panic!("expected a string");
        };
        id
    }

    #[test]
    fn rope_memo_reuses_two_joins_without_charging_or_allocating_slots() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        runtime.set_gc_stress_interval(usize::MAX);
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let head = ctx.new_string(&"a".repeat(62)).unwrap();
            let wide = ctx.new_utf16(&[0xd800]).unwrap();
            let tail = ctx.new_utf16(&[0xff]).unwrap();
            let first = ctx.concat_strings(head, wide).unwrap();
            let second = ctx.concat_strings(first, tail).unwrap();
            let live = ctx.heap().strings.len();
            let used = ctx.heap().ledger.used_bytes();
            ctx.heap().ledger.fail_after(Some(0));
            let repeated = ctx.concat_strings(head, wide).unwrap();
            assert_eq!(ctx.get(repeated), ctx.get(first));
            let repeated = ctx.concat_strings(repeated, tail).unwrap();
            assert_eq!(ctx.get(repeated), ctx.get(second));
            assert_eq!(ctx.heap().strings.len(), live);
            assert_eq!(ctx.heap().ledger.used_bytes(), used);
            assert_eq!(
                ctx.heap().ledger.charge_bytes(1),
                Err(AllocError::Failpoint)
            );
            ctx.heap().ledger.fail_after(None);
            let id = str_id(ctx.get(repeated));
            assert!(
                ctx.heap()
                    .string_units(id)
                    .eq([b'a' as u16; 62].into_iter().chain([0xd800, 0xff]))
            );

            let more = ctx.concat_strings(second, tail).unwrap();
            let more_again = ctx.concat_strings(second, tail).unwrap();
            assert_ne!(ctx.get(more), ctx.get(more_again));
            let reverse = ctx.concat_strings(wide, head).unwrap();
            assert_eq!(
                ctx.heap().string_units(str_id(ctx.get(reverse))).next(),
                Some(0xd800)
            );
        });
    }

    #[test]
    fn a_flattened_rope_is_ascii_when_each_piece_is() {
        // Joining past the rope depth limit flattens. The pieces are an
        // ASCII prefix, a slice of a string that isn't ASCII, and one-letter
        // strings, ASCII or not.
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let not_ascii = format!("{}é{}", "b".repeat(2000), "c".repeat(2000));
            let base = ctx.new_string(&not_ascii).unwrap();
            for (slice, letter, ascii) in [
                (0..1500, "x", true),
                (1990..2010, "x", false),
                (0..1500, "é", false),
                (2002..4001, "y", true),
            ] {
                let mut joined = ctx.new_string(&"a".repeat(40)).unwrap();
                let slice = ctx.string_slice(base, slice.start, slice.end).unwrap();
                joined = ctx.concat_strings(joined, slice).unwrap();
                let piece = ctx.new_string(letter).unwrap();
                for _ in 0..=MAX_ROPE_DEPTH {
                    joined = ctx.concat_strings(joined, piece).unwrap();
                    if ctx.heap().string(str_id(ctx.get(joined))).depth() == 0 {
                        break;
                    }
                }
                let id = str_id(ctx.get(joined));
                let string = ctx.heap().string(id);
                let bytes = string.as_latin1().expect("flat after the depth limit");
                assert_eq!(string.is_ascii(), ascii);
                assert_eq!(bytes.is_ascii(), ascii);
            }
        });
    }

    #[test]
    fn rope_memo_does_not_return_a_result_swept_on_allocation_entry() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        runtime.set_gc_stress_interval(usize::MAX);
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let head = ctx.new_string(&"a".repeat(31)).unwrap();
            let tail = ctx.new_string("b").unwrap();
            let (a, b) = (str_id(ctx.get(head)), str_id(ctx.get(tail)));
            ctx.collect();
            let dead = ctx.concat_string_ids(a, b).unwrap();
            assert!(ctx.heap().strings.get_weak(dead).is_some());
            ctx.heap().ledger.set_gc_threshold(0);
            let before = ctx.heap().collection_count();
            let value = ctx.concat_strings(head, tail).unwrap();
            let fresh = str_id(ctx.get(value));
            assert_eq!(ctx.heap().collection_count(), before + 1);
            assert!(ctx.heap().strings.get_weak(dead).is_none());
            assert_eq!(fresh.index(), dead.index());
            assert_ne!(fresh.generation(), dead.generation());
            assert!(
                ctx.heap()
                    .string_units(fresh)
                    .eq([b'a' as u16; 31].into_iter().chain([b'b' as u16]))
            );
        });
    }

    #[test]
    fn rope_memo_rejects_a_stale_result_in_a_reused_slot() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        runtime.set_gc_stress_interval(usize::MAX);
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let head = ctx.new_string(&"a".repeat(31)).unwrap();
            let tail = ctx.new_string("b").unwrap();
            let (a, b) = (str_id(ctx.get(head)), str_id(ctx.get(tail)));
            let stale = ctx.concat_string_ids(a, b).unwrap();
            // Reuse the slot without a collection so the memo needs its generation check.
            ctx.runtime.heap.strings.remove(stale).unwrap();
            let unrelated = ctx.new_string("replacement").unwrap();
            let unrelated = str_id(ctx.get(unrelated));
            assert_eq!(unrelated.index(), stale.index());
            let joined = ctx.concat_strings(head, tail).unwrap();
            let joined = str_id(ctx.get(joined));
            assert_ne!(joined.index(), stale.index());
            assert_eq!(ctx.heap().string(joined).len(), 32);
        });
    }

    #[test]
    fn rope_memo_clears_when_the_collector_cannot_finish_marking() {
        struct PanicOnTrace;
        impl crate::host::HostData for PanicOnTrace {
            fn trace(&self, _: &crate::gc::Tracer<'_>) {
                panic!("host trace failed");
            }
        }
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        runtime.set_gc_stress_interval(usize::MAX);
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let head = ctx.new_string(&"a".repeat(31)).unwrap();
            let tail = ctx.new_string("b").unwrap();
            let (a, b) = (str_id(ctx.get(head)), str_id(ctx.get(tail)));
            let result = ctx.concat_string_ids(a, b).unwrap();
            assert_eq!(ctx.runtime.heap.recent_rope_join(a, b), Some(result));
            ctx.runtime.heap.state.set(PanicOnTrace);
            let before = ctx.heap().collection_count();
            ctx.collect();
            assert!(ctx.runtime.vm.interrupts.take_panic().is_some());
            assert_eq!(ctx.heap().collection_count(), before);
            assert!(ctx.heap().strings.get_weak(result).is_some());
            assert_eq!(ctx.runtime.heap.recent_rope_join(a, b), None);
        });
    }

    #[test]
    fn long_string_slices_share_a_live_flat_base() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let (value, base) = ctx.with_scope(|ctx| {
                let text = "0123456789".repeat(2048);
                let source = ctx.new_string(&text).unwrap();
                let ValueKind::String(base) = ctx.get(source).decode() else { unreachable!() };
                let first = ctx.string_slice(source, 7, text.len() - 7).unwrap();
                let second = ctx.string_slice(first, 8, text.len() - 22).unwrap();
                (ctx.get(second), base)
            });
            let result = ctx.root(value).unwrap();
            ctx.collect();
            let ValueKind::String(id) = ctx.get(result).decode() else { unreachable!() };
            assert!(matches!(ctx.heap().string(id), JsString::Slice { base: actual, start: 15, .. } if *actual == base));
            assert_eq!(JsString::unit_at(&ctx.heap().strings, id, 0), Some(u16::from(b'5')));
            assert_eq!(JsString::unit_at(&ctx.heap().strings, id, ctx.heap().string(id).len()), None);
            assert!(ctx.heap().string_units(id).take(4).eq("5678".encode_utf16()));
            let independent = ctx.string_slice(result, 2, 10).unwrap();
            let ValueKind::String(id) = ctx.get(independent).decode() else { unreachable!() };
            assert_eq!(ctx.heap().string(id).as_latin1(), Some(b"78901234".as_slice()));
        });
    }

    #[test]
    fn medium_slices_share_bounded_backings_and_release_large_ones() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            for (len, shared) in [(65_536, true), (262_145, false)] {
                let (value, base) = ctx.with_scope(|ctx| {
                    let text = b"\xE9".repeat(len);
                    let source = ctx.new_latin1(&text).unwrap();
                    let ValueKind::String(base) = ctx.get(source).decode() else {
                        unreachable!()
                    };
                    let slice = ctx.string_slice(source, len - 1024, len).unwrap();
                    (ctx.get(slice), base)
                });
                ctx.root(value).unwrap();
                ctx.collect();
                let ValueKind::String(id) = value.decode() else {
                    unreachable!()
                };
                assert_eq!(ctx.heap().strings.get_weak(base).is_some(), shared);
                assert_eq!(ctx.heap().string(id).len(), 1024);
                assert!(ctx.heap().string_units(id).all(|unit| unit == 0xe9));
            }
        });
    }

    #[test]
    fn latin1_rope_flatten_copies_slices_and_preserves_non_ascii() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let source = ctx.new_latin1(&[0xe9; 2048]).unwrap();
            let mut rope = ctx.string_slice(source, 512, 1536).unwrap();
            let suffix = ctx.new_latin1(b"!?;").unwrap();
            for _ in 0..=MAX_ROPE_DEPTH {
                rope = ctx.concat_strings(rope, suffix).unwrap();
            }
            ctx.flatten_string(rope).unwrap();
            let ValueKind::String(id) = ctx.get(rope).decode() else {
                unreachable!()
            };
            let string = ctx.heap().string(id);
            let flat = string.as_latin1().unwrap();
            assert!(!string.is_ascii());
            assert_eq!(&flat[..1024], &[0xe9; 1024]);
            assert_eq!(
                &flat[1024..],
                b"!?;".repeat(usize::from(MAX_ROPE_DEPTH) + 1)
            );
        });
    }

    #[test]
    fn interning_live_text_does_not_allocate_another_string() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let key = ctx
                .intern_str("name outside the builtin atom table")
                .unwrap();
            let count = ctx.heap().strings.len();
            assert_eq!(
                ctx.intern_str("name outside the builtin atom table")
                    .unwrap(),
                key
            );
            assert_eq!(ctx.heap().strings.len(), count);
        });
    }

    #[test]
    fn ascii_string_cache_is_weak_and_shared_by_constructors() {
        let mut runtime = Runtime::new(crate::EngineLimits::default()).unwrap();
        let realm = runtime.default_realm();
        let before = runtime.with_scope(realm, |ctx| {
            let text = ctx.new_string("\u{7}").unwrap();
            ctx.collect();
            let utf16 = ctx.new_utf16(&[7]).unwrap();
            let latin1 = ctx.new_latin1(&[7]).unwrap();
            let empty = ctx.new_utf16(&[]).unwrap();
            let joined = ctx.concat_strings(empty, utf16).unwrap();
            assert_eq!(ctx.get(utf16), ctx.get(text));
            assert_eq!(ctx.get(latin1), ctx.get(text));
            assert_eq!(ctx.get(joined), ctx.get(text));
            ctx.get(text)
        });
        runtime.with_scope(realm, |ctx| {
            ctx.collect();
            let text = ctx.new_string("\u{7}").unwrap();
            assert_ne!(ctx.get(text), before);
        });
    }
}
