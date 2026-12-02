//! Products and squares from 1 to 2,049 limbs, checked against digests of
//! Node's results. `node/products.mjs` makes the same operands from the same
//! seed and wrote `node/products.txt`.

use sandbolt_bigint::{BigInt, UnlimitedBigIntHost};

const SIZES: [usize; 53] = [
    1, 2, 3, 7, 8, 15, 16, 17, 23, 24, 25, 31, 32, 33, 39, 40, 41, 47, 48, 49, 63, 64, 65, 79, 80,
    81, 95, 96, 97, 127, 128, 129, 191, 192, 193, 255, 256, 257, 383, 384, 385, 511, 512, 513, 767,
    1000, 1023, 1024, 1025, 1500, 2047, 2048, 2049,
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn value(&mut self, limbs: usize) -> BigInt {
        let shape = self.below(4);
        let mut words: Vec<u64> = (0..limbs)
            .map(|_| match shape {
                0 | 1 => self.next(),
                2 => u64::MAX,
                _ if self.below(4) == 0 => 1 << self.below(64),
                _ => 0,
            })
            .collect();
        if words[limbs - 1] == 0 {
            words[limbs - 1] = 1;
        }
        let negative = self.below(2) == 0;
        let hex: String = words.iter().rev().map(|w| format!("{w:016x}")).collect();
        let host = &mut UnlimitedBigIntHost;
        let magnitude = BigInt::parse_radix(&hex, 16, host).unwrap();
        if negative {
            magnitude.neg(host).unwrap()
        } else {
            magnitude
        }
    }
}

fn fnv1a(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

#[test]
fn products_match_node() {
    let expected: Vec<&str> = include_str!("node/products.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    assert_eq!(expected.len(), 3000);
    let host = &mut UnlimitedBigIntHost;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for (i, digest) in expected.into_iter().enumerate() {
        let square = rng.below(4) == 0;
        let size = SIZES[rng.below(SIZES.len())];
        let a = rng.value(size);
        let b = if square {
            a.clone()
        } else {
            let size = SIZES[rng.below(SIZES.len())];
            rng.value(size)
        };
        let product = a.mul(&b, host).unwrap().to_string_radix(16, host).unwrap();
        assert_eq!(
            fnv1a(&product),
            digest,
            "case {i}: {} x {} limbs",
            a.limbs().len(),
            b.limbs().len()
        );
    }
}
