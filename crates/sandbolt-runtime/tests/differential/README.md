# Differential test cases

Each run prints the case counts and any disagreements. A failure includes the seed, time zone, shard, operation, and inputs. Set `NODE` to use a Node.js executable outside `PATH`.

```sh
QJS_REF=/path/to/quickjs cargo test --release -p sandbolt-runtime --test differential -- --ignored --nocapture
```

Add `--no-default-features` to run the same cases without the slot tier, construction templates, and the inherited add cache. Each area's summary ends with a digest of Sandbolt's output. Builds that agree on every row produce the same digest. Add `--features dispatch-count,ctor-counts` to count the slot regions executed and objects built from templates.

| Variable | Default | Selects |
|---|---|---|
| `SB_DIFF_AREA` | All | Comma-separated names from `bigint,number,math,date,json,string,unicode,typed,sort,loop,construct,layout` |
| `SB_DIFF_SEED` | `0x62c988ca` | First seed in decimal or hexadecimal |
| `SB_DIFF_COUNT` | `256` | Random inputs per generator, in addition to fixed cases |
| `SB_DIFF_ROUNDS` | `1` | Number of consecutive seeds |
| `SB_DIFF_SHARD` | All | Index of a Unicode block of 4,096 code points (0 to 271) |
| `SB_DIFF_THREADS` | Available CPUs | Number of batches to run at once |
| `SB_DIFF_REPORT_LIMIT` | `12` | Number of failing rows to print per batch |
| `SB_DIFF_SHOW_ALLOWED` | `0` | Number of allowed program rows to print per batch along with their programs |
| `SB_DIFF_TIMEOUT` | `900` | Seconds per batch in each engine before the runner stops the batch and reports the timeout as a failure |

Three areas generate one program per draw instead of generating inputs:

- `loop` runs numeric loops over numbers, arrays, typed arrays, strings, getters, and proxies. It calls each program with several sets of arguments.
- `construct` repeatedly creates objects using constructors, `Class.create` wrappers, and classes. Between rounds it varies prototypes (including frozen prototypes and proxies), setters, nested constructor paths, and base classes.
- `layout` adds, deletes, and redefines properties across an object's six inline slots. It compares key order across `Object.keys`, for-in, `JSON.stringify`, and `Reflect.ownKeys`.

For each reported failure the runner prints the source. You can run it on its own in any of the three engines.

Each Unicode row covers 64 code points. The suite checks all four normalization forms and uppercase and lowercase mappings for each code point, including unpaired surrogates. The string suite also checks characters in context.

Date tests use the host's time-zone database for UTC, New York, Paris, and Lord Howe. Each Math histogram groups pairwise distances into 0, 1, 2, 3–4, and 5 or more ulps. It also counts mismatches for special values.

## Allowed differences

| Report key | Reason |
|---|---|
| `bigint-mixed-comparison` | In some mixed relational comparisons, QuickJS-ng reverses the order of negative operands. Node and Sandbolt compare their mathematical values as required by `IsLessThan`. |
| `date-fallback` | `Date.parse` may use implementation-specific heuristics on non-ISO formats. For example, `2020-08-27 / 02:42:19.383` is accepted in Node and rejected in QuickJS-ng and Sandbolt. |
| `date-fractional-offset` | `getTimezoneOffset` returns `(t - LocalTime(t)) / 60000`. QuickJS-ng and Node truncate historical offsets to whole minutes. For Paris in 1890, Sandbolt returns `-9.35` and the other engines return `-9`. |
| `date-invalid-iso` | QuickJS-ng accepts zero for the day or month. Date Time String Format starts both fields at `01`. |
| `date-reference-round-trip` | Node rejects some extended years in the strings produced by `toString` and `toUTCString`. QuickJS-ng can lose the instant near the end of the Date range when parsing its own local string. ISO round trips must be exact. |
| `date-round-trip-seconds` | `Date.toString` prints offsets as hours and minutes. At the earliest Date in Paris and Lord Howe this omits the seconds in the historical offset. Parsing the local strings gives times off by 21 and 20 seconds respectively. |
| `date-setter-nonfinite` | With NaN or infinity as input, QuickJS-ng component setters return NaN but can leave the original time intact. Node and Sandbolt store the required TimeClip result. |
| `date-zone-name` | Node appends a parenthetical name to `Date.toString`. The numeric offset and the rest of the string still have to match. |
| `date-zone-rules` | QuickJS-ng uses whole-minute offsets and can pick a different instant during DST gaps and overlaps. The harness compares Sandbolt with Node for these disagreements. |
| `json-duplicate-source` | For a repeated JSON key, QuickJS-ng can omit `context.source` in the reviver. Sandbolt and Node use the source of the final value. |
| `json-fractional-space` | `JSON.stringify` converts numeric indentation to an integer. For `0 < space < 1`, QuickJS-ng and Sandbolt emit no extra whitespace. Node can still emit newlines. |
| `math-approximation` | ECMA-262 allows approximations for transcendental functions. Sandbolt must be within 1 ulp of at least one reference. Special values and exact functions are checked separately. |
| `math-hypot-rounding` | Both references can be 2 ulps from the exact `Math.hypot` value on multi-argument inputs. The test squares the exact rounding midpoints with `BigInt` to verify that Sandbolt returned the correctly rounded double. |
| `math-sumPrecise-missing` | Node.js 24 lacks `Math.sumPrecise`. QuickJS-ng still has to match. |
| `number-long-decimal` | `RoundMVResult` permits decimal strings and literals with more than 20 significant digits to round differently. Decimal `parseInt` also permits replacing digits after the twentieth with zeroes. |
| `number-parseInt-approximation` | `parseInt` permits an approximate integer for radices other than 2, 4, 8, 10, 16, and 32. |
| `number-radix` | Nondecimal strings can differ. The test uses exact integer arithmetic to check Sandbolt's output against the double's rounding interval and to rule out a shorter significand. |
| `number-shortest-power-of-two` | QuickJS-ng can print extra digits when the nearest shorter spelling is outside the asymmetric rounding interval of a power of two. Sandbolt agrees with Node on the shorter spelling, including when JSON uses it. |
| `program-quickjs-differs` | QuickJS-ng gives a different result for a generated program when Sandbolt and Node agree. The table below lists the known causes and the applicable rules. |
| `program-string-limit` | A loop program stops when its engine rejects a long string. ECMA-262 leaves the maximum string length to the implementation. Node, QuickJS-ng, and Sandbolt each set their own limit. |
| `sort-inconsistent` | The order is implementation-defined for an inconsistent comparator. Length, contents, and handling of holes still have to match. |
| `sort-inherited-write` | QuickJS-ng can skip writing a sorted element if the same value is inherited at that index. `sort` must perform a `Set` at each occupied index. |
| `view-out-of-bounds-accessors` | Both reference versions throw for `byteLength` and `byteOffset` when a resize leaves the view out of bounds. Current ECMA-262 requires +0. Reading an element through that view still throws. |

Writing a Number NaN can produce an implementation-specific payload. The harness compares the NaN value. It checks separately that copies between arrays of the same element type preserve the bytes already stored in the buffer.

## Generated programs

`program-quickjs-differs` counts the following differences between QuickJS-ng and the other two engines.

| Cause | Rule |
|---|---|
| Assigning an invalid length to an array with a non-writable `length` throws RangeError. | `OrdinarySetWithOwnDescriptor` returns false for a non-writable `length` before `ArraySetLength` checks the value. Sloppy code ignores the assignment and strict code throws TypeError. |
| When a proxy's `defineProperty` trap forwards to the target, redefining or assigning to a non-configurable writable property through the proxy throws TypeError. | Proxy `[[DefineOwnProperty]]` throws only if the descriptor makes a configurable target property non-configurable or a non-configurable writable property read-only. |
| In strict code, adding a property to a non-extensible proxy without a `set` trap succeeds. | The target's `[[Set]]` calls `CreateDataProperty` on the proxy. The forwarded definition fails on the non-extensible target and returns false, so the assignment throws TypeError. |
| In sloppy code, writing at or beyond the length of an array with a non-writable `length` throws TypeError. | Array `[[DefineOwnProperty]]` returns false for such an index. Sloppy code ignores that result. |

The generators exclude the cases below. In the first four, Node 24.22.1 differs from ECMA-262. Each example gives Node's output followed by the required result in parentheses. Sandbolt and QuickJS-ng both produce the required result. The last case is a deliberate difference from Node.

1. The program freezes an empty array that is already non-extensible. `SetIntegrityLevel(O, frozen)` makes every own data property non-writable, including `length`.

   `const a = []; Object.preventExtensions(a); Object.freeze(a); print(Object.isFrozen(a), Object.getOwnPropertyDescriptor(a, 'length').writable)` prints `true true` (`true false`).

2. The program seals a non-extensible typed array with elements. TypedArray `[[DefineOwnProperty]]` returns false for an index with `configurable: false`, so `Object.seal` throws. Node throws when the array is extensible.

   `const t = new Uint8Array(3); Object.preventExtensions(t); Object.seal(t); print(Object.isSealed(t))` prints `true` (throws TypeError).

3. The program makes one index of a sealed array read-only. `[[DefineOwnProperty]]` changes only the property it names.

   `const a = [1, 2, 3]; Object.seal(a); Object.defineProperty(a, 0, { writable: false }); print(Object.getOwnPropertyDescriptor(a, 1).configurable, Object.isSealed(a))` prints `true false` (`false true`).

4. The function runs first on an ordinary array and then writes past the end of an array with a non-writable `length`. Array `[[DefineOwnProperty]]` refuses an index at or past a length that isn't writable.

   `const f = function (a, b, xs) { var y = Math.imul(a, NaN), w = Math.max(b, b), k = 0, i = 1; while (k++ < 257 && i) { var i = k; xs[i] = w << i; xs[i + 4294967295] |= 31; } }; f(2.5, 31, [1, 2]); const a = Object.defineProperty([0], 'length', { writable: false }); f(0, -7, a); print(a.length, a[1], Object.getOwnPropertyDescriptor(a, 'length').writable)` prints `258 -14 false` (`1 undefined false`).

5. A base constructor returns a frozen object to a class with private fields. Sandbolt and QuickJS-ng throw TypeError under the stage 3 proposal [Non-extensible Applies to Private](https://github.com/tc39/proposal-nonextensible-applies-to-private). Test262 covers the proposal. Node follows ECMA-262 2026 and adds the field.

The generators avoid these cases as follows:

- Loop programs use sealed and frozen arrays but exclude arrays where only the length is read-only.
- Layout programs make at most one integrity change (`Object.freeze`, `Object.seal`, or `Object.preventExtensions`). After that change they redefine only named keys.
- In construction programs with private fields, the base constructor never returns a frozen object.
