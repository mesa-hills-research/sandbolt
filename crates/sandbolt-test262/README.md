# sandbolt-test262

Run the Test262 suite or QuickJS-ng's local tests with one Rust runtime per execution. Tests run in parallel, but the report order stays the same.

## The pinned suite

`test262.conf` pins a Test262 revision and enables every feature it tests. `expected-failures.txt` groups the files that fail at this revision by reason. Fetch the revision into `test262/` next to the config file and check the results against the list:

```sh
crates/sandbolt-test262/fetch-test262.sh
cargo run --release -p sandbolt-test262 -- \
  -c crates/sandbolt-test262/test262.conf --check-expected
```

Pass `--features intl` to Cargo to check the Intl build against `expected-failures-intl.txt`. `--update-expected` changes only the list selected by the build.

The check exits with status 1 if an unlisted test fails, a listed test passes, or a listed file is missing from the suite. Timeouts, runner panics, and setup errors fail the check even for listed files. A test that hits the engine's heap cap counts as an ordinary failure and can go on the list.

`--update-expected` rewrites the list to match a run. It preserves existing reasons and adds new failures under a placeholder for you to fill in. If any execution didn't finish, the list stays unchanged. Use `--test262 DIR` to run a checkout in another directory.

To change the pinned revision:

1. Edit `revision` in `test262.conf`.
2. Run `fetch-test262.sh` again.
3. Enable any new features listed in the revision's `features.txt`.
4. Update the expected failures.

## QuickJS-ng's configs

```sh
cargo run --release -p sandbolt-test262 -- \
  -c ../quickjs-ng/test262.conf -a --diff-errors --summary-by-dir
```

Use `-c ../quickjs-ng/tests.conf` for local tests. Local tests that rely on `qjs:os`, `qjs:bjson`, or the full `qjs:std` library require those host modules. The runner provides the Test262 host and filesystem module fixtures.

`--diff-errors` compares a run with the config's `errorfile`. With `--fail-on-regression`, new or changed errors cause the runner to exit with status 1. A filtered or limited `--update-errors` leaves untested rows in place.

## Options

Use `-f language/module-code --limit 50` to run a subset. The default deadline is 10 seconds per execution. Run with `--help` for the other options.

The upstream score matches negative tests by exception text without checking where the exception occurred. The phase-strict score checks both the exception type and its phase.

Use `--phase-strict` to select the phase-strict score for failure details, directory counts, and checks or updates to the expected failures. `expected-failures.txt` follows the upstream score. `--diff-errors` always uses the upstream score.

Run the config, baseline, and discovery checks against a QuickJS-ng checkout:

```sh
QUICKJS_REF=/path/to/quickjs-ng cargo test -p sandbolt-test262 -- --include-ignored
```
