<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/mesa-hills-research/sandbolt/main/assets/readme-header-dark.svg">
    <img src="https://raw.githubusercontent.com/mesa-hills-research/sandbolt/main/assets/readme-header-light.svg" alt="Sandbolt" width="455">
  </picture>
</h1>

Sandbolt is an embeddable JavaScript engine from Mesa Hills Research. It runs sandboxed scripts in pure Rust with no unsafe code or external dependencies. Intl is on by default.

## Install

```sh
cargo add sandbolt
```

Disable default features for a smaller build:

```sh
cargo add sandbolt --no-default-features
```

Add the `intl-*` features you need, such as `--features intl-collator`. To leave out one service, list the other five.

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

    Ok(())
}
```

See [embedding examples](docs/embedding.md) for exception handling and calling Rust from JavaScript.

## Features

- Set a heap cap and a stack budget. An exact ledger charges owned heap capacity before allocation.
- Use `JsEngine::interrupt_handle` to stop a script from another thread. Rust receives `EngineError::Interrupted`. JavaScript cannot catch the stop.
- Choose which functions, objects and modules to expose. Scripts have no filesystem, network or OS globals by default. Use `JsEngine::scope` to install Rust functions and objects and convert values between Rust and JavaScript.
- The [host API](https://docs.rs/sandbolt) reads and defines properties and borrows `ArrayBuffer` and typed array bytes. Settle promises from any thread or await them as Rust futures. Compile a script once for many engines, build modules from Rust values and set the clock, random source or time zone.
- All six `intl-*` features are on by default. Each includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat` and `Intl.supportedValuesOf`. Set the default locale with `JsEngine::set_locale`.

## Conformance

With Intl, Sandbolt passes 53,792 of 53,795 [Test262](https://github.com/tc39/test262/tree/2e58f87) files without skips. The [Test262 runner](crates/sandbolt-test262/README.md) shows how to check the Intl build. Three files are listed as failures:

- [`Temporal/ZonedDateTime/links.js`](https://github.com/tc39/test262/blob/2e58f87/test/intl402/Temporal/ZonedDateTime/links.js) expects time-zone links and historical offsets that differ from current IANA data.
- [`block-scoped-functions-annex-b-arguments.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/lexical-environment/block-scoped-functions-annex-b-arguments.js) and [`regress-602621.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/regress/regress-602621.js) are SpiderMonkey staging tests. They expect a block function named `arguments` to replace the arguments object. Annex B leaves it in place.

The [V8 runner](crates/sandbolt/tests/v8_conformance/README.md) uses Ekuma 0.2.0's suite selection and reports zero unexpected results. Like Ekuma, it follows `mozilla.status` and accepts either outcome for 64 Mozilla entries, so the pass count can vary.

| V8 suite | Sandbolt passes | Ekuma passes |
|---|---:|---:|
| Intl | 278 | 286 |
| mjsunit | 2,591 | 2,615 |
| Mozilla | 1,493 | 1,500 |
| WebKit | 467 | 477 |

The [ICU check](crates/sandbolt-intl/README.md#icu-conformance) reports zero unexpected differences across 549,149 cases. The [expected differences](crates/sandbolt/tests/icu_conformance/expected-differences.tsv) list the cases that do not match ICU.

## Performance

Each ratio is Sandbolt's time divided by the comparison engine's time. Below 1 is faster. Above 1 is slower.

### x86-64 (AMD EPYC 9R45)

| Benchmark | vs Sandbolt 0.1.1 | vs QuickJS-ng | vs Ekuma |
|---|---:|---:|---:|
| Richards | 0.587 | 1.173 | 2.185 |
| DeltaBlue | 0.686 | 1.463 | 2.200 |
| Crypto | 0.292 | 0.527 | 1.067 |
| RayTrace | 0.158 | 0.847 | 1.023 |
| EarleyBoyer | 0.676 | 3.391 | 4.314 |
| RegExp | 0.081 | 0.310 | 1.483 |
| Splay | 0.528 | 1.877 | 2.168 |
| NavierStokes | 0.283 | 0.501 | 1.220 |
| V8 geometric mean | 0.333 | 0.964 | 1.749 |
| `microbench.js` geometric mean | 0.864 | 0.798 | 1.258 |

### ARM64 (Graviton4 Neoverse-V2)

| Benchmark | vs Sandbolt 0.1.1 | vs QuickJS-ng | vs Ekuma |
|---|---:|---:|---:|
| Richards | 0.524 | 1.460 | 2.498 |
| DeltaBlue | 0.624 | 1.606 | 2.167 |
| Crypto | 0.288 | 0.760 | 1.393 |
| RayTrace | 0.129 | 0.697 | 0.830 |
| EarleyBoyer | 0.622 | 3.739 | 3.951 |
| RegExp | 0.091 | 0.314 | 1.247 |
| Splay | 0.506 | 2.391 | 2.215 |
| NavierStokes | 0.286 | 0.803 | 1.474 |
| V8 geometric mean | 0.316 | 1.138 | 1.779 |
| `microbench.js` geometric mean | 0.879 | 0.950 | 1.412 |

### Startup and heap

Cold start times engine creation using `JsEngine::new`. Each round gives the p50 of 50 calls. The table gives the median across rounds. Bootstrap heap is the ledger's use after creation and a collection.

| Architecture | Metric | Sandbolt 0.1.1 | Sandbolt 0.2.0 |
|---|---|---:|---:|
| x86-64 | Cold start (ms) | 0.163 | 0.080 |
| x86-64 | Bootstrap heap (KiB) | 115.4 | 66.7 |
| ARM64 | Cold start (ms) | 0.260 | 0.126 |
| ARM64 | Bootstrap heap (KiB) | 115.4 | 66.7 |

### Benchmark setup

Tests run on AWS m8a.4xlarge (AMD EPYC 9R45, x86-64) and m8g.4xlarge (Graviton4 Neoverse-V2, ARM64). Both Sandbolt versions use Rust 1.97.1 release builds of the runtime without Intl or custom code alignment. QuickJS-ng v0.17.0 uses Clang 21.1.8 with `-O3`. Ekuma v0.2.0 uses Go 1.27.4 with `GOMAXPROCS=1`.

Each run starts a fresh process pinned to CPU 0. Engine and benchmark order are shuffled each round. The V8 suite v7 runs for 10 rounds. QuickJS-ng's `microbench.js` runs for 20 rounds using `os.now`. Startup and heap use 5 rounds. The tables give medians across rounds. Geometric means weight each benchmark equally within a round.

## Build size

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

Sizes are for the `sandbolt-runtime` release `bench` example on Linux x86-64 with Rust 1.97.1 and `CARGO_PROFILE_RELEASE_STRIP=symbols`. Each `intl-*` row enables that feature alone. Sizes are not additive. DateTimeFormat shares digits and calendar data without enabling the number services or non-ISO Temporal calendars.

## Differential tests

Compare Sandbolt with QuickJS-ng v0.17.0 and Node.js 24. Set `QJS_REF` to a checkout with `build/qjs` and put `node` on `PATH`.

```sh
QJS_REF=/path/to/quickjs cargo test --release -p sandbolt-runtime --test differential -- --ignored --nocapture
```

See [case selection and allowed differences](crates/sandbolt-runtime/tests/differential/README.md).

## License

Sandbolt is licensed under the [MIT License](LICENSE), Copyright (c) 2026 Mesa Hills Research.

Sandbolt began as a Rust port of [QuickJS-ng](https://github.com/quickjs-ng/quickjs) v0.17.0. The parts derived from QuickJS-ng retain [its MIT notice](LICENSE-QUICKJS). See [NOTICE](NOTICE) for all attributions.
