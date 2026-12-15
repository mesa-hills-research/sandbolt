//! Calling JavaScript functions from Rust with Rust arguments.

use crate::ops::call;
use crate::root::{ExecCtx, Handle};
use crate::value::JsResult as RawResult;

use super::scope::Input;
use super::value::{FromJs, IntoJs};
use super::{Engine, EngineError, JsError, JsResult, Scope};

mod sealed {
    use super::*;
    pub(super) use crate::embed::sealed::Token;

    pub trait Args<'s> {
        /// Converts arguments to handles using host conversions.
        fn handles(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Vec<Handle<'s>>>;

        /// Returns whether every argument uses a built-in conversion. The
        /// engine runs those conversions as engine code.
        fn own(_: Token) -> bool
        where
            Self: Sized,
        {
            true
        }

        /// Converts the arguments to handles as engine code. Used only when
        /// all arguments have built-in conversions.
        fn raw_handles(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<Vec<Handle<'s>>>
        where
            Self: Sized;
    }

    impl<'s> Args<'s> for () {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(Vec::new())
        }

        fn raw_handles(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Vec<Handle<'s>>> {
            Ok(Vec::new())
        }
    }

    impl<'s> Args<'s> for &[Handle<'s>] {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self.to_vec())
        }

        fn raw_handles(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Vec<Handle<'s>>> {
            Ok(self.to_vec())
        }
    }

    impl<'s> Args<'s> for Vec<Handle<'s>> {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self)
        }

        fn raw_handles(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Vec<Handle<'s>>> {
            Ok(self)
        }
    }

    impl<'s> Args<'s> for &Vec<Handle<'s>> {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self.clone())
        }

        fn raw_handles(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Vec<Handle<'s>>> {
            Ok(self.clone())
        }
    }

    impl<'s, const N: usize> Args<'s> for &[Handle<'s>; N] {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self.to_vec())
        }

        fn raw_handles(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Vec<Handle<'s>>> {
            Ok(self.to_vec())
        }
    }

    macro_rules! tuples {
        ($(($($arg:ident),+)),+ $(,)?) => {$(
            impl<'s, $($arg: IntoJs<'s>),+> Args<'s> for ($($arg,)+) {
                #[allow(non_snake_case)]
                fn handles(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
                    let ($($arg,)+) = self;
                    // A host's conversion may have swallowed a fault, so
                    // each converts only while none stands.
                    Ok(vec![$({
                        scope.preflight()?;
                        $arg.into_js(scope)?
                    }),+])
                }

                fn own(token: Token) -> bool {
                    true $(&& <$arg as IntoJs<'s>>::own(token))+
                }

                #[allow(non_snake_case)]
                fn raw_handles(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<Vec<Handle<'s>>> {
                    let ($($arg,)+) = self;
                    Ok(vec![$(IntoJs::raw($arg, ctx, token)?),+])
                }
            }
        )+};
    }

    tuples!(
        (A),
        (A, B),
        (A, B, C),
        (A, B, C, D),
        (A, B, C, D, E),
        (A, B, C, D, E, F),
        (A, B, C, D, E, F, G),
        (A, B, C, D, E, F, G, H),
    );
}

/// Arguments for a call from Rust. Use `()` for no arguments, a tuple of up
/// to eight values that implement [`IntoJs`], or a slice or `Vec` of
/// handles.
///
/// ```
/// use sandbolt_runtime::embed::Engine;
///
/// let mut engine = Engine::new().unwrap();
/// engine.run("function label(name, n) { return `${name} #${n}` }").unwrap();
/// let text: String = engine.call("label", ("order", 7)).unwrap();
/// assert_eq!(text, "order #7");
/// ```
///
/// A one-element tuple needs a trailing comma as in `(value,)`. The trait
/// is sealed.
pub trait IntoArgs<'s>: sealed::Args<'s> {}

impl<'s, A: sealed::Args<'s>> IntoArgs<'s> for A {}

impl<'s> Scope<'s> {
    /// Calls a function with a receiver and arguments and reads the result
    /// as a Rust type. Pass `()` for an `undefined` receiver.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let max = engine.scope(|scope| {
    ///     let global = scope.global()?;
    ///     let math = scope.get(global, "Math")?;
    ///     let max = scope.get(math, "max")?;
    ///     scope.call::<f64>(max, math, (3, 7.5))
    /// });
    /// assert_eq!(max, Ok(7.5));
    /// ```
    pub fn call<R: FromJs<'s>>(
        &mut self,
        function: Handle<'s>,
        this: impl IntoJs<'s>,
        args: impl IntoArgs<'s>,
    ) -> JsResult<R> {
        // The receiver converts before the arguments, so a receiver of
        // Sandbolt's that throws does before a host's argument converts.
        let this = match args_own(&args) {
            true => self.input(this)?,
            false => Input::Made(self.to_js(this)?),
        };
        let args = self.pack(args)?;
        self.engine_read(|ctx| {
            let this = this.handle(ctx)?;
            let args = args.handles(ctx)?;
            let args = ctx.args(&args)?;
            let value = call::call(ctx, function, this, args)?;
            ctx.root(value)
        })
    }

    /// `args` ready for the gate, as [`Self::input`] readies one value.
    pub(super) fn pack<A: IntoArgs<'s>>(&mut self, args: A) -> JsResult<Pack<'s, A>> {
        if A::own(sealed::Token(())) {
            return Ok(Pack::Own(args));
        }
        self.preflight()?;
        self.args(args).map(Pack::Made)
    }

    /// The handles of `args`, in order, with a host's conversions.
    pub(super) fn args(&mut self, args: impl IntoArgs<'s>) -> JsResult<Vec<Handle<'s>>> {
        args.handles(self, sealed::Token(()))
    }
}

/// Arguments on their way into the engine's gate.
pub(super) enum Pack<'s, A> {
    /// All of them Sandbolt's own, which convert inside the gate.
    Own(A),
    /// Some of them a host's, all converted before the gate.
    Made(Vec<Handle<'s>>),
}

impl<'s, A: IntoArgs<'s>> Pack<'s, A> {
    /// The handles, converted now if they're all Sandbolt's own.
    pub(super) fn handles(self, ctx: &mut ExecCtx<'_, 's>) -> RawResult<Vec<Handle<'s>>> {
        match self {
            Self::Own(args) => sealed::Args::raw_handles(args, ctx, sealed::Token(())),
            Self::Made(handles) => Ok(handles),
        }
    }
}

impl Engine {
    /// Calls the global function `name` with Rust arguments. Reads the
    /// result as a Rust type after the jobs queued by the call have run. As
    /// in a script that calls a function by name, `this` is `undefined`. A
    /// global that isn't a function throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.run("function area(w, h) { return w * h }").unwrap();
    /// let area: f64 = engine.call("area", (3, 4.5)).unwrap();
    /// assert_eq!(area, 13.5);
    /// ```
    pub fn call<R: for<'s> FromJs<'s>>(
        &mut self,
        name: &str,
        args: impl for<'s> IntoArgs<'s>,
    ) -> Result<R, EngineError> {
        // The arguments stay in this frame until they convert, so the engine
        // never drops a host value.
        let mut args = Some(args);
        self.0.call_public(
            |scope| {
                let global = scope.global()?;
                let function = scope.get(global, name)?;
                if !scope.is_callable(function) {
                    return Err(scope.throw_type_error(&format!("{name} is not a function")));
                }
                // A host type's conversions are host code.
                let args = args.take().expect("arguments convert once");
                // Sandbolt's own conversions are engine code, and a host's
                // convert the whole pack in one host call.
                let args = if args_own(&args) {
                    let ctx = scope.engine_frame();
                    sealed::Args::raw_handles(args, ctx, sealed::Token(())).map_err(JsError)?
                } else {
                    scope.host_call(|scope| scope.args(args))??
                };
                scope.call(function, (), args)
            },
            |scope, value| scope.dispatch_from_js(value),
        )
    }
}

/// Whether every argument in `args` converts with Sandbolt's own
/// conversions.
fn args_own<'s, A: IntoArgs<'s>>(_: &A) -> bool {
    A::own(sealed::Token(()))
}
