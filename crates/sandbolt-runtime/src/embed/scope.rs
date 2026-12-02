use crate::host::{HostCall, HostData, Stored};
use crate::ledger::HeapCharge as Charge;
use crate::ops::{call, convert};
use crate::root::{ExecCtx, Handle, Persistent, RootScope};
use crate::value::{Abrupt, Value, ValueKind};

/// An error while working with values in a [`Scope`]. A throw leaves a
/// JavaScript value that the host can take with [`Scope::take_exception`].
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

    /// Defines a writable, configurable, non-enumerable method property.
    pub fn define_method(
        &mut self,
        object: Handle<'s>,
        name: &str,
        function: Handle<'s>,
    ) -> JsResult<()> {
        self.0.define(object, name, function).map_err(JsError)
    }

    /// Defines a writable, configurable, non-enumerable global property.
    pub fn define_global(&mut self, name: &str, value: Handle<'s>) -> JsResult<()> {
        self.0.define_global(name, value).map_err(JsError)
    }

    /// Calls a function with the given receiver and arguments.
    pub fn call(
        &mut self,
        function: Handle<'s>,
        this: Handle<'s>,
        args: &[Handle<'s>],
    ) -> JsResult<Handle<'s>> {
        let args = self.0.args(args).map_err(JsError)?;
        let value = call::call(&mut self.0, function, this, args).map_err(JsError)?;
        self.0.root(value).map_err(JsError)
    }

    /// Sets the exception to `value` and returns the error to propagate.
    pub fn throw(&mut self, value: Handle<'s>) -> JsError {
        JsError(self.0.throw(value))
    }

    /// Throws a JavaScript TypeError with `message`.
    pub fn throw_type_error(&mut self, message: &str) -> JsError {
        JsError(self.0.throw_type_error(message))
    }

    /// Throws a JavaScript RangeError with `message`.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{EngineError, EngineLimits, EvalOptions, JsEngine};
    ///
    /// let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    /// engine.scope(|scope| {
    ///     let percent = scope.new_function("percent", 1, |scope, call| {
    ///         let n: f64 = scope.arg(call.args, 0)?;
    ///         if !(0.0..=100.0).contains(&n) {
    ///             return Err(scope.throw_range_error("expected 0 to 100"));
    ///         }
    ///         scope.to_js(n / 100.0)
    ///     })?;
    ///     scope.define_global("percent", percent)
    /// }).unwrap();
    /// let error = engine.eval("percent(120)", EvalOptions::default()).unwrap_err();
    /// assert!(matches!(error, EngineError::Thrown { message, .. } if message == "RangeError: expected 0 to 100"));
    /// ```
    pub fn throw_range_error(&mut self, message: &str) -> JsError {
        JsError(self.0.throw_range_error(message))
    }

    /// Takes the pending exception. A stop cannot be caught this way.
    pub fn take_exception(&mut self) -> JsResult<Option<Handle<'s>>> {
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

    /// Roots a persistent value in this scope. A foreign root throws a TypeError.
    pub fn load_persistent(&mut self, value: &Persistent) -> JsResult<Handle<'s>> {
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

    /// Makes an object with the given prototype and Rust data.
    pub fn new_host_object<T: HostData>(
        &mut self,
        prototype: Option<Handle<'s>>,
        data: T,
    ) -> JsResult<Handle<'s>> {
        self.0.new_host_object(prototype, data).map_err(JsError)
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

    /// Roots a stored value. A dead value or a value from another engine throws a TypeError.
    pub fn load(&mut self, stored: Stored) -> JsResult<Handle<'s>> {
        self.0.load(stored).map_err(JsError)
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
            let callee = outer.new_function("twice", 1, |scope, call| {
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
