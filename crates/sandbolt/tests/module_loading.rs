//! The loader names a module first and supplies it second, so it supplies
//! each module once per engine, however many modules import it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use sandbolt::{Engine, EngineError, ModuleLoader, ModuleSource};

#[derive(Default)]
struct Files {
    names: AtomicU32,
    loads: AtomicU32,
    shared: AtomicU32,
}

impl ModuleLoader for Files {
    fn resolve(&self, specifier: &str, _: &str) -> Result<String, String> {
        self.names.fetch_add(1, Ordering::Relaxed);
        Ok(specifier.trim_start_matches("./").into())
    }

    fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        match (name, module_type) {
            ("shared", None) => {
                self.shared.fetch_add(1, Ordering::Relaxed);
                Ok(ModuleSource::js("export const n = 1;"))
            }
            ("a", None) => Ok(ModuleSource::js(
                "import { n } from './shared'; export const a = n;",
            )),
            ("b", None) => Ok(ModuleSource::js(
                "import { n } from 'shared'; export const b = n;",
            )),
            ("config", None) => Ok(ModuleSource::js("export default 'code';")),
            ("config", Some("json")) => Ok(ModuleSource::json("{ \"from\": \"json\" }")),
            ("script", Some("json")) => Ok(ModuleSource::js("globalThis.ran = true;")),
            (other, _) => Err(format!("no module {other}")),
        }
    }
}

const MAIN: &str = "import { a } from 'a'; import { b } from 'b'; import { n } from 'shared'; \
                    export const sum = a + b + n;";

fn sum(engine: &mut Engine) -> Result<u32, EngineError> {
    engine.eval_module_with("main.js", MAIN, |scope, exports| scope.get(exports, "sum"))
}

#[test]
fn a_module_three_modules_import_is_loaded_once() {
    let files = Arc::new(Files::default());
    let mut engine = Engine::builder()
        .module_loader(files.clone())
        .build()
        .unwrap();
    assert_eq!(sum(&mut engine), Ok(3));
    assert_eq!(files.shared.load(Ordering::Relaxed), 1);
    assert_eq!(files.loads.load(Ordering::Relaxed), 3);
    assert_eq!(files.names.load(Ordering::Relaxed), 5);

    let later = engine.eval_module_with(
        "later.js",
        "export const n = (await import('./shared')).n;",
        |scope, exports| scope.get::<u32>(exports, "n"),
    );
    assert_eq!(later, Ok(1));
    assert_eq!(files.shared.load(Ordering::Relaxed), 1);
}

#[test]
fn engines_sharing_a_loader_each_load_a_module_once() {
    let files = Arc::new(Files::default());
    for _ in 0..2 {
        let mut engine = Engine::builder()
            .module_loader(files.clone())
            .build()
            .unwrap();
        assert_eq!(sum(&mut engine), Ok(3));
    }
    assert_eq!(files.shared.load(Ordering::Relaxed), 2);
}

#[test]
fn a_module_type_is_part_of_a_modules_identity() {
    let files = Arc::new(Files::default());
    let mut engine = Engine::builder()
        .module_loader(files.clone())
        .build()
        .unwrap();
    let source = "import code from 'config'; import data from 'config' with { type: 'json' }; \
                  import again from './config' with { type: 'json' }; \
                  export const out = [code, data.from, data === again].join();";
    let out = engine.eval_module_with("main.js", source, |scope, exports| {
        scope.get::<String>(exports, "out")
    });
    assert_eq!(out.unwrap(), "code,json,true");
    assert_eq!(files.loads.load(Ordering::Relaxed), 2);
}

#[test]
fn a_host_module_cannot_take_a_name_held_under_a_type() {
    let mut engine = Engine::builder()
        .module_loader(Files::default())
        .build()
        .unwrap();
    let source = "import data from 'config' with { type: 'json' }; export const from = data.from;";
    engine.eval_module::<()>("main.js", source).unwrap();
    let host = engine.eval_module::<()>("config", "export default 'host';");
    assert_eq!(
        host,
        Err(EngineError::Failed(
            "a module named \"config\" is already loaded".into()
        ))
    );
}

#[test]
fn a_typed_import_of_code_throws_without_running_it() {
    let mut engine = Engine::builder()
        .module_loader(Files::default())
        .build()
        .unwrap();
    let source = "import data from 'script' with { type: 'json' };";
    let error = engine.eval_module::<()>("main.js", source).unwrap_err();
    let EngineError::Thrown(exception) = error else {
        panic!("{error:?}")
    };
    assert_eq!(exception.name, "TypeError");
    assert_eq!(exception.message, "module 'script' is not a json module");
    let ran = engine.eval_module_with(
        "check.js",
        "export const ran = typeof globalThis.ran;",
        |scope, exports| scope.get::<String>(exports, "ran"),
    );
    assert_eq!(ran.unwrap(), "undefined");
}

#[test]
fn a_closure_is_a_loader_with_the_default_names() {
    let mut engine = Engine::builder()
        .module_loader(|name: &str| match name {
            "shop" => Ok(ModuleSource::js("export const price = 21")),
            other => Err(format!("no module {other}")),
        })
        .build()
        .unwrap();
    let total = engine.eval_module_with(
        "main.js",
        "import { price } from 'shop'; export const total = price * 2",
        |scope, exports| scope.get::<f64>(exports, "total"),
    );
    assert_eq!(total, Ok(42.0));
    let missing = engine.eval_module::<()>("other.js", "import './shop';");
    let Err(EngineError::Thrown(exception)) = missing else {
        panic!("{missing:?}")
    };
    assert_eq!(exception.to_string(), "ReferenceError: no module ./shop");
}

#[test]
fn a_new_loader_supplies_only_names_the_engine_doesnt_hold() {
    let mut engine = Engine::builder()
        .module_loader(|name: &str| match name {
            "first" | "both" => Ok(ModuleSource::js(format!(
                "export default '{name} from the old loader'"
            ))),
            other => Err(format!("no module {other}")),
        })
        .build()
        .unwrap();
    let first = engine.eval_module_with(
        "one.js",
        "import a from 'first'; export { a };",
        |scope, exports| scope.get::<String>(exports, "a"),
    );
    assert_eq!(first.unwrap(), "first from the old loader");

    engine.set_module_loader(|name: &str| match name {
        "second" | "both" | "first" => Ok(ModuleSource::js(format!(
            "export default '{name} from the new loader'"
        ))),
        other => Err(format!("no module {other}")),
    });
    let source = "import a from 'first'; import b from 'second'; import c from 'both'; export const out = [a, b, c].join();";
    let out = engine.eval_module_with("two.js", source, |scope, exports| {
        scope.get::<String>(exports, "out")
    });
    assert_eq!(
        out.unwrap(),
        "first from the old loader,second from the new loader,both from the new loader"
    );
}

#[test]
fn a_host_module_is_built_once_per_realm() {
    let builds = Arc::new(AtomicU32::new(0));
    let counted = builds.clone();
    let mut engine = Engine::builder()
        .module_loader(move |name: &str| match name {
            "host:env" => {
                let counted = counted.clone();
                Ok(ModuleSource::host(move |scope, exports| {
                    let build = counted.fetch_add(1, Ordering::Relaxed) + 1;
                    exports.export(scope, "build", build)
                }))
            }
            other => Err(format!("no module {other}")),
        })
        .build()
        .unwrap();
    let source = "import { build } from 'host:env'; \
                  const inner = await new ShadowRealm().importValue('host:env', 'build'); \
                  const again = (await import('host:env')).build; \
                  export const out = [build, again, inner].join();";
    let out = engine.eval_module_with("main.js", source, |scope, exports| {
        scope.get::<String>(exports, "out")
    });
    assert_eq!(out.unwrap(), "1,1,2");
    assert_eq!(builds.load(Ordering::Relaxed), 2);
}
