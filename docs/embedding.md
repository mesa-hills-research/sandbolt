# Embedding Sandbolt

## Starting an engine

`Engine::new()` starts an engine with a 64 MiB heap, a 1 MiB stack budget and the system's clock. `Engine::builder()` sets the limits and what the engine takes from its host: a clock, a seed or a generator for `Math.random`, a time zone, a locale and a console.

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

The engine keeps its own stacks for script calls, capped by `stack_limit`. Some of its work still nests on the native stack of the thread that calls it: a built-in calling back into script, such as a getter or an `Array.prototype.map` callback, and the parsing and compiling of nested source, such as a deep `eval`. `native_stack_limit` caps that native stack below the host's call, 768 KiB unless set (576 KiB on wasm with debug assertions on), and callbacks past it get a RangeError. Callbacks nest at most 64 deep whatever the cap. Source that nests deeper than the cap allows is parsed again on a helper thread with its own stack, up to the depth limit, except on wasm, where there is no helper-thread fallback and the source gets the RangeError.

Size the cap to the stack that is left where the host calls the engine, with room for the host's own frames. The default suits a call near the top of a 1 MiB stack, such as wasm32's default, or of a 2 MiB thread. Lower it when less is left, and raise it when more is, for deeper nesting. A level takes more stack in an unoptimized build, so callbacks and nested source stop sooner there.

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

The engine reads the time from a `Clock`: wall time for `Date`, `Temporal.Now` and `performance.timeOrigin`, and monotonic time for `performance.now` and the timeouts of `Atomics.wait` and `Atomics.waitAsync`. `SystemClock` is the default. Give `EngineBuilder::clock` your own to make runs repeat, or `FixedClock` to stop time at one instant.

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

`set_deadline` stops calls once a time has passed on the engine's clock, so a sandbox needs no watchdog thread, on wasm too. A script past it stops with no `catch` or `finally`, and the call returns `EngineError::DeadlineExceeded`. Later calls return it as well until the host sets another deadline or calls `clear_deadline`. It also ends a module's top-level await and a `wait()` on a promise that hasn't settled. A future under `.await` sees it only when next polled, so bound that with the executor's timer.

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

The engine finds keys through hash tables, such as an object's properties, the entries of a Map, Set, WeakMap or WeakSet, the strings it keeps as property names, the names `Symbol.for` registers, and the names in the source and RegExp patterns it compiles. They hash under a seed, so a script that doesn't know the seed can't choose keys that all collide and make each new key search all the others. Each engine has its own. On native targets the engine draws it from the operating system, so a host needs to do nothing. `EngineBuilder::hash_seed` sets it, to replay a run with the same table layouts, and `Engine::hash_seed` reads it. Keep it from scripts as you would a `Math.random` seed. The seed doesn't change the order in which properties or entries iterate.

`random_seed` never seeds hashing, since tests often fix it and `Math.random`'s numbers reveal it.

## How tables hash

When a large property table is built or rebuilt and its keys are all integers below 2^30 in one aligned block the size of the table, it gives each key a bucket of its own, so those keys can't collide. A key added outside the block switches the table to the seeded hash until the table is next rebuilt. Other keys hash under the seed with splitmix64's finalizer, and the runtime's tables search them by linear probing. That hash mixes well, but it isn't a family with a proven bound. Multiply-shift is cheap and has one, but it can cluster badly under linear probing (Pătrașcu and Thorup, "On the k-Independence Required by Linear Probing and Minwise Independence", ICALP 2010). A collision costs only time, never a wrong result. A deadline stops a script at its next interrupt poll, which comes between table searches rather than within one. Scripts never see the hash. A host that needs a particular hash for its own data can give scripts one through `define_function`.

## WebAssembly

On wasm32-unknown-unknown the standard library has no clock, so an engine there starts only with one from the host. `build()` fails without it, and `SystemClock` isn't there. Read the page's `Date.now()` and `performance.now()` through imports, as the [wasm check](../crates/sandbolt-wasm-check/src/lib.rs) does. Other differences on that target:

- `Atomics.wait` throws a TypeError, since no other thread could wake it.
- `Math.random` starts from the same seed in every process unless the builder sets `random_seed` or `random`.
- The engine draws its hash seed once from the generator the builder gives `random`, as it starts, before any script runs. With neither `hash_seed` nor `random` set, the seed is the same in every process. A seed or a generator a script could predict or learn lets it predict the hashes and choose keys that collide, so a host that runs untrusted scripts gives a secret seed from a strong random source, or a strong generator.
- `Script::compile` and `Module::compile` hash under seeds from the standard library's hash keys, which are the same in every process here, so a host compiles untrusted source through an engine instead.
- Date uses UTC unless the builder sets `time_zone`.
- A panic aborts, so a panic in a host callback traps the instance instead of stopping the script, and a panic in the engine traps it instead of returning `EngineError::Internal`.
- There is no helper-thread fallback, so source that nests deeper than `native_stack_limit` allows gets a RangeError. With debug assertions on, the limit defaults to 576 KiB, since wasm frames also take the stack of the JavaScript engine running the module.

## Exceptions

An uncaught JavaScript exception returns `EngineError::Thrown` to Rust, with the error's name, message and stack frames.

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

In a scope, `Scope::catch` hands back the value a call threw, as a `catch` block would, and leaves a stop such as an interrupt as an error.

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

Running out of stack throws a RangeError that a script can catch. If it doesn't, the call returns `EngineError::StackOverflow`, so a host can tell the limit from a RangeError the script threw itself. Each limit's error, `OutOfMemory`, `StackOverflow`, `DeadlineExceeded` and `Interrupted`, carries the frames where the script stopped, at most ten whatever the script sets `Error.stackTraceLimit` to, and none where no script ran.

## Running out of memory

A call that reaches the heap cap ends with `EngineError::OutOfMemory`. No `catch` or `finally` runs, and the engine stays usable. `EngineBuilder::catchable_out_of_memory(true)` gives scripts the `InternalError: out of memory` to catch instead, and `out_of_memory_count` still tells the host that a call ran out. It counts each refused allocation once, including one the system allocator refused below the cap, and a script that throws the caught error again doesn't add to it.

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

A panic inside the engine is a bug in Sandbolt. The call returns `EngineError::Internal` with the panic's message instead of unwinding into the host, so please report it with the message and, if you can, the script. The engine is poisoned. Every later call returns the same error and runs nothing, and its setters change nothing. The only promise left is that it can be dropped.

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

Host code that was running at the time, such as a host function whose `Scope::call` ran into the panic, gets the interrupted error from the `Scope` method, and so does every fallible `Scope` method it calls after that. `Scope::with_scope` can't fail, so it still runs its closure, and methods that can't fail, such as `as_f64`, still read. The call returns `EngineError::Internal` once that host code returns.

A panic in the host's own code is the host's. That covers a host function, a conversion of the host's own type, the clock, a module loader, the console sink and the `Drop` of a host value. It resumes in the host with its own payload once the engine has unwound, so the host's own `catch_unwind` sees what it threw. The engine stays usable, unless it panicked in the same call too.

Some panics can't become the error. A `Scope` method that can't fail, such as `as_f64`, has nowhere to return it, so a panic in one unwinds into the host code that called it. A panic that escapes a `Drop` while its thread is already unwinding aborts the process, as Rust defines. A build with `panic = "abort"` aborts at the panic, and WebAssembly without unwinding traps.

## Calling Rust from JavaScript

A Rust closure of plain Rust values becomes a JavaScript function. Each argument converts with `FromJs`, so a missing or mistyped one throws a TypeError, and an `Option` makes it optional. The result converts with `IntoJs`, and an `Err` throws an `Error` with the error's text.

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

A function that needs handles, `this` or any number of arguments takes a scope, through `Scope::new_raw_function`.

## Console output

Scripts get a `console` when the builder has a sink for it. Each `console.log`, `info`, `warn`, `error` or `debug` call sends one line, its arguments converted as `String(value)` converts them and joined by spaces, so `console.log(Symbol('tag'))` writes `Symbol(tag)`.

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

A Rust type becomes a JavaScript class through `HostData::class`. Its methods take the object's data as `&mut T` or `&T`, then plain Rust values, and every object of the type shares them.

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

`eval_module` runs a module under a name and reads the namespace object that holds its exports. It returns once the module's top-level await has finished. The name is the module's identity, so other modules import it by that name, and evaluating a name the engine already holds returns `EngineError::Failed` without running anything.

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

A `ModuleLoader` supplies the modules that scripts import. Its `resolve` turns an import's specifier into the module's name, and the engine calls `load` only for a name it doesn't hold, so each module loads once. A closure from a name to a `ModuleSource` is a loader that names modules by their specifiers. `ModuleSource::host` makes a module's exports from Rust values.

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

Each call into the engine ends by running the jobs it left, such as promise reactions. The first rejected promise that nothing handled by then fails the call as `EngineError::Thrown`, so an async function that throws can't fail unseen. Later ones in the same call are dropped. A host function returns work done elsewhere as a promise, and its `PromiseResolver` settles it from any thread. `await_promise` waits for a script's promise and reads its value, with `wait()` in plain Rust or `.await` in async Rust.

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

These calls end by running the jobs, unless `EngineBuilder::auto_jobs(false)` leaves them to `run_jobs`:

| Call | Jobs run |
|---|---|
| `run`, `eval`, `eval_to_string`, `eval_with`, `call` | After the script or the call, before its result is read, and after any reader |
| `eval_module`, `eval_module_with` | After the module and while its top-level await waits, then after the reader |
| `scope` | After the closure |
| `collect_garbage` | After the collection, so finalization callbacks have run |
| `run_jobs` | Until none is left, whatever `auto_jobs` says |
| `await_promise` and its `wait()` or `.await` | Until the promise settles, whatever `auto_jobs` says, then after the reader |

Builders and setters such as `set_time_zone` run no JavaScript and leave the jobs alone.

See the [host API reference](https://docs.rs/sandbolt) for the other embedding methods.
