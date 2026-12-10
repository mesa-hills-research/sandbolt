//! The promises the engine keeps for its module graph never count as unhandled rejections.

use std::sync::Arc;

use sandbolt::ModuleSource;
use sandbolt_runtime::internal::EngineLimits;
use sandbolt_runtime::internal::api::{EvalOptions, JsEngine};

fn modules(name: &str) -> Result<ModuleSource, String> {
    let source = match name {
        "waits" => "await Promise.resolve();",
        "throws" => "throw new Error('throws');",
        // It waits for "waits", then fails synchronously in "throws".
        "parent" => "import 'waits'; import 'throws';",
        other => return Err(format!("unknown module {other}")),
    };
    Ok(ModuleSource::js(source))
}

fn run(script: &str) -> JsEngine {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(Arc::new(modules));
    engine.track_promise_rejections();
    engine.eval(script, EvalOptions::default()).unwrap();
    engine.run_jobs().unwrap();
    engine
}

#[test]
fn a_module_that_fails_after_waiting_leaves_only_the_import_rejected() {
    let mut engine = run("globalThis.log = [];
         import('waits').then(() => log.push('waits'));
         import('parent').catch(error => log.push(error.message));");
    assert_eq!(
        engine
            .eval_to_string("log.sort().join()", EvalOptions::default())
            .unwrap(),
        "throws,waits"
    );
    assert_eq!(engine.check_unhandled_rejections(), Ok(()));
}

#[test]
fn an_import_rejection_without_a_handler_is_still_reported() {
    let mut engine = run("import('waits'); import('parent');");
    assert!(engine.check_unhandled_rejections().is_err());
}
