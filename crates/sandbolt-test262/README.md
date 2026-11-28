# sandbolt-test262

Run the Test262 suite or QuickJS-ng's local tests with one Rust runtime per execution. Tests run in parallel and keep a stable report order.

## The pinned suite

`test262.conf` pins a Test262 revision and turns on every feature that revision tests. `expected-failures.txt` lists the files that fail at the pin, each under the reason it fails. Fetch the revision into `test262/` beside the config, then check a run against the list:

```sh
crates/sandbolt-test262/fetch-test262.sh
cargo run --release -p sandbolt-test262 -- \
  -c crates/sandbolt-test262/test262.conf --check-expected
```

Pass `--features intl` to Cargo to check the Intl build against `expected-failures-intl.txt`. `--update-expected` changes only the list selected by the build.

The check exits with status 1 on a failure the list doesn't expect, on a listed file that passes and on an entry the suite doesn't have. A timeout, a runner panic or a test the runner couldn't set up fails the check too, even when the list holds its file. A test that the engine stops at its heap cap fails like any other, so the list can hold it.

`--update-expected` rewrites the list to match a run. It keeps each entry's reason, adds new failures under a reason to fill in, and leaves the list as it is when an execution didn't finish. `--test262 DIR` runs a checkout somewhere else. To move the pin, change `revision` in `test262.conf`, run `fetch-test262.sh` again, add the features the new revision's `features.txt` adds, and update the list.

## QuickJS-ng's configs

```sh
cargo run --release -p sandbolt-test262 -- \
  -c ../quickjs-ng/test262.conf -a --diff-errors --summary-by-dir
```

Use `-c ../quickjs-ng/tests.conf` for local tests. Local tests that rely on `qjs:os`, `qjs:bjson` or the full `qjs:std` library require those host modules. The runner provides the Test262 host and filesystem module fixtures.

`--diff-errors` compares a run with the config's `errorfile`, and `--fail-on-regression` makes new or changed errors exit with status 1. A filtered or limited `--update-errors` leaves untested rows in place.

## Options

Use `-f language/module-code --limit 50` to run a subset. The default deadline is 10 seconds per execution. Run with `--help` for the other options.

The upstream score matches negative tests by exception text, without checking where the exception occurred. The phase-strict score checks both the exception type and its phase. `--phase-strict` selects the phase-strict score for failure details, directory counts and the expected-failures check and update. `expected-failures.txt` follows the upstream score, and `--diff-errors` always uses it.

Run the config, baseline and discovery checks against a QuickJS-ng checkout:

```sh
QUICKJS_REF=/path/to/quickjs-ng cargo test -p sandbolt-test262 -- --include-ignored
```
