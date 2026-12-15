# libFuzzer targets

Sandbolt has three in-process
[libFuzzer](https://llvm.org/docs/LibFuzzer.html) targets built with
`libfuzzer-sys` and `arbitrary`. The fuzz package has its own workspace and
lock file to keep the engine's workspace free of external dependencies.

| Target | Input | Aims at |
|---|---|---|
| `js_ast` | Bytes that select a program from a grammar (`src/ast.rs`) | Built-ins with boundary arguments, callbacks that modify data during native iteration, deep structures, and generated `eval` and RegExp source |
| `js_text` | Script source text | The lexer, parser, and compiler |
| `api_calls` | Bytes that select embedding API calls (`src/api.rs`) | Host misuse, including unusual limits and clocks, passing values, scripts, and modules between engines, host functions and classes, deadlines and stops from other threads, job and rejection settings, and calls with a pending exception |

Each script runs in a new engine on a thread with 1 MiB of native stack (the
wasm32 default). The engine has a 16 MiB heap, a 256 KiB stack budget, and a
200 ms deadline. For odd-length inputs the engine lets scripts catch
out-of-memory errors and continue running at the heap cap.

An input fails if any of the following happens:

- The engine panics or a call reports an engine panic as
  `EngineError::Internal`. `api_calls` checks every call's result.
- A `js_ast` or `js_text` run returns more than one second after its
  deadline.
- The native stack overflows.
- The run hangs and libFuzzer's `-timeout` expires.
- Host memory use exceeds four times the heap cap plus 64 MiB, or 512 MiB
  for `api_calls`. This indicates memory missing from the heap ledger.

A counting allocator measures host memory because libFuzzer's
`-malloc_limit_mb` requires sanitizer hooks. The script thread has an
alternate signal stack so libFuzzer's crash handler can save the input on a
native stack overflow. Debug assertions and overflow checks are enabled.

## Build

```sh
crates/sandbolt-fuzz/fuzz/build.sh
```

`build.sh` builds all three targets in `target/<host triple>/fuzz/` on
stable Rust. To use the tested version, select Rust 1.97.1 with
`RUSTUP_TOOLCHAIN=1.97.1` or `rust-toolchain.toml`. Set `CARGO` to build
through a wrapper.

The build enables libFuzzer's coverage instrumentation with
`-Cpasses=sancov-module` and LLVM's `sanitizer-coverage` options. It runs
without a sanitizer.

To test each failure check, run `SANDBOLT_FUZZ_PLANTED=1 build.sh`. This
adds five globals that fail on purpose (`__planted_panic`, `__planted_late`,
`__planted_hang`, `__planted_leak`, `__planted_recurse`). In `js_ast` and
`api_calls`, a statement whose input starts with the byte `P` calls one of
these globals. The next byte selects the global.

## Run

Run these commands from this directory with
`T=target/x86_64-unknown-linux-gnu/fuzz`:

```sh
mkdir -p corpus/js_ast corpus/js_text corpus/api_calls artifacts
$T/js_ast -max_len=1024 -timeout=10 -rss_limit_mb=2048 \
    -artifact_prefix=artifacts/ corpus/js_ast seeds/js_ast
$T/js_text -dict=dict/js.dict -max_len=4096 -timeout=10 -rss_limit_mb=2048 \
    -artifact_prefix=artifacts/ corpus/js_text seeds/js_text
$T/api_calls -max_len=512 -timeout=10 -rss_limit_mb=2048 \
    -artifact_prefix=artifacts/ corpus/api_calls seeds/api_calls
```

Add `-fork=N -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1` to run N
workers that continue after failures. Set `-max_total_time=SECONDS` to limit
the run. The `-timeout` value allows for the deadline, the one-second grace
period, and delays on a busy machine.

Fork mode discards worker output, so a `crash-…` artifact alone doesn't tell
you what failed. Set `SANDBOLT_FUZZ_FAILURES=FILE` to log one line per
panic, late return, or memory failure. Each line includes the target, the
input's SHA-1 (used to name the artifact), input length, failure class,
elapsed time, details, and message. The details give the panic location, the
time past the deadline, or the amount of host memory in use.

A native stack overflow leaves a `crash-…` artifact without a log entry. A
hang leaves a `timeout-…` artifact.

`campaign.sh` runs all three targets this way and logs failures in
`DIR/<target>/failures`. Use `campaign.sh status DIR` to count failures by
class and message.

The script targets read the following overrides once at startup:

- `SANDBOLT_FUZZ_HEAP` and `SANDBOLT_FUZZ_STACK` set the heap cap and stack
  budget in bytes.
- `SANDBOLT_FUZZ_DEADLINE_MS` and `SANDBOLT_FUZZ_GRACE_MS` set the deadline
  and grace period in milliseconds. Keep `-timeout` longer than their sum.
- `SANDBOLT_FUZZ_THREAD_STACK` sets the script thread's native stack size.
  `api_calls` also reads this setting.

`seeds/` contains a small corpus for each target. To build a larger corpus
from the repository's test suites, run:

```sh
./suites.sh /data/suites    # Test262 and V8's mjsunit, Mozilla and WebKit at their pins
$T/js_text -merge=1 -max_len=4096 corpus/js_text /data/suites/js_text
```

`suites.sh` writes one runnable file per test with its harness to
`test262/`, `mjsunit/`, `mozilla/`, and `webkit/`. In `js_text/`, each test
starts with a short substitute for the harness.

## Collect at every allocation

`build.sh --gc-stress` builds the engine in `target/<host triple>/fuzz-gc/`
with the `gc_stress` feature. The engine collects garbage at every
allocation point and reports any use of a value freed by a collection.

Scripts run about 50 times slower. The `js_ast` prelude alone takes about
0.2 s instead of 4 ms.

To run a one-hour campaign:

```sh
SANDBOLT_FUZZ_DEADLINE_MS=2000 SANDBOLT_FUZZ_GRACE_MS=5000 \
    ./campaign.sh start DIR --gc-stress --timeout 30
```

Most seed programs finish in 0.16 to 0.63 s. The few that loop stop at the
2 s deadline. The 5 s grace period keeps slow collections from counting as
late returns. `--timeout 30` leaves room for both. At this speed the 934
`js_ast` seeds take several minutes to load.

## Reproduce

A `js_text` crash file is the script itself. Add `--catchable-oom` when the
file's length is odd:

```sh
sandbolt-run --heap 16777216 --stack 262144 --deadline-ms 200 \
    --thread-stack 1048576 artifacts/crash-…
```

For `js_ast`, export the program first. If its first line is
`// catchable-oom`, add `--catchable-oom`:

```sh
mkdir program
SANDBOLT_FUZZ_EXPORT=program $T/js_ast artifacts/crash-…
sandbolt-run --heap 16777216 --stack 262144 --deadline-ms 200 \
    --thread-stack 1048576 program/*.js
```

Build `sandbolt-run` with `cargo build -p sandbolt-fuzz --bin sandbolt-run`
from the repository root. It exits with status 101 for a panic and 2 for a
late return. A native stack overflow kills the process.

The fuzz targets enable debug assertions. These can slow some operations on
large strings by a factor of ten. Confirm late returns with a release build
(`cargo build --release -p sandbolt-fuzz --bin sandbolt-run`).

You can also reproduce a failure by running the target on the file. Set
`SANDBOLT_FUZZ_VERBOSE=1` to print each program, its outcome, and the host
memory it used. For `api_calls`, run the target directly because the input
has no equivalent script.

## Minimize

```sh
$T/js_ast -minimize_crash=1 -runs=20000 artifacts/crash-…
$T/js_text -minimize_crash=1 -runs=20000 artifacts/crash-…
$T/js_ast -merge=1 corpus/js_ast-min corpus/js_ast     # a corpus
```

Each `js_ast` statement comes from a separate part of the input delimited by
`0xFF` bytes. This lets libFuzzer's minimizer remove whole statements. You
can also shorten the exported JavaScript by hand.

## Measure coverage

`coverage.sh` replays directories of `.js` files through `sandbolt-run`
built with `-C instrument-coverage`. It reports line and region coverage for
each crate and for the largest files. The script requires the `llvm-tools`
component from the toolchain that builds `sandbolt-run` so the versions of
rustc, cargo, and LLVM agree:

```sh
export RUSTUP_TOOLCHAIN=1.97.1
rustup component add llvm-tools --toolchain 1.97.1
./coverage.sh -o coverage/mjsunit /data/suites/mjsunit
mkdir -p /data/ast-js
SANDBOLT_FUZZ_EXPORT=/data/ast-js $T/js_ast -runs=0 corpus/js_ast
./coverage.sh -o coverage/js_ast /data/ast-js
./coverage.sh diff coverage/js_ast coverage/mjsunit
```

`diff` lists the lines covered by only one corpus in each crate and the
files with the biggest coverage differences in each direction. Any corpus of
plain JavaScript files works, including one exported from another fuzzer.
Give `js_text` corpus files a `.js` extension first.

## What the generator can't express

`js_ast` uses fixed templates and typed variables, so it can generate only
program structures defined by those templates. Only `eval` strings and
RegExp patterns assembled at run time can introduce other syntax. The
generator doesn't produce modules.

The generator infers variable types from the last assignment it knows about.
If a callback reassigns a variable, a later call on that variable may simply
throw. The generator models return values only by the receiver's kind. It
doesn't track effects of earlier statements such as detaching a buffer, so a
later call tests that state only by chance.
