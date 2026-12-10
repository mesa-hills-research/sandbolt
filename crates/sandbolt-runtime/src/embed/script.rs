//! Running scripts, from source or compiled once for any number of engines.

use std::sync::Arc;

use sandbolt_bytecode::ProgramImage;
use sandbolt_syntax::SourceText;

use crate::api::{self, ReadBy};
use crate::root::Handle;

use super::value::FromJs;
use super::{Engine, EngineError, JsResult, Scope};

/// A script's text with the name stack traces give it, and how to parse it.
///
/// A plain `&str` runs as a sloppy script named `<eval>` with Annex B
/// syntax accepted. A `Source` changes any of those.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, EngineError, Source};
///
/// let mut engine = Engine::new().unwrap();
/// let source = Source::new("undeclared = 1").name("rules.js").strict(true);
/// let Err(EngineError::Thrown(exception)) = engine.run(source) else { unreachable!() };
/// assert_eq!(exception.name, "ReferenceError");
/// assert_eq!(exception.frames[0].file, "rules.js");
/// ```
#[derive(Clone, Debug)]
pub struct Source {
    text: String,
    options: api::EvalOptions,
    max_bytes: usize,
}

impl Source {
    /// The script `text`, named `<eval>`. The source keeps its own copy of
    /// the text.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            options: api::EvalOptions::default(),
            max_bytes: api::COMPILE_BYTES,
        }
    }

    /// Names the script for stack traces and as the referrer of its imports.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.options.filename = name.into();
        self
    }

    /// Runs the script in strict mode when `strict` is true.
    pub fn strict(mut self, strict: bool) -> Self {
        self.options.strict = strict;
        self
    }

    /// Accepts Annex B's web-compatibility syntax, such as HTML comments,
    /// when `annex_b` is true, as it is unless set.
    pub fn annex_b(mut self, annex_b: bool) -> Self {
        self.options.annex_b = annex_b;
        self
    }

    /// Sets the budget of [`Script::compile`] and
    /// [`Module::compile`](crate::embed::Module::compile), the bytes that
    /// the parser and compiler count for the text and what they make of it,
    /// 64 MiB unless set, a default engine's heap. Text longer than the
    /// budget fails before the parser copies it, and a compile that runs
    /// past it fails, both with [`EngineError::OutOfMemory`]. It budgets the
    /// compiler's work, not the memory of the whole process. An engine that
    /// runs the text budgets it by its free heap instead.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineError, Script, Source};
    ///
    /// let untrusted = "x".repeat(4096);
    /// let error = Script::compile(Source::new(untrusted).max_bytes(1024)).unwrap_err();
    /// assert!(matches!(error, EngineError::OutOfMemory { .. }));
    /// ```
    pub fn max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes;
        self
    }
}

impl Source {
    /// The text, its compile options as the module `name`, and its budget.
    /// The name argument names the module, and a module is always strict.
    pub(crate) fn as_module(&self, name: &str) -> (&str, api::EvalOptions, usize) {
        let options = api::EvalOptions {
            filename: name.to_owned(),
            module: true,
            annex_b: self.options.annex_b,
            ..api::EvalOptions::default()
        };
        (&self.text, options, self.max_bytes)
    }
}

impl From<&str> for Source {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<&String> for Source {
    fn from(text: &String) -> Self {
        Self::new(text.as_str())
    }
}

impl From<String> for Source {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

/// A script compiled once, for any number of engines on any threads to run.
/// Cloning it is cheap, and it can't change once made.
///
/// Compiling needs no engine. Each engine that runs the script loads it into
/// its own heap, which counts toward that engine's cap, so the source is
/// parsed and checked only once. The compiled form stays private, so there's
/// no way to save it or to make one other than [`Script::compile`].
///
/// ```
/// use std::thread;
///
/// use sandbolt_runtime::embed::{Engine, Script, Source};
///
/// let source = Source::new("function fee(n) { return n * 0.02; } fee(500)").name("rules.js");
/// let rules = Script::compile(source).unwrap();
///
/// let workers: Vec<_> = (0..2)
///     .map(|_| {
///         let rules = rules.clone();
///         thread::spawn(move || Engine::new().unwrap().eval::<f64>(&rules))
///     })
///     .collect();
/// for worker in workers {
///     assert_eq!(worker.join().unwrap(), Ok(10.0));
/// }
/// ```
#[derive(Clone)]
pub struct Script(Arc<Compiled>);

struct Compiled {
    image: ProgramImage,
    source: SourceText,
}

const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<Script>();
    shared::<Source>();
};

impl Script {
    /// Compiles a script from a [`Source`] or a `&str`. A syntax error is
    /// the [`EngineError::Thrown`] that [`Engine::run`] would give for it,
    /// and a panic in the parser or compiler gives [`EngineError::Internal`].
    ///
    /// Compiling needs no engine, so no deadline or interrupt can stop it,
    /// and only [`Source::max_bytes`] budgets its memory. A host that
    /// compiles untrusted source bounds the text's size and sets that budget
    /// to what it will spend.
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
    /// use sandbolt_runtime::embed::{EngineError, Script, Source};
    ///
    /// let error = Script::compile(Source::new("let = ;").name("broken.js")).unwrap_err();
    /// let EngineError::Thrown(exception) = error else { unreachable!() };
    /// assert_eq!(exception.name, "SyntaxError");
    /// assert_eq!(exception.frames[0].file, "broken.js");
    /// ```
    pub fn compile(source: impl Into<Source>) -> Result<Self, EngineError> {
        let source = source.into();
        let compile = || api::compile_script(&source.text, &source.options, source.max_bytes);
        let (image, source) = crate::panics::contain(compile)??;
        Ok(Self(Arc::new(Compiled { image, source })))
    }

    /// The name it was compiled with.
    pub fn name(&self) -> &str {
        &self.0.source.filename
    }
}

impl std::fmt::Debug for Script {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Script")
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
}

mod sealed {
    use super::{Script, Source};

    /// What a piece of code is, in the engine's terms.
    pub enum Code<'a> {
        Text(&'a str, Option<&'a crate::api::EvalOptions>),
        Compiled(&'a Script),
        Module(&'a crate::embed::Module),
    }

    pub trait Sealed {
        fn code(&self) -> Code<'_>;
    }

    impl Sealed for &str {
        fn code(&self) -> Code<'_> {
            Code::Text(self, None)
        }
    }

    impl Sealed for String {
        fn code(&self) -> Code<'_> {
            Code::Text(self, None)
        }
    }

    impl Sealed for &String {
        fn code(&self) -> Code<'_> {
            Code::Text(self, None)
        }
    }

    impl Sealed for Source {
        fn code(&self) -> Code<'_> {
            Code::Text(&self.text, Some(&self.options))
        }
    }

    impl Sealed for &Source {
        fn code(&self) -> Code<'_> {
            Code::Text(&self.text, Some(&self.options))
        }
    }

    impl Sealed for &Script {
        fn code(&self) -> Code<'_> {
            Code::Compiled(self)
        }
    }

    impl Sealed for Script {
        fn code(&self) -> Code<'_> {
            Code::Compiled(self)
        }
    }

    impl Sealed for &crate::embed::Module {
        fn code(&self) -> Code<'_> {
            Code::Module(self)
        }
    }

    impl Sealed for crate::embed::Module {
        fn code(&self) -> Code<'_> {
            Code::Module(self)
        }
    }
}

/// What [`Engine::run`], [`Engine::eval`] and [`Engine::eval_with`] take:
/// source text as a `&str` or a `String`, a [`Source`], a compiled
/// [`Script`], or a compiled [`Module`](crate::embed::Module). A module runs
/// as [`Engine::eval_module_with`] runs one, and its result is the namespace
/// object that holds its exports. The trait is sealed.
pub trait Code: sealed::Sealed {}

impl<T: sealed::Sealed> Code for T {}

impl Engine {
    /// Runs a script or a compiled module and discards its result.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.run("function area(w, h) { return w * h }").unwrap();
    /// assert_eq!(engine.eval::<f64>("area(3, 4.5)"), Ok(13.5));
    /// ```
    ///
    /// A script that declares a top-level `let`, `const` or `class` throws
    /// a SyntaxError when it runs a second time in the same engine, as
    /// evaluating its source again would.
    pub fn run(&mut self, code: impl Code) -> Result<(), EngineError> {
        self.read_result(code, |_, _| Ok(()), ReadBy::Engine)
    }

    /// Runs a script or a compiled module and reads its result as a Rust
    /// type, as [`Scope::from_js`] does.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let names: Vec<String> = engine.eval("['ada', 'grace'].map(n => n.toUpperCase())").unwrap();
    /// assert_eq!(names, ["ADA", "GRACE"]);
    /// ```
    pub fn eval<T: for<'s> FromJs<'s>>(&mut self, code: impl Code) -> Result<T, EngineError> {
        self.read_result(code, read_dispatch::<T>, ReadBy::Engine)
    }

    /// Runs a script or a compiled module and passes its result to `read`
    /// in a scope.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let size = engine.eval_with("({ w: 3, h: 4 })", |scope, rect| {
    ///     let w: f64 = scope.get(rect, "w")?;
    ///     let h: f64 = scope.get(rect, "h")?;
    ///     Ok(w * h)
    /// });
    /// assert_eq!(size, Ok(12.0));
    /// ```
    pub fn eval_with<R>(
        &mut self,
        code: impl Code,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        self.read_result(code, read, ReadBy::Host)
    }

    /// Runs a script or a compiled module and passes its result to `read`,
    /// the host's or the engine's as `by` says.
    fn read_result<R>(
        &mut self,
        code: impl Code,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
        by: ReadBy,
    ) -> Result<R, EngineError> {
        match code.code() {
            sealed::Code::Text(text, Some(options)) => {
                self.0.eval_public(text, options.clone(), read, by)
            }
            sealed::Code::Text(text, None) => {
                self.0
                    .eval_public(text, api::EvalOptions::default(), read, by)
            }
            sealed::Code::Compiled(script) => {
                let compiled = &script.0;
                self.0
                    .execute_compiled(&compiled.image, &compiled.source, read, by)
            }
            sealed::Code::Module(module) => self.eval_compiled_module_with(module, read, by),
        }
    }

    /// Runs a script or a compiled module and converts its result to text
    /// as a template literal does, so a symbol throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// assert_eq!(engine.eval_to_string("[1, 2, 3]").unwrap(), "1,2,3");
    /// ```
    pub fn eval_to_string(&mut self, code: impl Code) -> Result<String, EngineError> {
        self.read_result(code, |scope, value| scope.to_string(value), ReadBy::Engine)
    }
}

/// Reads a script's result as `T`, with Sandbolt's own conversion as engine
/// code and a host's as a host call.
fn read_dispatch<'s, T: for<'a> FromJs<'a>>(
    scope: &mut Scope<'s>,
    value: Handle<'s>,
) -> JsResult<T> {
    scope.dispatch_from_js(value)
}
