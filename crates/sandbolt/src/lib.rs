//! Sandbolt is a pure-Rust port of QuickJS-ng v0.17.0, a small embeddable
//! JavaScript engine with no external dependencies or unsafe code.
//!
//! Start a [`JsEngine`] with [`EngineLimits`] to cap its heap and stack. Use a
//! [`Scope`] to create values or install Rust functions and objects. No filesystem,
//! network, or OS globals are installed by default.
//!
//! ```
//! use sandbolt::{EngineError, EngineLimits, EvalOptions, HostData, JsEngine};
//!
//! struct Counter(i32);
//! impl HostData for Counter {}
//!
//! fn main() -> Result<(), EngineError> {
//!     let mut engine = JsEngine::new(EngineLimits {
//!         heap_bytes: 4 * 1024 * 1024,
//!         stack_bytes: 256 * 1024,
//!     })?;
//!
//!     engine.scope(|scope| {
//!         let twice = scope.new_function("twice", 1, |scope, call| {
//!             let value = call.args.get(0).and_then(|v| scope.as_f64(v));
//!             let value = value.ok_or_else(|| scope.throw_type_error("expected a number"))?;
//!             scope.number(2.0 * value)
//!         })?;
//!         scope.define_global("twice", twice)?;
//!
//!         let counter = scope.new_host_object(None, Counter(0))?;
//!         let increment = scope.new_function("increment", 0, |scope, call| {
//!             let counter = scope.host_data_mut::<Counter>(call.this)?;
//!             counter.0 += 1;
//!             let count = counter.0;
//!             scope.number(f64::from(count))
//!         })?;
//!         scope.define_method(counter, "increment", increment)?;
//!         scope.define_global("counter", counter)
//!     })?;
//!
//!     let options = EvalOptions::default().with_filename("example.js");
//!     assert_eq!(engine.eval_to_string("twice(counter.increment())", options)?, "2");
//!
//!     let stop = engine.interrupt_handle();
//!     let watchdog = std::thread::spawn(move || {
//!         std::thread::sleep(std::time::Duration::from_millis(20));
//!         stop.interrupt();
//!     });
//!     let result = engine.eval("for (;;) {}", EvalOptions::default());
//!     watchdog.join().unwrap();
//!     assert_eq!(result, Err(EngineError::Interrupted));
//!     engine.clear_interrupt();
//!     Ok(())
//! }
//! ```
//!
//! A stop cannot be caught in JavaScript. Evaluation and job draining are
//! separate: call [`JsEngine::run_jobs`] when you are ready to run pending jobs.
//! An engine can move between threads between calls, but cannot be used by two
//! threads at once. Its [`InterruptHandle`] can be shared across threads.
//!
//! # Values and scopes
//!
//! A [`Handle`] is a rooted JavaScript value. To return a value to Rust, read
//! it in the scope or keep it in a [`Persistent`] until you need it again.
//! [`Scope::to_js`] and [`Scope::from_js`] convert Rust values through
//! [`IntoJs`] and [`FromJs`], which hosts can implement for their own types.
//! Reading is strict, so a number never reads as a string or the reverse.
//! [`Scope::get`], [`Scope::set`], [`Scope::define_property`] and the other
//! property methods take a string, an index or a handle as the key:
//!
//! ```
//! use sandbolt::{EngineLimits, EvalOptions, JsEngine};
//!
//! let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
//! let total = engine.eval_with("({ prices: [3, 4.5] })", EvalOptions::default(), |scope, cart| {
//!     let prices = scope.get(cart, "prices")?;
//!     let count: u32 = scope.get(prices, "length")?;
//!     let mut total = 0.0;
//!     for i in 0..count {
//!         total += scope.get::<f64>(prices, i)?;
//!     }
//!     scope.set(cart, "total", total)?;
//!     Ok(total)
//! });
//! assert_eq!(total, Ok(7.5));
//! ```
//!
//! A `Vec` converts to and from an array. [`Scope::array_buffer_bytes`] and
//! [`Scope::view_bytes`] borrow the bytes of an `ArrayBuffer` or a typed
//! array without copying them, for as long as no JavaScript runs.
//!
//! [`Scope::new_promise`] gives a promise and a [`PromiseResolver`] that any
//! thread can settle, which is how a host function returns the result of
//! work done elsewhere. [`JsEngine::await_promise`] awaits a promise as a
//! Rust future on any executor.
//!
//! A [`ModuleLoader`] returns source text, data, or a [`SyntheticModule`]
//! whose exports the host makes from Rust values, and can add properties to
//! `import.meta`.
//!
//! A [`CompiledScript`] is compiled once and run by many engines, which
//! saves parsing the same source in each.
//!
//! [`JsEngine::set_clock`] and [`JsEngine::set_random_source`] replace the
//! system clock and the random stream, beside the time zone and locale.
//!
//! A handle cannot escape its scope:
//!
//! ```compile_fail
//! use sandbolt::{EngineLimits, JsEngine};
//! let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
//! let _escaped = engine.scope(|scope| scope.undefined());
//! ```
//!
//! A handle from one engine cannot be used with another:
//!
//! ```compile_fail
//! use sandbolt::{EngineLimits, JsEngine};
//! let mut a = JsEngine::new(EngineLimits::default()).unwrap();
//! let mut b = JsEngine::new(EngineLimits::default()).unwrap();
//! a.scope(|a| {
//!     let value = a.number(1.0)?;
//!     b.scope(|b| Ok(b.as_f64(value))).unwrap();
//!     Ok(())
//! }).unwrap();
//! ```
//!
//! To use a handle in an inner scope, explicitly import it into
//! [`Scope::with_scope`] or [`Scope::with_scope_escape`]:
//!
//! ```compile_fail
//! use sandbolt::{EngineLimits, JsEngine};
//! let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
//! engine.scope(|outer| {
//!     let value = outer.number(1.0)?;
//!     outer.with_scope([], |inner, []| Ok(inner.as_f64(value)))
//! }).unwrap();
//! ```
//!
//! Keep edges to JavaScript values in host data as [`Stored`], not as
//! persistent roots, and mark them during [`HostData::trace`]. End a borrow
//! of host data before calling into JavaScript:
//!
//! ```compile_fail
//! use sandbolt::{EngineLimits, HostData, JsEngine};
//! struct Counter(i32);
//! impl HostData for Counter {}
//! let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
//! engine.scope(|scope| {
//!     let object = scope.new_host_object(None, Counter(0))?;
//!     let function = scope.new_function("f", 0, |scope, _| scope.undefined())?;
//!     let counter = scope.host_data_mut::<Counter>(object)?;
//!     scope.call(function, object, &[])?;
//!     counter.0 += 1;
//!     Ok(())
//! }).unwrap();
//! ```
//!
//! The facade does not export the runtime's raw value representation:
//!
//! ```compile_fail
//! use sandbolt::Value;
//! ```
//!
//! Diagnostic features on dependencies do not add facade modules:
//!
//! ```compile_fail
//! use sandbolt::internal;
//! ```
//!
//! # Intl features
//!
//! `intl` is on by default and includes every service below. Each service also
//! includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat` and
//! `Intl.supportedValuesOf`. Use `JsEngine::set_locale` to set the default locale.
//!
//! | Feature | Service | Stripped size (MiB) |
//! |---|---|---:|
//! | None | ISO-only Temporal and locale methods without Intl | 4.44 |
//! | `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, and Number and BigInt locale methods | 8.30 |
//! | `intl-datetime` | DateTimeFormat and locale methods on Date and Temporal date and time types | 8.08 |
//! | `intl-collator` | Collator and locale-aware `localeCompare` | 7.11 |
//! | `intl-displaynames` | DisplayNames | 7.96 |
//! | `intl-segmenter` | Segmenter and locale-aware case conversion | 5.45 |
//! | `intl-calendars` | Non-ISO calendars in Temporal | 5.41 |
//! | `intl` | All six services | 15.38 |
//!
//! Sizes are for the release `sandbolt-runtime` `bench` example on Linux x86-64
//! with Rust 1.97.1 and `CARGO_PROFILE_RELEASE_STRIP=symbols`. Each `intl-*` row
//! shows that feature on its own. Sizes aren't additive because services share data.
//!
//! For a small sandbox engine, use `cargo add sandbolt --no-default-features`.
//! Add `--features intl-collator`, for example, to enable just collation and the
//! shared services. Omitted constructors are absent, and locale methods use
//! their non-Intl behavior when their service isn't built. DateTimeFormat uses
//! digits and calendars even without `intl-number` or `intl-calendars`.

#![deny(unsafe_code)]

#[cfg(feature = "_intl")]
#[doc(inline)]
pub use sandbolt_runtime::embed::LocaleError;
#[doc(inline)]
pub use sandbolt_runtime::embed::{
    Args, Clock, CompiledScript, EngineError, EngineLimits, EvalOptions, Frame, FromJs, Handle,
    HeapCharge, HeapChargeError, HostCall, HostCallback, HostData, InterruptHandle,
    InterruptHandler, IntoJs, IntoKey, JsEngine, JsError, JsResult, ModuleExports, ModuleLoader,
    ModuleRequest, Persistent, PrintCallback, PromiseFuture, PromiseResolver, PromiseState,
    PropertyDescriptor, RandomSource, ResolvedModule, Scope, Stored, SyntheticModule,
    TimeZoneError, Tracer, TypedArrayElement, TypedArrayKind, ValueType,
};
