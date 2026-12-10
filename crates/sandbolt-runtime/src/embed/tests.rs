use std::future::Future as _;

use super::*;

fn eval<R>(
    source: &str,
    read: impl for<'s> FnOnce(&mut Scope<'s>, Handle<'s>) -> JsResult<R>,
) -> R {
    let mut engine = Engine::new().unwrap();
    engine.eval_with(source, read).unwrap()
}

/// The message of the error `result` threw, taking the exception.
fn thrown_message<T: std::fmt::Debug>(scope: &mut Scope<'_>, result: JsResult<T>) -> String {
    let thrown = scope.catch(result).unwrap().unwrap_err();
    scope.to_string(thrown).unwrap()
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
            let add = scope.new_raw_function("add", 2, |scope, call| {
                let a: f64 = scope.arg(call.args, 0)?;
                let b: Option<f64> = scope.arg(call.args, 1)?;
                scope.to_js(a + b.unwrap_or(10.0))
            })?;
            scope.define_global("add", add)
        })
        .unwrap();
    assert_eq!(engine.eval_to_string("add(1, 2)").unwrap(), "3");
    assert_eq!(engine.eval_to_string("add(1)").unwrap(), "11");
    let error = engine.run("add()").unwrap_err();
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

        let getter = scope.new_raw_function("get", 0, |scope, _| scope.to_js(5))?;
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
        scope.engine_frame().collect();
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
        |scope, list| {
            let class = scope.get(list, 0)?;
            let arrow = scope.get(list, 1)?;
            let x = scope.to_js(3)?;
            let point = scope.construct(class, &[x])?;
            assert_eq!(scope.get::<u8>(point, "x")?, 3);
            assert!(scope.call::<()>(class, point, ()).is_err());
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
        scope.engine_frame().collect();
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
    let read = engine.eval_with("const a = []; a.length = 4e9; a", |scope, sparse| {
        let error = scope.from_js::<Vec<Option<u64>>>(sparse).unwrap_err();
        assert!(error.is_thrown());
        let exception = scope.take_exception()?.unwrap();
        scope.to_string(exception)
    });
    assert_eq!(read, Ok("InternalError: out of memory".into()));
    // By default, running out ends the call.
    let mut engine = Engine::new().unwrap();
    let read = engine.eval_with("const a = []; a.length = 4e9; a", |scope, sparse| {
        scope.from_js::<Vec<Option<u64>>>(sparse)
    });
    assert!(matches!(read, Err(EngineError::OutOfMemory { .. })));
}

#[test]
fn a_stop_ends_a_long_conversion() {
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    engine
        .scope(|scope| {
            let read = scope.new_raw_function("read", 1, move |scope, call| {
                stop.interrupt();
                let values: Vec<f64> = scope.arg(call.args, 0)?;
                scope.to_js(values.len())
            })?;
            scope.define_global("read", read)
        })
        .unwrap();
    let result = engine.run("read(new Array(100000).fill(1))");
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
    let text = engine.eval_to_string("new Uint8Array(buffer).join()");
    assert_eq!(text.unwrap(), "9,2,3,4");
    let result = engine.eval_with(
        "[buffer, buffer.transfer(8), new SharedArrayBuffer(2), 1]",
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
    let result = engine.eval_with(source, |scope, list| {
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
        scope.call::<()>(resize, buffer, &[five])?;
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
        .eval_with(source, |scope, thenable| {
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
    engine.run(script).unwrap();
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
    assert_eq!(engine.eval_to_string("log.join()").unwrap(), "");
    engine.run_jobs().unwrap();
    let text = engine.eval_to_string("log.join()");
    assert_eq!(text.unwrap(), "0:one,1!2,2!TypeError: made badly");
    let pending = engine.eval_with("list[3]", |scope, promise| {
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
    let state = engine.eval_with("late", |scope, late| {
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
    engine.run("p.then(v => globalThis.seen = v)").unwrap();
    resolver.resolve(3);
    stop.interrupt();
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::Interrupted { .. })
    ));
    engine.clear_interrupt();
    engine.run_jobs().unwrap();
    let seen = engine.eval_to_string("seen");
    assert_eq!(seen.unwrap(), "3");
}

#[test]
fn awaiting_reads_a_value_or_reports_a_rejection() {
    let mut engine = Engine::new().unwrap();
    let sum = engine.eval_with("Promise.all([1, 2]).then(([a, b]) => a + b)", persist);
    let sum = engine.await_promise::<f64>(sum.unwrap()).wait();
    assert_eq!(sum, Ok(3.0));
    let plain = engine.eval_with("4", persist).unwrap();
    assert_eq!(engine.await_promise::<f64>(plain).wait(), Ok(4.0));

    // The jobs wait for the future here, so the rejection reaches it.
    let mut manual = Engine::builder().auto_jobs(false).build().unwrap();
    let source = "(async function failing() { await null; throw new RangeError('too far'); })()";
    let failing = manual.eval_with(source, persist).unwrap();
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
    let Err(early) = engine.eval_with(source, persist) else {
        panic!("the rejection went unreported")
    };
    assert!(
        matches!(early, EngineError::Thrown(ref exception)
        if exception.to_string() == "RangeError: too far"),
        "{early:?}"
    );

    let thrown = engine.eval_with("Promise.resolve('x')", persist).unwrap();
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
    let promise = engine.eval_with("Promise.resolve(5)", persist).unwrap();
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
    let never = engine
        .eval_with("new Promise(() => {})", |scope, p| scope.persist(p))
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

/// A deadline or an interrupt handler ends a wait on a promise that a
/// resolver could still settle, as they end a script that runs, whether
/// the host waits on the promise or a module's top-level await does.
#[test]
#[cfg(not(all(
    target_family = "wasm",
    target_os = "unknown",
    not(target_feature = "atomics")
)))]
fn a_deadline_or_a_handler_ends_a_wait_on_a_resolver() {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::{Duration, Instant};
    /// Runs `wait` on an engine whose global `pending` is a promise that a
    /// resolver holds, and returns what it gave. Another thread holds the
    /// resolver until the wait ends, or for ten seconds at most, so a wait
    /// that misses its stop fails the test rather than hanging it.
    fn on_pending(
        wait: impl FnOnce(&mut Engine, Persistent) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let mut engine = Engine::new().unwrap();
        let (promise, resolver) = engine
            .scope(|scope| {
                let (promise, resolver) = scope.new_promise()?;
                scope.define_global("pending", promise)?;
                Ok((scope.persist(promise)?, resolver))
            })
            .unwrap();
        let (ended, end) = channel::<()>();
        let holder = std::thread::spawn(move || {
            let held = end.recv_timeout(Duration::from_secs(10));
            drop(resolver);
            matches!(held, Err(RecvTimeoutError::Timeout))
        });
        let result = wait(&mut engine, promise);
        drop(ended);
        let gave_up = holder.join().unwrap();
        assert!(
            !gave_up,
            "the wait outlived its stop and ended with {result:?}"
        );
        result
    }

    let waited = on_pending(|engine, promise| {
        engine.set_deadline(Duration::from_millis(20));
        engine.await_promise::<f64>(promise).wait().map(drop)
    });
    assert!(
        matches!(waited, Err(EngineError::DeadlineExceeded { .. })),
        "{waited:?}"
    );

    let module = on_pending(|engine, _| {
        engine.set_deadline(Duration::from_millis(20));
        engine.eval_module("main.js", "await pending;")
    });
    assert!(
        matches!(module, Err(EngineError::DeadlineExceeded { .. })),
        "{module:?}"
    );

    let module = on_pending(|engine, _| {
        let until = Instant::now() + Duration::from_millis(20);
        engine.set_interrupt_handler(move || Instant::now() >= until);
        engine.eval_module("main.js", "await pending;")
    });
    assert!(
        matches!(module, Err(EngineError::Interrupted { .. })),
        "{module:?}"
    );
}

#[test]
fn awaiting_polls_pending_async_waits() {
    let mut engine = Engine::new().unwrap();
    let source = "const view = new Int32Array(new SharedArrayBuffer(4)); \
                  Atomics.waitAsync(view, 0, 0, 30).value";
    let wait = engine
        .eval_with(source, |scope, p| scope.persist(p))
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
    engine.run(script).unwrap();
    greedy.resolve_with(|scope| {
        loop {
            scope.to_js(1)?;
        }
    });
    plain.resolve(42);
    engine.run_jobs().unwrap();
    let log = engine.eval_to_string("log.join()");
    assert_eq!(log.unwrap(), "RangeError,42");
}

#[test]
fn run_jobs_applies_settlements_queued_by_its_jobs() {
    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            let later = scope.new_raw_function("later", 0, |scope, _| {
                let (promise, resolver) = scope.new_promise()?;
                resolver.resolve(42);
                Ok(promise)
            })?;
            scope.define_global("later", later)
        })
        .unwrap();
    let script = "Promise.resolve().then(() => later()).then(v => globalThis.got = v)";
    engine.run(script).unwrap();
    engine.run_jobs().unwrap();
    let got = engine.eval_to_string("got");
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
        .eval_with("({ then(ok) { ok(77); } })", persist)
        .unwrap();
    assert_eq!(engine.await_promise::<f64>(thenable).wait(), Ok(77.0));
    let failing = engine
        .eval_with("({ get then() { throw new Error('no then'); } })", persist)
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
            let make =
                scope.new_raw_function("make", 0, |scope, _| scope.new_error("from Rust"))?;
            scope.define_global("make", make)
        })
        .unwrap();
    let source = "function outer() { return inner(); } function inner() { return make(); } \
                  const e = outer(); [typeof e.stack, e.stack.includes('inner'), e.message, \
                  Object.getPrototypeOf(e) === Error.prototype].join()";
    let text = engine.eval_to_string(source);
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
                // Within the string length limit of a 2 MiB cap, but not
                // beside what the engine already holds.
                let name = "x".repeat(2 * 1024 * 1024 - 1024);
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
            let inner: Handle<'_> = scope.call(read, global, ())?;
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
    let out = engine.eval_to_string("out").unwrap();
    assert_eq!(out, "the default,1,1,replaced,1,alpha,build,default,zeta");
    let dynamic = "import('host:values').then(ns => globalThis.later = ns.build);";
    run_module(&mut engine, "dynamic.js", dynamic).unwrap();
    assert_eq!(engine.eval_to_string("later").unwrap(), "1");

    let mut other = module_engine(loader.clone());
    run_module(&mut other, "main.js", source).unwrap();
    let out = other.eval_to_string("out").unwrap();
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
    assert_eq!(engine.eval_to_string("flaky").unwrap(), "true");
}

#[test]
fn a_panicking_build_resumes_in_the_host() {
    let mut engine = module_engine(std::sync::Arc::new(HostModules::new()));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_module(&mut engine, "main.js", "import 'host:panics';")
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"build bug"));
    assert_eq!(engine.eval_to_string("1 + 1").unwrap(), "2");
}

#[test]
fn the_import_meta_hook_runs_once_per_module() {
    let loader = std::sync::Arc::new(HostModules::new());
    let mut engine = module_engine(loader.clone());
    let source = "import { meta } from './meta.js'; \
                  globalThis.out = [import.meta.url, import.meta.seen, import.meta.seen, meta.url, meta.seen].join();";
    run_module(&mut engine, "main.js", source).unwrap();
    let out = engine.eval_to_string("out").unwrap();
    assert_eq!(out, "main.js,main.js #2,main.js #2,./meta.js,./meta.js #1");
    assert_eq!(loader.metas.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn a_throwing_import_meta_hook_is_retried() {
    let mut engine = module_engine(std::sync::Arc::new(HostModules::new()));
    let source = "let first; try { import.meta; } catch (e) { first = e.message; } \
                  globalThis.out = first + ' then ' + import.meta.seen;";
    run_module(&mut engine, "throws.js", source).unwrap();
    let out = engine.eval_to_string("out").unwrap();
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
    let out = engine.eval_to_string("out").unwrap();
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
fn eval_reads_a_rust_type_or_keeps_the_value() {
    let mut engine = Engine::new().unwrap();
    assert_eq!(engine.eval::<Option<String>>("null"), Ok(None));
    assert_eq!(engine.eval::<()>(String::from("1 + 1")), Ok(()));
    let kept: Persistent = engine.eval("({ n: 5 })").unwrap();
    let n = engine.scope(|scope| {
        let object = scope.to_js(&kept)?;
        scope.get::<f64>(object, "n")
    });
    assert_eq!(n, Ok(5.0));
    let n = engine.scope(move |scope| {
        let object = scope.to_js(kept)?;
        scope.get::<f64>(object, "n")
    });
    assert_eq!(n, Ok(5.0));
    let Err(EngineError::Thrown(exception)) = engine.eval::<f64>("'text'") else {
        panic!("a string read as a number");
    };
    assert_eq!(
        exception.to_string(),
        "TypeError: expected a number, got string"
    );
}

#[test]
fn a_closure_of_rust_values_is_a_host_function() {
    let mut engine = Engine::new().unwrap();
    engine.define_function("none", || 7).unwrap();
    engine
        .define_function(
            "eight",
            |a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8| {
                [a, b, c, d, e, f, g, h]
                    .iter()
                    .map(|&n| u32::from(n))
                    .sum::<u32>()
            },
        )
        .unwrap();
    engine
        .define_function("label", |name: String, n: Option<i32>| match n {
            Some(n) => format!("{name} #{n}"),
            None => name,
        })
        .unwrap();
    engine
        .define_function("check", |n: f64| {
            if n >= 0.0 {
                Ok(n.sqrt())
            } else {
                Err(format!("{n} is negative"))
            }
        })
        .unwrap();
    engine.define_function("nothing", |_: bool| {}).unwrap();
    engine
        .define_function("list", |n: usize| vec![n; n])
        .unwrap();
    engine.define_function("keep", |p: Persistent| p).unwrap();
    engine
        .define_function("fail", |_: ()| -> Result<(), std::io::Error> {
            Err(std::io::Error::other("disk full"))
        })
        .unwrap();

    let read = |engine: &mut Engine, source: &str| engine.eval_to_string(source).unwrap();
    assert_eq!(read(&mut engine, "none(1, 2) + none.length"), "7");
    assert_eq!(read(&mut engine, "eight(1, 2, 3, 4, 5, 6, 7, 8, 9)"), "36");
    assert_eq!(
        read(&mut engine, "eight.length + ' ' + eight.name"),
        "8 eight"
    );
    assert_eq!(read(&mut engine, "label('a') + label('b', 2)"), "ab #2");
    assert_eq!(read(&mut engine, "check(9)"), "3");
    let caught = "try { check(-1) } catch (e) { `${e.constructor === Error} ${e.message}` }";
    assert_eq!(read(&mut engine, caught), "true -1 is negative");
    assert_eq!(read(&mut engine, "nothing(true)"), "undefined");
    assert_eq!(read(&mut engine, "list(3).join()"), "3,3,3");
    assert_eq!(read(&mut engine, "const o = {}; keep(o) === o"), "true");
    assert_eq!(
        read(&mut engine, "try { fail() } catch (e) { e.message }"),
        "disk full"
    );
    let wrong = "try { label(1) } catch (e) { `${e.name}: ${e.message}` }";
    assert_eq!(
        read(&mut engine, wrong),
        "TypeError: expected a string, got number"
    );
    let missing = "try { check() } catch (e) { e.message }";
    assert_eq!(
        read(&mut engine, missing),
        "expected a number, got undefined"
    );
    let constructed = "try { new none() } catch (e) { e.name }";
    assert_eq!(read(&mut engine, constructed), "TypeError");

    let error = engine.run("check(-4)").unwrap_err();
    assert_eq!(error.to_string(), "Error: -4 is negative");
    let made = engine.scope(|scope| {
        let function = scope.new_function("square", |n: f64| n * n)?;
        scope.call::<f64>(function, (), (1.5,))
    });
    assert_eq!(made, Ok(2.25));
}

#[test]
fn a_panic_in_a_typed_function_resumes_in_the_host() {
    let mut engine = Engine::new().unwrap();
    engine
        .define_function("boom", |_: f64| -> f64 { panic!("typed panic") })
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.run("try { boom(1) } finally { globalThis.ran = true }")
    }));
    assert!(result.is_err());
    assert_eq!(
        engine.eval::<bool>("globalThis.ran === undefined"),
        Ok(true)
    );
}

static ACCOUNT_CLASSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Account {
    balance: i64,
    owner: String,
}

impl HostData for Account {
    fn class(class: &mut ClassBuilder<Self>) {
        ACCOUNT_CLASSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        class.constructor(|owner: String, opening: Option<i64>| {
            if owner.is_empty() {
                return Err("an account needs an owner");
            }
            Ok(Account {
                balance: opening.unwrap_or(0),
                owner,
            })
        });
        class.method("deposit", |this: &mut Account, amount: i64| {
            this.balance += amount;
            this.balance
        });
        class.method("describe", |this: &Account| {
            format!("{}: {}", this.owner, this.balance)
        });
        class.getter("balance", |this: &Account| this.balance);
        class.getter("owner", |this: &Account| this.owner.clone());
        class.setter("owner", |this: &mut Account, owner: String| {
            if owner.is_empty() {
                return Err("an account needs an owner");
            }
            this.owner = owner;
            Ok(())
        });
        // Named last, the class's errors still use the name.
        class.name("Ledger");
    }
}

#[test]
fn a_host_class_shares_its_methods_and_makes_objects_with_new() {
    let mut engine = Engine::new().unwrap();
    let before = ACCOUNT_CLASSES.load(std::sync::atomic::Ordering::Relaxed);
    engine
        .scope(|scope| {
            let first = scope.new_host_object(Account {
                balance: 5,
                owner: "ada".into(),
            })?;
            scope.define_global("first", first)?;
            let class = scope.class::<Account>()?;
            scope.define_global("Ledger", class)
        })
        .unwrap();
    engine.collect_garbage().unwrap();
    let read = |engine: &mut Engine, source: &str| engine.eval_to_string(source).unwrap();
    assert_eq!(read(&mut engine, "first.deposit(10)"), "15");
    assert_eq!(read(&mut engine, "first.describe()"), "ada: 15");
    let made = "const made = new Ledger('grace', 7); made.deposit(1); made.describe()";
    assert_eq!(read(&mut engine, made), "grace: 8");
    assert_eq!(read(&mut engine, "new Ledger('lin').balance"), "0");
    let shared = "Object.getPrototypeOf(first) === Ledger.prototype && \
                  first.deposit === made.deposit && first.constructor === Ledger && \
                  made instanceof Ledger";
    assert_eq!(read(&mut engine, shared), "true");
    let shape = "[Ledger.name, Ledger.length, Ledger.prototype.deposit.length, \
                  Ledger.prototype.describe.length, \
                  Object.keys(Ledger.prototype).length].join()";
    assert_eq!(read(&mut engine, shape), "Ledger,2,1,0,0");
    assert_eq!(
        read(&mut engine, "first.owner = 'bo'; first.describe()"),
        "bo: 15"
    );
    let refused = "try { first.owner = '' } catch (e) { e.message }";
    assert_eq!(read(&mut engine, refused), "an account needs an owner");
    let refused = "try { new Ledger('') } catch (e) { `${e.name}: ${e.message}` }";
    assert_eq!(
        read(&mut engine, refused),
        "Error: an account needs an owner"
    );
    let plain = "try { Ledger('x') } catch (e) { `${e.name}: ${e.message}` }";
    assert_eq!(
        read(&mut engine, plain),
        "TypeError: class constructor Ledger can't be called without 'new'"
    );
    let stranger = "try { Ledger.prototype.deposit.call({}, 1) } catch (e) { e.message }";
    assert_eq!(
        read(&mut engine, stranger),
        "Ledger.prototype.deposit called on an object that isn't a Ledger"
    );
    let getter = "try { Object.getOwnPropertyDescriptor(Ledger.prototype, 'balance').get.call(1) } \
                  catch (e) { e.message }";
    assert_eq!(
        read(&mut engine, getter),
        "Ledger.prototype.balance called on an object that isn't a Ledger"
    );
    let subclass = "class Savings extends Ledger { interest() { return this.deposit(1) } } \
                    const saved = new Savings('kim', 9); \
                    [saved.interest(), saved instanceof Savings, saved instanceof Ledger].join()";
    assert_eq!(read(&mut engine, subclass), "10,true,true");
    assert_eq!(
        ACCOUNT_CLASSES.load(std::sync::atomic::Ordering::Relaxed),
        before + 1,
        "the realm builds the class once"
    );
}

#[test]
fn a_type_without_a_class_gets_a_bare_prototype() {
    struct Plain;
    impl HostData for Plain {}
    struct Generic<T>(T);
    impl<T: Send + 'static> HostData for Generic<T> {}

    let mut engine = Engine::new().unwrap();
    engine
        .scope(|scope| {
            let plain = scope.new_host_object(Plain)?;
            scope.define_global("plain", plain)?;
            let class = scope.class::<Plain>()?;
            scope.define_global("Plain", class)?;
            let generic = scope.class::<Generic<u8>>()?;
            scope.define_global("Generic", generic)?;
            let null = scope.null()?;
            let bare = scope.new_host_object_with_prototype(null, Plain)?;
            scope.define_global("bare", bare)?;
            let proto = scope.new_object()?;
            scope.set(proto, "tag", "custom")?;
            let custom = scope.new_host_object_with_prototype(proto, Plain)?;
            scope.define_global("custom", custom)?;
            let number = scope.to_js(1)?;
            let refused = scope.new_host_object_with_prototype(number, Plain);
            assert!(scope.catch(refused)?.is_err());
            Ok(())
        })
        .unwrap();
    let read = |engine: &mut Engine, source: &str| engine.eval_to_string(source).unwrap();
    assert_eq!(read(&mut engine, "plain instanceof Plain"), "true");
    assert_eq!(read(&mut engine, "String(plain)"), "[object Object]");
    assert_eq!(read(&mut engine, "Generic.name"), "Generic");
    let construct = "try { new Plain() } catch (e) { `${e.name}: ${e.message}` }";
    assert_eq!(
        read(&mut engine, construct),
        "TypeError: Plain has no constructor"
    );
    assert_eq!(read(&mut engine, "Object.getPrototypeOf(bare)"), "null");
    assert_eq!(read(&mut engine, "custom.tag"), "custom");
}

#[test]
fn definitions_take_rust_values_and_kept_ones() {
    let mut engine = Engine::new().unwrap();
    let read: Persistent = engine.eval("() => 'read'").unwrap();
    engine
        .scope(|scope| {
            scope.define_global("limit", 42)?;
            scope.define_global("name", "ledger")?;
            let tools = scope.new_object()?;
            scope.define_method(tools, "read", &read)?;
            scope.define_method(tools, "max", 9.5)?;
            scope.define_global("tools", tools)
        })
        .unwrap();
    let text = engine.eval_to_string("[limit, name, tools.read(), tools.max].join()");
    assert_eq!(text, Ok("42,ledger,read,9.5".into()));
    let hidden = "Object.keys(globalThis).includes('limit') || Object.keys(tools).length";
    assert_eq!(engine.eval::<u32>(hidden), Ok(0));
}

#[test]
fn a_class_is_charged_for_what_its_closures_hold() {
    struct Small;
    impl HostData for Small {
        fn class(class: &mut ClassBuilder<Self>) {
            let held = [1u8; 16];
            class.method("sum", move |_: &Small| {
                held.iter().map(|&n| u32::from(n)).sum::<u32>()
            });
        }
    }
    struct Large;
    impl HostData for Large {
        fn class(class: &mut ClassBuilder<Self>) {
            let held = [1u8; 4096];
            class.method("sum", move |_: &Large| {
                held.iter().map(|&n| u32::from(n)).sum::<u32>()
            });
        }
    }
    fn charged<T: HostData>() -> usize {
        let mut engine = Engine::new().unwrap();
        let before = engine.heap_used();
        engine.scope(|scope| scope.class::<T>().map(drop)).unwrap();
        engine.heap_used() - before
    }
    let (small, large) = (charged::<Small>(), charged::<Large>());
    assert!(large >= small + 4096 - 16, "{small} then {large}");
}

#[test]
fn a_member_named_constructor_fails_the_class() {
    struct Clash;
    impl HostData for Clash {
        fn class(class: &mut ClassBuilder<Self>) {
            class.getter("constructor", |_: &Clash| 1);
        }
    }
    let mut engine = Engine::new().unwrap();
    let error = engine.scope(|scope| scope.new_host_object(Clash).map(drop));
    assert_eq!(
        error.unwrap_err().to_string(),
        "TypeError: Clash can't have a member named constructor, the class's own"
    );
}

#[test]
fn catch_hands_back_a_thrown_value_and_passes_a_stop() {
    let mut engine = Engine::new().unwrap();
    let read = engine.eval_with("[() => { throw { code: 7 } }, () => 5]", |scope, list| {
        let throws = scope.get(list, 0)?;
        let returns = scope.get(list, 1)?;
        let called = scope.call::<Handle>(throws, (), ());
        let code: u32 = match scope.catch(called)? {
            Ok(_) => panic!("no throw"),
            Err(thrown) => scope.get(thrown, "code")?,
        };
        let returned = scope.call::<f64>(returns, (), ());
        let five = scope.catch(returned)?.unwrap();
        Ok((code, five))
    });
    assert_eq!(read, Ok((7, 5.0)));

    let stop = engine.interrupt_handle();
    let result = engine.eval_with("() => { for (;;) {} }", move |scope, spin| {
        stop.interrupt();
        let spun = scope.call::<()>(spin, (), ());
        let caught = scope.catch(spun);
        assert!(caught.as_ref().is_err_and(JsError::is_interrupted));
        caught.map(drop)
    });
    assert!(
        matches!(result, Err(EngineError::Interrupted { .. })),
        "{result:?}"
    );
    engine.clear_interrupt();
}

#[test]
fn a_dropped_throw_leaves_nothing_behind() {
    let mut engine = Engine::new().unwrap();
    let source = Source::new("(function firstThrow() { throw 1; })").name("dropped.js");
    let error = engine.eval_with(source, |scope, function| -> JsResult<()> {
        let dropped = scope.call::<()>(function, (), ());
        assert!(dropped.unwrap_err().is_thrown());
        let two = scope.to_js(2)?;
        Err(scope.throw(two))
    });
    let Err(EngineError::Thrown(exception)) = error else {
        panic!("{error:?}");
    };
    assert_eq!(exception.message, "2");
    assert!(exception.frames.is_empty(), "{:?}", exception.frames);

    engine
        .scope(|scope| {
            let swallow = scope.new_raw_function("swallow", 1, |scope, call| {
                let function: Handle<'_> = scope.arg(call.args, 0)?;
                let _ = scope.call::<()>(function, (), ());
                scope.undefined()
            })?;
            scope.define_global("swallow", swallow)
        })
        .unwrap();
    let source =
        Source::new("function inner() { throw 1 }\nswallow(inner);\nthrow 2").name("main.js");
    let Err(EngineError::Thrown(exception)) = engine.run(source) else {
        panic!("no throw");
    };
    assert_eq!(exception.message, "2");
    let frames: Vec<_> = exception
        .frames
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(frames, [("", 3)]);

    engine
        .scope(|scope| {
            let global = scope.global()?;
            let inner = scope.get(global, "inner")?;
            let _ = scope.call::<()>(inner, (), ());
            Ok(())
        })
        .unwrap();
    assert_eq!(engine.0.runtime().pending_exception(), None);
    assert!(engine.0.runtime().vm.thrown_frames.is_empty());
}

/// Calls the global `fail`, which throws a new object and keeps it in a
/// WeakRef, and drops the throw.
fn drop_a_throw(scope: &mut Scope<'_>) -> JsResult<()> {
    let global = scope.global()?;
    let fail = scope.get(global, "fail")?;
    let failed = scope.call::<()>(fail, (), ());
    assert!(failed.unwrap_err().is_thrown());
    Ok(())
}

const FAIL: &str = "globalThis.fail = function fail() { \
                    const item = {}; globalThis.weak = new WeakRef(item); throw item; }";

/// Whether the engine holds nothing of a throw host code dropped: the
/// exception's value is free to collect and no saved frames are left.
fn nothing_left_of_a_throw(engine: &mut Engine) -> bool {
    let runtime = engine.0.runtime();
    let clean = runtime.pending_exception().is_none() && runtime.vm.thrown_frames.is_empty();
    // A call ends the job that made the WeakRef, which kept its target.
    engine.run("0").unwrap();
    engine.collect_garbage().unwrap();
    clean && engine.eval::<bool>("weak.deref() === undefined") == Ok(true)
}

#[test]
fn every_host_closure_drops_the_throw_it_left() {
    // A reader of an awaited value.
    let mut engine = Engine::new().unwrap();
    engine.run(FAIL).unwrap();
    let promise: Persistent = engine.eval("Promise.resolve(1)").unwrap();
    engine
        .await_promise_with(promise, |scope, _| drop_a_throw(scope))
        .wait()
        .unwrap();
    assert!(
        nothing_left_of_a_throw(&mut engine),
        "an awaited value's reader"
    );

    // A settlement made from Rust.
    let mut engine = Engine::new().unwrap();
    engine.run(FAIL).unwrap();
    let resolver = engine
        .scope(|scope| {
            let (promise, resolver) = scope.new_promise()?;
            scope.define_global("settled", promise)?;
            Ok(resolver)
        })
        .unwrap();
    resolver.resolve_with(|scope| {
        drop_a_throw(scope)?;
        scope.to_js(5)
    });
    engine.run_jobs().unwrap();
    assert!(nothing_left_of_a_throw(&mut engine), "a settlement");

    // A module made from Rust, and a loader's import.meta.
    struct Hooks;
    impl ModuleLoader for Hooks {
        fn load(&self, name: &str, _: Option<&str>) -> Result<ModuleSource, String> {
            match name {
                "host:built" => Ok(ModuleSource::host(|scope, exports| {
                    drop_a_throw(scope)?;
                    exports.export(scope, "built", true)
                })),
                other => Err(format!("no module {other}")),
            }
        }

        fn import_meta<'s>(&self, scope: &mut Scope<'s>, _: &str, _: Handle<'s>) -> JsResult<()> {
            drop_a_throw(scope)
        }
    }
    for source in ["import 'host:built'; throw 2", "import.meta;\nthrow 2"] {
        let mut engine = Engine::builder().module_loader(Hooks).build().unwrap();
        engine.run(FAIL).unwrap();
        let Err(EngineError::Thrown(exception)) = engine.eval_module("main.js", source) else {
            panic!("no throw from {source}");
        };
        assert_eq!(exception.message, "2");
        let frames: Vec<_> = exception
            .frames
            .iter()
            .map(|f| f.function.as_str())
            .collect();
        assert!(
            !frames.contains(&"fail"),
            "{source}: {:?}",
            exception.frames
        );
        assert!(nothing_left_of_a_throw(&mut engine), "{source}");
    }
}

/// An engine whose console lines collect in the returned list.
fn console_engine() -> (Engine, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = Engine::builder()
        .console({
            let lines = lines.clone();
            move |level: ConsoleLevel, line: &str| {
                lines
                    .lock()
                    .unwrap()
                    .push(format!("{}: {line}", level.name()));
            }
        })
        .build()
        .unwrap();
    (engine, lines)
}

#[test]
fn the_console_sends_each_level_to_the_sink() {
    assert_eq!(
        Engine::new().unwrap().eval::<String>("typeof console"),
        Ok("undefined".into())
    );
    let (mut engine, lines) = console_engine();
    let source = "console.log('a', 1, true, null, undefined, [2, 3], 4n); \
                  console.info(Symbol('tag'), Symbol(), Symbol.iterator); \
                  console.warn(); console.error({}); \
                  const debug = console.debug; debug('saved');";
    engine.run(source).unwrap();
    let expected = [
        "log: a 1 true null undefined 2,3 4",
        "info: Symbol(tag) Symbol() Symbol(Symbol.iterator)",
        "warn: ",
        "error: [object Object]",
        "debug: saved",
    ];
    assert_eq!(*lines.lock().unwrap(), expected);
    assert_eq!(engine.eval::<u32>("console.log.length"), Ok(0));
}

#[test]
fn the_console_converts_its_arguments_before_calling_the_sink() {
    let (mut engine, lines) = console_engine();
    let source = "console.log({ toString() { console.log('inner'); return 'outer'; } }, 42)";
    engine.run(source).unwrap();
    assert_eq!(*lines.lock().unwrap(), ["log: inner", "log: outer 42"]);
    let thrown = "try { console.log({ toString() { throw new Error('no text') } }) } \
                  catch (e) { e.message }";
    assert_eq!(engine.eval::<String>(thrown), Ok("no text".into()));
    assert_eq!(lines.lock().unwrap().len(), 2);
}

#[test]
fn a_panic_in_the_console_sink_resumes_in_the_host() {
    let mut engine = Engine::builder()
        .console(|_, line: &str| panic!("sink got {line}"))
        .build()
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.run("try { console.log('x') } finally { globalThis.after = 1 }")
    }));
    let payload = result.unwrap_err();
    assert_eq!(
        payload.downcast_ref::<String>().map(String::as_str),
        Some("sink got x")
    );
    assert_eq!(
        engine.eval::<bool>("globalThis.after === undefined"),
        Ok(true)
    );
}

/// A console line counts toward the heap cap until the sink returns, so a
/// string logged many times runs out of memory instead of growing the
/// process past the cap. The call ends there, unless the host lets scripts
/// catch the error.
#[cfg(not(feature = "gc_stress"))]
#[test]
fn a_console_line_counts_toward_the_heap_cap() {
    use std::sync::{Arc, Mutex};

    // 600 MB and 20 GB of text from one string of 100 KB and one of 1 MB.
    for (piece, count) in [(100_000, 6_000), (1_000_000, 20_000)] {
        let script = format!(
            "var piece = 'a'.repeat({piece});
             console.log.apply(null, new Array({count}).fill(piece));"
        );
        for catchable in [false, true] {
            let lines = Arc::new(Mutex::new(Vec::new()));
            let mut engine = Engine::builder()
                .heap_limit(32 << 20)
                .catchable_out_of_memory(catchable)
                .console({
                    let lines = lines.clone();
                    move |_, line: &str| lines.lock().unwrap().push(line.len())
                })
                .build()
                .unwrap();
            if catchable {
                let caught = format!("try {{ {script} 'logged' }} catch (e) {{ String(e) }}");
                assert_eq!(
                    engine.eval::<String>(&caught),
                    Ok("InternalError: out of memory".into())
                );
            } else {
                let result = engine.run(&script);
                assert!(
                    matches!(result, Err(EngineError::OutOfMemory { .. })),
                    "{result:?}"
                );
            }
            assert_eq!(engine.out_of_memory_count(), 1);
            assert!(lines.lock().unwrap().is_empty());
            // The charge goes when the call does, and a line that fits logs.
            let used = engine.heap_used();
            engine.run("console.log(piece, piece)").unwrap();
            assert_eq!(*lines.lock().unwrap(), [2 * piece + 1]);
            assert!(engine.heap_used() <= used + 4096);
        }
    }
}

/// Copying a long console line polls for a stop as it goes.
#[test]
fn copying_a_console_line_polls() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (mut engine, lines) = console_engine();
    engine
        .run("var long = '\\u00e9' + 'x'.repeat(4e6)")
        .unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    engine.set_interrupt_handler({
        let polls = polls.clone();
        move || {
            polls.fetch_add(1, Ordering::Relaxed);
            false
        }
    });
    engine.run("console.log(long, long)").unwrap();
    assert_eq!(
        lines.lock().unwrap()[0].len(),
        "log: ".len() + 2 * 4_000_002 + 1
    );
    // Measuring and copying each of two strings reads 4 million units.
    assert!(
        polls.load(Ordering::Relaxed) >= 4 * 4_000_000 / crate::string::POLL_UNITS,
        "{polls:?} polls"
    );
    // Many arguments each shorter than a poll's worth count together.
    polls.store(0, Ordering::Relaxed);
    engine
        .run("console.log.apply(null, new Array(200).fill(long.slice(0, 30000)))")
        .unwrap();
    assert_eq!(
        lines.lock().unwrap()[1].len(),
        "log: ".len() + 200 * 30_001 + 199
    );
    assert!(
        polls.load(Ordering::Relaxed) >= 2 * 200 * 30_000 / crate::string::POLL_UNITS - 1,
        "{polls:?} polls"
    );
}

/// A console line of many arguments polls as it goes, also when they add
/// little or no text each.
#[test]
fn a_console_line_of_many_short_arguments_polls() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let polls = Arc::new(AtomicUsize::new(0));
    // Each line's length, with the polls so far when it reached the sink.
    let lines = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Engine::builder()
        .console({
            let polls = polls.clone();
            let lines = lines.clone();
            move |_: ConsoleLevel, line: &str| {
                let polls = polls.load(Ordering::Relaxed);
                lines.lock().unwrap().push((line.len(), polls));
            }
        })
        .build()
        .unwrap();
    engine.set_interrupt_handler({
        let polls = polls.clone();
        move || {
            polls.fetch_add(1, Ordering::Relaxed);
            false
        }
    });
    // The first argument logs an empty line as it converts, which marks
    // where the line's other 20,000 arguments start.
    engine
        .run(
            "var mark = { toString() { console.log(); return '' } };
             var rest = Array.from({ length: 20000 }, (_, i) => i % 2 ? '' : Symbol.iterator);
             console.log.apply(null, [mark].concat(rest))",
        )
        .unwrap();
    let lines = lines.lock().unwrap();
    let [(0, start), (len, end)] = lines[..] else {
        panic!("{lines:?}")
    };
    assert_eq!(len, 20_000 + 10_000 * "Symbol(Symbol.iterator)".len());
    let polls = end - start;
    assert!(
        polls >= 20_000 / crate::vm::INTERRUPT_TICKS as usize - 1,
        "{polls} polls"
    );
}

/// The console turns lone surrogates into U+FFFD and joins pairs, also
/// where a pair spans two pieces of a rope.
#[test]
fn the_console_writes_lone_surrogates_as_replacement_characters() {
    let (mut engine, lines) = console_engine();
    engine
        .run(
            r"var high = '\uD83D', low = '\uDE00';
              console.log('a\uD800b', high + low, 'é\uDC00', 'x' + high, high + 'y', 1,
                          Symbol(high + low))",
        )
        .unwrap();
    assert_eq!(
        *lines.lock().unwrap(),
        ["log: a\u{FFFD}b \u{1F600} \u{e9}\u{FFFD} x\u{FFFD} \u{FFFD}y 1 Symbol(\u{1F600})"]
    );
}

#[test]
fn call_passes_rust_arguments_and_reads_the_result() {
    let mut engine = Engine::new().unwrap();
    engine
        .run("function join(...parts) { return [this === globalThis, ...parts].join(' ') }")
        .unwrap();
    assert_eq!(engine.call::<String>("join", ()), Ok("true".into()));
    let text: String = engine.call("join", ("a", 2, true, None::<f64>)).unwrap();
    assert_eq!(text, "true a 2 true ");
    let error = engine.call::<()>("missing", (1,)).unwrap_err();
    assert_eq!(error.to_string(), "TypeError: missing is not a function");
    let error = engine.call::<u8>("join", ()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "TypeError: expected a number, got string"
    );

    let read = engine.scope(|scope| {
        let global = scope.global()?;
        let join = scope.get(global, "join")?;
        let one = scope.to_js(1)?;
        let listed: String = scope.call(join, global, &[one, one])?;
        let built: String = scope.call(join, (), vec![one])?;
        let object = scope.new_object()?;
        let bound: String = scope.call(join, object, (one,))?;
        let date = scope.get(global, "Date")?;
        let made = scope.construct(date, (0,))?;
        let get_time = scope.get(made, "getTime")?;
        let time: f64 = scope.call(get_time, made, ())?;
        Ok((listed, built, bound, time))
    });
    let expected = ("true 1 1".into(), "true 1".into(), "false 1".into(), 0.0);
    assert_eq!(read, Ok(expected));
}

#[test]
fn call_reads_its_result_after_the_jobs_it_left() {
    let source =
        "function array() { const a = [1]; Promise.resolve().then(() => a.push(2)); return a }";
    let mut engine = Engine::new().unwrap();
    engine.run(source).unwrap();
    assert_eq!(engine.call::<Vec<i32>>("array", ()), Ok(vec![1, 2]));
    let mut manual = Engine::builder().auto_jobs(false).build().unwrap();
    manual.run(source).unwrap();
    assert_eq!(manual.call::<Vec<i32>>("array", ()), Ok(vec![1]));
    // A rejection nothing handled fails the call, as it fails a script.
    engine
        .run("function reject() { Promise.reject(new Error('lost')); return 1 }")
        .unwrap();
    let error = engine.call::<u32>("reject", ()).unwrap_err();
    assert_eq!(error.to_string(), "Error: lost");
}

#[test]
fn compiling_without_an_engine_is_bounded() {
    let source = format!("var list = [{}];", "1,".repeat(2048));
    let bounded = Script::compile(Source::new(source.as_str()).max_bytes(1024));
    assert!(
        matches!(bounded, Err(EngineError::OutOfMemory { .. })),
        "{bounded:?}"
    );
    // What the compiler makes of the text counts too, not the text alone.
    let tight = Script::compile(Source::new(source.as_str()).max_bytes(source.len() + 16));
    assert!(
        matches!(tight, Err(EngineError::OutOfMemory { .. })),
        "{tight:?}"
    );
    let script = Script::compile(source.as_str()).unwrap();
    let mut engine = Engine::new().unwrap();
    engine.run(&script).unwrap();
    // An engine bounds what it compiles by its own heap.
    engine
        .run(Source::new("var again = 1;").max_bytes(4))
        .unwrap();
    assert_eq!(engine.eval::<u32>("list.length + again"), Ok(2049));
}

#[test]
fn a_module_compiles_from_a_source_under_its_own_name() {
    let text = format!("export const list = [{}];", "1,".repeat(2048));
    let bounded = Module::compile("list.js", Source::new(text.as_str()).max_bytes(1024));
    assert!(
        matches!(bounded, Err(EngineError::OutOfMemory { .. })),
        "{bounded:?}"
    );
    let tight = Module::compile(
        "list.js",
        Source::new(text.as_str()).max_bytes(text.len() + 16),
    );
    assert!(
        matches!(tight, Err(EngineError::OutOfMemory { .. })),
        "{tight:?}"
    );

    // The argument names the module, whatever the source calls itself.
    let source = Source::new(text.clone()).name("ignored.js").strict(false);
    let module = Module::compile("list.js", source).unwrap();
    assert_eq!(module.name(), "list.js");
    let mut engine = Engine::new().unwrap();
    let length = engine.eval_with(&module, |scope, exports| {
        let list = scope.get(exports, "list")?;
        scope.get::<u32>(list, "length")
    });
    assert_eq!(length, Ok(2048));
    assert!(engine.eval_module("ignored.js", "export {}").is_ok());

    // A module is strict whatever the source says.
    let sloppy = Module::compile("sloppy.js", Source::new("undeclared = 1").strict(false)).unwrap();
    let Err(EngineError::Thrown(exception)) = engine.run(&sloppy) else {
        panic!("an undeclared assignment in a module");
    };
    assert_eq!(exception.name, "ReferenceError");
    assert!(Module::compile("owned.js", String::from("export default 1")).is_ok());
}

#[test]
fn a_source_sets_the_name_and_how_to_parse() {
    let mut engine = Engine::new().unwrap();
    let named = Source::new("\nnull.x").name("named.js");
    let Err(EngineError::Thrown(exception)) = engine.run(&named) else {
        panic!("no throw");
    };
    assert_eq!(
        (exception.frames[0].file.as_str(), exception.frames[0].line),
        ("named.js", 2)
    );
    assert_eq!(engine.eval::<f64>("<!-- a comment\n1"), Ok(1.0));
    let web = Source::new("<!-- a comment\n1").annex_b(false);
    let Err(EngineError::Thrown(exception)) = engine.run(web) else {
        panic!("HTML comment without Annex B");
    };
    assert_eq!(exception.name, "SyntaxError");
    assert!(
        engine
            .run(Source::new("undeclared = 1").strict(true))
            .is_err()
    );
    assert_eq!(engine.run("undeclared = 1"), Ok(()));
}

#[test]
fn a_compiled_script_runs_in_many_engines_at_once() {
    let source = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(20)";
    let script = Script::compile(Source::new(source).name("fib.js")).unwrap();
    assert_eq!(script.name(), "fib.js");
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let script = script.clone();
            std::thread::spawn(move || {
                let mut engine = Engine::new().unwrap();
                let first = engine.eval::<u32>(&script);
                let text = engine.eval_to_string("fib.toString()");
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
    let source = Source::new("\n(function boom() { throw new TypeError('bad'); })()");
    let script = Script::compile(source.name("thrower.js")).unwrap();
    let mut engine = Engine::new().unwrap();
    let error = engine.run(&script).unwrap_err();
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

    let lexical = Script::compile("let once = 1;").unwrap();
    engine.run(&lexical).unwrap();
    let error = engine.run(&lexical).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string().starts_with("SyntaxError")),
        "{error:?}"
    );

    let strict = Script::compile(Source::new("undeclared = 1").strict(true)).unwrap();
    let error = engine.run(&strict).unwrap_err();
    assert!(
        matches!(error, EngineError::Thrown(ref exception)
        if exception.to_string().starts_with("ReferenceError")),
        "{error:?}"
    );
}

#[test]
fn a_compiled_module_imports_through_the_loader() {
    let source = "import { build } from 'host:values'; export const built = build;";
    let module = Module::compile("main.js", source).unwrap();
    let loader = std::sync::Arc::new(HostModules::new());
    let mut builds = Vec::new();
    for _ in 0..2 {
        let mut engine = module_engine(loader.clone());
        let exports: Persistent = engine.eval(&module).unwrap();
        let built = engine.scope(|scope| {
            let exports = scope.load(&exports)?;
            scope.get::<u32>(exports, "built")
        });
        builds.push(built.unwrap());
        let again = engine.run(module.clone());
        assert!(matches!(again, Err(EngineError::Failed(_))), "{again:?}");
        let text =
            engine.eval_to_string("import('main.js').then(ns => globalThis.seen = ns.built); 1");
        assert_eq!(text, Ok("1".into()));
        assert_eq!(engine.eval::<u32>("seen"), Ok(builds[builds.len() - 1]));
    }
    assert_eq!(builds, [1, 2]);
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
                engine.eval_compiled_module_with(
                    &module,
                    |scope, exports| scope.get::<u32>(exports, "built"),
                    crate::api::ReadBy::Host,
                )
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
    let engine_read = crate::api::ReadBy::Engine;
    engine
        .eval_compiled_module_with(&module, |_, _| Ok(()), engine_read)
        .unwrap();
    let again = engine.eval_compiled_module_with(&module, |_, _| Ok(()), engine_read);
    assert!(
        matches!(again, Err(EngineError::Failed(ref why)) if why.ends_with("is already loaded")),
        "{again:?}"
    );
    let source = engine.eval_module("main.js", "export const other = 1;");
    assert!(matches!(source, Err(EngineError::Failed(_))), "{source:?}");
}

#[test]
fn a_compiled_script_cannot_import() {
    let error = Script::compile("import x from 'y'").unwrap_err();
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
    let script = Script::compile(&source).unwrap();
    let mut engine = Engine::builder().heap_limit(512 * 1024).build().unwrap();
    assert!(matches!(
        engine.run(&script),
        Err(EngineError::OutOfMemory { .. })
    ));
    let mut roomy = Engine::new().unwrap();
    roomy.run(&script).unwrap();
}

#[test]
fn a_stop_ends_a_compiled_script() {
    let script = Script::compile("for (;;) {}").unwrap();
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        stop.interrupt();
    });
    assert!(matches!(
        engine.run(&script),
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
    let source = "[Date.now(), new Date().getTime(), Date().length > 0, \
                  Temporal.Now.instant().epochMilliseconds].join()";
    let read = engine.eval_to_string(source).unwrap();
    // The engine read the clock once as it started, for timeOrigin.
    assert_eq!(read, "1000002,1000003,true,1000005");
    // A loop the fast path runs reads the host clock too.
    let source = "(function () { let first = Date.now(), last = first; \
                  for (let i = 0; i < 5000; i++) last = Date.now(); return last - first; })()";
    assert_eq!(engine.eval_to_string(source).unwrap(), "5000");

    engine.set_clock(WallTime(|| UNIX_EPOCH - Duration::from_micros(1500)));
    assert_eq!(engine.eval_to_string("Date.now()").unwrap(), "-2");

    engine.set_clock(SystemClock);
    let now = engine.eval_to_string("Date.now()").unwrap();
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
    let source = "[Math.random(), Math.random()].map(x => x * 2 ** 53).join()";
    assert_eq!(engine.eval_to_string(source).unwrap(), "1,2");
    let source = "(function () { let s = 0; for (let i = 0; i < 1000; i++) s += Math.random() * 2 ** 53; return s; })()";
    assert_eq!(engine.eval_to_string(source).unwrap(), "502500");
}

#[test]
fn a_random_seed_repeats_the_engine_stream() {
    let draw = |seed| {
        let mut engine = Engine::builder().random_seed(seed).build().unwrap();
        let source = "[Math.random(), Math.random(), Math.random()].join()";
        engine.eval_to_string(source).unwrap()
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
        engine.run("try { Date.now(); } catch {}")
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"clock bug"));
    engine.set_clock(SystemClock);
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.run("try { Math.random(); } catch {}")
    }));
    assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"random bug"));
    assert_eq!(
        engine.eval_to_string("typeof Date.now()").unwrap(),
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
    let read = std::thread::spawn(move || engine.eval_to_string("Date.now()").unwrap());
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
    let text = engine.eval_to_string(source);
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

/// A script that doubles a string until the engine refuses catches the
/// RangeError for its length and goes on, as with any engine's length
/// limit. Under the default heap cap the limit is what the cap could hold
/// flat.
#[test]
fn doubling_a_string_ends_in_a_range_error_the_script_catches() {
    let mut engine = Engine::new().unwrap();
    let text = engine
        .eval_to_string(
            r"function grow(s) {
                  try {
                      for (;;) s += s;
                  } catch (e) {
                      return [e instanceof RangeError, e.message, s.length].join();
                  }
              }
              [grow('x'), grow('\u0100'), grow('ab'.repeat(40000))].join(' ')",
        )
        .unwrap();
    assert_eq!(
        text,
        "true,invalid string length,67108864 true,invalid string length,33554432 \
         true,invalid string length,40960000"
    );
    assert_eq!(engine.out_of_memory_count(), 0);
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
            .eval_to_string(script)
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
        run("try { new ArrayBuffer(1e9); } catch (e) { throw e; }"),
        (Err(EngineError::OutOfMemory { .. }), 1)
    ));
    // A string longer than the cap could hold is past the length limit.
    assert_eq!(
        run("try { 'x'.repeat(1e9); } catch (e) { String(e) }"),
        (Ok("RangeError: invalid string length".into()), 0)
    );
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
            .eval_to_string("[performance.timeOrigin, performance.now()].join()")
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
    engine
        .run(
            "globalThis.cells = new Int32Array(new SharedArrayBuffer(8)); \
             globalThis.results = []; \
             Atomics.waitAsync(cells, 0, 0, 50).value.then((r) => results.push('a ' + r)); \
             Atomics.waitAsync(cells, 1, 0, 50).value.then((r) => results.push('b ' + r));",
        )
        .unwrap();
    engine.run_jobs().unwrap();
    assert!(engine.has_pending_async_waits());
    clock.advance(49);
    engine.run_jobs().unwrap();
    assert_eq!(engine.eval_to_string("results.join()"), Ok(String::new()));
    clock.advance(1);
    // Past its deadline, a wait still wakes for a notify that comes before
    // the engine runs its jobs, as before its timeout job would run.
    assert_eq!(
        engine.eval_to_string("Atomics.notify(cells, 1)"),
        Ok("1".into())
    );
    engine.run_jobs().unwrap();
    assert!(!engine.has_pending_async_waits());
    assert_eq!(
        engine.eval_to_string("results.sort().join()"),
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
    let waited = engine.eval_to_string(
        "const cells = new Int32Array(new SharedArrayBuffer(4)); \
         const start = performance.now(); \
         [Atomics.wait(cells, 0, 0, 20), performance.now() - start >= 20].join()",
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
    let waited = engine.run("Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1)");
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
    assert_eq!(engine.eval_to_string("performance.now()"), Ok("30".into()));
    engine.set_clock(FixedClock::new(std::time::UNIX_EPOCH));
    assert_eq!(
        engine.eval_to_string("[Date.now(), performance.now()].join()"),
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
    engine.set_deadline(Duration::from_millis(50));
    assert!(matches!(
        engine.run("try { for (;;) {} } finally { globalThis.ran = true; }"),
        Err(EngineError::DeadlineExceeded { .. })
    ));
    // The deadline stands, for scripts and for jobs.
    assert!(matches!(
        engine.run("1"),
        Err(EngineError::DeadlineExceeded { .. })
    ));
    assert!(matches!(
        engine.run_jobs(),
        Err(EngineError::DeadlineExceeded { .. })
    ));
    engine.clear_deadline();
    assert_eq!(engine.eval_to_string("typeof ran"), Ok("undefined".into()));
    // A new deadline counts from when it's set.
    engine.set_deadline(Duration::from_secs(3600));
    assert_eq!(engine.eval_to_string("6 * 7"), Ok("42".into()));
    engine.set_deadline(Duration::ZERO);
    assert!(matches!(
        engine.run("1"),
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
    let looped = engine.run("for (;;) {}");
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
    let looped = engine.run("for (;;) {}");
    watchdog.join().unwrap();
    assert!(matches!(looped, Err(EngineError::Interrupted { .. })));
}

/// By default the heap cap ends the call. No `catch` or `finally` runs, the
/// count still moves, and the engine stays usable.
#[test]
fn the_heap_cap_ends_the_call_unless_out_of_memory_is_catchable() {
    let mut engine = Engine::builder().heap_limit(1 << 20).build().unwrap();
    let fill = "globalThis.ran = []; \
        try { const a = []; for (;;) a.push({}); } \
        catch { ran.push('catch'); } finally { ran.push('finally'); }";
    for script in [fill, "try { new ArrayBuffer(1e9); } catch { 'caught' }"] {
        let before = engine.out_of_memory_count();
        assert!(matches!(
            engine.run(script),
            Err(EngineError::OutOfMemory { .. })
        ));
        assert_eq!(engine.out_of_memory_count(), before + 1);
    }
    assert_eq!(engine.eval_to_string("ran.join()"), Ok(String::new()));
    // A promise job that runs out ends the call that ran it, which is the
    // call that queued it.
    let queued = engine.run("Promise.resolve().then(() => new ArrayBuffer(1e9));");
    assert!(matches!(queued, Err(EngineError::OutOfMemory { .. })));
    // A host scope sees the stop as an error it can't catch, and the call
    // reports the cap.
    let scoped = engine.scope(|scope| {
        let error = scope.new_array_buffer(&vec![0; 4 << 20]).unwrap_err();
        assert!(!error.is_thrown());
        Err::<(), _>(error)
    });
    assert!(matches!(scoped, Err(EngineError::OutOfMemory { .. })));
    assert_eq!(engine.eval_to_string("6 * 7"), Ok("42".into()));
}

#[test]
fn the_random_source_can_change_during_the_engine_s_life() {
    let mut engine = Engine::new().unwrap();
    let draw = |engine: &mut Engine| {
        engine
            .eval_to_string("[Math.random(), Math.random()].join()")
            .unwrap()
    };
    engine.set_random_seed(7);
    let seeded = draw(&mut engine);
    engine.set_random(|| 1 << 11);
    let source = "[Math.random(), Math.random()].map(x => x * 2 ** 53).join()";
    assert_eq!(engine.eval_to_string(source), Ok("1,1".into()));
    engine.set_random_seed(7);
    assert_eq!(draw(&mut engine), seeded);
    // A generator that panicked can be replaced.
    engine.set_random(|| panic!("random bug"));
    let run =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.run("Math.random()")));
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    /// Stands still until the script says it's running, and then moves a
    /// millisecond at each reading, so the deadline can only pass in the
    /// script, however often the engine polls before.
    struct Gated {
        now: u64,
        running: Arc<AtomicBool>,
    }
    impl Clock for Gated {
        fn system_time(&mut self) -> std::time::SystemTime {
            std::time::UNIX_EPOCH
        }
        fn monotonic(&mut self) -> std::time::Duration {
            if self.running.load(Relaxed) {
                self.now += 1;
            }
            std::time::Duration::from_millis(self.now)
        }
    }
    let running = Arc::new(AtomicBool::new(false));
    let mut engine = Engine::builder()
        .clock(Gated {
            now: 0,
            running: running.clone(),
        })
        .build()
        .unwrap();
    engine
        .define_function("running", move || running.store(true, Relaxed))
        .unwrap();
    engine.set_deadline(Duration::from_millis(20));
    let error = engine
        .run("function spin() { running(); for (;;) {} } spin();")
        .unwrap_err();
    assert!(
        matches!(error, EngineError::DeadlineExceeded { .. }),
        "{error:?}"
    );
    assert_eq!(function(&error).as_deref(), Some("spin"));

    // The stop is asked for once the script says it's running.
    let mut engine = Engine::new().unwrap();
    let stop = engine.interrupt_handle();
    let (started, running) = std::sync::mpsc::channel();
    engine
        .define_function("running", move || started.send(()).unwrap())
        .unwrap();
    let watchdog = std::thread::spawn(move || {
        running.recv().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        stop.interrupt();
    });
    let error = engine
        .run("function busy() { running(); for (;;) {} } busy();")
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
        .run("function grow() { const a = []; for (;;) a.push({}); } grow();")
        .unwrap_err();
    assert!(
        matches!(error, EngineError::OutOfMemory { .. }),
        "{error:?}"
    );
    assert_eq!(function(&error).as_deref(), Some("grow"));
    let big = format!("'{}'", "x".repeat(2 << 20));
    assert_eq!(
        engine.run(&big),
        Err(EngineError::OutOfMemory { frames: Vec::new() })
    );
}
