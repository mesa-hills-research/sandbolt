//! Modules whose exports a host makes from Rust values.

use std::sync::Arc;

use crate::atom::PropKey;
use crate::ledger::TrackedVec;
use crate::root::Handle;

use super::value::{FromJs, IntoJs};
use super::{Engine, EngineError, JsError, JsResult, Scope};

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
///     Engine, ModuleLoader, ModuleRequest, ResolvedModule, SyntheticModule,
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
///             exports.export(scope, "add", add)?;
///             exports.export(scope, "version", "1.0")
///         });
///         Ok(ResolvedModule::Synthetic { name: "host:math".into(), module })
///     }
/// }
///
/// let mut engine = Engine::new().unwrap();
/// engine.set_module_loader(Arc::new(Host));
/// let source = "import { add, version } from 'host:math'; export const out = add(2, 3) + ' ' + version;";
/// let out = engine.eval_module_with("main.js", source, |scope, exports| scope.get::<String>(exports, "out"));
/// assert_eq!(out.unwrap(), "5 1.0");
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

/// The exports a [`SyntheticModule`] is making, by name. They count toward
/// the heap cap as they're added.
pub struct ModuleExports<'s> {
    entries: TrackedVec<(PropKey, Handle<'s>)>,
}

impl std::fmt::Debug for ModuleExports<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleExports")
            .field("len", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl<'s> ModuleExports<'s> {
    pub(crate) fn new() -> Self {
        Self {
            entries: TrackedVec::new(),
        }
    }

    /// Exports `value` as `name`, replacing an export of that name. Export
    /// `"default"` for the default export. The name becomes a property key
    /// in `scope`, which keeps it alive with the value.
    pub fn export(
        &mut self,
        scope: &mut Scope<'s>,
        name: &str,
        value: impl IntoJs<'s>,
    ) -> JsResult<()> {
        let key = scope.0.intern_str(name).map_err(JsError)?;
        let value = value.into_js(scope)?;
        if let Some(entry) = self.entries.iter_mut().find(|(known, _)| *known == key) {
            entry.1 = value;
            return Ok(());
        }
        let entries = &mut self.entries;
        let pushed = scope
            .0
            .allocate(|runtime| entries.push(&runtime.heap.ledger, (key, value)));
        pushed.map_err(JsError)
    }

    pub(crate) fn entries(&self) -> &[(PropKey, Handle<'s>)] {
        &self.entries
    }
}

impl Engine {
    /// Runs `source` as the module `name` and reads the namespace object that
    /// holds its exports as `T`. See [`Self::eval_module_with`].
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.eval_module::<()>("setup.js", "globalThis.ready = true").unwrap();
    /// ```
    pub fn eval_module<T: for<'s> FromJs<'s>>(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<T, EngineError> {
        self.eval_module_with(name, source, |scope, exports| scope.from_js(exports))
    }

    /// Runs `source` as the module `name`, waits for its top-level await to
    /// finish, and passes the namespace object that holds its exports to
    /// `read` in a scope.
    ///
    /// The name is the module's identity in the engine, so other modules
    /// and `import()` reach the same module by it. A name the engine already
    /// holds, for a module the host ran or one an import loaded, gives
    /// [`EngineError::Failed`] and runs nothing. A module that fails to
    /// parse or link isn't kept, so its name can be used again, while one
    /// that threw is kept with its error, as JavaScript keeps it for every
    /// later import.
    ///
    /// While a top-level await waits, the engine runs jobs and applies
    /// settlements, and waits for a [`PromiseResolver`] that another thread
    /// holds, as [`PromiseFuture`] does. A rejection that ends it is
    /// [`EngineError::Thrown`].
    ///
    /// [`PromiseResolver`]: crate::embed::PromiseResolver
    /// [`PromiseFuture`]: crate::embed::PromiseFuture
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, EngineError};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "export const answer = await Promise.resolve(42)";
    /// let answer = engine.eval_module_with("main.js", source, |scope, exports| {
    ///     scope.get::<f64>(exports, "answer")
    /// });
    /// assert_eq!(answer, Ok(42.0));
    ///
    /// let again = engine.eval_module::<()>("main.js", "export const answer = 0");
    /// assert!(matches!(again, Err(EngineError::Failed(_))));
    /// ```
    pub fn eval_module_with<R>(
        &mut self,
        name: &str,
        source: &str,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        let (pending, exports) = self.0.start_module(name, source)?;
        if let Some(pending) = pending {
            self.await_promise(pending, |_, _| Ok(())).block()?;
        }
        self.0.scope_public(|scope| {
            let exports = scope.load_persistent(&exports)?;
            read(scope, exports)
        })
    }
}
