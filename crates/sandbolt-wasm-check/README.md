# sandbolt-wasm-check

Runs Sandbolt on wasm32-unknown-unknown under node, the way a page or a node script embeds it without wasm-bindgen. The host supplies the clock through two imports, `host.wall_ms` and `host.monotonic_ms`, and `check.mjs` runs scripts that read Date, Temporal, `performance`, `Atomics` timeouts, `Math.random` and, with Intl, `Intl.DateTimeFormat`. It also checks where an engine's hash seed comes from without the system's randomness.

Build it for the target with Intl and without, and run the checks after each build:

```sh
rustup target add wasm32-unknown-unknown
cargo build -p sandbolt-wasm-check --target wasm32-unknown-unknown
node crates/sandbolt-wasm-check/check.mjs target/wasm32-unknown-unknown/debug/sandbolt_wasm_check.wasm
cargo build -p sandbolt-wasm-check --target wasm32-unknown-unknown --no-default-features
node crates/sandbolt-wasm-check/check.mjs target/wasm32-unknown-unknown/debug/sandbolt_wasm_check.wasm
```

Add `--release` to both builds and the paths for the optimized build, which also checks nesting to the depth limit.

## Stack

There is no helper-thread fallback here, so callbacks from built-ins into script, and the parsing of deeply nested source, run on the caller's stack only. Two stacks hold them: the module's own, 1 MiB at the start of linear memory by default, and the stack of the JavaScript engine running the module, which wasm frames also use (984 KB in node). `EngineBuilder::native_stack_limit` keeps both in bounds, at 768 KiB by default and 576 KiB with debug assertions on. These are the deepest of the checks' cases, measured with node 24 and Rust 1.97.1:

| Build | Case | Module stack | node stack |
|---|---|---|---|
| Unoptimized | `Array.prototype.map` recursion | 598 KiB | 801 KB |
| Optimized | `eval` of 5,000 nested parentheses, 63 callbacks down | 771 KiB | 511 KB |

In an `eval`, the optimized build accepts as deep a nesting as native builds for most forms, such as 509 nested parentheses or 512 blocks. Object literals stop at 499 levels, template substitutions at 449 and computed object keys at 347, where native builds take 509. The unoptimized build stops between 25 levels (computed keys) and 104 (a chain of property reads). Past these depths a script gets a RangeError. Sums, `&&` and `||` chains and `else if` chains don't nest, so no build limits their length.

The [wasm workflow](../../.github/workflows/wasm.yml) runs the same commands on every push to main and every pull request. The crate isn't a default workspace member, and it's empty on other targets. It isn't published, and its exports and imports are the only unsafe code in the repository, since crossing the wasm boundary takes `no_mangle` and an `extern` block. No published crate uses unsafe code.
