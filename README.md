# Sandbolt

Sandbolt is a pure-Rust port of [QuickJS-ng](https://github.com/quickjs-ng/quickjs) v0.17.0, a small embeddable JavaScript engine. Every crate builds under `#![deny(unsafe_code)]` with no external dependencies, so a Rust host can run JavaScript without linking a C runtime or carrying a heavy engine. For untrusted scripts, it enforces hard heap and stack caps before allocation, stops execution through an uncatchable interrupt handler, and exposes only the globals and callbacks the host allows.

## Install

```sh
cargo add sandbolt
```

The default build includes all six `intl-*` features. Use `JsEngine::set_locale` to set the engine's default locale.

For the small sandbox build, turn off default features:

```sh
cargo add sandbolt --no-default-features
```

Add back only the services you need, for example `cargo add sandbolt --no-default-features --features intl-collator`. To leave out just one service, turn off defaults and list the other five.

| Build | Intl services | Stripped size (MiB) |
|---|---|---:|
| No default features | None. Temporal uses ISO 8601. | 4.44 |
| `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, and Number and BigInt locale methods | 8.30 |
| `intl-datetime` | DateTimeFormat and locale methods on Date and Temporal date and time types | 8.08 |
| `intl-collator` | Collator and locale-aware `localeCompare` | 7.11 |
| `intl-displaynames` | DisplayNames | 7.96 |
| `intl-segmenter` | Segmenter and locale-aware case conversion | 5.45 |
| `intl-calendars` | Non-ISO calendars in Temporal | 5.41 |
| `intl` (default) | All six services | 15.38 |

These are `sandbolt-runtime`'s release `bench` example sizes on Linux x86-64 with Rust 1.97.1 and `CARGO_PROFILE_RELEASE_STRIP=symbols`. Each `intl-*` row enables only that feature. The sizes aren't additive. Every Intl feature includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat` and `Intl.supportedValuesOf`. DateTimeFormat shares digits and calendar data without enabling the number services or non-ISO Temporal calendars.

## Example

```rust
use sandbolt::{EngineError, EngineLimits, EvalOptions, JsEngine};

fn main() -> Result<(), EngineError> {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 4 * 1024 * 1024,
        stack_bytes: 256 * 1024,
    })?;

    let sum = engine.eval_to_string(
        "[1, 2, 3].reduce((a, b) => a + b, 0)",
        EvalOptions::default(),
    )?;
    assert_eq!(sum, "6");

    let err = engine.eval_to_string(
        "throw new TypeError('bad input')",
        EvalOptions::default(),
    );
    assert!(matches!(
        err,
        Err(EngineError::Thrown { ref message, .. }) if message == "TypeError: bad input"
    ));

    Ok(())
}
```

To stop a script from another thread, use `JsEngine::interrupt_handle`. A stop returns `EngineError::Interrupted` and cannot be caught in JavaScript. No filesystem, network or OS globals are installed by default.

Use `JsEngine::scope` to install Rust functions and objects, and convert values between Rust and JavaScript as they cross:

```rust
use sandbolt::{EngineError, EngineLimits, EvalOptions, JsEngine};

fn main() -> Result<(), EngineError> {
    let mut engine = JsEngine::new(EngineLimits::default())?;
    engine.scope(|scope| {
        let add = scope.new_function("add", 2, |scope, call| {
            let a: f64 = scope.arg(call.args, 0)?;
            let b: f64 = scope.arg(call.args, 1)?;
            scope.to_js(a + b)
        })?;
        scope.define_global("add", add)
    })?;

    let sums = engine.eval_with("[add(1, 2), add(3, 4)]", EvalOptions::default(), |scope, list| {
        scope.from_js::<Vec<f64>>(list)
    })?;
    assert_eq!(sums, [3.0, 7.0]);
    Ok(())
}
```

The host API also reads and defines properties, borrows `ArrayBuffer` and typed array bytes, settles promises from any thread and awaits them as Rust futures without an async runtime, builds modules from Rust values, compiles a script once for many engines, and sets the clock, random source, time zone and locale. The [embedding API documentation](https://docs.rs/sandbolt) covers each.

## Benchmarks and footprint

The table compares default release builds of Sandbolt at commit `5d1faf5` (`cargo build --release`, `rustc 1.97.1`) against C QuickJS-ng v0.17.0 (`6d46d07`, `-O3 -DNDEBUG`). Clang 21.1.8 was the fastest of three C compilers tested, and ratios below 1.000 mean Sandbolt took less time.

| Metric | Sandbolt | C QuickJS-ng v0.17.0 |
|---|---:|---:|
| `microbench.js` median total, 20 rounds (ns) | 4,246.01 | 4,315.15 (Clang 21.1) |
| `microbench.js` geometric mean vs Clang 21.1 (95% CI) | 0.956 (0.954 to 0.958) | 1.000 |
| `microbench.js` total ratio vs Clang 21.1 (95% CI) | 0.985 (0.981 to 0.995) | 1.000 |
| Bootstrap heap used, pre- and post-GC (KiB) | 115.4 | 84.4 |
| RSS per retained post-GC engine, 32 engines (KiB) | 106.0 | not measured |
| Cold engine startup p50, 50 runs (ms) | 0.190 | 0.040 |
| Test262 errors, QuickJS-ng's `test262.conf` (below) | 0 / 82,220 | 49 / 82,220 |
| `unsafe` blocks / external runtime crates | 0 / 0 | C codebase |

The `microbench.js` numbers come from 20 randomized-order paired rounds of all 57 tests timed with `os.now` on an AMD EPYC 9R45 pinned to CPU 0. On that suite, Sandbolt takes less time than C QuickJS-ng in both geometric mean (each test weighted equally) and total time. Against GCC 13.4.0 (`4,523.44` ns median total), Sandbolt's geometric mean is `0.930` (95% CI `0.928` to `0.932`) and total ratio is `0.939` (95% CI `0.935` to `0.946`). Against GCC 15.2.0 (`4,739.62` ns median total), the geometric mean is `0.849` (95% CI `0.846` to `0.853`) and total ratio is `0.897` (95% CI `0.891` to `0.908`). All intervals are exact binomial 95% intervals for the median round.

C stays ahead on cold engine startup and bootstrap heap because Sandbolt builds its initial shapes and intrinsics at boot rather than cloning static tables. On `microbench.js`, Clang 21.1 leads in median time on 28 of the 57 tests (Sandbolt leads on 29), including function calls, closures, regular expressions and `Array.prototype.sort`. These numbers hold for this virtualized Zen 5 host, these default release builds (without LTO or PGO), and QuickJS's microbenchmark suite rather than full application workloads.

## Test262

The default build passes all ECMA-262 tests and 53,792 of 53,795 files overall in `tc39/test262` at `2e58f87`, with nothing skipped. The [three expected failures](crates/sandbolt-test262/expected-failures-intl.txt) are one Intl Temporal test and two SpiderMonkey staging tests. See [the runner's README](crates/sandbolt-test262/README.md) to reproduce the run.

On `tc39/test262` (`5ef1e57`) using QuickJS-ng's `test262.conf` (`-a -m --phase-strict`), with the same 4,802 excluded and 5,736 skipped tests as upstream, Sandbolt passes all 82,224 executed variants with 0 errors. Upstream C QuickJS-ng v0.17.0 reports 49 errors on the same configuration without `--phase-strict`. Its runner executes 82,220 variants, because it treats files whose names differ only in leading zeros, such as `escaped-hash-u0023.js` and `escaped-hash-u23.js`, as one file.

## V8 conformance

Sandbolt also runs V8's Intl, mjsunit, Mozilla and WebKit suites. The [V8 runner](crates/sandbolt/tests/v8_conformance/README.md) documents the pinned checkout and how to run it.

## License

Sandbolt is licensed under the [MIT License](LICENSE), Copyright (c) 2026 Mesa Hills Research. As a port of [QuickJS-ng](https://github.com/quickjs-ng/quickjs), the parts derived from it carry QuickJS-ng's MIT notice ([LICENSE-QUICKJS](LICENSE-QUICKJS)), crediting Fabrice Bellard, Charlie Gordon, Ben Noordhuis, Saúl Ibarra Corretgé and the QuickJS-ng contributors. See [NOTICE](NOTICE) for those attributions and for the Unicode Character Database tables in `sandbolt-unicode`, which are under the Unicode License v3.
