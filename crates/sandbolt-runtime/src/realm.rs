use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use crate::EngineLimits;
use crate::arena::ArenaItem;
use crate::atom::{Atom, PropKey};
use crate::builtins::string_re::LegacyRegExpState;
use crate::gc::{Trace, Tracer};
use crate::heap::Heap;
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedBox, TrackedDeque, TrackedVec};
use crate::object::{
    ArrayData, AsyncWait, ErrorData, ErrorKind, NativeFunctionData, ObjectData, ObjectFlags,
    ObjectKind, PropSlots,
};
use crate::payloads::{WaitResult, Wakes};
use crate::root::{Args, ExecCtx, Handle, RootScope};
use crate::shape::{PropFlags, Shape, ShapeProp};
use crate::string::JsString;
use crate::value::*;
use crate::vm::{Job, VmState};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeFnId(pub u16);
impl NativeFnId {
    pub const UNIMPLEMENTED: Self = Self(u16::MAX);
    pub(crate) const OBJECT_VALUE_OF: Self = Self(0xfff0);
    pub(crate) const OBJECT_TO_STRING: Self = Self(0xfff1);
    pub(crate) const WRAPPER_VALUE_OF: Self = Self(0xfff2);
    pub(crate) const WRAPPER_TO_STRING: Self = Self(0xfff3);
    pub(crate) const EMPTY: Self = Self(0xfff4);
}

/// The number of `NativeFnId`s an embedder's [`Runtime::set_native_dispatch`]
/// table may use, `0x0000..=0x0FFF`. The built-ins own the ids above.
pub const HOST_NATIVE_LIMIT: u16 = 0x1000;

pub type NativeFn = for<'rt, 's> fn(&mut ExecCtx<'rt, 's>, Handle<'s>, Args<'s>) -> JsResult<Value>;

#[derive(Clone, Copy, Debug)]
pub(crate) struct EmergencyError {
    pub object: ObjId,
    shape: ShapeId,
}

impl EmergencyError {
    fn new(heap: &mut Heap, proto: ObjId, kind: ErrorKind, text: &str) -> AllocResult<Self> {
        let message = JsString::from_str(&heap.ledger, text)?;
        let message = Value::string(heap.strings.insert(&heap.ledger, message)?);
        let data = TrackedBox::new(
            &heap.ledger,
            ErrorData {
                kind,
                message,
                stack: Value::UNDEFINED,
                frames: TrackedVec::new(),
            },
        )?;
        let shape = heap.shapes.insert(
            &heap.ledger,
            Shape::build(
                &heap.ledger,
                Some(proto),
                1,
                [ShapeProp {
                    key: PropKey::atom(Atom::MESSAGE),
                    flags: PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
                }]
                .into_iter(),
                0,
                false,
            )?,
        )?;
        let props = PropSlots::one(message);
        let object = heap.objects.insert(
            &heap.ledger,
            crate::object::JsObject::new(
                shape,
                props,
                ObjectFlags::EXTENSIBLE | ObjectFlags::EMERGENCY,
                ObjectKind::Error(data),
            ),
        )?;
        Ok(Self { object, shape })
    }

    pub(crate) fn prepare(self, heap: &mut Heap) -> Value {
        let object = heap.objects.write(self.object).unwrap();
        let ObjectData::Error(error) = &mut object.data else {
            unreachable!()
        };
        let message = error.message;
        error.stack = Value::UNDEFINED;
        error.frames = TrackedVec::new();
        // Each realm retains one emergency object with its original shape and message.
        object.props_mut().clear();
        object.props_mut().push_reserved(message);
        object.shape = self.shape;
        object.flags = ObjectFlags::EXTENSIBLE | ObjectFlags::EMERGENCY;
        Value::object(self.object)
    }
}

impl Trace for EmergencyError {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.object.trace(tracer);
        self.shape.trace(tracer);
    }
}

macro_rules! intrinsics {
    ($object:ident, $internal_error:ident, $range_error:ident, $array:ident, $iterator:ident, $async_iterator:ident; $(($proto:ident, $ctor:ident, $parent:ident)),+ $(,)?) => {
        #[derive(Debug)]
        pub struct Realm {
            pub global_object: ObjId,
            pub object_proto: ObjId,
            pub object_ctor: ObjId,
            pub function_proto: ObjId,
            pub function_ctor: ObjId,
            pub throw_type_error: ObjId,
            pub(crate) legacy_function: Option<crate::builtins::core::LegacyFunctionProperties>,
            $( pub $proto: ObjId, pub $ctor: ObjId, )+
            pub array_iterator_proto: ObjId,
            pub string_iterator_proto: ObjId,
            pub regexp_string_iterator_proto: ObjId,
            pub iterator_helper_proto: ObjId,
            pub iterator_wrap_proto: ObjId,
            pub async_from_sync_iterator_proto: ObjId,
            pub for_in_iterator_proto: ObjId,
            /// The original `Array.prototype.toString`, which is also
            /// `%TypedArray%.prototype.toString`, once the built-ins define it.
            pub(crate) array_to_string: Value,
            pub std_array_prototype_intact: bool,
            /// Whether %RegExp.prototype% and %RegExp% are as the realm built them, so
            /// the RegExp builtins may skip spec steps no script could observe.
            pub(crate) std_regexp_intact: bool,
            pub(crate) callsite_proto: ObjId,
            pub(crate) error_stack_limit: Value,
            pub(crate) error_prepare_stack: Value,
            /// The engine time when the realm was made, which
            /// `performance.now` counts from.
            pub time_origin: Duration,
            /// The wall time when the realm was made, in milliseconds since
            /// the epoch, for `performance.timeOrigin`.
            pub time_origin_epoch_ms: f64,
            pub(crate) oom_error: EmergencyError,
            pub(crate) stack_error: EmergencyError,
            pub(crate) native_fn_shape: ShapeId,
            pub(crate) ctor_proto_shape: Option<ShapeId>,
            pub(crate) ctor_shape: ShapeId,
            pub(crate) regexp_shape: Option<ShapeId>,
            pub(crate) regexp_result_shapes: [Option<ShapeId>; 2],
            pub(crate) legacy_regexp: LegacyRegExpState,
            #[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
            pub(crate) intl_legacy: Option<SymId>,
            pub(crate) null_proto_shape: Option<ShapeId>,
            uri_error: Option<(ShapeId, StrId)>,
            /// The objects of built-in families created on first use, indexed by
            /// [`crate::builtins::family::Intrinsic`]. It stays empty until the
            /// first family is created and grows to cover the families created since.
            pub(crate) lazy: TrackedVec<Value>,
            /// The prototype and constructor of each host data type that
            /// has made an object or class here.
            pub(crate) host_classes: TrackedVec<crate::host::HostClass>,
        }

        impl Trace for Realm {
            fn trace(&self, tracer: &Tracer<'_>) {
                self.global_object.trace(tracer);
                self.object_proto.trace(tracer);
                self.object_ctor.trace(tracer);
                self.function_proto.trace(tracer);
                self.function_ctor.trace(tracer);
                self.throw_type_error.trace(tracer);
                self.legacy_function.trace(tracer);
                $( self.$proto.trace(tracer); self.$ctor.trace(tracer); )+
                self.array_iterator_proto.trace(tracer);
                self.string_iterator_proto.trace(tracer);
                self.regexp_string_iterator_proto.trace(tracer);
                self.iterator_helper_proto.trace(tracer);
                self.iterator_wrap_proto.trace(tracer);
                self.async_from_sync_iterator_proto.trace(tracer);
                self.for_in_iterator_proto.trace(tracer);
                self.array_to_string.trace(tracer);
                self.callsite_proto.trace(tracer);
                self.error_stack_limit.trace(tracer);
                self.error_prepare_stack.trace(tracer);
                self.oom_error.trace(tracer);
                self.stack_error.trace(tracer);
                self.native_fn_shape.trace(tracer);
                self.ctor_proto_shape.trace(tracer);
                self.ctor_shape.trace(tracer);
                self.regexp_shape.trace(tracer);
                self.regexp_result_shapes.trace(tracer);
                self.legacy_regexp.trace(tracer);
                #[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
                self.intl_legacy.trace(tracer);
                self.null_proto_shape.trace(tracer);
                if let Some((shape, message)) = self.uri_error {
                    shape.trace(tracer);
                    message.trace(tracer);
                }
                for value in self.lazy.iter() {
                    value.trace(tracer);
                }
                for class in self.host_classes.iter() {
                    class.trace(tracer);
                }
            }
        }

        fn bootstrap(heap: &mut Heap, keep_building: bool) -> AllocResult<RealmId> {
            heap.realms.try_reserve_slot(&heap.ledger)?;
            let ordinary = ObjectFlags::EXTENSIBLE;
            let proto = ordinary | ObjectFlags::IS_PROTOTYPE;
            let $object = heap.insert_object(None, proto | ObjectFlags::IMMUTABLE_PROTO, ObjectKind::Ordinary)?;
            let function_proto = heap.insert_object(Some($object), proto, ObjectKind::Ordinary)?;
            let native_fn_shape = heap.shapes.insert(
                &heap.ledger,
                Shape::build(
                    &heap.ledger,
                    Some(function_proto),
                    2,
                    [
                        ShapeProp { key: PropKey::atom(Atom::LENGTH), flags: PropFlags::CONFIGURABLE },
                        ShapeProp { key: PropKey::atom(Atom::NAME), flags: PropFlags::CONFIGURABLE },
                    ].into_iter(),
                    0,
                    false,
                )?,
            )?;
            let ctor_proto_shape = if keep_building {
                None
            } else {
                Some(heap.shapes.insert(
                    &heap.ledger,
                    Shape::build(
                        &heap.ledger,
                        Some(function_proto),
                        1,
                        [ShapeProp { key: PropKey::atom(Atom::PROTOTYPE), flags: PropFlags::default() }].into_iter(),
                        0,
                        false,
                    )?,
                )?)
            };
            let ctor_shape = heap.shapes.insert(
                &heap.ledger,
                Shape::build(
                    &heap.ledger,
                    Some(function_proto),
                    3,
                    [
                        ShapeProp { key: PropKey::atom(Atom::PROTOTYPE), flags: PropFlags::default() },
                        ShapeProp { key: PropKey::atom(Atom::LENGTH), flags: PropFlags::CONFIGURABLE },
                        ShapeProp { key: PropKey::atom(Atom::NAME), flags: PropFlags::CONFIGURABLE },
                    ].into_iter(),
                    0,
                    false,
                )?,
            )?;
            let throw_type_error = heap.insert_object(Some(function_proto), ObjectFlags::default(), ObjectKind::Ordinary)?;
            let global_object = heap.insert_object(Some($object), ordinary, ObjectKind::Ordinary)?;
            $( let $proto = heap.insert_object(Some($parent), proto, ObjectKind::Ordinary)?; )+
            let array_iterator_proto = heap.insert_object(Some($iterator), proto, ObjectKind::Ordinary)?;
            let string_iterator_proto = heap.insert_object(Some($iterator), proto, ObjectKind::Ordinary)?;
            let regexp_string_iterator_proto = heap.insert_object(Some($iterator), proto, ObjectKind::Ordinary)?;
            let iterator_helper_proto = heap.insert_object(Some($iterator), proto, ObjectKind::Ordinary)?;
            let iterator_wrap_proto = heap.insert_object(Some($iterator), proto, ObjectKind::Ordinary)?;
            let async_from_sync_iterator_proto = heap.insert_object(Some($async_iterator), proto, ObjectKind::Ordinary)?;
            let for_in_iterator_proto = heap.insert_object(Some($object), proto, ObjectKind::Ordinary)?;
            let callsite_proto = heap.insert_object(Some($object), proto, ObjectKind::Ordinary)?;
            let oom_error = EmergencyError::new(heap, $internal_error, ErrorKind::Internal, "out of memory")?;
            let stack_error = EmergencyError::new(heap, $range_error, ErrorKind::Range, "Maximum call stack size exceeded")?;
            // The runtime sets the time origin once the realm exists.
            let time_origin = Duration::ZERO;
            let time_origin_epoch_ms = 0.0;

            // Constructor identity is installed after the realm has an ID.
            let realm = heap.realms.insert_reserved(Realm {
                global_object, object_proto: $object, object_ctor: function_proto, function_proto, function_ctor: function_proto,
                throw_type_error,
                legacy_function: None,
                $( $proto, $ctor: function_proto, )+
                array_iterator_proto,
                string_iterator_proto,
                regexp_string_iterator_proto,
                iterator_helper_proto,
                iterator_wrap_proto,
                async_from_sync_iterator_proto,
                for_in_iterator_proto,
                array_to_string: Value::UNDEFINED,
                std_array_prototype_intact: true,
                std_regexp_intact: true,
                callsite_proto,
                error_stack_limit: Value::int32(10),
                error_prepare_stack: Value::UNDEFINED,
                time_origin,
                time_origin_epoch_ms,
                oom_error, stack_error,
                native_fn_shape, ctor_proto_shape, ctor_shape,
                regexp_shape: None, regexp_result_shapes: [None; 2], null_proto_shape: None,
                legacy_regexp: LegacyRegExpState::new(),
                #[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
                intl_legacy: None,
                uri_error: None,
                lazy: TrackedVec::new(),
                host_classes: TrackedVec::new(),
            });
            let prev_building = heap.building_shapes;
            heap.building_shapes = true;
            let constructors = (|| {
                let data = native_payload(realm, NativeFnId::EMPTY);
                heap.objects.write(function_proto).unwrap().set_kind(&heap.ledger, data)?;
                let data = native_payload(realm, crate::builtins::core::THROW_TYPE_ERROR);
                heap.objects.write(throw_type_error).unwrap().set_kind(&heap.ledger, data)?;
                let empty = JsString::from_str(&heap.ledger, "")?;
                let empty = Value::string(heap.strings.insert(&heap.ledger, empty)?);
                install_property(heap, throw_type_error, PropKey::atom(Atom::LENGTH), PropFlags::default(), Value::int32(0))?;
                install_property(heap, throw_type_error, PropKey::atom(Atom::NAME), PropFlags::default(), empty)?;
                let data = TrackedBox::new(&heap.ledger, ArrayData { elements: TrackedVec::new(), length: 0, length_writable: true, realm })?;
                let array = heap.objects.write($array).unwrap();
                array.flags |= ObjectFlags::IS_EXOTIC | ObjectFlags::FAST_ARRAY;
                array.set_kind(&heap.ledger, ObjectKind::Array(data))?;
                let ctor_init_shape = ctor_proto_shape.unwrap_or(ctor_shape);
                let init_empty = ctor_proto_shape.is_none().then_some(empty);
                let object_ctor = bootstrap_ctor(heap, realm, ctor_init_shape, init_empty, $object)?;
                let function_ctor = bootstrap_ctor(heap, realm, ctor_init_shape, init_empty, function_proto)?;
                $( let $ctor = bootstrap_ctor(heap, realm, ctor_init_shape, init_empty, $proto)?; )+
                let record = heap.realms.write(realm).unwrap();
                record.object_ctor = object_ctor;
                record.function_ctor = function_ctor;
                $( record.$ctor = $ctor; )+
                bootstrap_methods(heap, realm)?;
                Ok(())
            })();
            if !keep_building && !prev_building {
                heap.finish_bootstrap_shapes();
            }
            if let Err(error) = constructors {
                if keep_building && !prev_building {
                    heap.finish_bootstrap_shapes();
                }
                heap.realms.remove(realm);
                return Err(error);
            }
            if !keep_building && !prev_building && let Err(error) = heap.ensure_bootstrap_lookups() {
                heap.realms.remove(realm);
                return Err(error);
            }
            Ok(realm)
        }
    };
}

intrinsics!(object_proto, internal_error_proto, range_error_proto, array_proto, iterator_proto, async_iterator_proto;
    (array_proto, array_ctor, object_proto), (error_proto, error_ctor, object_proto),
    (type_error_proto, type_error_ctor, error_proto), (range_error_proto, range_error_ctor, error_proto),
    (reference_error_proto, reference_error_ctor, error_proto), (syntax_error_proto, syntax_error_ctor, error_proto),
    (uri_error_proto, uri_error_ctor, error_proto), (eval_error_proto, eval_error_ctor, error_proto),
    (internal_error_proto, internal_error_ctor, error_proto), (aggregate_error_proto, aggregate_error_ctor, error_proto),
    (suppressed_error_proto, suppressed_error_ctor, error_proto),
    (symbol_proto, symbol_ctor, object_proto), (string_proto, string_ctor, object_proto),
    (number_proto, number_ctor, object_proto), (boolean_proto, boolean_ctor, object_proto),
    (bigint_proto, bigint_ctor, object_proto),
    (regexp_proto, regexp_ctor, object_proto),
    (iterator_proto, iterator_ctor, object_proto), (async_iterator_proto, async_iterator_ctor, object_proto),
    (generator_proto, generator_ctor, iterator_proto), (async_generator_proto, async_generator_ctor, async_iterator_proto),
);

impl ArenaItem for Realm {
    type Id = RealmId;
}

impl Realm {
    pub fn error_prototype(&self, kind: ErrorKind) -> ObjId {
        match kind {
            ErrorKind::Error => self.error_proto,
            ErrorKind::Type => self.type_error_proto,
            ErrorKind::Range => self.range_error_proto,
            ErrorKind::Reference => self.reference_error_proto,
            ErrorKind::Syntax => self.syntax_error_proto,
            ErrorKind::Uri => self.uri_error_proto,
            ErrorKind::Eval => self.eval_error_proto,
            ErrorKind::Internal => self.internal_error_proto,
            ErrorKind::Aggregate => self.aggregate_error_proto,
            ErrorKind::Suppressed => self.suppressed_error_proto,
        }
    }
}

pub(crate) fn ensure_regexp_shape(ctx: &mut ExecCtx<'_, '_>) -> JsResult<ShapeId> {
    let realm = ctx.realm_id();
    if let Some(shape) = ctx.heap().realm(realm).regexp_shape {
        return Ok(shape);
    }
    let proto = ctx.heap().realm(realm).regexp_proto;
    let shape = ctx.allocate(|rt| {
        let heap = &mut rt.heap;
        let shape = Shape::build(
            &heap.ledger,
            Some(proto),
            1,
            [ShapeProp {
                key: PropKey::atom(Atom(sandbolt_bytecode::BuiltinAtom::LastIndex as u32)),
                flags: PropFlags::WRITABLE,
            }]
            .into_iter(),
            0,
            false,
        )?;
        heap.shapes.insert(&heap.ledger, shape)
    })?;
    ctx.runtime.heap.realms.write(realm).unwrap().regexp_shape = Some(shape);
    Ok(shape)
}

pub(crate) fn ensure_regexp_result_shape(
    ctx: &mut ExecCtx<'_, '_>,
    capture_in_props: bool,
) -> JsResult<ShapeId> {
    let realm = ctx.realm_id();
    let kind = usize::from(capture_in_props);
    if let Some(shape) = ctx.heap().realm(realm).regexp_result_shapes[kind] {
        return Ok(shape);
    }
    let proto = ctx.heap().realm(realm).array_proto;
    let count = 3 + kind;
    let shape = ctx.allocate(|rt| {
        let heap = &mut rt.heap;
        let shape = Shape::build(
            &heap.ledger,
            Some(proto),
            count,
            [
                PropKey::atom(Atom(sandbolt_bytecode::BuiltinAtom::Index as u32)),
                PropKey::atom(Atom(sandbolt_bytecode::BuiltinAtom::Input as u32)),
                PropKey::atom(Atom(sandbolt_bytecode::BuiltinAtom::Groups as u32)),
                PropKey::index(0).unwrap(),
            ]
            .into_iter()
            .take(count)
            .map(|key| ShapeProp {
                key,
                flags: PropFlags::DEFAULT_DATA,
            }),
            0,
            false,
        )?;
        heap.shapes.insert(&heap.ledger, shape)
    })?;
    ctx.runtime
        .heap
        .realms
        .write(realm)
        .unwrap()
        .regexp_result_shapes[kind] = Some(shape);
    Ok(shape)
}

pub(crate) fn ensure_null_proto_shape(ctx: &mut ExecCtx<'_, '_>) -> JsResult<ShapeId> {
    let realm = ctx.realm_id();
    if let Some(shape) = ctx.heap().realm(realm).null_proto_shape {
        return Ok(shape);
    }
    let shape = ctx.allocate(|rt| rt.heap.empty_shape(None))?;
    ctx.runtime
        .heap
        .realms
        .write(realm)
        .unwrap()
        .null_proto_shape = Some(shape);
    Ok(shape)
}

fn bootstrap_ctor(
    heap: &mut Heap,
    realm: RealmId,
    ctor_init_shape: ShapeId,
    empty_name: Option<Value>,
    instance_proto: ObjId,
) -> AllocResult<ObjId> {
    let payload = native_payload(realm, NativeFnId::UNIMPLEMENTED);
    let mut props = PropSlots::new();
    if let Some(empty) = empty_name {
        props.try_reserve_exact(&heap.ledger, 3)?;
        props.push_reserved(Value::object(instance_proto));
        props.push_reserved(Value::int32(0));
        props.push_reserved(empty);
    } else {
        props.try_reserve_exact(&heap.ledger, 1)?;
        props.push_reserved(Value::object(instance_proto));
    }
    let ctor = heap.objects.insert(
        &heap.ledger,
        crate::object::JsObject::new(
            ctor_init_shape,
            props,
            ObjectFlags::EXTENSIBLE | ObjectFlags::IS_CONSTRUCTOR,
            payload,
        ),
    )?;
    install_property(
        heap,
        instance_proto,
        Atom::get("constructor"),
        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
        Value::object(ctor),
    )?;
    Ok(ctor)
}

fn native_payload(realm: RealmId, function: NativeFnId) -> ObjectKind {
    ObjectKind::NativeFunction(NativeFunctionData { function, realm })
}

fn bootstrap_methods(heap: &mut Heap, realm: RealmId) -> AllocResult<()> {
    let setup = heap.realm(realm);
    let global = setup.global_object;
    let object = setup.object_proto;
    let function = setup.function_proto;
    let symbol = setup.symbol_proto;
    let wrappers = [
        setup.string_proto,
        setup.number_proto,
        setup.boolean_proto,
        setup.symbol_proto,
        setup.bigint_proto,
    ];
    let errors = [
        ErrorKind::Error,
        ErrorKind::Type,
        ErrorKind::Range,
        ErrorKind::Reference,
        ErrorKind::Syntax,
        ErrorKind::Uri,
        ErrorKind::Eval,
        ErrorKind::Internal,
        ErrorKind::Aggregate,
        ErrorKind::Suppressed,
    ];
    let flags = PropFlags::WRITABLE | PropFlags::CONFIGURABLE;
    install_property(
        heap,
        global,
        Atom::get("globalThis"),
        flags,
        Value::object(global),
    )?;
    let mut method = |parent, key, id: NativeFnId| {
        let value = if let Some(auto) = Value::auto_native(id.0, 0, realm.index()) {
            auto
        } else {
            let data = native_payload(realm, id);
            let callee = heap.insert_object(Some(function), ObjectFlags::EXTENSIBLE, data)?;
            Value::object(callee)
        };
        install_property(heap, parent, key, flags, value)
    };
    method(
        object,
        PropKey::atom(Atom::VALUE_OF),
        NativeFnId::OBJECT_VALUE_OF,
    )?;
    method(
        object,
        PropKey::atom(Atom::TO_STRING),
        NativeFnId::OBJECT_TO_STRING,
    )?;
    for id in wrappers {
        method(
            id,
            PropKey::atom(Atom::VALUE_OF),
            NativeFnId::WRAPPER_VALUE_OF,
        )?;
        method(
            id,
            PropKey::atom(Atom::TO_STRING),
            NativeFnId::WRAPPER_TO_STRING,
        )?;
    }
    let sym = heap
        .symbol_registry
        .well_known(crate::symbol::WellKnown::ToPrimitive);
    let key = heap.symbols.get(sym).unwrap().key();
    let to_prim_val =
        if let Some(auto) = Value::auto_native(NativeFnId::WRAPPER_VALUE_OF.0, 0, realm.index()) {
            auto
        } else {
            let data = native_payload(realm, NativeFnId::WRAPPER_VALUE_OF);
            let callee = heap.insert_object(Some(function), ObjectFlags::EXTENSIBLE, data)?;
            Value::object(callee)
        };
    install_property(heap, symbol, key, PropFlags::CONFIGURABLE, to_prim_val)?;
    let empty = heap
        .strings
        .insert(&heap.ledger, JsString::from_str(&heap.ledger, "")?)?;
    for kind in errors {
        let id = heap.realm(realm).error_prototype(kind);
        let name = heap
            .strings
            .insert(&heap.ledger, JsString::from_str(&heap.ledger, kind.name())?)?;
        install_property(
            heap,
            id,
            PropKey::atom(Atom::NAME),
            flags,
            Value::string(name),
        )?;
        install_property(
            heap,
            id,
            PropKey::atom(Atom::MESSAGE),
            flags,
            Value::string(empty),
        )?;
    }
    Ok(())
}

fn install_property(
    heap: &mut Heap,
    object: ObjId,
    key: PropKey,
    flags: PropFlags,
    value: Value,
) -> AllocResult<()> {
    let id = heap.object(object).shape;
    let change = ShapeProp { key, flags };
    if heap.shape(id).is_building() {
        let ledger = heap.ledger.clone();
        let shape = heap.shapes.write(id).unwrap();
        let obj = heap.objects.write(object).unwrap();
        return shape.push_building_prop(&ledger, &mut obj.props_mut(), change, value);
    }
    if heap.building_shapes {
        // Room for the value first, so a failure leaves no shape that no
        // object holds.
        heap.objects
            .write(object)
            .unwrap()
            .props_mut()
            .try_reserve(&heap.ledger, 1)?;
        let shape = heap.shape(id);
        let next = Shape::build_building(
            &heap.ledger,
            shape.proto,
            &shape.props,
            Some(change),
            shape.churn,
        )?;
        let new_id = heap.shapes.insert(&heap.ledger, next)?;
        let obj = heap.objects.write(object).unwrap();
        obj.props_mut().push_reserved(value);
        obj.shape = new_id;
        return Ok(());
    }
    let shape = heap.shape(id);
    let shared = !shape.is_mutable() && shape.props.len() < crate::shape::MAX_SHARED_SHAPE_PROPS;
    let existing = if shared {
        shape.find_transition(change, |target| heap.shapes.get_weak(target).is_some())
    } else {
        None
    };
    let new_id = if let Some(existing) = existing {
        existing
    } else {
        let next = Shape::build(
            &heap.ledger,
            shape.proto,
            shape.props.len() + 1,
            shape.props.iter().copied().chain([change]),
            shape.churn,
            shape.is_dictionary(),
        )?;
        let new_id = heap.shapes.insert(&heap.ledger, next)?;
        if shared {
            heap.shapes
                .write(id)
                .unwrap()
                .add_transition(&heap.ledger, change, new_id)?;
        }
        new_id
    };
    let obj = heap.objects.write(object).unwrap();
    obj.props_mut().push(&heap.ledger, value)?;
    obj.shape = new_id;
    Ok(())
}

pub(crate) fn new_uri_error(heap: &mut Heap, realm: RealmId) -> AllocResult<ObjId> {
    let (shape, message) = match heap.realm(realm).uri_error {
        Some(cached) => cached,
        None => {
            let proto = heap.realm(realm).error_prototype(ErrorKind::Uri);
            let shape = Shape::build(
                &heap.ledger,
                Some(proto),
                1,
                [ShapeProp {
                    key: PropKey::atom(Atom::MESSAGE),
                    flags: PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
                }]
                .into_iter(),
                0,
                false,
            )?;
            let message = JsString::from_str(&heap.ledger, "malformed URI")?;
            let message = heap.strings.insert(&heap.ledger, message)?;
            let shape = heap.shapes.insert(&heap.ledger, shape)?;
            heap.realms.write(realm).unwrap().uri_error = Some((shape, message));
            (shape, message)
        }
    };
    let message = Value::string(message);
    let data = TrackedBox::new(
        &heap.ledger,
        ErrorData {
            kind: ErrorKind::Uri,
            message,
            stack: Value::UNDEFINED,
            frames: TrackedVec::new(),
        },
    )?;
    heap.objects.insert(
        &heap.ledger,
        crate::object::JsObject::new(
            shape,
            PropSlots::one(message),
            ObjectFlags::EXTENSIBLE,
            ObjectKind::Error(data),
        ),
    )
}

pub(crate) fn bootstrap_error_message(
    heap: &mut Heap,
    proto: ObjId,
    kind: ErrorKind,
    message: JsString,
) -> AllocResult<ObjId> {
    let message = Value::string(heap.strings.insert(&heap.ledger, message)?);
    let data = TrackedBox::new(
        &heap.ledger,
        ErrorData {
            kind,
            message,
            stack: Value::UNDEFINED,
            frames: TrackedVec::new(),
        },
    )?;
    let object = heap.insert_object(
        Some(proto),
        ObjectFlags::EXTENSIBLE,
        ObjectKind::Error(data),
    )?;
    let flags = PropFlags::WRITABLE | PropFlags::CONFIGURABLE;
    install_property(heap, object, PropKey::atom(Atom::MESSAGE), flags, message)?;
    Ok(object)
}

pub(crate) struct PendingAsyncWait {
    pub(crate) wait: AsyncWait,
    pub(crate) realm: RealmId,
    pub(crate) buffer: ObjId,
    pub(crate) resolve: Value,
}

impl Trace for PendingAsyncWait {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.realm.trace(tracer);
        self.buffer.trace(tracer);
        self.resolve.trace(tracer);
    }
}

/// The `Atomics.waitAsync` calls whose results the engine hasn't queued,
/// in storage the heap cap counts.
#[derive(Default)]
pub(crate) struct AsyncWaits {
    /// Each pending wait at its slot. A slot is free again once the wait's
    /// result is queued.
    slots: TrackedVec<Option<PendingAsyncWait>>,
    /// The free slots, with room for every slot.
    free: TrackedVec<u32>,
    len: usize,
    /// The waits that can time out, as a heap with the soonest first, each
    /// with its wait's number and slot. An entry whose wait has gone stays
    /// until it reaches the top or there are twice as many entries as timed
    /// waits.
    deadlines: TrackedVec<(Duration, u64, u32)>,
    timed: usize,
    /// The slots of the waits notifies woke, in the order they woke.
    wakes: Arc<Wakes>,
}

impl AsyncWaits {
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(feature = "internal")]
    pub(crate) fn iter(&self) -> impl Iterator<Item = &PendingAsyncWait> {
        self.slots.iter().flatten()
    }

    /// Makes room for one more wait, so [`Self::push`] can't fail.
    pub(crate) fn reserve(&mut self, ledger: &HeapLedger) -> AllocResult<()> {
        if self.free.is_empty() {
            self.slots.try_reserve(ledger, 1)?;
            let slots = self.slots.capacity();
            self.free.try_reserve(ledger, slots - self.free.len())?;
        }
        if self.deadlines.len() >= 2 * self.timed + 16 {
            self.shed_deadlines();
        }
        self.deadlines.try_reserve(ledger, 1)?;
        self.wakes.reserve(ledger, self.len + 1)
    }

    pub(crate) fn push(&mut self, pending: PendingAsyncWait) {
        let slot = self.free.pop().unwrap_or_else(|| {
            self.slots.push_reserved(None);
            self.slots.len() as u32 - 1
        });
        pending.wait.report_to(&self.wakes, slot);
        if let Some(deadline) = pending.wait.deadline() {
            self.deadlines
                .push_reserved((deadline, pending.wait.id(), slot));
            let last = self.deadlines.len() - 1;
            sift_up(&mut self.deadlines, last);
            self.timed += 1;
        }
        self.slots[slot as usize] = Some(pending);
        self.len += 1;
    }

    fn get(&self, slot: u32) -> &PendingAsyncWait {
        self.slots[slot as usize].as_ref().unwrap()
    }

    fn remove(&mut self, slot: u32) {
        let pending = self.slots[slot as usize].take().unwrap();
        self.free.push_reserved(slot);
        self.len -= 1;
        if pending.wait.deadline().is_some() {
            self.timed -= 1;
        }
    }

    /// The slot of the soonest deadline's wait, if the deadline has passed
    /// by `now` and the wait is still here.
    fn first_due(&mut self, now: Duration) -> Option<u32> {
        while let Some(&(deadline, id, slot)) = self.deadlines.first()
            && deadline <= now
        {
            let live = self.slots[slot as usize]
                .as_ref()
                .is_some_and(|pending| pending.wait.id() == id);
            if live {
                return Some(slot);
            }
            pop_first(&mut self.deadlines);
        }
        None
    }

    fn shed_deadlines(&mut self) {
        let slots = &self.slots;
        self.deadlines.retain(|&(_, id, slot)| {
            slots[slot as usize]
                .as_ref()
                .is_some_and(|pending| pending.wait.id() == id)
        });
        for i in (0..self.deadlines.len() / 2).rev() {
            sift_down(&mut self.deadlines, i);
        }
    }
}

fn sift_up<T: Ord>(heap: &mut [T], mut i: usize) {
    while i > 0 {
        let parent = (i - 1) / 2;
        if heap[i] >= heap[parent] {
            break;
        }
        heap.swap(i, parent);
        i = parent;
    }
}

fn sift_down<T: Ord>(heap: &mut [T], mut i: usize) {
    loop {
        let left = 2 * i + 1;
        if left >= heap.len() {
            break;
        }
        let right = left + 1;
        let child = if right < heap.len() && heap[right] < heap[left] {
            right
        } else {
            left
        };
        if heap[i] <= heap[child] {
            break;
        }
        heap.swap(i, child);
        i = child;
    }
}

fn pop_first<T: Ord>(heap: &mut TrackedVec<T>) {
    let last = heap.len() - 1;
    heap.swap(0, last);
    heap.pop();
    sift_down(heap, 0);
}

impl Trace for AsyncWaits {
    fn trace(&self, tracer: &Tracer<'_>) {
        for pending in self.slots.iter().flatten() {
            pending.trace(tracer);
        }
    }
}

pub struct Runtime {
    pub(crate) heap: Heap,
    pub vm: VmState,
    pub(crate) adapters: crate::host::Adapters,
    pub(crate) job_queue: TrackedDeque<Job>,
    /// Whether each host call ends by running the jobs it left.
    pub(crate) auto_jobs: bool,
    /// Rejected promises that nothing handled yet, while the engine tracks
    /// them.
    pub(crate) unhandled_rejections: Option<TrackedVec<ObjId>>,
    /// Whether the jobs running dry report a tracked rejection.
    pub(crate) report_rejections: bool,
    /// The promise the host is awaiting, whose rejection the host reads.
    pub(crate) awaited: Option<ObjId>,
    pub(crate) async_waits: AsyncWaits,
    pub(crate) realms: TrackedVec<RealmId>,
    pub(crate) modules: TrackedVec<ModId>,
    pub(crate) active_coroutines: TrackedVec<CoroId>,
    pub(crate) native_dispatch: &'static [NativeFn],
    pub(crate) time_zone: Option<crate::builtins::time_zone::TimeZone>,
    pub(crate) platform_time_zone: Option<crate::builtins::time_zone::TimeZone>,
    #[cfg(feature = "intl-datetime")]
    pub(crate) local_zone_names: Option<TrackedBox<crate::builtins::intl::LocalZoneNames>>,
    #[cfg(feature = "_intl")]
    pub(crate) locale: Option<crate::builtins::intl::HostLocale>,
    /// Whether `install_builtins` also defines the families kept for tests.
    #[cfg(test)]
    pub(crate) test_families: bool,
    #[cfg(test)]
    pub(crate) test_skip_temporal: bool,
    #[cfg(feature = "gc_stress")]
    stress_interval: usize,
    #[cfg(feature = "gc_stress")]
    stress_countdown: usize,
}

/// What the clock reads as an engine starts, in the order it's read: the
/// base of the engine's time, the default realm's time origin, and the wall
/// time at that origin.
pub(crate) struct StartReadings {
    base: std::time::Duration,
    origin: std::time::Duration,
    wall: std::time::SystemTime,
}

impl StartReadings {
    /// Reads `clock`, which may be the host's, so a caller reads it outside
    /// any catch of the engine's.
    pub(crate) fn take(clock: &mut dyn crate::embed::Clock) -> Self {
        let base = clock.monotonic();
        let origin = clock.monotonic();
        let wall = clock.system_time();
        Self { base, origin, wall }
    }
}

impl Runtime {
    pub(crate) fn clear_local_zone_names(&mut self) {
        #[cfg(feature = "intl-datetime")]
        {
            self.local_zone_names = None;
        }
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn new(limits: EngineLimits) -> AllocResult<Self> {
        let ledger = HeapLedger::new(limits.heap_bytes, (limits.heap_bytes / 32).min(4096))?;
        Self::with_ledger(limits, ledger)
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn with_ledger(limits: EngineLimits, ledger: HeapLedger) -> AllocResult<Self> {
        if !ledger.is_shared() {
            return Err(AllocError::Limit);
        }
        let mut runtime = Self::bare(limits, ledger)?;
        let readings = StartReadings::take(&mut crate::embed::StdClock);
        runtime.start(readings, false)?;
        Ok(runtime)
    }

    /// A runtime with its heap and no realm, which [`Self::start`] finishes.
    /// It reads no clock, so a heap too small fails here first.
    pub(crate) fn bare(limits: EngineLimits, ledger: HeapLedger) -> AllocResult<Self> {
        Ok(Self {
            heap: Heap::with_ledger(ledger)?,
            vm: VmState::new(limits),
            adapters: Default::default(),
            job_queue: TrackedDeque::new(),
            auto_jobs: false,
            unhandled_rejections: None,
            report_rejections: false,
            awaited: None,
            async_waits: AsyncWaits::default(),
            realms: TrackedVec::new(),
            modules: TrackedVec::new(),
            active_coroutines: TrackedVec::new(),
            native_dispatch: &[],
            time_zone: None,
            platform_time_zone: None,
            #[cfg(feature = "intl-datetime")]
            local_zone_names: None,
            #[cfg(feature = "_intl")]
            locale: None,
            #[cfg(test)]
            test_families: false,
            #[cfg(test)]
            test_skip_temporal: false,
            #[cfg(feature = "gc_stress")]
            stress_interval: 1,
            #[cfg(feature = "gc_stress")]
            stress_countdown: 1,
        })
    }

    /// Starts the engine's time from the clock's `readings` and makes the
    /// default realm. The clock itself goes in afterwards.
    pub(crate) fn start(
        &mut self,
        readings: StartReadings,
        keep_building: bool,
    ) -> AllocResult<()> {
        self.vm.interrupts.start_timeline(readings.base);
        let origin = self.vm.interrupts.time_at(readings.origin);
        self.make_realm(keep_building, origin, readings.wall)?;
        if let Err(err) = self.vm.stack.try_reserve_emergency(&self.heap.ledger, 8) {
            if keep_building {
                self.heap.finish_bootstrap_shapes();
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn heap(&self) -> &Heap {
        &self.heap
    }
    pub fn default_realm(&self) -> RealmId {
        self.realms[0]
    }
    /// Sets the embedder's native functions: a function made with
    /// `NativeFnId(n)` calls `dispatch[n]`. The embedder's ids are
    /// `0..HOST_NATIVE_LIMIT`, and the ids above belong to the built-ins.
    ///
    /// # Panics
    ///
    /// If `dispatch` holds more than [`HOST_NATIVE_LIMIT`] functions.
    #[cfg(any(test, feature = "internal"))]
    pub fn set_native_dispatch(&mut self, dispatch: &'static [NativeFn]) {
        assert!(
            dispatch.len() <= usize::from(HOST_NATIVE_LIMIT),
            "an embedder has native ids 0..{HOST_NATIVE_LIMIT:#x}, and the table holds {}",
            dispatch.len()
        );
        self.native_dispatch = dispatch;
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn set_interrupt_handler(&mut self, handler: Option<crate::api::InterruptHandler>) {
        self.vm.interrupts.set_handler(handler);
    }
    pub fn can_block(&self) -> bool {
        self.vm.can_block
    }
    /// Lets `Atomics.wait` block where a thread can. On wasm32-unknown-unknown
    /// without threads, nothing could wake a blocked thread, so it stays off.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.vm.can_block = can_block
            && !cfg!(all(
                target_family = "wasm",
                target_os = "unknown",
                not(target_feature = "atomics")
            ));
    }
    pub fn pending_exception(&self) -> Option<Value> {
        self.vm.exception
    }
    pub fn is_oom(&self) -> bool {
        self.vm.oom_thrown
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn queued_jobs(&self) -> usize {
        self.job_queue.len()
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn create_realm(&mut self) -> AllocResult<RealmId> {
        self.create_realm_inner(false)
    }

    pub(crate) fn create_realm_for_builtins(&mut self) -> AllocResult<RealmId> {
        self.create_realm_inner(true)
    }

    fn create_realm_inner(&mut self, keep_building: bool) -> AllocResult<RealmId> {
        // Both readings come first, so a clock that panics leaves no realm.
        let (origin, wall) = self
            .vm
            .engine_time()
            .and_then(|origin| Ok((origin, self.vm.read_clock(|clock| clock.system_time())?)))
            .map_err(|_| AllocError::Interrupted)?;
        self.make_realm(keep_building, origin, wall)
    }

    /// A realm whose time starts at `origin` on the engine's clock, `wall`
    /// on the clock's wall time.
    fn make_realm(
        &mut self,
        keep_building: bool,
        origin: std::time::Duration,
        wall: std::time::SystemTime,
    ) -> AllocResult<RealmId> {
        let realm = self.allocate(|runtime| {
            runtime.realms.try_reserve(&runtime.heap.ledger, 1)?;
            let realm = bootstrap(&mut runtime.heap, keep_building)?;
            runtime.realms.push_reserved(realm);
            Ok(realm)
        })?;
        let record = self.heap.realms.write(realm).unwrap();
        record.time_origin = origin;
        record.time_origin_epoch_ms = match wall.duration_since(UNIX_EPOCH) {
            Ok(after) => after.as_secs_f64() * 1000.0,
            Err(before) => -before.duration().as_secs_f64() * 1000.0,
        };
        Ok(realm)
    }

    pub(crate) fn unroot_realm(&mut self, realm: RealmId) {
        if let Some(pos) = self.realms.iter().position(|&id| id == realm) {
            self.realms.remove(pos);
        }
    }

    pub fn install_builtins(&mut self, realm: RealmId) -> JsResult<()> {
        self.with_scope(realm, crate::builtins::install_all)
    }

    #[cfg(feature = "gc_stress")]
    pub fn set_gc_stress_interval(&mut self, interval: usize) {
        self.stress_interval = interval.max(1);
        self.stress_countdown = self.stress_interval;
    }

    pub(crate) fn allocation_point(&mut self) -> AllocResult<()> {
        // At the ceiling, let a failed allocation request a collection.
        let collect = self.heap.ledger.should_collect();
        #[cfg(feature = "gc_stress")]
        let collect = {
            self.stress_countdown -= 1;
            if self.stress_countdown == 0 {
                self.stress_countdown = self.stress_interval;
                true
            } else {
                collect
            }
        };
        if collect {
            self.collect_for_allocation()?;
        }
        Ok(())
    }

    /// Collects for an allocation, which fails instead if the poll at the
    /// collection's end says the running code must stop.
    fn collect_for_allocation(&mut self) -> AllocResult<()> {
        self.collect();
        if self.vm.interrupts.stopping() {
            return Err(AllocError::Interrupted);
        }
        Ok(())
    }

    pub(crate) fn allocate<T>(
        &mut self,
        mut f: impl FnMut(&mut Self) -> AllocResult<T>,
    ) -> AllocResult<T> {
        self.allocation_point()?;
        match f(self) {
            Err(AllocError::Limit | AllocError::Allocator) => {
                self.collect_for_allocation()?;
                f(self)
            }
            result => result,
        }
    }

    pub fn with_scope<R>(
        &mut self,
        realm: RealmId,
        f: impl for<'s> FnOnce(&mut ExecCtx<'_, 's>) -> R,
    ) -> R {
        self.heap.realm(realm);
        if self.heap.ledger.needs_local_counts() {
            let ledger = self.heap.ledger.clone();
            ledger.with_local_counts(|| RootScope::new(self, realm).run(f))
        } else {
            RootScope::new(self, realm).run(f)
        }
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn release_persistent(&mut self, mut root: crate::root::Persistent) -> Option<Value> {
        if !root.belongs_to(&self.heap) {
            return None;
        }
        root.release_now();
        self.heap
            .persistent_roots
            .remove(root.id())
            .map(|entry| entry.0)
    }

    /// Makes room in the job queue for `extra` jobs beside a cleanup job for
    /// every registration, so a collection can queue those without
    /// allocating.
    pub(crate) fn reserve_jobs(&mut self, extra: usize) -> AllocResult<()> {
        let pending = extra
            .checked_add(self.heap.registrations)
            .ok_or(AllocError::Limit)?;
        self.job_queue.try_reserve(&self.heap.ledger, pending)
    }

    /// Whether an `Atomics.waitAsync` result still needs to be queued for delivery.
    pub fn has_pending_async_waits(&self) -> bool {
        !self.async_waits.is_empty()
    }

    /// Queues the results of the waits notifies woke, in the order they
    /// woke, then of the waits whose deadline has passed, the soonest first.
    fn queue_ready_async_waits(&mut self) -> JsResult<()> {
        while let Some(slot) = self.async_waits.wakes.first() {
            self.queue_async_result(slot, WaitResult::Ok)?;
            self.async_waits.wakes.pop_first();
            self.poll_async_waits()?;
        }
        // The engine reads its clock only for a wait that can time out.
        if self.async_waits.timed == 0 {
            return Ok(());
        }
        let now = self.vm.engine_time()?;
        while let Some(slot) = self.async_waits.first_due(now) {
            // A notify that came first queues its wake instead.
            if self.async_waits.get(slot).wait.time_out() {
                self.queue_async_result(slot, WaitResult::TimedOut)?;
            }
            pop_first(&mut self.async_waits.deadlines);
            self.poll_async_waits()?;
        }
        Ok(())
    }

    /// Queues the job that settles a wait's promise with `status`, and
    /// forgets the wait.
    fn queue_async_result(&mut self, slot: u32, status: WaitResult) -> JsResult<()> {
        let pending = self.async_waits.get(slot);
        let (realm, resolve) = (pending.realm, pending.resolve);
        self.with_scope(realm, |ctx| {
            let resolve = ctx.root(resolve)?;
            let status = ctx.new_string(status.text().unwrap())?;
            ctx.enqueue_job(resolve, status)
        })?;
        self.async_waits.remove(slot);
        Ok(())
    }

    fn poll_async_waits(&mut self) -> JsResult<()> {
        if self.vm.interrupts.tick(1) {
            return Err(Abrupt::Interrupted);
        }
        Ok(())
    }

    pub fn run_one_job(&mut self) -> JsResult<bool> {
        if self.has_pending_async_waits() {
            self.queue_ready_async_waits()?;
        }
        let Some(job) = self.job_queue.front().copied() else {
            return Ok(false);
        };
        let result = self.with_scope(job.realm, |ctx| {
            let callback = ctx.root(Value::object(job.callback))?;
            let this = ctx.root(Value::UNDEFINED)?;
            let arg = ctx.root(job.argument)?;
            let args = ctx.args(&[arg])?;
            ctx.runtime.job_queue.pop_front();
            ctx.tick_interrupt(crate::vm::HEAVY_TICKS)?;
            crate::ops::call::call(ctx, callback, this, args)?;
            Ok(true)
        });
        self.clear_kept_objects();
        result
    }

    pub fn run_jobs(&mut self) -> JsResult<()> {
        while self.run_one_job()? {}
        Ok(())
    }
}
