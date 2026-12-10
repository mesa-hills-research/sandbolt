use crate::arena::{Arena, ArenaItem};
use crate::atom::PropKey;
#[cfg(feature = "gc_stress")]
use crate::atom::{AtomTable, KeyKind};
use std::any::Any;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::heap::{Heap, HeapId};
use crate::ledger::{TrackedDeque, TrackedVec};
use crate::object::{ObjectData, WeakKey};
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
    /// The first panic of host data's `trace`, which abandons the marking.
    panic: Cell<Option<Box<dyn Any + Send>>>,
}

impl Tracer<'_> {
    pub(crate) fn epoch(&self) -> u64 {
        self.heap.trace_epoch
    }

    pub(crate) fn heap_id(&self) -> HeapId {
        self.heap.id
    }

    pub(crate) fn keep_panic(&self, payload: Box<dyn Any + Send>) {
        let first = self.panic.take().unwrap_or(payload);
        self.panic.set(Some(first));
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

trace_ids!(ObjId => objects, StrId => strings, ShapeId => shapes, SymId => symbols, BigIntId => bigints,
    BcId => bytecode, ModId => modules, VarRefId => var_refs, AccId => accessors, CoroId => coroutines, RealmId => realms);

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
                panic: Cell::new(None),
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

            fn drain<T: ArenaItem + Trace>(arena: &Arena<T>, tracer: &Tracer<'_>) -> bool {
                let mut advanced = false;
                while let Some((_, value)) = arena.pop_gray() {
                    value.trace(tracer);
                    advanced = true;
                }
                advanced
            }

            loop {
                let mut traced = false;
                loop {
                    let mut advanced = false;
                    while let Some((id, object)) = heap.objects.pop_gray() {
                        let head = match object.data {
                            ObjectData::WeakMap(_) => Some(&mut weak_maps),
                            ObjectData::FinalizationRegistry(_) => Some(&mut finalizers),
                            ObjectData::WeakSet(_) | ObjectData::WeakRef(_) => {
                                Some(&mut other_weak)
                            }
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
                    traced = true;
                }
                if !traced || weak_maps.is_none() {
                    break;
                }
                // An ephemeron value can reach another map or another key.
                for object in heap.objects.linked(weak_maps) {
                    let ObjectData::WeakMap(map) = &object.data else {
                        unreachable!()
                    };
                    for &(key, value) in map.entries.iter() {
                        if marked(&heap.objects, &heap.symbols, key) {
                            value.trace(&tracer);
                        }
                    }
                }
            }
            tracer.panic.into_inner()
        };
        if let Some(payload) = trace_panic {
            // Host data that panicked while tracing may have left values
            // unmarked, so this collection frees nothing.
            macro_rules! unmark_all {
                ($($arena:ident),+ $(,)?) => { $( heap.$arena.unmark_all(); )+ };
            }
            heap_arenas!(unmark_all);
            heap.ledger.after_collection(0);
            self.vm.interrupts.keep_panic(payload);
            return;
        }

        // The module cache keeps records for a live realm but doesn't root the realm itself.
        self.modules.retain(|id| heap.modules.is_marked(*id));
        heap.atoms.prune(&heap.strings);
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
        // Host finalizers run here, each under its own catch.
        let mut finalizer_panic = None;
        heap.objects.sweep_with(|object| {
            if object.data.runs_host_code() {
                let finalize = AssertUnwindSafe(move || drop(object));
                if let Err(payload) = catch_unwind(finalize) {
                    finalizer_panic.get_or_insert(payload);
                }
            }
        });
        macro_rules! sweep_rest {
            (objects, $($arena:ident),+ $(,)?) => { $( heap.$arena.sweep(); )+ };
        }
        heap_arenas!(sweep_rest);
        if let Some(payload) = finalizer_panic {
            self.vm.interrupts.keep_panic(payload);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineLimits;
    use crate::ledger::AllocError;
    use crate::ops::weak::{new_weak_map, weak_map_set};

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
