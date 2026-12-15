//! Multiplication and squaring of magnitudes by Karatsuba's method.
//!
//! Split each operand in half at `k` limbs so `a = a1 B^k + a0` and
//! `b = b1 B^k + b0`. The product is `z2 B^2k + z1 B^k + z0`. Karatsuba's
//! method needs three half-size products instead of four:
//!
//! - `z0 = a0 b0`
//! - `z2 = a1 b1`
//! - `z1 = (a0 + a1)(b0 + b1) - z0 - z2`
//!
//! Operands below the threshold use schoolbook multiplication. A single
//! buffer supplies all scratch space and incurs one charge.

use super::{BigIntError, Scope};

/// Operand lengths in limbs at which other methods outperform schoolbook
/// multiplication. Measurements used an AMD EPYC 9R45.
#[derive(Clone, Copy, Debug)]
pub(super) struct Thresholds {
    /// Karatsuba's method, for the shorter of two operands.
    pub(super) mul: usize,
    /// Squaring with each product of two different limbs done once.
    pub(super) square_base: usize,
    /// Karatsuba's method for squaring.
    pub(super) square: usize,
}

pub(super) const THRESHOLDS: Thresholds = Thresholds {
    mul: 32,
    square_base: 16,
    square: 56,
};

type Result<T> = std::result::Result<T, BigIntError>;

/// Sets `out` to `a * b`, where `out.len() == a.len() + b.len()` and
/// `a.len() >= b.len() >= 1`.
pub(super) fn mul(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    t: Thresholds,
    scope: &Scope<'_>,
) -> Result<()> {
    debug_assert!(a.len() >= b.len() && !b.is_empty() && out.len() == a.len() + b.len());
    let mut scratch = scope.filled(mul_scratch(a.len(), b.len(), t), 0)?;
    mul_with(out, a, b, &mut scratch, t, scope)
}

/// Sets `out` to `a * a`, where `out.len() == 2 * a.len()` and `a` isn't empty.
pub(super) fn square(out: &mut [u64], a: &[u64], t: Thresholds, scope: &Scope<'_>) -> Result<()> {
    debug_assert!(!a.is_empty() && out.len() == 2 * a.len());
    let mut scratch = scope.filled(square_scratch(a.len(), t), 0)?;
    square_with(out, a, &mut scratch, t, scope)
}

/// Scratch limbs `mul_with` needs for operands of `n >= m` limbs. It doesn't
/// shrink as either length grows, so it covers each call below with shorter
/// operands.
fn mul_scratch(n: usize, m: usize, t: Thresholds) -> usize {
    if m < t.mul {
        0
    } else if n >= 2 * m {
        // A chunk's product.
        2 * m + mul_scratch(m, m, t)
    } else {
        // Two sums of k + 1 limbs and their product.
        let k = n.div_ceil(2);
        4 * k + 4 + mul_scratch(k + 1, k + 1, t)
    }
}

fn square_scratch(n: usize, t: Thresholds) -> usize {
    if n < t.square {
        return 0;
    }
    let k = n.div_ceil(2);
    // A sum of k + 1 limbs and its square.
    3 * k + 3 + square_scratch(k + 1, t)
}

fn mul_with(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: Thresholds,
    scope: &Scope<'_>,
) -> Result<()> {
    let (n, m) = (a.len(), b.len());
    if m < t.mul {
        return schoolbook(out, a, b, scope);
    }
    if n >= 2 * m {
        // Multiply `b` by chunks of `a` as long as `b`, which keeps each
        // product balanced.
        out.fill(0);
        let (product, rest) = scratch.split_at_mut(2 * m);
        for (i, chunk) in a.chunks(m).enumerate() {
            let product = &mut product[..chunk.len() + m];
            if chunk.len() == m {
                mul_with(product, chunk, b, rest, t, scope)?;
            } else {
                mul_with(product, b, chunk, rest, t, scope)?;
            }
            add_in(&mut out[i * m..], product, scope)?;
        }
        return Ok(());
    }
    // Since n < 2m implies m >= k, `b0` is as long as `a0` but `b1` may be
    // empty.
    let k = n.div_ceil(2);
    let (a0, a1) = a.split_at(k);
    let (b0, b1) = b.split_at(k);
    let (low, high) = out.split_at_mut(2 * k);
    mul_with(low, a0, b0, scratch, t, scope)?;
    if b1.is_empty() {
        high.fill(0);
    } else {
        mul_with(high, a1, b1, scratch, t, scope)?;
    }
    let (sum_a, rest) = scratch.split_at_mut(k + 1);
    let (sum_b, rest) = rest.split_at_mut(k + 1);
    let (middle, rest) = rest.split_at_mut(2 * k + 2);
    let len = add(sum_a, a0, a1, scope)?;
    let sum_a = &sum_a[..len];
    let len = add(sum_b, b0, b1, scope)?;
    let sum_b = &sum_b[..len];
    let middle = &mut middle[..sum_a.len() + sum_b.len()];
    if sum_a.len() >= sum_b.len() {
        mul_with(middle, sum_a, sum_b, rest, t, scope)?;
    } else {
        mul_with(middle, sum_b, sum_a, rest, t, scope)?;
    }
    sub_in(middle, low, scope)?;
    sub_in(middle, high, scope)?;
    add_in(&mut out[k..], middle, scope)
}

fn square_with(
    out: &mut [u64],
    a: &[u64],
    scratch: &mut [u64],
    t: Thresholds,
    scope: &Scope<'_>,
) -> Result<()> {
    let n = a.len();
    if n < t.square {
        return schoolbook_square(out, a, scope);
    }
    let k = n.div_ceil(2);
    let (a0, a1) = a.split_at(k);
    let (low, high) = out.split_at_mut(2 * k);
    square_with(low, a0, scratch, t, scope)?;
    square_with(high, a1, scratch, t, scope)?;
    let (sum, rest) = scratch.split_at_mut(k + 1);
    let (middle, rest) = rest.split_at_mut(2 * k + 2);
    let len = add(sum, a0, a1, scope)?;
    let sum = &sum[..len];
    let middle = &mut middle[..2 * sum.len()];
    square_with(middle, sum, rest, t, scope)?;
    sub_in(middle, low, scope)?;
    sub_in(middle, high, scope)?;
    add_in(&mut out[k..], middle, scope)
}

pub(super) fn schoolbook(out: &mut [u64], a: &[u64], b: &[u64], scope: &Scope<'_>) -> Result<()> {
    out.fill(0);
    for (i, &x) in a.iter().enumerate() {
        scope.step()?;
        let mut carry = 0;
        for (r, &y) in out[i..].iter_mut().zip(b) {
            let product = u128::from(x) * u128::from(y) + u128::from(*r) + carry;
            *r = product as u64;
            carry = product >> 64;
        }
        out[i + b.len()] = carry as u64;
    }
    Ok(())
}

/// Adds the products of distinct limbs once, doubles them, and adds the
/// squares of the limbs.
pub(super) fn schoolbook_square(out: &mut [u64], a: &[u64], scope: &Scope<'_>) -> Result<()> {
    let n = a.len();
    out.fill(0);
    for (i, &x) in a.iter().enumerate() {
        scope.step()?;
        let mut carry = 0;
        for (r, &y) in out[2 * i + 1..].iter_mut().zip(&a[i + 1..]) {
            let product = u128::from(x) * u128::from(y) + u128::from(*r) + carry;
            *r = product as u64;
            carry = product >> 64;
        }
        out[i + n] = carry as u64;
    }
    let mut high = 0;
    for word in out.iter_mut() {
        let next = *word >> 63;
        *word = (*word << 1) | high;
        high = next;
    }
    let mut carry = 0;
    for (i, &x) in a.iter().enumerate() {
        scope.step()?;
        let square = u128::from(x) * u128::from(x);
        let low = u128::from(out[2 * i]) + (square & u128::from(u64::MAX)) + carry;
        out[2 * i] = low as u64;
        let high = u128::from(out[2 * i + 1]) + (square >> 64) + (low >> 64);
        out[2 * i + 1] = high as u64;
        carry = high >> 64;
    }
    debug_assert_eq!(carry, 0, "a square fits twice the limbs");
    Ok(())
}

/// Sets `out` to `x + y`, where `x.len() >= y.len()` and `out` has one limb
/// more than `x`, and returns the length without a final zero carry.
fn add(out: &mut [u64], x: &[u64], y: &[u64], scope: &Scope<'_>) -> Result<usize> {
    let mut carry = false;
    for (i, &word) in x.iter().enumerate() {
        scope.step()?;
        let (sum, c1) = word.overflowing_add(y.get(i).copied().unwrap_or(0));
        let (sum, c2) = sum.overflowing_add(u64::from(carry));
        out[i] = sum;
        carry = c1 | c2;
    }
    out[x.len()] = u64::from(carry);
    Ok(x.len() + usize::from(carry))
}

/// Adds `src` to `dst`. The sum fits because any limbs of `src` beyond
/// `dst` are zero and the carry stops within `dst`.
fn add_in(dst: &mut [u64], src: &[u64], scope: &Scope<'_>) -> Result<()> {
    let len = src.len().min(dst.len());
    debug_assert!(src[len..].iter().all(|&word| word == 0));
    let mut carry = false;
    for (d, &s) in dst.iter_mut().zip(&src[..len]) {
        scope.step()?;
        let (sum, c1) = d.overflowing_add(s);
        let (sum, c2) = sum.overflowing_add(u64::from(carry));
        *d = sum;
        carry = c1 | c2;
    }
    for d in &mut dst[len..] {
        if !carry {
            break;
        }
        scope.step()?;
        (*d, carry) = d.overflowing_add(1);
    }
    debug_assert!(!carry, "the sum fits");
    Ok(())
}

/// Subtracts `src` from `dst`, which is at least as long and as large.
fn sub_in(dst: &mut [u64], src: &[u64], scope: &Scope<'_>) -> Result<()> {
    let mut borrow = false;
    for (d, &s) in dst.iter_mut().zip(src) {
        scope.step()?;
        let (diff, b1) = d.overflowing_sub(s);
        let (diff, b2) = diff.overflowing_sub(u64::from(borrow));
        *d = diff;
        borrow = b1 | b2;
    }
    for d in &mut dst[src.len()..] {
        if !borrow {
            break;
        }
        scope.step()?;
        (*d, borrow) = d.overflowing_sub(1);
    }
    debug_assert!(!borrow, "the difference is not negative");
    Ok(())
}
