<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/mesa-hills-research/sandbolt/main/assets/readme-header-dark.svg">
    <img src="https://raw.githubusercontent.com/mesa-hills-research/sandbolt/main/assets/readme-header-light.svg" alt="Sandbolt" width="455">
  </picture>
</h1>

Sandbolt is an embeddable JavaScript engine in pure Rust from Mesa Hills Research.

- No unsafe code (`#![deny(unsafe_code)]`) and no external dependencies.
- Passes 53,792 of 53,795 [Test262](https://github.com/tc39/test262/tree/2e58f87) files with Intl. [V8's four suites](crates/sandbolt/tests/v8_conformance/README.md) have zero unexpected results, and 549,149 [ICU cases](crates/sandbolt-intl/README.md#icu-conformance) have zero unexpected differences.
- Intl (ECMA-402) and Temporal are on by default across six `intl-*` feature flags, with build-time [locale subsetting](crates/sandbolt-intl/README.md#locale-subsets).
- Scripts run in a sandbox with no OS globals, an exact heap cap charged before allocation, a stack budget, and cross-thread interrupts JavaScript cannot catch.
- The typed [host API](https://docs.rs/sandbolt) provides scoped handles, `IntoJs` and `FromJs` conversions, traced `HostData`, borrowed `ArrayBuffer` bytes, and Rust futures for promises.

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

## Benchmarks

Ratios are Sandbolt 0.2.0's time divided by the comparison engine's time (below 1 is faster). On ARM64, the V8 suite is near parity (1.14× QuickJS-ng's time) while `microbench.js` is faster.

| Metric | Arch | vs QuickJS-ng | vs 0.1.1 |
|---|---|---:|---:|
| V8 suite v7 (geomean) | x86-64 | 0.964 | 0.333 |
| V8 suite v7 (geomean) | ARM64 | 1.138 | 0.316 |
| `microbench.js` (geomean) | x86-64 | 0.798 | 0.864 |
| `microbench.js` (geomean) | ARM64 | 0.950 | 0.879 |
| Cold start (`JsEngine::new`) | x86-64 | — | 0.491 (0.080 ms) |
| Cold start (`JsEngine::new`) | ARM64 | — | 0.483 (0.126 ms) |

Measured on AWS m8a.4xlarge (AMD EPYC 9R45) and m8g.4xlarge (Graviton4) against QuickJS-ng v0.17.0 (`-O3`) with Rust 1.97.1 without Intl, pinned to CPU 0 across 10 V8, 20 microbench and 5 startup rounds. See [full benchmark tables and setup](docs/benchmarks.md).

## Install

```sh
cargo add sandbolt
```

For a smaller build, turn off default features and enable only the `intl-*` services you need, such as `cargo add sandbolt --no-default-features --features intl-collator`.

| Feature | Services | All locales (MiB) | Example subset (MiB) |
|---|---|---:|---:|
| None (`--no-default-features`) | ISO-only Temporal | 4.54 | 4.54 |
| `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, Number and BigInt locale methods | 8.37 | 5.73 |
| `intl-datetime` | DateTimeFormat, Date and Temporal locale methods | 9.24 | 5.86 |
| `intl-collator` | Collator, `localeCompare` | 6.35 | 5.95 |
| `intl-displaynames` | DisplayNames | 8.02 | 5.45 |
| `intl-segmenter` | Segmenter, locale case conversion | 8.27 | 8.11 |
| `intl-calendars` | Non-ISO Temporal calendars | 5.49 | 5.37 |
| `intl` (default) | All six services | 17.60 | 9.79 |

Sizes are for the `sandbolt-runtime` release `bench` example on Linux x86-64 with Rust 1.97.1 and `strip --strip-all`. Each build uses `internal`, turns off default features and adds only the listed Intl feature, if any. The [example locale subset](crates/sandbolt-intl/README.md#locale-subsets) exposes `en-US`, `fr-CA`, `gl` and `zh-TW`.

Sizes aren't additive because services share data. Each `intl-*` feature also includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat` and `Intl.supportedValuesOf`.

## Differences and edge cases

- `Date.parse` follows V8's fallback rules on non-ISO strings, `Date.prototype.getTimezoneOffset` keeps fractional historical minutes, and Intl follows CLDR 49 and ICU 79.1 fixtures.
- RegExp backtracking state counts against the stack budget, so a runaway pattern throws a catchable `RangeError`.
- Strings cap at 2^30 - 1 code units, BigInts at 1,073,741,760 bits (QuickJS-ng caps at 1,048,576) and RegExp patterns at 32,767 capture groups (QuickJS-ng caps at 254).
- Open edge cases include functions with more than 65,535 parameters throwing `InternalError` instead of `SyntaxError`, and global objects past 128 properties staying in dictionary mode.

See [differences from QuickJS-ng, limits and conformance](docs/differences.md) for the full list and expectation files, and [CHANGELOG.md](CHANGELOG.md) for release changes.

## License

Sandbolt is licensed under the [MIT License](LICENSE), Copyright (c) 2026 Mesa Hills Research. Parts derived from [QuickJS-ng](https://github.com/quickjs-ng/quickjs) v0.17.0 retain [its MIT notice](LICENSE-QUICKJS). See [NOTICE](NOTICE) for all attributions.
