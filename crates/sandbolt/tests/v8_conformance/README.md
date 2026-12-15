# V8 conformance

The runner uses the same V8 revision and four suites as [Ekuma 0.2.0](https://github.com/hajimehoshi/ekuma/tree/v0.2.0). It loads V8's harness files from the checkout, including `mjsunit.js`, the Mozilla shell scripts, and the WebKit output fixtures.

```sh
crates/sandbolt/tests/v8_conformance/fetch-v8.sh
cargo test --release -p sandbolt --test v8_conformance -- --ignored --nocapture
```

The fetch script defaults to `$XDG_CACHE_HOME/sandbolt/v8` or `~/.cache/sandbolt/v8`. Set `SANDBOLT_V8` for another directory outside the Sandbolt checkout. The script fetches the selected V8 directories and the Mozilla data pinned by V8's `DEPS`. To change the pin, use a fresh checkout directory.

Use `SANDBOLT_V8_FILTER` to match part of a checkout-relative test path such as `test/intl/collator/`. `SANDBOLT_V8_JOBS` controls the number of test workers. Set `SANDBOLT_V8_REPORT` to save each outcome and reason as TSV. Ordinary `cargo test` skips the external suite.

Each fixture runs with the default engine limits unless the runner lists a larger budget for that fixture in `shell.rs`. These allowances do not change the engine defaults.

The check fails on an unlisted failure, a listed `fail` that now passes, or an expectation without a matching fixture. Each entry in `expectations.tsv` gives a reason.

Like Ekuma, the runner accepts either JavaScript result for `either` entries allowed by the pinned `mozilla.status`. A timeout, skip, or harness error still fails the check for these entries.

The runner reports explicit exclusions and tests that require V8 flags, optimization intrinsics, or GC modes as skips. It follows Ekuma in accepting `--allow-natives-syntax` only for reviewed tests that can run without V8 natives.
