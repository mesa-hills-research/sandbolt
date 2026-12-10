use crate::arena::{Arena, ArenaItem};
use crate::atom::{END, LIVE, PropKey, content_hash, dead_numbers_to_release};
use crate::gc::{Trace, Tracer};
use crate::heap::HeapBudget;
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedVec};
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

/// The first token past the symbols, which tests lower.
fn token_limit() -> u32 {
    #[cfg(test)]
    return crate::atom::test_limits::SYMBOLS.get();
    #[cfg(not(test))]
    crate::atom::INLINE_INDEX_LIMIT
}

#[derive(Clone, Copy)]
struct Token {
    id: SymId,
    /// `LIVE` while the symbol lives. A dead or free token links to the next one in its list.
    next: u32,
}

pub struct SymbolRegistry {
    /// Each symbol, at its token.
    tokens: TrackedVec<Token>,
    live: usize,
    /// Tokens a new symbol may take.
    free: u32,
    /// Tokens whose symbols died. A cache that doesn't trace its keys may still name them, so
    /// they wait until the collector empties those caches.
    dead: u32,
    dead_count: usize,
    registered: TrackedVec<(StrId, SymId)>,
    /// The rows of `registered` by the content of their names.
    by_name: HashIndex,
    seed: u64,
    well_known: [Option<SymId>; WellKnown::ALL.len()],
}

impl SymbolRegistry {
    pub(crate) fn new(ledger: &HeapLedger) -> Self {
        Self {
            tokens: TrackedVec::new(),
            live: 0,
            free: END,
            dead: END,
            dead_count: 0,
            registered: TrackedVec::new(),
            by_name: HashIndex::default(),
            seed: ledger.table_seed(),
            well_known: [None; WellKnown::ALL.len()],
        }
    }
}

impl SymbolRegistry {
    #[cfg(test)]
    pub(crate) fn layout(&self) -> Vec<u32> {
        self.by_name.layout()
    }

    pub fn well_known(&self, symbol: WellKnown) -> SymId {
        self.well_known[symbol as usize].unwrap()
    }

    pub fn lookup_token(&self, token: u32) -> Option<SymId> {
        let entry = self.tokens.get(token as usize)?;
        (entry.next == LIVE).then_some(entry.id)
    }

    pub(crate) fn find_registered(
        &self,
        strings: &Arena<JsString>,
        description: StrId,
    ) -> Option<SymId> {
        let len = strings.get(description).unwrap().len();
        let hash = content_hash(self.seed, len, StringUnits::new(strings, description));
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
        let token = if self.free == END {
            if self.tokens.len() >= token_limit() as usize {
                return Err(AllocError::Limit);
            }
            self.tokens.try_reserve(ledger, 1)?;
            self.tokens.len() as u32
        } else {
            self.free
        };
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
        let id = arena.insert(
            ledger,
            SymbolData {
                description,
                is_registered,
                is_private,
                token,
            },
        )?;
        let entry = Token { id, next: LIVE };
        if token as usize == self.tokens.len() {
            self.tokens.push_reserved(entry);
        } else {
            self.free = self.tokens[token as usize].next;
            self.tokens[token as usize] = entry;
        }
        self.live += 1;
        if let Some(name) = name {
            let len = strings.get(name).unwrap().len();
            let hash = content_hash(self.seed, len, StringUnits::new(strings, name));
            self.by_name.insert(hash, self.registered.len());
            self.registered.push_reserved((name, id));
        }
        if let SymbolDescription::WellKnown(which) = description {
            self.well_known[which as usize] = Some(id);
        }
        Ok(id)
    }

    pub(crate) fn prune(&mut self, arena: &Arena<SymbolData>) {
        for token in 0..self.tokens.len() {
            let entry = &mut self.tokens[token];
            if entry.next == LIVE && !arena.is_marked(entry.id) {
                entry.next = self.dead;
                self.dead = token as u32;
                self.dead_count += 1;
                self.live -= 1;
            }
        }
    }

    /// Whether enough tokens died that the collector should empty the caches that may name them
    /// and call [`SymbolRegistry::release_dead`], or a new symbol needs one because no other is
    /// left.
    pub(crate) fn has_dead_to_release(&self) -> bool {
        let full = self.free == END && self.tokens.len() >= token_limit() as usize;
        self.dead_count > dead_numbers_to_release(self.live) || (full && self.dead_count != 0)
    }

    /// Lets new symbols take the tokens whose symbols died, once no cache names them.
    pub(crate) fn release_dead(&mut self) {
        while self.dead != END {
            let token = self.dead;
            let entry = &mut self.tokens[token as usize];
            self.dead = entry.next;
            entry.next = self.free;
            self.free = token;
        }
        self.dead_count = 0;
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
    fn a_dead_token_comes_back_at_the_limit_however_few_died() {
        use super::{SymbolDescription, SymbolRegistry};
        use crate::arena::Arena;
        use crate::atom::{INLINE_INDEX_LIMIT, test_limits::NumberLimits};
        use crate::heap::HeapBudget;
        use crate::ledger::{AllocError, HeapLedger};

        let _limits = NumberLimits::set(INLINE_INDEX_LIMIT, 3, 1);
        let ledger = HeapBudget::new(HeapLedger::new(8192, 0).unwrap());
        let (mut symbols, strings) = (Arena::new(), Arena::new());
        let mut registry = SymbolRegistry::new(&ledger);
        let insert = |registry: &mut SymbolRegistry, symbols: &mut Arena<_>| {
            registry.insert(
                symbols,
                &strings,
                &ledger,
                SymbolDescription::None,
                false,
                false,
            )
        };
        let [a, _, c] = [0; 3].map(|_| insert(&mut registry, &mut symbols).unwrap());
        assert_eq!(
            insert(&mut registry, &mut symbols).err(),
            Some(AllocError::Limit)
        );
        symbols.mark(a);
        symbols.mark(c);
        registry.prune(&symbols);
        assert!(registry.has_dead_to_release());
        registry.release_dead();
        assert!(insert(&mut registry, &mut symbols).is_ok());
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
