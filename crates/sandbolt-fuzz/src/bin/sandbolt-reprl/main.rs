//! Runs Sandbolt as a Fuzzilli target over REPRL.
//!
//! ```sh
//! sandbolt-reprl --reprl     # as Fuzzilli starts it, speaking REPRL on fds 100 to 103
//! sandbolt-reprl FILE...     # runs each file the same way and says how it ended
//! ```
//!
//! Each execution runs in a new engine through [`sandbolt_fuzz::run_with`],
//! on one long-lived thread with a small native stack, and gets a
//! `fuzzilli(op, arg)` builtin, as in Fuzzilli's other targets. A run that
//! broke the engine's promise to its host prints one line on stderr,
//! `sandbolt-reprl: CLASS detail`, and aborts, so Fuzzilli files it as a
//! crash. `crates/sandbolt-fuzz/fuzzilli/README.md` lists the classes, the
//! statuses of other runs and the variables that set the limits.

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
