#![deny(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::time::Instant;

use sandbolt_runtime::internal::api::{
    EvalOptions, JsEngine, ModuleLoader, ModuleRequest, ResolvedModule,
};
use sandbolt_runtime::internal::object::{JsObject, ObjectData};
use sandbolt_runtime::internal::ops::call::construct;
use sandbolt_runtime::internal::ops::convert;
use sandbolt_runtime::internal::ops::property::get_property;
use sandbolt_runtime::internal::shape::Shape;
use sandbolt_runtime::internal::string::JsString;
use sandbolt_runtime::internal::{Abrupt, Args, EngineLimits, SANDBOX_PRELUDE, Value, ValueKind};

struct MicrobenchLoader;

impl ModuleLoader for MicrobenchLoader {
    fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
        let specifier = request.specifier();
        match specifier {
            "qjs:std" => Ok(ResolvedModule::Source {
                name: "qjs:std".into(),
                source: "export function open(_name, mode) { return mode === 'w' ? { puts() {}, close() {} } : null; } export function gc() {}".into(),
            }),
            "qjs:os" => Ok(ResolvedModule::Source {
                name: "qjs:os".into(),
                source: "export function now() { return Math.trunc(performance.now() * 1000); } export const cputime = undefined;".into(),
            }),
            other => Err(format!("unexpected module '{other}'")),
        }
    }
}

fn read_rss_kb() -> usize {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn print_memory_breakdown(label: &str, engine: &JsEngine) {
    let heap = engine.runtime().heap();
    let ledger_used = heap.ledger.used_bytes();
    let ledger_peak = heap.ledger.peak_bytes();
    println!("=== Memory Breakdown: {label} ===");
    println!(
        "  ledger used: {} B ({:.1} KB), peak: {} B ({:.1} KB), gc_threshold: {} B, collections: {}",
        ledger_used,
        ledger_used as f64 / 1024.0,
        ledger_peak,
        ledger_peak as f64 / 1024.0,
        heap.ledger.gc_threshold(),
        heap.collection_count()
    );
    println!(
        "  sizes: JsObject={} B, ObjectData={} B, Shape={} B, JsString={} B",
        size_of::<JsObject>(),
        size_of::<ObjectData>(),
        size_of::<Shape>(),
        size_of::<JsString>(),
    );
    macro_rules! arena_line {
        ($name:expr, $arena:expr, $ty:ty) => {{
            let live = $arena.len();
            let cap = $arena.capacity();
            // Slot<T> adds generation(2)+next_free(8)+mark(1)+Option tag (~16 B align)
            let est_slot = size_of::<Option<$ty>>() + 16;
            println!(
                "  arena {:<12}: live={:<6} cap={:<6} elem={}B est_cap_bytes={}B",
                $name,
                live,
                cap,
                size_of::<$ty>(),
                cap * est_slot
            );
        }};
    }
    arena_line!("objects", heap.objects, JsObject);
    arena_line!("shapes", heap.shapes, Shape);
    arena_line!("strings", heap.strings, JsString);
    arena_line!(
        "symbols",
        heap.symbols,
        sandbolt_runtime::internal::symbol::SymbolData
    );
    arena_line!(
        "bigints",
        heap.bigints,
        sandbolt_runtime::internal::heap::BigIntData
    );
    arena_line!(
        "bytecode",
        heap.bytecode,
        sandbolt_runtime::internal::vm::BytecodeFunc
    );
    arena_line!(
        "modules",
        heap.modules,
        sandbolt_runtime::internal::vm::ModuleRecord
    );
    arena_line!(
        "var_refs",
        heap.var_refs,
        sandbolt_runtime::internal::vm::VarRef
    );
    arena_line!(
        "accessors",
        heap.accessors,
        sandbolt_runtime::internal::object::Accessor
    );
    arena_line!(
        "coroutines",
        heap.coroutines,
        sandbolt_runtime::internal::vm::CoroutineState
    );
    arena_line!(
        "realms",
        heap.realms,
        sandbolt_runtime::internal::realm::Realm
    );

    let mut variant_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut obj_props_cap_bytes = 0usize;
    let mut obj_props_len_total = 0usize;
    let mut obj_props_nonempty = 0usize;
    for (_, obj) in heap.objects.iter() {
        let tag = match &obj.data {
            ObjectData::Ordinary(_) | ObjectData::OrdinarySpilled(_) => "Ordinary",
            ObjectData::NativeFunction(_) => "NativeFunction",
            ObjectData::BytecodeFunction(_) => "BytecodeFunction",
            ObjectData::Array(_) => "Array",
            ObjectData::Error(_) => "Error",
            ObjectData::BoundFunction(_) => "BoundFunction",
            ObjectData::RegExp(_) => "RegExp",
            ObjectData::Map(_) => "Map",
            ObjectData::Set(_) => "Set",
            ObjectData::Promise(_) => "Promise",
            _ => "Other",
        };
        *variant_counts.entry(tag).or_default() += 1;
        obj_props_cap_bytes +=
            obj.props_heap_capacity() * size_of::<sandbolt_runtime::internal::value::Value>();
        obj_props_len_total += obj.props().len();
        if !obj.props().is_empty() {
            obj_props_nonempty += 1;
        }
    }
    println!(
        "  objects detail: nonempty_props={obj_props_nonempty}, total_prop_len={obj_props_len_total}, props_vec_bytes={obj_props_cap_bytes} B"
    );
    println!("  object variants: {variant_counts:?}");

    let mut shape_props_bytes = 0usize;
    let mut shape_props_total = 0usize;
    let mut shape_small = 0usize;
    let mut shape_empty = 0usize;
    let mut shape_dict = 0usize;
    for (_, shape) in heap.shapes.iter() {
        shape_props_bytes +=
            shape.props.capacity() * size_of::<sandbolt_runtime::internal::shape::ShapeProp>();
        shape_props_total += shape.props.len();
        if shape.props.is_empty() {
            shape_empty += 1;
        } else if shape.props.len() <= 4 {
            shape_small += 1;
        }
        if shape.is_dictionary() {
            shape_dict += 1;
        }
    }
    println!(
        "  shapes detail: total={}, empty={shape_empty}, small(1..=4)={shape_small}, dict={shape_dict}, total_props={shape_props_total}, props_vec_bytes={shape_props_bytes} B",
        heap.shapes.len()
    );

    let mut str_bytes = 0usize;
    let mut str_le1 = 0usize;
    let mut str_le16 = 0usize;
    let mut str_le30 = 0usize;
    let mut str_gt30 = 0usize;
    let mut str_wide = 0usize;
    for (_, s) in heap.strings.iter() {
        let len = s.len() as usize;
        match s {
            JsString::Latin1 { data, .. } => str_bytes += data.capacity(),
            JsString::Utf16(data) => {
                str_bytes += data.capacity() * 2;
                str_wide += 1;
            }
            JsString::InlineUtf16 { .. } => str_wide += 1,
            JsString::InlineLatin1 { .. } | JsString::Slice { .. } | JsString::Rope { .. } => {}
        }
        if len <= 1 {
            str_le1 += 1;
        } else if len <= 16 {
            str_le16 += 1;
        } else if len <= 30 {
            str_le30 += 1;
        } else {
            str_gt30 += 1;
        }
    }
    println!(
        "  strings detail: total={}, buf_bytes={str_bytes} B, wide={str_wide}, len<=1:{str_le1}, 2..=16:{str_le16}, 17..=30:{str_le30}, >30:{str_gt30}",
        heap.strings.len()
    );
}

fn bench_shadow_realm() {
    let mut nanos = Vec::with_capacity(50);
    let mut bytes = Vec::with_capacity(50);
    for _ in 0..50 {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let realm = engine.default_realm();
        let (elapsed, retained) = engine.runtime_mut().with_scope(realm, |ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object)).unwrap();
            let key = ctx.intern_str("ShadowRealm").unwrap();
            let constructor = get_property(ctx, global, key).unwrap();
            let constructor = ctx.root(constructor).unwrap();
            ctx.collect();
            let before = ctx.heap().ledger.used_bytes();
            let start = Instant::now();
            let instance = construct(ctx, constructor, Args::empty(), constructor).unwrap();
            let elapsed = start.elapsed().as_nanos();
            let _instance = ctx.root(instance).unwrap();
            ctx.collect();
            (elapsed, ctx.heap().ledger.used_bytes() - before)
        });
        nanos.push(elapsed);
        bytes.push(retained);
    }
    nanos.sort_unstable();
    bytes.sort_unstable();
    println!(
        "ShadowRealm construction (n=50): p50={} B, {:.3} ms",
        bytes[25],
        nanos[25] as f64 / 1e6
    );
}

fn bench_startup_and_memory() {
    let mut fresh = JsEngine::new(EngineLimits::default()).unwrap();
    print_memory_breakdown("JsEngine::new (before GC)", &fresh);
    fresh.collect_garbage();
    print_memory_breakdown("JsEngine::new (after GC)", &fresh);

    let prelude = SANDBOX_PRELUDE;
    fresh
        .eval(
            prelude,
            EvalOptions {
                strict: true,
                filename: "prelude.js".into(),
                ..Default::default()
            },
        )
        .unwrap();
    print_memory_breakdown("JsEngine::new + sandbox prelude (before GC)", &fresh);
    fresh.collect_garbage();
    print_memory_breakdown("JsEngine::new + sandbox prelude (after GC)", &fresh);
    drop(fresh);

    // Measure JsEngine::new latency (median of 50)
    let mut new_times = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let e = JsEngine::new(EngineLimits::default()).unwrap();
        let dt = t0.elapsed().as_nanos();
        drop(e);
        new_times.push(dt);
    }
    new_times.sort_unstable();
    println!(
        "Startup JsEngine::new (n=50): p50={:.3} ms, min={:.3} ms, p95={:.3} ms",
        new_times[25] as f64 / 1e6,
        new_times[0] as f64 / 1e6,
        new_times[47] as f64 / 1e6,
    );

    // Measure JsEngine::new + prelude latency (median of 30)
    let mut prelude_times = Vec::with_capacity(30);
    for _ in 0..30 {
        let t0 = Instant::now();
        let mut e = JsEngine::new(EngineLimits::default()).unwrap();
        e.eval(
            prelude,
            EvalOptions {
                strict: true,
                filename: "prelude.js".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let dt = t0.elapsed().as_nanos();
        drop(e);
        prelude_times.push(dt);
    }
    prelude_times.sort_unstable();
    println!(
        "Startup JsEngine::new + sandbox prelude (n=30): p50={:.3} ms, min={:.3} ms, p95={:.3} ms",
        prelude_times[15] as f64 / 1e6,
        prelude_times[0] as f64 / 1e6,
        prelude_times[28] as f64 / 1e6,
    );

    // Measure RSS delta across 32 retained engines
    let rss_before = read_rss_kb();
    let mut engines = Vec::with_capacity(32);
    for _ in 0..32 {
        let mut e = JsEngine::new(EngineLimits::default()).unwrap();
        e.collect_garbage();
        engines.push(e);
    }
    let rss_after = read_rss_kb();
    let per_engine_kb = rss_after.saturating_sub(rss_before) as f64 / 32.0;
    println!(
        "RSS across 32 retained post-GC engines: before={rss_before} KB, after={rss_after} KB, delta={:.1} KB/engine",
        per_engine_kb
    );
    drop(engines);

    bench_first_use();
}

/// Globals whose objects may be created on first use, with the largest first.
const FIRST_USE: &[&str] = &[
    "Int8Array",
    "Date",
    "DOMException",
    "Promise",
    "Map",
    "Math",
    "ArrayBuffer",
    "Reflect",
    "JSON",
];

/// Times the first read of each global in `FIRST_USE` in a new engine, which
/// creates its objects when the engine makes them on first use.
fn bench_first_use() {
    for name in FIRST_USE {
        let mut times = Vec::with_capacity(50);
        for _ in 0..50 {
            let mut e = JsEngine::new(EngineLimits::default()).unwrap();
            let realm = e.default_realm();
            let elapsed = e
                .runtime_mut()
                .with_scope(realm, |ctx| {
                    let global = ctx.root(Value::object(ctx.realm().global_object))?;
                    let key = ctx.intern_str(name)?;
                    let t0 = Instant::now();
                    let value = get_property(ctx, global, key)?;
                    let elapsed = t0.elapsed().as_nanos();
                    assert!(value.as_object().is_some(), "{name} is not an object");
                    Ok::<_, Abrupt>(elapsed)
                })
                .unwrap();
            times.push(elapsed);
        }
        times.sort_unstable();
        println!(
            "First use of {name} (n=50): p50={:.4} ms, min={:.4} ms, p95={:.4} ms",
            times[25] as f64 / 1e6,
            times[0] as f64 / 1e6,
            times[47] as f64 / 1e6,
        );
    }
}

fn bench_gc_and_uri(test262_root: Option<&str>) {
    // 1. Transient spike + GC retention
    let mut e = JsEngine::new(EngineLimits::default()).unwrap();
    e.collect_garbage();
    let base_used = e.runtime().heap().ledger.used_bytes();
    let t0 = Instant::now();
    e.eval(
        "(() => { let arr = []; for (let i = 0; i < 100000; i++) arr.push({ a: i, b: 'k' + (i & 63) }); return arr.length; })()",
        EvalOptions::default(),
    )
    .unwrap();
    let spike_peak = e.runtime().heap().ledger.peak_bytes();
    let spike_before_gc = e.runtime().heap().ledger.used_bytes();
    e.collect_garbage();
    let spike_after_gc = e.runtime().heap().ledger.used_bytes();
    let dt = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "Transient 100k-object spike: time={dt:.1} ms, base={base_used} B, peak={spike_peak} B, before_gc={spike_before_gc} B, after_gc={spike_after_gc} B, objects(live/cap)={}/{}, strings(live/cap)={}/{}",
        e.runtime().heap().objects.len(),
        e.runtime().heap().objects.capacity(),
        e.runtime().heap().strings.len(),
        e.runtime().heap().strings.capacity(),
    );
    drop(e);

    // 2. Exhaustive decodeURI S15.1.3.1_A2.5_T1.js if test262_root is provided
    if let Some(root) = test262_root {
        let path = PathBuf::from(root).join("test/built-ins/decodeURI/S15.1.3.1_A2.5_T1.js");
        let sta = PathBuf::from(root).join("harness/sta.js");
        let assert_js = PathBuf::from(root).join("harness/assert.js");
        let hex_js = PathBuf::from(root).join("harness/decimalToHexString.js");
        if path.exists() {
            let mut e = JsEngine::new(EngineLimits::default()).unwrap();
            for h in [sta, assert_js, hex_js] {
                let src = fs::read_to_string(&h).unwrap();
                e.eval(&src, EvalOptions::default()).unwrap();
            }
            let src = fs::read_to_string(&path).unwrap();
            let t0 = Instant::now();
            e.eval(&src, EvalOptions::default()).unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            let peak = e.runtime().heap().ledger.peak_bytes();
            let used = e.runtime().heap().ledger.used_bytes();
            let gcs = e.runtime().heap().collection_count();
            println!(
                "decodeURI/S15.1.3.1_A2.5_T1.js: time={dt:.1} ms, peak={:.2} MB, final_used={:.2} MB, gcs={gcs}",
                peak as f64 / (1024.0 * 1024.0),
                used as f64 / (1024.0 * 1024.0),
            );
        }
    }
}

fn bench_microbench(path: &str, filter: &[String]) {
    let source = fs::read_to_string(path).expect("read microbench.js");
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(std::sync::Arc::new(MicrobenchLoader));
    engine
        .scope(|ctx| {
            let print = ctx.new_function("print", 1, |ctx, call| {
                use std::io::Write;
                let line = convert::to_string(ctx, call.args.get(0).unwrap())?;
                let ValueKind::String(id) = ctx.get(line).decode() else {
                    unreachable!("ToString gives a string")
                };
                let line: String = char::decode_utf16(ctx.heap().string_units(id))
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect();
                println!("{line}");
                let _ = std::io::stdout().flush();
                ctx.root(Value::UNDEFINED)
            })?;
            ctx.define_global("print", print)
        })
        .unwrap();
    let args_json = std::iter::once("microbench.js")
        .chain(filter.iter().map(String::as_str))
        .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(", ");
    engine
        .eval(
            &format!(
                "globalThis.console = {{ log(...a) {{ print(a.join(' ')); }} }}; globalThis.scriptArgs = [{args_json}];"
            ),
            EvalOptions::default(),
        )
        .unwrap();
    engine
        .eval(
            &source,
            EvalOptions {
                module: true,
                filename: "microbench.js".into(),
                ..Default::default()
            },
        )
        .unwrap();
    engine.run_jobs().unwrap();
    #[cfg(feature = "dispatch-count")]
    {
        let [fast, raw, slot, runs, misses, edges] = sandbolt_runtime::dispatch_counts();
        eprintln!(
            "dispatches fast {fast} raw {raw} slot {slot} total {} region-runs {runs} misses {misses} edges {edges}",
            fast + raw + slot
        );
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("memory") => {
            bench_startup_and_memory();
            bench_shadow_realm();
        }
        Some("gc") => bench_gc_and_uri(args.get(1).map(String::as_str)),
        Some("microbench") => {
            let path = args
                .get(1)
                .map(String::as_str)
                .unwrap_or("/box/data/quickjs-ref/tests/microbench.js");
            bench_microbench(path, &args[2..]);
        }
        _ => {
            eprintln!("usage: bench <memory | gc [test262_root] | microbench [path] [filters...]>");
            std::process::exit(2);
        }
    }
}
