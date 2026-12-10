# Differences, limits and edge cases

Sandbolt targets current ECMA-262 and ECMA-402 under explicit heap and stack budgets. This page lists how Sandbolt differs from QuickJS-ng v0.17.0 (as well as Node.js, V8 and ICU), alongside engine limits, open edge cases and conformance results.

## Differences from QuickJS-ng

- Built-in Intl (ECMA-402) and Temporal are enabled by default. Sandbolt also implements decorators and auto-accessors, `import defer`, `import source`, `ShadowRealm`, `Atomics.waitAsync`, `Promise.allKeyed`, `Promise.allSettledKeyed`, `Error.captureStackTrace`, proper tail calls and legacy `RegExp` static properties.
- Limits match V8 rather than QuickJS-ng. BigInts hold up to 1,073,741,760 bits (QuickJS-ng caps at 1,048,576), RegExp patterns hold up to 32,767 capture groups (QuickJS-ng caps at 254), and functions can contain more than 65,535 lexical scopes.
- `Date.parse` follows V8's fallback rules for non-ISO strings. An unclosed parenthesized comment runs to the end of the text, and text directly after whole minutes or seconds must start with a space, `Z` or an offset sign, so strings such as `"Dec 25 1995 1:30PM"` and `"Dec 25 1995 1:30GMT"` return `NaN` where QuickJS-ng parses them. Invalid ISO dates with day or month `00` are rejected.
- `Date.prototype.getTimezoneOffset` preserves fractional minutes for historical offsets that include seconds (for example, Paris in 1890 returns `-9.35`, where QuickJS-ng and Node.js truncate to `-9`), and DST gaps and overlaps use full-second zone rules. Passing `NaN` or infinity to Date component setters stores `NaN` rather than leaving the previous time intact.
- The RegExp matcher's backtracking state counts against the engine's stack budget (`EngineBuilder::stack_limit`), so a runaway pattern throws a catchable `RangeError` instead of stalling or overflowing the native stack. Long matches also poll `InterruptHandle`.
- Several ECMA-262 edge cases match the current specification rather than QuickJS-ng v0.17.0. Mixed BigInt and Number relational comparisons compare mathematical values on negative operands. Powers of two use their shortest decimal spelling in number formatting and `JSON.stringify`. `JSON.parse` revivers receive `context.source` for the final value of a repeated key. `Array.prototype.sort` writes each occupied index with `Set` even when the same value is inherited at that index. Resized out-of-bounds typed-array views return `+0` for `byteLength` and `byteOffset` instead of throwing. Strict and sloppy assignments to arrays with non-writable `length`, and `Proxy` `[[DefineOwnProperty]]` and `[[Set]]` checks on non-configurable or non-extensible targets, follow ECMA-262 (see [differential test cases](../crates/sandbolt-runtime/tests/differential/README.md)).
- Iterating `for (k in ta)` on an empty typed array whose prototype is an array visits the prototype's enumerable indexes, where QuickJS-ng and V8 filter them out. ECMA-262 leaves `for-in` behaviour with a typed array in the chain implementation-defined.
- Functions with more than 65,535 parameters or 65,534 or more `var` declarations throw `InternalError: out of memory` during compilation instead of QuickJS-ng's `SyntaxError` (see [Open edge cases](#open-edge-cases)).

## Differences from Node.js and V8

- Private fields on non-extensible objects follow the stage 3 [Non-extensible Applies to Private](https://github.com/tc39/proposal-nonextensible-applies-to-private) proposal, matching QuickJS-ng and Test262. If a base constructor returns a frozen or non-extensible object to a class with private fields, Sandbolt throws `TypeError`, whereas Node.js 24 adds the field.
- A block-scoped function named `arguments` leaves the `arguments` object in place, as Annex B specifies. Two SpiderMonkey staging tests in Test262 and two V8 tests expect the block function to replace `arguments`.
- A few V8-specific `Date.parse` fallback forms still return `NaN`, including legacy `UT` and `GMT` dates, padded fields, unsigned six-digit years, offsets without a colon and slashed date-time strings such as `2020-08-27 / 02:42:19.383`.
- Legacy `RegExp` static getters check their receiver, and only `input` and `$_` have setters, whereas V8 accepts other receivers and exposes setters on the read-only capture accessors.
- The `Error.prototype.stack` getter requires an object receiver, where V8 accepts primitives.

## Engine limits

| Limit | Value | Details |
|---|---|---|
| String length | 1,073,741,823 (`2^30 - 1`) code units | Exceeding the limit throws `RangeError`. A string is also no longer than the heap cap could hold flat, at a byte per Latin-1 unit and two per UTF-16 unit, so joining past that throws `InternalError: out of memory` even when the parts share their text, as in `s + s` |
| `eval` and `Function` source | The free heap | The parsed text, at one to three bytes a code unit, and the UTF-16 copy it is parsed from, at two, must fit. A source that doesn't throws `InternalError: out of memory` before it is copied, as a host's source past `Source::max_bytes` fails before it is copied |
| BigInt size | 1,073,741,760 bits | Matches V8 (QuickJS-ng caps at 1,048,576). Scratch space counts against the heap cap and long operations poll interrupts |
| RegExp capture groups | 32,767 | Matches V8 (QuickJS-ng caps at 254) |
| Default heap cap | 64 MiB | Configurable through `EngineBuilder::heap_limit` |
| Default stack budget | 1 MiB | Configurable through `EngineBuilder::stack_limit` and shared with RegExp backtracking |

## Intl differences

Sandbolt's Intl tables come from CLDR 49, Unicode 17.0 and 18.0 data, ICU4X 2.4.0 calendars, and ICU4C 79.1 word dictionaries and Greek uppercase mappings. The ICU check runs 549,149 cases against ICU 78.3 and 79.1 fixtures with zero unexpected differences and 164 listed differences in [`expected-differences.tsv`](../crates/sandbolt/tests/icu_conformance/expected-differences.tsv).

Known differences from Node.js, V8 and ICU fixtures are listed below.

- Date and time formatting follows CLDR 49 patterns, including thin spaces around date ranges, CLDR interval patterns, CLDR's ASCII day-period patterns where ICU fixtures differ, flexible day periods in `zh-Hant`, exact midnight day periods and Serbian `few` for `2E0`.
- Explicitly supplied IANA time-zone identifiers such as `GMT`, `Zulu` and `America/Nuuk` are preserved as ECMA-402 and Temporal specify, rather than rewritten to aliases. The discontinued `US/Pacific-New` zone is absent.
- `Intl.PluralRules` rounds compact numbers before selecting a category, following ECMA-402 `ResolvePlural`.
- Well-formed locale tags with attributes or private-use subtags are accepted under ECMA-402 grammar. Best-fit locale matching differs from ICU in a few supplemental and macrolanguage cases (`zh` without region, `ku`, and locales outside CLDR modern coverage such as Lingala).
- Non-ISO calendar tables cover 1900–2102 for Chinese and Dangi (using a mean-sun and mean-moon approximation outside that span) and 1300–1600 AH for Umm al-Qura (falling back to the civil Hijri calendar outside that span). Legacy `islamic` and `islamic-rgsa` aliases are not resolved in `DateTimeFormat` as in V8.
- Numeric collation compares whole integers of any length, whereas ICU splits numeric runs at 254 digits. Quaternary shifted punctuation is omitted because `Intl.Collator` does not expose it.
- V8's non-standard `Intl.v8BreakIterator` extension is not implemented.
- Locale-specific tables cover CLDR modern coverage locales and their children, and can be narrowed further at build time with [locale subsetting](../crates/sandbolt-intl/README.md#locale-subsets).

## Open edge cases

- Functions with more than 65,535 parameters, or 65,534 or more `var` declarations, fail during compilation with `InternalError: out of memory` instead of `SyntaxError`, because the compiler's `u16` slot limit currently maps to an out-of-memory error.
- String operations very near the `2^30 - 1` length limit can run out of heap before the length check runs. Built-ins such as `padStart`, `replace` with a string template, `toUpperCase` and `Array.prototype.join` convert Latin-1 inputs into UTF-16 buffers first, doubling temporary memory before validating the final length.
- Near the heap cap, building a very large string in chunks can spend a long time copying before throwing out of memory. Once 1.5× buffer growth no longer fits the remaining budget, `UnitBuffer` falls back to exact-chunk growth on each write.
- Rounding to days relative to a `ZonedDateTime` (in `until`, `since`, `Duration.prototype.round` and `total`) throws `RangeError` when one of the two whole-day results it rounds between falls in a calendar day the time zone skipped, such as 2011-12-30 in `Pacific/Apia`, and resolves onto the other, which isn't the end. The specification asserts that the two can't meet ([tc39/proposal-temporal#3310](https://github.com/tc39/proposal-temporal/issues/3310)). V8 throws an internal error there, and Firefox returns a number of days.
- An object (including the global object) with more than 128 properties, or rebuilt four times by deletes or attribute changes, stays in dictionary mode. While a prototype or the global object is in dictionary mode, construction templates and global-path caches stay disabled for lookups through it. A single delete from a prototype or global object with up to 128 properties keeps an immutable shape.

## Conformance

### Test262

With Intl enabled (the default), Sandbolt passes 53,792 of 53,795 [Test262](https://github.com/tc39/test262/tree/2e58f87) files without skips. The three listed failures are in [`expected-failures-intl.txt`](../crates/sandbolt-test262/expected-failures-intl.txt):

- [`Temporal/ZonedDateTime/links.js`](https://github.com/tc39/test262/blob/2e58f87/test/intl402/Temporal/ZonedDateTime/links.js) expects time-zone links and historical offsets that differ from current IANA data.
- [`block-scoped-functions-annex-b-arguments.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/lexical-environment/block-scoped-functions-annex-b-arguments.js) and [`regress-602621.js`](https://github.com/tc39/test262/blob/2e58f87/test/staging/sm/regress/regress-602621.js) expect a block function named `arguments` to replace the `arguments` object.

Without Intl (`--no-default-features`), [`expected-failures.txt`](../crates/sandbolt-test262/expected-failures.txt) lists 2,222 failures (2,220 `intl402` tests plus the same two SpiderMonkey staging tests). See the [Test262 runner](../crates/sandbolt-test262/README.md) for commands.

### V8 suites

The [V8 runner](../crates/sandbolt/tests/v8_conformance/README.md) runs V8's Intl, mjsunit, Mozilla and WebKit suites with zero unexpected results against [`expectations.tsv`](../crates/sandbolt/tests/v8_conformance/expectations.tsv). It follows `mozilla.status` and accepts either outcome for 64 Mozilla entries, so the Mozilla pass count can vary.

| V8 suite | Passing files |
|---|---:|
| Intl | 278 |
| mjsunit | 2,591 |
| Mozilla | 1,493 |
| WebKit | 467 |

### ICU and differential tests

The [ICU check](../crates/sandbolt-intl/README.md#icu-conformance) reports zero unexpected differences across 549,149 cases against [`expected-differences.tsv`](../crates/sandbolt/tests/icu_conformance/expected-differences.tsv).

Differential tests compare Sandbolt with QuickJS-ng v0.17.0 and Node.js 24. Set `QJS_REF` to a checkout with `build/qjs` and put `node` on `PATH`:

```sh
QJS_REF=/path/to/quickjs cargo test --release -p sandbolt-runtime --test differential -- --ignored --nocapture
```

See [case selection and allowed differences](../crates/sandbolt-runtime/tests/differential/README.md) and [CHANGELOG.md](../CHANGELOG.md).
