# libFuzzer targets

Three in-process fuzz targets for Sandbolt, built with
[libFuzzer](https://llvm.org/docs/LibFuzzer.html) through `libfuzzer-sys` and
`arbitrary`. The package has its own workspace and lock file, so the engine's
workspace keeps no external dependencies.

| Target | Input | Aims at |
|---|---|---|
| `js_ast` | Bytes that pick a program from a grammar (`src/ast.rs`) | Builtins called with boundary arguments, callbacks that change what a native operation walks, deep structures, generated `eval` and regexp text |
| `js_text` | Script source text | The lexer, parser and compiler |
| `api_calls` | Bytes that pick embedding API calls (`src/api.rs`) | A careless host: odd limits and clocks, values, scripts and modules handed between engines, host functions and classes, deadlines and stops from other threads, job and rejection settings, calls with an exception pending |

Each script runs in a new engine on a thread with 1 MiB of native stack, the
default on wasm32, under a 16 MiB heap, a 256 KiB stack budget and a 200 ms
deadline. An input of odd length runs with catchable out-of-memory errors, so
scripts go on at the heap's brim. An input fails when

- the engine panics, or a call returns `EngineError::Internal`, the error
  of a panic in the engine (`api_calls` checks every call's result),
- it returns more than a second after its deadline (`js_ast`, `js_text`),
- it overflows the native stack,
- it never returns (libFuzzer's `-timeout`), or
- the host holds more than four times the heap cap plus 64 MiB at once
  (512 MiB for `api_calls`), which means memory the heap ledger didn't charge.

A counting allocator measures host memory, since libFuzzer's
`-malloc_limit_mb` needs a sanitizer's hooks. The script thread has an
alternate signal stack, so a native stack overflow reaches libFuzzer's crash
handler and the input is saved. Debug assertions and overflow checks are on.

## Build

```sh
crates/sandbolt-fuzz/fuzz/build.sh
```

It builds all three targets with libFuzzer's coverage instrumentation on
stable Rust (tested with 1.97.1, selected with `RUSTUP_TOOLCHAIN=1.97.1` or a
`rust-toolchain.toml`) and no sanitizer (`-Cpasses=sancov-module` and the
`sanitizer-coverage` LLVM options), into `target/<host triple>/fuzz/`. The
engine has no unsafe code, so AddressSanitizer would add little. Set
`CARGO` to build through a wrapper.

`SANDBOLT_FUZZ_PLANTED=1 build.sh` adds globals that fail on purpose
(`__planted_panic`, `__planted_late`, `__planted_hang`, `__planted_leak`,
`__planted_recurse`), to check each oracle. In `js_ast` and `api_calls` a
statement piece that starts with the byte `P` calls one of them, chosen by
the next byte.

## Run

From this folder, with `T=target/x86_64-unknown-linux-gnu/fuzz`:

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
workers that go on past failures, and `-max_total_time=SECONDS` to stop. The
`-timeout` leaves room for the deadline, the one-second grace and a loaded
machine.

Fork mode drops each worker's output, so a `crash-…` artifact alone doesn't
say what failed. With `SANDBOLT_FUZZ_FAILURES=FILE` set, each panic, late
return and memory failure appends one line to FILE, with the target, the
input's SHA-1 (the artifact's name), its length, the class, how long the
input had run, a detail (a panic's location, how late, what the run held)
and the message. A native stack overflow leaves a `crash-…` with no line,
and a hang a `timeout-…`. `campaign.sh` runs the three targets this way, with
the lines in `DIR/<target>/failures`, and `campaign.sh status DIR` counts
them by class and message.

The script targets take their limits from the environment when it sets
them, read once at start: `SANDBOLT_FUZZ_HEAP` and `SANDBOLT_FUZZ_STACK` in
bytes, `SANDBOLT_FUZZ_DEADLINE_MS`, `SANDBOLT_FUZZ_GRACE_MS`, and
`SANDBOLT_FUZZ_THREAD_STACK` for the native stack of the thread scripts run
on, which `api_calls` reads too. Keep `-timeout` above the deadline and the
grace.

`seeds/` holds a small seed corpus per target. For a larger one from the
suites the repository runs:

```sh
./suites.sh /data/suites    # Test262 and V8's mjsunit, Mozilla and WebKit at their pins
$T/js_text -merge=1 -max_len=4096 corpus/js_text /data/suites/js_text
```

`suites.sh` writes `test262/`, `mjsunit/`, `mozilla/` and `webkit/`, one
runnable file per test with its harness, and `js_text/`, each test after a
short stand-in for the harness.

## Collect at every allocation

`build.sh --gc-stress` builds the engine with its `gc_stress` feature, into
`target/<host triple>/fuzz-gc/`. The engine then collects garbage at every
allocation point and reports a value used after a collection freed it.
Scripts run about fifty times slower, so the js_ast prelude alone takes
about 0.2 s instead of 4 ms. In a minute of js_ast from 30 seeds on a
loaded 16-thread machine, with a 2 s deadline, it ran 168 inputs and grew
from 17,249 to 22,195 coverage edges. An hour's campaign:

```sh
SANDBOLT_FUZZ_DEADLINE_MS=2000 SANDBOLT_FUZZ_GRACE_MS=5000 \
    ./campaign.sh start DIR --gc-stress --timeout 30
```

Most seed programs finish in 0.16 to 0.63 s there, and the few that loop stop
at the 2 s deadline instead of running on. The 5 s grace keeps a slow
collection from counting as a late return, and `--timeout 30` leaves room
for both. The 934 js_ast seeds take several minutes to load at this speed.

## Reproduce

A `js_text` crash file is the script itself. Add `--catchable-oom` when the
file's length is odd:

```sh
sandbolt-run --heap 16777216 --stack 262144 --deadline-ms 200 \
    --thread-stack 1048576 artifacts/crash-…
```

For `js_ast`, turn the input into its program first. A program whose first
line is `// catchable-oom` needs `--catchable-oom` too:

```sh
mkdir program
SANDBOLT_FUZZ_EXPORT=program $T/js_ast artifacts/crash-…
sandbolt-run --heap 16777216 --stack 262144 --deadline-ms 200 \
    --thread-stack 1048576 program/*.js
```

`sandbolt-run` comes from `cargo build -p sandbolt-fuzz --bin sandbolt-run`
at the repository's root. It exits 101 for a panic and 2 for a late return,
and a native stack overflow kills it. The targets run with debug assertions,
which make some work on large strings ten times slower, so confirm a late
return with a release build (`cargo build --release -p sandbolt-fuzz --bin
sandbolt-run`). Running a target on the file also reproduces, and
`SANDBOLT_FUZZ_VERBOSE=1` prints each program, outcome and the host memory
it held. An `api_calls` input has no script form, so run the target on it.

## Minimize

```sh
$T/js_ast -minimize_crash=1 -runs=20000 artifacts/crash-…
$T/js_text -minimize_crash=1 -runs=20000 artifacts/crash-…
$T/js_ast -merge=1 corpus/js_ast-min corpus/js_ast     # a corpus
```

Each `js_ast` statement comes from its own piece of the input, between
`0xFF` bytes, so libFuzzer's minimizer drops whole statements. After
exporting, the script is plain JavaScript to cut by hand.

## Measure coverage

`coverage.sh` replays folders of `.js` files through a `sandbolt-run` built
with `-C instrument-coverage` and prints line and region coverage per crate
and for the largest files. It needs the `llvm-tools` component of the
toolchain that builds it, so rustc, cargo and LLVM agree:

```sh
export RUSTUP_TOOLCHAIN=1.97.1
rustup component add llvm-tools --toolchain 1.97.1
./coverage.sh -o coverage/mjsunit /data/suites/mjsunit
mkdir -p /data/ast-js
SANDBOLT_FUZZ_EXPORT=/data/ast-js $T/js_ast -runs=0 corpus/js_ast
./coverage.sh -o coverage/js_ast /data/ast-js
./coverage.sh diff coverage/js_ast coverage/mjsunit
```

`diff` prints, per crate, the lines only one of the two covers, and the
files where each leads most. Any corpus of plain JavaScript files works,
such as one exported from another fuzzer. Name `js_text` corpus files with
`.js` first.

## What the generator can't express

`js_ast` builds programs from fixed templates over typed variables, so it
reaches only the shapes its templates name. It writes no new syntax of its
own beyond what `eval` text and regexp patterns assemble at run time, and no
modules. Variables are typed by what they were last given, which drifts once
a callback reassigns one, so later calls on it may just throw. It doesn't
model the values a call returns beyond its receiver's kind, and it has no
notion of what an earlier statement did to a variable, such as detaching its
buffer, so it can't aim a later call at that state except by chance.
