//! Each script runs with and without the slot tier, and both must give the
//! same result. Most also check that a region ran.

use std::cell::Cell;

use crate::EngineLimits;
use crate::api::{EvalOptions, JsEngine};

thread_local! {
    /// Builds no slot programs while set.
    pub(super) static OFF: Cell<bool> = const { Cell::new(false) };
    /// Region runs since the last reset.
    pub(super) static RUNS: Cell<usize> = const { Cell::new(0) };
}

fn eval(script: &str, tier: bool) -> (String, usize) {
    OFF.set(!tier);
    RUNS.set(0);
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let out = match engine.eval_to_string(script, EvalOptions::default()) {
        Ok(text) => text,
        Err(error) => format!("error: {error:?}"),
    };
    OFF.set(false);
    (out, RUNS.get())
}

/// The result, which the tier must not change, and how many region runs
/// there were.
fn both(script: &str) -> (String, usize) {
    let (with, runs) = eval(script, true);
    let (without, none) = eval(script, false);
    assert_eq!(none, 0);
    assert_eq!(with, without, "the slot tier changed the result");
    (with, runs)
}

/// The result, after checking that some region ran.
fn tiered(script: &str) -> String {
    let (out, runs) = both(script);
    assert!(runs > 0, "no region ran: {out}");
    out
}

#[test]
fn integer_and_float_arithmetic_keep_their_results() {
    let out = tiered(
        r#"
        function f(n) {
            var a = 0, b = 1.5, c = 0x7ffffff0, d = -0, e = 0, g = 0, h = 0;
            for (var i = 0; i < n; i++) {
                a = (a + i * 3) | 0;
                b = b * 1.0001 - i / 7;
                c = c + 1;
                d = d * -1;
                e = (e ^ (i << 3)) >>> 1;
                g = (i % 5) - (i % -3) + (-i % 4);
                h = (h + (i >> 2) - (~i & 7)) >> 1;
            }
            return [a, b, c, Object.is(d, -0), e, g, h, 1 / d].join();
        }
        f(1000) + '|' + f(3)
        "#,
    );
    assert!(out.contains('|'));
}

#[test]
fn signed_zero_nan_and_overflow_stay_exact() {
    tiered(
        r#"
        function f(xs) {
            var out = [];
            for (var i = 0; i < xs.length; i++) {
                var x = xs[i];
                out.push([Object.is(0 * x, -0), x - x, x + 0x7fffffff, x * x,
                          x / 0, -x, +x, ~x, x >>> 0, x | 0].join());
            }
            return out;
        }
        function g(n) {
            var s = 0, z = -0, m = 0x7fffffff;
            for (var i = 0; i < n; i++) { s = s + m; z = z * 0; m = m - 1 + 1; }
            return [s, Object.is(z, -0), m].join();
        }
        f([0, -0, -3, 2.5, NaN, Infinity, 0x7fffffff, -0x80000000]).join(';') + g(100)
        "#,
    );
}

#[test]
fn comparisons_and_branches_follow_unordered_values() {
    tiered(
        r#"
        function f(xs) {
            var n = 0;
            for (var i = 0; i < xs.length; i++) {
                var a = xs[i], b = xs[(i + 1) % xs.length];
                if (a < b) n += 1;
                if (!(a >= b)) n += 10;
                if (a == b) n += 100;
                if (a !== b) n += 1000;
                if (a <= 2) n += 10000;
                if (3 > a) n += 100000;
                var t = a < b;
                n += t ? 7 : 3;
                if (a) n += 1;
            }
            return n;
        }
        f([1, NaN, -0, 0, 2.5, -3, Infinity, NaN]) + ',' + f([1, 2, 3])
        "#,
    );
}

#[test]
fn dense_reads_and_writes_follow_holes_and_prototype_accessors() {
    let out = tiered(
        r#"
        var log = [];
        Object.defineProperty(Array.prototype, 7, {
            get() { log.push('get'); return 70; },
            set(v) { log.push('set ' + v); },
            configurable: true,
        });
        function f(a, n) {
            var s = 0;
            for (var i = 0; i < n; i++) {
                s += a[i];
                a[i] = s;
            }
            return s;
        }
        var a = [1, 2, 3, 4, 5, 6, 7];
        a[9] = 9;
        var r = f(a, 10);
        delete Array.prototype[7];
        [r, a.join(), log.join()].join('|')
        "#,
    );
    assert!(out.contains("get") && out.contains("set"), "{out}");
}

#[test]
fn integral_float_keys_and_typed_arrays_read_and_write() {
    tiered(
        r#"
        function f(a, t, n) {
            var s = 0, k = 0.0;
            for (var i = 0; i < n; i++) {
                k = i / 2 * 2;
                a[k] = a[k] + 1;
                t[i] = t[i] + a[k];
                s += t[i] + a[k + 0.5];
            }
            return s;
        }
        var a = [1, 2, 3, 4, 5, 6, 7, 8], t = new Int32Array(8);
        [f(a, t, 8), a.join(), Array.from(t).join()].join('|')
        "#,
    );
}

#[test]
fn appends_and_frozen_arrays_take_the_generic_store() {
    tiered(
        r#"
        'use strict';
        function fill(a, n) { for (var i = 0; i < n; i++) a[i] = i * 2; return a.length; }
        function set(a, n) { for (var i = 0; i < n; i++) a[i] = -i; }
        var a = [];
        var r = [fill(a, 50)];
        var b = Object.freeze([1, 2, 3, 4]);
        try { set(b, 4); r.push('no throw'); } catch (e) { r.push(e.name); }
        var c = Object.preventExtensions([1, 2, 3, 4]);
        set(c, 4);
        r.push(b.join(), c.join(), a.join());
        r.join('|')
        "#,
    );
}

#[test]
fn a_local_written_while_on_the_stack_keeps_its_old_value() {
    tiered(
        r#"
        function f(n) {
            var x = 1, y = 0, out = [];
            for (var i = 0; i < n; i++) {
                y = x + (x = i) + x;
                out.push(y);
                y = x * (x = x + 1, x);
                out.push(y);
                var o = i;
                y = o++ + o + (o = 10) + o--;
                out.push(y, o);
            }
            return out.join();
        }
        function g(a, n) {
            var i = 0, s = 0;
            while (i < n) { s += a[i] + (i = i + 1) + a[i - 1]; }
            return s;
        }
        f(5) + '|' + g([1, 2, 3, 4, 5, 6], 5)
        "#,
    );
}

#[test]
fn postfix_and_prefix_updates_of_arguments_and_locals() {
    tiered(
        r#"
        function f(a, i, j, n) {
            var s = 0, t = 0;
            while (--n >= 0) {
                s += a[i++] * 3;
                t += a[++j] - a[j--] + a[j++];
                a[j++] = s & 0xff;
            }
            return [s, t, i, j, a.join()].join();
        }
        f([5, 4, 3, 2, 1, 0, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 3, 3, 3, 3, 3, 3], 0, 1, 6)
        "#,
    );
}

#[test]
fn compound_element_assignment_converts_the_key_once() {
    let out = tiered(
        r#"
        var log = [];
        var key = { toString() { log.push('key'); return '2'; } };
        function f(a, k, n) {
            var c = 0;
            for (var i = 0; i < n; i++) {
                a[i] += i;
                a[k] -= 1;
                a[i & 3] *= 2;
                c++;
            }
            return a.join() + ':' + c;
        }
        function g(a, n) {
            var c = 0;
            for (var i = 0; i < n; i++) { try { a[i] += (c = c + 1); } catch (e) { return e.name + c; } }
            return c;
        }
        [f([1, 2, 3, 4, 5, 6], 1, 6), f([1, 2, 3, 4], key, 3), log.length, g(null, 3)].join('|')
        "#,
    );
    assert!(out.ends_with("|3|TypeError0"), "{out}");
}

#[test]
fn conversions_run_once_after_a_miss_mid_expression() {
    let out = tiered(
        r#"
        var log = [];
        function f(xs, n) {
            var s = 0, b = 0;
            for (var i = 0; i < n; i++) {
                var old = b;
                s = old + (b = b ^ 1) + xs[i % xs.length] * 2 - b;
            }
            return s + ':' + b;
        }
        var o = { valueOf() { log.push('valueOf'); return 5; } };
        [f([1, 2, 3], 9), f([1, o, 3], 6), log.length].join('|')
        "#,
    );
    assert!(out.ends_with("|2"), "{out}");
}

#[test]
fn strings_bigints_and_objects_leave_the_tier_with_the_same_result() {
    tiered(
        r#"
        function f(xs, n) {
            var s = 0, t = 0;
            for (var i = 0; i < n; i++) {
                var x = xs[i % xs.length];
                s = s + x;
                t = (t * 2 - x) % 1000;
            }
            return String(s) + '/' + t;
        }
        function g(n) { var s = 1n; for (var i = 0; i < n; i++) s = s * 3n + 1n; return s; }
        var mixed;
        try { f([1, 2n], 4); } catch (e) { mixed = e.name; }
        [f([1, 2, 3.5, null, undefined, true, '7', {}], 20), mixed, g(40)].join('|')
        "#,
    );
}

#[test]
fn closed_variables_are_read_live_and_open_ones_leave_the_tier() {
    tiered(
        r#"
        function make() {
            var width = 3;
            function sum(a) { var s = 0; for (var i = 0; i < width; i++) s += a[i]; return s; }
            function grow() { width++; }
            var inner = function (a) { var t = 0; for (var i = 0; i < width; i++) t += a[i] * width; return t; };
            var open = inner([1, 2, 3, 4, 5]);
            return [sum, grow, open];
        }
        var [sum, grow, open] = make();
        var a = [1, 2, 3, 4, 5, 6];
        var r = [sum(a), open];
        grow(); grow();
        r.push(sum(a));
        function tdz() {
            function read(n) { var s = 0; for (var i = 0; i < n; i++) s += late; return s; }
            try { read(3); } catch (e) { return e.name; }
            let late = 1;
        }
        r.push(tdz());
        r.join()
        "#,
    );
}

#[test]
fn surplus_arguments_keep_the_frame_and_the_raw_path() {
    let (out, runs) = both(
        r#"
        function f(a, n) { var s = 0; for (var i = 0; i < n; i++) s += a[i] + arguments.length; return s; }
        function g(a, n) { var s = 0; for (var i = 0; i < n; i++) s += a[i] * 2; return s; }
        var a = [1, 2, 3, 4];
        [f(a, 4, 'extra'), g(a, 4, 'extra', 'more'), g(a, 4), g(a)].join()
        "#,
    );
    assert_eq!(out, "22,20,20,0");
    assert!(runs > 0);
}

#[test]
fn joins_merge_different_values_into_the_canonical_stack() {
    tiered(
        r#"
        function f(a, n) {
            var s = 0, t = 0;
            for (var i = 0; i < n; i++) {
                s = s * 2 + (i & 1 ? a[i] : -a[i]) + ((i & 2) ? (t ? 1 : 2) : 3);
                t = (s & 4) && (i | 1);
                s = s % 1000;
            }
            return s + ',' + t;
        }
        f([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 10)
        "#,
    );
}

#[test]
fn break_continue_and_nested_loops() {
    tiered(
        r#"
        function f(n) {
            var s = 0;
            outer: for (var i = 0; i < n; i++) {
                for (var j = 0; j < n; j++) {
                    if (j > i) continue outer;
                    if (i * j > 50) break outer;
                    if ((i + j) & 1) continue;
                    s += i * j;
                }
                s -= 1;
            }
            var k = 0;
            do { k += 3; } while (k < 100);
            while (true) { k--; if (k < 90) break; }
            return s + ',' + k + ',' + i;
        }
        f(20)
        "#,
    );
}

#[test]
fn a_stop_request_ends_a_loop_with_the_same_polls() {
    for tier in [true, false] {
        OFF.set(!tier);
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        // The tiers must poll at the same points. Collecting on every
        // allocation would add extra polls.
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        engine
            .eval(
                "function spin(a) { var s = 0; for (;;) { s = (s + a[s & 3]) | 0; } }",
                EvalOptions::default(),
            )
            .unwrap();
        let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = polls.clone();
        engine.set_interrupt_handler(Some(Box::new(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1 == 5
        })));
        RUNS.set(0);
        assert!(matches!(
            engine.eval("spin([1, 2, 3, 4]);", EvalOptions::default()),
            Err(crate::EngineError::Interrupted { .. })
        ));
        assert_eq!(polls.load(std::sync::atomic::Ordering::Relaxed), 5);
        assert_eq!(RUNS.get() > 0, tier);
        OFF.set(false);
    }
}

#[test]
fn loops_that_rarely_turn_are_undone_and_still_correct() {
    tiered(
        r#"
        function f(a) { var s = 0; for (var i = 0; i < a.length && i < 1; i++) s += a[i]; return s; }
        var t = 0;
        for (var k = 0; k < 2000; k++) t += f([k, 2]);
        t
        "#,
    );
}

#[test]
fn errors_from_missed_operations_keep_their_location() {
    let out = tiered(
        r#"
        function f(a, b, n) {
            var s = 0;
            for (var i = 0; i < n; i++) {
                s += a[i] |
                    b[i + 1];
            }
            return s;
        }
        f([1, 2, 3], [4, 5, 6], 2);
        try { f([1, 2, 3], null, 3); } catch (e) { e.name + ':' + e.stack; }
        "#,
    );
    assert!(out.starts_with("TypeError"), "{out}");
}

#[test]
fn a_swap_at_a_join_moves_in_parallel() {
    use super::Src;
    use crate::value::Value;
    let (a, b) = (10u8, 11u8);
    let swap = [(a, Src::Slot(b)), (b, Src::Slot(a))];
    // One by one, the second move would read what the first wrote.
    assert!(super::conflicts(&swap));
    assert!(!super::conflicts(&[(a, Src::Slot(5)), (b, Src::Lit(0))]));
    assert!(!super::conflicts(&[(b, Src::Slot(a)), (a, Src::Slot(5))]));
    let mut r = vec![Value::UNDEFINED; 12];
    r[10] = Value::int32(10);
    r[11] = Value::int32(20);
    super::par(&mut r, &[], &swap);
    assert_eq!((r[10], r[11]), (Value::int32(20), Value::int32(10)));
}

/// Runs one function of verified bytecode, which throws its result, with and
/// without the slot tier, and gives the result and the region runs.
fn bytecode(
    code: &[(sandbolt_bytecode::Opcode, sandbolt_bytecode::Operands)],
    vars: u16,
) -> (String, usize) {
    use sandbolt_bytecode::{FunctionBytecode, Instruction, ProgramImage, VarDef};
    let bytes = code
        .iter()
        .flat_map(|&(opcode, operands)| {
            Instruction { opcode, operands }
                .encode()
                .unwrap()
                .as_bytes()
                .to_vec()
        })
        .collect::<Vec<u8>>();
    let mut func = FunctionBytecode {
        var_count: vars,
        vars: vec![VarDef::default(); usize::from(vars)],
        code: bytes,
        ..Default::default()
    };
    func.stack_size = sandbolt_bytecode::compute_stack_size(&func).unwrap();
    let image = ProgramImage {
        functions: vec![func],
        ..Default::default()
    };
    sandbolt_bytecode::verify_image(&image).unwrap();
    let mut results = Vec::new();
    for tier in [true, false] {
        OFF.set(!tier);
        RUNS.set(0);
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let out = match engine.execute_image(&image, None) {
            Err(crate::EngineError::Thrown(exception)) => exception.to_string(),
            other => format!("{other:?}"),
        };
        OFF.set(false);
        results.push((out, RUNS.get()));
    }
    assert_eq!(
        results[0].0, results[1].0,
        "the slot tier changed the result"
    );
    results.swap_remove(0)
}

/// `x = 1; for (i = 0; i < 3; i++) { <body>; s = old x + x }; throw s * 100 + x`,
/// where the body leaves the old `x` on the stack under a computed value and
/// writes `x` with `store`.
fn store_under_alias(store: &[(sandbolt_bytecode::Opcode, sandbolt_bytecode::Operands)]) -> String {
    use sandbolt_bytecode::{Opcode::*, Operands::*};
    let mut code = vec![
        (Push1, Signed(1)),
        (PutLoc0, Local(0)),
        (Push0, Signed(0)),
        (PutLoc1, Local(1)),
    ];
    let head = code.len();
    code.extend([(GetLoc1, Local(1)), (PushI8, Signed(3)), (Lt, None)]);
    let exit_at = code.len();
    code.push((IfFalse8, Jump(0)));
    code.extend([
        (GetLoc0, Local(0)),
        (PushI8, Signed(5)),
        (PushI8, Signed(2)),
        (Add, None),
    ]);
    code.extend_from_slice(store);
    code.extend([(GetLoc0, Local(0)), (Add, None), (PutLoc8, Local(2))]);
    code.extend([(GetLoc1, Local(1)), (Inc, None), (PutLoc1, Local(1))]);
    let back = code.len();
    code.push((Goto8, Jump(0)));
    let end = code.len();
    code.extend([
        (GetLoc8, Local(2)),
        (PushI8, Signed(100)),
        (Mul, None),
        (GetLoc0, Local(0)),
        (Add, None),
        (Throw, None),
    ]);
    // Jump offsets count from the byte after the opcode.
    let pcs: Vec<i32> = code
        .iter()
        .scan(0i32, |pc, &(op, _)| {
            let at = *pc;
            *pc += i32::from(op.info().size);
            Some(at)
        })
        .collect();
    code[exit_at].1 = Jump(pcs[end] - pcs[exit_at] - 1);
    code[back].1 = Jump(pcs[head] - pcs[back] - 1);
    let (out, runs) = bytecode(&code, 3);
    assert!(runs > 0, "no region ran");
    out
}

#[test]
fn a_store_under_a_live_copy_keeps_its_value() {
    use sandbolt_bytecode::{Opcode::*, Operands::*};
    // The old `x` stays on the stack while the sum is stored.
    assert_eq!(store_under_alias(&[(PutLoc8, Local(0))]), "1407");
    // `set_loc` leaves the new value on the stack instead.
    assert_eq!(
        store_under_alias(&[(SetLoc8, Local(0)), (Drop, None)]),
        "1407"
    );
    // `add_loc` adds the sum to `x`, under the old `x`.
    assert_eq!(store_under_alias(&[(AddLoc, Local(0))]), "3722");
}

#[test]
fn an_index_key_read_by_anything_else_is_converted() {
    use sandbolt_bytecode::{Opcode::*, Operands::*};
    // The loop evaluates `s = (7)[0 as key] + 1`. The key left by
    // `to_propkey2` is the string "0", so the sum is "01".
    let mut code = vec![(Push0, Signed(0)), (PutLoc1, Local(1))];
    let head = code.len();
    code.extend([(GetLoc1, Local(1)), (PushI8, Signed(3)), (Lt, None)]);
    let exit_at = code.len();
    code.push((IfFalse8, Jump(0)));
    code.extend([(PushI8, Signed(7)), (Push0, Signed(0)), (ToPropkey2, None)]);
    code.extend([
        (Push1, Signed(1)),
        (Add, None),
        (PutLoc8, Local(2)),
        (Drop, None),
    ]);
    code.extend([(GetLoc1, Local(1)), (Inc, None), (PutLoc1, Local(1))]);
    let back = code.len();
    code.push((Goto8, Jump(0)));
    let end = code.len();
    code.extend([(GetLoc8, Local(2)), (Throw, None)]);
    let pcs: Vec<i32> = code
        .iter()
        .scan(0i32, |pc, &(op, _)| {
            let at = *pc;
            *pc += i32::from(op.info().size);
            Some(at)
        })
        .collect();
    code[exit_at].1 = Jump(pcs[end] - pcs[exit_at] - 1);
    code[back].1 = Jump(pcs[head] - pcs[back] - 1);
    assert_eq!(bytecode(&code, 3).0, "01");
}

/// Decoded raw instructions with their byte offsets.
fn decoded(
    code: &[(sandbolt_bytecode::Opcode, sandbolt_bytecode::Operands)],
) -> Vec<(u32, sandbolt_bytecode::Instruction)> {
    let mut pc = 0u32;
    code.iter()
        .map(|&(opcode, operands)| {
            let inst = sandbolt_bytecode::Instruction { opcode, operands };
            let at = pc;
            pc += u32::from(opcode.info().size);
            (at, inst)
        })
        .collect()
}

#[test]
fn only_element_operations_may_read_an_index_key() {
    use sandbolt_bytecode::{Opcode::*, Operands::*};
    // `a[i] += 1`, as the compiler emits it.
    let update = decoded(&[
        (ToPropkey2, None),
        (Dup2, None),
        (GetArrayEl, None),
        (Push1, Signed(1)),
        (Add, None),
        (Insert3, None),
        (PutArrayEl, None),
        (Drop, None),
        (ReturnUndef, None),
    ]);
    assert!(super::key_only_indexes(&update, 0));
    // An addition reads the key itself.
    let added = decoded(&[
        (ToPropkey2, None),
        (Push1, Signed(1)),
        (Add, None),
        (Drop, None),
    ]);
    assert!(!super::key_only_indexes(&added, 0));
    // copy_data_properties pops three operands but reads its source, here
    // the key, below them.
    let copied = decoded(&[
        (ToPropkey2, None),
        (Object, None),
        (Null, None),
        (Push0, Signed(0)),
        (CopyDataProperties, Unsigned(14)),
        (ReturnUndef, None),
    ]);
    assert!(!super::key_only_indexes(&copied, 0));
}

#[test]
fn property_reads_use_the_read_caches_and_leave_on_a_miss() {
    let out = tiered(
        r#"
        var log = [];
        function sum(items, n) {
            var s = 0;
            for (var i = 0; i < n; i++) {
                var o = items[i % items.length];
                s += o.x * 2 + o.y.length;
            }
            return s;
        }
        var proto = { y: 'abc' };
        var a = Object.create(proto); a.x = 1;
        var b = { x: 2, y: [1, 2] };
        var c = { get x() { log.push('get'); return 3; }, y: '' };
        var d = new Proxy({ x: 4, y: 'zz' }, {});
        [sum([a, b], 40), sum([a, b, c, d], 12), log.length].join()
        "#,
    );
    assert!(out.ends_with(",3"), "{out}");
}

#[test]
fn globals_are_read_through_the_global_cache() {
    let out = tiered(
        r#"
        globalThis.scale = 3;
        let shift = 2;
        function f(n) {
            var s = 0;
            for (var i = 0; i < n; i++) s = (s + i * scale) >> shift << shift;
            return s;
        }
        function g(n) {
            var s = 0;
            for (var i = 0; i < n; i++) { s += scale; if (i == 5) bump(); }
            return s;
        }
        function bump() {
            Object.defineProperty(globalThis, 'scale', { get() { return 100; }, configurable: true });
        }
        var r = [f(50)];
        scale = 5;
        r.push(f(50), g(10), f(3));
        try { (function () { for (var i = 0; i < 3; i++) missing; })(); } catch (e) { r.push(e.name); }
        r.join()
        "#,
    );
    assert!(out.ends_with("ReferenceError"), "{out}");
}

#[test]
fn this_in_sloppy_and_strict_loops() {
    tiered(
        r#"
        globalThis.k = 5;
        function sloppy(n) { var s = 0; for (var i = 0; i < n; i++) s += this.k * i + (this.length | 0); return s; }
        function strict(n) { 'use strict'; var s = 0; for (var i = 0; i < n; i++) s += this * i; return s; }
        [sloppy(3), sloppy.call('ab', 3), sloppy.call({ k: 2 }, 3), sloppy.call(4, 3),
         strict.call(7, 3), strict.call(undefined, 2)].join()
        "#,
    );
}

#[test]
fn calls_inside_loops_leave_and_come_back() {
    let out = tiered(
        r#"
        var calls = 0;
        function sq(x) { calls++; return x * x; }
        function Point(x) { this.x = x; }
        function boom(i) { if (i == 7) throw new Error('at ' + i); return i; }
        function f(a, n) {
            var s = 0, t = 0, w = 0;
            for (var i = 0; i < n; i++) {
                w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); 
                s = s + sq(a[i & 3]) - (i & 1) + (w & 1);
                t += new Point(i).x + Math.max(i, 3);
                a[i & 3] = a[i & 3] + 1;
            }
            return [s, t, a.join()].join(':');
        }
        function g(n) {
            var i = 0, s = 0, w = 0;
            try { for (i = 0; i < n; i++) { w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023);  s += boom(i) * 2 + (w & 0); } } catch (e) { return e.message + ' i=' + i + ' s=' + s; }
            return s;
        }
        function h(o, n) {
            var s = 0, w = 0;
            for (var i = 0; i < n; i++) { w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023);  s += o.get(i) + o.k + (w & 0); }
            return s;
        }
        var o = { k: 1, get(i) { if (i == 4) this.k = 10; return i; } };
        [f([1, 2, 3, 4], 30), calls, g(20), h(o, 9), f([1.5, -0, 'x', null], 9)].join('|')
        "#,
    );
    assert!(out.contains("at 7 i=7 s=42"), "{out}");
}

#[test]
fn recursion_inside_a_loop() {
    tiered(
        r#"
        function fib(n) { var s = 0, w = 0; for (var i = 0; i < 2; i++) { w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023);  s += (n < 2 ? n : fib(n - 1 - i)) + (w & 0); } return s; }
        function sum(n) { var s = 0, w = 0; for (var i = 0; i < n; i++) { w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023);  s += fib(i % 12) + (w & 0); } return s; }
        sum(40)
        "#,
    );
}

#[test]
fn a_loop_that_misses_at_once_is_given_back_quickly() {
    let (out, runs) = both(
        r#"
        function f(n) { var s = '12345', r = 0; for (var j = 0; j < n; j++) r += (s | 0); return r; }
        var t = 0;
        for (var k = 0; k < 50; k++) t += f(100);
        t
        "#,
    );
    assert_eq!(out, "61725000");
    assert!(
        (1..=super::SHORT_STREAK as usize).contains(&runs),
        "{runs} runs"
    );
}

#[test]
fn a_miss_after_a_call_runs_on_without_reentering() {
    // Returning a string once makes the addition after the call miss once.
    // The loop keeps its entries and runs about once per call.
    let (out, runs) = both(
        r#"
        function g(i) { return i == 0 ? 'a' : i; }
        function f(n) { var s = 0, w = 0; for (var i = 0; i < n; i++) { w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023);  s += g(i); } return s + (w & 0); }
        f(100)
        "#,
    );
    assert!(out.starts_with("0a"), "{out}");
    assert!(runs >= 99, "{runs} runs");
    // Calling the result of a call exits immediately. The first call's
    // resume point isn't an entry.
    let (out, runs) = both(
        r#"
        function h(i) { return function () { return i * 2; }; }
        function f(n) { var s = 0, w = 0; for (var i = 0; i < n; i++) { w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023); w = (w * 31 + i) % 65521; w = (w ^ (w >> 3)) + (w & 255) - (i | 1); w = (w * 7 + 3) & 0xffff; w = w + (w >>> 5) - (w << 1 & 1023);  s += h(i)(); } return s + (w & 0); }
        f(100)
        "#,
    );
    assert_eq!(out, "9900");
    assert!(runs >= 99, "{runs} runs");
}

#[test]
fn a_loop_first_run_short_keeps_its_entry() {
    // A single iteration exits at the end of the loop without counting
    // against the entry.
    let (out, runs) = both(
        r#"
        function f(n) { var s = 0; for (var i = 0; i < n; i++) s += i; return s; }
        var t = 0;
        for (var k = 0; k < 50; k++) t += f(1);
        t + f(1000)
        "#,
    );
    assert_eq!(out, "499500");
    assert!(runs >= 51, "{runs} runs");
}
