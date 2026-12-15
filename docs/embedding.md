# Embedding Sandbolt

## Starting an engine

`Engine::new()` starts an engine with a 64 MiB heap, a 1 MiB stack budget, and the system clock. Use `Engine::builder()` to set the limits, clock, time zone, locale, and console. The host can also supply a seed or a generator for `Math.random` through the builder.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .heap_limit(16 << 20)
        .stack_limit(256 << 10)
        .random_seed(42)
        .time_zone("UTC")
        .build()?;
    let hours: f64 = engine.eval("new Date(0).getHours()")?;
    assert_eq!(hours, 0.0);
    Ok(())
}
```

## Native stack

`stack_limit` caps the engine's own stacks for script calls. `native_stack_limit` caps how much of the calling thread's native stack the engine can use below the host's call. It defaults to 768 KiB (576 KiB on wasm with debug assertions enabled).

- Built-ins use the native stack to call back into JavaScript. Examples include getters and `Array.prototype.map` callbacks. A callback throws a RangeError if it exceeds the native stack limit or nests more than 64 levels deep.
- The engine also uses the native stack to parse and compile nested source, as in a deeply nested `eval`. If the source exceeds the native stack limit, the engine retries parsing on a helper thread with its own stack. The depth limit still applies. On wasm there's no helper thread, so the engine throws a RangeError instead.

Set the cap to fit the stack available where the host calls the engine. Leave room for the host's own frames. The default works well for calls near the top of a 1 MiB stack (the wasm32 default) or a 2 MiB thread stack. Lower the cap if less stack is available. If you have more room, raise it to allow deeper nesting.

Unoptimized builds use more stack per level, so callbacks and nested source reach the cap sooner.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    // On a thread with 512 KiB of stack.
    let mut engine = Engine::builder().native_stack_limit(256 << 10).build()?;
    let script = "function f() { return [0].map(f) } try { f() } catch (e) { e.name }";
    assert_eq!(engine.eval_to_string(script)?, "RangeError");
    Ok(())
}
```

## Time

The engine reads both wall time and monotonic time from a `Clock`. `Date`, `Temporal.Now`, and `performance.timeOrigin` use wall time. The engine uses monotonic time for `performance.now` and for timeouts in `Atomics.wait` and `Atomics.waitAsync`.

The default is `SystemClock`. For repeatable runs, pass your own clock to `EngineBuilder::clock`. Pass `FixedClock` to freeze time at a single instant.

```rust
use std::time::{Duration, UNIX_EPOCH};

use sandbolt::{Engine, EngineError, FixedClock};

fn main() -> Result<(), EngineError> {
    let noon = UNIX_EPOCH + Duration::from_secs(1_767_268_800);
    let mut engine = Engine::builder()
        .clock(FixedClock::new(noon))
        .time_zone("UTC")
        .build()?;
    let now = engine.eval_to_string("new Date().toISOString()")?;
    assert_eq!(now, "2026-01-01T12:00:00.000Z");
    Ok(())
}
```

## Deadlines

`set_deadline` uses the engine's clock to stop calls without a watchdog thread, even on wasm. When the deadline expires, the script stops without running `catch` or `finally`. The call returns `EngineError::DeadlineExceeded`. Later calls return the same error until you set another deadline or call `clear_deadline`.

The deadline also ends a module's top-level await and a `wait()` on a pending promise. With `.await`, the future checks the deadline only when polled. Use the executor's timer to limit the wait.

```rust
use std::time::Duration;

use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.set_deadline(Duration::from_millis(50));
    let looped = engine.run("for (;;) {}");
    assert!(matches!(looped, Err(EngineError::DeadlineExceeded { .. })));
    Ok(())
}
```

## Hash seeds

The engine uses hash tables to look up object properties and entries in Map, Set, WeakMap, and WeakSet. It also uses them for strings stored as property names, names registered with `Symbol.for`, and names in the source code and RegExp patterns it compiles. Each engine hashes keys with its own seed. A script that doesn't know the seed can't choose keys that all collide. If it could, each insertion would have to check every earlier key.

On native targets the engine gets the seed from the operating system by default. To replay a run with the same table layouts, read the seed with `Engine::hash_seed` and set it with `EngineBuilder::hash_seed`. Keep it secret from scripts just as you would a `Math.random` seed. The seed doesn't affect the iteration order of properties or entries.

The engine doesn't use `random_seed` for hashing because tests often set it to a fixed value and the output of `Math.random` reveals it.

## How tables hash

When the engine builds or rebuilds a large property table, it checks whether all keys are integers below 2^30 in a single aligned block the size of the table. If so, each key gets its own bucket and collisions are impossible. Adding a key outside that block switches the table to seeded hashing until the next rebuild.

For other keys the engine uses the seed and the splitmix64 finalizer. The runtime searches its tables by linear probing. The hash mixes well but lacks a proven bound on collisions. Multiply-shift is cheap and has such a bound, but keys can cluster badly under linear probing (Pătrașcu and Thorup, "On the k-Independence Required by Linear Probing and Minwise Independence", ICALP 2010).

Collisions slow down lookups without affecting the result. When a deadline expires, the script stops at the next interrupt poll. The engine polls between table searches, not during a search.

Scripts can't see the engine's hash. If you need a particular hash for your own data, use `define_function` to expose it to scripts.

## WebAssembly

The standard library on wasm32-unknown-unknown has no clock. `SystemClock` is unavailable and `build()` fails unless the host supplies a clock. Use imports to read the page's `Date.now()` and `performance.now()`, as in the [wasm check](../crates/sandbolt-wasm-check/src/lib.rs).

This target also differs from native targets in the following ways:

- `Atomics.wait` throws a TypeError because no other thread can wake it.
- `Math.random` starts from the same seed in every process unless the builder sets `random_seed` or `random`.
- If you set `random` but not `hash_seed`, the engine draws its hash seed once from that generator at startup before any script runs. With neither option set, every process uses the same seed. A script that can learn or predict the seed or the generator's output can predict the hashes and choose keys that collide. For untrusted scripts, supply a secret seed from a strong random source or use a strong generator.
- `Script::compile` and `Module::compile` derive their seeds from the standard library's hash keys. On this target the keys are the same in every process. Compile untrusted source through an engine instead.
- Date uses UTC unless the builder sets `time_zone`.
- A panic aborts and traps the instance. With native unwinding, a panic in a host callback stops the script and a panic in the engine returns `EngineError::Internal`.
- There is no helper thread to retry parsing, so source nested too deeply for `native_stack_limit` throws a RangeError. With debug assertions enabled, the limit defaults to 576 KiB because wasm frames also use the stack of the JavaScript engine running the module.

## Exceptions

When a JavaScript exception goes uncaught, Rust receives `EngineError::Thrown` with the error's name, message, and stack frames.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .heap_limit(4 * 1024 * 1024)
        .stack_limit(256 * 1024)
        .build()?;

    let result = engine.run("throw new TypeError('bad input')");
    let Err(EngineError::Thrown(exception)) = result else {
        panic!("expected a throw, got {result:?}");
    };
    assert_eq!(exception.name, "TypeError");
    assert_eq!(exception.message, "bad input");
    assert_eq!(exception.to_string(), "TypeError: bad input");

    Ok(())
}
```

`Scope::catch` returns the value thrown by a call, just like a JavaScript `catch` block. Stops such as interrupts still propagate as errors.

```rust
use sandbolt::{Engine, EngineError, Handle};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    let code = engine.eval_with("() => { throw { code: 7 } }", |scope, handler| {
        let called = scope.call::<Handle>(handler, (), ());
        match scope.catch(called)? {
            Ok(_) => Ok(None),
            Err(thrown) => scope.get::<Option<u32>>(thrown, "code"),
        }
    })?;
    assert_eq!(code, Some(7));
    Ok(())
}
```

Running out of stack throws a RangeError that a script can catch. If the script doesn't catch it, the call returns `EngineError::StackOverflow`. The host can then distinguish a stack overflow from a RangeError thrown by the script itself.

The limit errors (`OutOfMemory`, `StackOverflow`, `DeadlineExceeded`, and `Interrupted`) include up to ten stack frames from the point where the script stopped, regardless of `Error.stackTraceLimit`. If no script ran, there are no frames.

## Running out of memory

By default a call that reaches the heap cap returns `EngineError::OutOfMemory` without running `catch` or `finally`. The engine stays usable. Set `EngineBuilder::catchable_out_of_memory(true)` to let scripts catch `InternalError: out of memory` instead.

In either mode, the host can check `out_of_memory_count` to see whether a call ran out of memory. It counts each refused allocation once, even if the system allocator refused it below the cap. Rethrowing a caught error doesn't increment the count.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    let refused = engine.run("try { new ArrayBuffer(1e9); } catch {}");
    assert!(matches!(refused, Err(EngineError::OutOfMemory { .. })));

    let mut engine = Engine::builder().catchable_out_of_memory(true).build()?;
    let before = engine.out_of_memory_count();
    engine.run("try { new ArrayBuffer(1e9); } catch {}")?;
    assert_eq!(engine.out_of_memory_count(), before + 1);
    Ok(())
}
```

## Panics

A panic inside the engine is a bug in Sandbolt. The call returns `EngineError::Internal` with the panic message instead of unwinding into the host. Please report the message and, if possible, the script.

The panic poisons the engine. All later calls return the same error without running anything, and setters have no effect. The only remaining guarantee is that you can drop the engine.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    if let Err(EngineError::Internal { message }) = engine.run("1 + 1") {
        eprintln!("internal error in Sandbolt: {message}");
        engine = Engine::new()?;
    }
    assert_eq!(engine.eval::<f64>("1 + 1")?, 2.0);
    Ok(())
}
```

If the engine panics during a fallible `Scope` method such as `Scope::call`, the host function receives an interrupted error. Every subsequent fallible `Scope` method it calls returns that error too. Infallible methods still work. For example, `Scope::with_scope` runs its closure and `as_f64` can still read a value. Once the host code returns, the engine call returns `EngineError::Internal`.

A panic in host code resumes in the host after the engine unwinds. This applies to host functions, conversions of host types, the clock, module loaders, the console sink, and `Drop` implementations for host values. The host's `catch_unwind` receives the original panic payload. The engine stays usable unless it also panicked during the same call.

Some panics can't be reported as `EngineError::Internal`:

- Infallible `Scope` methods such as `as_f64` can't return an error. A panic in one of these methods unwinds into the calling host code.
- Rust aborts the process if a panic escapes `Drop` while the thread is already unwinding.
- Builds with `panic = "abort"` abort immediately on panic. WebAssembly traps on panic when unwinding is unavailable.

## Calling Rust from JavaScript

Use `define_function` to expose a Rust closure that takes plain Rust values as a JavaScript function. `FromJs` converts each argument. A missing argument or a value of the wrong type throws a TypeError. Use `Option` for optional arguments.

`IntoJs` converts the result. Returning `Err` throws a JavaScript `Error` with the error's text.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.define_function("add", |a: f64, b: f64| a + b)?;
    engine.define_function("half", |n: i32| if n % 2 == 0 { Ok(n / 2) } else { Err("odd") })?;

    let sums: Vec<f64> = engine.eval("[add(1, 2), add(3, 4)]")?;
    assert_eq!(sums, [3.0, 7.0]);
    let caught: String = engine.eval("try { half(7) } catch (e) { e.message }")?;
    assert_eq!(caught, "odd");
    Ok(())
}
```

Use `Scope::new_raw_function` to give a function a scope if it needs handles, `this`, or a variable number of arguments.

## Console output

To give scripts a `console`, supply a sink through the builder. Each call to `console.log`, `info`, `warn`, `error`, or `debug` sends one line to the sink. Sandbolt converts each argument as `String(value)` would and joins the results with spaces. For example, `console.log(Symbol('tag'))` writes `Symbol(tag)`.

```rust
use sandbolt::{ConsoleLevel, Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .console(|level: ConsoleLevel, line: &str| eprintln!("[{}] {line}", level.name()))
        .build()?;
    engine.run("console.log('ready in', 3, 'ms')")?;
    Ok(())
}
```

## Host objects

Use `HostData::class` to expose a Rust type as a JavaScript class. All instances share the same methods. Each method takes the object's data as `&mut T` or `&T` followed by plain Rust values.

```rust
use sandbolt::{ClassBuilder, Engine, EngineError, HostData};

struct Counter(i32);

impl HostData for Counter {
    fn class(class: &mut ClassBuilder<Self>) {
        class.constructor(|start: i32| Counter(start));
        class.method("add", |this: &mut Counter, by: i32| {
            this.0 += by;
            this.0
        });
        class.getter("value", |this: &Counter| this.0);
    }
}

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.scope(|scope| {
        let counter = scope.new_host_object(Counter(0))?;
        scope.define_global("counter", counter)?;
        let class = scope.class::<Counter>()?;
        scope.define_global("Counter", class)
    })?;
    let value: i32 = engine.eval("counter.add(2); new Counter(40).add(counter.value)")?;
    assert_eq!(value, 42);
    Ok(())
}
```

## Calling JavaScript from Rust

`Engine::call` calls a global function with a tuple of Rust arguments and reads the result as a Rust type.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.run("function area(w, h) { return w * h }")?;
    let area: f64 = engine.call("area", (3, 4.5))?;
    assert_eq!(area, 13.5);
    Ok(())
}
```

## Modules

`eval_module` runs a named module and reads its exports from the namespace object. It waits for the module's top-level await to finish before returning.

The name identifies the module for imports from other modules. If you evaluate a module under a name the engine already knows, the call returns `EngineError::Failed` without running anything.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    let source = "export const rate = await Promise.resolve(0.2);";
    let rate = engine.eval_module_with("rates.js", source, |scope, exports| {
        scope.get::<f64>(exports, "rate")
    })?;
    assert_eq!(rate, 0.2);

    let again = engine.eval_module("rates.js", "export const rate = 0.3;");
    assert!(matches!(again, Err(EngineError::Failed(_))));
    Ok(())
}
```

A `ModuleLoader` supplies the modules that scripts import. Its `resolve` method maps an import specifier to a module name. The engine calls `load` only for new names, so it loads each module once.

For a loader that uses the specifier itself as the module name, pass a closure that takes a name and returns a `ModuleSource` on success. Use `ModuleSource::host` to export Rust values.

```rust
use sandbolt::{Engine, EngineError, ModuleSource};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .module_loader(|name: &str| match name {
            "shop" => Ok(ModuleSource::js("export const price = 21;")),
            "host:env" => Ok(ModuleSource::host(|scope, exports| {
                exports.export(scope, "currency", "EUR")
            })),
            other => Err(format!("no module {other}")),
        })
        .build()?;
    let source = "import { price } from 'shop'; import { currency } from 'host:env';
                  export const total = `${price * 2} ${currency}`;";
    let total = engine.eval_module_with("main.js", source, |scope, exports| {
        scope.get::<String>(exports, "total")
    })?;
    assert_eq!(total, "42 EUR");
    Ok(())
}
```

## Promises

By default, the engine runs queued jobs such as promise reactions at the end of each call. The first unhandled rejection at that point fails the call with `EngineError::Thrown`. This lets the host detect exceptions from async functions. The engine discards later unhandled rejections from the same call.

A host function can return a promise for work done elsewhere. Use its `PromiseResolver` to settle it from any thread. To wait for a script's promise and read its value, use `await_promise` with `wait()` in synchronous Rust or `.await` in async Rust.

```rust
use sandbolt::{Engine, EngineError};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.scope(|scope| {
        let lookup = scope.new_raw_function("lookup", 1, |scope, call| {
            let key: String = scope.arg(call.args, 0)?;
            let (promise, resolver) = scope.new_promise()?;
            std::thread::spawn(move || resolver.resolve(key.len() as u32));
            Ok(promise)
        })?;
        scope.define_global("lookup", lookup)
    })?;
    let source = "(async () => (await lookup('abc')) * 2)()";
    let promise = engine.eval_with(source, |scope, p| scope.persist(p))?;
    let n: u32 = engine.await_promise(promise).wait()?;
    assert_eq!(n, 6);
    Ok(())
}
```

The table shows when the engine runs jobs by default. Set `EngineBuilder::auto_jobs(false)` to leave jobs to `run_jobs` except where indicated.

| Call | Jobs run |
|---|---|
| `run`, `eval`, `eval_to_string`, `eval_with`, `call` | After execution but before reading the result, then again after any reader returns |
| `eval_module`, `eval_module_with` | After module execution, while top-level await is pending, and after the reader returns |
| `scope` | After the closure |
| `collect_garbage` | After collection to run finalization callbacks |
| `run_jobs` | Until the queue is empty, regardless of `auto_jobs` |
| `await_promise` with `wait()` or `.await` | Until the promise settles regardless of `auto_jobs`, then after the reader returns if `auto_jobs` is enabled |

Builders and setters such as `set_time_zone` run neither JavaScript nor queued jobs.

See the [host API reference](https://docs.rs/sandbolt) for the other embedding methods.
