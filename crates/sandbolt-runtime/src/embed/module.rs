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

/// A loader for modules imported by scripts or other modules. Pass it to
/// [`EngineBuilder::module_loader`]. Use an `Arc` to share a loader across
/// engines on any number of threads.
///
/// [`resolve`](Self::resolve) maps an import specifier to a module name.
/// The engine calls [`load`](Self::load) only for modules it doesn't
/// already have.
///
/// The engine keeps one module per realm, name, and `type` attribute, much
/// like the HTML module map keeps one per URL and type. Within a realm,
/// imports with the same name and type share one module and call `load`
/// only once.
///
/// If a module run by the host fails to link, the engine discards it and
/// all modules loaded during that attempt. A later import calls `load`
/// again for those modules. [`Engine::eval_module`] rejects a name the
/// engine already holds under any type.
///
/// You can use a closure as a loader if it takes a name and returns a
/// [`ModuleSource`] on success. It uses the default `resolve`
/// implementation, so the module name is the specifier as written.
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
    /// Resolves `specifier` to a module name for an import from the script
    /// or module named `referrer`. The name identifies the module in the
    /// engine. It also serves as `import.meta.url` and as the referrer for
    /// imports from that module.
    ///
    /// An error supplies the message for the import's `ReferenceError`. The
    /// default implementation returns the specifier as written.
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

    /// Supplies the module named `name` for `module_type` (the import's
    /// `type` attribute) when the engine doesn't already have it. For
    /// `type: "json"`, `"text"`, or `"bytes"`, the import throws a TypeError
    /// unless the [`ModuleSource`] matches that type, so these imports
    /// never execute code. An error from the loader supplies the message
    /// for the import's `ReferenceError`.
    fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String>;

    /// Adds properties to `import.meta`. Its `url` property already
    /// contains the module name. By default this method adds nothing.
    ///
    /// The engine evaluating the module calls this method once per module
    /// on the first read of `import.meta`. If it throws, the exception
    /// propagates from that read and the engine retries on the next read. A
    /// panic stops the script and resumes in the host.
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

/// The module contents supplied by a [`ModuleLoader`].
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
    /// Creates a source that the engine parses and evaluates as a
    /// JavaScript module.
    pub fn js(source: impl Into<String>) -> Self {
        Self(Content::Js(source.into()))
    }

    /// Creates a JSON module that exports the parsed value as its default
    /// export.
    pub fn json(source: impl Into<String>) -> Self {
        Self(Content::Json(source.into()))
    }

    /// Creates a module with `text` as its default export.
    pub fn text(text: impl Into<String>) -> Self {
        Self(Content::Text(text.into()))
    }

    /// Creates a module whose default export is a `Uint8Array` over an
    /// immutable `ArrayBuffer` holding the bytes.
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self(Content::Bytes(bytes.into()))
    }

    /// Creates a module whose `build` function supplies exports from Rust
    /// values.
    ///
    /// The loader describes the module without creating its values, so it
    /// can serve many engines. The importing engine calls `build` once per
    /// realm. A `ShadowRealm` importing the module therefore builds it
    /// again. The names exported by `build` become the module's exports.
    ///
    /// If `build` throws, the import fails with that exception. A panic
    /// stops the script and resumes in the host just as it would for a host
    /// function.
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

    /// Creates a module with only a source phase. Its source object uses
    /// `class_name` as `Symbol.toStringTag`. Scripts can access the object
    /// with `import source` and `import.source()`. Importing the module for
    /// evaluation throws a TypeError.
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

/// The named exports of a module created with [`ModuleSource::host`]. Each
/// export counts against the heap cap when added.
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

    /// Exports `value` under `name` and replaces any previous export with
    /// that name. Use `"default"` for the default export. The name becomes
    /// a property key in `scope`. The scope keeps both the key and the
    /// value alive.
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

/// An immutable compiled module. It's cheap to clone and can run in any
/// number of engines on any threads.
///
/// Compilation fixes the name because it identifies the module in an engine
/// and serves as the referrer for its imports. Compilation requires no
/// engine. Each engine that evaluates the module loads it into its own heap
/// and charges it against its heap cap.
///
/// Use [`Engine::run`], [`Engine::eval`], or [`Engine::eval_with`] to
/// evaluate the module and access its namespace object. Like
/// [`Engine::eval_module`] for source, these methods reject a name the
/// engine already holds.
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
    /// Compiles `source` as the module `name`. Accepts a `&str`, a `String`,
    /// or a [`Source`]. For a syntax error, returns the same
    /// [`EngineError::Thrown`] as [`Engine::eval_module`].
    ///
    /// Only `name` identifies the module, so the compiler ignores the name
    /// on a [`Source`]. It also ignores the strict mode setting because
    /// modules are always strict. The Annex B setting and
    /// [`Source::max_bytes`] apply as they do for scripts.
    ///
    /// The default budget is 64 MiB, the same as the default engine heap.
    /// The parser and compiler charge the source and their output against
    /// this budget. If the source alone or the whole compilation exceeds
    /// it, the call returns [`EngineError::OutOfMemory`]. This budget
    /// limits the compiler rather than the whole process.
    ///
    /// Compilation runs without an engine, so deadlines and interrupts
    /// can't stop it. When compiling untrusted source, limit the input size
    /// and set a compilation budget. A panic in the parser or compiler
    /// returns [`EngineError::Internal`].
    ///
    /// No [`EngineBuilder`](super::EngineBuilder) settings apply without an
    /// engine. Parsing and compilation use the calling thread's native
    /// stack with the default budget of 768 KiB (576 KiB on wasm with debug
    /// assertions enabled). If your stack is smaller, compile on a thread
    /// with enough space or run the source through an engine configured
    /// with
    /// [`native_stack_limit`](super::EngineBuilder::native_stack_limit).
    ///
    /// The compiler hashes names using a seed derived from the standard
    /// library's hash keys rather than an engine's
    /// [`hash_seed`](super::EngineBuilder::hash_seed). On
    /// wasm32-unknown-unknown every process has the same keys, so source
    /// can contain names chosen to collide and slow down compilation.
    /// Compile untrusted source through an engine on that target.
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

    /// Returns the name set at compilation.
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
    /// Runs `source` as the module `name` like [`Self::eval_module_with`]
    /// but without reading its exports.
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

    /// Runs `source` as the module `name` and waits for top-level await to
    /// finish. Passes the namespace object containing the module's exports
    /// to `read` in a scope.
    ///
    /// The name identifies the module in the engine, so other modules and
    /// `import()` use it to reach the same module. If the host has run or
    /// an import has loaded a module under that name, the call returns
    /// [`EngineError::Failed`] without running anything, regardless of the
    /// source.
    ///
    /// If parsing or linking fails, the engine discards the module and any
    /// modules loaded during that attempt. You can then reuse the name. If
    /// the module throws, the engine keeps it and its error for later
    /// imports as JavaScript requires.
    ///
    /// The source compiles within the heap cap. In every other respect the
    /// module runs like a compiled [`Module`].
    ///
    /// While top-level await is pending, the engine runs jobs, applies
    /// settlements, and waits for a [`PromiseResolver`] held by another
    /// thread. This works like `wait` on a [`PromiseFuture`], so a
    /// deadline, the interrupt handler, or an interrupt request can end the
    /// wait just as they can stop a script. A rejection that ends the wait
    /// returns [`EngineError::Thrown`].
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
