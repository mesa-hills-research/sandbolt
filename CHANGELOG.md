# Changelog

## Unreleased

### Host API

- `JsEngine` is now `Engine`. Start one with `Engine::new()`, or with `Engine::builder()` and its `heap_limit`, `stack_limit`, `clock`, `random_seed` or `random`, `time_zone` and `locale`, then `build()`. `EngineLimits` is gone. `build()` reports a bad time zone or locale as `EngineError::Failed`.
- `Clock` is a trait with `system_time` for dates and `monotonic` for `performance.now` and the timeouts of `Atomics.wait` and `Atomics.waitAsync`, which used to read the system's time whatever the clock. Give one to `EngineBuilder::clock`, which the engine reads from the start, or to `Engine::set_clock` later. When the clock changes, the engine's own time goes on from the last time it read, and it never goes back. `SystemClock` reads the system's clocks and is the default, so `set_clock(None)` becomes `set_clock(SystemClock)`. `FixedClock` stands still at one instant.
- `EngineBuilder::random_seed` makes `Math.random` repeat from a seed, and `EngineBuilder::random` takes the host's generator. `Engine::set_random_seed` and `Engine::set_random` change them later, for example to reseed a reused engine before each run. They replace `set_random_source` and `RandomSource`.
- `heap_bytes()` is now `heap_used()`, beside `heap_limit()`.
- `Engine::run` runs a script, `eval::<T>` reads its result as a Rust type, and `eval_with` lends a scope to read it. Each takes source text, a `Source` or a compiled `Script`. `Source::new(text).name("rules.js").strict(true)` replaces `EvalOptions`. `CompiledScript` is now `Script`, and `run(&script)` and `eval_with(&script, read)` replace `execute` and `execute_with`. `eval_to_string` takes the source alone.
- `Engine::call::<R>("area", (3, 4.5))` calls a global function with Rust arguments and reads its result, in place of `call_global`. `Scope::call` reads any `FromJs` type and takes its arguments as a tuple, `()` or a slice of handles, and `()` as the receiver stands for `undefined`. `Scope::construct` takes its arguments the same way. Name the result type where nothing else does, as in `scope.call::<()>(f, this, (x,))`.
- `Engine::define_function("add", |a: f64, b: f64| a + b)` and `Scope::new_function(name, closure)` make a JavaScript function from a closure of plain Rust values, with `length` taken from its arguments. Each argument converts with `FromJs`, and the result with `IntoJs`, or the closure returns a `Result` whose `Err` throws an `Error` with its `Display` text. A closure whose types can't convert fails to compile with a message that lists what may be used. The closure form that takes a scope and the call is now `new_raw_function`, and `new_function_with_data` is `new_raw_function_with_data`. `Scope::throw_error` throws a plain `Error`.
- The string bridge is gone. `install_host_bridge` and its `__host` global, `set_print_callback` and its `print` global, and the `HostCallback` and `PrintCallback` aliases give way to `define_function`, `call` and the builder's console. `set_interrupt_handler` takes a closure in place of an `InterruptHandler`, and `clear_interrupt_handler` removes it. The handler is polled as code runs, so a host function that wants its script to stop at once as it returns calls `InterruptHandle::interrupt`.
- `EngineBuilder::console(|level, line| ..)` gives scripts a `console` whose `log`, `info`, `warn`, `error` and `debug` send a line to the host. A line is the arguments converted as `String(value)` converts them, so a symbol shows its description, and joined by spaces. `ConsoleLevel` names the method. Without a sink, scripts have no `console`.
- `Scope::catch(result)` hands back the value a throw left as `Err(thrown)`, in place of `take_exception`, and a stop stays an error. `Scope::load` takes a `Persistent`, a reference to one, or a `Stored`, in place of `load_persistent`. `Scope::define_global` and `define_method` take any `IntoJs` value, as `set` does, so `scope.define_global("limit", 42)` works.
- `HostData::class` describes a type once with a `ClassBuilder`: its name, a constructor, methods that borrow the object's data as `&mut T` or `&T`, and accessors. A realm builds the prototype the first time it meets the type, and every object of the type shares it. `Scope::new_host_object(data)` gives an object that prototype, where `new_host_object(None, data)` gave a null one, `new_host_object_with_prototype` takes an object or `null` instead, and `Scope::class::<T>()` gives the constructor for `new` and `instanceof`.
- `HeapChargeError` is `#[non_exhaustive]`, like the other public error types and enums.
- `EngineError` and `Frame` are `#[non_exhaustive]`. `EngineError::Thrown` holds an `Exception` with the error's `name`, `message` and `frames`, and displays as `TypeError: bad input`. Match `EngineError::Thrown(exception)` and read `exception.name` and `exception.message` where you read the combined `message` before.
- An uncaught stack overflow returns `EngineError::StackOverflow` rather than a `Thrown` RangeError, so a host can tell the limit from an error a script threw. `EngineError::DeadlineExceeded` is new too. Each limit's variant, `OutOfMemory`, `StackOverflow`, `DeadlineExceeded` and `Interrupted`, carries the frames where the script stopped, at most ten whatever `Error.stackTraceLimit` says, and none where no script ran. Match them as `EngineError::OutOfMemory { .. }`.
- `Engine::set_deadline` stops calls once a time has passed on the engine's clock, with no watchdog thread, and the call returns `EngineError::DeadlineExceeded`. The deadline stands for later calls until `set_deadline` or `clear_deadline`.
- `Engine::out_of_memory_count` counts the times the engine ran out of memory, at the heap cap or in the system allocator, whether a script caught the error or not. Throwing the same error again doesn't count. Compare it before and after a call to learn whether the call ran out of memory.
- `Engine::eval_module(name, source)` runs a module, and `eval_module_with` lends a scope with the namespace object that holds its exports, so a host reads exports directly. Both return once the module's top-level await has finished. They replace `EvalOptions::with_module`. `Module::compile(name, source)` compiles a module once for any number of engines, as `Script::compile` compiles a script, and the name it compiles with is its identity in each engine. The source may be a `Source`, whose budget and Annex B setting apply, while `name` alone names the module. `run`, `eval::<T>` and `eval_with` take a `&Module` as they take a `&Script`, and read the namespace object that holds its exports.
- Compiling without an engine, with `Script::compile` or `Module::compile`, counts the source and what the compiler makes of it against a budget of 64 MiB, a default engine's heap, and fails with `EngineError::OutOfMemory` past it, before copying source that is already too long. `Source::max_bytes` sets the budget of a script or a module. No deadline or interrupt can stop such a compile, so a host compiling untrusted source bounds its size.
- A `ModuleLoader` names a module with `resolve(specifier, referrer)`, which returns the specifier unless overridden, and supplies it with `load(name, module_type)`, which the engine calls once per name and `type` attribute. `load` returns a `ModuleSource` made by `js`, `json`, `text`, `bytes`, `host` for exports made from Rust values, or `source_object` for a module with only a source phase. These replace `ResolvedModule`, `SyntheticModule` and `ModuleRequest`, and a closure from a name to a `ModuleSource` is a loader too. Give the loader to `EngineBuilder::module_loader`, or to `Engine::set_module_loader`, which now takes any `ModuleLoader` and keeps the modules the engine holds. An import with a `type` attribute throws a TypeError unless the loader supplies that type, so such an import never runs code.
- `Engine::await_promise::<T>(promise)` reads a promise's value as `T`, and `PromiseFuture::wait` blocks the thread until it settles, so a host needs no executor. The future still works with `.await` on any executor. `await_promise_with(promise, read)` lends a scope, as `await_promise(promise, read)` did, and `PromiseFuture` takes the value's type as its first parameter. `PromiseState` is `#[non_exhaustive]`.
- A panic inside the engine, which is a bug in Sandbolt, no longer unwinds into the host. The call returns the new `EngineError::Internal` with the panic's message, and the engine refuses every later call with the same error, its setters change nothing, and it can still be dropped. A `Scope` method that runs into such a panic returns the interrupted error to the host code that called it. On such an engine `set_time_zone` and `set_locale` return the new `TimeZoneError::Internal` and `LocaleError::Internal`, and `interrupt_handle` gives a handle tied to nothing. A panic in the host's own code, such as a host function, a conversion of its own type, the clock, a module loader or the `Drop` of a host value, still resumes in the host with its own payload, and the engine stays usable. See [Panics](docs/embedding.md#panics).
- `EngineBuilder::native_stack_limit` caps the native stack the engine's own recursion may use below the host's call: built-ins calling back into script, and the parsing and compiling of nested source. It is 768 KiB unless set, and 576 KiB on wasm with debug assertions on. See [Native stack](docs/embedding.md#native-stack).

### WebAssembly

- Sandbolt runs on wasm32-unknown-unknown, where `JsEngine::new` used to trap. Give the engine the host's clock with `EngineBuilder::clock`. See [WebAssembly](docs/embedding.md#webassembly) for what else differs there.

### Behaviour changes

- Each call into the engine ends by running the jobs it left, such as promise reactions, as a browser runs microtasks when a task ends. `EngineBuilder::auto_jobs(false)` leaves them to `run_jobs`, as before. `run_jobs` still delivers settlements that resolvers made on other threads and `Atomics.waitAsync` results between calls. A Rust reader of a call's result sees what the jobs left, and jobs the reader queues run before the call returns. `Engine::collect_garbage` returns a `Result`, since the finalization callbacks it queues run before it returns.
- The first rejected promise that nothing handled when the jobs run dry fails the call that ran them as `EngineError::Thrown`, and later ones in the same call are dropped. A rejection the host reads from a promise it awaits counts as handled. `EngineBuilder::report_unhandled_rejections(false)` lets such rejections pass, for a host that tracks them itself.
- Running out of memory ends the call with `EngineError::OutOfMemory`, as an interrupt ends it, so a script can no longer catch the error and carry on. `EngineBuilder::catchable_out_of_memory(true)` keeps the catchable `InternalError: out of memory`.
- `Atomics.notify` wakes an `Atomics.waitAsync` whose timeout has passed until its engine next runs jobs, since the timeout's job hasn't run yet. Each engine judges its own timeouts, as engines sharing a buffer may read different clocks.
- A thrown value that isn't an `Error` carries the innermost 64 frames in `Exception::frames`, where it carried every frame. An `Error` still carries as many as `Error.stackTraceLimit` keeps.
- File and function names in a `Frame` are cut to 1024 UTF-16 units.
- A string is no longer than the heap cap could hold flat, at a byte per Latin-1 unit and two per UTF-16 unit, or 1,073,741,823 units if that is less. Past it, `+`, `concat`, `repeat`, padding and joins throw the RangeError for string length. Doubling a string used to make one far longer than the heap, such as 2^29 units from 30 shared pieces.
- A `RegExp` literal is checked for syntax when its source is parsed, and its sets are built when the code loads. A pattern that only an engine limit refuses, such as more than 255 nested counted repeats or 65,535 ranges in a class, reports its SyntaxError then.
- A negated class with the `v` flag is refused when its syntax may hold strings, as the specification says, so `/[^[\p{RGI_Emoji}--\p{RGI_Emoji}]]/v` is a SyntaxError.
- `Atomics.waitAsync` results arrive in the order notifies woke them, where they came in the order the waits were made.
- Text stored into a `BigInt64Array` or `BigUint64Array` is parsed as `BigInt(text)` parses it, and invalid text reports the same errors.

### Fixes

- A throw that host code dropped without catching no longer leaves its stack frames for the next throw. A host function or scope that dropped one and later threw a plain value reported the dropped throw's frames.
- Evaluating a module under a name the engine already holds returns `EngineError::Failed` and runs nothing, and imports of the name keep giving the first module. It used to return success with the first module in place, so a second unnamed module, changed source or a fix for a module that threw never ran. A module that fails to parse or link leaves its name free, and the modules that attempt loaded are dropped with it, so the loader supplies them again.
- The loader supplies each module once per engine. It used to be asked for a module's source again for every module that imported it.
- An async function that throws, a throw inside a `.then` callback and `Promise.reject` with no handler fail the call. They used to return success, so a script's error was lost.
- A throw records at most 64 frames, each a code position and a name, and makes text of them only for an error that reaches the host. Every throw used to copy all active frames with their function names into memory the heap cap didn't count, so a deep throw from a function with a long name could take gigabytes, and a throw caught deep in the stack took time in proportion to the depth.
- A stop requested through the interrupt handler or an `InterruptHandle` ends a script within one garbage collection, even a script that keeps catching the out-of-memory error. Such a script used to run up to 1,000 full collections first, which took seconds at a heap cap of 64 MiB. While code runs, the handler is also polled after each collection.
- Rounding to days relative to a `ZonedDateTime` panicked with a division by zero when one of the two whole-day results it rounded between fell in a calendar day the time zone skipped, such as 2011-12-30 in `Pacific/Apia`, and resolved onto the other, which wasn't the end. It throws `RangeError` now, as [Open edge cases](docs/differences.md#open-edge-cases) explains.
- A chain of class expressions, each the heritage of the next (`class extends class extends …`), nested without counting toward the depth limit, so a few thousand of them overflowed the native stack and aborted the host, even inside `eval`. Such a chain now ends in a RangeError.
- In an unoptimized build, recursion through a built-in calling back into script, such as a getter or an `Array.prototype.map` callback, overflowed a 1 MiB or 2 MiB thread and aborted the process, and 250 nested computed class keys overflowed the parse thread. Callbacks now stop with a RangeError once the native stack budget is spent. The parse thread has room for every level up to the depth limit, so such source parses, and a parse that still runs out of stack stops with a RangeError.
- On wasm32, where no parse thread can start, ordinary code failed with `EngineError::OutOfMemory`, such as a string concatenation of 40 terms, 30 `else if`s or a `then` chain of 25 links. Source now parses and compiles on the caller's stack within the native stack budget, to the same depth as elsewhere for most forms in an optimized build, and past the budget gets a RangeError instead of trapping.
- A sum, a string concatenation, a chain of `&&`, `||` or `??`, or an `else if` chain of more than about 510 links got a RangeError. Their length is no longer limited.
- `Function(...)` copied every argument into memory the heap cap didn't count before checking any limit, so a script could pass one 100 KB string 6,000 times and hold over a gigabyte, or end the process when the allocation failed. The source is measured first and its copy counts toward the cap.
- A call the engine couldn't prepare its fast code for, because that ran out of memory, returned as if its caller had. With `catchable_out_of_memory` on, a later throw then panicked with an index out of range.
- An async function that can't start, or can't reject its promise, for lack of stack or memory throws to its caller, where the error used to pass every `try` and end the call, or surface as `TypeError: not a function`.
- A stop or a deadline now ends these promptly, where each could run for seconds or without end after it: normalizing a long run of combining marks (which was quadratic), using a very long string as a property name, a Map or Set key or an operand of `===` or `<`, searching for a long substring, reading a long string as a number or a date, decoding base64 or hex text, `JSON.stringify` of a sparse array near the heap cap, typed array `set`, `indexOf`, `fill`, `sort` and construction from an array-like, a new or grown `ArrayBuffer`, a BigInt typed array element stored from a long string (which never returned past a few million digits), a long hexadecimal, octal or binary BigInt literal, `RegExp` literals and class sets with large properties, a module with tens of thousands of imports or exports, a call through thousands of bound functions, a Proxy `ownKeys` result of tens of thousands of keys, `apply` with a huge array-like, and thousands of pending `Atomics.waitAsync` waits.
- Queueing a job walked every object in the heap, so a `then` chain of 40,000 links took 50 seconds. Jobs, async generator requests and `FinalizationRegistry.register` take constant time.
- A garbage collection of a WeakMap whose entries chain key to value to key took time quadratic in the entries, minutes for 100,000, and couldn't be stopped. It is linear.
- Preparing a function's fast code held memory the heap cap didn't count, in proportion to its instructions times its `let` and `const` bindings, such as 233 MiB under a 32 MiB cap for a 290 KB script, and a larger script panicked on wasm32. The work counts toward the cap, is skipped for very large functions and polls for a stop.
- An engine that allocated and freed for long enough ran out of object slots for good, after about 65,535 reuses of each, and one that made 2^30 distinct property names or symbols could make no more. Slots, names and symbols are reused.
- On wasm32, an array-like whose `length` is 2^32 or more was read as if its length were the remainder, so `new Uint8Array(4).set({length: 2**32 + 1, 0: 9})` wrote where it should throw.
- `Symbol.for` searched every registered symbol, and making a `WeakRef` searched every one made in the same job.

## 0.2.0 (2026-12-02)

### Speed

- In numeric loops, instructions can name locals, arguments and array operands directly, with one dispatch per operation. On fixed inputs this halves interpreter dispatches on the V8 suite's Crypto and NavierStokes. The slot tier also handles property and global reads and some loops with calls. To turn it off, build `sandbolt-runtime` without `slot-tier`.
- Constructors can reuse layouts and initial values from earlier calls. Ordinary objects keep up to six property values inline (five on 32-bit WebAssembly). Array literals allocate their elements together, and property reads can cache a hit on the second prototype.
- Function calls build frames in place and can pass `arguments` to `apply` without building the arguments object. Default array sort compares strings directly, and repeated string joins can reuse an earlier result.
- Built-ins initialize on first use, so a new engine starts with less heap. Functions share their script's atom and line tables. The parser, assembler and verifier use less temporary memory on large scripts.
- Regular expressions use a faster matcher and native paths for common methods. Multiplication and squaring use Karatsuba for large BigInts.
- `Date.prototype.toString` caches localized time-zone names and reads the offset and daylight status in one lookup. `Intl.Segmenter` reuses word scans across `containing()` calls.

### Host API

#### Upgrading from 0.1.1

- Import `JsEngine`, `EvalOptions`, `EngineLimits` and the rest of the embedding API from `sandbolt`, not from `sandbolt::api` or the runtime modules. Pass options with builders such as `EvalOptions::default().with_filename("script.js").with_strict(true)` rather than struct literals.
- `JsEngine::scope` now passes a `Scope`. Use its constructors and readers with `Handle` instead of constructing or reading a raw `Value`. Use `define_method` instead of `ExecCtx::define`, and `eval_with` to read an evaluation result before the scope closes. Runtime access, custom native dispatch tables, a ledger shared by engines and direct execution of compiler images are not part of the facade. Test and diagnostic tools can use `sandbolt-runtime` with the `internal` feature. Those interfaces can change without notice.
- Implement `ModuleLoader::resolve(&self, ModuleRequest<'_>)` and register the loader in an `Arc`. Read the referrer, specifier and module type from the request. A loader must be `Send + Sync` and may be shared by engines. `ResolvedModule` is non-exhaustive. Return `SourceObject` for a source-only module. `ShadowRealm.prototype.importValue` uses the loader with `<ShadowRealm>` as the referrer.

#### Embedding and sandboxing

- `install_host_bridge`, `set_print_callback` and `call_global` still work for hosts that exchange strings with a sandbox. Install ordinary Rust functions with `Scope::new_function` and `define_global`. The opt-in `print` and `__host` adapters are themselves host functions. `__host` still checks for a stop as soon as the Rust callback returns.
- Use `Scope::new_host_object`, `new_function_with_data` or `new_instance` to attach Rust data (`HostData`), and `host_data` and `host_data_mut` to read or change it. Trace JavaScript edges as `Stored` values inside that data. A dead or foreign edge cannot be loaded. A `Persistent` instead keeps a value rooted until it is dropped. Its release takes effect at the next collection, even if dropped on another thread. `Scope::charge_bytes` counts host-owned memory against the heap cap until the returned `HeapCharge` drops. `JsEngine::set_state` keeps one traced host state per Rust type for callbacks to share.
- An engine can move between threads but is not `Sync`. A thread can stop it via `InterruptHandle` until `JsEngine::clear_interrupt` disarms older handles. A stop cannot be swallowed by JavaScript or a host callback. A panic in a host callback or finalizer stops the script and resumes in Rust after engine cleanup.
- Call `JsEngine::run_jobs` to deliver `Atomics.waitAsync` notifications and timeouts. It returns without waiting. Keep polling while `JsEngine::has_pending_async_waits` is true if your program needs those results.

#### Working with scripts and values

- `Scope::to_js` and `Scope::from_js` convert between Rust and JavaScript values through the `IntoJs` and `FromJs` traits. They cover `bool`, numbers, strings, `Option`, `()`, `Vec` and `Handle`. Implement them for your own types. Reading is strict, so a number never reads as a string and an integer must be exact and in range. `Scope::arg` reads a host function's argument the same way, and `Scope::type_of` gives a value's `ValueType`.
- `Scope::get`, `set`, `has`, `has_own`, `delete`, `define_property`, `own_property_descriptor`, `own_keys` and `keys` work with properties from Rust, with a string, an index or a handle as the key. They check the receiver as JavaScript does. A failed `set`, `delete` or `define_property` throws a TypeError, as in strict-mode code. `Scope::construct` calls a constructor with `new`, and `Scope::throw_range_error` throws a RangeError.
- `Scope::new_array`, `new_array_from` and `is_array` make and test arrays. `Scope::new_array_buffer` copies bytes into an `ArrayBuffer`, and `new_typed_array` and `new_typed_array_from` make typed arrays. `array_buffer_bytes`, `view_bytes` and their `_mut` forms borrow a buffer's or view's bytes while no JavaScript runs. `typed_array_to_vec` copies a typed array's elements. Everything these make counts toward the heap cap.
- `Scope::new_promise` makes a promise and a `PromiseResolver`. Settle it in a scope with `Scope::resolve` or `Scope::reject`, or from any thread with `PromiseResolver::resolve`, `reject`, `resolve_with` and `reject_with`. Settling through a resolver takes effect at the next `JsEngine::run_jobs`. `Scope::promise_state` reads a promise, and `Scope::new_error` makes an `Error` without throwing it.
- `JsEngine::await_promise` returns a future that drives the engine until a promise settles and then reads its value. It works on any executor and needs no async runtime. A resolver settling from another thread wakes it, and so does `InterruptHandle::interrupt`. If nothing can settle the promise any more, the future returns `EngineError::Failed`.
- A module loader can return `ResolvedModule::Synthetic` with a `SyntheticModule`. Its closure makes the module's exports from Rust values in each engine that imports it. Override `ModuleLoader::import_meta` to add properties to a module's `import.meta`.
- `CompiledScript::compile` compiles a script or module once without an engine. `JsEngine::execute` and `execute_with` run it in any number of engines on any threads. Each engine loads it into its own heap.
- `JsEngine::set_time_zone` overrides the default zone for Date and `Temporal.Now` with an IANA identifier or fixed offset. `clear_time_zone` restores the default. An invalid or unavailable zone leaves the current choice in place. `JsEngine::set_clock` sets the clock that Date, the default date of `Intl.DateTimeFormat` and `Temporal.Now` read. `JsEngine::set_random_source` sets the bits `Math.random` draws from. Set both to get repeatable dates and random values. By default, each engine has its own random stream.

### Intl

- `sandbolt` enables `intl` by default. Set `default-features = false` for a build without Intl, then add individual `intl-*` features for the services you need.
- Intl provides `Locale`, `getCanonicalLocales`, `supportedValuesOf`, `ListFormat`, `DisplayNames`, `Segmenter`, `Collator`, `NumberFormat`, `PluralRules`, `RelativeTimeFormat`, `DateTimeFormat` and `DurationFormat`. Locale-aware formatting and comparison cover numbers, BigInts, strings, arrays, dates and Temporal types where applicable.
- Generic time-zone names use local names such as "Los Angeles time" where ICU uses them. Word segmentation uses dictionaries for Chinese, Japanese, Thai, Khmer and Burmese.
- When building from source, [generate locale data with only the locales you need](crates/sandbolt-intl/README.md#locale-subsets). Formatters can still read inherited data without exposing extra locales through `supportedLocalesOf`.

### Conformance

- Temporal adds instants, plain dates and times, durations, year-months, month-days and zoned date-times. The Intl build supports non-ISO calendars and localized formatting.
- Added decorators and auto-accessors, proper tail calls, legacy RegExp static properties, `Promise.allKeyed`, `Promise.allSettledKeyed`, `Atomics.waitAsync`, `ShadowRealm` and `Error.captureStackTrace`. Sloppy ordinary functions expose legacy `caller` and `arguments`.
- `import defer` and `import.defer()` link the module graph and run its asynchronous dependencies. Synchronous modules wait until the deferred namespace is inspected.
- `import source` and `import.source()` load a module's source object without evaluating it.
- The conformance checks now cover the pinned Test262 suite, V8's Intl, mjsunit, Mozilla and WebKit suites, and ICU's Unicode and formatting fixtures. See [Conformance](docs/differences.md#conformance) for results and commands.

### Engine limits

- RegExp patterns can have 32,767 capture groups, up from 254. A BigInt can hold 1,073,741,760 bits, up from 1,048,576. Both limits match V8. Scratch space still counts against the heap cap, and long operations poll for interrupts.
- A function can contain more than 65,535 lexical scopes.

### Behaviour changes

- `Date.parse` follows V8's fallback rules for non-ISO strings. An unclosed parenthesized comment runs to the end of the text. If text follows whole minutes or seconds, it must start with a space, `Z` or an offset sign. Strings such as `"Dec 25 1995 1:30PM"` and `"Dec 25 1995 1:30GMT"`, which used to parse, now give `NaN`.
- `Intl.DisplayNames`, `Intl.ListFormat` and `Intl.Segmenter` use the region's likely script when a locale tag omits it. For example, `zh-TW` uses Traditional Chinese.
- `Date.prototype.getTimezoneOffset` preserves fractional minutes for historical offsets that include seconds.

### Fixes

- Strings stop at 1,073,741,823 code units. Past that, `+`, template literals, `concat` and joins throw a RangeError, where doubling a string could make one whose `length` was negative.
- `delete` of an index on an array, typed array or String object that has had named properties added and removed gives the right result. It used to return true and leave an array's element in place, and strict code got no TypeError for a typed array's or String object's index.
- `for-in` lists each key once when a prototype in the chain is an array. It used to list an array prototype's indexes again after the same keys of the object itself.
- Compiling a script, module, `eval` or `new Function` collects garbage before it gives up for lack of room. Right after a large allocation died, a compile could throw "out of memory" and then succeed when run again.
- Deleting a property can preserve an immutable shape even on prototypes with more than eight properties. Construction templates and add caches can then refill after a `delete` from `Object.prototype` or a class prototype. An object switches to dictionary mode on its fourth rebuild from a delete or an attribute change.
- `Object.keys`, `Reflect.ownKeys` and the other functions that list an object's keys work on objects with many properties. With the default limits, an object with 100,000 properties used to throw a RangeError for the call stack.
- A regular expression with a named group rejects `\k` in a character class, as Annex B requires. For example, `/[\k](?<a>)/` throws a SyntaxError. Named backreferences can see later groups in lookbehind.
- Property caches respect own `length` and index properties on arrays, string objects, typed arrays and `arguments` even when their prototypes change. Indexed setters also work across live ShadowRealms.
- Assignments keep the binding they resolved before a direct `eval` on the right-hand side. Computed class names and heritage run in strict mode, and a constructor's `this` can be initialized by `super()` in a direct `eval`.
- Fixed `await using` disposal timing, stepping over array elisions and `this` in calls through a `with` object inside `eval`.
- Number formatting no longer returns a string collected during heap allocation. Powers of two use the shortest decimal spelling, and `Math.atanh` is more accurate for small inputs and near minus one.
- Fixed Intl number ranges, week-based years, Greek uppercase, Chinese calendar day names and daylight labels.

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
