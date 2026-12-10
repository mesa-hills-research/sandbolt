//! Host functions written as plain Rust closures.

use std::fmt::Display;

use crate::host::{HostCall, HostFn};
use crate::object::ErrorKind;
use crate::root::Handle;

use super::sealed::Token;
use super::value::{FromJs, IntoJs};
use super::{Engine, EngineError, JsError, JsResult, Scope};

/// What a host function made from a closure may return: any value that
/// converts with [`IntoJs`], or a `Result` of one. An `Err` throws an
/// `Error` whose message is the error's `Display` text.
///
/// ```
/// use sandbolt_runtime::embed::Engine;
///
/// let mut engine = Engine::new().unwrap();
/// engine.define_function("half", |n: i32| if n % 2 == 0 { Ok(n / 2) } else { Err("odd") }).unwrap();
/// assert_eq!(engine.eval::<i32>("half(8)"), Ok(4));
/// let caught: String = engine.eval("try { half(7) } catch (e) { `${e.name}: ${e.message}` }").unwrap();
/// assert_eq!(caught, "Error: odd");
/// ```
///
/// The trait is sealed.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be returned from a host function",
    label = "this return type",
    note = "a host function returns a type that implements `IntoJs`, such as `()`, `bool`, `f64`, `i32`, `String` or `Vec<T>`, or a `Result` of one whose error implements `Display`"
)]
pub trait HostReturn: returned::Parts {
    #[doc(hidden)]
    fn into_handle<'s>(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Handle<'s>>;

    /// Whether the value converts with one of Sandbolt's own conversions.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized;
}

pub(crate) mod returned {
    use super::*;

    /// What a closure returned, as the value to convert or the text of the
    /// error to throw. Making the text runs the host's `Display`, so the
    /// host call that runs the closure makes it too.
    pub trait Parts {
        type Value: for<'s> IntoJs<'s>;
        /// What the host call hands back: the value, or for a `Result` the
        /// value or the error's text.
        type Ran;

        /// Makes what the host call hands back, under that host call.
        fn ran(self) -> Self::Ran;

        /// The value to convert, or the text of the error to throw.
        fn parts(ran: Self::Ran) -> Result<Self::Value, String>;
    }

    impl<T: for<'s> IntoJs<'s>> Parts for T {
        type Value = T;
        type Ran = T;

        #[inline]
        fn ran(self) -> T {
            self
        }

        #[inline]
        fn parts(ran: T) -> Result<T, String> {
            Ok(ran)
        }
    }

    impl<T: for<'s> IntoJs<'s>, E: Display> Parts for Result<T, E> {
        type Value = T;
        type Ran = Result<T, String>;

        fn ran(self) -> Result<T, String> {
            self.map_err(|error| error.to_string())
        }

        #[inline]
        fn parts(ran: Result<T, String>) -> Result<T, String> {
            ran
        }
    }
}

impl<T: for<'s> IntoJs<'s>> HostReturn for T {
    fn into_handle<'s>(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Handle<'s>> {
        self.into_js(scope)
    }

    fn own(token: Token) -> bool {
        <T as IntoJs<'static>>::own(token)
    }
}

impl<T: for<'s> IntoJs<'s>, E: Display> HostReturn for Result<T, E> {
    fn into_handle<'s>(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Handle<'s>> {
        match self {
            Ok(value) => value.into_js(scope),
            Err(error) => Err(scope.throw_error(&error.to_string())),
        }
    }

    fn own(token: Token) -> bool {
        <T as IntoJs<'static>>::own(token)
    }
}

/// Converts what a host's closure returned, which `ran` holds once the host
/// call that ran it and made any error's text returns: the value with one
/// of Sandbolt's own conversions, as engine code, or the error thrown.
pub(crate) fn returned<'s, R: HostReturn>(
    scope: &mut Scope<'s>,
    ran: std::thread::Result<<R as returned::Parts>::Ran>,
    token: Token,
) -> JsResult<Handle<'s>> {
    match <R as returned::Parts>::parts(scope.keep(ran)?) {
        Ok(value) => IntoJs::raw(value, scope.engine_frame(), token).map_err(JsError),
        Err(message) => Err(throw_message(scope, &message)),
    }
}

/// Throws an `Error` with `message` from an engine function, such as the
/// text of an error a host's closure returned.
pub(crate) fn throw_message(scope: &mut Scope<'_>, message: &str) -> JsError {
    let ctx = scope.engine_frame();
    ctx.discard_exception();
    JsError(ctx.throw_error(ErrorKind::Error, message))
}

/// A Rust closure that a script can call: `Fn(A, B, ..) -> R` with up to
/// eight arguments, which is `Send + Sync + 'static`.
///
/// Each argument is an owned type that implements [`FromJs`], read as
/// [`Scope::arg`] reads it, so a missing argument reads as `undefined` and
/// an `Option` makes it optional. The return is a [`HostReturn`]. The
/// function's `length` is the closure's number of arguments. Arguments past
/// those are ignored, and so is `this`.
///
/// A function that needs handles, `this`, `new.target` or any number of
/// arguments takes a [`Scope`] instead, through
/// [`Scope::new_raw_function`]. Shared mutable state goes in
/// [`Scope::state_mut`], in host data or in an atomic, since a host function
/// can call itself through JavaScript and so can't be `FnMut`.
///
/// ```
/// use sandbolt_runtime::embed::Engine;
///
/// let mut engine = Engine::new().unwrap();
/// engine.define_function("greet", |name: Option<String>| {
///     format!("hello, {}", name.unwrap_or_else(|| "world".into()))
/// }).unwrap();
/// assert_eq!(engine.eval::<String>("greet()").unwrap(), "hello, world");
/// assert_eq!(engine.eval::<String>("greet('ada')").unwrap(), "hello, ada");
/// assert_eq!(engine.eval::<u32>("greet.length").unwrap(), 1);
/// ```
///
/// A closure whose argument can't come from JavaScript is a compile error:
///
/// ```compile_fail,E0277
/// use sandbolt_runtime::embed::Engine;
///
/// let mut engine = Engine::new().unwrap();
/// engine.define_function("open", |path: std::path::PathBuf| path.exists()).unwrap();
/// ```
///
/// The trait is sealed.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a host function",
    label = "not a host function",
    note = "a host function is a closure `Fn(A, B, ..) -> R + Send + Sync + 'static` with up to eight arguments",
    note = "each argument is an owned type that implements `FromJs`, such as `bool`, `f64`, `i32`, `String`, `Option<T>` or `Vec<T>`",
    note = "it returns a type that implements `IntoJs`, such as `()`, `f64`, `String` or `Vec<T>`, or a `Result` of one whose error implements `Display`",
    note = "for handles, `this` or any number of arguments, use `Scope::new_raw_function`"
)]
pub trait HostFunction<Args>: Send + Sync + 'static {
    #[doc(hidden)]
    const LENGTH: u32;

    #[doc(hidden)]
    fn call<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
        token: Token,
    ) -> JsResult<Handle<'s>>;

    /// Whether every argument and the result convert with Sandbolt's own
    /// conversions, so the function is the engine's with one host call, the
    /// closure.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized;

    /// The call as the engine's own function: the arguments and the result
    /// convert as engine code, and only the closure, with any error's text,
    /// runs as a host call.
    #[doc(hidden)]
    fn call_engine<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
        token: Token,
    ) -> JsResult<Handle<'s>>;
}

macro_rules! arities {
    ($(($length:literal; $($arg:ident $index:tt),*)),+ $(,)?) => {$(
        impl<F, R, $($arg),*> HostFunction<($($arg,)*)> for F
        where
            F: Fn($($arg),*) -> R + Send + Sync + 'static,
            R: HostReturn,
            $($arg: for<'a> FromJs<'a>,)*
        {
            const LENGTH: u32 = $length;

            #[allow(non_snake_case, unused_variables)]
            fn call<'s>(
                &self,
                scope: &mut Scope<'s>,
                call: HostCall<'s>,
                token: Token,
            ) -> JsResult<Handle<'s>> {
                $(let $arg: $arg = scope.arg(call.args, $index)?;)*
                // A host's conversion may have swallowed a fault, and the
                // closure runs only while none stands.
                scope.preflight()?;
                self($($arg),*).into_handle(scope, token)
            }

            #[allow(unused_variables)]
            fn own(token: Token) -> bool {
                true $(&& <$arg as FromJs<'static>>::own(token))* && R::own(token)
            }

            #[allow(non_snake_case, unused_variables)]
            fn call_engine<'s>(
                &self,
                scope: &mut Scope<'s>,
                call: HostCall<'s>,
                token: Token,
            ) -> JsResult<Handle<'s>> {
                $(let $arg: $arg = scope.arg_raw(call.args, $index)?;)*
                let ran = crate::panics::host(|| returned::Parts::ran(self($($arg),*)));
                returned::<R>(scope, ran, token)
            }
        }
    )+};
}

arities!(
    (0;),
    (1; A 0),
    (2; A 0, B 1),
    (3; A 0, B 1, C 2),
    (4; A 0, B 1, C 2, D 3),
    (5; A 0, B 1, C 2, D 3, E 4),
    (6; A 0, B 1, C 2, D 3, E 4, G 5),
    (7; A 0, B 1, C 2, D 3, E 4, G 5, H 6),
    (8; A 0, B 1, C 2, D 3, E 4, G 5, H 6, I 7),
);

impl<'s> Scope<'s> {
    /// Makes a function from a Rust closure of plain Rust values. See
    /// [`HostFunction`] for what the closure may take and return.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let math = scope.new_object()?;
    ///     let add = scope.new_function("add", |a: f64, b: f64| a + b)?;
    ///     scope.define_method(math, "add", add)?;
    ///     scope.define_global("host", math)
    /// }).unwrap();
    /// assert_eq!(engine.eval::<f64>("host.add(1, 2)"), Ok(3.0));
    /// ```
    pub fn new_function<Args>(
        &mut self,
        name: &str,
        function: impl HostFunction<Args>,
    ) -> JsResult<Handle<'s>> {
        let length = length_of(&function);
        if own_of(&function) {
            let callback = crate::host::callback(move |scope, call| {
                function.call_engine(scope, call, Token(()))
            });
            self.new_callback_function(name, length, &mut Some(callback), true)
        } else {
            let callback =
                crate::host::callback(move |scope, call| function.call(scope, call, Token(())));
            self.new_callback_function(name, length, &mut Some(callback), false)
        }
    }
}

/// Whether a host function is the engine's with one host call, the closure.
fn own_of<Args, F: HostFunction<Args>>(_: &F) -> bool {
    F::own(Token(()))
}

/// The `length` of a host function.
fn length_of<Args, F: HostFunction<Args>>(_: &F) -> u32 {
    F::LENGTH
}

impl Engine {
    /// Defines a global function that runs a Rust closure of plain Rust
    /// values. See [`HostFunction`] for what the closure may take and
    /// return.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.define_function("add", |a: f64, b: f64| a + b).unwrap();
    /// engine.define_function("read", |path: String| std::fs::read_to_string(path)).unwrap();
    /// assert_eq!(engine.eval::<f64>("add(1, 2)"), Ok(3.0));
    /// let missing: String = engine.eval("try { read('/no/such/file') } catch (e) { e.name }").unwrap();
    /// assert_eq!(missing, "Error");
    /// ```
    pub fn define_function<Args>(
        &mut self,
        name: &str,
        function: impl HostFunction<Args>,
    ) -> Result<(), EngineError> {
        // Registering is engine work. The closure stays in this frame until
        // nothing can fail, so a failed registration leaves it with the host.
        let length = length_of(&function);
        if own_of(&function) {
            let callback = crate::host::callback(move |scope, call| {
                function.call_engine(scope, call, Token(()))
            });
            define_callback(self, name, length, callback, true)
        } else {
            let callback =
                crate::host::callback(move |scope, call| function.call(scope, call, Token(())));
            define_callback(self, name, length, callback, false)
        }
    }
}

/// Defines a global function `name` that runs `callback`, the engine's own
/// with `engine`. The callback stays in this frame until nothing can fail,
/// so a failed registration leaves it with the host.
fn define_callback(
    engine: &mut Engine,
    name: &str,
    length: u32,
    callback: impl HostFn,
    own: bool,
) -> Result<(), EngineError> {
    let mut callback = Some(callback);
    engine.0.scope_engine(|scope| {
        let ctx = scope.engine_frame();
        let defined = ctx
            .unset_function(name, length, &callback, own)
            .and_then(|function| {
                ctx.define_global(name, function)?;
                ctx.install_callback(function, &mut callback);
                Ok(())
            });
        defined.map_err(JsError)
    })
}
