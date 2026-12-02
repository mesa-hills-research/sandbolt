# Differential test cases

Each run prints the case counts and any disagreements. A failure includes the seed, time zone, shard, operation and inputs. Set `NODE` to use a Node.js executable outside `PATH`.

```sh
QJS_REF=/path/to/quickjs cargo test --release -p sandbolt-runtime --test differential -- --ignored --nocapture
```

Add `--no-default-features` to run the same cases without the slot tier, construction templates and the inherited add cache. Each area's summary ends with a digest of Sandbolt's output, which is the same in two builds that agree on every row. With `--features dispatch-count,ctor-counts` the summary also counts slot regions run and objects built from templates.

| Variable | Default | Selects |
|---|---|---|
| `SB_DIFF_AREA` | All | Comma-separated names from `bigint,number,math,date,json,string,unicode,typed,sort,loop,construct,layout` |
| `SB_DIFF_SEED` | `0x62c988ca` | First seed, in decimal or hexadecimal |
| `SB_DIFF_COUNT` | `256` | Random inputs per generator, in addition to fixed cases |
| `SB_DIFF_ROUNDS` | `1` | Number of consecutive seeds |
| `SB_DIFF_SHARD` | All | One Unicode block of 4,096 code points, indexed from 0 to 271 |
| `SB_DIFF_THREADS` | Available CPUs | Number of batches to run at once |
| `SB_DIFF_REPORT_LIMIT` | `12` | Number of failing rows to print per batch |
| `SB_DIFF_SHOW_ALLOWED` | `0` | Number of allowed program rows to print per batch, with their programs |
| `SB_DIFF_TIMEOUT` | `900` | Seconds a batch may run in any engine before it stops and counts as a finding |

The `loop`, `construct` and `layout` areas generate programs rather than inputs, one per draw. `loop` runs numeric loops over numbers, arrays, typed arrays, strings, getters and proxies, called with several argument sets. `construct` builds objects from constructors, `Class.create` wrappers and classes many times, changing prototypes, setters, frozen and proxy prototypes, nested constructor paths and base classes between rounds. `layout` adds, deletes and redefines properties across the six inline slots of an object and compares key order through `Object.keys`, for-in, `JSON.stringify` and `Reflect.ownKeys`. A finding prints the program's source, which runs by itself in any of the three engines.

The Unicode suite checks all four normalization forms and upper/lower case mappings for each code point, including unpaired surrogates. The string suite also checks characters in context. A Unicode row covers 64 code points. Date runs in UTC, New York, Paris and Lord Howe using the host's zone database. Each Math histogram counts pairwise distances of 0, 1, 2, 3–4 and 5 or more ulps, plus special-value mismatches.

## Allowed differences

| Report key | Reason |
|---|---|
| `bigint-mixed-comparison` | In some mixed relational comparisons, QuickJS-ng reverses the order of negative operands. Node and Sandbolt compare their mathematical values as required by `IsLessThan`. |
| `date-fallback` | `Date.parse` may use implementation-specific heuristics on non-ISO formats. For example, `2020-08-27 / 02:42:19.383` is accepted in Node and rejected in QuickJS-ng and Sandbolt. |
| `date-fractional-offset` | `getTimezoneOffset` returns `(t - LocalTime(t)) / 60000`. QuickJS-ng and Node truncate historical seconds to whole minutes. Paris in 1890 is `-9.35` in Sandbolt and `-9` in the other engines. |
| `date-invalid-iso` | QuickJS-ng accepts zero for the day or month. Date Time String Format starts both fields at `01`. |
| `date-reference-round-trip` | Node rejects some extended years in the strings produced by `toString` and `toUTCString`. QuickJS-ng can lose the instant near the end of the Date range when parsing its own local string. ISO round trips must be exact. |
| `date-round-trip-seconds` | `Date.toString` prints offsets as hours and minutes. The local strings at the earliest Date in Paris and Lord Howe lose the seconds of the historical offset, so parsing them differs by 21 and 20 seconds respectively. |
| `date-setter-nonfinite` | QuickJS-ng returns NaN from component setters with NaN or infinity but can leave the original time intact. The setters store the TimeClip result, as Node and Sandbolt do. |
| `date-zone-name` | Node appends a parenthetical name to `Date.toString`. The numeric offset and the rest of the string still have to match. |
| `date-zone-rules` | QuickJS-ng uses whole-minute offsets and can pick a different instant during DST gaps and overlaps. The harness compares Sandbolt with Node for these disagreements. |
| `json-duplicate-source` | For a repeated JSON key, QuickJS-ng can omit `context.source` in the reviver. Sandbolt and Node use the source of the final value. |
| `json-fractional-space` | `JSON.stringify` converts numeric indentation to an integer. For `0 < space < 1`, QuickJS-ng and Sandbolt emit no extra whitespace. Node can still emit newlines. |
| `math-approximation` | ECMA-262 allows approximations for transcendental functions. Sandbolt must be within 1 ulp of at least one reference. Special values and exact functions are checked separately. |
| `math-hypot-rounding` | Both references can be 2 ulps from the exact `Math.hypot` value on multi-argument inputs. The test squares the exact rounding midpoints with `BigInt` to verify that Sandbolt returned the correctly rounded double. |
| `math-sumPrecise-missing` | Node.js 24 lacks `Math.sumPrecise`. QuickJS-ng still has to match. |
| `number-long-decimal` | `RoundMVResult` permits decimal strings and literals with more than 20 significant digits to round differently. Decimal `parseInt` also permits replacing digits after the twentieth with zeroes. |
| `number-parseInt-approximation` | `parseInt` permits an approximate integer for radices other than 2, 4, 8, 10, 16 and 32. |
| `number-radix` | Nondecimal strings can differ. The test uses exact integer arithmetic to check Sandbolt's output against the double's rounding interval and to rule out a shorter significand. |
| `number-shortest-power-of-two` | QuickJS-ng can print extra digits when the nearest shorter spelling is outside the asymmetric rounding interval of a power of two. Sandbolt agrees with Node on the shorter spelling, including when JSON uses it. |
| `program-quickjs-differs` | In a generated program, QuickJS-ng differs where Sandbolt and Node agree. The causes found so far are listed below, each with the rule that decides it. |
| `program-string-limit` | A loop program stops when its engine refuses a long string. ECMA-262 leaves the maximum string length to the implementation, and Node, QuickJS-ng and Sandbolt each have their own. |
| `sort-inconsistent` | The order is implementation-defined for an inconsistent comparator. Length, contents and handling of holes still have to match. |
| `sort-inherited-write` | QuickJS-ng can skip writing a sorted element if the same value is inherited at that index. `sort` must perform a `Set` at each occupied index. |
| `view-out-of-bounds-accessors` | Both reference versions throw for `byteLength` and `byteOffset` when a resize leaves the view out of bounds. Current ECMA-262 requires +0. Reading an element through that view still throws. |

Writing a Number NaN may select an implementation-specific payload. The harness compares the NaN value, and separately checks that copies between arrays of the same element type preserve the bytes already stored in the buffer.

## Generated programs

QuickJS-ng differs from Sandbolt and Node in these cases, which the `program-quickjs-differs` key counts.

| Cause | Rule |
|---|---|
| Assigning an invalid length to an array whose `length` isn't writable throws RangeError. | `OrdinarySetWithOwnDescriptor` returns false for a non-writable `length` before `ArraySetLength` validates the value, so sloppy code ignores the assignment and strict code throws TypeError. |
| Redefining a non-configurable, writable property through a proxy whose `defineProperty` trap forwards to the target throws TypeError, as does assigning to such a property. | Proxy `[[DefineOwnProperty]]` throws only when the descriptor makes a configurable target property non-configurable, or makes a non-configurable writable one read-only. |
| In strict code, adding a property to a non-extensible proxy without a `set` trap succeeds. | The target's `[[Set]]` reaches `CreateDataProperty` on the proxy, whose forwarded define fails on the non-extensible target and returns false, so the assignment throws TypeError. |
| In sloppy code, writing an index at or past the length of an array whose `length` isn't writable throws TypeError. | Array `[[DefineOwnProperty]]` returns false for such an index, which sloppy code ignores. |

The generators leave out these cases. In the first four, Node 24.22.1 departs from ECMA-262. Each gives Node's output, then in parentheses the output ECMA-262 requires, which Sandbolt and QuickJS-ng print. The last is a deliberate difference from Node.

| Case | Rule |
|---|---|
| Freezing an empty array that is already non-extensible: `const a = []; Object.preventExtensions(a); Object.freeze(a); print(Object.isFrozen(a), Object.getOwnPropertyDescriptor(a, 'length').writable)` prints `true true` (`true false`). | `SetIntegrityLevel(O, frozen)` makes every own data property non-writable, `length` included. |
| Sealing a non-extensible typed array with elements: `const t = new Uint8Array(3); Object.preventExtensions(t); Object.seal(t); print(Object.isSealed(t))` prints `true` (throws TypeError). | TypedArray `[[DefineOwnProperty]]` returns false for an index with `configurable: false`, so `Object.seal` throws, as it does in Node when the array is extensible. |
| Making one index of a sealed array read-only: `const a = [1, 2, 3]; Object.seal(a); Object.defineProperty(a, 0, { writable: false }); print(Object.getOwnPropertyDescriptor(a, 1).configurable, Object.isSealed(a))` prints `true false` (`false true`). | `[[DefineOwnProperty]]` changes only the property it names. |
| Writing past the length of an array whose `length` isn't writable, after the same code ran on an ordinary array: `const f = function (a, b, xs) { var y = Math.imul(a, NaN), w = Math.max(b, b), k = 0, i = 1; while (k++ < 257 && i) { var i = k; xs[i] = w << i; xs[i + 4294967295] |= 31; } }; f(2.5, 31, [1, 2]); const a = Object.defineProperty([0], 'length', { writable: false }); f(0, -7, a); print(a.length, a[1], Object.getOwnPropertyDescriptor(a, 'length').writable)` prints `258 -14 false` (`1 undefined false`). | Array `[[DefineOwnProperty]]` refuses an index at or past a length that isn't writable. |
| A base constructor returns a frozen object to a class with private fields. | Sandbolt and QuickJS-ng follow the stage 3 proposal [Non-extensible Applies to Private](https://github.com/tc39/proposal-nonextensible-applies-to-private), which test262 covers, and throw TypeError. Node adds the field, as ECMA-262 2026 does. |

To keep these out, loop programs use sealed and frozen arrays but no array whose length alone is read-only, a layout program makes at most one integrity change (`Object.freeze`, `Object.seal` or `Object.preventExtensions`) and redefines only named keys after it, and a construction program with private fields never has its base constructor return a frozen object.
