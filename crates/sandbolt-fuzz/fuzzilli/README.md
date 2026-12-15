# Fuzzilli

[Fuzzilli](https://github.com/googleprojectzero/fuzzilli) uses coverage to guide JavaScript generation from its intermediate language. It runs each program over REPRL. This protocol lets one engine process run many programs.

`sandbolt-reprl` lets Fuzzilli run programs in Sandbolt. The scripts here add a Sandbolt profile to a pinned version of Fuzzilli and run campaigns with that profile.

| File | What it does |
|---|---|
| `setup.sh DIR` | Installs Swift 6.4.3 and Fuzzilli at commit `f677082` under DIR. Checks every hash, adds the profile, and builds Fuzzilli |
| `run.sh` | Builds `sandbolt-reprl` with coverage and runs a campaign |
| `stop.sh CAMPAIGN` | Stops a campaign started with `run.sh --detach` |
| `triage.sh` | Runs each crash again and prints one line per distinct failure |
| `seeds.py` | Compiles Test262 tests into programs Fuzzilli imports |
| `SandboltProfile.swift` | The profile |
| `fuzzilli.patch` | Registers the profile and moves swift-protobuf to 1.42.1 |
| `Package.resolved` | Pins Fuzzilli's Swift packages by commit |
| `parser/` | Contains the hash-pinned packages for Fuzzilli's JavaScript parser and the installer `fetch.py` |

The scripts require x86-64 Ubuntu 26.04 with curl, git, python3, Rust, and the libraries listed on swift.org for the toolchain. If gpg is installed, `setup.sh` also verifies the toolchain signature. Otherwise it checks only the toolchain's SHA-256.

## A campaign

```sh
crates/sandbolt-fuzz/fuzzilli/setup.sh ~/fuzzilli
crates/sandbolt-fuzz/fuzzilli/run.sh --setup ~/fuzzilli --time 10m --jobs 6 ~/campaigns/first
crates/sandbolt-fuzz/fuzzilli/triage.sh ~/campaigns/first
```

`setup.sh` needs 5.5 GB of space. After the 1.1 GB download, setup takes about 3 minutes on 16 threads. `run.sh` accepts the following options:

| Option | Default | What it sets |
|---|---|---|
| `--time T` | until stopped | How long to fuzz, such as `30s`, `15m`, or `6h` |
| `--jobs N` | 6 | Number of Fuzzilli jobs (one shim process per job) |
| `--setup DIR` | `~/.cache/sandbolt-fuzzilli` | Where `setup.sh` installed Fuzzilli |
| `--shim PATH` | builds one | Path to an existing `sandbolt-reprl` |
| `--gc-stress` | off | Builds the engine with `gc_stress` |
| `--resume` | off | Resumes from the campaign's corpus |
| `--stats-every M` | 1 | Minutes between Fuzzilli's statistics exports |
| `--detach` | off | Starts in the background and returns |
| `-- ARGS` | | More Fuzzilli options, such as `--workerDelay=5` |

Fuzzilli starts workers after a random delay of 1 to 10 minutes. For short trials, pass `-- --workerDelay=5` so all jobs start working right away.

The campaign directory contains the shim (`sandbolt-reprl`), its counts (`reprl-stats`), the Fuzzilli log (`fuzzilli.log`), and a `fuzzilli/` directory with `crashes/`, `corpus/`, and `stats/`.

Fuzzilli writes its log in blocks, so use the JSON files in `fuzzilli/stats/` to monitor a running campaign. By default Fuzzilli exports the execution rate, coverage, and correctness rate across all jobs once per minute.

Each shim process writes one line to `reprl-stats` every 20 runs. On normal exit it writes a final line for any remaining runs. The first six columns count runs by outcome. The column order is normal completion, exception, heap cap, stack budget, deadline, and other engine error. The next six give the time in milliseconds for each outcome in the same order.

Sum the columns for campaign totals. If Fuzzilli kills a shim process, the totals exclude its runs since the last report:

```sh
awk '{ for (i = 1; i <= 12; i++) s[i] += $i } END { for (i = 1; i <= 12; i++) printf "%d ", s[i]; print "" }' ~/campaigns/first/reprl-stats
```

For a long campaign, start with `--detach` and stop with `stop.sh`. Use `--resume` to continue from the saved corpus.

## The target

`sandbolt-reprl --reprl` uses file descriptors 100 to 103 for REPRL. Each program runs in a new engine with the limits below. By default the engine thread has 1 MiB of native stack to match wasm32.

The optimized build enables debug assertions, overflow checks, and LLVM's trace-pc-guard coverage. LLVM instruments about 170,000 edges across the engine, fuzz crate, and shim. The precompiled standard library isn't instrumented.

| Variable | Default | What it sets |
|---|---|---|
| `SANDBOLT_REPRL_HEAP` | 33554432 (32 MiB) | The heap cap |
| `SANDBOLT_REPRL_STACK` | 262144 (256 KiB) | The stack budget |
| `SANDBOLT_REPRL_DEADLINE_MS` | 500 | Time limit per script |
| `SANDBOLT_REPRL_GRACE_MS` | 2000 | Time allowed for the engine to return after the deadline |
| `SANDBOLT_REPRL_CATCHABLE_OOM` | 0 | Set to 1 to let scripts catch out-of-memory errors and continue at the heap cap |
| `SANDBOLT_REPRL_QUIET_REJECTIONS` | 0 | Set to 1 to prevent unhandled rejections from failing a call |
| `SANDBOLT_REPRL_MARGIN_MS` | 1000 | Extra time after the grace period before the shim reports a hang |
| `SANDBOLT_REPRL_THREAD_STACK` | 1048576 (1 MiB) | The engine thread's native stack |
| `SANDBOLT_REPRL_MEMORY` | 4 × heap + 96 MiB | Maximum resident memory for the process |
| `SANDBOLT_REPRL_BACKTRACE` | unset | Set to 1 to print a backtrace after a panic |
| `SANDBOLT_REPRL_STATS` | set by `run.sh` | File for counts and times |

`run.sh` passes these environment variables to the shim. The profile sets Fuzzilli's timeout to deadline + grace + margin + 1.5 s so the shim can detect slow runs before Fuzzilli times out.

If a run violates the engine's guarantees to the host, the shim prints `sandbolt-reprl: CLASS detail` on one line to stderr and aborts. Fuzzilli saves the input as a crash.

| Class | Meaning |
|---|---|
| `PANIC` | A Rust panic and its location. The panic hook stops the shim before the engine can catch the panic and return `EngineError::Internal`. The shim also counts that error as a panic |
| `LATE` | The engine returned after the grace period expired |
| `HANG` | The engine hadn't returned by deadline + grace + margin |
| `MEMORY` | Resident memory exceeded the limit during the run, at peak usage, or after the run |

A native stack overflow kills the process with a signal. If a script ends cleanly with an exception or a limit error, Fuzzilli counts the run as a failure rather than a crash. The status identifies the cause:

| Status | Cause |
|---|---|
| 1 | Exception or unhandled rejection |
| 2 | Heap cap |
| 3 | Stack budget |
| 4 | Deadline |
| 5 | Other engine error |

`fuzzilli('FUZZILLI_CRASH', n)` deliberately triggers a host failure. Fuzzilli's startup tests check that each failure is detected:

| n | Failure | Ends with |
|---|---|---|
| 0 | A Rust panic in a host function | `PANIC` |
| 1 | An abort | SIGABRT |
| 2 | A native stack overflow in Rust | SIGABRT |
| 3 | Host work that returns after the grace period | `LATE` |
| 4 | Host work that never returns | `HANG` |
| 5 | Host memory over the limit | `MEMORY` |

`fuzzilli('FUZZILLI_PRINT', text)` sends a line to Fuzzilli. Pass files instead of `--reprl` to run each file under the same conditions and print the result. `triage.sh` uses this mode.

The tests in `../tests/reprl.rs` run the shim as Fuzzilli would and trigger each check:

```sh
cargo test -p sandbolt-fuzz --test reprl
```

## Triage

```sh
crates/sandbolt-fuzz/fuzzilli/triage.sh ~/campaigns/first
```

`triage.sh` reruns every file in the campaign's `crashes/`, `crashes/duplicates/`, and `timeouts/` directories using the campaign's shim. It groups failures by class and panic location or signal. For each group it runs the smallest file again in `sandbolt-run` under the same limits.

Each output line gives the class, location or signal, file count, smallest file, and `sandbolt-run` result. Files that call `fuzzilli(...)` throw a `ReferenceError` in `sandbolt-run` because it lacks that built-in.

## The profile

The profile adds `print` and `ShadowRealm` to Fuzzilli's model of the global object. It also adds a generator that evaluates code in a new `ShadowRealm`. The model already covers Intl and Temporal.

The profile doesn't disable anything because Fuzzilli runs Wasm generators only with `--wasm`. The model still includes `WebAssembly`. Sandbolt doesn't provide it, so a program that accesses it throws.

## Seeds

Fuzzilli imports programs in its own format. Its compiler uses a Babel-based parser running in Node.js to translate JavaScript into this format.

`setup.sh --compiler` builds `FuzzILTool` and uses `parser/fetch.py` to install the parser packages without npm. `parser/package-lock.json` pins the packages by hash.

`seeds.py` prepends the test harness to each Test262 test before compiling it. The script empties the assertion bodies so failed assertions don't end the program. To build and import a corpus:

```sh
crates/sandbolt-fuzz/fuzzilli/setup.sh --compiler ~/fuzzilli
crates/sandbolt-test262/fetch-test262.sh ~/test262
python3 -I crates/sandbolt-fuzz/fuzzilli/seeds.py --fuzziltool ~/fuzzilli/fuzzilli/.build/release/FuzzILTool \
    --test262 ~/test262 ~/seeds/test262
crates/sandbolt-fuzz/fuzzilli/run.sh --setup ~/fuzzilli --time 6h --jobs 12 ~/campaigns/seeded -- \
    --importCorpus="$HOME/seeds/test262" --corpusImportMode=unminimized --parallelImport
```

`seeds.py` skips module, raw, negative, and agent tests. The compiler takes about 0.6 s per test on one thread and accepts about 82% of the remaining tests.

By default Fuzzilli minimizes each imported program. That took about 10 minutes for 40 programs with one job. Use `unminimized` to keep each program that adds coverage without minimizing it.

## gc_stress

`--gc-stress` enables the engine's `gc_stress` feature. The engine collects garbage at every allocation point to detect uses of values freed by a collection. An empty script takes 3 ms instead of less than 1 ms. Building and parsing a JSON object with 2,000 properties takes 4.1 s instead of 22 ms.

Most programs reach the 500 ms deadline in this mode, so raise `SANDBOLT_REPRL_DEADLINE_MS` for a `gc_stress` campaign.
