# Benchmarks

Each ratio is Sandbolt 0.2.0's time divided by the comparison engine's time. Below 1 is faster, and above 1 is slower. On ARM64, the V8 suite is near parity (1.138× QuickJS-ng's time) while `microbench.js` is faster (0.950×).

## V8 suite v7 (10 rounds)

### x86-64 (AMD EPYC 9R45)

| Benchmark | vs QuickJS-ng |
|---|---:|
| Richards | 1.173 |
| DeltaBlue | 1.463 |
| Crypto | 0.527 |
| RayTrace | 0.847 |
| EarleyBoyer | 3.391 |
| RegExp | 0.310 |
| Splay | 1.877 |
| NavierStokes | 0.501 |
| V8 geometric mean | 0.964 |
| `microbench.js` geometric mean | 0.798 |

### ARM64 (Graviton4 Neoverse-V2)

| Benchmark | vs QuickJS-ng |
|---|---:|
| Richards | 1.460 |
| DeltaBlue | 1.606 |
| Crypto | 0.760 |
| RayTrace | 0.697 |
| EarleyBoyer | 3.739 |
| RegExp | 0.314 |
| Splay | 2.391 |
| NavierStokes | 0.803 |
| V8 geometric mean | 1.138 |
| `microbench.js` geometric mean | 0.950 |

## Startup and heap (5 rounds)

Cold start times engine creation using `JsEngine::new`. Each round gives the p50 of 50 calls in one process, and the table gives the median across rounds. Bootstrap heap is the ledger's use after creation and a collection.

| Architecture | Metric | Sandbolt 0.2.0 |
|---|---|---:|
| x86-64 | Cold start (ms) | 0.080 |
| x86-64 | Bootstrap heap (KiB) | 66.7 |
| ARM64 | Cold start (ms) | 0.126 |
| ARM64 | Bootstrap heap (KiB) | 66.7 |

## `microbench.js` (20 rounds)

Median time ratios across 20 rounds for every test in QuickJS-ng's `microbench.js`, plus the script's `total` line and the 57-test geometric mean.

| Test | x86 vs QuickJS-ng | ARM64 vs QuickJS-ng |
|---|---:|---:|
| `empty_loop` | 0.365 | 0.448 |
| `date_now` | 1.087 | 0.991 |
| `prop_read` | 0.796 | 0.719 |
| `prop_write` | 0.328 | 0.966 |
| `prop_create` | 0.471 | 0.559 |
| `prop_delete` | 0.445 | 0.630 |
| `array_read` | 0.400 | 0.796 |
| `array_write` | 0.109 | 0.167 |
| `array_prop_create` | 0.372 | 0.605 |
| `array_length_decr` | 0.539 | 0.811 |
| `array_hole_length_decr` | 0.438 | 0.555 |
| `array_push` | 0.850 | 0.811 |
| `array_pop` | 0.431 | 0.538 |
| `typed_array_read` | 0.854 | 1.347 |
| `typed_array_write` | 0.311 | 0.409 |
| `global_read` | 0.857 | 0.957 |
| `global_write` | 0.907 | 1.694 |
| `global_write_strict` | 0.905 | 1.699 |
| `local_destruct` | 2.032 | 2.277 |
| `global_destruct` | 2.002 | 2.196 |
| `global_destruct_strict` | 1.994 | 2.197 |
| `func_call` | 3.109 | 2.746 |
| `closure_var` | 2.502 | 2.818 |
| `int_arith` | 0.538 | 0.794 |
| `float_arith` | 0.426 | 0.687 |
| `map_set` | 1.170 | 1.192 |
| `map_delete` | 1.223 | 1.239 |
| `weak_map_set` | 0.510 | 0.483 |
| `weak_map_delete` | 0.956 | 1.090 |
| `array_for` | 0.519 | 0.876 |
| `array_for_in` | 0.850 | 1.143 |
| `array_for_of` | 0.922 | 1.128 |
| `math_min` | 0.836 | 0.766 |
| `object_null` | 1.022 | 1.000 |
| `regexp_ascii` | 0.665 | 0.620 |
| `regexp_utf16` | 0.628 | 0.594 |
| `string_build1` | 0.965 | 1.102 |
| `string_build2` | 1.116 | 1.147 |
| `string_concat0` | 1.228 | 1.196 |
| `string_concat1` | 1.608 | 1.721 |
| `string_concat2` | 0.759 | 1.337 |
| `string_concat3` | 0.599 | 1.057 |
| `string_slice1` | 0.532 | 0.594 |
| `string_slice2` | 0.833 | 0.783 |
| `string_slice3` | 1.241 | 1.309 |
| `sort_bench` | 2.952 | 3.734 |
| `int_to_string` | 1.466 | 1.472 |
| `int_toString` | 0.956 | 0.882 |
| `float_to_string` | 0.596 | 0.637 |
| `float_toString` | 0.604 | 0.595 |
| `float_toFixed` | 1.308 | 1.264 |
| `float_toPrecision` | 1.348 | 1.186 |
| `float_toExponential` | 1.246 | 1.152 |
| `string_to_int` | 0.532 | 0.446 |
| `string_to_float` | 0.211 | 0.209 |
| `bigint64_arith` | 1.194 | 1.639 |
| `bigint256_arith` | 1.269 | 1.612 |
| `total` | 0.782 | 1.002 |
| `geomean (57)` | 0.798 | 0.950 |

## Setup

Tests run on AWS `m8a.4xlarge` (AMD EPYC 9R45, x86-64) and `m8g.4xlarge` (Graviton4 Neoverse-V2, ARM64). Sandbolt is a Rust 1.97.1 release build of `sandbolt-runtime` without Intl or custom code alignment.

| Engine | Revision | Build |
|---|---|---|
| Sandbolt 0.2.0 | `v0.2.0` | Rust 1.97.1 release, no Intl |
| QuickJS-ng v0.17.0 | `6d46d07` | Clang 21.1.8, CMake Release (`-O3`) |

Each run starts a fresh process pinned to CPU 0 (`taskset -c 0`). Engine and benchmark order are shuffled each round. The V8 suite v7 runs for 10 rounds, QuickJS-ng's `microbench.js` runs for 20 rounds using `os.now`, and startup and heap run for 5 rounds. Reported ratios are medians over rounds of per-round ratios, and geometric means weight each benchmark equally within a round.
