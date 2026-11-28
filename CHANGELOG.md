# Changelog

## Unreleased

### Internationalization

- `sandbolt` enables `intl` by default. Set `default-features = false` in small builds such as Arko's code mode sandbox. Then add individual `intl-*` features for the services you need.

### Modules

- `import defer` and `import.defer()` link the module graph and run its asynchronous dependencies. Synchronous modules wait until the deferred namespace is inspected.
- `import source` and `import.source()` load a module's source object without evaluating it.

### Embedding

- Call `JsEngine::run_jobs` to deliver `Atomics.waitAsync` notifications and timeouts. It returns without waiting. Keep polling while `Runtime::has_pending_async_waits` is true if your program needs those results.
- `ShadowRealm.prototype.importValue` uses the engine's module loader with `<ShadowRealm>` as the referrer.
- A module loader can return `ResolvedModule::SourceObject` to supply a source-only module. Embedders can expose `%AbstractModuleSource%` on a host object with `ExecCtx::define_abstract_module_source`.
- `Runtime::set_native_dispatch` takes at most 4,096 functions, for `NativeFnId`s `0x0000` to `0x0FFF` (`realm::HOST_NATIVE_LIMIT`), and panics on a longer table. The ids above belong to the built-ins. Before, an id from `0x2000` up reached the embedder's table.
- `JsEngine` is `Send`, so a host can move an engine to another thread between calls. It isn't `Sync`. The interrupt handler, the `__host` bridge, the print callback and the module loader must be `Send` as well, which breaks callbacks that capture `Rc`, `Cell` or `RefCell`. `Arc`, `Mutex` and atomics take their place.
- Engines on different threads may share one `HeapLedger` and its cap.
- Another thread can stop a running script through an `InterruptHandle` from `JsEngine::interrupt_handle`. A request stands until `JsEngine::clear_interrupt`, so it also stops the jobs a script left. Clearing disarms the handles made before it, so a watchdog left over from one task can't stop the next.
- Once the interrupt handler or a handle stops a script, the stop holds until the next call into the engine, so host code that swallows `Interrupted` can't resume the script.
- A panic in the interrupt handler, the `__host` bridge, the print callback or the module loader no longer unwinds through the VM. The script stops without running `catch` or `finally`, and the panic resumes in the host once the engine has unwound its frames, so the engine stays usable.
- Each engine draws `Math.random` from a stream of its own, so engines on one thread no longer share one.
- The host can define functions as Rust closures with `ExecCtx::new_function` and `ExecCtx::new_constructor`. A closure gets `this`, the arguments and `new.target` in a `host::HostCall`, can call back into JS, and can reach itself again through JS. A panic in it stops the script and resumes in the host, and a stop requested while it ran takes effect as it returns. The closure's memory counts toward the heap cap, and the engine drops the closure when the function dies.
- `JsEngine::scope` runs host code in the default realm as an entry point, and `ExecCtx::define` and `ExecCtx::define_global` define properties as built-in methods are defined.
- Host objects carry Rust data, a `host::HostData`, made with `ExecCtx::new_host_object`, `ExecCtx::new_instance` in a host constructor, or `ExecCtx::new_function_with_data`, and read with `ExecCtx::host_data` and `ExecCtx::host_data_mut`. The collector traces the JS values the data holds, kept as `host::Stored`, which `ExecCtx::load` checks and refuses with a TypeError once the value has died or when it belongs to another engine. The data's `Drop` is the finalizer, run once in the collection that finds the object dead or when the engine drops. A panic in a finalizer or in `trace` stops the running script and resumes in the host.
- `ExecCtx::charge_bytes` charges memory the host owns against the heap's cap, as a `ledger::HeapCharge` that lasts until it drops.
- `JsEngine::set_state` gives the engine host state of any `HostData` type, one value per type, which host functions reach with `ExecCtx::state` and `ExecCtx::state_mut`. The collector traces it at every collection, and it drops with the engine.

## 0.1.1 (2026-11-25)

### Speed

The times below come from release builds on an AMD EPYC 9R45 cloud machine, each measured beside 0.1.0 and C QuickJS-ng v0.17.0 on the same machine.

- `let` and `const` in functions run on the fast path, and the compiler drops the checks for use before initialization where it proves them unneeded. A 10-million-step `let` loop in a function went from 1,716 ms to 109 ms. QuickJS-ng takes 161 ms.
- Top-level `let` and `const`, and updates of globals such as `x += 1`, stay on the fast path too. The top-level `let` loop went from 3,916 ms to 197 ms. A top-level `var` loop is still slower than QuickJS-ng, 347 ms against 140 ms.
- An interrupt handler is called about once every 1,000 backward jumps or calls, as QuickJS-ng does, instead of on every one. A handler that reads the clock no longer slows loops, and a stop still ended every test's loop within 0.1 ms in a release build. `for...of` over arrays and the inline built-ins keep their fast paths while a handler is set.
- `JSON.stringify` and `JSON.parse` keep Latin-1 text at one byte a character. A round trip of 100,000 objects went from 188 ms to about 65 ms. QuickJS-ng takes 62 to 78 ms.
- The compiler looks up built-in names by hash and verifies each function once, which halves the time to compile a short script.

### Error messages

- Errors name what went wrong as QuickJS-ng's do, such as "undeclared is not defined", the property that isn't a function and the position of bad JSON. Of 127 common mistakes, 95 now read as in QuickJS-ng, up from 24. A TypeScript annotation reads "Unexpected token ':'".

## 0.1.0 (2026-11-25)

Initial release of Sandbolt, a pure-Rust port of QuickJS-ng v0.17.0 with `#![deny(unsafe_code)]` and no external dependencies. Publishes `sandbolt`, `sandbolt-runtime` and the seven internal compiler, bytecode, syntax, regexp, BigInt, number-formatting and Unicode crates.
