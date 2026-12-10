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

## Native stack

The engine keeps its own stacks for script calls, capped by `stack_limit`. Some of its work still nests on the native stack of the thread that calls it: a built-in calling back into script, such as a getter or an `Array.prototype.map` callback, and the parsing and compiling of nested source, such as a deep `eval`. `native_stack_limit` caps that native stack below the host's call, 768 KiB unless set, and past it a script gets a RangeError. Callbacks nest at most 64 deep whatever the cap.

The default leaves room on a 1 MiB stack, so a host on wasm32's default stack or on a 2 MiB thread can keep it. Lower it on a smaller stack. Raise it on a bigger one for more nesting in an unoptimized build, or on wasm32. Elsewhere, source that nests deeper than the cap allows is parsed on a helper thread with its own stack, up to the depth limit.

```rust
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    // On a thread with 512 KiB of stack.
    let mut engine = Engine::builder().native_stack_limit(256 << 10).build()?;
    let script = "function f() { return [0].map(f) } try { f() } catch (e) { e.name }";
    assert_eq!(engine.eval_to_string(script, EvalOptions::default())?, "RangeError");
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

## WebAssembly

On wasm32-unknown-unknown the standard library has no clock, so an engine there starts only with one from the host. `build()` fails without it, and `SystemClock` isn't there. Read the page's `Date.now()` and `performance.now()` through imports, as the [wasm check](../crates/sandbolt-wasm-check/src/lib.rs) does. Other differences on that target:

- `Atomics.wait` throws a TypeError, since no other thread could wake it.
- `Math.random` starts from the same seed in every process unless the builder sets `random_seed` or `random`.
- Date uses UTC unless the builder sets `time_zone`.
- A panic aborts, so a panic in a host callback traps the instance instead of stopping the script.
- There are no threads, so source that nests deeper than `native_stack_limit` allows gets a RangeError rather than moving to a helper thread. An unoptimized build defaults to 576 KiB, since its wasm frames also take the JavaScript engine's own stack.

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

Running out of stack throws a RangeError that a script can catch. If it doesn't, the call returns `EngineError::StackOverflow` with the frames where the stack ran out, so a host can tell the limit from a RangeError the script threw itself.

## Running out of memory

A script that reaches the heap cap gets `InternalError: out of memory`, which it can catch. `out_of_memory_count` still tells the host that a call ran out of memory. It counts each refused allocation once, including one the system allocator refused below the cap, and a script that throws the caught error again doesn't add to it.

```rust
use sandbolt::{Engine, EngineError, EvalOptions};

fn main() -> Result<(), EngineError> {
    let mut engine = Engine::new()?;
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

See the [host API reference](https://docs.rs/sandbolt) for the other embedding methods.
