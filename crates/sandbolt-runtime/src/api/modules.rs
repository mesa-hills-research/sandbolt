//! Modules the host evaluates by name, from source or compiled.

use super::*;
use crate::embed::Module;

/// A module the host started: the promise its top-level await settles,
/// while it runs, and its namespace.
type Started = (Option<Persistent>, Persistent);

/// A module the host evaluates.
pub(crate) enum ModuleCode<'a> {
    /// Source to compile within the heap cap as the module `name`.
    Source { name: &'a str, source: &'a str },
    /// A module compiled beforehand, under the name it compiled with.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the code input of Engine::eval takes a Module")
    )]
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

impl JsEngine {
    /// Refuses to run a module under a name the engine holds, which would
    /// otherwise hand back the module it holds and run nothing.
    pub(super) fn refuse_held_module(&mut self, name: &str) -> Result<(), EvalFailure> {
        let realm = self.default_realm();
        let held = self
            .runtime
            .with_scope(realm, |ctx| exec::modules::holds(ctx, name));
        match held {
            Ok(false) => Ok(()),
            Ok(true) => Err(eval_failure(
                EngineError::Failed(format!("a module named {name:?} is already loaded")),
                EvalPhase::Resolution,
                None,
                None,
            )),
            Err(error) => Err(failure(&mut self.runtime, error, EvalPhase::Resolution)),
        }
    }

    /// Runs a module in one host call. A held name fails first, so it fails
    /// the same way whatever the source holds. Source compiles next, and
    /// then the module runs, and the call ends at one checkpoint however
    /// far it got.
    pub(crate) fn start_module(&mut self, code: ModuleCode<'_>) -> Result<Started, EngineError> {
        self.entry(|engine| {
            engine.begin_eval()?;
            engine.refuse_held_module(code.name())?;
            let compiled;
            let (image, source) = match code {
                ModuleCode::Source { name, source } => {
                    let options = EvalOptions {
                        filename: name.to_owned(),
                        module: true,
                        ..EvalOptions::default()
                    };
                    compiled = engine.compile_within_cap(source, &options)?;
                    (&compiled.0, &compiled.1)
                }
                ModuleCode::Compiled(module) => module.compiled(),
            };
            let name = &source.filename;
            engine.run_image(image, source, |ctx, evaluation| {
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
        let exports = scope.0.root(namespace)?;
        let exports = scope.persist(exports).map_err(|error| error.0)?;
        if evaluation == Value::UNDEFINED {
            return Ok((None, exports));
        }
        let pending = scope.0.root(evaluation)?;
        let pending = scope.persist(pending).map_err(|error| error.0)?;
        Ok((Some(pending), exports))
    })
}
