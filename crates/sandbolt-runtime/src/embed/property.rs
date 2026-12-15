//! Reading, writing, defining, and listing properties.

use crate::atom::{KeyKind, PropKey};
use crate::ops::property::{self, PropertyDescriptor as Descriptor};
use crate::ops::{call, convert};
use crate::root::{ExecCtx, Handle};
use crate::value::{JsResult as RawResult, Value};

use super::call::IntoArgs;
use super::scope::type_error;
use super::value::{FromJs, IntoJs, ValueType, value_type};
use super::{JsResult, Scope};

mod sealed {
    use super::*;
    pub(super) use crate::embed::sealed::Token;

    /// A key in the engine's own form, opaque outside this crate.
    pub struct RawKey(pub(super) PropKey);

    pub trait Key<'s> {
        fn key(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<RawKey>;
    }

    impl<'s> Key<'s> for &str {
        fn key(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<RawKey> {
            ctx.intern_str(self).map(RawKey)
        }
    }

    impl<'s> Key<'s> for &String {
        fn key(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<RawKey> {
            self.as_str().key(ctx, token)
        }
    }

    impl<'s> Key<'s> for String {
        fn key(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<RawKey> {
            self.as_str().key(ctx, token)
        }
    }

    impl<'s> Key<'s> for u32 {
        fn key(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<RawKey> {
            match PropKey::index(self) {
                Some(key) => Ok(RawKey(key)),
                None => self.to_string().key(ctx, token),
            }
        }
    }

    impl<'s> Key<'s> for Handle<'s> {
        fn key(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<RawKey> {
            convert::to_property_key(ctx, self).map(RawKey)
        }
    }
}

/// The engine's form of `key`.
pub(super) fn raw_key<'s>(ctx: &mut ExecCtx<'_, 's>, key: impl IntoKey<'s>) -> RawResult<PropKey> {
    key.key(ctx, sealed::Token(())).map(|key| key.0)
}

/// A property key supplied as a string, an array index, or a [`Handle`].
///
/// `&str`, `String`, and `u32` specify keys directly. As in JavaScript, a
/// `u32` up to 2<sup>32</sup> − 2 is an array index. Larger values become
/// decimal strings.
///
/// The engine converts a handle with ToPropertyKey. Symbols remain symbols
/// and numbers become strings. For objects, conversion may call `toString`
/// or `Symbol.toPrimitive`.
///
/// This trait is sealed, so you can accept keys generically but can't
/// implement the trait or convert a key yourself:
///
/// ```compile_fail
/// use sandbolt_runtime::embed::{IntoKey, Scope};
/// struct Name;
/// impl<'s> IntoKey<'s> for Name {}
/// ```
///
/// ```compile_fail
/// use sandbolt_runtime::embed::{IntoKey, Scope};
/// fn convert<'s>(scope: &mut Scope<'s>, key: impl IntoKey<'s>) {
///     let _ = key.key(scope);
/// }
/// ```
///
/// ```
/// use sandbolt_runtime::embed::{FromJs, Handle, IntoKey, JsResult, Scope};
/// fn read_twice<'s, T: FromJs<'s>>(
///     scope: &mut Scope<'s>,
///     object: Handle<'s>,
///     key: impl IntoKey<'s> + Copy,
/// ) -> JsResult<(T, T)> {
///     Ok((scope.get(object, key)?, scope.get(object, key)?))
/// }
/// ```
pub trait IntoKey<'s>: sealed::Key<'s> {}

impl<'s, K: sealed::Key<'s>> IntoKey<'s> for K {}

/// The optional attributes of a property as in JavaScript's
/// `Object.defineProperty`.
///
/// A descriptor with a value or `writable` describes a data property. A
/// descriptor with `get` or `set` describes an accessor. An omitted
/// attribute defaults to `false` for new properties and keeps its current
/// setting for existing properties. Reading a descriptor from an object
/// returns every attribute for that kind of property.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, PropertyDescriptor};
///
/// let mut engine = Engine::new().unwrap();
/// engine.scope(|scope| {
///     let object = scope.new_object()?;
///     let one = scope.to_js(1)?;
///     let fixed = PropertyDescriptor::new().with_value(one).with_enumerable(true);
///     scope.define_property(object, "id", fixed)?;
///     let read = scope.own_property_descriptor(object, "id")?.unwrap();
///     assert_eq!(read.writable(), Some(false));
///     assert_eq!(read.enumerable(), Some(true));
///     assert_eq!(read.configurable(), Some(false));
///     let failed = scope.set(object, "id", 2);
///     assert!(scope.catch(failed)?.is_err());
///     Ok(())
/// }).unwrap();
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct PropertyDescriptor<'s> {
    value: Option<Handle<'s>>,
    writable: Option<bool>,
    get: Option<Handle<'s>>,
    set: Option<Handle<'s>>,
    enumerable: Option<bool>,
    configurable: Option<bool>,
}

impl<'s> PropertyDescriptor<'s> {
    /// A descriptor with no attributes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the value of a data property.
    pub fn with_value(mut self, value: Handle<'s>) -> Self {
        self.value = Some(value);
        self
    }

    /// Sets whether assignment can change a data property.
    pub fn with_writable(mut self, writable: bool) -> Self {
        self.writable = Some(writable);
        self
    }

    /// Sets an accessor's getter, a function or `undefined`.
    pub fn with_get(mut self, get: Handle<'s>) -> Self {
        self.get = Some(get);
        self
    }

    /// Sets an accessor's setter, a function or `undefined`.
    pub fn with_set(mut self, set: Handle<'s>) -> Self {
        self.set = Some(set);
        self
    }

    /// Sets whether the property shows in `for...in` and `Object.keys`.
    pub fn with_enumerable(mut self, enumerable: bool) -> Self {
        self.enumerable = Some(enumerable);
        self
    }

    /// Sets whether the property can be deleted or its attributes changed.
    pub fn with_configurable(mut self, configurable: bool) -> Self {
        self.configurable = Some(configurable);
        self
    }

    /// The value of a data property.
    pub fn value(&self) -> Option<Handle<'s>> {
        self.value
    }

    /// Whether assignment can change a data property.
    pub fn writable(&self) -> Option<bool> {
        self.writable
    }

    /// An accessor's getter.
    pub fn get(&self) -> Option<Handle<'s>> {
        self.get
    }

    /// An accessor's setter.
    pub fn set(&self) -> Option<Handle<'s>> {
        self.set
    }

    /// Whether the property is enumerable.
    pub fn enumerable(&self) -> Option<bool> {
        self.enumerable
    }

    /// Whether the property is configurable.
    pub fn configurable(&self) -> Option<bool> {
        self.configurable
    }

    /// Whether the descriptor has a getter or a setter.
    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    /// Whether the descriptor has a value or `writable`.
    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }
}

impl<'s> Scope<'s> {
    /// Reads `object[key]` as a Rust value and runs any applicable getter
    /// or proxy trap. Primitive values use their prototypes, so you can
    /// read a string's `length`. `null` and `undefined` throw a TypeError
    /// before key conversion.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, Handle};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let found = engine.eval_with("({ list: [3, 4] })", |scope, object| {
    ///     let list: Handle = scope.get(object, "list")?;
    ///     let second: f64 = scope.get(list, 1)?;
    ///     let length: u32 = scope.get(list, "length")?;
    ///     Ok((second, length))
    /// });
    /// assert_eq!(found, Ok((4.0, 2)));
    /// ```
    pub fn get<T: FromJs<'s>>(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<T> {
        self.engine_read(|ctx| get_value(ctx, object, key))
    }

    /// Assigns `object[key] = value` and runs any applicable setter or
    /// proxy trap. Assignments forbidden in strict mode throw a TypeError.
    /// Examples include writing to a read-only property and adding a
    /// property to a primitive. `null` and `undefined` throw before key
    /// conversion.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let config = scope.new_object()?;
    ///     scope.set(config, "name", "demo")?;
    ///     scope.set(config, "retries", 3)?;
    ///     scope.define_global("config", config)
    /// }).unwrap();
    /// let text = engine.eval_to_string("JSON.stringify(config)");
    /// assert_eq!(text.unwrap(), r#"{"name":"demo","retries":3}"#);
    /// ```
    pub fn set(
        &mut self,
        object: Handle<'s>,
        key: impl IntoKey<'s>,
        value: impl IntoJs<'s>,
    ) -> JsResult<()> {
        let target = |ctx: &mut ExecCtx<'_, 's>| {
            not_nullish(ctx, object, "set")?;
            // A primitive is the receiver, so an inherited setter sees it
            // as `this`, and its wrapper is where the lookup starts.
            let target = convert::to_object(ctx, object)?;
            Ok((target, raw_key(ctx, key)?))
        };
        let set = |ctx: &mut ExecCtx<'_, 's>, (target, key): (Handle<'s>, PropKey), value| {
            property::set_property_with_receiver_strict(ctx, target, key, value, object, true)
        };
        if own(&value) {
            return self.engine(|ctx| {
                let target = target(ctx)?;
                let value = IntoJs::raw(value, ctx, sealed::Token(()))?;
                set(ctx, target, value)
            });
        }
        // A host's value converts after the key, as one of Sandbolt's own
        // does, between two steps in the engine.
        let target = self.engine(target)?;
        let value = value.into_js(self)?;
        self.engine(|ctx| set(ctx, target, value))
    }

    /// Checks whether `object` has an own or inherited property named
    /// `key`. Like JavaScript's `in`, this throws a TypeError before key
    /// conversion if the value isn't an object.
    pub fn has(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<bool> {
        self.engine(|ctx| {
            ctx.object_id(object)?;
            let key = raw_key(ctx, key)?;
            property::has_property(ctx, object, key)
        })
    }

    /// Checks whether `object` has its own property named `key` as
    /// `Object.hasOwn` does. Primitives convert to wrapper objects first,
    /// so strings have index properties. `null` and `undefined` throw a
    /// TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     scope.set(object, "own", true)?;
    ///     assert!(scope.has_own(object, "own")?);
    ///     assert!(!scope.has_own(object, "toString")?);
    ///     assert!(scope.has(object, "toString")?);
    ///     Ok(())
    /// }).unwrap();
    /// ```
    pub fn has_own(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<bool> {
        self.engine(|ctx| {
            let object = convert::to_object(ctx, object)?;
            let key = raw_key(ctx, key)?;
            let attributes = property::get_own_property_attributes(ctx, object, key)?;
            Ok(attributes.is_some())
        })
    }

    /// Deletes `object[key]` as in strict mode. Deleting a missing property
    /// succeeds. Trying to delete a property that can't be removed throws a
    /// TypeError. As with `delete`, primitives convert to wrapper objects
    /// first. `null` and `undefined` throw a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     scope.set(object, "temporary", 1)?;
    ///     scope.delete(object, "temporary")?;
    ///     assert!(!scope.has_own(object, "temporary")?);
    ///     let global = scope.global()?;
    ///     let failed = scope.delete(global, "undefined");
    ///     assert!(scope.catch(failed)?.is_err());
    ///     Ok(())
    /// }).unwrap();
    /// ```
    pub fn delete(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<()> {
        self.engine(|ctx| {
            let object = convert::to_object(ctx, object)?;
            let key = raw_key(ctx, key)?;
            if property::delete_property(ctx, object, key)? {
                return Ok(());
            }
            let name = property::key_text(ctx.heap(), key);
            Err(type_error(ctx, &format!("cannot delete property '{name}'")))
        })
    }

    /// Defines or changes an own property of `object` named `key` as
    /// `Object.defineProperty` does. Throws a TypeError if the value isn't
    /// an object, the descriptor mixes data and accessor attributes, or the
    /// property disallows the change. A getter or setter other than a
    /// function or `undefined` also throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, PropertyDescriptor};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     let getter = scope.new_raw_function("get area", 0, |scope, _| scope.to_js(12))?;
    ///     let area = PropertyDescriptor::new().with_get(getter).with_enumerable(true);
    ///     scope.define_property(object, "area", area)?;
    ///     scope.define_global("rect", object)
    /// }).unwrap();
    /// assert_eq!(engine.eval_to_string("rect.area").unwrap(), "12");
    /// ```
    pub fn define_property(
        &mut self,
        object: Handle<'s>,
        key: impl IntoKey<'s>,
        descriptor: PropertyDescriptor<'s>,
    ) -> JsResult<()> {
        self.engine(|ctx| {
            ctx.object_id(object)?;
            let key = raw_key(ctx, key)?;
            define_property(ctx, object, key, descriptor)
        })
    }

    /// Returns the descriptor for the own property `key` of `object` or
    /// `None` if absent. The descriptor includes all attributes as in
    /// `Object.getOwnPropertyDescriptor`. Primitives convert to wrapper
    /// objects first. `null` and `undefined` throw a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let pi = engine.eval_with("Math", |scope, math| {
    ///     let pi = scope.own_property_descriptor(math, "PI")?.unwrap();
    ///     assert_eq!(pi.writable(), Some(false));
    ///     scope.from_js::<f64>(pi.value().unwrap())
    /// });
    /// assert_eq!(pi, Ok(std::f64::consts::PI));
    /// ```
    pub fn own_property_descriptor(
        &mut self,
        object: Handle<'s>,
        key: impl IntoKey<'s>,
    ) -> JsResult<Option<PropertyDescriptor<'s>>> {
        self.engine(|ctx| {
            let object = convert::to_object(ctx, object)?;
            let key = raw_key(ctx, key)?;
            let object = ctx.get(object);
            // Room for the three values, so rooting them can't collect one
            // that's not rooted yet.
            ctx.reserve_stack(3)?;
            let found = ctx.with_scope(|ctx| {
                let object = ctx.root(object)?;
                property::get_own_property_descriptor(ctx, object, key)
            })?;
            let Some(found) = found else {
                return Ok(None);
            };
            let mut root = |value: Option<Value>| value.map(|value| ctx.root(value)).transpose();
            Ok(Some(PropertyDescriptor {
                value: root(found.value)?,
                get: root(found.get)?,
                set: root(found.set)?,
                writable: found.writable,
                enumerable: found.enumerable,
                configurable: found.configurable,
            }))
        })
    }

    /// Returns all own property keys of `object` in the order used by
    /// `Reflect.ownKeys`. This includes strings and symbols. Array indices
    /// are strings. As with `Object.getOwnPropertyNames`, primitives
    /// convert to wrapper objects first. `null` and `undefined` throw a
    /// TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "({ b: 1, a: 2, 1: 3, [Symbol('s')]: 4 })";
    /// let keys = engine.eval_with(source, |scope, object| {
    ///     let keys = scope.own_keys(object)?;
    ///     Ok(keys.into_iter().map(|key| scope.as_utf8_lossy(key)).collect::<Vec<_>>())
    /// });
    /// let names = [Some("1"), Some("b"), Some("a"), None].map(|n| n.map(String::from));
    /// assert_eq!(keys, Ok(names.to_vec()));
    /// ```
    ///
    /// The keys are handles in this scope, so they can't leave it:
    ///
    /// ```compile_fail
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let keys = engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     scope.own_keys(object)
    /// });
    /// ```
    pub fn own_keys(&mut self, object: Handle<'s>) -> JsResult<Vec<Handle<'s>>> {
        self.engine(|ctx| {
            let object = convert::to_object(ctx, object)?;
            let keys = property::own_property_keys(ctx, object)?;
            let mut handles = Vec::with_capacity(keys.len());
            for key in keys.iter() {
                handles.push(convert::key_value(ctx, *key)?);
            }
            Ok(handles)
        })
    }

    /// Returns the enumerable string keys of `object`'s own properties in
    /// the order used by `Object.keys`. Primitives convert to wrapper
    /// objects first.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "Object.defineProperty({ x: 1, y: 2 }, 'hidden', { value: 3 })";
    /// let keys = engine.eval_with(source, |scope, object| {
    ///     let keys = scope.keys(object)?;
    ///     keys.into_iter().map(|key| scope.from_js::<String>(key)).collect::<Result<Vec<_>, _>>()
    /// });
    /// assert_eq!(keys, Ok(vec!["x".to_string(), "y".to_string()]));
    /// ```
    pub fn keys(&mut self, object: Handle<'s>) -> JsResult<Vec<Handle<'s>>> {
        self.engine(|ctx| {
            let object = convert::to_object(ctx, object)?;
            let keys = property::own_property_keys(ctx, object)?;
            let mut handles = Vec::new();
            for &key in keys.iter() {
                if matches!(key.decode(), KeyKind::Symbol(_)) {
                    continue;
                }
                let attributes = property::get_own_property_attributes(ctx, object, key)?;
                if attributes.is_some_and(|found| found.enumerable) {
                    handles.push(convert::key_value(ctx, key)?);
                }
            }
            Ok(handles)
        })
    }

    /// Calls `constructor` with `new` and the given arguments.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let size = engine.scope(|scope| {
    ///     let global = scope.global()?;
    ///     let map_class = scope.get(global, "Map")?;
    ///     let map = scope.construct(map_class, ())?;
    ///     let set = scope.get(map, "set")?;
    ///     scope.call::<()>(set, map, ("k", 1))?;
    ///     scope.get::<u32>(map, "size")
    /// });
    /// assert_eq!(size, Ok(1));
    /// ```
    pub fn construct(
        &mut self,
        constructor: Handle<'s>,
        args: impl IntoArgs<'s>,
    ) -> JsResult<Handle<'s>> {
        let args = self.pack(args)?;
        self.engine(|ctx| {
            let args = args.handles(ctx)?;
            let args = ctx.args(&args)?;
            let value = call::construct(ctx, constructor, args, constructor)?;
            ctx.root(value)
        })
    }

    /// Whether `value` can be called.
    pub(super) fn is_callable(&self, value: Handle<'s>) -> bool {
        is_callable(self.frame(), value)
    }
}

/// Whether `value` can be called.
pub(super) fn is_callable<'s>(ctx: &ExecCtx<'_, 's>, value: Handle<'s>) -> bool {
    let value = ctx.get(value);
    value
        .as_object()
        .is_some_and(|id| call::is_callable(ctx.heap(), id))
}

/// Whether a value of `T` converts with one of Sandbolt's own conversions.
fn own<'s, T: IntoJs<'s>>(_: &T) -> bool {
    T::own(sealed::Token(()))
}

/// A TypeError when `value` is `null` or `undefined`, for a property access
/// that would `action` it.
fn not_nullish<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, action: &str) -> RawResult<()> {
    let kind = match value_type(ctx, value) {
        ValueType::Null => "null",
        ValueType::Undefined => "undefined",
        _ => return Ok(()),
    };
    Err(type_error(
        ctx,
        &format!("cannot {action} a property of {kind}"),
    ))
}

/// `object[key]`, rooted, as [`Scope::get`] reads it.
pub(super) fn get_value<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    object: Handle<'s>,
    key: impl IntoKey<'s>,
) -> RawResult<Handle<'s>> {
    not_nullish(ctx, object, "read")?;
    let key = raw_key(ctx, key)?;
    let value = property::get_property(ctx, object, key)?;
    ctx.root(value)
}

/// Defines `object`'s own property `key`, as [`Scope::define_property`]
/// does once `object` is known to be an object.
pub(super) fn define_property<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    object: Handle<'s>,
    key: PropKey,
    descriptor: PropertyDescriptor<'s>,
) -> RawResult<()> {
    if descriptor.is_accessor() && descriptor.is_data() {
        let message = "a property descriptor can't have both a value and an accessor";
        return Err(type_error(ctx, message));
    }
    for accessor in [descriptor.get, descriptor.set].into_iter().flatten() {
        if ctx.get(accessor) != Value::UNDEFINED && !is_callable(ctx, accessor) {
            return Err(type_error(ctx, "a getter or setter must be a function"));
        }
    }
    let raw = Descriptor {
        value: descriptor.value,
        writable: descriptor.writable,
        get: descriptor.get,
        set: descriptor.set,
        enumerable: descriptor.enumerable,
        configurable: descriptor.configurable,
    };
    if property::define_own_property(ctx, object, key, raw)? {
        return Ok(());
    }
    let name = property::key_text(ctx.heap(), key);
    Err(type_error(ctx, &format!("cannot define property '{name}'")))
}
