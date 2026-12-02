//! Sandbolt is an embeddable JavaScript engine written in Rust with no unsafe
//! code or external dependencies. Intl is on by default.
//!
//! Use [`EngineLimits`] to cap the heap and stack of a [`JsEngine`]. Its heap
//! ledger charges owned capacity before allocation. Use a [`Scope`] to create
//! values and install Rust functions and objects. Scripts have no filesystem,
//! network or OS globals by default.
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
//! A stop cannot be caught in JavaScript. Call [`JsEngine::run_jobs`] when you
//! are ready to run pending jobs. An engine can move between threads between
//! calls, but cannot be used by two threads at once. Share its
//! [`InterruptHandle`] to stop a script from another thread.
//!
//! # Values and scopes
//!
//! A [`Handle`] is a rooted JavaScript value. To return a value to Rust, read
//! it in the scope or keep it in a [`Persistent`] until you need it again.
//! [`Scope::to_js`] and [`Scope::from_js`] convert Rust values through
//! [`IntoJs`] and [`FromJs`], which hosts can implement for their own types.
//! Reading is strict, so a number never reads as a string or the reverse.
//! Property methods such as [`Scope::get`], [`Scope::set`] and
//! [`Scope::define_property`] take a string, an index or a handle as the key:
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
//! # The host API
//!
//! | To | Use |
//! |---|---|
//! | Convert between Rust and JavaScript values | [`Scope::to_js`], [`Scope::from_js`], [`Scope::arg`], and [`IntoJs`] and [`FromJs`] for your own types |
//! | Read, write, define, delete and list properties | [`Scope::get`], [`Scope::set`], [`Scope::define_property`], [`Scope::delete`], [`Scope::own_keys`], [`Scope::keys`] |
//! | Pass arrays and binary data | `Vec<T>`, [`Scope::array_buffer_bytes`], [`Scope::view_bytes`], [`Scope::new_typed_array_from`] |
//! | Return work done elsewhere as a promise | [`Scope::new_promise`] and a [`PromiseResolver`] that any thread can settle |
//! | Await a script's promise in Rust | [`JsEngine::await_promise`], a future for any executor |
//! | Offer modules made from Rust values | [`ResolvedModule::Synthetic`] with a [`SyntheticModule`], and [`ModuleLoader::import_meta`] |
//! | Compile once and run in many engines | [`CompiledScript`] and [`JsEngine::execute`] |
//! | Make runs repeat | [`JsEngine::set_clock`], [`JsEngine::set_random_source`], [`JsEngine::set_time_zone`] |
//!
//! This host function returns a promise that a worker thread settles, and the
//! host awaits the script's result:
//!
//! ```
//! use std::future::Future;
//! use std::sync::Arc;
//! use std::task::{Context, Poll, Wake, Waker};
//!
//! use sandbolt::{EngineLimits, EvalOptions, JsEngine};
//!
//! let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
//! engine.scope(|scope| {
//!     let lookup = scope.new_function("lookup", 1, |scope, call| {
//!         let key: String = scope.arg(call.args, 0)?;
//!         let (promise, resolver) = scope.new_promise()?;
//!         std::thread::spawn(move || resolver.resolve(vec![key.len() as u32, 7]));
//!         Ok(promise)
//!     })?;
//!     scope.define_global("lookup", lookup)
//! }).unwrap();
//!
//! let source = "(async () => (await lookup('abc')).reduce((a, b) => a + b))()";
//! let result = engine.eval_with(source, EvalOptions::default(), |scope, p| scope.persist(p)).unwrap();
//! let future = engine.await_promise(result, |scope, sum| scope.from_js::<u32>(sum));
//!
//! // Any executor drives the future. This one parks the thread between polls.
//! struct Unpark(std::thread::Thread);
//! impl Wake for Unpark {
//!     fn wake(self: Arc<Self>) {
//!         self.0.unpark();
//!     }
//! }
//! let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
//! let mut future = std::pin::pin!(future);
//! let sum = loop {
//!     match future.as_mut().poll(&mut Context::from_waker(&waker)) {
//!         Poll::Ready(sum) => break sum,
//!         Poll::Pending => std::thread::park(),
//!     }
//! };
//! assert_eq!(sum, Ok(10));
//! ```
//!
//! # Intl features
//!
//! `intl` is on by default and includes every service below. Each service also
//! includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat` and
//! `Intl.supportedValuesOf`. Use `JsEngine::set_locale` to set the default locale.
//!
//! | Feature | Service | All locales (MiB) | Example subset (MiB) |
//! |---|---|---:|---:|
//! | None | ISO-only Temporal and locale methods without Intl | 4.54 | 4.54 |
//! | `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, and Number and BigInt locale methods | 8.37 | 5.73 |
//! | `intl-datetime` | DateTimeFormat and locale methods on Date and Temporal date and time types | 9.24 | 5.86 |
//! | `intl-collator` | Collator and locale-aware `localeCompare` | 6.35 | 5.95 |
//! | `intl-displaynames` | DisplayNames | 8.02 | 5.45 |
//! | `intl-segmenter` | Segmenter and locale-aware case conversion | 8.27 | 8.11 |
//! | `intl-calendars` | Non-ISO calendars in Temporal | 5.49 | 5.37 |
//! | `intl` | All six services | 17.60 | 9.79 |
//!
//! Sizes are for the `sandbolt-runtime` release `bench` example on Linux x86-64
//! with Rust 1.97.1 and `strip --strip-all`. Each build uses `internal`, turns off
//! default features and adds only the listed Intl feature, if any. The
//! [example locale subset](https://github.com/mesa-hills-research/sandbolt/blob/main/crates/sandbolt-intl/README.md#locale-subsets)
//! exposes `en-US`, `fr-CA`, `gl` and `zh-TW`. Sizes aren't additive because
//! services share data.
//!
//! For a small sandbox engine, use `cargo add sandbolt --no-default-features`.
//! Add `--features intl-collator`, for example, to enable just collation and the
//! shared services. Omitted constructors are absent, and locale methods use
//! their non-Intl behavior when their service isn't built. DateTimeFormat uses
//! digits and calendars even without `intl-number` or `intl-calendars`.
//!
//! # License
//!
//! Sandbolt is MIT-licensed. It began as a Rust port of QuickJS-ng v0.17.0.
//! The parts derived from QuickJS-ng retain its MIT notice.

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
