//! A global allocator that counts the bytes Rust code holds, so a run can be
//! checked against the heap cap it was given. The engine charges its heap
//! ledger before it allocates, so live host memory far above the cap is
//! memory the ledger never saw.
//!
//! libFuzzer's own `-malloc_limit_mb` needs a sanitizer's allocator hooks,
//! which a build without a sanitizer lacks. This counter takes its place.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Counts every allocation, then passes it to the system allocator.
pub struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);
/// Live bytes when the current run began.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Live bytes past `BASE` at which the process aborts at once, before the
/// machine runs out of memory. Zero turns the check off.
static HARD_LIMIT: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize, size: usize) {
    let live = LIVE.fetch_add(by, Relaxed) + by;
    PEAK.fetch_max(live, Relaxed);
    LARGEST.fetch_max(size, Relaxed);
    let limit = HARD_LIMIT.load(Relaxed);
    if limit != 0 {
        let held = live.saturating_sub(BASE.load(Relaxed));
        if held > limit || size > limit {
            // Nothing here may allocate. Stderr is unbuffered.
            let _ = writeln!(
                std::io::stderr(),
                "sandbolt-fuzz: host memory past the limit: {held} bytes live in this run, \
                 an allocation of {size} bytes, limit {limit} bytes"
            );
            crate::failures::memory(held, LARGEST.load(Relaxed), limit);
            std::process::abort();
        }
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged and only updates counters around the call.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size(), layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as for `alloc`.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size(), layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            let old = layout.size();
            if new_size >= old {
                grew(new_size - old, new_size);
            } else {
                LIVE.fetch_sub(old - new_size, Relaxed);
            }
        }
        moved
    }
}

/// What one run held.
#[derive(Clone, Copy, Debug)]
pub struct Usage {
    /// The most bytes live at once during the run, past what was live
    /// before it.
    pub peak: usize,
    /// The largest single allocation during the run.
    pub largest: usize,
}

/// Starts counting a run. `hard_limit` bytes past what is live now abort
/// the process (zero for no limit).
pub fn begin(hard_limit: usize) {
    let live = LIVE.load(Relaxed);
    BASE.store(live, Relaxed);
    PEAK.store(live, Relaxed);
    LARGEST.store(0, Relaxed);
    HARD_LIMIT.store(hard_limit, Relaxed);
}

/// Ends the run that [`begin`] started.
pub fn end() -> Usage {
    HARD_LIMIT.store(0, Relaxed);
    Usage {
        peak: PEAK.load(Relaxed).saturating_sub(BASE.load(Relaxed)),
        largest: LARGEST.load(Relaxed),
    }
}

/// Bytes live now.
pub fn live() -> usize {
    LIVE.load(Relaxed)
}
