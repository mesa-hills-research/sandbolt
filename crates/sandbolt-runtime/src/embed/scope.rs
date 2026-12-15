use std::convert::Infallible;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::host::{HostCall, HostData, Stored};
use crate::ledger::HeapCharge as Charge;
use crate::object::ErrorKind;
use crate::ops::convert;
use crate::root::{Args, ExecCtx, Handle, MutRoot, Persistent, RootScope};
use crate::value::{Abrupt, JsResult as RawResult, Value, ValueKind};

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
    use super::{ExecCtx, Handle, Persistent, RawResult, Stored};
    pub(super) use crate::embed::sealed::Token;

    pub trait Kept {
        fn root<'s>(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<Handle<'s>>;
    }

    impl Kept for &Persistent {
        fn root<'s>(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
            super::load_persistent(ctx, self)
        }
    }

    impl Kept for Persistent {
        fn root<'s>(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
            super::load_persistent(ctx, &self)
        }
    }

    impl Kept for Stored {
        fn root<'s>(self, ctx: &mut ExecCtx<'_, 's>, _: Token) -> RawResult<Handle<'s>> {
            ctx.load(self)
        }
    }
}

use sealed::Token;

/// A value stored outside a scope. [`Scope::load`] roots it in a scope.
/// This sealed trait accepts a [`Persistent`], a reference to one, or a
/// [`Stored`].
pub trait Kept: sealed::Kept {}

impl<K: sealed::Kept> Kept for K {}

/// Access to JavaScript values for one call into the engine.
///
/// Handles stay valid until their scope ends. For work in a loop, use
/// [`Scope::with_scope`] to free temporary handles on each iteration.
/// Use [`Persistent`] to keep a value after the outermost scope ends.
pub struct Scope<'s>(ExecCtx<'s, 's>);

/// A value on its way into the engine's gate.
pub(crate) enum Input<'s, T> {
    /// A value that Sandbolt converts inside the gate.
    Own(T),
    /// A value the host converted before entering the gate.
    Made(Handle<'s>),
}

impl<'s, T: IntoJs<'s>> Input<'s, T> {
    /// Returns a handle to the value. Sandbolt performs its own conversions
    /// here.
    pub(crate) fn handle(self, ctx: &mut ExecCtx<'_, 's>) -> RawResult<Handle<'s>> {
        match self {
            Self::Own(value) => IntoJs::raw(value, ctx, Token(())),
            Self::Made(handle) => Ok(handle),
        }
    }
}

impl<'s> Scope<'s> {
    pub(crate) fn new(ctx: ExecCtx<'s, 's>) -> Self {
        Self(ctx)
    }

    /// Runs the engine part of a method called by the host. This is the
    /// gate between host and engine code. A panic here counts as an engine
    /// fault. It stops the call and returns the interrupted error to the
    /// host. The engine runs nothing more here and becomes poisoned when
    /// the call returns.
    pub(crate) fn engine<R>(
        &mut self,
        run: impl FnOnce(&mut ExecCtx<'s, 's>) -> RawResult<R>,
    ) -> JsResult<R> {
        self.preflight()?;
        let ctx = &mut self.0;
        let ran = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(any(test, feature = "internal"))]
            crate::panics::reach(crate::panics::PanicPoint::Scope);
            run(ctx)
        }));
        match ran {
            Ok(result) => result.map_err(JsError),
            Err(payload) => {
                self.0.runtime.vm.interrupts.fault(payload);
                Err(JsError(Abrupt::Interrupted))
            }
        }
    }

    /// Returns the interrupted error after an engine fault. Even if the
    /// host continues after the fault, it can no longer use the engine or
    /// run its own conversions here.
    pub(crate) fn preflight(&self) -> JsResult<()> {
        if self.0.runtime.vm.interrupts.faulted() {
            return Err(JsError(Abrupt::Interrupted));
        }
        Ok(())
    }

    /// The error of engine work that throws, made through the gate.
    fn engine_error(&mut self, run: impl FnOnce(&mut ExecCtx<'s, 's>) -> Abrupt) -> JsError {
        match self.engine(|ctx| Err::<Infallible, _>(run(ctx))) {
            Ok(never) => match never {},
            Err(error) => error,
        }
    }

    /// `value` ready for the gate. A host's conversion runs now, before the
    /// gate, and one of Sandbolt's own waits to run inside it.
    pub(crate) fn input<T: IntoJs<'s>>(&mut self, value: T) -> JsResult<Input<'s, T>> {
        if T::own(Token(())) {
            return Ok(Input::Own(value));
        }
        self.preflight()?;
        value.into_js(self).map(Input::Made)
    }

    /// Runs `run` in the gate with `value` converted, a host's conversion
    /// before the gate and one of Sandbolt's own inside it.
    pub(crate) fn engine_with<T: IntoJs<'s>, R>(
        &mut self,
        value: T,
        run: impl FnOnce(&mut ExecCtx<'s, 's>, Handle<'s>) -> RawResult<R>,
    ) -> JsResult<R> {
        let value = self.input(value)?;
        self.engine(|ctx| {
            let value = value.handle(ctx)?;
            run(ctx, value)
        })
    }

    /// Runs `run` inside the gate and reads its result as `T`. Sandbolt's
    /// conversions run inside the gate. Host conversions run after leaving
    /// it.
    pub(crate) fn engine_read<T: FromJs<'s>>(
        &mut self,
        run: impl FnOnce(&mut ExecCtx<'s, 's>) -> RawResult<Handle<'s>>,
    ) -> JsResult<T> {
        if T::own(Token(())) {
            return self.engine(|ctx| {
                let value = run(ctx)?;
                T::raw(ctx, value, Token(()))
            });
        }
        let value = self.engine(run)?;
        T::from_js(self, value)
    }

    /// Returns the underlying engine frame for engine code that holds this
    /// scope, for example while calling a host function or reader. This
    /// bypasses the gate, so methods called by the host use
    /// [`Self::engine`] instead.
    pub(crate) fn engine_frame(&mut self) -> &mut ExecCtx<'s, 's> {
        &mut self.0
    }

    /// The engine's frame, for reads that can't fail.
    pub(crate) fn frame(&self) -> &ExecCtx<'s, 's> {
        &self.0
    }

    /// Runs in a temporary scope with access to the given outer handles.
    ///
    /// This method is infallible, so it executes `run` even after a bug in
    /// Sandbolt has stopped the call. Every fallible scope method called by
    /// `run` then returns the interrupted error.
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

    /// Roots `undefined` for the result that [`Self::with_scope_escape`]
    /// moves out, before its closure runs.
    pub(crate) fn reserve_result(&mut self) -> JsResult<MutRoot<'s>> {
        self.engine(|ctx| ctx.mut_root(Value::UNDEFINED))
    }

    /// Moves `value` into the root [`Self::reserve_result`] made.
    pub(crate) fn fill_result(
        &mut self,
        reserved: &MutRoot<'s>,
        value: Handle<'s>,
    ) -> JsResult<()> {
        self.engine(|ctx| {
            let value = ctx.get(value);
            ctx.set(reserved, value);
            Ok(())
        })
    }

    /// Gets a handle to `undefined`.
    pub fn undefined(&mut self) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.root(Value::UNDEFINED))
    }

    /// Gets a handle to `null`.
    pub fn null(&mut self) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.root(Value::NULL))
    }

    /// Makes a JavaScript boolean.
    pub fn boolean(&mut self, value: bool) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.root(Value::bool(value)))
    }

    /// Makes a JavaScript number.
    pub fn number(&mut self, value: f64) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.root(Value::number(value)))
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
        self.engine(|ctx| ctx.new_string(text))
    }

    /// Creates a JavaScript string from UTF-16 and preserves unpaired
    /// surrogates.
    pub fn new_utf16(&mut self, units: &[u16]) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.new_utf16(units))
    }

    /// Copies a string's exact UTF-16 code units without coercion.
    pub fn as_utf16(&self, value: Handle<'s>) -> Option<Vec<u16>> {
        let ValueKind::String(id) = self.0.get(value).decode() else {
            return None;
        };
        Some(self.0.heap().string_units(id).collect())
    }

    /// Copies a string as UTF-8 without coercion and replaces unpaired
    /// surrogates.
    pub fn as_utf8_lossy(&self, value: Handle<'s>) -> Option<String> {
        utf8_lossy(&self.0, value)
    }

    /// Coerces the value to text. May run JavaScript. Unpaired surrogates are
    /// replaced in the returned Rust string.
    pub fn to_string(&mut self, value: Handle<'s>) -> JsResult<String> {
        self.engine(|ctx| {
            let string = convert::to_string(ctx, value)?;
            Ok(utf8_lossy(ctx, string).expect("ToString returns a string"))
        })
    }

    /// Makes an ordinary object with the realm's `Object.prototype`.
    pub fn new_object(&mut self) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.new_object())
    }

    /// Gets the current realm's global object.
    pub fn global(&mut self) -> JsResult<Handle<'s>> {
        self.engine(|ctx| {
            let global = ctx.realm().global_object;
            ctx.root(Value::object(global))
        })
    }

    /// Defines a writable, configurable, non-enumerable property like a
    /// class method. The value converts through [`IntoJs`] as in
    /// [`Scope::set`].
    pub fn define_method(
        &mut self,
        object: Handle<'s>,
        name: &str,
        value: impl IntoJs<'s>,
    ) -> JsResult<()> {
        self.engine_with(value, |ctx, value| ctx.define(object, name, value))
    }

    /// Defines a writable, configurable, non-enumerable global property.
    /// The value converts through [`IntoJs`] as in [`Scope::set`].
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| scope.define_global("limit", 42)).unwrap();
    /// assert_eq!(engine.eval::<u32>("limit"), Ok(42));
    /// ```
    pub fn define_global(&mut self, name: &str, value: impl IntoJs<'s>) -> JsResult<()> {
        self.engine_with(value, |ctx, value| ctx.define_global(name, value))
    }

    /// Sets the exception to `value` and returns the error to propagate.
    pub fn throw(&mut self, value: Handle<'s>) -> JsError {
        self.engine_error(|ctx| {
            ctx.discard_exception();
            ctx.throw(value)
        })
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
        self.engine_error(|ctx| {
            ctx.discard_exception();
            ctx.throw_error(ErrorKind::Error, message)
        })
    }

    /// Throws the out-of-memory error, for host memory the engine couldn't
    /// get on the host's behalf.
    pub(crate) fn throw_out_of_memory(&mut self) -> JsError {
        self.engine_error(|ctx| ctx.throw_oom())
    }

    /// Throws a JavaScript TypeError with `message`.
    pub fn throw_type_error(&mut self, message: &str) -> JsError {
        self.engine_error(|ctx| type_error(ctx, message))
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
        self.engine_error(|ctx| range_error(ctx, message))
    }

    /// Catches a JavaScript exception from `result` so Rust can read or
    /// ignore the thrown value. A normal return gives `Ok(value)` and an
    /// exception gives `Err(thrown)`. Stops such as interrupts aren't
    /// exceptions, so they still propagate as errors and end the call that
    /// entered the scope.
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
    /// Catch exceptions immediately after the failed call. If the host
    /// drops an exception without catching it, the effect is the same as
    /// ignoring it in a `catch` block. Nothing remains for a later
    /// exception or call.
    pub fn catch<T>(&mut self, result: JsResult<T>) -> JsResult<Result<T, Handle<'s>>> {
        self.preflight()?;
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
        self.engine(|ctx| {
            if ctx.runtime.vm.interrupts.raised() {
                return Err(Abrupt::Interrupted);
            }
            let Some(value) = ctx.pending_exception() else {
                return Ok(None);
            };
            let handle = ctx.root(value)?;
            ctx.take_exception();
            ctx.runtime.vm.thrown_frames.clear();
            Ok(Some(handle))
        })
    }

    /// Polls the engine's stop request or interrupt handler.
    pub fn check_interrupt(&mut self) -> JsResult<()> {
        self.engine(|ctx| ctx.check_interrupt())
    }

    /// Keeps a value rooted until the returned persistent handle drops.
    pub fn persist(&mut self, value: Handle<'s>) -> JsResult<Persistent> {
        self.engine(|ctx| ctx.persist(value))
    }

    /// Roots a [`Persistent`] or a [`Stored`] in this scope. Throws a
    /// TypeError for a value from another engine or a stored value that has
    /// been collected.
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
        self.engine(|ctx| sealed::Kept::root(value, ctx, Token(())))
    }

    /// Creates an instance in a host constructor. Uses
    /// `new.target.prototype` if it's an object and the constructor's
    /// original prototype otherwise.
    pub fn new_instance<T: HostData>(
        &mut self,
        call: &HostCall<'s>,
        data: T,
    ) -> JsResult<Handle<'s>> {
        // The data waits in this frame until it moves in last, so an
        // instance that can't be made drops it here, the host's frame.
        let mut data = Some(data);
        self.engine(|ctx| ctx.new_instance_from(call, &mut data))
    }

    /// Borrows Rust data of the given type. Returns `None` for a different type.
    pub fn try_host_data<T: HostData>(&self, object: Handle<'s>) -> Option<&T> {
        self.0.try_host_data(object)
    }

    /// Borrows Rust data. A value without the requested type throws a TypeError.
    pub fn host_data<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<&T> {
        // The gate can't hand back a borrow, so the checked data is
        // borrowed after it.
        let id = self.engine(|ctx| ctx.host_data_id::<T>(object))?;
        Ok(self.0.host_data_at(id))
    }

    /// Borrows Rust data mutably. End the borrow before calling into JavaScript.
    pub fn host_data_mut<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<&mut T> {
        let id = self.engine(|ctx| ctx.host_data_id::<T>(object))?;
        Ok(self.0.host_data_at_mut(id))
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

    /// Runs host code in this scope on behalf of the engine, for example to
    /// convert the host's arguments. A panic stops the call and is saved
    /// for the gate to resume.
    pub(crate) fn host_call<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> JsResult<R> {
        let ran = crate::panics::host(|| run(self));
        self.keep(ran)
    }

    /// Returns the value produced by host code under
    /// [`crate::panics::host`]. If the host panicked, saves the panic for
    /// the gate and returns the interrupted error.
    pub(crate) fn keep<R>(&mut self, ran: std::thread::Result<R>) -> JsResult<R> {
        self.0.runtime.vm.interrupts.keep(ran).map_err(JsError)
    }

    /// Reads `value` as `T` for the engine. Sandbolt's conversions run as
    /// engine code. A host conversion runs in a single host call.
    pub(crate) fn dispatch_from_js<T: FromJs<'s>>(&mut self, value: Handle<'s>) -> JsResult<T> {
        if T::own(Token(())) {
            T::raw(&mut self.0, value, Token(())).map_err(JsError)
        } else {
            self.host_call(|scope| T::from_js(scope, value))?
        }
    }

    /// Reads argument `index` of a host call using one of Sandbolt's own
    /// conversions as engine code.
    pub(crate) fn arg_raw<T: FromJs<'s>>(&mut self, args: Args<'s>, index: usize) -> JsResult<T> {
        let ctx = &mut self.0;
        let value = arg_value(ctx, args, index).map_err(JsError)?;
        T::raw(ctx, value, Token(())).map_err(JsError)
    }

    /// Counts bytes that the host owns toward the engine's heap cap.
    pub fn charge_bytes(&mut self, bytes: usize) -> JsResult<HeapCharge> {
        self.engine(|ctx| ctx.charge_bytes(bytes)).map(HeapCharge)
    }
}

/// Returns argument `index` from `args` or `undefined` for a missing
/// argument, as in JavaScript.
pub(crate) fn arg_value<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    index: usize,
) -> RawResult<Handle<'s>> {
    match args.get(index) {
        Some(value) => Ok(value),
        None => ctx.root(Value::UNDEFINED),
    }
}

/// Returns the text of a string after replacing unpaired surrogates.
/// Returns `None` for any other value.
pub(crate) fn utf8_lossy<'s>(ctx: &ExecCtx<'_, 's>, value: Handle<'s>) -> Option<String> {
    let ValueKind::String(id) = ctx.get(value).decode() else {
        return None;
    };
    Some(crate::vm::exec::utf16_lossy(ctx.heap(), id))
}

/// Roots a persistent value. A foreign root throws a TypeError.
pub(crate) fn load_persistent<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: &Persistent,
) -> RawResult<Handle<'s>> {
    match ctx.get_persistent(value)? {
        Some(root) => Ok(root),
        None => Err(ctx.throw_type_error("the root belongs to another engine")),
    }
}

/// Throws a TypeError for the host, in place of a throw it dropped.
pub(crate) fn type_error(ctx: &mut ExecCtx<'_, '_>, message: &str) -> Abrupt {
    ctx.discard_exception();
    ctx.throw_type_error(message)
}

/// Throws a RangeError for the host, in place of a throw it dropped.
pub(crate) fn range_error(ctx: &mut ExecCtx<'_, '_>, message: &str) -> Abrupt {
    ctx.discard_exception();
    ctx.throw_range_error(message)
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
