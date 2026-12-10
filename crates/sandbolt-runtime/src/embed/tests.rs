use std::future::Future as _;

use super::*;

fn eval<R>(
    source: &str,
    read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
) -> R {
    let mut engine = Engine::new().unwrap();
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
        // Dropping the value ends any borrow of the scope it holds.
        let result = $result.map(|_| ());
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
    let mut engine = Engine::new().unwrap();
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
    let EngineError::Thrown(exception) = error else {
        panic!("{error:?}")
    };
    let message = exception.to_string();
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
    let mut engine = Engine::new().unwrap();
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
    let mut engine = Engine::new().unwrap();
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

#[test]
fn arrays_come_from_vecs_and_handles() {
    eval(
        "Object.defineProperty(Array.prototype, 0, { set() { throw 'setter ran'; } }); 0",
        |scope, _| {
            let numbers = scope.to_js(vec![1.5, 2.5])?;
            assert!(scope.is_array(numbers)?);
            assert_eq!(scope.get::<f64>(numbers, 0)?, 1.5);
            let nested = scope.to_js(vec![vec!["a".to_string()], vec![]])?;
            let inner = scope.get(nested, 0)?;
            assert_eq!(scope.from_js::<Vec<String>>(inner)?, ["a"]);
            assert_eq!(scope.get::<u32>(nested, "length")?, 2);
            let options = scope.to_js(vec![Some(1_u8), None])?;
            assert!(scope.has_own(options, 1)?);
            let global = scope.global()?;
            let pair = scope.new_array_from(&[global, numbers])?;
            let second: Handle<'_> = scope.get(pair, 1)?;
            assert_eq!(scope.from_js::<Vec<f64>>(second)?, [1.5, 2.5]);
            let empty = scope.new_array()?;
            assert_eq!(scope.from_js::<Vec<u8>>(empty)?, Vec::<u8>::new());
            Ok(())
        },
    );
}

#[test]
fn vecs_read_arrays_and_proxies_of_arrays() {
    let source = "(() => { const seen = []; const p = new Proxy([1, 2], { \
                  get(t, k) { seen.push(String(k)); return Reflect.get(t, k); } }); \
                  const revocable = Proxy.revocable([], {}); revocable.revoke(); \
                  const text = new Proxy([8, 9], { get: (t, k) => k === 'length' ? '2' : t[k] }); \
                  return [p, seen, [1, , 3], { length: 1, 0: 1 }, revocable.proxy, text]; })()";
    eval(source, |scope, list| {
        let proxy = scope.get(list, 0)?;
        let seen = scope.get(list, 1)?;
        assert_eq!(scope.from_js::<Vec<u8>>(proxy)?, [1, 2]);
        assert_eq!(scope.from_js::<Vec<String>>(seen)?, ["length", "0", "1"]);
        let holes = scope.get(list, 2)?;
        assert_eq!(
            scope.from_js::<Vec<Option<u8>>>(holes)?,
            [Some(1), None, Some(3)]
        );
        let message = thrown!(scope, scope.from_js::<Vec<u8>>(holes));
        assert_eq!(message, "TypeError: expected a number, got undefined");
        let like = scope.get(list, 3)?;
        let message = thrown!(scope, scope.from_js::<Vec<u8>>(like));
        assert_eq!(message, "TypeError: expected an array, got object");
        let lengths = scope.get(list, 5)?;
        assert_eq!(scope.from_js::<Vec<u8>>(lengths)?, [8, 9]);
        let revoked = scope.get(list, 4)?;
        let message = thrown!(scope, scope.is_array(revoked));
        assert_eq!(message, "TypeError: Proxy is revoked");
        Ok(())
    });
}

#[test]
fn long_arrays_convert_without_growing_the_root_stack() {
    // 64 KiB of stack holds about 8,000 roots, so rooting every element in
    // one scope would overflow it.
    let mut engine = Engine::builder().stack_limit(64 * 1024).build().unwrap();
    let length = 20_000;
    let values: Vec<u32> = (0..length).collect();
    let result = engine.scope(|scope| {
        let array = scope.to_js(values.clone())?;
        assert_eq!(scope.get::<u32>(array, "length")?, length);
        let back: Vec<u32> = scope.from_js(array)?;
        assert_eq!(back, values);
        let strings = scope.to_js(vec!["s"; length as usize])?;
        assert_eq!(
            scope.from_js::<Vec<String>>(strings)?.len(),
            length as usize
        );
        // Rooting as many values in one scope does overflow.
        let rooted = scope.with_scope([], |scope, []| {
            (0..length).try_for_each(|i| scope.to_js(i).map(drop))
        });
        assert!(rooted.is_err());
        let error = scope.take_exception()?.unwrap();
        let message = scope.to_string(error)?;
        assert_eq!(message, "RangeError: Maximum call stack size exceeded");
        Ok(())
    });
    assert_eq!(result, Ok(()));
}

#[test]
fn a_vast_sparse_array_runs_out_of_heap_not_host_memory() {
    let mut engine = Engine::builder()
        .catchable_out_of_memory(true)
        .build()
        .unwrap();
    let read = engine.eval_with(
        "const a = []; a.length = 4e9; a",
        EvalOptions::default(),
        |scope, sparse| {
            let error = scope.from_js::<Vec<Option<u64>>>(sparse).unwrap_err();
            assert!(error.is_thrown());
            let exception = scope.take_exception()?.unwrap();
            scope.to_string(exception)
        },
    );
    assert_eq!(read, Ok("InternalError: out of memory".into()));
    // By default, running out ends the call.
    let mut engine = Engine::new().unwrap();
    let read = engine.eval_with(
        "const a = []; a.length = 4e9; a",
        EvalOptions::default(),
        |scope, sparse| scope.from_js::<Vec<Option<u64>>>(sparse),
    );
    assert!(matches!(read, Err(EngineError::OutOfMemory { .. })));
}

#[test]
fn a_stop_ends_a_long_conversion() {
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    engine
        .scope(|scope| {
            let read = scope.new_function("read", 1, move |scope, call| {
                stop.interrupt();
                let values: Vec<f64> = scope.arg(call.args, 0)?;
                scope.to_js(values.len())
            })?;
            scope.define_global("read", read)
        })
        .unwrap();
    let result = engine.eval("read(new Array(100000).fill(1))", EvalOptions::default());
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
}

#[test]
fn array_buffer_bytes_are_shared_with_javascript() {
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            let buffer = scope.new_array_buffer(&[1, 2, 3, 4])?;
            assert_eq!(scope.array_buffer_bytes(buffer)?, [1, 2, 3, 4]);
            scope.array_buffer_bytes_mut(buffer)?[0] = 9;
            scope.define_global("buffer", buffer)
        })
        .unwrap();
    let options = EvalOptions::default;
    let text = engine.eval_to_string("new Uint8Array(buffer).join()", options());
    assert_eq!(text.unwrap(), "9,2,3,4");
    let result = engine.eval_with(
        "[buffer, buffer.transfer(8), new SharedArrayBuffer(2), 1]",
        options(),
        |scope, list| {
            let detached = scope.get(list, 0)?;
            assert_eq!(scope.array_buffer_bytes(detached)?, []);
            assert_eq!(scope.array_buffer_bytes_mut(detached)?, []);
            let moved = scope.get(list, 1)?;
            assert_eq!(scope.array_buffer_bytes(moved)?, [9, 2, 3, 4, 0, 0, 0, 0]);
            let shared = scope.get(list, 2)?;
            let message = thrown!(scope, scope.array_buffer_bytes(shared));
            assert_eq!(
                message,
                "TypeError: a SharedArrayBuffer's bytes can't be borrowed"
            );
            let number = scope.get(list, 3)?;
            let message = thrown!(scope, scope.array_buffer_bytes(number));
            assert_eq!(message, "TypeError: expected an ArrayBuffer");
            Ok(())
        },
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn an_immutable_buffer_lends_its_bytes_only_to_read() {
    let mut engine = Engine::new().unwrap();
    let source = "const b = new ArrayBuffer(2); new Uint8Array(b)[1] = 5; \
                  const fixed = b.transferToImmutable(); [fixed, new Uint8Array(fixed)]";
    let result = engine.eval_with(source, EvalOptions::default(), |scope, list| {
        let fixed = scope.get(list, 0)?;
        assert_eq!(scope.array_buffer_bytes(fixed)?, [0, 5]);
        let message = thrown!(scope, scope.array_buffer_bytes_mut(fixed));
        assert_eq!(message, "TypeError: ArrayBuffer is immutable");
        let view = scope.get(list, 1)?;
        assert_eq!(scope.view_bytes(view)?, [0, 5]);
        let message = thrown!(scope, scope.view_bytes_mut(view));
        assert_eq!(message, "TypeError: ArrayBuffer is immutable");
        Ok(())
    });
    assert_eq!(result, Ok(()));
}

#[test]
fn typed_arrays_round_trip_every_element_type() {
    fn round_trip<T>(scope: &mut Scope<'_>, values: &[T], kind: TypedArrayKind) -> JsResult<()>
    where
        T: TypedArrayElement + PartialEq + std::fmt::Debug,
    {
        let array = scope.new_typed_array_from(values)?;
        assert_eq!(scope.typed_array_kind(array), Some(kind));
        assert_eq!(scope.view_bytes(array)?.len(), size_of_val(values));
        assert_eq!(scope.typed_array_to_vec::<T>(array)?, values);
        Ok(())
    }
    eval("0", |scope, _| {
        use TypedArrayKind as K;
        round_trip(scope, &[-1_i8, 2], K::Int8)?;
        round_trip(scope, &[255_u8, 0], K::Uint8)?;
        round_trip(scope, &[-300_i16], K::Int16)?;
        round_trip(scope, &[65535_u16], K::Uint16)?;
        round_trip(scope, &[i32::MIN, 7], K::Int32)?;
        round_trip(scope, &[u32::MAX], K::Uint32)?;
        round_trip(scope, &[i64::MIN, -1], K::BigInt64)?;
        round_trip(scope, &[u64::MAX], K::BigUint64)?;
        round_trip(scope, &[0.1_f32, f32::INFINITY], K::Float32)?;
        round_trip(scope, &[std::f64::consts::E, -0.0], K::Float64)?;
        let empty: &[f64] = &[];
        round_trip(scope, empty, K::Float64)?;
        assert_eq!(TypedArrayKind::Float16.element_size(), 2);
        Ok(())
    });
}

#[test]
fn typed_array_reads_check_the_kind_and_the_view() {
    let source = "const b = new ArrayBuffer(8, { maxByteLength: 16 }); \
                  new Uint8Array(b).set([1, 2, 3, 4, 5, 6, 7, 8]); \
                  const shared = new Int16Array(new SharedArrayBuffer(4)); shared[1] = -2; \
                  [b, new Uint16Array(b, 2), new Uint8Array(b, 4, 4), new DataView(b, 1, 2), \
                   new Uint8ClampedArray([300]), shared, new Float16Array(1)]";
    eval(source, |scope, list| {
        let buffer = scope.get(list, 0)?;
        let tracking = scope.get(list, 1)?;
        let fixed = scope.get(list, 2)?;
        let view = scope.get(list, 3)?;
        assert_eq!(scope.view_bytes(tracking)?, [3, 4, 5, 6, 7, 8]);
        assert_eq!(
            scope.typed_array_to_vec::<u16>(tracking)?,
            [0x0403, 0x0605, 0x0807]
        );
        assert_eq!(scope.view_bytes(fixed)?, [5, 6, 7, 8]);
        assert_eq!(scope.view_bytes(view)?, [2, 3]);
        scope.view_bytes_mut(view)?[0] = 20;
        assert_eq!(scope.array_buffer_bytes(buffer)?[1], 20);

        let resize = scope.get(buffer, "resize")?;
        let five = scope.to_js(5)?;
        scope.call(resize, buffer, &[five])?;
        assert_eq!(scope.view_bytes(tracking)?, [3, 4]);
        assert_eq!(scope.view_bytes(fixed)?, []);
        assert_eq!(scope.typed_array_to_vec::<u8>(fixed)?, []);

        let clamped = scope.get(list, 4)?;
        assert_eq!(
            scope.typed_array_kind(clamped),
            Some(TypedArrayKind::Uint8Clamped)
        );
        assert_eq!(scope.typed_array_to_vec::<u8>(clamped)?, [255]);
        let message = thrown!(scope, scope.typed_array_to_vec::<i8>(clamped));
        assert_eq!(message, "TypeError: expected an Int8Array");
        let shared = scope.get(list, 5)?;
        assert_eq!(scope.typed_array_to_vec::<i16>(shared)?, [0, -2]);
        let message = thrown!(scope, scope.view_bytes(shared));
        assert_eq!(
            message,
            "TypeError: a SharedArrayBuffer's bytes can't be borrowed"
        );
        let half = scope.get(list, 6)?;
        assert_eq!(scope.view_bytes(half)?, [0, 0]);
        let message = thrown!(scope, scope.view_bytes(buffer));
        assert_eq!(message, "TypeError: expected a typed array or DataView");
        assert_eq!(scope.typed_array_kind(buffer), None);
        Ok(())
    });
}

#[test]
fn new_typed_array_validates_like_the_constructor() {
    eval("0", |scope, _| {
        let buffer = scope.new_array_buffer(&[1, 0, 2, 0, 3, 0, 4, 0])?;
        let middle = scope.new_typed_array(TypedArrayKind::Uint16, buffer, 2, Some(2))?;
        assert_eq!(scope.typed_array_to_vec::<u16>(middle)?, [2, 3]);
        let rest = scope.new_typed_array(TypedArrayKind::Int32, buffer, 4, None)?;
        assert_eq!(scope.typed_array_to_vec::<i32>(rest)?, [0x0004_0003]);
        let message = thrown!(
            scope,
            scope.new_typed_array(TypedArrayKind::Uint16, buffer, 1, None)
        );
        assert!(message.starts_with("RangeError"), "{message}");
        let message = thrown!(
            scope,
            scope.new_typed_array(TypedArrayKind::Uint8, buffer, 4, Some(5))
        );
        assert!(message.starts_with("RangeError"), "{message}");
        for source in [
            "4",
            "[1, 2]",
            "({ length: 1 })",
            "new Proxy(new ArrayBuffer(4), {})",
        ] {
            let value = scope.with_scope_escape([], |scope, []| {
                let global = scope.global()?;
                let eval: Handle<'_> = scope.get(global, "eval")?;
                let source = scope.to_js(source)?;
                scope.call(eval, global, &[source])
            })?;
            let message = thrown!(
                scope,
                scope.new_typed_array(TypedArrayKind::Uint8, value, 0, None)
            );
            assert!(
                message.starts_with("TypeError: expected an ArrayBuffer or SharedArrayBuffer"),
                "{message}"
            );
        }
        let global = scope.global()?;
        let float: Handle<'_> = scope.get(global, "Float64Array")?;
        let other = scope.to_js("replaced")?;
        scope.set(global, "Float64Array", other)?;
        let view = scope.new_typed_array(TypedArrayKind::Float64, buffer, 0, None)?;
        assert_eq!(scope.typed_array_kind(view), Some(TypedArrayKind::Float64));
        scope.set(global, "Float64Array", float)?;
        Ok(())
    });
}

#[test]
fn buffers_over_the_heap_cap_throw_the_out_of_memory_error() {
    let mut engine = Engine::builder()
        .heap_limit(2 * 1024 * 1024)
        .catchable_out_of_memory(true)
        .build()
        .unwrap();
    let samples = vec![0.5_f64; 1024 * 1024];
    let bytes = vec![7_u8; 4 * 1024 * 1024];
    let result = engine.scope(|scope| {
        let message = thrown!(scope, scope.new_typed_array_from(&samples));
        assert_eq!(message, "InternalError: out of memory");
        let message = thrown!(scope, scope.new_array_buffer(&bytes));
        assert_eq!(message, "InternalError: out of memory");
        let small = scope.new_typed_array_from(&samples[..1000])?;
        assert_eq!(scope.typed_array_to_vec::<f64>(small)?, &samples[..1000]);
        Ok(())
    });
    assert_eq!(result, Ok(()));
}

/// Polls `future` on this thread, parking between polls, and fails a test
/// that makes no progress for ten seconds rather than hang it.
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut future = std::pin::pin!(future);
    let idle = std::time::Instant::now();
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return value;
        }
        std::thread::park_timeout(std::time::Duration::from_millis(100));
        assert!(idle.elapsed().as_secs() < 10, "no progress for ten seconds");
    }
}

fn read_number<'s>(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<f64> {
    scope.from_js(value)
}

fn persist<'s>(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Persistent> {
    scope.persist(value)
}

#[test]
fn a_scope_settles_promises_as_resolving_functions_do() {
    let source = "({ then(ok) { ok('adopted'); } })";
    // The promise resolved with itself rejects with nothing to handle it.
    let mut engine = Engine::builder()
        .report_unhandled_rejections(false)
        .build()
        .unwrap();
    let promises = engine
        .eval_with(source, EvalOptions::default(), |scope, thenable| {
            let (plain, resolver) = scope.new_promise()?;
            assert!(matches!(scope.promise_state(plain)?, PromiseState::Pending));
            scope.resolve(resolver, 5)?;
            let PromiseState::Fulfilled(five) = scope.promise_state(plain)? else {
                panic!("not fulfilled")
            };
            assert_eq!(scope.from_js::<u8>(five)?, 5);

            let (adopting, resolver) = scope.new_promise()?;
            scope.resolve(resolver, thenable)?;
            assert!(matches!(
                scope.promise_state(adopting)?,
                PromiseState::Pending
            ));

            let (itself, resolver) = scope.new_promise()?;
            scope.resolve(resolver, itself)?;
            let PromiseState::Rejected(error) = scope.promise_state(itself)? else {
                panic!("not rejected")
            };
            let message = scope.to_string(error)?;
            assert_eq!(message, "TypeError: cannot resolve a promise with itself");

            let number = scope.to_js(1)?;
            let message = thrown!(scope, scope.promise_state(number));
            assert_eq!(message, "TypeError: expected a promise, got number");
            Ok([scope.persist(adopting)?, scope.persist(itself)?])
        })
        .unwrap();
    engine.run_jobs().unwrap();
    let [adopting, _] = promises;
    let adopted = engine.await_promise::<String>(adopting).wait();
    assert_eq!(adopted.as_deref(), Ok("adopted"));
}

#[test]
fn settlements_from_other_threads_apply_at_run_jobs() {
    let mut engine = Engine::new().unwrap();
    let resolvers = engine
        .scope(|scope| {
            let mut resolvers = Vec::new();
            let list = scope.new_array()?;
            for i in 0..4_u32 {
                let (promise, resolver) = scope.new_promise()?;
                scope.set(list, i, promise)?;
                resolvers.push(resolver);
            }
            scope.define_global("list", list)?;
            Ok(resolvers)
        })
        .unwrap();
    let script = "globalThis.log = []; \
                  list.forEach((p, i) => p.then(v => log.push(i + ':' + v), e => log.push(i + '!' + e)));";
    engine.eval(script, EvalOptions::default()).unwrap();
    let mut resolvers = resolvers.into_iter();
    let (a, b, c, d) = (
        resolvers.next().unwrap(),
        resolvers.next().unwrap(),
        resolvers.next().unwrap(),
        resolvers.next().unwrap(),
    );
    std::thread::spawn(move || {
        a.resolve("one");
        b.reject(2);
        c.resolve_with(|scope| Err(scope.throw_type_error("made badly")));
        drop(d);
    })
    .join()
    .unwrap();
    assert_eq!(
        engine
            .eval_to_string("log.join()", EvalOptions::default())
            .unwrap(),
        ""
    );
    engine.run_jobs().unwrap();
    let text = engine.eval_to_string("log.join()", EvalOptions::default());
    assert_eq!(text.unwrap(), "0:one,1!2,2!TypeError: made badly");
    let pending = engine.eval_with("list[3]", EvalOptions::default(), |scope, promise| {
        Ok(matches!(
            scope.promise_state(promise)?,
            PromiseState::Pending
        ))
    });
    assert_eq!(pending, Ok(true));
}

#[test]
fn a_resolver_belongs_to_its_engine() {
    let mut first = Engine::new().unwrap();
    let mut second = Engine::new().unwrap();
    let resolver = first.scope(|scope| Ok(scope.new_promise()?.1)).unwrap();
    let error = second
        .scope(|scope| scope.resolve(resolver, 1))
        .unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string() == "TypeError: the root belongs to another engine"),
        "{error:?}"
    );
    let resolver = first.scope(|scope| Ok(scope.new_promise()?.1)).unwrap();
    drop(first);
    resolver.resolve(1);
}

#[test]
fn a_panic_while_making_a_settlement_resumes_in_the_host() {
    let mut engine = Engine::new().unwrap();
    let (late, resolver) = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            let (late, late_resolver) = scope.new_promise()?;
            scope.define_global("late", late)?;
            scope.define_global("first", promise)?;
            Ok((late_resolver, resolver))
        })
        .unwrap();
    resolver.resolve_with(|_| panic!("host bug"));
    late.resolve(7);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.run_jobs()));
    let payload = panicked.unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"host bug"));
    // The engine still works, and the settlement queued after the panic
    // waits for the next run.
    engine.run_jobs().unwrap();
    let state = engine.eval_with("late", EvalOptions::default(), |scope, late| {
        Ok(matches!(
            scope.promise_state(late)?,
            PromiseState::Fulfilled(_)
        ))
    });
    assert_eq!(state, Ok(true));
}

#[test]
fn a_stop_keeps_unapplied_settlements_for_the_next_run() {
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let resolver = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            scope.define_global("p", promise)?;
            Ok(resolver)
        })
        .unwrap();
    engine
        .eval("p.then(v => globalThis.seen = v)", EvalOptions::default())
        .unwrap();
    resolver.resolve(3);
    stop.interrupt();
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::Interrupted { .. })
    ));
    engine.clear_interrupt();
    engine.run_jobs().unwrap();
    let seen = engine.eval_to_string("seen", EvalOptions::default());
    assert_eq!(seen.unwrap(), "3");
}

#[test]
fn awaiting_reads_a_value_or_reports_a_rejection() {
    let mut engine = Engine::new().unwrap();
    let options = EvalOptions::default;
    let sum = engine.eval_with(
        "Promise.all([1, 2]).then(([a, b]) => a + b)",
        options(),
        persist,
    );
    let sum = engine.await_promise::<f64>(sum.unwrap()).wait();
    assert_eq!(sum, Ok(3.0));
    let plain = engine.eval_with("4", options(), persist).unwrap();
    assert_eq!(engine.await_promise::<f64>(plain).wait(), Ok(4.0));

    // The jobs wait for the future here, so the rejection reaches it.
    let mut manual = Engine::builder().auto_jobs(false).build().unwrap();
    let source = "(async function failing() { await null; throw new RangeError('too far'); })()";
    let failing = manual.eval_with(source, options(), persist).unwrap();
    let error = manual.await_promise::<f64>(failing).wait().unwrap_err();
    let EngineError::Thrown(exception) = error else {
        panic!("{error:?}")
    };
    let message = exception.to_string();
    let frames = exception.frames;
    assert_eq!(message, "RangeError: too far");
    assert_eq!(
        frames.first().map(|frame| frame.function.as_str()),
        Some("failing")
    );
    // Here the call that ran the jobs reports the rejection itself.
    let Err(early) = engine.eval_with(source, options(), persist) else {
        panic!("the rejection went unreported")
    };
    assert!(
        matches!(early, EngineError::Thrown(ref exception)
        if exception.to_string() == "RangeError: too far"),
        "{early:?}"
    );

    let thrown = engine
        .eval_with("Promise.resolve('x')", options(), persist)
        .unwrap();
    let error = engine.await_promise::<f64>(thrown).wait().unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string() == "TypeError: expected a number, got string"),
        "{error:?}"
    );
}

#[test]
fn a_reader_can_hold_state_that_stays_on_its_thread() {
    let mut engine = Engine::new().unwrap();
    let promise = engine
        .eval_with("Promise.resolve(5)", EvalOptions::default(), persist)
        .unwrap();
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let into = seen.clone();
    engine
        .await_promise_with(promise, move |scope, value| {
            into.set(scope.from_js::<u32>(value)?);
            Ok(())
        })
        .wait()
        .unwrap();
    assert_eq!(seen.get(), 5);
}

#[test]
fn awaiting_ends_when_nothing_can_settle_the_promise() {
    let mut engine = Engine::new().unwrap();
    let options = EvalOptions::default;
    let never = engine
        .eval_with("new Promise(() => {})", options(), |scope, p| {
            scope.persist(p)
        })
        .unwrap();
    let error = engine.await_promise::<f64>(never).wait().unwrap_err();
    assert!(matches!(error, EngineError::Failed(ref message) if message.contains("can't settle")));

    // A resolver dropped while the future waits wakes it to see that.
    let (promise, resolver) = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            Ok((scope.persist(promise)?, resolver))
        })
        .unwrap();
    let dropper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(resolver);
    });
    let error = engine.await_promise::<f64>(promise).wait().unwrap_err();
    dropper.join().unwrap();
    assert!(matches!(error, EngineError::Failed(_)), "{error:?}");
}

#[test]
fn a_stop_ends_a_wait_on_a_resolver() {
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let (promise, resolver) = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            Ok((scope.persist(promise)?, resolver))
        })
        .unwrap();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        stop.interrupt();
    });
    let result = engine.await_promise::<f64>(promise).wait();
    watchdog.join().unwrap();
    assert!(matches!(result, Err(EngineError::Interrupted { .. })));
    drop(resolver);
}

#[test]
fn awaiting_polls_pending_async_waits() {
    let mut engine = Engine::new().unwrap();
    let source = "const view = new Int32Array(new SharedArrayBuffer(4)); \
                  Atomics.waitAsync(view, 0, 0, 30).value";
    let wait = engine
        .eval_with(source, EvalOptions::default(), |scope, p| scope.persist(p))
        .unwrap();
    let result = block_on(engine.await_promise::<String>(wait));
    assert_eq!(result.as_deref(), Ok("timed-out"));
}

#[test]
fn many_threads_settle_while_a_future_waits() {
    let mut engine = Engine::new().unwrap();
    let count = 64_u32;
    let (all, resolvers) = engine
        .scope(|scope| {
            let list = scope.new_array()?;
            let mut resolvers = Vec::new();
            for i in 0..count {
                let (promise, resolver) = scope.new_promise()?;
                scope.set(list, i, promise)?;
                resolvers.push(resolver);
            }
            let global = scope.global()?;
            let promise_class = scope.get(global, "Promise")?;
            let all = scope.get(promise_class, "all")?;
            let all = scope.call(all, promise_class, &[list])?;
            Ok((scope.persist(all)?, resolvers))
        })
        .unwrap();
    let mut workers = Vec::new();
    for (i, resolver) in resolvers.into_iter().enumerate() {
        workers.push(std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_micros((i as u64 * 37) % 500));
            resolver.resolve(i as u32);
        }));
    }
    let values =
        block_on(engine.await_promise_with(all, |scope, values| scope.from_js::<Vec<u32>>(values)));
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(values, Ok((0..count).collect()));
}

#[test]
fn a_settlement_that_fills_the_stack_rejects_and_the_rest_still_apply() {
    let mut engine = Engine::builder().stack_limit(64 * 1024).build().unwrap();
    let (greedy, plain) = engine
        .scope(|scope| {
            let (first, greedy) = scope.new_promise()?;
            let (second, plain) = scope.new_promise()?;
            scope.define_global("first", first)?;
            scope.define_global("second", second)?;
            Ok((greedy, plain))
        })
        .unwrap();
    let script = "globalThis.log = []; first.catch(e => log.push(e.name)); \
                  second.then(v => log.push(v));";
    engine.eval(script, EvalOptions::default()).unwrap();
    greedy.resolve_with(|scope| {
        loop {
            scope.to_js(1)?;
        }
    });
    plain.resolve(42);
    engine.run_jobs().unwrap();
    let log = engine.eval_to_string("log.join()", EvalOptions::default());
    assert_eq!(log.unwrap(), "RangeError,42");
}

#[test]
fn run_jobs_applies_settlements_queued_by_its_jobs() {
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            let later = scope.new_function("later", 0, |scope, _| {
                let (promise, resolver) = scope.new_promise()?;
                resolver.resolve(42);
                Ok(promise)
            })?;
            scope.define_global("later", later)
        })
        .unwrap();
    let script = "Promise.resolve().then(() => later()).then(v => globalThis.got = v)";
    engine.eval(script, EvalOptions::default()).unwrap();
    engine.run_jobs().unwrap();
    let got = engine.eval_to_string("got", EvalOptions::default());
    assert_eq!(got.unwrap(), "42");
}

#[test]
fn a_stop_requested_while_making_a_settlement_ends_the_run() {
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let (first, second) = engine
        .scope(|scope| {
            let (a, first) = scope.new_promise()?;
            let (b, second) = scope.new_promise()?;
            scope.define_global("a", a)?;
            scope.define_global("b", b)?;
            Ok((first, second))
        })
        .unwrap();
    let made = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter = made.clone();
    first.resolve_with(move |scope| {
        stop.interrupt();
        scope.to_js(1)
    });
    second.resolve_with(move |scope| {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        scope.to_js(2)
    });
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::Interrupted { .. })
    ));
    assert_eq!(made.load(std::sync::atomic::Ordering::Relaxed), 0);
    engine.clear_interrupt();
    engine.run_jobs().unwrap();
    assert_eq!(made.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn dropping_a_waiting_future_releases_its_waker() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::task::{Context, Wake, Waker};
    struct Count(AtomicU32);
    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let mut engine = Engine::new().unwrap();
    let (promise, resolver) = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            Ok((scope.persist(promise)?, resolver))
        })
        .unwrap();
    let wake = Arc::new(Count(AtomicU32::new(0)));
    let watch = Arc::downgrade(&wake);
    let waker = Waker::from(wake);
    let mut future = engine.await_promise_with(promise, read_number);
    let polled = std::pin::Pin::new(&mut future).poll(&mut Context::from_waker(&waker));
    assert!(polled.is_pending());
    drop(future);
    drop(waker);
    assert!(watch.upgrade().is_none());
    drop(resolver);
}

#[test]
fn awaiting_a_thenable_adopts_it_as_await_does() {
    let mut engine = Engine::new().unwrap();
    let thenable = engine
        .eval_with(
            "({ then(ok) { ok(77); } })",
            EvalOptions::default(),
            persist,
        )
        .unwrap();
    assert_eq!(engine.await_promise::<f64>(thenable).wait(), Ok(77.0));
    let failing = engine
        .eval_with(
            "({ get then() { throw new Error('no then'); } })",
            EvalOptions::default(),
            persist,
        )
        .unwrap();
    let error = engine.await_promise::<f64>(failing).wait().unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string() == "Error: no then"),
        "{error:?}"
    );
}

#[test]
fn a_host_error_has_the_stack_of_new_error() {
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            let make = scope.new_function("make", 0, |scope, _| scope.new_error("from Rust"))?;
            scope.define_global("make", make)
        })
        .unwrap();
    let source = "function outer() { return inner(); } function inner() { return make(); } \
                  const e = outer(); [typeof e.stack, e.stack.includes('inner'), e.message, \
                  Object.getPrototypeOf(e) === Error.prototype].join()";
    let text = engine.eval_to_string(source, EvalOptions::default());
    assert_eq!(text.unwrap(), "string,true,from Rust,true");
}

/// A loader whose `host:` modules are synthetic and whose `import.meta`
/// hook adds `seen`, counting builds and hook calls.
struct HostModules {
    builds: std::sync::Arc<std::sync::atomic::AtomicU32>,
    metas: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl HostModules {
    fn new() -> Self {
        Self {
            builds: Default::default(),
            metas: Default::default(),
        }
    }

    fn count(counter: &std::sync::atomic::AtomicU32) -> u32 {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }
}

impl ModuleLoader for HostModules {
    fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
        let builds = self.builds.clone();
        Ok(match name {
            "host:values" => ModuleSource::host(move |scope, exports| {
                let build = HostModules::count(&builds);
                exports.export(scope, "build", build)?;
                exports.export(scope, "zeta", "first")?;
                exports.export(scope, "alpha", 1)?;
                exports.export(scope, "zeta", "replaced")?;
                exports.export(scope, "default", "the default")?;
                Ok(())
            }),
            "host:flaky" => ModuleSource::host(move |scope, exports| {
                if HostModules::count(&builds) == 1 {
                    return Err(scope.throw_range_error("not yet"));
                }
                exports.export(scope, "ok", true)?;
                Ok(())
            }),
            "host:panics" => ModuleSource::host(|_, _| panic!("build bug")),
            "host:huge" => ModuleSource::host(|scope, exports| {
                let name = "x".repeat(4 * 1024 * 1024);
                exports.export(scope, &name, 1)
            }),
            "./meta.js" => ModuleSource::js("export const meta = import.meta;"),
            "reenter.js" => ModuleSource::js(""),
            "./reexport.js" => ModuleSource::js("export { build as again } from 'host:values';"),
            _ => return Err(format!("no module {name}")),
        })
    }

    fn import_meta<'s>(
        &self,
        scope: &mut Scope<'s>,
        module: &str,
        meta: Handle<'s>,
    ) -> JsResult<()> {
        let call = HostModules::count(&self.metas);
        if module == "throws.js" && call == 1 {
            return Err(scope.throw_type_error("meta not ready"));
        }
        if module == "panics.js" {
            panic!("meta bug");
        }
        if module == "reenter.js" {
            let global = scope.global()?;
            let read: Handle<'_> = scope.get(global, "readMeta")?;
            let inner = scope.call(read, global, &[])?;
            scope.set(meta, "inner", inner)?;
        }
        scope.set(meta, "seen", format!("{module} #{call}"))
    }
}

fn module_engine(loader: std::sync::Arc<HostModules>) -> Engine {
    Engine::builder().module_loader(loader).build().unwrap()
}

fn run_module(engine: &mut Engine, name: &str, source: &str) -> Result<(), EngineError> {
    engine.eval_module(name, source)?;
    engine.run_jobs()
}

#[test]
fn a_synthetic_module_is_built_once_per_engine() {
    let loader = std::sync::Arc::new(HostModules::new());
    let mut engine = module_engine(loader.clone());
    let source = "import value, * as ns from 'host:values'; import { again } from './reexport.js'; \
                  globalThis.out = [value, ns.build, again, ns.zeta, ns.alpha, Object.keys(ns)].join();";
    run_module(&mut engine, "main.js", source).unwrap();
    let out = engine
        .eval_to_string("out", EvalOptions::default())
        .unwrap();
    assert_eq!(out, "the default,1,1,replaced,1,alpha,build,default,zeta");
    let dynamic = "import('host:values').then(ns => globalThis.later = ns.build);";
    run_module(&mut engine, "dynamic.js", dynamic).unwrap();
    assert_eq!(
        engine
            .eval_to_string("later", EvalOptions::default())
            .unwrap(),
        "1"
    );

    let mut other = module_engine(loader.clone());
    run_module(&mut other, "main.js", source).unwrap();
    let out = other.eval_to_string("out", EvalOptions::default()).unwrap();
    assert!(out.starts_with("the default,2,2,"), "{out}");
    assert_eq!(loader.builds.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn a_failed_build_fails_the_import_and_the_next_one_retries() {
    let mut engine = module_engine(std::sync::Arc::new(HostModules::new()));
    let source = "import { ok } from 'host:flaky'; globalThis.flaky = ok;";
    let error = run_module(&mut engine, "first.js", source).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string() == "RangeError: not yet"),
        "{error:?}"
    );
    run_module(&mut engine, "second.js", source).unwrap();
    assert_eq!(
        engine
            .eval_to_string("flaky", EvalOptions::default())
            .unwrap(),
        "true"
    );
}

#[test]
fn a_panicking_build_resumes_in_the_host() {
    let mut engine = module_engine(std::sync::Arc::new(HostModules::new()));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_module(&mut engine, "main.js", "import 'host:panics';")
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"build bug"));
    assert_eq!(
        engine
            .eval_to_string("1 + 1", EvalOptions::default())
            .unwrap(),
        "2"
    );
}

#[test]
fn the_import_meta_hook_runs_once_per_module() {
    let loader = std::sync::Arc::new(HostModules::new());
    let mut engine = module_engine(loader.clone());
    let source = "import { meta } from './meta.js'; \
                  globalThis.out = [import.meta.url, import.meta.seen, import.meta.seen, meta.url, meta.seen].join();";
    run_module(&mut engine, "main.js", source).unwrap();
    let out = engine
        .eval_to_string("out", EvalOptions::default())
        .unwrap();
    assert_eq!(out, "main.js,main.js #2,main.js #2,./meta.js,./meta.js #1");
    assert_eq!(loader.metas.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn a_throwing_import_meta_hook_is_retried() {
    let mut engine = module_engine(std::sync::Arc::new(HostModules::new()));
    let source = "let first; try { import.meta; } catch (e) { first = e.message; } \
                  globalThis.out = first + ' then ' + import.meta.seen;";
    run_module(&mut engine, "throws.js", source).unwrap();
    let out = engine
        .eval_to_string("out", EvalOptions::default())
        .unwrap();
    assert_eq!(out, "meta not ready then throws.js #2");

    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_module(&mut engine, "panics.js", "try { import.meta; } catch {}")
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"meta bug"));
}

#[test]
fn import_meta_read_inside_the_hook_is_the_same_object() {
    let loader = std::sync::Arc::new(HostModules::new());
    let mut engine = module_engine(loader.clone());
    let source = "globalThis.readMeta = () => import.meta; \
                  globalThis.out = [import.meta.inner === import.meta, import.meta.seen].join();";
    run_module(&mut engine, "reenter.js", source).unwrap();
    let out = engine
        .eval_to_string("out", EvalOptions::default())
        .unwrap();
    assert_eq!(out, "true,reenter.js #1");
    assert_eq!(loader.metas.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn export_names_count_toward_the_heap_cap() {
    let mut engine = Engine::builder()
        .heap_limit(2 * 1024 * 1024)
        .module_loader(HostModules::new())
        .build()
        .unwrap();
    let error = run_module(&mut engine, "main.js", "import 'host:huge';").unwrap_err();
    assert!(matches!(error, EngineError::OutOfMemory { .. }));
}

#[test]
fn a_compiled_script_runs_in_many_engines_at_once() {
    let source = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(20)";
    let options = EvalOptions::default().with_filename("fib.js");
    let script = CompiledScript::compile(source, options).unwrap();
    assert_eq!(script.name(), "fib.js");
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let script = script.clone();
            std::thread::spawn(move || {
                let mut engine = Engine::new().unwrap();
                let first =
                    engine.execute_with(&script, |scope, value| scope.from_js::<u32>(value));
                let text = engine.eval_to_string("fib.toString()", EvalOptions::default());
                (first, text)
            })
        })
        .collect();
    for worker in workers {
        let (first, text) = worker.join().unwrap();
        assert_eq!(first, Ok(6765));
        assert!(text.unwrap().starts_with("function fib(n)"));
    }
}

#[test]
fn a_compiled_script_reports_errors_as_eval_does() {
    let options = EvalOptions::default().with_filename("thrower.js");
    let script = CompiledScript::compile(
        "\n(function boom() { throw new TypeError('bad'); })()",
        options,
    )
    .unwrap();
    let mut engine = Engine::new().unwrap();
    let error = engine.execute(&script).unwrap_err();
    let EngineError::Thrown(exception) = error else {
        panic!("{error:?}")
    };
    let message = exception.to_string();
    let frames = exception.frames;
    assert_eq!(message, "TypeError: bad");
    assert_eq!(
        (
            frames[0].file.as_str(),
            frames[0].function.as_str(),
            frames[0].line
        ),
        ("thrower.js", "boom", 2)
    );

    let lexical = CompiledScript::compile("let once = 1;", EvalOptions::default()).unwrap();
    engine.execute(&lexical).unwrap();
    let error = engine.execute(&lexical).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string().starts_with("SyntaxError")),
        "{error:?}"
    );

    let strict =
        CompiledScript::compile("undeclared = 1", EvalOptions::default().with_strict(true))
            .unwrap();
    let error = engine.execute(&strict).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string().starts_with("ReferenceError")),
        "{error:?}"
    );
}

#[test]
fn a_compiled_module_runs_in_many_engines_once_each() {
    let source = "import { build } from 'host:values'; export const built = build;";
    let module = Module::compile("main.js", source).unwrap();
    assert_eq!(module.name(), "main.js");
    let loader = std::sync::Arc::new(HostModules::new());
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let (module, loader) = (module.clone(), loader.clone());
            std::thread::spawn(move || {
                let mut engine = module_engine(loader);
                engine.eval_compiled_module_with(&module, |scope, exports| {
                    scope.get::<u32>(exports, "built")
                })
            })
        })
        .collect();
    let mut builds: Vec<u32> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap().unwrap())
        .collect();
    builds.sort_unstable();
    assert_eq!(builds, [1, 2]);

    let mut engine = module_engine(loader);
    engine
        .eval_compiled_module_with(&module, |_, _| Ok(()))
        .unwrap();
    let again = engine.eval_compiled_module_with(&module, |_, _| Ok(()));
    assert!(
        matches!(again, Err(EngineError::Failed(ref why)) if why.ends_with("is already loaded")),
        "{again:?}"
    );
    let source = engine.eval_module("main.js", "export const other = 1;");
    assert!(matches!(source, Err(EngineError::Failed(_))), "{source:?}");
}

#[test]
fn a_compiled_script_cannot_import() {
    let error = CompiledScript::compile("import x from 'y'", EvalOptions::default()).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string().starts_with("SyntaxError")),
        "{error:?}"
    );
}

#[test]
fn loading_a_compiled_script_counts_toward_the_heap_cap() {
    let mut source = String::from("var table = [");
    for i in 0..20_000 {
        source.push_str(&format!("'entry number {i}',"));
    }
    source.push_str("];");
    let script = CompiledScript::compile(&source, EvalOptions::default()).unwrap();
    let mut engine = Engine::builder().heap_limit(512 * 1024).build().unwrap();
    assert!(matches!(
        engine.execute(&script),
        Err(EngineError::OutOfMemory { .. })
    ));
    let mut roomy = Engine::new().unwrap();
    roomy.execute(&script).unwrap();
}

#[test]
fn a_stop_ends_a_compiled_script() {
    let script = CompiledScript::compile("for (;;) {}", EvalOptions::default()).unwrap();
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        stop.interrupt();
    });
    assert!(matches!(
        engine.execute(&script),
        Err(EngineError::Interrupted { .. })
    ));
    watchdog.join().unwrap();
}

/// A clock that starts at `start` and moves one millisecond each read.
struct Ticking {
    start: std::time::SystemTime,
    ticks: u64,
}

impl Clock for Ticking {
    fn system_time(&mut self) -> std::time::SystemTime {
        self.ticks += 1;
        self.start + std::time::Duration::from_millis(self.ticks)
    }
    fn monotonic(&mut self) -> std::time::Duration {
        std::time::Duration::from_millis(self.ticks)
    }
}

fn ticking_clock(start: std::time::SystemTime) -> Ticking {
    Ticking { start, ticks: 0 }
}

/// A clock that reads `f` for the wall time.
struct WallTime<F>(F);

impl<F: FnMut() -> std::time::SystemTime + Send + 'static> Clock for WallTime<F> {
    fn system_time(&mut self) -> std::time::SystemTime {
        (self.0)()
    }
    fn monotonic(&mut self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

#[test]
fn the_host_clock_drives_dates_and_temporal_now() {
    use std::time::{Duration, UNIX_EPOCH};
    let mut engine = Engine::builder()
        .clock(ticking_clock(UNIX_EPOCH + Duration::from_secs(1_000)))
        .build()
        .unwrap();
    let options = EvalOptions::default;
    let source = "[Date.now(), new Date().getTime(), Date().length > 0, \
                  Temporal.Now.instant().epochMilliseconds].join()";
    let read = engine.eval_to_string(source, options()).unwrap();
    // The engine read the clock once as it started, for timeOrigin.
    assert_eq!(read, "1000002,1000003,true,1000005");
    // A loop the fast path runs reads the host clock too.
    let source = "(function () { let first = Date.now(), last = first; \
                  for (let i = 0; i < 5000; i++) last = Date.now(); return last - first; })()";
    assert_eq!(engine.eval_to_string(source, options()).unwrap(), "5000");

    engine.set_clock(WallTime(|| UNIX_EPOCH - Duration::from_micros(1500)));
    assert_eq!(
        engine.eval_to_string("Date.now()", options()).unwrap(),
        "-2"
    );

    engine.set_clock(SystemClock);
    let now = engine.eval_to_string("Date.now()", options()).unwrap();
    assert!(now.parse::<f64>().unwrap() > 1.7e12, "{now}");
}

#[test]
fn a_host_random_source_drives_math_random() {
    let mut next = 0_u64;
    let mut engine = Engine::builder()
        .random(move || {
            next += 1 << 11;
            next
        })
        .build()
        .unwrap();
    let options = EvalOptions::default;
    let source = "[Math.random(), Math.random()].map(x => x * 2 ** 53).join()";
    assert_eq!(engine.eval_to_string(source, options()).unwrap(), "1,2");
    let source = "(function () { let s = 0; for (let i = 0; i < 1000; i++) s += Math.random() * 2 ** 53; return s; })()";
    assert_eq!(engine.eval_to_string(source, options()).unwrap(), "502500");
}

#[test]
fn a_random_seed_repeats_the_engine_stream() {
    let draw = |seed| {
        let mut engine = Engine::builder().random_seed(seed).build().unwrap();
        let source = "[Math.random(), Math.random(), Math.random()].join()";
        engine
            .eval_to_string(source, EvalOptions::default())
            .unwrap()
    };
    assert_eq!(draw(42), draw(42));
    assert_ne!(draw(42), draw(43));
}

#[test]
fn a_panicking_clock_or_random_source_resumes_in_the_host() {
    let mut engine = Engine::builder()
        .random(|| panic!("random bug"))
        .build()
        .unwrap();
    engine.set_clock(WallTime(|| panic!("clock bug")));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.eval("try { Date.now(); } catch {}", EvalOptions::default())
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"clock bug"));
    engine.set_clock(SystemClock);
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.eval("try { Math.random(); } catch {}", EvalOptions::default())
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"random bug"));
    assert_eq!(
        engine
            .eval_to_string("typeof Date.now()", EvalOptions::default())
            .unwrap(),
        "number"
    );
}

#[test]
fn a_clock_moves_with_its_engine() {
    use std::time::{Duration, UNIX_EPOCH};
    let mut engine = Engine::builder()
        .clock(ticking_clock(UNIX_EPOCH + Duration::from_secs(5)))
        .build()
        .unwrap();
    let read = std::thread::spawn(move || {
        engine
            .eval_to_string("Date.now()", EvalOptions::default())
            .unwrap()
    });
    assert_eq!(read.join().unwrap(), "5002");
}

#[test]
fn a_clock_past_the_range_of_dates_reads_as_an_invalid_date() {
    use std::time::{Duration, UNIX_EPOCH};
    let far = UNIX_EPOCH + Duration::from_secs(10_000_000_000_000_000);
    let mut engine = Engine::builder()
        .time_zone("+01:00")
        .clock(WallTime(move || far))
        .build()
        .unwrap();
    let source = "[Date(), String(new Date()), Date.now() > 8.64e15].join()";
    let text = engine.eval_to_string(source, EvalOptions::default());
    assert_eq!(text.unwrap(), "Invalid Date,Invalid Date,true");
}

/// The builder reports a setting it can't use as the engine's error.
#[test]
fn a_builder_reports_a_bad_setting() {
    let error = Engine::builder().time_zone("Mars/Base").build().err();
    assert!(
        matches!(error, Some(EngineError::Failed(ref text)) if text.starts_with("time zone \"Mars/Base\": ")),
        "{error:?}"
    );
    let tiny = Engine::builder().heap_limit(1024).build().err();
    assert!(matches!(tiny, Some(EngineError::OutOfMemory { .. })));
    let engine = Engine::builder().heap_limit(8 << 20).build().unwrap();
    assert_eq!(engine.heap_limit(), 8 << 20);
    assert!(engine.heap_used() > 0 && engine.heap_used() < 8 << 20);
}

/// Each refusal by the heap cap that ends in the out-of-memory error counts
/// once, whether a script catches it or not. Throwing the caught error again,
/// by a script or through promises, doesn't count again.
#[test]
fn the_out_of_memory_count_counts_each_refusal_once() {
    let mut engine = Engine::builder()
        .heap_limit(1 << 20)
        .catchable_out_of_memory(true)
        .build()
        .unwrap();
    let mut run = |script: &str| {
        let before = engine.out_of_memory_count();
        let result = engine
            .eval_to_string(script, EvalOptions::default())
            .and_then(|value| engine.run_jobs().map(|()| value));
        (result, engine.out_of_memory_count() - before)
    };
    let fill = "{ const a = []; for (;;) a.push({}); }";
    assert_eq!(
        run(&format!("try {fill} catch {{ 'caught' }}")),
        (Ok("caught".into()), 1)
    );
    assert!(matches!(
        run(fill),
        (Err(EngineError::OutOfMemory { .. }), 1)
    ));
    // A refused request leaves the heap's use, and its peak, as they were.
    assert_eq!(
        run("try { new ArrayBuffer(1e9); } catch { 'caught' }"),
        (Ok("caught".into()), 1)
    );
    assert!(matches!(
        run("try { 'x'.repeat(1e9); } catch (e) { throw e; }"),
        (Err(EngineError::OutOfMemory { .. }), 1)
    ));
    assert_eq!(
        run("Promise.resolve()
                .then(() => new ArrayBuffer(1e9))
                .catch((e) => { throw e; })
                .catch((e) => { globalThis.seen = String(e); });
             'queued'"),
        (Ok("queued".into()), 1)
    );
    assert_eq!(run("seen"), (Ok("InternalError: out of memory".into()), 0));
    // A source too large for the heap doesn't compile.
    let big = format!("'{}'", "x".repeat(2 << 20));
    assert!(matches!(
        run(&big),
        (Err(EngineError::OutOfMemory { .. }), 1)
    ));
    assert_eq!(run("'fits'"), (Ok("fits".into()), 0));
}

/// A clock the test moves by hand, in milliseconds.
#[derive(Clone, Default)]
struct Manual(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl Manual {
    fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
    }
    fn set(&self, ms: u64) {
        self.0.store(ms, std::sync::atomic::Ordering::Relaxed);
    }
    fn ms(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Clock for Manual {
    fn system_time(&mut self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_000_000 + self.ms())
    }
    fn monotonic(&mut self) -> std::time::Duration {
        std::time::Duration::from_millis(self.ms())
    }
}

#[test]
fn performance_measures_on_the_engine_clock() {
    let clock = Manual::default();
    clock.set(500);
    let mut engine = Engine::builder().clock(clock.clone()).build().unwrap();
    let read = |engine: &mut Engine| {
        engine
            .eval_to_string(
                "[performance.timeOrigin, performance.now()].join()",
                EvalOptions::default(),
            )
            .unwrap()
    };
    assert_eq!(read(&mut engine), "1000500,0");
    clock.advance(250);
    assert_eq!(read(&mut engine), "1000500,250");
    // A clock that goes back, or a new one that starts lower, doesn't take
    // the engine's time back with it.
    clock.set(100);
    assert_eq!(read(&mut engine), "1000500,250");
    let other = Manual::default();
    engine.set_clock(other.clone());
    assert_eq!(read(&mut engine), "1000500,250");
    other.advance(40);
    assert_eq!(read(&mut engine), "1000500,290");
}

#[test]
fn an_async_wait_times_out_on_the_engine_clock() {
    let clock = Manual::default();
    let mut engine = Engine::builder().clock(clock.clone()).build().unwrap();
    let options = EvalOptions::default;
    engine
        .eval(
            "globalThis.cells = new Int32Array(new SharedArrayBuffer(8)); \
             globalThis.results = []; \
             Atomics.waitAsync(cells, 0, 0, 50).value.then((r) => results.push('a ' + r)); \
             Atomics.waitAsync(cells, 1, 0, 50).value.then((r) => results.push('b ' + r));",
            options(),
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert!(engine.has_pending_async_waits());
    clock.advance(49);
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.eval_to_string("results.join()", options()),
        Ok(String::new())
    );
    clock.advance(1);
    // Past its deadline, a wait still wakes for a notify that comes before
    // the engine runs its jobs, as before its timeout job would run.
    assert_eq!(
        engine.eval_to_string("Atomics.notify(cells, 1)", options()),
        Ok("1".into())
    );
    engine.run_jobs().unwrap();
    assert!(!engine.has_pending_async_waits());
    assert_eq!(
        engine.eval_to_string("results.sort().join()", options()),
        Ok("a timed-out,b ok".into())
    );
}

#[test]
fn a_blocking_wait_times_out_on_the_engine_clock() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// Moves 5 ms each time the engine reads it.
    struct Stepping(AtomicU64);
    impl Clock for Stepping {
        fn system_time(&mut self) -> std::time::SystemTime {
            std::time::UNIX_EPOCH
        }
        fn monotonic(&mut self) -> std::time::Duration {
            std::time::Duration::from_millis(self.0.fetch_add(5, Relaxed))
        }
    }
    let mut engine = Engine::builder()
        .clock(Stepping(AtomicU64::new(0)))
        .build()
        .unwrap();
    engine.set_can_block(true);
    let options = EvalOptions::default;
    let waited = engine.eval_to_string(
        "const cells = new Int32Array(new SharedArrayBuffer(4)); \
         const start = performance.now(); \
         [Atomics.wait(cells, 0, 0, 20), performance.now() - start >= 20].join()",
        options(),
    );
    assert_eq!(waited, Ok("timed-out,true".into()));

    // A clock that stands still never ends a timed wait, but a stop does.
    let mut engine = Engine::builder()
        .clock(FixedClock::new(std::time::UNIX_EPOCH))
        .build()
        .unwrap();
    engine.set_can_block(true);
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        stop.interrupt();
    });
    let waited = engine.eval(
        "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1)",
        options(),
    );
    watchdog.join().unwrap();
    assert!(matches!(waited, Err(EngineError::Interrupted { .. })));
}

/// A clock that panics as the engine takes it leaves the old one in place,
/// and a working clock can still replace it.
#[test]
fn a_clock_that_panics_as_it_is_set_leaves_the_old_one() {
    struct Broken;
    impl Clock for Broken {
        fn system_time(&mut self) -> std::time::SystemTime {
            panic!("broken clock")
        }
        fn monotonic(&mut self) -> std::time::Duration {
            panic!("broken clock")
        }
    }
    let clock = Manual::default();
    let mut engine = Engine::builder().clock(clock.clone()).build().unwrap();
    let set = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.set_clock(Broken)));
    assert!(set.is_err());
    clock.advance(30);
    let options = EvalOptions::default;
    assert_eq!(
        engine.eval_to_string("performance.now()", options()),
        Ok("30".into())
    );
    engine.set_clock(FixedClock::new(std::time::UNIX_EPOCH));
    assert_eq!(
        engine.eval_to_string("[Date.now(), performance.now()].join()", options()),
        Ok("0,30".into())
    );
}

/// A clock whose monotonic time moves `step` milliseconds each read.
struct Stepping {
    now: u64,
    step: u64,
}

impl Clock for Stepping {
    fn system_time(&mut self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH
    }
    fn monotonic(&mut self) -> std::time::Duration {
        self.now += self.step;
        std::time::Duration::from_millis(self.now)
    }
}

#[test]
fn a_deadline_ends_calls_until_it_is_cleared() {
    use std::time::Duration;
    let mut engine = Engine::builder()
        .clock(Stepping { now: 0, step: 1 })
        .build()
        .unwrap();
    let options = EvalOptions::default;
    engine.set_deadline(Duration::from_millis(50));
    assert!(matches!(
        engine.eval(
            "try { for (;;) {} } finally { globalThis.ran = true; }",
            options()
        ),
        Err(EngineError::DeadlineExceeded { .. })
    ));
    // The deadline stands, for scripts and for jobs.
    assert!(matches!(
        engine.eval("1", options()),
        Err(EngineError::DeadlineExceeded { .. })
    ));
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::DeadlineExceeded { .. })
    ));
    engine.clear_deadline();
    assert_eq!(
        engine.eval_to_string("typeof ran", options()),
        Ok("undefined".into())
    );
    // A new deadline counts from when it's set.
    engine.set_deadline(Duration::from_secs(3600));
    assert_eq!(engine.eval_to_string("6 * 7", options()), Ok("42".into()));
    engine.set_deadline(Duration::ZERO);
    assert!(matches!(
        engine.eval("1", options()),
        Err(EngineError::DeadlineExceeded { .. })
    ));
}

#[test]
fn an_interrupt_before_the_deadline_is_an_interrupt() {
    use std::time::Duration;
    let mut engine = Engine::new().unwrap();
    engine.set_deadline(Duration::from_secs(3600));
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        stop.interrupt();
    });
    let looped = engine.eval("for (;;) {}", EvalOptions::default());
    watchdog.join().unwrap();
    assert!(matches!(looped, Err(EngineError::Interrupted { .. })));
}

#[test]
fn a_deadline_never_comes_on_a_clock_that_stands_still() {
    use std::time::Duration;
    let mut engine = Engine::builder()
        .clock(FixedClock::new(std::time::UNIX_EPOCH))
        .build()
        .unwrap();
    engine.set_deadline(Duration::from_millis(1));
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        stop.interrupt();
    });
    let looped = engine.eval("for (;;) {}", EvalOptions::default());
    watchdog.join().unwrap();
    assert!(matches!(looped, Err(EngineError::Interrupted { .. })));
}

/// By default the heap cap ends the call. No `catch` or `finally` runs, the
/// count still moves, and the engine stays usable.
#[test]
fn the_heap_cap_ends_the_call_unless_out_of_memory_is_catchable() {
    let mut engine = Engine::builder().heap_limit(1 << 20).build().unwrap();
    let options = EvalOptions::default;
    let fill = "globalThis.ran = []; \
        try { const a = []; for (;;) a.push({}); } \
        catch { ran.push('catch'); } finally { ran.push('finally'); }";
    for script in [fill, "try { new ArrayBuffer(1e9); } catch { 'caught' }"] {
        let before = engine.out_of_memory_count();
        assert!(matches!(
            engine.eval(script, options()),
            Err(EngineError::OutOfMemory { .. })
        ));
        assert_eq!(engine.out_of_memory_count(), before + 1);
    }
    assert_eq!(
        engine.eval_to_string("ran.join()", options()),
        Ok(String::new())
    );
    // A promise job that runs out ends the call that ran it, which is the
    // call that queued it.
    let queued = engine.eval(
        "Promise.resolve().then(() => new ArrayBuffer(1e9));",
        options(),
    );
    assert!(matches!(queued, Err(EngineError::OutOfMemory { .. })));
    // A host scope sees the stop as an error it can't catch, and the call
    // reports the cap.
    let scoped = engine.scope(|scope| {
        let error = scope.new_array_buffer(&vec![0; 4 << 20]).unwrap_err();
        assert!(!error.is_thrown());
        Err::<(), _>(error)
    });
    assert!(matches!(scoped, Err(EngineError::OutOfMemory { .. })));
    assert_eq!(engine.eval_to_string("6 * 7", options()), Ok("42".into()));
}

#[test]
fn the_random_source_can_change_during_the_engine_s_life() {
    let mut engine = Engine::new().unwrap();
    let options = EvalOptions::default;
    let draw = |engine: &mut Engine| {
        engine
            .eval_to_string("[Math.random(), Math.random()].join()", options())
            .unwrap()
    };
    engine.set_random_seed(7);
    let seeded = draw(&mut engine);
    engine.set_random(|| 1 << 11);
    let source = "[Math.random(), Math.random()].map(x => x * 2 ** 53).join()";
    assert_eq!(engine.eval_to_string(source, options()), Ok("1,1".into()));
    engine.set_random_seed(7);
    assert_eq!(draw(&mut engine), seeded);
    // A generator that panicked can be replaced.
    engine.set_random(|| panic!("random bug"));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.eval("Math.random()", options())
    }));
    assert!(run.is_err());
    engine.set_random_seed(7);
    assert_eq!(draw(&mut engine), seeded);
}

/// Each limit's error says where the script was when it stopped, and has no
/// frames where no script ran.
#[test]
fn a_limit_s_error_says_where_the_script_stopped() {
    use std::time::Duration;
    let function = |error: &EngineError| match error {
        EngineError::OutOfMemory { frames }
        | EngineError::DeadlineExceeded { frames }
        | EngineError::Interrupted { frames }
        | EngineError::StackOverflow { frames } => {
            frames.first().map(|frame| frame.function.clone())
        }
        _ => None,
    };
    let options = || EvalOptions::default().with_filename("limits.js");

    let mut engine = Engine::builder()
        .clock(Stepping { now: 0, step: 1 })
        .build()
        .unwrap();
    engine.set_deadline(Duration::from_millis(20));
    let error = engine
        .eval("function spin() { for (;;) {} } spin();", options())
        .unwrap_err();
    assert!(
        matches!(error, EngineError::DeadlineExceeded { .. }),
        "{error:?}"
    );
    assert_eq!(function(&error).as_deref(), Some("spin"));

    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        stop.interrupt();
    });
    let error = engine
        .eval("function busy() { for (;;) {} } busy();", options())
        .unwrap_err();
    watchdog.join().unwrap();
    assert!(
        matches!(error, EngineError::Interrupted { .. }),
        "{error:?}"
    );
    assert_eq!(function(&error).as_deref(), Some("busy"));
    engine.clear_interrupt();

    let mut engine = Engine::builder().heap_limit(1 << 20).build().unwrap();
    let error = engine
        .eval(
            "function grow() { const a = []; for (;;) a.push({}); } grow();",
            options(),
        )
        .unwrap_err();
    assert!(
        matches!(error, EngineError::OutOfMemory { .. }),
        "{error:?}"
    );
    assert_eq!(function(&error).as_deref(), Some("grow"));
    let big = format!("'{}'", "x".repeat(2 << 20));
    assert_eq!(
        engine.eval(&big, options()),
        Err(EngineError::OutOfMemory { frames: Vec::new() })
    );
}
