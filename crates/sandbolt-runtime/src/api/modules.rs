//! The host evaluates named modules from source or compiled code.

use super::*;
use crate::embed::Module;

/// A module started by the host. The pair holds the promise settled by
/// top-level await while the module is running and the module's namespace.
type Started = (Option<Persistent>, Persistent);

/// A module the host evaluates.
pub(crate) enum ModuleCode<'a> {
    /// Source to compile within the heap cap as the module `name`.
    Source { name: &'a str, source: &'a str },
    /// A module compiled beforehand, under the name it compiled with.
    Compiled(&'a Module),
}

impl ModuleCode<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Source { name, .. } => name,
            Self::Compiled(module) => module.name(),
        }
    }
}

impl Runtime {
    /// Rejects a name already in use. Otherwise the engine would return the
    /// existing module without running the new one.
    pub(super) fn refuse_held_module(&mut self, name: &str) -> Result<(), EvalFailure> {
        let realm = self.default_realm();
        let held = self.with_scope(realm, |ctx| exec::modules::holds(ctx, name));
        match held {
            Ok(false) => Ok(()),
            Ok(true) => Err(eval_failure(
                EngineError::Failed(format!("a module named {name:?} is already loaded")),
                EvalPhase::Resolution,
                None,
                None,
            )),
            Err(error) => Err(failure(self, error, EvalPhase::Resolution)),
        }
    }
}

impl JsEngine {
    /// Runs a module in one host call. The engine checks for a duplicate
    /// name first so that the error is the same regardless of the source.
    /// It then compiles any source and runs the module. The call ends at a
    /// single checkpoint regardless of how far it got.
    pub(crate) fn start_module(&mut self, code: ModuleCode<'_>) -> Result<Started, EngineError> {
        self.runtime
            .enter(|runtime| {
                runtime.begin_eval()?;
                runtime.refuse_held_module(code.name())?;
                let compiled;
                let (image, source) = match code {
                    ModuleCode::Source { name, source } => {
                        let options = EvalOptions {
                            filename: name.to_owned(),
                            module: true,
                            ..EvalOptions::default()
                        };
                        compiled = runtime.compile_within_cap(source, &options)?;
                        (&compiled.0, &compiled.1)
                    }
                    ModuleCode::Compiled(module) => module.compiled(),
                };
                let name = &source.filename;
                runtime.run_image(image, source, |ctx, evaluation| {
                    started(ctx, name, evaluation)
                })
            })
            .map_err(|failure| failure.error)
    }
}

/// Keeps the namespace of the module `name` that just ran and, while its
/// top-level await runs, the promise `evaluation` that settles when it
/// finishes.
fn started(ctx: &mut ExecCtx<'_, '_>, name: &str, evaluation: Value) -> JsResult<Started> {
    let id = exec::modules::named(ctx, name)?.expect("the module just evaluated");
    let namespace = exec::modules::namespace_of(ctx, id);
    RootScope::new(ctx.runtime, ctx.realm).run_scope(|scope| {
        let exports = scope.engine_frame().root(namespace)?;
        let exports = scope.persist(exports).map_err(|error| error.0)?;
        if evaluation == Value::UNDEFINED {
            return Ok((None, exports));
        }
        let pending = scope.engine_frame().root(evaluation)?;
        let pending = scope.persist(pending).map_err(|error| error.0)?;
        Ok((Some(pending), exports))
    })
}
