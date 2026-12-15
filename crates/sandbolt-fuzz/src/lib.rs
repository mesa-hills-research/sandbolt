//! Runs scripts and classifies each outcome. The host sets a heap cap, a
//! stack budget, and a deadline. The fuzzing harnesses and the
//! `sandbolt-run` reproducer share this code.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use sandbolt::{Engine, EngineError, Source};

/// Limits for a single run.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The heap cap in bytes.
    pub heap: usize,
    /// The stack budget in bytes.
    pub stack: usize,
    /// How long the script may run before the engine's deadline stops it.
    pub deadline: Duration,
    /// Time the engine has to return after the deadline. A later return
    /// counts as a missed deadline.
    pub grace: Duration,
    /// Whether the source is a module.
    pub module: bool,
    /// Whether to simulate a host that lets scripts catch out-of-memory
    /// errors and keep running at the heap cap.
    pub catchable_out_of_memory: bool,
    /// Whether unhandled promise rejections at the end of a call fail that
    /// call. Enabled by default.
    pub report_unhandled_rejections: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            heap: 32 << 20,
            stack: 256 << 10,
            deadline: Duration::from_millis(500),
            grace: Duration::from_millis(1000),
            module: false,
            catchable_out_of_memory: false,
            report_unhandled_rejections: true,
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
    /// A panic in the engine indicates a bug in Sandbolt. This includes
    /// both [`EngineError::Internal`] and a panic that unwinds into the
    /// host.
    Panicked(String),
    /// The engine returned, but only this long after its deadline.
    Late(Duration),
}

impl Outcome {
    /// Returns whether the engine panicked or exceeded the grace period.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Panicked(_) | Self::Late(_))
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Completed => f.write_str("completed"),
            Self::Stopped(EngineError::Thrown(exception)) => write!(f, "stopped: {exception}"),
            Self::Stopped(EngineError::OutOfMemory { .. }) => f.write_str("stopped: OutOfMemory"),
            Self::Stopped(EngineError::StackOverflow { .. }) => {
                f.write_str("stopped: StackOverflow")
            }
            Self::Stopped(EngineError::DeadlineExceeded { .. }) => {
                f.write_str("stopped: DeadlineExceeded")
            }
            Self::Stopped(EngineError::Interrupted { .. }) => f.write_str("stopped: Interrupted"),
            Self::Stopped(error) => write!(f, "stopped: {error}"),
            Self::Panicked(message) => write!(f, "PANIC: {message}"),
            Self::Late(by) => write!(f, "LATE: returned {by:?} after the deadline"),
        }
    }
}

/// Runs `source` in a new engine under `limits`. The `print` callback
/// receives each line the script logs through `console` or `print`. If the
/// run hangs, nothing in the process can stop it. The caller must enforce a
/// separate timeout.
pub fn run(source: &str, limits: Limits, print: impl FnMut(&str) + Send + 'static) -> Outcome {
    run_with(source, limits, print, |_| Ok(()))
}

/// Runs `source` like [`run`] but first calls `setup` so the harness can
/// install its own globals.
pub fn run_with(
    source: &str,
    limits: Limits,
    mut print: impl FnMut(&str) + Send + 'static,
    setup: impl FnOnce(&mut Engine) -> Result<(), EngineError>,
) -> Outcome {
    let built = Engine::builder()
        .heap_limit(limits.heap)
        .stack_limit(limits.stack)
        .catchable_out_of_memory(limits.catchable_out_of_memory)
        .report_unhandled_rejections(limits.report_unhandled_rejections)
        .random_seed(1)
        .time_zone("UTC")
        .console(move |_, line| print(line))
        .build();
    let mut engine = match built {
        Ok(engine) => engine,
        Err(error) => return stopped(error),
    };
    // Test suites and fuzzers' seeds call `print`.
    let prepared = engine
        .run("globalThis.print = (...values) => console.log(...values);")
        .and_then(|()| setup(&mut engine));
    if let Err(error) = prepared {
        return stopped(error);
    }
    engine.set_deadline(limits.deadline);
    let due = Instant::now() + limits.deadline;
    let result = catch_unwind(AssertUnwindSafe(|| {
        if limits.module {
            engine.eval_module("fuzz.js", source)
        } else {
            engine.run(Source::new(source).name("fuzz.js"))
        }
    }));
    let late = Instant::now().saturating_duration_since(due);
    let outcome = match result {
        Err(payload) => Outcome::Panicked(panic_message(&*payload)),
        Ok(Err(EngineError::Internal { message })) => Outcome::Panicked(message),
        Ok(_) if late > limits.grace => Outcome::Late(late),
        Ok(Ok(())) => Outcome::Completed,
        Ok(Err(error)) => Outcome::Stopped(error),
    };
    if matches!(outcome, Outcome::Panicked(_)) {
        // After a panic the host can no longer rely on the engine's state.
        drop(engine);
        return outcome;
    }
    // After any other outcome the host can still use the engine. Keep the
    // deadline short in case pending jobs never finish.
    let aftermath = catch_unwind(AssertUnwindSafe(|| {
        engine.clear_interrupt();
        engine.set_deadline(Duration::from_millis(50));
        let read = engine.eval_to_string("[typeof Object, 1 + 1].join()");
        let collected = engine.collect_garbage();
        // The engine drops next, so its deadline needs no clearing, and the
        // last call is one whose result is read.
        engine.heap_used();
        [read.err(), collected.err()]
            .into_iter()
            .flatten()
            .find_map(|error| match error {
                EngineError::Internal { message } => Some(message),
                _ => None,
            })
    }));
    // The engine drops outside catch_unwind on purpose, as a host's would.
    drop(engine);
    let message = match aftermath {
        Err(payload) => panic_message(&*payload),
        Ok(Some(message)) => message,
        Ok(None) => return outcome,
    };
    Outcome::Panicked(format!("after the run ({outcome}): {message}"))
}

/// How a run that ended with `error` before the script ran went. The error
/// of a panic in the engine is a failure, as the panic is.
fn stopped(error: EngineError) -> Outcome {
    match error {
        EngineError::Internal { message } => Outcome::Panicked(message),
        error => Outcome::Stopped(error),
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

/// Returns the process's peak resident memory in bytes if the system
/// reports it.
pub fn peak_rss() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kib: usize = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

#[cfg(test)]
mod tests {
    use sandbolt_runtime::internal::panics::{PanicPoint, panic_at};

    use super::*;

    #[test]
    fn an_engine_panic_that_a_call_returns_is_a_failure() {
        let outcome = run_with(
            "1",
            Limits::default(),
            |_| {},
            |_| {
                panic_at(Some(PanicPoint::Call));
                Ok(())
            },
        );
        panic_at(None);
        let planted = "a planted panic at Call";
        assert!(
            matches!(&outcome, Outcome::Panicked(message) if message == planted),
            "{outcome}"
        );
        assert!(outcome.is_failure());
    }
}
