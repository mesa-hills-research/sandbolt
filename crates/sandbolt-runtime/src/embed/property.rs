//! Reading, writing, defining and listing properties.

use crate::atom::{KeyKind, PropKey};
use crate::ops::property::{self, PropertyDescriptor as Descriptor};
use crate::ops::{call, convert};
use crate::root::{ExecCtx, Handle};
use crate::value::{JsResult as RawResult, Value};

use super::value::{FromJs, IntoJs, ValueType};
use super::{JsError, JsResult, Scope};

mod sealed {
    use super::*;

    /// Only this crate can make one, so only this crate can convert a key.
    pub struct Token(pub(super) ());

    /// A key in the engine's own form, opaque outside this crate.
    pub struct RawKey(pub(super) PropKey);

    pub trait Key<'s> {
        fn key(self, scope: &mut Scope<'s>, token: Token) -> JsResult<RawKey>;
    }

    impl<'s> Key<'s> for &str {
        fn key(self, scope: &mut Scope<'s>, _: Token) -> JsResult<RawKey> {
            scope.0.intern_str(self).map(RawKey).map_err(JsError)
        }
    }

    impl<'s> Key<'s> for &String {
        fn key(self, scope: &mut Scope<'s>, token: Token) -> JsResult<RawKey> {
            self.as_str().key(scope, token)
        }
    }

    impl<'s> Key<'s> for String {
        fn key(self, scope: &mut Scope<'s>, token: Token) -> JsResult<RawKey> {
            self.as_str().key(scope, token)
        }
    }

    impl<'s> Key<'s> for u32 {
        fn key(self, scope: &mut Scope<'s>, token: Token) -> JsResult<RawKey> {
            match PropKey::index(self) {
                Some(key) => Ok(RawKey(key)),
                None => self.to_string().key(scope, token),
            }
        }
    }

    impl<'s> Key<'s> for Handle<'s> {
        fn key(self, scope: &mut Scope<'s>, _: Token) -> JsResult<RawKey> {
            let key = convert::to_property_key(&mut scope.0, self);
            key.map(RawKey).map_err(JsError)
        }
    }
}

/// The engine's form of `key`.
fn raw_key<'s>(scope: &mut Scope<'s>, key: impl IntoKey<'s>) -> JsResult<PropKey> {
    key.key(scope, sealed::Token(())).map(|key| key.0)
}

/// A property key: a string, an array index or a [`Handle`].
///
/// `&str`, `String` and `u32` name a key directly. A `u32` up to
/// 2<sup>32</sup> − 2 is an array index, and a larger one is its decimal
/// string, as in JavaScript. A handle converts with ToPropertyKey, so a
/// symbol is itself, a number is its string, and an object's `toString` or
/// `Symbol.toPrimitive` may run. The trait is sealed, so a host can take
/// keys generically but can't implement it or convert a key itself:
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
/// use sandbolt_runtime::embed::{FromJs, IntoKey, JsResult, Handle, Scope};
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

/// The attributes of a property, each optional as in JavaScript's
/// `Object.defineProperty`.
///
/// A descriptor with a value or `writable` describes a data property, one
/// with `get` or `set` an accessor. When defining a new property, an
/// attribute left out is `false`, and when changing one, it keeps its
/// current setting. A descriptor read from an object has every attribute of
/// its kind.
///
/// ```
/// use sandbolt_runtime::embed::{EngineLimits, JsEngine, PropertyDescriptor};
///
/// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
/// engine.scope(|scope| {
///     let object = scope.new_object()?;
///     let one = scope.to_js(1)?;
///     let fixed = PropertyDescriptor::new().with_value(one).with_enumerable(true);
///     scope.define_property(object, "id", fixed)?;
///     let read = scope.own_property_descriptor(object, "id")?.unwrap();
///     assert_eq!(read.writable(), Some(false));
///     assert_eq!(read.enumerable(), Some(true));
///     assert_eq!(read.configurable(), Some(false));
///     assert!(scope.set(object, "id", 2).is_err());
///     scope.take_exception()?;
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
    /// Reads `object[key]` as a Rust value, running a getter or a proxy trap
    /// if there is one. Primitives read through their prototype, so a
    /// string's `length` reads. `null` and `undefined` throw a TypeError
    /// before the key converts.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, Handle, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let found = engine.eval_with("({ list: [3, 4] })", EvalOptions::default(), |scope, object| {
    ///     let list: Handle = scope.get(object, "list")?;
    ///     let second: f64 = scope.get(list, 1)?;
    ///     let length: u32 = scope.get(list, "length")?;
    ///     Ok((second, length))
    /// });
    /// assert_eq!(found, Ok((4.0, 2)));
    /// ```
    pub fn get<T: FromJs<'s>>(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<T> {
        self.not_nullish(object, "read")?;
        let key = raw_key(self, key)?;
        let value = property::get_property(&mut self.0, object, key).map_err(JsError)?;
        let value = self.0.root(value).map_err(JsError)?;
        T::from_js(self, value)
    }

    /// Assigns `object[key] = value`, running a setter or a proxy trap if
    /// there is one. An assignment strict-mode code couldn't make, such as to
    /// a read-only property or a new property of a primitive, throws a
    /// TypeError. `null` and `undefined` throw before the key converts.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// engine.scope(|scope| {
    ///     let config = scope.new_object()?;
    ///     scope.set(config, "name", "demo")?;
    ///     scope.set(config, "retries", 3)?;
    ///     scope.define_global("config", config)
    /// }).unwrap();
    /// let text = engine.eval_to_string("JSON.stringify(config)", Default::default());
    /// assert_eq!(text.unwrap(), r#"{"name":"demo","retries":3}"#);
    /// ```
    pub fn set(
        &mut self,
        object: Handle<'s>,
        key: impl IntoKey<'s>,
        value: impl IntoJs<'s>,
    ) -> JsResult<()> {
        self.not_nullish(object, "set")?;
        // A primitive is the receiver, so an inherited setter sees it as
        // `this`, and its wrapper is where the lookup starts.
        let target = self.boxed(object)?;
        let key = raw_key(self, key)?;
        let value = value.into_js(self)?;
        let set = property::set_property_with_receiver_strict(
            &mut self.0,
            target,
            key,
            value,
            object,
            true,
        );
        set.map_err(JsError)
    }

    /// Whether `object` has the property `key`, its own or inherited, as
    /// JavaScript's `in` tests. A value that isn't an object throws a
    /// TypeError, as `in` does, before the key converts.
    pub fn has(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<bool> {
        self.require_object(object)?;
        let key = raw_key(self, key)?;
        property::has_property(&mut self.0, object, key).map_err(JsError)
    }

    /// Whether `object` has its own property `key`, as `Object.hasOwn` tests.
    /// A primitive converts to its wrapper object first, so a string has its
    /// indices, and `null` and `undefined` throw a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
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
        let object = self.boxed(object)?;
        let key = raw_key(self, key)?;
        let attributes = property::get_own_property_attributes(&mut self.0, object, key);
        Ok(attributes.map_err(JsError)?.is_some())
    }

    /// Deletes `object[key]`. Deleting a property that isn't there succeeds,
    /// and a property that can't be deleted throws a TypeError, as in
    /// strict-mode code. A primitive converts to its wrapper object first, as
    /// for `delete`, and `null` and `undefined` throw a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     scope.set(object, "temporary", 1)?;
    ///     scope.delete(object, "temporary")?;
    ///     assert!(!scope.has_own(object, "temporary")?);
    ///     let global = scope.global()?;
    ///     assert!(scope.delete(global, "undefined").is_err());
    ///     scope.take_exception()?;
    ///     Ok(())
    /// }).unwrap();
    /// ```
    pub fn delete(&mut self, object: Handle<'s>, key: impl IntoKey<'s>) -> JsResult<()> {
        let object = self.boxed(object)?;
        let key = raw_key(self, key)?;
        if property::delete_property(&mut self.0, object, key).map_err(JsError)? {
            return Ok(());
        }
        let name = property::key_text(self.0.heap(), key);
        Err(self.throw_type_error(&format!("cannot delete property '{name}'")))
    }

    /// Defines or changes `object`'s own property `key`, as
    /// `Object.defineProperty` does. A value that isn't an object, a
    /// descriptor that mixes data and accessor attributes, a getter or setter
    /// that isn't a function or `undefined`, and a change the property doesn't
    /// allow throw a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine, PropertyDescriptor};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     let getter = scope.new_function("get area", 0, |scope, _| scope.to_js(12))?;
    ///     let area = PropertyDescriptor::new().with_get(getter).with_enumerable(true);
    ///     scope.define_property(object, "area", area)?;
    ///     scope.define_global("rect", object)
    /// }).unwrap();
    /// assert_eq!(engine.eval_to_string("rect.area", EvalOptions::default()).unwrap(), "12");
    /// ```
    pub fn define_property(
        &mut self,
        object: Handle<'s>,
        key: impl IntoKey<'s>,
        descriptor: PropertyDescriptor<'s>,
    ) -> JsResult<()> {
        self.require_object(object)?;
        let key = raw_key(self, key)?;
        if descriptor.is_accessor() && descriptor.is_data() {
            return Err(self.throw_type_error(
                "a property descriptor can't have both a value and an accessor",
            ));
        }
        for accessor in [descriptor.get, descriptor.set].into_iter().flatten() {
            if !self.is_undefined(accessor) && !self.is_callable(accessor) {
                return Err(self.throw_type_error("a getter or setter must be a function"));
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
        if property::define_own_property(&mut self.0, object, key, raw).map_err(JsError)? {
            return Ok(());
        }
        let name = property::key_text(self.0.heap(), key);
        Err(self.throw_type_error(&format!("cannot define property '{name}'")))
    }

    /// `object`'s own property `key` with all its attributes, or `None`, as
    /// `Object.getOwnPropertyDescriptor` reads it. A primitive converts to
    /// its wrapper object first, and `null` and `undefined` throw a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let pi = engine.eval_with("Math", EvalOptions::default(), |scope, math| {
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
        let object = self.boxed(object)?;
        let key = raw_key(self, key)?;
        let object = self.0.get(object);
        // Room for the three values, so rooting them can't collect one
        // that's not rooted yet.
        let found = self.raw(3, |ctx| {
            let object = ctx.root(object)?;
            property::get_own_property_descriptor(ctx, object, key)
        })?;
        let Some(found) = found else {
            return Ok(None);
        };
        let mut root = |value: Option<Value>| value.map(|value| self.0.root(value)).transpose();
        Ok(Some(PropertyDescriptor {
            value: root(found.value).map_err(JsError)?,
            get: root(found.get).map_err(JsError)?,
            set: root(found.set).map_err(JsError)?,
            writable: found.writable,
            enumerable: found.enumerable,
            configurable: found.configurable,
        }))
    }

    /// Every own property key of `object`, strings and symbols, in
    /// property order, as `Reflect.ownKeys` lists them. Array indices come
    /// as strings. A primitive converts to its wrapper object first, as for
    /// `Object.getOwnPropertyNames`, and `null` and `undefined` throw a
    /// TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let source = "({ b: 1, a: 2, 1: 3, [Symbol('s')]: 4 })";
    /// let keys = engine.eval_with(source, EvalOptions::default(), |scope, object| {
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
    /// use sandbolt_runtime::embed::{EngineLimits, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let keys = engine.scope(|scope| {
    ///     let object = scope.new_object()?;
    ///     scope.own_keys(object)
    /// });
    /// ```
    pub fn own_keys(&mut self, object: Handle<'s>) -> JsResult<Vec<Handle<'s>>> {
        let object = self.boxed(object)?;
        let keys = property::own_property_keys(&mut self.0, object).map_err(JsError)?;
        let mut handles = Vec::with_capacity(keys.len());
        for key in keys.iter() {
            handles.push(convert::key_value(&mut self.0, *key).map_err(JsError)?);
        }
        Ok(handles)
    }

    /// `object`'s own enumerable string keys, in property order, as
    /// `Object.keys` lists them, with a primitive converted to its wrapper
    /// object first.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let source = "Object.defineProperty({ x: 1, y: 2 }, 'hidden', { value: 3 })";
    /// let keys = engine.eval_with(source, EvalOptions::default(), |scope, object| {
    ///     let keys = scope.keys(object)?;
    ///     keys.into_iter().map(|key| scope.from_js::<String>(key)).collect::<Result<Vec<_>, _>>()
    /// });
    /// assert_eq!(keys, Ok(vec!["x".to_string(), "y".to_string()]));
    /// ```
    pub fn keys(&mut self, object: Handle<'s>) -> JsResult<Vec<Handle<'s>>> {
        let object = self.boxed(object)?;
        let keys = property::own_property_keys(&mut self.0, object).map_err(JsError)?;
        let mut handles = Vec::new();
        for &key in keys.iter() {
            if matches!(key.decode(), KeyKind::Symbol(_)) {
                continue;
            }
            let attributes = property::get_own_property_attributes(&mut self.0, object, key);
            if attributes
                .map_err(JsError)?
                .is_some_and(|found| found.enumerable)
            {
                handles.push(convert::key_value(&mut self.0, key).map_err(JsError)?);
            }
        }
        Ok(handles)
    }

    /// Calls `constructor` with `new` and the given arguments.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineLimits, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// let size = engine.scope(|scope| {
    ///     let global = scope.global()?;
    ///     let map_class = scope.get(global, "Map")?;
    ///     let map = scope.construct(map_class, &[])?;
    ///     let set = scope.get(map, "set")?;
    ///     let (key, value) = (scope.to_js("k")?, scope.to_js(1)?);
    ///     scope.call(set, map, &[key, value])?;
    ///     scope.get::<u32>(map, "size")
    /// });
    /// assert_eq!(size, Ok(1));
    /// ```
    pub fn construct(
        &mut self,
        constructor: Handle<'s>,
        args: &[Handle<'s>],
    ) -> JsResult<Handle<'s>> {
        let args = self.0.args(args).map_err(JsError)?;
        let value = call::construct(&mut self.0, constructor, args, constructor);
        let value = value.map_err(JsError)?;
        self.0.root(value).map_err(JsError)
    }

    /// `value`, or its wrapper object for a primitive. `null` and
    /// `undefined` throw a TypeError.
    fn boxed(&mut self, value: Handle<'s>) -> JsResult<Handle<'s>> {
        convert::to_object(&mut self.0, value).map_err(JsError)
    }

    /// A TypeError unless `value` is an object.
    fn require_object(&mut self, value: Handle<'s>) -> JsResult<()> {
        self.0.object_id(value).map(|_| ()).map_err(JsError)
    }

    /// A TypeError when `value` is `null` or `undefined`, for a property
    /// access that would `action` it.
    fn not_nullish(&mut self, value: Handle<'s>, action: &str) -> JsResult<()> {
        let kind = match self.type_of(value) {
            ValueType::Null => "null",
            ValueType::Undefined => "undefined",
            _ => return Ok(()),
        };
        Err(self.throw_type_error(&format!("cannot {action} a property of {kind}")))
    }

    /// Whether `value` can be called.
    pub(super) fn is_callable(&self, value: Handle<'s>) -> bool {
        let heap = self.0.heap();
        let value = self.0.get(value);
        value
            .as_object()
            .is_some_and(|id| call::is_callable(heap, id))
    }

    /// Runs `run` in an inner scope, after making room to root `roots`
    /// values once it returns. Rooting that many afterward can't grow the
    /// stack, so it can't collect a value `run` returned before it's rooted.
    pub(crate) fn raw<T>(
        &mut self,
        roots: usize,
        run: impl for<'a> FnOnce(&mut ExecCtx<'_, 'a>) -> RawResult<T>,
    ) -> JsResult<T> {
        self.0.reserve_stack(roots).map_err(JsError)?;
        self.0.with_scope(run).map_err(JsError)
    }
}
