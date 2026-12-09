# Embedding Sandbolt

## Exceptions

An uncaught JavaScript exception returns `EngineError::Thrown` to Rust, with the error's name, message and stack frames.

```rust
use sandbolt::{EngineError, EngineLimits, EvalOptions, JsEngine};

fn main() -> Result<(), EngineError> {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 4 * 1024 * 1024,
        stack_bytes: 256 * 1024,
    })?;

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

Running out of stack throws a RangeError that a script can catch. If it doesn't, the call returns `EngineError::StackOverflow`, so a host can tell the limit from a RangeError the script threw itself.

## Running out of memory

A script that reaches the heap cap gets `InternalError: out of memory`, which it can catch. `out_of_memory_count` still tells the host that a call ran out of memory. It counts each refused allocation once, including one the system allocator refused below the cap, and a script that throws the caught error again doesn't add to it.

```rust
use sandbolt::{EngineError, EngineLimits, EvalOptions, JsEngine};

fn main() -> Result<(), EngineError> {
    let mut engine = JsEngine::new(EngineLimits::default())?;
    let before = engine.out_of_memory_count();
    engine.eval("try { new ArrayBuffer(1e9); } catch {}", EvalOptions::default())?;
    assert_eq!(engine.out_of_memory_count(), before + 1);
    Ok(())
}
```

## Calling Rust from JavaScript

This script calls the Rust function `add` twice. The host reads the result as a `Vec<f64>` before the scope closes.

```rust
use sandbolt::{EngineError, EngineLimits, EvalOptions, JsEngine};

fn main() -> Result<(), EngineError> {
    let mut engine = JsEngine::new(EngineLimits::default())?;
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
