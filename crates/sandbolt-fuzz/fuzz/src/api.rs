//! Sequences of calls to the embedding API, for the `api_calls` target.
//!
//! The input is split at every `0xFF` byte, and each piece becomes one call
//! on a small world of up to three engines and the values that outlive a
//! scope: persistents, stored values, promise resolvers, heap charges and
//! compiled scripts. Those are shared across engines on purpose, so a value
//! from one engine is often handed to another, which must refuse it with an
//! error. A careless embedder is simulated too. After a call fails, the
//! next one sometimes runs without taking the pending exception.
//!
//! Every call is a method of [`World`] listed in [`World::step`], and every
//! call inside a scope is listed in [`ScopeCalls::step`], so the lists follow
//! the API by editing one match each. Two calls the API documents as panics
//! are never made: merging heap charges of different engines, and polling
//! a promise future after it returned `Ready`.

use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arbitrary::{Arbitrary, Unstructured};
use sandbolt::{
    Clock, CompiledScript, Engine, EvalOptions, FixedClock, Handle, HeapCharge, HostData,
    JsResult, ModuleExports, ModuleLoader, ModuleRequest, Persistent, PromiseResolver,
    PropertyDescriptor, ResolvedModule, Scope, Stored, SyntheticModule, Tracer, TypedArrayKind,
};

/// The byte that separates calls in the input.
pub const SEPARATOR: u8 = 0xFF;
/// Calls past this many are ignored.
pub const MAX_CALLS: usize = 48;
const MAX_ENGINES: usize = 3;
const MAX_KEPT: usize = 24;
/// Host bytes the calls may hold at once. Engines' heaps are capped at
/// 16 MiB here, apart from one choice of no cap, which the scripts below
/// never fill.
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

/// Scripts that end by themselves. Several use the host functions that
/// [`install_host_functions`] defines, which may be missing.
const SCRIPTS: &[&str] = &[
    "1 + 1",
    "globalThis.x = {a: [1, 2, 3], b: 'str', c: new Uint8Array(8), d: new ArrayBuffer(8, {maxByteLength: 64})}",
    "host_call((a, b) => a + b, 1, 2)",
    "host_call(function f(n) { return n > 0 ? host_call(f, n - 1) : 0; }, 2000)",
    "globalThis.p = host_promise(1); p.then((v) => { globalThis.r = v; })",
    "host_charge(1 << 20)",
    "for (let i = 0; i < 64; i++) host_charge(1 << 16)",
    "globalThis.h = host_object({x: [1, 2]}); new Array(1e4).fill({}); host_load(h)",
    "var b = new ArrayBuffer(16, {maxByteLength: 64}); var u = new Uint8Array(b); host_poke(u); b.resize(0); host_poke(u); host_bytes(b)",
    "var b = new ArrayBuffer(8); var c = b.transfer(); host_bytes(b); host_bytes(c)",
    "host_keys(new Proxy({}, {ownKeys() { return ['a', 'b', 'a']; }}))",
    "host_throw(new Error('x'))",
    "host_utf16('a\\uD800b')",
    "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5)",
    "new Date().toISOString() + Temporal.Now.instant() + performance.now() + Date.now()",
    "new Intl.DateTimeFormat().format(0) + new Intl.NumberFormat().format(1e21)",
    "import('m:a').then((m) => { globalThis.m = m; })",
    "import('m:synthetic').then((m) => m.add(1, 2))",
    "import('m:missing').catch((e) => e)",
    "import('m:json', {with: {type: 'json'}})",
    "host_define(globalThis, 'g', () => host_call(() => 1)); g",
    "host_with_scope(() => [1, 2, 3])",
    "new Promise((r) => r(host_promise(2))).then(() => host_state())",
    "host_typed(1, new ArrayBuffer(16), 4, 2)",
    "host_typed(9, new SharedArrayBuffer(16), 8, 1)",
    "host_vec([1, 2, {valueOf() { return 3; }}])",
    "host_vec({length: 2 ** 32 - 1})",
    "JSON.stringify(host_object(globalThis))",
    "(async () => { for await (const v of [host_promise(3)]) {} })()",
    "queueMicrotask(() => host_call(() => { throw 1; }))",
    "new FinalizationRegistry(() => host_state()).register({}, 1)",
    "new WeakRef({}); [].concat(new Array(1e5))",
    "host_to_string({toString() { return host_to_string(this); }})",
    "host_construct(class { constructor(a) { this.a = a; } }, 1)",
    "host_construct(host_call)",
    "Error.stackTraceLimit = 1e9; new Error('deep').stack",
    "Math.random() + crypto?.getRandomValues?.(new Uint8Array(4))",
    "var o = {}; for (let i = 0; i < 1000; i++) o['k' + i] = i; host_keys(o)",
    "host_get(globalThis, 'x')",
    "host_check(); 1",
    "print?.('x')",
];

/// Scripts that run until something stops them.
const ENDLESS: &[&str] = &[
    "for (;;) {}",
    "for (;;) host_check()",
    "while (true) new Uint8Array(1024)",
    "for (;;) host_call(() => 1)",
    "let s = ''; for (;;) s += 'x'",
    "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)",
    "(async () => { for (;;) await null; })()",
    "for (;;) { try { host_throw(1); } catch {} }",
    "/(a*)*b/.exec('a'.repeat(40))",
    "for (;;) JSON.parse('[' + '1,'.repeat(1000) + '1]')",
];

/// Module sources, run with the module flag.
const MODULES: &[&str] = &[
    "import { add, version } from 'm:synthetic'; globalThis.out = add(2, 3) + version;",
    "import data from 'm:json' with { type: 'json' }; globalThis.out = data;",
    "import * as a from 'm:a'; globalThis.out = a;",
    "export * from 'm:deep-0';",
    "await host_promise(1); export const x = 1;",
    "import 'm:self';",
    "import text from 'm:text' with { type: 'text' }; text.length",
    "import bytes from 'm:bytes' with { type: 'bytes' }; bytes.byteLength",
    "import.meta.url + import.meta.extra",
    "import { nope } from 'm:synthetic';",
    "import 'm:throws';",
    "export default await import('m:a');",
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
    scripts: Vec<CompiledScript>,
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
                let _ = crate::planted::install(engine);
                let _ = engine.eval(&format!("{name}()"), EvalOptions::default());
            });
        }
        match below(u, 30) {
            0 => self.new_engine(u),
            1 => self.drop_engine(u),
            2..=4 => self.eval(u),
            5 => self.eval_module(u),
            6 => self.with_engine(u, |engine, _| {
                let _ = engine.run_jobs();
            }),
            7 => self.with_engine(u, |engine, _| engine.collect_garbage()),
            8 => self.interrupt_before(u),
            9 => self.interrupt_during(u),
            10 => self.with_engine(u, |engine, _| engine.clear_interrupt()),
            11 => self.interrupt_handler(u),
            12 => self.set_clock(u),
            13 => self.time_zone(u),
            14 => self.locale(u),
            15 => self.with_engine(u, |engine, u| engine.set_can_block(chance(u, 50))),
            16 => self.with_engine(u, |engine, _| engine.set_module_loader(Arc::new(Loader))),
            17 => self.with_engine(u, |engine, _| {
                let _ = engine.scope(install_host_functions);
            }),
            18 => self.compile(u),
            19 => self.execute(u),
            20..=23 => self.scope(u),
            24 => self.await_promise(u),
            25 => self.change_charge(u),
            26 => self.settle_from_thread(u),
            27 => self.forget(u),
            28 => self.host_bridge(u),
            _ => self.with_engine(u, |engine, u| {
                engine.set_state(Counter(0));
                let _ = (engine.heap_used(), engine.heap_limit(), engine.out_of_memory_count());
                let _ = (engine.has_pending_async_waits(), engine.can_block());
                if chance(u, 30) {
                    let _ = engine.call_global("host_call", "1");
                }
            }),
        }
    }

    /// An engine with limits from the input, in a free slot or in place of
    /// an old one.
    fn new_engine(&mut self, u: &mut Unstructured) {
        let mut builder = Engine::builder()
            .heap_limit(pick(u, HEAPS))
            .stack_limit(pick(u, STACKS))
            .random_seed(u64::arbitrary(u).unwrap_or(0));
        if chance(u, 30) {
            builder = builder.time_zone(pick(u, ZONES));
        }
        if chance(u, 30) {
            builder = builder.locale(pick(u, LOCALES));
        }
        if chance(u, 30) {
            builder = builder.clock(clock(u));
        }
        let Ok(engine) = builder.build() else {
            return;
        };
        if self.engines.len() < MAX_ENGINES {
            self.engines.push(Some(engine));
        } else {
            let slot = below(u, self.engines.len());
            self.engines[slot] = Some(engine);
        }
    }

    fn drop_engine(&mut self, u: &mut Unstructured) {
        if !self.engines.is_empty() {
            let slot = below(u, self.engines.len());
            self.engines[slot] = None;
        }
    }

    /// Runs `call` on an engine the input picks, making a default one if
    /// there is none. The engine is taken out of its slot meanwhile, so the
    /// call may use the kept values.
    fn with_engine(&mut self, u: &mut Unstructured, call: impl FnOnce(&mut Engine, &mut Unstructured)) {
        self.with_engine_kept(u, |engine, _, _, u| call(engine, u));
    }

    fn with_engine_kept(
        &mut self,
        u: &mut Unstructured,
        call: impl FnOnce(&mut Engine, usize, &mut Kept, &mut Unstructured),
    ) {
        let live: Vec<usize> =
            (0..self.engines.len()).filter(|&slot| self.engines[slot].is_some()).collect();
        let slot = if live.is_empty() {
            let Ok(engine) = Engine::builder().heap_limit(16 << 20).random_seed(1).build() else {
                return;
            };
            if self.engines.len() < MAX_ENGINES {
                self.engines.push(Some(engine));
                self.engines.len() - 1
            } else {
                let slot = below(u, self.engines.len());
                self.engines[slot] = Some(engine);
                slot
            }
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
        self.with_engine(u, |engine, u| {
            let source = pick(u, SCRIPTS);
            let options = EvalOptions::default()
                .with_filename("api.js")
                .with_strict(chance(u, 20))
                .with_annex_b(!chance(u, 10));
            match below(u, 3) {
                0 => {
                    let _ = engine.eval(source, options);
                }
                1 => {
                    let _ = engine.eval_to_string(source, options);
                }
                _ => {
                    let _ = engine.eval_with(source, options, |scope, value| {
                        let _ = scope.to_string(value);
                        let _ = scope.from_js::<Vec<f64>>(value);
                        scope.persist(value)
                    });
                }
            }
            if chance(u, 50) {
                let _ = engine.run_jobs();
            }
        });
    }

    fn eval_module(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            let source = pick(u, MODULES);
            let options = EvalOptions::default().with_filename("main.mjs").with_module(true);
            let _ = engine.eval(source, options);
            let _ = engine.run_jobs();
        });
    }

    fn interrupt_before(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            engine.interrupt_handle().interrupt();
            if chance(u, 70) {
                let _ = engine.eval(pick(u, SCRIPTS), EvalOptions::default());
            }
            if chance(u, 50) {
                let _ = engine.scope(|scope| scope.check_interrupt());
            }
        });
    }

    /// Starts a script that never ends by itself and stops it from another
    /// thread. An engine that ignores the stop hangs, which libFuzzer's
    /// `-timeout` reports.
    fn interrupt_during(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            engine.clear_interrupt();
            let handle = engine.interrupt_handle();
            let delay = Duration::from_micros(u64::from(u8::arbitrary(u).unwrap_or(0)) * 20);
            let stopper = std::thread::spawn(move || {
                std::thread::sleep(delay);
                handle.interrupt();
            });
            let source = pick(u, ENDLESS);
            let _ = engine.eval(source, EvalOptions::default());
            let _ = engine.run_jobs();
            let _ = stopper.join();
            if chance(u, 70) {
                engine.clear_interrupt();
            }
        });
    }

    fn interrupt_handler(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            let handler: Option<sandbolt::InterruptHandler> = match below(u, 3) {
                0 => None,
                1 => Some(Box::new(|| false)),
                _ => {
                    let mut calls = 0u32;
                    let limit = u32::from(u8::arbitrary(u).unwrap_or(0));
                    Some(Box::new(move || {
                        calls += 1;
                        calls > limit
                    }))
                }
            };
            engine.set_interrupt_handler(handler);
            if chance(u, 60) {
                let _ = engine.eval(pick(u, SCRIPTS), EvalOptions::default());
            }
        });
    }

    fn set_clock(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            engine.set_clock(clock(u));
            let _ = engine.eval(
                "[Date.now(), performance.now(), Temporal.Now.instant().epochNanoseconds]",
                EvalOptions::default(),
            );
        });
    }

    fn time_zone(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            if chance(u, 20) {
                engine.clear_time_zone();
            } else {
                let _ = engine.set_time_zone(pick(u, ZONES));
            }
            let _ = engine.eval(
                "new Date(2020, 2, 8, 2, 30).toString() + Temporal.Now.zonedDateTimeISO()",
                EvalOptions::default(),
            );
        });
    }

    fn locale(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            if chance(u, 20) {
                engine.clear_locale();
            } else {
                let _ = engine.set_locale(pick(u, LOCALES));
            }
            let _ = engine.eval(
                "new Intl.Collator().compare('a', 'b') + (1e6).toLocaleString() + new Date(0).toLocaleString()",
                EvalOptions::default(),
            );
        });
    }

    fn compile(&mut self, u: &mut Unstructured) {
        let module = chance(u, 30);
        let source = if module { pick(u, MODULES) } else { pick(u, SCRIPTS) };
        let options = EvalOptions::default().with_module(module);
        if let Ok(script) = CompiledScript::compile(source, options) {
            keep(&mut self.kept.scripts, script, u);
        }
    }

    /// Runs a compiled script in an engine other than the one it may have
    /// run in before.
    fn execute(&mut self, u: &mut Unstructured) {
        if self.kept.scripts.is_empty() {
            return self.compile(u);
        }
        self.with_engine_kept(u, |engine, slot, kept, u| {
            let script = kept.scripts[below(u, kept.scripts.len())].clone();
            if chance(u, 50) {
                let _ = engine.execute(&script);
            } else {
                let result = engine.execute_with(&script, |scope, value| scope.persist(value));
                if let Ok(persistent) = result {
                    keep(&mut kept.persistents, (slot, persistent), u);
                }
            }
            let _ = engine.run_jobs();
        });
    }

    fn scope(&mut self, u: &mut Unstructured) {
        self.with_engine_kept(u, |engine, slot, kept, u| {
            let _ = engine.scope(|scope| ScopeCalls::new(scope, slot, kept)?.run(u, 0));
            if chance(u, 30) {
                let _ = engine.run_jobs();
            }
        });
    }

    /// Polls a future for a kept promise a few times, perhaps in an engine
    /// the promise doesn't belong to, then drops it.
    fn await_promise(&mut self, u: &mut Unstructured) {
        self.with_engine_kept(u, |engine, _, kept, u| {
            if kept.persistents.is_empty() {
                return;
            }
            let index = below(u, kept.persistents.len());
            let (_, persistent) = kept.persistents.swap_remove(index);
            let polls = 1 + below(u, 4);
            let mut future = std::pin::pin!(
                engine.await_promise(persistent, |scope, value| scope.to_string(value))
            );
            let mut context = Context::from_waker(Waker::noop());
            for _ in 0..polls {
                if future.as_mut().poll(&mut context).is_ready() {
                    break;
                }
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
        match below(u, 4) {
            0 => kept.persistents.clear(),
            1 => kept.stored.clear(),
            2 => kept.resolvers.clear(),
            _ => kept.scripts.clear(),
        }
    }

    fn host_bridge(&mut self, u: &mut Unstructured) {
        self.with_engine(u, |engine, u| {
            let reply = pick(u, &["", "{}", "\u{D7FF}", "x".repeat(4).leak()]);
            let _ = engine.install_host_bridge(Box::new(move |_| reply.to_owned()));
            let _ = engine.call_global(pick(u, &["host", "__host", "eval", "print"]), "{\"a\":1}");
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
            let seconds = pick(u, &[1u64, 8_640_000_000_000, 8_640_000_000_001, u64::MAX / 4, 253_402_300_800]);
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

/// Engine state a host keeps.
struct Counter(u64);
impl HostData for Counter {}

/// Host data holding JavaScript values, which it traces.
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
}

/// Modules for every kind of resolution, including failures, cycles and a
/// chain deeper than a careful host would allow.
struct Loader;

impl ModuleLoader for Loader {
    fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
        let specifier = request.specifier();
        let name = specifier.to_owned();
        let source = |text: &str| Ok(ResolvedModule::Source { name: name.clone(), source: text.to_owned() });
        match specifier {
            "m:a" => source("import * as b from 'm:b'; export const a = 1; export { b };"),
            "m:b" => source("import { a } from 'm:a'; export const b = () => a;"),
            "m:self" => source("import 'm:self'; export const me = 1;"),
            "m:throws" => source("throw new Error('module');"),
            "m:json" => Ok(ResolvedModule::Json { name, source: "{\"a\": [1, 2, {\"b\": null}]}".into() }),
            "m:text" => Ok(ResolvedModule::Text { name, text: "\u{D7FF}text".into() }),
            "m:bytes" => Ok(ResolvedModule::Bytes { name, bytes: vec![0, 1, 2, 255] }),
            "m:synthetic" => Ok(ResolvedModule::Synthetic {
                name,
                module: SyntheticModule::new(|scope, exports: &mut ModuleExports<'_>| {
                    let add = scope.new_function("add", 2, |scope, call| {
                        let a: f64 = scope.arg(call.args, 0)?;
                        let b: f64 = scope.arg(call.args, 1)?;
                        scope.to_js(a + b)
                    })?;
                    exports.export(scope, "add", add)?;
                    exports.export(scope, "version", "1.0")?;
                    exports.export(scope, "default", vec![1.0, 2.0])
                }),
            }),
            _ => match specifier.strip_prefix("m:deep-").and_then(|n| n.parse::<u32>().ok()) {
                Some(n) if n < 5000 => source(&format!("export * from 'm:deep-{}'; export const d{n} = {n};", n + 1)),
                Some(_) => source("export const end = 1;"),
                None => Err(format!("no module {specifier}")),
            },
        }
    }

    fn import_meta<'s>(&self, scope: &mut Scope<'s>, module: &str, meta: Handle<'s>) -> JsResult<()> {
        let length = module.len() as f64;
        scope.set(meta, "extra", length)
    }
}

/// Defines globals that call back into the engine, hold host data, charge
/// the heap and settle promises from other threads.
fn install_host_functions(scope: &mut Scope<'_>) -> JsResult<()> {
    let host_call = scope.new_function("host_call", 1, |scope, call| {
        let function = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let this = scope.undefined()?;
        let rest: Vec<_> = call.args.iter().skip(1).collect();
        scope.call(function, this, &rest)
    })?;
    scope.define_global("host_call", host_call)?;
    let charge = scope.new_function("host_charge", 1, |scope, call| {
        let bytes: f64 = scope.arg(call.args, 0)?;
        let charge = scope.charge_bytes(bytes as usize)?;
        scope.new_host_object(None, Holder { values: Vec::new(), _charge: Some(charge) })
    })?;
    scope.define_global("host_charge", charge)?;
    let promise = scope.new_function("host_promise", 1, |scope, call| {
        let value: f64 = scope.arg(call.args, 0).unwrap_or(0.0);
        let (promise, resolver) = scope.new_promise()?;
        std::thread::spawn(move || resolver.resolve(value));
        Ok(promise)
    })?;
    scope.define_global("host_promise", promise)?;
    let object = scope.new_function("host_object", 1, |scope, call| {
        let values = call.args.iter().map(|value| scope.store(value)).collect();
        scope.new_host_object(None, Holder { values, _charge: None })
    })?;
    scope.define_global("host_object", object)?;
    let load = scope.new_function("host_load", 1, |scope, call| {
        let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let first = scope.host_data::<Holder>(object)?.values.first().copied();
        match first {
            Some(stored) => scope.load(stored),
            None => scope.undefined(),
        }
    })?;
    scope.define_global("host_load", load)?;
    let bytes = scope.new_function("host_bytes", 1, |scope, call| {
        let buffer = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let length = scope.array_buffer_bytes(buffer)?.len();
        scope.to_js(length)
    })?;
    scope.define_global("host_bytes", bytes)?;
    let poke = scope.new_function("host_poke", 1, |scope, call| {
        let view = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        for byte in scope.view_bytes_mut(view)? {
            *byte = byte.wrapping_add(1);
        }
        scope.undefined()
    })?;
    scope.define_global("host_poke", poke)?;
    let keys = scope.new_function("host_keys", 1, |scope, call| {
        let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let keys = scope.own_keys(object)?;
        scope.new_array_from(&keys)
    })?;
    scope.define_global("host_keys", keys)?;
    let throw = scope.new_function("host_throw", 1, |scope, call| {
        let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        Err(scope.throw(value))
    })?;
    scope.define_global("host_throw", throw)?;
    let utf16 = scope.new_function("host_utf16", 1, |scope, call| {
        let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let mut units = scope.as_utf16(value).unwrap_or_default();
        units.reverse();
        scope.new_utf16(&units)
    })?;
    scope.define_global("host_utf16", utf16)?;
    let check = scope.new_function("host_check", 0, |scope, _| {
        scope.check_interrupt()?;
        scope.undefined()
    })?;
    scope.define_global("host_check", check)?;
    let state = scope.new_function("host_state", 0, |scope, _| {
        if let Some(counter) = scope.state_mut::<Counter>() {
            counter.0 += 1;
        }
        scope.undefined()
    })?;
    scope.define_global("host_state", state)?;
    let get = scope.new_function("host_get", 2, |scope, call| {
        let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let key = call.args.get(1).map_or_else(|| scope.undefined(), Ok)?;
        scope.get::<Handle<'_>>(object, key)
    })?;
    scope.define_global("host_get", get)?;
    let define = scope.new_function("host_define", 3, |scope, call| {
        let object = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let name: String = scope.arg(call.args, 1)?;
        let getter = call.args.get(2).map_or_else(|| scope.undefined(), Ok)?;
        let descriptor = PropertyDescriptor::new().with_get(getter).with_configurable(true);
        scope.define_property(object, name, descriptor)?;
        scope.undefined()
    })?;
    scope.define_global("host_define", define)?;
    let construct = scope.new_function("host_construct", 1, |scope, call| {
        let function = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let rest: Vec<_> = call.args.iter().skip(1).collect();
        scope.construct(function, &rest)
    })?;
    scope.define_global("host_construct", construct)?;
    let typed = scope.new_function("host_typed", 4, |scope, call| {
        let kind: usize = scope.arg(call.args, 0)?;
        let buffer = call.args.get(1).map_or_else(|| scope.undefined(), Ok)?;
        let offset: usize = scope.arg(call.args, 2)?;
        let length: Option<usize> = scope.arg(call.args, 3)?;
        scope.new_typed_array(KINDS[kind % KINDS.len()], buffer, offset, length)
    })?;
    scope.define_global("host_typed", typed)?;
    let vec = scope.new_function("host_vec", 1, |scope, call| {
        let values: Vec<f64> = scope.arg(call.args, 0)?;
        scope.new_typed_array_from(&values)
    })?;
    scope.define_global("host_vec", vec)?;
    let to_string = scope.new_function("host_to_string", 1, |scope, call| {
        let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        let text = scope.to_string(value)?;
        scope.to_js(text)
    })?;
    scope.define_global("host_to_string", to_string)?;
    let with_scope = scope.new_function("host_with_scope", 1, |scope, call| {
        let function = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
        scope.with_scope_escape([function], |inner, [function]| {
            let this = inner.undefined()?;
            let value = inner.call(function, this, &[])?;
            let _ = inner.from_js::<Vec<String>>(value);
            Ok(value)
        })
    })?;
    scope.define_global("host_with_scope", with_scope)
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
            // A careful host takes the exception, and a careless one goes on.
            if last.is_err() && chance(u, 50) {
                let _ = self.scope.take_exception();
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
        match below(u, 27) {
            0 => {
                let value = match below(u, 12) {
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
                let value = self.scope.call(function, this, &args)?;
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
                    sandbolt::PromiseState::Fulfilled(result) | sandbolt::PromiseState::Rejected(result) => {
                        self.push(result)
                    }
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
                    let value = self.scope.load_persistent(&self.kept.persistents[index].1)?;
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
                let error = self.scope.throw(value);
                if chance(u, 60) {
                    if let Some(exception) = self.scope.take_exception()? {
                        self.push(exception);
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
                let object = self.scope.new_host_object(None, Holder { values, _charge: None })?;
                self.push(object);
                let other = self.handle(u);
                let _ = self.scope.try_host_data::<Holder>(other).map(|holder| holder.values.len());
                let _ = self.scope.host_data_mut::<Counter>(other)?;
            }
            25 => {
                let object = self.handle(u);
                let function = self.scope.new_function("f", 1, |scope, call| {
                    let value = call.args.get(0).map_or_else(|| scope.undefined(), Ok)?;
                    let this = call.this;
                    scope.call(value, this, &[])
                })?;
                self.scope.define_method(object, "m", function)?;
                self.push(function);
            }
            _ => {
                let _ = install_host_functions(self.scope);
            }
        }
        Ok(())
    }
}
