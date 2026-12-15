//! Runs `sandbolt-reprl` as Fuzzilli would, and shows that each oracle fires.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

const SIGABRT: i32 = 6;
const SIGSEGV: i32 = 11;

fn shim() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_sandbolt-reprl") {
        return path.into();
    }
    // A compiler wrapper that uses a POSIX shell drops this variable
    // because its name isn't a valid shell name. Cargo builds the binary
    // beside `deps`.
    let test = std::env::current_exe().unwrap();
    test.parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("sandbolt-reprl")
}

/// Gives the shim short limits, so the late and hung runs end quickly, and
/// none of the caller's shim settings or coverage region.
fn with_limits(command: &mut Command) -> &mut Command {
    for (name, _) in std::env::vars_os() {
        if name == "SHM_ID" || name.to_string_lossy().starts_with("SANDBOLT_REPRL_") {
            command.env_remove(name);
        }
    }
    command
        .env("SANDBOLT_REPRL_DEADLINE_MS", "100")
        .env("SANDBOLT_REPRL_GRACE_MS", "300")
        .env("SANDBOLT_REPRL_MARGIN_MS", "400")
        .env("SANDBOLT_REPRL_MEMORY", (96 << 20).to_string())
}

/// A folder of its own for one test, empty at the start.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sandbolt-reprl-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_file(name: &str, source: &str) -> Output {
    let dir = scratch(name);
    let path = dir.join("case.js");
    fs::write(&path, source).unwrap();
    let output = with_limits(&mut Command::new(shim()))
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    output
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn each_ending_has_its_status() {
    for (source, code) in [
        ("1 + 1", 0),
        ("throw 42", 1),
        ("new ArrayBuffer(64 * 1024 * 1024)", 2),
        ("function f() { f() } f()", 3),
        ("for (;;) {}", 4),
        // A rejection nothing handled is the call's error.
        ("Promise.resolve().then(() => { throw 1 }); 0", 1),
        (
            "Promise.resolve().then(() => { throw 1 }).catch(() => {}); 0",
            0,
        ),
    ] {
        let output = run_file("status", source);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{source}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn quiet_rejections_end_the_call_without_error() {
    let dir = scratch("quiet");
    let path = dir.join("case.js");
    fs::write(&path, "Promise.resolve().then(() => { throw 1 }); 0").unwrap();
    let output = with_limits(&mut Command::new(shim()))
        .env("SANDBOLT_REPRL_QUIET_REJECTIONS", "1")
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
}

#[test]
fn the_stats_file_counts_each_status() {
    let dir = scratch("stats");
    let mut command = Command::new(shim());
    for (name, source) in [("a.js", "1"), ("b.js", "throw 1"), ("c.js", "for (;;) {}")] {
        fs::write(dir.join(name), source).unwrap();
        command.arg(dir.join(name));
    }
    let stats = dir.join("stats");
    fs::write(&stats, "1 0 0 0 0 0\n").unwrap();
    let output = with_limits(&mut command)
        .env("SANDBOLT_REPRL_STATS", &stats)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4), "{}", stderr(&output));
    let lines = fs::read_to_string(&stats).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let lines: Vec<&str> = lines.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], "1 0 0 0 0 0");
    let numbers: Vec<u64> = lines[1].split(' ').map(|n| n.parse().unwrap()).collect();
    assert_eq!(numbers[..6], [1, 1, 0, 0, 1, 0], "{lines:?}");
    // The deadline run took at least its 100 ms, and absent statuses took none.
    assert!(numbers[10] >= 100, "{lines:?}");
    assert_eq!(
        [numbers[8], numbers[9], numbers[11]],
        [0, 0, 0],
        "{lines:?}"
    );
}

/// Asserts that the run aborted after the class line.
fn assert_class(output: &Output, class: &str) {
    let text = stderr(output);
    assert_eq!(output.status.signal(), Some(SIGABRT), "{text}");
    assert!(
        text.lines()
            .any(|line| line.starts_with(&format!("sandbolt-reprl: {class} "))),
        "no {class} line in {text:?}"
    );
}

#[test]
fn a_panic_aborts_with_its_location() {
    let output = run_file("panic", "fuzzilli('FUZZILLI_CRASH', 0)");
    assert_class(&output, "PANIC");
    assert!(stderr(&output).contains("shim.rs:"), "{}", stderr(&output));
}

#[test]
fn an_abort_and_a_native_stack_overflow_end_with_a_signal() {
    let output = run_file("abort", "fuzzilli('FUZZILLI_CRASH', 1)");
    assert_eq!(output.status.signal(), Some(SIGABRT), "{}", stderr(&output));
    let output = run_file("overflow", "fuzzilli('FUZZILLI_CRASH', 2)");
    let signal = output.status.signal();
    assert!(
        matches!(signal, Some(SIGABRT | SIGSEGV)),
        "{signal:?}: {}",
        stderr(&output)
    );
}

#[test]
fn a_late_return_aborts() {
    assert_class(&run_file("late", "fuzzilli('FUZZILLI_CRASH', 3)"), "LATE");
}

#[test]
fn a_run_that_never_returns_aborts() {
    assert_class(&run_file("hang", "fuzzilli('FUZZILLI_CRASH', 4)"), "HANG");
}

#[test]
fn host_memory_over_the_limit_aborts() {
    assert_class(
        &run_file("memory", "fuzzilli('FUZZILLI_CRASH', 5)"),
        "MEMORY",
    );
}

/// Fuzzilli's side of REPRL, through named pipes and files that bash
/// opens for the shim as fds 100 to 103.
struct Fuzzilli {
    child: Child,
    control_out: File,
    control_in: File,
    data: PathBuf,
    fuzzout: PathBuf,
    dir: PathBuf,
}

impl Fuzzilli {
    fn start(name: &str, shm: Option<&str>) -> Self {
        let dir = scratch(name);
        let path = |name: &str| dir.join(name);
        for fifo in ["control-in", "control-out"] {
            let made = Command::new("mkfifo").arg(path(fifo)).status().unwrap();
            assert!(made.success());
        }
        File::create(path("data")).unwrap();
        File::create(path("fuzzout")).unwrap();
        // dash reads `100<` as an argument, so this takes bash.
        let mut command = Command::new("bash");
        with_limits(&mut command);
        if let Some(id) = shm {
            command.env("SHM_ID", id);
        }
        let child = command
            .arg("-c")
            .arg(r#"exec "$0" --reprl 100<"$1" 101>"$2" 102<"$3" 103>>"$4""#)
            .arg(shim())
            .arg(path("control-in"))
            .arg(path("control-out"))
            .arg(path("data"))
            .arg(path("fuzzout"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // bash opens fd 100 first, then 101, so the pipes open in that order here.
        let control_out = OpenOptions::new()
            .write(true)
            .open(path("control-in"))
            .unwrap();
        let mut control_in = File::open(path("control-out")).unwrap();
        let mut helo = [0; 4];
        control_in.read_exact(&mut helo).unwrap();
        assert_eq!(&helo, b"HELO");
        let mut reprl = Self {
            child,
            control_out,
            control_in,
            data: path("data"),
            fuzzout: path("fuzzout"),
            dir,
        };
        reprl.control_out.write_all(b"HELO").unwrap();
        reprl
    }

    /// Runs a script and returns the status word, or `None` once the shim
    /// is gone.
    fn exec(&mut self, source: &str) -> Option<i32> {
        fs::write(&self.data, source).unwrap();
        self.control_out.write_all(b"exec").unwrap();
        self.control_out
            .write_all(&(source.len() as u64).to_ne_bytes())
            .unwrap();
        let mut status = [0; 4];
        self.control_in.read_exact(&mut status).ok()?;
        Some(i32::from_ne_bytes(status))
    }

    fn finish(self) -> Output {
        drop(self.control_out);
        let output = self.child.wait_with_output().unwrap();
        fs::remove_dir_all(&self.dir).unwrap();
        output
    }
}

#[test]
fn reprl_runs_scripts_and_reports_each_status() {
    let mut fuzzilli = Fuzzilli::start("loop", None);
    assert_eq!(fuzzilli.exec("1 + 1"), Some(0));
    assert_eq!(fuzzilli.exec("throw 42"), Some(1 << 8));
    assert_eq!(
        fuzzilli.exec("fuzzilli('FUZZILLI_PRINT', 'Hello World!')"),
        Some(0)
    );
    assert_eq!(fuzzilli.exec("print('to stdout')"), Some(0));
    assert_eq!(fuzzilli.exec("for (;;) {}"), Some(4 << 8));
    assert_eq!(fuzzilli.exec("globalThis.leftover = 1; 0"), Some(0));
    // Each execution starts from a new engine.
    assert_eq!(fuzzilli.exec("if (globalThis.leftover) throw 1"), Some(0));
    let fuzzout = fs::read_to_string(&fuzzilli.fuzzout).unwrap();
    assert_eq!(fuzzout, "Hello World!\n");
    let output = fuzzilli.finish();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "to stdout\n");
}

#[test]
fn reprl_dies_with_a_crashing_script() {
    let mut fuzzilli = Fuzzilli::start("crash", None);
    assert_eq!(fuzzilli.exec("0"), Some(0));
    assert_eq!(fuzzilli.exec("fuzzilli('FUZZILLI_CRASH', 0)"), None);
    let output = fuzzilli.finish();
    assert_class(&output, "PANIC");
}

#[test]
fn reprl_maps_only_a_shared_memory_name() {
    let dir = scratch("escape");
    let region = dir.join("region");
    let mut file = File::create(&region).unwrap();
    file.write_all(&[0xff; 4]).unwrap();
    file.set_len(0x20_0000).unwrap();
    let link = format!("sandbolt-reprl-test-link-{}", std::process::id());
    let link_path = Path::new("/dev/shm").join(&link);
    let _ = fs::remove_file(&link_path);
    std::os::unix::fs::symlink(&region, &link_path).unwrap();
    let escape = format!("../..{}", region.display());
    for id in [&escape, &link] {
        let mut command = Command::new("bash");
        let output = with_limits(&mut command)
            .env("SHM_ID", id)
            .arg("-c")
            .arg(r#"exec "$0" --reprl 100</dev/null 101>/dev/null 102</dev/null 103>/dev/null"#)
            .arg(shim())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{id}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("can't map"),
            "{id}: {}",
            stderr(&output)
        );
    }
    let bytes = fs::read(&region).unwrap();
    fs::remove_file(&link_path).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(&bytes[..4], &[0xff; 4]);
}

#[test]
fn reprl_writes_a_zero_edge_count_without_instrumentation() {
    let id = format!("sandbolt-reprl-test-{}", std::process::id());
    let region = Path::new("/dev/shm").join(&id);
    let mut file = File::create(&region).unwrap();
    file.write_all(&[0xff; 4]).unwrap();
    file.set_len(0x20_0000).unwrap();
    let mut fuzzilli = Fuzzilli::start("shm", Some(&id));
    assert_eq!(fuzzilli.exec("1"), Some(0));
    let output = fuzzilli.finish();
    let count = fs::read(&region).unwrap();
    fs::remove_file(&region).unwrap();
    assert_eq!(&count[..4], &[0; 4]);
    assert!(
        stderr(&output).contains("no coverage instrumentation"),
        "{}",
        stderr(&output)
    );
}
