# Sandbolt

Sandbolt is an embeddable JavaScript engine from Mesa Hills Research. It is written in Rust with no unsafe code or external dependencies. Intl is on by default.

To sandbox a script, set a heap cap and a stack budget. An exact heap ledger charges owned capacity before allocation. The host can interrupt a script from another thread and choose which functions, objects and modules it can use.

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

The [host API](https://docs.rs/sandbolt) also reads and defines properties and borrows `ArrayBuffer` and typed array bytes. Settle promises from any thread or await them as Rust futures. Compile scripts once for many engines, build modules from Rust values and set the engine's clock, random source, time zone and locale.

## Conformance

With Intl enabled, Sandbolt passes 53,792 of 53,795 [Test262](https://github.com/tc39/test262/tree/2e58f87) files without skipping any. The three listed failures are:

- [`Temporal/ZonedDateTime/links.js`](https://github.com/tc39/test262/blob/2e58f87/test/intl402/Temporal/ZonedDateTime/links.js) expects time-zone links and historical offsets that differ from current IANA data.
- [`block-scoped-functions-annex-b-arguments.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/lexical-environment/block-scoped-functions-annex-b-arguments.js) and [`regress-602621.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/regress/regress-602621.js) are SpiderMonkey staging tests. They expect a block function named `arguments` to replace the arguments object, which Annex B leaves in place.

See [the Test262 runner](crates/sandbolt-test262/README.md) for the command to check the Intl build.

Sandbolt runs the same selection of V8's own test suites as Ekuma 0.2.0, with zero unexpected results. These are counts of passing files. The [V8 runner](crates/sandbolt/tests/v8_conformance/README.md) lists the exclusions and how to run the suites.

| V8 suite | Sandbolt passes | Ekuma passes |
|---|---:|---:|
| Intl | 278 [final] | 286 |
| mjsunit | 2,591 [final] | 2,615 |
| Mozilla | 1,493 [final] | 1,500 |
| WebKit | 467 [final] | 477 |

Sandbolt runs 549,149 cases from the [ICU fixtures](crates/sandbolt-intl/README.md#icu-conformance) with zero unexpected differences. The [expected differences](crates/sandbolt/tests/icu_conformance/expected-differences.tsv) list the cases that do not match ICU.

## Performance

The tests run on AWS m8a.4xlarge (AMD EPYC 9R45, x86-64) and m8g.4xlarge (Graviton4, ARM64). Both Sandbolt versions use Rust 1.97.1 release builds of the runtime without Intl. QuickJS-ng v0.17.0 uses Clang 21.1.8 with `-O3`. Ekuma v0.2.0 uses Go 1.27.4 with `GOMAXPROCS=1`.

Each run starts a fresh process pinned to CPU 0. Each round shuffles the order of engines and benchmarks. The V8 suite v7 runs for 10 rounds. QuickJS-ng's `microbench.js` runs for 20 rounds using `os.now`.

Each ratio divides Sandbolt's time by the comparison engine's time. Below 1 is faster and above 1 is slower. The tables report the median across rounds. The geometric means weight each benchmark equally within each round.

### x86-64 (AMD EPYC 9R45)

| Benchmark | vs Sandbolt 0.1.1 | vs QuickJS-ng | vs Ekuma |
|---|---:|---:|---:|
| Richards | [final] | [final] | [final] |
| DeltaBlue | [final] | [final] | [final] |
| Crypto | [final] | [final] | [final] |
| RayTrace | [final] | [final] | [final] |
| EarleyBoyer | [final] | [final] | [final] |
| RegExp | [final] | [final] | [final] |
| Splay | [final] | [final] | [final] |
| NavierStokes | [final] | [final] | [final] |
| V8 geometric mean | [final] | [final] | [final] |
| `microbench.js` geometric mean | [final] | [final] | [final] |

### ARM64 (Graviton4)

| Benchmark | vs Sandbolt 0.1.1 | vs QuickJS-ng | vs Ekuma |
|---|---:|---:|---:|
| Richards | [final] | [final] | [final] |
| DeltaBlue | [final] | [final] | [final] |
| Crypto | [final] | [final] | [final] |
| RayTrace | [final] | [final] | [final] |
| EarleyBoyer | [final] | [final] | [final] |
| RegExp | [final] | [final] | [final] |
| Splay | [final] | [final] | [final] |
| NavierStokes | [final] | [final] | [final] |
| V8 geometric mean | [final] | [final] | [final] |
| `microbench.js` geometric mean | [final] | [final] | [final] |

### Startup and heap

Cold start measures `JsEngine::new`, not process launch. The table gives the median across rounds of the p50 for 50 calls. Bootstrap heap is the engine ledger's use just after startup and a collection. These measurements compare only the two Sandbolt releases.

| Machine | Metric | Sandbolt 0.1.1 | Sandbolt 0.2.0 |
|---|---|---:|---:|
| AMD EPYC 9R45 | Cold start (ms) | [final] | [final] |
| AMD EPYC 9R45 | Bootstrap heap (KiB) | [final] | [final] |
| Graviton4 | Cold start (ms) | [final] | [final] |
| Graviton4 | Bootstrap heap (KiB) | [final] | [final] |

## Differential tests

Compare Sandbolt with QuickJS-ng v0.17.0 and Node.js 24. Set `QJS_REF` to a checkout with `build/qjs` and put `node` on `PATH`.

```sh
QJS_REF=/path/to/quickjs cargo test --release -p sandbolt --no-default-features --test differential -- --ignored --nocapture
```

See [case selection and allowed differences](crates/sandbolt/tests/differential/README.md).

## License

Sandbolt is licensed under the [MIT License](LICENSE), Copyright (c) 2026 Mesa Hills Research.

Sandbolt began as a Rust port of [QuickJS-ng](https://github.com/quickjs-ng/quickjs) v0.17.0. The parts derived from QuickJS-ng retain [its MIT notice](LICENSE-QUICKJS). See [NOTICE](NOTICE) for all attributions.
