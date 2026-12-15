# Differences, limits, and edge cases

Sandbolt targets the current ECMA-262 and ECMA-402 specifications with explicit heap and stack budgets. The comparisons below use QuickJS-ng v0.17.0, Node.js, V8, and ICU.

## Differences from QuickJS-ng

- Sandbolt enables built-in Intl (ECMA-402) and Temporal by default. It supports decorators and auto-accessors, `import defer`, `import source`, `ShadowRealm`, and proper tail calls. It also implements `Atomics.waitAsync`, `Promise.allKeyed`, `Promise.allSettledKeyed`, `Error.captureStackTrace`, and legacy `RegExp` static properties.
- Sandbolt uses V8's limits rather than QuickJS-ng's. BigInts hold up to 1,073,741,760 bits (1,048,576 in QuickJS-ng). RegExp patterns allow up to 32,767 capture groups (254 in QuickJS-ng). Functions can contain more than 65,535 lexical scopes.
- `Date.parse` follows V8's fallback rules for non-ISO strings. An unclosed parenthesized comment extends to the end of the string. Text immediately after whole minutes or seconds must start with a space, `Z`, or an offset sign. For example, Sandbolt returns `NaN` for both `"Dec 25 1995 1:30PM"` and `"Dec 25 1995 1:30GMT"`. QuickJS-ng parses both. Sandbolt also rejects invalid ISO dates with `00` for the day or month.
- `Date.prototype.getTimezoneOffset` preserves fractional minutes in historical offsets that include seconds. For Paris in 1890 it returns `-9.35`. QuickJS-ng and Node.js truncate the result to `-9`. Sandbolt also uses time-zone rules with one-second precision for DST gaps and overlaps.
- Passing `NaN` or infinity to a Date component setter stores `NaN` instead of preserving the previous time.
- RegExp backtracking state counts against the engine's stack budget (`EngineBuilder::stack_limit`), so a runaway pattern throws a catchable `RangeError` instead of stalling or overflowing the native stack. Long matches also poll `InterruptHandle`.
- In several edge cases Sandbolt follows current ECMA-262 rather than QuickJS-ng v0.17.0 (see [differential test cases](../crates/sandbolt-runtime/tests/differential/README.md)):
  - Relational comparisons between BigInts and Numbers compare mathematical values even for negative operands.
  - Number formatting and `JSON.stringify` use the shortest decimal representation of powers of two.
  - For a repeated key, `JSON.parse` revivers receive `context.source` for the final value.
  - `Array.prototype.sort` writes each occupied index with `Set` even when the same value is inherited at that index.
  - If resizing puts a typed-array view out of bounds, `byteLength` and `byteOffset` return `+0` instead of throwing.
  - Assignments to arrays with non-writable `length` follow ECMA-262 in both strict and sloppy mode.
  - `Proxy` checks for `[[DefineOwnProperty]]` and `[[Set]]` follow ECMA-262 on non-configurable or non-extensible targets.
- If `ta` is an empty typed array with an array as its prototype, `for (k in ta)` visits the prototype's enumerable indexes. QuickJS-ng and V8 filter them out. ECMA-262 leaves `for-in` behaviour implementation-defined when the prototype chain includes a typed array.
- Compiling a function with more than 65,535 parameters or at least 65,534 `var` declarations throws `InternalError: out of memory` instead of QuickJS-ng's `SyntaxError` (see [Open edge cases](#open-edge-cases)).

## Differences from Node.js and V8

- For private fields on non-extensible objects, Sandbolt follows the stage 3 [Non-extensible Applies to Private](https://github.com/tc39/proposal-nonextensible-applies-to-private) proposal. This matches QuickJS-ng and Test262. If a base constructor returns a frozen or non-extensible object to a class with private fields, Sandbolt throws `TypeError`. Node.js 24 adds the field.
- A block-scoped function named `arguments` leaves the `arguments` object in place, as Annex B specifies. Two SpiderMonkey staging tests in Test262 and two V8 tests expect the block function to replace `arguments`.
- `Date.parse` still returns `NaN` for some V8-specific fallback forms. Examples include legacy `UT` and `GMT` dates, padded fields, unsigned six-digit years, offsets without a colon, and slashed date-time strings such as `2020-08-27 / 02:42:19.383`.
- Legacy `RegExp` static getters check their receiver. Only `input` and `$_` have setters. V8 accepts other receivers and exposes setters on the read-only capture accessors.
- The `Error.prototype.stack` getter requires an object receiver. V8 accepts primitives.

## Engine limits

| Limit | Value | Details |
|---|---|---|
| String length | The smaller of 1,073,741,823 (`2^30 - 1`) code units and the number the full heap cap allows in a flat string | A UTF-16 unit takes two bytes. A Latin-1 unit takes one byte, so the default 64 MiB cap allows 67,108,864 Latin-1 units. The limit applies even when the parts share their text, as in `s + s`. Exceeding it throws `RangeError`. Running out of heap below it produces an out-of-memory error |
| `eval` and `Function` source | Free heap | The heap must hold the parsed text (one to three bytes per code unit), the UTF-16 copy used for parsing (two bytes per unit), and the line table (four bytes per line). If they won't fit, Sandbolt throws `InternalError: out of memory` before copying the source. Host source over `Source::max_bytes` also fails before the copy |
| BigInt size | 1,073,741,760 bits | Matches V8 (QuickJS-ng caps at 1,048,576). Scratch space counts against the heap cap and long operations poll interrupts |
| RegExp capture groups | 32,767 | Matches V8 (QuickJS-ng caps at 254) |
| Default heap cap | 64 MiB | Configurable through `EngineBuilder::heap_limit` |
| Default stack budget | 1 MiB | Configurable through `EngineBuilder::stack_limit` and shared with RegExp backtracking |

## Intl differences

Sandbolt builds its Intl tables from these sources:

- CLDR 49
- Unicode 17.0 and 18.0 data
- ICU4X 2.4.0 calendars
- ICU4C 79.1 word dictionaries, Greek uppercase mappings, and Persian leap-year corrections

The ICU check runs 549,149 cases against ICU 78.3 and 79.1 fixtures. All 165 differences are listed in [`expected-differences.tsv`](../crates/sandbolt/tests/icu_conformance/expected-differences.tsv). There are no unexpected differences.

Sandbolt differs from Node.js, V8, and the ICU fixtures in the following ways:

- Date and time formatting follows CLDR 49. This includes thin spaces around date ranges, CLDR interval patterns, and CLDR's ASCII day-period patterns where ICU fixtures differ. Sandbolt uses flexible day periods in `zh-Hant`, exact midnight day periods, and Serbian `few` for `2E0`.
- Sandbolt preserves explicit IANA time-zone identifiers such as `GMT`, `Zulu`, and `America/Nuuk` instead of replacing them with aliases. ECMA-402 and Temporal require this. The discontinued `US/Pacific-New` zone is absent.
- `Intl.PluralRules` rounds compact numbers before selecting a category as required by ECMA-402 `ResolvePlural`.
- Sandbolt accepts well-formed locale tags with attributes or private-use subtags under the ECMA-402 grammar. Best-fit matching differs from ICU in a few supplemental and macrolanguage cases. The differences affect `zh` without a region, `ku`, and locales outside CLDR modern coverage such as Lingala.
- The Chinese and Dangi calendar tables cover 1900–2102. Outside that range Sandbolt approximates the calendars using the mean sun and mean moon. The Umm al-Qura table covers 1300–1600 AH and falls back to the civil Hijri calendar for other dates. Unlike V8, Sandbolt's `DateTimeFormat` doesn't resolve the legacy `islamic` and `islamic-rgsa` aliases.
- Numeric collation compares whole integers of any length. ICU splits numeric runs at 254 digits. Sandbolt omits quaternary shifted punctuation because `Intl.Collator` doesn't expose it.
- V8's non-standard `Intl.v8BreakIterator` extension is not implemented.
- Locale tables include CLDR modern coverage locales and their children. Use [locale subsetting](../crates/sandbolt-intl/README.md#locale-subsets) to narrow the selection at build time.

## Open edge cases

- A function with more than 65,535 parameters or at least 65,534 `var` declarations exceeds the compiler's `u16` slot limit. The compiler currently treats this as an allocation failure, so it reports `InternalError: out of memory` instead of `SyntaxError`.
- String operations near the length limit can run out of heap before the length check runs. For example, `replace` with a string template, `toUpperCase`, and `Array.prototype.join` first convert Latin-1 inputs to UTF-16 buffers. This doubles temporary memory use before the final length check.
- `until`, `since`, `Duration.prototype.round`, and `total` use two whole-day candidates when rounding to days relative to a `ZonedDateTime`. If one falls on a calendar day the time zone skipped (such as 2011-12-30 in `Pacific/Apia`), both can resolve to the same instant. Sandbolt then throws `RangeError` unless that instant is the end of the interval being rounded. The specification asserts that the two instants must differ ([tc39/proposal-temporal#3310](https://github.com/tc39/proposal-temporal/issues/3310)). V8 throws an internal error in this case. Firefox returns a number of days.
- Objects stay in dictionary mode if they have more than 128 properties or if deletes or attribute changes have forced four rebuilds. This includes the global object. While a prototype or the global object is in dictionary mode, construction templates and global-path caches stay disabled for lookups through it. A single delete from a prototype or global object with up to 128 properties preserves an immutable shape.

## Conformance

### Test262

With Intl enabled (the default), Sandbolt passes 53,792 of 53,795 [Test262](https://github.com/tc39/test262/tree/2e58f87) files without skips. The three listed failures are in [`expected-failures-intl.txt`](../crates/sandbolt-test262/expected-failures-intl.txt):

- [`Temporal/ZonedDateTime/links.js`](https://github.com/tc39/test262/blob/2e58f87/test/intl402/Temporal/ZonedDateTime/links.js) expects time-zone links and historical offsets that differ from current IANA data.
- [`block-scoped-functions-annex-b-arguments.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/lexical-environment/block-scoped-functions-annex-b-arguments.js) and [`regress-602621.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/regress/regress-602621.js) expect a block function named `arguments` to replace the `arguments` object.

Without Intl (`--no-default-features`), [`expected-failures.txt`](../crates/sandbolt-test262/expected-failures.txt) lists 2,222 failures (2,220 `intl402` tests plus the same two SpiderMonkey staging tests). See the [Test262 runner](../crates/sandbolt-test262/README.md) for commands.

### V8 suites

The [V8 runner](../crates/sandbolt/tests/v8_conformance/README.md) runs V8's Intl, mjsunit, Mozilla, and WebKit suites. All results match [`expectations.tsv`](../crates/sandbolt/tests/v8_conformance/expectations.tsv). Following `mozilla.status`, the runner accepts either outcome for 64 Mozilla entries, so the Mozilla pass count can vary.

| V8 suite | Passing files |
|---|---:|
| Intl | 278 |
| mjsunit | 2,594 |
| Mozilla | 1,497 |
| WebKit | 467 |

### ICU and differential tests

The [ICU check](../crates/sandbolt-intl/README.md#icu-conformance) reports zero unexpected differences across 549,149 cases against [`expected-differences.tsv`](../crates/sandbolt/tests/icu_conformance/expected-differences.tsv).

Differential tests compare Sandbolt with QuickJS-ng v0.17.0 and Node.js 24. Set `QJS_REF` to a checkout with `build/qjs` and put `node` on `PATH`:

```sh
QJS_REF=/path/to/quickjs cargo test --release -p sandbolt-runtime --test differential -- --ignored --nocapture
```

See [case selection and allowed differences](../crates/sandbolt-runtime/tests/differential/README.md) and [CHANGELOG.md](../CHANGELOG.md).
