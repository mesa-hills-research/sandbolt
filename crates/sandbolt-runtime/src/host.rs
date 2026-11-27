//! Functions and objects the host defines.
//!
//! A host function is a Rust closure that the engine calls like any other
//! function. It gets `this`, the arguments and `new.target`, and it can call
//! back into JS. The closure runs on the slow call path, and a panic in it
//! stops the script and resumes in the host once the engine has unwound.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use crate::atom::Atom;
use crate::builtins::alloc_fn_name;
use crate::gc::{Trace, Tracer};
use crate::ledger::{HeapCharge, TrackedBox};
use crate::object::{JsObject, ObjectData, ObjectFlags, PropSlots};
use crate::ops::property::{PropertyDescriptor, define_own_property};
use crate::root::{Args, ExecCtx, Handle, RootScope};
use crate::value::{Abrupt, JsResult, ObjId, RealmId, Value};
use crate::vm::CallFrame;

/// What a host function receives besides the context.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct HostCall<'s> {
    /// The function being called.
    pub callee: Handle<'s>,
    /// `undefined` when the function is called with `new`.
    pub this: Handle<'s>,
    pub args: Args<'s>,
    /// `Some` when the function is called with `new`.
    pub new_target: Option<Handle<'s>>,
}

/// The closure behind a host function, as the engine stores it.
pub type HostFn = dyn for<'rt, 's> Fn(&mut ExecCtx<'rt, 's>, HostCall<'s>) -> JsResult<Handle<'s>>
    + Send
    + Sync
    + 'static;

/// What a host function object holds.
pub struct HostFunctionData {
    pub(crate) callback: Arc<HostFn>,
    pub(crate) realm: RealmId,
    /// The prototype a constructor was made with, which its instances fall
    /// back to when `new.target` has none.
    pub(crate) prototype: Option<ObjId>,
    /// The closure's own memory, which the cell doesn't hold.
    _closure: HeapCharge,
}

impl Trace for HostFunctionData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.realm.trace(tracer);
        self.prototype.trace(tracer);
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

/// Calls the host function of `frame`.
pub(crate) fn call(ctx: &mut ExecCtx<'_, '_>, frame: CallFrame) -> JsResult<Value> {
    let ObjectData::HostFunction(data) = &ctx.heap().object(frame.callee).data else {
        unreachable!("a host frame without a host function")
    };
    // The clone lets the closure run while it holds the context, and lets it
    // reach itself again through JS.
    let callback = Arc::clone(&data.callback);
    let base = frame.base as usize;
    let constructing = frame.new_target.is_some();
    let result = RootScope::new(ctx.runtime, frame.realm).run(|ctx| {
        let new_target = frame
            .new_target
            .map(|id| ctx.root(Value::object(id)))
            .transpose()?;
        let call = HostCall {
            callee: Handle::at(base),
            this: Handle::at(base + 1),
            args: Args::new(base + 2, frame.arg_count as usize),
            new_target,
        };
        match catch_unwind(AssertUnwindSafe(|| callback(ctx, call))) {
            Ok(Ok(value)) => {
                let value = ctx.get(value);
                if constructing && value.as_object().is_none() {
                    return Err(ctx.throw_type_error("a host constructor must return an object"));
                }
                Ok(value)
            }
            Ok(Err(Abrupt::Thrown)) if ctx.pending_exception().is_none() => {
                Err(ctx.throw_type_error("a host function threw without an exception"))
            }
            Ok(Err(Abrupt::Thrown)) => Err(Abrupt::Thrown),
            Ok(Err(Abrupt::Interrupted)) => {
                ctx.runtime.vm.interrupts.raise();
                Err(Abrupt::Interrupted)
            }
            Err(payload) => {
                ctx.runtime.vm.interrupts.keep_panic(payload);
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

impl<'s> ExecCtx<'_, 's> {
    /// A function that runs `f` when called.
    ///
    /// The closure can't hold JS values, since the collector can't see into
    /// it. Values a function needs go in host data on the function or on
    /// `this`, and state shared by many functions goes on the engine.
    pub fn new_function(
        &mut self,
        name: &str,
        length: u32,
        f: impl for<'rt, 'a> Fn(&mut ExecCtx<'rt, 'a>, HostCall<'a>) -> JsResult<Handle<'a>>
        + Send
        + Sync
        + 'static,
    ) -> JsResult<Handle<'s>> {
        let bytes = size_of_val(&f);
        self.host_function(name, length, None, Arc::new(f), bytes)
    }

    /// A function that runs `f` when called, with or without `new`, and
    /// whose `prototype` is `prototype`. `prototype.constructor` becomes the
    /// function.
    ///
    /// Called with `new`, `f` gets `this` as `undefined` and must return an
    /// object, or the call throws a TypeError.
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
        let bytes = size_of_val(&f);
        let constructor = self.host_function(name, length, Some(prototype), Arc::new(f), bytes)?;
        let key = Atom::get("constructor");
        self.define_with(prototype, key, constructor)?;
        Ok(constructor)
    }

    fn host_function(
        &mut self,
        name: &str,
        length: u32,
        prototype: Option<Handle<'s>>,
        callback: Arc<HostFn>,
        closure_bytes: usize,
    ) -> JsResult<Handle<'s>> {
        let realm = self.realm;
        let prototype = prototype.map(|proto| self.object_id(proto)).transpose()?;
        // The closure sits in an `Arc` with two counts beside it.
        let closure_bytes = closure_bytes + 2 * size_of::<usize>();
        let id = self.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let name = Value::string(alloc_fn_name(heap, name, prototype.is_some())?);
            let length = Value::int32(i32::try_from(length).unwrap_or(i32::MAX));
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
            let data = HostFunctionData {
                callback: Arc::clone(&callback),
                realm,
                prototype,
                _closure: HeapCharge::new(&heap.ledger, closure_bytes)?,
            };
            let data = ObjectData::HostFunction(TrackedBox::new(&heap.ledger, data)?);
            Ok(heap.objects.insert_reserved(JsObject {
                shape,
                props,
                flags,
                data,
            }))
        })?;
        self.root(Value::object(id))
    }

    /// Defines `object[name]` as a writable, configurable, non-enumerable
    /// data property, as built-in methods are.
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
