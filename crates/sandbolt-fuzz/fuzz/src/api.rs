//! Sequences of calls to the embedding API, for the `api_calls` target.
//!
//! Each `0xFF` byte separates calls. The harness turns each piece of input
//! into one call and keeps up to three engines. Values that survive a call
//! include persistents, stored values, promise resolvers, heap charges, and
//! compiled scripts and modules.
//!
//! The harness shares these values across engines. It often passes a value
//! from one engine to another to check that the second engine rejects it
//! with an error. To simulate a careless host, the harness sometimes makes
//! another call after a failure without retrieving the pending exception.
//!
//! Each call is a method of [`World`] listed in [`World::step`].
//! [`ScopeCalls::step`] lists the calls inside a scope. To update either
//! list for an API change, edit one match. `SANDBOLT_FUZZ_VERBOSE` prints
//! each call's number when it starts.
//!
//! The harness skips two operations documented to panic. It doesn't merge
//! heap charges from different engines or poll a promise future after it
//! returns `Ready`. Every result goes through [`checked`], so an engine
//! panic reported as `EngineError::Internal` fails the input just like a
//! panic that reaches the host.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::future::Future;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arbitrary::{Arbitrary, Unstructured};
use sandbolt::{
    ClassBuilder, Clock, ConsoleLevel, Engine, EngineError, FixedClock, Handle, HeapCharge,
    HostData, InterruptHandle, JsResult, LocaleError, Module, ModuleExports, ModuleLoader,
    ModuleSource, Persistent, PromiseResolver, PromiseState, PropertyDescriptor, Scope, Script,
    Source, Stored, TimeZoneError, Tracer, TypedArrayKind,
};

/// An error that indicates a bug in Sandbolt, for example an engine panic.
trait Bug {
    /// Returns the error message if the error indicates a bug.
    fn bug(&self) -> Option<&str>;
}

impl Bug for EngineError {
    fn bug(&self) -> Option<&str> {
        match self {
            EngineError::Internal { message } => Some(message),
            _ => None,
        }
    }
}

impl Bug for TimeZoneError {
    fn bug(&self) -> Option<&str> {
        matches!(self, TimeZoneError::Internal).then_some("a time zone the engine refused")
    }
}

impl Bug for LocaleError {
    fn bug(&self) -> Option<&str> {
        matches!(self, LocaleError::Internal).then_some("a locale the engine refused")
    }
}

/// Fails the input if `result` reports a bug in Sandbolt, just like a panic
/// that reaches the host. Otherwise returns `result` unchanged.
fn checked<T, E: Bug>(result: Result<T, E>) -> Result<T, E> {
    if let Err(error) = &result
        && let Some(message) = error.bug()
    {
        panic!("internal error in Sandbolt: {message}");
    }
    result
}

/// Polls `future` up to `polls` times and passes any ready result to
/// [`checked`] so errors that indicate bugs fail the input.
fn poll_checked<T>(future: std::pin::Pin<&mut impl Future<Output = Result<T, EngineError>>>, polls: usize) {
    let mut future = future;
    let mut context = Context::from_waker(Waker::noop());
    for _ in 0..polls {
        if let Poll::Ready(result) = future.as_mut().poll(&mut context) {
            let _ = checked(result);
            break;
        }
    }
}

/// The byte that separates calls in the input.
pub const SEPARATOR: u8 = 0xFF;
/// Calls past this many are ignored.
pub const MAX_CALLS: usize = 48;
const MAX_ENGINES: usize = 3;
const MAX_KEPT: usize = 24;
/// How long a call may block when nothing in the engine bounds it, before
/// another thread stops it. A call that still doesn't return ignored the
/// stop, and libFuzzer's `-timeout` reports it.
const STOP_AFTER: Duration = Duration::from_millis(100);
/// Maximum host memory in bytes for all calls at once. Engine heap limits
/// go up to 16 MiB except for one uncapped option. The scripts below never
/// reach that option's `usize::MAX` limit.
pub const MEMORY_LIMIT: usize = 512 << 20;

/// Runs the calls `data` describes, then drops everything in an order the
/// input chooses.
pub fn run(data: &[u8]) {
    let mut world = World::default();
    for piece in data.split(|&byte| byte == SEPARATOR).take(MAX_CALLS) {
        if piece.is_empty() {
            continue;
        }
        let mut u = Unstructured::new(piece);
        world.step(&mut u);
    }
    // Values that outlive their engine must drop cleanly too.
    let World { engines, kept } = world;
    if data.first().is_some_and(|byte| byte & 1 == 1) {
        drop(engines);
        drop(kept);
    } else {
        drop(kept);
        drop(engines);
    }
}

fn below(u: &mut Unstructured, n: usize) -> usize {
    if n <= 1 { 0 } else { u.choose_index(n).unwrap_or(0) }
}

fn chance(u: &mut Unstructured, percent: u32) -> bool {
    let byte = u8::arbitrary(u).unwrap_or(0);
    u32::from(byte) * 100 >= (100 - percent.min(100)) * 256
}

fn pick<T: Copy>(u: &mut Unstructured, items: &[T]) -> T {
    items[below(u, items.len())]
}

const HEAPS: &[usize] = &[
    16 << 20,
    0,
    1,
    4096,
    64 << 10,
    1 << 20,
    4 << 20,
    usize::MAX,
    (1 << 20) - 1,
];
const STACKS: &[usize] = &[256 << 10, 0, 1, 1024, 16 << 10, 64 << 10, 512 << 10];
const DEADLINES: &[u64] = &[0, 1, 5, 50, 200];
const ZONES: &[&str] = &[
    "UTC",
    "America/New_York",
    "Europe/London",
    "+05:45",
    "-23:59",
    "+24:00",
    "",
    "Mars/Olympus",
    "Asia/Kolkata",
    "Etc/GMT+12",
    "utc",
    "Australia/Lord_Howe",
];
const LOCALES: &[&str] = &[
    "en-US",
    "de",
    "",
    "x",
    "ar-EG-u-nu-arab",
    "zh-Hant-TW",
    "und",
    "en-u-ca-hebrew-co-phonebk",
    "tlh",
    "root",
];
const NAMES: &[&str] = &[
    "x",
    "length",
    "__proto__",
    "constructor",
    "then",
    "0",
    "4294967295",
    "",
    "prototype",
    "toString",
    "host_call",
    "\u{1F600}",
];
const MODULE_NAMES: &[&str] = &["main.js", "m:a", "m:host", "", "main.js", "m:deep-0", "\u{0}"];
const INDICES: &[u32] = &[0, 1, 7, 255, 65535, 1 << 31, u32::MAX - 1, u32::MAX];
const NUMBERS: &[f64] = &[
    0.0,
    -0.0,
    1.0,
    -1.0,
    0.5,
    255.0,
    65536.0,
    2147483648.0,
    4294967295.0,
    9007199254740991.0,
    9007199254740992.0,
    f64::MAX,
    f64::MIN_POSITIVE,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const UNITS: &[&[u16]] = &[
    &[0xD800],
    &[0xDC00, 0x61],
    &[0x61, 0xD83D],
    &[0xD83D, 0xDE00],
    &[],
    &[0],
    &[0xFFFF, 0xFFFE],
];
const KINDS: &[TypedArrayKind] = &[
    TypedArrayKind::Uint8,
    TypedArrayKind::Int8,
    TypedArrayKind::Uint8Clamped,
    TypedArrayKind::Int16,
    TypedArrayKind::Uint16,
    TypedArrayKind::Int32,
    TypedArrayKind::Uint32,
    TypedArrayKind::Float16,
    TypedArrayKind::Float32,
    TypedArrayKind::Float64,
    TypedArrayKind::BigInt64,
    TypedArrayKind::BigUint64,
];

/// Scripts that end by themselves. Several use the host functions and
/// classes that [`install_host`] defines, which may be missing.
const SCRIPTS: &[&str] = &[
    "1 + 1",
    "globalThis.x = {a: [1, 2, 3], b: 'str', c: new Uint8Array(8), d: new ArrayBuffer(8, {maxByteLength: 64})}",
    "host_call((a, b) => a + b, 1, 2)",
    "host_call(function f(n) { return n > 0 ? host_call(f, n - 1) : 0; }, 2000)",
    "globalThis.p = host_promise(1); p.then((v) => { globalThis.r = v; })",
    "host_charge(1 << 20)",
    "for (let i = 0; i < 64; i++) host_charge(1 << 16)",
    "globalThis.h = host_object({x: [1, 2]}); new Array(1e4).fill({}); h.size + new Holder()",
    "var b = new ArrayBuffer(16, {maxByteLength: 64}); var u = new Uint8Array(b); host_poke(u); b.resize(0); host_poke(u); host_bytes(b)",
    "var b = new ArrayBuffer(8); var c = b.transfer(); host_bytes(b); host_bytes(c)",
    "host_keys(new Proxy({}, {ownKeys() { return ['a', 'b', 'a']; }}))",
    "host_throw(new Error('x'))",
    "host_utf16('a\\uD800b')",
    "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 1, 5)",
    "new Date().toISOString() + Temporal.Now.instant() + performance.now() + Date.now()",
    "new Intl.DateTimeFormat().format(0) + new Intl.NumberFormat().format(1e21)",
    "import('m:a').then((m) => { globalThis.m = m; })",
    "import('m:host').then((m) => m.add(1, 2))",
    "import('m:missing').catch((e) => e)",
    "import('m:json', {with: {type: 'json'}})",
    "Promise.reject(new Error('unhandled'))",
    "(async () => { throw 1; })()",
    "host_define(globalThis, 'g', () => host_call(() => 1)); g",
    "host_with_scope(() => [1, 2, 3])",
    "new Promise((r) => r(host_promise(2))).then(() => host_state())",
    "host_typed(1, new ArrayBuffer(16), 4, 2)",
    "host_typed(9, new SharedArrayBuffer(16), 8, 1)",
    "host_vec([1, 2, {valueOf() { return 3; }}])",
    "host_vec({length: 2 ** 32 - 1})",
    "add(1, 2) + add('1', {})",
    "half(7)",
    "let c = new Counter(40); c.add(2); c.value = 'x'; c.value",
    "Counter.prototype.add.call({}, 1)",
    "class Sub extends Counter { constructor() { super(1); } } new Sub().add(1)",
    "Object.setPrototypeOf(new Counter(1), null); new Counter(2 ** 31).add(2 ** 31)",
    "JSON.stringify(host_object(globalThis))",
    "(async () => { for await (const v of [host_promise(3)]) {} })()",
    "queueMicrotask(() => host_call(() => { throw 1; }))",
    "new FinalizationRegistry(() => host_state()).register({}, 1)",
    "new WeakRef({}); [].concat(new Array(1e5))",
    "host_to_string({toString() { return host_to_string(this); }})",
    "host_construct(class { constructor(a) { this.a = a; } }, 1)",
    "host_construct(host_call)",
    "Error.stackTraceLimit = 1e9; new Error('deep').stack",
    "console.log('a', Symbol('b'), {toString() { throw 1; }})",
    "console.warn('x'.repeat(1 << 16)); console.error(); console.debug(1n)",
    "var o = {}; for (let i = 0; i < 1000; i++) o['k' + i] = i; host_keys(o)",
    "host_check(); 1",
    "print?.('x')",
    "function area(w, h) { return w * h; } globalThis.area = area",
];

/// Scripts that run until something stops them, or that wait on the
/// engine's clock, which may stand still.
const ENDLESS: &[&str] = &[
    "for (;;) {}",
    "for (;;) host_check()",
    "while (true) new Uint8Array(1024)",
    "for (;;) host_call(() => 1)",
    "let s = ''; for (;;) s += 'x'",
    "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)",
    "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5)",
    "(async () => { for (;;) await null; })()",
    "for (;;) { try { host_throw(1); } catch {} }",
    "for (;;) console.log('x')",
    "for (;;) JSON.parse('[' + '1,'.repeat(1000) + '1]')",
    "for (;;) new Counter(1).add(1)",
];

/// Module sources.
const MODULES: &[&str] = &[
    "import { add, version } from 'm:host'; export const out = add(2, 3) + version;",
    "import data from 'm:json' with { type: 'json' }; export default data;",
    "import * as a from 'm:a'; export { a };",
    "export * from 'm:deep-0';",
    "await host_promise(1); export const x = 1;",
    "import 'm:self';",
    "import text from 'm:text' with { type: 'text' }; export const n = text.length;",
    "import bytes from 'm:bytes' with { type: 'bytes' }; export const n = bytes.byteLength;",
    "export const url = import.meta.url + import.meta.extra;",
    "import { nope } from 'm:host';",
    "import 'm:throws';",
    "export default await import('m:a');",
    "import source s from 'm:source'; export { s };",
    "import './relative.js'; import '../up.js';",
    "await new Promise(() => {});",
    "export const p = Promise.reject(1);",
];

/// Everything the calls keep between scopes.
#[derive(Default)]
struct Kept {
    /// Each with the engine slot it came from.
    persistents: Vec<(usize, Persistent)>,
    stored: Vec<Stored>,
    resolvers: Vec<PromiseResolver>,
    /// Each with the engine slot it came from, so merges stay within one.
    charges: Vec<(usize, HeapCharge)>,
    scripts: Vec<Script>,
    modules: Vec<Module>,
    /// Whether each engine slot's clock stands still, as every custom
    /// clock here does, so that a deadline there never comes.
    still_clocks: [bool; MAX_ENGINES],
    /// Whether each engine slot has a deadline set.
    deadlines: [bool; MAX_ENGINES],
}

impl Kept {
    /// Whether the engine in `slot` bounds its own calls, with a deadline
    /// on a clock that moves.
    fn bounded(&self, slot: usize) -> bool {
        self.deadlines[slot] && !self.still_clocks[slot]
    }
}

/// A thread that stops a call that blocks for longer than [`STOP_AFTER`],
/// such as a module whose top-level await waits on a promise nothing
/// settles, or a wait whose timeout reads a clock that stands still.
struct Stopper {
    finished: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<bool>>,
}

impl Stopper {
    /// Starts a stopper for `engine` unless the engine bounds its calls.
    fn start(engine: &mut Engine, bounded: bool) -> Self {
        if bounded {
            return Self { finished: None, thread: None };
        }
        let handle: InterruptHandle = engine.interrupt_handle();
        let (finished, wait) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || match wait.recv_timeout(STOP_AFTER) {
            Err(RecvTimeoutError::Timeout) => {
                handle.interrupt();
                true
            }
            _ => false,
        });
        Self { finished: Some(finished), thread: Some(thread) }
    }

    /// Ends the stopper once the call returned. If it stopped the call,
    /// the stop is cleared so it doesn't carry over to later calls.
    fn finish(mut self, engine: &mut Engine) {
        drop(self.finished.take());
        if let Some(thread) = self.thread.take()
            && thread.join().unwrap_or(false)
        {
            engine.clear_interrupt();
        }
    }
}

#[derive(Default)]
struct World {
    engines: Vec<Option<Engine>>,
    kept: Kept,
}

impl World {
    /// One call. To add or remove a call, edit this match.
    fn step(&mut self, u: &mut Unstructured) {
        // In a planted build, a piece that starts with `P` calls one of the
        // planted failures from a script.
        #[cfg(sandbolt_fuzz_planted)]
        if u.peek_bytes(1) == Some(b"P") {
            let _ = u.bytes(1);
            let name = pick(u, &crate::planted::GLOBALS);
            return self.with_engine(u, |engine, _| {
                let _ = checked(crate::planted::install(engine));
                let _ = checked(engine.run(format!("{name}()")));
            });
        }
        let call = below(u, 33);
        if crate::verbose() {
            eprintln!("api call {call}");
        }
        match call {
            0 => self.new_engine(u),
            1 => self.drop_engine(u),
            2..=4 => self.eval(u),
            5 => self.eval_module(u),
            6 => self.with_engine(u, |engine, _| drop(checked(engine.run_jobs()))),
            7 => self.with_engine(u, |engine, _| drop(checked(engine.collect_garbage()))),
            8 => self.interrupt_before(u),
            9 => self.interrupt_during(u),
            10 => self.with_engine(u, |engine, _| engine.clear_interrupt()),
            11 => self.interrupt_handler(u),
            12 => self.set_clock(u),
            13 => self.time_zone(u),
            14 => self.locale(u),
            15 => self.with_engine(u, |engine, u| engine.set_can_block(chance(u, 50))),
            16 => self.with_engine(u, |engine, _| engine.set_module_loader(Loader)),
            17 => self.with_engine(u, |engine, _| drop(checked(install_host(engine)))),
            18 => self.compile(u),
            19 => self.run_compiled(u),
            20..=23 => self.scope(u),
            24 => self.await_promise(u),
            25 => self.change_charge(u),
            26 => self.settle_from_thread(u),
            27 => self.forget(u),
            28 => self.deadline(u),
            29 => self.call(u),
            30 => self.with_engine(u, |engine, u| {
                if chance(u, 50) {
                    engine.set_random_seed(u64::arbitrary(u).unwrap_or(0));
                } else {
                    let mut next = u64::arbitrary(u).unwrap_or(0);
                    engine.set_random(move || {
                        next = next.wrapping_mul(6364136223846793005).wrapping_add(1);
                        next
                    });
                }
                let _ = checked(engine.eval::<f64>("Math.random()"));
            }),
            31 => self.define_functions(u),
            _ => self.with_engine(u, |engine, u| {
                engine.set_state(Counter(0));
                let _ = (engine.heap_used(), engine.heap_limit(), engine.out_of_memory_count());
                let _ = (engine.has_pending_async_waits(), engine.can_block());
                if chance(u, 30) {
                    let _ = checked(engine.eval_to_string("host_state(), typeof console"));
                }
            }),
        }
    }

    /// An engine with limits and settings from the input, in a free slot or
    /// in place of an old one.
    fn new_engine(&mut self, u: &mut Unstructured) {
        let mut builder = Engine::builder()
            .heap_limit(pick(u, HEAPS))
            .stack_limit(pick(u, STACKS))
            .catchable_out_of_memory(chance(u, 50))
            .auto_jobs(!chance(u, 25))
            .report_unhandled_rejections(!chance(u, 25));
        if chance(u, 50) {
            builder = builder.random_seed(u64::arbitrary(u).unwrap_or(0));
        }
        if chance(u, 30) {
            builder = builder.time_zone(pick(u, ZONES));
        }
        if chance(u, 30) {
            builder = builder.locale(pick(u, LOCALES));
        }
        let still_clock = chance(u, 30);
        if still_clock {
            builder = builder.clock(clock(u));
        }
        if chance(u, 60) {
            let lines = Arc::new(AtomicU64::new(0));
            builder = builder.console(move |level: ConsoleLevel, line: &str| {
                let _ = (level.name(), line.len());
                lines.fetch_add(1, Ordering::Relaxed);
            });
        }
        if chance(u, 40) {
            builder = builder.module_loader(Loader);
        }
        let Ok(engine) = checked(builder.build()) else {
            return;
        };
        let slot = if self.engines.len() < MAX_ENGINES {
            self.engines.push(Some(engine));
            self.engines.len() - 1
        } else {
            let slot = below(u, self.engines.len());
            self.engines[slot] = Some(engine);
            slot
        };
        self.kept.still_clocks[slot] = still_clock;
        self.kept.deadlines[slot] = false;
    }

    fn drop_engine(&mut self, u: &mut Unstructured) {
        if !self.engines.is_empty() {
            let slot = below(u, self.engines.len());
            self.engines[slot] = None;
        }
    }

    /// Runs `call` on an engine the input picks, making a default one if
    /// there is none. A [`Stopper`] bounds the call unless the engine has a
    /// deadline on a clock that moves.
    fn with_engine(&mut self, u: &mut Unstructured, call: impl FnOnce(&mut Engine, &mut Unstructured)) {
        self.with_engine_kept(u, |engine, _, _, u| call(engine, u));
    }

    /// Like [`Self::with_engine`], with the engine's slot and the kept
    /// values. The engine is out of its slot meanwhile.
    fn with_engine_kept(
        &mut self,
        u: &mut Unstructured,
        call: impl FnOnce(&mut Engine, usize, &mut Kept, &mut Unstructured),
    ) {
        self.with_engine_unbounded(u, |engine, slot, kept, u| {
            let stopper = Stopper::start(engine, kept.bounded(slot));
            call(engine, slot, kept, u);
            stopper.finish(engine);
        });
    }

    /// Like [`Self::with_engine_kept`] with no [`Stopper`], for a call that
    /// sets its own bound.
    fn with_engine_unbounded(
        &mut self,
        u: &mut Unstructured,
        call: impl FnOnce(&mut Engine, usize, &mut Kept, &mut Unstructured),
    ) {
        let live: Vec<usize> =
            (0..self.engines.len()).filter(|&slot| self.engines[slot].is_some()).collect();
        let slot = if live.is_empty() {
            let built = Engine::builder().heap_limit(16 << 20).random_seed(1).build();
            let Ok(engine) = checked(built) else {
                return;
            };
            let slot = if self.engines.len() < MAX_ENGINES {
                self.engines.push(Some(engine));
                self.engines.len() - 1
            } else {
                let slot = below(u, self.engines.len());
                self.engines[slot] = Some(engine);
                slot
            };
            self.kept.still_clocks[slot] = false;
            self.kept.deadlines[slot] = false;
            slot
        } else {
            live[below(u, live.len())]
        };
        let Some(mut engine) = self.engines[slot].take() else {
            return;
        };
        call(&mut engine, slot, &mut self.kept, u);
        self.engines[slot] = Some(engine);
    }

    fn eval(&mut self, u: &mut Unstructured) {
        self.with_engine_kept(u, |engine, slot, kept, u| {
            let mut source = Source::new(pick(u, SCRIPTS));
            if chance(u, 30) {
                source = source
                    .name(pick(u, NAMES))
                    .strict(chance(u, 30))
                    .annex_b(!chance(u, 10));
            }
            if chance(u, 15) {
                source = source.max_bytes(pick(u, &[0, 1, 16, 4096, usize::MAX]));
            }
            match below(u, 8) {
                0 => drop(checked(engine.run(source))),
                1 => drop(checked(engine.eval_to_string(&source))),
                2 => drop(checked(engine.eval::<f64>(source))),
                3 => drop(checked(engine.eval::<String>(source))),
                4 => drop(checked(engine.eval::<Vec<f64>>(source))),
                5 => drop(checked(engine.eval::<Option<u32>>(source))),
                6 => drop(checked(engine.eval::<()>(source))),
                _ => {
                    let result = checked(engine.eval_with(source, |scope, value| {
                        let _ = scope.to_string(value);
                        scope.persist(value)
                    }));
                    if let Ok(persistent) = result {
                        keep(&mut kept.persistents, (slot, persistent), u);
                    }
                }
            }
        });
    }

    fn eval_module(&mut self, u: &mut Unstructured) {
        self.with_engine_kept(u, |engine, slot, kept, u| {
            let name = pick(u, MODULE_NAMES);
            let source = pick(u, MODULES);
            if chance(u, 50) {
                let _ = checked(engine.eval_module(name, source));
            } else {
                let result = checked(engine.eval_module_with(name, source, |scope, exports| {
                    let _ = scope.own_keys(exports)?;
                    scope.persist(exports)
                }));
                if let Ok(persistent) = result {
                    keep(&mut kept.persistents, (slot, persistent), u);
                }
            }
        });
    }

    fn interrupt_before(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            engine.interrupt_handle().interrupt();
            if chance(u, 70) {
                let _ = checked(engine.run(pick(u, SCRIPTS)));
            }
            if chance(u, 50) {
                let _ = checked(engine.scope(|scope| scope.check_interrupt()));
            }
        });
    }

    /// Starts a script that never ends by itself and stops it from another
    /// thread or by a deadline. An engine that ignores both hangs, which
    /// libFuzzer's `-timeout` reports.
    fn interrupt_during(&mut self, u: &mut Unstructured) {
        self.with_engine_unbounded(u, |engine, slot, kept, u| {
            engine.clear_interrupt();
            let delay = Duration::from_micros(u64::from(u8::arbitrary(u).unwrap_or(0)) * 20);
            // Under a clock that stands still a deadline never comes, as
            // `Engine::set_deadline` says, so only a thread can stop it.
            let by_deadline = !kept.still_clocks[slot] && chance(u, 40);
            kept.deadlines[slot] = by_deadline;
            let stopper = if by_deadline {
                engine.set_deadline(delay);
                None
            } else {
                // Even a distant deadline could hide a missed stop from the
                // thread. Omit it so the failure is visible.
                engine.clear_deadline();
                let handle = engine.interrupt_handle();
                Some(std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    handle.interrupt();
                }))
            };
            let source = pick(u, ENDLESS);
            let _ = checked(engine.run(source));
            if let Some(stopper) = stopper {
                let _ = stopper.join();
            }
            if chance(u, 70) {
                engine.clear_interrupt();
                engine.clear_deadline();
                kept.deadlines[slot] = false;
            }
        });
    }

    fn interrupt_handler(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            match below(u, 3) {
                0 => engine.clear_interrupt_handler(),
                1 => engine.set_interrupt_handler(|| false),
                _ => {
                    let mut calls = 0u32;
                    let limit = u32::from(u8::arbitrary(u).unwrap_or(0));
                    engine.set_interrupt_handler(move || {
                        calls += 1;
                        calls > limit
                    });
                }
            }
            if chance(u, 60) {
                let _ = checked(engine.run(pick(u, SCRIPTS)));
            }
        });
    }

    fn deadline(&mut self, u: &mut Unstructured) {
        self.with_engine_unbounded(u, |engine, slot, kept, u| {
            if chance(u, 30) {
                engine.clear_deadline();
                kept.deadlines[slot] = false;
            } else {
                engine.set_deadline(Duration::from_millis(pick(u, DEADLINES)));
                kept.deadlines[slot] = true;
            }
            if chance(u, 60) {
                let stopper = Stopper::start(engine, kept.bounded(slot));
                let _ = checked(engine.run(pick(u, SCRIPTS)));
                stopper.finish(engine);
            }
        });
    }

    fn set_clock(&mut self, u: &mut Unstructured) {
        self.with_engine_unbounded(u, |engine, slot, kept, u| {
            engine.set_clock(clock(u));
            kept.still_clocks[slot] = true;
            let stopper = Stopper::start(engine, kept.bounded(slot));
            let read = "[Date.now(), performance.now(), Temporal.Now.instant().epochNanoseconds]";
            let _ = checked(engine.run(read));
            stopper.finish(engine);
        });
    }

    fn time_zone(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            if chance(u, 20) {
                engine.clear_time_zone();
            } else {
                let _ = checked(engine.set_time_zone(pick(u, ZONES)));
            }
            let read = "new Date(2020, 2, 8, 2, 30).toString() + Temporal.Now.zonedDateTimeISO()";
            let _ = checked(engine.run(read));
        });
    }

    fn locale(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            if chance(u, 20) {
                engine.clear_locale();
            } else {
                let _ = checked(engine.set_locale(pick(u, LOCALES)));
            }
            let _ = checked(engine.run(
                "new Intl.Collator().compare('a', 'b') + (1e6).toLocaleString() + new Date(0).toLocaleString()",
            ));
        });
    }

    fn compile(&mut self, u: &mut Unstructured) {
        if chance(u, 30) {
            if let Ok(module) = checked(Module::compile(pick(u, MODULE_NAMES), pick(u, MODULES))) {
                keep(&mut self.kept.modules, module, u);
            }
        } else {
            let mut source = Source::new(pick(u, SCRIPTS));
            if chance(u, 20) {
                source = source.max_bytes(pick(u, &[0, 1, 16, 4096]));
            }
            if let Ok(script) = checked(Script::compile(source)) {
                keep(&mut self.kept.scripts, script, u);
            }
        }
    }

    /// Runs a compiled script or module in an engine other than the one it
    /// may have run in before.
    fn run_compiled(&mut self, u: &mut Unstructured) {
        if self.kept.scripts.is_empty() && self.kept.modules.is_empty() {
            return self.compile(u);
        }
        self.with_engine_kept(u, |engine, slot, kept, u| {
            let use_module = !kept.modules.is_empty() && (kept.scripts.is_empty() || chance(u, 40));
            let result = if use_module {
                let module = kept.modules[below(u, kept.modules.len())].clone();
                engine.eval_with(&module, |scope, exports| scope.persist(exports))
            } else {
                let script = kept.scripts[below(u, kept.scripts.len())].clone();
                if chance(u, 50) {
                    checked(engine.run(&script))
                        .and_then(|()| engine.eval_with("0", |scope, value| scope.persist(value)))
                } else {
                    engine.eval_with(&script, |scope, value| scope.persist(value))
                }
            };
            let result = checked(result);
            if let Ok(persistent) = result {
                keep(&mut kept.persistents, (slot, persistent), u);
            }
        });
    }

    fn scope(&mut self, u: &mut Unstructured) {
        self.with_engine_kept(u, |engine, slot, kept, u| {
            let _ = checked(engine.scope(|scope| ScopeCalls::new(scope, slot, kept)?.run(u, 0)));
        });
    }

    /// Polls a future for a kept promise a few times, perhaps in an engine
    /// the promise doesn't belong to, then drops it. Waiting outright could
    /// block for good on a promise nothing settles.
    fn await_promise(&mut self, u: &mut Unstructured) {
        self.with_engine_kept(u, |engine, _, kept, u| {
            if kept.persistents.is_empty() {
                return;
            }
            let index = below(u, kept.persistents.len());
            let (_, persistent) = kept.persistents.swap_remove(index);
            let polls = 1 + below(u, 4);
            if chance(u, 50) {
                let future = std::pin::pin!(engine.await_promise::<String>(persistent));
                poll_checked(future, polls);
            } else {
                let future = std::pin::pin!(
                    engine.await_promise_with(persistent, |scope, value| scope.from_js::<Vec<f64>>(value))
                );
                poll_checked(future, polls);
            }
        });
    }

    /// `Engine::call` with typed arguments and results, on globals that
    /// scripts or the host defined, or that don't exist.
    fn call(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            let name = pick(u, &["area", "add", "half", "host_call", "missing", "Counter", "eval"]);
            match below(u, 5) {
                0 => drop(checked(engine.call::<f64>(name, (3, 4.5)))),
                1 => drop(checked(engine.call::<String>(name, ("1+1",)))),
                2 => drop(checked(engine.call::<Vec<f64>>(name, ()))),
                3 => drop(checked(engine.call::<Option<i32>>(name, (f64::NAN, -0.0, u64::MAX)))),
                _ => drop(checked(engine.call::<()>(name, (vec![1.0, 2.0], "x", true)))),
            }
        });
    }

    fn change_charge(&mut self, u: &mut Unstructured) {
        let charges = &mut self.kept.charges;
        if charges.is_empty() {
            return;
        }
        let index = below(u, charges.len());
        match below(u, 4) {
            0 => {
                let bytes = pick(u, &[0, 1, 4096, 1 << 20, usize::MAX, usize::MAX / 2]);
                let _ = charges[index].1.resize(bytes);
            }
            1 => {
                charges.swap_remove(index);
            }
            2 => {
                // Shrinking may happen on another thread.
                let (slot, mut charge) = charges.swap_remove(index);
                let charge = std::thread::spawn(move || {
                    let _ = charge.resize(charge.bytes() / 2);
                    charge
                })
                .join();
                if let Ok(charge) = charge {
                    charges.push((slot, charge));
                }
            }
            _ => {
                let (slot, other) = charges.swap_remove(index);
                if let Some(target) = charges.iter_mut().find(|(owner, _)| *owner == slot) {
                    target.1.merge(other);
                }
            }
        }
    }

    fn settle_from_thread(&mut self, u: &mut Unstructured) {
        if self.kept.resolvers.is_empty() {
            return;
        }
        let resolver = self.kept.resolvers.swap_remove(below(u, self.kept.resolvers.len()));
        let reject = chance(u, 30);
        let value = pick(u, NUMBERS);
        let _ = std::thread::spawn(move || {
            if reject {
                resolver.reject(value);
            } else {
                resolver.resolve(vec![value, value]);
            }
        })
        .join();
    }

    fn forget(&mut self, u: &mut Unstructured) {
        let kept = &mut self.kept;
        match below(u, 5) {
            0 => kept.persistents.clear(),
            1 => kept.stored.clear(),
            2 => kept.resolvers.clear(),
            3 => kept.modules.clear(),
            _ => kept.scripts.clear(),
        }
    }

    /// Functions of plain Rust values, which convert their arguments and
    /// results, and fail with an error for a value of the wrong type.
    fn define_functions(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            let _ = checked(engine.define_function("add", |a: f64, b: f64| a + b));
            let _ = checked(
                engine.define_function("half", |n: i32| if n % 2 == 0 { Ok(n / 2) } else { Err("odd") }),
            );
            let _ = checked(engine.define_function("join", |parts: Vec<String>, sep: Option<String>| {
                parts.join(sep.as_deref().unwrap_or(","))
            }));
            let _ = checked(engine.define_function("bytes", |n: u32| vec![7u8; (n as usize).min(1 << 16)]));
            if chance(u, 60) {
                let script = pick(
                    u,
                    &[
                        "add(1, 2) + half(4)",
                        "half(2 ** 31)",
                        "join(['a', 'b'], undefined) + join([1], 2)",
                        "join({length: 2 ** 32 - 1})",
                        "bytes(2 ** 32 - 1).length",
                        "add(...new Array(9))",
                        "new add(1, 2)",
                    ],
                );
                let _ = checked(engine.run(script));
            }
        });
    }
}

/// Keeps `value`, replacing an old one once the list is full.
fn keep<T>(list: &mut Vec<T>, value: T, u: &mut Unstructured) {
    if list.len() < MAX_KEPT {
        list.push(value);
    } else {
        let index = below(u, list.len());
        list[index] = value;
    }
}

fn clock(u: &mut Unstructured) -> AnyClock {
    match below(u, 4) {
        0 => AnyClock::Fixed(FixedClock::new(UNIX_EPOCH)),
        1 => {
            let seconds = pick(
                u,
                &[1u64, 8_640_000_000_000, 8_640_000_000_001, u64::MAX / 4, 253_402_300_800],
            );
            let time = UNIX_EPOCH.checked_add(Duration::from_secs(seconds)).unwrap_or(UNIX_EPOCH);
            AnyClock::Fixed(FixedClock::new(time))
        }
        2 => {
            let seconds = pick(u, &[1u64, 8_640_000_000_000, 8_640_000_000_001, 62_135_596_800]);
            let time = UNIX_EPOCH.checked_sub(Duration::from_secs(seconds)).unwrap_or(UNIX_EPOCH);
            AnyClock::Fixed(FixedClock::new(time))
        }
        _ => AnyClock::Backwards(Backwards { ticks: 1_000_000 }),
    }
}

/// One of the clocks above.
enum AnyClock {
    Fixed(FixedClock),
    Backwards(Backwards),
}

impl Clock for AnyClock {
    fn system_time(&mut self) -> SystemTime {
        match self {
            Self::Fixed(clock) => clock.system_time(),
            Self::Backwards(clock) => clock.system_time(),
        }
    }

    fn monotonic(&mut self) -> Duration {
        match self {
            Self::Fixed(clock) => clock.monotonic(),
            Self::Backwards(clock) => clock.monotonic(),
        }
    }
}

/// A clock whose readings go back each time.
struct Backwards {
    ticks: u64,
}

impl Clock for Backwards {
    fn system_time(&mut self) -> SystemTime {
        self.ticks = self.ticks.saturating_sub(1);
        UNIX_EPOCH + Duration::from_secs(self.ticks)
    }

    fn monotonic(&mut self) -> Duration {
        self.ticks = self.ticks.saturating_sub(1);
        Duration::from_millis(self.ticks)
    }
}

/// A host class with a constructor, methods, a getter, and a setter.
struct Counter(i64);

impl HostData for Counter {
    fn class(class: &mut ClassBuilder<Self>) {
        class.constructor(|start: i32| Counter(i64::from(start)));
        class.method("add", |this: &mut Counter, by: i32| {
            this.0 = this.0.saturating_add(i64::from(by));
            this.0 as f64
        });
        class.method("fail", |_: &Counter, message: String| -> Result<(), String> { Err(message) });
        class.getter("value", |this: &Counter| this.0 as f64);
        class.setter("value", |this: &mut Counter, value: i32| this.0 = i64::from(value));
    }
}

/// A host class holding JavaScript values, which it traces, and perhaps a
/// heap charge.
struct Holder {
    values: Vec<Stored>,
    _charge: Option<HeapCharge>,
}

impl HostData for Holder {
    fn trace(&self, tracer: &Tracer<'_>) {
        for value in &self.values {
            value.trace(tracer);
        }
    }

    fn class(class: &mut ClassBuilder<Self>) {
        class.name("Holder");
        class.getter("size", |this: &Holder| this.values.len() as f64);
    }
}

/// Modules for every kind of source, including failures, cycles, relative
/// names, and a chain deeper than a careful host would allow.
struct Loader;

impl ModuleLoader for Loader {
    fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
        match specifier.strip_prefix("./").or_else(|| specifier.strip_prefix("../")) {
            Some(rest) if referrer.is_empty() => Err(format!("no base for {rest}")),
            Some(rest) => Ok(format!("{referrer}/{rest}")),
            None => Ok(specifier.to_owned()),
        }
    }

    fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
        let _ = module_type;
        Ok(match name {
            "m:a" => ModuleSource::js("import * as b from 'm:b'; export const a = 1; export { b };"),
            "m:b" => ModuleSource::js("import { a } from 'm:a'; export const b = () => a;"),
            "m:self" => ModuleSource::js("import 'm:self'; export const me = 1;"),
            "m:throws" => ModuleSource::js("throw new Error('module');"),
            "m:json" => ModuleSource::json("{\"a\": [1, 2, {\"b\": null}]}"),
            "m:text" => ModuleSource::text("\u{D7FF}text"),
            "m:bytes" => ModuleSource::bytes(vec![0, 1, 2, 255]),
            "m:source" => ModuleSource::source_object("WebAssembly.Module"),
            "m:host" => ModuleSource::host(|scope, exports: &mut ModuleExports<'_>| {
                let add = scope.new_function("add", |a: f64, b: f64| a + b)?;
                exports.export(scope, "add", add)?;
                exports.export(scope, "version", "1.0")?;
                exports.export(scope, "default", vec![1.0, 2.0])
            }),
            _ => match name.strip_prefix("m:deep-").and_then(|n| n.parse::<u32>().ok()) {
                Some(n) if n < 5000 => {
                    ModuleSource::js(format!("export * from 'm:deep-{}'; export const d{n} = {n};", n + 1))
                }
                Some(_) => ModuleSource::js("export const end = 1;"),
                None => return Err(format!("no module {name}")),
            },
        })
    }

    fn import_meta<'s>(&self, scope: &mut Scope<'s>, name: &str, meta: Handle<'s>) -> JsResult<()> {
        let length = name.len() as f64;
        scope.set(meta, "extra", length)
    }
}

/// Defines globals and classes that call back into the engine, hold host
/// data, charge the heap, and settle promises from other threads.
fn install_host(engine: &mut Engine) -> Result<(), EngineError> {
    engine.scope(|scope| {
        let host_call = scope.new_raw_function("host_call", 1, |scope, call| {
            let function = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let rest: Vec<_> = call.args.iter().skip(1).collect();
            scope.call::<Handle<'_>>(function, (), rest)
        })?;
        scope.define_global("host_call", host_call)?;
        let charge = scope.new_raw_function("host_charge", 1, |scope, call| {
            let bytes: f64 = scope.arg(call.args, 0)?;
            let charge = scope.charge_bytes(bytes as usize)?;
            scope.new_host_object(Holder { values: Vec::new(), _charge: Some(charge) })
        })?;
        scope.define_global("host_charge", charge)?;
        let promise = scope.new_raw_function("host_promise", 1, |scope, call| {
            let value: f64 = scope.arg(call.args, 0).unwrap_or(0.0);
            let (promise, resolver) = scope.new_promise()?;
            std::thread::spawn(move || resolver.resolve(value));
            Ok(promise)
        })?;
        scope.define_global("host_promise", promise)?;
        let bytes = scope.new_raw_function("host_bytes", 1, |scope, call| {
            let buffer = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let length = scope.array_buffer_bytes(buffer)?.len();
            scope.to_js(length)
        })?;
        scope.define_global("host_bytes", bytes)?;
        let poke = scope.new_raw_function("host_poke", 1, |scope, call| {
            let view = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            for byte in scope.view_bytes_mut(view)? {
                *byte = byte.wrapping_add(1);
            }
            scope.undefined()
        })?;
        scope.define_global("host_poke", poke)?;
        let keys = scope.new_raw_function("host_keys", 1, |scope, call| {
            let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let keys = scope.own_keys(object)?;
            scope.new_array_from(&keys)
        })?;
        scope.define_global("host_keys", keys)?;
        let throw = scope.new_raw_function("host_throw", 1, |scope, call| {
            let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            Err(scope.throw(value))
        })?;
        scope.define_global("host_throw", throw)?;
        let utf16 = scope.new_raw_function("host_utf16", 1, |scope, call| {
            let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let mut units = scope.as_utf16(value).unwrap_or_default();
            units.reverse();
            scope.new_utf16(&units)
        })?;
        scope.define_global("host_utf16", utf16)?;
        let check = scope.new_raw_function("host_check", 0, |scope, _| {
            scope.check_interrupt()?;
            scope.undefined()
        })?;
        scope.define_global("host_check", check)?;
        let state = scope.new_raw_function("host_state", 0, |scope, _| {
            if let Some(counter) = scope.state_mut::<Counter>() {
                counter.0 += 1;
            }
            scope.undefined()
        })?;
        scope.define_global("host_state", state)?;
        let get = scope.new_raw_function("host_get", 2, |scope, call| {
            let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let key = call.args.get(1).map_or_else(|| scope.undefined(), Ok)?;
            scope.get::<Handle<'_>>(object, key)
        })?;
        scope.define_global("host_get", get)?;
        let define = scope.new_raw_function("host_define", 3, |scope, call| {
            let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let name: String = scope.arg(call.args, 1)?;
            let getter = call.args.get(2).map_or_else(|| scope.undefined(), Ok)?;
            let descriptor = PropertyDescriptor::new().with_get(getter).with_configurable(true);
            scope.define_property(object, name, descriptor)?;
            scope.undefined()
        })?;
        scope.define_global("host_define", define)?;
        let construct = scope.new_raw_function("host_construct", 1, |scope, call| {
            let function = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let rest: Vec<_> = call.args.iter().skip(1).collect();
            scope.construct(function, &rest)
        })?;
        scope.define_global("host_construct", construct)?;
        let typed = scope.new_raw_function("host_typed", 4, |scope, call| {
            let kind: usize = scope.arg(call.args, 0)?;
            let buffer = call.args.get(1).map_or_else(|| scope.undefined(), Ok)?;
            let offset: usize = scope.arg(call.args, 2)?;
            let length: Option<usize> = scope.arg(call.args, 3)?;
            scope.new_typed_array(KINDS[kind % KINDS.len()], buffer, offset, length)
        })?;
        scope.define_global("host_typed", typed)?;
        let vec = scope.new_raw_function("host_vec", 1, |scope, call| {
            let values: Vec<f64> = scope.arg(call.args, 0)?;
            scope.new_typed_array_from(&values)
        })?;
        scope.define_global("host_vec", vec)?;
        let to_string = scope.new_raw_function("host_to_string", 1, |scope, call| {
            let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            let text = scope.to_string(value)?;
            scope.to_js(text)
        })?;
        scope.define_global("host_to_string", to_string)?;
        let with_scope = scope.new_raw_function("host_with_scope", 1, |scope, call| {
            let function = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
            scope.with_scope_escape([function], |inner, [function]| {
                let value = inner.call::<Handle<'_>>(function, (), ())?;
                let _ = inner.from_js::<Vec<String>>(value);
                Ok(value)
            })
        })?;
        scope.define_global("host_with_scope", with_scope)?;
        let counter = scope.class::<Counter>()?;
        scope.define_global("Counter", counter)?;
        let holder = scope.class::<Holder>()?;
        scope.define_global("Holder", holder)?;
        // A typed constructor can't take handles, so a raw function makes
        // holders of the values it's given.
        let object = scope.new_raw_function("host_object", 1, |scope, call| {
            let values = call.args.iter().map(|value| scope.store(value)).collect();
            scope.new_host_object(Holder { values, _charge: None })
        })?;
        scope.define_global("host_object", object)
    })
}

/// The calls of one scope, with the handles made in it.
struct ScopeCalls<'k, 's> {
    scope: &'k mut Scope<'s>,
    handles: Vec<Handle<'s>>,
    slot: usize,
    kept: &'k mut Kept,
}

impl<'k, 's> ScopeCalls<'k, 's> {
    fn new(scope: &'k mut Scope<'s>, slot: usize, kept: &'k mut Kept) -> JsResult<Self> {
        let undefined = scope.undefined()?;
        let global = scope.global()?;
        Ok(Self { scope, handles: vec![undefined, global], slot, kept })
    }

    fn run(mut self, u: &mut Unstructured, depth: u32) -> JsResult<()> {
        let count = 1 + below(u, 16);
        let mut last = Ok(());
        for _ in 0..count {
            if u.is_empty() {
                break;
            }
            last = self.step(u, depth);
            // A careful host catches the throw, and a careless one goes on.
            if last.is_err() && chance(u, 50) {
                match self.scope.catch(last) {
                    Ok(Err(thrown)) => {
                        self.push(thrown);
                        last = Ok(());
                    }
                    Ok(Ok(())) => last = Ok(()),
                    Err(error) => last = Err(error),
                }
            }
        }
        last
    }

    fn handle(&self, u: &mut Unstructured) -> Handle<'s> {
        self.handles[below(u, self.handles.len())]
    }

    fn push(&mut self, value: Handle<'s>) {
        if self.handles.len() < 64 {
            self.handles.push(value);
        }
    }

    /// One call in the scope. To add or remove a call, edit this match.
    fn step(&mut self, u: &mut Unstructured, depth: u32) -> JsResult<()> {
        let scope = &mut *self.scope;
        match below(u, 28) {
            0 => {
                let value = match below(u, 14) {
                    0 => scope.null()?,
                    1 => scope.boolean(chance(u, 50))?,
                    2 => scope.number(pick(u, NUMBERS))?,
                    3 => scope.new_string(pick(u, NAMES))?,
                    4 => scope.new_utf16(pick(u, UNITS))?,
                    5 => scope.new_object()?,
                    6 => scope.new_array()?,
                    7 => {
                        let values: Vec<_> = (0..below(u, 4)).map(|_| self.handle(u)).collect();
                        self.scope.new_array_from(&values)?
                    }
                    8 => scope.new_array_buffer(&vec![7; pick(u, &[0, 1, 8, 4096, 1 << 20])])?,
                    9 => scope.new_error(pick(u, NAMES))?,
                    10 => {
                        let (promise, resolver) = scope.new_promise()?;
                        keep(&mut self.kept.resolvers, resolver, u);
                        promise
                    }
                    11 => scope.new_host_object(Counter(i64::from(i32::arbitrary(u).unwrap_or(0))))?,
                    12 => {
                        let prototype = self.handle(u);
                        self.scope.new_host_object_with_prototype(prototype, Counter(0))?
                    }
                    _ => scope.to_js(vec![pick(u, NUMBERS); below(u, 8)])?,
                };
                self.push(value);
            }
            1 => {
                let object = self.handle(u);
                let value = match below(u, 3) {
                    0 => self.scope.get::<Handle<'s>>(object, pick(u, NAMES))?,
                    1 => self.scope.get::<Handle<'s>>(object, pick(u, INDICES))?,
                    _ => {
                        let key = self.handle(u);
                        self.scope.get::<Handle<'s>>(object, key)?
                    }
                };
                self.push(value);
            }
            2 => {
                let (object, value) = (self.handle(u), self.handle(u));
                match below(u, 3) {
                    0 => self.scope.set(object, pick(u, NAMES), value)?,
                    1 => self.scope.set(object, pick(u, INDICES), value)?,
                    _ => {
                        let key = self.handle(u);
                        self.scope.set(object, key, value)?
                    }
                }
            }
            3 => {
                let (object, key) = (self.handle(u), self.handle(u));
                let _ = self.scope.has(object, key)?;
                let _ = self.scope.has_own(object, pick(u, INDICES))?;
            }
            4 => {
                let object = self.handle(u);
                match below(u, 2) {
                    0 => self.scope.delete(object, pick(u, NAMES))?,
                    _ => {
                        let key = self.handle(u);
                        self.scope.delete(object, key)?
                    }
                }
            }
            5 => {
                let (object, value) = (self.handle(u), self.handle(u));
                let mut descriptor = match below(u, 3) {
                    0 => PropertyDescriptor::new().with_value(value),
                    1 => PropertyDescriptor::new().with_get(value),
                    _ => PropertyDescriptor::new().with_value(value).with_set(value),
                };
                if chance(u, 50) {
                    descriptor = descriptor.with_configurable(chance(u, 50)).with_writable(chance(u, 50));
                }
                self.scope.define_property(object, pick(u, NAMES), descriptor)?;
            }
            6 => {
                let object = self.handle(u);
                let descriptor = self.scope.own_property_descriptor(object, pick(u, NAMES))?;
                if let Some(value) = descriptor.and_then(|d| d.value().or(d.get())) {
                    self.push(value);
                }
            }
            7 => {
                let object = self.handle(u);
                let keys = if chance(u, 50) {
                    self.scope.own_keys(object)?
                } else {
                    self.scope.keys(object)?
                };
                if let Some(&key) = keys.first() {
                    self.push(key);
                }
            }
            8 => {
                let (function, this) = (self.handle(u), self.handle(u));
                let args: Vec<_> = (0..below(u, 4)).map(|_| self.handle(u)).collect();
                let value = match below(u, 4) {
                    0 => self.scope.call::<Handle<'s>>(function, this, args)?,
                    1 => {
                        let text = self.scope.call::<String>(function, (), (1, "two", 3.5))?;
                        self.scope.to_js(text)?
                    }
                    2 => {
                        let numbers = self.scope.call::<Vec<f64>>(function, this, &args)?;
                        self.scope.to_js(numbers)?
                    }
                    _ => {
                        let called = self.scope.call::<Handle<'s>>(function, this, args);
                        match self.scope.catch(called)? {
                            Ok(value) | Err(value) => value,
                        }
                    }
                };
                self.push(value);
            }
            9 => {
                let function = self.handle(u);
                let args: Vec<_> = (0..below(u, 3)).map(|_| self.handle(u)).collect();
                let value = self.scope.construct(function, &args)?;
                self.push(value);
            }
            10 => {
                let value = self.handle(u);
                let scope = &mut *self.scope;
                match below(u, 16) {
                    0 => drop(scope.to_string(value)?),
                    1 => drop(scope.from_js::<f64>(value)?),
                    2 => drop(scope.from_js::<i32>(value)?),
                    3 => drop(scope.from_js::<u8>(value)?),
                    4 => drop(scope.from_js::<u64>(value)?),
                    5 => drop(scope.from_js::<usize>(value)?),
                    6 => drop(scope.from_js::<i128>(value)?),
                    7 => drop(scope.from_js::<bool>(value)?),
                    8 => drop(scope.from_js::<String>(value)?),
                    9 => drop(scope.from_js::<Vec<f64>>(value)?),
                    10 => drop(scope.from_js::<Vec<String>>(value)?),
                    11 => drop(scope.from_js::<Option<u32>>(value)?),
                    12 => drop(scope.from_js::<f32>(value)?),
                    13 => drop((scope.as_f64(value), scope.as_bool(value), scope.as_utf16(value))),
                    14 => drop((scope.as_utf8_lossy(value), scope.type_of(value).name())),
                    _ => drop(scope.from_js::<Vec<Vec<u16>>>(value)?),
                }
            }
            11 => {
                let value = self.handle(u);
                let _ = self.scope.is_array(value)?;
                let _ = self.scope.typed_array_kind(value);
                match self.scope.promise_state(value)? {
                    PromiseState::Fulfilled(result) | PromiseState::Rejected(result) => self.push(result),
                    _ => {}
                }
            }
            12 => {
                let value = self.handle(u);
                let scope = &mut *self.scope;
                match below(u, 6) {
                    0 => drop(scope.array_buffer_bytes(value)?.len()),
                    1 => scope.array_buffer_bytes_mut(value)?.fill(0xA5),
                    2 => drop(scope.view_bytes(value)?.len()),
                    3 => scope.view_bytes_mut(value)?.fill(0x5A),
                    4 => drop(scope.typed_array_to_vec::<f64>(value)?),
                    _ => drop(scope.typed_array_to_vec::<u8>(value)?),
                }
            }
            13 => {
                let value = self.handle(u);
                let kind = pick(u, KINDS);
                let offset = pick(u, &[0, 1, 4, 8, usize::MAX]);
                let length = pick(u, &[None, Some(0), Some(1), Some(1 << 20), Some(usize::MAX)]);
                let array = self.scope.new_typed_array(kind, value, offset, length)?;
                self.push(array);
            }
            14 => {
                let value = self.handle(u);
                let persistent = self.scope.persist(value)?;
                keep(&mut self.kept.persistents, (self.slot, persistent), u);
            }
            15 => {
                // Possibly another engine's.
                if !self.kept.persistents.is_empty() {
                    let index = below(u, self.kept.persistents.len());
                    let value = self.scope.load(&self.kept.persistents[index].1)?;
                    self.push(value);
                }
            }
            16 => {
                let value = self.handle(u);
                let stored = self.scope.store(value);
                keep(&mut self.kept.stored, stored, u);
            }
            17 => {
                // Possibly another engine's, or dead.
                if !self.kept.stored.is_empty() {
                    let stored = self.kept.stored[below(u, self.kept.stored.len())];
                    let value = self.scope.load(stored)?;
                    self.push(value);
                }
            }
            18 => {
                let bytes = pick(u, &[0, 1, 4096, 1 << 20, 15 << 20, usize::MAX, usize::MAX / 2]);
                let charge = self.scope.charge_bytes(bytes)?;
                keep(&mut self.kept.charges, (self.slot, charge), u);
            }
            19 => {
                // Possibly another engine's resolver.
                if !self.kept.resolvers.is_empty() {
                    let index = below(u, self.kept.resolvers.len());
                    let resolver = self.kept.resolvers.swap_remove(index);
                    let value = self.handle(u);
                    if chance(u, 50) {
                        self.scope.resolve(resolver, value)?;
                    } else {
                        self.scope.reject(resolver, value)?;
                    }
                }
            }
            20 => {
                let value = self.handle(u);
                let error = match below(u, 3) {
                    0 => self.scope.throw(value),
                    1 => self.scope.throw_error(pick(u, NAMES)),
                    _ => self.scope.throw_type_error(pick(u, NAMES)),
                };
                if chance(u, 60) {
                    if let Err(thrown) = self.scope.catch::<()>(Err(error))? {
                        self.push(thrown);
                    }
                } else {
                    return Err(error);
                }
            }
            21 => self.scope.check_interrupt()?,
            22 if depth < 3 => {
                let imports = [self.handle(u), self.handle(u)];
                let slot = self.slot;
                let kept = &mut *self.kept;
                if chance(u, 50) {
                    self.scope.with_scope(imports, |inner, [a, b]| {
                        let mut calls = ScopeCalls { scope: inner, handles: vec![a, b], slot, kept };
                        let _ = calls.step(u, depth + 1);
                        calls.step(u, depth + 1)
                    })?;
                } else {
                    let value = self.scope.with_scope_escape(imports, |inner, [a, b]| {
                        let mut calls = ScopeCalls { scope: inner, handles: vec![a, b], slot, kept };
                        calls.step(u, depth + 1)?;
                        Ok(calls.handles[below(u, calls.handles.len())])
                    })?;
                    self.push(value);
                }
            }
            23 => {
                let value = self.handle(u);
                self.scope.define_global(pick(u, NAMES), value)?;
            }
            24 => {
                let value = self.handle(u);
                let values = vec![self.scope.store(value)];
                let object = self.scope.new_host_object(Holder { values, _charge: None })?;
                self.push(object);
                let other = self.handle(u);
                let _ = self.scope.try_host_data::<Holder>(other).map(|holder| holder.values.len());
                let _ = self.scope.host_data_mut::<Counter>(other)?;
                let _ = self.scope.host_data::<Holder>(other)?;
            }
            25 => {
                let object = self.handle(u);
                let function = if chance(u, 50) {
                    self.scope.new_raw_function("f", 1, |scope, call| {
                        let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
                        scope.call::<Handle<'_>>(value, call.this, ())
                    })?
                } else {
                    self.scope.new_function("g", |a: Option<f64>, b: Vec<String>| {
                        if b.len() > 3 { Err(format!("{} strings", b.len())) } else { Ok(a.unwrap_or(-0.0)) }
                    })?
                };
                self.scope.define_method(object, "m", function)?;
                self.push(function);
            }
            26 => {
                let class = if chance(u, 50) {
                    self.scope.class::<Counter>()?
                } else {
                    self.scope.class::<Holder>()?
                };
                self.push(class);
            }
            _ => {
                let _ = self.scope.new_error(pick(u, NAMES)).and_then(|error| {
                    let error = self.scope.throw(error);
                    self.scope.catch::<()>(Err(error))
                });
            }
        }
        Ok(())
    }
}
