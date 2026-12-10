use std::cell::Cell;

use super::collections::HashIndex;
use crate::gc::{Trace, Tracer};
use crate::hash::mix64;
use crate::ledger::{AllocResult, HeapLedger, TrackedVec};
use crate::value::{ObjId, RealmId, SymId, Value};

payloads!(SymbolObjectData { value: Value });

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WeakKey {
    Object(ObjId),
    Symbol(SymId),
}

impl WeakKey {
    pub const fn value(self) -> Value {
        match self {
            Self::Object(id) => Value::object(id),
            Self::Symbol(id) => Value::symbol(id),
        }
    }
}

pub(crate) trait WeakEntry {
    /// Whether each row keeps a link for the collector, which a row with a value needs.
    const LINKED: bool = false;

    fn key(&self) -> WeakKey;
}

impl WeakEntry for WeakKey {
    fn key(&self) -> WeakKey {
        *self
    }
}

impl WeakEntry for (WeakKey, Value) {
    const LINKED: bool = true;

    fn key(&self) -> WeakKey {
        self.0
    }
}

#[derive(Debug)]
pub(crate) struct WeakEntries<T> {
    rows: TrackedVec<T>,
    /// One link for each row there is room for, when rows are linked. The collector keeps its
    /// list of the rows that wait for their keys here, so marking needs no memory of its own.
    links: TrackedVec<Cell<u64>>,
    index: HashIndex,
    seed: u64,
}

impl<T: WeakEntry> WeakEntries<T> {
    pub(crate) fn new(ledger: &HeapLedger) -> Self {
        Self {
            rows: TrackedVec::new(),
            links: TrackedVec::new(),
            index: HashIndex::default(),
            seed: ledger.table_seed(),
        }
    }

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, T> {
        self.rows.iter()
    }

    pub(crate) fn get(&self, key: WeakKey) -> Option<&T> {
        let hash = mix64(key.value().bits() ^ self.seed);
        let row = self.index.find(hash, |row| self.rows[row].key() == key)?;
        Some(&self.rows[row])
    }

    /// How many rows fit without growing.
    fn room(&self) -> usize {
        if T::LINKED {
            self.links.len()
        } else {
            self.rows.capacity()
        }
    }

    pub(crate) fn try_insert_reserved(&mut self, entry: T) -> Result<(), T> {
        let key = entry.key();
        let hash = mix64(key.value().bits() ^ self.seed);
        if let Some(row) = self.index.find(hash, |row| self.rows[row].key() == key) {
            self.rows[row] = entry;
        } else if self.rows.len() < self.room() && self.index.has_spare_capacity() {
            self.index.insert(hash, self.rows.len());
            self.rows.push_reserved(entry);
        } else {
            return Err(entry);
        }
        Ok(())
    }

    pub(crate) fn insert(&mut self, ledger: &HeapLedger, entry: T) -> AllocResult<()> {
        let Err(entry) = self.try_insert_reserved(entry) else {
            return Ok(());
        };
        self.rows.try_reserve(ledger, 1)?;
        if T::LINKED {
            let more = self.rows.capacity() - self.links.len();
            self.links.try_reserve_exact(ledger, more)?;
            for _ in 0..more {
                self.links.push_reserved(Cell::new(0));
            }
        }
        self.index.reserve(ledger)?;
        let hash = mix64(entry.key().value().bits() ^ self.seed);
        self.index.insert(hash, self.rows.len());
        self.rows.push_reserved(entry);
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Forgets every entry and gives back their storage.
    pub(crate) fn clear(&mut self) {
        self.rows = TrackedVec::new();
        self.index = HashIndex::default();
    }

    pub(crate) fn remove(&mut self, key: WeakKey) -> bool {
        let hash = mix64(key.value().bits() ^ self.seed);
        let Some(row) = self.index.remove(hash, |row| self.rows[row].key() == key) else {
            return false;
        };
        self.rows.swap_remove(row);
        if let Some(moved) = self.rows.get(row) {
            self.index.relocate(
                mix64(moved.key().value().bits() ^ self.seed),
                self.rows.len(),
                row,
            );
        }
        true
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut row = 0;
        while let Some(entry) = self.rows.get(row) {
            if keep(entry) {
                row += 1;
            } else {
                self.remove(entry.key());
            }
        }
    }
}

impl WeakEntries<(WeakKey, Value)> {
    /// The row that holds `key`.
    pub(crate) fn row(&self, key: WeakKey) -> Option<usize> {
        let hash = mix64(key.value().bits() ^ self.seed);
        self.index.find(hash, |row| self.rows[row].0 == key)
    }

    /// The value of a row and its link.
    pub(crate) fn at(&self, row: usize) -> (Value, &Cell<u64>) {
        (self.rows[row].1, &self.links[row])
    }
}

#[derive(Debug)]
pub struct WeakMapData {
    pub(crate) entries: WeakEntries<(WeakKey, Value)>,
}

impl WeakMapData {
    pub(crate) fn new(ledger: &HeapLedger) -> Self {
        Self {
            entries: WeakEntries::new(ledger),
        }
    }
}
impl Trace for WeakMapData {
    fn trace(&self, _: &Tracer<'_>) {}
}

#[derive(Debug)]
pub struct WeakSetData {
    pub(crate) entries: WeakEntries<WeakKey>,
}

impl WeakSetData {
    pub(crate) fn new(ledger: &HeapLedger) -> Self {
        Self {
            entries: WeakEntries::new(ledger),
        }
    }
}
impl Trace for WeakSetData {
    fn trace(&self, _: &Tracer<'_>) {}
}

#[derive(Debug)]
pub struct WeakRefData {
    pub(crate) target: Option<WeakKey>,
}
impl Trace for WeakRefData {
    fn trace(&self, _: &Tracer<'_>) {}
}

#[derive(Clone, Copy, Debug)]
pub struct Registration {
    pub target: WeakKey,
    pub held: Value,
    pub token: Option<WeakKey>,
}

#[derive(Debug)]
pub struct FinalizationRegistryData {
    pub(crate) cleanup: ObjId,
    pub(crate) realm: RealmId,
    pub(crate) entries: TrackedVec<Registration>,
}
impl Trace for FinalizationRegistryData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.cleanup.trace(tracer);
        self.realm.trace(tracer);
        for entry in self.entries.iter() {
            entry.held.trace(tracer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::AllocError;

    fn key(index: u32) -> WeakKey {
        WeakKey::Object(ObjId::from_parts(index, 0))
    }

    #[test]
    fn a_weak_map_adds_rows_only_where_the_collector_has_links_for_them() {
        let ledger = HeapLedger::new(1 << 20, 0).unwrap();
        let mut entries = WeakEntries::<(WeakKey, Value)>::new(&ledger);
        // The rows grow, and then the links can't.
        ledger.fail_after(Some(1));
        let entry = (key(0), Value::int32(0));
        assert_eq!(entries.insert(&ledger, entry), Err(AllocError::Failpoint));
        assert!(entries.rows.capacity() > 0);
        assert!(entries.try_insert_reserved(entry).is_err());
        ledger.fail_after(None);
        for index in 0..100 {
            let entry = (key(index), Value::int32(index as i32));
            if let Err(entry) = entries.try_insert_reserved(entry) {
                entries.insert(&ledger, entry).unwrap();
            }
            assert!(entries.rows.len() <= entries.links.len());
        }
        for index in 0..100 {
            let row = entries.row(key(index)).unwrap();
            assert_eq!(entries.at(row).0, Value::int32(index as i32));
        }
    }
}
