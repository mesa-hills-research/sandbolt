//! One module loader serving engines on two threads, with a module the host
//! builds from Rust values and an `import.meta` the host extends.

#![deny(unsafe_code)]

use std::sync::Arc;
use std::thread;

use sandbolt::{Engine, Handle, JsResult, ModuleLoader, ModuleSource, Scope};

struct Host {
    tenant: &'static str,
}

impl ModuleLoader for Host {
    fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
        match name {
            "host:env" => {
                let tenant = self.tenant;
                Ok(ModuleSource::host(move |scope, exports| {
                    exports.export(scope, "tenant", tenant)?;
                    exports.export(scope, "limits", vec![1_u32, 10, 100])
                }))
            }
            other => Err(format!("no module {other}")),
        }
    }

    fn import_meta<'s>(
        &self,
        scope: &mut Scope<'s>,
        module: &str,
        meta: Handle<'s>,
    ) -> JsResult<()> {
        scope.set(
            meta,
            "dirname",
            module.rsplit_once('/').map_or(".", |(dir, _)| dir),
        )
    }
}

fn run(engine: &mut Engine) -> String {
    let source = "import { tenant, limits } from 'host:env'; \
                  export const out = `${tenant} ${limits.at(-1)} ${import.meta.dirname}`;";
    engine
        .eval_module_with("/srv/app/main.js", source, |scope, exports| {
            scope.get(exports, "out")
        })
        .unwrap()
}

#[test]
fn engines_on_two_threads_share_a_loader() {
    let loader = Arc::new(Host { tenant: "acme" });
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let loader = loader.clone();
            thread::spawn(move || {
                let mut engine = Engine::new().unwrap();
                engine.set_module_loader(loader);
                run(&mut engine)
            })
        })
        .collect();
    for worker in workers {
        assert_eq!(worker.join().unwrap(), "acme 100 /srv/app");
    }
}
