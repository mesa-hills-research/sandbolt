//! Scripts and modules compiled once and run in any number of engines.

use std::sync::Arc;

use sandbolt_bytecode::ProgramImage;
use sandbolt_syntax::SourceText;

use crate::api;
use crate::root::Handle;

use super::{EngineError, EvalOptions, JsEngine, JsResult, Scope};

/// A script or module compiled once, for any number of engines on any
/// threads to run. Cloning it is cheap, and it can't change once made.
///
/// Compiling needs no engine. Each engine that runs the script loads it into
/// its own heap, which counts toward that engine's cap, so the source is
/// parsed and checked only once. The compiled form stays private, so there's
/// no way to save it or to make one other than [`CompiledScript::compile`].
///
/// ```
/// use std::thread;
///
/// use sandbolt_runtime::embed::{CompiledScript, EngineLimits, EvalOptions, JsEngine};
///
/// let options = EvalOptions::default().with_filename("rules.js");
/// let rules = CompiledScript::compile("function fee(n) { return n * 0.02; } fee(500)", options).unwrap();
///
/// let workers: Vec<_> = (0..2)
///     .map(|_| {
///         let rules = rules.clone();
///         thread::spawn(move || {
///             let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
///             engine.execute_with(&rules, |scope, fee| scope.from_js::<f64>(fee))
///         })
///     })
///     .collect();
/// for worker in workers {
///     assert_eq!(worker.join().unwrap(), Ok(10.0));
/// }
/// ```
#[derive(Clone)]
pub struct CompiledScript(Arc<Compiled>);

struct Compiled {
    image: ProgramImage,
    source: SourceText,
    module: bool,
}

const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<CompiledScript>();
};

impl CompiledScript {
    /// Compiles `source` as `options` say: its name, strict mode, Annex B,
    /// and whether it's a module. A syntax error is the
    /// [`EngineError::Thrown`] that [`JsEngine::eval`] would give for it.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{CompiledScript, EngineError, EvalOptions};
    ///
    /// let options = EvalOptions::default().with_filename("broken.js");
    /// let error = CompiledScript::compile("let = ;", options).unwrap_err();
    /// let EngineError::Thrown { message, frames } = error else { unreachable!() };
    /// assert!(message.starts_with("SyntaxError"));
    /// assert_eq!(frames[0].file, "broken.js");
    /// ```
    pub fn compile(source: &str, options: EvalOptions) -> Result<Self, EngineError> {
        let (image, source) = api::compile_script(source, &options.0)?;
        Ok(Self(Arc::new(Compiled {
            image,
            source,
            module: options.0.module,
        })))
    }

    /// The name it was compiled with.
    pub fn name(&self) -> &str {
        &self.0.source.filename
    }

    /// Whether it was compiled as a module.
    pub fn is_module(&self) -> bool {
        self.0.module
    }
}

impl std::fmt::Debug for CompiledScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledScript")
            .field("name", &self.name())
            .field("module", &self.is_module())
            .finish_non_exhaustive()
    }
}

impl JsEngine {
    /// Runs a compiled script or module, discarding its result, as
    /// [`Self::eval`] runs source. Call [`Self::run_jobs`] separately to run
    /// pending jobs. A script declaring top-level `let`, `const` or `class`
    /// throws a SyntaxError when run a second time in the same engine, as
    /// evaluating its source again would.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{CompiledScript, EngineLimits, EvalOptions, JsEngine};
    ///
    /// let setup = CompiledScript::compile("var calls = (globalThis.calls ?? 0) + 1;", EvalOptions::default()).unwrap();
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// engine.execute(&setup).unwrap();
    /// engine.execute(&setup).unwrap();
    /// assert_eq!(engine.eval_to_string("calls", EvalOptions::default()).unwrap(), "2");
    /// ```
    pub fn execute(&mut self, script: &CompiledScript) -> Result<(), EngineError> {
        self.execute_with(script, |_, _| Ok(()))
    }

    /// Runs a compiled script or module and passes its result to `read` in a
    /// scope, as [`Self::eval_with`] does.
    pub fn execute_with<R>(
        &mut self,
        script: &CompiledScript,
        read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
    ) -> Result<R, EngineError> {
        let compiled = &script.0;
        self.0
            .execute_compiled(&compiled.image, &compiled.source, read)
    }
}
