//! Host data types described once, with the methods their objects share.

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

/// A raw host function, as the realm makes it once per class, which owns
/// the bytes it's charged for.
type Raw = BoxedFn;

/// A property a class puts on its prototype.
enum Member {
    Method { length: u32, run: Raw },
    Accessor { get: Option<Raw>, set: Option<Raw> },
}

/// Describes a [`HostData`] type to scripts, in [`HostData::class`]: its
/// name, the methods and accessors its objects share, and how `new` makes
/// one.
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
/// A method or accessor borrows the object's data for the call, after its
/// arguments convert, so it can't reach JavaScript while it holds it. Called
/// on an object without data of the type, it throws a TypeError. The name
/// `constructor` is the class's own, so a member by that name makes the
/// class fail to build with a TypeError.
pub struct ClassBuilder<T> {
    name: String,
    constructor: Option<(u32, Raw)>,
    members: Vec<(String, Member)>,
    _type: PhantomData<fn() -> T>,
}

impl<T: HostData> ClassBuilder<T> {
    fn new() -> Self {
        Self {
            name: short_name(std::any::type_name::<T>()).to_owned(),
            constructor: None,
            members: Vec::new(),
            _type: PhantomData,
        }
    }

    /// Names the class, which is its constructor's name and the name its
    /// errors give. Without one, the name is the type's own, such as
    /// `Counter`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_owned();
        self
    }

    /// Lets scripts make an object with `new`, from a closure of plain Rust
    /// values that returns the data, or a `Result` whose `Err` throws an
    /// `Error`. Its arguments convert as a host function's do. Without a
    /// constructor, `new` throws a TypeError.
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
        self.constructor = Some((length, run));
        self
    }

    /// Adds a method, a closure whose first argument is the object's data,
    /// as `&mut T` or `&T`, and whose others are plain Rust values. It
    /// returns as a host function does.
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
        self.put(name, Member::Method { length, run });
        self
    }

    /// Adds a read-only accessor, or the read half of one with a setter of
    /// the same name.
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
                    let ran = crate::panics::host(|| returned::Parts::parts(getter(this)));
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

    /// Adds the write half of an accessor. Its value converts as an
    /// argument does, and an `Err` it returns throws an `Error`.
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
                    let ran = crate::panics::host(|| returned::Parts::parts(setter(this, value)));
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

/// `run`, after a check that its receiver holds a `T`, which throws a
/// TypeError naming the class and the member otherwise.
fn on_receiver<T: HostData>(class: &str, member: &str, run: Raw) -> Raw {
    let message = format!("{class}.prototype.{member} called on an object that isn't a {class}");
    let held = message.capacity().saturating_add(run.bytes());
    let engine = run.engine();
    BoxedFn::new(
        move |scope, call| match scope.try_host_data::<T>(call.this) {
            Some(_) => run.call(scope, call),
            None => Err(scope.throw_type_error(&message)),
        },
        held,
        engine,
    )
}

/// `run` for calls with `new`. A call without it throws a TypeError naming
/// the class.
fn with_new(class: &str, run: Raw) -> Raw {
    let message = format!("class constructor {class} can't be called without 'new'");
    let held = message.capacity().saturating_add(run.bytes());
    let engine = run.engine();
    BoxedFn::new(
        move |scope, call| match call.new_target {
            Some(_) => run.call(scope, call),
            None => Err(scope.throw_type_error(&message)),
        },
        held,
        engine,
    )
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
    /// Makes an object that carries `data`. Its prototype is the class
    /// [`HostData::class`] describes, which the realm builds the first
    /// time it meets the type, so every object of the type shares it.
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

    /// Makes an object that carries `data`, with `prototype`, an object or
    /// `null`, in place of its class's.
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

    /// The constructor of the class [`HostData::class`] describes, for
    /// scripts to call with `new` and to test with `instanceof`.
    pub fn class<T: HostData>(&mut self) -> JsResult<Handle<'s>> {
        let class = self.host_class::<T>()?;
        self.engine(|ctx| ctx.root(Value::object(class.constructor)))
    }

    /// The realm's class for `T`, built the first time it's asked for. The
    /// host describes it with [`HostData::class`] before the gate, and its
    /// closures wait in this frame until they move in, so any that don't
    /// drop here, the host's frame.
    fn host_class<T: HostData>(&mut self) -> JsResult<HostClass> {
        let type_id = TypeId::of::<T>();
        let found = self.engine(|ctx| {
            let classes = &ctx.realm().host_classes;
            Ok(classes
                .iter()
                .find(|class| class.type_id == type_id)
                .copied())
        })?;
        if let Some(class) = found {
            return Ok(class);
        }
        let mut builder = ClassBuilder::<T>::new();
        T::class(&mut builder);
        let ClassBuilder {
            name,
            constructor,
            members,
            ..
        } = builder;
        let mut members: Vec<_> = members
            .into_iter()
            .map(|(key, member)| {
                let ready = match member {
                    Member::Method { length, run } => Ready::Method {
                        length,
                        run: Some(on_receiver::<T>(&name, &key, run)),
                    },
                    Member::Accessor { get, set } => Ready::Accessor {
                        get: get.map(|get| on_receiver::<T>(&name, &key, get)),
                        set: set.map(|set| on_receiver::<T>(&name, &key, set)),
                    },
                };
                (key, ready)
            })
            .collect();
        let (length, run) = constructor.unwrap_or_else(|| {
            let message = format!("{name} has no constructor");
            let held = message.capacity();
            let refuse = BoxedFn::new(
                move |scope, _| Err(scope.throw_type_error(&message)),
                held,
                true,
            );
            (0, refuse)
        });
        let mut constructor = Some(with_new(&name, run));
        self.engine(|ctx| {
            let made = Made {
                type_id,
                name: &name,
                length,
            };
            made.register(ctx, &mut members, &mut constructor)
        })
    }
}

/// A member's closures, wrapped for its class, waiting to move in.
enum Ready {
    Method { length: u32, run: Option<Raw> },
    Accessor { get: Option<Raw>, set: Option<Raw> },
}

/// A class the realm is making.
struct Made<'a> {
    type_id: TypeId,
    name: &'a str,
    length: u32,
}

impl Made<'_> {
    /// Makes the class's prototype and constructor with the closures in
    /// `members` and `constructor`, each taken from its slot only as its
    /// function is made, and records the class in the realm.
    fn register<'s>(
        &self,
        ctx: &mut ExecCtx<'_, 's>,
        members: &mut [(String, Ready)],
        constructor: &mut Option<Raw>,
    ) -> RawResult<HostClass> {
        let name = self.name;
        if members.iter().any(|(key, _)| key == "constructor") {
            let message = format!("{name} can't have a member named constructor, the class's own");
            return Err(type_error(ctx, &message));
        }
        let prototype = ctx.new_object()?;
        for (key, member) in members.iter_mut() {
            match member {
                Ready::Method { length, run } => {
                    let method = ctx.boxed_function(key, *length, None, run)?;
                    ctx.define(prototype, key, method)?;
                }
                Ready::Accessor { get, set } => {
                    let mut descriptor = PropertyDescriptor::new()
                        .with_enumerable(false)
                        .with_configurable(true);
                    if get.is_some() {
                        let get = ctx.boxed_function(&format!("get {key}"), 0, None, get)?;
                        descriptor = descriptor.with_get(get);
                    }
                    if set.is_some() {
                        let set = ctx.boxed_function(&format!("set {key}"), 1, None, set)?;
                        descriptor = descriptor.with_set(set);
                    }
                    let key = ctx.intern_str(key)?;
                    define_property(ctx, prototype, key, descriptor)?;
                }
            }
        }
        let constructor = ctx.boxed_function(name, self.length, Some(prototype), constructor)?;
        let class = HostClass {
            type_id: self.type_id,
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
}

/// A closure that makes a host data type's object for `new`:
/// `Fn(A, B, ..) -> T` or `-> Result<T, E>` with up to eight arguments of
/// plain Rust values. An `Err` throws an `Error` with its `Display` text.
/// The trait is sealed.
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

    /// Whether every argument converts with Sandbolt's own conversions, so
    /// the constructor is the engine's with one host call, the closure.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized;

    /// The constructor as the engine's own function: the arguments convert
    /// as engine code, only the closure and any error's text run as a host
    /// call, and the data goes into the instance last.
    #[doc(hidden)]
    fn construct_engine<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
        token: Token,
    ) -> JsResult<Handle<'s>>;
}

/// What a constructor may return: the data, or a `Result` of it.
pub trait Constructed<T> {
    #[doc(hidden)]
    fn data(self, scope: &mut Scope<'_>, token: Token) -> JsResult<T>;

    /// The data, or the text of the error to throw. Making the text runs
    /// the host's `Display`.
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

/// A closure that is a method of a host data type: `Fn(&mut T, A, B, ..)
/// -> R` or `Fn(&T, A, B, ..) -> R` with up to eight more arguments of
/// plain Rust values, returning as a [`HostFunction`](super::HostFunction)
/// does.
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

    /// Whether every argument and the result convert with Sandbolt's own
    /// conversions, so the method is the engine's with one host call, the
    /// closure.
    #[doc(hidden)]
    fn own(_: Token) -> bool
    where
        Self: Sized;

    /// The method as the engine's own function, with only the closure and
    /// any error's text as a host call.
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
                let ran = crate::panics::host(|| returned::Parts::parts(self(this, $($arg),*)));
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
                let ran = crate::panics::host(|| returned::Parts::parts(self(this, $($arg),*)));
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
