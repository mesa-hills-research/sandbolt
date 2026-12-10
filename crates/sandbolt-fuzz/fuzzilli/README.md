# Fuzzilli

[Fuzzilli](https://github.com/googleprojectzero/fuzzilli) generates JavaScript from its own intermediate language, guided by coverage, and runs each program in the engine over REPRL, a protocol that keeps one engine process for many programs. `sandbolt-reprl` makes Sandbolt a Fuzzilli target, and the files here add a Sandbolt profile to a pinned Fuzzilli and run campaigns with it.

| File | What it does |
|---|---|
| `setup.sh DIR` | Installs Swift 6.4.3 and Fuzzilli at commit `f677082` under DIR, checks every hash and the toolchain's signature, adds the profile and builds Fuzzilli |
| `run.sh` | Builds `sandbolt-reprl` with coverage and runs a campaign |
| `stop.sh CAMPAIGN` | Stops a campaign started with `run.sh --detach` |
| `triage.sh` | Runs each crash again and prints one line per distinct failure |
| `seeds.py` | Compiles Test262 tests into programs Fuzzilli imports |
| `SandboltProfile.swift` | The profile |
| `fuzzilli.patch` | Registers the profile and moves swift-protobuf to 1.42.1 |
| `Package.resolved` | Fuzzilli's Swift packages, pinned by commit |
| `parser/` | The packages of Fuzzilli's JavaScript parser, pinned by hash, and `fetch.py`, which installs them |

They need x86-64 Ubuntu 26.04 with curl, git, python3, Rust and the libraries swift.org lists for the toolchain, and gpg to check its signature.

## A campaign

```sh
crates/sandbolt-fuzz/fuzzilli/setup.sh ~/fuzzilli
crates/sandbolt-fuzz/fuzzilli/run.sh --setup ~/fuzzilli --time 10m --jobs 6 ~/campaigns/first
crates/sandbolt-fuzz/fuzzilli/triage.sh ~/campaigns/first
```

`setup.sh` takes about 3 minutes on 16 threads after the 1.1 GB download, and needs 5.5 GB. `run.sh` options:

| Option | Default | What it sets |
|---|---|---|
| `--time T` | until stopped | How long to fuzz, such as `30s`, `15m` or `6h` |
| `--jobs N` | 6 | Fuzzilli jobs, one shim process each |
| `--setup DIR` | `~/.cache/sandbolt-fuzzilli` | Where `setup.sh` installed Fuzzilli |
| `--shim PATH` | builds one | A `sandbolt-reprl` to run instead |
| `--gc-stress` | off | Builds the engine with `gc_stress` |
| `--resume` | off | Goes on from the campaign's corpus |
| `--stats-every M` | 1 | Minutes between Fuzzilli's statistics exports |
| `--detach` | off | Starts in the background and returns |
| `-- ARGS` | | More Fuzzilli options, such as `--workerDelay=5` |

Fuzzilli starts its workers after a random delay of 1 to 10 minutes. A short trial passes `-- --workerDelay=5` so all jobs work from the start.

The campaign folder holds the shim it ran (`sandbolt-reprl`), Fuzzilli's storage (`fuzzilli/`, with `crashes/`, `corpus/` and `stats/`), its log (`fuzzilli.log`) and the shim's counts (`reprl-stats`). Fuzzilli exports its statistics as JSON to `fuzzilli/stats/` every minute, with the execution rate, coverage and correctness rate over all jobs. Its log is written in blocks, so the JSON is the place to watch a running campaign. Each line of `reprl-stats` covers 20 runs of one shim process. Its first six numbers count the runs that completed, threw, hit the heap cap, the stack budget or the deadline, or ended with another engine error, and the next six give the milliseconds those runs took. Summing the columns gives the whole campaign, short of the last runs of each shim process Fuzzilli killed:

```sh
awk '{ for (i = 1; i <= 12; i++) s[i] += $i } END { for (i = 1; i <= 12; i++) printf "%d ", s[i]; print "" }' ~/campaigns/first/reprl-stats
```

A long campaign runs with `--detach` and ends with `stop.sh`, and `--resume` picks it up again from its corpus.

## The target

`sandbolt-reprl --reprl` speaks REPRL on file descriptors 100 to 103. Each program runs in a new engine on a thread with a 1 MiB native stack, the size wasm32 gives, under the limits below. The build is optimized, with debug assertions, overflow checks and LLVM's trace-pc-guard coverage, which instruments about 170,000 edges in the engine, the fuzz crate and the shim. The precompiled standard library isn't.

| Variable | Default | What it sets |
|---|---|---|
| `SANDBOLT_REPRL_HEAP` | 33554432 (32 MiB) | The heap cap |
| `SANDBOLT_REPRL_STACK` | 262144 (256 KiB) | The stack budget |
| `SANDBOLT_REPRL_DEADLINE_MS` | 500 | The deadline the engine gets for each script |
| `SANDBOLT_REPRL_GRACE_MS` | 2000 | How long past the deadline the engine has to return |
| `SANDBOLT_REPRL_CATCHABLE_OOM` | 0 | Set to 1 to let scripts catch the out-of-memory error and go on at the heap cap |
| `SANDBOLT_REPRL_QUIET_REJECTIONS` | 0 | Set to 1 to end a call without error when a rejection found no handler |
| `SANDBOLT_REPRL_MARGIN_MS` | 1000 | How much longer before a run counts as hung |
| `SANDBOLT_REPRL_THREAD_STACK` | 1048576 (1 MiB) | The engine thread's native stack |
| `SANDBOLT_REPRL_MEMORY` | 4 × heap + 96 MiB | The most resident memory the process may hold |
| `SANDBOLT_REPRL_BACKTRACE` | unset | Set to 1 to print a backtrace after a panic |
| `SANDBOLT_REPRL_STATS` | set by `run.sh` | A file that gets a line of counts and times per 20 runs |

Variables set for `run.sh` reach the shim, and the profile sets Fuzzilli's own timeout to deadline + grace + margin + 1.5 s, so every slow run reaches the shim's checks first.

A run that breaks the engine's promise to its host prints one line on stderr, `sandbolt-reprl: CLASS detail`, and aborts, so Fuzzilli keeps it as a crash.

| Class | Meaning |
|---|---|
| `PANIC` | A Rust panic, with its location. The hook stops the shim at the panic itself, before the engine's own catch makes it `EngineError::Internal`, which the shim counts the same way |
| `LATE` | The engine returned later than the grace after its deadline |
| `HANG` | It hadn't returned by deadline + grace + margin |
| `MEMORY` | Resident memory went over the limit during a run, at its peak, or stayed over it after the run |

A native stack overflow kills the process with a signal. A thrown exception or a limit that ended the script cleanly is an ordinary run, which ends with a status of 1 for an exception or a rejection no handler took, 2 for the heap cap, 3 for the stack budget, 4 for the deadline and 5 for another engine error, so Fuzzilli counts it as a failed run rather than a crash.

`fuzzilli('FUZZILLI_CRASH', n)` breaks the host on purpose, and Fuzzilli's startup tests check that each failure is caught:

| n | Failure | Ends with |
|---|---|---|
| 0 | A Rust panic in a host function | `PANIC` |
| 1 | An abort | SIGABRT |
| 2 | A native stack overflow in Rust | SIGABRT |
| 3 | Host work that returns after the grace | `LATE` |
| 4 | Host work that never returns | `HANG` |
| 5 | Host memory over the limit | `MEMORY` |

`fuzzilli('FUZZILLI_PRINT', text)` sends a line to Fuzzilli. Given files instead of `--reprl`, the shim runs each one the same way and says how it ended, which is how `triage.sh` uses it. The tests in `../tests/reprl.rs` run the shim as Fuzzilli would and set off each check:

```sh
cargo test -p sandbolt-fuzz --test reprl
```

## Triage

```sh
crates/sandbolt-fuzz/fuzzilli/triage.sh ~/campaigns/first
```

It runs every file in the campaign's `crashes/`, `crashes/duplicates/` and `timeouts/` in the campaign's own shim, groups them by class and panic location (or signal), and runs the smallest file of each group again in `sandbolt-run` under the same limits. Each line gives the class, the location or signal, the number of files, the smallest file and how `sandbolt-run` ended on it. A file that calls `fuzzilli(...)` throws a `ReferenceError` in `sandbolt-run`, which has no such builtin.

## The profile

The profile turns off nothing, since Fuzzilli's Wasm generators only run with `--wasm`. It adds `print` and `ShadowRealm` to Fuzzilli's model of the global object, with a generator that evaluates code in a new `ShadowRealm`. Fuzzilli's model already covers Intl and Temporal. Sandbolt has no `WebAssembly`, which Fuzzilli's model still names, so a program that touches it throws.

## Seeds

Fuzzilli imports a corpus of its own programs, and its compiler turns JavaScript into them with a babel-based parser that runs in node. `setup.sh --compiler` installs the parser's packages, pinned with their hashes in `parser/package-lock.json`, through `parser/fetch.py` (npm isn't needed), and builds `FuzzILTool`. `seeds.py` then prepends each Test262 test's harness, with assertions emptied so a failed one doesn't end the program, and compiles the tests:

```sh
crates/sandbolt-fuzz/fuzzilli/setup.sh --compiler ~/fuzzilli
crates/sandbolt-test262/fetch-test262.sh ~/test262
python3 -I crates/sandbolt-fuzz/fuzzilli/seeds.py --fuzziltool ~/fuzzilli/fuzzilli/.build/release/FuzzILTool \
    --test262 ~/test262 ~/seeds/test262
crates/sandbolt-fuzz/fuzzilli/run.sh --setup ~/fuzzilli --time 6h --jobs 12 ~/campaigns/seeded -- \
    --importCorpus="$HOME/seeds/test262" --corpusImportMode=unminimized --parallelImport
```

Modules, raw, negative and agent tests are left out. The compiler takes about 0.6 s a test on one thread and accepts about 82% of the rest. Imported with Fuzzilli's default mode, each program is minimized, which took about 10 minutes for 40 programs on one job, so `unminimized` keeps every program that adds coverage as it is.

## gc_stress

`--gc-stress` builds the engine with its `gc_stress` feature, which collects garbage at every allocation point to find values a collection frees while something still uses them. An empty script takes 3 ms instead of under 1 ms, and building and parsing a 2,000-property JSON object takes 4.1 s instead of 22 ms. Most programs then reach a 500 ms deadline, so a gc_stress campaign raises `SANDBOLT_REPRL_DEADLINE_MS`.
