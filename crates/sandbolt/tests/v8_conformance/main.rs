#![cfg(feature = "intl")]
#![deny(unsafe_code)]

mod realm;
mod shell;
mod suite;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use shell::Outcome;
use suite::{Checkout, Suite};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Fail,
    Either,
    Skip,
    Skip64,
}

#[derive(Debug)]
struct Expectation<'a> {
    kind: Kind,
    reason: &'a str,
}

type Expectations<'a> = BTreeMap<&'a str, Expectation<'a>>;

fn expectations(source: &str) -> Result<Expectations<'_>, String> {
    let mut entries = BTreeMap::new();
    for (i, line) in source.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad_line = || {
            format!(
                "Invalid V8 expectation on line {}. Use path, outcome and reason separated by tabs.",
                i + 1
            )
        };
        let mut columns = line.split('\t');
        let path = columns.next().unwrap();
        let kind = match columns.next() {
            Some("fail") => Kind::Fail,
            Some("either") => Kind::Either,
            Some("skip") => Kind::Skip,
            Some("skip64") => Kind::Skip64,
            _ => return Err(bad_line()),
        };
        let reason = columns.next().ok_or_else(bad_line)?.trim();
        if reason.is_empty()
            || columns.next().is_some()
            || !path.starts_with("test/")
            || path.trim() != path
            || (matches!(kind, Kind::Fail | Kind::Either)
                && !path.ends_with(".js")
                && !path.ends_with(".mjs"))
            || path
                .trim_end_matches('/')
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(bad_line());
        }
        if (kind != Kind::Skip64 || usize::BITS == 64)
            && entries.insert(path, Expectation { kind, reason }).is_some()
        {
            return Err(format!("Duplicate V8 expectation for {path}"));
        }
    }
    Ok(entries)
}

fn expected<'a>(
    entries: &'a Expectations<'a>,
    file: &str,
) -> Option<(&'a str, &'a Expectation<'a>)> {
    entries
        .get_key_value(file)
        .map(|(&path, entry)| (path, entry))
        .or_else(|| {
            file.rmatch_indices('/').find_map(|(i, _)| {
                entries
                    .get_key_value(&file[..=i])
                    .map(|(&path, entry)| (path, entry))
            })
        })
}

struct Test<'a> {
    suite: Suite,
    file: String,
    expected: Option<(&'a str, &'a Expectation<'a>)>,
}

impl Test<'_> {
    fn run(&self, root: &Arc<Checkout>, timeout: Duration) -> Outcome {
        if let Some((_, entry)) = self.expected
            && matches!(entry.kind, Kind::Skip | Kind::Skip64)
        {
            return Outcome::Skip(entry.reason.to_owned());
        }
        if self.suite == Suite::Mozilla && suite::mozilla_platform_skip(&self.file) {
            return Outcome::Skip("excluded for this platform by mozilla.status".into());
        }
        std::panic::catch_unwind(|| shell::run(root, self.suite, &self.file, timeout))
            .unwrap_or_else(|panic| {
                let reason = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic");
                Outcome::Broken(format!("engine panicked: {reason}"))
            })
    }
}

fn run_parallel(root: &Arc<Checkout>, tests: &[Test<'_>], jobs: usize) -> Vec<Outcome> {
    let mut results = thread::scope(|scope| {
        (0..jobs.min(tests.len()))
            .map(|worker| {
                thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        tests
                            .iter()
                            .enumerate()
                            .skip(worker)
                            .step_by(jobs)
                            .map(|(i, test)| (i, test.run(root, Duration::from_secs(5))))
                            .collect::<Vec<_>>()
                    })
                    .expect("start V8 test worker")
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|worker| worker.join().expect("join V8 test worker"))
            .collect::<Vec<_>>()
    });
    results.sort_unstable_by_key(|(i, _)| *i);
    results
        .into_iter()
        .map(|(i, outcome)| {
            if outcome == Outcome::Timeout {
                // Retry without other tests running, as Ekuma does.
                thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn({
                        let root = root.clone();
                        let file = tests[i].file.clone();
                        let suite = tests[i].suite;
                        move || {
                            Test {
                                suite,
                                file,
                                expected: None,
                            }
                            .run(&root, Duration::from_secs(20))
                        }
                    })
                    .expect("start V8 timeout retry")
                    .join()
                    .expect("join V8 timeout retry")
            } else {
                outcome
            }
        })
        .collect()
}

fn unexpected(outcome: &Outcome, kind: Option<Kind>) -> Option<&str> {
    let accepts_failure = matches!(kind, Some(Kind::Fail | Kind::Either));
    match outcome {
        Outcome::Pass if kind == Some(Kind::Fail) => Some("newly passing test"),
        Outcome::Skip(_) if accepts_failure => Some("listed test was skipped"),
        Outcome::Fail(reason) if !accepts_failure => Some(reason),
        Outcome::Broken(reason) => Some(reason),
        Outcome::Timeout => Some("exceeded the isolated test timeout"),
        _ => None,
    }
}

fn checkout_path() -> PathBuf {
    if let Some(path) = env::var_os("SANDBOLT_V8") {
        return path.into();
    }
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .expect("Set SANDBOLT_V8 to the checkout from fetch-v8.sh")
        .join("sandbolt/v8")
}

#[test]
#[ignore = "needs the pinned V8 checkout from fetch-v8.sh"]
fn v8_conformance() {
    let root = Arc::new(Checkout::open(&checkout_path()).unwrap_or_else(|error| {
        panic!("Run crates/sandbolt/tests/v8_conformance/fetch-v8.sh first. {error}")
    }));
    root.verify().unwrap();
    let filter = env::var("SANDBOLT_V8_FILTER").unwrap_or_default();
    let jobs = env::var("SANDBOLT_V8_JOBS").map_or_else(
        |_| thread::available_parallelism().map_or(1, usize::from),
        |value| {
            value
                .parse::<std::num::NonZeroUsize>()
                .expect("SANDBOLT_V8_JOBS must be a positive integer")
                .get()
        },
    );
    let entries = expectations(include_str!("expectations.tsv")).unwrap();
    let mut tests = Vec::new();
    let mut matched = BTreeSet::new();
    for suite in Suite::ALL {
        for file in suite.discover(&root, &filter).unwrap() {
            let expected = expected(&entries, &file);
            if let Some((path, _)) = expected {
                matched.insert(path);
            }
            tests.push(Test {
                suite,
                file,
                expected,
            });
        }
    }
    assert!(!tests.is_empty(), "No V8 tests match {filter:?}");
    let outcomes = run_parallel(&root, &tests, jobs);
    let mut report = env::var_os("SANDBOLT_V8_REPORT")
        .map(|file| BufWriter::new(fs::File::create(file).expect("create V8 report")));
    let mut errors = Vec::new();
    for suite in Suite::ALL {
        let (mut selected, mut passed, mut failed, mut skipped, mut listed, mut unexpected_count) =
            (0, 0, 0, 0, 0, 0);
        for (test, outcome) in tests
            .iter()
            .zip(&outcomes)
            .filter(|(test, _)| test.suite == suite)
        {
            selected += 1;
            let kind = test.expected.map(|(_, entry)| entry.kind);
            if let Some(reason) = unexpected(outcome, kind) {
                errors.push(format!(
                    "{}: {}",
                    test.file,
                    reason.replace(['\n', '\r'], " ")
                ));
                unexpected_count += 1;
            }
            let (status, reason) = match outcome {
                Outcome::Pass => {
                    passed += 1;
                    ("pass", "")
                }
                Outcome::Skip(reason) => {
                    skipped += 1;
                    ("skip", reason.as_str())
                }
                Outcome::Fail(reason) => {
                    failed += 1;
                    listed += usize::from(matches!(kind, Some(Kind::Fail | Kind::Either)));
                    ("fail", reason.as_str())
                }
                Outcome::Broken(reason) => ("broken", reason.as_str()),
                Outcome::Timeout => ("timeout", "exceeded the isolated test timeout"),
            };
            if let Some(report) = &mut report {
                writeln!(
                    report,
                    "{}\t{}\t{}",
                    test.file,
                    status,
                    reason.replace(['\n', '\r', '\t'], " ")
                )
                .unwrap();
            }
        }
        if selected != 0 {
            println!(
                "{:7}  selected {selected:5}  run {:5}  passed {passed:5}  failed {failed:4}  listed {listed:4}  skipped {skipped:5}  unexpected {unexpected_count:4}",
                suite.name(),
                selected - skipped
            );
        }
    }
    for path in entries.keys() {
        if (filter.is_empty() || (!path.ends_with('/') && path.contains(&filter)))
            && !matched.contains(path)
        {
            errors.push(format!("{path}: listed test was not found"));
        }
    }
    if let Some(report) = &mut report {
        report.flush().unwrap();
    }
    for error in errors.iter().take(20) {
        eprintln!("{error}");
    }
    assert!(
        errors.is_empty(),
        "{} unexpected V8 results. Set SANDBOLT_V8_REPORT to save all results.",
        errors.len()
    );
}

#[test]
fn check_rejects_unlisted_failures_and_new_passes() {
    let failures = "test/intl/fail.js\tfail\trequires an Intl service\n";
    let entries = expectations(failures).unwrap();
    assert_eq!(
        expected(&entries, "test/intl/fail.js").unwrap().1.reason,
        "requires an Intl service"
    );
    assert!(expectations("test/intl/fail.js\tfail\t").is_err());
    assert!(expectations(&failures.repeat(2)).is_err());
    assert_eq!(
        unexpected(&Outcome::Pass, Some(Kind::Fail)),
        Some("newly passing test")
    );
    assert_eq!(unexpected(&Outcome::Pass, None), None);
    let failure = Outcome::Fail("assertion".into());
    assert_eq!(unexpected(&failure, Some(Kind::Fail)), None);
    assert_eq!(unexpected(&failure, None), Some("assertion"));
    let entries = expectations("test/mozilla/case.js\teither\tpermits both results\n").unwrap();
    let kind = expected(&entries, "test/mozilla/case.js").map(|(_, entry)| entry.kind);
    assert_eq!(kind, Some(Kind::Either));
    assert_eq!(unexpected(&Outcome::Pass, kind), None);
    assert_eq!(unexpected(&failure, kind), None);
    for outcome in [
        Outcome::Timeout,
        Outcome::Broken("missing harness".into()),
        Outcome::Skip("missing feature".into()),
    ] {
        assert!(unexpected(&outcome, Some(Kind::Fail)).is_some());
        assert!(unexpected(&outcome, kind).is_some());
    }
}

#[test]
fn shell_results_follow_v8() {
    let temp = env::temp_dir().join(format!("sandbolt-v8-shell-{}", std::process::id()));
    fs::create_dir_all(temp.join("test/mjsunit")).unwrap();
    fs::create_dir_all(temp.join("test/mozilla/data/ecma")).unwrap();
    fs::create_dir_all(temp.join("test/webkit/resources")).unwrap();
    let root = Arc::new(Checkout::open(&temp).unwrap());
    let write = |file: &str, source| fs::write(temp.join(file), source).unwrap();
    let run = |suite, file| shell::run(&root, suite, file, Duration::from_secs(1));

    let js = "test/mjsunit/case.js";
    write("test/mjsunit/mjsunit.js", "let order = 'H';");
    write("test/mjsunit/load.mjs", "order += 'L';");
    write("test/mjsunit/module.mjs", "export const value = 42;");
    write("test/mjsunit/helper.js", "order += 'F';");
    write(
        js,
        "// Files: test/mjsunit/helper.js\nload('test/mjsunit/load.mjs');\n\
        const cancelled = setTimeout(() => { throw Error('cancelled'); });\n\
        clearTimeout(cancelled);\n\
        import('./module.mjs').then(ns => { if (ns.value === 42) order += 'M'; });\n\
        setTimeout(() => { if (order !== 'HFLM') throw Error(order); });",
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(
        js,
        "// Flags: --throws\nsetTimeout(() => { throw Error('timer'); });",
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(
        js,
        "try { quit(0); } catch (_) { throw Error('quit was caught'); }",
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(js, "// Flags: --throws\nquit(0);");
    assert!(matches!(run(Suite::Mjsunit, js), Outcome::Fail(_)));
    write(js, "// Flags: --throws\nquit(1);");
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(
        js,
        r#"
        const isolated = Realm.create();
        const same = Realm.createAllowCrossRealmAccess();
        if (Realm.eval(isolated, 'Realm.current()') !== isolated) throw Error('current realm');
        Realm.shared = { counter: 0 };
        Realm.eval(isolated, 'var local = 7; setTimeout(() => Realm.shared.counter++);');
        if (Realm.eval(isolated, 'local') !== 7 || typeof local !== 'undefined') throw Error('bindings');
        if (Realm.eval(isolated, 'Object') === Object) throw Error('intrinsics');
        if (Realm.eval(isolated, 'globalThis') !== Realm.global(isolated)) throw Error('global view');
        try { Realm.global(isolated).local; throw Error('access granted'); }
        catch (error) { if (!(error instanceof TypeError)) throw error; }
        Realm.global(same).sameOrigin = 42;
        if (Realm.eval(same, 'sameOrigin') !== 42) throw Error('same-origin access');
        setTimeout(() => { if (Realm.shared.counter !== 1) throw Error('timer order'); });
    "#,
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    fs::write(temp.join("test/mjsunit/bytes.bin"), [0_u8, 128, 255]).unwrap();
    write(
        js,
        r#"
        // Flags: --expose-gc
        const bytes = new Uint8Array(readbuffer('test/mjsunit/bytes.bin'));
        if (bytes.join() !== '0,128,255') throw Error('fixture bytes');
        const peer = Realm.create();
        const div = Realm.eval(peer, 'new d8.dom.Div()');
        const own = new d8.dom.Div();
        let getter;
        for (let proto = Object.getPrototypeOf(own); proto && !getter; proto = Object.getPrototypeOf(proto)) {
            getter = Object.getOwnPropertyDescriptor(proto, 'nodeType')?.get;
        }
        if (getter.call(div) !== 1) throw Error('foreign DOM brand');
        const start = Realm.eval(peer, `performance.mark('from-peer')`);
        if (performance.measure('since-peer', 'from-peer').startTime !== start.startTime) throw Error('shared mark');
        let optsRead = false;
        try { gc({get execution() { optsRead = true; throw 42; }}); }
        catch (error) { if (error !== 42) throw error; }
        if (!optsRead) throw Error('GC options');
        Realm.eval(peer, `onerror = message => { Realm.shared = message; };
            setTimeout(() => {throw Error('peer timer');});`);
        setTimeout(() => {
            if (Realm.shared !== 'Uncaught Error: peer timer') throw Error('exception reporting');
            quit(0);
        });
    "#,
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(
        js,
        r#"
        const buffer = new Int32Array(new SharedArrayBuffer(4));
        Atomics.waitAsync(buffer, 0, 0);
        Atomics.waitAsync(buffer, 0, 0, 5).value.then(result => {
            if (result !== 'timed-out') throw Error(result);
            setTimeout(() => quit(1));
        });
    "#,
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Fail("quit(1)".into()));
    write(
        js,
        "Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 0);",
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(
        js,
        r#"
        // Flags: --enable-queue-microtask
        const peer = Realm.createAllowCrossRealmAccess();
        const foreignError = Realm.eval(peer, 'TypeError');
        const foreignVersion = Realm.eval(peer, 'version');
        if (foreignVersion() !== version()) throw Error('version');
        Realm.eval(peer, `onerror = message => { Realm.shared = message; };`);
        queueMicrotask(Realm.eval(peer, '() => { throw Error("peer microtask"); }'));
        setTimeout(() => {
            if (Realm.shared !== 'Uncaught Error: peer microtask') throw Error('microtask reporting');
            Realm.navigate(peer);
            try { foreignVersion(); throw Error('version allowed a retired realm'); }
            catch (error) { if (!(error instanceof foreignError)) throw error; }
        });
    "#,
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    let module = "test/mjsunit/entry.mjs";
    write(module, "await new Promise(resolve => setTimeout(resolve));");
    assert_eq!(run(Suite::Mjsunit, module), Outcome::Pass);
    write(
        module,
        "await new Promise(() => {}); throw Error('unreachable');",
    );
    assert_eq!(
        run(Suite::Mjsunit, module),
        Outcome::Fail("module evaluation is still pending".into())
    );

    let moz = "test/mozilla/data/ecma/case-n.js";
    write(
        "test/mozilla/mozilla-shell-emulation.js",
        "let order = 'M';",
    );
    write("test/mozilla/data/shell.js", "order += 'D';");
    write("test/mozilla/data/ecma/shell.js", "order += 'E';");
    write(
        moz,
        "if (order === 'MDE') print('FAILED! negative assertion');",
    );
    assert_eq!(run(Suite::Mozilla, moz), Outcome::Pass);
    write(moz, "quit();");
    assert!(matches!(run(Suite::Mozilla, moz), Outcome::Fail(_)));
    let moz = "test/mozilla/data/ecma/case.js";
    write(moz, "print('FAILED! assertion'); quit();");
    assert_eq!(
        run(Suite::Mozilla, moz),
        Outcome::Fail("FAILED! assertion".into())
    );

    let webkit = "test/webkit/case.js";
    write("test/webkit/resources/standalone-pre.js", "print('PRE');");
    write("test/webkit/resources/standalone-post.js", "print('POST');");
    write(
        "test/webkit/case-expected.txt",
        "# comment\r\nPRE\r\n PASS 42\r\nPOST\r\n",
    );
    write(webkit, "print('PASS', 42);");
    assert_eq!(run(Suite::WebKit, webkit), Outcome::Pass);
    write(webkit, "print('FAIL', 42); quit(0);");
    assert!(matches!(run(Suite::WebKit, webkit), Outcome::Fail(_)));
    write(
        js,
        "// Flags: --expose-gc\nPromise.reject(new Error('unhandled')); gc();",
    );
    let unhandled = run(Suite::Mjsunit, js);
    assert!(
        matches!(unhandled, Outcome::Fail(ref reason) if reason.contains("unhandled")),
        "{unhandled:?}"
    );
    write(
        js,
        "const p = Promise.reject(1); setTimeout(() => p.catch(() => {}));",
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    write(
        js,
        "// Flags: --ignore-unhandled-promises\nPromise.reject(1);",
    );
    assert_eq!(run(Suite::Mjsunit, js), Outcome::Pass);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn d8_termination_respects_execution_stage() {
    let temp = env::temp_dir().join(format!("sandbolt-v8-stop-{}", std::process::id()));
    fs::create_dir_all(temp.join("test/mjsunit")).unwrap();
    fs::create_dir_all(temp.join("test/webkit/resources")).unwrap();
    let root = Arc::new(Checkout::open(&temp).unwrap());
    let write = |file: &str, source: &str| fs::write(temp.join(file), source).unwrap();
    let run = |suite, file| shell::run(&root, suite, file, Duration::from_secs(1));
    write("test/mjsunit/mjsunit.js", "");
    let script = "test/mjsunit/stop.js";
    let module = "test/mjsunit/stop.mjs";
    let checkpoint = Outcome::Fail("d8 terminated during the script's microtask checkpoint".into());
    write(script, "d8.terminate();");
    assert_eq!(run(Suite::Mjsunit, script), checkpoint);
    write(
        script,
        "d8.terminate(); (() => {})(); throw Error('after terminate');",
    );
    assert_eq!(run(Suite::Mjsunit, script), Outcome::Pass);
    for file in [script, module] {
        write(file, r#"import('data:text/javascript,d8.terminateNow()');"#);
    }
    assert_eq!(run(Suite::Mjsunit, script), checkpoint);
    assert_eq!(run(Suite::Mjsunit, module), Outcome::Pass);
    for stop in [
        "d8.terminateNow();",
        "setTimeout(() => { d8.terminate(); (() => {})(); });",
    ] {
        write(
            script,
            &format!("Promise.reject(Error('unhandled')); {stop}"),
        );
        assert!(
            matches!(run(Suite::Mjsunit, script), Outcome::Fail(reason) if reason.contains("unhandled promise rejection"))
        );
        write(
            script,
            &format!("// Flags: --ignore-unhandled-promises\nPromise.reject(1); {stop}"),
        );
        assert_eq!(run(Suite::Mjsunit, script), Outcome::Pass);
    }
    write(
        script,
        "setTimeout(() => {\n\
           Promise.resolve().then(() => { throw Error('queued job'); });\n\
           d8.terminateNow();\n\
         });",
    );
    assert_eq!(run(Suite::Mjsunit, script), Outcome::Pass);
    write(
        script,
        "setTimeout(() => { throw Error('earlier timer'); });\n\
         setTimeout(() => d8.terminateNow());",
    );
    assert!(
        matches!(run(Suite::Mjsunit, script), Outcome::Fail(reason) if reason.contains("earlier timer"))
    );
    write(
        script,
        "setTimeout(() => d8.terminateNow()); setTimeout(() => {throw Error('not run');});",
    );
    assert_eq!(
        run(Suite::Mjsunit, script),
        Outcome::Fail("d8 terminated with pending foreground tasks".into())
    );
    let webkit = "test/webkit/stop.js";
    write("test/webkit/resources/standalone-pre.js", "");
    write("test/webkit/resources/standalone-post.js", "");
    write("test/webkit/stop-expected.txt", "before\n");
    write(
        webkit,
        "print('before'); Promise.resolve().then(() => print('job'));\n\
         try { d8.terminateNow(); print('after'); }\n\
         catch { print('catch'); } finally { print('finally'); }",
    );
    assert_eq!(run(Suite::WebKit, webkit), Outcome::Pass);
    write(
        webkit,
        "Promise.resolve().then(() => print('job'));\n\
         throw { toString() { print('before'); d8.terminate(); for (;;) {} } };",
    );
    assert_eq!(run(Suite::WebKit, webkit), Outcome::Pass);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn v8_directives_keep_order_and_exclude_native_assertions() {
    let src = "// Flags: --no_lazy --throws --icu-locale=fr_CA\n// Files: one.js two.js\n// Environment Variables: LANG=de_DE.UTF-8 TZ=America/Denver\n// Files: three.js\n// NO HARNESS\n";
    let d = suite::Directives::parse(Suite::Mjsunit, "test/mjsunit/case.js", src).unwrap();
    assert_eq!(d.files, ["one.js", "two.js", "three.js"]);
    assert_eq!(d.locale, "fr-CA");
    assert_eq!(d.zone, "America/Denver");
    assert!(d.no_harness && d.throws);
    let src = "// Flags: --allow-natives-syntax\n%GetOptimizationStatus(f);";
    assert!(suite::Directives::parse(Suite::Mjsunit, "test/mjsunit/case.js", src).is_err());
    assert!(
        suite::Directives::parse(
            Suite::Mjsunit,
            "test/mjsunit/compare-nil.js",
            "// Flags: --allow-natives-syntax"
        )
        .is_ok()
    );
}
