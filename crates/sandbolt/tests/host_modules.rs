//! One module loader serving engines on two threads, with a module the host
//! builds from Rust values and an `import.meta` the host extends.

#![deny(unsafe_code)]

use std::sync::Arc;
use std::thread;

use sandbolt::{
    EngineLimits, EvalOptions, Handle, JsEngine, JsResult, ModuleLoader, ModuleRequest,
    ResolvedModule, Scope, SyntheticModule,
};

struct Host {
    tenant: &'static str,
}

impl ModuleLoader for Host {
    fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
        match request.specifier() {
            "host:env" => {
                let tenant = self.tenant;
                let module = SyntheticModule::new(move |scope, exports| {
                    exports.export("tenant", scope.to_js(tenant)?);
                    let limits = scope.to_js(vec![1_u32, 10, 100])?;
                    exports.export("limits", limits);
                    Ok(())
                });
                Ok(ResolvedModule::Synthetic {
                    name: "host:env".into(),
                    module,
                })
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

fn run(engine: &mut JsEngine) -> String {
    let source = "import { tenant, limits } from 'host:env'; \
                  globalThis.out = `${tenant} ${limits.at(-1)} ${import.meta.dirname}`;";
    let options = EvalOptions::default()
        .with_module(true)
        .with_filename("/srv/app/main.js");
    engine.eval(source, options).unwrap();
    engine.run_jobs().unwrap();
    engine
        .eval_to_string("out", EvalOptions::default())
        .unwrap()
}

#[test]
fn engines_on_two_threads_share_a_loader() {
    let loader = Arc::new(Host { tenant: "acme" });
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let loader = loader.clone();
            thread::spawn(move || {
                let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
                engine.set_module_loader(loader);
                run(&mut engine)
            })
        })
        .collect();
    for worker in workers {
        assert_eq!(worker.join().unwrap(), "acme 100 /srv/app");
    }
}
