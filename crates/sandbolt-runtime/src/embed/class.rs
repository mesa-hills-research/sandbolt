//! A host data type defines methods once for all its instances.

use std::any::TypeId;
use std::fmt::Display;
use std::marker::PhantomData;

use crate::host::{BoxedFn, HostCall, HostClass, HostData};
use crate::root::{ExecCtx, Handle};
use crate::value::{JsResult as RawResult, Value};

use super::function::{HostReturn, returned, throw_message};
use super::property::define_property;
use super::scope::type_error;
use super::sealed::Token;
use super::value::FromJs;
use super::{JsError, JsResult, PropertyDescriptor, Scope};

/// A raw host function created once per class in the realm. It owns the
/// memory charged to it.
type Raw = BoxedFn;

/// A property a class puts on its prototype. Its closures wait in their
/// slots until their functions are made.
enum Member {
    Method { length: u32, run: Option<Raw> },
    Accessor { get: Option<Raw>, set: Option<Raw> },
}

/// A JavaScript class definition for a [`HostData`] type. Use
/// [`HostData::class`] to specify its name, shared methods and accessors,
/// and how `new` creates an instance.
///
/// ```
/// use sandbolt_runtime::embed::{ClassBuilder, Engine, HostData};
///
/// struct Counter(i32);
///
/// impl HostData for Counter {
///     fn class(class: &mut ClassBuilder<Self>) {
///         class.constructor(|start: i32| Counter(start));
///         class.method("add", |this: &mut Counter, by: i32| {
///             this.0 += by;
///             this.0
///         });
///         class.getter("value", |this: &Counter| this.0);
///     }
/// }
///
/// let mut engine = Engine::new().unwrap();
/// engine.scope(|scope| {
///     let counter = scope.new_host_object(Counter(1))?;
///     scope.define_global("counter", counter)?;
///     let class = scope.class::<Counter>()?;
///     scope.define_global("Counter", class)
/// }).unwrap();
/// assert_eq!(engine.eval::<i32>("counter.add(2); counter.value"), Ok(3));
/// assert_eq!(engine.eval::<i32>("new Counter(5).add(1)"), Ok(6));
/// assert_eq!(engine.eval::<bool>("counter instanceof Counter"), Ok(true));
/// ```
///
/// A method or accessor borrows the object's data only after converting the
/// arguments, so it can't call JavaScript while it holds the borrow.
/// Calling it on an object without data of the right type throws a
/// TypeError.
///
/// The class reserves the name `constructor`, so defining a member with
/// that name causes class construction to fail with a TypeError.
pub struct ClassBuilder<T> {
    name: String,
    /// The constructor's `length`.
    length: u32,
    constructor: Option<Raw>,
    members: Vec<(String, Member)>,
    _type: PhantomData<fn() -> T>,
}

impl<T: HostData> ClassBuilder<T> {
    fn new() -> Self {
        Self {
            name: short_name(std::any::type_name::<T>()).to_owned(),
            length: 0,
            constructor: None,
            members: Vec::new(),
            _type: PhantomData,
        }
    }

    /// Sets the class name used by the constructor and in error messages.
    /// This defaults to the Rust type name (for example, `Counter`).
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_owned();
        self
    }

    /// Lets scripts create an object with `new`. The closure takes plain
    /// Rust values converted just like host function arguments. It returns
    /// the object's data or a `Result`. An `Err` throws an `Error`. Without
    /// a constructor, `new` throws a TypeError.
    pub fn constructor<Args>(&mut self, constructor: impl HostConstructor<T, Args>) -> &mut Self {
        let length = constructor_length(&constructor);
        let run = if constructor_own(&constructor) {
            BoxedFn::new(
                move |scope, call| constructor.construct_engine(scope, call, Token(())),
                0,
                true,
            )
        } else {
            BoxedFn::new(
                move |scope, call| {
                    let data = constructor.construct(scope, call, Token(()))?;
                    scope.new_instance(&call, data)
                },
                0,
                false,
            )
        };
        self.length = length;
        self.constructor = Some(run);
        self
    }

    /// Adds a method. The closure takes the object's data as `&mut T` or
    /// `&T` followed by plain Rust values. It returns a result in the same
    /// way as a host function.
    pub fn method<Args>(&mut self, name: &str, method: impl HostMethod<T, Args>) -> &mut Self {
        let length = method_length(&method);
        let run = if method_own(&method) {
            BoxedFn::new(
                move |scope, call| method.call_engine(scope, call, Token(())),
                0,
                true,
            )
        } else {
            BoxedFn::new(
                move |scope, call| method.call(scope, call, Token(())),
                0,
                false,
            )
        };
        let run = Some(run);
        self.put(name, Member::Method { length, run });
        self
    }

    /// Adds a getter. The property is read-only unless you also add a
    /// setter with the same name.
    pub fn getter<R: HostReturn>(
        &mut self,
        name: &str,
        getter: impl Fn(&T) -> R + Send + Sync + 'static,
    ) -> &mut Self {
        let get = if R::own(Token(())) {
            BoxedFn::new(
                move |scope, call| {
                    let this = scope.engine_frame().host_data::<T>(call.this);
                    let this = this.map_err(JsError)?;
                    let ran = crate::panics::host(|| returned::Parts::ran(getter(this)));
                    returned::<R>(scope, ran, Token(()))
                },
                0,
                true,
            )
        } else {
            BoxedFn::new(
                move |scope, call| {
                    let this = scope.host_data::<T>(call.this)?;
                    getter(this).into_handle(scope, Token(()))
                },
                0,
                false,
            )
        };
        self.accessor(name, Some(get), None);
        self
    }

    /// Adds a setter. The engine converts the value like a function
    /// argument. Returning `Err` throws an `Error`.
    pub fn setter<A: for<'a> FromJs<'a>, R: HostReturn>(
        &mut self,
        name: &str,
        setter: impl Fn(&mut T, A) -> R + Send + Sync + 'static,
    ) -> &mut Self {
        let set = if <A as FromJs<'static>>::own(Token(())) && R::own(Token(())) {
            BoxedFn::new(
                move |scope, call| {
                    let value: A = scope.arg_raw(call.args, 0)?;
                    let this = scope.engine_frame().host_data_mut::<T>(call.this);
                    let this = this.map_err(JsError)?;
                    let ran = crate::panics::host(|| returned::Parts::ran(setter(this, value)));
                    returned::<R>(scope, ran, Token(()))?;
                    let undefined = scope.engine_frame().root(Value::UNDEFINED);
                    undefined.map_err(JsError)
                },
                0,
                true,
            )
        } else {
            BoxedFn::new(
                move |scope, call| {
                    let value: A = scope.arg(call.args, 0)?;
                    let this = scope.host_data_mut::<T>(call.this)?;
                    let result = setter(this, value);
                    result.into_handle(scope, Token(()))?;
                    scope.undefined()
                },
                0,
                false,
            )
        };
        self.accessor(name, None, Some(set));
        self
    }

    fn accessor(&mut self, name: &str, get: Option<Raw>, set: Option<Raw>) {
        if let Some((
            _,
            Member::Accessor {
                get: old_get,
                set: old_set,
            },
        )) = self.members.iter_mut().find(|(known, _)| known == name)
        {
            if get.is_some() {
                *old_get = get;
            }
            if set.is_some() {
                *old_set = set;
            }
            return;
        }
        self.put(name, Member::Accessor { get, set });
    }

    /// Adds a member, replacing one of the same name.
    fn put(&mut self, name: &str, member: Member) {
        match self.members.iter_mut().find(|(known, _)| known == name) {
            Some((_, old)) => *old = member,
            None => self.members.push((name.to_owned(), member)),
        }
    }
}

/// Wraps the closure in `slot` to check that the receiver holds a `T`.
/// Otherwise the wrapper throws a TypeError naming the class and member.
/// Building the message first leaves the closure in its slot if formatting
/// fails.
fn on_receiver<T: HostData>(class: &str, member: &str, slot: &mut Option<Raw>) {
    #[cfg(any(test, feature = "internal"))]
    crate::panics::reach(crate::panics::PanicPoint::Registration);
    let message = format!("{class}.prototype.{member} called on an object that isn't a {class}");
    let Some(run) = slot.take() else {
        return;
    };
    let held = message.capacity().saturating_add(run.bytes());
    let engine = run.engine();
    *slot = Some(BoxedFn::new(
        move |scope, call| match scope.try_host_data::<T>(call.this) {
            Some(_) => run.call(scope, call),
            None => Err(scope.throw_type_error(&message)),
        },
        held,
        engine,
    ));
}

/// Wraps the closure in `slot` for calls with `new`. A call without it
/// throws a TypeError naming the class. The message is made first, so the
/// closure stays in its slot if that fails.
fn with_new(class: &str, slot: &mut Option<Raw>) {
    let message = format!("class constructor {class} can't be called without 'new'");
    let Some(run) = slot.take() else {
        return;
    };
    let held = message.capacity().saturating_add(run.bytes());
    let engine = run.engine();
    *slot = Some(BoxedFn::new(
        move |scope, call| match call.new_target {
            Some(_) => run.call(scope, call),
            None => Err(scope.throw_type_error(&message)),
        },
        held,
        engine,
    ));
}

impl<T> std::fmt::Debug for ClassBuilder<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClassBuilder")
            .field("name", &self.name)
            .field("members", &self.members.len())
            .finish_non_exhaustive()
    }
}

/// The type's name without its path or generic arguments.
fn short_name(full: &str) -> &str {
    let plain = full.split('<').next().unwrap_or(full);
    plain.rsplit("::").next().unwrap_or(plain)
}

fn constructor_length<T, Args, C: HostConstructor<T, Args>>(_: &C) -> u32 {
    C::LENGTH
}

fn method_length<T, Args, M: HostMethod<T, Args>>(_: &M) -> u32 {
    M::LENGTH
}

fn constructor_own<T, Args, C: HostConstructor<T, Args>>(_: &C) -> bool {
    C::own(Token(()))
}

fn method_own<T, Args, M: HostMethod<T, Args>>(_: &M) -> bool {
    M::own(Token(()))
}

impl<'s> Scope<'s> {
    /// Creates an object containing `data` with the prototype defined by
    /// [`HostData::class`]. The realm builds the prototype the first time
    /// it encounters the type, so all objects of that type share it.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, HostData};
    ///
    /// struct Token(u32);
    /// impl HostData for Token {}
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let same = engine.scope(|scope| {
    ///     let a = scope.new_host_object(Token(1))?;
    ///     let b = scope.new_host_object(Token(2))?;
    ///     scope.define_global("a", a)?;
    ///     scope.define_global("b", b)?;
    ///     Ok(scope.host_data::<Token>(b)?.0)
    /// });
    /// assert_eq!(same, Ok(2));
    /// assert_eq!(engine.eval::<bool>("Object.getPrototypeOf(a) === Object.getPrototypeOf(b)"), Ok(true));
    /// ```
    pub fn new_host_object<T: HostData>(&mut self, data: T) -> JsResult<Handle<'s>> {
        // The data waits in this frame until it moves in last, so an object
        // that can't be made drops it here, the host's frame.
        let mut data = Some(data);
        let class = self.host_class::<T>()?;
        self.engine(|ctx| {
            let prototype = ctx.root(Value::object(class.prototype))?;
            ctx.new_host_object_from(Some(prototype), &mut data)
        })
    }

    /// Creates an object containing `data` and uses `prototype` instead of
    /// the class prototype. Pass an object or `null`.
    pub fn new_host_object_with_prototype<T: HostData>(
        &mut self,
        prototype: Handle<'s>,
        data: T,
    ) -> JsResult<Handle<'s>> {
        let mut data = Some(data);
        self.engine(|ctx| {
            let prototype = if ctx.get(prototype) == Value::NULL {
                None
            } else {
                ctx.object_id(prototype)?;
                Some(prototype)
            };
            ctx.new_host_object_from(prototype, &mut data)
        })
    }

    /// Returns the constructor defined by [`HostData::class`] for use with
    /// `new` and `instanceof`.
    pub fn class<T: HostData>(&mut self) -> JsResult<Handle<'s>> {
        let class = self.host_class::<T>()?;
        self.engine(|ctx| ctx.root(Value::object(class.constructor)))
    }

    /// Returns the realm's class for `T` and builds it on first use. The
    /// host defines it with [`HostData::class`] outside the gate. The
    /// builder holds each closure in this frame until the engine creates
    /// its function. Any remaining closures drop here in the host's frame.
    fn host_class<T: HostData>(&mut self) -> JsResult<HostClass> {
        let type_id = TypeId::of::<T>();
        let found = self.engine(|ctx| {
            let classes = &ctx.realm().host_classes;
            let found = classes.iter().find(|class| class.type_id == type_id);
            Ok(found.copied().ok_or_else(ClassBuilder::<T>::new))
        })?;
        let mut builder = match found {
            Ok(class) => return Ok(class),
            Err(builder) => builder,
        };
        T::class(&mut builder);
        self.engine(|ctx| register(ctx, type_id, &mut builder))
    }
}

/// Creates the class defined by `builder` along with its prototype and
/// constructor, then registers it in the realm. Each closure is wrapped and
/// taken from its slot only when the engine creates its function.
fn register<'s, T: HostData>(
    ctx: &mut ExecCtx<'_, 's>,
    type_id: TypeId,
    builder: &mut ClassBuilder<T>,
) -> RawResult<HostClass> {
    let ClassBuilder {
        name,
        length,
        constructor,
        members,
        ..
    } = builder;
    if members.iter().any(|(key, _)| key == "constructor") {
        let message = format!("{name} can't have a member named constructor, the class's own");
        return Err(type_error(ctx, &message));
    }
    let prototype = ctx.new_object()?;
    for (key, member) in members.iter_mut() {
        match member {
            Member::Method { length, run } => {
                on_receiver::<T>(name, key, run);
                let method = ctx.boxed_function(key, *length, None, run)?;
                ctx.define(prototype, key, method)?;
            }
            Member::Accessor { get, set } => {
                let mut descriptor = PropertyDescriptor::new()
                    .with_enumerable(false)
                    .with_configurable(true);
                if get.is_some() {
                    on_receiver::<T>(name, key, get);
                    let get = ctx.boxed_function(&format!("get {key}"), 0, None, get)?;
                    descriptor = descriptor.with_get(get);
                }
                if set.is_some() {
                    on_receiver::<T>(name, key, set);
                    let set = ctx.boxed_function(&format!("set {key}"), 1, None, set)?;
                    descriptor = descriptor.with_set(set);
                }
                let key = ctx.intern_str(key)?;
                define_property(ctx, prototype, key, descriptor)?;
            }
        }
    }
    if constructor.is_none() {
        let message = format!("{name} has no constructor");
        let held = message.capacity();
        *constructor = Some(BoxedFn::new(
            move |scope, _| Err(scope.throw_type_error(&message)),
            held,
            true,
        ));
    }
    with_new(name, constructor);
    let constructor = ctx.boxed_function(name, *length, Some(prototype), constructor)?;
    let class = HostClass {
        type_id,
        prototype: ctx.object_id(prototype)?,
        constructor: ctx.object_id(constructor)?,
    };
    let realm = ctx.realm_id();
    ctx.allocate(|runtime| {
        let ledger = runtime.heap.ledger.clone();
        let record = runtime.heap.realms.write(realm).unwrap();
        record.host_classes.push(&ledger, class)
    })?;
    Ok(class)
}

/// A Rust closure that constructs a host object for `new`. It takes up to
/// eight plain Rust values as arguments and has the signature
/// `Fn(A, B, ..) -> T` or `Fn(A, B, ..) -> Result<T, E>`. An `Err` throws
/// an `Error` with the error's `Display` text. The trait is sealed.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't construct `{T}`",
    label = "not a constructor for `{T}`",
    note = "a constructor is a closure `Fn(A, B, ..) -> T + Send + Sync + 'static` with up to eight arguments, or one that returns `Result<T, E>` with `E: Display`",
    note = "each argument is an owned type that implements `FromJs`, such as `bool`, `f64`, `i32`, `String`, `Option<T>` or `Vec<T>`"
)]
pub trait HostConstructor<T, Args>: Send + Sync + 'static {
    #[doc(hidden)]
    const LENGTH: u32;

    #[doc(hidden)]
    fn construct<'s>(&self, scope: &mut Scope<'s>, call: HostCall<'s>, token: Token)
    -> JsResult<T>;

    /// Returns whether all arguments use built-in conversions. If so, the
    /// constructor runs as engine code and makes one host call for the
    /// closure.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized;

    /// Runs the constructor as engine code. The engine converts the
    /// arguments and makes a host call only for the closure and any error
    /// formatting. It stores the data in the instance last.
    #[doc(hidden)]
    fn construct_engine<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
        token: Token,
    ) -> JsResult<Handle<'s>>;
}

/// A constructor result. This can be the data itself or a `Result`
/// containing it.
pub trait Constructed<T> {
    #[doc(hidden)]
    fn data(self, scope: &mut Scope<'_>, token: Token) -> JsResult<T>;

    /// Returns the data or the error message to throw. Formatting the
    /// message calls the host's `Display` implementation.
    #[doc(hidden)]
    fn split(self, token: Token) -> Result<T, String>;
}

impl<T: HostData> Constructed<T> for T {
    fn data(self, _: &mut Scope<'_>, _: Token) -> JsResult<T> {
        Ok(self)
    }

    fn split(self, _: Token) -> Result<T, String> {
        Ok(self)
    }
}

impl<T: HostData, E: Display> Constructed<T> for Result<T, E> {
    fn data(self, scope: &mut Scope<'_>, _: Token) -> JsResult<T> {
        self.map_err(|error| scope.throw_error(&error.to_string()))
    }

    fn split(self, _: Token) -> Result<T, String> {
        self.map_err(|error| error.to_string())
    }
}

/// A Rust closure that implements a method on a host data type. It takes a
/// receiver and up to eight more arguments as plain Rust values. The
/// signature is `Fn(&mut T, A, B, ..) -> R` or `Fn(&T, A, B, ..) -> R`. The
/// return type follows the same rules as for
/// [`HostFunction`](super::HostFunction).
///
/// A closure whose receiver isn't the class's type is a compile error:
///
/// ```compile_fail,E0277
/// use sandbolt_runtime::embed::{ClassBuilder, HostData};
///
/// struct Counter(i32);
/// struct Other;
///
/// impl HostData for Counter {
///     fn class(class: &mut ClassBuilder<Self>) {
///         class.method("reset", |this: &mut Other| {});
///     }
/// }
/// ```
///
/// The trait is sealed.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a method of `{T}`",
    label = "not a method of `{T}`",
    note = "a method is a closure `Fn(&mut T, A, B, ..) -> R` or `Fn(&T, A, B, ..) -> R`, `Send + Sync + 'static`, with up to eight more arguments; name the receiver's type, as in `|this: &mut T, ..|`",
    note = "each argument is an owned type that implements `FromJs`, such as `bool`, `f64`, `i32`, `String`, `Option<T>` or `Vec<T>`",
    note = "it returns a type that implements `IntoJs`, such as `()`, `f64`, `String` or `Vec<T>`, or a `Result` of one whose error implements `Display`"
)]
pub trait HostMethod<T, Args>: Send + Sync + 'static {
    #[doc(hidden)]
    const LENGTH: u32;

    #[doc(hidden)]
    fn call<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
        token: Token,
    ) -> JsResult<Handle<'s>>;

    /// Returns whether the arguments and result all use built-in
    /// conversions. If so, the method runs as engine code and makes one
    /// host call for the closure.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized;

    /// Runs the method as engine code. Only the closure and any error
    /// formatting run in the host call.
    #[doc(hidden)]
    fn call_engine<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
        token: Token,
    ) -> JsResult<Handle<'s>>;
}

mod receiver {
    /// A method that borrows its object's data to change it.
    pub struct Mut;
    /// A method that borrows its object's data to read it.
    pub struct Ref;
}

macro_rules! arities {
    ($(($length:literal; $($arg:ident $index:tt),*)),+ $(,)?) => {$(
        impl<T, F, C, $($arg),*> HostConstructor<T, ($($arg,)*)> for F
        where
            T: HostData,
            F: Fn($($arg),*) -> C + Send + Sync + 'static,
            C: Constructed<T>,
            $($arg: for<'a> FromJs<'a>,)*
        {
            const LENGTH: u32 = $length;

            #[allow(non_snake_case, unused_variables)]
            fn construct<'s>(
                &self,
                scope: &mut Scope<'s>,
                call: HostCall<'s>,
                token: Token,
            ) -> JsResult<T> {
                $(let $arg: $arg = scope.arg(call.args, $index)?;)*
                // A host's conversion may have swallowed a fault, and the
                // closure runs only while none stands.
                scope.preflight()?;
                self($($arg),*).data(scope, token)
            }

            #[allow(unused_variables)]
            fn own(token: Token) -> bool {
                true $(&& <$arg as FromJs<'static>>::own(token))*
            }

            #[allow(non_snake_case, unused_variables)]
            fn construct_engine<'s>(
                &self,
                scope: &mut Scope<'s>,
                call: HostCall<'s>,
                token: Token,
            ) -> JsResult<Handle<'s>> {
                $(let $arg: $arg = scope.arg_raw(call.args, $index)?;)*
                let ran = crate::panics::host(|| self($($arg),*).split(token));
                let data = match scope.keep(ran)? {
                    Ok(data) => data,
                    Err(message) => return Err(throw_message(scope, &message)),
                };
                scope.new_instance_last(&call, data)
            }
        }

        impl<T, F, R, $($arg),*> HostMethod<T, (receiver::Mut, $($arg,)*)> for F
        where
            T: HostData,
            F: Fn(&mut T, $($arg),*) -> R + Send + Sync + 'static,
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
                let this = scope.host_data_mut::<T>(call.this)?;
                let result = self(this, $($arg),*);
                result.into_handle(scope, token)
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
                let this = scope.engine_frame().host_data_mut::<T>(call.this);
                let this = this.map_err(JsError)?;
                let ran = crate::panics::host(|| returned::Parts::ran(self(this, $($arg),*)));
                returned::<R>(scope, ran, token)
            }
        }

        impl<T, F, R, $($arg),*> HostMethod<T, (receiver::Ref, $($arg,)*)> for F
        where
            T: HostData,
            F: Fn(&T, $($arg),*) -> R + Send + Sync + 'static,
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
                let this = scope.host_data::<T>(call.this)?;
                let result = self(this, $($arg),*);
                result.into_handle(scope, token)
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
                let this = scope.engine_frame().host_data::<T>(call.this);
                let this = this.map_err(JsError)?;
                let ran = crate::panics::host(|| returned::Parts::ran(self(this, $($arg),*)));
                returned::<R>(scope, ran, token)
            }
        }
    )+};
}

arities!(
    (0;),
    (1; A 0),
    (2; A 0, B 1),
    (3; A 0, B 1, C1 2),
    (4; A 0, B 1, C1 2, D 3),
    (5; A 0, B 1, C1 2, D 3, E 4),
    (6; A 0, B 1, C1 2, D 3, E 4, G 5),
    (7; A 0, B 1, C1 2, D 3, E 4, G 5, H 6),
    (8; A 0, B 1, C1 2, D 3, E 4, G 5, H 6, I 7),
);
