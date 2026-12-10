//! Runs Sandbolt as a Fuzzilli target over REPRL.
//!
//! ```sh
//! sandbolt-reprl --reprl     # as Fuzzilli starts it, speaking REPRL on fds 100 to 103
//! sandbolt-reprl FILE...     # runs each file the same way and says how it ended
//! ```
//!
//! Each execution runs in a new engine through [`sandbolt_fuzz::run_with`],
//! on one long-lived thread with a small native stack. The script gets a
//! `fuzzilli(op, arg)` builtin, as in Fuzzilli's other targets.
//! `fuzzilli('FUZZILLI_PRINT', text)` writes a line to Fuzzilli on fd 103,
//! and `fuzzilli('FUZZILLI_CRASH', n)` breaks the host on purpose, to show
//! that each kind of failure is caught:
//!
//! | n | Failure | Ends with |
//! |---|---|---|
//! | 0 | a Rust panic in a host function | `PANIC` |
//! | 1 | an abort | SIGABRT |
//! | 2 | a native stack overflow in Rust | SIGSEGV or SIGABRT |
//! | 3 | host work that returns after the grace | `LATE` |
//! | 4 | host work that never returns | `HANG` |
//! | 5 | host memory over the limit | `MEMORY` |
//!
//! These limits come from the environment, in bytes or milliseconds:
//!
//! | Variable | Default | What it sets |
//! |---|---|---|
//! | `SANDBOLT_REPRL_HEAP` | 33554432 (32 MiB) | The heap cap |
//! | `SANDBOLT_REPRL_STACK` | 262144 (256 KiB) | The stack budget |
//! | `SANDBOLT_REPRL_DEADLINE_MS` | 500 | When the watchdog asks the script to stop |
//! | `SANDBOLT_REPRL_GRACE_MS` | 2000 | How long the engine then has to return |
//! | `SANDBOLT_REPRL_MARGIN_MS` | 1000 | How much longer before a run counts as hung |
//! | `SANDBOLT_REPRL_THREAD_STACK` | 1048576 (1 MiB) | The engine thread's native stack |
//! | `SANDBOLT_REPRL_MEMORY` | 4 × heap + 96 MiB | The most resident memory the process may hold |
//! | `SANDBOLT_REPRL_BACKTRACE` | unset | Set to 1 to print a backtrace after a panic |
//! | `SANDBOLT_REPRL_STATS` | unset | A file that gets a line of counts per 100 runs |
//!
//! A run that broke the engine's promise to its host prints one line on
//! stderr, `sandbolt-reprl: CLASS detail`, and aborts, so Fuzzilli files it
//! as a crash. The classes are `PANIC` (with the panic's location), `LATE`
//! (the engine returned later than the grace after the stop request),
//! `HANG` (it hadn't returned by deadline + grace + margin) and `MEMORY`
//! (resident memory over the limit, during a run, at its peak or after it).
//! A native stack overflow kills the process with a signal.
//!
//! Other runs end with a status: 0 when the script and its jobs finished,
//! 1 for an uncaught exception, 2 when the heap cap stopped it, 3 for the
//! stack budget, 4 for the deadline and 5 for another engine error. Each
//! line in the `SANDBOLT_REPRL_STATS` file counts the runs that ended with
//! each of these six statuses, in that order, and several processes can
//! share the file.

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod coverage;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod shim;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn main() -> std::process::ExitCode {
    shim::main()
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn main() {
    eprintln!("sandbolt-reprl runs on 64-bit Linux only");
    std::process::exit(1);
}
