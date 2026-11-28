use std::sync::Arc;

use sandbolt::{
    EngineLimits, EvalOptions, JsEngine, ModuleLoader, ModuleRequest, ResolvedModule, TimeZoneError,
};

fn read(engine: &mut JsEngine, script: &str) -> String {
    engine
        .eval_to_string(script, EvalOptions::default())
        .unwrap()
}

#[test]
fn date_and_temporal_share_the_engines_time_zone() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let mut other = JsEngine::new(EngineLimits::default()).unwrap();
    let snapshot = "[new Date(0).getTimezoneOffset(), Temporal.Now.timeZoneId()].join(',')";
    let platform = read(&mut engine, snapshot);
    engine.set_time_zone("+05:45").unwrap();
    assert_eq!(read(&mut engine, snapshot), "-345,+05:45");
    assert_eq!(read(&mut other, snapshot), platform);
    assert_eq!(
        engine.set_time_zone("+99:00"),
        Err(TimeZoneError::InvalidIdentifier)
    );
    assert_eq!(read(&mut engine, snapshot), "-345,+05:45");
    engine.set_time_zone("utc").unwrap();
    assert_eq!(read(&mut engine, snapshot), "0,UTC");
    engine.clear_time_zone();
    assert_eq!(read(&mut engine, snapshot), platform);
}

#[test]
fn the_host_can_poll_until_wait_async_completes() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert!(!engine.has_pending_async_waits());
    engine
        .eval(
            "const shared = new Int32Array(new SharedArrayBuffer(4));\n\
         let result = 'pending';\n\
         Atomics.waitAsync(shared, 0, 0).value.then(value => result = value);",
            EvalOptions::default(),
        )
        .unwrap();
    assert!(engine.has_pending_async_waits());
    assert_eq!(read(&mut engine, "Atomics.notify(shared, 0)"), "1");
    assert_eq!(read(&mut engine, "result"), "pending");
    engine.run_jobs().unwrap();
    assert!(!engine.has_pending_async_waits());
    assert_eq!(read(&mut engine, "result"), "ok");
}

#[test]
fn a_loader_can_supply_a_source_only_module() {
    struct Loader;

    impl ModuleLoader for Loader {
        fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
            assert_eq!(request.referrer(), "main.js");
            assert_eq!(request.specifier(), "example:rules");
            assert_eq!(request.module_type(), None);
            Ok(ResolvedModule::SourceObject {
                name: "example:rules".into(),
                class_name: "Rules".into(),
            })
        }
    }

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_module_loader(Arc::new(Loader));
    engine
        .eval(
            "import source rules from 'example:rules';\n\
             globalThis.source = Object.prototype.toString.call(rules);",
            EvalOptions::default()
                .with_module(true)
                .with_filename("main.js"),
        )
        .unwrap();
    assert_eq!(read(&mut engine, "source"), "[object Rules]");
}

#[cfg(feature = "_intl")]
#[test]
fn intl_locale_can_be_overridden_and_restored() {
    use sandbolt::LocaleError;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let locale = "new Intl.ListFormat().resolvedOptions().locale";
    let platform = read(&mut engine, locale);
    engine.set_locale("fr-FR").unwrap();
    assert_eq!(read(&mut engine, locale), "fr-FR");
    assert_eq!(
        engine.set_locale("not_a_locale"),
        Err(LocaleError::InvalidIdentifier)
    );
    assert_eq!(read(&mut engine, locale), "fr-FR");
    engine.clear_locale();
    assert_eq!(read(&mut engine, locale), platform);
}
