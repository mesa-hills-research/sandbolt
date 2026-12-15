//! The keyed hash of a compile's tables of names. A source that can't learn
//! the seed can't choose names that all collide, which would make each new
//! name search all the others in a compile that nothing can stop.

use std::hash::{BuildHasher, Hasher};

/// splitmix64's finalizer. Every bit of the result depends on every bit of
/// `word`.
#[inline]
pub fn mix64(word: u64) -> u64 {
    let word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    word ^ (word >> 31)
}

/// A `HashMap` whose hash takes a compile's seed.
pub type HashMap<K, V> = std::collections::HashMap<K, V, SeededState>;
/// A `HashSet` whose hash takes a compile's seed.
pub type HashSet<K> = std::collections::HashSet<K, SeededState>;

/// Builds [`SeededHasher`]s under one seed.
#[derive(Clone, Copy, Debug)]
pub struct SeededState(u64);

impl SeededState {
    /// Uses `seed` for hashing if supplied. Otherwise it derives a seed
    /// from the standard library's hash keys. These normally use randomness
    /// from the operating system. The wasm32-unknown-unknown target has no
    /// such source of randomness, so every process draws the same seeds.
    pub fn new(seed: Option<u64>) -> Self {
        Self(seed.unwrap_or_else(|| std::collections::hash_map::RandomState::new().hash_one(0u64)))
    }

    pub fn seed(self) -> u64 {
        self.0
    }

    pub fn map<K, V>(self) -> HashMap<K, V> {
        HashMap::with_hasher(self)
    }

    pub fn set<K>(self) -> HashSet<K> {
        HashSet::with_hasher(self)
    }
}

impl BuildHasher for SeededState {
    type Hasher = SeededHasher;

    fn build_hasher(&self) -> SeededHasher {
        SeededHasher(self.0)
    }
}

/// Mixes each value written into its state with splitmix64's finalizer,
/// eight bytes at a time. A write of bytes mixes in the count of its last
/// few bytes with them, so writes of different lengths differ.
#[derive(Clone, Copy, Debug)]
pub struct SeededHasher(u64);

impl Hasher for SeededHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (words, tail) = bytes.as_chunks::<8>();
        for word in words {
            self.0 = mix64(self.0 ^ u64::from_le_bytes(*word));
        }
        let last = tail
            .iter()
            .rev()
            .fold(0, |word, &b| (word << 8) | u64::from(b));
        // The tail holds at most seven bytes, so its count fits in the top byte.
        self.0 = mix64(self.0 ^ last ^ ((tail.len() as u64) << 56));
    }

    fn write_u8(&mut self, n: u8) {
        self.write_u64(u64::from(n));
    }

    fn write_u16(&mut self, n: u16) {
        self.write_u64(u64::from(n));
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = mix64(self.0 ^ n);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_short_names_share_their_hashes_under_four_seeds() {
        // Every name of up to three letters from eight, with the hashes it
        // gets under four seeds. A collision that doesn't depend on the seed
        // shows as two names with the same four hashes.
        let mut names = vec![String::new()];
        for len in 1..=3 {
            for mut i in 0..8usize.pow(len) {
                let letters = (0..len).map(|_| {
                    let letter = char::from(b'a' + (i % 8) as u8);
                    i /= 8;
                    letter
                });
                names.push(letters.collect());
            }
        }
        let signature = |name: &String| {
            [0, 1, 0x1234, u64::MAX].map(|seed| SeededState::new(Some(seed)).hash_one(name))
        };
        let signatures: std::collections::HashSet<_> = names.iter().map(signature).collect();
        assert_eq!(signatures.len(), names.len());
    }

    #[test]
    fn a_seed_gives_the_same_hashes_and_another_seed_others() {
        let hash = |seed| SeededState::new(Some(seed)).hash_one("name");
        assert_eq!(hash(7), hash(7));
        assert_ne!(hash(7), hash(8));
        let drawn = || SeededState::new(None).seed();
        assert_ne!(drawn(), drawn());
    }
}
