use sandbolt::{Engine, EngineError, EvalOptions, ModuleLoader, ModuleSource, TimeZoneError};

fn read(engine: &mut Engine, script: &str) -> String {
    engine
        .eval_to_string(script, EvalOptions::default())
        .unwrap()
}

#[test]
fn date_and_temporal_share_the_engines_time_zone() {
    let mut engine = Engine::new().unwrap();
    let mut other = Engine::new().unwrap();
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
    let mut engine = Engine::builder().auto_jobs(false).build().unwrap();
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

    // By default the call that notifies delivers the result as it ends.
    let mut engine = Engine::new().unwrap();
    engine
        .eval(
            "const shared = new Int32Array(new SharedArrayBuffer(4));\n\
         let result = 'pending';\n\
         Atomics.waitAsync(shared, 0, 0).value.then(value => result = value);",
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(read(&mut engine, "Atomics.notify(shared, 0)"), "1");
    assert_eq!(read(&mut engine, "result"), "ok");
}

#[test]
fn a_loader_can_supply_a_source_only_module() {
    struct Loader;

    impl ModuleLoader for Loader {
        fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
            assert_eq!(specifier, "example:rules");
            assert!(matches!(referrer, "main.js" | "run.js"), "{referrer}");
            Ok(specifier.into())
        }

        fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
            assert_eq!((name, module_type), ("example:rules", None));
            Ok(ModuleSource::source_object("Rules"))
        }
    }

    let mut engine = Engine::builder().module_loader(Loader).build().unwrap();
    engine
        .eval_module::<()>(
            "main.js",
            "import source rules from 'example:rules';\n\
             globalThis.source = Object.prototype.toString.call(rules);",
        )
        .unwrap();
    assert_eq!(read(&mut engine, "source"), "[object Rules]");
    let run = engine.eval_module::<()>("run.js", "import 'example:rules';");
    assert!(
        matches!(run, Err(EngineError::Thrown(ref exception))
            if exception.to_string() == "TypeError: module has no evaluation phase"),
        "{run:?}"
    );
}

#[cfg(feature = "_intl")]
#[test]
fn intl_locale_can_be_overridden_and_restored() {
    use sandbolt::LocaleError;

    let mut engine = Engine::new().unwrap();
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
