//! The keyed hashes of the heap's tables. Each table that holds keys a
//! script chooses draws its own seed from the heap's hash seed, through
//! [`crate::ledger::HeapLedger::table_seed`], so a script can't pick keys
//! that collide in it without knowing the seed.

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

/// splitmix64's finalizer. Every bit of the result depends on every bit of
/// `word`.
#[inline]
pub(crate) fn mix64(word: u64) -> u64 {
    let word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    word ^ (word >> 31)
}

#[cfg(test)]
mod tests {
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
                          globalThis.s = new Set(); for (let i = 0; i < 100; i++) s.add(i + 0.5);";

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
    fn heaps_sharing_a_ledger_draw_different_table_seeds() {
        let ledger = HeapLedger::new(64 << 20, 4096).unwrap();
        let limits = EngineLimits::default();
        let a = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
        let b = JsEngine::new_with_ledger(limits, ledger).unwrap();
        assert_eq!(a.hash_seed(), b.hash_seed());
        let (a, b) = (layouts(&a), layouts(&b));
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).all(|(a, b)| a != b));
    }
}
