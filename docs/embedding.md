# Embedding Sandbolt

## Starting an engine

`Engine::new()` starts an engine with a 64 MiB heap, a 1 MiB stack budget and the system's clock. `Engine::builder()` sets the limits and what the engine takes from its host: a clock, a seed or a generator for `Math.random`, a time zone and a locale.

```rust
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .heap_limit(16 << 20)
        .stack_limit(256 << 10)
        .random_seed(42)
        .time_zone("UTC")
        .build()?;
    let hours = engine.eval_to_string("new Date(0).getHours()", EvalOptions::default())?;
    assert_eq!(hours, "0");
    Ok(())
}
```

## Time

The engine reads the time from a `Clock`: wall time for `Date`, `Temporal.Now` and `performance.timeOrigin`, and monotonic time for `performance.now` and the timeouts of `Atomics.wait` and `Atomics.waitAsync`. `SystemClock` is the default. Give `EngineBuilder::clock` your own to make runs repeat, or `FixedClock` to stop time at one instant.

```rust
use std::time::{Duration, UNIX_EPOCH};

use sandbolt::{Engine, EngineError, EvalOptions, FixedClock};

fn main() -> Result<(), EngineError> {
    let noon = UNIX_EPOCH + Duration::from_secs(1_767_268_800);
    let mut engine = Engine::builder()
        .clock(FixedClock::new(noon))
        .time_zone("UTC")
        .build()?;
    let now = engine.eval_to_string("new Date().toISOString()", EvalOptions::default())?;
    assert_eq!(now, "2026-01-01T12:00:00.000Z");
    Ok(())
}
```

## Deadlines

`set_deadline` stops calls once a time has passed on the engine's clock, so a sandbox needs no watchdog thread, on wasm too. A script past it stops with no `catch` or `finally`, and the call returns `EngineError::DeadlineExceeded`. Later calls return it as well until the host sets another deadline or calls `clear_deadline`.

```rust
use std::time::Duration;

use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.set_deadline(Duration::from_millis(50));
    let looped = engine.eval("for (;;) {}", EvalOptions::default());
    assert!(matches!(looped, Err(EngineError::DeadlineExceeded { .. })));
    Ok(())
}
```

## WebAssembly

On wasm32-unknown-unknown the standard library has no clock, so an engine there starts only with one from the host. `build()` fails without it, and `SystemClock` isn't there. Read the page's `Date.now()` and `performance.now()` through imports, as the [wasm check](../crates/sandbolt-wasm-check/src/lib.rs) does. Other differences on that target:

- `Atomics.wait` throws a TypeError, since no other thread could wake it.
- `Math.random` starts from the same seed in every process unless the builder sets `random_seed` or `random`.
- Date uses UTC unless the builder sets `time_zone`.
- A panic aborts, so a panic in a host callback traps the instance instead of stopping the script.

## Exceptions

An uncaught JavaScript exception returns `EngineError::Thrown` to Rust, with the error's name, message and stack frames.

```rust
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::builder()
        .heap_limit(4 * 1024 * 1024)
        .stack_limit(256 * 1024)
        .build()?;

    let err = engine.eval_to_string(
        "throw new TypeError('bad input')",
        EvalOptions::default(),
    );
    let Err(EngineError::Thrown(exception)) = err else {
        panic!("expected a throw, got {err:?}");
    };
    assert_eq!(exception.name, "TypeError");
    assert_eq!(exception.message, "bad input");
    assert_eq!(exception.to_string(), "TypeError: bad input");

    Ok(())
}
```

Running out of stack throws a RangeError that a script can catch. If it doesn't, the call returns `EngineError::StackOverflow`, so a host can tell the limit from a RangeError the script threw itself. Each limit's error, `OutOfMemory`, `StackOverflow`, `DeadlineExceeded` and `Interrupted`, carries the frames where the script stopped, at most ten whatever the script sets `Error.stackTraceLimit` to, and none where no script ran.

## Running out of memory

A call that reaches the heap cap ends with `EngineError::OutOfMemory`. No `catch` or `finally` runs, and the engine stays usable. `EngineBuilder::catchable_out_of_memory(true)` gives scripts the `InternalError: out of memory` to catch instead, and `out_of_memory_count` still tells the host that a call ran out. It counts each refused allocation once, including one the system allocator refused below the cap, and a script that throws the caught error again doesn't add to it.

```rust
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    let refused = engine.eval("try { new ArrayBuffer(1e9); } catch {}", EvalOptions::default());
    assert!(matches!(refused, Err(EngineError::OutOfMemory { .. })));

    let mut engine = Engine::builder().catchable_out_of_memory(true).build()?;
    let before = engine.out_of_memory_count();
    engine.eval("try { new ArrayBuffer(1e9); } catch {}", EvalOptions::default())?;
    assert_eq!(engine.out_of_memory_count(), before + 1);
    Ok(())
}
```

## Calling Rust from JavaScript

This script calls the Rust function `add` twice. The host reads the result as a `Vec<f64>` before the scope closes.

```rust
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.scope(|scope| {
        let add = scope.new_function("add", 2, |scope, call| {
            let a: f64 = scope.arg(call.args, 0)?;
            let b: f64 = scope.arg(call.args, 1)?;
            scope.to_js(a + b)
        })?;
        scope.define_global("add", add)
    })?;

    let sums = engine.eval_with("[add(1, 2), add(3, 4)]", EvalOptions::default(), |scope, list| {
        scope.from_js::<Vec<f64>>(list)
    })?;
    assert_eq!(sums, [3.0, 7.0]);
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

    let again = engine.eval_module::<()>("rates.js", "export const rate = 0.3;");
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
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
    engine.scope(|scope| {
        let lookup = scope.new_function("lookup", 1, |scope, call| {
            let key: String = scope.arg(call.args, 0)?;
            let (promise, resolver) = scope.new_promise()?;
            std::thread::spawn(move || resolver.resolve(key.len() as u32));
            Ok(promise)
        })?;
        scope.define_global("lookup", lookup)
    })?;
    let source = "(async () => (await lookup('abc')) * 2)()";
    let promise = engine.eval_with(source, EvalOptions::default(), |scope, p| scope.persist(p))?;
    let n: u32 = engine.await_promise(promise).wait()?;
    assert_eq!(n, 6);
    Ok(())
}
```

These calls end by running the jobs, unless `EngineBuilder::auto_jobs(false)` leaves them to `run_jobs`:

| Call | Jobs run |
|---|---|
| `eval`, `eval_to_string`, `execute` | After the script |
| `eval_with`, `execute_with` | After the script, before the reader sees the result, and after the reader |
| `eval_module`, `eval_module_with` | After the module and while its top-level await waits, then after the reader |
| `scope` | After the closure |
| `collect_garbage` | After the collection, so finalization callbacks have run |
| `run_jobs` | Until none is left, whatever `auto_jobs` says |
| `await_promise` and its `wait()` or `.await` | Until the promise settles, whatever `auto_jobs` says, then after the reader |

Builders and setters such as `set_time_zone` run no JavaScript and leave the jobs alone.

See the [host API reference](https://docs.rs/sandbolt) for the other embedding methods.
