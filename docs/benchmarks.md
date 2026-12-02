# Benchmarks

Each ratio is Sandbolt 0.2.0's time divided by the comparison engine's time. Below 1 is faster, and above 1 is slower. On ARM64, the V8 suite is near parity (1.138× QuickJS-ng's time) while `microbench.js` is faster (0.950×).

## V8 suite v7 (10 rounds)

### x86-64 (AMD EPYC 9R45)

| Benchmark | vs QuickJS-ng | vs Sandbolt 0.1.1 |
|---|---:|---:|
| Richards | 1.173 | 0.587 |
| DeltaBlue | 1.463 | 0.686 |
| Crypto | 0.527 | 0.292 |
| RayTrace | 0.847 | 0.158 |
| EarleyBoyer | 3.391 | 0.676 |
| RegExp | 0.310 | 0.081 |
| Splay | 1.877 | 0.528 |
| NavierStokes | 0.501 | 0.283 |
| V8 geometric mean | 0.964 | 0.333 |
| `microbench.js` geometric mean | 0.798 | 0.864 |

### ARM64 (Graviton4 Neoverse-V2)

| Benchmark | vs QuickJS-ng | vs Sandbolt 0.1.1 |
|---|---:|---:|
| Richards | 1.460 | 0.524 |
| DeltaBlue | 1.606 | 0.624 |
| Crypto | 0.760 | 0.288 |
| RayTrace | 0.697 | 0.129 |
| EarleyBoyer | 3.739 | 0.622 |
| RegExp | 0.314 | 0.091 |
| Splay | 2.391 | 0.506 |
| NavierStokes | 0.803 | 0.286 |
| V8 geometric mean | 1.138 | 0.316 |
| `microbench.js` geometric mean | 0.950 | 0.879 |

## Startup and heap (5 rounds)

Cold start times engine creation using `JsEngine::new`. Each round gives the p50 of 50 calls in one process, and the table gives the median across rounds. Compared with 0.1.1, cold start time ratios are 0.491 on x86-64 and 0.483 on ARM64. Bootstrap heap is the ledger's use after creation and a collection.

| Architecture | Metric | Sandbolt 0.1.1 | Sandbolt 0.2.0 |
|---|---|---:|---:|
| x86-64 | Cold start (ms) | 0.163 | 0.080 |
| x86-64 | Bootstrap heap (KiB) | 115.4 | 66.7 |
| ARM64 | Cold start (ms) | 0.260 | 0.126 |
| ARM64 | Bootstrap heap (KiB) | 115.4 | 66.7 |

## `microbench.js` (20 rounds)

Median time ratios across 20 rounds for every test in QuickJS-ng's `microbench.js`, plus the script's `total` line and the 57-test geometric mean.

| Test | x86 vs QuickJS-ng | x86 vs 0.1.1 | ARM64 vs QuickJS-ng | ARM64 vs 0.1.1 |
|---|---:|---:|---:|---:|
| `empty_loop` | 0.365 | 0.849 | 0.448 | 0.891 |
| `date_now` | 1.087 | 1.018 | 0.991 | 1.033 |
| `prop_read` | 0.796 | 0.735 | 0.719 | 0.714 |
| `prop_write` | 0.328 | 0.964 | 0.966 | 0.981 |
| `prop_create` | 0.471 | 0.730 | 0.559 | 0.783 |
| `prop_delete` | 0.445 | 1.071 | 0.630 | 1.046 |
| `array_read` | 0.400 | 0.621 | 0.796 | 0.698 |
| `array_write` | 0.109 | 0.975 | 0.167 | 0.709 |
| `array_prop_create` | 0.372 | 1.082 | 0.605 | 1.032 |
| `array_length_decr` | 0.539 | 1.010 | 0.811 | 0.969 |
| `array_hole_length_decr` | 0.438 | 1.010 | 0.555 | 0.969 |
| `array_push` | 0.850 | 1.017 | 0.811 | 1.024 |
| `array_pop` | 0.431 | 1.031 | 0.538 | 1.018 |
| `typed_array_read` | 0.854 | 0.922 | 1.347 | 0.890 |
| `typed_array_write` | 0.311 | 0.993 | 0.409 | 0.929 |
| `global_read` | 0.857 | 0.383 | 0.957 | 0.382 |
| `global_write` | 0.907 | 1.042 | 1.694 | 1.053 |
| `global_write_strict` | 0.905 | 1.041 | 1.699 | 1.053 |
| `local_destruct` | 2.032 | 1.130 | 2.277 | 1.100 |
| `global_destruct` | 2.002 | 1.123 | 2.196 | 1.083 |
| `global_destruct_strict` | 1.994 | 1.122 | 2.197 | 1.085 |
| `func_call` | 3.109 | 0.903 | 2.746 | 0.948 |
| `closure_var` | 2.502 | 0.873 | 2.818 | 0.977 |
| `int_arith` | 0.538 | 0.548 | 0.794 | 0.594 |
| `float_arith` | 0.426 | 0.597 | 0.687 | 0.677 |
| `map_set` | 1.170 | 0.634 | 1.192 | 0.589 |
| `map_delete` | 1.223 | 0.634 | 1.239 | 0.602 |
| `weak_map_set` | 0.510 | 0.950 | 0.483 | 0.970 |
| `weak_map_delete` | 0.956 | 1.023 | 1.090 | 1.094 |
| `array_for` | 0.519 | 0.841 | 0.876 | 0.914 |
| `array_for_in` | 0.850 | 1.053 | 1.143 | 1.027 |
| `array_for_of` | 0.922 | 0.971 | 1.128 | 0.937 |
| `math_min` | 0.836 | 0.998 | 0.766 | 0.930 |
| `object_null` | 1.022 | 1.083 | 1.000 | 1.118 |
| `regexp_ascii` | 0.665 | 0.416 | 0.620 | 0.449 |
| `regexp_utf16` | 0.628 | 0.420 | 0.594 | 0.452 |
| `string_build1` | 0.965 | 0.798 | 1.102 | 1.125 |
| `string_build2` | 1.116 | 0.794 | 1.147 | 1.140 |
| `string_concat0` | 1.228 | 0.904 | 1.196 | 0.914 |
| `string_concat1` | 1.608 | 0.958 | 1.721 | 0.988 |
| `string_concat2` | 0.759 | 0.965 | 1.337 | 1.044 |
| `string_concat3` | 0.599 | 0.878 | 1.057 | 1.058 |
| `string_slice1` | 0.532 | 0.325 | 0.594 | 0.328 |
| `string_slice2` | 0.833 | 0.613 | 0.783 | 0.659 |
| `string_slice3` | 1.241 | 1.054 | 1.309 | 1.069 |
| `sort_bench` | 2.952 | 0.470 | 3.734 | 0.527 |
| `int_to_string` | 1.466 | 1.081 | 1.472 | 1.062 |
| `int_toString` | 0.956 | 1.034 | 0.882 | 1.058 |
| `float_to_string` | 0.596 | 1.017 | 0.637 | 1.077 |
| `float_toString` | 0.604 | 1.054 | 0.595 | 1.080 |
| `float_toFixed` | 1.308 | 1.034 | 1.264 | 1.050 |
| `float_toPrecision` | 1.348 | 1.047 | 1.186 | 1.042 |
| `float_toExponential` | 1.246 | 1.042 | 1.152 | 1.052 |
| `string_to_int` | 0.532 | 1.049 | 0.446 | 1.011 |
| `string_to_float` | 0.211 | 1.059 | 0.209 | 1.008 |
| `bigint64_arith` | 1.194 | 1.049 | 1.639 | 1.003 |
| `bigint256_arith` | 1.269 | 1.034 | 1.612 | 0.907 |
| `total` | 0.782 | 0.843 | 1.002 | 0.915 |
| `geomean (57)` | 0.798 | 0.864 | 0.950 | 0.879 |

## Setup

Tests run on AWS `m8a.4xlarge` (AMD EPYC 9R45, x86-64) and `m8g.4xlarge` (Graviton4 Neoverse-V2, ARM64). Both Sandbolt builds use Rust 1.97.1 release builds of `sandbolt-runtime` without Intl or custom code alignment.

| Engine | Revision | Build |
|---|---|---|
| Sandbolt 0.1.1 | `78982bb` | Rust 1.97.1 release, no Intl |
| Sandbolt 0.2.0 | `0b1dcd7` | Rust 1.97.1 release, no Intl |
| QuickJS-ng v0.17.0 | `6d46d07` | Clang 21.1.8, CMake Release (`-O3`) |

Each run starts a fresh process pinned to CPU 0 (`taskset -c 0`). Engine and benchmark order are shuffled each round. The V8 suite v7 runs for 10 rounds, QuickJS-ng's `microbench.js` runs for 20 rounds using `os.now`, and startup and heap run for 5 rounds. Reported ratios are medians over rounds of per-round ratios, and geometric means weight each benchmark equally within a round.
