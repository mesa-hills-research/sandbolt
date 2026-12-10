//! The loader that names and supplies modules, and modules whose exports a
//! host makes from Rust values.

use std::sync::Arc;

use sandbolt_bytecode::ProgramImage;
use sandbolt_syntax::SourceText;

use crate::api::{self, ModuleCode, ReadBy};
use crate::atom::PropKey;
use crate::ledger::TrackedVec;
use crate::root::Handle;

use super::value::IntoJs;
use super::{Engine, EngineError, JsError, JsResult, Scope, Source};

/// Names and supplies the modules that scripts and modules import. Give it
/// to [`EngineBuilder::module_loader`]. Engines on any number of threads can
/// share one loader through an `Arc`.
///
/// Loading takes two steps. [`resolve`](Self::resolve) turns what an import
/// says into the module's name, and the engine asks [`load`](Self::load) only
/// for a module it doesn't hold yet. An engine holds a module per realm, name
/// and `type` attribute, as the HTML module map holds one per URL and type,
/// so `load` runs once for each of them and every import of a name and type
/// gets the same module. When a module the host runs fails to link, the
/// engine drops it with the modules that attempt loaded, so `load` runs for
/// those again. [`Engine::eval_module`] refuses a name the engine holds
/// under any type.
///
/// A closure from a name to a [`ModuleSource`] is a loader that keeps the
/// default `resolve`, which names a module by the specifier as written.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, ModuleSource};
///
/// let mut engine = Engine::builder()
///     .module_loader(|name: &str| match name {
///         "shop" => Ok(ModuleSource::js("export const price = 21")),
///         other => Err(format!("no module {other}")),
///     })
///     .build()
///     .unwrap();
/// let total = engine.eval_module_with(
///     "main.js",
///     "import { price } from 'shop'; export const total = price * 2",
///     |scope, exports| scope.get::<f64>(exports, "total"),
/// );
/// assert_eq!(total, Ok(42.0));
/// ```
///
/// [`EngineBuilder::module_loader`]: crate::embed::EngineBuilder::module_loader
/// [`Engine::eval_module`]: crate::embed::Engine::eval_module
pub trait ModuleLoader: Send + Sync + 'static {
    /// Names the module that `specifier` refers to when the script or module
    /// named `referrer` imports it. The name is the module's identity in the
    /// engine, its `import.meta.url` and the referrer of its own imports. An
    /// error is the message of the import's `ReferenceError`. The default
    /// returns the specifier as written.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, ModuleLoader, ModuleSource};
    ///
    /// struct Files;
    ///
    /// impl ModuleLoader for Files {
    ///     fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
    ///         let dir = referrer.rsplit_once('/').map_or("", |(dir, _)| dir);
    ///         Ok(format!("{dir}/{}", specifier.trim_start_matches("./")))
    ///     }
    ///
    ///     fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
    ///         match name {
    ///             "/app/config.js" => Ok(ModuleSource::js("export default import.meta.url")),
    ///             other => Err(format!("no module {other}")),
    ///         }
    ///     }
    /// }
    ///
    /// let mut engine = Engine::builder().module_loader(Files).build().unwrap();
    /// let source = "import url from './config.js'; export { url }";
    /// let url = engine.eval_module_with("/app/main.js", source, |scope, exports| {
    ///     scope.get::<String>(exports, "url")
    /// });
    /// assert_eq!(url.unwrap(), "/app/config.js");
    /// ```
    fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
        let _ = referrer;
        Ok(specifier.to_owned())
    }

    /// Supplies the module named `name`, which the engine doesn't hold for
    /// `module_type`, the import's `type` attribute. A module imported with
    /// `type: "json"`, `"text"` or `"bytes"` must be the matching
    /// [`ModuleSource`], or the import throws a TypeError, so such an import
    /// never runs code. An error is the message of the import's
    /// `ReferenceError`.
    fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String>;

    /// Adds properties to a module's `import.meta`, which already holds
    /// `url`, the module's name. It runs once per module, in the engine that
    /// evaluates it, the first time the module reads `import.meta`. A throw
    /// propagates from that read and the next read tries again, and a panic
    /// stops the script and resumes in the host. The default adds nothing.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, Handle, JsResult, ModuleLoader, ModuleSource, Scope};
    ///
    /// struct Files;
    ///
    /// impl ModuleLoader for Files {
    ///     fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
    ///         Err(format!("no module {name}"))
    ///     }
    ///
    ///     fn import_meta<'s>(&self, scope: &mut Scope<'s>, name: &str, meta: Handle<'s>) -> JsResult<()> {
    ///         scope.set(meta, "main", name == "main.js")
    ///     }
    /// }
    ///
    /// let mut engine = Engine::builder().module_loader(Files).build().unwrap();
    /// let source = "export const meta = import.meta.url + ' ' + import.meta.main";
    /// let meta = engine.eval_module_with("main.js", source, |scope, exports| {
    ///     scope.get::<String>(exports, "meta")
    /// });
    /// assert_eq!(meta.unwrap(), "main.js true");
    /// ```
    fn import_meta<'s>(&self, scope: &mut Scope<'s>, name: &str, meta: Handle<'s>) -> JsResult<()> {
        let _ = (scope, name, meta);
        Ok(())
    }
}

impl<F> ModuleLoader for F
where
    F: Fn(&str) -> Result<ModuleSource, String> + Send + Sync + 'static,
{
    fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
        self(name)
    }
}

impl<L: ModuleLoader + ?Sized> ModuleLoader for Arc<L> {
    fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
        (**self).resolve(specifier, referrer)
    }

    fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
        (**self).load(name, module_type)
    }

    fn import_meta<'s>(&self, scope: &mut Scope<'s>, name: &str, meta: Handle<'s>) -> JsResult<()> {
        (**self).import_meta(scope, name, meta)
    }
}

pub(crate) type Build =
    dyn for<'s> Fn(&mut Scope<'s>, &mut ModuleExports<'s>) -> JsResult<()> + Send + Sync;

/// What a [`ModuleLoader`] supplies for a module.
#[derive(Clone)]
pub struct ModuleSource(pub(crate) Content);

#[derive(Clone)]
pub(crate) enum Content {
    Js(String),
    Json(String),
    Text(String),
    Bytes(Vec<u8>),
    Host(Arc<Build>),
    SourceObject(String),
}

impl ModuleSource {
    /// JavaScript source, parsed and evaluated as a module.
    pub fn js(source: impl Into<String>) -> Self {
        Self(Content::Js(source.into()))
    }

    /// JSON text, whose parsed value is the module's default export.
    pub fn json(source: impl Into<String>) -> Self {
        Self(Content::Json(source.into()))
    }

    /// Text that is the module's default export.
    pub fn text(text: impl Into<String>) -> Self {
        Self(Content::Text(text.into()))
    }

    /// Bytes, whose default export is a `Uint8Array` over an immutable
    /// `ArrayBuffer` holding them.
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self(Content::Bytes(bytes.into()))
    }

    /// A module whose exports `build` makes from Rust values.
    ///
    /// The loader describes the module rather than making its values, so
    /// one loader can serve many engines. `build` runs in the engine and
    /// realm that import the module, once per realm, so a `ShadowRealm`
    /// that imports it builds it again. The names it exports are the
    /// module's exports. A throw from it fails the import with that
    /// exception, and a panic stops the script and resumes in the host, as
    /// in a host function.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, ModuleSource};
    ///
    /// let mut engine = Engine::builder()
    ///     .module_loader(|name: &str| match name {
    ///         "host:math" => Ok(ModuleSource::host(|scope, exports| {
    ///             let add = scope.new_function("add", |a: f64, b: f64| a + b)?;
    ///             exports.export(scope, "add", add)?;
    ///             exports.export(scope, "version", "1.0")
    ///         })),
    ///         other => Err(format!("no module {other}")),
    ///     })
    ///     .build()
    ///     .unwrap();
    /// let source = "import { add, version } from 'host:math'; export const out = add(2, 3) + ' ' + version";
    /// let out = engine.eval_module_with("main.js", source, |scope, exports| {
    ///     scope.get::<String>(exports, "out")
    /// });
    /// assert_eq!(out.unwrap(), "5 1.0");
    /// ```
    pub fn host(
        build: impl for<'s> Fn(&mut Scope<'s>, &mut ModuleExports<'s>) -> JsResult<()>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Content::Host(Arc::new(build)))
    }

    /// A module with only a source phase, whose source object has
    /// `class_name` as its `Symbol.toStringTag`. Scripts reach it with
    /// `import source` and `import.source()`, and importing it to run it
    /// throws a TypeError.
    pub fn source_object(class_name: impl Into<String>) -> Self {
        Self(Content::SourceObject(class_name.into()))
    }

    /// The `type` attribute an import of this module may carry, besides none.
    pub(crate) fn module_type(&self) -> Option<&'static str> {
        match self.0 {
            Content::Json(_) => Some("json"),
            Content::Text(_) => Some("text"),
            Content::Bytes(_) => Some("bytes"),
            Content::Js(_) | Content::Host(_) | Content::SourceObject(_) => None,
        }
    }
}

impl std::fmt::Debug for ModuleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.0 {
            Content::Js(_) => "js",
            Content::Json(_) => "json",
            Content::Text(_) => "text",
            Content::Bytes(_) => "bytes",
            Content::Host(_) => "host",
            Content::SourceObject(_) => "source object",
        };
        f.debug_tuple("ModuleSource").field(&kind).finish()
    }
}

/// The exports a module from [`ModuleSource::host`] is making, by name. They
/// count toward the heap cap as they're added.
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
        let entries = &mut self.entries;
        scope.engine_with(value, |ctx, value| {
            let key = ctx.intern_str(name)?;
            if let Some(entry) = entries.iter_mut().find(|(known, _)| *known == key) {
                entry.1 = value;
                return Ok(());
            }
            ctx.allocate(|runtime| entries.push(&runtime.heap.ledger, (key, value)))
        })
    }

    pub(crate) fn entries(&self) -> &[(PropKey, Handle<'s>)] {
        &self.entries
    }
}

/// A module compiled once, for any number of engines on any threads to
/// evaluate. Cloning it is cheap, and it can't change once made.
///
/// Its name is fixed as it compiles, since the name is the module's
/// identity in an engine and the referrer of its imports. Compiling needs
/// no engine, and each engine that evaluates the module loads it into its
/// own heap, which counts toward that engine's cap. An engine evaluates it
/// with [`Engine::run`], [`Engine::eval`] or [`Engine::eval_with`], which
/// read its namespace object, and refuses it when it already holds the
/// name, as [`Engine::eval_module`] refuses source.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, EngineError, Module};
///
/// let rules = Module::compile("rules.js", "export const fee = (n) => n * 0.02;").unwrap();
/// assert_eq!(rules.name(), "rules.js");
/// for _ in 0..2 {
///     let mut engine = Engine::new().unwrap();
///     let fee = engine.eval_with(&rules, |scope, exports| {
///         let fee = scope.get(exports, "fee")?;
///         scope.call::<f64>(fee, (), (500,))
///     });
///     assert_eq!(fee, Ok(10.0));
/// }
///
/// let error = Module::compile("broken.js", "export const = 1;").unwrap_err();
/// let EngineError::Thrown(exception) = error else { unreachable!() };
/// assert_eq!(exception.name, "SyntaxError");
/// ```
#[derive(Clone)]
pub struct Module(Arc<Compiled>);

struct Compiled {
    image: ProgramImage,
    source: SourceText,
}

const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<Module>();
};

impl Module {
    /// Compiles `source`, a `&str`, a `String` or a [`Source`], as the
    /// module `name`. A syntax error is the [`EngineError::Thrown`] that
    /// [`Engine::eval_module`] would give for it.
    ///
    /// `name` alone names the module, since the name is its identity in an
    /// engine, so a [`Source`]'s own name doesn't count, and neither does
    /// its strict mode, since a module is always strict. Its Annex B setting
    /// and its budget, [`Source::max_bytes`], apply as they do to a script.
    /// The parser and compiler count the source and what they make of it
    /// against that budget, 64 MiB unless set, a default engine's heap, and
    /// source longer than it, or a compile that runs past it, fails with
    /// [`EngineError::OutOfMemory`]. The budget is the compiler's, not the
    /// whole process's. Compiling needs no engine, so no deadline or
    /// interrupt can stop it, and a host that compiles untrusted source
    /// bounds its size and sets that budget. A panic in the parser or
    /// compiler gives [`EngineError::Internal`].
    ///
    /// Without an engine, no [`EngineBuilder`](super::EngineBuilder) setting
    /// applies either. Parsing and compiling take the default native stack
    /// budget on the calling thread, 768 KiB, or 576 KiB on wasm with debug
    /// assertions on. A host on a smaller stack compiles on a thread with
    /// room for that, or runs the source through an engine built with
    /// [`native_stack_limit`](super::EngineBuilder::native_stack_limit).
    ///
    /// The compile's tables of names hash under a seed it draws from the
    /// standard library's hash keys, not under an engine's
    /// [`hash_seed`](super::EngineBuilder::hash_seed). wasm32-unknown-unknown
    /// gives every process the same keys, so there a source can choose
    /// names that collide and slow the compile, and a host that compiles
    /// untrusted source runs it through an engine instead.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineError, Module, Source};
    ///
    /// let untrusted = Source::new("export const big = 1;".repeat(100)).max_bytes(256);
    /// let error = Module::compile("plugin.js", untrusted).unwrap_err();
    /// assert!(matches!(error, EngineError::OutOfMemory { .. }));
    /// ```
    pub fn compile(name: &str, source: impl Into<Source>) -> Result<Self, EngineError> {
        let source = source.into();
        let (text, options, max_bytes) = source.as_module(name);
        let compile = || api::compile_script(text, &options, max_bytes);
        let (image, source) = crate::panics::contain(compile)??;
        Ok(Self(Arc::new(Compiled { image, source })))
    }

    /// The name it was compiled with.
    pub fn name(&self) -> &str {
        &self.0.source.filename
    }

    pub(crate) fn compiled(&self) -> (&ProgramImage, &SourceText) {
        (&self.0.image, &self.0.source)
    }
}

impl std::fmt::Debug for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Module")
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Runs `source` as the module `name`, as [`Self::eval_module_with`]
    /// does, without reading its exports.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.eval_module("setup.js", "globalThis.ready = true").unwrap();
    /// ```
    pub fn eval_module(&mut self, name: &str, source: &str) -> Result<(), EngineError> {
        self.run_module(
            ModuleCode::Source { name, source },
            |_, _| Ok(()),
            ReadBy::Engine,
        )
    }

    /// Runs `source` as the module `name`, waits for its top-level await to
    /// finish, and passes the namespace object that holds its exports to
    /// `read` in a scope.
    ///
    /// The name is the module's identity in the engine, so other modules
    /// and `import()` reach the same module by it. A name the engine already
    /// holds, for a module the host ran or one an import loaded, gives
    /// [`EngineError::Failed`] and runs nothing, whatever the source holds.
    /// A module that fails to parse or link isn't kept, nor are the modules
    /// that attempt loaded, so its name can be used again. One that threw
    /// is kept with its error, as JavaScript keeps it for every later
    /// import. The source compiles within the heap cap, and otherwise the
    /// module runs as a compiled [`Module`] does.
    ///
    /// While a top-level await waits, the engine runs jobs and applies
    /// settlements, and waits for a [`PromiseResolver`] that another thread
    /// holds, as the `wait` of a [`PromiseFuture`] does, so the deadline,
    /// the interrupt handler and an interrupt request end the wait as they
    /// end a script. A rejection that ends it is [`EngineError::Thrown`].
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
    /// let again = engine.eval_module("main.js", "export const answer = 0");
    /// assert!(matches!(again, Err(EngineError::Failed(_))));
    /// ```
    pub fn eval_module_with<R>(
        &mut self,
        name: &str,
        source: &str,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        self.run_module(ModuleCode::Source { name, source }, read, ReadBy::Host)
    }

    /// Evaluates a compiled module as [`Self::eval_module_with`] evaluates
    /// source.
    pub(crate) fn eval_compiled_module_with<R>(
        &mut self,
        module: &Module,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
        by: ReadBy,
    ) -> Result<R, EngineError> {
        self.run_module(ModuleCode::Compiled(module), read, by)
    }

    /// Runs a module, waits for its top-level await, and passes its
    /// namespace to `read`.
    fn run_module<R>(
        &mut self,
        code: ModuleCode<'_>,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
        by: ReadBy,
    ) -> Result<R, EngineError> {
        // The reader and its result stay in this frame, so the engine never
        // drops a host value.
        let (mut read, mut out) = (Some(read), None);
        let (pending, exports) = self.0.start_module(code)?;
        if let Some(pending) = pending {
            self.await_promise::<()>(pending).block()?;
        }
        self.0.scope_engine(|scope| {
            let exports =
                super::load_persistent(scope.engine_frame(), &exports).map_err(JsError)?;
            let read = read.take().expect("a reader reads once");
            match by {
                ReadBy::Host => {
                    scope.host_call(|scope| read(scope, exports).map(|value| out = Some(value)))?
                }
                ReadBy::Engine => read(scope, exports).map(|value| out = Some(value)),
            }
        })?;
        Ok(out.expect("the reader's result"))
    }
}
