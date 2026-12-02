//! Each kind of store the collector traces through reaches the write barrier.
//!
//! A test runs its setup, records the barrier's calls while one more script runs, and checks that
//! the cell that now holds the stored reference was among them. The cell is looked up after the
//! store, so a store that replaces a cell (a new shape, a new accessor) checks the new one. The
//! barrier tells a new cell's first contents from a later store, and each check names the one it
//! expects. A cell the script makes and then writes into needs both, since its insertion alone
//! would hide a later store that skipped the barrier.

use crate::EngineLimits;
use crate::api::{EvalOptions, JsEngine, ModuleLoader, ModuleRequest, ResolvedModule};
use crate::arena::barrier_log::{Writes, recording};
use crate::arena::{ArenaItem, Store};
use crate::atom::PropKey;
use crate::heap::{Heap, PersistentRoot};
use crate::object::{Accessor, JsObject, ObjectData};
use crate::ops::property::get_property;
use crate::realm::Realm;
use crate::shape::Shape;
use crate::string::JsString;
use crate::symbol::SymbolData;
use crate::value::*;
use crate::vm::{BytecodeFunc, CoroutineState, ModuleRecord, VarRef};

struct Probe(JsEngine);

impl Probe {
    fn new(setup: &str) -> Self {
        let mut probe = Self(JsEngine::new(EngineLimits::default()).unwrap());
        probe.eval(setup, false);
        probe
    }

    fn eval(&mut self, source: &str, module: bool) {
        let options = EvalOptions {
            module,
            ..EvalOptions::default()
        };
        if let Err(error) = self.0.eval(source, options) {
            panic!("{source:?} threw {error:?}");
        }
    }

    /// The barrier's calls while `source` runs, its promise jobs included.
    fn run(&mut self, source: &str) -> Writes {
        self.run_as(source, false)
    }

    fn run_as(&mut self, source: &str, module: bool) -> Writes {
        recording(|| {
            self.eval(source, module);
            self.0.run_jobs().unwrap();
        })
        .1
    }

    fn heap(&self) -> &Heap {
        self.0.runtime().heap()
    }

    fn global(&mut self, name: &str) -> Value {
        let realm = self.0.default_realm();
        self.0.runtime_mut().with_scope(realm, |ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
            let key = ctx.intern_str(name).unwrap();
            get_property(ctx, global, key).unwrap()
        })
    }

    fn object(&mut self, name: &str) -> ObjId {
        let value = self.global(name);
        value
            .as_object()
            .unwrap_or_else(|| panic!("{name} is {value:?}"))
    }

    fn data(&mut self, name: &str) -> &ObjectData {
        let id = self.object(name);
        &self.heap().object(id).data
    }

    fn key(&mut self, name: &str) -> PropKey {
        let realm = self.0.default_realm();
        self.0
            .runtime_mut()
            .with_scope(realm, |ctx| ctx.intern_str(name).unwrap())
    }

    /// The value in `object`'s own slot for `name`, before any getter runs.
    fn raw_slot(&mut self, object: &str, name: &str) -> Value {
        let id = self.object(object);
        let key = self.key(name);
        let object = self.heap().object(id);
        let (slot, _) = self.heap().shape(object.shape).find(key).unwrap();
        object.props()[slot]
    }

    /// The var ref of a closure's first captured variable.
    fn captured(&mut self, function: &str) -> VarRefId {
        let ObjectData::BytecodeFunction(data) = self.data(function) else {
            panic!("{function} is no bytecode function")
        };
        let ValueKind::VarRef(id) = data.closure[0].decode() else {
            panic!("{function} captures no var ref")
        };
        id
    }

    fn coroutine(&mut self, name: &str) -> CoroId {
        match self.data(name) {
            ObjectData::Generator(data) => data.state.unwrap(),
            ObjectData::AsyncGenerator(data) => data.state.unwrap(),
            _ => panic!("{name} is no generator"),
        }
    }
}

/// The cell existed before the script, which writes into it.
const WRITTEN: &[Store] = &[Store::Update];
/// The script makes the cell with the reference among its first contents.
const MADE: &[Store] = &[Store::Initial];
/// The script makes the cell, then writes into it.
const MADE_AND_WRITTEN: &[Store] = &[Store::Initial, Store::Update];

fn saw<T: ArenaItem>(writes: &Writes, expected: &[Store], id: T::Id, script: &str) {
    for &store in expected {
        assert!(
            writes.saw::<T>(store, id),
            "{script:?} made no {store:?} store into {} {id:?} through the barrier",
            std::any::type_name::<T>()
        );
    }
}

/// Stores whose reference lands in a global object's own cell: property slots, array elements
/// and built-in payloads. Each runs once at the top level and again in a warm loop, where the
/// fast program, its inline caches and its inline natives take the store.
#[test]
fn stores_into_objects_reach_the_barrier() {
    let cases = [
        // Property slots, added, overwritten, defined, by name and through private names.
        ("o = {}", "o.added = {}", "o", WRITTEN),
        ("o = {a: 1}", "o.a = {}", "o", WRITTEN),
        ("o = {a: 1}", "o['a' + ''] = {}", "o", WRITTEN),
        (
            "o = {}",
            "Object.defineProperty(o, 'd', {value: {}, configurable: true})",
            "o",
            WRITTEN,
        ),
        ("o = {}", "Object.assign(o, {x: {}, y: {}})", "o", WRITTEN),
        ("o = {}", "o[Symbol.iterator] = {}", "o", WRITTEN),
        ("o = {}", "o[Symbol('local')] = {}", "o", WRITTEN),
        (
            "class C { #p = 0; set(v) { this.#p = v } } c = new C()",
            "c.set({})",
            "c",
            WRITTEN,
        ),
        (
            "class D { constructor(o) { return o } } class E extends D { #q = {}; } \
             os = [{}, {}, {}, {}]; i = 0",
            "last = os[i++]; new E(last)",
            "last",
            WRITTEN,
        ),
        // A dictionary-mode object, after enough deletions.
        (
            "o = {}; for (let i = 0; i < 40; i++) o['k' + i] = i; \
             for (let i = 0; i < 30; i++) delete o['k' + i]",
            "o.k35 = {}; o.fresh = {}",
            "o",
            WRITTEN,
        ),
        // Global variables live in the global object's slots.
        ("var g = 0", "g = {}", "globalThis", WRITTEN),
        ("", "globalThis.newGlobal = {}", "globalThis", WRITTEN),
        // Dense array elements, written, appended, filled and moved.
        ("a = [1, 2, 3]", "a[1] = {}", "a", WRITTEN),
        ("a = [1, 2, 3]", "a[a.length] = {}", "a", WRITTEN),
        ("a = [1, 2, 3]", "a.push({})", "a", WRITTEN),
        ("a = [1, 2, 3]", "a.unshift({})", "a", WRITTEN),
        ("a = [1, 2, 3]", "a.splice(1, 1, {}, {})", "a", WRITTEN),
        ("a = [1, 2, 3]", "a.fill({})", "a", WRITTEN),
        ("a = [3, 1, {}]", "a.sort()", "a", WRITTEN),
        ("a = [1, 2, {}]", "a.reverse()", "a", WRITTEN),
        ("a = [1, 2, {}]", "a.copyWithin(0, 2)", "a", WRITTEN),
        ("a = [1, 2, 3]", "a.length = 1", "a", WRITTEN),
        // Sparse elements are properties of their own.
        ("a = []", "a[100000] = {}", "a", WRITTEN),
        ("a = []; a[100000] = 1", "a[50000] = {}", "a", WRITTEN),
        (
            "a = [1, 2, 3]",
            "Object.defineProperty(a, 1, {value: {}, writable: false, configurable: true})",
            "a",
            WRITTEN,
        ),
        ("a = new Array(10)", "a[3] = {}", "a", WRITTEN),
        // Arguments objects.
        (
            "function f() { args = arguments; arguments[0] = {} }",
            "f(1)",
            "args",
            MADE_AND_WRITTEN,
        ),
        (
            "function f(x) { args = arguments; x = {} }",
            "f(1)",
            "args",
            MADE_AND_WRITTEN,
        ),
        // Collections.
        ("m = new Map()", "m.set({}, {})", "m", WRITTEN),
        (
            "k = {}; m = new Map([[k, 1]])",
            "m.set(k, {})",
            "m",
            WRITTEN,
        ),
        ("s = new Set()", "s.add({})", "s", WRITTEN),
        (
            "m = new Map([[1, 1]])",
            "m.delete(1); m.set(2, {})",
            "m",
            WRITTEN,
        ),
        // Weak collections and FinalizationRegistry cells.
        ("k = {}; wm = new WeakMap()", "wm.set(k, {})", "wm", WRITTEN),
        (
            "k = {}; wm = new WeakMap([[k, 1]])",
            "wm.set(k, {})",
            "wm",
            WRITTEN,
        ),
        ("k = {}; ws = new WeakSet()", "ws.add(k)", "ws", WRITTEN),
        ("k = {}", "wr = new WeakRef(k)", "wr", MADE),
        (
            "k = {}; fr = new FinalizationRegistry(() => {})",
            "fr.register(k, {}, k)",
            "fr",
            WRITTEN,
        ),
        // Promises, their results and their reactions.
        (
            "p = new Promise(r => { settle = r })",
            "p.then(() => {})",
            "p",
            WRITTEN,
        ),
        (
            "p = new Promise((_, r) => { settle = r })",
            "p.catch(() => {})",
            "p",
            WRITTEN,
        ),
        (
            "p = new Promise(r => { settle = r })",
            "settle({})",
            "p",
            WRITTEN,
        ),
        ("", "p = Promise.resolve({})", "p", MADE_AND_WRITTEN),
        (
            "q = new Promise(() => {})",
            "p = Promise.all([q, {}])",
            "p",
            MADE,
        ),
        (
            "q = new Promise(() => {})",
            "Promise.all([q, {}])",
            "q",
            WRITTEN,
        ),
        (
            "",
            "p = (async () => { await null; return {} })()",
            "p",
            MADE_AND_WRITTEN,
        ),
        // Bound functions and proxies.
        (
            "function f() {}",
            "b = f.bind({}, {})",
            "b",
            MADE_AND_WRITTEN,
        ),
        ("", "px = new Proxy({}, {})", "px", MADE),
        (
            "r = Proxy.revocable({}, {}); px = r.proxy",
            "r.revoke()",
            "px",
            WRITTEN,
        ),
        // Buffers and views.
        (
            "buf = new ArrayBuffer(8)",
            "ta = new Uint8Array(buf)",
            "ta",
            MADE,
        ),
        (
            "buf = new ArrayBuffer(8)",
            "dv = new DataView(buf)",
            "dv",
            MADE,
        ),
        ("", "ta = new Float64Array([1, 2])", "ta", MADE),
        // Iterators and their helpers.
        ("a = [1, 2]", "it = a[Symbol.iterator]()", "it", MADE),
        ("a = [1, 2]", "it = a.values().map(x => ({x}))", "it", MADE),
        (
            "it = [1, 2].values().flatMap(x => [{}, {}])",
            "it.next()",
            "it",
            WRITTEN,
        ),
        (
            "it = Iterator.concat([{}], [{}])",
            "it.next()",
            "it",
            WRITTEN,
        ),
        ("m = new Map([[1, {}]])", "it = m.entries()", "it", MADE),
        ("", "it = 'ab'[Symbol.iterator]()", "it", MADE),
        ("", "it = 'aa'.matchAll(/a/g)", "it", MADE),
        // Disposable stacks, including a move into a new stack.
        (
            "ds = new DisposableStack()",
            "ds.defer(() => {})",
            "ds",
            WRITTEN,
        ),
        (
            "ds = new DisposableStack()",
            "ds.use({[Symbol.dispose]() {}})",
            "ds",
            WRITTEN,
        ),
        (
            "ads = new AsyncDisposableStack()",
            "ads.defer(async () => {})",
            "ads",
            WRITTEN,
        ),
        // Errors, their messages and their captured stacks.
        ("", "e = new Error('m')", "e", MADE_AND_WRITTEN),
        ("e = {}", "Error.captureStackTrace(e)", "e", WRITTEN),
        (
            "e = new TypeError('m')",
            "Error.captureStackTrace(e)",
            "e",
            WRITTEN,
        ),
        // Wrappers, regexps and dates.
        ("", "w = Object('text')", "w", MADE),
        ("", "w = Object(Symbol('w'))", "w", MADE),
        ("re = /a/g", "re.lastIndex = {}", "re", WRITTEN),
        (
            "",
            "re = new RegExp('a' + 'b', 'g')",
            "re",
            MADE_AND_WRITTEN,
        ),
        // Functions, their home objects and their properties.
        ("", "f = function () {}", "f", MADE_AND_WRITTEN),
        ("function f() {}", "f.prop = {}", "f", WRITTEN),
        ("", "o = { m() { return super.x } }", "o", MADE_AND_WRITTEN),
        // Built-ins made on first use replace what held their place: a method in its
        // prototype's slot, and a family's object in the global's slot.
        ("proto = Array.prototype", "proto.flatMap", "proto", WRITTEN),
        ("", "Math", "globalThis", WRITTEN),
    ];
    for (setup, store, target, expected) in cases {
        let mut probe = Probe::new(setup);
        let writes = probe.run(store);
        let id = probe.object(target);
        saw::<JsObject>(&writes, expected, id, store);

        let mut probe = Probe::new(setup);
        let warm = format!("function warm() {{ {store} }} for (let i = 0; i < 4; i++) warm()");
        let writes = probe.run(&warm);
        let id = probe.object(target);
        saw::<JsObject>(&writes, expected, id, &warm);
    }
}

#[test]
fn disposable_stack_move_writes_both_stacks() {
    let mut probe = Probe::new("ds = new DisposableStack(); ds.use({[Symbol.dispose]() {}})");
    let from = probe.object("ds");
    let writes = probe.run("moved = ds.move()");
    let to = probe.object("moved");
    let ObjectData::DisposableStack(stack) = &probe.heap().object(to).data else {
        panic!("moved is no DisposableStack")
    };
    assert_eq!(stack.resources.len(), 1);
    saw::<JsObject>(&writes, WRITTEN, from, "ds.move()");
    // The new stack is made empty, and the resources move into it afterwards.
    saw::<JsObject>(&writes, MADE_AND_WRITTEN, to, "ds.move()");
}

#[test]
fn reads_leave_the_barrier_alone() {
    // The log tells stores from reads, so the tests above aren't passing by accident.
    let mut probe = Probe::new(
        "o = {a: {}}; a = [{}]; m = new Map([[1, {}]]); k = {}; wm = new WeakMap([[k, {}]]); \
         function mk() { let x = {}; return () => x } read = mk(); \
         function rd() { return o.a && a[0] && m.get(1) && wm.get(k) && read() }",
    );
    let writes = probe.run(
        "for (let i = 0; i < 4; i++) { o.a; a[0]; a.length; m.get(1); m.has(1); wm.get(k); read(); rd() }",
    );
    for name in ["o", "a", "m", "wm"] {
        let id = probe.object(name);
        assert!(
            !writes.saw::<JsObject>(Store::Update, id),
            "reading {name} wrote it"
        );
    }
    let captured = probe.captured("read");
    assert!(
        !writes.saw::<VarRef>(Store::Update, captured),
        "reading x wrote it"
    );
}

#[test]
fn roots_stay_outside_the_barrier() {
    // Every collection scans roots whole, so only the object a root holds is a heap cell.
    let mut probe = Probe::new("o = {}");
    let held = probe.global("o");
    let realm = probe.0.default_realm();
    let (root, writes) = recording(|| {
        probe.0.runtime_mut().with_scope(realm, |ctx| {
            let handle = ctx.root(held).unwrap();
            ctx.persist(handle).unwrap()
        })
    });
    for store in [Store::Initial, Store::Update] {
        assert_eq!(writes.count::<PersistentRoot>(store), 0);
        assert_eq!(writes.count::<JsObject>(store), 0);
    }
    assert_eq!(probe.0.runtime_mut().release_persistent(root), Some(held));
}

#[test]
fn closed_over_variables_reach_the_barrier() {
    let mut probe = Probe::new("function mk() { let x = 0; return v => { x = v } } set = mk()");
    let writes = probe.run("set({})");
    let cell = probe.captured("set");
    saw::<VarRef>(&writes, WRITTEN, cell, "x = v");
    let writes = probe.run("for (let i = 0; i < 4; i++) set({})");
    saw::<VarRef>(&writes, WRITTEN, cell, "x = v in a loop");

    // A variable of a suspended generator lives in its coroutine.
    let mut probe = Probe::new(
        "function* g() { let x = 0; globalThis.set = v => { x = v }; yield; yield x } \
         it = g(); it.next()",
    );
    let writes = probe.run("set({})");
    let coroutine = probe.coroutine("it");
    saw::<CoroutineState>(
        &writes,
        WRITTEN,
        coroutine,
        "x = v in a suspended generator",
    );

    // A closure made in a loop body captures a fresh variable each iteration.
    let mut probe =
        Probe::new("fs = []; for (let i = 0; i < 2; i++) fs.push(v => { i = v }); set = fs[1]");
    let writes = probe.run("set({})");
    let cell = probe.captured("set");
    saw::<VarRef>(&writes, WRITTEN, cell, "i = v");
}

#[test]
fn accessors_reach_the_barrier() {
    let mut probe = Probe::new("o = {}");
    let writes = probe.run("Object.defineProperty(o, 'g', {get() {}, configurable: true})");
    let ValueKind::Accessor(getter) = probe.raw_slot("o", "g").decode() else {
        panic!("o.g is no accessor")
    };
    saw::<Accessor>(&writes, MADE, getter, "defineProperty get");
    let writes = probe.run("Object.defineProperty(o, 'g', {set(v) {}})");
    let ValueKind::Accessor(both) = probe.raw_slot("o", "g").decode() else {
        panic!("o.g is no accessor")
    };
    saw::<Accessor>(&writes, MADE, both, "defineProperty set");

    let mut probe = Probe::new("o = { get g() { return 1 }, set g(v) {} }");
    let writes = probe.run("Object.defineProperty(o, 'g', {get() { return 2 }})");
    let ValueKind::Accessor(cell) = probe.raw_slot("o", "g").decode() else {
        panic!("o.g is no accessor")
    };
    saw::<Accessor>(&writes, MADE, cell, "redefining a getter");

    // A built-in getter is made on first use and written into its accessor.
    let mut probe = Probe::new("proto = Map.prototype");
    let writes = probe.run("Object.getOwnPropertyDescriptor(proto, 'size').get");
    let ValueKind::Accessor(cell) = probe.raw_slot("proto", "size").decode() else {
        panic!("Map.prototype.size is no accessor")
    };
    saw::<Accessor>(&writes, WRITTEN, cell, "the size getter made on first use");
}

#[test]
fn prototypes_reach_the_barrier() {
    // An ordinary object moves to a shape with the new prototype.
    let mut probe = Probe::new("p = {}; o = {a: 1}");
    let writes = probe.run("Object.setPrototypeOf(o, p)");
    let o = probe.object("o");
    let shape = probe.heap().object(o).shape;
    saw::<Shape>(&writes, MADE, shape, "setPrototypeOf");
    saw::<JsObject>(&writes, WRITTEN, o, "setPrototypeOf");

    // A dictionary object's own shape takes the new prototype in place.
    let mut probe = Probe::new(
        "p = {}; o = {}; for (let i = 0; i < 40; i++) o['k' + i] = i; \
         for (let i = 0; i < 30; i++) delete o['k' + i]",
    );
    let writes = probe.run("o.__proto__ = p");
    let o = probe.object("o");
    let shape = probe.heap().object(o).shape;
    saw::<Shape>(&writes, WRITTEN, shape, "__proto__ on a dictionary object");

    let mut probe = Probe::new("");
    let writes = probe.run("o = Object.create({})");
    let o = probe.object("o");
    let shape = probe.heap().object(o).shape;
    saw::<Shape>(&writes, MADE, shape, "Object.create");
}

#[test]
fn coroutines_reach_the_barrier() {
    let mut probe = Probe::new("function* g() { let x = {}; yield 1; x = {}; yield x } it = g()");
    let writes = probe.run("it.next()");
    let coroutine = probe.coroutine("it");
    saw::<CoroutineState>(&writes, WRITTEN, coroutine, "a generator's first yield");
    let writes = probe.run("it.next()");
    saw::<CoroutineState>(&writes, WRITTEN, coroutine, "a generator's second yield");

    let mut probe = Probe::new("async function* ag() { yield {}; yield {} } it = ag()");
    let writes = probe.run("it.next(); it.next()");
    let coroutine = probe.coroutine("it");
    saw::<CoroutineState>(
        &writes,
        WRITTEN,
        coroutine,
        "queued async generator requests",
    );

    let mut probe = Probe::new("async function af(p) { await p; return {} }");
    let writes = probe.run("p = af(null)");
    assert!(
        writes.count::<CoroutineState>(Store::Update) > 0,
        "an awaiting async function saved no state"
    );
}

struct Modules;

impl ModuleLoader for Modules {
    fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
        let specifier = request.specifier();
        let source = match specifier {
            "dep" => "export let live = 0; export function set(v) { live = v }",
            _ => return Err(format!("no module {specifier}")),
        };
        Ok(ResolvedModule::Source {
            name: specifier.into(),
            source: source.into(),
        })
    }
}

#[test]
fn modules_reach_the_barrier() {
    let mut probe = Probe::new("");
    probe.0.set_module_loader(std::sync::Arc::new(Modules));
    let writes = probe.run_as(
        "import * as ns from 'dep'; globalThis.ns = ns; globalThis.set = ns.set",
        true,
    );
    let ObjectData::ModuleNamespace(namespace) = probe.data("ns") else {
        panic!("ns is no namespace")
    };
    let module = namespace.module.unwrap();
    saw::<ModuleRecord>(&writes, MADE_AND_WRITTEN, module, "loading a module");
    let ns = probe.object("ns");
    saw::<JsObject>(&writes, MADE_AND_WRITTEN, ns, "loading a module");

    let binding = probe.captured("set");
    let writes = probe.run("set({})");
    saw::<VarRef>(&writes, WRITTEN, binding, "a module's live binding");
}

#[test]
fn realms_reach_the_barrier() {
    let cases = [
        "Error.stackTraceLimit = 3",
        "Error.prepareStackTrace = () => {}",
        "/a/.exec('a')",
        "({__proto__: null})",
        "Array.prototype[0] = 1",
        "encodeURI('\\uD800')",
        // A family made on first use is recorded in its realm.
        "Math.abs(1)",
    ];
    for store in cases {
        let mut probe = Probe::new("");
        let realm = probe.0.default_realm();
        let writes = probe.run(&format!("try {{ {store} }} catch {{}}"));
        saw::<Realm>(&writes, WRITTEN, realm, store);
    }
}

#[test]
fn strings_symbols_and_code_reach_the_barrier() {
    let mut probe = Probe::new("a = 'x'.repeat(300); b = 'y'.repeat(300)");
    let writes = probe.run("s = a + b");
    let ValueKind::String(rope) = probe.global("s").decode() else {
        panic!("s is no string")
    };
    saw::<JsString>(&writes, MADE, rope, "a + b");
    // Trimming flattens the rope in its own cell.
    let writes = probe.run("s.trim()");
    saw::<JsString>(&writes, WRITTEN, rope, "s.trim() flattening a + b");

    let writes = probe.run("sym = Symbol(a)");
    let ValueKind::Symbol(symbol) = probe.global("sym").decode() else {
        panic!("sym is no symbol")
    };
    saw::<SymbolData>(&writes, MADE, symbol, "Symbol(a)");

    let writes = probe.run("f = function () { return [{}] }");
    let ObjectData::BytecodeFunction(function) = probe.data("f") else {
        panic!("f is no bytecode function")
    };
    let code = function.code;
    saw::<BytecodeFunc>(&writes, MADE, code, "compiling f");
    let writes = probe.run("for (let i = 0; i < 4; i++) f()");
    saw::<BytecodeFunc>(&writes, WRITTEN, code, "f's first run");
}
