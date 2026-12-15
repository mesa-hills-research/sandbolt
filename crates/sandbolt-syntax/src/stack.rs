//! Native stack budgets for recursive operations. The parser, validator, and
//! compiler recurse over nested source. The runtime uses the native stack
//! for callbacks from built-ins into JavaScript.
//!
//! `max_depth` limits the nesting the engine accepts in source code. Each
//! level can take a few hundred bytes of native stack in an optimized build
//! or tens of KiB in an unoptimized build, depending on the target. A
//! recursive walk checks both nesting depth and stack use. Exceeding either
//! limit gives the same depth error.
//!
//! A walk starts on the caller's stack. If the stack budget runs out before
//! the walk reaches `max_depth`, the engine retries on a thread with space
//! for every level. On wasm only the caller's stack is available.

use std::cell::Cell;

/// The default native stack budget for engine recursion below the caller's
/// frame. In optimized builds it allows 64 nested callbacks from built-ins
/// into JavaScript and leaves room for parsing. It also fits a host call
/// near the top of a 1 MiB stack.
///
/// Wasm frames also use the stack of the JavaScript engine running the
/// module. With debug assertions enabled on wasm, the default budget is
/// smaller so that engine stays within its default stack size.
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
/// the deepest level, such as lexing, a regular expression, or an error.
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
    /// Allows `bytes` of stack space below the caller's frame.
    pub fn below_here(bytes: usize) -> Self {
        Self {
            floor: stack_address().saturating_sub(bytes).max(BOTTOM_RESERVE),
            reached: Cell::new(false),
        }
    }

    /// Checks for space for another stack level and records when space runs
    /// out.
    pub fn has_room(&self) -> bool {
        let room = stack_address() >= self.floor;
        if !room {
            self.reached.set(true);
        }
        room
    }

    /// Returns whether a walk exhausted its stack budget before reaching
    /// its depth limit.
    pub fn reached(&self) -> bool {
        self.reached.get()
    }
}

/// Returns an address in the caller's frame that tracks the native stack
/// pointer. Stacks grow down on all supported targets, so subtract the
/// second address from the first to find the bytes used between two points.
#[inline(never)]
pub fn stack_address() -> usize {
    let marker = 0u8;
    std::ptr::from_ref(std::hint::black_box(&marker)).addr()
}

/// Runs a recursive `walk` up to `depth` levels deep with `inline` bytes of
/// the caller's stack. If the stack budget runs out first, retries on a
/// thread with room for every level. Returns `None` if thread creation
/// fails. On wasm there's no retry, so the result comes from the first
/// walk.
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
