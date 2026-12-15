//! Functions and objects the host defines.
//!
//! A host function is a Rust closure that the engine calls like any other
//! function. It gets `this`, the arguments, and `new.target`, and it can call
//! back into JS. The closure runs on the slow call path, and a panic in it
//! stops the script and resumes in the host once the engine has unwound.
//!
//! A host object holds Rust data that implements [`HostData`]. The
//! collector traces the JavaScript values stored in that data. Its `Drop`
//! implementation serves as the object's finalizer and has no access to the
//! engine. It runs once when the collector finds the object dead or when
//! the engine drops.
//!
//! A `Counter` class whose instances call back into JS, stopped from
//! another thread:
//!
//! ```
//! use sandbolt_runtime::embed::{
//!     EngineError, HostData, Engine, Stored, Tracer,
//! };
//!
//! struct Counter {
//!     on_tick: Stored, // a JS callback, alive while the counter is
//!     ticks: i32,
//! }
//!
//! impl HostData for Counter {
//!     fn trace(&self, tracer: &Tracer<'_>) {
//!         self.on_tick.trace(tracer);
//!     }
//! }
//!
//! let mut engine = Engine::new().unwrap();
//! engine
//!     .scope(|ctx| {
//!         let proto = ctx.new_object()?;
//!         let tick = ctx.new_raw_function("tick", 0, |ctx, call| {
//!             let counter = ctx.host_data_mut::<Counter>(call.this)?;
//!             counter.ticks += 1;
//!             let (on_tick, ticks) = (counter.on_tick, counter.ticks);
//!             let on_tick = ctx.load(on_tick)?;
//!             let ticks = ctx.number(f64::from(ticks))?;
//!             ctx.call(on_tick, call.this, &[ticks])
//!         })?;
//!         ctx.define_method(proto, "tick", tick)?;
//!         let counter = ctx.new_constructor("Counter", 1, proto, |ctx, call| {
//!             if call.new_target.is_none() {
//!                 return Err(ctx.throw_type_error("Counter needs new"));
//!             }
//!             let on_tick = call.args.get(0);
//!             let on_tick = on_tick.ok_or_else(|| ctx.throw_type_error("no callback"))?;
//!             let on_tick = ctx.store(on_tick);
//!             ctx.new_instance(&call, Counter { on_tick, ticks: 0 })
//!         })?;
//!         ctx.define_global("Counter", counter)
//!     })
//!     .unwrap();
//!
//! let stop = engine.interrupt_handle();
//! std::thread::spawn(move || {
//!     std::thread::sleep(std::time::Duration::from_millis(20));
//!     stop.interrupt();
//! });
//! let script = "const c = new Counter(n => n); for (;;) c.tick();";
//! let result = engine.run(script);
//! assert!(matches!(result, Err(EngineError::Interrupted { .. })));
//! engine.clear_interrupt();
//! ```

use std::any::Any;
use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::atom::{Atom, PropKey};
use crate::builtins::alloc_fn_name;
use crate::embed::{JsError as ScopedError, JsResult as ScopedResult, Scope};
use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapCharge, HeapLedger, TrackedBox};
use crate::object::{JsObject, ObjectData, ObjectFlags, ObjectKind, PropSlots};
use crate::ops::property::{PropertyDescriptor, define_own_property, get_property};
use crate::root::{Args, ExecCtx, Handle, RootScope};
use crate::value::{Abrupt, JsResult, ObjId, RealmId, StrId, Value};
use crate::vm::CallFrame;

#[derive(Default)]
pub(crate) struct Adapters {
    /// The host's optional sink for lines from `console`.
    pub(crate) console: Option<crate::embed::ConsoleSink>,
    /// Promise settlements made away from the engine, made on first use.
    pub(crate) settlements: Option<crate::embed::SharedSettlements>,
}

/// Text for a host callback, charged to the heap while it lives. It grows
/// as a heap buffer does, so many short pieces copy it a few times only. It
/// is UTF-8 as it is written, so the host reads it with no further pass,
/// and its pieces count toward one poll interval between them.
#[derive(Default)]
pub(crate) struct ChargedText {
    text: String,
    charge: Option<HeapCharge>,
    since_poll: usize,
}

impl ChargedText {
    /// Appends string `id` as UTF-8 and replaces each lone surrogate with
    /// U+FFFD. Polls for a stop while reading.
    pub(crate) fn push(&mut self, ctx: &mut ExecCtx<'_, '_>, id: StrId) -> JsResult<()> {
        let bytes = ctx.utf8_len_bound_counted(id, &mut self.since_poll)?;
        self.reserve(ctx, bytes)?;
        ctx.push_utf8_lossy(id, &mut self.text, &mut self.since_poll)
    }

    pub(crate) fn push_str(&mut self, ctx: &mut ExecCtx<'_, '_>, text: &str) -> JsResult<()> {
        self.reserve(ctx, text.len())?;
        self.text.push_str(text);
        Ok(())
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Reserves `additional` bytes using the same growth policy as
    /// `TrackedVec::try_reserve`. Tries to double the capacity and falls
    /// back to the space left alongside the old buffer. The old buffer
    /// stays charged until the text moves.
    fn reserve(&mut self, ctx: &mut ExecCtx<'_, '_>, additional: usize) -> JsResult<()> {
        let Some(required) = self.text.len().checked_add(additional) else {
            return Err(ctx.throw_oom());
        };
        if required <= self.text.capacity() {
            return Ok(());
        }
        let doubled = required.max(self.text.capacity().saturating_mul(2)).max(64);
        let charge = match ctx
            .runtime
            .allocate(|runtime| HeapCharge::new(&runtime.heap.ledger, doubled))
        {
            Ok(charge) => charge,
            Err(AllocError::Limit) => {
                let ledger = &ctx.heap().ledger;
                let ceiling = ledger.limit_bytes() - ledger.reserve_bytes();
                let room = ceiling.saturating_sub(ledger.used_bytes());
                ctx.charge_bytes(room.max(required))?
            }
            Err(error) => return Err(ctx.throw_alloc_error(error)),
        };
        if self
            .text
            .try_reserve_exact(charge.bytes() - self.text.len())
            .is_err()
        {
            return Err(ctx.throw_oom());
        }
        // The old buffer's charge goes now that the text has moved.
        self.charge = Some(charge);
        Ok(())
    }
}

/// Returns nanoseconds since the Unix epoch using the host's clock if
/// supplied. The clock runs host code, so a panic stops the script.
pub(crate) fn now_nanos(ctx: &mut ExecCtx<'_, '_>) -> JsResult<i128> {
    let now = ctx.runtime.vm.read_clock(|clock| clock.system_time())?;
    Ok(match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    })
}

/// Returns the current time in whole milliseconds since the epoch.
pub(crate) fn now_millis(ctx: &mut ExecCtx<'_, '_>) -> JsResult<f64> {
    Ok(now_nanos(ctx)?.div_euclid(1_000_000) as f64)
}

/// Rust data on a host object or function. Its `Drop` is the finalizer.
///
/// The finalizer runs when the collector finds the object unreachable or
/// when the engine drops. It may access only the data and what the data
/// owns because the same collection may have reclaimed any referenced
/// values. A panic in the finalizer or in `trace` stops the running script
/// and resumes in the host.
pub trait HostData: Send + 'static {
    /// Marks every JavaScript value held by the data. Call
    /// `value.trace(tracer)` for each value. Unmarked values can be
    /// collected. Trying to load them afterwards throws.
    ///
    /// This method runs only during marking, so it must not wait on a lock
    /// held across a call into the engine. The collector doesn't move
    /// cells.
    fn trace(&self, tracer: &Tracer<'_>) {
        let _ = tracer;
    }

    /// Defines the type's JavaScript name, shared methods and accessors, and
    /// how `new` creates an instance. A realm calls this once when it first
    /// creates an instance with [`Scope::new_host_object`] or the class
    /// with [`Scope::class`]. The default class has no members or
    /// constructor.
    ///
    /// [`Scope::new_host_object`]: crate::embed::Scope::new_host_object
    /// [`Scope::class`]: crate::embed::Scope::class
    fn class(class: &mut crate::embed::ClassBuilder<Self>)
    where
        Self: Sized,
    {
        let _ = class;
    }
}

/// A host data type's class in one realm.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HostClass {
    pub(crate) type_id: std::any::TypeId,
    pub(crate) prototype: ObjId,
    pub(crate) constructor: ObjId,
}

impl Trace for HostClass {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.prototype.trace(tracer);
        self.constructor.trace(tracer);
    }
}

/// A JavaScript value stored in host data. Store the value with
/// [`Scope::store`] and read it with [`Scope::load`]. Loading throws if the
/// value has been collected or belongs to another engine.
///
/// Host data must implement `Send`. This type implements `Send` but not
/// `Sync`. A host function's closure must be `Sync`, so it can't capture
/// this type:
///
/// ```compile_fail
/// use sandbolt_runtime::embed::{Engine};
///
/// let mut engine = Engine::new().unwrap();
/// engine.scope(|ctx| {
///     let object = ctx.new_object()?;
///     let stored = ctx.store(object);
///     ctx.new_raw_function("f", 0, move |ctx, _| {
///         let _copy = stored;
///         ctx.undefined()
///     })?;
///     Ok(())
/// });
/// ```
#[derive(Clone, Copy)]
pub struct Stored {
    value: Value,
    /// The engine's heap ID. The top byte counts how often the slot had
    /// been recycled when the value was stored. If the slot has since been
    /// recycled, it holds a different value even in the same generation.
    owner: u64,
    _not_sync: PhantomData<Cell<()>>,
}

impl Stored {
    /// Marks this value while tracing its host data. If the value was
    /// already collected, nothing is marked even if a new cell now occupies
    /// the same slot.
    pub fn trace(&self, tracer: &Tracer<'_>) {
        if let Some(recycled) = tracer.heap_id().count_in(self.owner)
            && tracer.heap().still_holds(self.value, recycled)
        {
            self.value.trace(tracer);
        }
    }
}

impl Trace for Stored {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.trace(tracer);
    }
}

impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored").finish_non_exhaustive()
    }
}

/// A cell holding a host object's data and heap charge.
pub(crate) trait HostCell: Send {
    fn data(&self) -> &dyn Any;
    fn data_mut(&mut self) -> &mut dyn Any;
    fn trace(&self, tracer: &Tracer<'_>);
    /// Drops the host value under its own panic handler and immediately
    /// records any panic in `first`. Then drops the engine's heap charge.
    fn release(self: Box<Self>, first: &mut Option<Box<dyn Any + Send>>);
}

struct HostCellInner<T> {
    value: T,
    // Fields drop in declaration order, so the charge outlives the data.
    _charge: CellCharge<T>,
}

struct CellCharge<T>(HeapLedger, PhantomData<fn() -> T>);

impl<T> Drop for CellCharge<T> {
    fn drop(&mut self) {
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::CellCharge);
        self.0.release_bytes(size_of::<[HostCellInner<T>; 1]>());
    }
}

impl<T: HostData> HostCell for [HostCellInner<T>; 1] {
    fn data(&self) -> &dyn Any {
        &self[0].value
    }

    fn data_mut(&mut self) -> &mut dyn Any {
        &mut self[0].value
    }

    fn trace(&self, tracer: &Tracer<'_>) {
        if let Err(payload) = crate::panics::host(|| self[0].value.trace(tracer)) {
            tracer.keep_panic(payload);
        }
    }

    fn release(self: Box<Self>, first: &mut Option<Box<dyn Any + Send>>) {
        let [HostCellInner { value, _charge }] = *self;
        if let Err(payload) = crate::panics::host(move || drop(value)) {
            crate::panics::keep_first(first, payload);
        }
        drop(_charge);
    }
}

/// Engine state of one type. The host owns it and it doesn't count against
/// the heap cap.
struct StateCell<T>(T);

impl<T: HostData> HostCell for StateCell<T> {
    fn data(&self) -> &dyn Any {
        &self.0
    }

    fn data_mut(&mut self) -> &mut dyn Any {
        &mut self.0
    }

    fn trace(&self, tracer: &Tracer<'_>) {
        if let Err(payload) = crate::panics::host(|| self.0.trace(tracer)) {
            tracer.keep_panic(payload);
        }
    }

    fn release(self: Box<Self>, first: &mut Option<Box<dyn Any + Send>>) {
        let StateCell(value) = *self;
        if let Err(payload) = crate::panics::host(move || drop(value)) {
            crate::panics::keep_first(first, payload);
        }
    }
}

/// Engine state with one value per type. Each collection traces it as a
/// root.
#[derive(Default)]
pub(crate) struct EngineState(Vec<Box<dyn HostCell>>);

impl EngineState {
    /// Replaces the state for `T` and returns the old state for the host to
    /// drop.
    pub(crate) fn set<T: HostData>(&mut self, state: T) -> Option<Box<dyn HostCell>> {
        let cell: Box<dyn HostCell> = Box::new(StateCell(state));
        match self.0.iter_mut().find(|cell| cell.data().is::<T>()) {
            Some(old) => Some(std::mem::replace(old, cell)),
            None => {
                self.0.push(cell);
                None
            }
        }
    }

    fn get<T: HostData>(&self) -> Option<&T> {
        self.0.iter().find_map(|cell| cell.data().downcast_ref())
    }

    fn get_mut<T: HostData>(&mut self) -> Option<&mut T> {
        self.0
            .iter_mut()
            .find_map(|cell| cell.data_mut().downcast_mut())
    }

    /// Drops each state under a separate panic handler and saves the first
    /// panic in `first`.
    pub(crate) fn clear(&mut self, first: &mut Option<Box<dyn Any + Send>>) {
        for cell in self.0.drain(..) {
            cell.release(first);
        }
    }
}

impl Trace for EngineState {
    fn trace(&self, tracer: &Tracer<'_>) {
        for cell in &self.0 {
            cell.trace(tracer);
        }
    }
}

/// Host data in its heap cell.
pub struct HostBox(Box<dyn HostCell>);

impl HostBox {
    /// Drops the host value under its own panic handler and immediately
    /// records any panic in `first`. Then drops the engine's heap charge.
    pub(crate) fn release(self, first: &mut Option<Box<dyn Any + Send>>) {
        self.0.release(first);
    }

    /// Charges and allocates a cell for `value`. On failure the value comes
    /// back, so an allocation retried after a collection can place it.
    fn new<T: HostData>(ledger: &HeapLedger, value: T) -> Result<Self, (AllocError, T)> {
        let bytes = size_of::<[HostCellInner<T>; 1]>();
        if let Err(error) = ledger.charge_bytes(bytes) {
            return Err((error, value));
        }
        let mut slot = Vec::new();
        if slot.try_reserve_exact(1).is_err() {
            ledger.release_bytes(bytes);
            return Err((AllocError::Allocator, value));
        }
        slot.push(HostCellInner {
            value,
            _charge: CellCharge(ledger.clone(), PhantomData),
        });
        let cell: Box<[HostCellInner<T>; 1]> = slot
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one boxed element"));
        Ok(Self(cell))
    }

    /// Moves `pending` into a new cell. Returns it if the charge or
    /// allocation fails.
    fn place<T: HostData>(ledger: &HeapLedger, pending: &mut Option<T>) -> AllocResult<Self> {
        let value = pending.take().expect("host data placed once");
        Self::new(ledger, value).map_err(|(error, value)| {
            *pending = Some(value);
            error
        })
    }

    fn get<T: HostData>(&self) -> Option<&T> {
        self.0.data().downcast_ref()
    }

    fn get_mut<T: HostData>(&mut self) -> Option<&mut T> {
        self.0.data_mut().downcast_mut()
    }
}

impl Trace for HostBox {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.0.trace(tracer);
    }
}

impl std::fmt::Debug for HostBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostBox(..)")
    }
}

/// The data of a host function made without any.
struct NoData;

impl HostData for NoData {}

/// The host data of a host object or function.
fn host_box(data: &ObjectData) -> Option<&HostBox> {
    match data {
        ObjectData::Embedder(data) => Some(data),
        ObjectData::HostFunction(function) => function.data.as_ref(),
        _ => None,
    }
}

fn host_box_mut(data: &mut ObjectData) -> Option<&mut HostBox> {
    match data {
        ObjectData::Embedder(data) => Some(data),
        ObjectData::HostFunction(function) => function.data.as_mut(),
        _ => None,
    }
}

/// What a host function receives besides the context.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct HostCall<'s> {
    /// The function being called.
    pub callee: Handle<'s>,
    /// `undefined` when the function is called with `new`.
    pub this: Handle<'s>,
    /// The arguments supplied by the caller.
    pub args: Args<'s>,
    /// `Some` when the function is called with `new`.
    pub new_target: Option<Handle<'s>>,
}

pub(crate) trait HostFn: Send + Sync + 'static {
    fn run<'s>(&self, scope: &mut Scope<'s>, call: HostCall<'s>) -> JsResult<Handle<'s>>;
}

/// Drops an object whose destructors run host code. A host function may
/// hold both a closure and data. Other host objects hold data. Each host
/// value drops under a separate panic handler so that the others can drop
/// outside any unwinding. The first panic is saved in `first`. The engine
/// owns the object itself and the cells' charges and drops them outside
/// those handlers.
pub(crate) fn release_host_object(mut object: JsObject, first: &mut Option<Box<dyn Any + Send>>) {
    let empty = ObjectData::Ordinary([Value::UNDEFINED; crate::object::ORDINARY_INLINE_PROPS]);
    let (callback, data) = match std::mem::replace(&mut object.data, empty) {
        ObjectData::HostFunction(mut function) => {
            let callback = std::mem::replace(&mut function.callback, Arc::new(Unset));
            (Some(callback), function.data.take())
        }
        ObjectData::Embedder(special) => (None, Some(special.payload)),
        other => {
            object.data = other;
            (None, None)
        }
    };
    drop(object);
    if let Some(callback) = callback
        && let Err(payload) = crate::panics::host(move || drop(callback))
    {
        crate::panics::keep_first(first, payload);
    }
    if let Some(data) = data {
        data.release(first);
    }
}

/// A closure of the scope and the call as a function's callback.
pub(crate) fn callback(
    run: impl for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>>
    + Send
    + Sync
    + 'static,
) -> impl HostFn {
    ScopedFn(run)
}

/// A placeholder callback during function creation. The real callback
/// replaces it before any script can reach the function, so the placeholder
/// is never called.
struct Unset;

impl HostFn for Unset {
    fn run<'s>(&self, _: &mut Scope<'s>, _: HostCall<'s>) -> JsResult<Handle<'s>> {
        unreachable!("a function's callback moves in as the function is made")
    }
}

/// A boxed host closure. The function created from it is charged for the
/// closure itself and any memory it holds that its creator counted.
pub(crate) struct BoxedFn {
    run: BoxedRun,
    bytes: usize,
    /// Whether to run the closure as engine code that makes its own host
    /// calls instead of running it as one host call.
    engine: bool,
}

type BoxedRun =
    Box<dyn for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>> + Send + Sync>;

impl BoxedFn {
    /// Boxes `run` and counts its size plus `held` bytes of additional
    /// memory. If `engine` is set, the closure runs as engine code.
    /// Otherwise it runs as one host call.
    pub(crate) fn new(
        run: impl for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
        held: usize,
        engine: bool,
    ) -> Self {
        let bytes = size_of_val(&run).saturating_add(held);
        Self {
            run: Box::new(run),
            bytes,
            engine,
        }
    }

    /// The heap bytes the box owns.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether the engine runs it as its own code.
    pub(crate) fn engine(&self) -> bool {
        self.engine
    }

    pub(crate) fn call<'s>(
        &self,
        scope: &mut Scope<'s>,
        call: HostCall<'s>,
    ) -> ScopedResult<Handle<'s>> {
        (self.run)(scope, call)
    }
}

impl HostFn for BoxedFn {
    fn run<'s>(&self, scope: &mut Scope<'s>, call: HostCall<'s>) -> JsResult<Handle<'s>> {
        (self.run)(scope, call).map_err(|error| error.0)
    }
}

#[cfg(any(test, feature = "internal"))]
struct InternalFn<F>(F);

#[cfg(any(test, feature = "internal"))]
impl<F> HostFn for InternalFn<F>
where
    F: for<'rt, 's> Fn(&mut ExecCtx<'rt, 's>, HostCall<'s>) -> JsResult<Handle<'s>>
        + Send
        + Sync
        + 'static,
{
    fn run<'s>(&self, scope: &mut Scope<'s>, call: HostCall<'s>) -> JsResult<Handle<'s>> {
        (self.0)(scope.engine_frame(), call)
    }
}

struct ScopedFn<F>(F);

impl<F> HostFn for ScopedFn<F>
where
    F: for<'s> Fn(&mut Scope<'s>, HostCall<'s>) -> ScopedResult<Handle<'s>> + Send + Sync + 'static,
{
    fn run<'s>(&self, scope: &mut Scope<'s>, call: HostCall<'s>) -> JsResult<Handle<'s>> {
        (self.0)(scope, call).map_err(|error| error.0)
    }
}

/// What a host function object holds.
pub struct HostFunctionData {
    callback: Arc<dyn HostFn>,
    /// Whether the engine created the function. Such functions run as
    /// engine code and only calls into host code count as host calls.
    engine: bool,
    pub(crate) realm: RealmId,
    /// The constructor's original prototype. Instances use it if
    /// `new.target` has none.
    pub(crate) prototype: Option<ObjId>,
    data: Option<HostBox>,
    /// Memory owned by the closure rather than the cell.
    _closure: HeapCharge,
}

impl Trace for HostFunctionData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.realm.trace(tracer);
        self.prototype.trace(tracer);
        self.data.trace(tracer);
    }
}

impl std::fmt::Debug for HostFunctionData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostFunctionData")
            .field("realm", &self.realm)
            .field("prototype", &self.prototype)
            .finish_non_exhaustive()
    }
}

/// Handles a return from host code run with a scope under the same rules as
/// a host function return. A panic is saved and stops the script. A stop
/// requested during the call also ends the script. Reporting a throw
/// without a pending exception raises a TypeError.
///
/// A normal return clears any exception the host didn't propagate and its
/// saved frames so they can't affect a later throw or call.
pub(crate) fn host_returned<T>(
    ctx: &mut ExecCtx<'_, '_>,
    returned: std::thread::Result<JsResult<T>>,
) -> JsResult<T> {
    let returned = match returned {
        Ok(returned) => returned,
        Err(payload) => {
            ctx.runtime.vm.interrupts.keep_panic(payload);
            return Err(Abrupt::Interrupted);
        }
    };
    if ctx.runtime.vm.interrupts.after_host() {
        ctx.take_exception();
        return Err(Abrupt::Interrupted);
    }
    match returned {
        Ok(value) => {
            ctx.discard_exception();
            Ok(value)
        }
        Err(Abrupt::Thrown) if ctx.pending_exception().is_none() => {
            Err(ctx.throw_type_error("host code threw without an exception"))
        }
        returned => returned,
    }
}

/// Calls the host function of `frame`.
pub(crate) fn call(ctx: &mut ExecCtx<'_, '_>, frame: CallFrame) -> JsResult<Value> {
    let ObjectData::HostFunction(data) = &ctx.heap().object(frame.callee).data else {
        unreachable!("a host frame without a host function")
    };
    // The clone lets the closure run while it holds the context, and lets it
    // reach itself again through JS.
    let callback = Arc::clone(&data.callback);
    let engine = data.engine;
    let base = frame.base as usize;
    let constructing = frame.new_target.is_some();
    let result = RootScope::new(ctx.runtime, frame.realm).run_scope(|scope| {
        let new_target = frame
            .new_target
            .map(|id| scope.engine_frame().root(Value::object(id)))
            .transpose()?;
        let call = HostCall {
            callee: Handle::at(base),
            this: Handle::at(base + 1),
            args: Args::new(base + 2, frame.arg_count as usize),
            new_target,
        };
        // A host's function is one host call, and the engine's own makes its
        // host calls itself.
        let returned = if engine {
            callback.run(scope, call)
        } else {
            let ran = crate::panics::host(|| callback.run(scope, call));
            scope.engine_frame().runtime.vm.interrupts.keep(ran)?
        };
        let ctx = scope.engine_frame();
        // A callback that went on after an engine fault ends here however
        // it returned. What it returned is a handle or an error, whose drop
        // runs no host code.
        if ctx.runtime.vm.interrupts.faulted() {
            return Err(Abrupt::Interrupted);
        }
        match returned {
            Ok(value) => {
                // A throw the closure caught and dropped ends with it.
                ctx.discard_exception();
                let value = ctx.get(value);
                if constructing && value.as_object().is_none() {
                    return Err(ctx.throw_type_error("a host constructor must return an object"));
                }
                Ok(value)
            }
            Err(Abrupt::Thrown) if ctx.pending_exception().is_none() => {
                Err(ctx.throw_type_error("a host function threw without an exception"))
            }
            Err(Abrupt::Thrown) => Err(Abrupt::Thrown),
            Err(Abrupt::Interrupted) => {
                ctx.runtime.vm.interrupts.raise();
                Err(Abrupt::Interrupted)
            }
        }
    });
    if ctx.runtime.vm.interrupts.after_host() {
        ctx.take_exception();
        return Err(Abrupt::Interrupted);
    }
    result
}

impl<'s> Scope<'s> {
    /// Creates a function that calls a Rust closure with the scope,
    /// receiver, arguments, and `new.target`. The `length` argument sets the
    /// function's `length` property. Use [`Scope::new_function`] for a
    /// closure that takes plain Rust values.
    ///
    /// ```
    /// use sandbolt_runtime::embed::Engine;
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let count = scope.new_raw_function("count", 0, |scope, call| scope.to_js(call.args.len()))?;
    ///     scope.define_global("count", count)
    /// }).unwrap();
    /// assert_eq!(engine.eval::<u32>("count(1, 2, 3)"), Ok(3));
    /// ```
    ///
    /// The collector cannot see into the closure. Keep the JavaScript values
    /// it needs in traced host data on the function, receiver, or engine.
    pub fn new_raw_function(
        &mut self,
        name: &str,
        length: u32,
        f: impl for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> ScopedResult<Handle<'s>> {
        // The closure waits in this frame until it moves in, so a function
        // that can't be made drops it here, the host's frame.
        self.new_callback_function(name, length, &mut Some(ScopedFn(f)), false)
    }

    /// Creates a function like `console.log` that runs as engine code and
    /// makes its own host calls.
    pub(crate) fn new_engine_function(
        &mut self,
        name: &str,
        length: u32,
        f: impl for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> ScopedResult<Handle<'s>> {
        self.new_callback_function(name, length, &mut Some(ScopedFn(f)), true)
    }

    /// Creates a function that runs `callback`. It takes the callback from
    /// its slot only after all fallible steps succeed. Set `engine` to run
    /// the function as engine code.
    pub(crate) fn new_callback_function(
        &mut self,
        name: &str,
        length: u32,
        callback: &mut Option<impl HostFn>,
        engine: bool,
    ) -> ScopedResult<Handle<'s>> {
        self.engine(|ctx| {
            let none = &mut None::<NoData>;
            let function = ctx.host_function(name, length, None, none, callback, 0, engine)?;
            ctx.install_callback(function, callback);
            Ok(function)
        })
    }

    /// Creates a function like [`Scope::new_raw_function`] and stores Rust
    /// data on the callee object.
    pub fn new_raw_function_with_data<T: HostData>(
        &mut self,
        name: &str,
        length: u32,
        data: T,
        f: impl for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> ScopedResult<Handle<'s>> {
        // The data and the closure wait in this frame until they move in.
        let (data, callback) = (&mut Some(data), &mut Some(ScopedFn(f)));
        self.engine(|ctx| {
            let function = ctx.host_function(name, length, None, data, callback, 0, false)?;
            ctx.install_callback(function, callback);
            Ok(function)
        })
    }

    /// Creates an instance for a host constructor and installs `data` last.
    /// If creation fails, dropping the host's data counts as a host call.
    /// The constructor belongs to the engine, so this method runs as engine
    /// code.
    pub(crate) fn new_instance_last<T: HostData>(
        &mut self,
        call: &HostCall<'s>,
        data: T,
    ) -> ScopedResult<Handle<'s>> {
        let mut data = Some(data);
        let made = self.engine_frame().new_instance_from(call, &mut data);
        if let Some(data) = data.take() {
            let dropped = crate::panics::host(move || drop(data));
            self.keep(dropped)?;
        }
        made.map_err(ScopedError)
    }

    /// Makes a function with the given prototype that can be called with `new`.
    /// In a constructor call `this` is `undefined` and the closure must return an object.
    pub fn new_constructor(
        &mut self,
        name: &str,
        length: u32,
        prototype: Handle<'s>,
        f: impl for<'a> Fn(&mut Scope<'a>, HostCall<'a>) -> ScopedResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> ScopedResult<Handle<'s>> {
        let callback = &mut Some(ScopedFn(f));
        self.engine(|ctx| ctx.host_constructor(name, length, prototype, callback, 0, false))
    }
}

impl<'s> ExecCtx<'_, 's> {
    /// Creates a function that calls `f`.
    ///
    /// The closure can't hold JavaScript values because the collector can't
    /// see inside it. Keep those values in host data on the function or on
    /// `this`. Store state shared by multiple functions on the engine.
    #[cfg(any(test, feature = "internal"))]
    pub fn new_function(
        &mut self,
        name: &str,
        length: u32,
        f: impl for<'rt, 'a> Fn(&mut ExecCtx<'rt, 'a>, HostCall<'a>) -> JsResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> JsResult<Handle<'s>> {
        let none = &mut None::<NoData>;
        let callback = &mut Some(InternalFn(f));
        let function = self.host_function(name, length, None, none, callback, 0, false)?;
        self.install_callback(function, callback);
        Ok(function)
    }

    /// Creates a function like [`ExecCtx::new_function`] and stores `data`
    /// on it. The closure can access the data through
    /// `ctx.host_data(call.callee)`.
    #[cfg(feature = "internal")]
    pub fn new_function_with_data<T: HostData>(
        &mut self,
        name: &str,
        length: u32,
        data: T,
        f: impl for<'rt, 'a> Fn(&mut ExecCtx<'rt, 'a>, HostCall<'a>) -> JsResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> JsResult<Handle<'s>> {
        let callback = &mut Some(InternalFn(f));
        let function =
            self.host_function(name, length, None, &mut Some(data), callback, 0, false)?;
        self.install_callback(function, callback);
        Ok(function)
    }

    /// Creates a function that calls `f` with or without `new`. Sets its
    /// `prototype` property to `prototype` and `prototype.constructor` to
    /// the function.
    ///
    /// With `new`, `f` receives `undefined` as `this` and must return an
    /// object. Returning anything else throws a TypeError.
    #[cfg(feature = "internal")]
    pub fn new_constructor(
        &mut self,
        name: &str,
        length: u32,
        prototype: Handle<'s>,
        f: impl for<'rt, 'a> Fn(&mut ExecCtx<'rt, 'a>, HostCall<'a>) -> JsResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> JsResult<Handle<'s>> {
        self.host_constructor(name, length, prototype, &mut Some(InternalFn(f)), 0, false)
    }

    pub(crate) fn host_constructor(
        &mut self,
        name: &str,
        length: u32,
        prototype: Handle<'s>,
        callback: &mut Option<impl HostFn>,
        owned: usize,
        engine: bool,
    ) -> JsResult<Handle<'s>> {
        let none = &mut None::<NoData>;
        let constructor =
            self.host_function(name, length, Some(prototype), none, callback, owned, engine)?;
        // The prototype may be a proxy whose trap sees the constructor, so
        // the callback is in place before anything outside can reach it.
        self.install_callback(constructor, callback);
        let key = Atom::get("constructor");
        self.define_with(prototype, key, constructor)?;
        Ok(constructor)
    }

    /// Creates a rooted function object with `data` but no callback yet.
    /// Taking `data` from its slot last leaves it with the caller if
    /// creation fails. The caller installs the callback with
    /// [`Self::install_callback`] once all its own fallible steps succeed.
    ///
    /// A callback of type `C` owns `owned` heap bytes in addition to its
    /// own size. Set `engine` to make this an engine function.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn host_function<T: HostData, C: HostFn>(
        &mut self,
        name: &str,
        length: u32,
        prototype: Option<Handle<'s>>,
        data: &mut Option<T>,
        _: &Option<C>,
        owned: usize,
        engine: bool,
    ) -> JsResult<Handle<'s>> {
        let realm = self.realm;
        let prototype = prototype.map(|proto| self.object_id(proto)).transpose()?;
        // The closure sits in an `Arc` with two counts beside it.
        let closure_bytes = size_of::<C>() + 2 * size_of::<usize>();
        let closure_bytes = closure_bytes.saturating_add(owned);
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let name = Value::string(alloc_fn_name(heap, name, prototype.is_some())?);
            let length = i32::try_from(length)
                .map_or_else(|_| Value::number(f64::from(length)), Value::int32);
            let realm_data = heap.realm(realm);
            let (shape, props, flags) = match prototype {
                None => (
                    realm_data.native_fn_shape,
                    PropSlots::two(length, name),
                    ObjectFlags::EXTENSIBLE,
                ),
                Some(prototype) => {
                    let mut props = PropSlots::new();
                    props.try_reserve_exact(&heap.ledger, 3)?;
                    for value in [Value::object(prototype), length, name] {
                        props.push_reserved(value);
                    }
                    let flags = ObjectFlags::EXTENSIBLE | ObjectFlags::IS_CONSTRUCTOR;
                    (realm_data.ctor_shape, props, flags)
                }
            };
            heap.objects.try_reserve_slot(&heap.ledger)?;
            let function = TrackedBox::new(
                &heap.ledger,
                HostFunctionData {
                    callback: Arc::new(Unset),
                    engine,
                    realm,
                    prototype,
                    data: None,
                    _closure: HeapCharge::new(&heap.ledger, closure_bytes)?,
                },
            )?;
            let data = ObjectKind::HostFunction(function);
            Ok(heap
                .objects
                .insert_reserved(JsObject::new(shape, props, flags, data)))
        })?;
        let function = self.root(Value::object(id))?;
        if data.is_some() {
            // The data goes in last, so nothing after it can fail and drop it.
            self.allocate(|runtime| {
                let object = runtime
                    .heap
                    .objects
                    .write(id)
                    .expect("a function just made");
                let ObjectData::HostFunction(function) = &mut object.data else {
                    unreachable!("a function just made")
                };
                function.data = Some(HostBox::place(&runtime.heap.ledger, data)?);
                Ok(())
            })?;
        }
        Ok(function)
    }

    /// Moves `callback` into the function created by
    /// [`Self::host_function`] before its first call. This step can't fail,
    /// so the caller saves it until all fallible steps have succeeded.
    pub(crate) fn install_callback(
        &mut self,
        function: Handle<'s>,
        callback: &mut Option<impl HostFn>,
    ) {
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::Registration);
        let Some(id) = self.get(function).as_object() else {
            return;
        };
        if let Some(object) = self.runtime.heap.objects.write(id)
            && let ObjectData::HostFunction(data) = &mut object.data
            && let Some(callback) = callback.take()
        {
            data.callback = Arc::new(callback);
        }
    }

    /// An object with `proto` as its prototype, or none, that carries `data`.
    pub fn new_host_object<T: HostData>(
        &mut self,
        proto: Option<Handle<'s>>,
        data: T,
    ) -> JsResult<Handle<'s>> {
        self.new_host_object_from(proto, &mut Some(data))
    }

    /// Creates an object like [`Self::new_host_object`] but takes `data`
    /// from its slot last so the caller keeps it if creation fails.
    pub(crate) fn new_host_object_from<T: HostData>(
        &mut self,
        proto: Option<Handle<'s>>,
        data: &mut Option<T>,
    ) -> JsResult<Handle<'s>> {
        let proto = proto.map(|proto| self.object_id(proto)).transpose()?;
        self.host_object(proto, data)
    }

    /// Creates a function for `callback` without installing the callback
    /// yet. Once all fallible steps succeed, the caller uses
    /// [`Self::install_callback`] to move it in. Set `engine` to make this
    /// an engine function.
    pub(crate) fn unset_function(
        &mut self,
        name: &str,
        length: u32,
        callback: &Option<impl HostFn>,
        engine: bool,
    ) -> JsResult<Handle<'s>> {
        let none = &mut None::<NoData>;
        self.host_function(name, length, None, none, callback, 0, engine)
    }

    /// Creates a function that runs the boxed closure `f`. Supplying a
    /// `prototype` makes it a constructor. The function is charged for the
    /// closure and takes it from its slot only after all fallible steps
    /// succeed.
    pub(crate) fn boxed_function(
        &mut self,
        name: &str,
        length: u32,
        prototype: Option<Handle<'s>>,
        f: &mut Option<BoxedFn>,
    ) -> JsResult<Handle<'s>> {
        let boxed = f.as_ref().expect("a closure to install");
        let (owned, engine) = (boxed.bytes(), boxed.engine());
        if let Some(prototype) = prototype {
            return self.host_constructor(name, length, prototype, f, owned, engine);
        }
        let none = &mut None::<NoData>;
        let function = self.host_function(name, length, None, none, f, owned, engine)?;
        self.install_callback(function, f);
        Ok(function)
    }

    /// Creates a host instance containing `data`. With `new`, the prototype
    /// is `new.target.prototype` if that's an object. Otherwise the
    /// instance falls back to the constructor's original prototype and then
    /// to `Object.prototype`, just as a built-in class falls back to its
    /// own prototype. Without `new`, the instance uses the constructor's
    /// prototype.
    pub fn new_instance<T: HostData>(
        &mut self,
        call: &HostCall<'s>,
        data: T,
    ) -> JsResult<Handle<'s>> {
        self.new_instance_from(call, &mut Some(data))
    }

    /// Creates an instance like [`Self::new_instance`] but takes `data`
    /// from its slot last so the caller keeps it if creation fails.
    pub(crate) fn new_instance_from<T: HostData>(
        &mut self,
        call: &HostCall<'s>,
        data: &mut Option<T>,
    ) -> JsResult<Handle<'s>> {
        let from_target = match call.new_target {
            Some(new_target) => {
                get_property(self, new_target, PropKey::atom(Atom::PROTOTYPE))?.as_object()
            }
            None => None,
        };
        let proto = from_target.unwrap_or_else(|| {
            let callee = self.get(call.callee).as_object();
            let own = callee.and_then(|id| match &self.heap().object(id).data {
                ObjectData::HostFunction(function) => function.prototype,
                _ => None,
            });
            own.unwrap_or(self.realm().object_proto)
        });
        let proto = self.root(Value::object(proto))?;
        let proto = self.object_id(proto)?;
        self.host_object(Some(proto), data)
    }

    /// An object with the data taken from `data` as the last step, so an
    /// object that can't be made leaves it with whoever passed it. `proto`
    /// must be rooted.
    fn host_object<T: HostData>(
        &mut self,
        proto: Option<ObjId>,
        data: &mut Option<T>,
    ) -> JsResult<Handle<'s>> {
        // The root comes first, so nothing after the data moves in can fail.
        let root = self.mut_root(Value::UNDEFINED)?;
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let shape = heap.empty_shape(proto)?;
            heap.objects.try_reserve_slot(&heap.ledger)?;
            let data = HostBox::place(&heap.ledger, data)?;
            Ok(heap.objects.insert_reserved(JsObject::new(
                shape,
                PropSlots::new(),
                ObjectFlags::EXTENSIBLE,
                ObjectKind::Embedder(data),
            )))
        })?;
        self.set(&root, Value::object(id));
        Ok(root.handle())
    }

    pub(crate) fn try_host_data<T: HostData>(&self, object: Handle<'s>) -> Option<&T> {
        let id = self.get(object).as_object()?;
        host_box(&self.heap().object(id).data).and_then(HostBox::get)
    }

    /// Borrows the data of a host object or function. Throws a TypeError if
    /// `object` holds no `T`.
    pub fn host_data<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<&T> {
        let id = self.host_data_id::<T>(object)?;
        Ok(self.host_data_at(id))
    }

    /// Mutably borrows the data of a host object or function. Throws a
    /// TypeError if `object` holds no `T`. The borrow ends before the next
    /// call into JavaScript.
    pub fn host_data_mut<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<&mut T> {
        let id = self.host_data_id::<T>(object)?;
        Ok(self.host_data_at_mut(id))
    }

    /// Borrows the `T` in the object found by [`Self::host_data_id`].
    pub(crate) fn host_data_at<T: HostData>(&self, id: ObjId) -> &T {
        let data = host_box(&self.heap().object(id).data).and_then(HostBox::get);
        data.expect("checked host data")
    }

    /// Mutably borrows the `T` in the object found by
    /// [`Self::host_data_id`].
    pub(crate) fn host_data_at_mut<T: HostData>(&mut self, id: ObjId) -> &mut T {
        let object = self
            .runtime
            .heap
            .objects
            .write(id)
            .expect("checked host data");
        let data = host_box_mut(&mut object.data).and_then(HostBox::get_mut);
        data.expect("checked host data")
    }

    /// The object `object` names when it holds a `T`, or a TypeError.
    pub(crate) fn host_data_id<T: HostData>(&mut self, object: Handle<'s>) -> JsResult<ObjId> {
        let holds = |id: ObjId| {
            host_box(&self.heap().object(id).data).is_some_and(|data| data.get::<T>().is_some())
        };
        match self.get(object).as_object() {
            Some(id) if holds(id) => Ok(id),
            _ => Err(self.throw_type_error("the object holds no host data of this type")),
        }
    }

    /// Returns the engine state of type `T` set by `Engine::set_state`.
    pub fn state<T: HostData>(&self) -> Option<&T> {
        self.heap().state.get()
    }

    /// Mutably borrows the engine state of type `T`. The borrow ends before
    /// the next call into JavaScript.
    pub fn state_mut<T: HostData>(&mut self) -> Option<&mut T> {
        self.runtime.heap.state.get_mut()
    }

    /// Clears the pending exception and its saved frames when host code
    /// returns normally without propagating a throw. This applies wherever
    /// host code returns to the engine, including host functions,
    /// [`host_returned`], and scopes or readers that use `Scope::end`.
    pub(crate) fn discard_exception(&mut self) {
        self.take_exception();
        self.runtime.vm.thrown_frames.clear();
    }

    /// Stores `value` for use in host data.
    pub fn store(&self, value: Handle<'s>) -> Stored {
        let value = self.get(value);
        Stored {
            value,
            owner: self.heap().id.with_count(self.heap().recycled(value)),
            _not_sync: PhantomData,
        }
    }

    /// Loads the value held by `stored`. Throws a TypeError if the value
    /// has been collected or belongs to another engine.
    pub fn load(&mut self, stored: Stored) -> JsResult<Handle<'s>> {
        let Some(recycled) = self.heap().id.count_in(stored.owner) else {
            return Err(self.throw_type_error("the value belongs to another engine"));
        };
        if !self.heap().still_holds(stored.value, recycled) {
            return Err(self.throw_type_error("the value has been collected"));
        }
        self.root(stored.value)
    }

    /// Charges `bytes` of host memory against the heap cap. If the
    /// allocation reaches the cap, the engine collects garbage first. The
    /// charge lasts until the [`HeapCharge`] drops.
    pub fn charge_bytes(&mut self, bytes: usize) -> JsResult<HeapCharge> {
        self.allocate(|runtime| HeapCharge::new(&runtime.heap.ledger, bytes))
    }

    /// Defines `object[name]` as a writable, configurable, non-enumerable
    /// data property like a built-in method.
    pub fn define(&mut self, object: Handle<'s>, name: &str, value: Handle<'s>) -> JsResult<()> {
        let key = self.intern_str(name)?;
        self.define_with(object, key, value)
    }

    /// Defines a global as [`ExecCtx::define`] does.
    pub fn define_global(&mut self, name: &str, value: Handle<'s>) -> JsResult<()> {
        let global = self.root(Value::object(self.realm().global_object))?;
        self.define(global, name, value)
    }

    fn define_with(
        &mut self,
        object: Handle<'s>,
        key: crate::atom::PropKey,
        value: Handle<'s>,
    ) -> JsResult<()> {
        let desc = PropertyDescriptor {
            value: Some(value),
            writable: Some(true),
            enumerable: Some(false),
            configurable: Some(true),
            ..PropertyDescriptor::default()
        };
        if define_own_property(self, object, key, desc)? {
            Ok(())
        } else {
            Err(self.throw_type_error("cannot define the property"))
        }
    }
}
