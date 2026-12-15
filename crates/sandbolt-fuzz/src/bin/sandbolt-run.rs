//! Runs JavaScript files under limits and says how each ended.
//!
//! ```sh
//! sandbolt-run [--heap BYTES] [--stack BYTES] [--deadline-ms N] [--grace-ms N]
//!              [--thread-stack BYTES] [--module] [--catchable-oom]
//!              [--quiet-rejections] [--quiet] [-e SOURCE] [FILE]...
//! ```
//!
//! `--thread-stack` runs the engine on a thread with that much native stack,
//! as a host does that keeps scripts off its main thread (2 MiB is Rust's
//! default for a spawned thread, and 1 MiB the default on wasm32).
//!
//! `--catchable-oom` lets the script catch the out-of-memory error, as
//! `EngineBuilder::catchable_out_of_memory` does, and `--quiet-rejections`
//! lets a call end without error with a rejection no handler took, as
//! `EngineBuilder::report_unhandled_rejections(false)` does.
//!
//! The exit code is 0 when every run ended cleanly, 2 for a missed deadline,
//! and 101 for a panic in the engine, whether a call returned it as
//! `EngineError::Internal` or it unwound. A native stack overflow kills the
//! process with SIGSEGV or SIGABRT.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use sandbolt_fuzz::{Limits, Outcome, peak_rss, run};

fn main() -> ExitCode {
    let mut limits = Limits::default();
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut quiet = false;
    let mut thread_stack = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> usize {
            let text = args
                .next()
                .unwrap_or_else(|| usage(&format!("{name} takes a number")));
            text.parse()
                .unwrap_or_else(|_| usage(&format!("{name} takes a number")))
        };
        match arg.as_str() {
            "--heap" => limits.heap = number("--heap"),
            "--stack" => limits.stack = number("--stack"),
            "--deadline-ms" => {
                limits.deadline = Duration::from_millis(number("--deadline-ms") as u64)
            }
            "--grace-ms" => limits.grace = Duration::from_millis(number("--grace-ms") as u64),
            "--thread-stack" => thread_stack = Some(number("--thread-stack")),
            "--module" => limits.module = true,
            "--catchable-oom" => limits.catchable_out_of_memory = true,
            "--quiet-rejections" => limits.report_unhandled_rejections = false,
            "--quiet" => quiet = true,
            "-e" => {
                let source = args.next().unwrap_or_else(|| usage("-e takes a script"));
                sources.push(("-e".to_owned(), source));
            }
            flag if flag.starts_with("--") => usage(&format!("unknown option {flag}")),
            path => match std::fs::read(path) {
                Ok(bytes) => sources.push((
                    path.to_owned(),
                    String::from_utf8_lossy(&bytes).into_owned(),
                )),
                Err(error) => usage(&format!("{path}: {error}")),
            },
        }
    }
    if sources.is_empty() {
        usage("no script given");
    }
    match thread_stack {
        None => run_all(sources, limits, quiet),
        Some(bytes) => std::thread::Builder::new()
            .stack_size(bytes)
            .spawn(move || run_all(sources, limits, quiet))
            .expect("the thread starts")
            .join()
            .expect("the thread ends"),
    }
}

fn run_all(sources: Vec<(String, String)>, limits: Limits, quiet: bool) -> ExitCode {
    let mut code = 0;
    for (name, source) in &sources {
        let started = Instant::now();
        let outcome = run(source, limits, move |text| {
            if !quiet {
                println!("{text}");
            }
        });
        let rss = peak_rss().map_or(String::new(), |bytes| {
            format!(", peak RSS {} MiB", bytes >> 20)
        });
        eprintln!("{name}: {outcome} ({:?}{rss})", started.elapsed());
        match outcome {
            Outcome::Panicked(_) => code = 101,
            Outcome::Late(_) if code == 0 => code = 2,
            _ => {}
        }
    }
    ExitCode::from(code)
}

fn usage(problem: &str) -> ! {
    eprintln!("sandbolt-run: {problem}");
    eprintln!(
        "usage: sandbolt-run [--heap BYTES] [--stack BYTES] [--deadline-ms N] [--grace-ms N] [--thread-stack BYTES] [--module] [--catchable-oom] [--quiet-rejections] [--quiet] [-e SOURCE] [FILE]..."
    );
    std::process::exit(64);
}
