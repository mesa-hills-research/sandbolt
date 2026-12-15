use std::ops::{BitOr, BitOrAssign};

use crate::arena::ArenaItem;
use crate::atom::{Atom, KeyKind, PropKey};
use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedBox, TrackedVec};
use crate::object::PropsMut;
use crate::value::{ObjId, ShapeId, Value};

pub(crate) const LINEAR_LOOKUP_LIMIT: usize = 8;
pub(crate) const MAX_SHARED_SHAPE_PROPS: usize = 128;
const LOOKUP_TOMBSTONE: u32 = u32::MAX;

#[cfg(test)]
thread_local! {
    /// The buckets this thread's shape lookups and insertions looked at.
    pub(crate) static PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn count_probe() {
    #[cfg(test)]
    PROBES.with(|probes| probes.set(probes.get() + 1));
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct PropFlags(u8);

impl PropFlags {
    pub const WRITABLE: Self = Self(1);
    pub const ENUMERABLE: Self = Self(2);
    pub const CONFIGURABLE: Self = Self(4);
    pub const ACCESSOR: Self = Self(8);
    pub(crate) const DELETED: Self = Self(16);
    pub const DEFAULT_DATA: Self = Self(7);

    pub const fn contains(self, flag: Self) -> bool {
        self.0 & flag.0 == flag.0
    }
    pub fn set(&mut self, flag: Self, on: bool) {
        if on {
            self.0 |= flag.0;
        } else {
            self.0 &= !flag.0;
        }
    }
}

impl BitOr for PropFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl BitOrAssign for PropFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        *self = *self | rhs;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShapeProp {
    pub key: PropKey,
    pub flags: PropFlags,
}

impl ShapeProp {
    // Non-index static builtin atom so deleted dictionary slots never trace GC refs
    // or match array-index checks on prototype chains.
    pub(crate) const DELETED: Self = Self {
        key: PropKey::atom(Atom::LENGTH),
        flags: PropFlags::DELETED,
    };

    #[inline]
    pub const fn is_deleted(self) -> bool {
        self.flags.contains(PropFlags::DELETED)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ShapeFlags(u8);

impl ShapeFlags {
    pub(crate) const DICTIONARY: Self = Self(1);
    pub(crate) const BUILDING: Self = Self(2);
    pub(crate) const HAS_INDEX_KEY: Self = Self(4);

    #[inline]
    pub(crate) const fn contains(self, flag: Self) -> bool {
        self.0 & flag.0 == flag.0
    }
    #[inline]
    pub(crate) fn set(&mut self, flag: Self, on: bool) {
        if on {
            self.0 |= flag.0;
        } else {
            self.0 &= !flag.0;
        }
    }
}

#[inline]
const fn is_index_key(key: PropKey) -> bool {
    matches!(key.decode(), KeyKind::Index(_))
}

/// [`ShapeLookup::window`] when the table's keys don't share one.
const NO_WINDOW: u32 = u32::MAX;

#[derive(Debug)]
struct ShapeLookup {
    buckets: TrackedVec<u32>,
    live: u32,
    tombstones: u32,
    /// The first key of a run of index keys as long as the table, starting
    /// at a multiple of its length, that holds every live key, or
    /// [`NO_WINDOW`]. Within the window each key has a bucket of its own,
    /// so the table neither hashes nor searches. A key added outside it
    /// leaves the window for the hash until the table is next rebuilt.
    window: u32,
    seed: u64,
}

impl ShapeLookup {
    fn build(ledger: &HeapLedger, props: &[ShapeProp], min_live: usize) -> AllocResult<Self> {
        Self::build_seeded(ledger, props, min_live, ledger.table_seed())
    }

    fn build_seeded(
        ledger: &HeapLedger,
        props: &[ShapeProp],
        min_live: usize,
        seed: u64,
    ) -> AllocResult<Self> {
        let live = props.iter().filter(|p| !p.is_deleted()).count();
        let target = live.max(min_live);
        let len = target
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .filter(|_| u32::try_from(props.len()).is_ok_and(|n| n < LOOKUP_TOMBSTONE))
            .ok_or(AllocError::Limit)?;
        let mut buckets = TrackedVec::new();
        buckets.try_reserve_exact(ledger, len)?;
        for _ in 0..len {
            buckets.push_reserved(0);
        }
        let mut table = Self {
            buckets,
            live: 0,
            tombstones: 0,
            window: NO_WINDOW,
            seed,
        };
        table.reindex(props, true);
        Ok(table)
    }

    /// The window that holds every live key of `props` in a table of `len`
    /// buckets, or [`NO_WINDOW`] when no window does.
    fn window_of(props: &[ShapeProp], len: usize) -> u32 {
        if len > crate::atom::INLINE_INDEX_LIMIT as usize {
            return NO_WINDOW;
        }
        let outside = !(len as u32 - 1);
        let mut keys = props.iter().filter(|p| !p.is_deleted()).map(|p| p.key);
        let Some(first) = keys.next() else {
            return NO_WINDOW;
        };
        let start = first.bits() & outside;
        let shares = |key: PropKey| is_index_key(key) && key.bits() & outside == start;
        if shares(first) && keys.all(shares) {
            start
        } else {
            NO_WINDOW
        }
    }

    /// Whether `key` falls in the table's window. Only a table with a
    /// window asks.
    #[inline]
    fn in_window(&self, key: PropKey) -> bool {
        debug_assert_ne!(self.window, NO_WINDOW);
        key.bits() & !(self.buckets.len() as u32 - 1) == self.window
    }

    /// Points the table, all of whose buckets go empty first, at the live
    /// entries of `props`. It takes a window if one holds them all and
    /// `window` allows.
    fn reindex(&mut self, props: &[ShapeProp], window: bool) {
        self.buckets.fill(0);
        self.window = if window {
            Self::window_of(props, self.buckets.len())
        } else {
            NO_WINDOW
        };
        let mask = self.buckets.len() - 1;
        let mut live = 0;
        for (index, prop) in props.iter().enumerate() {
            if prop.is_deleted() {
                continue;
            }
            let mut pos = self.home(prop.key);
            while self.buckets[pos] != 0 {
                count_probe();
                pos = (pos + 1) & mask;
            }
            self.buckets[pos] = index as u32 + 1;
            live += 1;
        }
        self.live = live;
        self.tombstones = 0;
    }

    /// The bucket where the search for `key` starts. Outside a window the
    /// hash mixes the table's seed with every bit of the key, so keys a
    /// script picks to share a bucket share it only by chance. In a window
    /// the key's offset XOR the seed is a bucket no other key of the window
    /// has.
    #[inline]
    fn home(&self, key: PropKey) -> usize {
        let bits = u64::from(key.bits()) ^ self.seed;
        let hash = if self.window == NO_WINDOW {
            crate::hash::mix64(bits)
        } else {
            bits
        };
        hash as usize & (self.buckets.len() - 1)
    }

    /// The bucket and the entry of `key` in `props`, if the table holds it.
    #[inline]
    fn locate(&self, props: &[ShapeProp], key: PropKey) -> Option<(usize, usize)> {
        let mask = self.buckets.len() - 1;
        let mut pos = self.home(key);
        if self.window != NO_WINDOW {
            if !self.in_window(key) {
                return None;
            }
            count_probe();
            let raw = self.buckets[pos];
            if raw == 0 || raw == LOOKUP_TOMBSTONE {
                return None;
            }
            let entry = (raw - 1) as usize;
            debug_assert_eq!(props[entry].key, key);
            return (props[entry].key == key).then_some((pos, entry));
        }
        loop {
            count_probe();
            let raw = self.buckets[pos];
            if raw == 0 {
                return None;
            }
            if raw != LOOKUP_TOMBSTONE {
                let entry = (raw - 1) as usize;
                if props[entry].key == key {
                    return Some((pos, entry));
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Points a bucket at entry `index` of `props`, the entry just added.
    fn insert_slot(&mut self, props: &[ShapeProp], index: usize) {
        let key = props[index].key;
        if self.window != NO_WINDOW && !self.in_window(key) {
            self.reindex(props, false);
            return;
        }
        let mask = self.buckets.len() - 1;
        let mut pos = self.home(key);
        loop {
            count_probe();
            let entry = self.buckets[pos];
            if entry == 0 {
                self.buckets[pos] = index as u32 + 1;
                self.live += 1;
                return;
            }
            if entry == LOOKUP_TOMBSTONE {
                self.buckets[pos] = index as u32 + 1;
                self.live += 1;
                self.tombstones -= 1;
                return;
            }
            pos = (pos + 1) & mask;
        }
    }

    fn rebuild_in_place(&mut self, ledger: &HeapLedger, props: &[ShapeProp], extra: usize) {
        debug_assert!(props.iter().all(|prop| !prop.is_deleted()));
        let desired = (props.len() + extra)
            .saturating_mul(2)
            .next_power_of_two()
            .max(16);
        if desired < self.buckets.len() {
            self.buckets.truncate(desired);
            self.buckets.shrink_to(ledger, desired);
        }
        self.reindex(props, true);
    }
}

#[derive(Debug)]
pub struct Shape {
    pub proto: Option<ObjId>,
    pub props: TrackedVec<ShapeProp>,
    lookup: Option<TrackedBox<ShapeLookup>>,
    transitions: Option<TrackedBox<TrackedVec<(ShapeProp, ShapeId)>>>,
    flags: ShapeFlags,
    pub(crate) churn: u8,
}

impl ArenaItem for Shape {
    type Id = ShapeId;
}
impl Trace for Shape {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.proto.trace(tracer);
        for prop in self.props.iter() {
            if !prop.is_deleted() {
                prop.key.trace(tracer);
            }
        }
    }
}

impl Shape {
    pub const fn empty(proto: Option<ObjId>) -> Self {
        Self {
            proto,
            props: TrackedVec::new(),
            lookup: None,
            transitions: None,
            flags: ShapeFlags(0),
            churn: 0,
        }
    }

    #[inline]
    pub const fn is_dictionary(&self) -> bool {
        self.flags.contains(ShapeFlags::DICTIONARY)
    }

    #[inline]
    pub const fn is_building(&self) -> bool {
        self.flags.contains(ShapeFlags::BUILDING)
    }

    #[inline]
    pub const fn is_mutable(&self) -> bool {
        (self.flags.0 & (ShapeFlags::DICTIONARY.0 | ShapeFlags::BUILDING.0)) != 0
    }

    #[inline]
    pub const fn has_index_key(&self) -> bool {
        self.flags.contains(ShapeFlags::HAS_INDEX_KEY)
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        if let Some(table) = self.lookup.as_deref() {
            table.live as usize
        } else if self.is_dictionary() {
            self.props.iter().filter(|p| !p.is_deleted()).count()
        } else {
            self.props.len()
        }
    }

    #[inline]
    pub fn live_props(&self) -> impl Iterator<Item = (usize, ShapeProp)> + '_ {
        self.props
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, prop)| !prop.is_deleted())
    }

    #[inline]
    pub fn find(&self, key: PropKey) -> Option<(usize, PropFlags)> {
        if is_index_key(key) && !self.has_index_key() {
            return None;
        }
        let Some(table) = self.lookup.as_deref() else {
            for (index, prop) in self.props.iter().enumerate() {
                if !prop.is_deleted() && prop.key == key {
                    return Some((index, prop.flags));
                }
            }
            return None;
        };
        let (_, entry) = table.locate(&self.props, key)?;
        Some((entry, self.props[entry].flags))
    }

    pub fn build(
        ledger: &HeapLedger,
        proto: Option<ObjId>,
        count: usize,
        props: impl Iterator<Item = ShapeProp>,
        churn: u8,
        dictionary: bool,
    ) -> AllocResult<Self> {
        let mut shape = Self::empty(proto);
        if dictionary || churn >= 8 || count > MAX_SHARED_SHAPE_PROPS {
            shape.flags.set(ShapeFlags::DICTIONARY, true);
        }
        shape.churn = churn;
        if count == 0 {
            return Ok(shape);
        }
        if u32::try_from(count).is_err_and(|_| true) || count as u32 >= LOOKUP_TOMBSTONE {
            return Err(AllocError::Limit);
        }
        shape.props.try_reserve_exact(ledger, count)?;
        for prop in props {
            debug_assert!(!prop.is_deleted());
            if is_index_key(prop.key) {
                shape.flags.set(ShapeFlags::HAS_INDEX_KEY, true);
            }
            shape.props.push_reserved(prop);
        }
        if shape.props.len() > LINEAR_LOOKUP_LIMIT {
            let table = ShapeLookup::build(ledger, &shape.props, shape.props.len())?;
            shape.lookup = Some(TrackedBox::new(ledger, table)?);
        }
        Ok(shape)
    }

    pub(crate) fn build_building(
        ledger: &HeapLedger,
        proto: Option<ObjId>,
        existing: &[ShapeProp],
        added: Option<ShapeProp>,
        churn: u8,
    ) -> AllocResult<Self> {
        let mut shape = Self::empty(proto);
        shape.flags.set(ShapeFlags::BUILDING, true);
        shape.churn = churn;
        let needed = existing.len() + usize::from(added.is_some());
        if needed > 0 {
            shape.props.try_reserve(ledger, needed)?;
            for &prop in existing {
                if !prop.is_deleted() {
                    if is_index_key(prop.key) {
                        shape.flags.set(ShapeFlags::HAS_INDEX_KEY, true);
                    }
                    shape.props.push_reserved(prop);
                }
            }
            if let Some(prop) = added {
                if is_index_key(prop.key) {
                    shape.flags.set(ShapeFlags::HAS_INDEX_KEY, true);
                }
                shape.props.push_reserved(prop);
            }
        }
        Ok(shape)
    }

    pub(crate) fn push_building_prop(
        &mut self,
        ledger: &HeapLedger,
        values: &mut PropsMut<'_>,
        prop: ShapeProp,
        value: Value,
    ) -> AllocResult<()> {
        debug_assert!(self.is_building());
        self.props.try_reserve(ledger, 1)?;
        values.try_reserve(ledger, 1)?;
        if is_index_key(prop.key) {
            self.flags.set(ShapeFlags::HAS_INDEX_KEY, true);
        }
        self.props.push_reserved(prop);
        values.push_reserved(value);
        Ok(())
    }

    pub(crate) fn clear_building(&mut self, ledger: &HeapLedger) {
        if !self.is_building() {
            return;
        }
        self.flags.set(ShapeFlags::BUILDING, false);
        self.props.shrink_to(ledger, self.props.len());
    }

    pub(crate) fn ensure_lookup(&mut self, ledger: &HeapLedger) -> AllocResult<()> {
        if self.props.len() > LINEAR_LOOKUP_LIMIT && self.lookup.is_none() {
            let table = ShapeLookup::build(ledger, &self.props, self.props.len())?;
            self.lookup = Some(TrackedBox::new(ledger, table)?);
        }
        Ok(())
    }

    pub(crate) fn find_transition(
        &self,
        prop: ShapeProp,
        is_alive: impl Fn(ShapeId) -> bool,
    ) -> Option<ShapeId> {
        let transitions = self.transitions.as_deref()?;
        transitions
            .iter()
            .find_map(|&(p, target)| (p == prop && is_alive(target)).then_some(target))
    }

    pub(crate) fn add_transition(
        &mut self,
        ledger: &HeapLedger,
        prop: ShapeProp,
        target: ShapeId,
    ) -> AllocResult<()> {
        if let Some(transitions) = self.transitions.as_deref_mut() {
            transitions.push(ledger, (prop, target))
        } else {
            let mut vec = TrackedVec::new();
            vec.try_reserve(ledger, 1)?;
            vec.push_reserved((prop, target));
            self.transitions = Some(TrackedBox::new(ledger, vec)?);
            Ok(())
        }
    }

    pub(crate) fn retain_transitions(&mut self, mut keep: impl FnMut(ShapeId) -> bool) {
        if let Some(transitions) = self.transitions.as_deref_mut() {
            transitions.retain(|&(_, id)| keep(id));
            if transitions.is_empty() {
                self.transitions = None;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn transitions_len(&self) -> usize {
        self.transitions.as_deref().map_or(0, |t| t.len())
    }

    /// The buckets of the shape's hash table, if it has one.
    #[cfg(test)]
    pub(crate) fn lookup_buckets(&self) -> Option<Vec<u32>> {
        let table = self.lookup.as_deref()?;
        Some(table.buckets.iter().copied().collect())
    }

    /// Inserts a property into a dictionary shape and its owner's value vector in place. An
    /// allocation failure or failpoint leaves both `self.props` and `values` unchanged.
    pub(crate) fn dict_insert(
        &mut self,
        ledger: &HeapLedger,
        values: &mut PropsMut<'_>,
        prop: ShapeProp,
        value: Value,
    ) -> AllocResult<()> {
        debug_assert!(self.is_dictionary());
        debug_assert_eq!(self.props.len(), values.len());
        if self.props.len() as u64 + 1 >= LOOKUP_TOMBSTONE as u64 {
            return Err(AllocError::Limit);
        }

        // Maintain hash lookup for > LINEAR_LOOKUP_LIMIT properties before mutating vectors.
        let action = if let Some(table) = self.lookup.as_deref() {
            let used = table.live as usize + table.tombstones as usize + 1;
            if used.saturating_mul(2) > table.buckets.len() {
                if table.tombstones >= table.live {
                    1 // compact in place
                } else {
                    2 // grow lookup
                }
            } else {
                0
            }
        } else {
            0
        };
        if action == 1 {
            self.compact_in_place(ledger, values, 1);
        } else if action == 2 {
            let live = self.lookup.as_deref().unwrap().live as usize;
            let next = ShapeLookup::build(ledger, &self.props, live + 1)?;
            *self.lookup.as_deref_mut().unwrap() = next;
        }
        if self.lookup.is_none() && self.props.len() >= LINEAR_LOOKUP_LIMIT {
            let table = ShapeLookup::build(ledger, &self.props, self.props.len() + 1)?;
            self.lookup = Some(TrackedBox::new(ledger, table)?);
        }

        self.props.try_reserve(ledger, 1)?;
        values.try_reserve(ledger, 1)?;
        self.dict_insert_reserved(values, prop, value);
        Ok(())
    }

    pub(crate) fn dict_has_spare_capacity(&self, values_capacity: usize) -> bool {
        let len = self.props.len();
        len as u64 + 1 < LOOKUP_TOMBSTONE as u64
            && len < self.props.capacity()
            && len < values_capacity
            && self
                .lookup
                .as_deref()
                .map_or(len < LINEAR_LOOKUP_LIMIT, |table| {
                    table.live as usize + (table.tombstones as usize) < table.buckets.len() / 2
                })
    }

    pub(crate) fn dict_insert_reserved(
        &mut self,
        values: &mut PropsMut<'_>,
        prop: ShapeProp,
        value: Value,
    ) {
        let index = self.props.len();
        if is_index_key(prop.key) {
            self.flags.set(ShapeFlags::HAS_INDEX_KEY, true);
        }
        self.props.push_reserved(prop);
        values.push_reserved(value);
        if let Some(table) = self.lookup.as_deref_mut() {
            table.insert_slot(&self.props, index);
        }
    }

    /// Single-probe lookup and delete for dictionary shapes.
    /// Returns `None` if absent, `Some(false)` if non-configurable, `Some(true)` if deleted.
    pub(crate) fn dict_delete_if_configurable(
        &mut self,
        ledger: &HeapLedger,
        values: &mut PropsMut<'_>,
        key: PropKey,
    ) -> Option<bool> {
        debug_assert!(self.is_dictionary());
        debug_assert_eq!(self.props.len(), values.len());
        if is_index_key(key) && !self.has_index_key() {
            return None;
        }
        let Some(table) = self.lookup.as_deref_mut() else {
            let index = self
                .props
                .iter()
                .position(|p| !p.is_deleted() && p.key == key)?;
            if !self.props[index].flags.contains(PropFlags::CONFIGURABLE) {
                return Some(false);
            }
            self.props.remove(index);
            values.remove(index);
            return Some(true);
        };
        let (pos, index) = table.locate(&self.props, key)?;
        if !self.props[index].flags.contains(PropFlags::CONFIGURABLE) {
            return Some(false);
        }
        self.props[index] = ShapeProp::DELETED;
        values[index] = Value::EMPTY;
        table.buckets[pos] = LOOKUP_TOMBSTONE;
        table.live -= 1;
        table.tombstones += 1;
        if table.live == 0 {
            self.props.clear();
            values.clear();
            self.lookup = None;
            self.flags.set(ShapeFlags::HAS_INDEX_KEY, false);
            if self.props.capacity() > 32 {
                self.props.shrink_to(ledger, 0);
            }
            if values.capacity() > 32 {
                values.shrink_to(ledger, 0);
            }
        } else if self.props.len() >= 16 && (table.live as usize) * 4 <= self.props.len() {
            self.compact_in_place(ledger, values, 0);
        }
        Some(true)
    }

    /// Deletes an existing property from a dictionary shape and its owner's value vector in
    /// place. This can't fail because it reuses or shrinks the buffers.
    pub(crate) fn dict_delete(
        &mut self,
        ledger: &HeapLedger,
        values: &mut PropsMut<'_>,
        key: PropKey,
    ) {
        let deleted = self.dict_delete_if_configurable(ledger, values, key);
        debug_assert_eq!(deleted, Some(true));
    }

    fn compact_in_place(&mut self, ledger: &HeapLedger, values: &mut PropsMut<'_>, extra: usize) {
        let mut write = 0;
        for read in 0..self.props.len() {
            let prop = self.props[read];
            if !prop.is_deleted() {
                if write != read {
                    self.props[write] = prop;
                    values[write] = values[read];
                }
                write += 1;
            }
        }
        self.props.truncate(write);
        values.truncate(write);
        if write * 4 <= self.props.capacity() && self.props.capacity() > 32 {
            self.props
                .shrink_to(ledger, write.next_power_of_two().max(16));
        }
        if write * 4 <= values.capacity() && values.capacity() > 32 {
            values.shrink_to(ledger, write.next_power_of_two().max(16));
        }
        if write + extra <= LINEAR_LOOKUP_LIMIT {
            self.lookup = None;
        } else if let Some(table) = self.lookup.as_deref_mut() {
            table.rebuild_in_place(ledger, &self.props, extra);
        }
    }
}

#[cfg(test)]
impl Shape {
    /// Checks what the shape's table keeps true and says whether the table
    /// has a window, or gives `None` without a table.
    fn check_lookup(&self) -> Option<bool> {
        let table = self.lookup.as_deref()?;
        let live: Vec<_> = self.live_props().collect();
        let count = |pick: fn(u32) -> bool| table.buckets.iter().filter(|&&raw| pick(raw)).count();
        assert_eq!(table.live as usize, live.len());
        assert_eq!(count(|raw| raw != 0 && raw != LOOKUP_TOMBSTONE), live.len());
        assert_eq!(
            table.tombstones as usize,
            count(|raw| raw == LOOKUP_TOMBSTONE)
        );
        let windowed = table.window != NO_WINDOW;
        for &(index, prop) in &live {
            let found = table.locate(&self.props, prop.key);
            assert_eq!(found.map(|(_, entry)| entry), Some(index), "{prop:?}");
            if windowed {
                assert!(table.in_window(prop.key), "{prop:?} {}", table.window);
                assert_eq!(table.buckets[table.home(prop.key)], index as u32 + 1);
            }
        }
        Some(windowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{JsObject, ObjectFlags, ObjectKind, PropSlots};

    #[test]
    fn a_dictionary_holds_what_a_map_holds_as_its_keys_enter_and_leave_a_window() {
        let ledger = HeapLedger::new_seeded(64 << 20, 4096, 7).unwrap();
        let mut shape = Shape::build(&ledger, None, 0, std::iter::empty(), 0, true).unwrap();
        let mut object = JsObject::new(
            ShapeId::from_parts(0, 0),
            PropSlots::new(),
            ObjectFlags::EXTENSIBLE,
            ObjectKind::Ordinary,
        );
        let mut values = object.props_mut();
        let mut model = std::collections::HashMap::new();
        let mut state = 0x5eed_u64;
        let mut next = |below: u32| {
            state = crate::hash::mix64(state.wrapping_add(0x9e37_79b9_7f4a_7c15));
            (state % u64::from(below)) as u32
        };
        let top = crate::atom::INLINE_INDEX_LIMIT;
        let (mut windowed, mut hashed, mut left, mut entered) = (0, 0, 0, 0);
        let mut before = None;
        // Each phase samples one set of keys. The index range starts at 0, starts elsewhere, or
        // lies just below the largest index key. Other phases mix in string and symbol keys or
        // use arbitrary indices. Most phases finish with random deletions to compact the table.
        // Every third phase deletes all keys.
        for phase in 0..12 {
            for step in 0..2400 {
                let key = match phase % 5 {
                    0 => PropKey::index(next(300)),
                    1 => PropKey::index(1000 + next(300)),
                    2 => PropKey::index(top - 1 - next(300)),
                    3 => match next(16) {
                        0 => Some(PropKey::atom(Atom(1 + next(40)))),
                        1 => Some(PropKey::symbol(next(40))),
                        _ => PropKey::index(next(300)),
                    },
                    _ => PropKey::index(next(top)),
                }
                .unwrap();
                let delete = if step < 2000 { next(3) == 0 } else { true };
                let value = Value::int32(step);
                if delete {
                    let deleted = shape.dict_delete_if_configurable(&ledger, &mut values, key);
                    assert_eq!(deleted.is_some(), model.remove(&key).is_some(), "{key:?}");
                } else if let Some((slot, _)) = shape.find(key) {
                    assert!(model.insert(key, value).is_some(), "{key:?}");
                    values[slot] = value;
                } else {
                    assert!(model.insert(key, value).is_none(), "{key:?}");
                    let prop = ShapeProp {
                        key,
                        flags: PropFlags::DEFAULT_DATA,
                    };
                    shape
                        .dict_insert(&ledger, &mut values, prop, value)
                        .unwrap();
                }
                let now = shape.check_lookup();
                match (before, now) {
                    (Some(true), Some(false)) => left += 1,
                    (Some(false) | None, Some(true)) => entered += 1,
                    _ => (),
                }
                match now {
                    Some(true) => windowed += 1,
                    Some(false) => hashed += 1,
                    None => (),
                }
                before = now;
                if step % 500 == 0 {
                    for (&key, &value) in &model {
                        let (slot, _) = shape.find(key).unwrap();
                        assert_eq!(values[slot], value, "{key:?}");
                    }
                    assert_eq!(shape.live_count(), model.len());
                }
            }
            if phase % 3 == 2 {
                for key in model.drain().map(|(key, _)| key) {
                    let deleted = shape.dict_delete_if_configurable(&ledger, &mut values, key);
                    assert_eq!(deleted, Some(true));
                    shape.check_lookup();
                }
                before = None;
            }
        }
        assert!(windowed > 1000 && hashed > 1000, "{windowed} {hashed}");
        assert!(left > 0 && entered > 0, "{left} {entered}");
    }

    #[test]
    fn a_table_leaves_its_window_for_a_key_outside_and_takes_one_back_when_rebuilt() {
        let ledger = HeapLedger::new_seeded(64 << 20, 4096, 7).unwrap();
        let mut shape = Shape::build(&ledger, None, 0, std::iter::empty(), 0, true).unwrap();
        let mut object = JsObject::new(
            ShapeId::from_parts(0, 0),
            PropSlots::new(),
            ObjectFlags::EXTENSIBLE,
            ObjectKind::Ordinary,
        );
        let mut values = object.props_mut();
        let index = |i| PropKey::index(i).unwrap();
        let mut keys = Vec::new();
        let mut change = |shape: &mut Shape, key: PropKey, add: bool| {
            if add {
                let prop = ShapeProp {
                    key,
                    flags: PropFlags::DEFAULT_DATA,
                };
                let value = Value::int32(key.bits() as i32);
                shape
                    .dict_insert(&ledger, &mut values, prop, value)
                    .unwrap();
                keys.push(key);
            } else {
                let deleted = shape.dict_delete_if_configurable(&ledger, &mut values, key);
                assert_eq!(deleted, Some(true));
                keys.retain(|&kept| kept != key);
            }
            for &key in &keys {
                let (slot, _) = shape.find(key).unwrap();
                assert_eq!(values[slot], Value::int32(key.bits() as i32));
            }
            let Some(table) = shape.lookup.as_deref() else {
                return (false, NO_WINDOW, 0);
            };
            (
                shape.check_lookup().unwrap(),
                table.window,
                table.buckets.len(),
            )
        };
        for i in 0..99 {
            change(&mut shape, index(i), true);
        }
        assert_eq!(change(&mut shape, index(99), true), (true, 0, 256));
        // An index key outside the window leaves it, and deleting the key
        // doesn't bring it back.
        assert!(!change(&mut shape, index(5000), true).0);
        assert!(!change(&mut shape, index(5000), false).0);
        // The rebuild where the table would grow drops the tombstone and
        // takes a window again. Whether a key took the tombstone's bucket
        // before then depends on the seed.
        let mut top = 100;
        while !change(&mut shape, index(top), true).0 {
            top += 1;
        }
        assert!((127..=128).contains(&top), "{top}");
        // So does compaction after a string key and a symbol key leave.
        let string = PropKey::atom(Atom::LENGTH);
        let symbol = PropKey::symbol(7);
        assert!(!change(&mut shape, string, true).0);
        assert!(!change(&mut shape, symbol, true).0);
        change(&mut shape, string, false);
        change(&mut shape, symbol, false);
        if top == 128 {
            change(&mut shape, index(128), false);
        }
        let mut last = (false, NO_WINDOW, 0);
        for i in 0..96 {
            last = change(&mut shape, index(i), false);
        }
        let (windowed, start, len) = last;
        assert!(
            windowed && start <= 96 && 127 < start + len as u32,
            "{last:?}"
        );
        assert!(len < 256, "{last:?}");
        // A table whose keys span two windows hashes, also once it grows.
        for i in 1000..1100 {
            last = change(&mut shape, index(i), true);
            assert!(!last.0, "{last:?}");
        }
        assert!(last.2 > len, "{last:?}");
    }

    #[test]
    fn objects_keep_their_keys_and_order_as_index_keys_leave_a_window() {
        // Use a Map as the model. Try runs of index keys within and across windows of several
        // table lengths. Delete and refill entries. Include keys outside the windows too (other
        // indices, -1, indices beyond the inline range, a non-index number, a string, and a
        // symbol).
        let script = r#"
            const keyOf = k => typeof k === 'symbol' ? k : String(k);
            function check(o, m, probes) {
                for (const [k, v] of m) if (o[k] !== v) throw new Error('get ' + String(k));
                for (const k of probes) if (!m.has(keyOf(k)) && k in o) throw new Error('has ' + String(k));
                const ints = [], strs = [], syms = [];
                for (const k of m.keys()) {
                    if (typeof k === 'symbol') { syms.push(k); continue; }
                    const n = Number(k);
                    if (String(n) === k && Number.isInteger(n) && n >= 0 && n < 2 ** 32 - 1) ints.push(n);
                    else strs.push(k);
                }
                ints.sort((a, b) => a - b);
                const want = [...ints.map(String), ...strs, ...syms];
                const got = Reflect.ownKeys(o);
                if (got.length !== want.length || got.some((k, i) => k !== want[i]))
                    throw new Error('keys ' + got.length + ' ' + want.length);
            }
            const extra = [-1, 2 ** 30, 2 ** 30 - 1, 2 ** 32 - 2, 2 ** 32 - 1, 1.5, 'outside', Symbol('s')];
            for (const width of [32, 64, 256, 1024]) {
                for (const offset of [0, width / 2 - 1, width, width * 3 / 4, 2 ** 30 - width]) {
                    const o = {}, m = new Map();
                    const set = (k, v) => { o[k] = v; m.set(keyOf(k), v); };
                    const del = k => { if (delete o[k] !== true) throw new Error('delete'); m.delete(keyOf(k)); };
                    const probes = [offset - 1, offset + width / 2, offset + width, offset + 2 * width, ...extra];
                    for (let i = 0; i < width / 2; i++) set(offset + i, i);
                    check(o, m, probes);
                    for (let round = 0; round < 3; round++) {
                        for (let i = 0; i < width / 2; i += 3) del(offset + i);
                        check(o, m, probes);
                        for (let i = 0; i < width / 2; i += 3) set(offset + i, round);
                        for (const k of extra) set(k, round + 10);
                        check(o, m, probes);
                        for (const k of extra) del(k);
                        for (let i = 0; i < width / 2; i++) if (i % 7) del(offset + i);
                        check(o, m, probes);
                        for (let i = 0; i < width / 2; i++) set(offset + i, i + round);
                        check(o, m, probes);
                    }
                }
            }
        "#;
        let limits = crate::EngineLimits::default();
        let mut engine = crate::api::JsEngine::with_clock(limits, None, Some(3)).unwrap();
        engine.eval(script, Default::default()).unwrap();
    }

    #[test]
    fn index_keys_in_a_window_take_one_probe_each() {
        let ledger = HeapLedger::new(64 << 20, 4096).unwrap();
        let mut shape = Shape::build(&ledger, None, 0, std::iter::empty(), 0, true).unwrap();
        let mut object = JsObject::new(
            ShapeId::from_parts(0, 0),
            PropSlots::new(),
            ObjectFlags::EXTENSIBLE,
            ObjectKind::Ordinary,
        );
        let mut values = object.props_mut();
        let keys = 5000..10_000;
        for i in keys.clone() {
            let prop = ShapeProp {
                key: PropKey::index(i).unwrap(),
                flags: PropFlags::DEFAULT_DATA,
            };
            let value = Value::int32(i as i32);
            shape
                .dict_insert(&ledger, &mut values, prop, value)
                .unwrap();
        }
        assert_eq!(shape.check_lookup(), Some(true));
        PROBES.with(|probes| probes.set(0));
        for i in keys.clone() {
            let (slot, _) = shape.find(PropKey::index(i).unwrap()).unwrap();
            assert_eq!(values[slot], Value::int32(i as i32));
        }
        for i in [0, 4999, 10_000, 16_383, 16_384, 1 << 29] {
            assert_eq!(shape.find(PropKey::index(i).unwrap()), None);
        }
        assert_eq!(shape.find(PropKey::atom(Atom::LENGTH)), None);
        // Each key and miss in the window takes one probe, and the rest none.
        assert_eq!(PROBES.with(std::cell::Cell::get), keys.len() + 4);
    }

    /// The first `count` index keys that `home` sends to bucket 0.
    fn colliding_keys(count: usize, home: impl Fn(PropKey) -> usize) -> Vec<PropKey> {
        (0..crate::atom::INLINE_INDEX_LIMIT)
            .map(|i| PropKey::index(i).unwrap())
            .filter(|&key| home(key) == 0)
            .take(count)
            .collect()
    }

    /// How far in all the table holds its keys from the buckets where their
    /// searches start.
    fn displacement(table: &ShapeLookup, props: &[ShapeProp]) -> usize {
        let mask = table.buckets.len() - 1;
        let held = table.buckets.iter().enumerate();
        held.filter(|&(_, &raw)| raw != 0 && raw != LOOKUP_TOMBSTONE)
            .map(|(pos, &raw)| pos.wrapping_sub(table.home(props[raw as usize - 1].key)) & mask)
            .sum()
    }

    #[test]
    fn keys_that_collide_under_one_seed_spread_under_another() {
        let ledger = HeapLedger::new(64 << 20, 4096).unwrap();
        let home = |seed: u64, key: PropKey| {
            crate::hash::mix64(u64::from(key.bits()) ^ seed) as usize & 2047
        };
        let props: Vec<ShapeProp> = colliding_keys(1000, |key| home(1, key))
            .into_iter()
            .map(|key| ShapeProp {
                key,
                flags: PropFlags::DEFAULT_DATA,
            })
            .collect();
        let picked = ShapeLookup::build_seeded(&ledger, &props, 0, 1).unwrap();
        assert_eq!(picked.buckets.len(), 2048);
        assert_eq!(displacement(&picked, &props), 999 * 1000 / 2);
        for seed in [2, 3, 0x5eed, u64::MAX] {
            let table = ShapeLookup::build_seeded(&ledger, &props, 0, seed).unwrap();
            let moved = displacement(&table, &props);
            assert!(moved < 2 * props.len(), "seed {seed}: {moved}");
        }
    }

    #[test]
    fn keys_picked_against_the_unseeded_hash_stay_fast() {
        // The shape table's hash had no seed, and it sent these keys to one
        // bucket of every table up to 4,096 buckets.
        let unseeded = |key: PropKey| {
            let bits = key.bits();
            ((bits ^ (bits >> 16)).wrapping_mul(0x9e37_79b9) ^ (bits >> 8)) as usize & 4095
        };
        let keys = colliding_keys(2000, unseeded);
        let list: Vec<String> = keys.iter().map(|key| key.bits().to_string()).collect();
        let list = list.join(",");
        let script = format!(
            "const keys = [{list}]; const o = {{}}; \
             for (const k of keys) o[k] = k; \
             for (const k of keys) if (o[k] !== k) throw k;"
        );
        let limits = crate::EngineLimits::default();
        let mut engine = crate::api::JsEngine::with_clock(limits, None, Some(1)).unwrap();
        PROBES.with(|probes| probes.set(0));
        engine.eval(&script, Default::default()).unwrap();
        let probes = PROBES.with(std::cell::Cell::get);
        assert!(probes < 20 * keys.len(), "{probes}");
    }

    #[test]
    fn compact_shape_size_and_dictionary_operations() {
        assert!(
            size_of::<Shape>() <= 72,
            "Shape grew unexpectedly: {} bytes",
            size_of::<Shape>()
        );
        let ledger = HeapLedger::new(1024 * 1024, 4096).unwrap();
        let mut shape = Shape::build(&ledger, None, 0, std::iter::empty(), 0, true).unwrap();
        let mut object = JsObject::new(
            ShapeId::from_parts(0, 0),
            PropSlots::new(),
            ObjectFlags::EXTENSIBLE,
            ObjectKind::Ordinary,
        );
        let mut values = object.props_mut();
        for i in 0..200u32 {
            let prop = ShapeProp {
                key: PropKey::index(i).unwrap(),
                flags: PropFlags::DEFAULT_DATA,
            };
            shape
                .dict_insert(&ledger, &mut values, prop, Value::int32(i as i32))
                .unwrap();
        }
        assert_eq!(shape.live_count(), 200);
        for i in 0..200u32 {
            let (slot, flags) = shape.find(PropKey::index(i).unwrap()).unwrap();
            assert_eq!(flags, PropFlags::DEFAULT_DATA);
            assert_eq!(values[slot], Value::int32(i as i32));
        }
        for i in 0..200u32 {
            shape.dict_delete(&ledger, &mut values, PropKey::index(i).unwrap());
            assert_eq!(shape.find(PropKey::index(i).unwrap()), None);
        }
        assert_eq!(shape.live_count(), 0);
        assert!(shape.props.is_empty());
        assert!(values.is_empty());
    }
}
