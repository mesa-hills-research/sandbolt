use std::collections::BTreeMap;
use std::env;
use std::fmt::{Debug, Display, Write};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use sandbolt::{EngineLimits, EvalOptions, JsEngine, Persistent};

const PINS: &str = include_str!("../../../sandbolt-intl/tools/icu-revisions.txt");
const EXPECTED: &str = include_str!("expected-differences.tsv");

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Release {
    Cldr49,
    Unicode17,
}

impl Release {
    fn label(self) -> &'static str {
        match self {
            Self::Cldr49 => "79.1",
            Self::Unicode17 => "78.3",
        }
    }

    fn checkout(self, cache: &Path) -> PathBuf {
        let label = self.label();
        let pin = PINS
            .lines()
            .find_map(|line| line.strip_prefix(label)?.strip_prefix(' '))
            .expect("missing ICU revision pin");
        let dir = cache.join(label);
        assert!(
            dir.join(".git").exists(),
            "Fetch ICU {label} into {} with fetch-icu.sh.",
            cache.display()
        );
        assert_eq!(
            git(&dir, &["rev-parse", "HEAD"]),
            pin,
            "ICU {label} revision in {}",
            dir.display()
        );
        assert_eq!(
            git(&dir, &["status", "--porcelain", "--untracked-files=no"]),
            "",
            "ICU {label} has changes to tracked files in {}",
            dir.display()
        );
        dir
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git to check the ICU revision");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[derive(Default)]
pub(super) struct Suite {
    jobs: BTreeMap<&'static str, Job>,
}

struct Job {
    release: Release,
    run: fn(&mut Group),
}

type Expectations<'a> = BTreeMap<&'a str, BTreeMap<&'a str, Difference<'a>>>;

#[derive(Clone, Copy)]
struct Difference<'a> {
    icu: &'a str,
    sandbolt: &'a str,
}

fn expectations(text: &str) -> Expectations<'_> {
    let mut entries = Expectations::new();
    for (i, row) in text.lines().enumerate() {
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = row.split('\t').collect();
        let [group, case, icu, sandbolt, reason] = fields.as_slice() else {
            panic!(
                "expected-differences.tsv:{} needs five tab-separated fields",
                i + 1
            );
        };
        assert!(
            fields.iter().all(|field| !field.is_empty())
                && icu != sandbolt
                && !reason.trim().is_empty(),
            "invalid entry at expected-differences.tsv:{}",
            i + 1
        );
        let cases = entries.entry(*group).or_default();
        assert!(
            cases.insert(*case, Difference { icu, sandbolt }).is_none(),
            "duplicate ICU difference {group}/{case}"
        );
    }
    entries
}

impl Suite {
    pub(super) fn add(&mut self, release: Release, name: &'static str, run: fn(&mut Group)) {
        assert!(
            self.jobs.insert(name, Job { release, run }).is_none(),
            "duplicate ICU group {name}"
        );
    }

    pub(super) fn check(self) {
        let mut known = expectations(EXPECTED);
        let filter = env::var("SANDBOLT_ICU_FILTER").unwrap_or_default();
        let cache = env::var_os("SANDBOLT_ICU_CACHE").map_or_else(default_cache, PathBuf::from);
        let mut checkouts = BTreeMap::new();
        let mut jobs = Vec::new();
        for (name, job) in self.jobs {
            let expected = known.remove(name).unwrap_or_default();
            if name.contains(&filter) {
                checkouts
                    .entry(job.release)
                    .or_insert_with(|| job.release.checkout(&cache));
                jobs.push((name, job, expected));
            }
        }
        assert!(
            known.is_empty(),
            "expected differences for unknown ICU groups: {:?}",
            known.keys()
        );
        assert!(!jobs.is_empty(), "No ICU groups match {filter:?}.");
        let parallelism = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(jobs.len());
        let checkouts = &checkouts;
        let jobs = &jobs;
        let mut groups = thread::scope(|scope| {
            (0..parallelism)
                .map(|offset| {
                    scope.spawn(move || {
                        jobs.iter()
                            .skip(offset)
                            .step_by(parallelism)
                            .map(|(name, job, expected)| {
                                let mut group =
                                    Group::new(name, &checkouts[&job.release], expected);
                                (job.run)(&mut group);
                                group.finish();
                                group
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|job| job.join().unwrap())
                .collect::<Vec<_>>()
        });
        groups.sort_by_key(|group| group.name);
        let mut report = String::new();
        let mut total = Counts::default();
        let mut exact = 0;
        for group in &groups {
            let counts = &group.counts;
            println!(
                "{}: {} cases, {} expected differences, {} unexpected results",
                group.name,
                counts.cases,
                counts.expected,
                group.problems.len()
            );
            for (reason, count) in &group.excluded {
                println!("  {count} excluded: {reason}");
            }
            total.cases += counts.cases;
            total.expected += counts.expected;
            exact += usize::from(counts.expected == 0 && group.problems.is_empty());
            for (i, problem) in group.problems.iter().enumerate() {
                if i < 10 {
                    let short = problem.chars().take(240).collect::<String>();
                    let suffix = if short.len() < problem.len() {
                        "…"
                    } else {
                        ""
                    };
                    eprintln!("{short}{suffix}");
                }
                writeln!(report, "{problem}").unwrap();
            }
        }
        if let Some(file) = env::var_os("SANDBOLT_ICU_REPORT") {
            fs::write(file, report).expect("write the ICU difference report");
        }
        let unexpected: usize = groups.iter().map(|group| group.problems.len()).sum();
        println!(
            "ICU: {exact}/{} groups match exactly, {} cases, {} expected differences, {unexpected} unexpected results",
            groups.len(),
            total.cases,
            total.expected
        );
        assert_eq!(
            unexpected, 0,
            "ICU conformance differences changed. Set SANDBOLT_ICU_REPORT to write all unexpected results."
        );
    }
}

fn default_cache() -> PathBuf {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .expect("Set SANDBOLT_ICU_CACHE to the directory from fetch-icu.sh.")
        .join("sandbolt/icu")
}

#[derive(Default)]
struct Counts {
    cases: usize,
    expected: usize,
}

pub(super) struct Group {
    name: &'static str,
    checkout: PathBuf,
    remaining: BTreeMap<&'static str, Difference<'static>>,
    counts: Counts,
    problems: Vec<String>,
    excluded: BTreeMap<&'static str, usize>,
}

impl Group {
    fn new(
        name: &'static str,
        checkout: &Path,
        expected: &BTreeMap<&'static str, Difference<'static>>,
    ) -> Self {
        Self {
            name,
            checkout: checkout.to_owned(),
            remaining: expected.clone(),
            counts: Counts::default(),
            problems: Vec::new(),
            excluded: BTreeMap::new(),
        }
    }

    pub(super) fn fixture(&self, path: &str) -> String {
        let path = self.checkout.join(path);
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    pub(super) fn fixtures(&self, directory: &str, extension: &str) -> Vec<String> {
        let files = git(&self.checkout, &["ls-files", "--", directory]);
        let mut paths: Vec<_> = files
            .lines()
            .filter(|name| name.ends_with(extension))
            .map(str::to_owned)
            .collect();
        paths.sort_unstable();
        paths
    }

    pub(super) fn exclude(&mut self, reason: &'static str) {
        *self.excluded.entry(reason).or_default() += 1;
    }

    pub(super) fn compare<T: Debug + PartialEq>(
        &mut self,
        case: impl Display,
        icu: T,
        sandbolt: T,
    ) {
        self.counts.cases += 1;
        let case = case.to_string();
        let prior = self.remaining.remove(case.as_str());
        if icu == sandbolt {
            if prior.is_some() {
                self.problems.push(format!(
                    "{}/{} matched ICU. Remove this expected difference.",
                    self.name, case
                ));
            }
            return;
        }
        let icu = format!("{icu:?}");
        let sandbolt = format!("{sandbolt:?}");
        if prior.is_some_and(|entry| entry.icu == icu && entry.sandbolt == sandbolt) {
            self.counts.expected += 1;
        } else {
            self.problems
                .push(format!("{}\t{case}\t{icu}\t{sandbolt}", self.name));
        }
    }

    fn finish(&mut self) {
        assert_ne!(self.counts.cases, 0, "{} ran no ICU cases", self.name);
        for case in self.remaining.keys() {
            self.problems.push(format!(
                "{}/{case} did not run. Check the expected-differences list.",
                self.name
            ));
        }
    }
}

pub(super) fn rows(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        .filter_map(|(i, row)| {
            let row = row.split('#').next().unwrap().trim();
            (!row.is_empty()).then_some((i + 1, row))
        })
}

pub(super) fn engine() -> JsEngine {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("en-US").unwrap();
    engine.set_time_zone("UTC").unwrap();
    engine
}

pub(super) fn function(engine: &mut JsEngine, source: &str) -> Persistent {
    engine
        .eval_with(source, EvalOptions::default(), |scope, value| {
            scope.persist(value)
        })
        .unwrap_or_else(|err| panic!("{source}: {err}"))
}

pub(super) fn call(engine: &mut JsEngine, function: &Persistent, args: &[&str]) -> String {
    engine
        .scope(|scope| {
            let function = scope.load_persistent(function)?;
            let this = scope.undefined()?;
            let args = args
                .iter()
                .map(|arg| scope.new_string(arg))
                .collect::<Result<Vec<_>, _>>()?;
            let value = scope.call(function, this, &args)?;
            scope.to_string(value)
        })
        .unwrap_or_else(|err| panic!("arguments {args:?}: {err}"))
}

#[test]
fn differences_must_reproduce() {
    let expected = expectations(
        "test\t1\t\"A\"\t\"B\"\treason\ntest\t2\t0\t1\treason\ntest\t3\t0\t1\treason\ntest\t4\t0\t1\treason",
    );
    let mut group = Group::new("test", Path::new("."), &expected["test"]);
    group.compare(1, "A", "B");
    group.compare(2, 0, 0);
    group.compare(3, 0, 2);
    group.compare(5, true, false);
    group.finish();
    assert_eq!(group.counts.expected, 1);
    assert_eq!(group.counts.cases, 4);
    assert_eq!(
        group.problems,
        [
            "test/2 matched ICU. Remove this expected difference.",
            "test\t3\t0\t2",
            "test\t5\ttrue\tfalse",
            "test/4 did not run. Check the expected-differences list.",
        ]
    );
}
