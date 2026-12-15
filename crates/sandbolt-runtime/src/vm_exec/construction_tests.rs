//! Constructions whose fields a fixed-layout path could publish in one step,
//! warmed up and then changed in each way that must make it fall back. Every
//! build gives the same results, taken from a build without those paths.
//! Builds with them also check that warm constructions took them.

use crate::api::{EvalOptions, JsEngine};
use crate::{EngineError, EngineLimits};

/// `Class.create` as RayTrace has it, and its Vector and Color.
const CLASSES: &str = r#"
    var Class = { create: function () { return function () { this.initialize.apply(this, arguments); }; } };
    var V = Class.create();
    V.prototype = {
        x: 0, y: 0, z: 0,
        initialize: function (x, y, z) { this.x = (x ? x : 0); this.y = (y ? y : 0); this.z = (z ? z : 0); }
    };
    var C = Class.create();
    C.prototype = {
        red: 0, green: 0, blue: 0,
        initialize: function (r, g, b) {
            if (!r) r = 0.0; if (!g) g = 0.0; if (!b) b = 0.0;
            this.red = r; this.green = g; this.blue = b;
        }
    };
"#;

const WARM: usize = 50;

fn run(script: &str) -> String {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval_to_string(
            &format!("{CLASSES}\nvar WARM = {WARM};\n{script}"),
            EvalOptions::default(),
        )
        .unwrap()
}

/// Each case and what every build answers.
const CASES: &[(&str, &str, &str)] = &[
    (
        "pair",
        r#"
        function P(a, b) { this.a = a; this.b = b; }
        var p; for (var i = 0; i < WARM; i++) p = new P(i, i + 1);
        var q = new P(); var x = new P(1, 2, 3);
        [Object.keys(p).join(), p.a, p.b, Object.getPrototypeOf(p) === P.prototype,
         Object.keys(q).join(), q.a, q.b, x.a + x.b].join('|')
        "#,
        "a,b|49|50|true|a,b|||3",
    ),
    (
        "setter on Object.prototype after warm-up",
        r#"
        function P(a, b) { this.a = a; this.b = b; }
        for (var i = 0; i < WARM; i++) new P(i, i);
        var log = [];
        Object.defineProperty(Object.prototype, 'b',
            { set: function (v) { log.push(Object.keys(this).join() + '=' + v); }, configurable: true });
        var p = new P(1, 2);
        delete Object.prototype.b;
        var q = new P(3, 4);
        [log.join(';'), Object.keys(p).join(), p.hasOwnProperty('b'), Object.keys(q).join(), q.b].join('|')
        "#,
        "a=2|a|false|a,b|4",
    ),
    (
        "a throwing setter sees the first field and stops the third",
        r#"
        function T(a, b, c) { this.a = a; this.b = b; this.c = c; }
        for (var i = 0; i < WARM; i++) new T(i, i, i);
        var seen;
        Object.defineProperty(T.prototype, 'b',
            { set: function (v) { seen = Object.keys(this).join(); throw 9; }, configurable: true });
        var caught; try { new T(1, 2, 3); } catch (e) { caught = e; }
        [seen, caught].join('|')
        "#,
        "a|9",
    ),
    (
        "read-only inherited property",
        r#"
        function S(a) { this.a = a; this.b = a; }
        function St(a) { 'use strict'; this.a = a; this.b = a; }
        for (var i = 0; i < WARM; i++) { new S(i); new St(i); }
        Object.defineProperty(S.prototype, 'a', { value: 'ro', writable: false });
        Object.defineProperty(St.prototype, 'a', { value: 'ro', writable: false });
        var s = new S(5); var r = [s.a, s.hasOwnProperty('a'), Object.keys(s).join()];
        try { new St(5); r.push('no'); } catch (e) { r.push(e instanceof TypeError); }
        r.join('|')
        "#,
        "ro|false|b|true",
    ),
    (
        "a getter-only property blocks the add without being called",
        r#"
        function G(a) { this.a = a; this.b = a; }
        for (var i = 0; i < WARM; i++) new G(i);
        var calls = 0;
        Object.defineProperty(G.prototype, 'a',
            { get: function () { calls++; return 'g'; }, configurable: true });
        var g = new G(5);
        [g.hasOwnProperty('a'), calls, g.a, calls, Object.keys(g).join()].join('|')
        "#,
        "false|0|g|1|b",
    ),
    (
        "a proxy on the chain",
        r#"
        function X(a) { this.a = a; this.b = a; }
        for (var i = 0; i < WARM; i++) new X(i);
        var traps = [];
        Object.setPrototypeOf(X.prototype,
            new Proxy({}, { set: function (t, k, v, r) { traps.push(k); return true; } }));
        var x = new X(5);
        [traps.join(), Object.keys(x).join()].join('|')
        "#,
        "a,b|",
    ),
    (
        "inherited writable defaults are shadowed",
        r#"
        var v, c;
        for (var i = 0; i < WARM; i++) { v = new V(i, -0, NaN); c = new C('', i, null); }
        var w = new V(); var d = new C(1, 2, 3, 4);
        [Object.keys(v).join(), v.x, Object.is(v.y, 0), v.z, Object.keys(c).join(), c.red, c.green,
         c.blue, Object.keys(w).join(), w.x, d.red + d.green + d.blue, V.prototype.x,
         C.prototype.red, v instanceof V, c.constructor === Object].join('|')
        "#,
        "x,y,z|49|true|0|red,green,blue|0|49|0|x,y,z|0|6|0|0|true|true",
    ),
    (
        "falsy and truthy defaults",
        r#"
        var out = [];
        for (var i = 0; i < WARM; i++) new V(1, 2, 3);
        [undefined, null, false, 0, -0, NaN, '', 0n, 1n, 'x', {}, true, 2.5].forEach(function (a) {
            var v = new V(a, a, a); var c = new C(a, a, a);
            out.push(typeof v.x + ':' + String(v.x) + ':' + Object.is(v.x, -0) + ':' +
                     typeof c.red + ':' + String(c.red));
        });
        out.join(' ')
        "#,
        "number:0:false:number:0 number:0:false:number:0 number:0:false:number:0 \
         number:0:false:number:0 number:0:false:number:0 number:0:false:number:0 \
         number:0:false:number:0 number:0:false:number:0 bigint:1:false:bigint:1 \
         string:x:false:string:x object:[object Object]:false:object:[object Object] \
         boolean:true:false:boolean:true number:2.5:false:number:2.5",
    ),
    (
        "the forwarding wrapper's reads after warm-up",
        r#"
        for (var i = 0; i < WARM; i++) new V(i, i);
        var r = [];
        V.prototype.initialize.apply = function (t, a) { t.x = 99; };
        var a = new V(1, 2); r.push(Object.keys(a).join(), a.x);
        delete V.prototype.initialize.apply;
        var b = new V(3, 4); r.push(Object.keys(b).join(), b.x + b.y);
        var oldApply = Function.prototype.apply;
        Function.prototype.apply = function (t, args) { t.z = args.length; };
        var c = new V(5, 6); r.push(Object.keys(c).join(), c.z);
        Function.prototype.apply = oldApply;
        var gets = 0; var it = Array.prototype[Symbol.iterator];
        Object.defineProperty(Array.prototype, Symbol.iterator,
            { get: function () { gets++; return it; }, configurable: true });
        var d = new V(7, 8); r.push(gets, d.x + d.y);
        Object.defineProperty(Array.prototype, Symbol.iterator,
            { value: it, writable: true, configurable: true });
        var e = new V(1, 1); r.push(gets, Object.keys(e).join());
        V.prototype.initialize = function (x, y) { this.sum = x + y; };
        var f = new V(9, 10); r.push(Object.keys(f).join(), f.sum);
        r.join('|')
        "#,
        "x|99|x,y,z|7|z|2|1|15|1|x,y,z|sum|19",
    ),
    (
        "an iterator getter before the first construction",
        r#"
        var gets = 0; var it = Array.prototype[Symbol.iterator];
        Object.defineProperty(Array.prototype, Symbol.iterator,
            { get: function () { gets++; return it; }, configurable: true });
        var v; for (var i = 0; i < WARM; i++) v = new V(i, i, i);
        var before = gets;
        Object.defineProperty(Array.prototype, Symbol.iterator,
            { value: function () { return it.call(this); }, writable: true, configurable: true });
        for (var i = 0; i < WARM; i++) v = new V(i, 1, 2);
        [before, gets, Object.keys(v).join(), v.x + v.y + v.z].join('|')
        "#,
        "50|50|x,y,z|52",
    ),
    (
        "another new.target and a replaced prototype",
        r#"
        function P(a, b) { this.a = a; this.b = b; }
        function O() {}
        O.prototype.b = 'inh';
        for (var i = 0; i < WARM; i++) new P(i, i);
        var r = Reflect.construct(P, [1, 2], O);
        var res = [Object.getPrototypeOf(r) === O.prototype, Object.keys(r).join(), r.b];
        P.prototype = { set b(v) { res.push('setter ' + v); } };
        var p = new P(3, 4);
        res.push(Object.keys(p).join(), p instanceof P);
        P.prototype = 5;
        var q = new P(6, 7);
        res.push(Object.getPrototypeOf(q) === Object.prototype, Object.keys(q).join());
        res.join('|')
        "#,
        "true|a,b|2|setter 4|a|true|true|a,b",
    ),
    (
        "returns and repeated keys",
        r#"
        function R(a) { this.a = a; this.b = a; return { o: a }; }
        function Q(a) { this.a = a; this.b = a; return 7; }
        function D(a) { this.a = a; this.a = a + 1; this.b = a; }
        var r, q, d;
        for (var i = 0; i < WARM; i++) { r = new R(i); q = new Q(i); d = new D(i); }
        [Object.keys(r).join(), r.o, Object.keys(q).join(), q.a, Object.keys(d).join(), d.a,
         d.b].join('|')
        "#,
        "o|49|a,b|49|a,b|50|49",
    ),
    (
        "calls without new",
        r#"
        function P(a, b) { this.a = a; this.b = b; }
        for (var i = 0; i < WARM; i++) new P(i, i);
        P(5, 6);
        var g = [globalThis.a, globalThis.b];
        var o = Object.create(P.prototype); P.call(o, 7, 8);
        var f = Object.freeze(Object.create(P.prototype)); P.call(f, 9, 10);
        var n = Object.preventExtensions(Object.create(P.prototype)); P.call(n, 9, 10);
        g.concat([Object.keys(o).join(), o.a + o.b, Object.keys(f).join(),
                  Object.keys(n).join()]).join('|')
        "#,
        "5|6|a,b|15||",
    ),
    (
        "this seen before the stores",
        r#"
        var seen = [], set = [];
        function E(a) { seen.push(Object.keys(this).length); this.a = a; this.b = seen.length; }
        function F(a) { this.a = a; this.b = g(this); this.c = 1; }
        function g(t) { return Object.keys(t).join(); }
        function H(a) { Object.defineProperty(this, 'b', { set: function (v) { set.push(v); } });
                        this.a = a; this.b = a; }
        var e, f, h;
        for (var i = 0; i < WARM; i++) { e = new E(i); f = new F(i); h = new H(i); }
        [seen[WARM - 1], Object.keys(e).join(), e.b, f.b, Object.keys(f).join(),
         Object.keys(h).join(), set.length, set[WARM - 1]].join('|')
        "#,
        "0|a,b|50|a|a,b,c|a|50|49",
    ),
    (
        "class constructors and new.target",
        r#"
        class K { constructor(a, b) { this.a = a; this.b = b; } }
        class L extends K { constructor(a) { super(a, a); this.c = a; } }
        function N(a) { this.a = a; this.t = new.target === N; }
        var k, l, n;
        for (var i = 0; i < WARM; i++) { k = new K(i, i); l = new L(i); n = new N(i); }
        [Object.keys(k).join(), k.a, Object.keys(l).join(), n.t, Object.keys(n).join()].join('|')
        "#,
        "a,b|49|a,b,c|true|a,t",
    ),
    (
        "a nested new after warm-up",
        r#"
        var NS = { C: C };
        var I = Class.create();
        I.prototype = { color: null, initialize: function () { this.color = new NS.C(0, 0, 4); } };
        var r = [], x;
        for (var i = 0; i < WARM; i++) x = new I();
        r.push(Object.keys(x).join(), x.color.blue, x.color instanceof C);
        NS.C = V; x = new I(); r.push(Object.keys(x.color).join());
        var gets = 0;
        Object.defineProperty(NS, 'C', { get: function () { gets++; return C; }, configurable: true });
        x = new I(); r.push(gets, x.color.blue);
        Object.defineProperty(NS, 'C', { value: C, writable: true, configurable: true });
        for (var i = 0; i < WARM; i++) x = new I();
        var oldNS = NS; NS = { C: function () { this.k = 1; } }; x = new I();
        r.push(Object.keys(x.color).join());
        NS = oldNS;
        for (var i = 0; i < WARM; i++) x = new I();
        Object.defineProperty(C.prototype, 'blue',
            { set: function (v) { r.push('set ' + v); }, configurable: true });
        x = new I(); r.push(Object.keys(x.color).join());
        delete C.prototype.blue;
        I.prototype.color = 5; x = new I(); r.push(Object.keys(x).join(), x.color.blue);
        Object.defineProperty(I.prototype, 'color', { value: 6, writable: false });
        x = new I(); r.push(Object.keys(x).join(), x.color);
        r.join('|')
        "#,
        "color|4|true|x,y,z|1|4|k|set 4|red,green|color|4||6",
    ),
    (
        "many objects through collections",
        r#"
        function P(a, b) { this.a = a; this.b = b; }
        var keep = [], sum = 0;
        for (var i = 0; i < 200000; i++) {
            var p = new P(i, i); var v = new V(i, 1, 2); var c = new C(i, 0, 3);
            if (i % 1000 === 0) keep.push(p, v, c);
            sum += p.b + v.z + c.blue;
        }
        [sum, keep.length, Object.keys(keep[3]).join(), keep[keep.length - 1].blue].join('|')
        "#,
        "20000900000|600|a,b|3",
    ),
];

#[test]
fn constructions_agree_with_their_stores() {
    let mut failed = Vec::new();
    for &(name, script, expected) in CASES {
        let expected: String = expected.split_whitespace().collect::<Vec<_>>().join(" ");
        let actual = run(script);
        if actual != expected {
            failed.push(format!("{name}: {actual}, expected {expected}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
fn a_stop_request_ends_a_construction_loop() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            &format!(
                "{CLASSES}\nfunction P(a, b) {{ this.a = a; this.b = b; }}\n\
                 var made = 0;\nfunction spin() {{ for (;;) {{ new P(1, 2); new V(1, 2, 3); made++; }} }}"
            ),
            EvalOptions::default(),
        )
        .unwrap();
    let stop = engine.interrupt_handle();
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        if polls == 64 {
            stop.interrupt();
        }
        false
    })));
    assert!(matches!(
        engine.eval("spin();", EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
    engine.clear_interrupt();
    engine.set_interrupt_handler(None);
    let made: u32 = engine
        .eval_to_string("made", EvalOptions::default())
        .unwrap()
        .parse()
        .unwrap();
    assert!(made > 0);
}

/// Warm constructions of a pair, of RayTrace's Vector and Color, and of an
/// IntersectionInfo whose field is a new Color, and the counts of each
/// fixed-layout path they took.
#[cfg(all(
    any(feature = "inherited-adds", feature = "ctor-templates"),
    not(feature = "gc_stress")
))]
fn warm_hits() -> [usize; 3] {
    use super::fixed_ctor::{CONTROL_HITS, NESTED_HITS, TEMPLATE_HITS};
    let counters = [&CONTROL_HITS, &TEMPLATE_HITS, &NESTED_HITS];
    for counter in counters {
        counter.set(0);
    }
    let result = run(r#"
        function P(a, b) { this.a = a; this.b = b; }
        var NS = { C: C };
        var I = Class.create();
        I.prototype = { color: null, initialize: function () { this.color = new NS.C(0, 0, 4); } };
        var s = 0;
        for (var i = 0; i < 100; i++) {
            s += new P(i, 1).b + new V(i, 1, 2).z + new C(i, 0, 3).blue + new I().color.blue;
        }
        s
    "#);
    assert_eq!(result, "1000");
    counters.map(|counter| counter.get())
}

// The templates take these adds first when they're built too. Collecting
// after every few allocations can drop the learned final shapes, so the
// stress build doesn't count hits.
#[cfg(all(
    feature = "inherited-adds",
    not(feature = "ctor-templates"),
    not(feature = "gc_stress")
))]
#[test]
fn the_control_caches_adds_across_inherited_and_absent_keys() {
    // The pair's adds past Object.prototype on every warm round, and a fill
    // for each of the adds that shadow an inherited default.
    assert!(warm_hits()[0] >= 2 * 95 + 6);
}

#[cfg(all(feature = "ctor-templates", not(feature = "gc_stress")))]
#[test]
fn warm_new_sites_build_objects_without_entering_constructors() {
    let [_, templates, nested] = warm_hits();
    assert!(templates >= 4 * 95, "{templates}");
    assert!(nested >= 95, "{nested}");
}

/// A delete gives a prototype a new immutable shape, which the templates
/// that check the prototype chain can fill for again.
#[cfg(all(feature = "ctor-templates", not(feature = "gc_stress")))]
#[test]
fn templates_fill_again_after_a_delete_from_a_prototype() {
    use super::fixed_ctor::TEMPLATE_HITS;
    TEMPLATE_HITS.set(0);
    let result = run(r#"
        function P(a, b) { this.a = a; this.b = b; }
        function S(w) { this.w = w; }
        for (var m = 0; m < 12; m++) S.prototype['m' + m] = function () { return this.w; };
        function round() {
            var s = 0;
            for (var i = 0; i < 100; i++) s += new P(i, 1).b + new S(1).w;
            return s;
        }
        var s = round();
        Object.prototype.polyfill = 1;
        delete Object.prototype.polyfill;
        delete S.prototype.m3;
        s + round()
    "#);
    assert_eq!(result, "400");
    let hits = TEMPLATE_HITS.get();
    assert!(hits >= 2 * 2 * 95, "{hits}");
}

/// Vary the padding in the recursion to move the stack limit across each
/// check. Construction must overflow at the same point as the original
/// frames for any amount of remaining space.
///
/// The prototypes have null prototypes so main's add cache also handles the
/// stores. A generic store roots its operands and can overflow where a
/// cached store (including main's) wouldn't.
#[cfg(feature = "ctor-templates")]
#[test]
fn constructions_overflow_where_their_frames_would() {
    use super::fixed_ctor::{COLD_HITS, SKIP_TEMPLATES, TEMPLATE_HITS};

    let script = r#"
        var P = function (a, b) { this.a = a; this.b = b; };
        P.prototype = Object.create(null);
        var W = Class.create();
        W.prototype = Object.create(null);
        W.prototype.initialize = function (x, y, z) { this.x = (x ? x : 0); this.y = (y ? y : 0); this.z = (z ? z : 0); };
        var Q = function (a, b) { this.a = a; this.b = b; };
        Q.prototype = Object.create(null);
        var NS = { Q: Q };
        var I = Class.create();
        I.prototype = Object.create(null);
        I.prototype.initialize = function () { this.q = new NS.Q(1, 2); };
        for (var i = 0; i < WARM; i++) { new W(i, i, i); new P(i, i); new I(); }
        var out = [];
        for (var pad = 0; pad < 16; pad++) {
            var locals = ['n'];
            for (var k = 0; k < pad; k++) locals.push('p' + k);
            var state = { depth: 0, where: '' };
            var deepV = Function('W', 'state', 'self', 'n', 'state.depth = n; try { new W(n, n, n); } catch (e) { if (!state.where) state.where = "new"; throw e; } self(W, state, self, n + 1' + ', 0'.repeat(pad) + ');');
            var deepP = Function('P', 'state', 'self', 'n', 'state.depth = n; try { new P(n, n); } catch (e) { if (!state.where) state.where = "new"; throw e; } self(P, state, self, n + 1' + ', 0'.repeat(pad) + ');');
            try { deepV(W, state, deepV, 0); } catch (e) { }
            var v = state.depth + state.where;
            state = { depth: 0, where: '' };
            try { deepP(P, state, deepP, 0); } catch (e) { }
            var p = state.depth + state.where;
            state = { depth: 0, where: '' };
            var deepI = Function('I', 'state', 'self', 'n', 'state.depth = n; try { new I(); } catch (e) { if (!state.where) state.where = "new"; throw e; } self(I, state, self, n + 1' + ', 0'.repeat(pad) + ');');
            try { deepI(I, state, deepI, 0); } catch (e) { }
            out.push(v + '/' + p + '/' + state.depth + state.where);
        }
        out.join(' ')
    "#;
    TEMPLATE_HITS.set(0);
    COLD_HITS.set(0);
    SKIP_TEMPLATES.set(true);
    let expected = run(script);
    SKIP_TEMPLATES.set(false);
    assert_eq!(TEMPLATE_HITS.get() + COLD_HITS.get(), 0);
    let actual = run(script);
    #[cfg(not(feature = "gc_stress"))]
    assert!(TEMPLATE_HITS.get() + COLD_HITS.get() > 0);
    assert_eq!(actual, expected);
}

/// Ticks reach the interrupt handler's polls exactly as the frames a
/// template skips would have counted them. Each collection adds a poll of
/// its own.
#[test]
fn constructions_count_their_ticks_while_interrupts_are_on() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    #[cfg(feature = "ctor-templates")]
    super::fixed_ctor::TEMPLATE_HITS.set(0);
    let polls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = polls.clone();
    engine.set_interrupt_handler(Some(Box::new(move || {
        seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        false
    })));
    let before = engine.runtime().heap().collection_count();
    let result = engine
        .eval_to_string(
            &format!(
                "{CLASSES}\nfunction P(a, b) {{ this.a = a; this.b = b; }}\n\
                 var NS = {{ P: P }};\n\
                 function Q() {{ this.p = new NS.P(1, 2); }}\n\
                 var s = 0;\n\
                 for (var i = 0; i < 300000; i++) {{ s += new P(i, 1).b + new Q().p.b + new V(1, 2, 3).z; }}\n\
                 s"
            ),
            EvalOptions::default(),
        )
        .unwrap();
    engine.set_interrupt_handler(None);
    assert_eq!(result, "1800000");
    let collections = engine.runtime().heap().collection_count() - before;
    let polls = polls.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(polls - collections as u32, POLLS);
    #[cfg(all(feature = "ctor-templates", not(feature = "gc_stress")))]
    assert!(super::fixed_ctor::TEMPLATE_HITS.get() > 500_000);
}

/// The polls the test above makes at ticks, as main's frames count them,
/// with a tick for each argument `apply` reads from `arguments`.
const POLLS: u32 = 302_702;

/// Constructions that need a collection first build their objects after it.
#[test]
fn constructions_build_after_a_collection() {
    #[cfg(feature = "ctor-templates")]
    super::fixed_ctor::COLD_HITS.set(0);
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 8 << 20,
        ..EngineLimits::default()
    })
    .unwrap();
    let result = engine
        .eval_to_string(
            &format!(
                "{CLASSES}\nfunction P(a, b) {{ this.a = a; this.b = b; }}\n\
                 var NS = {{ C: C }};\n\
                 var I = Class.create();\n\
                 I.prototype = {{ color: null, initialize: function () {{ this.color = new NS.C(0, 0, 4); }} }};\n\
                 var keep = [], s = 0;\n\
                 for (var i = 0; i < 200000; i++) {{\n\
                   var p = new P(i, 1), v = new V(i, 1, 2), x = new I();\n\
                   if (i % 4096 === 0) keep.push(p, v, x);\n\
                   s += p.b + v.z + x.color.blue;\n\
                 }}\n\
                 [s, keep.length, Object.keys(keep[keep.length - 1].color).join()].join('|')"
            ),
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(result, "1400000|147|red,green,blue");
    #[cfg(all(feature = "ctor-templates", not(feature = "gc_stress")))]
    assert!(super::fixed_ctor::COLD_HITS.get() > 0);
}

/// A `super(...)` call constructs its parent with the child's new.target.
#[test]
fn super_calls_construct_their_parent_in_frames() {
    #[cfg(feature = "ctor-templates")]
    super::fixed_ctor::FILLS.set(0);
    let result = run(r#"
        function Base(a, b) { this.a = a; this.b = b; }
        class Sub extends Base { constructor(a, b) { super(a, b); } }
        for (var i = 0; i < WARM; i++) new Base(i, 1);
        var s = 0, x;
        for (var i = 0; i < 200; i++) { x = new Sub(i, 1); s += x.b; }
        [s, Object.getPrototypeOf(x) === Sub.prototype, Object.keys(x).join()].join('|')
    "#);
    assert_eq!(result, "200|true|a,b");
    // The base's own site fills, but no site refills for each super call.
    #[cfg(all(feature = "ctor-templates", not(feature = "gc_stress")))]
    assert!(super::fixed_ctor::FILLS.get() < 20);
}

/// An armed failpoint must fail the allocation for the object just as it
/// would without templates. Filling a template allocates nothing while the
/// failpoint is armed.
#[test]
fn an_armed_failpoint_reaches_the_construction() {
    use crate::ops::{call::call, property::get_property};
    use crate::value::Value;
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval(
            "function P(a, b) { this.a = a; this.b = b; }\n\
             new P(1, 2); new P(1, 2);\n\
             var cold = false;\n\
             function make() { if (cold) new P(3, 4); return [1, 2, 3, 4]; }\n\
             make(); cold = true;",
            EvalOptions::default(),
        )
        .unwrap();
    let runtime = engine.runtime_mut();
    let realm = runtime.default_realm();
    runtime.with_scope(realm, |ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
        let key = ctx.intern_str("make").unwrap();
        let make = get_property(ctx, global, key).unwrap();
        let make = ctx.root(make).unwrap();
        let this = ctx.root(Value::UNDEFINED).unwrap();
        let args = ctx.args(&[]).unwrap();
        ctx.heap().ledger.fail_after(Some(0));
        let result = call(ctx, make, this, args);
        assert!(result.is_err());
        assert!(!ctx.heap().ledger.failpoint_armed());
    });
}
