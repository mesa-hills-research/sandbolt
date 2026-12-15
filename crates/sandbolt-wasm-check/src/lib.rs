//! Sandbolt on wasm32-unknown-unknown, embedded as a page or a node script
//! would embed it without wasm-bindgen. The host supplies the time through
//! two imports, and `check.mjs` runs scripts through the exports. On other
//! targets the crate is empty.

#![cfg(all(target_family = "wasm", target_os = "unknown"))]
// Crossing the wasm boundary takes `no_mangle` exports and an import block.
// This crate isn't published, and no published crate uses unsafe code.
#![allow(unsafe_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sandbolt::{Clock, Engine, EngineError};

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// Returns wall time from the host in milliseconds since the epoch as
    /// in `Date.now()`.
    safe fn wall_ms() -> f64;
    /// Returns monotonic time from the host in milliseconds as in
    /// `performance.now()`.
    safe fn monotonic_ms() -> f64;
}

/// The host's clock. Both wall time and monotonic time come from wasm
/// imports.
///
/// `SystemTime` can't represent times before the epoch on this target, so
/// earlier or non-numeric wall times are treated as the epoch. A monotonic
/// reading is treated as zero unless it's a positive number.
struct HostClock;

impl Clock for HostClock {
    fn system_time(&mut self) -> SystemTime {
        let since = Duration::try_from_secs_f64(wall_ms() / 1000.0).unwrap_or_default();
        UNIX_EPOCH.checked_add(since).unwrap_or(UNIX_EPOCH)
    }

    fn monotonic(&mut self) -> Duration {
        Duration::try_from_secs_f64(monotonic_ms() / 1000.0).unwrap_or_default()
    }
}

struct State {
    engine: Option<Engine>,
    input: Vec<u8>,
    output: String,
}

static STATE: Mutex<State> = Mutex::new(State {
    engine: None,
    input: Vec::new(),
    output: String::new(),
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Keeps `result` as the output and gives 0 for success, 1 for an error.
fn finish(result: Result<String, EngineError>) -> u32 {
    let (text, status) = match result {
        Ok(text) => (text, 0),
        Err(EngineError::Thrown(exception)) => (exception.to_string(), 1),
        Err(error) => (format!("{error:?}"), 1),
    };
    state().output = text;
    status
}

/// Runs `call` with the engine and the input taken out of the state, so no
/// lock is held while the engine calls the host's clock.
fn with_engine(call: impl FnOnce(&mut Engine, &[u8]) -> Result<String, EngineError>) -> u32 {
    let (engine, input) = {
        let mut state = state();
        (state.engine.take(), std::mem::take(&mut state.input))
    };
    let Some(mut engine) = engine else {
        return finish(Err(EngineError::Failed("no engine".into())));
    };
    let result = call(&mut engine, &input);
    {
        let mut state = state();
        state.engine = Some(engine);
        state.input = input;
    }
    finish(result)
}

/// Reserves `len` bytes of input space and returns the address. The host
/// writes UTF-8 source there before calling [`eval`].
#[unsafe(no_mangle)]
pub extern "C" fn input(len: u32) -> u32 {
    let mut state = state();
    state.input.clear();
    state.input.resize(len as usize, 0);
    state.input.as_mut_ptr() as u32
}

/// Returns the address of the last UTF-8 output.
#[unsafe(no_mangle)]
pub extern "C" fn output_ptr() -> u32 {
    state().output.as_ptr() as u32
}

/// Returns the length of the last output in bytes.
#[unsafe(no_mangle)]
pub extern "C" fn output_len() -> u32 {
    state().output.len() as u32
}

/// Reports whether this build includes Intl.
#[unsafe(no_mangle)]
pub extern "C" fn has_intl() -> u32 {
    u32::from(cfg!(feature = "intl"))
}

/// Reports whether the build is optimized based on the debug assertion
/// setting. Optimization affects stack usage per level of nesting.
#[unsafe(no_mangle)]
pub extern "C" fn optimized() -> u32 {
    u32::from(!cfg!(debug_assertions))
}

/// Starts an engine with `Math.random` seeded by `seed`. Uses the host's
/// clock unless `with_clock` is 0. The output contains any error.
#[unsafe(no_mangle)]
pub extern "C" fn start(seed: u64, with_clock: u32) -> u32 {
    state().engine = None;
    let mut builder = Engine::builder().random_seed(seed);
    if with_clock != 0 {
        builder = builder.clock(HostClock);
    }
    let built = builder.build();
    let result = built.map(|engine| {
        state().engine = Some(engine);
        String::new()
    });
    finish(result)
}

/// The number of calls to the generator supplied by [`start_hashed`].
static DRAWS: AtomicU32 = AtomicU32::new(0);

/// Starts an engine with the host's clock. The output is the number of
/// calls to the `Math.random` generator during startup. When supplied, the
/// generator starts at `seed` and counts up.
///
/// `how` selects the configuration:
///
/// - 0 supplies neither a hash seed nor a generator.
/// - 1 supplies `seed` as the hash seed and also supplies the generator.
/// - 2 supplies only the generator.
#[unsafe(no_mangle)]
pub extern "C" fn start_hashed(how: u32, seed: u64) -> u32 {
    state().engine = None;
    DRAWS.store(0, Ordering::SeqCst);
    let mut builder = Engine::builder().clock(HostClock);
    if how == 1 {
        builder = builder.hash_seed(seed);
    }
    if how != 0 {
        builder = builder
            .random(move || seed.wrapping_add(u64::from(DRAWS.fetch_add(1, Ordering::SeqCst))));
    }
    let built = builder.build();
    let result = built.map(|engine| {
        state().engine = Some(engine);
        DRAWS.load(Ordering::SeqCst).to_string()
    });
    finish(result)
}

/// Returns the engine's hash seed or 0 if there is no engine.
#[unsafe(no_mangle)]
pub extern "C" fn hash_seed() -> u64 {
    state().engine.as_ref().map_or(0, Engine::hash_seed)
}

/// Requests a change to the `Atomics.wait` blocking setting and reports
/// whether blocking is allowed. This target never allows it.
#[unsafe(no_mangle)]
pub extern "C" fn set_can_block(on: u32) -> u32 {
    let mut state = state();
    let Some(engine) = state.engine.as_mut() else {
        return 0;
    };
    engine.set_can_block(on != 0);
    u32::from(engine.can_block())
}

/// Stops calls once `ms` milliseconds have passed on the host's clock.
#[unsafe(no_mangle)]
pub extern "C" fn set_deadline(ms: f64) -> u32 {
    with_engine(|engine, _| {
        engine.set_deadline(Duration::from_secs_f64(ms / 1000.0));
        Ok(String::new())
    })
}

/// Evaluates the input as a script and keeps its result as text.
#[unsafe(no_mangle)]
pub extern "C" fn eval() -> u32 {
    with_engine(|engine, input| match std::str::from_utf8(input) {
        Ok(source) => engine.eval_to_string(source),
        Err(_) => Err(EngineError::Failed("the input isn't UTF-8".into())),
    })
}

/// Runs pending jobs and delivers any `Atomics.waitAsync` results that are
/// due.
#[unsafe(no_mangle)]
pub extern "C" fn run_jobs() -> u32 {
    with_engine(|engine, _| engine.run_jobs().map(|()| String::new()))
}
