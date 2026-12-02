use super::*;

fn eval<R>(
    source: &str,
    read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
) -> R {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval_with(source, EvalOptions::default(), read)
        .unwrap()
}

/// The message of the error `result` threw, taking the exception.
fn thrown_message<T: std::fmt::Debug>(scope: &mut Scope<'_>, result: JsResult<T>) -> String {
    let error = result.unwrap_err();
    assert!(error.is_thrown(), "{error:?}");
    let exception = scope.take_exception().unwrap().unwrap();
    scope.to_string(exception).unwrap()
}

macro_rules! thrown {
    ($scope:ident, $result:expr $(,)?) => {{
        let result = $result;
        thrown_message($scope, result)
    }};
}

#[test]
fn type_of_names_every_kind() {
    let source = "[undefined, null, true, 1.5, 2n, 's', Symbol(), {}, () => 1, \
                  new Proxy(function () {}, {}), new Proxy({}, {})]";
    let kinds = eval(source, |scope, list| {
        (0..11)
            .map(|i| {
                let item = scope.get(list, i)?;
                Ok(scope.type_of(item))
            })
            .collect::<JsResult<Vec<_>>>()
    });
    use ValueType as T;
    let expected = [
        T::Undefined,
        T::Null,
        T::Boolean,
        T::Number,
        T::BigInt,
        T::String,
        T::Symbol,
        T::Object,
        T::Function,
        T::Function,
        T::Object,
    ];
    assert_eq!(kinds, expected);
}

#[test]
fn integers_convert_exactly_or_throw() {
    eval("0", |scope, _| {
        let max_exact = scope.to_js(9_007_199_254_740_992_i64)?;
        assert_eq!(scope.from_js::<i64>(max_exact)?, 1 << 53);
        assert_eq!(scope.from_js::<u64>(max_exact)?, 1 << 53);
        let message = thrown!(scope, scope_to_js(scope, 9_007_199_254_740_993_i64));
        assert_eq!(
            message,
            "RangeError: the integer is too large to be a number exactly"
        );
        let message = thrown!(scope, scope_to_js(scope, u128::MAX));
        assert!(message.starts_with("RangeError"), "{message}");

        for (value, fits_u8, fits_i8) in [
            (255.0, true, false),
            (256.0, false, false),
            (-1.0, false, true),
            (-128.0, false, true),
            (-129.0, false, false),
            (-0.0, true, true),
        ] {
            let value = scope.number(value)?;
            assert_eq!(scope.from_js::<u8>(value).is_ok(), fits_u8);
            assert_eq!(scope.from_js::<i8>(value).is_ok(), fits_i8);
            scope.take_exception()?;
        }
        for bad in [1.5, f64::NAN, f64::INFINITY, -f64::INFINITY] {
            let value = scope.number(bad)?;
            let message = thrown!(scope, scope_from_js::<i32>(scope, value));
            assert_eq!(
                message,
                "RangeError: expected an integer from -2147483648 to 2147483647"
            );
        }
        // 2^63 and 2^64 are exact numbers just past i64 and u64.
        let two_63 = scope.number(9_223_372_036_854_775_808.0)?;
        assert!(scope.from_js::<i64>(two_63).is_err());
        scope.take_exception()?;
        assert_eq!(scope.from_js::<u64>(two_63)?, 1 << 63);
        let minus_two_63 = scope.number(-9_223_372_036_854_775_808.0)?;
        assert_eq!(scope.from_js::<i64>(minus_two_63)?, i64::MIN);
        let two_64 = scope.number(18_446_744_073_709_551_616.0)?;
        assert!(scope.from_js::<u64>(two_64).is_err());
        scope.take_exception()?;
        assert_eq!(scope.from_js::<u128>(two_64)?, 1 << 64);
        let text = scope.to_js("1")?;
        let message = thrown!(scope, scope_from_js::<u32>(scope, text));
        assert_eq!(message, "TypeError: expected a number, got string");
        Ok(())
    });
}

fn scope_to_js<'s, T: IntoJs<'s>>(scope: &mut Scope<'s>, value: T) -> JsResult<Handle<'s>> {
    scope.to_js(value)
}

fn scope_from_js<'s, T: FromJs<'s>>(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<T> {
    scope.from_js(value)
}

#[test]
fn other_rust_types_convert_strictly() {
    eval("['a\\ud800b', null, undefined, 0, 1.25]", |scope, list| {
        let lone: String = scope.get(list, 0)?;
        assert_eq!(lone, "a\u{fffd}b");
        assert_eq!(scope.get::<Option<String>>(list, 1)?, None);
        assert_eq!(scope.get::<Option<String>>(list, 2)?, None);
        assert_eq!(scope.get::<Option<f64>>(list, 3)?, Some(0.0));
        assert_eq!(scope.get::<f32>(list, 4)?, 1.25);
        scope.get::<()>(list, 4)?;
        let message = thrown!(scope, scope.get::<bool>(list, 3));
        assert_eq!(message, "TypeError: expected a boolean, got number");
        let message = thrown!(scope, scope.get::<String>(list, 1));
        assert_eq!(message, "TypeError: expected a string, got null");

        let char = scope.to_js('é')?;
        assert_eq!(scope.from_js::<String>(char)?, "é");
        let unit = scope.to_js(())?;
        assert!(scope.is_undefined(unit));
        let owned = scope.to_js(String::from("owned"))?;
        assert_eq!(scope.as_utf8_lossy(owned).as_deref(), Some("owned"));
        let same = scope.to_js(owned)?;
        assert_eq!(scope.as_utf8_lossy(same).as_deref(), Some("owned"));
        Ok(())
    });
}

#[test]
fn arguments_read_as_undefined_when_missing() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .scope(|scope| {
            let add = scope.new_function("add", 2, |scope, call| {
                let a: f64 = scope.arg(call.args, 0)?;
                let b: Option<f64> = scope.arg(call.args, 1)?;
                scope.to_js(a + b.unwrap_or(10.0))
            })?;
            scope.define_global("add", add)
        })
        .unwrap();
    let options = EvalOptions::default;
    assert_eq!(engine.eval_to_string("add(1, 2)", options()).unwrap(), "3");
    assert_eq!(engine.eval_to_string("add(1)", options()).unwrap(), "11");
    let error = engine.eval("add()", options()).unwrap_err();
    let EngineError::Thrown { message, .. } = error else {
        panic!("{error:?}")
    };
    assert_eq!(message, "TypeError: expected a number, got undefined");
}

#[test]
fn get_reads_primitives_getters_and_proxies() {
    let source = "({ get computed() { return this.base * 2; }, base: 21, \
                  proxy: new Proxy({}, { get: (t, k) => 'trap:' + String(k) }) })";
    eval(source, |scope, object| {
        assert_eq!(scope.get::<u32>(object, "computed")?, 42);
        let proxy = scope.get(object, "proxy")?;
        assert_eq!(scope.get::<String>(proxy, "x")?, "trap:x");
        assert_eq!(scope.get::<String>(proxy, 7)?, "trap:7");
        let text = scope.to_js("abc")?;
        assert_eq!(scope.get::<u32>(text, "length")?, 3);
        assert_eq!(scope.get::<String>(text, 1)?, "b");
        assert_eq!(scope.get::<Option<String>>(text, 3)?, None);
        let missing = scope.undefined()?;
        let message = thrown!(scope, scope.get::<Handle<'_>>(missing, "x"));
        assert_eq!(message, "TypeError: cannot read a property of undefined");
        Ok(())
    });
}

#[test]
fn keys_name_indices_strings_and_symbols() {
    let source = "(() => { const s = Symbol('s'); const o = { [s]: 's', '1.5': 'f', 4294967295: 'big' }; \
                  o[2] = 'two'; return [o, s, { toString() { return 'named'; } }]; })()";
    eval(source, |scope, list| {
        let object = scope.get(list, 0)?;
        let symbol: Handle<'_> = scope.get(list, 1)?;
        let named: Handle<'_> = scope.get(list, 2)?;
        assert_eq!(scope.get::<String>(object, symbol)?, "s");
        assert_eq!(scope.get::<String>(object, 2)?, "two");
        assert_eq!(scope.get::<String>(object, "2")?, "two");
        let float = scope.number(1.5)?;
        assert_eq!(scope.get::<String>(object, float)?, "f");
        assert_eq!(scope.get::<String>(object, u32::MAX)?, "big");
        scope.set(object, named, "by toString")?;
        assert_eq!(scope.get::<String>(object, "named")?, "by toString");
        Ok(())
    });
}

#[test]
fn a_u32_past_the_last_index_is_a_string_key() {
    eval("[]", |scope, array| {
        scope.set(array, u32::MAX - 1, 1)?;
        assert_eq!(scope.get::<u32>(array, "length")?, u32::MAX);
        scope.set(array, u32::MAX, 2)?;
        assert_eq!(scope.get::<u32>(array, "length")?, u32::MAX);
        assert_eq!(scope.get::<u32>(array, "4294967295")?, 2);
        Ok(())
    });
}

#[test]
fn set_follows_strict_mode() {
    let source = "(() => { const log = []; const o = Object.freeze({ fixed: 1 }); \
                  const s = { set x(v) { log.push(v); } }; return [o, s, log]; })()";
    eval(source, |scope, list| {
        let frozen = scope.get(list, 0)?;
        let setter = scope.get(list, 1)?;
        let log = scope.get(list, 2)?;
        let message = thrown!(scope, scope.set(frozen, "fixed", 2));
        assert_eq!(message, "TypeError: 'fixed' is read-only");
        let message = thrown!(scope, scope.set(frozen, "added", 2));
        assert_eq!(message, "TypeError: object is not extensible");
        scope.set(setter, "x", "called")?;
        assert_eq!(scope.get::<String>(log, 0)?, "called");
        let text = scope.to_js("abc")?;
        assert!(scope.set(text, "x", 1).is_err());
        scope.take_exception()?;
        Ok(())
    });
}

#[test]
fn has_and_has_own_run_proxy_traps() {
    let source = "(() => { const seen = []; const p = new Proxy({}, { \
                  has(t, k) { seen.push('has ' + k); return k === 'yes'; }, \
                  getOwnPropertyDescriptor(t, k) { seen.push('own ' + k); return undefined; } }); \
                  return [p, seen]; })()";
    eval(source, |scope, list| {
        let proxy = scope.get(list, 0)?;
        let seen = scope.get(list, 1)?;
        assert!(scope.has(proxy, "yes")?);
        assert!(!scope.has(proxy, "no")?);
        assert!(!scope.has_own(proxy, "yes")?);
        let seen: Vec<String> = (0..3)
            .map(|i| scope.get(seen, i))
            .collect::<JsResult<_>>()?;
        assert_eq!(seen, ["has yes", "has no", "own yes"]);
        let number = scope.number(1.0)?;
        let message = thrown!(scope, scope.has(number, "x"));
        assert_eq!(message, "TypeError: expected an object");
        Ok(())
    });
}

#[test]
fn delete_throws_only_for_a_fixed_property() {
    eval(
        "Object.defineProperty({ loose: 1 }, 'fixed', { value: 2 })",
        |scope, object| {
            scope.delete(object, "loose")?;
            scope.delete(object, "absent")?;
            assert!(!scope.has_own(object, "loose")?);
            let message = thrown!(scope, scope.delete(object, "fixed"));
            assert_eq!(message, "TypeError: cannot delete property 'fixed'");
            assert!(scope.has_own(object, "fixed")?);
            Ok(())
        },
    );
}

#[test]
fn define_property_checks_descriptors() {
    eval("0", |scope, _| {
        let object = scope.new_object()?;
        let value = scope.to_js("v")?;
        scope.define_property(object, "data", PropertyDescriptor::new().with_value(value))?;
        let data = scope.own_property_descriptor(object, "data")?.unwrap();
        assert!(data.is_data() && !data.is_accessor());
        let flags = (data.writable(), data.enumerable(), data.configurable());
        assert_eq!(flags, (Some(false), Some(false), Some(false)));
        assert_eq!(scope.from_js::<String>(data.value().unwrap())?, "v");

        let message = thrown!(
            scope,
            scope.define_property(object, "data", PropertyDescriptor::new().with_value(object)),
        );
        assert_eq!(message, "TypeError: cannot define property 'data'");

        let getter = scope.new_function("get", 0, |scope, _| scope.to_js(5))?;
        let undefined = scope.undefined()?;
        let accessor = PropertyDescriptor::new()
            .with_get(getter)
            .with_set(undefined)
            .with_configurable(true);
        scope.define_property(object, "five", accessor)?;
        assert_eq!(scope.get::<u8>(object, "five")?, 5);
        let read = scope.own_property_descriptor(object, "five")?.unwrap();
        assert!(read.is_accessor() && read.value().is_none() && read.writable().is_none());
        assert!(scope.is_undefined(read.set().unwrap()));
        assert_eq!(scope.type_of(read.get().unwrap()), ValueType::Function);

        let mixed = PropertyDescriptor::new()
            .with_get(getter)
            .with_writable(true);
        let message = thrown!(scope, scope.define_property(object, "mixed", mixed));
        assert!(
            message.contains("both a value and an accessor"),
            "{message}"
        );
        let not_callable = PropertyDescriptor::new().with_set(object);
        let message = thrown!(scope, scope.define_property(object, "bad", not_callable));
        assert_eq!(message, "TypeError: a getter or setter must be a function");
        assert!(!scope.has_own(object, "mixed")? && !scope.has_own(object, "bad")?);
        assert!(scope.own_property_descriptor(object, "absent")?.is_none());
        Ok(())
    });
}

#[test]
fn descriptors_of_exotic_objects_are_complete() {
    let source = "[new String('ab'), new Uint8Array([7]), new Proxy({}, { \
                  getOwnPropertyDescriptor() { return { get() { return 1; }, set(v) {}, configurable: true }; } })]";
    eval(source, |scope, list| {
        let string = scope.get(list, 0)?;
        let char = scope.own_property_descriptor(string, 1)?.unwrap();
        assert_eq!(scope.from_js::<String>(char.value().unwrap())?, "b");
        assert_eq!(
            (char.writable(), char.enumerable(), char.configurable()),
            (Some(false), Some(true), Some(false))
        );
        let bytes = scope.get(list, 1)?;
        let byte = scope.own_property_descriptor(bytes, 0)?.unwrap();
        assert_eq!(scope.from_js::<u8>(byte.value().unwrap())?, 7);
        assert_eq!(byte.writable(), Some(true));
        // The trap makes fresh functions that only the descriptor holds.
        let proxy = scope.get(list, 2)?;
        let read = scope.own_property_descriptor(proxy, "x")?.unwrap();
        scope.0.collect();
        let this = scope.undefined()?;
        let got = scope.call(read.get().unwrap(), this, &[])?;
        assert_eq!(scope.as_f64(got), Some(1.0));
        assert_eq!(scope.type_of(read.set().unwrap()), ValueType::Function);
        Ok(())
    });
}

#[test]
fn own_keys_and_keys_list_in_property_order() {
    let source = "(() => { const o = { b: 1, a: 2, 10: 3, 2: 4, [Symbol.iterator]: 5 }; \
                  Object.defineProperty(o, 'hidden', { value: 6 }); return o; })()";
    eval(source, |scope, object| {
        let own = scope.own_keys(object)?;
        let names: Vec<Option<String>> = own.iter().map(|&key| scope.as_utf8_lossy(key)).collect();
        let expected = [
            Some("2"),
            Some("10"),
            Some("b"),
            Some("a"),
            Some("hidden"),
            None,
        ];
        assert_eq!(names, expected.map(|name| name.map(String::from)));
        assert_eq!(scope.type_of(own[5]), ValueType::Symbol);
        let keys: Vec<String> = scope
            .keys(object)?
            .into_iter()
            .map(|key| scope.from_js(key))
            .collect::<JsResult<_>>()?;
        assert_eq!(keys, ["2", "10", "b", "a"]);

        let text = scope.to_js("ab")?;
        let own: Vec<String> = scope
            .own_keys(text)?
            .into_iter()
            .map(|key| scope.from_js(key))
            .collect::<JsResult<_>>()?;
        assert_eq!(own, ["0", "1", "length"]);
        assert_eq!(scope.keys(text)?.len(), 2);
        Ok(())
    });
}

#[test]
fn keys_ask_a_proxy_for_each_descriptor() {
    let source = "(() => { const seen = []; const p = new Proxy({ a: 1, b: 2 }, { \
                  ownKeys(t) { seen.push('keys'); return ['b', 'a', 'gone']; }, \
                  getOwnPropertyDescriptor(t, k) { seen.push(k); return Reflect.getOwnPropertyDescriptor(t, k); } }); \
                  return [p, seen]; })()";
    eval(source, |scope, list| {
        let proxy = scope.get(list, 0)?;
        let seen = scope.get(list, 1)?;
        let keys: Vec<String> = scope
            .keys(proxy)?
            .into_iter()
            .map(|key| scope.from_js(key))
            .collect::<JsResult<_>>()?;
        assert_eq!(keys, ["b", "a"]);
        let seen: Vec<String> = (0..4)
            .map(|i| scope.get(seen, i))
            .collect::<JsResult<_>>()?;
        assert_eq!(seen, ["keys", "b", "a", "gone"]);
        Ok(())
    });
}

#[test]
fn construct_calls_with_new() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_with(
        "[class Point { constructor(x) { this.x = x; } }, () => 1]",
        EvalOptions::default(),
        |scope, list| {
            let class = scope.get(list, 0)?;
            let arrow = scope.get(list, 1)?;
            let x = scope.to_js(3)?;
            let point = scope.construct(class, &[x])?;
            assert_eq!(scope.get::<u8>(point, "x")?, 3);
            assert!(scope.call(class, point, &[]).is_err());
            scope.take_exception()?;
            let message = thrown!(scope, scope.construct(arrow, &[]));
            assert!(message.starts_with("TypeError"), "{message}");
            Ok(())
        },
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn values_from_conversions_survive_collection() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.scope(|scope| {
        let object = scope.new_object()?;
        for i in 0..64_u32 {
            scope.set(object, format!("key{i}"), format!("value {i}"))?;
        }
        let keys = scope.own_keys(object)?;
        scope.0.collect();
        let mut total = 0;
        for key in keys {
            let value: String = scope.get(object, key)?;
            total += value.len();
        }
        Ok(total)
    });
    assert_eq!(
        result,
        Ok((0..64).map(|i| format!("value {i}").len()).sum())
    );
}

#[test]
fn a_nullish_receiver_throws_before_the_key_converts() {
    let source = "(() => { const seen = []; \
                  const key = { [Symbol.toPrimitive]() { seen.push('key'); throw 'key ran'; } }; \
                  return [key, seen]; })()";
    eval(source, |scope, list| {
        let key: Handle<'_> = scope.get(list, 0)?;
        let seen = scope.get(list, 1)?;
        for receiver in [scope.null()?, scope.undefined()?] {
            let messages = [
                thrown!(scope, scope.get::<Handle<'_>>(receiver, key)),
                thrown!(scope, scope.set(receiver, key, 1)),
                thrown!(scope, scope.has(receiver, key)),
                thrown!(scope, scope.has_own(receiver, key)),
                thrown!(scope, scope.delete(receiver, key)),
                thrown!(
                    scope,
                    scope.define_property(receiver, key, PropertyDescriptor::new())
                ),
                thrown!(scope, scope.own_property_descriptor(receiver, key)),
                thrown!(scope, scope.own_keys(receiver)),
                thrown!(scope, scope.keys(receiver)),
            ];
            for message in messages {
                assert!(message.starts_with("TypeError: "), "{message}");
            }
        }
        let number = scope.number(1.0)?;
        thrown!(scope, scope.has(number, key));
        thrown!(
            scope,
            scope.define_property(number, key, PropertyDescriptor::new())
        );
        assert_eq!(scope.get::<u32>(seen, "length")?, 0);
        Ok(())
    });
}

#[test]
fn primitives_box_where_javascript_boxes_them() {
    eval("'xy'", |scope, text| {
        assert!(scope.has_own(text, 0)?);
        assert!(!scope.has_own(text, "toString")?);
        let first = scope.own_property_descriptor(text, 0)?.unwrap();
        assert_eq!(scope.from_js::<String>(first.value().unwrap())?, "x");
        scope.delete(text, "absent")?;
        let message = thrown!(scope, scope.delete(text, 0));
        assert_eq!(message, "TypeError: cannot delete property '0'");
        let message = thrown!(scope, scope.set(text, "added", 1));
        assert_eq!(message, "TypeError: not an object");
        assert_eq!(scope.get::<u32>(text, "length")?, 2);
        Ok(())
    });
}

#[test]
fn setting_on_a_primitive_runs_an_inherited_setter_with_it_as_this() {
    let source = "'use strict'; const seen = []; \
                  Object.defineProperty(String.prototype, 'tag', { set(v) { seen.push(typeof this, this + v); } }); \
                  'ab'.tag = 1; seen";
    eval(source, |scope, seen| {
        let text = scope.to_js("cd")?;
        scope.set(text, "tag", 2)?;
        let seen: Vec<String> = scope.strings(seen)?;
        assert_eq!(seen, ["string", "ab1", "string", "cd2"]);
        Ok(())
    });
}

impl<'s> Scope<'s> {
    /// The strings of a short array, for tests.
    fn strings(&mut self, array: Handle<'s>) -> JsResult<Vec<String>> {
        let length: u32 = self.get(array, "length")?;
        (0..length).map(|i| self.get(array, i)).collect()
    }
}
