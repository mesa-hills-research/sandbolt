//! Karatsuba's method against schoolbook multiplication.

use super::arithmetic::mul_words_with;
use super::mul::{THRESHOLDS, Thresholds};
use super::storage::Scope;
use super::*;

const SCHOOLBOOK: Thresholds = Thresholds {
    mul: usize::MAX,
    square_base: usize::MAX,
    square: usize::MAX,
};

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

    /// A value of `limbs` magnitude limbs of one of several shapes, with
    /// either sign.
    fn value(&mut self, limbs: usize) -> BigInt {
        let shape = self.below(5);
        let mut words: Vec<u64> = (0..limbs)
            .map(|i| match shape {
                0 | 1 => self.next(),
                2 => u64::MAX,
                // Sparse values have runs of zero limbs.
                3 => {
                    if self.below(4) == 0 {
                        1 << self.below(64)
                    } else {
                        0
                    }
                }
                // Use limbs near zero or all ones to exercise carries.
                _ => [u64::MAX, 0, u64::MAX - 1, 1][(i + self.below(2)) % 4],
            })
            .collect();
        if let Some(top) = words.last_mut()
            && *top == 0
        {
            *top = 1;
        }
        magnitude(&words, self.below(2) == 0)
    }
}

/// A BigInt from little-endian magnitude limbs and a sign.
fn magnitude(words: &[u64], negative: bool) -> BigInt {
    let halves: Vec<u32> = words
        .iter()
        .flat_map(|&w| [w as u32, (w >> 32) as u32])
        .collect();
    BigInt::from_sign_and_u32_limbs(negative, &halves, &mut UnlimitedBigIntHost).unwrap()
}

fn product(a: &BigInt, b: &BigInt, t: Thresholds) -> BigInt {
    let mut host = UnlimitedBigIntHost;
    let scope = Scope::new(&mut host);
    BigInt {
        limbs: mul_words_with(&a.limbs, &b.limbs, t, &scope)
            .unwrap()
            .into_vec(),
    }
}

fn check(a: &BigInt, b: &BigInt, t: Thresholds) {
    let expected = product(a, b, SCHOOLBOOK);
    assert_eq!(
        product(a, b, t),
        expected,
        "{t:?}, {} x {}",
        a.limbs.len(),
        b.limbs.len()
    );
    assert_eq!(
        product(b, a, t),
        expected,
        "{t:?}, {} x {}",
        b.limbs.len(),
        a.limbs.len()
    );
}

/// Sizes in limbs near each threshold and twice it, where the recursion and
/// the chunking change course.
fn sizes_near(t: Thresholds) -> Vec<usize> {
    let mut sizes = Vec::new();
    for edge in [
        t.mul,
        t.square_base,
        t.square,
        2 * t.mul,
        2 * t.square,
        4 * t.mul,
    ] {
        sizes.extend(edge.saturating_sub(2)..=edge + 2);
    }
    sizes.sort_unstable();
    sizes.dedup();
    sizes
}

#[test]
fn karatsuba_matches_schoolbook_near_the_thresholds() {
    let mut rng = Rng(0x5eed_0001);
    let small = Thresholds {
        mul: 4,
        square_base: 2,
        square: 5,
    };
    let mut cases = 0;
    for t in [THRESHOLDS, small] {
        let sizes = sizes_near(t);
        for &n in &sizes {
            for &m in &sizes {
                if m > n {
                    continue;
                }
                let a = rng.value(n);
                let b = rng.value(m);
                check(&a, &b, t);
                // Squares, and products of a value and its negation.
                check(&a, &a, t);
                check(&a, &a.neg(&mut UnlimitedBigIntHost).unwrap(), t);
                cases += 3;
            }
        }
    }
    assert!(cases > 1_000, "{cases} cases");
}

#[test]
fn karatsuba_matches_schoolbook_on_random_operands() {
    let mut rng = Rng(0x5eed_0002);
    let small = Thresholds {
        mul: 4,
        square_base: 1,
        square: 4,
    };
    let mid = Thresholds {
        mul: 8,
        square_base: 6,
        square: 12,
    };
    for case in 0..4_000 {
        let t = [THRESHOLDS, small, mid][case % 3];
        let longest = [16, 80, 300][rng.below(3)];
        let n = 1 + rng.below(longest);
        // Unequal lengths, down to a single limb, half of the time.
        let m = if rng.below(2) == 0 {
            n
        } else {
            1 + rng.below(n)
        };
        let a = rng.value(n);
        let b = rng.value(m);
        check(&a, &b, t);
        if case % 4 == 0 {
            check(&a, &a, t);
        }
    }
}

#[test]
fn karatsuba_handles_zero_and_one_limb_operands() {
    let mut rng = Rng(0x5eed_0003);
    let t = Thresholds {
        mul: 4,
        square_base: 1,
        square: 4,
    };
    let zero = BigInt::zero();
    for n in [1, 4, 5, 64, 257] {
        let a = rng.value(n);
        check(&a, &zero, t);
        check(&a, &BigInt::from_i64(-1), t);
        check(&a, &BigInt::from_i64(1), t);
        check(&a, &BigInt::from_u64(u64::MAX), t);
        check(&a, &magnitude(&[u64::MAX], true), t);
    }
}

#[test]
fn all_ones_operands_carry_through_every_level() {
    let t = Thresholds {
        mul: 4,
        square_base: 1,
        square: 4,
    };
    for n in [4, 5, 7, 8, 9, 31, 32, 33, 63, 64, 65, 255, 256, 257] {
        let ones = vec![u64::MAX; n];
        for negative in [false, true] {
            let a = magnitude(&ones, negative);
            check(&a, &a, t);
            check(&a, &magnitude(&ones[..n / 2 + 1], !negative), t);
            check(&a, &magnitude(&ones[..n - 1], negative), t);
            check(&a, &a, THRESHOLDS);
        }
    }
}

#[test]
fn unbalanced_products_charge_scratch_for_the_shorter_operand() {
    let mut rng = Rng(0x5eed_0006);
    let long: Vec<u64> = (0..4096).map(|_| rng.next()).collect();
    let short: Vec<u64> = (0..40).map(|_| rng.next()).collect();
    let (a, b) = (magnitude(&long, false), magnitude(&short, true));
    let mut host = tests::TestHost::default();
    let result = a.mul(&b, &mut host).unwrap();
    assert_eq!(result, product(&a, &b, SCHOOLBOOK));
    // The result, the magnitudes, and scratch for 40-limb chunks.
    assert!(
        host.peak < 3 * result.byte_size(),
        "{} bytes at the peak",
        host.peak
    );
}

#[test]
fn karatsuba_charges_scratch_and_polls() {
    let mut rng = Rng(0x5eed_0004);
    let a = rng.value(600);
    let b = rng.value(500);
    for (x, y) in [(&a, &b), (&a, &a)] {
        // Every charge released and every failure clean, as in schoolbook.
        let mut host = tests::TestHost::default();
        let result = x.mul(y, &mut host).unwrap();
        assert_eq!(host.used, result.byte_size());
        assert!(host.peak > 2 * result.byte_size(), "scratch is charged");
        for n in 1..=host.charges {
            let mut failing = tests::TestHost {
                fail_at: Some(n),
                ..Default::default()
            };
            assert_eq!(x.mul(y, &mut failing), Err(BigIntError::OutOfMemory));
            assert_eq!(failing.used, 0);
        }
        // An interrupt stops the multiplication partway.
        let mut host = tests::TestHost::default();
        x.mul(y, &mut host).unwrap();
        let polls = host.polls;
        assert!(polls > 20, "{polls} polls");
        let mut stopping = tests::TestHost {
            interrupt_at: Some(polls / 2),
            ..Default::default()
        };
        assert_eq!(x.mul(y, &mut stopping), Err(BigIntError::Interrupted));
        assert_eq!(stopping.used, 0);
    }
}

/// Prints, for each size and candidate threshold, the median time of a
/// product or a square, as JSON lines. `none` leaves the method out.
#[test]
#[ignore = "a timing sweep for choosing the thresholds"]
fn threshold_sweep() {
    use std::hint::black_box;
    use std::time::Instant;
    let time = |a: &BigInt, b: &BigInt, t: Thresholds| {
        // Batches of about 5 ms, the median of 7.
        let start = Instant::now();
        black_box(product(a, b, t));
        let once = start.elapsed().as_nanos().max(1);
        let reps = (5_000_000 / once).clamp(1, 1_000_000) as usize;
        let mut batches: Vec<f64> = (0..7)
            .map(|_| {
                let start = Instant::now();
                for _ in 0..reps {
                    black_box(product(black_box(a), black_box(b), t));
                }
                start.elapsed().as_nanos() as f64 / reps as f64
            })
            .collect();
        batches.sort_by(f64::total_cmp);
        batches[3]
    };
    let print = |op: &str, n: usize, threshold: usize, ns: f64| {
        let threshold = if threshold == usize::MAX {
            "none".to_string()
        } else {
            threshold.to_string()
        };
        println!("{{\"op\":\"{op}\",\"limbs\":{n},\"threshold\":\"{threshold}\",\"ns\":{ns:.1}}}");
    };
    let mut rng = Rng(0x5eed_0005);
    let mut operand = |n: usize| magnitude(&(0..n).map(|_| rng.next()).collect::<Vec<_>>(), false);
    let none = usize::MAX;
    // Squaring each pair of limbs once, from `square_base` limbs.
    for n in [2, 3, 4, 6, 8, 12, 16, 20, 24, 28, 32, 40, 48] {
        let a = operand(n);
        for base in [1, none] {
            let t = Thresholds {
                mul: none,
                square_base: base,
                square: none,
            };
            print("square_base", n, base, time(&a, &a, t));
        }
    }
    // Karatsuba's method for squares, with those squares below it.
    for n in [
        24, 32, 40, 48, 56, 64, 80, 96, 128, 192, 256, 512, 1024, 2048,
    ] {
        let a = operand(n);
        for square in [24, 32, 40, 48, 56, 64, 80, 96, 128, none] {
            let t = Thresholds {
                mul: none,
                square_base: 1,
                square,
            };
            print("square", n, square, time(&a, &a, t));
        }
    }
    // Karatsuba's method for products.
    for n in [24, 26, 28, 30, 32, 36, 40, 48, 56, 64, 96, 128, 256, 1024] {
        let (a, b) = (operand(n), operand(n));
        for mul in [24, 26, 28, 30, 32, 36, 40, none] {
            let t = Thresholds {
                mul,
                square_base: none,
                square: none,
            };
            print("mul", n, mul, time(&a, &b, t));
        }
    }
}
