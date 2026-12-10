//! The keyed hash of a compile's tables, so a pattern can't choose names or
//! strings that all collide without knowing the seed.

/// splitmix64's finalizer. Every bit of the result depends on every bit of
/// `word`.
#[inline]
pub(crate) fn mix64(word: u64) -> u64 {
    let word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    word ^ (word >> 31)
}

/// A seed from the standard library's hash keys, which come from the
/// operating system's randomness. wasm32-unknown-unknown has none, so
/// there every call gives the same sequence.
pub(crate) fn random_seed() -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(0u64)
}

#[cfg(test)]
thread_local! {
    /// The entries this thread's compiles looked at in their name and
    /// string tables.
    pub(crate) static PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(crate) fn count_probe() {
    #[cfg(test)]
    PROBES.with(|probes| probes.set(probes.get() + 1));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RegExpError, RegExpFlags, RegExpHost, compile};

    struct Seeded(u64);

    impl RegExpHost for Seeded {
        fn poll_interrupt(&mut self) -> bool {
            false
        }
        fn charge(&mut self, _: usize) -> Result<(), RegExpError> {
            Ok(())
        }
        fn release(&mut self, _: usize) {}
        fn check_stack(&mut self, _: usize) -> bool {
            true
        }
        fn hash_seed(&mut self) -> u64 {
            self.0
        }
    }

    /// The entries a compile of `pattern` looks at in its tables.
    fn probes(pattern: &str, flags: u16) -> usize {
        PROBES.with(|probes| probes.set(0));
        compile(pattern.as_bytes(), RegExpFlags(flags), &mut Seeded(1)).unwrap();
        PROBES.with(std::cell::Cell::get)
    }

    #[test]
    fn the_code_is_the_same_whatever_the_seed() {
        let patterns = [
            r"[\q{ab|fghi|cd|ef|aa|bb|cc|dd|xy|abc|zzt|p|no|fg|pq|rs|tu|vw|xx|yy|zzz|zz}]",
            r"(?<first>[\q{aa|bb|cc|dd}--\q{bb}])|(?<first>[\q{xy|yx}&&\q{yx|zz}])(?<last>\k<first>)",
            r"[[\q{one|two|six|ten}[a-z]]--\q{six}]",
        ];
        for pattern in patterns {
            let code = |seed| {
                let flags = RegExpFlags(RegExpFlags::UNICODE_SETS);
                let compiled = compile(pattern.as_bytes(), flags, &mut Seeded(seed)).unwrap();
                compiled.bytecode().to_vec()
            };
            assert_eq!(code(7), code(8), "{pattern}");
        }
    }

    #[test]
    fn group_names_picked_against_the_unseeded_hash_stay_fast() {
        // The names' table hashed with FNV-1a and no seed, which sent these
        // names to one slot of every table up to 4,096 slots.
        let fnv = |name: &str| {
            let bytes = name.bytes();
            bytes.fold(0xcbf2_9ce4_8422_2325u64, |hash, b| {
                (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
        };
        let names: Vec<String> = (0u64..)
            .map(|i| format!("n{i}"))
            .filter(|name| fnv(name) & 4095 == 0)
            .take(2000)
            .collect();
        let pattern: String = names.iter().map(|name| format!("(?<{name}>x)")).collect();
        let looked = probes(&pattern, RegExpFlags::UNICODE);
        assert!(looked < 10 * names.len(), "{looked}");
    }

    #[test]
    fn class_strings_picked_against_the_unseeded_hash_stay_fast() {
        // The table of a class's strings was searched by libregexp's
        // polynomial hash, which has no seed and sends these pairs of letters
        // to one bucket of every table up to 4,096 buckets. It still orders
        // them.
        let polynomial = |points: [u32; 2]| {
            points
                .iter()
                .fold(1u32, |h, &c| h.wrapping_mul(263).wrapping_add(c))
                .wrapping_mul(0x61c8_8647)
        };
        let letters = 0x4e00..0xa000;
        let pairs = letters
            .clone()
            .flat_map(|a| letters.clone().map(move |b| [a, b]));
        let strings: Vec<String> = pairs
            .filter(|&pair| polynomial(pair) >> 20 == 0)
            .take(2000)
            .map(|pair| pair.iter().map(|&c| char::from_u32(c).unwrap()).collect())
            .collect();
        let pattern = format!("[\\q{{{}}}]", strings.join("|"));
        let looked = probes(&pattern, RegExpFlags::UNICODE_SETS);
        assert!(looked < 10 * strings.len(), "{looked}");
    }
}
