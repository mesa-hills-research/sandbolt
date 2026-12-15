# sandbolt-wasm-check

Runs Sandbolt on wasm32-unknown-unknown under Node.js. It embeds the engine without wasm-bindgen in the same way a web page or Node.js script would. The host supplies the clock through the `host.wall_ms` and `host.monotonic_ms` imports.

`check.mjs` runs scripts that use Date, Temporal, `performance`, `Atomics` timeouts, and `Math.random`. With Intl enabled, the scripts also use `Intl.DateTimeFormat`. The checks cover how the engine gets its hash seed when the system provides no randomness.

Build with and without Intl and run the checks after each build:

```sh
rustup target add wasm32-unknown-unknown
cargo build -p sandbolt-wasm-check --target wasm32-unknown-unknown
node crates/sandbolt-wasm-check/check.mjs target/wasm32-unknown-unknown/debug/sandbolt_wasm_check.wasm
cargo build -p sandbolt-wasm-check --target wasm32-unknown-unknown --no-default-features
node crates/sandbolt-wasm-check/check.mjs target/wasm32-unknown-unknown/debug/sandbolt_wasm_check.wasm
```

For optimized builds, add `--release` to both build commands and replace `debug` with `release` in both paths. These builds also test nesting up to the depth limit.

## Stack

Without a helper thread, callbacks from built-ins into JavaScript and the parsing of deeply nested source run entirely on the calling thread. They use the caller's stack space in two places:

- The module's own stack occupies 1 MiB at the start of linear memory by default.
- Wasm frames also use the stack of the JavaScript engine running the module (984 KB in Node.js).

`EngineBuilder::native_stack_limit` keeps both stacks in bounds. It defaults to 768 KiB (576 KiB with debug assertions enabled). The deepest test cases used the following amounts of stack with Node.js 24 and Rust 1.97.1:

| Build | Case | Module stack | Node.js stack |
|---|---|---|---|
| Unoptimized | `Array.prototype.map` recursion | 598 KiB | 801 KB |
| Optimized | `eval` of 5,000 nested parentheses, 63 callbacks down | 771 KiB | 511 KB |

For most forms of nesting in `eval`, optimized wasm builds match native builds. Both accept 509 nested parentheses or 512 blocks. The optimized wasm build allows 499 levels of object literals, 449 of template substitutions, and 347 of computed object keys. Native builds allow 509 levels of each.

In unoptimized wasm builds the limits range from 25 levels for computed keys to 104 for a chain of property reads. Scripts that exceed the nesting limit get a RangeError. Sums, chains of `&&` or `||`, and `else if` chains don't nest, so no build limits their length.

The [wasm workflow](../../.github/workflows/wasm.yml) runs the same commands on every push to main and every pull request. This crate is empty on other targets and isn't a default workspace member.

The crate is unpublished. Its imports and exports are the only unsafe code outside the fuzzing tools because crossing the wasm boundary requires `no_mangle` and an `extern` block. All published crates deny unsafe code.
