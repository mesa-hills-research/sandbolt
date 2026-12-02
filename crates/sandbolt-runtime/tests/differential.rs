#![deny(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sandbolt_runtime::embed::{EngineError, EngineLimits, EvalOptions, JsEngine};

const AREAS: &[(&str, &str)] = &[
    ("bigint", include_str!("differential/bigint.js")),
    ("number", include_str!("differential/number.js")),
    ("math", include_str!("differential/math.js")),
    ("date", include_str!("differential/date.js")),
    ("json", include_str!("differential/json.js")),
    ("string", include_str!("differential/string.js")),
    ("unicode", include_str!("differential/unicode.js")),
    ("typed", include_str!("differential/typed.js")),
    ("sort", include_str!("differential/sort.js")),
    ("loop", include_str!("differential/loop.js")),
    ("construct", include_str!("differential/construct.js")),
    ("layout", include_str!("differential/layout.js")),
];
/// Areas whose cases are generated programs. Their input names the draw, so
/// a finding can print the program's source.
const PROGRAM_AREAS: &[&str] = &["loop", "construct", "layout"];
const PRELUDE: &str = include_str!("differential/prelude.js");
const ZONES: &[&str] = &[
    "UTC",
    "America/New_York",
    "Europe/Paris",
    "Australia/Lord_Howe",
];
const DEFAULT_SEED: u32 = 0x62c9_88ca;
const UNICODE_SHARDS: u32 = 0x110;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!(
            "sandbolt-differential-{}-{time}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Job {
    area: &'static str,
    script: &'static str,
    zone: &'static str,
    seed: u32,
    count: u32,
    shard: u32,
    report_limit: usize,
    /// Allowed program rows to print, for sorting them into causes.
    show_allowed: usize,
}

#[derive(Default)]
struct Summary {
    cases: usize,
    findings: usize,
    /// A sum of each batch's hash of Sandbolt's output, the same in builds
    /// that agree on every row, whatever order the batches ran in.
    digest: u64,
    allowed: BTreeMap<&'static str, usize>,
    math: BTreeMap<(String, &'static str), [usize; 6]>,
    /// Work counted by the `dispatch-count` and `ctor-counts` features.
    counts: BTreeMap<String, u64>,
}

impl Summary {
    fn merge(&mut self, other: Self) {
        self.cases += other.cases;
        self.findings += other.findings;
        self.digest = self.digest.wrapping_add(other.digest);
        for (name, count) in other.counts {
            *self.counts.entry(name).or_default() += count;
        }
        for (reason, count) in other.allowed {
            *self.allowed.entry(reason).or_default() += count;
        }
        for (pair, counts) in other.math {
            for (total, count) in self.math.entry(pair).or_default().iter_mut().zip(counts) {
                *total += count;
            }
        }
    }
}

/// How long one batch may run in any engine (`SB_DIFF_TIMEOUT` seconds).
fn time_limit() -> Duration {
    Duration::from_secs(number_env("SB_DIFF_TIMEOUT", 900).into())
}

/// The error a batch that ran out of time ends with.
const TIMED_OUT: &str = "timed out";

fn reference(executable: &Path, args: &[&str], script: &Path, zone: &str) -> io::Result<String> {
    let mut child = Command::new(executable)
        .args(args)
        .arg(script)
        .env("TZ", zone)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() > time_limit() {
            child.kill()?;
            child.wait()?;
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let (stdout, stderr) = (stdout.join().unwrap()?, stderr.join().unwrap()?);
    let Some(status) = status else {
        return Err(io::Error::other(format!(
            "{} {TIMED_OUT}",
            executable.display()
        )));
    };
    if !status.success() {
        return Err(io::Error::other(format!(
            "{} exited {status}: {}",
            executable.display(),
            String::from_utf8_lossy(&stderr)
        )));
    }
    String::from_utf8(stdout).map_err(io::Error::other)
}

fn fnv1a(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Adds the work the engine counted on this thread since the last call.
fn take_counts(counts: &mut BTreeMap<String, u64>) {
    #[cfg(feature = "dispatch-count")]
    {
        thread_local! {
            static SEEN: std::cell::Cell<[u64; 6]> = const { std::cell::Cell::new([0; 6]) };
        }
        let now = sandbolt_runtime::dispatch_counts();
        let before = SEEN.replace(now);
        let names = [
            "fast ops",
            "raw instructions",
            "slot instructions",
            "slot region runs",
            "slot runs ended by a miss",
            "slot runs ended by an edge",
        ];
        for ((name, now), before) in names.into_iter().zip(now).zip(before) {
            *counts.entry(name.into()).or_default() += now - before;
        }
    }
    #[cfg(feature = "ctor-counts")]
    {
        let mut text = Vec::new();
        sandbolt_runtime::ctor_count::write(&mut text).unwrap();
        for line in String::from_utf8(text).unwrap().lines() {
            let (name, count) = line.split_once('\t').unwrap();
            *counts.entry(name.into()).or_default() += count.parse::<u64>().unwrap();
        }
    }
    let _ = counts;
}

/// Runs a batch in Sandbolt, stopping it after `SB_DIFF_TIMEOUT` seconds.
fn sandbolt(source: &str, zone: &str) -> io::Result<String> {
    let mut engine = JsEngine::new(EngineLimits::default()).map_err(io::Error::other)?;
    engine.set_time_zone(zone).map_err(io::Error::other)?;
    let (sender, receiver) = mpsc::channel();
    engine.set_print_callback(Box::new(move |row| sender.send(row.to_owned()).unwrap()));
    let stop = engine.interrupt_handle();
    let (done, finished) = mpsc::channel::<()>();
    let limit = time_limit();
    let watchdog = thread::spawn(move || {
        if finished.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            stop.interrupt();
        }
    });
    let result = engine.eval(source, EvalOptions::default());
    drop(done);
    watchdog.join().unwrap();
    result.map_err(|error| match error {
        EngineError::Interrupted => io::Error::other(format!("Sandbolt {TIMED_OUT}")),
        error => io::Error::other(format!("Sandbolt: {error:?}")),
    })?;
    drop(engine);
    let mut output = String::new();
    for row in receiver {
        output.push_str(&row);
        output.push('\n');
    }
    Ok(output)
}

struct Row<'a> {
    op: &'a str,
    input: &'a str,
    result: &'a str,
}

fn row(text: &str) -> Row<'_> {
    let mut cells = text.split('\t');
    let op = cells.next().unwrap();
    let input = cells.next().expect("missing case input");
    let result = cells.next().expect("missing case result");
    assert!(cells.next().is_none(), "too many columns: {text}");
    Row { op, input, result }
}

fn number_bits(text: &str) -> Option<u64> {
    u64::from_str_radix(text.strip_prefix("n:")?, 16).ok()
}

fn math_distance(a: &str, b: &str) -> Option<u64> {
    if a == b {
        return Some(0);
    }
    let (a, b) = (number_bits(a)?, number_bits(b)?);
    let sign = 1u64 << 63;
    let ordered = |bits: u64| if bits & sign == 0 { bits | sign } else { !bits };
    if !f64::from_bits(a).is_finite()
        || !f64::from_bits(b).is_finite()
        || a & !sign == 0
        || b & !sign == 0
    {
        return None;
    }
    Some(ordered(a).abs_diff(ordered(b)))
}

fn approximate(rows: [&Row<'_>; 3], sum: &mut Summary) -> bool {
    fn value<'a>(row: &Row<'a>) -> &'a str {
        if row.op != "~hypot" {
            return row.result;
        }
        row.result
            .strip_prefix('[')
            .and_then(|s| s.split_once(','))
            .map_or(row.result, |(n, _)| n)
    }
    let [sand, qjs, node] = rows.map(value);
    let pairs = [
        ("Sandbolt/QuickJS", sand, qjs),
        ("Sandbolt/Node", sand, node),
        ("QuickJS/Node", qjs, node),
    ];
    let mut near = false;
    for (i, (name, a, b)) in pairs.into_iter().enumerate() {
        let d = math_distance(a, b);
        let bucket = match d {
            Some(0) => 0,
            Some(1) => 1,
            Some(2) => 2,
            Some(3..=4) => 3,
            Some(5..) => 4,
            None => 5,
        };
        sum.math.entry((rows[0].op.into(), name)).or_default()[bucket] += 1;
        near |= i < 2 && matches!(d, Some(0..=1));
    }
    near
}

fn invariant_holds(row: &Row<'_>) -> bool {
    match row.op {
        "number.radix" | "date.offset" => row.result.ends_with(",true]"),
        "date.round-trip-iso" | "date.invalid-iso" | "math.random-range" => row.result == "true",
        _ => true,
    }
}

fn only_shorter_decimal_spellings(mut current: &str, mut reference: &str) -> bool {
    fn run<'a>(text: &mut &'a str) -> &'a str {
        let numeric = |b: u8| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e');
        let class = numeric(text.as_bytes()[0]);
        let end = if text.starts_with("\\u") {
            6
        } else if text.starts_with('\\') {
            2
        } else {
            text.bytes()
                .position(|b| numeric(b) != class || b == b'\\')
                .unwrap_or(text.len())
        };
        let (head, tail) = text.split_at(end);
        *text = tail;
        head
    }
    while !current.is_empty() && !reference.is_empty() {
        let a = run(&mut current);
        let b = run(&mut reference);
        if a == b {
            continue;
        }
        let (Ok(x), Ok(y)) = (a.parse::<f64>(), b.parse::<f64>()) else {
            return false;
        };
        let fraction_mask = (1_u64 << 52) - 1;
        let digits = |s: &str| {
            s.split('e')
                .next()
                .unwrap()
                .bytes()
                .filter(u8::is_ascii_digit)
                .count()
        };
        if !x.is_normal() || x.to_bits() & fraction_mask != 0 || x != y || digits(a) >= digits(b) {
            return false;
        }
    }
    current.is_empty() && reference.is_empty()
}

fn offset_truncated(rows: [&Row<'_>; 3]) -> bool {
    let offset = |value: &str| {
        let (number, _) = value.strip_prefix('[')?.split_once(',')?;
        number_bits(number).map(f64::from_bits)
    };
    let [Some(sand), Some(qjs), Some(node)] = rows.map(|row| offset(row.result)) else {
        return false;
    };
    sand != sand.trunc() && sand.trunc() == qjs && qjs == node
}

fn allowed(rows: [&Row<'_>; 3], zone: &str) -> Option<&'static str> {
    let [sand, qjs, node] = rows;
    let matches_qjs = sand.result == qjs.result;
    let matches_node = sand.result == node.result;
    match sand.op {
        "loop" if rows.iter().any(|row| row.result.ends_with("limit\"")) => {
            Some("program-string-limit")
        }
        "loop" | "construct" | "layout" if matches_node => Some("program-quickjs-differs"),
        "bigint.compare-number" if matches_node => Some("bigint-mixed-comparison"),
        "date.toString"
            if node
                .result
                .split_once(" (")
                .is_some_and(|(prefix, _)| sand.result.strip_suffix('"') == Some(prefix)) =>
        {
            Some("date-zone-name")
        }
        "date.fallback" => Some("date-fallback"),
        "date.offset" if offset_truncated(rows) => Some("date-fractional-offset"),
        "date.invalid-iso" if matches_node => Some("date-invalid-iso"),
        "date.round-trip-text" if matches_qjs || matches_node => Some("date-reference-round-trip"),
        "date.round-trip-text" if sand.input == "n:c33eb208c2dc0000" => match (zone, sand.result) {
            ("Europe/Paris", "[n:c33eb208c2dc0000,n:c33eb208c2dbadf8]")
            | ("Australia/Lord_Howe", "[n:c33eb208c2dc0000,n:c33eb208c2dbb1e0]") => {
                Some("date-round-trip-seconds")
            }
            _ => None,
        },
        op if op.starts_with("date.set")
            && matches_node
            && sand.result == "[n:nan,n:nan]"
            && qjs.result.starts_with("[n:nan,n:") =>
        {
            Some("date-setter-nonfinite")
        }
        "date.get" | "date.local-string" | "date.construct-local" | "date.iso"
            if zone != "UTC" && matches_node =>
        {
            Some("date-zone-rules")
        }
        op if zone != "UTC"
            && matches_node
            && op.starts_with("date.set")
            && !op.starts_with("date.setUTC") =>
        {
            Some("date-zone-rules")
        }
        "json.reviver" if matches_node => Some("json-duplicate-source"),
        "json.fractional-space"
            if matches_qjs || only_shorter_decimal_spellings(sand.result, qjs.result) =>
        {
            Some("json-fractional-space")
        }
        "math.sumPrecise" if matches_qjs && node.result == "throws TypeError" => {
            Some("math-sumPrecise-missing")
        }
        "number.radix" => Some("number-radix"),
        "number.decimal"
        | "number.power2-format"
        | "number.power10-format"
        | "number.toExponential"
        | "number.toPrecision"
        | "number.toFixed"
        | "json.stringify"
        | "json.replacer"
        | "json.replacer-list"
        | "json.fractional-space"
            if matches_node && only_shorter_decimal_spellings(sand.result, qjs.result) =>
        {
            Some("number-shortest-power-of-two")
        }
        "number.Number-long"
        | "number.parseFloat-long"
        | "number.parseInt-long"
        | "number.literal-long"
            if matches_qjs || matches_node =>
        {
            Some("number-long-decimal")
        }
        "number.parseInt-approx"
            if sand.result != "n:nan" && !sand.result.starts_with("throws ") =>
        {
            Some("number-parseInt-approximation")
        }
        "sort.inconsistent" => Some("sort-inconsistent"),
        "sort.inherited-write" if matches_node => Some("sort-inherited-write"),
        "view.resize-accessors" if qjs.result == node.result => match sand.input {
            r#"["resizable",n:0000000000000000]"# | r#"["resizable",n:3ff0000000000000]"#
                if sand.result
                    == "[n:0000000000000000,n:0000000000000000,n:0000000000000000,n:0000000000000000]" =>
            {
                Some("view-out-of-bounds-accessors")
            }
            r#"["resizable",n:4010000000000000]"#
                if sand.result
                    == "[n:0000000000000000,n:0000000000000000,n:4000000000000000,n:4000000000000000]" =>
            {
                Some("view-out-of-bounds-accessors")
            }
            _ => None,
        },
        _ => None,
    }
}

fn source(job: &Job, show: i64) -> String {
    let Job {
        script,
        seed,
        count,
        shard,
        ..
    } = job;
    format!(
        "const seed = {seed}, count = {count}, shard = {shard}, show = {show};\n{PRELUDE}\n{script}\n"
    )
}

/// The source of the program a finding ran, regenerated by Sandbolt, or
/// `None` outside the program areas.
fn program(job: &Job, input: &str) -> Option<String> {
    if !PROGRAM_AREAS.contains(&job.area) {
        return None;
    }
    let draw: i64 = input.strip_prefix("\"p")?.split_once(':')?.0.parse().ok()?;
    let text = sandbolt(&source(job, draw), job.zone).ok()?;
    let quoted = row(text.lines().next()?).result;
    Some(unquote(quoted))
}

/// The program a finding ran, as lines to print after it, or nothing.
fn program_text(job: &Job, input: &str) -> String {
    program(job, input).map_or_else(String::new, |program| {
        format!("\n  Program {input}\n{program}")
    })
}

/// Reverses the prelude's `quote`.
fn unquote(text: &str) -> String {
    let text = text.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
    let mut out = String::new();
    let mut units = Vec::new();
    let mut chars = text.unwrap_or_default().chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push_str(&String::from_utf16_lossy(&units));
            units.clear();
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                units.push(u16::from_str_radix(&hex, 16).unwrap_or(0xfffd));
            }
            Some(c) => {
                out.push_str(&String::from_utf16_lossy(&units));
                units.clear();
                out.push(c);
            }
            None => {}
        }
    }
    out.push_str(&String::from_utf16_lossy(&units));
    out
}

fn run(job: &Job, path: &Path, qjs: &Path, node: &Path) -> io::Result<Summary> {
    let Job {
        area,
        zone,
        seed,
        shard,
        report_limit,
        ..
    } = job;
    let source = source(job, -1);
    fs::write(path, &source)?;
    let mut sum = Summary::default();
    take_counts(&mut sum.counts);
    // A batch that runs out of time is a finding, and the others go on.
    let timed_out = |error: io::Error| {
        if !error.to_string().ends_with(TIMED_OUT) {
            return Err(error);
        }
        eprintln!("{area} seed={seed:#x} TZ={zone} shard={shard}: {error}");
        Ok(Summary {
            findings: 1,
            ..Summary::default()
        })
    };
    let start = Instant::now();
    let sand = match sandbolt(&source, zone) {
        Ok(sand) => sand,
        Err(error) => return timed_out(error),
    };
    let sandbolt_time = start.elapsed();
    take_counts(&mut sum.counts);
    sum.digest = fnv1a(
        fnv1a(
            0xcbf2_9ce4_8422_2325,
            format!("{area} {seed} {zone} {shard}\n").as_bytes(),
        ),
        sand.as_bytes(),
    );
    let (qjs, node) = thread::scope(|scope| {
        let qjs = scope.spawn(|| reference(qjs, &["-C"], path, zone));
        let node = reference(node, &[], path, zone);
        (qjs.join().unwrap(), node)
    });
    let reference_time = start.elapsed() - sandbolt_time;
    if sandbolt_time.max(reference_time) > Duration::from_secs(60) {
        eprintln!(
            "slow {area} seed={seed:#x} TZ={zone} shard={shard}: Sandbolt {:.1} s, references {:.1} s",
            sandbolt_time.as_secs_f64(),
            reference_time.as_secs_f64()
        );
    }
    let (qjs, node) = match (qjs, node) {
        (Ok(qjs), Ok(node)) => (qjs, node),
        (Err(error), _) | (_, Err(error)) => return timed_out(error),
    };
    let mut qjs = qjs.lines();
    let mut node = node.lines();
    for (i, sand) in sand.lines().enumerate() {
        let sand = row(sand);
        let qjs = row(qjs.next().expect("missing QuickJS row"));
        let node = row(node.next().expect("missing Node row"));
        let cases = [&sand, &qjs, &node];
        let same_input = cases
            .iter()
            .all(|r| r.op == sand.op && r.input == sand.input);
        let same_result = cases.iter().all(|r| r.result == sand.result);
        sum.cases += 1;
        if same_input && invariant_holds(&sand) {
            if area == &"math" && sand.op.starts_with('~') {
                if approximate(cases, &mut sum) {
                    if !same_result {
                        *sum.allowed.entry("math-approximation").or_default() += 1;
                    }
                    continue;
                }
                if sand.op == "~hypot" && sand.result.ends_with(",true]") {
                    *sum.allowed.entry("math-hypot-rounding").or_default() += 1;
                    continue;
                }
            } else if same_result {
                continue;
            } else if let Some(reason) = allowed(cases, zone) {
                let seen = sum.allowed.entry(reason).or_default();
                *seen += 1;
                if reason == "program-quickjs-differs" && *seen <= job.show_allowed {
                    eprintln!(
                        "allowed {area} seed={seed:#x} row={i} {reason}\n  Sandbolt and Node {}\n  QuickJS {}{}",
                        sand.result,
                        qjs.result,
                        program_text(job, sand.input)
                    );
                }
                continue;
            }
        }
        if sum.findings < *report_limit {
            // One write per finding, so batches on other threads can't
            // print between its lines.
            eprintln!(
                "{area} seed={seed:#x} TZ={zone} shard={shard} row={i} {} {}\n  Sandbolt {}\n  QuickJS  {} {} {}\n  Node     {} {} {}{}",
                sand.op,
                sand.input,
                sand.result,
                qjs.op,
                qjs.input,
                qjs.result,
                node.op,
                node.input,
                node.result,
                program_text(job, sand.input)
            );
        }
        sum.findings += 1;
    }
    assert!(sum.cases != 0, "{area} generated no cases");
    assert!(qjs.next().is_none(), "extra QuickJS rows in {area}");
    assert!(node.next().is_none(), "extra Node rows in {area}");
    Ok(sum)
}

fn number_env(name: &str, default: u32) -> u32 {
    env::var(name).map_or(default, |s| {
        if let Some(hex) = s.strip_prefix("0x") {
            u32::from_str_radix(hex, 16).unwrap()
        } else {
            s.parse().unwrap()
        }
    })
}

#[test]
#[ignore = "requires QuickJS-ng and Node.js"]
fn differential() -> io::Result<()> {
    let qjs =
        PathBuf::from(env::var_os("QJS_REF").expect("set QJS_REF to the QuickJS-ng checkout"))
            .join("build/qjs");
    let node = PathBuf::from(env::var_os("NODE").unwrap_or_else(|| "node".into()));
    let scratch = Scratch::new()?;
    let area = env::var("SB_DIFF_AREA").ok();
    let seed = number_env("SB_DIFF_SEED", DEFAULT_SEED);
    let rounds = number_env("SB_DIFF_ROUNDS", 1);
    let count = number_env("SB_DIFF_COUNT", 256);
    let shard = number_env("SB_DIFF_SHARD", UNICODE_SHARDS);
    let report_limit = number_env("SB_DIFF_REPORT_LIMIT", 12) as usize;
    let show_allowed = number_env("SB_DIFF_SHOW_ALLOWED", 0) as usize;
    let threads = number_env(
        "SB_DIFF_THREADS",
        thread::available_parallelism()?.get() as u32,
    );
    assert!(rounds > 0 && count > 0 && threads > 0);
    assert!(
        shard <= UNICODE_SHARDS,
        "Unicode shard must be below {UNICODE_SHARDS}"
    );
    let mut jobs = Vec::new();
    for &(name, script) in AREAS {
        if area
            .as_deref()
            .is_some_and(|areas| !areas.split(',').any(|area| area == name))
        {
            continue;
        }
        let zones = if name == "date" { ZONES } else { &ZONES[..1] };
        let shards = match (name, shard) {
            ("unicode", UNICODE_SHARDS) => 0..UNICODE_SHARDS,
            ("unicode", n) => n..n + 1,
            _ => 0..1,
        };
        for &zone in zones {
            for shard in shards.clone() {
                for round in 0..if name == "unicode" { 1 } else { rounds } {
                    jobs.push(Job {
                        area: name,
                        script,
                        zone,
                        seed: seed.wrapping_add(round),
                        count,
                        shard,
                        report_limit,
                        show_allowed,
                    });
                }
            }
        }
    }
    assert!(!jobs.is_empty(), "SB_DIFF_AREA didn't match a suite");
    let next = AtomicUsize::new(0);
    let summaries = thread::scope(|scope| -> io::Result<_> {
        let mut workers = Vec::new();
        for worker in 0..(threads as usize).min(jobs.len()) {
            let path = scratch.0.join(format!("{worker}.js"));
            let (jobs, next, qjs, node) = (&jobs, &next, &qjs, &node);
            workers.push(scope.spawn(move || -> io::Result<_> {
                let mut summaries: BTreeMap<_, Summary> = BTreeMap::new();
                while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let context = || {
                        format!(
                            "{} seed={:#x} TZ={} shard={}",
                            job.area, job.seed, job.zone, job.shard
                        )
                    };
                    let result = std::panic::catch_unwind(|| run(job, &path, qjs, node))
                        .unwrap_or_else(|panic| {
                            eprintln!("{} panicked", context());
                            std::panic::resume_unwind(panic);
                        })
                        .map_err(|error| io::Error::other(format!("{}: {error}", context())))?;
                    summaries.entry(job.area).or_default().merge(result);
                }
                Ok(summaries)
            }));
        }
        let mut totals: BTreeMap<_, Summary> = BTreeMap::new();
        for worker in workers {
            for (area, summary) in worker.join().unwrap()? {
                totals.entry(area).or_default().merge(summary);
            }
        }
        Ok(totals)
    })?;
    let mut findings = 0;
    println!(
        "Sandbolt features: slot-tier {}, ctor-templates {}, inherited-adds {}",
        cfg!(feature = "slot-tier"),
        cfg!(feature = "ctor-templates"),
        cfg!(feature = "inherited-adds")
    );
    for (area, sum) in summaries {
        println!(
            "{area}: {} cases, {} findings, digest {:016x}, allowed {:?}",
            sum.cases, sum.findings, sum.digest, sum.allowed
        );
        if !sum.counts.is_empty() {
            println!("  counted {:?}", sum.counts);
        }
        if !sum.math.is_empty() {
            println!("Math ULP counts: [0, 1, 2, 3–4, 5+, zero or non-finite mismatch]");
            for ((op, pair), counts) in sum.math {
                println!("  {op} {pair}: {counts:?}");
            }
        }
        findings += sum.findings;
    }
    assert_eq!(findings, 0);
    Ok(())
}

#[test]
fn shorter_decimal_check_skips_escaped_indentation() {
    let actual = r#"\u000a\ud8005.960464477539063e-8"#;
    let old = r#"\u000a\ud8005.9604644775390625e-8"#;
    assert!(only_shorter_decimal_spellings(actual, old));
    assert!(!only_shorter_decimal_spellings(
        actual,
        &old.replace("d800", "d801")
    ));
    assert!(!only_shorter_decimal_spellings(
        &actual.replace("9063", "9064"),
        old
    ));
}

#[test]
fn ulp_distance_covers_signs_and_special_values() {
    let distance = |a: f64, b: f64| {
        math_distance(
            &format!("n:{:016x}", a.to_bits()),
            &format!("n:{:016x}", b.to_bits()),
        )
    };
    assert_eq!(distance(1.0, 1.0f64.next_up()), Some(1));
    assert_eq!(distance(-1.0, (-1.0f64).next_down()), Some(1));
    assert_eq!(distance(0.0, -0.0), None);
    assert_eq!(distance(0.0, f64::from_bits(1)), None);
    assert_eq!(distance(f64::MIN_POSITIVE, f64::INFINITY), None);
    assert_eq!(distance(f64::MAX, f64::INFINITY), None);
    assert_eq!(math_distance("n:nan", "n:nan"), Some(0));
    assert_eq!(math_distance("n:nan", "n:0000000000000000"), None);
}
