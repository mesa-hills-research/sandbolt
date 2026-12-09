//! Rust types crossing into JavaScript and back through the public conversions
//! and property methods.

#![deny(unsafe_code)]

use std::sync::{Arc, Mutex};

use sandbolt::{
    EngineError, EngineLimits, EvalOptions, FromJs, Handle, HostData, IntoJs, IntoKey, JsEngine,
    JsResult, PropertyDescriptor, Scope, ValueType,
};

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    name: String,
    retries: u8,
    label: Option<String>,
}

impl<'s> FromJs<'s> for Settings {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        if scope.type_of(value) != ValueType::Object {
            return Err(scope.throw_type_error("settings must be an object"));
        }
        Ok(Self {
            name: field(scope, value, "name")?,
            retries: field(scope, value, "retries")?,
            label: field(scope, value, "label")?,
        })
    }
}

impl<'s> IntoJs<'s> for &Settings {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        let object = scope.new_object()?;
        scope.set(object, "name", &self.name)?;
        scope.set(object, "retries", self.retries)?;
        scope.set(object, "label", self.label.as_deref())?;
        Ok(object)
    }
}

/// A host's own helper, generic over the key like the methods it wraps.
fn field<'s, T: FromJs<'s>>(
    scope: &mut Scope<'s>,
    object: Handle<'s>,
    key: impl IntoKey<'s>,
) -> JsResult<T> {
    scope.get(object, key)
}

struct Saved(Arc<Mutex<Vec<Settings>>>);
impl HostData for Saved {}

#[test]
fn a_rust_struct_round_trips_through_javascript() {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_state(Saved(saved.clone()));
    let initial = Settings {
        name: "nightly".into(),
        retries: 2,
        label: None,
    };
    engine
        .scope(|scope| {
            let settings = scope.to_js(&initial)?;
            scope.define_global("settings", settings)?;
            let save = scope.new_function("save", 1, |scope, call| {
                let settings: Settings = scope.arg(call.args, 0)?;
                let saved = scope.state::<Saved>().expect("state").0.clone();
                saved.lock().unwrap().push(settings);
                scope.undefined()
            })?;
            scope.define_global("save", save)
        })
        .unwrap();

    let script = "settings.retries += 1; settings.label = 'fast'; save(settings);";
    engine.eval(script, EvalOptions::default()).unwrap();
    let expected = Settings {
        retries: 3,
        label: Some("fast".into()),
        ..initial
    };
    assert_eq!(saved.lock().unwrap().as_slice(), [expected]);

    let error = engine
        .eval("save({ name: 'x', retries: 300 })", EvalOptions::default())
        .unwrap_err();
    let EngineError::Thrown(exception) = error else {
        panic!("{error:?}")
    };
    let message = exception.to_string();
    assert_eq!(message, "RangeError: expected an integer from 0 to 255");
}

#[test]
fn properties_can_be_listed_and_redefined() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let keys = engine.eval_with(
        "({ visible: 1, also: 2 })",
        EvalOptions::default(),
        |scope, object| {
            let hidden = PropertyDescriptor::new().with_enumerable(false);
            scope.define_property(object, "also", hidden)?;
            let mut names = Vec::new();
            for key in scope.keys(object)? {
                names.push(scope.from_js::<String>(key)?);
            }
            assert_eq!(scope.own_keys(object)?.len(), 2);
            Ok(names)
        },
    );
    assert_eq!(keys, Ok(vec!["visible".to_string()]));
}

#[test]
fn host_functions_work_on_buffers_in_place_and_return_vecs() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .scope(|scope| {
            let invert = scope.new_function("invert", 1, |scope, call| {
                let pixels = call
                    .args
                    .get(0)
                    .ok_or_else(|| scope.throw_type_error("expected pixels"))?;
                for byte in scope.view_bytes_mut(pixels)? {
                    *byte = !*byte;
                }
                scope.undefined()
            })?;
            scope.define_global("invert", invert)?;
            let histogram = scope.new_function("histogram", 1, |scope, call| {
                let samples: Vec<f64> = scope.arg(call.args, 0)?;
                let mut buckets = vec![0_u32; 4];
                for sample in samples {
                    buckets[(sample.clamp(0.0, 0.999) * 4.0) as usize] += 1;
                }
                scope.to_js(buckets)
            })?;
            scope.define_global("histogram", histogram)
        })
        .unwrap();
    let options = EvalOptions::default;
    let script = "const p = new Uint8Array([0, 15, 255]); invert(p.subarray(1)); p.join()";
    assert_eq!(engine.eval_to_string(script, options()).unwrap(), "0,240,0");
    let script = "histogram([0.1, 0.2, 0.6, 0.9, 1.5]).join()";
    assert_eq!(engine.eval_to_string(script, options()).unwrap(), "2,0,1,2");
}
