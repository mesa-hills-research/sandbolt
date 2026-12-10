use sandbolt_bytecode::{
    DebugInfo, FunctionBytecode, Instruction, Opcode, Operands, PcSourceMap, ProgramImage,
};
use sandbolt_syntax::SourceText;

use crate::api::{EvalOptions, JsEngine};
use crate::{EngineError, EngineLimits};

fn run(script: &str) -> String {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval_to_string(script, EvalOptions::default())
        .unwrap()
}

#[cfg(not(feature = "gc_stress"))]
#[test]
fn large_function_table_fits_the_default_heap() {
    use std::fmt::Write;

    let mut script = String::from("globalThis.saved = ({\n");
    for i in 0..3000 {
        writeln!(script, "entry_{i}: () => {i},").unwrap();
    }
    script.push_str("}).entry_2999; saved();");
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        engine.eval_to_string(&script, EvalOptions::default()),
        Ok("2999".into())
    );
}

#[test]
fn functions_keep_their_shared_metadata_after_collection() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions {
        filename: "shared.js".into(),
        ..Default::default()
    };
    engine
        .eval(
            "globalThis.first = () => ({rareFirstKey: 4}).rareFirstKey;\n\
             globalThis.second = () => {\n\
                 throw ({rareSecondKey: 5}).rareSecondKey;\n\
             };",
            options,
        )
        .unwrap();
    engine.collect_garbage();
    assert_eq!(
        engine.eval_to_string("first()", EvalOptions::default()),
        Ok("4".into())
    );
    engine.eval("first = null", EvalOptions::default()).unwrap();
    engine.collect_garbage();
    let Err(EngineError::Thrown(exception)) = engine.eval("second()", EvalOptions::default())
    else {
        panic!("expected a throw");
    };
    assert_eq!(exception.to_string(), "5");
    let frames = exception.frames;
    assert_eq!((frames[0].file.as_str(), frames[0].line), ("shared.js", 3));
    engine
        .eval("second = null", EvalOptions::default())
        .unwrap();
    engine.collect_garbage();
    let heap = engine.runtime().heap();
    for key in ["rareFirstKey", "rareSecondKey"] {
        assert!(heap.atoms.find_str(&heap.strings, key).is_none());
    }
}

#[test]
fn bytecode_uses_utf8_columns() {
    let code = [
        Instruction {
            opcode: Opcode::Push1,
            operands: Operands::Signed(1),
        },
        Instruction {
            opcode: Opcode::Throw,
            operands: Operands::None,
        },
    ]
    .into_iter()
    .flat_map(|op| op.encode().unwrap().as_bytes().to_vec())
    .collect();
    let image = ProgramImage {
        functions: vec![FunctionBytecode {
            code,
            stack_size: 1,
            debug: DebugInfo {
                filename: "example.js".into(),
                source_start: 0,
                source_end: 6,
                pc_map: vec![PcSourceMap {
                    pc: 1,
                    byte_offset: 4,
                }],
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let source = SourceText::from_utf8("example.js", "éé!!");
    let Err(EngineError::Thrown(exception)) = engine.execute_image(&image, Some(&source)) else {
        panic!("expected a throw");
    };
    assert_eq!(exception.to_string(), "1");
    let frames = exception.frames;
    assert_eq!(frames[0].file, "example.js");
    assert_eq!((frames[0].line, frames[0].column), (1, 5));
}

#[test]
fn prepares_stack_with_native_and_constructor_sites() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions {
        filename: "example.js".into(),
        ..Default::default()
    };
    engine
        .eval(
            r#"
        Error.prepareStackTrace = function (error, frames) {
            if (this !== Error || error.stack !== undefined) throw 'bad formatter receiver';
            return frames;
        };
        var kept = [0].map(function build() {
            function Example() { return new Error(); }
            return new Example();
        })[0].stack;
        delete Error.prepareStackTrace;
        "#,
            options.clone(),
        )
        .unwrap();
    engine.collect_garbage();
    let text = engine
        .eval_to_string(
            r#"
        let ctor = kept[0], caller = kept[1], native = kept[2];
        [ctor.getFunctionName(), ctor.getFunction().name, ctor.getFileName(),
         ctor.isConstructor(), caller.getFunctionName(), caller.isConstructor(),
         native.getFunction() === Array.prototype.map, native.isNative(),
         native.getFileName() === null, native.getLineNumber() === null,
         native.getColumnNumber() === null, Object.prototype.toString.call(native),
         typeof CallSite].join('|');
        "#,
            options,
        )
        .unwrap();
    assert_eq!(
        text,
        "Example|Example|example.js|true|build|false|true|true|true|true|true|[object CallSite]|undefined"
    );
}

#[test]
fn a_wrapper_forwards_actual_arguments_and_discards_the_target_result() {
    use super::forward_args::HITS;

    HITS.set(0);
    assert_eq!(
        run(r#"
        void Array.prototype[Symbol.iterator];
        void Function.prototype.apply;
        function Wrapper() { this.initialize.apply(this, arguments); }
        Wrapper.prototype.initialize = function initialize(a, b) {
            const args = Wrapper.arguments;
            if (initialize.caller !== Wrapper || args[0] !== a || args[1] !== b)
                throw 'wrong activation';
            this.value = a.value + b;
            return { value: -1 };
        };
        const arg = { value: 40 };
        let result;
        for (let i = 0; i < 30; i++) result = new Wrapper(arg, 2);
        result.value;
        "#),
        "42"
    );
    assert!(HITS.get() > 0);
}

#[test]
fn forwarding_falls_back_before_iterator_and_method_getters() {
    use super::forward_args::HITS;

    HITS.set(0);
    assert_eq!(
        run(r#"
        const iterator = Array.prototype[Symbol.iterator];
        const apply = Function.prototype.apply;
        let log = '';
        function Wrapper() { this.initialize.apply(this, arguments); }
        function initialize(a) { log += 'body ' + a; }
        Object.defineProperty(Array.prototype, Symbol.iterator, {
            get() { log += 'iterator, '; return iterator; }, configurable: true,
        });
        Object.defineProperty(Wrapper.prototype, 'initialize', {
            get() { log += 'method, '; return initialize; },
        });
        Object.defineProperty(initialize, 'apply', {
            get() { log += 'apply, '; return apply; },
        });
        new Wrapper(42);
        log;
        "#),
        "iterator, method, apply, body 42"
    );
    assert_eq!(HITS.get(), 0);
}

#[test]
fn forwarding_uses_the_live_intrinsic_apply() {
    use super::forward_args::HITS;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    HITS.set(0);
    engine
        .eval(
            r#"
        void Array.prototype[Symbol.iterator];
        void Function.prototype.apply;
        function Wrapper() { this.initialize.apply(this, arguments); }
        Wrapper.prototype.initialize = function (a) { this.value = a; };
        for (let i = 0; i < 30; i++) new Wrapper(0);
        "#,
            options.clone(),
        )
        .unwrap();
    let warm = HITS.get();
    assert!(warm > 0);
    assert_eq!(
        engine
            .eval_to_string(
                r#"
            Function.prototype.apply = function (receiver, args) {
                receiver.value = args[0] + (args.callee === Wrapper ? 1 : 0);
            };
            new Wrapper(41).value;
            "#,
                options,
            )
            .unwrap(),
        "42"
    );
    assert_eq!(HITS.get(), warm);
}

#[test]
fn forwarding_cross_realm_apply_stays_generic() {
    use super::forward_args::HITS;

    HITS.set(0);
    assert_eq!(
        run_with_other_realm(
            r#"
            void Array.prototype[Symbol.iterator];
            void Function.prototype.apply;
            function Wrapper() { this.initialize.apply(this, arguments); }
            Wrapper.prototype.initialize = other.Function('v', 'this.value = v');
            var result;
            for (let i = 0; i < 30; i++) result = new Wrapper(42);
            result.value;
        "#
        ),
        "42"
    );
    assert_eq!(HITS.get(), 0);
}

#[test]
fn forwarding_keeps_allocation_failpoints_and_interrupt_checks() {
    use super::forward_args::HITS;
    use crate::value::{Abrupt, Value};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    HITS.set(0);
    engine
        .eval(
            r#"
        void Array.prototype[Symbol.iterator];
        void Function.prototype.apply;
        function wrapper() { this.initialize.apply(this, arguments); }
        var receiver = { initialize: function () {} };
        for (let i = 0; i < 30; i++) wrapper.call(receiver);
        "#,
            options.clone(),
        )
        .unwrap();
    let warm = HITS.get();
    assert!(warm > 0);
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        ctx.reserve_stack(64).unwrap();
        let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
        let wrapper_key = ctx.intern_str("wrapper").unwrap();
        let receiver_key = ctx.intern_str("receiver").unwrap();
        let wrapper = super::property::get_property(ctx, global, wrapper_key).unwrap();
        let receiver = super::property::get_property(ctx, global, receiver_key).unwrap();
        let wrapper = ctx.root(wrapper).unwrap();
        let receiver = ctx.root(receiver).unwrap();
        let ledger = ctx.heap().ledger.clone();
        ledger.fail_after(Some(0));
        assert_eq!(
            super::call::call(ctx, wrapper, receiver, crate::Args::empty()),
            Err(Abrupt::Thrown)
        );
        assert!(ctx.take_exception().unwrap().1);
        assert!(ctx.runtime.vm.frames.is_empty());
        assert!(!ledger.failpoint_armed());

        let old_limit = ctx.runtime.vm.limits.stack_bytes;
        ctx.runtime.vm.limits.stack_bytes = size_of::<crate::vm::CallFrame>()
            + (ctx.runtime.vm.stack.len() + 18) * size_of::<Value>();
        assert_eq!(
            super::call::call(ctx, wrapper, receiver, crate::Args::empty()),
            Err(Abrupt::Thrown)
        );
        assert!(!ctx.take_exception().unwrap().1);
        assert!(ctx.runtime.vm.frames.is_empty());
        ctx.runtime.vm.limits.stack_bytes = old_limit;
    });
    assert_eq!(HITS.get(), warm);
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        polls == 3
    })));
    assert!(matches!(
        engine.eval("for (;;) wrapper.call(receiver);", options),
        Err(EngineError::Interrupted { .. })
    ));
    assert_eq!(HITS.get(), warm);
}

#[test]
fn forwarding_frames_disappear_after_argument_reads() {
    assert_eq!(
        run(r#"
        Error.prepareStackTrace = (_, frames) => frames;
        function capture() { return new Error().stack; }
        let before;
        const args = { get length() { before = new Error().stack; return 0; } };
        const forwarded = [capture.call(null), capture.apply(null, []), Reflect.apply(capture, null, args)];
        const construct = Reflect.construct(capture, []);
        [forwarded.every(frames => frames.length === 2 && !frames[0].isConstructor()
                         && frames[1].getFunctionName() === null),
         before[1].getFunctionName(), before[1].isNative(),
         construct[0].isConstructor(), construct[1].getFunctionName(), construct[1].isNative(),
         construct[2].getFunctionName() === null].join('|');
        "#),
        "true|apply|true|true|construct|true|true"
    );
}

#[test]
fn stack_hooks_keep_the_original_error_and_respect_the_limit() {
    assert_eq!(
        run(r#"
        let result = [Error.stackTraceLimit];
        let limit = {valueOf() { throw new Error('conversion'); }};
        Error.stackTraceLimit = limit;
        Error.prepareStackTrace = (_, frames) => frames.length;
        result.push(Error.stackTraceLimit === limit, new Error('original').stack);
        Error.stackTraceLimit = Infinity;
        function depth(n) { return n ? depth(n - 1) : new Error().stack; }
        result.push(depth(70));
        Error.stackTraceLimit = 1.8;
        Error.prepareStackTrace = (error, frames) => {
            result.push(frames.length, new Error().stack === undefined);
            throw new Error('formatting');
        };
        try { noSuchGlobal; } catch (error) {
            result.push(error instanceof ReferenceError, error.stack === null);
        }
        result.join('|');
        "#),
        "10|true|0|64|1|true|true|true"
    );
}

#[test]
fn interrupt_during_stack_preparation_escapes_javascript_handlers() {
    use crate::tests::Shared;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let interrupt = Shared::new(false);
    let realm = engine.default_realm();
    engine
        .runtime_mut()
        .with_scope(realm, |ctx| {
            let interrupt = interrupt.clone();
            let signal = ctx.new_function("signal", 0, move |ctx, _| {
                interrupt.set(true);
                ctx.root(crate::value::Value::UNDEFINED)
            })?;
            ctx.define_global("signal", signal)
        })
        .unwrap();
    engine.set_interrupt_handler(Some(Box::new(move || interrupt.replace(false))));
    let result = engine.eval(
        "Error.prepareStackTrace = () => { signal(); while (true) {} };
         try { noSuchGlobal; } catch {}",
        EvalOptions::default(),
    );
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    assert!(engine.runtime_mut().pending_exception().is_none());
}

#[test]
fn captured_stack_filters_frames_and_honors_own_stack() {
    assert_eq!(
        run(r#"
        const target = {};
        Error.prepareStackTrace = (_, frames) => frames;
        function frame() { Error.captureStackTrace(target, frame); }
        function parent() { frame(); }
        parent();
        let d = Object.getOwnPropertyDescriptor(target, 'stack');
        Error.prepareStackTrace = e => { e.stack = 'own'; return 'hidden'; };
        const e = new Error();
        delete e.stack;
        [d.value[0].getFunctionName(), d.enumerable, d.configurable, d.writable,
         e.stack === undefined].join('|');
        "#),
        "parent|false|true|true|true"
    );
}

#[test]
fn captured_stack_throws_when_the_target_rejects_the_property() {
    assert_eq!(
        run(r#"
        const capture = target => {
            try { Error.captureStackTrace(target); return typeof target.stack; }
            catch (error) { return error.name; }
        };
        const fixed = {};
        Object.defineProperty(fixed, 'stack', { value: 1, writable: true });
        [capture({}), capture(Object.preventExtensions({})), capture(Object.seal({ stack: 1 })),
         capture(fixed), capture(new Proxy({}, { defineProperty: () => false }))].join()
        "#),
        "string,TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn syntax_and_iterator_frames_keep_the_source_location() {
    assert_eq!(
        run(r#"
        let positions = [];
        Error.prepareStackTrace = (_, frames) => frames;
        function add(site) {
            positions.push(site.getLineNumber() + ':' + site.getColumnNumber());
        }
        for (const source of ['let n = 123bcd', '`xyz\nabc', '`xyz\nabc`; let n = @', "  'ab\\\ncd"]) {
            try { eval(source); } catch (e) {
                if (source.includes('123bcd')) positions.push(e.message);
                positions.push(e.stack[0].getFileName());
                add(e.stack[0]);
            }
        }
        var iterable = {
            [Symbol.iterator]() { return {next: () => ({value: 1, done: false}),
                return() { add(new Error().stack[1]); return {}; }}; }
        };
        eval('for (const x of iterable) {\n  break;\n}\nfor (const [x] of [iterable]) break;');
        Error.prepareStackTrace = undefined;
        try { (0, eval)('   missingName'); }
        catch (e) { positions.push(e.stack.includes('<input>:1:4')); }
        try { (0, eval)('  (missingName)()'); }
        catch (e) { positions.push(e.stack.includes('<input>:1:4')); }
        positions.push(eval('  var sample = new Error("sample"); sample.stack.includes("<input>:1:20")'));
        positions.join('|');
        "#),
        "invalid number literal|<input>|1:9|<input>|1:1|<input>|2:15|<input>|1:3|1:1|4:12|true|true|true"
    );
}

#[test]
fn type_errors_describe_the_key_or_the_declared_function() {
    assert_eq!(
        run(r#"
        let result = [];
        let calls = 0;
        let key = { [Symbol.toPrimitive]() { calls++; } };
        for (const k of ['x', 42, Symbol('local'), Symbol.iterator, key, '\ud800']) {
            try { null[k]; } catch (e) { result.push(e.message); }
        }
        try { undefined.x; } catch (e) { result.push(e.message); }
        function* Declared() {}
        Object.defineProperty(Declared, 'name', { value: 'changed' });
        let inferred = function* () {};
        for (const f of [Declared, inferred]) {
            try { new f(); } catch (e) { result.push(e.message); }
        }
        result[5] = result[5].charCodeAt(22);
        result.push(calls);
        result.join('|');
        "#),
        "cannot read property 'x' of null|cannot read property '42' of null|cannot read property 'local' of null|cannot read property 'Symbol.iterator' of null|cannot read property '{}' of null|55296|cannot read property 'x' of undefined|Declared is not a constructor|not a constructor|0"
    );
}

#[test]
fn executes_compiled_closures_and_finally() {
    assert_eq!(
        run(
            "function f(n) { let y = n; return () => ++y; } let g = f(40); try { g(); } finally { g(); } g()"
        ),
        "43"
    );
}

#[test]
fn handles_number_and_bigint_conversions() {
    assert_eq!(run("+\"0x3a67a9c3787c65c1e5\""), "1.0773808726543752e+21");
    assert_eq!(run("-(2n ** 89n) / 4n"), "-154742504910672534362390528");
    assert_eq!(
        run("9007199254740993n == ' 9007199254740993\\ufeff'"),
        "true"
    );
}

#[test]
fn short_bigint_arithmetic_spills_at_the_signed_payload_limits() {
    assert_eq!(
        run(r#"
        let min = -(2n ** 46n), max = 2n ** 46n - 1n;
        let results = [max + 1n, min - 1n, min * -1n, min / -1n, -min];
        let p = max++, q = min--;
        results.push(p, max, q, min, min % -2n);
        results.join('|');
        "#),
        "70368744177664|-70368744177665|70368744177664|70368744177664|70368744177664|70368744177663|70368744177664|-70368744177664|-70368744177665|-1"
    );
}

#[test]
fn short_bigint_arithmetic_keeps_js_signs_and_range_errors() {
    assert_eq!(
        run(r#"
        let x = -37n, y = 2n, n = -2n;
        let result = [x + y, x - y, x * y, x / y, x % y, -x / n, -x % n,
            x & y, x | y, x ^ y, ~x, x << n, x >> n, x >> 64n, 3n >> -64n,
            (-1n) ** 70368744177663n, y ** 45n, y ** 46n, 0n << 1073741760n];
        for (const op of [() => x / 0n, () => x % 0n, () => y ** -1n,
            () => x >>> 1n, () => 1n << 1073741760n]) {
            try { op(); } catch (e) { result.push(e.name); }
        }
        result.join('|');
        "#),
        "-35|-39|-74|-18|-1|-18|1|2|-37|-39|36|-10|-148|-1|55340232221128654848|-1|35184372088832|70368744177664|0|RangeError|RangeError|RangeError|TypeError|RangeError"
    );
}

#[test]
fn short_bigint_multiply_divide_remainder_and_power_keep_interrupt_checks() {
    use crate::tests::Shared;

    for op in ["*", "/", "%", "**"] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine
            .eval("var a = 3n, b = 2n", EvalOptions::default())
            .unwrap();
        let polls = Shared::new(0);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                polls.get() == 3
            }
        })));
        assert!(
            matches!(
                engine.eval(
                    &format!("try {{ a {op} b }} catch {{}}"),
                    EvalOptions::default()
                ),
                Err(EngineError::Interrupted { .. })
            ),
            "{op}"
        );
        assert_eq!(polls.get(), 3, "{op}");
    }
}

#[test]
fn field_cache_does_not_keep_shapes_alive_or_skip_accessors() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    engine
        .eval(
            r#"
        function read(o) { return o.slot; }
        function write(o, x) { 'use strict'; o.slot = x; }
        read({ extra: 0, slot: 1 });
    "#,
            options.clone(),
        )
        .unwrap();
    let heap = engine.runtime().heap();
    let cached_shape = heap
        .bytecode
        .iter()
        .filter_map(|(_, code)| code.compiled.as_ref())
        .filter_map(|code| code.fast.as_deref())
        .flat_map(|fast| fast.caches.iter().map(|cell| cell.get()))
        .find_map(|entry| match entry {
            crate::vm::InlineCache::Own { shape, slot: 1, .. } => Some(shape),
            _ => None,
        })
        .unwrap();
    assert!(heap.shapes.get_weak(cached_shape).is_some());
    engine.collect_garbage();
    assert!(
        engine
            .runtime()
            .heap()
            .shapes
            .get_weak(cached_shape)
            .is_none()
    );
    assert_eq!(
        engine
            .eval_to_string(
                r#"
        let data = { slot: 2 }, getter = { get slot() { return 3; } };
        let result = [read(data), read(getter)];
        write(data, 4);
        result.push(read(data));
        Object.defineProperty(data, 'slot', { writable: false });
        try { write(data, 5); } catch (e) { result.push(e.name); }
        result.push(read(data), read(new Proxy(data, { get() { return 6; } })));
        result.join('|');
    "#,
                options
            )
            .unwrap(),
        "2|3|4|TypeError|4|6"
    );
}

#[test]
fn global_cache_rechecks_new_lexical_bindings_across_scripts() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    assert_eq!(
        engine
            .eval_to_string(
                r#"
        globalThis.shadow = 1;
        function read() { return shadow; }
        function write(value) { 'use strict'; shadow = value; }
        read(); write(2); read();
    "#,
                options.clone()
            )
            .unwrap(),
        "2"
    );
    assert_eq!(
        engine
            .eval_to_string(
                r#"
        let shadow = 3;
        let before = read();
        write(4);
        [before, read(), globalThis.shadow].join('|');
    "#,
                options
            )
            .unwrap(),
        "3|4|2"
    );
}

thread_local! {
    pub(super) static WIDE_INDEX_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn existing_dense_elements_accept_exact_number_and_string_keys() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    engine
        .eval("var kept = [null, null, null]", options.clone())
        .unwrap();
    engine.collect_garbage();
    WIDE_INDEX_HITS.set(0);
    engine
        .eval(
            r#"
        function write(a, i, v) { a[i] = v; }
        write(kept, '1', { value: 10 });
        write(kept, -0, { value: 30 });
        write(kept, Math.sqrt(4), { value: 2 });
    "#,
            options.clone(),
        )
        .unwrap();
    assert_eq!(WIDE_INDEX_HITS.get(), 3);
    engine.collect_garbage();
    assert_eq!(
        engine
            .eval_to_string("kept[0].value + kept[1].value + kept[2].value", options)
            .unwrap(),
        "42"
    );
}

#[test]
fn index_key_guards_leave_holes_noncanonical_keys_and_exotics_generic() {
    WIDE_INDEX_HITS.set(0);
    assert_eq!(
        run(r#"
            function write(a, i, v) { 'use strict'; a[i] = v; }
            const a = [5];
            write(a, '-0', 10);
            write(a, '00', 11);
            write(a, 0.5, 12);
            write(a, NaN, 13);
            write(a, Infinity, 14);
            write(a, 4294967295, 15);
            const before = a.length;
            write(a, '4294967294', 16);
            const typed = new Uint8Array(1);
            let conversions = 0;
            write(typed, '-0', { valueOf() { conversions++; return 99; } });
            const beforeTyped = typed[0];
            write(typed, -0, 17);
            const hole = [,];
            let setter;
            Object.defineProperty(Array.prototype, '0', {
                configurable: true, set(v) { setter = v; },
            });
            write(hole, '0', 18);
            delete Array.prototype[0];
            let order = '';
            const p = new Proxy({}, { set(_, key, value) { order += key + '=' + value; return true; } });
            const key = { [Symbol.toPrimitive](hint) { order += hint + ':'; return 1; } };
            p[key] = (order += 'rhs:', 19);
            [a[0], a['-0'], a['00'], a[0.5], a.NaN, a.Infinity, a[4294967295], a[4294967294],
             before, a.length, beforeTyped, typed[0], conversions, setter, 0 in hole, order].join(',');
        "#),
        "5,10,11,12,13,14,15,16,1,4294967295,0,17,1,18,false,rhs:string:1=19"
    );
    assert_eq!(WIDE_INDEX_HITS.get(), 0);
}

#[test]
fn indexed_access_leaves_holes_and_invalid_typed_views_to_the_slow_path() {
    assert_eq!(
        run(r#"
        function read(a, i) { return a[i]; }
        function write(a, i, v) { 'use strict'; a[i] = v; }
        let a = [1, 2];
        write(a, 0, 3);
        let before = read(a, 0);
        delete a[0];
        Object.defineProperty(Array.prototype, '0', {
            configurable: true, get() { return 4; }
        });
        let hole = read(a, 0);
        delete Array.prototype[0];
        Object.freeze(a);
        let frozen;
        try { write(a, 1, 5); } catch (e) { frozen = e.name; }
        let b = new ArrayBuffer(8, { maxByteLength: 16 });
        let t = new Int32Array(b, 4, 1);
        write(t, 0, -9);
        let present = read(t, 0);
        b.resize(4);
        let calls = 0;
        write(t, 0, { valueOf() { calls++; return 5; } });
        let small = read(t, 0);
        b.resize(8);
        let restored = read(t, 0);
        b.transfer();
        let detached = read(t, 0);
        let u = new BigUint64Array(1);
        write(u, 0, -1n);
        [before, hole, frozen, present, small, restored, detached, calls, read(u, 0)].join('|');
    "#),
        "3|4|TypeError|-9||0||1|18446744073709551615"
    );
}

#[test]
fn primitive_property_reads_keep_the_receiver_and_string_indices() {
    assert_eq!(
        run(r#"
        Object.defineProperty(String.prototype, '0', {value: 'shadowed'});
        Object.defineProperty(String.prototype, '1', {get() {'use strict'; return this;}});
        Object.defineProperty(Number.prototype, 'key', {get() {'use strict'; return this;}});
        let pair = '\uD83D' + '\uDE00';
        ['x'[0], 'x'[1], pair.length, pair[1].charCodeAt(0).toString(16), (7).key === 7].join('|')
        "#),
        "x|x|2|de00|true"
    );
}

#[test]
fn numeric_property_keys_preserve_proxy_key_strings() {
    assert_eq!(
        run(r#"
        let seen = [];
        let key = { [Symbol.toPrimitive](hint) { seen.push(hint); return -0; } };
        let proxy = new Proxy({}, {get(_, key) { return key; }});
        [proxy[key], proxy[3], proxy[1073741823], proxy[1073741824], proxy[-1],
         proxy[1.25], proxy[NaN], seen.join(',')].join('|')
        "#),
        "0|3|1073741823|1073741824|-1|1.25|NaN|string"
    );
}

thread_local! {
    pub(super) static FUSED_NULLISH_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn fused_loose_nullish_branches_preserve_html_dda_and_coercion() {
    use crate::{Value, object::ObjectFlags};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    engine.eval("var dda = {};", options.clone()).unwrap();
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
        let key = ctx.intern_str("dda").unwrap();
        let value = super::property::get_property(ctx, global, key).unwrap();
        ctx.runtime
            .heap
            .objects
            .write(value.as_object().unwrap())
            .unwrap()
            .flags |= ObjectFlags::IS_HTML_DDA;
    });
    FUSED_NULLISH_HITS.set(0);
    assert_eq!(
        engine.eval_to_string(r#"
            function eq(a, b) { if (a == b) return true; return false; }
            function ne(a, b) { if (a != b) return true; return false; }
            function strictEq(a, b) { if (a === b) return true; return false; }
            function eqTwice(a, b) { let n = 0; do { if (++n === 2) break; } while (a == b); return n; }
            function neTwice(a, b) { let n = 0; do { if (++n === 2) break; } while (a != b); return n; }
            let calls = 0;
            let object = { [Symbol.toPrimitive]() { calls++; throw 7; } };
            let caught;
            try { eq(object, 1); } catch (e) { caught = e; }
            [eq(null, undefined), eq(dda, null), eq(undefined, dda), ne(object, null),
             ne(undefined, dda), eqTwice(null, undefined), neTwice(object, undefined),
             strictEq(dda, undefined), eq(NaN, NaN), eq(0, -0), caught, calls].join(',');
        "#, options).unwrap(),
        "true,true,true,true,false,2,2,false,false,true,7,1"
    );
    assert_eq!(FUSED_NULLISH_HITS.get(), 7);
}

#[test]
fn a_backward_nullish_branch_keeps_interrupt_ticks() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    engine
        .eval(
            "function wait(a, b) { do {} while (a == b); }",
            options.clone(),
        )
        .unwrap();
    FUSED_NULLISH_HITS.set(0);
    // Only the loop's polls count, not those before it starts, such as a
    // collection's.
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        if FUSED_NULLISH_HITS.get() == 0 {
            return false;
        }
        polls += 1;
        polls == 4
    })));
    assert!(matches!(
        engine.eval("wait(null, undefined);", options),
        Err(EngineError::Interrupted { .. })
    ));
    assert!((1..=4 * crate::vm::INTERRUPT_TICKS as usize).contains(&FUSED_NULLISH_HITS.get()));
}

#[test]
fn number_operations_preserve_signed_zero_and_unordered_comparisons() {
    assert_eq!(
        run(r#"
        let z = -0, n = NaN, inf = Infinity;
        [Object.is(z / 3, -0), Object.is(z * -1, 0), z == 0, n == n,
         n <= 1, 1 >= n, 1 ** inf, 0xffffffff >>> 0, ~4294967295,
         -1.9 >>> 0, 0xfffffffe + 2].join('|')
        "#),
        "true|true|true|false|false|false|NaN|4294967295|0|4294967295|4294967296"
    );
}

#[test]
fn numeric_binary_operators_coerce_the_left_operand_first() {
    assert_eq!(
        run(r#"
        let log = [];
        function left() {
            log.push('left');
            return { valueOf() { log.push('left numeric'); return Symbol(); } };
        }
        function right() {
            log.push('right');
            return { valueOf() { log.push('right numeric'); throw new Error(); } };
        }
        try { left() & right(); } catch (e) { log.push(e.name); }
        log.join(',')
    "#),
        "left,right,left numeric,TypeError"
    );
}

#[test]
fn computed_references_check_the_base_and_reuse_the_key() {
    assert_eq!(
        run(r#"
        let log = [];
        let key = { toString() { log.push('key'); return 'p'; } };
        function property() { log.push('property'); return key; }
        function rhs() { log.push('rhs'); return 4; }
        try { null[property()]; } catch (e) { log.push(e.name); }
        try { null[property()] *= rhs(); } catch (e) { log.push(e.name); }
        let obj = { p: 2 };
        obj[property()] *= rhs();
        log.push(obj[property()]++);
        log.push(obj.p);
        log.join(',')
    "#),
        "property,TypeError,property,TypeError,property,key,rhs,property,key,8,9"
    );
}

#[test]
fn global_data_reads_and_writes_respect_binding_changes() {
    assert_eq!(
        run(r#"
        'use strict';
        let log = [];
        Object.defineProperty(globalThis, 'count', {value: 1, writable: true, configurable: true});
        count = 2;
        log.push(count);
        function shadow() { let count = 3; return eval('count = 4; count'); }
        log.push(shadow(), count);
        Object.defineProperty(globalThis, 'count', {
          get() { log.push('get'); return 5; },
          set(value) { log.push('set', value); }
        });
        count = 6;
        log.push(count);
        Object.defineProperty(globalThis, 'count', {value: 7, writable: false});
        try { count = 8; } catch (error) { log.push(error.name); }
        log.push(count);
        delete globalThis.count;
        try { count; } catch (error) { log.push(error.name); }
        Object.setPrototypeOf(globalThis, new Proxy(Object.getPrototypeOf(globalThis), {
            has(target, key) { return key === 'count' || Reflect.has(target, key); },
            get(target, key, receiver) {
                return key === 'count' ? receiver === globalThis : Reflect.get(target, key, receiver);
            }
        }));
        log.push(count);
        log.join('|')
        "#),
        "2|4|2|set|6|get|5|TypeError|7|ReferenceError|true"
    );
}

#[test]
fn strict_assignment_rechecks_the_resolved_object_binding() {
    assert_eq!(
        run(r#"
        Object.defineProperty(globalThis, 'x', { value: 1, configurable: true });
        Object.defineProperty(globalThis, 'y', {
            configurable: true,
            get() { delete globalThis.y; return 1; }
        });
        (function () {
            'use strict';
            let log = [];
            try { x = (delete globalThis.x, 2); } catch (e) { log.push(e.name); }
            try { ++y; } catch (e) { log.push(e.name); }
            log.push('x' in globalThis, 'y' in globalThis);
            return log.join(',');
        })()
    "#),
        "ReferenceError,ReferenceError,false,false"
    );
}

#[test]
fn applies_and_constructs_proxies() {
    assert_eq!(
        run(
            "let f = new Proxy(() => 1, { apply(t,r,a) { return r.x + a[0] } }); Reflect.apply(f, {x: 19}, [23])"
        ),
        "42"
    );
    assert_eq!(
        run(
            "let f = new Proxy(function(){}, { construct(t,a,n) { return { answer: a[0] } } }); new f(42).answer"
        ),
        "42"
    );
    assert_eq!(
        run(
            "let count = 0; let target = new Proxy(function(){}, {get(t,k,r){ if (k === 'prototype') count++; return Reflect.get(t,k,r); }}); Reflect.construct(new Proxy(Map, {}), [], target); count"
        ),
        "1"
    );
}

pub(super) fn run_with_other_realm(script: &str) -> String {
    use crate::Value;
    use crate::builtins::define_data;
    use crate::shape::PropFlags;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let realm = engine.default_realm();
    engine
        .runtime_mut()
        .with_scope(realm, |ctx| {
            let other = ctx.create_realm_with_builtins()?;
            let other = ctx.root(Value::object(ctx.heap().realm(other).global_object))?;
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            let key = ctx.intern_str("other")?;
            define_data(ctx, global, key, other, PropFlags::DEFAULT_DATA)?;
            Ok::<_, crate::Abrupt>(())
        })
        .unwrap();
    engine
        .eval_to_string(script, EvalOptions::default())
        .unwrap()
}

#[test]
fn shares_a_frozen_throw_type_error_within_each_realm() {
    assert_eq!(
        run_with_other_realm(
            r#"
                const caller = Object.getOwnPropertyDescriptor(Function.prototype, 'caller');
                const args = Object.getOwnPropertyDescriptor(Function.prototype, 'arguments');
                const thrower = caller.get;
                const otherThrower = Object.getOwnPropertyDescriptor(other.Function.prototype, 'caller').get;
                function strict() { 'use strict'; return arguments; }
                function nonSimple(x = 0) { return arguments; }
                function sloppy() {}
                const callee = o => Object.getOwnPropertyDescriptor(o, 'callee');
                delete Function.prototype.caller;
                delete Function.prototype.arguments;
                [caller.set === thrower, args.get === thrower, args.set === thrower,
                 callee(strict()).get === thrower, callee(strict()).set === thrower,
                 callee(nonSimple()).get === thrower, thrower !== otherThrower,
                 Object.getOwnPropertyNames(thrower).join(','), Object.isFrozen(thrower),
                 (() => { try { thrower.call(sloppy); } catch(e) { return e instanceof TypeError; } })()].join(';');
                "#
        ),
        "true;true;true;true;true;true;true;length,name;true;true"
    );
}

#[test]
fn legacy_function_arguments_snapshot_the_innermost_call() {
    assert_eq!(
        run(r#"
            function f(a) {
                if (a === 1) return [f(2, 'extra'), f.arguments[0]];
                a = 3;
                const first = f.arguments;
                const second = f.arguments;
                first[0] = 4;
                return [first !== second, second[0], second[1], second.length,
                        second.callee === f, f.arguments[0], a];
            }
            const descriptor = Object.getOwnPropertyDescriptor(f, 'arguments');
            [f.arguments === null, f(1), f.arguments === null,
             descriptor.enumerable, descriptor.configurable, descriptor.set === undefined].join(';');
        "#),
        "true;true,3,extra,2,true,3,3,1;true;false;false;true"
    );
}

#[test]
fn legacy_function_caller_respects_stack_boundaries() {
    assert_eq!(
        run_with_other_realm(
            r#"
            function observe() { return observe.caller; }
            function parent() { return eval('eval(\"observe.call(null)\")'); }
            function strict() { 'use strict'; const caller = observe(); return caller; }
            function native() { return [0].map(observe)[0]; }
            const foreign = other.Function('observe', 'return observe()');
            function throws(f) {
                try { f(); } catch (error) { return error instanceof TypeError; }
                return false;
            }
            const getter = Object.getOwnPropertyDescriptor(observe, 'caller').get;
            const arrow = () => {};
            const method = { m() { return observe(); } }.m;
            [observe.caller === null, observe() === null, parent() === parent,
             strict() === null, native() === null, foreign(observe) === null,
             method() === method, throws(() => arrow.caller), throws(() => method.arguments),
             throws(() => getter.call(foreign))].join(';');
        "#
        ),
        "true;true;true;true;true;true;true;true;true;true"
    );
}

#[test]
fn legacy_function_caller_hides_host_functions() {
    use crate::{Args, ExecCtx, Handle, JsResult, NativeFnId, Value};

    fn relay<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
        crate::ops::call::call(ctx, args.get(0).unwrap(), this, Args::empty())
    }

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let realm = engine.default_realm();
    engine.runtime_mut().set_native_dispatch(&[relay]);
    engine
        .runtime_mut()
        .with_scope(realm, |ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            let relay = ctx.new_native(NativeFnId(0), false)?;
            let key = ctx.intern_str("relay")?;
            crate::builtins::define_data(
                ctx,
                global,
                key,
                relay,
                crate::shape::PropFlags::DEFAULT_DATA,
            )
        })
        .unwrap();
    assert_eq!(
        engine
            .eval_to_string(
                "function observe() { return observe.caller; }
             function parent() { return relay(observe); }
             parent() === null",
                EvalOptions::default(),
            )
            .unwrap(),
        "true"
    );
}

#[test]
fn call_and_construct_choose_the_error_realm() {
    assert_eq!(
        run_with_other_realm(
            r#"
            function throws(ctor, run) {
                try { run(); } catch (e) { return e.constructor === ctor; }
                return false;
            }
            const base = other.eval('(class {})');
            const derived = other.eval('(class extends Object { constructor() { return null; } })');
            const uninitialized = other.eval('(class extends Object { constructor() {} })');
            const tdz = other.eval('(function () { v = 1; let v; })');
            function revokeDuringPrototypeLookup(ctor) {
                const handle = Proxy.revocable(ctor, { get() { handle.revoke(); } });
                return throws(TypeError, () => new handle.proxy());
            }
            [throws(other.TypeError, () => base()), throws(TypeError, () => new derived()),
             throws(ReferenceError, () => new uninitialized()), throws(ReferenceError, () => tdz()),
             throws(other.TypeError, () => other.Function.prototype.apply.call(() => {}, null, 1)),
             throws(other.TypeError, () => other.Function.prototype.call.call(0)),
             throws(other.TypeError, () => other.Reflect.apply(() => {}, null, 1)),
             revokeDuringPrototypeLookup(function () {}), revokeDuringPrototypeLookup(Function)]
                 .join(',');
        "#
        ),
        "true,true,true,true,true,true,true,true,true"
    );
}

#[test]
fn packed_literals_are_fresh_arrays_in_the_executing_realm() {
    assert_eq!(
        run_with_other_realm(
            r#"
            const make = other.Function('return ["first", 2, true, null, 5n]');
            let writes = 0;
            Object.defineProperty(other.Array.prototype, '0', {
                set() { writes++; }, configurable: true,
            });
            try {
                const before = make();
                const after = make();
                const first = Object.getOwnPropertyDescriptor(before, '0');
                before[0] = 'changed';
                before.push(6);
                Object.getPrototypeOf(after) === other.Array.prototype &&
                    first.writable && first.enumerable && first.configurable &&
                    first.value === 'first' && before[0] === 'changed' && before.length === 6 &&
                    after.length === 5 && after[0] === 'first' && after[4] === 5n && writes === 0;
            } finally {
                delete other.Array.prototype[0];
            }
        "#
        ),
        "true"
    );
}

#[test]
fn array_literals_keep_holes_and_evaluate_spreads_and_calls_in_order() {
    assert_eq!(
        run(r#"
            let log = '';
            function record() { log += 'call,'; return 1; }
            const spread = { *[Symbol.iterator]() { log += 'spread'; yield 3; } };
            const array = [record(), , ...spread, 4, ,];
            [log, array.toString(), array.length, 1 in array, 4 in array].join('|');
        "#),
        "call,spread|1,,3,4,|5|false|false"
    );
}

#[test]
fn packed_literal_uses_its_verified_stack_budget() {
    let source = SourceText::from_utf8("example.js", "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]");
    let image = sandbolt_compiler::compile_source(&source, Default::default()).unwrap();
    let entry = &image.functions[image.entry_function as usize];
    assert_eq!(entry.stack_size, 16);
    // The entry and this roots, the call's callee and this, then locals and operands.
    let slots = 4 + usize::from(entry.var_count) + usize::from(entry.stack_size);
    let exact = size_of::<crate::vm::CallFrame>() + slots * size_of::<crate::Value>();
    for (stack_bytes, fits) in [(exact, true), (exact - 1, false)] {
        let mut runtime = crate::Runtime::new(EngineLimits {
            stack_bytes,
            ..Default::default()
        })
        .unwrap();
        runtime.with_scope(runtime.default_realm(), |ctx| {
            let result = super::execute_image(ctx, &image, None, super::Origin::Caller);
            if fits {
                let id = result.unwrap().as_object().unwrap();
                let crate::object::ObjectData::Array(array) = &ctx.heap().object(id).data else {
                    panic!("expected an array");
                };
                assert_eq!(array.length, 16);
            } else {
                assert_eq!(result, Err(crate::Abrupt::Thrown));
                let error = ctx.pending_exception().unwrap();
                assert_eq!(error.as_object(), Some(ctx.realm().stack_error.object));
            }
        });
    }
}

#[test]
fn array_from_stack_releases_failed_backing_and_publishes_rooted_values() {
    use crate::{Abrupt, Value, arena::barrier_log::recording, object::ObjectData};

    let mut runtime = crate::Runtime::new(EngineLimits::default()).unwrap();
    #[cfg(feature = "gc_stress")]
    runtime.set_gc_stress_interval(usize::MAX);
    runtime.with_scope(runtime.default_realm(), |ctx| {
        let start = ctx.runtime.vm.stack.len();
        for _ in 0..10 {
            ctx.new_string("array element").unwrap();
        }
        let used = ctx.heap().ledger.used_bytes();
        let live = ctx.heap().objects.len();
        ctx.heap().ledger.fail_after(Some(1));
        assert!(matches!(
            super::array_from_stack(ctx, start, 10),
            Err(Abrupt::Thrown)
        ));
        assert!(ctx.take_exception().unwrap().1);
        ctx.heap().ledger.fail_after(None);
        assert_eq!(ctx.heap().ledger.used_bytes(), used);
        assert_eq!(ctx.heap().objects.len(), live);

        ctx.heap().ledger.set_gc_threshold(0);
        let before = ctx.heap().collection_count();
        let (array, writes) = recording(|| super::array_from_stack(ctx, start, 10).unwrap());
        assert!(ctx.heap().collection_count() > before);
        let id = ctx.get(array).as_object().unwrap();
        let ObjectData::Array(array) = &ctx.heap().object(id).data else {
            panic!("expected an array");
        };
        assert_eq!(array.length, 10);
        assert_eq!(array.elements.capacity(), 10);
        assert_eq!(&*array.elements, &ctx.runtime.vm.stack[start..start + 10]);
        assert!(
            array
                .elements
                .iter()
                .copied()
                .all(|value: Value| ctx.heap().holds(value))
        );
        assert!(writes.saw::<crate::object::JsObject>(crate::arena::Store::Initial, id));
        assert!(!writes.saw::<crate::object::JsObject>(crate::arena::Store::Update, id));
    });
}

#[test]
fn array_length_coerces_before_rejecting_descriptor_flags() {
    assert_eq!(
        run(r#"
            let calls = 0;
            const array = [];
            Object.defineProperty(array, 'length', { writable: false });
            const value = { valueOf() { calls++; return -1; } };
            let rangeError = false;
            try {
                Reflect.defineProperty(array, 'length', { value, configurable: true });
            } catch (e) {
                rangeError = e instanceof RangeError;
            }
            [calls, rangeError, array.length, Array.of.length].join(',');
        "#),
        "2,true,0,0"
    );
}

#[test]
fn small_array_and_typed_array_sorts_compare_identical_values() {
    assert_eq!(
        run(r#"
            const o = {};
            function calls(list, method) {
                let n = 0;
                list[method]((a, b) => { if (a === b) n++; return 0; });
                return n;
            }
            [calls([o, o, o], 'sort'), calls([o, o, o], 'toSorted'),
             calls(new Int8Array([1, 1, 1]), 'sort'),
             calls(new BigInt64Array([1n, 1n, 1n]), 'toSorted')].join(',');
        "#),
        "2,2,2,2"
    );
}

#[test]
fn interrupts_backward_branches_without_running_finally() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let mut remaining = 20;
    engine.set_interrupt_handler(Some(Box::new(move || {
        remaining -= 1;
        remaining <= 0
    })));
    assert!(matches!(
        engine.eval(
            "var ran = false; try { for (;;) {} } finally { ran = true; }",
            EvalOptions::default()
        ),
        Err(EngineError::Interrupted { .. })
    ));
    engine.set_interrupt_handler(None);
    assert_eq!(
        engine
            .eval_to_string("ran", EvalOptions::default())
            .unwrap(),
        "false"
    );
}

#[test]
fn dispatches_property_proxy_traps_and_preserves_invariants() {
    assert_eq!(
        run(r#"
        let seen = [];
        let t = {};
        let p = new Proxy(t, {
            get(t,k,r) { seen.push('get'); return Reflect.get(t,k,r) },
            set(t,k,v,r) { seen.push('set'); return Reflect.set(t,k,v,r) },
            has(t,k) { seen.push('has'); return Reflect.has(t,k) },
            deleteProperty(t,k) { seen.push('delete'); return Reflect.deleteProperty(t,k) },
            getOwnPropertyDescriptor(t,k) { seen.push('descriptor'); return Reflect.getOwnPropertyDescriptor(t,k) },
            defineProperty(t,k,d) { seen.push('define'); return Reflect.defineProperty(t,k,d) },
            ownKeys(t) { seen.push('keys'); return ['z', 'x']; },
            getPrototypeOf(t) { seen.push('getProto'); return Reflect.getPrototypeOf(t) },
            setPrototypeOf(t,v) { seen.push('setProto'); return Reflect.setPrototypeOf(t,v) },
            isExtensible(t) { seen.push('extensible'); return Reflect.isExtensible(t) },
            preventExtensions(t) { seen.push('prevent'); return Reflect.preventExtensions(t) },
        });
        p.x = 1; p.x; 'x' in p; Reflect.ownKeys(p); delete p.x;
        Reflect.getPrototypeOf(p); Reflect.setPrototypeOf(p,null);
        Reflect.isExtensible(p); Reflect.preventExtensions(p);
        seen.join(',')
    "#),
        "set,descriptor,define,get,has,keys,delete,getProto,setProto,extensible,prevent"
    );
    assert_eq!(
        run(r#"
        const frozen = Object.freeze({x: 1});
        const attempts = [
            () => new Proxy(frozen, {get(){return 2}}).x,
            () => Reflect.set(new Proxy(frozen, {set(){return true}}), 'x', 2),
            () => Reflect.has(new Proxy(frozen, {has(){return false}}), 'x'),
            () => Reflect.deleteProperty(new Proxy(frozen, {deleteProperty(){return true}}), 'x'),
            () => Reflect.ownKeys(new Proxy(frozen, {ownKeys(){return []}})),
            () => Reflect.ownKeys(new Proxy({}, {ownKeys(){return ['x','x']}})),
            () => Reflect.defineProperty(new Proxy(frozen, {defineProperty(){return true}}), 'x', {value:2}),
            () => Reflect.getOwnPropertyDescriptor(new Proxy(frozen, {getOwnPropertyDescriptor(){}}), 'x'),
            () => Reflect.isExtensible(new Proxy(frozen, {isExtensible(){return true}})),
            () => Reflect.preventExtensions(new Proxy({}, {preventExtensions(){return true}})),
            () => Reflect.getPrototypeOf(new Proxy(frozen, {getPrototypeOf(){return null}})),
            () => Reflect.setPrototypeOf(new Proxy(frozen, {setPrototypeOf(){return true}}), null),
        ];
        attempts.map(f => { try { f(); return 'no'; } catch(e) { return e instanceof TypeError; } }).every(v => v === true)
    "#),
        "true"
    );
}

/// A dictionary-mode shape holds an ordinary object's index keys, but an
/// array, typed array or String object keeps its elements elsewhere, so
/// deleting an index must take their own path.
#[test]
fn deleting_an_index_from_an_exotic_object_in_dictionary_mode() {
    assert_eq!(
        run(r#"
        function grow(o, n) { for (let k = 0; k < n; k++) o['k' + k] = k; delete o.k0; return o; }
        const out = [];
        for (const n of [8, 9]) {
            const ta = grow(new Uint8Array(3), n), s = grow(new String('ab'), n);
            const a = grow([1, 2, 3], n);
            out.push([delete ta[0], delete ta['0'], delete s[1], delete s.length,
                Reflect.deleteProperty(ta, 0), ta[0], s[1], s.length,
                delete a[0], 0 in a, a[0], a.length].join());
        }
        const strict = (() => {
            'use strict';
            const ta = grow(new Uint8Array(3), 9), s = grow(new String('ab'), 9);
            return [() => delete ta[0], () => delete s[1]].map(f => {
                try { f(); return 'deleted'; } catch (e) { return e.name; }
            });
        })();
        [...out, ...strict].join(' | ')
    "#),
        [
            "false,false,false,false,false,0,b,2,true,false,,3",
            "false,false,false,false,false,0,b,2,true,false,,3",
            "TypeError",
            "TypeError",
        ]
        .join(" | ")
    );
}

/// Compiling collects garbage before it gives up for lack of room, as
/// allocating does, so a heap full of garbage doesn't fail a compile that
/// fits once the garbage goes.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn compiling_collects_before_it_runs_out_of_room() {
    assert_eq!(
        run(r#"
        const body = 'var a = 0; ' + 'a = a + 1; '.repeat(20000) + 'return a;';
        const garbage = () => 'x'.repeat(55e6).length;
        const ways = [
            () => Function(body)(),
            () => (0, eval)('(function () { ' + body + ' })()'),
            () => eval('(function () { ' + body + ' })()'),
        ];
        ways.map(compile => { garbage(); return compile(); }).join()
    "#),
        "20000,20000,20000"
    );
    // A host's script compiles the same way.
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    let script = format!("var a = 0; {} a", "a = a + 1; ".repeat(20000));
    engine
        .eval("'x'.repeat(55e6).length", options.clone())
        .unwrap();
    assert_eq!(engine.eval_to_string(&script, options).unwrap(), "20000");
}

/// The Function constructor measures its source from the strings its
/// arguments become before it copies them, so one string passed as many
/// parameters costs nothing past the parse byte limit. It counts a unit as
/// three bytes, as eval does.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn function_sources_are_measured_before_they_are_copied() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 32 << 20,
        ..EngineLimits::default()
    })
    .unwrap();
    // 150 parameters of 100,000 units each make 15 million units, 45 MB of
    // source as eval counts it.
    let script = "var s = 'a'.repeat(1e5);
        var args = new Array(150).fill(s);
        args.push('return 1');
        Function.apply(null, args)";
    let result = engine.eval(script, EvalOptions::default());
    assert!(
        matches!(result, Err(EngineError::OutOfMemory { .. })),
        "{result:?}"
    );
    assert_eq!(engine.out_of_memory_count(), 1);
    // A source that fits still compiles.
    assert_eq!(
        engine
            .eval_to_string(
                "Function.apply(null, new Array(20).fill(s).concat('return 1'))()",
                EvalOptions::default()
            )
            .unwrap(),
        "1"
    );
}

/// eval and the Function constructor measure a source's parsed text exactly
/// before they charge or copy anything, so a wide source that fits on its
/// length alone, but not with its parsed text and its copy, fails first.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn dynamic_sources_too_wide_to_fit_fail_before_they_are_copied() {
    use crate::ledger::HeapLedger;

    // Five million units of three bytes each, ten million bytes of string,
    // leave about 22 MB free under a 32 MiB cap: room for three bytes a unit
    // but not for the five that parsing them from a copy takes.
    let units = 5_000_000;
    for code in ["Function(source)", "eval(source)", "(0, eval)(source)"] {
        let limits = EngineLimits {
            heap_bytes: 32 << 20,
            ..EngineLimits::default()
        };
        let ledger = HeapLedger::new(limits.heap_bytes, 0).unwrap();
        let mut engine = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
        engine
            .eval(
                &format!("var source = '/*' + '\\u0800'.repeat({units}) + '*/';"),
                EvalOptions::default(),
            )
            .unwrap();
        engine.collect_garbage();
        let used = ledger.used_bytes();
        assert!(3 * units < limits.heap_bytes - used, "{code}");
        let result = engine.eval(code, EvalOptions::default());
        assert!(
            matches!(result, Err(EngineError::OutOfMemory { .. })),
            "{code}: {result:?}"
        );
        assert!(ledger.peak_bytes() < used + 2 * units, "{code}");
    }
}

/// eval and the Function constructor count a source's line table before
/// they copy it, so a source of many lines that fits on its text alone,
/// but not with four bytes a line beside it, fails first.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn dynamic_sources_of_many_lines_fail_before_they_are_copied() {
    use crate::ledger::HeapLedger;

    // 4.5 million newlines leave about 27 MB free under a 32 MiB cap: room
    // for their text and its copy, but not for the line table too.
    let lines = 4_500_000;
    for code in ["Function(source)", "eval(source)", "(0, eval)(source)"] {
        let limits = EngineLimits {
            heap_bytes: 32 << 20,
            ..EngineLimits::default()
        };
        let ledger = HeapLedger::new(limits.heap_bytes, 0).unwrap();
        let mut engine = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
        engine
            .eval(
                &format!("var source = '\\n'.repeat({lines});"),
                EvalOptions::default(),
            )
            .unwrap();
        engine.collect_garbage();
        let used = ledger.used_bytes();
        assert!(3 * lines < limits.heap_bytes - used, "{code}");
        let result = engine.eval(code, EvalOptions::default());
        assert!(
            matches!(result, Err(EngineError::OutOfMemory { .. })),
            "{code}: {result:?}"
        );
        assert!(ledger.peak_bytes() < used + 2 * lines, "{code}");
    }
}

/// The copy of the source that the Function constructor or eval parses
/// counts toward the heap cap while it lasts, and copying a long source polls
/// for a stop.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn dynamic_sources_are_charged_and_polled_as_they_are_copied() {
    use crate::ledger::HeapLedger;
    use crate::tests::Shared;

    let units = 4_000_000;
    for code in [
        "Function(comment + 'return 7')()",
        "eval(comment + '7')",
        "(0, eval)(comment + '7')",
    ] {
        let limits = EngineLimits::default();
        let ledger = HeapLedger::new(limits.heap_bytes, 0).unwrap();
        let mut engine = JsEngine::new_with_ledger(limits, ledger.clone()).unwrap();
        engine
            .eval(
                &format!("var comment = '/*' + 'x'.repeat({units}) + '*/';"),
                EvalOptions::default(),
            )
            .unwrap();
        engine.collect_garbage();
        let used = ledger.used_bytes();
        assert!(ledger.peak_bytes() < used + 2 * units, "{code}");
        let polls = Shared::new(0usize);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                false
            }
        })));
        assert_eq!(
            engine.eval_to_string(code, EvalOptions::default()).unwrap(),
            "7"
        );
        assert!(ledger.peak_bytes() >= used + 2 * units, "{code}");
        assert!(
            polls.get() >= units / crate::string::POLL_UNITS,
            "{code}: {} polls",
            polls.get()
        );
    }
}

/// Key lists of large objects fit a stack budget too small to hold a slot
/// per key, since that budget bounds calls rather than the heap. (Stress
/// builds collect too often to build the object in reasonable time.)
#[cfg(not(feature = "gc_stress"))]
#[test]
fn key_lists_of_large_objects_fit_a_small_stack() {
    let mut engine = JsEngine::new(EngineLimits {
        stack_bytes: 64 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    let script = r#"
        const o = {};
        for (let i = 0; i < 20000; i++) o['k' + i] = i;
        const lengths = [
            Object.keys(o), Object.getOwnPropertyNames(o), Reflect.ownKeys(o),
            Object.values(o), Object.entries(o),
            Object.keys(Object.getOwnPropertyDescriptors(o)),
            Object.keys(Object.assign({}, o)),
        ].map(list => list.length);
        const proxy = new Proxy(o, { ownKeys(target) { return Reflect.ownKeys(target); } });
        Object.freeze(o);
        [...lengths, Object.keys(proxy).length, Object.isFrozen(o)].join()
    "#;
    assert_eq!(
        engine
            .eval_to_string(script, EvalOptions::default())
            .unwrap(),
        "20000,20000,20000,20000,20000,20000,20000,20000,true"
    );
}

/// A proxy's keys stay in the atom table while a key list holds them, even
/// when nothing else does and the heap collects.
#[test]
fn proxy_key_lists_keep_their_keys_through_a_collection() {
    assert_eq!(
        run(r#"
        const proxy = new Proxy({}, {
            ownKeys() { return Array.from({ length: 64 }, (_, i) => 'fresh key ' + i); },
            getOwnPropertyDescriptor(target, key) {
                for (let i = 0; i < 200; i++) new Array(64).fill(key + i);
                return { value: key, enumerable: true, configurable: true };
            },
            get(target, key) { return key; },
        });
        const values = Object.values(proxy);
        [values.length, values[0], values[63]].join()
    "#),
        "64,fresh key 0,fresh key 63"
    );
}

#[test]
fn proxy_own_keys_checks_each_invariant() {
    assert_eq!(
        run(r#"
        const fixed = Object.defineProperty({ a: 1 }, 'fixed', { value: 1 });
        const closed = Object.preventExtensions({ x: 1, y: 2 });
        const s = Symbol('s');
        const keys = (target, list) => Reflect.ownKeys(new Proxy(target, { ownKeys: () => list }));
        [() => keys({}, ['a', 'b', 'a']), () => keys({}, [s, 'a', s]), () => keys({}, ['a', 1]),
         () => keys(fixed, ['a']), () => keys(closed, ['x']), () => keys(closed, ['y', 'x', 'z']),
         () => keys(closed, ['y', 'x']), () => keys(fixed, [s, 'fixed', 'extra']),
        ].map(f => { try { return f().map(String).join(' '); } catch (e) { return e.name; } })
            .join('|')
    "#),
        "TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|y x|Symbol(s) fixed extra"
    );
}

#[test]
fn proxy_own_keys_checks_a_long_list_in_one_pass() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    // Collecting at each allocation would make this timing measure the collector.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let build = "
        var target = {};
        for (var i = 0; i < 100000; i++) target['k' + i] = 1;
        Object.preventExtensions(target);
        var list = Reflect.ownKeys(target).reverse();
        var proxy = new Proxy(target, { ownKeys: () => list });
    ";
    engine
        .eval_to_string(build, EvalOptions::default())
        .unwrap();
    let start = std::time::Instant::now();
    let result = engine
        .eval_to_string("Reflect.ownKeys(proxy)[0]", EvalOptions::default())
        .unwrap();
    let elapsed = start.elapsed();
    assert_eq!(result, "k99999");
    // Searching the trap's list for each key took seconds here.
    assert!(elapsed.as_secs() < 2, "{elapsed:?}");
}

#[test]
fn string_typed_array_and_arguments_exotic_properties() {
    assert_eq!(
        run(r#"
        const s = new String('áb');
        const d = Object.getOwnPropertyDescriptor(s, '0');
        [s[0], s.length, Reflect.ownKeys(s).join(','), d.writable, Reflect.deleteProperty(s,'0')].join('|')
    "#),
        "á|2|0,1,length|false|false"
    );
    assert_eq!(
        run(r#"
        const a = new Uint8Array([1,2]);
        a[0] = 9;
        Object.setPrototypeOf(a, {NaN: 18});
        [a[0], a[1], a.NaN, Reflect.ownKeys(a), Reflect.deleteProperty(a,'0')].join('|')
    "#),
        "9|2||0,1|false"
    );
    assert_eq!(
        run(r#"
        function f(a) {
            a = 4; let x = arguments[0];
            arguments[0] = 7; let y = a;
            Object.defineProperty(arguments, '0', {writable:false});
            a = 12; let z = arguments[0];
            return [x,y,z].join(',');
        }
        f(2)
    "#),
        "4,7,7"
    );
}

#[test]
fn generator_captures_live_locals_across_suspension() {
    assert_eq!(
        run(r#"
        function* g(a) {
            let x = 2;
            yield () => ++x;
            try { yield arguments[0] + x; }
            finally { yield x; }
            return 42;
        }
        const i = g(10);
        const f = i.next().value;
        const first = f();
        const second = i.next().value;
        const third = i.return(99).value;
        const last = i.next();
        [first, second, third, last.value, last.done, f()].join(',')
    "#),
        "3,13,3,99,true,4"
    );
}

#[test]
fn initial_yield_requires_a_generator_frame() {
    let image = ProgramImage {
        functions: vec![FunctionBytecode {
            code: vec![Opcode::InitialYield as u8, Opcode::ReturnUndef as u8],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert!(matches!(
        engine.execute_image(&image, None),
        Err(EngineError::Thrown(exception)) if exception.message.contains("function cannot suspend")
    ));
}

#[test]
fn generators_read_the_prototype_after_parameter_initialization() {
    assert_eq!(
        run(r#"
        let log = [];
        function* g(a = (log.push('parameter'), g.prototype = null)) {
            log.push('body');
        }
        async function* ag(a = (log.push('async parameter'), ag.prototype = null)) {}
        let proto = g.prototype;
        let asyncProto = ag.prototype;
        let it = g();
        let asyncIt = ag();
        log.push(Object.getPrototypeOf(it) === proto);
        log.push(Object.getPrototypeOf(asyncIt) === asyncProto);
        it.next();
        log.join(',')
    "#),
        "parameter,async parameter,false,false,body"
    );
}

#[test]
fn async_generator_bare_return_does_not_await() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let opts = EvalOptions::default();
    engine
        .eval(
            r#"
        var log = [];
        async function* fallthrough() {}
        async function* bareReturn() { return; }
        async function* valueReturn() { return undefined; }
        Promise.resolve().then(() => log.push('tick 1')).then(() => log.push('tick 2'));
        fallthrough().next().then(() => log.push('fallthrough'));
        bareReturn().next().then(() => log.push('bare'));
        valueReturn().next().then(() => log.push('value'));
    "#,
            opts.clone(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.eval_to_string("log.join(',')", opts).unwrap(),
        "tick 1,fallthrough,bare,tick 2,value"
    );
}

#[test]
fn generator_delegation_and_throw_reenter_the_suspended_frame() {
    assert_eq!(
        run(r#"
        function* g() {
           try { yield* [1,2]; yield 3; }
           catch(x) { yield x + 1; }
        }
        const i = g();
        [i.next().value, i.next().value, i.next().value, i.throw(9).value, i.next().done].join(',')
    "#),
        "1,2,3,10,true"
    );
}

#[test]
fn promise_jobs_resume_async_functions_and_generators() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let opts = EvalOptions::default();
    engine
        .eval(
            r#"
        var log = [];
        (async () => {
            log.push('start');
            try { await Promise.reject(1); }
            catch(e) { log.push(e); }
            log.push(await 2);
            return 3;
        })().then(v => log.push(v));
        log.push('sync');
    "#,
            opts.clone(),
        )
        .unwrap();
    assert_eq!(
        engine
            .eval_to_string("log.join(',')", opts.clone())
            .unwrap(),
        "start,sync"
    );
    engine.run_jobs().unwrap();
    assert_eq!(
        engine
            .eval_to_string("log.join(',')", opts.clone())
            .unwrap(),
        "start,sync,1,2,3"
    );
    engine
        .eval(
            r#"
        log = [];
        async function* g() { yield Promise.resolve(1); yield 2; }
        let i = g();
        i.next().then(r => log.push(r.value));
        i.next().then(r => log.push(r.value));
        i.return(Promise.resolve(3)).then(r => log.push(r.value, r.done));
    "#,
            opts.clone(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.eval_to_string("log.join(',')", opts).unwrap(),
        "1,2,3,true"
    );
}

#[test]
fn module_graph_links_live_bindings_and_waits_for_cycle_roots() {
    use crate::embed::{ModuleLoader, ModuleSource};
    struct Loader;
    impl ModuleLoader for Loader {
        fn resolve(&self, specifier: &str, _: &str) -> Result<String, String> {
            Ok(specifier.trim_start_matches("./").into())
        }

        fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
            let source = match (name, module_type) {
                ("a", None) => {
                    "import 'b'; export function f() { return 7 } globalThis.events.push('a'); await 1; globalThis.events.push('a end')"
                }
                ("b", None) => {
                    "import {f} from 'a'; globalThis.events.push(f()); await 1; globalThis.events.push('b')"
                }
                ("c", None) => "import 'b'; globalThis.events.push('c')",
                ("data", None | Some("json")) => return Ok(ModuleSource::json("{\"n\":42}")),
                ("text", Some("text")) => return Ok(ModuleSource::text("text")),
                ("bytes", Some("bytes")) => return Ok(ModuleSource::bytes([255])),
                _ => return Err(format!("unknown module {name}")),
            };
            Ok(ModuleSource::js(source))
        }
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let script = EvalOptions::default();
    engine.eval("var events = []", script.clone()).unwrap();
    engine.set_module_loader(std::sync::Arc::new(Loader));
    let module = EvalOptions {
        filename: "main.js".into(),
        module: true,
        ..Default::default()
    };
    engine
        .eval(
            r#"
        import 'a'; import 'c';
        import data from 'data' with { type: 'json' };
        import plain from 'data';
        import text from 'text' with { type: 'text' };
        if (data === plain) throw new Error('different attributes shared one module');
        if ((await import('./data', { with: { type: 'json' } })).default !== data) {
            throw new Error('equal attributes loaded a second module');
        }
        if ((await import('./data', { with: {} })).default !== plain) {
            throw new Error('empty attributes loaded a second module');
        }
        import bytes from 'bytes' with { type: 'bytes' };
        events.push(data.n, text, bytes[0]);
        (await import('a')).f && events.push(import.meta.url);
    "#,
            module,
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.eval_to_string("events.join(',')", script).unwrap(),
        "7,b,a,a end,c,42,text,255,main.js"
    );
}

#[test]
fn source_imports_reuse_the_host_object_across_static_and_dynamic_imports() {
    use crate::embed::{ModuleLoader, ModuleSource};
    struct Loader;
    impl ModuleLoader for Loader {
        fn resolve(&self, specifier: &str, _: &str) -> Result<String, String> {
            Ok(specifier.trim_start_matches("./").into())
        }

        fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
            match name {
                "source" => Ok(ModuleSource::source_object("ExampleModule")),
                _ => Err(format!("unknown module {name}")),
            }
        }
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(std::sync::Arc::new(Loader));
    engine
        .eval(
            "import source x from 'source'; globalThis.sourceObject = x;",
            EvalOptions {
                module: true,
                ..Default::default()
            },
        )
        .unwrap();
    engine.collect_garbage();
    engine
        .eval(
            "import.source('./source').then(x => {
            globalThis.answer = [sourceObject === x, Object.prototype.toString.call(x)].join(',');
        });",
            EvalOptions::default(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert_eq!(
        engine
            .eval_to_string("answer", EvalOptions::default())
            .unwrap(),
        "true,[object ExampleModule]"
    );
}

// Serves modules from a list of names and sources.
struct ListLoader(Vec<(&'static str, String)>);

impl crate::embed::ModuleLoader for ListLoader {
    fn load(&self, name: &str, _: Option<&str>) -> Result<crate::embed::ModuleSource, String> {
        let (_, source) = self
            .0
            .iter()
            .find(|(listed, _)| *listed == name)
            .ok_or_else(|| format!("unknown module {name}"))?;
        Ok(crate::embed::ModuleSource::js(source.clone()))
    }
}

// Runs `main` as a module that `loader` serves imports to, and returns `out` afterwards with
// the time the module took.
fn run_module(loader: ListLoader, main: &str) -> (String, std::time::Duration) {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(std::sync::Arc::new(loader));
    let module = EvalOptions {
        filename: "main.js".into(),
        module: true,
        ..Default::default()
    };
    let start = std::time::Instant::now();
    engine.eval(main, module).unwrap();
    let elapsed = start.elapsed();
    let out = engine
        .eval_to_string("globalThis.out", EvalOptions::default())
        .unwrap();
    (out, elapsed)
}

#[test]
fn module_namespaces_list_exports_in_order_without_ambiguous_names() {
    let loader = ListLoader(vec![
        (
            "a",
            "export const z = 1, B = 2, a10 = 3, a9 = 4;
             export default 'da';
             export { z as renamed };
             export { onlyB as fromB } from 'b';
             export * from 'b';
             export * from 'c';
             import * as self from 'a';
             globalThis.selfKeys = Object.keys(self).join();"
                .into(),
        ),
        (
            "b",
            "export const shared = 'b', onlyB = 'b'; export default 'db';".into(),
        ),
        ("c", "export const shared = 'c', onlyC = 'c';".into()),
    ]);
    let main = "import * as ns from 'a';
        globalThis.out = [Object.keys(ns).join(), selfKeys === Object.keys(ns).join(),
            ns.renamed, ns.fromB, ns.onlyB, ns.onlyC, 'shared' in ns, ns.default].join('|');";
    assert_eq!(
        run_module(loader, main).0,
        "B,a10,a9,default,fromB,onlyB,onlyC,renamed,z|true|1|b|b|c|false|da"
    );
}

// Stress builds collect at each allocation, which this timing would measure instead.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn a_module_with_many_exports_links_in_one_pass() {
    let names: Vec<String> = (0..40_000).map(|i| format!("x as e{i}")).collect();
    let big = format!(
        "let x = 1; export {{ {} }};
         import * as self from 'big';
         globalThis.out = Object.keys(self).length;",
        names.join(", ")
    );
    let (out, elapsed) = run_module(ListLoader(vec![("big", big)]), "import 'big';");
    assert_eq!(out, "40000");
    // Searching the export table for each name took seconds here.
    assert!(elapsed.as_secs() < 3, "{elapsed:?}");
}

#[test]
fn deferred_imports_share_a_namespace_without_running_its_body() {
    use crate::embed::ModuleSource;
    fn modules(name: &str) -> Result<ModuleSource, String> {
        match name {
            "leaf" => Ok(ModuleSource::js(
                "events.push('start'); await 0; events.push('end');",
            )),
            "root" => Ok(ModuleSource::js(
                "import 'leaf'; events.push('root'); export let value = 42;",
            )),
            _ => Err(format!("unknown module {name}")),
        }
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(std::sync::Arc::new(modules));
    let script = EvalOptions::default();
    engine.eval("var events = []", script.clone()).unwrap();
    engine
        .eval(
            "import defer * as ns from 'root';
         globalThis.deferred = ns;
         events.push(ns[Symbol.toStringTag]);",
            EvalOptions {
                module: true,
                ..Default::default()
            },
        )
        .unwrap();
    engine.run_jobs().unwrap();
    engine.collect_garbage();
    assert_eq!(
        engine
            .eval_to_string("events.join(',')", script.clone())
            .unwrap(),
        "start,end,Deferred Module"
    );
    engine
        .eval(
            "import.defer('root').then(async ns => {
            events.push(ns === deferred);
            events.push(ns.value);
            events.push(ns !== await import('root'));
         });",
            script.clone(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.eval_to_string("events.join(',')", script).unwrap(),
        "start,end,Deferred Module,true,root,42,true"
    );
}

#[test]
fn function_entry_preserves_hidden_values_that_escape() {
    assert_eq!(
        run(r#"
        function newTarget() { return () => new.target; }
        const receiver = { x: 5 };
        const boundThis = function () { return () => this; }.call(receiver);
        const named = (function self() { return self; });
        class Base { read() { return this.x; } }
        class Derived extends Base {
            constructor(x) { super(); this.x = x; }
            #read() { return () => super.read(); }
            read() { return this.#read(); }
            evalRead() { return eval('() => super.read() + arguments[0]'); }
        }
        const derived = new Derived(7);
        [boundThis() === receiver, new newTarget()() === newTarget, named() === named,
         derived.read()(), derived.evalRead(4)()].join(',');
        "#),
        "true,true,true,7,11"
    );
}

#[test]
fn direct_eval_shares_lexical_bindings_and_sloppy_variables() {
    assert_eq!(
        run(r#"
        var marker = 'global';
        function f(x) {
            let y = 1;
            eval('x += 2; y += 1; var z = 6; function p(t) { return x + y + t }');
            const read = eval('() => y');
            y++;
            return [p(z), z, eval(...['x']), (0, eval)('marker'), read()].join(',');
        }
        f(7)
    "#),
        "18,6,9,global,3"
    );
    assert_eq!(
        run(r#"
        let outer = 42;
        function f() {
            'use strict';
            eval('var temp = outer');
            return [eval('outer'), typeof temp].join(',');
        }
        f()
    "#),
        "42,undefined"
    );
}

#[test]
fn direct_eval_distinguishes_parameter_and_body_environments() {
    assert_eq!(
        run(r#"
        function body(p = 3) { var p = 4; return eval('p'); }
        function strictBody() {
            'use strict';
            return (function(p = 5) { var local = p + 1; return eval('local'); })();
        }
        function introduced(p = 3, read = () => p) {
            return [eval('var p = 4; p'), p, read()].join(':');
        }
        function parameters(p = eval('var x = 7; x'), read = (a = eval('x')) => a) {
            var x = 8;
            return [p, eval('x'), read()].join(':');
        }
        let outer = 'outside';
        function afterDefault(p = outer, read = () => outer) {
            eval('var outer = 9');
            return [outer, p, read()].join(':');
        }
        function readDefault(value = eval('typeof onlyInBody')) { var onlyInBody; return value; }
        function destructured([value]) { eval('var value = 2'); return value; }
        const named = function self(self) { eval('var self = 6'); return [self, arguments[0]].join(':'); };
        [body(), strictBody(), introduced(), parameters(), afterDefault(), readDefault(),
         destructured([1]), named(5)].join(',')
        "#),
        "4,6,4:4:3,7:8:7,9:outside:outside,undefined,2,6:6"
    );
}

#[test]
fn array_pattern_elisions_step_without_reading_values() {
    assert_eq!(
        run(r#"
        let log;
        const iterable = (count, bad) => ({ [Symbol.iterator]() {
            let i = 0;
            return {
                next(...args) {
                    log.push('next' + args.length);
                    if (++i === bad) return 1;
                    return {
                        get done() { log.push('done' + i); return i > count; },
                        get value() { log.push('value' + i); return i; },
                    };
                },
                return() { log.push('return'); return {}; },
            };
        } });
        const trace = f => {
            log = [];
            try { log.push('=' + f()); } catch (error) { log.push(error.name); }
            return log.join(' ');
        };
        let a, b;
        [trace(() => { [,] = iterable(5); }),
         trace(() => { [a, , b] = iterable(5); return [a, b]; }),
         trace(() => { var [, , ,] = iterable(1); }),
         trace(() => { var [, ...rest] = iterable(2); return rest; }),
         trace(() => (([, x]) => x)(iterable(3))),
         trace(() => { [, ,] = iterable(5, 2); }),
         trace(() => { var [, x, , y] = [1, 2, , 4]; return [x, y]; })].join('\n')
        "#),
        "next0 done1 return =undefined\n\
         next0 done1 value1 next0 done2 next0 done3 value3 return =1,3\n\
         next0 done1 next0 done2 =undefined\n\
         next0 done1 next0 done2 value2 next0 done3 =2\n\
         next0 done1 next0 done2 value2 return =2\n\
         next0 done1 next0 TypeError\n\
         =2,4"
    );
}

#[test]
fn body_function_declarations_replace_rest_and_destructured_parameters() {
    assert_eq!(
        run(r#"
        function destructured({value}) {
            function value() { return 3; }
            return value();
        }
        function* rest(...values) {
            var values;
            function values() { return 7; }
            yield values();
        }
        function separate(value = 11, read = () => value) {
            function value() { return 5; }
            return [value(), read()];
        }
        [destructured({value: 1}), rest(1).next().value, ...separate()].join(',')
        "#),
        "3,7,5,11"
    );
}

#[test]
fn direct_eval_checks_redeclarations_only_through_its_variable_environment() {
    assert_eq!(
        run(r#"
        function attempt(callback) {
            try { return callback(); }
            catch (error) { return error.name; }
        }
        function outer() {
            let x = 1;
            const y = 3;
            return (() => { eval('var x = 2, y = 4'); return [x, y].join(':'); })();
        }
        function arrowInBlock() {
            { const value = 1; return (() => { eval('var value = 2'); return value; })(); }
        }
        function localLet() { { let x = 1; return eval('var x = 2'); } }
        function localConst() { const x = 1; return eval('var x = 2'); }
        function nestedLocal() { return eval('let x = 1; eval("var x = 2")'); }
        function nestedVar() { return eval('eval("var x = 2"); x'); }
        function nestedFunction() {
            return eval('let x = 1; (() => { eval("var x = 2"); return x; })()');
        }
        function strictEval() {
            let x = 1;
            return [eval('"use strict"; var x = 2; x'), x, typeof local,
                    eval('"use strict"; var local = 3; eval("local")')].join(':');
        }
        let globalBlock;
        { const x = 1; try { eval('var x = 2'); } catch (error) { globalBlock = error.name; } }
        [outer(), arrowInBlock(), attempt(localLet), attempt(localConst), attempt(nestedLocal),
         nestedVar(), nestedFunction(), strictEval(), globalBlock].join(',')
        "#),
        "2:4,2,SyntaxError,SyntaxError,SyntaxError,2,2,2:1:undefined:3,SyntaxError"
    );
}

#[test]
fn direct_eval_respects_catch_and_with_scopes() {
    assert_eq!(
        run(r#"
        function inCatch() {
            try { throw 1; }
            catch (x) {
                eval('var x = 2');
                eval('function x() { return 3; }');
                return [x, eval('x')].join(':');
            }
        }
        function inDestructuredCatch() {
            try { throw [1]; }
            catch ([x]) {
                try { eval('var x = 2'); }
                catch (error) { return error.name; }
            }
        }
        function withObject() {
            var x = 1;
            const object = { x: 2, y: 3, [Symbol.unscopables]: { y: true } };
            const y = 4;
            let read;
            with (object) {
                eval('var x = 5');
                read = (() => [eval('x'), eval('y')].join(':'))();
            }
            return [x, object.x, read].join(':');
        }
        [inCatch(), inDestructuredCatch(), withObject()].join(',')
        "#),
        "2:2,SyntaxError,1:5:5:4"
    );
}

#[test]
fn eval_code_calls_with_object_properties_with_the_object_as_this() {
    assert_eq!(
        run(r#"
        const o = { f() { return this === o ? 'o' : String(this); } };
        const t = fn => { try { return fn(); } catch (error) { return error.name; } };
        [t(() => { with (o) return eval('f()'); }),
         t(() => { const f = () => 'local'; with (o) return eval('f()'); }),
         t(() => { with (o) { let f = function () { 'use strict'; return String(this); };
                               return eval('f()'); } }),
         t(() => { eval("var h = function () { 'use strict'; return String(this); }");
                   with ({}) return eval('h()'); }),
         t(() => { with (o) return eval('nosuch()'); }),
         t(() => { with ({ f() { return 'p'; }, [Symbol.unscopables]: { f: true } })
                       return eval('typeof f'); }),
         t(() => { let k; with (o) k = eval('() => f()'); return k(); }),
         t(() => { with (o) return eval('eval("f()")'); }),
         t(() => { with (o) return eval('[f``, f?.(), f(...[])].join()'); })].join(',')
        "#),
        "o,o,undefined,undefined,ReferenceError,undefined,o,o,o,o,o"
    );
}

#[test]
fn an_eval_call_through_with_passes_the_object_to_other_functions() {
    assert_eq!(
        run(r#"
        const o = { eval(...args) { return [this === o, args.length].join(':'); } };
        const x = 'outer';
        [(() => { with (o) return eval(); })(),
         (() => { with (o) return eval(...[1, 2]); })(),
         (() => { with (o) return eval('eval(3)'); })(),
         (() => { var eval = function () { 'use strict'; return String(this); }; return eval(); })(),
         (() => { const x = 'local'; with ({ eval }) return eval('x'); })(),
         (() => { const x = 'local'; with ({}) return [eval('x'), eval(...['x'])].join(':'); })()]
            .join(',')
        "#),
        "true:0,true:2,true:1,undefined,local,local:local"
    );
}

#[test]
fn direct_eval_sees_private_names_in_fields_methods_and_nested_eval() {
    assert_eq!(
        run(r#"
        class Outer {
            #value = 1;
            #outer = this.#value;
            read() {
                const outer = this;
                class Inner {
                    #state = eval('outer.#outer');
                    get #value() { return this.#state; }
                    set #value(value) { this.#state = value; }
                    #add(n) { return this.#value + n; }
                    read() {
                        eval('this.#value = 4');
                        return eval('eval("this.#add(3)")');
                    }
                }
                return new Inner().read();
            }
        }
        new Outer().read()
        "#),
        "7"
    );
    assert_eq!(
        run(r#"
        class Example {
            #value = 1;
            read() {
                try { return (0, eval)('this.#value'); }
                catch (error) { return error.name; }
            }
        }
        new Example().read()
        "#),
        "SyntaxError"
    );
}

#[test]
fn private_fields_on_proxies_do_not_query_the_target() {
    assert_eq!(
        run(r#"
        class Base { constructor(object) { return object; } }
        class Child extends Base {
            #field = 7;
            #method() { return this.#field; }
            static read(object) { return object.#method(); }
        }
        const target = Object.preventExtensions({});
        const proxy = new Proxy(target, {
            isExtensible() { throw new Error('isExtensible'); },
            defineProperty() { throw new Error('defineProperty'); },
        });
        let failure;
        try { new Child(target); } catch (error) { failure = error.name; }
        new Child(proxy);
        [failure, Child.read(proxy)].join(',')
        "#),
        "TypeError,7"
    );
}

#[test]
fn direct_eval_respects_parameter_and_binding_lifetimes() {
    assert_eq!(
        run(r#"
        function invalid(p = eval('var arguments')) {}
        let failure;
        try { invalid(); } catch (error) { failure = error.name; }
        function readArgument(p = eval('arguments[1]')) { return p; }
        const keepName = function self() { return eval('self = null; self') === keepName; };
        const removeLocals = () => eval(`
            var x;
            function f() {}
            [delete x, delete f, typeof x, typeof f].join(',');
        `);
        [failure, readArgument(undefined, 42), keepName(), removeLocals()].join(',')
        "#),
        "SyntaxError,42,true,true,true,undefined,undefined"
    );
}

#[test]
fn eval_accepts_initial_hashbang_comments() {
    assert_eq!(
        run(r#"
        let failure;
        try { Function('#!example\nreturn 9')(); } catch (error) { failure = error.name; }
        [eval('#!example\n7'), (0, eval)('#!example\n8'), eval('#!example'), failure].join(',')
        "#),
        "7,8,,SyntaxError"
    );
}

#[test]
fn constructs_functions_and_captures_error_stacks() {
    assert_eq!(
        run(r#"
        const ctor = (function*(){}).constructor;
        const gen = ctor('x', 'yield x + 1');
        [ctor.name, gen(41).next().value, Function('x','return ++x')(41), (async () => {}).constructor.name].join(',')
    "#),
        "GeneratorFunction,42,42,AsyncFunction"
    );
    assert_eq!(
        run(r#"
        function f() { return new Error('message').stack; }
        function g() { try { btoa('⚡'); } catch (e) { return e.stack; } }
        [f().includes('at f ('), g().includes('at btoa (native)')].join(',')
    "#),
        "true,true"
    );
}

#[test]
fn classes_use_super_and_private_brands() {
    assert_eq!(
        run(r#"
        class Parent { constructor(n) {this.n = n} get value() { return this.n } }
        class Child extends Parent {
          #x = 2;
          constructor(n) { super(n); }
          get value() { return super.value + this.#x; }
          static has(o) { return #x in o; }
        }
        const obj = new Child(40);
        [obj.value, Child.has(obj), Child.has(new Parent(1)), Reflect.ownKeys(obj)].join(',')
    "#),
        "42,true,false,n"
    );
}

#[test]
fn class_decorator_evaluation_and_initializer_order() {
    assert_eq!(
        run(r#"
        const log = [];
        const mark = text => log.push(text);
        function decorator(label) {
            mark('eval ' + label);
            return (value, context) => {
                mark('apply ' + label);
                context.addInitializer(function () { mark('extra ' + label); });
                function init(n) { mark('init ' + label); return n * 10 + 1; }
                if (context.kind === 'field') return init;
                if (context.kind === 'accessor') return {init};
            };
        }
        const box = {
            get inner() {
                mark('eval class-inner');
                return function (v, c) {
                    if (this !== box) throw new Error('wrong decorator receiver');
                    mark('apply class-inner');
                    c.addInitializer(() => mark('extra class-inner'));
                };
            }
        };
        @decorator('class-outer') @box.inner
        class C extends (mark('heritage'), Object) {
            @decorator('instance-method') [(mark('key'), 'm')]() {}
            @decorator('static-field') static n = (mark('value static-field'), 0);
            @decorator('static-method') static m() {}
            @decorator('instance-outer') @decorator('instance-inner')
            f = (mark('value instance-field'), 0);
            @decorator('accessor') accessor a = (mark('value accessor'), 0);
            static { mark('block'); }
        }
        const c = new C();
        log.push(c.f + ':' + c.a + ':' + C.n);
        log.join(',')
    "#),
        concat!(
            "eval class-outer,eval class-inner,heritage,eval instance-method,key,",
            "eval static-field,eval static-method,eval instance-outer,eval instance-inner,eval accessor,",
            "apply static-method,apply instance-method,apply accessor,apply static-field,",
            "apply instance-inner,apply instance-outer,apply class-inner,apply class-outer,",
            "extra static-method,value static-field,init static-field,extra static-field,block,",
            "extra class-inner,extra class-outer,extra instance-method,value instance-field,",
            "init instance-outer,init instance-inner,extra instance-inner,extra instance-outer,",
            "value accessor,init accessor,extra accessor,11:1:1"
        )
    );
}

#[test]
fn class_decorator_replacements_share_context_metadata() {
    assert_eq!(
        run(r#"
        const names = [];
        function base(value, ctx) { ctx.metadata.base = 1; }
        @base class Base { static who() { return 'base'; } }
        let original;
        function replacement(value, ctx) {
            original = value;
            if (new value().field !== 4) throw new Error('missing instance fields');
            if (ctx.metadata.kind !== 'method') throw new Error('missing element metadata');
            names.push(ctx.kind, ctx.name, 'access' in ctx, ctx.metadata.base);
            names.push(Object.getPrototypeOf(ctx.metadata) === Base[Symbol.metadata]);
            ctx.addInitializer(function () { names.push(this.name, this.result, this.n); });
            return class Replacement extends value {};
        }
        function change(method, ctx) {
            ctx.metadata.kind = ctx.kind;
            return function replacementMethod() { return method.call(this) + 1; };
        }
        @replacement class C extends Base {
            field = 4;
            @change m() { return this.field; }
            static who() { return 'original'; }
            static { this.result = super.who(); }
            static n = C === this;
        }
        const c = new C();
        names.push(c.m(), c.m.name, C.name, original.n, C[Symbol.metadata].kind);
        names.push(Object.getOwnPropertyDescriptor(C, Symbol.metadata).enumerable);
        names.join(',')
    "#),
        "class,C,false,1,true,Replacement,base,true,5,replacementMethod,Replacement,,method,false"
    );
}

#[test]
fn decorator_access_uses_the_final_element_and_private_brand() {
    assert_eq!(
        run(r#"
        const access = Object.create(null);
        const key = Symbol('method');
        let last;
        function decorate(value, c) {
            last = c.addInitializer;
            access[c.name] = c.access;
            if (c.kind === 'method') return () => 7;
            if (c.kind === 'getter') return function () { return value.call(this) + 1; };
            if (c.kind === 'setter') return function (n) { value.call(this, n * 2); };
            if (c.kind === 'accessor') return {
                get() { return value.get.call(this) + 4; },
                set(n) { value.set.call(this, n - 1); },
                init(n) { return n + 2; }
            };
        }
        class C {
            @decorate #field = 1;
            @decorate [key]() { return 2; }
            @decorate #method() { return 3; }
            @decorate accessor #a = 5;
            @decorate get read() { return this.#field; }
            @decorate set write(n) { this.#field = n; }
        }
        const c = new C();
        const fail = f => { try { f(); return false; } catch(e) { return e instanceof TypeError; } };
        const f = access['#field'], a = access['#a'];
        const results = [f.has(c), f.has({}), fail(() => f.get({})), f.get(c), a.get(c)];
        access.write.set(c, 5); a.set(c, 20);
        results.push(access.read.get(c), a.get(c), f.get(c), access[key].get(c)(), access['#method'].get(c)());
        results.push('get' in access.write, 'set' in access.read, fail(() => last(() => {})));
        results.join(',')
    "#),
        "true,false,true,1,11,11,23,10,7,7,false,false,true"
    );
}

#[test]
fn decorator_initializers_close_when_calls_throw() {
    assert_eq!(
        run(r#"
        let add;
        function bad(value, context) { add = context.addInitializer; throw 42; }
        const result = [];
        try { @bad class C {} } catch (e) { result.push(e); }
        try { add(() => {}); } catch (e) { result.push(e.name); }
        function returnsInvalid() { return null; }
        try { class C { @returnsInvalid accessor a; } } catch (e) { result.push(e.name); }
        try { class C { @returnsInvalid #a; } } catch (e) { result.push(e.name); }
        try { @(1) class C {} } catch (e) { result.push(e.name); }
        result.join(',')
    "#),
        "42,TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn class_strictness_covers_computed_names_without_changing_the_caller() {
    assert_eq!(
        run(r#"
        const outcome = f => { try { return f(); } catch (e) { return e.name; } };
        function named() {
            return outcome(function f() { class C { [f = 3]() {} } });
        }
        function fromEval() {
            class C { [eval('var hidden = 4; "key"')]() {} }
            return typeof hidden;
        }
        function remove() {
            const a = Object.create(null);
            for (let i = 0; i < 80; ++i) a[i] = i;
            Object.defineProperty(a, 70, {configurable: false});
            return outcome(() => { class C { [delete a[70]]() {} } });
        }
        function* gen() { class C { [yield 5]() {} } return 'key' in C.prototype; }
        const iter = gen();
        [named(), fromEval(), remove(), Object.preventExtensions({}).x = 4,
         iter.next().value, iter.next('key').value].join(',')
        "#),
        "TypeError,undefined,TypeError,4,5,true"
    );
}

#[test]
fn derived_constructors_without_super_read_enclosing_bindings() {
    // A class whose constructor captures the enclosing frame, with no other
    // closure there, so `define_class` is the only instruction that captures.
    assert_eq!(
        run(r#"
        function fromVar() { var base = 1; class S extends Object { constructor() { return {b: base}; } } return new S().b; }
        function fromParam(p) { class S extends Object { constructor() { return {b: p}; } } return new S().b; }
        function fromLet() { let l = 3; const c = 4; class S extends Object { constructor() { return {b: l + c}; } } return new S().b; }
        function computed(p) { var key = 'k'; var o = {[key]: class extends Object { constructor() { return {b: p, n: o.k.name}; } }}; var r = new o.k(); return r.b + r.n; }
        function kept(a) { var x = 6; var C = class extends Object { constructor() { x++; return {b: a + x}; } }; var o = new C(); return [o.b, a, x].join('/'); }
        function* gen(p) { class S extends Object { constructor() { return {b: p}; } } yield new S().b; }
        [fromVar(), fromParam(2), fromLet(), computed(5), kept(10), gen(8).next().value].join(',')
        "#),
        "1,2,7,5k,17/10/7,8"
    );
}

#[test]
fn assignment_stores_to_the_binding_named_before_a_direct_eval_shadows_it() {
    // The value on the right declares a closer `x` with a sloppy direct
    // eval. The store still goes to the `x` the name meant before.
    assert_eq!(
        run(r#"
        function plain() { var x = 0; var inner = (function () { x = (eval("var x = 2"), 1); return x; })(); return [inner, x]; }
        function compound() { var x = 3; var inner = (function () { x *= (eval("var x = 2"), 4); return x; })(); return [inner, x]; }
        function logical() { var x = 0; var inner = (function () { x ||= (eval("var x = 2"), 5); return x; })(); return [inner, x]; }
        function arrayDefault() { var x = 0; var inner = (function () { [x = (eval("var x = 2"), 7)] = []; return x; })(); return [inner, x]; }
        function objectDefault() { var x = 0; var inner = (function () { ({x = (eval("var x = 2"), 7)} = {}); return x; })(); return [inner, x]; }
        function parameter(a = 1) { a = (eval("var a = 2"), 3); return [a, (() => a)()]; }
        function arrow() { var x = 0; var inner = (() => { x = (eval("var x = 2"), 1); return x; })(); return [inner, x]; }
        var g = 0;
        function global() { var inner = (function () { g = (eval("var g = 2"), 1); return g; })(); return [inner, g]; }
        function nested() { var x = 0; var inner = (function () { x = (function () { eval("var x = 2"); return 9; })(); return x; })(); return [inner, x]; }
        function same() { var x = 0; x = (eval("var x = 2"), 1); return x; }
        [plain(), compound(), logical(), arrayDefault(), objectDefault(), parameter(), arrow(), global(), nested(), same()].join(' ')
        "#),
        "2,1 2,12 2,5 2,7 2,7 2,2 2,1 2,1 9,9 1"
    );
}

#[test]
fn assignment_references_keep_the_binding_write_rules() {
    assert_eq!(
        run(r#"
        function result(write) { try { return write(); } catch (e) { return e.name; } }
        function ordinary() { const x = 1; return [result(function () { return x = (eval(''), 3); }), x]; }
        function shadowed() { const x = 1; return [result(function () { return x += (eval('var x = 2'), 3); }), x]; }
        function resource() { using x = null; return [result(function () { return x = (eval(''), 3); }), x === null]; }
        function beforeInit() {
            const r = result(function () { return x = (eval(''), 3); });
            const x = 1;
            return r;
        }
        function fromWith() {
            const x = 1;
            const o = {x: 0};
            let r;
            with ({}) { try { x = 3; } catch (e) { r = e.name; } }
            with (o) { x = 3; }
            return [r, x, o.x];
        }
        function withName() {
            return (function f() { const before = f; let r; with ({}) { r = (f = 3); } return [r, f === before]; })();
        }
        function sloppyName() {
            return (function f() { const before = f; const r = (function () { return f = (eval(''), 3); })(); return [r, f === before]; })();
        }
        function strictName() {
            return (function f() { 'use strict'; return result(() => eval('f = 3')); })();
        }
        const globalX = 1;
        function globalConst() { return [result(function () { return globalX = (eval(''), 3); }), globalX]; }
        [ordinary(), shadowed(), resource(), beforeInit(), fromWith(), withName(), sloppyName(), strictName(), globalConst()].join(' ')
        "#),
        "TypeError,1 TypeError,1 TypeError,true ReferenceError TypeError,1,3 3,true 3,true TypeError TypeError,1"
    );
}

#[test]
fn rethrow_keeps_error_creation_frames() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "function create() { return new Error('origin'); }\nvar saved = create();",
            EvalOptions {
                filename: "user.js".into(),
                ..Default::default()
            },
        )
        .unwrap();
    engine
        .eval(
            "function rethrow() { throw saved; }",
            EvalOptions {
                filename: "adapter.js".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let Err(EngineError::Thrown(exception)) = engine.eval("rethrow()", EvalOptions::default())
    else {
        panic!("expected a throw");
    };
    assert_eq!(exception.to_string(), "Error: origin");
    let frames = exception.frames;
    assert!(
        frames
            .iter()
            .any(|frame| frame.file == "user.js" && frame.function == "create" && frame.line == 1)
    );
    assert!(!frames.iter().any(|frame| frame.file == "adapter.js"));
    let Err(EngineError::Thrown(exception)) = engine.eval("throw { n: 1 }", EvalOptions::default())
    else {
        panic!("expected a throw");
    };
    assert_eq!(
        (exception.name.as_str(), exception.message.as_str()),
        ("", "{\"n\":1}")
    );
}

#[test]
fn a_throw_keeps_the_innermost_frames_with_names_cut_short() {
    let limits = EngineLimits {
        heap_bytes: 32 << 20,
        stack_bytes: 8 << 20,
    };
    let mut engine = JsEngine::new(limits).unwrap();
    let options = EvalOptions {
        filename: "a".repeat(3000),
        ..Default::default()
    };
    let Err(EngineError::Thrown(exception)) = engine.eval(
        "function f(n) { if (n == 0) throw 1; f(n - 1) }\n\
         Object.defineProperty(f, 'name', { value: '\\u{1F600}'.repeat(100000) });\n\
         f(100)",
        options,
    ) else {
        panic!("expected a throw");
    };
    let frames = exception.frames;
    assert_eq!(frames.len(), 64);
    for frame in &frames {
        assert_eq!(frame.line, 1);
        assert_eq!(frame.file, "a".repeat(1024));
        assert_eq!(frame.function, "\u{1F600}".repeat(512));
    }
}

/// A parse error's frame cuts a long file name as a thrown error's does.
#[test]
fn a_parse_error_cuts_a_long_file_name() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions {
        filename: format!("{}\u{1F600}", "a".repeat(1023)),
        ..Default::default()
    };
    let Err(EngineError::Thrown(exception)) = engine.eval("(", options) else {
        panic!("expected a syntax error");
    };
    assert_eq!(exception.name, "SyntaxError");
    assert_eq!(exception.frames[0].file, "a".repeat(1023));
}

#[test]
fn a_throw_caught_deep_in_the_stack_takes_no_longer_than_near_the_top() {
    use std::time::{Duration, Instant};

    let limits = EngineLimits {
        heap_bytes: 64 << 20,
        stack_bytes: 16 << 20,
    };
    let mut engine = JsEngine::new(limits).unwrap();
    // It needs collections only at their normal pace.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let started = Instant::now();
    let caught = engine.eval_to_string(
        "function f(n) {\n\
             if (n > 0) return f(n - 1);\n\
             let caught = 0;\n\
             for (let i = 0; i < 2000; i++) { try { throw i } catch { caught++ } }\n\
             return caught;\n\
         }\n\
         Object.defineProperty(f, 'name', { value: 'f'.repeat(100) });\n\
         f(5000)",
        EvalOptions::default(),
    );
    assert_eq!(caught, Ok("2000".into()));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn a_waiting_throw_keeps_its_frames_while_closing_an_iterator_collects() {
    let limits = EngineLimits {
        heap_bytes: 8 << 20,
        ..EngineLimits::default()
    };
    let mut engine = JsEngine::new(limits).unwrap();
    let collections = engine.runtime().heap().collection_count();
    // Enough garbage to collect at least once, where every allocation
    // doesn't already collect.
    let garbage = if cfg!(feature = "gc_stress") {
        10
    } else {
        200_000
    };
    let Err(EngineError::Thrown(exception)) = engine.eval(
        &format!(
            "var holder = {{ f() {{ throw 1 }} }};\n\
             Object.defineProperty(holder.f, 'name', {{ value: ['made', 'late'].join(' ') }});\n\
             var iterator = {{\n\
                 [Symbol.iterator]() {{ return this }},\n\
                 next() {{ return {{ done: false, value: 0 }} }},\n\
                 return() {{ holder = null; for (let i = 0; i < {garbage}; i++) [i]; return {{}} }},\n\
             }};\n\
             for (var x of iterator) holder.f();"
        ),
        EvalOptions::default(),
    ) else {
        panic!("expected a throw");
    };
    assert!(engine.runtime().heap().collection_count() > collections);
    let names: Vec<_> = exception
        .frames
        .iter()
        .map(|f| f.function.as_str())
        .collect();
    assert_eq!(names, ["made late", ""]);
}

/// Spreading an array-like into a call's arguments polls for a stop as it
/// reads each element, whichever way the call comes.
#[test]
fn spreading_an_array_like_into_arguments_polls_for_a_stop() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let polls = crate::tests::Shared::new(0usize);
    let counted = polls.clone();
    engine.set_interrupt_handler(Some(Box::new(move || {
        counted.set(counted.get() + 1);
        false
    })));
    engine
        .eval(
            "function f() { return arguments.length; }\n\
             function F() { this.n = arguments.length; }\n\
             var bound = Function.prototype.apply.bind(f);",
            EvalOptions::default(),
        )
        .unwrap();
    for call in [
        "f.apply(null, LIST)",
        "Reflect.apply(f, null, LIST)",
        "Reflect.construct(F, LIST).n",
        "Function.prototype.apply.call(f, null, LIST)",
        "bound(null, LIST)",
    ] {
        let mut count = |length: usize| {
            let source = call.replace("LIST", &format!("({{ length: {length} }})"));
            let before = polls.get();
            let result = engine.eval_to_string(&source, EvalOptions::default());
            assert_eq!(result, Ok(length.to_string()), "{source}");
            polls.get() - before
        };
        let idle = count(0);
        let busy = count(30_000);
        assert!(busy >= idle + 25, "{call}: {busy} polls against {idle}");
    }
}

/// An async function whose body throws returns a rejected promise, even
/// where the stack has no room left to reject it: a rejection that fails
/// throws from the call, and the caller handles that as any throw.
#[test]
fn an_async_function_that_overflows_the_stack_leaves_its_caller_running() {
    let limits = EngineLimits {
        stack_bytes: 64 << 10,
        ..EngineLimits::default()
    };
    let mut engine = JsEngine::new(limits).unwrap();
    let result = engine.eval_to_string(
        "async function a(n) { return a(n + 1); }\n\
         let ended;\n\
         try { a(0).catch(() => {}); ended = 'returned'; } catch (e) { ended = 'caught ' + e.name; }\n\
         ended",
        EvalOptions::default(),
    );
    assert_eq!(result, Ok("returned".into()));
}

/// Running out of memory while an async function starts throws the
/// out-of-memory error to its caller, which a script can catch.
#[test]
fn an_async_function_that_runs_out_of_memory_as_it_starts_throws_to_its_caller() {
    for kind in ["async function", "async function*", "function*"] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine
            .eval(&format!("var f = {kind} () {{}};"), EvalOptions::default())
            .unwrap();
        let mut outcomes = std::collections::BTreeSet::new();
        for k in 0..60 {
            engine.runtime().heap().ledger.fail_after(Some(k));
            let result = engine.eval_to_string(
                "(() => { try { f(); return 'ok'; } catch (e) { return e.name; } })()",
                EvalOptions::default(),
            );
            engine.runtime().heap().ledger.fail_after(None);
            match result {
                Ok(text) => {
                    outcomes.insert(text);
                }
                Err(EngineError::OutOfMemory { .. }) => {}
                Err(other) => panic!("{kind} at failpoint {k}: {other:?}"),
            }
        }
        assert!(
            outcomes.iter().all(|o| o == "ok" || o == "InternalError"),
            "{kind}: {outcomes:?}"
        );
        assert!(outcomes.contains("InternalError"), "{kind}: {outcomes:?}");
    }
}

#[test]
fn a_call_entered_inline_returns_to_its_caller_when_its_callee_runs_raw() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "function late(x) { return x + 1; }\n\
             function caller(call) { let total = 10; if (call) total += late(1); return total * 2; }\n\
             caller(false);",
            EvalOptions::default(),
        )
        .unwrap();
    // An armed failpoint keeps `late` from getting a fast program, as
    // running out of memory while making one does, so it runs raw.
    engine.runtime().heap().ledger.fail_after(Some(usize::MAX));
    let result = engine.eval_to_string("caller(true)", EvalOptions::default());
    engine.runtime().heap().ledger.fail_after(None);
    assert_eq!(result, Ok("24".into()));
}

#[test]
fn many_queued_async_generator_requests_settle_in_order() {
    let limits = EngineLimits {
        heap_bytes: 128 << 20,
        ..EngineLimits::default()
    };
    let mut engine = JsEngine::new(limits).unwrap();
    // It needs collections only at their normal pace.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    engine
        .eval(
            "async function* numbers() { for (let i = 0; ; i++) yield i; }\n\
             var it = numbers(), seen = [];\n\
             for (let i = 0; i < 20000; i++) it.next().then(r => seen.push(r.value));",
            EvalOptions::default(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    let seen = engine.eval_to_string(
        "seen.every((value, i) => value === i) && seen.length",
        EvalOptions::default(),
    );
    assert_eq!(seen, Ok("20000".into()));
}

#[test]
fn direct_calls_restore_the_receiver_and_close_captured_slots() {
    assert_eq!(
        run(r#"
        function wrap(first) {
            let add = (second) => first += second;
            add(2);
            return add;
        }
        const receiver = {
            name: 'receiver',
            call(a, b) { return [this.name, a, b].join(':'); },
        };
        const add = wrap(3);
        [add(7), receiver.call(8), receiver.call(9, 10), add(1)].join('|');
        "#),
        "12|receiver:8:|receiver:9:10|13"
    );
}

#[test]
fn frame_growth_charges_the_ledger_and_reserves_reusable_space() {
    use crate::atom::Atom;
    use crate::ledger::TrackedVec;
    use crate::value::{Abrupt, Value};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "function target(a, b, c) { return a.value + b; }",
            EvalOptions::default(),
        )
        .unwrap();
    let realm = engine.default_realm();
    let rt = engine.runtime_mut();
    assert!(rt.vm.frames.is_empty());
    rt.vm.frames = TrackedVec::new();
    rt.with_scope(realm, |ctx| {
        ctx.reserve_stack(32).unwrap();
        let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
        let key = ctx.intern_str("target").unwrap();
        let target = super::property::get_property(ctx, global, key).unwrap();
        let object = ctx.new_object().unwrap();
        let value = ctx.root(Value::int32(9)).unwrap();
        super::define_default(ctx, object, Atom::get("value"), value).unwrap();
        let base = ctx.runtime.vm.stack.len();
        for value in [target, Value::UNDEFINED, ctx.get(object), Value::int32(7)] {
            ctx.root(value).unwrap();
        }
        let ledger = ctx.heap().ledger.clone();
        ledger.fail_after(Some(0));
        assert!(matches!(
            super::call::enter(ctx, base, 2, None),
            Err(Abrupt::Thrown)
        ));
        assert!(!ledger.failpoint_armed());
        assert!(ctx.runtime.vm.frames.is_empty());
        assert_eq!(ctx.runtime.vm.frames.capacity(), 0);
        assert!(ctx.take_exception().unwrap().1);
        ctx.runtime.vm.stack.truncate(base + 4);
        ctx.collect();
        let before = ledger.used_bytes();
        super::call::enter(ctx, base, 2, None).unwrap();
        let frames = &ctx.runtime.vm.frames;
        assert_eq!(
            ledger.used_bytes() - before,
            frames.capacity() * size_of::<crate::vm::CallFrame>()
        );
        for attempt in 0..2 {
            let frame = ctx.runtime.vm.frames[0];
            assert_eq!(frame.callee, target.as_object().unwrap());
            assert_eq!(frame.realm, realm);
            assert_eq!(frame.caller_realm, realm);
            assert!(frame.code.is_some());
            assert!(frame.new_target.is_none());
            assert_eq!(
                (frame.pc, frame.base, frame.arg_count, frame.arg_slots),
                (0, base as u32, 2, 3)
            );
            assert_eq!(ctx.runtime.vm.stack[base + 4], Value::UNDEFINED);
            super::call::drive(ctx, 0).unwrap();
            assert_eq!(ctx.runtime.vm.stack[base], Value::int32(16));
            if attempt == 0 {
                ctx.runtime.vm.stack.truncate(base);
                for value in [target, Value::UNDEFINED, ctx.get(object), Value::int32(7)] {
                    ctx.root(value).unwrap();
                }
                ledger.fail_after(Some(0));
                super::call::enter(ctx, base, 2, None).unwrap();
                assert!(ledger.failpoint_armed());
                ledger.fail_after(None);
            }
        }
    });
    assert_eq!((rt.vm.stack_len(), rt.vm.frame_count()), (0, 0));
}

/// Calls and backward jumps tick toward a poll of the interrupt handler,
/// which a loop of calls reaches within [`crate::vm::INTERRUPT_TICKS`] of
/// them, and an interrupt skips `finally`.
#[test]
fn calls_tick_toward_interrupt_polls_and_an_interrupt_skips_finally() {
    use crate::tests::Shared;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    // The test counts the calls between polls, which collections at every
    // allocation would poll among.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let options = EvalOptions::default();
    engine
        .eval(
            "var reached = 0; const leaf = () => ++reached; function outer() { for (;;) leaf(); }",
            options.clone(),
        )
        .unwrap();
    let polls = Shared::new(0);
    engine.set_interrupt_handler(Some(Box::new({
        let polls = polls.clone();
        move || {
            polls.set(polls.get() + 1);
            polls.get() == 3
        }
    })));
    assert!(matches!(
        engine.eval(
            "try { outer(); } finally { reached = -1; }",
            options.clone()
        ),
        Err(EngineError::Interrupted { .. })
    ));
    assert_eq!(polls.get(), 3);
    engine.set_interrupt_handler(None);
    let reached: u32 = engine
        .eval_to_string("reached", options)
        .unwrap()
        .parse()
        .unwrap();
    // (Each iteration is a call and a backward jump.)
    assert!(
        reached > 0 && reached <= crate::vm::INTERRUPT_TICKS,
        "{reached}"
    );
}

#[test]
fn trampoline_calls_do_not_consume_native_reentry_budget() {
    assert_eq!(
        run("function f(n) { return n ? Reflect.apply(f, null, [n-1]) : 42; } f(500)"),
        "42"
    );
    assert_eq!(
        run("function f(n) { return n ? f.apply(null,[n-1]) : 42; } f(500)"),
        "42"
    );
    assert_eq!(
        run("function f(n) { return n ? f.call(null,n-1) : 42; } f(500)"),
        "42"
    );
    let mut engine = JsEngine::new(EngineLimits {
        stack_bytes: 64 * 1024,
        ..Default::default()
    })
    .unwrap();
    let Err(EngineError::StackOverflow { frames }) = engine.eval(
        "function f() { return f.call(null); } f()",
        EvalOptions::default(),
    ) else {
        panic!("expected stack overflow");
    };
    assert_eq!(frames[0].function, "f");
}

#[test]
fn bytecode_oom_is_catchable_but_host_classifies_uncaught_oom() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 8 * 1024 * 1024,
        ..Default::default()
    })
    .unwrap();
    let options = EvalOptions::default();
    assert_eq!(engine.eval_to_string("var text; try { new Array(1000000000).fill(1); } catch (e) { text = e.message; } text", options.clone()).unwrap(), "out of memory");
    assert!(matches!(
        engine.eval("new Array(1000000000).fill(1);", options),
        Err(EngineError::OutOfMemory { .. })
    ));
}

#[test]
fn interrupt_during_async_resume_does_not_run_handlers() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    engine.eval("var handled = false; (async () => { try { await 1; for (;;) {} } finally { handled = true; } })().catch(() => { handled = true; });", options.clone()).unwrap();
    let mut remaining = 30;
    engine.set_interrupt_handler(Some(Box::new(move || {
        remaining -= 1;
        remaining <= 0
    })));
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::Interrupted { .. })
    ));
    engine.set_interrupt_handler(None);
    engine.run_jobs().unwrap();
    assert_eq!(engine.eval_to_string("handled", options).unwrap(), "false");
}

#[test]
fn regexp_literals_share_code_but_not_last_index() {
    assert_eq!(
        run(
            "function f() { return /a/g; } const a = f(), b = f(); a.test('a'); [a === b, a.lastIndex, b.lastIndex].join(',')"
        ),
        "false,1,0"
    );
    let code = [
        Instruction {
            opcode: Opcode::PushConst8,
            operands: Operands::Constant(0),
        },
        Instruction {
            opcode: Opcode::PushConst8,
            operands: Operands::Constant(1),
        },
        Instruction {
            opcode: Opcode::Regexp,
            operands: Operands::None,
        },
        Instruction {
            opcode: Opcode::Return,
            operands: Operands::None,
        },
    ]
    .into_iter()
    .flat_map(|op| op.encode().unwrap().as_bytes().to_vec())
    .collect();
    let compiled = sandbolt_regexp::compile(
        b"a",
        sandbolt_regexp::RegExpFlags(sandbolt_regexp::RegExpFlags::IGNORECASE),
        &mut sandbolt_regexp::UnlimitedRegExpHost,
    )
    .unwrap();
    let text = |bytes| {
        sandbolt_bytecode::ConstEntry::String(sandbolt_bytecode::ConstString::Latin1(bytes))
    };
    let image = ProgramImage {
        functions: vec![FunctionBytecode {
            code,
            stack_size: 2,
            constants: vec![text(vec![b'a']), text(compiled.bytecode().to_vec())],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        let object = super::execute_image(ctx, &image, None, super::Origin::Caller)
            .unwrap()
            .as_object()
            .unwrap();
        let crate::object::ObjectData::RegExp(data) = &ctx.heap().object(object).data else {
            panic!("expected a RegExp");
        };
        assert!(
            data.program
                .compiled
                .flags
                .contains(sandbolt_regexp::RegExpFlags::IGNORECASE)
        );
    });
}

#[test]
fn scripts_get_no_host_globals_by_default() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let opts = EvalOptions::default();
    assert_eq!(
        engine
            .eval_to_string(
                "typeof print + ':' + typeof __host + ':' + typeof console",
                opts
            )
            .unwrap(),
        "undefined:undefined:undefined"
    );
}

#[test]
fn transition_ic_invalidates_on_proto_setter_and_survives_gc() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let opts = EvalOptions::default();
    assert_eq!(
        engine
            .eval_to_string(
                r#"
        function make(a, b, c, d) {
            let o = new Object();
            o.a = a; o.b = b; o.c = c; o.d = d;
            return o;
        }
        // Warm transition IC across inline (2) -> heap (4) slots.
        let last;
        for (let i = 0; i < 6; i++) last = make(i, i + 1, i + 2, i + 3);
        [last.a, last.b, last.c, last.d].join(',');
    "#,
                opts.clone(),
            )
            .unwrap(),
        "5,6,7,8"
    );
    // Collect intermediate transition shapes, then verify warm IC handles sweep + proto setter.
    engine.collect_garbage();
    assert_eq!(
        engine
            .eval_to_string(
                r#"
        let hits = 0;
        let o1 = make(1, 2, 3, 4);
        Object.defineProperty(Object.prototype, 'c', {
            configurable: true,
            set(v) { hits += v; }
        });
        let o2 = make(10, 20, 30, 40);
        delete Object.prototype.c;
        [o1.c, 'c' in o2, hits, o2.d].join('|');
    "#,
                opts,
            )
            .unwrap(),
        "3|false|30|40"
    );
}

#[test]
fn wave4_fast_paths_preserve_edge_semantics() {
    assert_eq!(
        run(r#"
        let out = [];
        // Integer Mod negative-zero and signed remainders
        function rem(a, b) { return a % b; }
        out.push(Object.is(rem(-4, 2), -0), rem(-5, 3), rem(7, 4), Object.is(rem(0, 2), 0));
        // Inline string-to-number arithmetic + BigInt mixing TypeError
        let s1 = "12345", s2 = "12.5", r = 100;
        out.push((s1 | 0), r - s2);
        try { let x = "1" - 1n; out.push(x); } catch (e) { out.push(e.name); }
        // Empty-string concat fast paths
        out.push(7 + "", "" + 42, (0.5) + "", "" + (-0));
        // Fused BigInt sum += a * b across 64-bit, 256-bit, and >256-bit overflow
        function biLoop(a0, n) {
            let sum = 0n, a = a0;
            for (let i = 0; i < n; i++) { sum += a * a; a += 1n; }
            return sum;
        }
        out.push(biLoop(1n << 27n, 3).toString());
        out.push(biLoop(1n << 120n, 2).toString());
        out.push(biLoop(1n << 200n, 2).toString());
        // Dictionary PutArrayEl and Delete (strict vs sloppy non-configurable)
        let d = {};
        for (let i = 0; i < 32; i++) d[i] = i;
        Object.defineProperty(d, 5, { value: 99, configurable: false, writable: true });
        let sloppyDel = delete d[5];
        let strictDel;
        try { (function() { 'use strict'; delete d[5]; })(); } catch (e) { strictDel = e.name; }
        out.push(sloppyDel, strictDel, delete d[6], 6 in d, d[5]);
        // ForIn + string-index array access (leading zero "01" must not hit index 1)
        let arr = [10, 20, 30];
        arr["01"] = 999;
        let seen = [];
        for (let k in arr) seen.push(k + ":" + arr[k]);
        out.push(seen.join(","));
        // ForOfStart / ForOfNext / IteratorClose respect own & proto overrides
        let [x1, x2, , x3, ...rest] = [1, 2, 3, 4, 5, 6];
        out.push([x1, x2, x3, rest.length, rest[1]].join(","));
        let custom = [1, 2];
        custom[Symbol.iterator] = function() {
            let i = 0;
            return { next() { return i < 1 ? { value: 77, done: false } : { done: true }; } };
        };
        let [cv] = custom;
        out.push(cv);
        // Subclassed new Object()
        class SubObj extends Object {}
        out.push(new SubObj() instanceof SubObj);
        // Direct Map / Set / WeakMap / RegExp / Number formatting edge checks
        let m = new Map();
        for (let i = 0; i < 20; i++) m.set(String(i), i * 2);
        out.push(m.has("15"), m.get("15"), m.delete("15"), m.has("15"));
        let wm = new WeakMap(), ko = {};
        wm.set(ko, 123);
        out.push(wm.has(ko), wm.get(ko), wm.delete(ko), wm.has(ko));
        let re = /fox/g;
        let m1 = re.exec("fox and fox"), m2 = re.exec("fox and fox");
        out.push(m1.index, m2.index, re.lastIndex);
        out.push((5).toString(), (255).toString(16), (1.25).toFixed(1), (1.25).toPrecision(2), (12.5).toExponential(1));
        out.push((NaN).toFixed(2), (Infinity).toPrecision(2), (-Infinity).toExponential(1));
        let rangeErrs = 0;
        for (let fn of [() => (1).toFixed(101), () => (1).toPrecision(0), () => (1).toExponential(-1), () => (1).toString(37)]) {
            try { fn(); } catch (e) { if (e instanceof RangeError) rangeErrs++; }
        }
        out.push(rangeErrs);
        out.join('|');
    "#),
        "true|-2|3|true|12345|87.5|TypeError|7|42|0.5|0|54043196333752325|3533694129556768659166595001485837034313423785321069662050826523145928705|5164499756173817179311838344006023748659411585658447025661321926957383762014233473183475388885480707277793909531165589505|false|TypeError|true|false|99|0:10,1:20,2:30,01:999|1,2,4,2,6|77|true|true|30|true|false|true|123|true|false|0|8|11|5|ff|1.3|1.3|1.3e+1|NaN|Infinity|-Infinity|4"
    );
}

/// The fast program of global function `name` once `script` has run it.
fn fast_ops(script: &str, name: &str) -> Vec<super::fast::FastOp> {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.eval(script, EvalOptions::default()).unwrap();
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        let global = ctx
            .root(crate::Value::object(ctx.realm().global_object))
            .unwrap();
        let key = ctx.intern_str(name).unwrap();
        let function = crate::ops::property::get_property(ctx, global, key).unwrap();
        let crate::object::ObjectData::BytecodeFunction(data) =
            &ctx.heap().object(function.as_object().unwrap()).data
        else {
            panic!("{name} isn't a function");
        };
        let compiled = ctx.heap().bytecode.get(data.code).unwrap();
        let fast = compiled.compiled.as_ref().unwrap().fast.as_ref();
        fast.expect("the function ran").ops.to_vec()
    })
}

#[test]
fn fast_program_fuses_exec_of_a_regexp_literal() {
    use super::fast::{FastOp, RegExpExecSource};
    let ops = fast_ops(
        "function f(s) { var t = s; return /a/.exec(t)[0] + /b/.exec(s)[0] + /c/.exec('c')[0]; } f('ab');",
        "f",
    );
    assert!(
        ops.iter().any(|op| matches!(
            op,
            FastOp::RegExpConstExec {
                source: RegExpExecSource::Local,
                ..
            }
        )),
        "{ops:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(
            op,
            FastOp::RegExpConstExec {
                source: RegExpExecSource::Argument,
                ..
            }
        )),
        "{ops:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(
            op,
            FastOp::RegExpConstExec {
                source: RegExpExecSource::Constant,
                ..
            }
        )),
        "{ops:?}"
    );
}

/// Loads and stores of `let` bindings that can't be in their temporal dead
/// zone run unchecked, so a `let` loop runs the fast program a `var` loop
/// does, with nothing left to the slow path.
#[test]
fn let_loops_run_without_checks_or_the_slow_path() {
    use super::fast::FastOp;
    for script in [
        "function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; } f(10);",
        "function f(n) { const k = 2; let s = 0; let i = 0; while (i < n) { s += i * k; i++; } return s; } f(10);",
        "function f(n) { let s = 0; for (let i = 0; i < n; i++) { let t = i + 1; s += t; } return s; } f(10);",
    ] {
        let ops = fast_ops(script, "f");
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                FastOp::Slow | FastOp::GetLocCheck(_) | FastOp::PutLocCheck(_)
            )),
            "{script}\n{ops:?}"
        );
    }
}

/// Compiles the fast program of the global function `name` in `script`
/// without running it, against `ledger` and `interrupts`, and gives the
/// result with the function's instruction and lexical binding counts.
fn compile_unrun(
    script: &str,
    name: &str,
    ledger: &crate::ledger::HeapLedger,
    interrupts: &mut crate::vm::Interrupts,
) -> (
    crate::ledger::AllocResult<super::fast::FastProgram>,
    usize,
    usize,
) {
    use sandbolt_bytecode::{Instruction, Opcode, Operands};
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.eval(script, EvalOptions::default()).unwrap();
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        let global = ctx
            .root(crate::Value::object(ctx.realm().global_object))
            .unwrap();
        let key = ctx.intern_str(name).unwrap();
        let function = crate::ops::property::get_property(ctx, global, key).unwrap();
        let crate::object::ObjectData::BytecodeFunction(data) =
            &ctx.heap().object(function.as_object().unwrap()).data
        else {
            panic!("{name} isn't a function");
        };
        let function = ctx.heap().bytecode.get(data.code).unwrap();
        let function = function.compiled.as_ref().unwrap();
        assert!(function.fast.is_none());
        let (mut instructions, mut bindings, mut pc) = (0, Vec::new(), 0);
        while pc < function.code.len() {
            let inst = Instruction::decode(&function.code, pc).unwrap();
            if let (Opcode::SetLocUninitialized, Operands::Local(n)) = (inst.opcode, inst.operands)
            {
                bindings.push(n);
            }
            pc += usize::from(inst.opcode.info().size);
            instructions += 1;
        }
        bindings.sort_unstable();
        bindings.dedup();
        super::fast::PASS_STEPS.set(0);
        let program = super::fast::FastProgram::compile(ledger, function, interrupts);
        (program, instructions, bindings.len())
    })
}

fn nested_let_loops(bindings: usize) -> String {
    let lets: Vec<_> = (0..bindings).map(|i| format!("a{i} = {i}")).collect();
    let sums: Vec<_> = (0..bindings).map(|i| format!("a{i} += i + j;")).collect();
    format!(
        "function f(n) {{ let {}; for (let i = 0; i < n; i++) for (let j = 0; j < n; j++) {{ {} }} return a0; }}",
        lets.join(", "),
        sums.join(" ")
    )
}

#[test]
fn the_lexical_binding_analysis_counts_toward_the_heap_cap() {
    let script = nested_let_loops(1000);
    let ledger = crate::ledger::HeapLedger::new(64 << 20, 4096).unwrap();
    let base = ledger.used_bytes();
    let mut interrupts = crate::vm::Interrupts::new();
    let (program, instructions, bindings) = compile_unrun(&script, "f", &ledger, &mut interrupts);
    let analysis = instructions * bindings.div_ceil(64) * size_of::<u64>();
    assert!(analysis > 1 << 20, "{analysis}");
    assert!(
        ledger.peak_bytes() - base > analysis,
        "peak {} over a base of {base} for an analysis of {analysis}",
        ledger.peak_bytes()
    );
    drop(program);
    assert_eq!(ledger.used_bytes(), base);
}

#[test]
fn the_lexical_binding_analysis_polls_for_a_stop() {
    let script = nested_let_loops(1000);
    let ledger = crate::ledger::HeapLedger::new(64 << 20, 4096).unwrap();
    let base = ledger.used_bytes();
    use super::fast::{ANALYSES_DONE, ANALYSIS_PASSES};
    let mut interrupts = crate::vm::Interrupts::new();
    // The stop is asked for once the analysis has begun its passes, so it's
    // their poll that sees it.
    interrupts.set_handler(Some(Box::new(|| ANALYSIS_PASSES.get() > 0)));
    ANALYSIS_PASSES.set(0);
    ANALYSES_DONE.set(0);
    let (program, _, _) = compile_unrun(&script, "f", &ledger, &mut interrupts);
    assert!(matches!(
        program,
        Err(crate::ledger::AllocError::Interrupted)
    ));
    assert!(ANALYSIS_PASSES.get() >= 1);
    assert_eq!(ANALYSES_DONE.get(), 0);
    assert!(ledger.peak_bytes() > base);
    assert_eq!(ledger.used_bytes(), base);
}

/// Making a long function's fast program polls for a stop at least every
/// 256 instructions a pass goes through, and a short function's doesn't
/// tick at all.
#[test]
fn making_a_fast_program_polls_in_proportion_to_the_code() {
    let ledger = crate::ledger::HeapLedger::new(64 << 20, 4096).unwrap();
    let compile = |body: &str, stop: bool| {
        let polls = crate::tests::Shared::new(0usize);
        let counted = polls.clone();
        let mut interrupts = crate::vm::Interrupts::new();
        interrupts.set_handler(Some(Box::new(move || {
            counted.set(counted.get() + 1);
            stop
        })));
        let script = format!("function f(x) {{ {body} return x; }}");
        let (program, instructions, _) = compile_unrun(&script, "f", &ledger, &mut interrupts);
        (program.map(drop), instructions, polls.get())
    };
    let long = "x += 1;".repeat(512);
    let (stopped, instructions, polls) = compile(&long, true);
    assert!(instructions > 3000, "{instructions}");
    assert_eq!(stopped, Err(crate::ledger::AllocError::Interrupted));
    assert_eq!(polls, 1);
    // The stop that was asked for before is seen at the first count of 256.
    assert_eq!(super::fast::PASS_STEPS.get(), 256);
    let (made, _, polls) = compile(&long, false);
    assert_eq!(made, Ok(()));
    assert!(polls >= 1, "{polls}");
    let (made, instructions, polls) = compile("x += 1;", false);
    assert!(instructions < 256, "{instructions}");
    assert_eq!((made, polls), (Ok(()), 0));
}

/// Where a binding may be uninitialized, reading or writing it still throws.
#[test]
fn bindings_that_may_be_uninitialized_keep_their_checks() {
    let name = |body: &str| {
        format!("(function () {{ try {{ {body} }} catch (e) {{ return e.constructor.name; }} }})()")
    };
    for (body, expected) in [
        ("x; let x = 1; return x;", "ReferenceError"),
        ("x = 2; let x = 1; return x;", "ReferenceError"),
        (
            "f(); let x = 1; function f() { return x; } return 'no';",
            "ReferenceError",
        ),
        (
            "for (let i = 0; i < 2; i++) { if (i === 1) return z; let z = i; } return 'no';",
            "ReferenceError",
        ),
        (
            "const h = (c) => { switch (c) { case 0: let x = 1; case 1: return x; } }; h(0); return h(1);",
            "ReferenceError",
        ),
        (
            "for (let i = 0; i < 3; i++) { if (i === 1) continue; if (i === 2) return y; } let y = 1; return 'no';",
            "ReferenceError",
        ),
        (
            "let r = []; for (let i = 0; i < 3; i++) { try { if (i) r.push(w); } catch (e) { r.push(e.constructor.name); } let w = i; r.push(w); } return r.join();",
            "0,ReferenceError,1,ReferenceError,2",
        ),
        (
            "let a; try { a = 1; throw 0; } catch { } finally { a += 1; } return a;",
            "2",
        ),
        (
            "function* g() { yield 1; let b = 2; yield b; } return [...g()].join();",
            "1,2",
        ),
        (
            "const fs = []; for (let i = 0; i < 3; i++) fs.push(() => i); return fs.map((f) => f()).join();",
            "0,1,2",
        ),
        (
            "let s = 0; outer: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j === 1) continue outer; s += i + j; } } return s;",
            "3",
        ),
        (
            "class B { constructor() { this.v = 1; } } class C extends B { constructor() { this.v; super(); } } new C(); return 'no';",
            "ReferenceError",
        ),
    ] {
        assert_eq!(run(&name(body)), expected, "{body}");
    }
}

/// Updates of globals load and store them by name, with global `let`
/// bindings cached as `var` ones are, so neither leaves the fast program.
#[test]
fn global_updates_stay_on_the_fast_path() {
    use super::fast::FastOp;
    for script in [
        "var s = 0, i = 0; function f() { for (i = 0; i < 10; i++) s += i; return s; } f();",
        "let s = 0, i = 0; function f() { for (i = 0; i < 10; i++) s += i; return s; } f();",
        "'use strict'; let s = 0; function f() { for (let i = 0; i < 10; i++) s = s + i; return s; } f();",
    ] {
        let ops = fast_ops(script, "f");
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                FastOp::Slow
                    | FastOp::MakeVarRef(_)
                    | FastOp::GetRefValue(_)
                    | FastOp::PutRefValue(_)
            )),
            "{script}\n{ops:?}"
        );
    }
}

/// Loading and storing a global by name keeps what a reference to it does.
#[test]
fn global_updates_keep_reference_semantics() {
    let caught = |body: &str| {
        format!("(() => {{ try {{ {body} }} catch (e) {{ return e.constructor.name; }} }})()")
    };
    for (script, expected) in [
        // Strict code can't store to a name that didn't exist when its
        // reference was made, even if the value creates it.
        (
            &*format!(
                "'use strict'; {}",
                caught("fresh1 = (globalThis.fresh1 = 1, 2); return 'stored';")
            ),
            "ReferenceError",
        ),
        // Sloppy code makes the global again after the value deletes it.
        (
            "gone1 = 1; gone1 += (delete globalThis.gone1, 1); gone1",
            "2",
        ),
        (
            &*format!(
                "gone2 = 1; (function () {{ 'use strict'; return {} }})()",
                caught("gone2 += (delete globalThis.gone2, 1); return 'stored';")
            ),
            "ReferenceError",
        ),
        (
            &*format!(
                "const fixed1 = 1; {}",
                caught("fixed1 += 1; return 'stored';")
            ),
            "TypeError",
        ),
        (
            &*format!(
                "{}; let early1 = 0;",
                caught("early1 += 1; return 'stored';")
            ),
            "ReferenceError",
        ),
        (
            &*format!("{}; let early2 = 0;", caught("early2++; return 'stored';")),
            "ReferenceError",
        ),
        ("missing1 += 1", "ReferenceError: missing1 is not defined"),
        // A direct `eval` can add a binding to the function between the
        // reference and the store, which goes where the reference went.
        (
            "(function () { eval(''); e1 = (eval('var e1 = 10'), 2); return [e1, globalThis.e1].join(); })()",
            "10,2",
        ),
        (
            "globalThis.e2 = 1; (function () { eval(''); e2 += (eval('var e2 = 10'), 5); return [e2, globalThis.e2].join(); })()",
            "10,6",
        ),
        (
            "globalThis.e3 = 0; (function () { eval(''); e3 ||= (eval('var e3 = 10'), 2); return [e3, globalThis.e3].join(); })()",
            "10,2",
        ),
        // A `var` over a configurable global keeps it configurable, so a
        // strict store to it still needs it to exist when it's made.
        (
            &*format!(
                "'use strict'; var Reflect; delete globalThis.Reflect; {}",
                caught("Reflect = (globalThis.Reflect = 10, 20); return 'stored';")
            ),
            "ReferenceError",
        ),
    ] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let got = match engine.eval_to_string(script, EvalOptions::default()) {
            Ok(value) => value,
            Err(EngineError::Thrown(exception)) => exception.name,
            Err(EngineError::StackOverflow { .. }) => "RangeError".into(),
            Err(other) => panic!("{other:?}"),
        };
        assert_eq!(got, expected.split(':').next().unwrap(), "{script}");
    }
}

/// A global `let` read and written through the cache keeps its temporal
/// dead zone and `const` its value, across scripts.
#[test]
fn cached_global_lexicals_keep_their_checks() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    let mut eval = |code: &str| engine.eval_to_string(code, options.clone()).unwrap();
    eval(
        "function read() { return later; }
         function write(value) { later = value; }
         function bump() { fixed += 1; }
         function attempt(f, arg) { try { f(arg); return 'ok'; } catch (e) { return e.constructor.name; } }",
    );
    assert_eq!(eval("attempt(read)"), "ReferenceError");
    assert_eq!(
        eval("let later = 1; const fixed = 1; [read(), write(5), read(), later].join()"),
        "1,,5,5"
    );
    assert_eq!(
        eval("[attempt(bump), attempt(bump), fixed, attempt(write, 7), read()].join()"),
        "TypeError,TypeError,1,ok,7"
    );
}

/// Names stay resolvable after a collection drops the atoms of others.
#[test]
fn atoms_resolve_after_a_collection_prunes_others() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let options = EvalOptions::default();
    engine
        .eval(
            "globalThis.keep = {}; for (let i = 0; i < 200; i++) { ({})['gone' + i] = 1; keep['kept' + i] = i; }",
            options.clone(),
        )
        .unwrap();
    engine.collect_garbage();
    assert_eq!(
        engine
            .eval_to_string(
                "const names = Object.keys(keep); [names.length, keep.kept150, names[199], keep['kept' + 7]].join()",
                options,
            )
            .unwrap(),
        "200,150,kept199,7"
    );
}

/// A store to a global that isn't an own property of the global object
/// looks the name up after its value is made, as QuickJS-ng and V8 do,
/// where the spec's reference looks first. Only a proxy in the global
/// object's prototype chain can tell.
#[test]
fn a_global_store_looks_its_name_up_after_its_value() {
    assert_eq!(
        run("const log = [];
             const proto = Object.getPrototypeOf(globalThis);
             Object.setPrototypeOf(globalThis, new Proxy(proto, {
               has(target, key) { if (key === 'pinned') log.push('has'); return Reflect.has(target, key); },
             }));
             pinned = (log.push('value'), 1);
             log.push(pinned);
             log.join()"),
        "value,has,1"
    );
}

/// A loop polls the interrupt handler once per [`crate::vm::INTERRUPT_TICKS`]
/// backward jumps, not on each, so a handler that reads a clock costs a
/// hot loop next to nothing. Each collection adds a poll of its own.
#[test]
fn a_loop_polls_the_interrupt_handler_once_per_thousand_jumps() {
    use crate::tests::Shared;

    for (setup, code) in [
        ("", "for (let i = 0; i < 100000; i++) {}"),
        (
            "",
            "(function () { let s = 0; for (let i = 0; i < 100000; i++) s += i; })()",
        ),
        (
            "",
            "(function* () { for (let i = 0; i < 100000; i++) {} })().next()",
        ),
        (
            "",
            "(async () => { for (let i = 0; i < 100000; i++) {} })()",
        ),
        // Natives that call no code don't tick, with a handler set or not.
        (
            "var a = [];",
            "for (let i = 0; i < 100000; i++) { a.push(i); a.pop(); Math.min(i, 5); new Object(); }",
        ),
        (
            "var a = new Array(100000).fill(0);",
            "for (const x of a) {}",
        ),
    ] {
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
        engine.run_jobs().unwrap();
        let collections = engine.runtime().heap().collection_count() - before;
        let expected = 100_000 / crate::vm::INTERRUPT_TICKS;
        assert!(
            polls
                .get()
                .checked_sub(collections as u32)
                .is_some_and(|ticked| (expected..expected + 10).contains(&ticked)),
            "{code}: {} polls and {collections} collections",
            polls.get()
        );
    }
}

/// Comparing and hashing strings count the units they read toward a poll
/// for a stop, so a short loop of them on long strings polls as a long loop
/// does, at the first tick after each 64 K units.
#[test]
fn string_comparisons_and_hashes_count_toward_polls() {
    use crate::tests::Shared;

    let units = 1 << 20;
    for (setup, code) in [
        (
            "var t = s.slice(1) + 'x'; var u = s.slice(1) + 'y';",
            "for (let i = 0; i < 100; i++) t === u;",
        ),
        (
            "var t = s.slice(1) + 'x'; var u = s.slice(1) + 'y';",
            "for (let i = 0; i < 100; i++) t < u;",
        ),
        (
            "var set = new Set([1]), has = Set.prototype.has;",
            "for (let i = 0; i < 100; i++) has.call(set, s);",
        ),
        (
            "var map = new Map([[s, 1]]), get = Map.prototype.get;",
            "for (let i = 0; i < 100; i++) get.call(map, s);",
        ),
    ] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine
            .eval(
                &format!("var s = 'x'.repeat({units}); {setup}"),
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
        engine.eval(code, EvalOptions::default()).unwrap();
        // Each pass reads more than 64 K units, so each polls.
        assert!(polls.get() >= 100, "{code}: {} polls", polls.get());
    }
}

/// Reading a long string as a number or a date polls for a stop every
/// 64 K units.
#[test]
fn parsing_long_strings_as_numbers_polls() {
    use crate::tests::Shared;

    let units = 4_000_000;
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            &format!("var text = ' '.repeat({units}) + '12';"),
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
    for (code, result) in [
        ("Number(text)", "12"),
        ("+text", "12"),
        ("parseFloat(text)", "12"),
        ("parseInt(text)", "12"),
        ("BigInt(text)", "12"),
        ("typeof Date.parse(text)", "number"),
    ] {
        polls.set(0);
        assert_eq!(
            engine
                .eval_to_string(&format!("String({code})"), EvalOptions::default())
                .unwrap(),
            result
        );
        assert!(
            polls.get() >= units / crate::string::POLL_UNITS,
            "{code}: {} polls",
            polls.get()
        );
    }
}

/// Reading a string as a number trims its spaces and gives NaN for text
/// past ASCII, however long the string or its spaces.
#[test]
fn strings_read_as_numbers_by_their_trimmed_text() {
    assert_eq!(
        run(r"[
            +('\u578b' + 'x'.repeat(2000)),
            +(' \u3000 42 \u3000'),
            +('4\u00a02'),
            +(' '.repeat(70000) + '7'),
            +('\u2028' + '1' + '0'.repeat(199) + ' '),
            +('\u3000'.repeat(300) + '0x1f' + '\u3000'.repeat(300)),
            +('\u3000'.repeat(300)),
        ].join()"),
        "NaN,42,NaN,7,1e+199,31,0"
    );
}

/// A long string's content hash is kept once computed, so repeated lookups
/// of the same string in Maps, Sets and objects read its units once, and
/// a copy of it with the same units finds the same entries. The collector
/// keeps the hashes of live strings.
#[test]
fn long_string_hashes_are_computed_once() {
    use crate::heap::LONG_HASH_UNITS;

    let units = 1 << 20;
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let opts = EvalOptions::default();
    engine
        .eval(
            &format!(
                "var key = 'k'.repeat({units}), copy = 'k' + key.slice(1);
                 var set = new Set([key]), map = new Map([[key, 1]]), o = {{ [key]: 2 }};
                 var has = Set.prototype.has;"
            ),
            opts.clone(),
        )
        .unwrap();
    LONG_HASH_UNITS.with(|hashed| hashed.set(0));
    let script = "var found = 0;
        for (let i = 0; i < 100; i++) {
            found += set.has(key) + has.call(set, key) + map.get(key) + (o[key] === 2) + (key in o);
        }
        found";
    assert_eq!(engine.eval_to_string(script, opts.clone()).unwrap(), "500");
    assert_eq!(LONG_HASH_UNITS.with(std::cell::Cell::get), 0);
    engine.collect_garbage();
    let script = "[set.has(copy), map.get(copy), o[copy], set.has(key)].join()";
    assert_eq!(
        engine.eval_to_string(script, opts).unwrap(),
        "true,1,2,true"
    );
    // The copy is hashed once, and the key not again.
    assert_eq!(LONG_HASH_UNITS.with(std::cell::Cell::get), units);
}

/// Where no hash can be kept, each lookup of a long key in the interpreter's
/// inline path for Set methods hashes it again with a poll every 64 K units,
/// so a stop ends the loop within one key's hash.
#[test]
fn inline_lookups_of_long_keys_poll_when_no_hash_is_kept() {
    use crate::heap::{LONG_HASH_UNITS, REFUSE_LONG_HASHES};
    use crate::tests::Shared;

    let units = 1 << 20;
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let opts = EvalOptions::default();
    engine
        .eval(
            &format!(
                "var key = 'k'.repeat({units}), set = new Set([1]);
                 function probe(n) {{ let found = 0; for (let i = 0; i < n; i++) found += set.has(key); return found; }}"
            ),
            opts.clone(),
        )
        .unwrap();
    REFUSE_LONG_HASHES.with(|refuse| refuse.set(true));
    let polls = Shared::new(0usize);
    let stop_at = Shared::new(usize::MAX);
    engine.set_interrupt_handler(Some(Box::new({
        let (polls, stop_at) = (polls.clone(), stop_at.clone());
        move || {
            polls.set(polls.get() + 1);
            polls.get() >= stop_at.get()
        }
    })));
    LONG_HASH_UNITS.with(|hashed| hashed.set(0));
    assert_eq!(
        engine.eval_to_string("probe(20)", opts.clone()).unwrap(),
        "0"
    );
    let per_key = units / crate::string::POLL_UNITS;
    assert_eq!(LONG_HASH_UNITS.with(std::cell::Cell::get), 20 * units);
    assert!(polls.get() >= 20 * per_key, "{} polls", polls.get());
    // A stop asked for partway through the third hash ends the call there.
    polls.set(0);
    stop_at.set(2 * per_key + per_key / 2);
    LONG_HASH_UNITS.with(|hashed| hashed.set(0));
    let result = engine.eval("probe(20)", opts);
    REFUSE_LONG_HASHES.with(|refuse| refuse.set(false));
    assert!(
        matches!(result, Err(EngineError::Interrupted { .. })),
        "{result:?}"
    );
    assert!(LONG_HASH_UNITS.with(std::cell::Cell::get) <= 3 * units);
}

/// A long property key is hashed with a poll for a stop every 64 K units,
/// and finds the same property whether it is flat or a rope.
#[test]
fn long_property_keys_poll_as_they_are_hashed() {
    use crate::tests::Shared;

    let units = 4_000_000;
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            &format!("var key = 'k'.repeat({units}); var rope = 'k' + key.slice(1); var o = {{}};"),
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
    assert_eq!(
        engine
            .eval_to_string(
                "o[key] = 1; [o[rope], rope in o].join()",
                EvalOptions::default()
            )
            .unwrap(),
        "1,true"
    );
    assert!(
        polls.get() >= 2 * units / crate::string::POLL_UNITS,
        "{} polls",
        polls.get()
    );
}

/// A stop set from another thread ends a running loop within a bound,
/// whether the loop is plain, allocates, calls, iterates an array or a
/// generator, or runs in an async function before or after an `await`.
#[test]
fn a_stop_ends_a_loop_within_a_bound() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    // These stop within about a millisecond unoptimized, and the bound
    // leaves room for slow machines.
    const BOUND: Duration = Duration::from_millis(50);
    for code in [
        "for (;;) {}",
        "for (let i = 0; ; i++) { const o = { i, s: 'x' + i }; }",
        "function f(n) { return n ? f(n - 1) : 0; } for (;;) f(100);",
        "const a = new Array(100000).fill(0); for (;;) for (const x of a) {}",
        "function* g() { for (let i = 0; ; i++) yield i; } for (const x of g()) {}",
        "(async () => { for (;;) {} })()",
        "(async () => { for (;;) await null; })()",
    ] {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        // Measure the bound with normal collection pacing.
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        let stop = Arc::new(AtomicBool::new(false));
        engine.set_interrupt_handler(Some(Box::new({
            let stop = stop.clone();
            move || stop.load(Ordering::Relaxed)
        })));
        let setter = std::thread::spawn({
            let stop = stop.clone();
            move || {
                std::thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::Relaxed);
                Instant::now()
            }
        });
        let result = engine
            .eval(code, EvalOptions::default())
            .and_then(|()| engine.run_jobs());
        let ended = Instant::now();
        let set = setter.join().unwrap();
        assert!(
            matches!(result, Err(EngineError::Interrupted { .. })),
            "{code}"
        );
        let latency = ended.saturating_duration_since(set);
        assert!(
            latency < BOUND,
            "{code}: stopped {latency:?} after the stop"
        );
    }
}

/// Counts collections, which each trace it once, and requests a stop at the
/// one numbered `at`.
struct StopTrigger {
    traced: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    at: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    request: Box<dyn Fn() + Send>,
}

impl crate::host::HostData for StopTrigger {
    fn trace(&self, _: &crate::gc::Tracer<'_>) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.traced.fetch_add(1, Relaxed) + 1 == self.at.load(Relaxed) {
            (self.request)();
        }
    }
}

/// Runs `setup` and then `script` under a heap cap of `heap_bytes`. When
/// `stop` is set, the script's `arm()` requests a stop during the third
/// collection after it, through the interrupt handler or a handle. Gives the
/// script's result and the collections that ran after `arm()`.
fn collections_after_arming(
    heap_bytes: usize,
    setup: &str,
    script: &str,
    stop: Option<bool>,
) -> (Result<(), EngineError>, usize) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes,
        ..Default::default()
    })
    .unwrap();
    // Collect only when an allocation needs it.
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let request: Box<dyn Fn() + Send> = match stop {
        Some(true) => {
            let handle = engine.interrupt_handle();
            Box::new(move || handle.interrupt())
        }
        _ => {
            let flag = Arc::new(AtomicBool::new(false));
            engine.set_interrupt_handler(Some(Box::new({
                let flag = flag.clone();
                move || flag.load(Relaxed)
            })));
            Box::new(move || flag.store(true, Relaxed))
        }
    };
    let traced = Arc::new(AtomicUsize::new(0));
    let at = Arc::new(AtomicUsize::new(usize::MAX));
    let armed = Arc::new(AtomicUsize::new(usize::MAX));
    let trigger = StopTrigger {
        traced: traced.clone(),
        at: at.clone(),
        request,
    };
    engine
        .scope_public(|scope| {
            let trigger = scope.new_host_object(trigger)?;
            scope.define_global("trigger", trigger)?;
            let arm = scope.new_raw_function("arm", 0, {
                let (traced, at, armed) = (traced.clone(), at.clone(), armed.clone());
                move |scope, _| {
                    let now = traced.load(Relaxed);
                    armed.store(now, Relaxed);
                    if stop.is_some() {
                        at.store(now + 3, Relaxed);
                    }
                    scope.undefined()
                }
            })?;
            scope.define_global("arm", arm)
        })
        .unwrap();
    engine.eval(setup, EvalOptions::default()).unwrap();
    let result = engine.eval(script, EvalOptions::default());
    let armed = armed.load(Relaxed);
    assert_ne!(armed, usize::MAX, "the script never armed the stop");
    (result, traced.load(Relaxed) - armed)
}

/// A collection ends with a poll, so a stop requested during one ends the
/// script before another runs, whatever the script's shape. A script that
/// catches the out-of-memory error runs a collection on each try but
/// ticks toward a poll only a few times, or not at all in straight-line
/// code.
#[test]
fn a_stop_requested_during_a_collection_ends_the_script_before_the_next() {
    // Fills the heap with live objects, so every allocation after it fails.
    const FILL: &str = "var keep = null; try { for (;;) keep = { next: keep }; } catch {}";
    let caught = "var o; try { o = {}; } catch {}\n".repeat(300);
    let refused = "try { new ArrayBuffer(1e9); } catch {}\n".repeat(300);
    let cases = [
        (
            String::new(),
            "arm(); let n = 0; \
             for (;;) { try { const a = []; for (;;) a.push({ x: n, y: 'q' + n }); } catch (e) { n++; } }"
                .to_owned(),
        ),
        // No backward jump or call follows arm(), so nothing ticks.
        (
            format!("function f() {{ {FILL} arm();\n{caught} }}"),
            "f()".to_owned(),
        ),
        (String::new(), format!("arm();\n{refused}")),
    ];
    for (setup, script) in &cases {
        if !script.contains("for (;;)") {
            // Unstopped, each statement runs a collection.
            let (result, ran) = collections_after_arming(1 << 20, setup, script, None);
            assert_eq!(result, Ok(()));
            assert!(ran >= 300, "{ran} collections without a stop");
        }
        for through_handle in [false, true] {
            let (result, ran) =
                collections_after_arming(1 << 20, setup, script, Some(through_handle));
            assert!(matches!(result, Err(EngineError::Interrupted { .. })));
            assert_eq!(
                ran,
                3,
                "{script:.60}: {ran} collections after arm() through the {}",
                if through_handle { "handle" } else { "handler" }
            );
        }
    }
}

/// A collection the host asks for between runs doesn't call the interrupt
/// handler, and a stop it would have reported doesn't end the next run.
#[test]
fn a_collection_between_runs_leaves_no_stop() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let polls = crate::tests::Shared::new(0u32);
    let stop = crate::tests::Shared::new(true);
    engine.set_interrupt_handler(Some(Box::new({
        let (polls, stop) = (polls.clone(), stop.clone());
        move || {
            polls.set(polls.get() + 1);
            stop.get()
        }
    })));
    let before = engine.runtime().heap().collection_count();
    engine.collect_garbage();
    assert_eq!(engine.runtime().heap().collection_count(), before + 1);
    assert_eq!(polls.get(), 0);
    stop.set(false);
    assert_eq!(
        engine.eval_to_string("6 * 7", EvalOptions::default()),
        Ok("42".into())
    );
}

/// A stop that a collection's poll raises ends the run, though the script
/// that collected would finish with no tick or throw after it.
#[test]
fn a_stop_raised_by_a_collection_ends_a_run_that_would_finish() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    #[cfg(feature = "gc_stress")]
    engine.runtime_mut().set_gc_stress_interval(usize::MAX);
    let stop = Arc::new(AtomicBool::new(false));
    engine.set_interrupt_handler(Some(Box::new({
        let stop = stop.clone();
        move || stop.load(Relaxed)
    })));
    let traced = Arc::new(AtomicUsize::new(0));
    let at = Arc::new(AtomicUsize::new(usize::MAX));
    let trigger = StopTrigger {
        traced: traced.clone(),
        at: at.clone(),
        request: Box::new(move || stop.store(true, Relaxed)),
    };
    engine
        .scope_public(|scope| {
            let trigger = scope.new_host_object(trigger)?;
            scope.define_global("trigger", trigger)?;
            // Asks for a stop during the collection at the next allocation.
            let arm = scope.new_raw_function("arm", 0, move |scope, _| {
                at.store(traced.load(Relaxed) + 1, Relaxed);
                scope.engine_frame().heap().ledger.set_gc_threshold(0);
                scope.undefined()
            })?;
            scope.define_global("arm", arm)
        })
        .unwrap();
    assert!(matches!(
        engine.eval_to_string("arm(); [{}, {}, {}].length", EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
}

/// How [`cut_at_each_allocation_after_arming`] ends a run early.
#[derive(Clone, Copy, Debug)]
enum Cut {
    /// A stop the interrupt handler asks for during a collection, which the
    /// poll at its end sees, as it sees a deadline.
    Stop,
    /// A refused charge, with running out of memory ending the call.
    OutOfMemory,
}

/// Runs `script` in a new engine once for each allocation that follows its
/// call to `arm()`, cutting the run short there as `cut` says, until the
/// script ends with nothing cut. Gives each run's result, the last being the
/// one that ended by itself.
///
/// A stop comes from the collection at the first allocation once `offset`
/// more bytes are charged, and the offset grows a byte at a time, since a
/// charge may be as small as one. Running out of memory refuses the charge
/// after `offset` more succeed.
fn cut_at_each_allocation_after_arming(script: &str, cut: Cut) -> Vec<Result<String, EngineError>> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    let mut results = Vec::new();
    for offset in 0.. {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        #[cfg(feature = "gc_stress")]
        engine.runtime_mut().set_gc_stress_interval(usize::MAX);
        engine.set_out_of_memory_stops(true);
        let stop = Arc::new(AtomicBool::new(false));
        engine.set_interrupt_handler(Some(Box::new({
            let stop = stop.clone();
            move || stop.load(Relaxed)
        })));
        let traced = Arc::new(AtomicUsize::new(0));
        let at = Arc::new(AtomicUsize::new(usize::MAX));
        let trigger = StopTrigger {
            traced: traced.clone(),
            at: at.clone(),
            request: Box::new({
                let stop = stop.clone();
                move || stop.store(true, Relaxed)
            }),
        };
        engine
            .scope_public(|scope| {
                let trigger = scope.new_host_object(trigger)?;
                scope.define_global("trigger", trigger)?;
                let arm = scope.new_raw_function("arm", 0, move |scope, _| {
                    let ledger = &scope.engine_frame().heap().ledger;
                    match cut {
                        Cut::Stop => {
                            at.store(traced.load(Relaxed) + 1, Relaxed);
                            ledger.set_gc_threshold(ledger.used_bytes() + offset);
                        }
                        Cut::OutOfMemory => ledger.fail_after(Some(offset)),
                    }
                    scope.undefined()
                })?;
                scope.define_global("arm", arm)
            })
            .unwrap();
        results.push(engine.eval_to_string(script, EvalOptions::default()));
        let ledger = &engine.runtime().heap().ledger;
        let ended_by_itself = match cut {
            Cut::Stop => !stop.load(Relaxed),
            Cut::OutOfMemory => ledger.failpoint_armed(),
        };
        ledger.fail_after(None);
        if ended_by_itself {
            return results;
        }
    }
    unreachable!()
}

/// A stop or running out of memory while an error is made to be thrown ends
/// the run, as at any other allocation, though it leaves no exception
/// pending.
#[test]
fn a_stop_while_an_error_is_made_ends_the_run() {
    let cases = [
        // A SyntaxError from code compiled at run time.
        ("arm(); eval('(')", "SyntaxError"),
        ("arm(); Function('(')", "SyntaxError"),
        ("arm(); new Function('a', '}')", "SyntaxError"),
        // A TypeError thrown while the iterator is open, which is then
        // closed.
        (
            "const r = { value: 'x', done: false };
             const items = { [Symbol.iterator]() { return { next() { arm(); return r; } }; } };
             Math.sumPrecise(items)",
            "TypeError",
        ),
        // A TypeError that rejects the promise the call returns.
        (
            "const next = Object.getPrototypeOf(async function* () {}).prototype.next;
             const receiver = {};
             arm(); next.call(receiver)",
            "[object Promise]",
        ),
    ];
    for (script, ended) in cases {
        for cut in [Cut::Stop, Cut::OutOfMemory] {
            let results = cut_at_each_allocation_after_arming(script, cut);
            let (last, cut_short) = results.split_last().unwrap();
            assert!(!cut_short.is_empty(), "{script}: no allocation after arm()");
            for (i, result) in cut_short.iter().enumerate() {
                assert!(
                    match cut {
                        Cut::Stop => matches!(result, Err(EngineError::Interrupted { .. })),
                        Cut::OutOfMemory => matches!(result, Err(EngineError::OutOfMemory { .. })),
                    },
                    "{script}: {cut:?} at allocation {i}: {result:?}"
                );
            }
            let last = match last {
                Ok(text) => text.clone(),
                Err(EngineError::Thrown(exception)) => exception.name.clone(),
                Err(error) => panic!("{script}: {error:?}"),
            };
            assert_eq!(last, ended, "{script}");
        }
    }
}

/// The host call is what reports a stop: one raised while it ran ends it as
/// interrupted, though the code it ran returned normally.
#[test]
fn a_host_call_that_raised_a_stop_returns_interrupted() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.scope_public(|scope| {
        scope.engine_frame().runtime.vm.interrupts.raise();
        Ok(())
    });
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    assert_eq!(
        engine.eval_to_string("1 + 1", EvalOptions::default()),
        Ok("2".into())
    );
}

/// A host callback that unwinds out of a call, caught by the embedder, leaves
/// the engine out of its run, so a collection after it doesn't poll.
#[test]
fn a_collection_after_an_unwound_call_doesnt_poll() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let polls = crate::tests::Shared::new(0u32);
    engine.set_interrupt_handler(Some(Box::new({
        let polls = polls.clone();
        move || {
            polls.set(polls.get() + 1);
            false
        }
    })));
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.scope_public(|_| -> crate::embed::JsResult<()> { panic!("host") })
    }));
    assert!(unwound.is_err());
    let polls_before = polls.get();
    engine.collect_garbage();
    assert_eq!(polls.get(), polls_before);
    assert_eq!(
        engine.eval_to_string("1 + 1", EvalOptions::default()),
        Ok("2".into())
    );
}

/// A realm's own stack-overflow and out-of-memory errors reach the host as
/// those limits, even from a realm the host no longer roots and after a
/// collection.
#[test]
fn a_realm_s_limit_errors_keep_their_meaning_once_it_is_unrooted() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    for overflow in [true, false] {
        let result = engine.scope_public(|scope| -> crate::embed::JsResult<()> {
            let ctx = scope.engine_frame();
            let realm = ctx.create_realm_with_builtins().unwrap();
            let error = ctx.with_realm(realm, |ctx| {
                if overflow {
                    ctx.stack_overflow()
                } else {
                    ctx.throw_oom()
                }
            });
            ctx.runtime.unroot_realm(realm);
            ctx.collect();
            Err(crate::embed::JsError(error))
        });
        if overflow {
            assert!(
                matches!(result, Err(EngineError::StackOverflow { .. })),
                "{result:?}"
            );
        } else {
            assert!(matches!(result, Err(EngineError::OutOfMemory { .. })));
        }
    }
}
