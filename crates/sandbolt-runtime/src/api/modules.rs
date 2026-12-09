//! Modules the host evaluates by name.

use super::*;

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

    /// Runs `source` as the module `name` and keeps its namespace and, while
    /// its top-level await runs, the promise that settles when it finishes.
    pub(crate) fn start_module(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(Option<Persistent>, Persistent), EngineError> {
        let options = EvalOptions {
            filename: name.to_owned(),
            module: true,
            ..EvalOptions::default()
        };
        self.entry(|engine| {
            // Before the source compiles, so a held name fails the same way
            // whatever the source holds.
            engine.begin_eval()?;
            engine.refuse_held_module(name)?;
            engine.eval_source(source, options, |ctx, evaluation| {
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
            })
        })
        .map_err(|failure| failure.error)
    }
}
