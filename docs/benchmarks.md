# Benchmarks

Each ratio is the time for Sandbolt 0.3.0 divided by the time for the comparison engine. A ratio below 1 means Sandbolt was faster. Above 1 it was slower. On ARM64, Sandbolt was slower than QuickJS-ng on the V8 suite (1.139× the time) and faster on `microbench.js` (0.935×).

## V8 suite v7 (10 rounds)

### x86-64 (AMD EPYC 9R45)

| Benchmark | vs QuickJS-ng |
|---|---:|
| Richards | 1.185 |
| DeltaBlue | 1.460 |
| Crypto | 0.532 |
| RayTrace | 0.833 |
| EarleyBoyer | 3.261 |
| RegExp | 0.316 |
| Splay | 1.832 |
| NavierStokes | 0.501 |
| V8 geometric mean | 0.960 |
| `microbench.js` geometric mean | 0.789 |

### ARM64 (Graviton4 Neoverse-V2)

| Benchmark | vs QuickJS-ng |
|---|---:|
| Richards | 1.511 |
| DeltaBlue | 1.637 |
| Crypto | 0.745 |
| RayTrace | 0.702 |
| EarleyBoyer | 3.632 |
| RegExp | 0.316 |
| Splay | 2.350 |
| NavierStokes | 0.800 |
| V8 geometric mean | 1.139 |
| `microbench.js` geometric mean | 0.935 |

## Startup and heap (5 rounds)

Cold start measures how long `Engine::new` takes to create an engine. Each round measures the median (p50) of 50 calls in one process. The table shows the median across rounds. Bootstrap heap is the memory recorded in the heap ledger after engine creation and a garbage collection.

| Architecture | Metric | Sandbolt 0.3.0 |
|---|---|---:|
| x86-64 | Cold start (ms) | 0.065 |
| x86-64 | Bootstrap heap (KiB) | 67.0 |
| ARM64 | Cold start (ms) | 0.106 |
| ARM64 | Bootstrap heap (KiB) | 67.0 |

## `microbench.js` (20 rounds)

The table shows median time ratios over 20 rounds for every test in QuickJS-ng's `microbench.js`. It includes the script's `total` and the geometric mean across all 57 tests.

| Test | x86 vs QuickJS-ng | ARM64 vs QuickJS-ng |
|---|---:|---:|
| `empty_loop` | 0.356 | 0.473 |
| `date_now` | 1.093 | 0.984 |
| `prop_read` | 0.813 | 0.725 |
| `prop_write` | 0.347 | 0.956 |
| `prop_create` | 0.424 | 0.510 |
| `prop_delete` | 0.397 | 0.644 |
| `array_read` | 0.397 | 0.807 |
| `array_write` | 0.105 | 0.170 |
| `array_prop_create` | 0.381 | 0.615 |
| `array_length_decr` | 0.531 | 0.909 |
| `array_hole_length_decr` | 0.431 | 0.626 |
| `array_push` | 0.843 | 0.825 |
| `array_pop` | 0.455 | 0.537 |
| `typed_array_read` | 0.925 | 1.359 |
| `typed_array_write` | 0.314 | 0.411 |
| `global_read` | 0.863 | 0.974 |
| `global_write` | 0.941 | 1.586 |
| `global_write_strict` | 0.938 | 1.575 |
| `local_destruct` | 2.005 | 2.119 |
| `global_destruct` | 1.964 | 2.032 |
| `global_destruct_strict` | 1.958 | 2.031 |
| `func_call` | 3.056 | 2.563 |
| `closure_var` | 2.587 | 2.786 |
| `int_arith` | 0.520 | 0.849 |
| `float_arith` | 0.404 | 0.707 |
| `map_set` | 1.174 | 1.233 |
| `map_delete` | 1.257 | 1.281 |
| `weak_map_set` | 0.535 | 0.504 |
| `weak_map_delete` | 0.953 | 1.025 |
| `array_for` | 0.501 | 0.867 |
| `array_for_in` | 0.945 | 1.118 |
| `array_for_of` | 0.897 | 1.033 |
| `math_min` | 0.958 | 0.738 |
| `object_null` | 1.058 | 1.005 |
| `regexp_ascii` | 0.654 | 0.619 |
| `regexp_utf16` | 0.629 | 0.596 |
| `string_build1` | 1.001 | 1.026 |
| `string_build2` | 1.188 | 1.078 |
| `string_concat0` | 1.259 | 1.173 |
| `string_concat1` | 1.697 | 1.702 |
| `string_concat2` | 0.620 | 1.083 |
| `string_concat3` | 0.380 | 0.732 |
| `string_slice1` | 0.551 | 0.596 |
| `string_slice2` | 0.830 | 0.790 |
| `string_slice3` | 1.205 | 1.318 |
| `sort_bench` | 2.823 | 3.574 |
| `int_to_string` | 1.387 | 1.476 |
| `int_toString` | 0.915 | 0.875 |
| `float_to_string` | 0.603 | 0.630 |
| `float_toString` | 0.585 | 0.583 |
| `float_toFixed` | 1.303 | 1.237 |
| `float_toPrecision` | 1.324 | 1.152 |
| `float_toExponential` | 1.225 | 1.121 |
| `string_to_int` | 0.523 | 0.432 |
| `string_to_float` | 0.211 | 0.218 |
| `bigint64_arith` | 1.172 | 1.635 |
| `bigint256_arith` | 1.214 | 1.788 |
| `total` | 0.699 | 0.878 |
| `geomean (57)` | 0.789 | 0.935 |

## Changes from 0.2.0

Each ratio compares Sandbolt 0.3.0's time with 0.2.0's time in the same rounds as above. A ratio below 1 means 0.3.0 was faster.

| Metric | x86-64 | ARM64 |
|---|---:|---:|
| V8 geometric mean | 0.987 | 0.999 |
| `microbench.js` geometric mean | 0.985 | 0.983 |
| Cold start | 0.802 | 0.848 |

## Setup

The tests ran on 2026-12-10 on two on-demand AWS instances. Both ran Ubuntu 26.04.1 with kernel 7.0.0-1021-aws.

- x86-64: `m8a.4xlarge` (AMD EPYC 9R45, us-west-2)
- ARM64: `m8g.4xlarge` (Graviton4 Neoverse-V2, us-east-1)

Both Sandbolt versions used Rust 1.97.1 release builds of `sandbolt-runtime` without Intl or custom code alignment. Sandbolt ran the V8 suite v7 (tag 4.5.1) through its `v8bench` example and `microbench.js` through its `bench` example. QuickJS-ng ran both with `qjs --script`.

| Engine | Revision | Build |
|---|---|---|
| Sandbolt 0.3.0 | `2b2f3e06` | Rust 1.97.1 release, no Intl |
| Sandbolt 0.2.0 | `v0.2.0` | Rust 1.97.1 release, no Intl |
| QuickJS-ng v0.17.0 | `6d46d07` | Clang 21.1.8, CMake Release (`-O3`) |

Each run started a fresh process pinned to CPU 0 (`taskset -c 0`). The order of engines and benchmarks was shuffled each round. The tests covered 10 rounds of the V8 suite v7, 20 rounds of QuickJS-ng's `microbench.js` using `os.now`, and 5 rounds of startup and heap measurements.

Each reported ratio is the median of the per-round ratios. Within each round the geometric mean gives each benchmark equal weight.
