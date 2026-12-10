//! Runs the V8 suite's script with the pilot's heap and stack limits.

#![deny(unsafe_code)]

use sandbolt_runtime::embed::{Engine, Source};

fn main() {
    let path = std::env::args().nth(1).expect("usage: v8bench FILE");
    let source = std::fs::read_to_string(&path).expect("read the script");
    let mut engine = Engine::builder()
        .heap_limit(2 << 30)
        .stack_limit(8 << 20)
        .build()
        .expect("create the engine");
    engine
        .scope(|scope| {
            let print = scope.new_raw_function("print", 1, |scope, call| {
                let mut line = String::new();
                for i in 0..call.args.len() {
                    if i != 0 {
                        line.push(' ');
                    }
                    line.push_str(&scope.to_string(call.args.get(i).unwrap())?);
                }
                println!("{line}");
                scope.undefined()
            })?;
            scope.define_global("print", print)
        })
        .expect("define print");
    if let Err(error) = engine.run(Source::new(source).name(&path)) {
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
