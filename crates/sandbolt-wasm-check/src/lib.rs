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
    /// The host's wall time in milliseconds since the epoch, as `Date.now()`.
    safe fn wall_ms() -> f64;
    /// The host's monotonic time in milliseconds, as `performance.now()`.
    safe fn monotonic_ms() -> f64;
}

/// The host's clock, read through the imports. `SystemTime` can't hold a
/// time before the epoch on this target, so an earlier wall time, or one
/// that isn't a number, reads as the epoch. A monotonic reading that isn't
/// a positive number reads as zero.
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

/// Makes room for `len` bytes of input and gives their address, where the
/// host writes UTF-8 source before calling [`eval`].
#[unsafe(no_mangle)]
pub extern "C" fn input(len: u32) -> u32 {
    let mut state = state();
    state.input.clear();
    state.input.resize(len as usize, 0);
    state.input.as_mut_ptr() as u32
}

/// The address of the last output, UTF-8.
#[unsafe(no_mangle)]
pub extern "C" fn output_ptr() -> u32 {
    state().output.as_ptr() as u32
}

/// The length in bytes of the last output.
#[unsafe(no_mangle)]
pub extern "C" fn output_len() -> u32 {
    state().output.len() as u32
}

/// Whether this build has Intl.
#[unsafe(no_mangle)]
pub extern "C" fn has_intl() -> u32 {
    u32::from(cfg!(feature = "intl"))
}

/// Whether this build is optimized, which its stack use per level of
/// nesting depends on.
#[unsafe(no_mangle)]
pub extern "C" fn optimized() -> u32 {
    u32::from(!cfg!(debug_assertions))
}

/// Starts a new engine whose `Math.random` draws from `seed`, with the
/// host's clock unless `with_clock` is 0. The output is the error, if any.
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

/// The calls a source that [`start_hashed`] gave the engine has had.
static DRAWS: AtomicU32 = AtomicU32::new(0);

/// Starts a new engine with the host's clock and a hash seed the way `how`
/// says: 0 sets neither a hash seed nor a `Math.random` source, 1 sets the
/// hash seed `seed` as well as a source, and 2 sets only a source, which
/// gives `seed` and then counts up from it. The output is how many times the
/// source was called as the engine started.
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

/// The engine's hash seed, or 0 without an engine.
#[unsafe(no_mangle)]
pub extern "C" fn hash_seed() -> u64 {
    state().engine.as_ref().map_or(0, Engine::hash_seed)
}

/// Lets `Atomics.wait` block, which this target never allows, and gives
/// whether it may.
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

/// Runs pending jobs, delivering `Atomics.waitAsync` results whose time
/// has come.
#[unsafe(no_mangle)]
pub extern "C" fn run_jobs() -> u32 {
    with_engine(|engine, _| engine.run_jobs().map(|()| String::new()))
}
