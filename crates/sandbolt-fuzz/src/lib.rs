//! Runs scripts the way a careful host would, under a heap cap, a stack
//! budget and a deadline, and classifies how each run ended. The fuzzing
//! harnesses and the `sandbolt-run` reproducer tool share it.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use sandbolt::{Engine, EngineError, Source};

/// The limits one run gets.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The heap cap in bytes.
    pub heap: usize,
    /// The stack budget in bytes.
    pub stack: usize,
    /// How long the script may run before the engine's deadline stops it.
    pub deadline: Duration,
    /// How long after the deadline the engine has to return. A run that
    /// takes longer ignored its deadline.
    pub grace: Duration,
    /// Whether the source is a module.
    pub module: bool,
    /// Whether the script can catch the out-of-memory error and go on at
    /// the heap's brim, where a host that turns this on runs it.
    pub catchable_out_of_memory: bool,
    /// Whether a rejection no handler took by the end of the call is the
    /// call's error, as it is by default.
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
    /// The engine panicked, which is a bug in Sandbolt. A call returns it
    /// as [`EngineError::Internal`], and a panic that unwinds into the host
    /// counts too.
    Panicked(String),
    /// The engine returned, but only this long after its deadline.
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

/// Runs `source` in a new engine under `limits`. `print` receives each
/// line the script logs through `console` or `print`. A run that never
/// returns is left to the caller's own timeout, since nothing in the
/// process can end it.
pub fn run(source: &str, limits: Limits, print: impl FnMut(&str) + Send + 'static) -> Outcome {
    run_with(source, limits, print, |_| Ok(()))
}

/// Runs `source` like [`run`], in an engine that `setup` prepares first,
/// for a harness that installs its own globals.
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
        // A panic leaves the engine in no promised state. A host drops it.
        drop(engine);
        return outcome;
    }
    // However the run ended, the host may go on using the engine. The
    // script's pending jobs may never end, so the deadline stays short.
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

/// The most memory this process has held, in bytes, where the system says.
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
