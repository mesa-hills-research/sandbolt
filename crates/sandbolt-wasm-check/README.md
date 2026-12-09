# sandbolt-wasm-check

Runs Sandbolt on wasm32-unknown-unknown under node, the way a page or a node script embeds it without wasm-bindgen. The host supplies the clock through two imports, `host.wall_ms` and `host.monotonic_ms`, and `check.mjs` runs scripts that read Date, Temporal, `performance`, `Atomics` timeouts, `Math.random` and, with Intl, `Intl.DateTimeFormat`.

Build it for the target with Intl and without, and run the checks after each build:

```sh
rustup target add wasm32-unknown-unknown
cargo build -p sandbolt-wasm-check --target wasm32-unknown-unknown
node crates/sandbolt-wasm-check/check.mjs target/wasm32-unknown-unknown/debug/sandbolt_wasm_check.wasm
cargo build -p sandbolt-wasm-check --target wasm32-unknown-unknown --no-default-features
node crates/sandbolt-wasm-check/check.mjs target/wasm32-unknown-unknown/debug/sandbolt_wasm_check.wasm
```

The [wasm workflow](../../.github/workflows/wasm.yml) runs the same commands on every push to main and every pull request. The crate isn't a default workspace member, and it's empty on other targets. It isn't published, and its exports and imports are the only unsafe code in the repository, since crossing the wasm boundary takes `no_mangle` and an `extern` block. No published crate uses unsafe code.
