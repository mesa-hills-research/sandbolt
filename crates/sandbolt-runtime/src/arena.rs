//! Typed arenas that hold every heap cell, and the write barrier that guards them.
//!
//! A store that can put a GC reference into heap data, whether a property slot, an array element,
//! a built-in's payload, a closed-over variable, a shape's prototype or a realm's intrinsic, needs
//! a `&mut` to the cell that holds it. Slots are private to this module, and the arena hands out
//! mutable access only after calling `Arena::write_barrier` for the cell. [`Arena::write`] opens
//! one cell, `for_each_live_mut` walks them all, and `insert` writes a new cell's first contents.
//! Code elsewhere has no other way to change a cell, so the compiler keeps every store on this
//! path. The one exception is the collector, which drops dead references while it has the heap to
//! itself, through visitors that take a `Collecting` token only the `gc` module can make.

use std::cell::Cell;
use std::num::NonZeroU32;

use crate::gc::Collecting;
use crate::heap::HeapBudget;
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedVec};
use crate::value::ArenaId;

pub trait ArenaItem {
    type Id: ArenaId;
    /// Whether the arena is a table of roots, which every collection scans whole, so that its
    /// cells need no write barrier. Heap cells, found by tracing from roots, leave it false.
    const ROOTS: bool = false;

    /// Asserts, in builds with debug assertions, what every value of this
    /// kind keeps when it enters the arena.
    #[inline]
    fn debug_check(&self) {}
}

/// What the write barrier is told about a store.
///
/// A collector handles the two differently. A generational one needn't remember a cell it has
/// just allocated in the young generation, and an incremental one marks a new cell live instead
/// of re-scanning it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Store {
    /// A new cell's first contents, written as the arena inserts it.
    Initial,
    /// A later store into a cell that already exists.
    Update,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mark {
    White,
    /// Unmarked, with weak map entries waiting for the cell to be marked. `next` holds the
    /// link the collector gave [`Arena::wait`] first, and [`Arena::mark_then`] hands it back.
    Waiting,
    Gray,
    Black,
    Retired,
}

/// How [`Arena::wait`] found a cell.
pub(crate) enum Wait {
    /// Already marked, so nothing waits.
    Marked,
    /// Unmarked, and now holding the given link.
    First,
    /// Already waiting, and holding this link from before.
    After(NonZeroU32),
}

pub(crate) type SlotLink = Option<NonZeroU32>;

fn link(index: u32) -> SlotLink {
    NonZeroU32::new(index + 1)
}

fn index(link: NonZeroU32) -> usize {
    (link.get() - 1) as usize
}

/// The generation at which a freed slot retires instead of going back on the free list.
fn generation_limit() -> u16 {
    #[cfg(test)]
    return test_limits::GENERATION.get();
    #[cfg(not(test))]
    u16::MAX
}

/// Tests lower the generation limit on their own thread to reach retirement quickly.
#[cfg(test)]
pub(crate) mod test_limits {
    use std::cell::Cell;

    thread_local! {
        pub(crate) static GENERATION: Cell<u16> = const { Cell::new(u16::MAX) };
    }

    /// Sets the generation limit on this thread until dropped.
    pub(crate) struct GenerationLimit(u16);

    impl GenerationLimit {
        pub(crate) fn set(limit: u16) -> Self {
            Self(GENERATION.replace(limit))
        }
    }

    impl Drop for GenerationLimit {
        fn drop(&mut self) {
            GENERATION.set(self.0);
        }
    }
}

#[repr(C)]
struct Slot<T> {
    generation: u16,
    mark: Cell<Mark>,
    /// How many times the slot came back from retirement. An id can't carry it, so it is for
    /// holders that keep more than an id, such as `Stored`.
    recycled: u8,
    // Free slots link to one another. Live slots use the same link for GC lists.
    next: Cell<SlotLink>,
    value: Option<T>,
}

// An object's slot keeps its size when ordinary objects hold their values in place of a payload.
const _: () =
    assert!(size_of::<Slot<crate::object::JsObject>>() == crate::object::OBJECT_BYTES + 8);

pub struct Arena<T: ArenaItem> {
    slots: TrackedVec<Slot<T>>,
    free: SlotLink,
    gray: Cell<SlotLink>,
    live: usize,
    /// Retired slots that may still come back.
    recyclable: usize,
    // A stack of generations and recycle counts for trimmed indices, with the next index on top.
    tail_generations: TrackedVec<(u16, u8)>,
}

impl<T: ArenaItem> Arena<T> {
    pub const fn new() -> Self {
        Self {
            slots: TrackedVec::new(),
            free: None,
            gray: Cell::new(None),
            live: 0,
            recyclable: 0,
            tail_generations: TrackedVec::new(),
        }
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn len(&self) -> usize {
        self.live
    }
    #[cfg(feature = "internal")]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
    pub fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    pub fn try_reserve_slot(&mut self, ledger: &HeapBudget) -> AllocResult<()> {
        if self.free.is_none() {
            if self.slots.len() >= (1 << 31) {
                return Err(AllocError::Limit);
            }
            self.slots.try_reserve(ledger, 1)?;
        }
        ledger.note_slot_allocation(size_of::<Slot<T>>());
        Ok(())
    }

    pub fn insert(&mut self, ledger: &HeapBudget, value: T) -> AllocResult<T::Id> {
        self.try_reserve_slot(ledger)?;
        Ok(self.insert_reserved(value))
    }

    pub(crate) fn insert_reserved(&mut self, value: T) -> T::Id {
        value.debug_check();
        self.live += 1;
        let id = if let Some(free) = self.free {
            let i = index(free);
            let slot = &mut self.slots[i];
            self.free = slot.next.take();
            slot.value = Some(value);
            T::Id::from_parts(i as u32, slot.generation)
        } else {
            let index = self.slots.len() as u32;
            let (generation, recycled) = self.tail_generations.pop().unwrap_or((0, 0));
            self.slots.push_reserved(Slot {
                value: Some(value),
                generation,
                recycled,
                next: Cell::new(None),
                mark: Cell::new(Mark::White),
            });
            T::Id::from_parts(index, generation)
        };
        Self::write_barrier(id.index(), id.generation(), Store::Initial);
        id
    }

    /// The write barrier. Every store into a cell passes through here before it happens.
    ///
    /// It runs for a cell before the arena hands out `&mut` access to it, so it learns which cell
    /// is written and whether the cell is new, but not what goes in. That is what an
    /// object-granular remembered set (generational) or a backward barrier that re-scans the cell
    /// (incremental) needs. The collector can't run while that `&mut` lives, since it needs the
    /// whole heap, so nothing comes between the barrier and the stores it covers. A later borrow
    /// calls it again.
    ///
    /// It borrows nothing, so opening a cell takes one lookup, as reading it does. A collector
    /// that keeps state here, such as a remembered set, gives it a field of the arena of its own,
    /// which borrows apart from the slots.
    ///
    /// An arena of roots skips it, since every collection scans roots whole. Every collection
    /// marks the whole heap today, so the barrier does nothing outside tests and compiles to
    /// nothing. Traced data must never sit behind interior mutability (`Cell`, `RefCell`), which
    /// would let a store skip it.
    #[inline(always)]
    fn write_barrier(slot: u32, generation: u16, store: Store) {
        if T::ROOTS {
            return;
        }
        #[cfg(test)]
        barrier_log::record(std::any::type_name::<T>(), slot, generation, store);
        #[cfg(not(test))]
        let _ = (slot, generation, store);
    }

    fn slot(&self, id: T::Id) -> Option<&Slot<T>> {
        self.slots
            .get(id.index() as usize)
            .filter(|slot| slot.generation == id.generation() && slot.value.is_some())
    }

    pub fn get(&self, id: T::Id) -> Option<&T> {
        let value = self.get_weak(id);
        #[cfg(feature = "gc_stress")]
        assert!(value.is_some(), "USE-AFTER-GC: unrooted or stale handle");
        value
    }

    pub fn get_weak(&self, id: T::Id) -> Option<&T> {
        self.slot(id)?.value.as_ref()
    }

    pub(crate) fn live_id(&self, index: u32) -> Option<T::Id> {
        let slot = self.slots.get(index as usize)?;
        slot.value.as_ref()?;
        Some(T::Id::from_parts(index, slot.generation))
    }

    /// Opens a live cell for writing, after the write barrier has seen it.
    pub fn write(&mut self, id: T::Id) -> Option<&mut T> {
        let value = self
            .slots
            .get_mut(id.index() as usize)
            .filter(|slot| slot.generation == id.generation())
            .and_then(|slot| slot.value.as_mut());
        #[cfg(feature = "gc_stress")]
        assert!(value.is_some(), "USE-AFTER-GC: unrooted or stale handle");
        value.inspect(|_| Self::write_barrier(id.index(), id.generation(), Store::Update))
    }

    pub fn remove(&mut self, id: T::Id) -> Option<T> {
        let slot = self.slots.get_mut(id.index() as usize)?;
        if slot.generation != id.generation() {
            return None;
        }
        let value = slot.value.take()?;
        self.live -= 1;
        if slot.generation < generation_limit() {
            slot.mark.set(Mark::White);
            slot.generation += 1;
            slot.next.set(self.free);
            self.free = link(id.index());
        } else {
            slot.mark.set(Mark::Retired);
            slot.next.set(None);
            if slot.recycled < u8::MAX {
                self.recyclable += 1;
            }
        }
        Some(value)
    }

    /// Whether some retired slot may come back.
    pub(crate) fn has_recyclable(&self) -> bool {
        self.recyclable != 0
    }

    /// Puts the retired slots back on the free list at generation 0, each counting one more
    /// recycle. The caller first makes sure nothing still holds an id of a retired slot, except
    /// holders that also keep the slot's recycle count. A slot recycled 255 times stays retired.
    pub(crate) fn recycle(&mut self) {
        if self.recyclable == 0 {
            return;
        }
        for (i, slot) in self.slots.iter_mut().enumerate().rev() {
            if slot.mark.get() == Mark::Retired && slot.recycled < u8::MAX {
                slot.mark.set(Mark::White);
                slot.generation = 0;
                slot.recycled += 1;
                slot.next.set(self.free);
                self.free = link(i as u32);
            }
        }
        self.recyclable = 0;
    }

    /// How many times the slot of `id` came back from retirement.
    pub(crate) fn recycled(&self, id: T::Id) -> u8 {
        self.slots
            .get(id.index() as usize)
            .map_or(0, |slot| slot.recycled)
    }

    pub fn iter(&self) -> impl Iterator<Item = (T::Id, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, slot)| {
            Some((
                T::Id::from_parts(i as u32, slot.generation),
                slot.value.as_ref()?,
            ))
        })
    }

    /// Opens every live cell for writing in turn, each after the write barrier has seen it.
    pub(crate) fn for_each_live_mut(
        &mut self,
        mut visit: impl FnMut(&mut T, &dyn Fn(T::Id) -> bool),
    ) {
        for index in 0..self.slots.len() {
            self.visit_index_mut(index, true, &mut visit);
        }
    }

    /// Lets the collector drop dead references from every live cell. It has the heap to itself
    /// and adds no references, so the barrier has nothing to see. `Collecting` keeps this to it.
    pub(crate) fn sweep_live_mut(
        &mut self,
        _: &Collecting,
        mut visit: impl FnMut(&mut T, &dyn Fn(T::Id) -> bool),
    ) {
        for index in 0..self.slots.len() {
            self.visit_index_mut(index, false, &mut visit);
        }
    }

    /// Lets the collector drop dead references from the cells on a list it linked while marking.
    pub(crate) fn sweep_linked_mut(
        &mut self,
        _: &Collecting,
        mut head: SlotLink,
        mut visit: impl FnMut(&mut T, &dyn Fn(T::Id) -> bool),
    ) {
        while let Some(entry) = head {
            let i = index(entry);
            head = self.slots[i].next.take();
            self.visit_index_mut(i, false, &mut visit);
        }
    }

    fn visit_index_mut(
        &mut self,
        index: usize,
        barrier: bool,
        visit: &mut impl FnMut(&mut T, &dyn Fn(T::Id) -> bool),
    ) {
        let (before, rest) = self.slots.split_at_mut(index);
        let (slot, after) = rest.split_first_mut().unwrap();
        let generation = slot.generation;
        if let Some(value) = slot.value.as_mut() {
            if barrier {
                Self::write_barrier(index as u32, generation, Store::Update);
            }
            visit(value, &|id| {
                let i = id.index() as usize;
                if i == index {
                    return id.generation() == generation;
                }
                let other = if i < index {
                    before.get(i)
                } else {
                    after.get(i - index - 1)
                };
                other.is_some_and(|s| s.generation == id.generation() && s.value.is_some())
            });
        }
    }

    pub(crate) fn mark(&self, id: T::Id) {
        self.mark_then(id, |_| {});
    }

    /// Marks a cell, and hands `released` the link it held if entries waited for it.
    #[inline]
    pub(crate) fn mark_then(&self, id: T::Id, released: impl FnOnce(NonZeroU32)) {
        if let Some(slot) = self.slot(id) {
            let mark = slot.mark.get();
            if mark == Mark::White {
                slot.mark.set(Mark::Gray);
                slot.next.set(self.gray.replace(link(id.index())));
            } else if mark == Mark::Waiting {
                let waiting = slot.next.get().expect("a waiting cell holds a link");
                slot.mark.set(Mark::Gray);
                slot.next.set(self.gray.replace(link(id.index())));
                released(waiting);
            }
        } else {
            #[cfg(feature = "gc_stress")]
            panic!("USE-AFTER-GC: unrooted or stale handle");
        }
    }

    /// Lets the collector make entries wait for an unmarked cell. The cell holds `link` until
    /// it is marked, unless it already holds one from an earlier call.
    pub(crate) fn wait(&self, id: T::Id, link: NonZeroU32) -> Wait {
        let Some(slot) = self.slot(id) else {
            #[cfg(feature = "gc_stress")]
            panic!("USE-AFTER-GC: unrooted or stale handle");
            // A dead cell is never marked, so its entries wait for good.
            #[cfg(not(feature = "gc_stress"))]
            return Wait::First;
        };
        match slot.mark.get() {
            Mark::White => {
                slot.mark.set(Mark::Waiting);
                slot.next.set(Some(link));
                Wait::First
            }
            Mark::Waiting => Wait::After(slot.next.get().expect("a waiting cell holds a link")),
            _ => Wait::Marked,
        }
    }

    pub(crate) fn is_marked(&self, id: T::Id) -> bool {
        self.slot(id)
            .is_some_and(|slot| matches!(slot.mark.get(), Mark::Gray | Mark::Black))
    }

    pub(crate) fn pop_gray(&self) -> Option<(T::Id, &T)> {
        let i = index(self.gray.get()?);
        let slot = &self.slots[i];
        debug_assert!(slot.mark.get() == Mark::Gray);
        self.gray.set(slot.next.take());
        slot.mark.set(Mark::Black);
        Some((
            T::Id::from_parts(i as u32, slot.generation),
            slot.value.as_ref().expect("marked slot without value"),
        ))
    }

    pub(crate) fn link_black(&self, id: T::Id, head: &mut SlotLink) {
        let slot = &self.slots[id.index() as usize];
        debug_assert!(slot.mark.get() == Mark::Black);
        slot.next.set(std::mem::replace(head, link(id.index())));
    }

    pub(crate) fn linked(&self, mut head: SlotLink) -> impl Iterator<Item = &T> {
        std::iter::from_fn(move || {
            let slot = &self.slots[index(head?)];
            head = slot.next.get();
            slot.value.as_ref()
        })
    }

    pub(crate) fn sweep(&mut self) {
        self.sweep_with(drop);
    }

    /// Removes every unmarked cell and hands it to `dispose`, which drops it.
    /// Each cell's slot is free and unmarked before `dispose` sees it, so a
    /// `dispose` that catches a panic leaves the arena whole.
    pub(crate) fn sweep_with(&mut self, mut dispose: impl FnMut(T)) {
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            if slot.value.is_some()
                && matches!(slot.mark.replace(Mark::White), Mark::White | Mark::Waiting)
            {
                let id = T::Id::from_parts(index as u32, slot.generation);
                if let Some(value) = self.remove(id) {
                    dispose(value);
                }
            }
        }
    }

    /// Removes every cell that `select` picks and hands it to `dispose`, as
    /// [`Arena::sweep_with`] does.
    pub(crate) fn remove_where(
        &mut self,
        mut select: impl FnMut(&T) -> bool,
        mut dispose: impl FnMut(T),
    ) {
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            if slot.value.as_ref().is_some_and(&mut select) {
                let id = T::Id::from_parts(index as u32, slot.generation);
                if let Some(value) = self.remove(id) {
                    dispose(value);
                }
            }
        }
    }

    /// Clears the marks of a marking that was abandoned, so every cell
    /// survives and the next collection starts afresh.
    pub(crate) fn unmark_all(&self) {
        debug_assert!(self.gray.get().is_none());
        for slot in self.slots.iter() {
            if slot.value.is_some() {
                slot.mark.set(Mark::White);
                slot.next.set(None);
            }
        }
    }

    pub(crate) fn shrink_after_gc(&mut self, ledger: &HeapLedger) {
        let new_len = self
            .slots
            .iter()
            .rposition(|slot| slot.value.is_some() || slot.mark.get() == Mark::Retired)
            .map_or(0, |i| i + 1);
        let trimmed = self.slots.len() - new_len;
        if trimmed != 0 {
            let room = self.tail_generations.capacity() - self.tail_generations.len();
            // Preserving generations is mandatory when trimming. Leave the tail
            // in place if we cannot record it without taking a failpoint.
            if room >= trimmed
                || (!ledger.failpoint_armed()
                    && self
                        .tail_generations
                        .try_reserve_exact(ledger, trimmed)
                        .is_ok())
            {
                for slot in self.slots[new_len..].iter().rev() {
                    self.tail_generations
                        .push_reserved((slot.generation, slot.recycled));
                }
                self.slots.truncate(new_len);
                self.free = None;
                for (i, slot) in self.slots.iter().enumerate().rev() {
                    if slot.value.is_none() && slot.mark.get() != Mark::Retired {
                        slot.next.set(self.free);
                        self.free = link(i as u32);
                    }
                }
            }
        }
        let min = self.slots.len().max(64);
        if self.capacity() > min.saturating_mul(2) {
            self.slots.shrink_to(ledger, min.next_power_of_two());
        }
    }

    pub(crate) fn slack_bytes(&self) -> usize {
        (self.capacity() - self.live) * size_of::<Slot<T>>()
            + self.tail_generations.capacity() * size_of::<(u16, u8)>()
    }
}

impl<T: ArenaItem> Default for Arena<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod barrier_tests;

/// Test builds record the write barrier's calls, so tests can show that a store reaches it.
#[cfg(test)]
pub(crate) mod barrier_log {
    use std::cell::RefCell;

    use super::{ArenaItem, Store};
    use crate::value::ArenaId;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct Write {
        item: &'static str,
        index: u32,
        generation: u16,
        store: Store,
    }

    thread_local! {
        static LOG: RefCell<Option<Vec<Write>>> = const { RefCell::new(None) };
    }

    pub(super) fn record(item: &'static str, index: u32, generation: u16, store: Store) {
        LOG.with_borrow_mut(|log| {
            if let Some(log) = log {
                log.push(Write {
                    item,
                    index,
                    generation,
                    store,
                });
            }
        });
    }

    /// The barrier calls made on this thread while `run` ran.
    pub(crate) fn recording<R>(run: impl FnOnce() -> R) -> (R, Writes) {
        let outer = LOG.with_borrow_mut(|log| log.replace(Vec::new()));
        let result = run();
        let writes = LOG.with_borrow_mut(|log| std::mem::replace(log, outer));
        (result, Writes(writes.unwrap_or_default()))
    }

    pub(crate) struct Writes(Vec<Write>);

    impl Writes {
        /// Whether the barrier saw a store of this kind into the cell `id` of the arena of `T`.
        ///
        /// A cell made while recording is seen first as it's inserted. Only `Store::Update`
        /// shows that a store made after that, into the existing cell, reached the barrier too.
        pub(crate) fn saw<T: ArenaItem>(&self, store: Store, id: T::Id) -> bool {
            self.of::<T>().any(|write| {
                write.store == store
                    && write.index == id.index()
                    && write.generation == id.generation()
            })
        }

        /// How many stores of this kind the barrier saw into cells of the arena of `T`.
        pub(crate) fn count<T: ArenaItem>(&self, store: Store) -> usize {
            self.of::<T>().filter(|write| write.store == store).count()
        }

        fn of<T: ArenaItem>(&self) -> impl Iterator<Item = &Write> {
            let item = std::any::type_name::<T>();
            self.0.iter().filter(move |write| write.item == item)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::ObjId;

    // The previous layout let Rust place the fields. Comparing types instead of
    // hard-coded sizes checks the same requirement on each target.
    #[allow(dead_code)]
    struct RustLayoutSlot<T> {
        value: Option<T>,
        generation: u16,
        next: Cell<SlotLink>,
        mark: Cell<Mark>,
        recycled: u8,
    }

    const fn check_slot_layout<T>() {
        assert!(std::mem::offset_of!(Slot<T>, generation) == 0);
        assert!(size_of::<Slot<T>>() == size_of::<RustLayoutSlot<T>>());
        assert!(align_of::<Slot<T>>() == align_of::<RustLayoutSlot<T>>());
    }

    const _: () = {
        check_slot_layout::<crate::object::JsObject>();
        check_slot_layout::<crate::string::JsString>();
        check_slot_layout::<crate::shape::Shape>();
        check_slot_layout::<crate::symbol::SymbolData>();
        check_slot_layout::<crate::heap::BigIntData>();
        check_slot_layout::<crate::vm::BytecodeFunc>();
        check_slot_layout::<crate::vm::ModuleRecord>();
        check_slot_layout::<crate::vm::VarRef>();
        check_slot_layout::<crate::object::Accessor>();
        check_slot_layout::<crate::vm::CoroutineState>();
        check_slot_layout::<crate::realm::Realm>();
        check_slot_layout::<crate::heap::PersistentRoot>();
    };

    struct Item;
    impl ArenaItem for Item {
        type Id = ObjId;
    }

    #[test]
    fn every_mutable_access_passes_the_write_barrier() {
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let ((first, second), inserted) = barrier_log::recording(|| {
            let first = arena.insert(&ledger, Item).unwrap();
            arena.try_reserve_slot(&ledger).unwrap();
            (first, arena.insert_reserved(Item))
        });
        assert!(inserted.saw::<Item>(Store::Initial, first));
        assert!(inserted.saw::<Item>(Store::Initial, second));
        assert_eq!(inserted.count::<Item>(Store::Initial), 2);
        assert_eq!(inserted.count::<Item>(Store::Update), 0);

        let (_, written) = barrier_log::recording(|| {
            arena.write(second).unwrap();
        });
        assert!(written.saw::<Item>(Store::Update, second));
        assert_eq!(written.count::<Item>(Store::Update), 1);
        assert_eq!(written.count::<Item>(Store::Initial), 0);

        arena.remove(first).unwrap();
        let (_, visited) = barrier_log::recording(|| arena.for_each_live_mut(|_, _| {}));
        assert!(visited.saw::<Item>(Store::Update, second));
        assert_eq!(visited.count::<Item>(Store::Update), 1);
        assert_eq!(visited.count::<Item>(Store::Initial), 0);
    }

    #[test]
    fn a_table_of_roots_skips_the_barrier() {
        struct Root;
        impl ArenaItem for Root {
            type Id = ObjId;
            const ROOTS: bool = true;
        }
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let (_, writes) = barrier_log::recording(|| {
            let id = arena.insert(&ledger, Root).unwrap();
            arena.write(id).unwrap();
            arena.for_each_live_mut(|_, _| {});
        });
        assert_eq!(writes.count::<Root>(Store::Initial), 0);
        assert_eq!(writes.count::<Root>(Store::Update), 0);
    }

    #[cfg(not(feature = "gc_stress"))]
    #[test]
    fn a_stale_handle_opens_nothing_and_skips_the_barrier() {
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let id = arena.insert(&ledger, Item).unwrap();
        arena.remove(id).unwrap();
        let (opened, writes) = barrier_log::recording(|| arena.write(id).is_some());
        assert!(!opened);
        assert_eq!(writes.count::<Item>(Store::Update), 0);
    }

    #[test]
    fn generations_retire_on_exhaustion() {
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let first = arena.insert(&ledger, Item).unwrap();
        assert_eq!(first.index(), 0);
        arena.remove(first).unwrap();
        for generation in 1..=u16::MAX {
            let id = arena.insert(&ledger, Item).unwrap();
            assert_eq!(id, ObjId::from_parts(0, generation));
            arena.remove(id).unwrap();
            if generation >= u16::MAX - 1 {
                arena.shrink_after_gc(&ledger);
            }
        }
        assert_eq!(
            arena.insert(&ledger, Item).unwrap(),
            ObjId::from_parts(1, 0)
        );
        assert!(arena.get_weak(first).is_none());
    }

    #[test]
    fn trims_dead_tail_and_reuses_holes_without_reviving_ids() {
        let ledger = HeapBudget::new(HeapLedger::new(65536, 0).unwrap());
        let mut arena = Arena::new();
        let ids: Vec<_> = (0..1024)
            .map(|_| arena.insert(&ledger, Item).unwrap())
            .collect();
        arena.remove(ids[1023]).unwrap();
        let newer = arena.insert(&ledger, Item).unwrap();
        let old_used = ledger.used_bytes();
        for live in [ids[0], ids[2]] {
            arena.mark(live);
            arena.mark(live);
        }
        assert_eq!(arena.pop_gray().map(|(id, _)| id), Some(ids[2]));
        assert_eq!(arena.pop_gray().map(|(id, _)| id), Some(ids[0]));
        assert!(arena.pop_gray().is_none());
        arena.sweep();
        arena.shrink_after_gc(&ledger);
        assert_eq!(arena.len(), 2);
        assert_eq!(arena.capacity(), 64);
        assert!(ledger.used_bytes() < old_used / 2);
        for index in [1, 3] {
            assert_eq!(
                arena.insert(&ledger, Item).unwrap(),
                ObjId::from_parts(index, 1)
            );
        }
        for _ in 4..1023 {
            arena.insert(&ledger, Item).unwrap();
        }
        assert_eq!(
            arena.insert(&ledger, Item).unwrap(),
            ObjId::from_parts(1023, 2)
        );
        assert!(arena.get_weak(ids[1]).is_none());
        assert!(arena.get_weak(ids[1023]).is_none());
        assert!(arena.get_weak(newer).is_none());
    }

    #[test]
    fn a_recycled_slot_counts_its_returns_even_through_a_trim() {
        let _limit = test_limits::GenerationLimit::set(1);
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let first = arena.insert(&ledger, Item).unwrap();
        arena.remove(first).unwrap();
        let second = arena.insert(&ledger, Item).unwrap();
        assert_eq!(second, ObjId::from_parts(0, 1));
        arena.remove(second).unwrap();
        assert!(arena.has_recyclable());
        assert_eq!(
            arena.insert(&ledger, Item).unwrap(),
            ObjId::from_parts(1, 0)
        );
        arena.recycle();
        assert!(!arena.has_recyclable());
        let again = arena.insert(&ledger, Item).unwrap();
        assert_eq!(again, first);
        assert_eq!(arena.recycled(again), 1);
        arena.remove(again).unwrap();
        arena.remove(ObjId::from_parts(1, 0)).unwrap();
        arena.shrink_after_gc(&ledger);
        assert_eq!(arena.slots.len(), 0);
        let after_trim = arena.insert(&ledger, Item).unwrap();
        assert_eq!(after_trim, ObjId::from_parts(0, 1));
        assert_eq!(arena.recycled(after_trim), 1);
    }

    #[test]
    fn a_slot_recycled_255_times_retires_for_good() {
        let _limit = test_limits::GenerationLimit::set(0);
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        for recycled in 0..=u8::MAX {
            let id = arena.insert(&ledger, Item).unwrap();
            assert_eq!(id, ObjId::from_parts(0, 0));
            assert_eq!(arena.recycled(id), recycled);
            arena.remove(id).unwrap();
            assert_eq!(arena.has_recyclable(), recycled < u8::MAX);
            arena.recycle();
        }
        assert_eq!(
            arena.insert(&ledger, Item).unwrap(),
            ObjId::from_parts(1, 0)
        );
    }

    #[test]
    fn a_waiting_cell_stays_unmarked_until_marking_hands_back_its_link() {
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let kept = arena.insert(&ledger, Item).unwrap();
        let lost = arena.insert(&ledger, Item).unwrap();
        let first = NonZeroU32::new(7).unwrap();
        assert!(matches!(arena.wait(kept, first), Wait::First));
        let again = arena.wait(kept, NonZeroU32::new(9).unwrap());
        assert!(matches!(again, Wait::After(link) if link == first));
        assert!(matches!(arena.wait(lost, first), Wait::First));
        assert!(!arena.is_marked(kept));
        let mut released = Vec::new();
        arena.mark_then(kept, |link| released.push(link));
        assert_eq!(released, [first]);
        assert!(arena.is_marked(kept));
        assert!(matches!(arena.wait(kept, first), Wait::Marked));
        arena.mark_then(kept, |link| released.push(link));
        assert_eq!(released, [first]);
        assert_eq!(arena.pop_gray().map(|(id, _)| id), Some(kept));
        assert!(arena.pop_gray().is_none());
        arena.sweep();
        assert!(arena.get_weak(kept).is_some());
        assert!(arena.get_weak(lost).is_none());
        assert!(!arena.is_marked(kept));
    }

    #[cfg(feature = "gc_stress")]
    #[test]
    #[should_panic(expected = "USE-AFTER-GC: unrooted or stale handle")]
    fn stale_strong_access_panics() {
        let ledger = HeapBudget::new(HeapLedger::new(4096, 0).unwrap());
        let mut arena = Arena::new();
        let id = arena.insert(&ledger, Item).unwrap();
        arena.remove(id);
        arena.insert(&ledger, Item).unwrap();
        arena.get(id);
    }
}
