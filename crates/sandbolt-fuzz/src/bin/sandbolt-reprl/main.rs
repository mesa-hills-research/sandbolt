//! Runs Sandbolt as a Fuzzilli target over REPRL.
//!
//! ```sh
//! sandbolt-reprl --reprl     # as Fuzzilli starts it, speaking REPRL on fds 100 to 103
//! sandbolt-reprl FILE...     # runs each file the same way and says how it ended
//! ```
//!
//! One long-lived thread with a small native stack runs every program. Each
//! run uses [`sandbolt_fuzz::run_with`] to create a new engine with a
//! `fuzzilli(op, arg)` built-in as in other Fuzzilli targets.
//!
//! If the engine violates a guarantee to the host, the shim prints
//! `sandbolt-reprl: CLASS detail` on one line to stderr and aborts.
//! Fuzzilli records the run as a crash. See
//! `crates/sandbolt-fuzz/fuzzilli/README.md` for the failure classes, other
//! exit statuses, and environment variables that set the limits.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod coverage;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod shim;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> std::process::ExitCode {
    shim::main()
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("sandbolt-reprl runs on x86-64 Linux only");
    std::process::exit(1);
}
