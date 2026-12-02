# Changelog

## Unreleased

### Speed

- A loop that calls nothing and works on numbers, locals, arguments and array elements runs as instructions that name their operands in the frame, one dispatch per operation. On fixed inputs this halves the interpreter's dispatches on the V8 suite's Crypto and NavierStokes. Build `sandbolt-runtime` without its default `slot-tier` feature to leave it out.

### Internationalization

- `sandbolt` enables `intl` by default. Set `default-features = false` in small sandbox builds. Then add individual `intl-*` features for the services you need.
- `Intl.DisplayNames`, `Intl.ListFormat` and `Intl.Segmenter` use the region's likely script when the tag omits it. For example, `zh-TW` uses Traditional Chinese.

### Modules

- `import defer` and `import.defer()` link the module graph and run its asynchronous dependencies. Synchronous modules wait until the deferred namespace is inspected.
- `import source` and `import.source()` load a module's source object without evaluating it.

### Conformance

- A regular expression with a group name rejects `\k` in a character class too, as Annex B requires, so `/[\k](?<a>)/` throws a SyntaxError.
- `Date.parse` reads the formats outside the standard one as V8 does in two more ways. A comment in parentheses that isn't closed runs to the end of the text. Whole minutes or seconds must be followed by a space, a zone letter `Z` or an offset sign, so strings such as `"Dec 25 1995 1:30PM"` and `"1:30GMT"`, which used to parse, now give `NaN`, as in Node.

### Embedding

- **Breaking:** Import `JsEngine`, `EvalOptions`, `EngineLimits` and the rest of the embedding API from `sandbolt`, not from `sandbolt::api` or the runtime modules. Pass options with builders such as `EvalOptions::default().with_filename("script.js").with_strict(true)` rather than struct literals.
- **Breaking:** `JsEngine::scope` now passes a `Scope`. Use its constructors and readers with `Handle` instead of constructing or reading a raw `Value`. Use `define_method` instead of `ExecCtx::define`, and `eval_with` to read an evaluation result before the scope closes. Runtime access, custom native dispatch tables, a ledger shared by engines, and direct execution of compiler images are not part of the facade. Test and diagnostic tools can use `sandbolt-runtime` with the `internal` feature; its interfaces can change without notice.
- **Breaking:** Implement `ModuleLoader::resolve(&self, ModuleRequest<'_>)` and register the loader in an `Arc`. Read the referrer, specifier and module type from the request. A loader must be `Send + Sync` and may be shared by engines. `ResolvedModule` is non-exhaustive; return `SourceObject` for a source-only module. `ShadowRealm.prototype.importValue` uses the loader with `<ShadowRealm>` as the referrer.
- `install_host_bridge`, `set_print_callback` and `call_global` still work for hosts that exchange strings with a sandbox. Install ordinary Rust functions with `Scope::new_function` and `define_global`. The opt-in `print` and `__host` adapters are themselves host functions; `__host` still checks for a stop as soon as the Rust callback returns.
- Use `Scope::new_host_object`, `new_function_with_data` or `new_instance` to attach Rust data (`HostData`), and `host_data` and `host_data_mut` to read or change it. Trace JavaScript edges as `Stored` values inside that data; a dead or foreign edge cannot be loaded. A `Persistent` instead keeps a value rooted until it is dropped. Its release takes effect at the next collection, even if dropped on another thread. `Scope::charge_bytes` counts host-owned memory against the heap cap until the returned `HeapCharge` drops. `JsEngine::set_state` keeps one traced host state per Rust type for callbacks to share.
- An engine can move between threads, but it is not `Sync`. A thread can stop it via `InterruptHandle` until `JsEngine::clear_interrupt` disarms older handles. A stop cannot be swallowed by JavaScript or a host callback. A panic in a host callback or finalizer stops the script and resumes in Rust after engine cleanup.
- Call `JsEngine::run_jobs` to deliver `Atomics.waitAsync` notifications and timeouts. It returns without waiting. Keep polling while `JsEngine::has_pending_async_waits` is true if your program needs those results.

### Host API

- `Scope::to_js` and `Scope::from_js` convert between Rust and JavaScript values through the `IntoJs` and `FromJs` traits, which cover `bool`, numbers, strings, `Option`, `()`, `Vec` and `Handle`, and which hosts can implement for their own types. Reading is strict, so a number never reads as a string, and an integer must be exact and in range. `Scope::arg` reads a host function's argument the same way, and `Scope::type_of` gives a value's `ValueType`.
- `Scope::get`, `set`, `has`, `has_own`, `delete`, `define_property`, `own_property_descriptor`, `own_keys` and `keys` work with properties from Rust, with a string, an index or a handle as the key. They check the receiver as JavaScript does, and a failed `set`, `delete` or `define_property` throws a TypeError, as in strict-mode code. `Scope::construct` calls a constructor with `new`, and `Scope::throw_range_error` throws a RangeError.
- `Scope::new_array`, `new_array_from` and `is_array` make and test arrays. `Scope::new_array_buffer` copies bytes into an `ArrayBuffer`, and `new_typed_array` and `new_typed_array_from` make typed arrays. `array_buffer_bytes`, `view_bytes` and their `_mut` forms borrow a buffer's or a view's bytes for as long as no JavaScript runs, and `typed_array_to_vec` copies a typed array's elements. Everything these make counts toward the heap cap.
- `Scope::new_promise` makes a promise and a `PromiseResolver`. Settle it in a scope with `Scope::resolve` or `Scope::reject`, or from any thread without the engine with `PromiseResolver::resolve`, `reject`, `resolve_with` and `reject_with`, which take effect at the next `JsEngine::run_jobs`. `Scope::promise_state` reads a promise, and `Scope::new_error` makes an `Error` without throwing it.
- `JsEngine::await_promise` returns a future that drives the engine until a promise settles and then reads its value, on any executor and with no async runtime. A resolver settling from another thread wakes it, and so does `InterruptHandle::interrupt`. A promise that nothing can settle any more ends it with `EngineError::Failed`.
- A module loader can return `ResolvedModule::Synthetic` with a `SyntheticModule`, whose closure makes the module's exports from Rust values in each engine that imports it. `ModuleLoader::import_meta`, a defaulted method, adds properties to a module's `import.meta`.
- `CompiledScript::compile` compiles a script or module once, without an engine, and `JsEngine::execute` and `execute_with` run it in any number of engines on any threads. Each engine loads it into its own heap.
- `JsEngine::set_time_zone` overrides the default zone for Date and Temporal.Now with an IANA identifier or fixed offset, and `clear_time_zone` restores it. An invalid or unavailable zone leaves the current choice in place. `JsEngine::set_clock` sets the clock that `Date`, the default date of `Intl.DateTimeFormat` and `Temporal.Now` read, and `JsEngine::set_random_source` the bits `Math.random` draws from, so a host can fix both and make runs repeat. Without one, each engine draws from its own `Math.random` stream.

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
