use crate::arena::{Arena, ArenaItem, Wait};
use crate::atom::PropKey;
#[cfg(feature = "gc_stress")]
use crate::atom::{AtomTable, KeyKind};
use std::any::Any;
use std::cell::Cell;
use std::num::NonZeroU32;

use crate::heap::{Heap, HeapId};
use crate::ledger::{TrackedDeque, TrackedVec};
use crate::object::{ObjectData, WeakEntries, WeakKey};
use crate::realm::Runtime;
use crate::value::*;
use crate::vm::Job;

macro_rules! heap_arenas {
    ($apply:ident) => {
        $apply!(
            objects, strings, shapes, symbols, bigints, bytecode, modules, var_refs, accessors,
            coroutines, realms
        )
    };
}

pub trait Trace {
    fn trace(&self, tracer: &Tracer<'_>);
}

/// Shows that the collector is running. Only this module makes one, so only the collector can
/// open cells without the write barrier, which it does to drop references, never to add them.
pub(crate) struct Collecting(());

/// Marks the JavaScript values kept in host data during collection.
pub struct Tracer<'h> {
    heap: &'h Heap,
    /// Where the engine keeps a host panic, which a panic of host data's
    /// `trace` goes to at once.
    kept: &'h Cell<Option<Box<dyn Any + Send>>>,
    /// Whether host data's `trace` panicked, which abandons the marking.
    panicked: Cell<bool>,
    /// The last of the weak map rows whose keys were marked after the rows waited for them.
    /// The rows form a ring through their links.
    released: Cell<Option<Row>>,
}

/// A row of a weak map that marking has reached, by the map's slot and the row's index. A
/// map's rows have distinct live keys, and each arena holds fewer than 2^31 cells, so a row's
/// index fits in 32 bits.
#[derive(Clone, Copy, PartialEq)]
struct Row {
    map: u32,
    row: u32,
}

impl Row {
    fn bits(self) -> u64 {
        (u64::from(self.map) << 32) | u64::from(self.row)
    }

    fn from_bits(bits: u64) -> Self {
        Self {
            map: (bits >> 32) as u32,
            row: bits as u32,
        }
    }
}

// A weak map's row waits for its key without memory of its own. An unmarked key holds the slot
// of the first map whose row waits for it, and the rows waiting for one key form a ring through
// the links their maps keep, with that map's row last. Marking the key hands the ring to
// `released`, and the loop in `collect` traces the values in it. Each row is looked at once when
// its map is traced and at most once more when its key is marked.
impl Tracer<'_> {
    fn rows(&self, map: u32) -> &WeakEntries<(WeakKey, Value)> {
        let id = self.heap.objects.live_id(map).expect("a traced weak map");
        let ObjectData::WeakMap(data) = &self.heap.objects.get_weak(id).unwrap().data else {
            unreachable!()
        };
        &data.entries
    }

    fn row(&self, row: Row) -> (Value, &Cell<u64>) {
        self.rows(row.map).at(row.row as usize)
    }

    /// The last row of the ring waiting for `key`, which holds `map`.
    fn last_row(&self, key: WeakKey, map: NonZeroU32) -> Row {
        let map = map.get() - 1;
        let row = self.rows(map).row(key).expect("a waiting key has a row");
        Row {
            map,
            row: row as u32,
        }
    }

    /// Traces the values whose keys are marked, and makes the other rows wait for their keys.
    #[inline(never)]
    fn weak_map(&self, map: ObjId, entries: &WeakEntries<(WeakKey, Value)>) {
        let held = NonZeroU32::new(map.index() + 1).unwrap();
        for (row, &(key, value)) in entries.iter().enumerate() {
            #[cfg(test)]
            counts::add(&counts::ENTRY_VISITS);
            let wait = match key {
                WeakKey::Object(id) => self.heap.objects.wait(id, held),
                WeakKey::Symbol(id) => self.heap.symbols.wait(id, held),
            };
            let this = Row {
                map: map.index(),
                row: row as u32,
            };
            let link = entries.at(row).1;
            match wait {
                Wait::Marked => value.trace(self),
                Wait::First => link.set(this.bits()),
                Wait::After(first) => {
                    let last = self.row(self.last_row(key, first)).1;
                    link.set(last.replace(this.bits()));
                }
            }
        }
    }

    /// Hands the rows that waited for `key` to `released`, now that it is marked.
    #[cold]
    fn release(&self, key: WeakKey, map: NonZeroU32) {
        let last = self.last_row(key, map);
        if let Some(before) = self.released.replace(Some(last)) {
            // Swapping the links of two rings' last rows joins the rings.
            self.row(before).1.swap(self.row(last).1);
        }
    }

    /// Traces the values of the rows released so far. Returns whether there were any.
    fn trace_released(&self) -> bool {
        let Some(last) = self.released.take() else {
            return false;
        };
        let mut at = Row::from_bits(self.row(last).1.get());
        loop {
            #[cfg(test)]
            counts::add(&counts::ENTRY_VISITS);
            let (value, link) = self.row(at);
            let next = Row::from_bits(link.get());
            value.trace(self);
            if at == last {
                return true;
            }
            at = next;
        }
    }
}

impl Tracer<'_> {
    pub(crate) fn epoch(&self) -> u64 {
        self.heap.trace_epoch
    }

    pub(crate) fn heap_id(&self) -> HeapId {
        self.heap.id
    }

    pub(crate) fn heap(&self) -> &Heap {
        self.heap
    }

    pub(crate) fn keep_panic(&self, payload: Box<dyn Any + Send>) {
        let mut first = self.kept.take();
        crate::panics::keep_first(&mut first, payload);
        self.kept.set(first);
        self.panicked.set(true);
    }

    pub(crate) fn key(&self, key: PropKey) {
        if let Some(value) = self.heap.dynamic_key_value(key) {
            value.trace(self);
        } else {
            #[cfg(feature = "gc_stress")]
            match key.decode() {
                KeyKind::String(atom) if AtomTable::builtin(atom).is_none() => {
                    panic!("USE-AFTER-GC: unrooted or stale handle")
                }
                KeyKind::Symbol(_) => panic!("USE-AFTER-GC: unrooted or stale handle"),
                _ => {}
            }
        }
    }
}

impl<T: Trace> Trace for Option<T> {
    fn trace(&self, tracer: &Tracer<'_>) {
        if let Some(value) = self {
            value.trace(tracer);
        }
    }
}

impl<T: Trace> Trace for [T] {
    fn trace(&self, tracer: &Tracer<'_>) {
        for entry in self {
            entry.trace(tracer);
        }
    }
}

impl<T: Trace> Trace for TrackedVec<T> {
    fn trace(&self, tracer: &Tracer<'_>) {
        (**self).trace(tracer);
    }
}

impl<T: Trace> Trace for TrackedDeque<T> {
    fn trace(&self, tracer: &Tracer<'_>) {
        for entry in self.iter() {
            entry.trace(tracer);
        }
    }
}

impl<T: Trace, U: Trace> Trace for (T, U) {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.0.trace(tracer);
        self.1.trace(tracer);
    }
}

macro_rules! trace_ids {
    ($($id:ident => $arena:ident),+ $(,)?) => {$(
        impl Trace for $id {
            fn trace(&self, tracer: &Tracer<'_>) { tracer.heap.$arena.mark(*self); }
        }
    )+};
}

trace_ids!(StrId => strings, ShapeId => shapes, BigIntId => bigints, BcId => bytecode,
    ModId => modules, VarRefId => var_refs, AccId => accessors, CoroId => coroutines, RealmId => realms);

impl Trace for ObjId {
    fn trace(&self, tracer: &Tracer<'_>) {
        let key = WeakKey::Object(*self);
        tracer
            .heap
            .objects
            .mark_then(*self, |map| tracer.release(key, map));
    }
}

impl Trace for SymId {
    fn trace(&self, tracer: &Tracer<'_>) {
        let key = WeakKey::Symbol(*self);
        tracer
            .heap
            .symbols
            .mark_then(*self, |map| tracer.release(key, map));
    }
}

impl Trace for Value {
    fn trace(&self, tracer: &Tracer<'_>) {
        match self.decode() {
            ValueKind::Object(id) => id.trace(tracer),
            ValueKind::String(id) => id.trace(tracer),
            ValueKind::Symbol(id) => id.trace(tracer),
            ValueKind::BigInt(id) => id.trace(tracer),
            ValueKind::Bytecode(id) => id.trace(tracer),
            ValueKind::Module(id) => id.trace(tracer),
            ValueKind::VarRef(id) => id.trace(tracer),
            ValueKind::Accessor(id) => id.trace(tracer),
            ValueKind::BindingKey(key, _) => key.trace(tracer),
            ValueKind::Empty => {
                if let Some(index) = self.auto_native_realm() {
                    // A lazy slot keeps the realm that will materialize its value alive.
                    tracer.heap.realms.live_id(index).unwrap().trace(tracer);
                }
            }
            ValueKind::Float64(_)
            | ValueKind::Int32(_)
            | ValueKind::Bool(_)
            | ValueKind::Null
            | ValueKind::Undefined
            | ValueKind::Uninitialized
            | ValueKind::ShortBigInt(_)
            | ValueKind::CatchOffset(_) => {}
        }
    }
}

fn marked(
    objects: &Arena<crate::object::JsObject>,
    symbols: &Arena<crate::symbol::SymbolData>,
    key: WeakKey,
) -> bool {
    match key {
        WeakKey::Object(id) => objects.is_marked(id),
        WeakKey::Symbol(id) => symbols.is_marked(id),
    }
}

impl Runtime {
    pub fn collect(&mut self) {
        let collecting = Collecting(());
        let heap = &mut self.heap;
        // A collection abandoned after a host trace panic cannot reuse its marks.
        heap.trace_epoch += 1;
        heap.clear_rope_joins();
        heap.ledger.fold_releases();
        heap.drain_persistent_releases();
        let mut weak_maps = None;
        let mut finalizers = None;
        let mut other_weak = None;
        let trace_panic = {
            let tracer = Tracer {
                heap,
                kept: self.vm.interrupts.kept(),
                panicked: Cell::new(false),
                released: Cell::new(None),
            };
            self.vm.stack.trace(&tracer);
            self.vm.key_roots.trace(&tracer);
            self.vm.frames.trace(&tracer);
            for (_, result) in self.vm.construction_results.iter() {
                result.trace(&tracer);
            }
            self.vm.exception.trace(&tracer);
            self.vm.stack_capture.trace(&tracer);
            self.vm.thrown_frames.trace(&tracer);
            self.realms.trace(&tracer);
            self.active_coroutines.trace(&tracer);
            self.job_queue.trace(&tracer);
            self.unhandled_rejections.trace(&tracer);
            self.async_waits.trace(&tracer);
            heap.symbol_registry.trace(&tracer);
            heap.state.trace(&tracer);
            for (_, record) in heap.persistent_roots.iter() {
                record.trace(&tracer);
            }
            for key in heap.kept_objects.iter() {
                key.value().trace(&tracer);
            }

            #[inline(always)]
            fn drain<T: ArenaItem + Trace>(arena: &Arena<T>, tracer: &Tracer<'_>) -> bool {
                let mut advanced = false;
                while let Some((_, value)) = arena.pop_gray() {
                    value.trace(tracer);
                    advanced = true;
                }
                advanced
            }

            loop {
                let mut advanced = false;
                while let Some((id, object)) = heap.objects.pop_gray() {
                    let head = match &object.data {
                        ObjectData::WeakMap(map) => {
                            tracer.weak_map(id, &map.entries);
                            Some(&mut weak_maps)
                        }
                        ObjectData::FinalizationRegistry(_) => Some(&mut finalizers),
                        ObjectData::WeakSet(_) | ObjectData::WeakRef(_) => Some(&mut other_weak),
                        _ => None,
                    };
                    if let Some(head) = head {
                        heap.objects.link_black(id, head);
                    }
                    object.trace(&tracer);
                    advanced = true;
                }
                macro_rules! drain_all {
                    (objects, $($arena:ident),+ $(,)?) => { $( advanced |= drain(&heap.$arena, &tracer); )+ };
                }
                heap_arenas!(drain_all);
                advanced |= tracer.trace_released();
                if advanced {
                    continue;
                }
                // The cache keeps the modules of live realms. Scanning it only once the rest
                // of the heap is marked keeps a long chain of cells from rescanning it for
                // each round.
                #[cfg(test)]
                counts::add(&counts::MODULE_SCANS);
                for &id in self.modules.iter() {
                    if !heap.modules.is_marked(id)
                        && heap
                            .modules
                            .get(id)
                            .unwrap()
                            .realm
                            .is_none_or(|realm| heap.realms.is_marked(realm))
                    {
                        id.trace(&tracer);
                        advanced = true;
                    }
                }
                if !advanced {
                    break;
                }
            }
            tracer.panicked.get()
        };
        if trace_panic {
            // Host data that panicked while tracing may have left values
            // unmarked, so this collection frees nothing.
            macro_rules! unmark_all {
                ($($arena:ident),+ $(,)?) => { $( heap.$arena.unmark_all(); )+ };
            }
            heap_arenas!(unmark_all);
            heap.ledger.after_collection(0);
            self.vm.interrupts.raise();
            return;
        }
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::Collection);

        // The module cache keeps records for a live realm but doesn't root the realm itself.
        self.modules.retain(|id| heap.modules.is_marked(*id));
        heap.atoms.prune(&heap.strings);
        heap.long_hashes.get_mut().prune(&heap.strings);
        heap.symbol_registry.prune(&heap.symbols);
        heap.prune_empty_shapes();
        for object in heap.objects.linked(finalizers) {
            let ObjectData::FinalizationRegistry(registry) = &object.data else {
                unreachable!()
            };
            for entry in registry.entries.iter() {
                if !marked(&heap.objects, &heap.symbols, entry.target) {
                    self.job_queue.push_reserved(Job {
                        callback: registry.cleanup,
                        argument: entry.held,
                        realm: registry.realm,
                    });
                }
            }
        }
        // Host finalizers run here, each under its own catch, and a panic
        // goes where the engine keeps one at once.
        let kept = self.vm.interrupts.kept_mut();
        let earlier = kept.is_some();
        heap.objects.sweep_with(|object| {
            if object.data.runs_host_code() {
                crate::host::release_host_object(object, kept);
            }
        });
        let finalizer_panicked = !earlier && kept.is_some();
        macro_rules! sweep_rest {
            (objects, $($arena:ident),+ $(,)?) => { $( heap.$arena.sweep(); )+ };
        }
        heap_arenas!(sweep_rest);
        if finalizer_panicked {
            self.vm.interrupts.raise();
        }

        let mut registrations = 0;
        for list in [weak_maps, finalizers, other_weak] {
            heap.objects
                .sweep_linked_mut(&collecting, list, |object, objects| {
                    let alive = |key| match key {
                        WeakKey::Object(id) => objects(id),
                        WeakKey::Symbol(id) => heap.symbols.get_weak(id).is_some(),
                    };
                    match &mut object.data {
                        ObjectData::WeakMap(map) => map.entries.retain(|(key, _)| alive(*key)),
                        ObjectData::WeakSet(set) => set.entries.retain(|key| alive(*key)),
                        ObjectData::WeakRef(reference)
                            if reference.target.is_some_and(|key| !alive(key)) =>
                        {
                            reference.target = None
                        }
                        ObjectData::FinalizationRegistry(registry) => {
                            registry.entries.retain(|entry| alive(entry.target));
                            for entry in registry.entries.iter_mut() {
                                if entry.token.is_some_and(|token| !alive(token)) {
                                    entry.token = None;
                                }
                            }
                            registrations += registry.entries.len();
                        }
                        _ => {}
                    }
                });
        }
        // The registries that died took their entries with them.
        heap.registrations = registrations;
        heap.shapes.sweep_live_mut(&collecting, |shape, shapes| {
            shape.retain_transitions(shapes)
        });
        heap.recycle_retired_ids();

        let mut slack = 0;
        macro_rules! shrink_all {
            ($($arena:ident),+ $(,)?) => { $(
                heap.$arena.shrink_after_gc(&heap.ledger);
                slack += heap.$arena.slack_bytes();
            )+ };
        }
        heap_arenas!(shrink_all);
        shrink_all!(persistent_roots);
        heap.collections += 1;
        heap.ledger.fold_releases();
        heap.ledger.after_collection(slack);
        // The heap is whole again, and no borrow of it outlives this call.
        self.vm.interrupts.after_collection();
    }

    pub fn clear_kept_objects(&mut self) {
        if !self.heap.kept_objects.is_empty() {
            self.heap.kept_objects.clear();
        }
    }
}

impl Heap {
    /// Gives retired slots back to their arenas, and the numbers of dead atoms and symbols back
    /// to their tables. A slot freed at its last generation retires, since an id that outlived
    /// its cell would match the slot's next cell once the generation wrapped, and a dead atom's
    /// or symbol's key would name the next one to take its number. The collection has just
    /// dropped every dead id and key from the holders it prunes, and the caches that keep them
    /// without tracing them forget theirs here. `Stored` also keeps the slot's recycle count, and
    /// an id of a persistent root lives only in the token that releasing it consumes.
    fn recycle_retired_ids(&mut self) {
        let mut recyclable =
            self.atoms.has_dead_to_release() || self.symbol_registry.has_dead_to_release();
        macro_rules! any_recyclable {
            ($($arena:ident),+ $(,)?) => { $( recyclable |= self.$arena.has_recyclable(); )+ };
        }
        heap_arenas!(any_recyclable);
        if recyclable {
            for (_, code) in self.bytecode.iter() {
                if let Some(fast) = code.compiled.as_ref().and_then(|f| f.fast.as_deref()) {
                    fast.forget_cells();
                }
            }
            macro_rules! recycle_all {
                ($($arena:ident),+ $(,)?) => { $( self.$arena.recycle(); )+ };
            }
            heap_arenas!(recycle_all);
            self.atoms.release_dead();
            self.symbol_registry.release_dead();
        }
        self.persistent_roots.recycle();
    }
}

/// Counts marking's work on this thread, so tests can bound it.
#[cfg(test)]
pub(crate) mod counts {
    use std::cell::Cell;
    use std::thread::LocalKey;

    thread_local! {
        /// How many times marking looked at a weak map entry.
        pub(crate) static ENTRY_VISITS: Cell<usize> = const { Cell::new(0) };
        /// How many times marking scanned the module cache.
        pub(crate) static MODULE_SCANS: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn add(count: &'static LocalKey<Cell<usize>>) {
        count.set(count.get() + 1);
    }

    pub(crate) fn take(count: &'static LocalKey<Cell<usize>>) -> usize {
        count.replace(0)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::EngineLimits;
    use crate::api::{EvalOptions, JsEngine};
    use crate::arena::test_limits::GenerationLimit;
    use crate::embed::{ModuleLoader, ModuleSource};
    use crate::ledger::AllocError;
    use crate::ops::weak::{new_weak_map, weak_map_set};

    fn run(engine: &mut JsEngine, script: &str) -> String {
        engine
            .eval_to_string(script, EvalOptions::default())
            .unwrap()
    }

    /// Runs `setup`, collects, and gives what `check` says after the collection.
    fn after_collection(setup: &str, check: &str) -> String {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        run(&mut engine, setup);
        engine.collect_garbage();
        engine.run_jobs().unwrap();
        run(&mut engine, check)
    }

    #[test]
    fn marking_a_chain_of_weak_map_entries_visits_each_entry_a_few_times() {
        const N: usize = 20_000;
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        // Inserted from the far end, so each key is marked only after its row was first seen.
        run(
            &mut engine,
            &format!(
                "var keys = [], map = new WeakMap();
                for (var i = 0; i <= {N}; i++) keys.push({{}});
                for (var i = {N} - 1; i >= 0; i--) map.set(keys[i], keys[i + 1]);
                var root = keys[0], end = new WeakRef(keys[{N}]);
                keys = null;"
            ),
        );
        counts::take(&counts::ENTRY_VISITS);
        engine.collect_garbage();
        let visits = counts::take(&counts::ENTRY_VISITS);
        assert!(visits <= 2 * N, "{visits} visits for {N} entries");
        assert_eq!(run(&mut engine, "end.deref() !== undefined"), "true");
        run(&mut engine, "root = null");
        engine.collect_garbage();
        assert_eq!(run(&mut engine, "end.deref() === undefined"), "true");
    }

    /// Serves the same small module for every specifier.
    struct AnyModule;

    impl ModuleLoader for AnyModule {
        fn load(&self, _: &str, _: Option<&str>) -> Result<ModuleSource, String> {
            Ok(ModuleSource::js("export default 1;"))
        }
    }

    #[test]
    fn marking_scans_the_module_cache_a_few_times_however_long_a_chain_it_follows() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        engine.set_module_loader(Arc::new(AnyModule));
        // Objects linked through getters take a round of marking per link.
        run(
            &mut engine,
            "for (var i = 0; i < 10; i++) import('m' + i);
            function getter() {}
            var head = null;
            for (var i = 0; i < 1000; i++) {
                var g = getter.bind(null), o = {};
                g.next = head;
                Object.defineProperty(o, 'p', {get: g});
                head = o;
            }",
        );
        engine.run_jobs().unwrap();
        assert!(engine.runtime().modules.len() >= 10);
        counts::take(&counts::MODULE_SCANS);
        engine.collect_garbage();
        let scans = counts::take(&counts::MODULE_SCANS);
        assert!(scans <= 2, "{scans} scans");
        assert!(engine.runtime().modules.len() >= 10);
    }

    #[test]
    fn churn_that_retires_slots_leaves_allocation_working() {
        let _limit = GenerationLimit::set(3);
        let mut engine = JsEngine::new(EngineLimits {
            heap_bytes: 4 << 20,
            ..Default::default()
        })
        .unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(1000);
        let before = engine.runtime().heap.collections;
        run(
            &mut engine,
            "for (var i = 0; i < 1000000; i++) { var o = {i: i}; }",
        );
        assert!(engine.runtime().heap.collections - before > 20);
        let check = "var kept = []; for (var i = 0; i < 1000; i++) kept.push({i: i}); kept.length";
        assert_eq!(run(&mut engine, check), "1000");
    }

    #[test]
    fn churning_names_and_symbols_past_the_number_limits_leaves_new_ones_working() {
        use crate::atom::{FIRST_DYNAMIC_ATOM, test_limits::NumberLimits};

        let _limits = NumberLimits::set(FIRST_DYNAMIC_ATOM + 20_000, 20_000, 256);
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(1000);
        run(
            &mut engine,
            "function get(o, k) { return o[k]; }
            for (var i = 0; i < 100000; i++) {
                var o = {}; o['name' + i] = i;
                if (get(o, 'name' + i) !== i) throw new Error('lost ' + i);
                Symbol('s' + i);
            }
            0;",
        );
        let check = "var o = {}, s = Symbol('fresh'); o.freshName = 1; o[s] = 2;
            [o.freshName, o[s], Object.keys(o).join(), String(s)].join()";
        assert_eq!(run(&mut engine, check), "1,2,freshName,Symbol(fresh)");
    }

    #[test]
    fn names_and_symbols_at_the_number_limits_take_the_numbers_of_dead_ones() {
        use crate::atom::{FIRST_DYNAMIC_ATOM, test_limits::NumberLimits};

        // The batch never fills, so only running out of numbers brings dead ones back.
        let _limits = NumberLimits::set(FIRST_DYNAMIC_ATOM + 5_000, 5_000, usize::MAX);
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(1000);
        run(
            &mut engine,
            "for (var i = 0; i < 50000; i++) { var o = {}; o['name' + i] = i; Symbol(); }
            0;",
        );
        let check = "var o = {}, s = Symbol('fresh'); o.freshName = 1; o[s] = 2; [o.freshName, o[s]].join()";
        assert_eq!(run(&mut engine, check), "1,2");
    }

    /// The caches of every compiled function that still name a cell, and the template sites
    /// that hold a template.
    fn caches_in_use(engine: &JsEngine) -> (usize, usize) {
        let mut caches = 0;
        // Template sites exist only with the `ctor-templates` feature.
        #[cfg_attr(not(feature = "ctor-templates"), expect(unused_mut))]
        let mut sites = 0;
        for (_, code) in engine.runtime().heap.bytecode.iter() {
            if let Some(fast) = code.compiled.as_ref().and_then(|f| f.fast.as_deref()) {
                caches += fast
                    .caches
                    .iter()
                    .filter(|cache| !matches!(cache.get(), crate::vm::InlineCache::Empty))
                    .count();
                #[cfg(feature = "ctor-templates")]
                {
                    sites += fast.sites.iter().filter(|site| site.filled()).count();
                }
            }
        }
        (caches, sites)
    }

    #[test]
    fn a_collection_that_recycles_slots_empties_the_caches_that_name_them() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        run(
            &mut engine,
            "function getY(o) { return o.y; }
            function Point(x, y) { this.x = x; this.y = y; }
            var made = [];
            for (var i = 0; i < 100; i++) {
                var o = {}; o.x = i; o.y = -i;
                getY(o);
                made.push(new Point(i, i));
            }
            made = null;",
        );
        let (caches, sites) = caches_in_use(&engine);
        let templates = cfg!(feature = "ctor-templates");
        assert!(
            caches > 0 && (sites > 0 || !templates),
            "{caches} caches, {sites} sites"
        );
        // Every slot freed in this collection retires, and the collection recycles it.
        {
            let _limit = GenerationLimit::set(0);
            engine.collect_garbage();
        }
        assert_eq!(caches_in_use(&engine), (0, 0));
        let check =
            "var o = {}; o.y = 5; o.x = 6; var p = new Point(1, 2); [getY(o), p.x, p.y].join()";
        assert_eq!(run(&mut engine, check), "5,1,2");
    }

    struct Held(Vec<crate::host::Stored>);

    impl crate::host::HostData for Held {
        fn trace(&self, tracer: &Tracer<'_>) {
            for stored in &self.0 {
                stored.trace(tracer);
            }
        }
    }

    /// Allocates objects until one takes the slot at `index`, and gives its id. `check` sees the
    /// heap while that object lives. The objects die with the scope.
    fn take_slot(
        engine: &mut JsEngine,
        index: u32,
        check: impl FnOnce(&mut crate::root::ExecCtx<'_, '_>, ObjId),
    ) -> ObjId {
        let realm = engine.default_realm();
        engine.runtime_mut().with_scope(realm, |ctx| {
            for _ in 0..100_000 {
                let object = ctx.new_object().unwrap();
                let id = ctx.object_id(object).unwrap();
                if id.index() == index {
                    check(ctx, id);
                    return id;
                }
            }
            panic!("no object took slot {index}");
        })
    }

    #[test]
    fn stored_values_load_across_recycling_and_dead_ones_keep_throwing() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        let realm = engine.default_realm();
        let (kept, dead, kept_value, dead_id) = engine.runtime_mut().with_scope(realm, |ctx| {
            let kept = ctx.new_object().unwrap();
            let dead = ctx.new_object().unwrap();
            let dead_id = ctx.object_id(dead).unwrap();
            (ctx.store(kept), ctx.store(dead), ctx.get(kept), dead_id)
        });
        engine.set_state(Held(vec![kept]));
        // A throw's error object dies once the exception is taken, so it can't keep a slot.
        let load = |engine: &mut JsEngine, stored| {
            engine.runtime_mut().with_scope(realm, |ctx| {
                let loaded = ctx.load(stored).map(|value| ctx.get(value));
                ctx.take_exception();
                loaded
            })
        };
        engine.collect_garbage();
        assert!(load(&mut engine, dead).is_err());
        // From here host data traces the dead value's Stored too, which must keep nothing alive.
        engine.set_state(Held(vec![kept, dead]));
        engine.collect_garbage();
        assert!(load(&mut engine, dead).is_err());
        // An object in the dead one's slot dies in a collection where every freed slot retires,
        // and the slot comes back at generation 0.
        take_slot(&mut engine, dead_id.index(), |_, _| {});
        {
            let _limit = GenerationLimit::set(0);
            engine.collect_garbage();
        }
        // The slot's objects climb back to the dead object's exact id.
        loop {
            let id = take_slot(&mut engine, dead_id.index(), |ctx, id| {
                if id == dead_id {
                    assert!(ctx.heap().holds(Value::object(dead_id)));
                    assert!(ctx.load(dead).is_err());
                    ctx.take_exception();
                }
            });
            assert!(id.generation() <= dead_id.generation());
            engine.collect_garbage();
            if id == dead_id {
                break;
            }
        }
        // Nothing but the dead value's Stored names the object that took its id.
        assert!(engine.runtime().heap.objects.get_weak(dead_id).is_none());
        assert!(load(&mut engine, dead).is_err());
        assert_eq!(load(&mut engine, kept), Ok(kept_value));
    }

    #[test]
    fn a_weak_map_value_lives_while_its_key_lives() {
        let setup = "var map = new WeakMap(), key = {}, gone = {}, symbol = Symbol(), lost = Symbol();
            map.set(key, {}).set(gone, {}).set(symbol, {}).set(lost, {});
            var refs = [key, gone, symbol, lost].map(function (k) { return new WeakRef(map.get(k)); });
            gone = lost = null;";
        let check = "refs.map(function (r) { return r.deref() !== undefined; }).join()";
        assert_eq!(after_collection(setup, check), "true,false,true,false");
    }

    #[test]
    fn chains_through_weak_maps_live_from_their_root_in_either_order() {
        for order in ["forward", "reverse"] {
            let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
            run(
                &mut engine,
                &format!(
                    "var maps = [new WeakMap(), new WeakMap(), new WeakMap()], keys = [], steps = [];
                    for (var i = 0; i <= 90; i++) keys.push(i % 3 == 1 ? Symbol() : {{}});
                    for (var i = 0; i < 90; i++) steps.push(i);
                    if ('{order}' == 'reverse') steps.reverse();
                    steps.forEach(function (i) {{ maps[i % 3].set(keys[i], keys[i + 1]); }});
                    var root = keys[0];
                    var ends = [keys[45], keys[46], keys[90]].map(function (k) {{ return new WeakRef(k); }});
                    keys = steps = null;"
                ),
            );
            let alive = "ends.map(function (r) { return r.deref() !== undefined; }).join()";
            engine.collect_garbage();
            assert_eq!(run(&mut engine, alive), "true,true,true", "{order}");
            run(&mut engine, "root = null");
            engine.collect_garbage();
            assert_eq!(run(&mut engine, alive), "false,false,false", "{order}");
        }
    }

    #[test]
    fn weak_map_entries_keep_nothing_alive_by_themselves() {
        let cases = [
            // Two maps whose entries point at each other's keys.
            "var a = new WeakMap(), b = new WeakMap(), x = {}, y = {};
            a.set(x, y); b.set(y, x); var ref = new WeakRef(y); x = y = null;",
            // A key held only by its own value.
            "var map = new WeakMap(), key = {}; map.set(key, {key: key});
            var ref = new WeakRef(key); key = null;",
            // A key that is its own value.
            "var map = new WeakMap(), key = {}; map.set(key, key); var ref = new WeakRef(key); key = null;",
            // A map that is the value of its own entry.
            "var key = {}, map = new WeakMap(); map.set(key, map); var ref = new WeakRef(map); map = null;",
            // A map that dies while its key lives.
            "var key = {}, map = new WeakMap(); map.set(key, {}); var ref = new WeakRef(map.get(key)); map = null;",
            // A map that is its own key, with nothing else holding it.
            "var map = new WeakMap(); map.set(map, {}); var ref = new WeakRef(map.get(map)); map = null;",
            // A symbol key held only by its value.
            "var map = new WeakMap(), key = Symbol(); map.set(key, [key]); var ref = new WeakRef(key); key = null;",
            // A set never holds its members.
            "var set = new WeakSet(), key = {}; set.add(key); var ref = new WeakRef(key); key = null;",
        ];
        for setup in cases {
            assert_eq!(
                after_collection(setup, "ref.deref() === undefined"),
                "true",
                "{setup}"
            );
        }
        let kept = [
            "var a = new WeakMap(), b = new WeakMap(), x = {}, y = {};
            a.set(x, y); b.set(y, {}); var ref = new WeakRef(b.get(y)); y = null;",
            "var map = new WeakMap(); map.set(map, {}); var ref = new WeakRef(map.get(map));",
        ];
        for setup in kept {
            assert_eq!(
                after_collection(setup, "ref.deref() !== undefined"),
                "true",
                "{setup}"
            );
        }
    }

    #[test]
    fn a_target_held_only_as_a_weak_map_key_is_finalized() {
        let setup = "var done = [], registry = new FinalizationRegistry(function (held) { done.push(held); });
            var map = new WeakMap(), target = {}, kept = {};
            map.set(target, {}).set(kept, target);
            registry.register(target, 'target'); target = kept = null;
            var other = {}; map.set(other, {}); registry.register(other, 'other');";
        assert_eq!(after_collection(setup, "done.join()"), "target");
    }

    #[test]
    fn ephemeron_values_can_reach_another_weak_map() {
        let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let first = new_weak_map(ctx).unwrap();
            let key = ctx.new_object().unwrap();
            let (first, key) = (ctx.get(first), ctx.get(key));
            let (map, value) = ctx.with_scope(|ctx| {
                let first = ctx.root(first).unwrap();
                let key = ctx.root(key).unwrap();
                let map = new_weak_map(ctx).unwrap();
                let value = ctx.new_object().unwrap();
                weak_map_set(ctx, first, key, map).unwrap();
                weak_map_set(ctx, map, key, value).unwrap();
                (ctx.object_id(map).unwrap(), ctx.object_id(value).unwrap())
            });
            ctx.collect();
            assert!(ctx.heap().objects.get_weak(map).is_some());
            assert!(ctx.heap().objects.get_weak(value).is_some());
        });
    }

    #[test]
    fn ceiling_defers_collection_until_an_allocation_needs_bytes() {
        let mut runtime = Runtime::new(EngineLimits {
            heap_bytes: 96 * 1024,
            ..Default::default()
        })
        .unwrap();
        #[cfg(feature = "gc_stress")]
        runtime.set_gc_stress_interval(usize::MAX);
        let ledger = runtime.heap.ledger.clone();
        let ceiling = ledger.limit_bytes() - ledger.reserve_bytes();
        let remaining = ceiling - ledger.used_bytes();
        ledger.charge_bytes(remaining).unwrap();
        runtime.heap.ledger.set_gc_threshold(ceiling);

        let before = runtime.heap.collections;
        assert_eq!(runtime.allocate(|_| Ok(())), Ok(()));
        assert_eq!(runtime.heap.collections, before);
        let mut attempts = 0;
        let result = runtime.allocate(|_| {
            attempts += 1;
            ledger.charge_bytes(ceiling + 1)
        });
        assert_eq!(result, Err(AllocError::Limit));
        assert_eq!(attempts, 2);
        assert_eq!(runtime.heap.collections, before + 1);
        ledger.release_bytes(remaining);
    }
}
