//! A value's type, and conversions between Rust and JavaScript values.

use crate::ops::call;
use crate::root::{Args, ExecCtx, Handle, Persistent};
use crate::value::{Abrupt, JsResult as RawResult, Value, ValueKind};

use super::scope::{arg_value, load_persistent, range_error, type_error, utf8_lossy};
use super::sealed::Token;
use super::{JsResult, Scope};

/// The JavaScript type reported by `typeof` except that `null` has its own
/// type.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, ValueType};
///
/// let mut engine = Engine::new().unwrap();
/// let kind = engine.eval_with("[1, 2]", |scope, value| {
///     Ok(scope.type_of(value))
/// });
/// assert_eq!(kind, Ok(ValueType::Object));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ValueType {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// `true` or `false`.
    Boolean,
    /// A number.
    Number,
    /// A bigint.
    BigInt,
    /// A string.
    String,
    /// A symbol.
    Symbol,
    /// An object that can't be called.
    Object,
    /// An object that can be called, such as a function or a callable proxy.
    Function,
}

impl ValueType {
    /// The name `typeof` gives, or `"null"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::Null => "null",
            Self::Boolean => "boolean",
            Self::Number => "number",
            Self::BigInt => "bigint",
            Self::String => "string",
            Self::Symbol => "symbol",
            Self::Object => "object",
            Self::Function => "function",
        }
    }
}

/// A Rust value that can become a JavaScript value in a [`Scope`].
///
/// `()` and `None` become `undefined`. A [`Handle`] stays unchanged. A
/// [`Persistent`] or a reference to one yields the value it holds.
///
/// Integers become numbers. The conversion throws a RangeError for
/// magnitudes above 2<sup>53</sup> because not every integer above that
/// limit has an exact representation.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, Handle, IntoJs, JsResult, Scope};
///
/// struct Point { x: f64, y: f64 }
///
/// impl<'s> IntoJs<'s> for Point {
///     fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
///         let object = scope.new_object()?;
///         scope.set(object, "x", self.x)?;
///         scope.set(object, "y", self.y)?;
///         Ok(object)
///     }
/// }
///
/// let mut engine = Engine::new().unwrap();
/// let sum = engine.scope(|scope| {
///     let point = scope.to_js(Point { x: 1.0, y: 2.5 })?;
///     let x: f64 = scope.get(point, "x")?;
///     let y: f64 = scope.get(point, "y")?;
///     Ok(x + y)
/// });
/// assert_eq!(sum, Ok(3.5));
/// ```
pub trait IntoJs<'s> {
    /// Makes the JavaScript value.
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>>;

    /// Whether this is one of Sandbolt's own conversions, which the engine
    /// runs as its own code rather than as a host call.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized,
    {
        false
    }

    /// The conversion as the engine's own code, for Sandbolt's types. The
    /// engine runs it only where [`IntoJs::own`] says so.
    #[doc(hidden)]
    fn raw(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>>
    where
        Self: Sized,
    {
        unreachable!("only Sandbolt's own conversions run as engine code")
    }
}

/// A Rust value that can be read from a JavaScript value in a [`Scope`].
///
/// Reading is strict. A Rust type accepts only the corresponding JavaScript
/// type and throws a TypeError for any other type. For example, `f64`
/// accepts a number but not the string `"1"`. Integer types accept integral
/// numbers in range and throw a RangeError for other numbers.
///
/// `String` replaces unpaired surrogates with U+FFFD. `Option` converts
/// `undefined` and `null` to `None`. `()` accepts any value. A [`Handle`]
/// stays unchanged. A [`Persistent`] keeps the value rooted so
/// [`Engine::eval`](crate::embed::Engine::eval) can return it.
///
/// ```
/// use sandbolt_runtime::embed::{Engine};
///
/// let mut engine = Engine::new().unwrap();
/// let read = engine.eval_with("({ name: 'ada', age: 36 })", |scope, person| {
///     let name: String = scope.get(person, "name")?;
///     let age: u8 = scope.get(person, "age")?;
///     let email: Option<String> = scope.get(person, "email")?;
///     let wrong = scope.get::<u8>(person, "name");
///     assert!(scope.catch(wrong)?.is_err());
///     Ok((name, age, email))
/// });
/// assert_eq!(read, Ok(("ada".to_string(), 36, None)));
/// ```
pub trait FromJs<'s>: Sized {
    /// Reads the Rust value, or throws a TypeError or RangeError.
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self>;

    /// Whether this is one of Sandbolt's own conversions, which the engine
    /// runs as its own code rather than as a host call.
    #[doc(hidden)]
    fn own(_: Token) -> bool {
        false
    }

    /// The conversion as the engine's own code, for Sandbolt's types. The
    /// engine runs it only where [`FromJs::own`] says so.
    #[doc(hidden)]
    fn raw(_: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Token) -> RawResult<Self> {
        unreachable!("only Sandbolt's own conversions run as engine code")
    }
}

/// Makes `value`'s JavaScript value with one of Sandbolt's own conversions,
/// for host code that called it, through the gate.
fn own_into<'s, T: IntoJs<'s>>(value: T, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
    scope.engine(|ctx| IntoJs::raw(value, ctx, Token(())))
}

/// Reads `value` with one of Sandbolt's own conversions, for host code that
/// called it, through the gate.
fn own_from<'s, T: FromJs<'s>>(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<T> {
    scope.engine(|ctx| T::raw(ctx, value, Token(())))
}

impl<'s> Scope<'s> {
    /// The type of `value`.
    pub fn type_of(&self, value: Handle<'s>) -> ValueType {
        value_type(self.frame(), value)
    }

    /// Makes a JavaScript value from a Rust value.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, ValueType};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let text = scope.to_js("hi")?;
    ///     let nothing = scope.to_js(None::<f64>)?;
    ///     assert_eq!(scope.type_of(text), ValueType::String);
    ///     assert!(scope.is_undefined(nothing));
    ///     Ok(())
    /// }).unwrap();
    /// ```
    pub fn to_js<T: IntoJs<'s>>(&mut self, value: T) -> JsResult<Handle<'s>> {
        self.preflight()?;
        value.into_js(self)
    }

    /// Reads a Rust value from a JavaScript value, without coercion. See [`FromJs`].
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let n = engine.eval_with("6 * 7", |scope, value| {
    ///     scope.from_js::<i32>(value)
    /// });
    /// assert_eq!(n, Ok(42));
    /// ```
    pub fn from_js<T: FromJs<'s>>(&mut self, value: Handle<'s>) -> JsResult<T> {
        self.preflight()?;
        T::from_js(self, value)
    }

    /// Reads argument `index` of a host call as a Rust value. A missing
    /// argument is treated as `undefined` just as in JavaScript.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let greet = scope.new_raw_function("greet", 1, |scope, call| {
    ///         let name: Option<String> = scope.arg(call.args, 0)?;
    ///         let name = name.unwrap_or_else(|| "world".into());
    ///         scope.to_js(format!("hello, {name}"))
    ///     })?;
    ///     scope.define_global("greet", greet)
    /// }).unwrap();
    /// assert_eq!(engine.eval_to_string("greet()").unwrap(), "hello, world");
    /// assert_eq!(engine.eval_to_string("greet('ada')").unwrap(), "hello, ada");
    /// ```
    pub fn arg<T: FromJs<'s>>(&mut self, args: Args<'s>, index: usize) -> JsResult<T> {
        if T::own(Token(())) {
            return self.engine(|ctx| {
                let value = arg_value(ctx, args, index)?;
                T::raw(ctx, value, Token(()))
            });
        }
        let value = match args.get(index) {
            Some(value) => value,
            None => self.undefined()?,
        };
        self.preflight()?;
        T::from_js(self, value)
    }
}

/// The type of `value`.
pub(crate) fn value_type<'s>(ctx: &ExecCtx<'_, 's>, value: Handle<'s>) -> ValueType {
    match ctx.get(value).decode() {
        ValueKind::Float64(_) | ValueKind::Int32(_) => ValueType::Number,
        ValueKind::Bool(_) => ValueType::Boolean,
        ValueKind::Null => ValueType::Null,
        ValueKind::ShortBigInt(_) | ValueKind::BigInt(_) => ValueType::BigInt,
        ValueKind::String(_) => ValueType::String,
        ValueKind::Symbol(_) => ValueType::Symbol,
        ValueKind::Object(id) if call::is_callable(ctx.heap(), id) => ValueType::Function,
        ValueKind::Object(_) => ValueType::Object,
        _ => ValueType::Undefined,
    }
}

/// Throws the TypeError for a value of the wrong type.
pub(super) fn expected<'s>(ctx: &mut ExecCtx<'_, 's>, what: &str, value: Handle<'s>) -> Abrupt {
    let found = value_type(ctx, value).name();
    type_error(ctx, &format!("expected {what}, got {found}"))
}

impl<'s> IntoJs<'s> for Handle<'s> {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        scope.preflight()?;
        Ok(self)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, _: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        Ok(self)
    }
}

impl<'s> FromJs<'s> for Handle<'s> {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        scope.preflight()?;
        Ok(value)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(_: &mut ExecCtx<'_, 's>, value: Handle<'s>, _: Token) -> RawResult<Self> {
        Ok(value)
    }
}

impl<'s> IntoJs<'s> for &Persistent {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        load_persistent(ctx, self)
    }
}

impl<'s> IntoJs<'s> for Persistent {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        load_persistent(ctx, &self)
    }
}

impl<'s> FromJs<'s> for Persistent {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        own_from(scope, value)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, _: Token) -> RawResult<Self> {
        ctx.persist(value)
    }
}

impl<'s> IntoJs<'s> for () {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.root(Value::UNDEFINED)
    }
}

impl<'s> FromJs<'s> for () {
    fn from_js(scope: &mut Scope<'s>, _: Handle<'s>) -> JsResult<Self> {
        scope.preflight()
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(_: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Token) -> RawResult<Self> {
        Ok(())
    }
}

impl<'s> IntoJs<'s> for bool {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.root(Value::bool(self))
    }
}

impl<'s> FromJs<'s> for bool {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        own_from(scope, value)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, _: Token) -> RawResult<Self> {
        match ctx.get(value).decode() {
            ValueKind::Bool(value) => Ok(value),
            _ => Err(expected(ctx, "a boolean", value)),
        }
    }
}

impl<'s> IntoJs<'s> for f64 {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.root(Value::number(self))
    }
}

impl<'s> FromJs<'s> for f64 {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        own_from(scope, value)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, _: Token) -> RawResult<Self> {
        match ctx.get(value).as_number() {
            Some(number) => Ok(number),
            None => Err(expected(ctx, "a number", value)),
        }
    }
}

impl<'s> IntoJs<'s> for f32 {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.root(Value::number(f64::from(self)))
    }
}

impl<'s> FromJs<'s> for f32 {
    /// Rounds to the nearest `f32`, as `Math.fround` does.
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        own_from(scope, value)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, token: Token) -> RawResult<Self> {
        <f64 as FromJs<'s>>::raw(ctx, value, token).map(|n| n as f32)
    }
}

/// 2^53, past which not every integer is a number.
const MAX_EXACT: u128 = 1 << 53;

/// Makes an integer's number, as an `int32` where it fits.
fn integer<'s>(ctx: &mut ExecCtx<'_, 's>, value: i128) -> RawResult<Handle<'s>> {
    if let Ok(small) = i32::try_from(value) {
        return ctx.root(Value::int32(small));
    }
    if value.unsigned_abs() > MAX_EXACT {
        return Err(range_error(ctx, TOO_LARGE));
    }
    ctx.root(Value::number(value as f64))
}

/// Reads an integral number at least `min` and below `upper`. Both bounds
/// are powers of two or zero, so they're exact in `f64`.
fn read_integer<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
    min: f64,
    upper: f64,
    range: impl FnOnce() -> String,
) -> RawResult<f64> {
    let number = <f64 as FromJs<'s>>::raw(ctx, value, Token(()))?;
    if number.fract() != 0.0 || !(min..upper).contains(&number) {
        return Err(range_error(ctx, &range()));
    }
    Ok(number)
}

macro_rules! integers {
    ($($t:ty),*) => {$(
        impl<'s> IntoJs<'s> for $t {
            fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
                own_into(self, scope)
            }

            fn own(_: Token) -> bool {
                true
            }

            fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
                match i128::try_from(self) {
                    Ok(value) => integer(ctx, value),
                    Err(_) => Err(range_error(ctx, TOO_LARGE)),
                }
            }
        }

        impl<'s> FromJs<'s> for $t {
            fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
                own_from(scope, value)
            }

            fn own(_: Token) -> bool {
                true
            }

            fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, _: Token) -> RawResult<Self> {
                // MAX / 2 + 1 is a power of two, so the bound is exact.
                let upper = (<$t>::MAX / 2 + 1) as f64 * 2.0;
                let range = || format!("expected an integer from {} to {}", <$t>::MIN, <$t>::MAX);
                let number = read_integer(ctx, value, <$t>::MIN as f64, upper, range)?;
                Ok(number as $t)
            }
        }
    )*};
}

const TOO_LARGE: &str = "the integer is too large to be a number exactly";

integers!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

impl<'s> IntoJs<'s> for &str {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.new_string(self)
    }
}

impl<'s> IntoJs<'s> for &String {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.new_string(self)
    }
}

impl<'s> IntoJs<'s> for String {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::Conversion);
        ctx.new_string(&self)
    }
}

impl<'s> IntoJs<'s> for char {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        own_into(self, scope)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
        ctx.new_string(self.encode_utf8(&mut [0; 4]))
    }
}

impl<'s> FromJs<'s> for String {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        own_from(scope, value)
    }

    fn own(_: Token) -> bool {
        true
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, _: Token) -> RawResult<Self> {
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::Conversion);
        match utf8_lossy(ctx, value) {
            Some(text) => Ok(text),
            None => Err(expected(ctx, "a string", value)),
        }
    }
}

impl<'s, T: IntoJs<'s>> IntoJs<'s> for Option<T> {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        scope.preflight()?;
        match self {
            Some(value) => value.into_js(scope),
            None => scope.undefined(),
        }
    }

    fn own(token: Token) -> bool {
        <T as IntoJs<'s>>::own(token)
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<Handle<'s>> {
        match self {
            Some(value) => IntoJs::raw(value, ctx, token),
            None => ctx.root(Value::UNDEFINED),
        }
    }
}

impl<'s, T: FromJs<'s>> FromJs<'s> for Option<T> {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        scope.preflight()?;
        if scope.is_undefined(value) || scope.is_null(value) {
            return Ok(None);
        }
        T::from_js(scope, value).map(Some)
    }

    fn own(token: Token) -> bool {
        <T as FromJs<'s>>::own(token)
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, token: Token) -> RawResult<Self> {
        let read = ctx.get(value);
        if read == Value::UNDEFINED || read == Value::NULL {
            return Ok(None);
        }
        <T as FromJs<'s>>::raw(ctx, value, token).map(Some)
    }
}
