//! The REPRL loop, the engine thread, and the checks for host failures.
//! See `main.rs` for how the shim runs programs and reports crashes.

use std::backtrace::Backtrace;
use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::FileExt;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use sandbolt::{Engine, EngineError};
use sandbolt_fuzz::{Limits, Outcome, run_with};

use crate::coverage;

/// How often the watchdog looks at a run that hasn't returned yet.
const POLL: Duration = Duration::from_millis(20);

/// File descriptors assigned by Fuzzilli's `libreprl`.
const CONTROL_IN: i32 = 100;
const CONTROL_OUT: i32 = 101;
const DATA_IN: i32 = 102;
const DATA_OUT: i32 = 103;

/// Output for `fuzzilli('FUZZILLI_PRINT', text)`. If Fuzzilli provides no
/// descriptor, the text goes to stdout.
static FUZZOUT: OnceLock<Mutex<File>> = OnceLock::new();

#[derive(Clone, Copy, Debug)]
struct Config {
    limits: Limits,
    /// How long after deadline + grace a run counts as hung.
    margin: Duration,
    /// The engine thread's native stack in bytes.
    thread_stack: usize,
    /// The most resident memory the process may hold, in bytes.
    memory: usize,
    /// Whether a panic prints a backtrace after its line.
    backtrace: bool,
}

impl Config {
    fn from_env() -> Self {
        let heap = number("SANDBOLT_REPRL_HEAP", 32 << 20);
        let limits = Limits {
            heap,
            stack: number("SANDBOLT_REPRL_STACK", 256 << 10),
            deadline: Duration::from_millis(number("SANDBOLT_REPRL_DEADLINE_MS", 500) as u64),
            grace: Duration::from_millis(number("SANDBOLT_REPRL_GRACE_MS", 2000) as u64),
            module: false,
            catchable_out_of_memory: number("SANDBOLT_REPRL_CATCHABLE_OOM", 0) != 0,
            report_unhandled_rejections: number("SANDBOLT_REPRL_QUIET_REJECTIONS", 0) == 0,
        };
        Self {
            limits,
            margin: Duration::from_millis(number("SANDBOLT_REPRL_MARGIN_MS", 1000) as u64),
            thread_stack: number("SANDBOLT_REPRL_THREAD_STACK", 1 << 20),
            memory: number(
                "SANDBOLT_REPRL_MEMORY",
                heap.saturating_mul(4).saturating_add(96 << 20),
            ),
            backtrace: std::env::var_os("SANDBOLT_REPRL_BACKTRACE").is_some_and(|v| v == "1"),
        }
    }

    /// When a run that hasn't returned counts as hung.
    fn hung_after(&self) -> Duration {
        self.limits.deadline + self.limits.grace + self.margin
    }
}

fn number(name: &str, default: usize) -> usize {
    match std::env::var(name) {
        Err(_) => default,
        Ok(text) => text.trim().parse().unwrap_or_else(|_| {
            eprintln!("sandbolt-reprl: {name} takes a whole number, not {text:?}");
            std::process::exit(64)
        }),
    }
}

pub(crate) fn main() -> ExitCode {
    let config = Config::from_env();
    install_panic_hook(config.backtrace);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--reprl" => reprl(Runner::start(config)),
        [] => usage("no script given"),
        files => {
            if let Some(flag) = files.iter().find(|arg| arg.starts_with('-')) {
                usage(&format!("unknown option {flag}"));
            }
            run_files(Runner::start(config), files)
        }
    }
}

fn usage(problem: &str) -> ! {
    eprintln!("sandbolt-reprl: {problem}");
    eprintln!("usage: sandbolt-reprl --reprl | sandbolt-reprl FILE...");
    std::process::exit(64)
}

/// Prints the failure class and aborts so Fuzzilli records a crash.
fn die(class: &str, detail: impl Display) -> ! {
    let _ = io::stdout().flush();
    let line = format!("sandbolt-reprl: {class} {detail}").replace('\n', "\\n");
    eprintln!("{line}");
    std::process::abort()
}

fn install_panic_hook(backtrace: bool) {
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = if let Some(text) = payload.downcast_ref::<&str>() {
            text
        } else if let Some(text) = payload.downcast_ref::<String>() {
            text.as_str()
        } else {
            "a panic without a message"
        };
        let place = info
            .location()
            .map_or_else(|| "an unknown place".to_owned(), ToString::to_string);
        let thread = thread::current();
        let thread = thread.name().unwrap_or("an unnamed thread");
        let line = format!("sandbolt-reprl: PANIC at {place} on {thread}: {message}");
        eprintln!("{}", line.replace('\n', "\\n"));
        if backtrace {
            eprintln!("{}", Backtrace::force_capture());
        }
        let _ = io::stdout().flush();
        std::process::abort()
    }));
}

/// The engine thread and the watchdog that waits on it.
struct Runner {
    config: Config,
    jobs: mpsc::Sender<String>,
    done: mpsc::Receiver<Outcome>,
    counts: Counts,
}

/// Counts and elapsed milliseconds for each status. Every 20 runs the shim
/// appends one line of twelve numbers to the file named by
/// `SANDBOLT_REPRL_STATS`. On normal exit it writes any remaining counts
/// and times.
struct Counts {
    file: Option<File>,
    statuses: [u64; 6],
    millis: [u64; 6],
}

impl Counts {
    fn open() -> Self {
        let file = std::env::var_os("SANDBOLT_REPRL_STATS").map(|path| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap_or_else(|error| {
                    eprintln!("sandbolt-reprl: can't open {}: {error}", path.display());
                    std::process::exit(64)
                })
        });
        Self {
            file,
            statuses: [0; 6],
            millis: [0; 6],
        }
    }

    fn add(&mut self, status: u8, took: Duration) {
        if self.file.is_none() {
            return;
        }
        self.statuses[usize::from(status)] += 1;
        self.millis[usize::from(status)] += took.as_millis() as u64;
        if self.statuses.iter().sum::<u64>() >= 20 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let Some(file) = &mut self.file else {
            return;
        };
        if self.statuses == [0; 6] {
            return;
        }
        let numbers: Vec<String> = self
            .statuses
            .iter()
            .chain(&self.millis)
            .map(u64::to_string)
            .collect();
        // One write, so lines from several processes never interleave.
        let line = format!("{}\n", numbers.join(" "));
        let _ = file.write_all(line.as_bytes());
        self.statuses = [0; 6];
        self.millis = [0; 6];
    }
}

impl Runner {
    fn start(config: Config) -> Self {
        let (jobs, inbox) = mpsc::channel::<String>();
        let (outbox, done) = mpsc::channel();
        thread::Builder::new()
            .name("sandbolt".to_owned())
            .stack_size(config.thread_stack)
            .spawn(move || {
                for source in inbox {
                    let outcome = run_with(
                        &source,
                        config.limits,
                        |text| {
                            let _ = writeln!(io::stdout().lock(), "{text}");
                        },
                        |engine| setup(engine, config),
                    );
                    if outbox.send(outcome).is_err() {
                        break;
                    }
                }
            })
            .expect("the engine thread starts");
        Self {
            config,
            jobs,
            done,
            counts: Counts::open(),
        }
    }

    /// Runs a script and returns its status and outcome. Aborts if the
    /// engine violates a guarantee to the host.
    fn execute(&mut self, source: String) -> (u8, Outcome) {
        reset_peak_memory();
        let started = Instant::now();
        self.jobs
            .send(source)
            .expect("the engine thread takes the script");
        let outcome = loop {
            match self.done.recv_timeout(POLL) {
                Ok(outcome) => break outcome,
                Err(RecvTimeoutError::Timeout) => {
                    check_memory(self.config.memory, "during the run");
                    let waited = started.elapsed();
                    if waited > self.config.hung_after() {
                        die(
                            "HANG",
                            format_args!(
                                "the engine hadn't returned {} ms after the run began (deadline {} ms, grace {} ms, margin {} ms)",
                                waited.as_millis(),
                                self.config.limits.deadline.as_millis(),
                                self.config.limits.grace.as_millis(),
                                self.config.margin.as_millis(),
                            ),
                        );
                    }
                }
                Err(RecvTimeoutError::Disconnected) => panic!("the engine thread ended"),
            }
        };
        check_memory(self.config.memory, "after the run");
        let status = match &outcome {
            Outcome::Completed => 0,
            Outcome::Stopped(EngineError::Thrown(_)) => 1,
            Outcome::Stopped(EngineError::OutOfMemory { .. }) => 2,
            Outcome::Stopped(EngineError::StackOverflow { .. }) => 3,
            Outcome::Stopped(
                EngineError::DeadlineExceeded { .. } | EngineError::Interrupted { .. },
            ) => 4,
            Outcome::Stopped(_) => 5,
            Outcome::Panicked(message) => die("PANIC", message),
            Outcome::Late(by) => die(
                "LATE",
                format_args!(
                    "the engine returned {} ms after its deadline (grace {} ms)",
                    by.as_millis(),
                    self.config.limits.grace.as_millis()
                ),
            ),
        };
        self.counts.add(status, started.elapsed());
        (status, outcome)
    }
}

/// Installs the `fuzzilli` built-in in each new engine. The script's
/// `print` and `console` output goes to stdout.
fn setup(engine: &mut Engine, config: Config) -> Result<(), EngineError> {
    engine.scope(|scope| {
        let fuzzilli = scope.new_raw_function("fuzzilli", 2, move |scope, call| {
            let op = match call.args.get(0) {
                Some(op) => scope.to_string(op)?,
                None => String::new(),
            };
            match op.as_str() {
                "FUZZILLI_CRASH" => {
                    let kind = call.args.get(1).and_then(|kind| scope.as_f64(kind));
                    crash(kind.unwrap_or(0.0), config);
                }
                "FUZZILLI_PRINT" => {
                    let text = match call.args.get(1) {
                        Some(text) => scope.to_string(text)?,
                        None => String::new(),
                    };
                    fuzzout(&text);
                }
                _ => {}
            }
            scope.undefined()
        })?;
        scope.define_global("fuzzilli", fuzzilli)
    })
}

/// Triggers a host failure for a Fuzzilli startup test. See the
/// `FUZZILLI_CRASH` table in `crates/sandbolt-fuzz/fuzzilli/README.md`.
fn crash(kind: f64, config: Config) {
    match kind as i64 {
        0 => panic!("FUZZILLI_CRASH 0 asked for a panic"),
        1 => std::process::abort(),
        2 => {
            std::hint::black_box(overflow(0));
        }
        3 => {
            let limits = config.limits;
            thread::sleep(limits.deadline + limits.grace + config.margin / 2);
        }
        4 => loop {
            thread::sleep(Duration::from_secs(3600));
        },
        5 => {
            let hog = vec![1u8; config.memory + (64 << 20)].leak();
            std::hint::black_box(hog);
        }
        _ => {}
    }
}

/// Recurses until the thread's guard page stops it.
fn overflow(depth: u64) -> u64 {
    let frame = std::hint::black_box([depth; 64]);
    if std::hint::black_box(depth) == u64::MAX {
        return frame[0];
    }
    overflow(depth + 1).wrapping_add(frame[1])
}

fn fuzzout(text: &str) {
    let line = format!("{text}\n");
    match FUZZOUT.get() {
        Some(file) => {
            let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = file.write_all(line.as_bytes());
        }
        None => {
            let _ = io::stdout().lock().write_all(line.as_bytes());
        }
    }
}

/// The resident memory now and at its peak since the last reset, in bytes.
fn resident_memory() -> Option<(usize, usize)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<usize> {
        let line = status.lines().find(|line| line.starts_with(name))?;
        let kib: usize = line[name.len()..].split_whitespace().next()?.parse().ok()?;
        Some(kib * 1024)
    };
    Some((field("VmRSS:")?, field("VmHWM:")?))
}

/// Starts the peak over from the memory resident now, so each run's peak
/// is its own.
fn reset_peak_memory() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

fn check_memory(limit: usize, when: &str) {
    let Some((now, peak)) = resident_memory() else {
        return;
    };
    let mib = |bytes: usize| bytes >> 20;
    if now > limit {
        die(
            "MEMORY",
            format_args!(
                "{} MiB resident {when}, over the {} MiB limit (peak {} MiB)",
                mib(now),
                mib(limit),
                mib(peak)
            ),
        );
    }
    if peak > limit {
        die(
            "MEMORY",
            format_args!(
                "resident memory peaked at {} MiB {when}, over the {} MiB limit",
                mib(peak),
                mib(limit)
            ),
        );
    }
}

/// Speaks REPRL with Fuzzilli until it closes the control pipe.
fn reprl(mut runner: Runner) -> ExitCode {
    let mut control_in = open_fd(CONTROL_IN, false);
    let mut control_out = open_fd(CONTROL_OUT, true);
    let data_in = open_fd(DATA_IN, false);
    if let Some(file) = coverage::inherited(DATA_OUT) {
        let _ = FUZZOUT.set(Mutex::new(file));
    }
    if let Some(id) = std::env::var_os("SHM_ID") {
        let id = id.to_string_lossy();
        match coverage::map_region(&id) {
            Ok(0) => eprintln!("sandbolt-reprl: this build has no coverage instrumentation"),
            Ok(edges) => {
                println!("[COV] edge counters initialized. Shared memory: {id} with {edges} edges")
            }
            Err(error) => protocol_error(format_args!("can't map /dev/shm/{id}: {error}")),
        }
    }
    let mut helo = *b"HELO";
    if let Err(error) = control_out.write_all(&helo) {
        protocol_error(format_args!("can't send HELO: {error}"));
    }
    if let Err(error) = control_in.read_exact(&mut helo) {
        protocol_error(format_args!("no HELO came back: {error}"));
    }
    if &helo != b"HELO" {
        protocol_error(format_args!("got {helo:?} instead of HELO"));
    }
    loop {
        let mut action = [0u8; 4];
        match control_in.read_exact(&mut action) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => {
                runner.counts.flush();
                return ExitCode::SUCCESS;
            }
            Err(error) => protocol_error(format_args!("can't read the next action: {error}")),
        }
        if &action != b"exec" {
            protocol_error(format_args!("unknown action {action:?}"));
        }
        let mut size = [0u8; 8];
        if let Err(error) = control_in.read_exact(&mut size) {
            protocol_error(format_args!("can't read the script's size: {error}"));
        }
        let size = usize::try_from(u64::from_ne_bytes(size))
            .unwrap_or_else(|_| protocol_error("the script's size doesn't fit in memory"));
        let mut script = vec![0; size];
        if let Err(error) = data_in.read_exact_at(&mut script, 0) {
            protocol_error(format_args!("can't read the script: {error}"));
        }
        let source = String::from_utf8(script)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        let (status, _) = runner.execute(source);
        let _ = io::stdout().flush();
        let status = i32::from(status) << 8;
        if let Err(error) = control_out.write_all(&status.to_ne_bytes()) {
            protocol_error(format_args!("can't send the status: {error}"));
        }
        coverage::__sanitizer_cov_reset_edgeguards();
    }
}

/// Opens one of Fuzzilli's pipes or its script file again through
/// `/dev/fd`. Pipes have no offset, and the script is read at offset 0.
fn open_fd(fd: i32, write: bool) -> File {
    OpenOptions::new()
        .read(!write)
        .write(write)
        .open(format!("/dev/fd/{fd}"))
        .unwrap_or_else(|error| {
            protocol_error(format_args!(
                "can't open fd {fd} ({error}). Fuzzilli starts it with --reprl"
            ))
        })
}

fn protocol_error(problem: impl Display) -> ! {
    eprintln!("sandbolt-reprl: {problem}");
    std::process::exit(1)
}

/// Runs each file as one execution and says how it ended. The exit code is
/// the last run's status.
fn run_files(mut runner: Runner, files: &[String]) -> ExitCode {
    let mut last = 0;
    for path in files {
        let source = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => usage(&format!("{path}: {error}")),
        };
        let started = Instant::now();
        let (status, outcome) = runner.execute(source);
        eprintln!(
            "{path}: {outcome} (status {status}, {} ms)",
            started.elapsed().as_millis()
        );
        last = status;
    }
    runner.counts.flush();
    ExitCode::from(last)
}
