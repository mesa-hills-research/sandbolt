//! Modules whose exports a host makes from Rust values.

use std::sync::Arc;

use crate::root::Handle;

use super::{JsResult, Scope};

type Build = dyn for<'s> Fn(&mut Scope<'s>, &mut ModuleExports<'s>) -> JsResult<()> + Send + Sync;

/// A module whose exports the host makes, which a [`ModuleLoader`] returns
/// as [`ResolvedModule::Synthetic`].
///
/// The loader describes the module rather than making its values, so one
/// loader can serve many engines. The build closure runs in the engine and
/// realm that import the module, once, when the module is first resolved
/// there, and the names it exports are the module's exports. A throw from it
/// fails the import with that exception, and a panic stops the script and
/// resumes in the host, as in a host function. It's cheap to clone.
///
/// [`ModuleLoader`]: crate::embed::ModuleLoader
/// [`ResolvedModule::Synthetic`]: crate::embed::ResolvedModule::Synthetic
///
/// ```
/// use std::sync::Arc;
///
/// use sandbolt_runtime::embed::{
///     EngineLimits, EvalOptions, JsEngine, ModuleLoader, ModuleRequest, ResolvedModule,
///     SyntheticModule,
/// };
///
/// struct Host;
///
/// impl ModuleLoader for Host {
///     fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
///         if request.specifier() != "host:math" {
///             return Err(format!("no module {}", request.specifier()));
///         }
///         let module = SyntheticModule::new(|scope, exports| {
///             let add = scope.new_function("add", 2, |scope, call| {
///                 let a: f64 = scope.arg(call.args, 0)?;
///                 let b: f64 = scope.arg(call.args, 1)?;
///                 scope.to_js(a + b)
///             })?;
///             exports.export("add", add);
///             exports.export("version", scope.to_js("1.0")?);
///             Ok(())
///         });
///         Ok(ResolvedModule::Synthetic { name: "host:math".into(), module })
///     }
/// }
///
/// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
/// engine.set_module_loader(Arc::new(Host));
/// let source = "import { add, version } from 'host:math'; globalThis.out = add(2, 3) + ' ' + version;";
/// engine.eval(source, EvalOptions::default().with_module(true)).unwrap();
/// engine.run_jobs().unwrap();
/// assert_eq!(engine.eval_to_string("out", EvalOptions::default()).unwrap(), "5 1.0");
/// ```
#[derive(Clone)]
pub struct SyntheticModule(Arc<Build>);

impl SyntheticModule {
    /// A module whose exports `build` makes.
    pub fn new(
        build: impl for<'s> Fn(&mut Scope<'s>, &mut ModuleExports<'s>) -> JsResult<()>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(build))
    }

    pub(crate) fn build<'s>(
        &self,
        scope: &mut Scope<'s>,
        exports: &mut ModuleExports<'s>,
    ) -> JsResult<()> {
        (self.0)(scope, exports)
    }
}

impl std::fmt::Debug for SyntheticModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntheticModule").finish_non_exhaustive()
    }
}

/// The exports a [`SyntheticModule`] is making, by name.
#[derive(Debug, Default)]
pub struct ModuleExports<'s> {
    entries: Vec<(String, Handle<'s>)>,
}

impl<'s> ModuleExports<'s> {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Exports `value` as `name`, replacing an export of that name. Export
    /// `"default"` for the default export.
    pub fn export(&mut self, name: &str, value: Handle<'s>) {
        match self.entries.iter_mut().find(|(known, _)| known == name) {
            Some(entry) => entry.1 = value,
            None => self.entries.push((name.to_owned(), value)),
        }
    }

    pub(crate) fn entries(&self) -> &[(String, Handle<'s>)] {
        &self.entries
    }
}
