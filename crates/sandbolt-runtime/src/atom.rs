use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use crate::arena::Arena;
use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedVec};
use crate::object::HashIndex;
use crate::string::{Chunk, JsString, StringChunks, StringUnits, strings_equal};
use crate::value::StrId;

pub const INLINE_INDEX_LIMIT: u32 = 1 << 30;
const ATOM_TAG: u32 = INLINE_INDEX_LIMIT;
const SYMBOL_TAG: u32 = 2 * INLINE_INDEX_LIMIT;
const KEY_MASK: u32 = INLINE_INDEX_LIMIT - 1;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Atom(pub u32);

impl Atom {
    pub const LENGTH: Self = Self(51);
    pub const MESSAGE: Self = Self(52);
    pub const NAME: Self = Self(58);
    pub const TO_STRING: Self = Self(59);
    pub const VALUE_OF: Self = Self(61);
    pub const PROTOTYPE: Self = Self(63);
    pub(crate) const PRIVATE_BRAND: Self = Self(FIRST_SYMBOL_ATOM);
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
pub struct PropKey(u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyKind {
    Index(u32),
    String(Atom),
    Symbol(u32),
}

impl PropKey {
    pub const fn index(index: u32) -> Option<Self> {
        if index < INLINE_INDEX_LIMIT {
            Some(Self(index))
        } else {
            None
        }
    }

    pub const fn atom(atom: Atom) -> Self {
        assert!(atom.0 != 0 && atom.0 < INLINE_INDEX_LIMIT);
        Self(ATOM_TAG | atom.0)
    }

    pub(crate) const fn symbol(token: u32) -> Self {
        assert!(token < INLINE_INDEX_LIMIT);
        Self(SYMBOL_TAG | token)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub(crate) const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn decode(self) -> KeyKind {
        match self.0 >> 30 {
            0 => KeyKind::Index(self.0),
            1 => KeyKind::String(Atom(self.0 & KEY_MASK)),
            2 => KeyKind::Symbol(self.0 & KEY_MASK),
            _ => unreachable!(),
        }
    }
}

impl Trace for PropKey {
    fn trace(&self, tracer: &Tracer<'_>) {
        tracer.key(*self);
    }
}

pub const FIRST_DYNAMIC_ATOM: u32 = BUILTIN_ATOMS.len() as u32 + 1;
pub(crate) const FIRST_SYMBOL_ATOM: u32 = 228;
const BUILTIN_LOOKUP_SIZE: usize = 512;
const BUILTIN_LOOKUP: [u16; BUILTIN_LOOKUP_SIZE] = builtin_lookup();
const FNV_OFFSET: u32 = 2166136261;

/// The most units in a built-in atom's name.
const LONGEST_BUILTIN: usize = {
    let mut longest = 0;
    let mut i = 0;
    while i < BUILTIN_ATOMS.len() {
        if BUILTIN_ATOMS[i].len() > longest {
            longest = BUILTIN_ATOMS[i].len();
        }
        i += 1;
    }
    longest
};

/// A string's content hash for the atom table, fed a unit or a piece at a
/// time. Where the pieces break doesn't change it.
pub(crate) struct ContentHasher {
    hasher: std::hash::DefaultHasher,
    run: [u8; 128],
    filled: usize,
}

impl ContentHasher {
    fn unit(&mut self, unit: u16) {
        self.run[self.filled..self.filled + 2].copy_from_slice(&unit.to_ne_bytes());
        self.filled += 2;
        if self.filled == self.run.len() {
            self.hasher.write(&self.run);
            self.filled = 0;
        }
    }

    pub(crate) fn chunk(&mut self, chunk: Chunk<'_>) {
        match chunk {
            Chunk::Latin1(bytes) => bytes.iter().for_each(|&byte| self.unit(u16::from(byte))),
            Chunk::Utf16(units) => units.iter().for_each(|&unit| self.unit(unit)),
        }
    }

    pub(crate) fn finish(mut self) -> u64 {
        self.hasher.write(&self.run[..self.filled]);
        self.hasher.finish()
    }
}

const fn hash_unit(hash: u32, unit: u16) -> u32 {
    (hash ^ unit as u32).wrapping_mul(16777619)
}

const fn builtin_slot(hash: u32) -> usize {
    hash as usize & (BUILTIN_LOOKUP_SIZE - 1)
}

const fn builtin_lookup() -> [u16; BUILTIN_LOOKUP_SIZE] {
    let mut lookup = [0; BUILTIN_LOOKUP_SIZE];
    let mut i = 0;
    while i < FIRST_SYMBOL_ATOM as usize - 1 {
        let bytes = BUILTIN_ATOMS[i].as_bytes();
        let mut hash = FNV_OFFSET;
        let mut j = 0;
        while j < bytes.len() {
            assert!(bytes[j].is_ascii());
            hash = hash_unit(hash, bytes[j] as u16);
            j += 1;
        }
        let mut slot = builtin_slot(hash);
        while lookup[slot] != 0 {
            slot = builtin_slot(slot as u32 + 1);
        }
        lookup[slot] = i as u16 + 1;
        i += 1;
    }
    lookup
}

fn lookup_builtin(hash: u32, mut matches: impl FnMut(&str) -> bool) -> Option<PropKey> {
    let mut slot = builtin_slot(hash);
    loop {
        let atom = Atom(u32::from(BUILTIN_LOOKUP[slot]));
        if matches(AtomTable::builtin(atom)?) {
            return Some(PropKey::atom(atom));
        }
        slot = builtin_slot(slot as u32 + 1);
    }
}

#[derive(Clone, Copy)]
struct DynamicAtom {
    id: StrId,
    hash: u64,
    /// `LIVE` while the string lives. A dead or free number links to the next one in its list.
    next: u32,
}

/// The `next` of a number in use, in the atom and symbol tables.
pub(crate) const LIVE: u32 = u32::MAX;
/// The `next` of the last number in a list, and an empty list's head.
pub(crate) const END: u32 = u32::MAX - 1;

/// The first number past the dynamic atoms, which tests lower.
fn atom_limit() -> u32 {
    #[cfg(test)]
    return test_limits::ATOMS.get();
    #[cfg(not(test))]
    INLINE_INDEX_LIMIT
}

/// How many dead numbers wait before the collector empties the caches that may name them and
/// they come back. At least as many as live ones, so their entries at most double the table.
pub(crate) fn dead_numbers_to_release(live: usize) -> usize {
    #[cfg(test)]
    let floor = test_limits::DEAD_FLOOR.get();
    #[cfg(not(test))]
    let floor = 4096;
    live.max(floor)
}

/// Tests lower the number limits on their own thread to reach them quickly.
#[cfg(test)]
pub(crate) mod test_limits {
    use std::cell::Cell;

    thread_local! {
        pub(crate) static ATOMS: Cell<u32> = const { Cell::new(super::INLINE_INDEX_LIMIT) };
        pub(crate) static SYMBOLS: Cell<u32> = const { Cell::new(super::INLINE_INDEX_LIMIT) };
        pub(crate) static DEAD_FLOOR: Cell<usize> = const { Cell::new(4096) };
    }

    /// Sets the limits on this thread until dropped.
    pub(crate) struct NumberLimits([u32; 2], usize);

    impl NumberLimits {
        pub(crate) fn set(atoms: u32, symbols: u32, dead_floor: usize) -> Self {
            Self(
                [ATOMS.replace(atoms), SYMBOLS.replace(symbols)],
                DEAD_FLOOR.replace(dead_floor),
            )
        }
    }

    impl Drop for NumberLimits {
        fn drop(&mut self) {
            ATOMS.set(self.0[0]);
            SYMBOLS.set(self.0[1]);
            DEAD_FLOOR.set(self.1);
        }
    }
}

pub struct AtomTable {
    /// Each dynamic atom's entry, at its number less `FIRST_DYNAMIC_ATOM`.
    dynamic: TrackedVec<DynamicAtom>,
    by_content: HashIndex,
    seed: RandomState,
    live: usize,
    /// Numbers a new atom may take.
    free: u32,
    /// Numbers whose strings died. A cache that doesn't trace its keys may still name them, so
    /// they wait until the collector empties those caches.
    dead: u32,
    dead_count: usize,
    ascii_strings: [Option<StrId>; 129],
}

impl Default for AtomTable {
    fn default() -> Self {
        Self {
            dynamic: TrackedVec::new(),
            by_content: HashIndex::default(),
            seed: RandomState::new(),
            live: 0,
            free: END,
            dead: END,
            dead_count: 0,
            ascii_strings: [None; 129],
        }
    }
}

/// The hash of the units' bytes, fed to the hasher in runs. It equals
/// feeding them one unit at a time.
pub(crate) fn content_hash(seed: &RandomState, units: impl Iterator<Item = u16>) -> u64 {
    let mut hasher = seed.build_hasher();
    let mut run = [0u8; 128];
    let mut filled = 0;
    for unit in units {
        run[filled..filled + 2].copy_from_slice(&unit.to_ne_bytes());
        filled += 2;
        if filled == run.len() {
            hasher.write(&run);
            filled = 0;
        }
    }
    hasher.write(&run[..filled]);
    hasher.finish()
}

impl AtomTable {
    pub(crate) fn ascii_string(&self, slot: usize) -> Option<StrId> {
        self.ascii_strings[slot]
    }

    pub(crate) fn cache_ascii_string(&mut self, slot: usize, id: StrId) {
        self.ascii_strings[slot] = Some(id);
    }

    pub fn builtin(atom: Atom) -> Option<&'static str> {
        BUILTIN_ATOMS.get(atom.0.checked_sub(1)? as usize).copied()
    }

    pub fn builtin_key(text: &str) -> Option<PropKey> {
        if !text.is_ascii() {
            return None;
        }
        let hash = text.bytes().map(u16::from).fold(FNV_OFFSET, hash_unit);
        lookup_builtin(hash, |name| name == text)
    }

    pub fn dynamic_string(&self, atom: Atom) -> Option<StrId> {
        let entry = self
            .dynamic
            .get(atom.0.checked_sub(FIRST_DYNAMIC_ATOM)? as usize)?;
        (entry.next == LIVE).then_some(entry.id)
    }

    fn atom_at(row: usize) -> PropKey {
        PropKey::atom(Atom(FIRST_DYNAMIC_ATOM + row as u32))
    }

    fn content_hash(&self, units: impl Iterator<Item = u16>) -> u64 {
        content_hash(&self.seed, units)
    }

    /// A hasher of a string's content, fed a piece at a time, that gives
    /// what [`Self::find`] and [`Self::insert`] compute.
    pub(crate) fn content_hasher(&self) -> ContentHasher {
        ContentHasher {
            hasher: self.seed.build_hasher(),
            run: [0; 128],
            filled: 0,
        }
    }

    /// The content hash of string `id`, read a piece at a time.
    pub(crate) fn string_hash(&self, strings: &Arena<JsString>, id: StrId) -> u64 {
        let mut hasher = self.content_hasher();
        StringChunks::new(strings, id).for_each(|chunk| hasher.chunk(chunk));
        hasher.finish()
    }

    pub(crate) fn find_str(&self, strings: &Arena<JsString>, text: &str) -> Option<PropKey> {
        let units = || text.encode_utf16();
        if let Some(key) =
            Self::builtin_key(text).or_else(|| parse_index(units()).and_then(PropKey::index))
        {
            return Some(key);
        }
        let ascii = text.is_ascii();
        let len = units().count();
        let hash = self.content_hash(units());
        let row = self.by_content.find(hash, |row| {
            let id = self.dynamic[row].id;
            let s = strings.get(id).unwrap();
            if s.len() as usize != len {
                return false;
            }
            if ascii && let Some(bytes) = s.as_latin1() {
                return bytes == text.as_bytes();
            }
            units().eq(StringUnits::new(strings, id))
        })?;
        Some(Self::atom_at(row))
    }

    pub(crate) fn find(&self, strings: &Arena<JsString>, id: StrId) -> Option<PropKey> {
        self.find_hashed(strings, id, None)
    }

    /// Finds string `id`'s key as [`Self::find`] does, given its content
    /// hash when the caller has it. A string longer than any built-in name
    /// is read only to hash it, when no hash is given, and to compare it
    /// with a key of the same hash.
    pub(crate) fn find_hashed(
        &self,
        strings: &Arena<JsString>,
        id: StrId,
        content: Option<u64>,
    ) -> Option<PropKey> {
        let string = strings.get(id).unwrap();
        if string.len() as usize > LONGEST_BUILTIN {
            // Index keys are ten digits at most, so a long key is a name.
            let hash = content.unwrap_or_else(|| self.string_hash(strings, id));
            let row = self.by_content.find(hash, |row| {
                let other = self.dynamic[row].id;
                strings_equal(strings, id, other)
            })?;
            return Some(Self::atom_at(row));
        }
        if let Some(bytes) = string.as_latin1() {
            if !bytes.is_empty()
                && bytes[0].is_ascii_digit()
                && let Some(index) =
                    parse_index(bytes.iter().map(|&b| u16::from(b))).and_then(PropKey::index)
            {
                return Some(index);
            }
            let hash = bytes
                .iter()
                .fold(FNV_OFFSET, |acc, &b| hash_unit(acc, u16::from(b)));
            if let Some(key) = lookup_builtin(hash, |name| name.as_bytes() == bytes) {
                return Some(key);
            }
            let hash = self.content_hash(bytes.iter().map(|&b| u16::from(b)));
            let row = self.by_content.find(hash, |row| {
                let other = self.dynamic[row].id;
                other == id || {
                    let s = strings.get(other).unwrap();
                    s.as_latin1().map_or_else(
                        || {
                            s.len() as usize == bytes.len()
                                && bytes
                                    .iter()
                                    .copied()
                                    .map(u16::from)
                                    .eq(StringUnits::new(strings, other))
                        },
                        |other| other == bytes,
                    )
                }
            })?;
            return Some(Self::atom_at(row));
        }
        let units = || StringUnits::new(strings, id);
        if let Some(index) = parse_index(units()).and_then(PropKey::index) {
            return Some(index);
        }
        let len = strings.get(id).unwrap().len();
        let hash = units().fold(FNV_OFFSET, hash_unit);
        if let Some(key) = lookup_builtin(hash, |name| {
            name.len() == len as usize && units().eq(name.encode_utf16())
        }) {
            return Some(key);
        }
        let hash = self.content_hash(units());
        let row = self.by_content.find(hash, |row| {
            let other = self.dynamic[row].id;
            other == id
                || (strings.get(other).unwrap().len() == len
                    && units().eq(StringUnits::new(strings, other)))
        })?;
        Some(Self::atom_at(row))
    }

    pub(crate) fn insert(
        &mut self,
        ledger: &HeapLedger,
        strings: &Arena<JsString>,
        id: StrId,
    ) -> AllocResult<PropKey> {
        self.insert_hashed(ledger, strings, id, None)
    }

    /// Adds string `id`'s key as [`Self::insert`] does, given its
    /// content hash when the caller has it.
    pub(crate) fn insert_hashed(
        &mut self,
        ledger: &HeapLedger,
        strings: &Arena<JsString>,
        id: StrId,
        content: Option<u64>,
    ) -> AllocResult<PropKey> {
        let hash = content.unwrap_or_else(|| self.string_hash(strings, id));
        let row = if self.free == END {
            if FIRST_DYNAMIC_ATOM as usize + self.dynamic.len() >= atom_limit() as usize {
                return Err(AllocError::Limit);
            }
            self.dynamic.try_reserve(ledger, 1)?;
            self.dynamic.len()
        } else {
            self.free as usize
        };
        self.by_content.reserve(ledger)?;
        self.by_content.insert(hash, row);
        let entry = DynamicAtom {
            id,
            hash,
            next: LIVE,
        };
        if row == self.dynamic.len() {
            self.dynamic.push_reserved(entry);
        } else {
            self.free = self.dynamic[row].next;
            self.dynamic[row] = entry;
        }
        self.live += 1;
        Ok(Self::atom_at(row))
    }

    /// Whether enough numbers died that the collector should empty the caches that may name them
    /// and call [`AtomTable::release_dead`], or a new atom needs one because no other is left.
    pub(crate) fn has_dead_to_release(&self) -> bool {
        let full = self.free == END
            && FIRST_DYNAMIC_ATOM as usize + self.dynamic.len() >= atom_limit() as usize;
        self.dead_count > dead_numbers_to_release(self.live) || (full && self.dead_count != 0)
    }

    /// Lets new atoms take the numbers whose strings died, once no cache names them.
    pub(crate) fn release_dead(&mut self) {
        while self.dead != END {
            let row = self.dead;
            let entry = &mut self.dynamic[row as usize];
            self.dead = entry.next;
            entry.next = self.free;
            self.free = row;
        }
        self.dead_count = 0;
    }

    pub(crate) fn prune(&mut self, strings: &Arena<JsString>) {
        for entry in &mut self.ascii_strings {
            if entry.is_some_and(|id| !strings.is_marked(id)) {
                *entry = None;
            }
        }
        for row in 0..self.dynamic.len() {
            let entry = &mut self.dynamic[row];
            if entry.next == LIVE && !strings.is_marked(entry.id) {
                self.by_content.remove(entry.hash, |other| other == row);
                entry.next = self.dead;
                self.dead = row as u32;
                self.dead_count += 1;
                self.live -= 1;
            }
        }
    }

    pub fn array_index(&self, strings: &Arena<JsString>, key: PropKey) -> Option<u32> {
        match key.decode() {
            KeyKind::Index(index) => Some(index),
            KeyKind::String(atom) => {
                let id = self.dynamic_string(atom)?;
                parse_index(StringUnits::new(strings, id))
            }
            KeyKind::Symbol(_) => None,
        }
    }

    /// Whether `key` is a canonical numeric string, and if so the integer
    /// index it names. Typed arrays answer these keys themselves. The outer
    /// `None` is any other key. The inner `None` is a numeric key that names
    /// no integer index, such as `"-0"`, `"NaN"` or `"1.5"`.
    pub fn canonical_numeric(
        &self,
        strings: &Arena<JsString>,
        key: PropKey,
    ) -> Option<Option<usize>> {
        let atom = match key.decode() {
            KeyKind::Index(index) => return Some(Some(index as usize)),
            KeyKind::Symbol(_) => return None,
            KeyKind::String(atom) => atom,
        };
        // Every canonical numeric string starts with a digit, `-`, `I` or `N`,
        // so the first unit settles most names.
        let numeric_start = |unit: u16| matches!(unit, 0x2d | 0x30..=0x39 | 0x49 | 0x4e);
        let mut buffer = [0; 32];
        let text = if let Some(text) = Self::builtin(atom) {
            if !text
                .as_bytes()
                .first()
                .is_some_and(|&byte| numeric_start(byte.into()))
            {
                return None;
            }
            text
        } else {
            let id = self.dynamic_string(atom)?;
            if !JsString::unit_at(strings, id, 0).is_some_and(numeric_start) {
                return None;
            }
            let len = strings.get(id)?.len() as usize;
            if len > buffer.len() {
                return None;
            }
            for (out, unit) in buffer.iter_mut().zip(StringUnits::new(strings, id)) {
                *out = u8::try_from(unit).ok()?;
            }
            std::str::from_utf8(&buffer[..len]).ok()?
        };
        if matches!(text, "-0" | "NaN" | "Infinity" | "-Infinity") {
            return Some(None);
        }
        if !text
            .as_bytes()
            .first()
            .is_some_and(|ch| matches!(ch, b'-' | b'0'..=b'9'))
        {
            return None;
        }
        let (number, end) = sandbolt_dtoa::atod(text, 10, Default::default());
        if end != text.len() || sandbolt_dtoa::dtoa(number, 10, 0, Default::default()) != text {
            return None;
        }
        Some(
            (number >= 0.0 && number.fract() == 0.0 && number < usize::MAX as f64)
                .then_some(number as usize),
        )
    }
}

pub fn parse_index(mut units: impl Iterator<Item = u16>) -> Option<u32> {
    let first = units.next()?.checked_sub(48)?;
    if first == 0 {
        return units.next().is_none().then_some(0);
    }
    if first > 9 {
        return None;
    }
    let mut value = u32::from(first);
    for unit in units {
        let digit = unit.checked_sub(48)?;
        if digit > 9 {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(digit))?;
    }
    (value != u32::MAX).then_some(value)
}

// Ordered as in QuickJS-ng's quickjs-atom.h.
pub const BUILTIN_ATOMS: [&str; 243] = [
    "null",
    "false",
    "true",
    "if",
    "else",
    "return",
    "var",
    "this",
    "delete",
    "void",
    "typeof",
    "new",
    "in",
    "instanceof",
    "do",
    "while",
    "for",
    "break",
    "continue",
    "switch",
    "case",
    "default",
    "throw",
    "try",
    "catch",
    "finally",
    "function",
    "debugger",
    "with",
    "class",
    "const",
    "enum",
    "export",
    "extends",
    "import",
    "super",
    "using",
    "implements",
    "interface",
    "let",
    "package",
    "private",
    "protected",
    "public",
    "static",
    "yield",
    "await",
    "",
    "keys",
    "size",
    "length",
    "message",
    "cause",
    "errors",
    "error",
    "suppressed",
    "stack",
    "name",
    "toString",
    "toLocaleString",
    "valueOf",
    "eval",
    "prototype",
    "constructor",
    "configurable",
    "writable",
    "enumerable",
    "value",
    "get",
    "set",
    "of",
    "__proto__",
    "undefined",
    "number",
    "boolean",
    "string",
    "object",
    "symbol",
    "integer",
    "unknown",
    "arguments",
    "callee",
    "caller",
    "<eval>",
    "<ret>",
    "<var>",
    "<arg_var>",
    "<with>",
    "<using_dispose>",
    "use",
    "dispose",
    "disposeAsync",
    "lastIndex",
    "target",
    "index",
    "input",
    "defineProperties",
    "apply",
    "join",
    "concat",
    "split",
    "construct",
    "getPrototypeOf",
    "setPrototypeOf",
    "isExtensible",
    "preventExtensions",
    "has",
    "deleteProperty",
    "defineProperty",
    "getOwnPropertyDescriptor",
    "ownKeys",
    "add",
    "done",
    "next",
    "values",
    "source",
    "flags",
    "global",
    "unicode",
    "raw",
    "rawJSON",
    "new.target",
    "this.active_func",
    "<home_object>",
    "<computed_field>",
    "<static_computed_field>",
    "<class_fields_init>",
    "<brand>",
    "#constructor",
    "as",
    "from",
    "fromAsync",
    "meta",
    "*default*",
    "*",
    "Module",
    "then",
    "resolve",
    "reject",
    "promise",
    "proxy",
    "revoke",
    "async",
    "exec",
    "groups",
    "indices",
    "status",
    "reason",
    "globalThis",
    "bigint",
    "not-equal",
    "timed-out",
    "ok",
    "toJSON",
    "maxByteLength",
    "zip",
    "zipKeyed",
    "Object",
    "Array",
    "Error",
    "Number",
    "String",
    "Boolean",
    "Symbol",
    "Arguments",
    "Math",
    "JSON",
    "Date",
    "Function",
    "GeneratorFunction",
    "ForInIterator",
    "RegExp",
    "ArrayBuffer",
    "SharedArrayBuffer",
    "Uint8ClampedArray",
    "Int8Array",
    "Uint8Array",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "BigInt64Array",
    "BigUint64Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "DataView",
    "BigInt",
    "WeakRef",
    "FinalizationRegistry",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Iterator",
    "Iterator Concat",
    "Iterator Helper",
    "Iterator Wrap",
    "Map Iterator",
    "Set Iterator",
    "Array Iterator",
    "String Iterator",
    "RegExp String Iterator",
    "Generator",
    "Proxy",
    "Promise",
    "PromiseResolveFunction",
    "PromiseRejectFunction",
    "AsyncFunction",
    "AsyncFunctionResolve",
    "AsyncFunctionReject",
    "AsyncGeneratorFunction",
    "AsyncGenerator",
    "EvalError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "TypeError",
    "URIError",
    "InternalError",
    "DOMException",
    "CallSite",
    "DisposableStack",
    "AsyncDisposableStack",
    "SuppressedError",
    "Temporal",
    "ShadowRealm",
    "<brand>",
    "Symbol.toPrimitive",
    "Symbol.iterator",
    "Symbol.match",
    "Symbol.matchAll",
    "Symbol.replace",
    "Symbol.search",
    "Symbol.split",
    "Symbol.toStringTag",
    "Symbol.isConcatSpreadable",
    "Symbol.hasInstance",
    "Symbol.species",
    "Symbol.unscopables",
    "Symbol.asyncIterator",
    "Symbol.dispose",
    "Symbol.asyncDispose",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::HeapBudget;

    #[test]
    fn a_content_hash_fed_in_runs_equals_one_fed_unit_by_unit() {
        let table = AtomTable::default();
        for len in [0, 1, 2, 63, 64, 65, 128, 200] {
            let units: Vec<u16> = (0..len).map(|i| (i * 7919 % 65_536) as u16).collect();
            let mut hasher = table.seed.build_hasher();
            for &unit in &units {
                hasher.write_u16(unit);
            }
            assert_eq!(
                table.content_hash(units.iter().copied()),
                hasher.finish(),
                "{len}"
            );
        }
    }

    #[test]
    fn atom_ids_and_indices() {
        for (id, name) in [
            (Atom::LENGTH, "length"),
            (Atom::MESSAGE, "message"),
            (Atom::NAME, "name"),
            (Atom::TO_STRING, "toString"),
            (Atom::VALUE_OF, "valueOf"),
            (Atom::PROTOTYPE, "prototype"),
        ] {
            assert_eq!(AtomTable::builtin(id), Some(name));
        }
        assert_eq!(AtomTable::builtin(Atom::PRIVATE_BRAND), Some("<brand>"));
        assert_eq!(
            AtomTable::builtin(Atom(FIRST_SYMBOL_ATOM - 2)),
            Some("Temporal")
        );
        assert_eq!(
            AtomTable::builtin(Atom(FIRST_SYMBOL_ATOM - 1)),
            Some("ShadowRealm")
        );
        assert_eq!(FIRST_DYNAMIC_ATOM, 244);
        assert_eq!(parse_index("4294967294".encode_utf16()), Some(u32::MAX - 1));
        assert_eq!(parse_index("4294967295".encode_utf16()), None);
        assert_eq!(parse_index("00".encode_utf16()), None);
        assert_eq!(size_of::<PropKey>(), 4);
    }

    #[test]
    fn finds_builtin_atoms_by_text_and_code_units() {
        let ledger = HeapBudget::new(HeapLedger::new(64 * 1024, 0).unwrap());
        let atoms = AtomTable::default();
        let mut strings = Arena::new();
        for (i, name) in BUILTIN_ATOMS[..FIRST_SYMBOL_ATOM as usize - 1]
            .iter()
            .enumerate()
        {
            let key = PropKey::atom(Atom(i as u32 + 1));
            let id = strings
                .insert(&ledger, JsString::from_str(&ledger, name).unwrap())
                .unwrap();
            assert_eq!(AtomTable::builtin_key(name), Some(key));
            assert_eq!(atoms.find(&strings, id), Some(key));
        }
        assert_eq!(AtomTable::builtin_key("Symbol.iterator"), None);
    }

    #[test]
    fn reuses_dynamic_atoms_by_content_and_prunes_dead_rows() {
        let ledger = HeapBudget::new(HeapLedger::new(8192, 0).unwrap());
        let mut atoms = AtomTable::default();
        let mut strings = Arena::new();
        let mut flat = |text| {
            strings
                .insert(&ledger, JsString::from_str(&ledger, text).unwrap())
                .unwrap()
        };
        let dead = flat("discard");
        let left = flat("α");
        let right = flat("😀");
        let live = flat("α😀");
        let old = atoms.insert(&ledger, &strings, dead).unwrap();
        let kept = atoms.insert(&ledger, &strings, live).unwrap();
        let rope = strings
            .insert(
                &ledger,
                JsString::Rope {
                    left,
                    right,
                    len: 3,
                    depth: 1,
                    is_wide: true,
                },
            )
            .unwrap();
        assert_eq!(atoms.find(&strings, rope), Some(kept));
        assert_eq!(atoms.find_str(&strings, "α😀"), Some(kept));
        assert_eq!(atoms.find_str(&strings, "discard"), Some(old));
        assert_eq!(atoms.find_str(&strings, "123"), PropKey::index(123));
        strings.mark(live);
        atoms.prune(&strings);
        assert_eq!(atoms.find(&strings, rope), Some(kept));
        assert_eq!(atoms.find(&strings, dead), None);
        let KeyKind::String(old_atom) = old.decode() else {
            unreachable!()
        };
        let KeyKind::String(kept_atom) = kept.decode() else {
            unreachable!()
        };
        assert_eq!(atoms.dynamic_string(old_atom), None);
        assert_eq!(atoms.dynamic_string(kept_atom), Some(live));
        assert_ne!(atoms.insert(&ledger, &strings, dead).unwrap(), old);
    }

    #[test]
    fn a_dead_atom_number_comes_back_at_the_limit_however_few_died() {
        let _limits = test_limits::NumberLimits::set(FIRST_DYNAMIC_ATOM + 3, INLINE_INDEX_LIMIT, 1);
        let ledger = HeapBudget::new(HeapLedger::new(8192, 0).unwrap());
        let mut atoms = AtomTable::default();
        let mut strings = Arena::new();
        let [a, b, c, d] = ["a_", "b_", "c_", "d_"].map(|name| {
            strings
                .insert(&ledger, JsString::from_str(&ledger, name).unwrap())
                .unwrap()
        });
        for id in [a, b, c] {
            atoms.insert(&ledger, &strings, id).unwrap();
        }
        assert_eq!(atoms.insert(&ledger, &strings, d), Err(AllocError::Limit));
        strings.mark(a);
        strings.mark(c);
        strings.mark(d);
        atoms.prune(&strings);
        // One dead number against two live ones is under the batch, but the table is full.
        assert!(atoms.has_dead_to_release());
        atoms.release_dead();
        assert!(atoms.insert(&ledger, &strings, d).is_ok());
    }

    #[test]
    fn a_dead_atom_number_waits_for_release_before_a_new_atom_takes_it() {
        let _limits = test_limits::NumberLimits::set(INLINE_INDEX_LIMIT, INLINE_INDEX_LIMIT, 1);
        let ledger = HeapBudget::new(HeapLedger::new(8192, 0).unwrap());
        let mut atoms = AtomTable::default();
        let mut strings = Arena::new();
        let mut flat = |text| {
            strings
                .insert(&ledger, JsString::from_str(&ledger, text).unwrap())
                .unwrap()
        };
        let names = ["first", "second", "third"].map(&mut flat);
        let later = flat("later");
        let reused = flat("reused");
        let keys = names.map(|id| atoms.insert(&ledger, &strings, id).unwrap());
        strings.mark(later);
        strings.mark(reused);
        atoms.prune(&strings);
        assert!(atoms.has_dead_to_release());
        // A number whose string died stays out of use until released.
        let fresh = atoms.insert(&ledger, &strings, later).unwrap();
        assert!(!keys.contains(&fresh));
        atoms.release_dead();
        assert!(!atoms.has_dead_to_release());
        let again = atoms.insert(&ledger, &strings, reused).unwrap();
        assert!(keys.contains(&again));
        let KeyKind::String(atom) = again.decode() else {
            unreachable!()
        };
        assert_eq!(atoms.dynamic_string(atom), Some(reused));
        assert_eq!(atoms.find(&strings, reused), Some(again));
    }
}
