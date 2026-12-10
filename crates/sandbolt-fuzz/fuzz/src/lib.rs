//! Shared code for Sandbolt's libFuzzer targets: the limits each run gets,
//! the checks that turn a run into a crash, and the program generator.
//!
//! Each script runs in a new engine on a thread with 1 MiB of native stack,
//! as on wasm32, under a 16 MiB heap cap, a 256 KiB stack budget and a
//! 200 ms deadline. A run fails when the engine panics, returns more than a
//! second after its deadline, or holds far more host memory than its heap
//! cap. A run that never returns is left to libFuzzer's `-timeout`.

#![deny(unsafe_code)]

pub mod alloc;
pub mod api;
pub mod ast;
pub mod failures;
pub mod thread;

use std::sync::OnceLock;
use std::time::Duration;

pub use sandbolt_fuzz::{Limits, Outcome};

#[global_allocator]
static ALLOCATOR: alloc::Counting = alloc::Counting;

/// The limits a fuzzed script runs under. With `catchable_out_of_memory`
/// the script may catch running out of memory and go on at the heap's brim.
pub fn script_limits(catchable_out_of_memory: bool) -> Limits {
    Limits {
        heap: 16 << 20,
        stack: 256 << 10,
        deadline: Duration::from_millis(200),
        grace: Duration::from_millis(1000),
        catchable_out_of_memory,
        ..Limits::default()
    }
}

/// Whether an input runs with catchable out-of-memory errors, which an
/// input of odd length does. Its length leaves the program the same.
pub fn catchable_out_of_memory(data: &[u8]) -> bool {
    data.len() % 2 == 1
}

/// Host bytes a run may hold at once before the harness reports memory
/// the heap ledger didn't charge. The engine's own structures outside the
/// ledger (source text, bytecode, parser state) fit well within the slack.
pub fn memory_limit(heap: usize) -> usize {
    heap.saturating_mul(4).saturating_add(64 << 20)
}

/// Runs `source` the way every target does and returns how it ended.
pub fn run_script(source: &str, limits: Limits) -> (Outcome, alloc::Usage) {
    let source = source.to_owned();
    thread::run(move || {
        alloc::begin(memory_limit(limits.heap));
        let outcome = sandbolt_fuzz::run_with(&source, limits, |_| {}, planted::install);
        (outcome, alloc::end())
    })
}

/// Runs `source` and panics if the run broke a promise to the host, which
/// libFuzzer records as a crash. With `SANDBOLT_FUZZ_VERBOSE` set, each
/// run's outcome and memory go to stderr.
pub fn check_script(source: &str, limits: Limits) {
    let (outcome, usage) = run_script(source, limits);
    if verbose() {
        let mut text = outcome.to_string();
        if let Some((cut, _)) = text.char_indices().nth(240) {
            text.truncate(cut);
        }
        eprintln!(
            "{text} (peak {} KiB past the start, largest allocation {} KiB)",
            usage.peak >> 10,
            usage.largest >> 10
        );
    }
    if let Outcome::Late(by) = outcome {
        failures::late(by);
    }
    if outcome.is_failure() {
        panic!("{outcome}");
    }
}

/// With `SANDBOLT_FUZZ_EXPORT=DIR` set, writes `source` to a file in `DIR`
/// named after a hash of `data`, and returns true so the caller skips the
/// run. This turns a corpus of generator inputs into JavaScript files.
pub fn export(data: &[u8], source: &str) -> bool {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("SANDBOLT_FUZZ_EXPORT").map(Into::into))
    else {
        return false;
    };
    // FNV-1a, enough to tell corpus entries apart.
    let hash = data.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    let path = dir.join(format!("{hash:016x}.js"));
    if let Err(error) = std::fs::write(&path, source) {
        panic!("can't write {}: {error}", path.display());
    }
    true
}

/// Whether `SANDBOLT_FUZZ_VERBOSE` is set.
pub fn verbose() -> bool {
    static VERBOSE: OnceLock<bool> = OnceLock::new();
    *VERBOSE.get_or_init(|| std::env::var_os("SANDBOLT_FUZZ_VERBOSE").is_some())
}

/// Failures planted for checking that each oracle fires. A build with
/// `--cfg sandbolt_fuzz_planted` gives scripts the globals below.
pub mod planted {
    use sandbolt::{Engine, EngineError};

    /// The planted globals, each calling one way of failing.
    pub const GLOBALS: [&str; 5] = [
        "__planted_panic",
        "__planted_late",
        "__planted_hang",
        "__planted_leak",
        "__planted_recurse",
    ];

    /// Installs the planted globals in a planted build, and nothing
    /// otherwise.
    #[cfg(not(sandbolt_fuzz_planted))]
    pub fn install(_engine: &mut Engine) -> Result<(), EngineError> {
        Ok(())
    }

    /// Installs the planted globals.
    #[cfg(sandbolt_fuzz_planted)]
    pub fn install(engine: &mut Engine) -> Result<(), EngineError> {
        use std::time::{Duration, Instant};
        engine.scope(|scope| {
            let panic = scope.new_raw_function("__planted_panic", 0, |_, _| {
                panic!("a planted panic");
            })?;
            scope.define_global("__planted_panic", panic)?;
            // Busy for three seconds without polling for a stop.
            let late = scope.new_raw_function("__planted_late", 0, |scope, _| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(3) {
                    std::hint::spin_loop();
                }
                scope.undefined()
            })?;
            scope.define_global("__planted_late", late)?;
            let hang = scope.new_raw_function("__planted_hang", 0, |scope, _| {
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    if std::hint::black_box(false) {
                        return scope.undefined();
                    }
                }
            })?;
            scope.define_global("__planted_hang", hang)?;
            // Holds a gigabyte the ledger never sees.
            let leak = scope.new_raw_function("__planted_leak", 0, |scope, _| {
                let held: Vec<u8> = vec![1; 1 << 30];
                std::hint::black_box(&held);
                scope.undefined()
            })?;
            scope.define_global("__planted_leak", leak)?;
            let recurse = scope.new_raw_function("__planted_recurse", 0, |scope, _| {
                fn deeper(depth: u64) -> u64 {
                    let frame = std::hint::black_box([depth; 64]);
                    if frame[0] == u64::MAX {
                        return 0;
                    }
                    deeper(depth + 1) + frame[1]
                }
                std::hint::black_box(deeper(0));
                scope.undefined()
            })?;
            scope.define_global("__planted_recurse", recurse)
        })
    }
}
