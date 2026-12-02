//! Counts of interpreter dispatches, for comparing fixed work between builds
//! (feature `dispatch-count`). Never time a build with this feature.

use std::cell::Cell;

const FAST: usize = 0;
const RAW: usize = 1;

thread_local! {
    static COUNTS: [Cell<u64>; 6] = const { [const { Cell::new(0) }; 6] };
}

#[inline(always)]
fn bump(i: usize) {
    COUNTS.with(|counts| counts[i].set(counts[i].get() + 1));
}

/// A fast op fetched, including one that leaves the fast loop.
#[inline(always)]
pub(crate) fn fast() {
    bump(FAST);
}

/// A raw instruction run by `run_raw_step`.
#[inline(always)]
pub(crate) fn raw() {
    bump(RAW);
}

/// This thread's counts of fast ops, raw instructions, slot instructions,
/// region runs, runs that ended in a miss and runs that left by an edge.
pub fn counts() -> [u64; 6] {
    COUNTS.with(|counts| counts.each_ref().map(Cell::get))
}
