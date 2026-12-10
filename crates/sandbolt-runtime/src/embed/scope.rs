use crate::host::{HostCall, HostData, Stored};
use crate::ledger::HeapCharge as Charge;
use crate::object::ErrorKind;
use crate::ops::convert;
use crate::root::{Args, ExecCtx, Handle, Persistent, RootScope};
use crate::value::{Abrupt, Value, ValueKind};

use super::value::{FromJs, IntoJs};

/// An error while working with values in a [`Scope`]. A throw leaves a
/// JavaScript value that the host can take with [`Scope::catch`].
#[derive(Debug, PartialEq, Eq)]
pub struct JsError(pub(crate) Abrupt);

impl JsError {
    /// Whether JavaScript threw a value.
    pub fn is_thrown(&self) -> bool {
        self.0 == Abrupt::Thrown
    }

    /// Whether the engine stopped execution. A JavaScript catch cannot handle it.
    pub fn is_interrupted(&self) -> bool {
        self.0 == Abrupt::Interrupted
    }
}

/// The result of an operation in a [`Scope`].
pub type JsResult<T> = Result<T, JsError>;

/// A charge for memory owned by the host. Dropping it releases the charge.
#[derive(Debug)]
pub struct HeapCharge(Charge);

/// A requested heap charge could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeapChargeError;

impl std::fmt::Display for HeapChargeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("could not adjust the heap charge")
    }
}

impl std::error::Error for HeapChargeError {}

impl HeapCharge {
    /// The number of bytes charged to the heap.
    pub fn bytes(&self) -> usize {
        self.0.bytes()
    }

    /// Adjusts the charge without collecting. A charge can grow only in its
    /// engine's scope but can shrink on another thread.
    ///
    /// An error leaves the original charge in place. To collect and retry on
    /// growth, use [`Scope::charge_bytes`] for the increase and merge it.
    pub fn resize(&mut self, bytes: usize) -> Result<(), HeapChargeError> {
        self.0.resize(bytes).map_err(|_| HeapChargeError)
    }

    /// Adds the bytes charged by `other`.
    ///
    /// # Panics
    ///
    /// If the charges are from different engines.
    pub fn merge(&mut self, other: Self) {
        self.0.merge(other.0);
    }
}

mod sealed {
    use super::{Handle, JsError, JsResult, Persistent, Scope, Stored};
    pub(super) use crate::embed::sealed::Token;

    pub trait Kept {
        fn root<'s>(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Handle<'s>>;
    }

    impl Kept for &Persistent {
        fn root<'s>(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Handle<'s>> {
            scope.load_persistent(self)
        }
    }

    impl Kept for Persistent {
        fn root<'s>(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Handle<'s>> {
            scope.load_persistent(&self)
        }
    }

    impl Kept for Stored {
        fn root<'s>(self, scope: &mut Scope<'s>, _: Token) -> JsResult<Handle<'s>> {
            scope.0.load(self).map_err(JsError)
        }
    }
}

use sealed::Token;

/// A value kept outside a scope, which [`Scope::load`] roots in one: a
/// [`Persistent`], a reference to one, or a [`Stored`]. The trait is sealed.
pub trait Kept: sealed::Kept {}

impl<K: sealed::Kept> Kept for K {}

/// Access to JavaScript values for one call into the engine.
///
/// Handles stay valid until their scope ends. For work in a loop, use
/// [`Scope::with_scope`] to free temporary handles on each iteration.
/// Use [`Persistent`] to keep a value after the outermost scope ends.
pub struct Scope<'s>(pub(crate) ExecCtx<'s, 's>);

impl<'s> Scope<'s> {
    /// Runs in a temporary scope with access to the given outer handles.
    pub fn with_scope<const N: usize, R>(
        &mut self,
        imports: [Handle<'s>; N],
        run: impl for<'a> FnOnce(&mut Scope<'a>, [Handle<'a>; N]) -> R,
    ) -> R {
        let indices = imports.map(Handle::index);
        RootScope::new(self.0.runtime, self.0.realm)
            .run_scope(|inner| run(inner, indices.map(Handle::at)))
    }

    /// Runs in a temporary scope and moves the returned value into this scope.
    pub fn with_scope_escape<const N: usize>(
        &mut self,
        imports: [Handle<'s>; N],
        run: impl for<'a> FnOnce(&mut Scope<'a>, [Handle<'a>; N]) -> JsResult<Handle<'a>>,
    ) -> JsResult<Handle<'s>> {
        let indices = imports.map(Handle::index);
        RootScope::new(self.0.runtime, self.0.realm)
            .run_escaping(|inner| run(inner, indices.map(Handle::at)))
            .map(Handle::at)
    }

    /// Gets a handle to `undefined`.
    pub fn undefined(&mut self) -> JsResult<Handle<'s>> {
        self.0.root(Value::UNDEFINED).map_err(JsError)
    }

    /// Gets a handle to `null`.
    pub fn null(&mut self) -> JsResult<Handle<'s>> {
        self.0.root(Value::NULL).map_err(JsError)
    }

    /// Makes a JavaScript boolean.
    pub fn boolean(&mut self, value: bool) -> JsResult<Handle<'s>> {
        self.0.root(Value::bool(value)).map_err(JsError)
    }

    /// Makes a JavaScript number.
    pub fn number(&mut self, value: f64) -> JsResult<Handle<'s>> {
        self.0.root(Value::number(value)).map_err(JsError)
    }

    /// Tests whether the value is `undefined`.
    pub fn is_undefined(&self, value: Handle<'s>) -> bool {
        self.0.get(value) == Value::UNDEFINED
    }

    /// Tests whether the value is `null`.
    pub fn is_null(&self, value: Handle<'s>) -> bool {
        self.0.get(value) == Value::NULL
    }

    /// Reads a boolean without coercion.
    pub fn as_bool(&self, value: Handle<'s>) -> Option<bool> {
        match self.0.get(value).decode() {
            ValueKind::Bool(value) => Some(value),
            _ => None,
        }
    }

    /// Reads a number without coercion.
    pub fn as_f64(&self, value: Handle<'s>) -> Option<f64> {
        self.0.get(value).as_number()
    }

    /// Makes a JavaScript string from UTF-8.
    pub fn new_string(&mut self, text: &str) -> JsResult<Handle<'s>> {
        self.0.new_string(text).map_err(JsError)
    }

    /// Makes a JavaScript string from UTF-16, preserving unpaired surrogates.
    pub fn new_utf16(&mut self, units: &[u16]) -> JsResult<Handle<'s>> {
        self.0.new_utf16(units).map_err(JsError)
    }

    /// Copies a string's exact UTF-16 code units without coercion.
    pub fn as_utf16(&self, value: Handle<'s>) -> Option<Vec<u16>> {
        let ValueKind::String(id) = self.0.get(value).decode() else {
            return None;
        };
        Some(self.0.heap().string_units(id).collect())
    }

    /// Copies a string as UTF-8 without coercion, replacing unpaired surrogates.
    pub fn as_utf8_lossy(&self, value: Handle<'s>) -> Option<String> {
        let ValueKind::String(id) = self.0.get(value).decode() else {
            return None;
        };
        Some(crate::vm::exec::utf16_lossy(self.0.heap(), id))
    }

    /// Coerces the value to text. May run JavaScript. Unpaired surrogates are
    /// replaced in the returned Rust string.
    pub fn to_string(&mut self, value: Handle<'s>) -> JsResult<String> {
        let string = convert::to_string(&mut self.0, value).map_err(JsError)?;
        Ok(self
            .as_utf8_lossy(string)
            .expect("ToString returns a string"))
    }

    /// Makes an ordinary object with the realm's `Object.prototype`.
    pub fn new_object(&mut self) -> JsResult<Handle<'s>> {
        self.0.new_object().map_err(JsError)
    }

    /// Gets the current realm's global object.
    pub fn global(&mut self) -> JsResult<Handle<'s>> {
        let global = self.0.realm().global_object;
        self.0.root(Value::object(global)).map_err(JsError)
    }

    /// Defines a writable, configurable, non-enumerable property, as a
    /// class's methods are. The value converts with [`IntoJs`], as
    /// [`Scope::set`]'s does.
    pub fn define_method(
        &mut self,
        object: Handle<'s>,
        name: &str,
        value: impl IntoJs<'s>,
    ) -> JsResult<()> {
        let value = value.into_js(self)?;
        self.0.define(object, name, value).map_err(JsError)
    }

    /// Defines a writable, configurable, non-enumerable global property.
    /// The value converts with [`IntoJs`], as [`Scope::set`]'s does.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| scope.define_global("limit", 42)).unwrap();
    /// assert_eq!(engine.eval::<u32>("limit"), Ok(42));
    /// ```
    pub fn define_global(&mut self, name: &str, value: impl IntoJs<'s>) -> JsResult<()> {
        let value = value.into_js(self)?;
        self.0.define_global(name, value).map_err(JsError)
    }

    /// Sets the exception to `value` and returns the error to propagate.
    pub fn throw(&mut self, value: Handle<'s>) -> JsError {
        self.0.discard_exception();
        JsError(self.0.throw(value))
    }

    /// Ends a host closure's run with `result`. When it returns normally, a
    /// throw it dropped ends with it, so nothing of it reaches a later throw
    /// or call.
    pub(crate) fn end<R>(&mut self, result: JsResult<R>) -> JsResult<R> {
        if result.is_ok() {
            self.0.discard_exception();
        }
        result
    }

    /// Throws a JavaScript `Error` with `message`.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let error = engine.scope(|scope| -> Result<(), _> { Err(scope.throw_error("quota exceeded")) });
    /// assert_eq!(error.unwrap_err().to_string(), "Error: quota exceeded");
    /// ```
    pub fn throw_error(&mut self, message: &str) -> JsError {
        self.0.discard_exception();
        JsError(self.0.throw_error(ErrorKind::Error, message))
    }

    /// Throws a JavaScript TypeError with `message`.
    pub fn throw_type_error(&mut self, message: &str) -> JsError {
        self.0.discard_exception();
        JsError(self.0.throw_type_error(message))
    }

    /// Throws a JavaScript RangeError with `message`.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, EngineError};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let percent = scope.new_raw_function("percent", 1, |scope, call| {
    ///         let n: f64 = scope.arg(call.args, 0)?;
    ///         if !(0.0..=100.0).contains(&n) {
    ///             return Err(scope.throw_range_error("expected 0 to 100"));
    ///         }
    ///         scope.to_js(n / 100.0)
    ///     })?;
    ///     scope.define_global("percent", percent)
    /// }).unwrap();
    /// let error = engine.run("percent(120)").unwrap_err();
    /// assert_eq!(error.to_string(), "RangeError: expected 0 to 100");
    /// ```
    pub fn throw_range_error(&mut self, message: &str) -> JsError {
        self.0.discard_exception();
        JsError(self.0.throw_range_error(message))
    }

    /// Hands back the value that `result` threw, as a JavaScript `catch`
    /// would, so Rust can read or ignore it. A value is `Ok(value)`, and a
    /// throw is `Err(thrown)`. A stop, such as an interrupt, isn't a throw
    /// and stays an error, so the scope's caller still ends.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, Handle};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let code = engine.eval_with("() => { throw { code: 7 } }", |scope, handler| {
    ///     let called = scope.call::<Handle>(handler, (), ());
    ///     match scope.catch(called)? {
    ///         Ok(_) => Ok(None),
    ///         Err(thrown) => scope.get::<Option<u32>>(thrown, "code"),
    ///     }
    /// });
    /// assert_eq!(code, Ok(Some(7)));
    /// ```
    ///
    /// Catch a throw right after the call that failed. A throw the host
    /// drops without catching ends with it, as one a `catch` block ignores
    /// does, and leaves nothing for a later throw or call.
    pub fn catch<T>(&mut self, result: JsResult<T>) -> JsResult<Result<T, Handle<'s>>> {
        let error = match result {
            Ok(value) => return Ok(Ok(value)),
            Err(error) if error.is_thrown() => error,
            Err(error) => return Err(error),
        };
        match self.take_exception()? {
            Some(thrown) => Ok(Err(thrown)),
            None => Err(error),
        }
    }

    /// Takes the pending exception. A stop cannot be caught this way.
    pub(crate) fn take_exception(&mut self) -> JsResult<Option<Handle<'s>>> {
        if self.0.runtime.vm.interrupts.raised() {
            return Err(JsError(Abrupt::Interrupted));
        }
        let Some(value) = self.0.pending_exception() else {
            return Ok(None);
        };
        let handle = self.0.root(value).map_err(JsError)?;
        self.0.take_exception();
        self.0.runtime.vm.thrown_frames.clear();
        Ok(Some(handle))
    }

    /// Polls the engine's stop request or interrupt handler.
    pub fn check_interrupt(&mut self) -> JsResult<()> {
        self.0.check_interrupt().map_err(JsError)
    }

    /// Keeps a value rooted until the returned persistent handle drops.
    pub fn persist(&mut self, value: Handle<'s>) -> JsResult<Persistent> {
        self.0.persist(value).map_err(JsError)
    }

    /// Roots a value kept outside a scope, a [`Persistent`] or a
    /// [`Stored`], in this one. A value from another engine, or a stored
    /// value that has been collected, throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, Persistent};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let kept: Persistent = engine.eval("({ n: 1 })").unwrap();
    /// let n = engine.scope(|scope| {
    ///     let object = scope.load(&kept)?;
    ///     scope.get::<u32>(object, "n")
    /// });
    /// assert_eq!(n, Ok(1));
    /// ```
    pub fn load(&mut self, value: impl Kept) -> JsResult<Handle<'s>> {
        value.root(self, Token(()))
    }

    /// Roots a persistent value in this scope. A foreign root throws a TypeError.
    pub(crate) fn load_persistent(&mut self, value: &Persistent) -> JsResult<Handle<'s>> {
        self.0
            .get_persistent(value)
            .and_then(|root| {
                root.ok_or_else(|| {
                    self.0
                        .throw_type_error("the root belongs to another engine")
                })
            })
            .map_err(JsError)
    }

    /// Makes an instance in a host constructor. It uses `new.target.prototype`
    /// when that is an object, or the constructor's original prototype.
    pub fn new_instance<T: HostData>(
        &mut self,
        call: &HostCall<'s>,
        data: T,
    ) -> JsResult<Handle<'s>> {
        self.0.new_instance(call, data).map_err(JsError)
    }

    /// Borrows Rust data of the given type. Returns `None` for a different type.
    pub fn try_host_data<T: HostData>(&self, object: Handle<'s>) -> Option<&T> {
        self.0.try_host_data(object)
    }

    /// Borrows Rust data. A value without the requested type throws a TypeError.
    pub fn host_data<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<&T> {
        self.0.host_data(object).map_err(JsError)
    }

    /// Borrows Rust data mutably. End the borrow before calling into JavaScript.
    pub fn host_data_mut<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<&mut T> {
        self.0.host_data_mut(object).map_err(JsError)
    }

    /// Borrows the engine's Rust state of the given type.
    pub fn state<T: HostData>(&self) -> Option<&T> {
        self.0.state()
    }

    /// Borrows the engine's Rust state mutably.
    pub fn state_mut<T: HostData>(&mut self) -> Option<&mut T> {
        self.0.state_mut()
    }

    /// Makes an edge for host data to keep and trace.
    pub fn store(&self, value: Handle<'s>) -> Stored {
        self.0.store(value)
    }

    /// Runs host code that engine code calls with this scope, such as a
    /// conversion of the host's arguments. A panic in it is kept for the
    /// gate to resume, and the call stops.
    pub(crate) fn host_call<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> JsResult<R> {
        let ran = crate::panics::host(|| run(self));
        self.keep(ran)
    }

    /// What host code that ran under [`crate::panics::host`] returned: its
    /// value, or the interrupted error with its panic kept for the gate.
    pub(crate) fn keep<R>(&mut self, ran: std::thread::Result<R>) -> JsResult<R> {
        self.0.runtime.vm.interrupts.keep(ran).map_err(JsError)
    }

    /// Reads `value` as `T` for engine code: with one of Sandbolt's own
    /// conversions as engine code, and with a host's in one host call.
    pub(crate) fn dispatch_from_js<T: FromJs<'s>>(&mut self, value: Handle<'s>) -> JsResult<T> {
        if T::own(Token(())) {
            T::raw(self, value, Token(()))
        } else {
            self.host_call(|scope| T::from_js(scope, value))?
        }
    }

    /// Argument `index` of a host call, read with one of Sandbolt's own
    /// conversions as engine code.
    pub(crate) fn arg_raw<T: FromJs<'s>>(&mut self, args: Args<'s>, index: usize) -> JsResult<T> {
        let value = match args.get(index) {
            Some(value) => value,
            None => self.undefined()?,
        };
        T::raw(self, value, Token(()))
    }

    /// Counts bytes that the host owns toward the engine's heap cap.
    pub fn charge_bytes(&mut self, bytes: usize) -> JsResult<HeapCharge> {
        self.0.charge_bytes(bytes).map(HeapCharge).map_err(JsError)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use crate::{EngineLimits, Runtime};

    use super::*;

    fn scoped(f: impl for<'s> FnOnce(&mut Scope<'s>) -> JsResult<()>) {
        let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
        let realm = runtime.default_realm();
        runtime.install_builtins(realm).unwrap();
        RootScope::new(&mut runtime, realm).run_scope(f).unwrap();
    }

    #[test]
    fn one_root_escapes_a_temporary_scope() {
        scoped(|outer| {
            let from_outer = outer.new_utf16(&[0xd800, 97])?;
            let debug = format!("{from_outer:?}");
            assert!(!debug.contains("::value::Value"), "{debug}");
            let base = outer.0.runtime.vm.stack.len();
            let from_inner = outer.with_scope_escape([from_outer], |inner, [arg]| {
                assert_eq!(inner.as_utf16(arg), Some(vec![0xd800, 97]));
                let result = inner.new_string("kept")?;
                inner.new_object()?;
                Ok(result)
            })?;
            assert_eq!(outer.0.runtime.vm.stack.len(), base + 1);
            outer.0.collect();
            assert_eq!(outer.as_utf8_lossy(from_inner).as_deref(), Some("kept"));
            assert_eq!(outer.as_utf8_lossy(from_outer).as_deref(), Some("�a"));
            Ok(())
        });
    }

    #[test]
    fn a_failed_or_panicking_inner_scope_keeps_no_reserved_root() {
        scoped(|outer| {
            let base = outer.0.runtime.vm.stack.len();
            let err = outer
                .with_scope_escape([], |inner, []| {
                    inner.new_object()?;
                    Err(inner.throw_type_error("from the inner scope"))
                })
                .unwrap_err();
            assert!(err.is_thrown());
            assert_eq!(outer.0.runtime.vm.stack.len(), base);
            assert!(outer.take_exception()?.is_some());
            let base = outer.0.runtime.vm.stack.len();
            let result = catch_unwind(AssertUnwindSafe(|| {
                outer.with_scope_escape([], |inner, []| {
                    inner.new_object()?;
                    panic!("host error");
                })
            }));
            assert!(result.is_err());
            assert_eq!(outer.0.runtime.vm.stack.len(), base);
            Ok(())
        });
    }

    #[test]
    fn a_host_function_gets_a_branded_scope_and_returns_a_handle() {
        scoped(|outer| {
            let callee = outer.new_raw_function("twice", 1, |scope, call| {
                let number = call.args.get(0).and_then(|arg| scope.as_f64(arg));
                scope.number(number.unwrap() * 2.0)
            })?;
            let this = outer.undefined()?;
            let arg = outer.number(21.0)?;
            let result = outer.call(callee, this, &[arg])?;
            assert_eq!(outer.as_f64(result), Some(42.0));
            Ok(())
        });
    }
}
