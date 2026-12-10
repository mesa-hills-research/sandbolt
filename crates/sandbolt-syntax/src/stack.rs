//! Native stack budgets for the engine's recursive walks: the parser, the
//! validator and the compiler over nested source, and the runtime's calls
//! from built-ins back into script.
//!
//! A walk counts its nesting against `max_depth`, which decides what source
//! is accepted. A level's native stack cost depends on the build and the
//! target, from a few hundred bytes optimized to tens of KiB unoptimized, so
//! a walk also checks how far down the stack it has gone and stops with the
//! same depth error when its budget runs out. It starts on the caller's
//! stack and, when that budget runs out first, runs again on a thread with
//! room for every level. On wasm there is no helper-thread fallback, so a
//! walk has the caller's stack only.

use std::cell::Cell;

/// The native stack the engine's own recursion may use below its caller by
/// default. In an optimized build, 64 nested callbacks from built-ins into
/// script fit in it with room left for parsing, and so does a host's call
/// near the top of a 1 MiB stack. On wasm with debug assertions on the
/// default is smaller, so the JavaScript engine running the module, whose
/// own stack the wasm frames also take, stays within its default stack size
/// too.
pub const DEFAULT_NATIVE_STACK: usize = if cfg!(all(target_family = "wasm", debug_assertions)) {
    576 * 1024
} else {
    768 * 1024
};

/// The stack a thread gets for each level a walk may nest. An unoptimized
/// level can take 40 KiB.
const THREAD_LEVEL_BYTES: usize = if cfg!(debug_assertions) {
    64 * 1024
} else {
    32 * 1024
};

/// A thread's stack beyond its levels, half of it kept for the work below
/// the deepest level, such as lexing, a regular expression or an error.
const THREAD_HEADROOM: usize = 2 * 1024 * 1024;

/// The lowest addresses a walk leaves alone. Where the stack sits at the
/// start of memory (the wasm32 default), a stack pointer this low means the
/// stack itself is nearly used up.
const BOTTOM_RESERVE: usize = if cfg!(debug_assertions) {
    256 * 1024
} else {
    64 * 1024
};

/// How far down the native stack a walk may go.
#[derive(Debug)]
pub struct StackLimit {
    floor: usize,
    reached: Cell<bool>,
}

impl StackLimit {
    /// Room for `bytes` below the caller's frame.
    pub fn below_here(bytes: usize) -> Self {
        Self {
            floor: stack_address().saturating_sub(bytes).max(BOTTOM_RESERVE),
            reached: Cell::new(false),
        }
    }

    /// Whether the stack has room for another level, noting when it hasn't.
    pub fn has_room(&self) -> bool {
        let room = stack_address() >= self.floor;
        if !room {
            self.reached.set(true);
        }
        room
    }

    /// Whether a walk ran out of stack before it ran out of depth.
    pub fn reached(&self) -> bool {
        self.reached.get()
    }
}

/// An address in the caller's frame, which moves with the native stack
/// pointer. Stacks grow down on every target the engine builds for, so the
/// bytes used between two points are the first address less the second.
#[inline(never)]
pub fn stack_address() -> usize {
    let marker = 0u8;
    std::ptr::from_ref(std::hint::black_box(&marker)).addr()
}

/// Runs a recursive `walk` that may nest `depth` levels, within `inline`
/// bytes of the caller's stack and, if that budget runs out first, again on
/// a thread with room for every level. `None` when the thread couldn't be
/// made.
pub fn run_deep<R: Send>(
    depth: usize,
    inline: usize,
    walk: impl Fn(&StackLimit) -> R + Sync,
) -> Option<R> {
    let limit = StackLimit::below_here(inline);
    let result = walk(&limit);
    if !limit.reached() || cfg!(target_family = "wasm") {
        return Some(result);
    }
    drop(result);
    let levels = depth.saturating_mul(THREAD_LEVEL_BYTES);
    let size = levels.saturating_add(THREAD_HEADROOM);
    let budget = levels.saturating_add(THREAD_HEADROOM / 2);
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new()
            .stack_size(size)
            .spawn_scoped(scope, || walk(&StackLimit::below_here(budget)))
            .ok()?;
        Some(
            thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        )
    })
}
