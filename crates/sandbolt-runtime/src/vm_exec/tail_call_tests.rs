//! Calls in tail position of strict code replace the caller's frame
//! (ECMA-262 15.10), so they recurse in constant stack. Everywhere else the
//! stack grows as before.

use crate::api::{EvalOptions, JsEngine};
use crate::{EngineError, EngineLimits};

/// Recursion this deep overflows a 64 KiB stack hundreds of times over
/// unless each call replaces its caller's frame.
const DEPTH: u32 = 20_000;

fn small_stack() -> JsEngine {
    JsEngine::new(EngineLimits {
        stack_bytes: 64 * 1024,
        ..Default::default()
    })
    .unwrap()
}

fn run(script: &str) -> Result<String, EngineError> {
    let script = script.replace("DEPTH", &DEPTH.to_string());
    small_stack().eval_to_string(&script, EvalOptions::default())
}

fn overflows(script: &str) {
    match run(script) {
        Err(EngineError::StackOverflow { .. }) => {}
        other => panic!("{script}\nexpected a stack overflow, got {other:?}"),
    }
}

#[test]
fn every_tail_position_reuses_the_frame() {
    for (script, expected) in [
        (
            "function f(n) { 'use strict'; if (n === 0) return 'plain'; return f(n - 1); } f(DEPTH)",
            "plain",
        ),
        (
            "'use strict'; var o = { m(n) { return n === 0 ? 'method' : this.m(n - 1); } }; o.m(DEPTH)",
            "method",
        ),
        (
            "'use strict'; var f = n => n === 0 ? 'arrow' : f(n - 1); f(DEPTH)",
            "arrow",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'call' : f.call(null, n - 1); } f(DEPTH)",
            "call",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'apply' : f.apply(null, [n - 1]); } f(DEPTH)",
            "apply",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'reflect' : Reflect.apply(f, null, [n - 1]); } f(DEPTH)",
            "reflect",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'spread' : f(...[n - 1]); } f(DEPTH)",
            "spread",
        ),
        (
            "'use strict'; var o = { m(n) { if (n === 0) return 'spread method'; return this.m(...[n - 1]); } }; o.m(DEPTH)",
            "spread method",
        ),
        (
            "'use strict'; function f(n) { return n !== 0 && f(n - 1); } f(DEPTH)",
            "false",
        ),
        (
            "'use strict'; function f(n) { return n === 0 || f(n - 1); } f(DEPTH)",
            "true",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'nullish' : null ?? f(n - 1); } f(DEPTH)",
            "nullish",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'comma' : (0, f(n - 1)); } f(DEPTH)",
            "comma",
        ),
        (
            "'use strict'; function f(n) { if (n === 0) return 'catch'; try { throw 0; } catch { return f(n - 1); } } f(DEPTH)",
            "catch",
        ),
        (
            "'use strict'; function f(n) { if (n === 0) return 'finally'; try { } finally { return f(n - 1); } } f(DEPTH)",
            "finally",
        ),
        (
            "'use strict'; function f(n) { if (n === 0) return 'catch finally'; try { throw 0; } catch { } finally { return f(n - 1); } } f(DEPTH)",
            "catch finally",
        ),
        (
            "'use strict'; function f(n) { if (n === 0) return 'for in'; for (var k in { a: 1 }) return f(n - 1); } f(DEPTH)",
            "for in",
        ),
        (
            "'use strict'; function f(n) { for (let i = 0; i < 1; i++) { let j = i; if (n === 0) return 'for'; return f(n - 1); } } f(DEPTH)",
            "for",
        ),
        (
            "'use strict'; function f(n) { switch (n) { case 0: return 'switch'; default: return f(n - 1); } } f(DEPTH)",
            "switch",
        ),
        (
            "'use strict'; function f(n) { if (n === 0) return 'label'; label: { return f(n - 1); } } f(DEPTH)",
            "label",
        ),
        (
            "'use strict'; function f(_, n) { return n === 0 ? 'template' : f`${n - 1}`; } f(null, DEPTH)",
            "template",
        ),
        (
            "'use strict'; var o = { m(n) { return n === 0 ? 'optional' : o?.m(n - 1); } }; o.m(DEPTH)",
            "optional",
        ),
        (
            "'use strict'; var f = function (n) { return n === 0 ? 'optional call' : f?.(n - 1); }; f(DEPTH)",
            "optional call",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'bound' : b(n - 1); } var b = f.bind(null); b(DEPTH)",
            "bound",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'proxy' : p(n - 1); } var p = new Proxy(f, {}); p(DEPTH)",
            "proxy",
        ),
        (
            "'use strict'; function even(n) { return n === 0 ? 'even' : odd(n - 1); } function odd(n) { return n === 0 ? 'odd' : even(n - 1); } even(DEPTH)",
            "even",
        ),
        (
            "'use strict'; class A { m(n) { return n === 0 ? 'super' : this.m(n - 1); } } class B extends A { m(n) { return super.m(n); } } new B().m(DEPTH)",
            "super",
        ),
        (
            "'use strict'; class C { #m(n) { return n === 0 ? 'private' : this.#m(n - 1); } run(n) { return this.#m(n); } } new C().run(DEPTH)",
            "private",
        ),
        (
            "'use strict'; function f(n) { return n === 0 ? 'getter' : f(n - 1); } var o = { get g() { return f(DEPTH); } }; o.g",
            "getter",
        ),
        (
            "'use strict'; var log; function f(n) { return n === 0 ? (log = 'setter') : f(n - 1); } var o = { set s(v) { return f(v); } }; o.s = DEPTH; log",
            "setter",
        ),
    ] {
        assert_eq!(run(script).as_deref(), Ok(expected), "{script}");
    }
}

#[test]
fn calls_named_eval_replace_the_frame_unless_they_are_direct_eval() {
    for (script, expected) in [
        (
            "(function () { var eval = function f(n) { 'use strict'; return n === 0 ? 'local' : eval(n - 1); }; return eval(DEPTH); })()",
            "local",
        ),
        (
            "function f(n) { 'use strict'; return n === 0 ? 'global' : eval(n - 1); } eval = f; f(DEPTH)",
            "global",
        ),
        (
            "var scope = {}; with (scope) { var f = function (n) { 'use strict'; return n === 0 ? 'with' : eval(n - 1); }; } scope.eval = f; f(DEPTH)",
            "with",
        ),
        (
            "(function () { var eval = function f(n) { 'use strict'; return n === 0 ? 'spread' : eval(...[n - 1]); }; return eval(DEPTH); })()",
            "spread",
        ),
        (
            "function f(n) { 'use strict'; var x = 'direct'; return eval('x'); } f(0)",
            "direct",
        ),
        (
            "function f(n) { 'use strict'; let x = 'direct spread'; return eval(...['x']); } f(0)",
            "direct spread",
        ),
    ] {
        assert_eq!(run(script).as_deref(), Ok(expected), "{script}");
    }
}

#[test]
fn other_positions_keep_the_frame() {
    for script in [
        // Sloppy code has no tail calls.
        "function f(n) { return n === 0 ? 0 : f(n - 1); } f(DEPTH)",
        "function f(n) { return n === 0 ? 0 : f(...[n - 1]); } f(DEPTH)",
        "var eval = function f(n) { 'use strict'; return n === 0 ? 0 : f(n - 1) + 0; }; eval(DEPTH)",
        // The frame still has work after the call.
        "'use strict'; function f(n) { return n === 0 ? 0 : f(n - 1) + 0; } f(DEPTH)",
        "'use strict'; function f(n) { return n === 0 ? 0 : [f(n - 1)]; } f(DEPTH)",
        "'use strict'; function f(n) { return n === 0 ? 0 : new f(n - 1); } f(DEPTH)",
        "'use strict'; function f(n) { if (n === 0) return 0; try { return f(n - 1); } catch (e) { throw e; } } f(DEPTH)",
        "'use strict'; function f(n) { if (n === 0) return 0; try { return f(n - 1); } finally { } } f(DEPTH)",
        "'use strict'; function f(n) { if (n === 0) return 0; try { throw 0; } catch { return f(n - 1); } finally { } } f(DEPTH)",
        "'use strict'; function f(n) { if (n === 0) return 0; for (var x of [1]) return f(n - 1); } f(DEPTH)",
        "'use strict'; function f(n) { if (n === 0) return 0; { using x = null; return f(n - 1); } } f(DEPTH)",
        "'use strict'; function f(n) { if (n === 0) return 0; f(n - 1); } f(DEPTH)",
        "'use strict'; class A { constructor(n) { this.n = n; } } class B extends A { constructor(n) { super(n); return n === 0 ? undefined : f(n - 1); } } function f(n) { return new B(n); } f(DEPTH)",
    ] {
        overflows(script);
    }
}

#[test]
fn a_later_using_declaration_does_not_hold_the_frame() {
    assert_eq!(
        run("
            'use strict';
            function recurse(n) {
                if (n === 0) return 42;
                return recurse(n - 1);
                using later = null;
            }
            function block(n) {
                if (n === 0) return 42;
                { return block(...[n - 1]); using later = null; }
            }
            [recurse(DEPTH), block(DEPTH)].join();
        ")
        .as_deref(),
        Ok("42,42")
    );
    assert_eq!(
        run("
            'use strict';
            const log = [];
            function target() { log.push('callee'); }
            function after() {
                using resource = { [Symbol.dispose]() { log.push('dispose'); } };
                return target();
            }
            function fail() {
                using first = { [Symbol.dispose]() { log.push('first'); } }, second = missing;
            }
            after();
            try { fail(); } catch (e) { log.push(e.name); }
            log.join();
        ")
        .as_deref(),
        Ok("callee,dispose,first,ReferenceError")
    );
}

/// When the replaced frame's variables are captured, the closures keep
/// their values after the frame's slots are reused.
#[test]
fn captured_variables_survive_the_frame() {
    assert_eq!(
        run("
            'use strict';
            function collect(n, getters) {
                let x = n;
                getters.push(() => x, v => { x = v; });
                if (n === 0) return getters;
                return collect(n - 1, getters);
            }
            var g = collect(3, []);
            g[1]('three');
            [g[0](), g[2](), g[4](), g[6]()].join();
        ")
        .as_deref(),
        Ok("three,2,1,0")
    );
    assert_eq!(
        run("
            'use strict';
            function outer(n) {
                for (let i = 0; i < 2; i++) {
                    const get = () => [n, i];
                    if (i === 1) return inner(get, 'x', 'y', 'z');
                }
            }
            function inner(get, a, b, c) { return get().join() + a + b + c; }
            outer(7);
        ")
        .as_deref(),
        Ok("7,1xyz")
    );
}

#[test]
fn constructor_tail_calls_keep_the_result_action_without_the_locals() {
    let locals = (0..2500)
        .map(|i| format!("x{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "
        'use strict';
        function target() {{ var {locals}; return {{ ok: 42 }}; }}
        function ordinary() {{ var {locals}; return target(); }}
        class Base {{ constructor() {{ var {locals}; return target(); }} }}
        class Derived extends Base {{ constructor() {{ var {locals}; return target(); }} }}
        [ordinary().ok, (new ordinary()).ok, (new Base()).ok, (new Derived()).ok].join();
    "
    );
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 8 * 1024 * 1024,
        stack_bytes: 32 * 1024,
    })
    .unwrap();
    assert_eq!(
        engine
            .eval_to_string(&script, EvalOptions::default())
            .as_deref(),
        Ok("42,42,42,42")
    );
}

#[test]
fn constructor_tail_calls_preserve_the_result_rules() {
    assert_eq!(
        run("
            'use strict';
            function primitive() { return 1; }
            function object() { return { from: 'callee' }; }
            function F(f) { this.from = 'this'; return f(); }
            class Base { constructor(f) { this.from = 'class'; return f(); } }
            function deep(n) { return n === 0 ? 1 : deep(n - 1); }
            [new F(primitive).from, new F(object).from, new Base(primitive).from,
             new Base(object).from, new F(() => deep(DEPTH)).from].join();
        ")
        .as_deref(),
        Ok("this,callee,class,callee,this")
    );
    assert_eq!(
        run("
            'use strict';
            function F(n) { if (n === 0) return { done: true }; return F(n - 1); }
            new F(DEPTH).done;
        ")
        .as_deref(),
        Ok("true")
    );
    assert_eq!(
        run("
            'use strict';
            function finish(init, n) { if (n) return finish(init, n - 1); init(); }
            function nothing() {}
            function primitive() { return 3; }
            async function reject() { throw 4; }
            class Base { constructor() { this.from = 'super'; } }
            class Late extends Base { constructor() { return finish(...[() => super(), DEPTH]); } }
            class Ready extends Base { constructor() { super(); return nothing(); } }
            class Missing extends Base { constructor() { return nothing(); } }
            class Primitive extends Base { constructor() { return primitive(); } }
            class Async extends Base { constructor() { return reject(); } }
            const log = [(new Late()).from, (new Ready()).from, new Async() instanceof Promise];
            for (const C of [Missing, Primitive]) {
                try { new C(); } catch (e) { log.push(e.name, e.message); }
            }
            log.join();
        ")
        .as_deref(),
        Ok(
            "super,super,true,ReferenceError,this is not initialized,TypeError,derived class constructor must return an object or undefined"
        )
    );
    assert_eq!(
        run("
            'use strict';
            var P = new Proxy(function () {}, { construct(t, args) { return args[0] ? Object(1) : primitive(); } });
            function primitive() { return 1; }
            var log = [typeof new P(true)];
            try { new P(false); } catch (e) { log.push(e.constructor.name); }
            log.join();
        ")
        .as_deref(),
        Ok("object,TypeError")
    );
}

/// Native and host functions in tail position run in the replaced frame's
/// place, and calls back into JavaScript from them still reuse frames.
#[test]
fn native_and_host_callees_run_in_tail_position() {
    assert_eq!(
        run("
            'use strict';
            function max(a, b) { return Math.max(a, b); }
            function str(n) { return String(n); }
            function map(n) { return [n].map(deep); }
            function deep(n) { return n === 0 ? 'deep' : deep(n - 1); }
            function bound(n) { return Math.min.bind(null, n)(1); }
            function apply(n) { return Math.max.apply(null, [n, 5]); }
            [max(3, 4), str(5), map(DEPTH)[0], bound(0), apply(9)].join();
        ")
        .as_deref(),
        Ok("4,5,deep,0,9")
    );
    let mut engine = small_stack();
    let realm = engine.default_realm();
    engine
        .runtime_mut()
        .with_scope(realm, |ctx| {
            let host = ctx.new_function("host", 1, |ctx, call| {
                let input = crate::api::display_value(ctx, call.args.get(0).unwrap())?;
                ctx.new_string(&format!("host:{input}"))
            })?;
            ctx.define_global("host", host)
        })
        .unwrap();
    assert_eq!(
        engine
            .eval_to_string(
                "'use strict'; function f(n) { return n === 0 ? host('done') : f(n - 1); } f(5000)",
                EvalOptions::default(),
            )
            .as_deref(),
        Ok("host:done")
    );
}

/// An error's stack loses the frames that tail calls replaced, and keeps
/// the frame of a call that throws before it can enter its callee.
#[test]
fn error_stacks_lose_replaced_frames() {
    let frames = |script: &str| {
        let mut engine = small_stack();
        let options = EvalOptions {
            filename: "tail.js".into(),
            ..Default::default()
        };
        match engine.eval(script, options) {
            Err(EngineError::Thrown(exception)) => exception
                .frames
                .iter()
                .map(|f| format!("{}:{}", f.function, f.line))
                .collect::<Vec<_>>()
                .join(" "),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        frames(
            "'use strict';\n\
             function thrower() { throw new Error('x'); }\n\
             function middle() { return thrower(); }\n\
             function outer() { const r = middle(); return r; }\n\
             outer();"
        ),
        "thrower:2 outer:4 :5"
    );
    assert_eq!(
        frames(
            "'use strict';\n\
             function middle() { return missing(); }\n\
             function outer() { const r = middle(); return r; }\n\
             var missing = 1;\n\
             outer();"
        ),
        "middle:2 outer:3 :5"
    );
    assert_eq!(
        frames(
            "'use strict';\n\
             class C {}\n\
             function middle() { return C(); }\n\
             middle();"
        ),
        "middle:3 :4"
    );
    assert_eq!(
        frames(
            "'use strict';\n\
             function primitive() { return 1; }\n\
             class Derived extends Object { constructor() { return primitive(); } }\n\
             function outer() { return new Derived(); }\n\
             outer();"
        ),
        "outer:4 :5"
    );
}

#[test]
fn forwarding_builtins_drop_their_frames_even_from_ordinary_code() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 1024 * 1024,
        stack_bytes: 64 * 1024,
    })
    .unwrap();
    let polls = crate::tests::Shared::new(0);
    engine.set_interrupt_handler(Some(Box::new({
        let polls = polls.clone();
        move || {
            polls.set(polls.get() + 1);
            polls.get() == 4096
        }
    })));
    let script = "
        const apply = Reflect.apply;
        const args = [apply, null];
        args.push(args);
        apply(apply, null, args);
    ";
    assert!(matches!(
        engine.eval(script, EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
    assert_eq!(polls.get(), 4096);
    assert_eq!(
        engine
            .eval_to_string("1 + 1", EvalOptions::default())
            .as_deref(),
        Ok("2")
    );
}

/// A tail-recursive loop that never ends still meets the interrupt, through
/// every form of call.
#[test]
fn endless_tail_recursion_is_interrupted() {
    for script in [
        "'use strict'; function spin(n) { return spin(n + 1); } spin(0)",
        "'use strict'; function spin(n) { return spin.call(null, n + 1); } spin(0)",
        "'use strict'; function spin(n) { return Reflect.apply(spin, null, [n + 1]); } spin(0)",
        "'use strict'; function spin(n) { return spin(...[n + 1]); } spin(0)",
        "'use strict'; var spin = n => n < 0 || spin(n + 1); spin(0)",
    ] {
        let mut engine = small_stack();
        let polls = crate::tests::Shared::new(0);
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                polls.set(polls.get() + 1);
                polls.get() == 3
            }
        })));
        assert!(
            matches!(
                engine.eval(script, EvalOptions::default()),
                Err(EngineError::Interrupted { .. })
            ),
            "{script}"
        );
        assert_eq!(polls.get(), 3, "{script}");
    }
}

/// Replaced frames give their stack back, so a long loop of tail calls fits
/// a small heap, and one that keeps what it allocates still meets the cap.
#[test]
fn tail_recursion_respects_the_heap_cap() {
    let limits = EngineLimits {
        heap_bytes: 4 * 1024 * 1024,
        stack_bytes: 16 * 1024,
    };
    let mut engine = JsEngine::new(limits).unwrap();
    assert_eq!(
        engine
            .eval_to_string(
                "'use strict'; function f(n, garbage) { return n === 0 ? 'done' : f(n - 1, [n]); } f(200000)",
                EvalOptions::default(),
            )
            .as_deref(),
        Ok("done")
    );
    let mut engine = JsEngine::new(limits).unwrap();
    let options = EvalOptions::default();
    assert!(matches!(engine.eval(
            "'use strict'; function grow(acc) { return grow([acc, new Array(64).fill(0)]); } grow(null)",
            options.clone(),
        ), Err(EngineError::OutOfMemory { .. })));
    let mut engine = JsEngine::new(limits).unwrap();
    assert_eq!(
        engine
            .eval_to_string(
                "'use strict'; function grow(acc) { return grow([acc, new Array(64).fill(0)]); }\n\
                 var message; try { grow(null); } catch (e) { message = e.message; } message",
                options,
            )
            .as_deref(),
        Ok("out of memory")
    );
}

/// A revoked proxy called in tail position throws in the realm of the
/// function that called it, whose frame is gone by then.
#[test]
fn entry_errors_belong_to_the_replaced_functions_realm() {
    assert_eq!(
        super::tests::run_with_other_realm(
            "
            var F = other.eval(`(function () {
                'use strict';
                var p = Proxy.revocable(function () {}, {});
                p.revoke();
                return p.proxy();
            })`);
            try { F(); 'no error'; } catch (e) { e instanceof other.TypeError; }
            "
        ),
        "true"
    );
}

/// An image that the compiler wrote before it marked calls in tail position
/// (at cd9e56c, from `fixtures/strict-calls.js`) still loads and runs. Its
/// strict spread call that `return` follows becomes a tail call.
#[test]
fn images_from_before_tail_calls_still_run() {
    let bytes = include_bytes!("fixtures/strict-calls-cd9e56c.qjsrbc");
    let image = sandbolt_bytecode::decode_image(bytes).unwrap();
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.execute_image(&image, None).unwrap();
    assert_eq!(
        engine
            .eval_to_string("result", EvalOptions::default())
            .as_deref(),
        Ok("count,spread,method,arrow")
    );
}

/// Compiles `text` and returns the image with the index of the function
/// whose code holds `opcode`.
fn image_with(
    text: &str,
    opcode: sandbolt_bytecode::Opcode,
) -> (sandbolt_bytecode::ProgramImage, usize) {
    let source = sandbolt_syntax::SourceText::from_utf8("image.js", text);
    let image =
        sandbolt_compiler::compile_source(&source, sandbolt_syntax::ParseOptions::default())
            .unwrap();
    let function = image
        .functions
        .iter()
        .position(|f| pcs(&f.code).any(|pc| f.code[pc] == opcode as u8))
        .unwrap();
    (image, function)
}

fn pcs(code: &[u8]) -> impl Iterator<Item = usize> + '_ {
    let mut pc = 0;
    std::iter::from_fn(move || {
        let at = pc;
        let opcode = sandbolt_bytecode::Opcode::from_u8(*code.get(at)?)?;
        pc += usize::from(opcode.info().size);
        Some(at)
    })
}

fn run_image(image: &sandbolt_bytecode::ProgramImage) -> Result<String, EngineError> {
    sandbolt_bytecode::verify_image(image).unwrap();
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.execute_image(image, None)?;
    engine.eval_to_string("result", EvalOptions::default())
}

/// A tail call that an image places where a handler of the frame would
/// catch its exception keeps the frame, so the handler runs: a `catch`
/// on the operand stack, or an entry of the image's handler table.
#[test]
fn tail_calls_under_a_handler_keep_the_frame() {
    use sandbolt_bytecode::{ExceptionHandler, Opcode};

    let (mut image, f) = image_with(
        "function g() { throw 'thrown'; }
         function f() { 'use strict'; try { return g(); } catch (e) { return 'caught ' + e; } }
         var result = f();",
        Opcode::Catch,
    );
    let code = &mut image.functions[f].code;
    let call = pcs(code)
        .find(|&pc| code[pc] == Opcode::CallMethod as u8)
        .unwrap();
    code[call] = Opcode::TailCallMethod as u8;
    assert_eq!(run_image(&image).as_deref(), Ok("caught thrown"));

    let (mut image, f) = image_with(
        "function g() { throw 'thrown'; }
         function f() { 'use strict'; return g(); }
         var result = f();",
        Opcode::TailCallMethod,
    );
    let function = &mut image.functions[f];
    let end = function.code.len() as u32;
    function.code.push(Opcode::Return as u8);
    function.exception_handlers.push(ExceptionHandler {
        start_pc: 0,
        end_pc: end,
        handler_pc: end,
        stack_depth: 0,
    });
    assert_eq!(run_image(&image).as_deref(), Ok("thrown"));
}
