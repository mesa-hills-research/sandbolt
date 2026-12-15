//! Sandbolt is an embeddable JavaScript engine written in Rust with no unsafe
//! code or external dependencies. Intl is on by default.
//!
//! Use [`Engine::builder`] to cap the heap and stack of an [`Engine`]. Its
//! heap ledger charges owned capacity before allocation. Use a [`Scope`] to create
//! values and install Rust functions and objects. Scripts have no filesystem,
//! network, or OS globals by default.
//!
//! ```
//! use sandbolt::{ClassBuilder, Engine, EngineError, HostData, Source};
//!
//! struct Counter(i32);
//! impl HostData for Counter {
//!     fn class(class: &mut ClassBuilder<Self>) {
//!         class.method("increment", |this: &mut Counter| {
//!             this.0 += 1;
//!             this.0
//!         });
//!     }
//! }
//!
//! fn main() -> Result<(), EngineError> {
//!     let mut engine = Engine::builder()
//!         .heap_limit(4 * 1024 * 1024)
//!         .stack_limit(256 * 1024)
//!         .build()?;
//!
//!     engine.define_function("twice", |n: f64| 2.0 * n)?;
//!     engine.scope(|scope| {
//!         let counter = scope.new_host_object(Counter(0))?;
//!         scope.define_global("counter", counter)
//!     })?;
//!
//!     let source = Source::new("twice(counter.increment())").name("example.js");
//!     assert_eq!(engine.eval::<f64>(source)?, 2.0);
//!
//!     let stop = engine.interrupt_handle();
//!     let watchdog = std::thread::spawn(move || {
//!         std::thread::sleep(std::time::Duration::from_millis(20));
//!         stop.interrupt();
//!     });
//!     let result = engine.run("for (;;) {}");
//!     watchdog.join().unwrap();
//!     assert!(matches!(result, Err(EngineError::Interrupted { .. })));
//!     engine.clear_interrupt();
//!     Ok(())
//! }
//! ```
//!
//! JavaScript can't catch a stop. Share the engine's [`InterruptHandle`] to
//! stop a script from another thread. You can move the engine to a
//! different thread between calls, but only one thread can use it at a
//! time.
//!
//! At the end of each call the engine runs the jobs queued by that call,
//! including promise reactions. An unhandled promise rejection becomes the
//! call's error. Use [`Engine::run_jobs`] to deliver work that finished
//! between calls.
//!
//! # Values and scopes
//!
//! A [`Handle`] is a rooted JavaScript value. To return a value to Rust, read
//! it in the scope or keep it in a [`Persistent`] until you need it again.
//!
//! [`Scope::to_js`] and [`Scope::from_js`] convert values through
//! [`IntoJs`] and [`FromJs`]. You can implement these traits for your own
//! types. Reading values is strict, so a number can't be read as a string
//! or vice versa.
//!
//! Property methods such as [`Scope::get`], [`Scope::set`], and
//! [`Scope::define_property`] take a string, an index, or a handle as the
//! key:
//!
//! ```
//! use sandbolt::{Engine};
//!
//! let mut engine = Engine::new().unwrap();
//! let total = engine.eval_with("({ prices: [3, 4.5] })", |scope, cart| {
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
//! use sandbolt::{Engine};
//! let mut engine = Engine::new().unwrap();
//! let _escaped = engine.scope(|scope| scope.undefined());
//! ```
//!
//! A handle from one engine cannot be used with another:
//!
//! ```compile_fail
//! use sandbolt::{Engine};
//! let mut a = Engine::new().unwrap();
//! let mut b = Engine::new().unwrap();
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
//! use sandbolt::{Engine};
//! let mut engine = Engine::new().unwrap();
//! engine.scope(|outer| {
//!     let value = outer.number(1.0)?;
//!     outer.with_scope([], |inner, []| Ok(inner.as_f64(value)))
//! }).unwrap();
//! ```
//!
//! Use [`Stored`] rather than persistent roots for references to JavaScript
//! values in host data. Mark these references during [`HostData::trace`].
//! End any borrow of host data before calling into JavaScript:
//!
//! ```compile_fail
//! use sandbolt::{Engine, HostData};
//! struct Counter(i32);
//! impl HostData for Counter {}
//! let mut engine = Engine::new().unwrap();
//! engine.scope(|scope| {
//!     let object = scope.new_host_object(Counter(0))?;
//!     let function = scope.new_raw_function("f", 0, |scope, _| scope.undefined())?;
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
//! | Expose a Rust function to scripts | [`Engine::define_function`], [`Scope::new_function`], or [`Scope::new_raw_function`] for handles and `this` |
//! | Expose a Rust type with methods | [`HostData::class`] with a [`ClassBuilder`], [`Scope::new_host_object`], [`Scope::class`] |
//! | Handle a script's throw in Rust | [`Scope::catch`], [`Scope::throw_error`] |
//! | Call a script's function from Rust | [`Engine::call`], [`Scope::call`], and [`IntoArgs`] |
//! | Read, write, define, delete, and list properties | [`Scope::get`], [`Scope::set`], [`Scope::define_property`], [`Scope::delete`], [`Scope::own_keys`], [`Scope::keys`] |
//! | Pass arrays and binary data | `Vec<T>`, [`Scope::array_buffer_bytes`], [`Scope::view_bytes`], [`Scope::new_typed_array_from`] |
//! | Return work done elsewhere as a promise | [`Scope::new_promise`] and a [`PromiseResolver`] that any thread can settle |
//! | Await a script's promise in Rust | [`Engine::await_promise`], then `wait()` or `.await` on the [`PromiseFuture`] |
//! | Run a module and read its exports | [`Engine::eval_module`], [`Engine::eval_module_with`] |
//! | Supply imported modules, from source or from Rust values | [`EngineBuilder::module_loader`] with a [`ModuleLoader`] returning a [`ModuleSource`] |
//! | Compile once and run in many engines | [`Script::compile`] or [`Module::compile`], then [`Engine::run`] or [`Engine::eval`] |
//! | Make runs repeat | [`EngineBuilder::clock`], [`EngineBuilder::random_seed`], [`EngineBuilder::time_zone`] |
//! | Show what scripts log | [`EngineBuilder::console`] and [`ConsoleLevel`] |
//!
//! This host function returns a promise. A worker thread settles it, and
//! the host waits for the script's result:
//!
//! ```
//! use sandbolt::Engine;
//!
//! let mut engine = Engine::new().unwrap();
//! engine.scope(|scope| {
//!     let lookup = scope.new_raw_function("lookup", 1, |scope, call| {
//!         let key: String = scope.arg(call.args, 0)?;
//!         let (promise, resolver) = scope.new_promise()?;
//!         std::thread::spawn(move || resolver.resolve(vec![key.len() as u32, 7]));
//!         Ok(promise)
//!     })?;
//!     scope.define_global("lookup", lookup)
//! }).unwrap();
//!
//! let source = "(async () => (await lookup('abc')).reduce((a, b) => a + b))()";
//! let result = engine.eval_with(source, |scope, p| scope.persist(p)).unwrap();
//! let sum: u32 = engine.await_promise(result).wait().unwrap();
//! assert_eq!(sum, 10);
//! ```
//!
//! # Intl features
//!
//! `intl` is on by default and includes every service below. Each service also
//! includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat`, and
//! `Intl.supportedValuesOf`. Use `Engine::set_locale` to set the default locale.
//!
//! | Feature | Service | All locales (MiB) | Example subset (MiB) |
//! |---|---|---:|---:|
//! | None | ISO-only Temporal and locale methods without Intl | 4.88 | 4.88 |
//! | `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, and locale methods for Number and BigInt | 8.76 | 6.12 |
//! | `intl-datetime` | DateTimeFormat and locale methods on Date and Temporal date and time types | 9.62 | 6.24 |
//! | `intl-collator` | Collator and locale-aware `localeCompare` | 6.71 | 6.31 |
//! | `intl-displaynames` | DisplayNames | 8.37 | 5.81 |
//! | `intl-segmenter` | Segmenter and locale-aware case conversion | 8.57 | 8.41 |
//! | `intl-calendars` | Non-ISO calendars in Temporal | 5.85 | 5.73 |
//! | `intl` | All six services | 18.01 | 10.20 |
//!
//! The sizes are for release builds of the `bench` example in
//! `sandbolt-runtime` on Linux x86-64. The builds used Rust 1.97.1 with the
//! default linker and `strip --strip-all`. Each build disables default
//! features and enables `internal` plus the listed Intl feature, if any.
//! The
//! [example locale subset](https://github.com/mesa-hills-research/sandbolt/blob/main/crates/sandbolt-intl/README.md#locale-subsets)
//! exposes `en-US`, `fr-CA`, `gl`, and `zh-TW`. Sizes aren't additive because
//! services share data.
//!
//! For a smaller sandbox engine, use `cargo add sandbolt
//! --no-default-features`. For example, add `--features intl-collator` to
//! enable only collation and the shared services. When you omit a service,
//! its constructors are absent and its locale methods use their non-Intl
//! behavior. DateTimeFormat uses digits and calendars even without
//! `intl-number` or `intl-calendars`.
//!
//! # License
//!
//! Sandbolt is MIT-licensed. It began as a Rust port of QuickJS-ng v0.17.0.
//! The parts derived from QuickJS-ng retain its MIT notice.

#![deny(unsafe_code)]

#[cfg(feature = "_intl")]
#[doc(inline)]
pub use sandbolt_runtime::embed::LocaleError;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[doc(inline)]
pub use sandbolt_runtime::embed::SystemClock;
#[doc(inline)]
pub use sandbolt_runtime::embed::{
    Args, ClassBuilder, Clock, Code, ConsoleLevel, Engine, EngineBuilder, EngineError, Exception,
    FixedClock, Frame, FromJs, Handle, HeapCharge, HeapChargeError, HostCall, HostConstructor,
    HostData, HostFunction, HostMethod, HostReturn, InterruptHandle, IntoArgs, IntoJs, IntoKey,
    JsError, JsResult, Kept, Module, ModuleExports, ModuleLoader, ModuleSource, Persistent,
    PromiseFuture, PromiseResolver, PromiseState, PropertyDescriptor, Scope, Script, Source,
    Stored, TimeZoneError, Tracer, TypedArrayElement, TypedArrayKind, ValueType,
};
