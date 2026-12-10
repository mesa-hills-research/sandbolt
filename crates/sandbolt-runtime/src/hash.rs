//! The keyed hashes of the heap's tables. Each table that holds keys a
//! script chooses draws its own seed from the heap's hash seed, through
//! [`crate::ledger::HeapLedger::table_seed`], so a script can't pick keys
//! that collide in it without knowing the seed.

use crate::string::Chunk;

/// The seed of a heap whose host sets none. Native targets draw it from the
/// operating system's randomness, through the keys `RandomState` takes from
/// it. wasm32-unknown-unknown has no randomness to draw from, so a fixed
/// seed stands in there, and hashing is predictable unless the host seeds it.
pub(crate) fn default_seed() -> u64 {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    return 0x2545_f491_4f6c_dd1d;
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        use std::hash::BuildHasher;
        std::collections::hash_map::RandomState::new().hash_one(0u64)
    }
}

pub(crate) use sandbolt_syntax::hash::mix64;

/// A keyed hash of 32-bit keys into a linear-probing table whose length is
/// a power of two, for keys that are often runs of small integers, as an
/// object's index keys are.
///
/// A key's bucket joins two parts with XOR. The key's bits below the
/// table's length go through a permutation of that range under the seed,
/// so keys that differ only there never share a bucket, and keys 0 to n - 1
/// take n buckets with no collision. The rest of the key, which block of
/// the table's length it falls in, goes through [`mix64`] with the seed, so
/// keys of different blocks share a bucket only by chance, about once in
/// the table's length, whatever keys a script picks. Every bit of the key
/// and of the seed moves about half of the bucket's.
///
/// Like `mix64` alone, this is a heuristic random function, not a family
/// with a proven bound. A provably universal family such as multiply-shift
/// isn't enough here: linear probing needs 5-independence for a constant
/// expected search, and multiply-shift fails badly on runs of keys
/// (Pătrașcu and Thorup, "On the k-independence required by linear probing
/// and minwise independence", ICALP 2010).
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockHash {
    seed: u64,
    multiplier: u64,
}

impl BlockHash {
    pub(crate) fn new(seed: u64) -> Self {
        Self {
            seed,
            multiplier: mix64(seed ^ 0x5851_f42d_4c95_7f2d) | 1,
        }
    }

    /// The bucket of `key` in a table of `len` buckets.
    #[inline]
    pub(crate) fn bucket(self, key: u32, len: usize) -> usize {
        debug_assert!(len.is_power_of_two());
        let key = u64::from(key);
        let bits = len.trailing_zeros();
        let block = key >> bits;
        (self.permute(key, bits) ^ mix64(block ^ self.seed)) as usize & (len - 1)
    }

    /// A permutation of the values below 2^`bits`, applied to the low
    /// `bits` bits of `key`. It is splitmix64's finalizer worked in that
    /// many bits, with shifts by half of them, the seed XORed in first and
    /// its first multiplier drawn from the seed. Each step takes each value
    /// below 2^`bits` once.
    #[inline]
    fn permute(self, key: u64, bits: u32) -> u64 {
        let mask = (1 << bits) - 1;
        let shift = bits.div_ceil(2);
        let y = (key ^ self.seed) & mask;
        let y = (y ^ (y >> shift)).wrapping_mul(self.multiplier) & mask;
        let y = (y ^ (y >> shift)).wrapping_mul(0x94d0_49bb_1331_11eb) & mask;
        y ^ (y >> shift)
    }
}

/// The hash of a string's code units under a seed, fed a run of units at a
/// time. It packs four units into each word it mixes in. Where the runs
/// break doesn't change it, and Latin-1 and UTF-16 runs of the same units
/// hash alike.
pub(crate) struct UnitHash {
    state: u64,
    packed: u64,
    shift: u32,
    /// The length in the top 16 bits, which the last word's units never
    /// reach, so no difference in the units can cancel a difference in
    /// length whatever the seed. Lengths that differ by 65,536 or more
    /// differ in how many words they mix.
    length: u64,
}

impl UnitHash {
    /// Starts the hash of a string of `len` units.
    #[inline]
    pub(crate) fn new(seed: u64, len: u32) -> Self {
        Self {
            state: seed ^ 0x9e37_79b9_7f4a_7c15,
            packed: 0,
            shift: 0,
            length: u64::from(len) << 48,
        }
    }

    #[inline]
    pub(crate) fn chunk(&mut self, chunk: Chunk<'_>) {
        match chunk {
            Chunk::Latin1(bytes) => self.run(bytes, u64::from),
            Chunk::Utf16(units) => self.run(units, u64::from),
        }
    }

    pub(crate) fn units(&mut self, units: impl Iterator<Item = u16>) {
        units.for_each(|unit| self.push(u64::from(unit)));
    }

    #[inline]
    fn run<T: Copy>(&mut self, mut units: &[T], word: impl Fn(T) -> u64) {
        while self.shift != 0
            && let [first, rest @ ..] = units
        {
            self.push(word(*first));
            units = rest;
        }
        let (chunks, tail) = units.as_chunks::<4>();
        for &[a, b, c, d] in chunks {
            let packed = word(a) | (word(b) << 16) | (word(c) << 32) | (word(d) << 48);
            self.state = mix64(self.state ^ packed);
        }
        for &unit in tail {
            self.push(word(unit));
        }
    }

    #[inline]
    fn push(&mut self, unit: u64) {
        self.packed |= unit << self.shift;
        self.shift += 16;
        if self.shift == 64 {
            self.state = mix64(self.state ^ self.packed);
            self.packed = 0;
            self.shift = 0;
        }
    }

    #[inline]
    pub(crate) fn finish(self) -> u64 {
        mix64(self.state ^ self.packed ^ self.length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineLimits;
    use crate::api::{EvalOptions, JsEngine};
    use crate::ledger::HeapLedger;
    use crate::object::ObjectData;

    /// The bucket layouts of the engine's seeded tables, in a fixed order.
    fn layouts(engine: &JsEngine) -> Vec<Vec<u32>> {
        let heap = engine.runtime().heap();
        let shapes = heap.shapes.iter();
        let mut layouts: Vec<_> = shapes
            .filter_map(|(_, shape)| shape.lookup_buckets())
            .collect();
        layouts.push(heap.atoms.layout());
        layouts.push(heap.symbol_registry.layout());
        for (_, object) in heap.objects.iter() {
            match &object.data {
                ObjectData::Map(data) => layouts.push(data.entries.layout()),
                ObjectData::Set(data) => layouts.push(data.entries.layout()),
                _ => (),
            }
        }
        layouts
    }

    const SCRIPT: &str = "globalThis.o = {}; for (let i = 0; i < 100; i++) o['k' + i] = i; \
                          globalThis.m = new Map(); for (let i = 0; i < 100; i++) m.set('k' + i, i); \
                          globalThis.s = new Set(); for (let i = 0; i < 100; i++) s.add(i + 0.5); \
                          globalThis.y = []; for (let i = 0; i < 100; i++) y.push(Symbol.for('s' + i));";

    fn engine(seed: Option<u64>) -> JsEngine {
        JsEngine::with_clock(EngineLimits::default(), None, seed).unwrap()
    }

    fn eval(engine: &mut JsEngine, source: &str) {
        engine.eval(source, EvalOptions::default()).unwrap();
    }

    /// The seed and the layouts of a new engine that ran [`SCRIPT`].
    fn run(seed: Option<u64>) -> (u64, Vec<Vec<u32>>) {
        let mut engine = engine(seed);
        eval(&mut engine, SCRIPT);
        (engine.hash_seed(), layouts(&engine))
    }

    #[test]
    fn a_hash_seed_gives_the_same_layouts_and_another_seed_others() {
        let (seed, first) = run(Some(7));
        assert_eq!(seed, 7);
        assert!(first.len() > 10, "{}", first.len());
        assert_eq!(run(Some(7)).1, first);
        assert_ne!(run(Some(8)).1, first);
    }

    #[test]
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    fn engines_without_a_hash_seed_draw_their_own() {
        let (a, first) = run(None);
        let (b, second) = run(None);
        assert_ne!(a, b);
        assert_ne!(first, second);
    }

    #[test]
    fn work_in_one_engine_leaves_anothers_layouts_alone() {
        let (_, alone) = run(Some(7));
        let mut quiet = engine(Some(7));
        let mut busy = engine(Some(9));
        let churn = "for (let i = 0; i < 300; i++) { const o = {}; \
                     for (let j = 0; j < 20; j++) o['p' + i + '_' + j] = j; }";
        eval(&mut busy, churn);
        eval(&mut quiet, SCRIPT);
        eval(&mut busy, churn);
        assert_eq!(layouts(&quiet), alone);
    }

    #[test]
    fn for_in_over_keys_picked_against_the_unseeded_hash_stays_fast() {
        use crate::payloads::INDEX_PROBES;
        // for-in's index of the keys it has seen hashed a key as its bits
        // folded once, which sent these keys to one bucket of every table up
        // to 65,536 buckets.
        let keys: Vec<String> = (1..=2000u32).map(|j| ((j << 16) | j).to_string()).collect();
        let script = format!(
            "const o = {{}}; for (const k of [{}]) o[k] = 1; \
             let n = 0; for (const k in o) n++; if (n !== 2000) throw n;",
            keys.join(",")
        );
        let mut engine = engine(Some(1));
        INDEX_PROBES.with(|probes| probes.set(0));
        eval(&mut engine, &script);
        let probes = INDEX_PROBES.with(std::cell::Cell::get);
        assert!(probes < 10 * keys.len(), "{probes}");
    }

    #[test]
    fn compiles_in_an_engine_hash_under_seeds_from_its_hash_seed() {
        let seeds = |seed| {
            let engine = engine(Some(seed));
            let options = EvalOptions::default();
            [0; 3].map(|_| crate::api::parse_options(engine.runtime(), &options).hash_seed)
        };
        let first = seeds(7);
        assert_eq!(seeds(7), first);
        assert_ne!(seeds(8), first);
        assert!(first[0].is_some() && first[0] != first[1] && first[1] != first[2]);
    }

    #[test]
    fn heaps_sharing_a_ledger_draw_different_table_seeds() {
        let ledger = HeapLedger::new(64 << 20, 4096).unwrap();
        let limits = EngineLimits::default();
        let a = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
        let b = JsEngine::new_with_ledger(limits, ledger).unwrap();
        assert_eq!(a.hash_seed(), b.hash_seed());
        let (a, b) = (layouts(&a), layouts(&b));
        assert_eq!(a.len(), b.len());
        // Tables of a few keys can match by chance, and empty ones always do.
        let full = |layout: &Vec<u32>| layout.iter().filter(|&&row| row != 0).count() > 8;
        let pairs: Vec<_> = a.iter().zip(&b).filter(|(a, _)| full(a)).collect();
        assert!(pairs.len() > 10, "{}", pairs.len());
        assert!(pairs.iter().all(|(a, b)| a != b));
    }

    #[test]
    fn a_block_hash_sends_the_keys_of_one_block_to_different_buckets() {
        for bits in 0..=14 {
            let len = 1usize << bits;
            for seed in [0, 1, 0x5eed, u64::MAX] {
                let hash = BlockHash::new(seed);
                for block in [0u32, 1, 0x2345, (u32::MAX >> bits).saturating_sub(1)] {
                    let first = block << bits;
                    let mut taken = vec![false; len];
                    for key in first..first + len as u32 {
                        let bucket = hash.bucket(key, len);
                        assert!(!taken[bucket], "bits {bits} seed {seed} key {key}");
                        taken[bucket] = true;
                    }
                }
            }
        }
    }

    #[test]
    fn a_block_hash_moves_with_every_bit_of_the_key_and_the_seed() {
        // Each key bit and each seed bit flips each bucket bit for about
        // half of the keys and seeds.
        let len = 2048usize;
        let trials = 4096;
        let bucket_bits = len.trailing_zeros();
        let sample = |i: u64| mix64(i ^ 0xabc);
        let check = |name: &str, inputs: std::ops::Range<u32>, flip: &dyn Fn(u64, u32) -> usize| {
            for input in inputs {
                let mut flips = vec![0; bucket_bits as usize];
                for i in 0..trials {
                    let moved = flip(i, input);
                    for (bit, count) in flips.iter_mut().enumerate() {
                        *count += moved >> bit & 1;
                    }
                }
                for (bit, &count) in flips.iter().enumerate() {
                    let share = count as f64 / trials as f64;
                    assert!(
                        (0.4..0.6).contains(&share),
                        "{name} {input} -> {bit}: {share}"
                    );
                }
            }
        };
        let key = |i: u64| sample(i) as u32;
        let hash = |i: u64| BlockHash::new(sample(i << 1));
        check("key bit", 0..32, &|i, bit| {
            hash(i).bucket(key(i), len) ^ hash(i).bucket(key(i) ^ (1 << bit), len)
        });
        check("seed bit", 0..64, &|i, bit| {
            let seed = sample(i << 1);
            let other = BlockHash::new(seed ^ (1 << bit));
            hash(i).bucket(key(i), len) ^ other.bucket(key(i), len)
        });
    }

    #[test]
    fn a_unit_hash_is_the_same_however_its_runs_break() {
        for len in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 63, 64, 65, 200] {
            let units: Vec<u16> = (0..len).map(|i| (i * 7919 % 251) as u16).collect();
            let bytes: Vec<u8> = units.iter().map(|&unit| unit as u8).collect();
            let whole = {
                let mut hash = UnitHash::new(5, len as u32);
                hash.chunk(Chunk::Utf16(&units));
                hash.finish()
            };
            let one_by_one = {
                let mut hash = UnitHash::new(5, len as u32);
                for unit in &units {
                    hash.chunk(Chunk::Utf16(std::slice::from_ref(unit)));
                }
                hash.finish()
            };
            assert_eq!(whole, one_by_one, "{len}");
            for split in [1, 3, 5] {
                let split = split.min(len);
                let mut hash = UnitHash::new(5, len as u32);
                hash.chunk(Chunk::Latin1(&bytes[..split]));
                hash.chunk(Chunk::Utf16(&units[split..]));
                assert_eq!(hash.finish(), whole, "{len} {split}");
            }
        }
    }

    #[test]
    fn no_two_short_strings_share_their_hashes_under_four_seeds() {
        // Every string of up to three units from eight, with the hashes it
        // gets under four seeds. A collision that doesn't depend on the
        // seed, as when a difference in length cancelled one in the first
        // units, shows as two strings with the same four hashes.
        let mut strings = vec![vec![]];
        for len in 1..=3 {
            for mut i in 0..8usize.pow(len) {
                let units = (0..len).map(|_| {
                    let unit = (i % 8) as u16;
                    i /= 8;
                    unit
                });
                strings.push(units.collect::<Vec<u16>>());
            }
        }
        let signature = |units: &Vec<u16>| {
            [0, 1, 0x1234, u64::MAX].map(|seed| {
                let mut hash = UnitHash::new(seed, units.len() as u32);
                hash.chunk(Chunk::Utf16(units));
                hash.finish()
            })
        };
        let signatures: std::collections::HashSet<_> = strings.iter().map(signature).collect();
        assert_eq!(signatures.len(), strings.len());
    }

    #[test]
    fn a_unit_hash_tells_trailing_zero_units_apart() {
        let hash = |units: &[u16]| {
            let mut hash = UnitHash::new(5, units.len() as u32);
            hash.chunk(Chunk::Utf16(units));
            hash.finish()
        };
        assert_ne!(hash(&[97, 98]), hash(&[97, 98, 0]));
        assert_ne!(hash(&[97]), hash(&[97, 0, 0, 0, 0]));
    }
}
