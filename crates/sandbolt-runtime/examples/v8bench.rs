//! Runs the V8 suite's script with the pilot's heap and stack limits.

#![deny(unsafe_code)]

use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};

fn main() {
    let path = std::env::args().nth(1).expect("usage: v8bench FILE");
    let source = std::fs::read_to_string(&path).expect("read the script");
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 2 << 30,
        stack_bytes: 8 << 20,
    })
    .expect("create the engine");
    engine.set_print_callback(Box::new(|line| println!("{line}")));
    let options = EvalOptions::default().with_filename(&path);
    if let Err(error) = engine.eval(&source, options) {
        eprintln!("{path}: {error:?}");
        std::process::exit(1);
    }
    engine.run_jobs().expect("run jobs");
    #[cfg(feature = "dispatch-count")]
    {
        let [fast, raw, slot, runs, misses, edges] = sandbolt_runtime::dispatch_counts();
        eprintln!(
            "dispatches fast {fast} raw {raw} slot {slot} total {} region-runs {runs} misses {misses} edges {edges}",
            fast + raw + slot
        );
    }
    #[cfg(feature = "ctor-counts")]
    {
        drop(engine);
        sandbolt_runtime::ctor_count::write(std::io::stderr().lock()).unwrap();
    }
}
