//! Runs scripts the way a careful host would, under a heap cap, a stack
//! budget and a deadline, and classifies how each run ended. The fuzzing
//! harnesses and the `sandbolt-run` reproducer tool share it.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sandbolt::{Engine, EngineError, EvalOptions};

/// The limits one run gets.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The heap cap in bytes.
    pub heap: usize,
    /// The stack budget in bytes.
    pub stack: usize,
    /// How long the script may run before the watchdog asks it to stop.
    pub deadline: Duration,
    /// How long after the stop request the engine has to return. A run
    /// that takes longer ignored its deadline.
    pub grace: Duration,
    /// Whether the source is a module.
    pub module: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            heap: 32 << 20,
            stack: 256 << 10,
            deadline: Duration::from_millis(500),
            grace: Duration::from_millis(1000),
            module: false,
        }
    }
}

/// How a run ended.
#[derive(Debug)]
pub enum Outcome {
    /// The script and its jobs finished.
    Completed,
    /// The script threw, or a limit ended it cleanly.
    Stopped(EngineError),
    /// The engine panicked. A host without `catch_unwind` dies here.
    Panicked(String),
    /// The engine returned, but only this long after the stop request.
    Late(Duration),
}

impl Outcome {
    /// Whether the run broke the engine's promise to its host.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Panicked(_) | Self::Late(_))
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Completed => f.write_str("completed"),
            Self::Stopped(error) => write!(f, "stopped: {error:?}"),
            Self::Panicked(message) => write!(f, "PANIC: {message}"),
            Self::Late(by) => write!(f, "LATE: returned {by:?} after the stop request"),
        }
    }
}

/// Runs `source` in a new engine under `limits`. `print` receives the
/// script's `print` output. A run that never returns is left to the
/// caller's own timeout, since nothing in the process can end it.
pub fn run(source: &str, limits: Limits, print: impl FnMut(&str) + Send + 'static) -> Outcome {
    run_with(source, limits, |engine| {
        engine.set_print_callback(Box::new(print));
        Ok(())
    })
}

/// Runs `source` like [`run`], in an engine that `setup` prepares first,
/// for a harness that installs its own globals.
pub fn run_with(
    source: &str,
    limits: Limits,
    setup: impl FnOnce(&mut Engine) -> Result<(), EngineError>,
) -> Outcome {
    let built = Engine::builder()
        .heap_limit(limits.heap)
        .stack_limit(limits.stack)
        .random_seed(1)
        .time_zone("UTC")
        .build();
    let mut engine = match built {
        Ok(engine) => engine,
        Err(error) => return Outcome::Stopped(error),
    };
    if let Err(error) = setup(&mut engine) {
        return Outcome::Stopped(error);
    }
    let stop = engine.interrupt_handle();
    let (done, finished) = mpsc::channel::<()>();
    let deadline = limits.deadline;
    let watchdog = thread::spawn(move || {
        if finished.recv_timeout(deadline).is_err() {
            stop.interrupt();
            Some(Instant::now())
        } else {
            None
        }
    });
    let options = EvalOptions::default()
        .with_filename("fuzz.js")
        .with_module(limits.module);
    let result = catch_unwind(AssertUnwindSafe(|| {
        engine.eval(source, options)?;
        engine.run_jobs()
    }));
    let returned = Instant::now();
    drop(done);
    let asked = watchdog.join().ok().flatten();
    let outcome = match result {
        Err(payload) => Outcome::Panicked(panic_message(&*payload)),
        Ok(result) => match asked {
            Some(asked) if returned.saturating_duration_since(asked) > limits.grace => {
                Outcome::Late(returned.saturating_duration_since(asked))
            }
            _ => match result {
                Ok(()) => Outcome::Completed,
                Err(error) => Outcome::Stopped(error),
            },
        },
    };
    if matches!(outcome, Outcome::Panicked(_)) {
        // A panic leaves the engine in no promised state. A host drops it.
        drop(engine);
        return outcome;
    }
    // However the run ended, the host may go on using the engine.
    let aftermath = catch_unwind(AssertUnwindSafe(|| {
        engine.clear_interrupt();
        // The script's pending jobs stay queued, since they may never end.
        let _ = engine.eval_to_string("[typeof Object, 1 + 1].join()", EvalOptions::default());
        engine.collect_garbage();
        engine.heap_used()
    }));
    // The engine drops outside catch_unwind on purpose, as a host's would.
    drop(engine);
    match aftermath {
        Err(payload) => {
            let message = panic_message(&*payload);
            Outcome::Panicked(format!("after the run ({outcome}): {message}"))
        }
        Ok(_) => outcome,
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic without a message".to_owned()
    }
}

/// The most memory this process has held, in bytes, where the system says.
pub fn peak_rss() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kib: usize = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}
