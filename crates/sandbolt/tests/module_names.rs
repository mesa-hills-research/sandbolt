//! A module's name is its identity in an engine. A host evaluation of a name
//! the engine already holds fails and runs nothing, and imports of that name
//! keep giving the one module.

use sandbolt::{Engine, EngineError, EvalOptions, ModuleSource};

fn files(name: &str) -> Result<ModuleSource, String> {
    match name {
        "lib.js" => Ok(ModuleSource::js(
            "globalThis.lib = 'from the loader'; export const from = 'loader';",
        )),
        other => Err(format!("no module {other}")),
    }
}

fn read(engine: &mut Engine, expression: &str) -> String {
    engine
        .eval_to_string(expression, EvalOptions::default())
        .unwrap()
}

fn already_loaded(name: &str) -> EngineError {
    EngineError::Failed(format!("a module named {name:?} is already loaded"))
}

#[test]
fn a_second_module_under_a_name_fails_and_runs_nothing() {
    let mut engine = Engine::new().unwrap();
    engine
        .eval_module::<()>(
            "plugin.js",
            "globalThis.version = 1; export const version = 1;",
        )
        .unwrap();
    let reload = engine.eval_module::<()>("plugin.js", "globalThis.version = 2;");
    assert_eq!(reload, Err(already_loaded("plugin.js")));
    assert_eq!(read(&mut engine, "version"), "1");

    let broken = engine.eval_module::<()>("plugin.js", "export const = ;");
    assert_eq!(broken, Err(already_loaded("plugin.js")));

    let mut read_called = false;
    let reread = engine.eval_module_with("plugin.js", "globalThis.version = 3;", |_, _| {
        read_called = true;
        Ok(())
    });
    assert_eq!(reread, Err(already_loaded("plugin.js")));
    assert!(!read_called);
    assert_eq!(read(&mut engine, "version"), "1");
}

#[test]
fn imports_of_a_held_name_keep_giving_the_first_module() {
    let mut engine = Engine::new().unwrap();
    engine
        .eval_module::<()>("plugin.js", "export const version = 1;")
        .unwrap();
    engine
        .eval_module::<()>("plugin.js", "export const version = 2;")
        .unwrap_err();
    let version = engine.eval_module_with(
        "main.js",
        "import { version } from 'plugin.js'; export { version };",
        |scope, exports| scope.get::<u32>(exports, "version"),
    );
    assert_eq!(version, Ok(1));
}

#[test]
fn a_module_that_threw_keeps_its_name() {
    let mut engine = Engine::new().unwrap();
    let broken = engine.eval_module::<()>("job.js", "throw new Error('typo');");
    assert!(
        matches!(broken, Err(EngineError::Thrown(ref exception)) if exception.message == "typo"),
        "{broken:?}"
    );
    let fixed = engine.eval_module::<()>("job.js", "globalThis.done = true;");
    assert_eq!(fixed, Err(already_loaded("job.js")));
    assert_eq!(read(&mut engine, "typeof done"), "undefined");
}

#[test]
fn a_module_that_failed_to_link_frees_its_name() {
    let mut engine = Engine::new().unwrap();
    let missing = engine.eval_module::<()>("main.js", "import 'nowhere';");
    assert!(
        matches!(missing, Err(EngineError::Thrown(_))),
        "{missing:?}"
    );
    let syntax = engine.eval_module::<()>("main.js", "export const = 1;");
    assert!(matches!(syntax, Err(EngineError::Thrown(_))), "{syntax:?}");
    engine
        .eval_module::<()>("main.js", "globalThis.ran = true;")
        .unwrap();
    assert_eq!(read(&mut engine, "ran"), "true");
}

#[test]
fn a_host_module_cannot_take_a_loaded_name() {
    let mut engine = Engine::builder().module_loader(files).build().unwrap();
    engine
        .eval_module::<()>("main.js", "import 'lib.js';")
        .unwrap();
    let host = engine.eval_module::<()>("lib.js", "globalThis.lib = 'from the host';");
    assert_eq!(host, Err(already_loaded("lib.js")));
    assert_eq!(read(&mut engine, "lib"), "from the loader");
}

#[test]
fn a_module_finishes_its_top_level_await_before_it_returns() {
    let mut engine = Engine::new().unwrap();
    let source = "globalThis.late = await Promise.resolve(5); export const early = 1;";
    let early = engine.eval_module_with("tla.js", source, |scope, exports| {
        scope.get::<u32>(exports, "early")
    });
    assert_eq!(early, Ok(1));
    assert_eq!(read(&mut engine, "late"), "5");

    let failed = engine.eval_module::<()>("rejects.js", "await Promise.reject(new Error('tla'));");
    assert!(
        matches!(failed, Err(EngineError::Thrown(ref exception)) if exception.message == "tla"),
        "{failed:?}"
    );
    engine.run_jobs().unwrap();
}

#[test]
fn scripts_under_one_name_each_run() {
    let mut engine = Engine::new().unwrap();
    let options = || EvalOptions::default().with_filename("same.js");
    engine.eval("globalThis.n = 1;", options()).unwrap();
    engine.eval("globalThis.n += 1;", options()).unwrap();
    assert_eq!(read(&mut engine, "n"), "2");
}

#[test]
fn a_cycle_that_fails_to_link_drops_every_module_it_loaded() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use sandbolt::ModuleLoader;

    #[derive(Default)]
    struct Cycle {
        loads_of_a: AtomicU32,
        attempts_of_missing: AtomicU32,
    }

    impl ModuleLoader for Cycle {
        fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
            match name {
                "a" => {
                    self.loads_of_a.fetch_add(1, Ordering::Relaxed);
                    Ok(ModuleSource::js(
                        "import { b } from 'main.js'; import 'missing'; export const a = 1;",
                    ))
                }
                "missing" if self.attempts_of_missing.fetch_add(1, Ordering::Relaxed) > 0 => {
                    Ok(ModuleSource::js(""))
                }
                other => Err(format!("no module {other}")),
            }
        }
    }

    let cycle = Arc::new(Cycle::default());
    let mut engine = Engine::builder()
        .module_loader(cycle.clone())
        .build()
        .unwrap();
    let source = "import { a } from 'a'; export const b = 2; export const sum = a + b;";
    let first = engine.eval_module::<()>("main.js", source);
    assert!(matches!(first, Err(EngineError::Thrown(_))), "{first:?}");
    let sum = engine.eval_module_with("main.js", source, |scope, exports| {
        scope.get::<u32>(exports, "sum")
    });
    assert_eq!(sum, Ok(3));
    assert_eq!(cycle.loads_of_a.load(Ordering::Relaxed), 2);
}
