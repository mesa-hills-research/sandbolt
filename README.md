<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/mesa-hills-research/sandbolt/main/assets/readme-header-dark.svg">
    <img src="https://raw.githubusercontent.com/mesa-hills-research/sandbolt/main/assets/readme-header-light.svg" alt="Sandbolt" width="455">
  </picture>
</h1>

Sandbolt is an embeddable JavaScript engine in pure Rust from Mesa Hills Research.

- All published crates deny unsafe code (`#![deny(unsafe_code)]`). Sandbolt has no external dependencies.
- With Intl enabled, Sandbolt passes 53,792 of 53,795 [Test262](https://github.com/tc39/test262/tree/2e58f87) files. There are no unexpected results in [V8's four suites](crates/sandbolt/tests/v8_conformance/README.md) and no unexpected differences across 549,149 [ICU cases](crates/sandbolt-intl/README.md#icu-conformance).
- Six `intl-*` features control Intl (ECMA-402) and Temporal. All six are on by default. You can [select locales](crates/sandbolt-intl/README.md#locale-subsets) at build time.
- Scripts run in a sandbox with no OS globals. The engine enforces a stack budget and charges memory against an exact heap cap before allocation. You can interrupt a script from another thread. JavaScript can't catch the interrupt.
- The typed [host API](https://docs.rs/sandbolt) exposes Rust closures as JavaScript functions and Rust types as classes. It provides scoped handles for JavaScript values and conversions through `IntoJs` and `FromJs`. You can borrow bytes from an `ArrayBuffer` and await promises as Rust futures.

## Add to a project

```sh
cargo add sandbolt
```

## Example

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .heap_limit(4 * 1024 * 1024)
        .stack_limit(256 * 1024)
        .build()?;

    let sum: f64 = engine.eval("[1, 2, 3].reduce((a, b) => a + b, 0)")?;
    assert_eq!(sum, 6.0);

    Ok(())
}
```

See [embedding examples](docs/embedding.md) for exception handling and calling Rust from JavaScript.

## Benchmarks

Each ratio is Sandbolt's time divided by QuickJS-ng's time. A ratio below 1 means Sandbolt was faster.

| Benchmark | x86-64 | ARM64 |
|---|---:|---:|
| V8 suite v7 (geomean) | 0.960 | 1.139 |
| `microbench.js` (geomean) | 0.789 | 0.935 |

Starting an engine with `Engine::new` took 0.065 ms on x86-64 and 0.106 ms on ARM64. The tests ran on AWS m8a.4xlarge (AMD EPYC 9R45) and m8g.4xlarge (Graviton4) instances with each run pinned to one core.

The benchmarks compared Sandbolt (Rust 1.97.1) with QuickJS-ng v0.17.0 (`-O3`) over 10 rounds of the V8 suite and 20 rounds of `microbench.js`. See the [full benchmark tables and setup](docs/benchmarks.md).

## Build size

For a smaller build, turn off default features and enable only the `intl-*` services you need. For example, to enable `intl-collator`, run `cargo add sandbolt --no-default-features --features intl-collator`.

| Feature | Services | All locales (MiB) | Example subset (MiB) |
|---|---|---:|---:|
| None (`--no-default-features`) | ISO-only Temporal | 4.88 | 4.88 |
| `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, and locale methods for Number and BigInt | 8.76 | 6.12 |
| `intl-datetime` | DateTimeFormat and locale methods for Date and Temporal | 9.62 | 6.24 |
| `intl-collator` | Collator, `localeCompare` | 6.71 | 6.31 |
| `intl-displaynames` | DisplayNames | 8.37 | 5.81 |
| `intl-segmenter` | Segmenter, locale case conversion | 8.57 | 8.41 |
| `intl-calendars` | Non-ISO Temporal calendars | 5.85 | 5.73 |
| `intl` (default) | All six services | 18.01 | 10.20 |

The table shows the sizes of stripped release builds on Linux x86-64. The [example locale subset](crates/sandbolt-intl/README.md#locale-subsets) exposes `en-US`, `fr-CA`, `gl`, and `zh-TW`.

Sizes aren't additive because services share data. Each `intl-*` feature also includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat`, and `Intl.supportedValuesOf`.

## Differences and edge cases

- `Date.parse` follows V8's fallback rules for non-ISO strings. `Date.prototype.getTimezoneOffset` preserves fractional minutes in historical offsets. Intl follows CLDR 49 and ICU 79.1 fixtures.
- RegExp backtracking state counts against the stack budget, so a runaway pattern throws a catchable `RangeError`.
- Strings can contain up to 2^30 - 1 code units. BigInts can hold up to 1,073,741,760 bits (1,048,576 in QuickJS-ng). RegExp patterns allow up to 32,767 capture groups (254 in QuickJS-ng).

Open edge cases include the following:

- Functions with more than 65,535 parameters throw `InternalError` instead of `SyntaxError`.
- Global objects with more than 128 properties stay in dictionary mode.

See [differences from QuickJS-ng, limits, and conformance](docs/differences.md) for the full list and the expectation files. [CHANGELOG.md](CHANGELOG.md) lists the changes in each release.

## License

Sandbolt is licensed under the [MIT License](LICENSE), Copyright (c) 2026 Mesa Hills Research. Parts derived from [QuickJS-ng](https://github.com/quickjs-ng/quickjs) v0.17.0 retain [its MIT notice](LICENSE-QUICKJS). See [NOTICE](NOTICE) for all attributions.
