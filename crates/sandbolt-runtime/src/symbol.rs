use std::collections::hash_map::RandomState;

use crate::arena::{Arena, ArenaItem};
use crate::atom::{INLINE_INDEX_LIMIT, PropKey, content_hash};
use crate::gc::{Trace, Tracer};
use crate::heap::HeapBudget;
use crate::ledger::{AllocError, AllocResult, TrackedVec};
use crate::object::HashIndex;
use crate::string::{JsString, StringUnits};
use crate::value::{StrId, SymId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum WellKnown {
    ToPrimitive,
    Iterator,
    Match,
    MatchAll,
    Replace,
    Search,
    Split,
    ToStringTag,
    IsConcatSpreadable,
    HasInstance,
    Species,
    Unscopables,
    AsyncIterator,
    Dispose,
    AsyncDispose,
    Metadata,
}

impl WellKnown {
    pub const ALL: [Self; Self::Metadata as usize + 1] = [
        Self::ToPrimitive,
        Self::Iterator,
        Self::Match,
        Self::MatchAll,
        Self::Replace,
        Self::Search,
        Self::Split,
        Self::ToStringTag,
        Self::IsConcatSpreadable,
        Self::HasInstance,
        Self::Species,
        Self::Unscopables,
        Self::AsyncIterator,
        Self::Dispose,
        Self::AsyncDispose,
        Self::Metadata,
    ];

    pub fn description(self) -> &'static str {
        if self == Self::Metadata {
            "Symbol.metadata"
        } else {
            crate::atom::BUILTIN_ATOMS[crate::atom::FIRST_SYMBOL_ATOM as usize + self as usize]
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SymbolDescription {
    None,
    String(StrId),
    WellKnown(WellKnown),
}

#[derive(Debug)]
pub struct SymbolData {
    pub description: SymbolDescription,
    pub is_registered: bool,
    pub is_private: bool,
    token: u32,
}

impl SymbolData {
    pub fn key(&self) -> PropKey {
        PropKey::symbol(self.token)
    }
}

impl ArenaItem for SymbolData {
    type Id = SymId;
}

impl Trace for SymbolData {
    fn trace(&self, tracer: &Tracer<'_>) {
        if let SymbolDescription::String(id) = self.description {
            id.trace(tracer);
        }
    }
}

#[derive(Default)]
pub struct SymbolRegistry {
    keys: TrackedVec<(u32, SymId)>,
    issued: u32,
    registered: TrackedVec<(StrId, SymId)>,
    /// The rows of `registered` by the content of their names.
    by_name: HashIndex,
    seed: RandomState,
    well_known: [Option<SymId>; WellKnown::ALL.len()],
}

impl SymbolRegistry {
    pub fn well_known(&self, symbol: WellKnown) -> SymId {
        self.well_known[symbol as usize].unwrap()
    }

    pub fn lookup_token(&self, token: u32) -> Option<SymId> {
        let index = self
            .keys
            .binary_search_by_key(&token, |entry| entry.0)
            .ok()?;
        Some(self.keys[index].1)
    }

    pub(crate) fn find_registered(
        &self,
        strings: &Arena<JsString>,
        description: StrId,
    ) -> Option<SymId> {
        let hash = content_hash(&self.seed, StringUnits::new(strings, description));
        let row = self.by_name.find(hash, |row| {
            #[cfg(test)]
            NAME_COMPARISONS.set(NAME_COMPARISONS.get() + 1);
            let key = self.registered[row].0;
            key == description
                || StringUnits::new(strings, key).eq(StringUnits::new(strings, description))
        })?;
        Some(self.registered[row].1)
    }

    pub(crate) fn insert(
        &mut self,
        arena: &mut Arena<SymbolData>,
        strings: &Arena<JsString>,
        ledger: &HeapBudget,
        description: SymbolDescription,
        is_registered: bool,
        is_private: bool,
    ) -> AllocResult<SymId> {
        let token = self.issued;
        if token >= INLINE_INDEX_LIMIT {
            return Err(AllocError::Limit);
        }
        let name = if is_registered {
            let SymbolDescription::String(name) = description else {
                unreachable!()
            };
            self.registered.try_reserve(ledger, 1)?;
            self.by_name.reserve(ledger)?;
            Some(name)
        } else {
            None
        };
        self.keys.try_reserve(ledger, 1)?;
        let id = arena.insert(
            ledger,
            SymbolData {
                description,
                is_registered,
                is_private,
                token,
            },
        )?;
        self.keys.push_reserved((token, id));
        self.issued += 1;
        if let Some(name) = name {
            let hash = content_hash(&self.seed, StringUnits::new(strings, name));
            self.by_name.insert(hash, self.registered.len());
            self.registered.push_reserved((name, id));
        }
        if let SymbolDescription::WellKnown(which) = description {
            self.well_known[which as usize] = Some(id);
        }
        Ok(id)
    }

    pub(crate) fn prune(&mut self, arena: &Arena<SymbolData>) {
        self.keys.retain(|&(_, id)| arena.is_marked(id));
    }
}

#[cfg(test)]
thread_local! {
    /// How many registered names `Symbol.for` compared on this thread.
    pub(crate) static NAME_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Trace for SymbolRegistry {
    fn trace(&self, tracer: &Tracer<'_>) {
        for &(_, sym) in self.registered.iter() {
            sym.trace(tracer);
        }
        for id in self.well_known {
            id.trace(tracer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NAME_COMPARISONS;
    use crate::EngineLimits;
    use crate::api::{EvalOptions, JsEngine};

    fn run(engine: &mut JsEngine, script: &str) -> String {
        engine
            .eval_to_string(script, EvalOptions::default())
            .unwrap()
    }

    #[test]
    fn symbol_for_compares_a_name_with_few_registered_names() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        run(
            &mut engine,
            "var names = []; for (var i = 0; i < 2000; i++) names.push(Symbol.for('name' + i));",
        );
        NAME_COMPARISONS.set(0);
        let check = "[Symbol.for('name' + 1234) === names[1234], Symbol.for('new') !== names[0],
            Symbol.keyFor(Symbol.for('new'))].join()";
        assert_eq!(run(&mut engine, check), "true,true,new");
        let compared = NAME_COMPARISONS.get();
        assert!(compared <= 4, "{compared} names compared");
    }
}
