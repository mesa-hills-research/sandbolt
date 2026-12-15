use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;
use crate::ledger::HeapLedger;
use crate::object::ErrorKind;
use crate::object::SharedBufferBacking;
use crate::value::ValueKind;
use crate::vm::MiniOp;
use crate::{Abrupt, EngineLimits, Runtime};

#[test]
fn async_waits_deliver_only_on_the_owning_engine() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_can_block(false);
    engine.run_jobs().unwrap();
    engine
        .eval(
            "var shared = new SharedArrayBuffer(4); var results = [];
        for (let i = 0; i < 32; i++) {
            let wait = Atomics.waitAsync(new Int32Array(shared), 0, 0);
            if (!wait.async) throw 'expected promise';
            wait.value.then(value => results.push(i + value));
        }",
            EvalOptions::default(),
        )
        .unwrap();
    let backing = {
        let realm = engine.default_realm();
        engine.runtime_mut().with_scope(realm, |ctx| {
            let shared = global(ctx, "shared");
            let id = ctx.object_id(shared).unwrap();
            buffer::shared(ctx.heap(), id).unwrap().clone()
        })
    };
    engine
        .eval("shared = null;", EvalOptions::default())
        .unwrap();
    engine.collect_garbage();
    engine.run_jobs().unwrap();
    assert!(engine.runtime().has_pending_async_waits());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let backing = &backing;
            scope.spawn(move || {
                for _ in 0..8 {
                    assert_eq!(backing.notify(0, 1), 1);
                }
            });
        }
    });
    let read = |engine: &mut JsEngine| {
        engine
            .eval_to_string("results.join(',')", EvalOptions::default())
            .unwrap()
    };
    assert_eq!(read(&mut engine), "");
    engine.run_jobs().unwrap();
    assert!(!engine.runtime().has_pending_async_waits());
    assert_eq!(backing.notify(0, 1), 0);
    let expected = (0..32)
        .map(|i| format!("{i}ok"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(read(&mut engine), expected);
}

#[test]
fn many_async_waits_settle_in_time_linear_in_their_number() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    // It needs collections only at their normal pace.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let started = Instant::now();
    engine
        .eval(
            "var cells = new Int32Array(new SharedArrayBuffer(8)), settled = 0;\n\
             for (let i = 0; i < 20000; i++)\n\
                 Atomics.waitAsync(cells, 0, 0).value.then(() => settled++);",
            EvalOptions::default(),
        )
        .unwrap();
    for _ in 0..100 {
        engine.run_jobs().unwrap();
    }
    assert!(engine.runtime().has_pending_async_waits());
    let notified = engine.eval_to_string("Atomics.notify(cells, 0)", EvalOptions::default());
    assert_eq!(notified, Ok("20000".into()));
    engine.run_jobs().unwrap();
    assert!(!engine.runtime().has_pending_async_waits());
    let settled = engine.eval_to_string("settled", EvalOptions::default());
    assert_eq!(settled, Ok("20000".into()));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn queueing_async_wait_results_polls_for_a_stop() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let notified = engine.eval_to_string(
        "var cells = new Int32Array(new SharedArrayBuffer(8));\n\
         for (let i = 0; i < 2000; i++) Atomics.waitAsync(cells, 0, 0);\n\
         Atomics.notify(cells, 0)",
        EvalOptions::default(),
    );
    assert_eq!(notified, Ok("2000".into()));
    engine.set_interrupt_handler(Some(Box::new(|| true)));
    // The stop comes while the results are queued, before any job runs.
    assert_eq!(engine.runtime_mut().run_one_job(), Err(Abrupt::Interrupted));
    assert!(engine.runtime().has_pending_async_waits());
    engine.set_interrupt_handler(None);
    engine.run_jobs().unwrap();
    assert!(!engine.runtime().has_pending_async_waits());
}

/// A buffer with room for `bytes` and its backing.
fn shared_backing(ledger: &HeapLedger, bytes: usize) -> std::sync::Arc<SharedBufferBacking> {
    let mut buffer = crate::object::SharedArrayBufferData::reserve(ledger, bytes, None).unwrap();
    while buffer.clear_more(usize::MAX) != 0 {}
    buffer.backing.clone()
}

fn wait_at(
    backing: &std::sync::Arc<SharedBufferBacking>,
    ledger: &HeapLedger,
    offset: usize,
) -> crate::object::AsyncWait {
    backing
        .wait_async(ledger, offset, 4, 0, None, None)
        .unwrap()
        .ok()
        .unwrap()
}

/// The waiters' storage is charged byte for byte, a notify or a
/// cancellation leaves it as it is, and the next wait shrinks what a
/// quarter or less of it uses.
#[test]
fn waiter_storage_is_charged_exactly_and_only_a_wait_resizes_it() {
    let ledger = HeapLedger::new(1 << 24, 64).unwrap();
    let base = ledger.used_bytes();
    let backing = shared_backing(&ledger, 64);
    let base = ledger.used_bytes().max(base);
    let mut waits: Vec<_> = (0..1000)
        .map(|i| wait_at(&backing, &ledger, 4 * (i % 16)))
        .collect();
    let (waiting, bytes, charged, _) = backing.waiter_bookkeeping();
    assert_eq!((waiting, charged), (1000, bytes));
    for (cell, count) in [(0, 30), (1, 63), (2, 1), (3, 62)] {
        assert_eq!(backing.notify(4 * cell, count), count);
        assert_eq!(backing.waiter_bookkeeping().1, bytes);
    }
    waits.truncate(200);
    let (waiting, after, charged, _) = backing.waiter_bookkeeping();
    assert!(waiting < 200, "{waiting}");
    assert_eq!((after, charged), (bytes, bytes));
    waits.push(wait_at(&backing, &ledger, 4));
    let (waiting, shrunk, charged, _) = backing.waiter_bookkeeping();
    assert!(shrunk < bytes / 2, "{shrunk} of {bytes}");
    assert_eq!(charged, shrunk);
    for cell in 0..16 {
        backing.notify(4 * cell, usize::MAX);
    }
    assert_eq!(
        backing.waiter_bookkeeping(),
        (0, 0, 0, backing.waiter_bookkeeping().3)
    );
    drop(waits);
    assert!(waiting > 0);
    assert_eq!(ledger.used_bytes(), base);
}

/// Waits and notifies that come and go at the same pace don't make the
/// storage resize, whether they keep to one location or move among many.
#[test]
fn alternating_waits_and_notifies_resize_nothing() {
    let ledger = HeapLedger::new(1 << 24, 64).unwrap();
    let backing = shared_backing(&ledger, 256);
    // Seventeen locations fill more than half of a table of 32.
    let mut waits: Vec<_> = (0..16).map(|i| wait_at(&backing, &ledger, 4 * i)).collect();
    waits.extend((0..10).map(|_| wait_at(&backing, &ledger, 100)));
    let resized = backing.waiter_bookkeeping().3;
    for _ in 0..5 {
        for location in [3, 11] {
            assert_eq!(backing.notify(4 * location, 1), 1);
        }
        for location in [3, 11] {
            waits.push(wait_at(&backing, &ledger, 4 * location));
        }
    }
    for _ in 0..100 {
        waits.push(wait_at(&backing, &ledger, 100));
        assert_eq!(backing.notify(100, 1), 1);
    }
    let (waiting, bytes, charged, now) = backing.waiter_bookkeeping();
    assert_eq!((waiting, now), (26, resized));
    assert_eq!(charged, bytes);
}

/// A failed allocation while starting a wait must leave existing waiters
/// and their charges intact even if storage grows, shrinks, or gets
/// renumbered.
#[test]
fn a_wait_that_cant_get_room_leaves_the_waiters_as_they_were() {
    let mut refused = 0;
    for k in 0..12 {
        let ledger = HeapLedger::new(1 << 24, 64).unwrap();
        let base = ledger.used_bytes();
        let backing = shared_backing(&ledger, 256);
        let base = ledger.used_bytes().max(base);
        let mut waits: Vec<_> = (0..40)
            .map(|i| wait_at(&backing, &ledger, 4 * (i % 3)))
            .collect();
        // Leave 13 of 40 waiters at one location. Starting waits at new
        // locations then forces the queue table to grow.
        assert_eq!(backing.notify(0, usize::MAX), 14);
        assert_eq!(backing.notify(4, usize::MAX), 13);
        let mut live = 13;
        for offset in [8, 12, 16, 20, 24, 28, 32, 36] {
            ledger.fail_after(Some(k));
            let started = backing.wait_async(&ledger, offset, 4, 0, None, None);
            ledger.fail_after(None);
            match started {
                Ok(Ok(wait)) => {
                    waits.push(wait);
                    live += 1;
                }
                _ => refused += 1,
            }
            let (waiting, bytes, charged, _) = backing.waiter_bookkeeping();
            assert_eq!(
                (waiting, charged),
                (live, bytes),
                "failpoint {k} at {offset}"
            );
        }
        let mut woken = 0;
        for offset in (0..40).step_by(4) {
            woken += backing.notify(offset, usize::MAX);
        }
        assert_eq!(woken, live);
        assert_eq!(backing.waiter_bookkeeping().1, 0);
        drop(waits);
        assert_eq!(ledger.used_bytes(), base, "failpoint {k}");
    }
    assert!(refused > 0);
}

/// Engines on different heaps share a buffer's waiter storage. Each pays
/// for the storage its waits add. All charges end when the last waiter
/// leaves even if the engine that grew the storage stopped waiting first.
#[test]
fn engines_on_two_heaps_share_the_waiter_storage() {
    let first = HeapLedger::new(1 << 24, 64).unwrap();
    let second = HeapLedger::new(1 << 24, 64).unwrap();
    let (first_base, second_base) = (first.used_bytes(), second.used_bytes());
    let backing = shared_backing(&first, 64);
    let first_base = first.used_bytes().max(first_base);
    let early: Vec<_> = (0..20)
        .map(|i| wait_at(&backing, &first, 4 * (i % 4)))
        .collect();
    let late: Vec<_> = (0..200)
        .map(|i| wait_at(&backing, &second, 4 * (i % 8)))
        .collect();
    assert!(first.used_bytes() > first_base && second.used_bytes() > second_base);
    // The first engine's waits end, as when it's dropped. The second
    // engine's waits outgrew the storage the first engine's paid for, so
    // the first heap holds nothing more.
    drop(early);
    assert_eq!(first.used_bytes(), first_base);
    let (waiting, bytes, charged, _) = backing.waiter_bookkeeping();
    assert_eq!((waiting, charged), (200, bytes));
    // Storage the second engine's waits made smaller again is charged to
    // the heap of the wait that shrank it.
    assert_eq!(backing.notify(0, usize::MAX), 25);
    for offset in (4..32).step_by(4) {
        backing.notify(offset, 24);
    }
    let shrinking = wait_at(&backing, &first, 0);
    let (waiting, shrunk, charged, _) = backing.waiter_bookkeeping();
    assert!(shrunk < bytes / 2, "{shrunk} of {bytes}");
    assert_eq!(charged, shrunk);
    assert!(first.used_bytes() > first_base + shrunk / 2);
    assert!(waiting > 0);
    drop(shrinking);
    for offset in (0..32).step_by(4) {
        backing.notify(offset, usize::MAX);
    }
    drop(late);
    assert_eq!(backing.waiter_bookkeeping().1, 0);
    assert_eq!(first.used_bytes(), first_base);
    assert_eq!(second.used_bytes(), second_base);
}

/// A notify looks only at the waiters it wakes, however many woke before
/// it and whatever waits at other locations.
#[test]
fn notifying_waiters_one_at_a_time_looks_at_each_once() {
    use crate::object::SharedArrayBufferData;
    let ledger = HeapLedger::new(1 << 22, 64).unwrap();
    for locations in [1, 3] {
        let mut buffer = SharedArrayBufferData::reserve(&ledger, 16, None).unwrap();
        while buffer.clear_more(usize::MAX) != 0 {}
        let backing = buffer.backing.clone();
        let waits: Vec<_> = (0..300)
            .map(|i| {
                let offset = 4 * (i % locations);
                backing
                    .wait_async(&ledger, offset, 4, 0, None, None)
                    .unwrap()
                    .ok()
                    .unwrap()
            })
            .collect();
        let mut woken = 0;
        while backing.notify(0, 1) == 1 {
            woken += 1;
        }
        assert_eq!(woken, 300 / locations);
        assert_eq!(backing.waiters_looked_at(), woken);
        assert_eq!(backing.waiter_bookkeeping().0, 300 - woken);
        for offset in (4..4 * locations).step_by(4) {
            assert_eq!(backing.notify(offset, usize::MAX), 100);
        }
        assert_eq!(backing.waiters_looked_at(), 300);
        assert_eq!(backing.waiter_bookkeeping().1, 0);
        drop(waits);
    }
}

#[test]
fn an_engine_with_waits_gives_back_all_it_charged() {
    use crate::api::{EvalOptions, JsEngine};
    let limits = EngineLimits::default();
    let bare = HeapLedger::new(limits.heap_bytes, (limits.heap_bytes / 32).min(4096))
        .unwrap()
        .used_bytes();
    let ledger = HeapLedger::new(limits.heap_bytes, (limits.heap_bytes / 32).min(4096)).unwrap();
    let mut engine = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
    engine
        .eval(
            "var cells = new Int32Array(new SharedArrayBuffer(8));\n\
             for (let i = 0; i < 300; i++) Atomics.waitAsync(cells, i % 2, 0, i % 3 ? 1e9 : Infinity);\n\
             Atomics.notify(cells, 0, 100);",
            EvalOptions::default(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    engine
        .eval("Atomics.notify(cells, 1, 50)", EvalOptions::default())
        .unwrap();
    assert!(engine.runtime().has_pending_async_waits());
    drop(engine);
    assert_eq!(ledger.used_bytes(), bare);
}

#[test]
fn async_waits_settle_in_the_order_notifies_woke_them() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "var cells = new Int32Array(new SharedArrayBuffer(8)), order = [];\n\
             for (let i = 0; i < 4; i++)\n\
                 for (let cell = 0; cell < 2; cell++)\n\
                     Atomics.waitAsync(cells, cell, 0).value.then(() => order.push(cell + ':' + i));",
            EvalOptions::default(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    let notified = engine.eval_to_string(
        "[Atomics.notify(cells, 1, 3), Atomics.notify(cells, 0), Atomics.notify(cells, 1)]",
        EvalOptions::default(),
    );
    assert_eq!(notified, Ok("3,4,1".into()));
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.eval_to_string("order.join()", EvalOptions::default()),
        Ok("1:0,1:1,1:2,0:0,0:1,0:2,0:3,1:3".into())
    );
}

fn runtime() -> Runtime {
    let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
    runtime.install_builtins(runtime.default_realm()).unwrap();
    runtime
}

fn global<'s>(ctx: &mut ExecCtx<'_, 's>, name: &str) -> Handle<'s> {
    let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
    get(ctx, global, name)
}

fn root<'s>(ctx: &mut ExecCtx<'_, 's>, value: Value) -> Handle<'s> {
    ctx.root(value).unwrap()
}

fn get<'s>(ctx: &mut ExecCtx<'_, 's>, obj: Handle<'s>, name: &str) -> Handle<'s> {
    let value = named(ctx, obj, name).unwrap();
    root(ctx, value)
}

fn length<'s>(ctx: &mut ExecCtx<'_, 's>, obj: Handle<'s>) -> usize {
    named(ctx, obj, "length").unwrap().as_number().unwrap() as usize
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, name: &str, args: &[Handle<'s>]) -> Handle<'s> {
    let ctor = global(ctx, name);
    let args = ctx.args(args).unwrap();
    let result = call::construct(ctx, ctor, args, ctor).unwrap();
    root(ctx, result)
}

fn invoke<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    receiver: Handle<'s>,
    name: &str,
    args: &[Handle<'s>],
) -> JsResult<Value> {
    let callee = get(ctx, receiver, name);
    let args = ctx.args(args)?;
    call::call(ctx, callee, receiver, args)
}

fn call_method<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    receiver: Handle<'s>,
    name: &str,
    args: &[Handle<'s>],
) -> Handle<'s> {
    let result = invoke(ctx, receiver, name, args).unwrap();
    root(ctx, result)
}

fn text(ctx: &ExecCtx<'_, '_>, value: Value) -> String {
    let ValueKind::String(id) = value.decode() else {
        panic!("Expected a string: {value:?}");
    };
    String::from_utf16(&ctx.heap().string_units(id).collect::<Vec<_>>()).unwrap()
}

fn number_prop<'s>(ctx: &mut ExecCtx<'_, 's>, obj: Handle<'s>, prop: &str) -> f64 {
    named(ctx, obj, prop).unwrap().as_number().unwrap()
}

fn error(ctx: &mut ExecCtx<'_, '_>, result: JsResult<Value>, kind: ErrorKind) {
    assert_eq!(result, Err(Abrupt::Thrown));
    let (exc, oom) = ctx.take_exception().unwrap();
    assert!(!oom);
    let ObjectData::Error(exc) = &ctx.heap().object(exc.as_object().unwrap()).data else {
        panic!("Missing Error payload");
    };
    assert_eq!(exc.kind, kind);
}

fn buffer<'s>(ctx: &mut ExecCtx<'_, 's>, class: &str, len: usize, max: usize) -> Handle<'s> {
    let size = root(ctx, number(len));
    let options = ctx.new_object().unwrap();
    put(
        ctx,
        options,
        "maxByteLength",
        number(max),
        PropFlags::DEFAULT_DATA,
    )
    .unwrap();
    construct(ctx, class, &[size, options])
}

fn resize_during<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    buffer: Handle<'s>,
    size: usize,
    returns: Value,
) -> Handle<'s> {
    let resize = get(ctx, buffer, "resize");
    let len = root(ctx, number(size));
    let result = root(ctx, returns);
    let constants = ctx.args(&[resize, buffer, len, result]).unwrap();
    let f = ctx
        .new_bytecode(
            &[
                MiniOp::Constant(0),
                MiniOp::Constant(1),
                MiniOp::Constant(2),
                MiniOp::Call(1),
                MiniOp::Pop,
                MiniOp::Constant(3),
                MiniOp::Return,
            ],
            constants,
            Args::empty(),
            false,
        )
        .unwrap();
    let obj = ctx.new_object().unwrap();
    put(ctx, obj, "valueOf", ctx.get(f), PropFlags::DEFAULT_DATA).unwrap();
    obj
}

#[test]
fn transfer_moves_bytes_and_detach_releases_capacity() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let buf = buffer(ctx, "ArrayBuffer", 5000, 8192);
        let view = construct(ctx, "Uint8Array", &[buf]);
        let view_id = ctx.object_id(view).unwrap();
        let buf_id = ctx.object_id(buf).unwrap();
        let byte = root(ctx, Value::int32(0x42));
        typed_array_set_index(ctx, view_id, Some(5), byte).unwrap();
        let size = root(ctx, Value::int32(32));
        call_method(ctx, buf, "resize", &[size]);
        assert_eq!(length(ctx, view), 32);
        let size = root(ctx, Value::int32(8192));
        let transferred = call_method(ctx, buf, "transfer", &[size]);
        assert_eq!(named(ctx, buf, "detached").unwrap(), Value::bool(true));
        assert_eq!(number_prop(ctx, buf, "byteLength"), 0.0);
        assert_eq!(number_prop(ctx, buf, "maxByteLength"), 0.0);
        assert_eq!(typed_array_length(ctx.heap(), view_id), None);
        assert!(buffer::info(ctx.heap(), buf_id).unwrap().detached);
        assert_eq!(number_prop(ctx, transferred, "byteLength"), 8192.0);
        let bytes = construct(ctx, "Uint8Array", &[transferred]);
        let bytes = ctx.object_id(bytes).unwrap();
        assert_eq!(
            typed_array_get_index(ctx, bytes, 5).unwrap().as_number(),
            Some(66.0)
        );
        assert_eq!(
            typed_array_get_index(ctx, bytes, 8191).unwrap().as_number(),
            Some(0.0)
        );
        let fixed = call_method(ctx, transferred, "transferToFixedLength", &[]);
        assert_eq!(named(ctx, fixed, "resizable").unwrap(), Value::bool(false));
        let fixed_id = ctx.object_id(fixed).unwrap();
        let before = ctx.heap().ledger.used_bytes();
        detach_array_buffer(ctx, fixed_id).unwrap();
        assert_eq!(ctx.heap().ledger.used_bytes(), before - 8192);
        detach_array_buffer(ctx, fixed_id).unwrap();
        assert_eq!(ctx.heap().ledger.used_bytes(), before - 8192);
    });
}

#[test]
fn buffer_allocations_obey_the_heap_cap_before_growing() {
    let limits = EngineLimits {
        heap_bytes: 512 * 1024,
        ..EngineLimits::default()
    };
    let mut rt = Runtime::new(limits).unwrap();
    rt.install_builtins(rt.default_realm()).unwrap();
    rt.with_scope(rt.default_realm(), |ctx| {
        let buf = buffer(ctx, "ArrayBuffer", 16, limits.heap_bytes);
        let large = root(ctx, number(limits.heap_bytes));
        for method in ["resize", "transfer"] {
            assert_eq!(invoke(ctx, buf, method, &[large]), Err(Abrupt::Thrown));
            assert!(ctx.take_exception().unwrap().1);
            assert_eq!(number_prop(ctx, buf, "byteLength"), 16.0);
        }
        let sab = global(ctx, "SharedArrayBuffer");
        let options = ctx.new_object().unwrap();
        put(
            ctx,
            options,
            "maxByteLength",
            ctx.get(large),
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        let zero = root(ctx, Value::int32(0));
        let args = ctx.args(&[zero, options]).unwrap();
        assert_eq!(call::construct(ctx, sab, args, sab), Err(Abrupt::Thrown));
        assert!(ctx.take_exception().unwrap().1);
        assert!(ctx.heap().ledger.peak_bytes() <= limits.heap_bytes);
    });
}

#[test]
fn buffer_size_limit_is_distinct_from_the_heap_cap() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let zero = root(ctx, Value::int32(0));
        let max = i32::MAX as usize;
        let excessive = root(ctx, number(max + 1));
        let options = ctx.new_object().unwrap();
        put(
            ctx,
            options,
            "maxByteLength",
            ctx.get(excessive),
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        for name in ["ArrayBuffer", "SharedArrayBuffer", "Uint8Array"] {
            let ctor = global(ctx, name);
            let args = ctx.args(&[excessive]).unwrap();
            let result = call::construct(ctx, ctor, args, ctor);
            error(ctx, result, ErrorKind::Range);
            if name != "Uint8Array" {
                let args = ctx.args(&[zero, options]).unwrap();
                let result = call::construct(ctx, ctor, args, ctor);
                error(ctx, result, ErrorKind::Range);
            }
        }
        let buf = buffer(ctx, "ArrayBuffer", 0, max);
        assert_eq!(number_prop(ctx, buf, "maxByteLength"), max as f64);
        let result = invoke(ctx, buf, "transferToImmutable", &[excessive]);
        error(ctx, result, ErrorKind::Range);
        assert_eq!(named(ctx, buf, "detached").unwrap(), Value::bool(false));
    });
}

#[test]
fn immutable_buffers_are_readable_through_all_views() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let source = buffer(ctx, "ArrayBuffer", 2, 4);
        let one = root(ctx, Value::int32(1));
        let nine = root(ctx, Value::int32(9));
        let view = construct(ctx, "Uint8Array", &[source]);
        let view_id = ctx.object_id(view).unwrap();
        assert!(typed_array_set_index(ctx, view_id, Some(1), nine).unwrap());
        put(
            ctx,
            source,
            "constructor",
            Value::NULL,
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        let slice = call_method(ctx, source, "sliceToImmutable", &[one]);
        let three = root(ctx, Value::int32(3));
        let transfer = call_method(ctx, source, "transferToImmutable", &[three]);
        assert_eq!(named(ctx, source, "detached").unwrap(), Value::bool(true));
        for (buf, index, length) in [(slice, 0, 1), (transfer, 1, 3)] {
            assert_eq!(named(ctx, buf, "immutable").unwrap(), Value::bool(true));
            assert_eq!(named(ctx, buf, "resizable").unwrap(), Value::bool(false));
            assert_eq!(number_prop(ctx, buf, "byteLength"), f64::from(length));
            let typed = construct(ctx, "Uint8Array", &[buf]);
            let typed_id = ctx.object_id(typed).unwrap();
            assert_eq!(
                typed_array_get_index(ctx, typed_id, index).unwrap(),
                ctx.get(nine)
            );
            assert!(!typed_array_set_index(ctx, typed_id, Some(index), one).unwrap());
            let data = construct(ctx, "DataView", &[buf]);
            let index = root(ctx, number(index));
            assert_eq!(
                invoke(ctx, data, "getUint8", &[index]).unwrap(),
                ctx.get(nine)
            );
            let result = invoke(ctx, data, "setUint8", &[index, one]);
            error(ctx, result, ErrorKind::Type);
            let atomics = global(ctx, "Atomics");
            assert_eq!(
                invoke(ctx, atomics, "load", &[typed, index]).unwrap(),
                ctx.get(nine)
            );
            let result = invoke(ctx, atomics, "store", &[typed, index, one]);
            error(ctx, result, ErrorKind::Type);
        }
    });
}

#[test]
fn concrete_arrays_use_their_intrinsics_and_numeric_conversions() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let n = root(ctx, Value::int32(2));
        let ab = global(ctx, "ArrayBuffer");
        let view_func = get(ctx, ab, "isView");
        let undefined = root(ctx, Value::UNDEFINED);
        let samples: [(TypedArrayKind, f64, f64); 10] = [
            (TypedArrayKind::Int8, 258.2, 2.0),
            (TypedArrayKind::Uint8, -1.0, 255.0),
            (TypedArrayKind::Uint8Clamped, 2.5, 2.0),
            (TypedArrayKind::Int16, 65_535.0, -1.0),
            (TypedArrayKind::Uint16, -1.0, 65_535.0),
            (TypedArrayKind::Int32, 4_294_967_295.0, -1.0),
            (TypedArrayKind::Uint32, -1.0, 4_294_967_295.0),
            (
                TypedArrayKind::Float16,
                1.0 + 3.0 / 2048.0,
                1.0 + 1.0 / 512.0,
            ),
            (TypedArrayKind::Float32, 1.0 + 2.0_f64.powi(-24), 1.0),
            (TypedArrayKind::Float64, -0.0, -0.0),
        ];
        for (kind, input, expected) in samples {
            ctx.with_scope(|ctx| {
                let ctor = global(ctx, kind.name());
                let proto = get(ctx, ctor, "prototype");
                assert_eq!(
                    property::get_prototype_of(ctx, ctor).unwrap(),
                    ctx.realm().created(family::TYPED_ARRAY_CTOR)
                );
                assert_eq!(
                    property::get_prototype_of(ctx, proto).unwrap(),
                    ctx.realm().created(family::TYPED_ARRAY_PROTO)
                );
                assert_eq!(
                    number_prop(ctx, ctor, "BYTES_PER_ELEMENT"),
                    kind.size() as f64
                );
                assert_eq!(
                    number_prop(ctx, proto, "BYTES_PER_ELEMENT"),
                    kind.size() as f64
                );
                let n = root(ctx, Value::int32(2));
                let arr = construct(ctx, kind.name(), &[n]);
                let obj = ctx.object_id(arr).unwrap();
                let input = root(ctx, Value::number(input));
                typed_array_set_index(ctx, obj, Some(1), input).unwrap();
                assert_eq!(
                    typed_array_get_index(ctx, obj, 1)
                        .unwrap()
                        .as_number()
                        .unwrap()
                        .to_bits(),
                    expected.to_bits()
                );
                assert_eq!(
                    call::call(ctx, ctor, arr, Args::empty()),
                    Err(Abrupt::Thrown)
                );
                ctx.take_exception();
            });
        }
        for (kind, unsigned) in [
            (TypedArrayKind::BigInt64, false),
            (TypedArrayKind::BigUint64, true),
        ] {
            let arr = construct(ctx, kind.name(), &[n]);
            let arr_obj = ctx.object_id(arr).unwrap();
            let args = ctx.args(&[arr]).unwrap();
            assert_eq!(
                call::call(ctx, view_func, undefined, args).unwrap(),
                Value::bool(true)
            );
            let input = ctx.new_string("18446744073709551615").unwrap();
            typed_array_set_index(ctx, arr_obj, Some(0), input).unwrap();
            let found = typed_array_get_index(ctx, arr_obj, 0).unwrap();
            if unsigned {
                let ValueKind::BigInt(id) = found.decode() else {
                    panic!("Expected a large BigInt");
                };
                assert_eq!(&*ctx.heap().bigints.get(id).unwrap().limbs, &[u32::MAX; 2]);
            } else {
                assert_eq!(found, Value::short_bigint(-1).unwrap());
            }
        }
    });
}

#[test]
fn float16_round_trips_and_rounds_without_float32_intermediates() {
    for bits in 0..=u16::MAX {
        let n = elements::from_half(bits);
        if n.is_nan() {
            assert_eq!(elements::to_half(n), 0x7e00);
        } else {
            assert_eq!(elements::to_half(n), bits);
        }
    }
    let tie = 1.0_f64 + 2.0_f64.powi(-11);
    let above = f64::from_bits(tie.to_bits() + 1);
    assert_eq!(elements::to_half(tie), 0x3c00);
    assert_eq!(elements::to_half(above), 0x3c01);
    assert_eq!(elements::to_half(2.0_f64.powi(-25)), 0);
    assert_eq!(elements::to_half(-2.0_f64.powi(-25)), 0x8000);
    assert_eq!(elements::to_half(65_520.0), 0x7c00);
    assert_eq!(elements::to_half(65_519.0), 0x7bff);
}

#[test]
fn data_view_rechecks_bounds_and_preserves_byte_order() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let buf = buffer(ctx, "ArrayBuffer", 8, 32);
        let zero = root(ctx, number(0));
        let two = root(ctx, number(2));
        let view = construct(ctx, "DataView", &[buf, two]);
        let n = root(ctx, Value::int32(0x3412));
        let little = root(ctx, Value::bool(true));
        call_method(ctx, view, "setUint16", &[zero, n, little]);
        assert_eq!(
            invoke(ctx, view, "getUint16", &[zero]).unwrap().as_number(),
            Some(0x1234 as f64)
        );
        assert_eq!(
            invoke(ctx, view, "getUint16", &[zero, little])
                .unwrap()
                .as_number(),
            Some(0x3412 as f64)
        );
        let one_half = root(ctx, Value::number(1.5));
        call_method(ctx, view, "setFloat16", &[two, one_half]);
        assert_eq!(
            invoke(ctx, view, "getUint16", &[two]).unwrap().as_number(),
            Some(0x3e00 as f64)
        );
        let shrink = resize_during(ctx, buf, 2, number(0));
        let result = invoke(ctx, view, "getInt8", &[shrink]);
        error(ctx, result, ErrorKind::Range);
        assert_eq!(number_prop(ctx, view, "byteLength"), 0.0);
        let grow = root(ctx, number(16));
        call_method(ctx, buf, "resize", &[grow]);
        assert_eq!(number_prop(ctx, view, "byteLength"), 14.0);
        let shrink = resize_during(ctx, buf, 1, number(0));
        let result = invoke(ctx, view, "setUint16", &[zero, shrink]);
        error(ctx, result, ErrorKind::Type);
        assert_eq!(number_prop(ctx, view, "byteLength"), 0.0);
        assert_eq!(number_prop(ctx, view, "byteOffset"), 0.0);
        call_method(ctx, buf, "resize", &[grow]);
        assert_eq!(number_prop(ctx, view, "byteOffset"), 2.0);
        let id = ctx.object_id(buf).unwrap();
        detach_array_buffer(ctx, id).unwrap();
        assert_eq!(number_prop(ctx, view, "byteLength"), 0.0);
        assert_eq!(number_prop(ctx, view, "byteOffset"), 0.0);
        let result = invoke(ctx, view, "getFloat16", &[zero]);
        error(ctx, result, ErrorKind::Type);
        assert_eq!(named(ctx, view, "buffer").unwrap(), ctx.get(buf));
    });
}

#[test]
fn typed_array_methods_use_snapshot_lengths_and_live_elements() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let buf = buffer(ctx, "ArrayBuffer", 4, 16);
        let view = construct(ctx, "Int8Array", &[buf]);
        let seven = root(ctx, number(7));
        call_method(ctx, view, "fill", &[seven]);
        let grow = resize_during(ctx, buf, 6, number(4));
        assert_eq!(invoke(ctx, view, "at", &[grow]).unwrap(), Value::UNDEFINED);
        let shrink = resize_during(ctx, buf, 2, Value::int32(-1));
        assert_eq!(
            invoke(ctx, view, "lastIndexOf", &[seven, shrink])
                .unwrap()
                .as_number(),
            Some(1.0)
        );
        let minus = root(ctx, Value::int32(-1));
        let changed = call_method(ctx, view, "with", &[minus, minus]);
        let text_value = invoke(ctx, changed, "join", &[]).unwrap();
        assert_eq!(text(ctx, text_value), "7,-1");
        let three = root(ctx, Value::int32(3));
        let ctor = global(ctx, "Int16Array");
        let arr = call_method(ctx, ctor, "of", &[three, seven, minus]);
        let sorted = call_method(ctx, arr, "toSorted", &[]);
        let text_value = invoke(ctx, sorted, "join", &[]).unwrap();
        assert_eq!(text(ctx, text_value), "-1,3,7");
        let text_value = invoke(ctx, arr, "join", &[]).unwrap();
        assert_eq!(text(ctx, text_value), "3,7,-1");
        let one = root(ctx, number(1));
        let sub = call_method(ctx, arr, "subarray", &[one]);
        assert_eq!(
            named(ctx, sub, "buffer").unwrap(),
            named(ctx, arr, "buffer").unwrap()
        );
        assert_eq!(number_prop(ctx, sub, "byteOffset"), 2.0);
    });
}

#[test]
fn typed_iteration_and_string_conversion_use_array_intrinsics() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let array_proto = root(ctx, Value::object(ctx.realm().array_proto));
        let three = root(ctx, number(3));
        let view = construct(ctx, "Int16Array", &[three]);
        assert_eq!(
            named(ctx, view, "toString").unwrap(),
            named(ctx, array_proto, "toString").unwrap()
        );
        let iteration = symbol(ctx, WellKnown::Iterator);
        assert_eq!(
            property::get_property(ctx, view, iteration).unwrap(),
            named(ctx, view, "values").unwrap()
        );
        put(ctx, array_proto, "keys", Value::UNDEFINED, method_flags()).unwrap();
        let iter = call_method(ctx, view, "keys", &[]);
        for i in 0..3 {
            let step = call_method(ctx, iter, "next", &[]);
            assert_eq!(named(ctx, step, "done").unwrap(), Value::bool(false));
            assert_eq!(number_prop(ctx, step, "value"), i as f64);
        }
        let step = call_method(ctx, iter, "next", &[]);
        assert_eq!(named(ctx, step, "done").unwrap(), Value::bool(true));
    });
}

#[test]
fn typed_slice_copies_overlapping_species_in_increasing_order() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let ctor = global(ctx, "Int32Array");
        let a = [10, 20, 30, 40, 50, 60].map(|i| root(ctx, Value::int32(i)));
        let ta = call_method(ctx, ctor, "of", &a);
        let buf = get(ctx, ta, "buffer");
        let byte_offset = root(ctx, number(8));
        let dest = construct(ctx, "Int32Array", &[buf, byte_offset]);
        let constants = ctx.args(&[dest]).unwrap();
        let ctor = ctx
            .new_bytecode(
                &[MiniOp::Constant(0), MiniOp::Return],
                constants,
                Args::empty(),
                true,
            )
            .unwrap();
        let pair = ctx.new_object().unwrap();
        let key = symbol(ctx, WellKnown::Species);
        define_data(ctx, pair, key, ctor, PropFlags::DEFAULT_DATA).unwrap();
        put(
            ctx,
            ta,
            "constructor",
            ctx.get(pair),
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        let start = root(ctx, number(1));
        let end = root(ctx, number(4));
        let result = call_method(ctx, ta, "slice", &[start, end]);
        assert_eq!(ctx.get(result), ctx.get(dest));
        let output = invoke(ctx, result, "join", &[]).unwrap();
        assert_eq!(text(ctx, output), "20,20,20,60");
    });
}

#[test]
fn same_type_copies_preserve_nan_payloads_but_loads_canonicalize() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let eight = root(ctx, number(8));
        let buf = construct(ctx, "ArrayBuffer", &[eight]);
        let view = construct(ctx, "DataView", &[buf]);
        let nan = ctx.new_string("0xfff8000000001234").unwrap();
        let zero = root(ctx, number(0));
        let yes = root(ctx, Value::bool(true));
        call_method(ctx, view, "setBigUint64", &[zero, nan, yes]);
        let ta = construct(ctx, "Float64Array", &[buf]);
        let copied = construct(ctx, "Float64Array", &[ta]);
        for arr in [ta, copied] {
            let id = ctx.object_id(arr).unwrap();
            let raw = invoke(ctx, arr, "at", &[zero]).unwrap();
            assert_eq!(raw.bits(), Value::number(f64::NAN).bits());
            let info = typed::data(ctx.heap(), id).unwrap();
            assert_eq!(typed::raw(ctx.heap(), info, 0), 0xfff8_0000_0000_1234);
        }
    });
}

/// Decoding base64 or hex text polls for a stop as it reads, in the pass
/// that sizes the result and in the one that fills it.
#[test]
fn decoding_base64_and_hex_polls_as_it_reads() {
    use crate::api::{EvalOptions, JsEngine};
    use crate::tests::Shared;

    let units = 1 << 22;
    for (text, code) in [
        ("'AAAA'", "Uint8Array.fromBase64(text).length"),
        ("'aa'", "Uint8Array.fromHex(text).length"),
        (
            "'AAAA'",
            "new Uint8Array(4 << 20).setFromBase64(text).written",
        ),
        ("'aa'", "new Uint8Array(4 << 20).setFromHex(text).written"),
    ] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let repeat = units / (text.len() - 2);
        engine
            .eval(
                &format!("var text = {text}.repeat({repeat});"),
                EvalOptions::default(),
            )
            .unwrap();
        let polls = Shared::new(0usize);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                false
            }
        })));
        let decoded = engine.eval_to_string(code, EvalOptions::default()).unwrap();
        assert_eq!(
            decoded.parse::<usize>().unwrap(),
            if text.len() == 6 {
                units / 4 * 3
            } else {
                units / 2
            }
        );
        assert!(
            polls.get() >= units / crate::string::POLL_UNITS,
            "{code}: {} polls",
            polls.get()
        );
    }
}

/// A stop while decoding base64 or hex text ends the call, wherever the
/// text runs out of units to read.
#[test]
fn a_stop_while_decoding_ends_the_call() {
    use crate::api::{EvalOptions, JsEngine};
    use crate::tests::Shared;

    for code in [
        "Uint8Array.fromBase64(base64)",
        "Uint8Array.fromHex(hex)",
        "new Uint8Array(4 << 20).setFromBase64(base64)",
        "new Uint8Array(4 << 20).setFromHex(hex)",
    ] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine
            .eval(
                "var base64 = 'AAAA'.repeat(1 << 20), hex = 'aa'.repeat(1 << 21);",
                EvalOptions::default(),
            )
            .unwrap();
        let polls = Shared::new(0usize);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                polls.get() >= 10
            }
        })));
        let result = engine.eval(code, EvalOptions::default());
        assert!(
            matches!(result, Err(crate::EngineError::Interrupted { .. })),
            "{code}: {result:?}"
        );
    }
}

#[test]
fn base64_and_hex_enforce_alphabet_chunk_and_target_bounds() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let ctor = global(ctx, "Uint8Array");
        let input = ctx.new_string("00FFfe").unwrap();
        let view = call_method(ctx, ctor, "fromHex", &[input]);
        let str = invoke(ctx, view, "toHex", &[]).unwrap();
        assert_eq!(text(ctx, str), "00fffe");
        let str = invoke(ctx, view, "toBase64", &[]).unwrap();
        assert_eq!(text(ctx, str), "AP/+");
        let options = ctx.new_object().unwrap();
        let url = ctx.new_string("base64url").unwrap();
        put(
            ctx,
            options,
            "alphabet",
            ctx.get(url),
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        let str = invoke(ctx, view, "toBase64", &[options]).unwrap();
        assert_eq!(text(ctx, str), "AP_-");
        let strict = ctx.new_string("strict").unwrap();
        put(
            ctx,
            options,
            "lastChunkHandling",
            ctx.get(strict),
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        let invalid = ctx.new_string("Zh==").unwrap();
        let result = invoke(ctx, ctor, "fromBase64", &[invalid, options]);
        error(ctx, result, ErrorKind::Syntax);
        let input = ctx.new_string(" Zm9v  X").unwrap();
        let result = call_method(ctx, view, "setFromBase64", &[input, options]);
        assert_eq!(number_prop(ctx, result, "read"), 5.0);
        assert_eq!(number_prop(ctx, result, "written"), 3.0);
        let str = invoke(ctx, view, "toHex", &[]).unwrap();
        assert_eq!(text(ctx, str), "666f6f");
        let invalid = ctx.new_string("ffzz").unwrap();
        let result = invoke(ctx, view, "setFromHex", &[invalid]);
        error(ctx, result, ErrorKind::Syntax);
        let str = invoke(ctx, view, "toHex", &[]).unwrap();
        assert_eq!(text(ctx, str), "ff6f6f");
        let stop = ctx.new_string("stop-before-partial").unwrap();
        put(
            ctx,
            options,
            "lastChunkHandling",
            ctx.get(stop),
            PropFlags::DEFAULT_DATA,
        )
        .unwrap();
        let partial = ctx.new_string("Zm9v YQ=").unwrap();
        let out = call_method(ctx, ctor, "fromBase64", &[partial, options]);
        let str = invoke(ctx, out, "toHex", &[]).unwrap();
        assert_eq!(text(ctx, str), "666f6f");
    });
}

#[test]
fn atomics_rw_validates_views_and_returns_unwrapped_store_value() {
    let mut rt = runtime();
    rt.with_scope(rt.default_realm(), |ctx| {
        let atomics = global(ctx, "Atomics");
        let one = root(ctx, number(1));
        let zero = root(ctx, number(0));
        let input = root(ctx, Value::int32(258));
        let ta = construct(ctx, "Int8Array", &[one]);
        assert_eq!(
            invoke(ctx, atomics, "store", &[ta, zero, input])
                .unwrap()
                .as_number(),
            Some(258.0)
        );
        for (name, value, old) in [
            ("add", 3, 2),
            ("sub", 2, 5),
            ("or", 12, 3),
            ("xor", 8, 15),
            ("and", 3, 7),
            ("exchange", -6, 3),
        ] {
            let n = root(ctx, Value::int32(value));
            assert_eq!(
                invoke(ctx, atomics, name, &[ta, zero, n])
                    .unwrap()
                    .as_number(),
                Some(old as f64)
            );
        }
        let neg6 = root(ctx, Value::int32(-6));
        assert_eq!(
            invoke(ctx, atomics, "compareExchange", &[ta, zero, neg6, one])
                .unwrap()
                .as_number(),
            Some(-6.0)
        );
        assert_eq!(
            invoke(ctx, atomics, "load", &[ta, zero])
                .unwrap()
                .as_number(),
            Some(1.0)
        );
        let result = invoke(ctx, atomics, "load", &[ta, one]);
        error(ctx, result, ErrorKind::Range);
        let floats = construct(ctx, "Float16Array", &[one]);
        let result = invoke(ctx, atomics, "load", &[floats, zero]);
        error(ctx, result, ErrorKind::Type);
        let ordinary = construct(ctx, "Int32Array", &[one]);
        let result = invoke(ctx, atomics, "wait", &[ordinary, zero, zero, zero]);
        error(ctx, result, ErrorKind::Type);
        assert_eq!(
            invoke(ctx, atomics, "notify", &[ordinary, zero])
                .unwrap()
                .as_number(),
            Some(0.0)
        );
        let rab = buffer(ctx, "ArrayBuffer", 8, 16);
        let ints = construct(ctx, "BigInt64Array", &[rab]);
        let value = resize_during(ctx, rab, 0, Value::short_bigint(12).unwrap());
        let result = invoke(ctx, atomics, "store", &[ints, zero, value]);
        error(ctx, result, ErrorKind::Range);
    });
}

#[test]
fn shared_growth_and_waiters_are_visible_across_runtimes() {
    let mut rt = runtime();
    let backing = rt.with_scope(rt.default_realm(), |ctx| {
        let shared = buffer(ctx, "SharedArrayBuffer", 4, 32);
        let id = ctx.object_id(shared).unwrap();
        buffer::shared(ctx.heap(), id).unwrap().clone()
    });
    for _ in 0..4 {
        let (done_tx, done_rx) = mpsc::channel();
        let mut children = Vec::new();
        for _ in 0..3 {
            let backing = backing.clone();
            let done_tx = done_tx.clone();
            children.push(std::thread::spawn(move || {
                let mut worker = runtime();
                worker.set_can_block(true);
                worker.with_scope(worker.default_realm(), |ctx| {
                    let shared = create_shared_array_buffer_from_arc(ctx, backing).unwrap();
                    let typed = construct(ctx, "Int32Array", &[shared]);
                    let zero = root(ctx, number(0));
                    let timeout = root(ctx, number(5000));
                    let atomics = global(ctx, "Atomics");
                    let result =
                        invoke(ctx, atomics, "wait", &[typed, zero, zero, timeout]).unwrap();
                    assert_eq!(text(ctx, result), "ok");
                    assert_eq!(length(ctx, typed), 8);
                });
                done_tx.send(()).unwrap();
            }));
        }
        rt.with_scope(rt.default_realm(), |ctx| {
            let shared = create_shared_array_buffer_from_arc(ctx, backing.clone()).unwrap();
            let typed = construct(ctx, "Int32Array", &[shared]);
            let bytes = root(ctx, number(32));
            call_method(ctx, shared, "grow", &[bytes]);
            assert_eq!(length(ctx, typed), 8);
            let atomics = global(ctx, "Atomics");
            let zero = root(ctx, number(0));
            let one = root(ctx, number(1));
            let started = Instant::now();
            let mut notified = 0;
            while notified < 3 {
                let (atomics, typed, zero, one) = (
                    ctx.get(atomics),
                    ctx.get(typed),
                    ctx.get(zero),
                    ctx.get(one),
                );
                notified += ctx.with_scope(|ctx| {
                    let atomics = root(ctx, atomics);
                    let typed = root(ctx, typed);
                    let zero = root(ctx, zero);
                    let one = root(ctx, one);
                    invoke(ctx, atomics, "notify", &[typed, zero, one])
                        .unwrap()
                        .as_number()
                        .unwrap() as usize
                });
                assert!(started.elapsed() < Duration::from_secs(4));
                std::thread::yield_now();
            }
        });
        for _ in 0..3 {
            done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        for child in children {
            child.join().unwrap();
        }
    }
}

#[test]
fn atomics_wait_checks_blocking_permission_and_interrupts() {
    let mut rt = runtime();
    rt.set_can_block(false);
    rt.with_scope(rt.default_realm(), |ctx| {
        let shared = buffer(ctx, "SharedArrayBuffer", 4, 4);
        let typed = construct(ctx, "Int32Array", &[shared]);
        let zero = root(ctx, number(0));
        let atomics = global(ctx, "Atomics");
        let result = invoke(ctx, atomics, "wait", &[typed, zero, zero, zero]);
        error(ctx, result, ErrorKind::Type);
    });
    rt.set_can_block(true);
    rt.with_scope(rt.default_realm(), |ctx| {
        let shared = buffer(ctx, "SharedArrayBuffer", 4, 4);
        let typed = construct(ctx, "Int32Array", &[shared]);
        let zero = root(ctx, number(0));
        let one = root(ctx, number(1));
        let atomics = global(ctx, "Atomics");
        let result = invoke(ctx, atomics, "wait", &[typed, zero, zero, zero]).unwrap();
        assert_eq!(text(ctx, result), "timed-out");
        let result = invoke(ctx, atomics, "wait", &[typed, zero, one, zero]).unwrap();
        assert_eq!(text(ctx, result), "not-equal");
        let start = Instant::now();
        ctx.runtime.set_interrupt_handler(Some(Box::new(move || {
            start.elapsed() >= Duration::from_millis(15)
        })));
        let timeout = root(ctx, number(2000));
        assert_eq!(
            invoke(ctx, atomics, "wait", &[typed, zero, zero, timeout]),
            Err(Abrupt::Interrupted)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        ctx.runtime.set_interrupt_handler(None);
        assert_eq!(
            invoke(ctx, atomics, "notify", &[typed, zero])
                .unwrap()
                .as_number(),
            Some(0.0)
        );
    });
}

#[test]
fn atomics_check_the_index_against_the_length_before_conversion() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(
        "const r = [];
         const detach = (ta) => ({ valueOf() { ta.buffer.transfer(); return 0; } });
         const name = (f) => { try { f(); return 'none'; } catch (e) { return e.constructor.name; } };
         const a = new Int32Array(4);
         r.push(Atomics.notify(a, detach(a)));
         const b = new Int32Array(1);
         r.push(name(() => Atomics.load(b, detach(b))));
         const c = new Int32Array(1);
         r.push(name(() => Atomics.add(c, 0, detach(c))));
         const rab = new ArrayBuffer(8, { maxByteLength: 8 });
         const d = new Int32Array(rab);
         r.push(name(() => Atomics.store(d, 1, { valueOf() { rab.resize(7); return 1; } })));
         const e = new Int32Array(new ArrayBuffer(8, { maxByteLength: 8 }));
         r.push(Atomics.notify(e, { valueOf() { e.buffer.resize(0); return 1; } }));
         const f = new Int32Array(new ArrayBuffer(8, { maxByteLength: 8 }), 0, 2);
         r.push(name(() => Atomics.store(f, 1, { valueOf() { f.buffer.resize(7); return 1; } })));
         r.join()",
        crate::api::EvalOptions::default(),
    );
    assert_eq!(
        result,
        Ok("0,TypeError,TypeError,RangeError,0,TypeError".into())
    );
}

#[test]
fn typed_arrays_share_the_original_array_to_string() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(
        "const original = Array.prototype.toString;
         Array.prototype.toString = function () { return 'replaced'; };
         const first = Int8Array.prototype.toString === original;
         delete Array.prototype.toString;
         [first, Float64Array.prototype.toString === original,
          Object.getPrototypeOf(Int8Array.prototype).toString === original,
          new Uint8Array([1, 2]).toString()].join()",
        crate::api::EvalOptions::default(),
    );
    assert_eq!(result, Ok("true,true,true,1,2".into()));
}

#[test]
fn reading_one_typed_array_creates_it_and_typed_array_only() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval("Int8Array", crate::api::EvalOptions::default())
        .unwrap();
    let realm = engine.default_realm();
    let made = |which| {
        engine
            .runtime()
            .heap()
            .realm(realm)
            .created(which)
            .is_some()
    };
    assert!(made(family::INT8_ARRAY_PROTO));
    assert!(made(family::TYPED_ARRAY_PROTO));
    assert!(!made(family::UINT8_ARRAY_PROTO));
    assert!(!made(family::ARRAY_BUFFER_PROTO));
    assert!(!made(family::DATA_VIEW_PROTO));
}

/// Polls of the interrupt handler while `code` runs after `setup`, less
/// the poll that ends each collection.
fn polls_during(setup: &str, code: &str) -> u32 {
    use crate::api::{EvalOptions, JsEngine};
    use crate::tests::Shared;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.eval(setup, EvalOptions::default()).unwrap();
    let polls = Shared::new(0u32);
    engine.set_interrupt_handler(Some(Box::new({
        let polls = polls.clone();
        move || {
            polls.set(polls.get() + 1);
            false
        }
    })));
    let before = engine.runtime().heap().collection_count();
    engine.eval(code, EvalOptions::default()).unwrap();
    let collections = engine.runtime().heap().collection_count() - before;
    polls.get().saturating_sub(collections as u32)
}

/// A BigInt element stored from a string takes the value `BigInt` gives
/// that string, wrapped to 64 bits, or throws the error `BigInt` throws.
#[test]
fn bigint_elements_parse_strings_as_bigint_does() {
    let mut engine = crate::api::JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(
        r#"var texts = ['', ' ', '0', '-0', '+5', '-5', '  12  ', ' ﻿42 \n',
             '0x10', '0X1f', '0o17', '0O7', '0b101', '0B1', '00012', '0x0',
             '18446744073709551617', '-9223372036854775809', '0xffffffffffffffffff',
             '9'.repeat(400), '-' + '7'.repeat(300), '0b' + '1'.repeat(200),
             '-0x10', '+0b1', '0x', '0b', '0b2', '0o8', '0xg', '-', '+', '--1', '1e3',
             '1.0', '1 2', '12n', 'abc', '٣', '１', '1\u0000', 'Infinity'];
           var mismatches = [];
           for (var text of texts) {
             for (var [Type, wrap] of [[BigInt64Array, BigInt.asIntN],
                                       [BigUint64Array, BigInt.asUintN]]) {
               var expected, actual;
               try { expected = String(wrap(64, BigInt(text))); }
               catch (e) { expected = e.constructor.name; }
               try { var a = new Type(1); a[0] = text; actual = String(a[0]); }
               catch (e) { actual = e.constructor.name; }
               if (expected !== actual)
                 mismatches.push(Type.name + ' ' + JSON.stringify(text) + ': ' +
                                 expected + ' then ' + actual);
             }
           }
           mismatches.join('\n')"#,
        crate::api::EvalOptions::default(),
    );
    assert_eq!(result, Ok(String::new()));
}

/// Parsing a BigInt element from a string polls for a stop in proportion to
/// its work, through every way a script stores one.
#[test]
fn bigint_element_strings_poll_in_proportion_to_their_digits() {
    // 20000 digits are 1053 chunks of 19 multiplied into up to 1038 limbs,
    // about 550000 steps and 2100 polls.
    let setup = "var digits = '9'.repeat(20000);";
    for code in [
        "new BigInt64Array(1).fill(digits)",
        "new BigUint64Array(1)[0] = digits",
        "BigInt64Array.of(digits)",
        "BigInt64Array.from([digits])",
        "new DataView(new ArrayBuffer(8)).setBigInt64(0, digits)",
        "Atomics.store(new BigInt64Array(1), 0, digits)",
    ] {
        let polls = polls_during(setup, code);
        assert!(polls >= 1000, "{code}: {polls} polls");
    }
}

/// Each loop over a typed array's elements or bytes ticks the interrupt
/// counter as it goes, so the handler is polled in proportion to the work
/// even where no script runs.
#[test]
fn typed_array_loops_poll_in_proportion_to_their_work() {
    // An element that goes through a conversion counts one tick, and moving
    // raw bytes one tick per 64. 100,000 elements make 100 polls, and
    // 800,000 bytes 12.
    let setup = "var n = 100000; var u8 = new Uint8Array(n); var f64 = new Float64Array(n);
                 var hex = '00'.repeat(n); var base64 = 'AAAA'.repeat(n / 4);
                 var sorted = new Float64Array(20000); var separator = 'x'.repeat(2 ** 18);";
    let short = [
        ("u8.indexOf(1)", 40),
        ("u8.lastIndexOf(1)", 40),
        ("u8.includes(1)", 40),
        ("u8.set({length: n})", 40),
        ("new Uint8Array({length: n})", 40),
        ("Uint8Array.from({length: n})", 40),
        ("new Float32Array(u8)", 40),
        ("new Float32Array(n).set(u8)", 40),
        ("u8.join()", 40),
        ("u8.subarray(0, 1000).join('x'.repeat(5000))", 40),
        ("u8.subarray(0, 2).join(separator)", 4),
        ("f64.fill(1)", 5),
        ("f64.reverse()", 5),
        ("f64.toReversed()", 5),
        ("f64.with(0, 1)", 5),
        ("f64.slice()", 5),
        ("f64.copyWithin(0, 1)", 5),
        ("new Float64Array(f64)", 5),
        ("f64.buffer.slice(0)", 5),
        ("sorted.sort()", 40),
        ("sorted.toSorted()", 40),
        ("u8.toHex()", 40),
        ("u8.toBase64()", 20),
        ("Uint8Array.fromHex(hex)", 40),
        ("Uint8Array.fromBase64(base64)", 40),
    ]
    .into_iter()
    .filter_map(|(code, expected)| {
        let polls = polls_during(setup, code);
        (polls < expected).then(|| format!("{code}: {polls} polls"))
    })
    .collect::<Vec<_>>();
    assert!(short.is_empty(), "{short:#?}");
}

/// A new or grown buffer clears its bytes a block at a time, ticking the
/// interrupt counter once per 64 bytes, so 16 MiB make 256 polls.
#[test]
fn buffers_clear_their_bytes_in_proportion_to_their_size() {
    let short = [
        "new ArrayBuffer(2 ** 24)",
        "new SharedArrayBuffer(2 ** 24)",
        "new SharedArrayBuffer(0, {maxByteLength: 2 ** 24})",
        "new ArrayBuffer(8, {maxByteLength: 2 ** 24}).resize(2 ** 24)",
        "new ArrayBuffer(8).transfer(2 ** 24)",
        "new Float64Array(2 ** 21)",
    ]
    .into_iter()
    .filter_map(|code| {
        let polls = polls_during("", code);
        (polls < 100).then(|| format!("{code}: {polls} polls"))
    })
    .collect::<Vec<_>>();
    assert!(short.is_empty(), "{short:#?}");
}

/// A buffer that shrank grows back into the capacity it kept, so it fits a
/// heap with no room for a second copy, and a stop while it grows leaves its
/// old length.
#[test]
fn a_buffer_grows_back_into_its_capacity_or_not_at_all() {
    use crate::api::{EvalOptions, JsEngine};

    let limits = EngineLimits {
        heap_bytes: 600_000,
        ..EngineLimits::default()
    };
    let mut engine = JsEngine::new(limits).unwrap();
    engine
        .eval(
            "var b = new ArrayBuffer(300000, {maxByteLength: 400000});
             var a = new Uint8Array(b); a[0] = 31; a[290000] = 93; b.resize(8);",
            EvalOptions::default(),
        )
        .unwrap();
    let grown = engine.eval_to_string(
        "b.resize(300000); [b.byteLength, a[0], a[290000]].join()",
        EvalOptions::default(),
    );
    assert_eq!(grown, Ok("300000,31,0".into()));

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "var b = new ArrayBuffer(8, {maxByteLength: 2 ** 24}); new Uint8Array(b)[7] = 5;",
            EvalOptions::default(),
        )
        .unwrap();
    let polls = crate::tests::Shared::new(0u32);
    engine.set_interrupt_handler(Some(Box::new({
        let polls = polls.clone();
        move || {
            polls.set(polls.get() + 1);
            polls.get() > 3
        }
    })));
    assert!(
        engine
            .eval("b.resize(2 ** 24)", EvalOptions::default())
            .is_err()
    );
    engine.set_interrupt_handler(None);
    let kept = engine.eval_to_string(
        "[b.byteLength, new Uint8Array(b)[7]].join()",
        EvalOptions::default(),
    );
    assert_eq!(kept, Ok("8,5".into()));
}
