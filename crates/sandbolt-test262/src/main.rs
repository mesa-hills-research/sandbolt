//! Run Test262 and QuickJS's local tests in independent runtimes.

#![deny(unsafe_code)]

mod config;
mod expected;
mod frontmatter;
mod harness;
mod loader;
mod report;
mod runner;

use std::env;
use std::fs;
use std::io;
use std::process::ExitCode;

use config::{Config, HELP, Mode, Options, checkout_revision};
use expected::Expectations;
use report::{Baseline, Execution, Outcome, directory_buckets};

fn main() -> ExitCode {
    match command(env::args().skip(1)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("sandbolt-test262: {error}");
            ExitCode::from(2)
        }
    }
}

/// Runs the command line, and tells whether the run met its checks.
fn command(args: impl IntoIterator<Item = String>) -> Result<bool, String> {
    let Some(options) = Options::parse(args)? else {
        println!("{HELP}");
        return Ok(true);
    };
    let config = Config::load(&options.config, options.test262.as_deref())?;
    if !cfg!(feature = "integrated-runtime") && options.limit != Some(0) {
        return Err("rebuild with --features integrated-runtime to execute tests".into());
    }
    let expectations = if options.check_expected || options.update_expected {
        Some(read_expectations(&config)?)
    } else {
        None
    };
    if options.update_expected && !options.all_modes && config.mode != Mode::Both {
        return Err("--update-expected needs every mode: give -a or set mode=all".into());
    }
    check_checkout(&config, expectations.is_some())?;
    let compare = options.diff_errors || options.fail_on_regression;
    let baseline = if compare || options.update_errors {
        read_baseline(&config, options.update_errors)?
    } else {
        Baseline::default()
    };
    let results = runner::run(&config, &options)?;
    let diff = compare.then(|| baseline.diff(&results.executions));
    for notice in &results.notices {
        println!("{notice}");
    }
    if config.verbose > 0 && !options.diff_errors && expectations.is_none() {
        for execution in &results.executions {
            if let Some(failure) = execution.failure(options.phase_strict) {
                println!("{}", failure.row(&execution.key));
                if config.verbose == 1 {
                    for line in &execution.output {
                        println!("{line}");
                    }
                }
            }
            if config.verbose > 1 {
                for line in &execution.output {
                    println!("{line}");
                }
            }
        }
    }
    if let Some(diff) = &diff {
        if options.diff_errors {
            for (key, failure) in &diff.new {
                println!("{} (new)", failure.row(key));
            }
            for (key, old, current) in &diff.changed {
                println!("{} (previous)", old.row(key));
                println!("{} (changed)", current.row(key));
            }
            for (key, failure) in &diff.fixed {
                println!("{} (fixed)", failure.row(key));
            }
        }
        eprintln!(
            "Errors: {} new, {} changed, {} fixed",
            diff.new.len(),
            diff.changed.len(),
            diff.fixed.len()
        );
    }
    let check = expectations.as_ref().map(|expectations| {
        expectations.check(&results.executions, &results.suite, options.phase_strict)
    });
    if let Some(check) = &check {
        for (key, failure) in &check.unexpected {
            println!("{} (unexpected)", failure.row(key));
        }
        for (key, failure) in &check.unfinished {
            println!("{} (didn't finish)", failure.row(key));
        }
        for passing in &check.passing {
            println!("{}", passing.row());
        }
        for path in &check.missing {
            println!("{path}: listed as an expected failure, and not in the suite");
        }
        for (reason, files) in &check.reasons {
            println!("{files:>6}  {reason}");
        }
        eprintln!(
            "Expected failures: {} files failed as expected; {} unexpected failures, {} executions that didn't finish, {} expected failures that pass, {} entries not in the suite",
            check.expected_files,
            check.unexpected.len(),
            check.unfinished.len(),
            check.passing.len(),
            check.missing.len()
        );
        if !results.notices.is_empty() {
            eprintln!(
                "Expected failures: {} files didn't run because the config doesn't know a feature they use",
                results.notices.len()
            );
        }
    }
    if options.summary_by_dir {
        for (directory, count) in directory_buckets(&results.executions, options.phase_strict) {
            println!("{count:>6}  {directory}");
        }
    }
    if options.memory > 0 {
        print_memory(&results.executions, options.memory > 1);
    }
    let total = results.executions.len();
    let failed = results
        .executions
        .iter()
        .filter(|execution| execution.failure(false).is_some())
        .count();
    let phase_failed = results
        .executions
        .iter()
        .filter(|execution| execution.failure(true).is_some())
        .count();
    eprintln!(
        "Result: {failed}/{total} errors, {} excluded, {} skipped",
        results.excluded, results.skipped
    );
    eprintln!("Phase-strict: {phase_failed}/{total} errors");
    if options.update_errors {
        let path = config
            .error_file
            .as_ref()
            .ok_or("--update-errors requires config.errorfile")?;
        if results
            .executions
            .iter()
            .any(|run| matches!(run.outcome, Outcome::HostFailure(_)))
        {
            return Err(
                "error file left unchanged because a host failure prevented a test from running"
                    .into(),
            );
        }
        baseline
            .update(
                &results.executions,
                path,
                options.filter.is_some() || options.limit.is_some(),
            )
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    if options.update_expected
        && let (Some(expectations), Some(path)) = (&expectations, &config.expect_file)
    {
        let update = expectations
            .update(&results.executions, &results.suite, options.phase_strict)
            .and_then(|update| {
                report::replace(path, &update.text)
                    .map(|()| update)
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| format!("{}: {error}", path.display()))?;
        eprintln!(
            "Updated {}: {} entries removed, {} changed, {} added",
            path.display(),
            update.removed,
            update.changed,
            update.added
        );
    }
    let regression = diff.is_some_and(|diff| !diff.new.is_empty() || !diff.changed.is_empty());
    let unexpected = options.check_expected
        && check.is_some_and(|check| !check.clean() || !results.notices.is_empty());
    Ok(!(options.fail_on_regression && regression) && !unexpected)
}

fn read_expectations(config: &Config) -> Result<Expectations, String> {
    let path = config
        .expect_file
        .as_ref()
        .ok_or("--check-expected and --update-expected need config.expectfile")?;
    Expectations::parse(&config::read(path)?)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Checks that the Test262 checkout exists and is at the pinned revision. A checkout at another
/// revision is an error when the run is compared with the expected failures, which hold only at
/// the pin, and a warning otherwise.
fn check_checkout(config: &Config, expecting: bool) -> Result<(), String> {
    let Some(dir) = &config.test262 else {
        return Ok(());
    };
    if !dir.is_dir() {
        return Err(format!(
            "no Test262 checkout at {}. Fetch it with fetch-test262.sh, or give one with --test262 DIR.",
            dir.display()
        ));
    }
    let Some(pin) = &config.revision else {
        return Ok(());
    };
    match checkout_revision(dir) {
        Some(head) if head == *pin => Ok(()),
        Some(head) => {
            let message = format!(
                "the Test262 checkout at {} is at {head}, and the config pins {pin}",
                dir.display()
            );
            if expecting {
                Err(message)
            } else {
                eprintln!("sandbolt-test262: warning: {message}");
                Ok(())
            }
        }
        None => {
            eprintln!(
                "sandbolt-test262: warning: can't read the revision of the Test262 checkout at {}",
                dir.display()
            );
            Ok(())
        }
    }
}

fn read_baseline(config: &Config, updating: bool) -> Result<Baseline, String> {
    let Some(path) = &config.error_file else {
        return Ok(Baseline::default());
    };
    match fs::read_to_string(path) {
        Ok(source) => {
            Baseline::parse(&source).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) if updating && error.kind() == io::ErrorKind::NotFound => {
            Ok(Baseline::default())
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn print_memory(executions: &[Execution], range: bool) {
    let mut samples = 0;
    let mut total = 0u128;
    let mut min: Option<(u64, &str)> = None;
    let mut max: Option<(u64, &str)> = None;
    for execution in executions {
        if let Some(bytes) = execution.heap_bytes {
            samples += 1;
            total += u128::from(bytes);
            let sample = (bytes, execution.key.path.as_str());
            min = Some(min.map_or(sample, |edge| edge.min(sample)));
            max = Some(max.map_or(sample, |edge| edge.max(sample)));
        }
    }
    if let Some(mean) = total.checked_div(samples) {
        println!("Mean retained engine heap: {mean} bytes across {samples} executions");
    }
    if range && let (Some((min, min_file)), Some((max, max_file))) = (min, max) {
        println!("Minimum: {min} bytes ({min_file})");
        println!("Maximum: {max} bytes ({max_file})");
    }
}

#[cfg(all(test, feature = "integrated-runtime"))]
mod tests {
    use super::*;
    use crate::test_support::Scratch;

    const ONE_REASON: &str = "# Known failures.\n";

    /// A checkout with a passing test, a failing one, a test that fails only in strict mode and a
    /// failing module, and a config that names it and an expected-failures file.
    fn checkout(expected: &str) -> (Scratch, String) {
        let tree = Scratch::new();
        tree.write(
            "test262/harness/sta.js",
            "function Test262Error(message) { this.message = message; }\nTest262Error.prototype.toString = function () { return 'Test262Error: ' + this.message; };",
        );
        tree.write(
            "test262/harness/assert.js",
            "function assert(value, message) { if (!value) throw new Test262Error(message); }",
        );
        tree.write("test262/test/pass.js", "assert(true, 'passes');");
        tree.write("test262/test/fail.js", "assert(false, 'fails');");
        tree.write(
            "test262/test/strict.js",
            "assert((function () { return this; })() !== undefined, 'strict this');",
        );
        tree.write(
            "test262/test/module.js",
            "/*---\nflags: [module]\n---*/\nassert(import.meta === null, 'module');",
        );
        tree.write("repo/expected.txt", expected);
        let config = tree.write(
            "repo/test262.conf",
            "[config]\ntest262dir=../test262\ntestdir=test\nharnessdir=harness\nexpectfile=expected.txt\nmode=all\nmodule=yes\n",
        );
        let config = config.to_string_lossy().into_owned();
        (tree, config)
    }

    fn check(config: &str, extra: &[&str]) -> Result<bool, String> {
        let mut args = vec!["-c", config, "-j", "2", "--check-expected"];
        args.extend(extra);
        command(args.into_iter().map(String::from))
    }

    #[test]
    fn the_check_passes_only_when_the_failures_match() {
        let matching = format!("{ONE_REASON}test/fail.js\ntest/module.js\ntest/strict.js strict\n");
        let (_tree, config) = checkout(&matching);
        assert_eq!(check(&config, &[]), Ok(true));
        for expected in [
            format!("{ONE_REASON}test/fail.js\ntest/module.js\n"),
            format!("{ONE_REASON}test/fail.js\ntest/strict.js strict\n"),
            format!("{ONE_REASON}test/fail.js\ntest/module.js\ntest/strict.js non-strict\n"),
            format!("{matching}test/pass.js\n"),
            format!("{matching}test/gone.js\n"),
        ] {
            let (_tree, config) = checkout(&expected);
            assert_eq!(check(&config, &[]), Ok(false), "{expected}");
        }
        let (_tree, config) = checkout("test/fail.js\n");
        assert!(
            check(&config, &[])
                .unwrap_err()
                .ends_with("has no reason. Give it one in a comment above it.")
        );
    }

    #[test]
    fn the_update_lists_the_failures_and_keeps_the_reasons() {
        let (tree, config) = checkout(&format!("{ONE_REASON}test/fail.js strict\ntest/pass.js\n"));
        assert_eq!(check(&config, &["--update-expected"]), Ok(false));
        assert_eq!(
            fs::read_to_string(tree.0.join("repo/expected.txt")).unwrap(),
            format!(
                "{ONE_REASON}test/fail.js\n\n{}\ntest/module.js\ntest/strict.js strict\n",
                expected::ADDED_REASON
            )
        );
        assert_eq!(check(&config, &[]), Ok(true));
        let moved = tree.0.join("moved");
        fs::rename(tree.0.join("test262"), &moved).unwrap();
        let error = check(&config, &[]).unwrap_err();
        assert!(error.starts_with("no Test262 checkout at "), "{error}");
        assert_eq!(
            check(&config, &["--test262", &moved.to_string_lossy()]),
            Ok(true)
        );
    }

    #[test]
    fn a_test_that_times_out_fails_the_check_even_when_listed() {
        let listed = format!(
            "{ONE_REASON}test/fail.js\ntest/module.js\ntest/strict.js strict\ntest/loop.js\n"
        );
        let (tree, config) = checkout(&listed);
        tree.write("test262/test/loop.js", "while (true) {}");
        let fast = ["--timeout-ms", "200"];
        assert_eq!(check(&config, &fast), Ok(false));
        let error = check(&config, &["--timeout-ms", "200", "--update-expected"]).unwrap_err();
        assert!(
            error.ends_with(
                "left unchanged, because 2 executions didn't finish, the first being test/loop.js:1: timed out after 200 ms"
            ),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(tree.0.join("repo/expected.txt")).unwrap(),
            listed
        );
    }

    #[test]
    fn phase_strict_checks_where_a_negative_test_throws() {
        let (tree, config) = checkout(&format!(
            "{ONE_REASON}test/fail.js\ntest/module.js\ntest/strict.js strict\n"
        ));
        tree.write(
            "test262/test/late.js",
            "/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nthrow new SyntaxError('late');",
        );
        assert_eq!(check(&config, &[]), Ok(true));
        assert_eq!(check(&config, &["--phase-strict"]), Ok(false));
    }
}

#[cfg(test)]
mod test_support {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let dir = std::env::temp_dir().join(format!(
                    "test262-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("{}: {error}", dir.display()),
                }
            }
        }

        pub(crate) fn write(&self, relative: &str, contents: impl AsRef<[u8]>) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
