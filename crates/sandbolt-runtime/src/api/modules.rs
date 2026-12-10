//! Modules the host evaluates by name, from source or compiled.

use super::*;

/// A module the host started: the promise its top-level await settles,
/// while it runs, and its namespace.
type Started = (Option<Persistent>, Persistent);

/// A module compiled for the host. Compiling runs no JavaScript, so the
/// call ends at no checkpoint, and the jobs wait for the module's body.
struct Compiled(Result<(ProgramImage, SourceText), EvalFailure>);

impl Outcome for Compiled {
    fn stopped(self, error: EngineError) -> Self {
        Self(self.0.stopped(error))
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

    /// Compiles `source` as the module `name` within the room the heap cap
    /// leaves. A held name fails first, so it fails the same way whatever
    /// the source holds.
    pub(crate) fn compile_module(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(ProgramImage, SourceText), EngineError> {
        let options = EvalOptions {
            filename: name.to_owned(),
            module: true,
            ..EvalOptions::default()
        };
        let compiled = self.entry(|engine| {
            Compiled((|| {
                engine.begin_eval()?;
                engine.refuse_held_module(name)?;
                engine.compile_within_cap(source, &options)
            })())
        });
        compiled.0.map_err(|failure| failure.error)
    }

    /// Runs a compiled module under the name it compiled with, unless the
    /// engine holds that name, and keeps what the host reads once it
    /// finishes.
    pub(crate) fn start_module(
        &mut self,
        image: &ProgramImage,
        source: &SourceText,
    ) -> Result<Started, EngineError> {
        let name = &source.filename;
        self.entry(|engine| {
            engine.begin_eval()?;
            engine.refuse_held_module(name)?;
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
