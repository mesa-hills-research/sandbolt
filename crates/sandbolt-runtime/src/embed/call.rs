//! Calling JavaScript functions from Rust with Rust arguments.

use crate::ops::call;
use crate::root::Handle;

use super::value::{FromJs, IntoJs};
use super::{Engine, EngineError, JsError, JsResult, Scope};

mod sealed {
    use super::*;
    pub(super) use crate::embed::sealed::Token;

    pub trait Args<'s> {
        fn handles(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Vec<Handle<'s>>>;

        /// Whether every argument converts with one of Sandbolt's own
        /// conversions, which the engine runs as its own code.
        fn own(_: Token) -> bool
        where
            Self: Sized,
        {
            true
        }

        /// The handles, converted as the engine's own code.
        fn raw_handles(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Vec<Handle<'s>>>
        where
            Self: Sized,
        {
            self.handles(scope, token)
        }
    }

    impl<'s> Args<'s> for () {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(Vec::new())
        }
    }

    impl<'s> Args<'s> for &[Handle<'s>] {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self.to_vec())
        }
    }

    impl<'s> Args<'s> for Vec<Handle<'s>> {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self)
        }
    }

    impl<'s> Args<'s> for &Vec<Handle<'s>> {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self.clone())
        }
    }

    impl<'s, const N: usize> Args<'s> for &[Handle<'s>; N] {
        fn handles(self, _: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
            Ok(self.to_vec())
        }
    }

    macro_rules! tuples {
        ($(($($arg:ident),+)),+ $(,)?) => {$(
            impl<'s, $($arg: IntoJs<'s>),+> Args<'s> for ($($arg,)+) {
                #[allow(non_snake_case)]
                fn handles(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Vec<Handle<'s>>> {
                    let ($($arg,)+) = self;
                    Ok(vec![$($arg.into_js(scope)?),+])
                }

                fn own(token: Token) -> bool {
                    true $(&& <$arg as IntoJs<'s>>::own(token))+
                }

                #[allow(non_snake_case)]
                fn raw_handles(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Vec<Handle<'s>>> {
                    let ($($arg,)+) = self;
                    Ok(vec![$(IntoJs::raw($arg, scope, token)?),+])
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

/// The arguments of a call from Rust: `()` for none, a tuple of up to eight
/// values that convert with [`IntoJs`], or a slice or `Vec` of handles.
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
/// A tuple of one value needs its trailing comma, as in `(value,)`. The
/// trait is sealed.
pub trait IntoArgs<'s>: sealed::Args<'s> {}

impl<'s, A: sealed::Args<'s>> IntoArgs<'s> for A {}

impl<'s> Scope<'s> {
    /// Calls a function with a receiver and arguments, and reads its result
    /// as a Rust type. Pass `()` as the receiver for `undefined`.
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
        let this = this.into_js(self)?;
        let args = self.args(args)?;
        let args = self.0.args(&args).map_err(JsError)?;
        let value = call::call(&mut self.0, function, this, args).map_err(JsError)?;
        let value = self.0.root(value).map_err(JsError)?;
        R::from_js(self, value)
    }

    /// The handles of `args`, in order.
    pub(super) fn args(&mut self, args: impl IntoArgs<'s>) -> JsResult<Vec<Handle<'s>>> {
        args.handles(self, sealed::Token(()))
    }
}

impl Engine {
    /// Calls the global function `name` with Rust arguments and reads its
    /// result as a Rust type, once the jobs the call left have run. The
    /// function gets `undefined` as `this`, as a call by name in a script
    /// does. A global that isn't a function throws a TypeError.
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
                    sealed::Args::raw_handles(args, scope, sealed::Token(()))?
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
