//! Built-in families, created in a realm the first time anything reaches them.
//!
//! A family is the set of objects one built-in brings: its constructors,
//! prototypes and namespace objects. A realm starts with one entry per global
//! name of the family in `globalThis`, holding a sentinel, and nothing else.
//! The family is created on the first global read, descriptor read or
//! intrinsic lookup, as one step that either completes or leaves the realm as
//! it was, so a failed creation (out of memory, an interrupt) can be retried.
//!
//! To add a family:
//!
//! 1. List it in `families!` below with a `create` function and one name for
//!    each object it creates. Each name becomes an [`Intrinsic`] constant.
//! 2. In `create`, make each of those objects once with [`new_prototype`],
//!    [`new_constructor`] or [`new_namespace`], and give them methods with
//!    [`install_natives`] from a static [`Native`] table listed with the family,
//!    or with [`super::install_method`] for a `NativeFnId` of an existing block.
//!    An object made another way is recorded with [`set_intrinsic`] as soon as
//!    it exists, before anything is added to it. `create` adds properties only
//!    to its own objects and reads other objects only through
//!    [`ExecCtx::intrinsic`] or a realm field, since user code may have
//!    changed them. %TypedArray%.prototype.toString, for example, comes from
//!    `Realm::array_to_string` rather than from `Array.prototype`.
//! 3. Define its globals where `install_all` builds `globalThis`, with
//!    [`define_lazy_global`]. A name among the built-in atoms (`atom.rs`) costs
//!    no string, so a family adds 16 bytes per global name to a new engine.
//! 4. Everywhere else, reach its objects with `ctx.intrinsic(NAME)?`, which
//!    creates the family when it doesn't exist yet.
//!
//! A family's global reads as a data property holding its object, so code
//! that only asks whether a property exists or how it is configured uses
//! [`get_own_property_attributes`], which leaves the family uncreated, rather
//! than a full descriptor.
//!
//! [`get_own_property_attributes`]: crate::ops::property::get_own_property_attributes

use std::ops::Range;

use crate::object::{JsObject, NativeFunctionData, ObjectData, ObjectFlags, ObjectKind, PropSlots};
use crate::realm::{NativeFn, NativeFnId};
use crate::root::{ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::value::{JsResult, ObjId, RealmId, Value};

/// The first `NativeFnId` of the functions in families' [`Native`] tables.
pub(crate) const NATIVE_BASE: u16 = 0x2000;
/// The last `NativeFnId` the tables may use.
pub(crate) const NATIVE_LAST: u16 = 0x2fff;

/// Marks a slot whose family is being created.
const CREATING: Value = Value::NULL;

/// One object of a family, such as a constructor or a prototype.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Intrinsic {
    index: u16,
    family: u8,
}

impl Intrinsic {
    const fn new(index: u16, family: u8) -> Self {
        Self { index, family }
    }
}

/// What a [`Native`] table entry installs.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeKind {
    /// A method, a writable, configurable, non-enumerable data property.
    Method,
    /// The getter of a configurable accessor, named `get <name>`.
    Getter,
    /// A constructor, made with [`new_constructor`].
    Constructor,
}

/// A built-in function in a family's static table. Its `NativeFnId` is
/// [`NATIVE_BASE`] plus its position among all tables of all families.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Native {
    pub(crate) name: &'static str,
    pub(crate) length: u8,
    pub(crate) kind: NativeKind,
    pub(crate) call: NativeFn,
}

#[cfg_attr(not(test), allow(dead_code))]
impl Native {
    pub(crate) const fn method(name: &'static str, length: u8, call: NativeFn) -> Self {
        Self {
            name,
            length,
            kind: NativeKind::Method,
            call,
        }
    }

    pub(crate) const fn getter(name: &'static str, call: NativeFn) -> Self {
        Self {
            name,
            length: 0,
            kind: NativeKind::Getter,
            call,
        }
    }

    pub(crate) const fn constructor(name: &'static str, length: u8, call: NativeFn) -> Self {
        Self {
            name,
            length,
            kind: NativeKind::Constructor,
            call,
        }
    }
}

pub(crate) struct Family {
    pub(crate) name: &'static str,
    first: u16,
    count: u16,
    create: fn(&mut ExecCtx<'_, '_>) -> JsResult<()>,
    natives: &'static [&'static [Native]],
}

impl Family {
    fn slots(&self) -> Range<usize> {
        let first = usize::from(self.first);
        first..first + usize::from(self.count)
    }
}

/// Declares the families, each as `Name: create => [INTRINSIC, ...]`, with an
/// optional `natives [TABLE, ...]`. Families, slots and tables may have `#[cfg(...)]`.
macro_rules! families {
    ($(
        $(#[cfg($cfg:meta)])?
        $family:ident: $create:path => [$($(#[cfg($slot_cfg:meta)])? $slot:ident),+ $(,)?]
            $(natives [$($(#[cfg($table_cfg:meta)])? $table:path),* $(,)?])?;
    )*) => {
        pub(crate) static FAMILIES: &[Family] = &[$(
            $(#[cfg($cfg)])?
            Family {
                name: stringify!($family),
                first: $family::FIRST,
                count: $family::COUNT,
                create: $create,
                natives: &[$($($(#[cfg($table_cfg)])? &$table),*)?],
            },
        )*];
        families!(@slots 0u16, 0u8; $($(#[cfg($cfg)])? $family [$($(#[cfg($slot_cfg)])? $slot),+])*);
    };
    (@slots $first:expr, $index:expr;) => {};
    (@slots $first:expr, $index:expr; $(#[cfg($cfg:meta)])? $family:ident
        [$($(#[cfg($slot_cfg:meta)])? $slot:ident),+] $($rest:tt)*) => {
        $(#[cfg($cfg)])?
        #[allow(non_snake_case)]
        mod $family {
            use super::Intrinsic;

            #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
            #[repr(u16)]
            enum Slot {
                $($(#[cfg($slot_cfg)])? $slot,)+
                Count,
            }

            pub(super) const FIRST: u16 = $first;
            pub(super) const COUNT: u16 = Slot::Count as u16;
            pub(super) const INDEX: u8 = $index;
            #[allow(dead_code)]
            pub(super) const NEXT_INDEX: u8 = INDEX + 1;
            $(
                $(#[cfg($slot_cfg)])?
                pub(crate) const $slot: Intrinsic = Intrinsic::new(FIRST + Slot::$slot as u16, INDEX);
            )+
        }
        $(
            #[cfg(not($cfg))]
            #[allow(non_snake_case, dead_code)]
            mod $family {
                pub(super) const FIRST: u16 = $first;
                pub(super) const COUNT: u16 = 0;
                pub(super) const NEXT_INDEX: u8 = $index;
            }
        )?
        $(#[cfg($cfg)])?
        families!(@exports $family; $($(#[cfg($slot_cfg)])? $slot),+);
        families!(@slots super::$family::FIRST + super::$family::COUNT, super::$family::NEXT_INDEX; $($rest)*);
    };
    (@exports $family:ident; $($(#[cfg($slot_cfg:meta)])? $slot:ident),+) => {
        $(
            $(#[cfg($slot_cfg)])?
            #[allow(unused_imports)]
            pub(crate) use $family::$slot;
        )+
    };
}

families! {
    Reflect: super::core::reflect::create => [REFLECT];
    Map: super::coll_weak::ordered::create_map => [MAP_CTOR, MAP_PROTO, MAP_ITERATOR_PROTO];
    Set: super::coll_weak::ordered::create_set => [SET_CTOR, SET_PROTO, SET_ITERATOR_PROTO];
    WeakMap: super::coll_weak::weak::create_weak_map => [WEAK_MAP_CTOR, WEAK_MAP_PROTO];
    WeakSet: super::coll_weak::weak::create_weak_set => [WEAK_SET_CTOR, WEAK_SET_PROTO];
    WeakRef: super::coll_weak::weak::create_weak_ref => [WEAK_REF_CTOR, WEAK_REF_PROTO];
    Registry: super::coll_weak::weak::create_registry => [REGISTRY_CTOR, REGISTRY_PROTO];
    ArrayBuffer: super::typed_atomics::buffer::create_array_buffer
        => [ARRAY_BUFFER_CTOR, ARRAY_BUFFER_PROTO];
    SharedArrayBuffer: super::typed_atomics::buffer::create_shared_array_buffer
        => [SHARED_ARRAY_BUFFER_CTOR, SHARED_ARRAY_BUFFER_PROTO];
    // %TypedArray%, which has no global and is reached through the arrays'
    // own families.
    TypedArray: super::typed_atomics::typed::create_abstract => [TYPED_ARRAY_CTOR, TYPED_ARRAY_PROTO];
    Int8Array: super::typed_atomics::typed::create_int8 => [INT8_ARRAY_CTOR, INT8_ARRAY_PROTO];
    Uint8Array: super::typed_atomics::typed::create_uint8 => [UINT8_ARRAY_CTOR, UINT8_ARRAY_PROTO];
    Uint8ClampedArray: super::typed_atomics::typed::create_uint8_clamped
        => [UINT8_CLAMPED_ARRAY_CTOR, UINT8_CLAMPED_ARRAY_PROTO];
    Int16Array: super::typed_atomics::typed::create_int16 => [INT16_ARRAY_CTOR, INT16_ARRAY_PROTO];
    Uint16Array: super::typed_atomics::typed::create_uint16 => [UINT16_ARRAY_CTOR, UINT16_ARRAY_PROTO];
    Int32Array: super::typed_atomics::typed::create_int32 => [INT32_ARRAY_CTOR, INT32_ARRAY_PROTO];
    Uint32Array: super::typed_atomics::typed::create_uint32 => [UINT32_ARRAY_CTOR, UINT32_ARRAY_PROTO];
    BigInt64Array: super::typed_atomics::typed::create_big_int64
        => [BIG_INT64_ARRAY_CTOR, BIG_INT64_ARRAY_PROTO];
    BigUint64Array: super::typed_atomics::typed::create_big_uint64
        => [BIG_UINT64_ARRAY_CTOR, BIG_UINT64_ARRAY_PROTO];
    Float16Array: super::typed_atomics::typed::create_float16 => [FLOAT16_ARRAY_CTOR, FLOAT16_ARRAY_PROTO];
    Float32Array: super::typed_atomics::typed::create_float32 => [FLOAT32_ARRAY_CTOR, FLOAT32_ARRAY_PROTO];
    Float64Array: super::typed_atomics::typed::create_float64 => [FLOAT64_ARRAY_CTOR, FLOAT64_ARRAY_PROTO];
    DataView: super::typed_atomics::view::create => [DATA_VIEW_CTOR, DATA_VIEW_PROTO];
    Atomics: super::typed_atomics::atomics::create => [ATOMICS];
    Math: super::num_date::math::create => [MATH];
    Date: super::num_date::date::create => [DATE_CTOR, DATE_PROTO];
    JSON: super::promise_json_extras::json::create => [JSON];
    Proxy: super::core::proxy::create => [PROXY];
    DOMException: super::promise_json_extras::extras::create_dom_exception
        => [DOM_EXCEPTION_CTOR, DOM_EXCEPTION_PROTO];
    Performance: super::promise_json_extras::extras::create_performance => [PERFORMANCE];
    DisposableStack: super::array_iter::resource::create_disposable_stack
        => [DISPOSABLE_STACK_CTOR, DISPOSABLE_STACK_PROTO];
    AsyncDisposableStack: super::array_iter::resource::create_async_disposable_stack
        => [ASYNC_DISPOSABLE_STACK_CTOR, ASYNC_DISPOSABLE_STACK_PROTO];
    Promise: super::promise_json_extras::promise::create => [PROMISE_CTOR, PROMISE_PROTO];
    Temporal: super::temporal::create => [
        TEMPORAL,
        PLAIN_DATE, PLAIN_DATE_PROTO,
        PLAIN_TIME, PLAIN_TIME_PROTO,
        PLAIN_DATE_TIME, PLAIN_DATE_TIME_PROTO,
        DURATION, DURATION_PROTO,
        PLAIN_YEAR_MONTH, PLAIN_YEAR_MONTH_PROTO,
        PLAIN_MONTH_DAY, PLAIN_MONTH_DAY_PROTO,
        INSTANT, INSTANT_PROTO,
        ZONED_DATE_TIME, ZONED_DATE_TIME_PROTO, TEMPORAL_NOW,
    ] natives [
        super::temporal::DATE, super::temporal::DATE_STATICS,
        super::temporal::TIME, super::temporal::TIME_STATICS,
        super::temporal::DATE_TIME, super::temporal::DATE_TIME_STATICS,
        super::temporal::DURATION, super::temporal::DURATION_STATICS,
        super::temporal::YEAR_MONTH, super::temporal::YEAR_MONTH_STATICS,
        super::temporal::MONTH_DAY, super::temporal::MONTH_DAY_STATICS,
        super::temporal::INSTANT, super::temporal::INSTANT_STATICS,
        super::temporal::ZONED, super::temporal::ZONED_STATICS, super::temporal::NOW,
    ];
    AbstractModuleSource: super::module_source::create => [MODULE_SOURCE_CTOR, MODULE_SOURCE_PROTO]
        natives [super::module_source::NATIVES];
    ShadowRealm: super::shadow_realm::create => [SHADOW_REALM_CTOR, SHADOW_REALM_PROTO]
        natives [super::shadow_realm::METHODS, super::shadow_realm::JOBS];
    #[cfg(feature = "_intl")]
    Intl: super::intl::create => [INTL, LOCALE_CTOR, LOCALE_PROTO, LIST_FORMAT_CTOR, LIST_FORMAT_PROTO,
        #[cfg(feature = "intl-segmenter")] SEGMENTER_CTOR,
        #[cfg(feature = "intl-segmenter")] SEGMENTER_PROTO,
        #[cfg(feature = "intl-segmenter")] SEGMENTS_PROTO,
        #[cfg(feature = "intl-segmenter")] SEGMENT_ITERATOR_PROTO,
        #[cfg(feature = "intl-displaynames")] DISPLAY_NAMES_CTOR,
        #[cfg(feature = "intl-displaynames")] DISPLAY_NAMES_PROTO,
        #[cfg(feature = "intl-collator")] COLLATOR_CTOR,
        #[cfg(feature = "intl-collator")] COLLATOR_PROTO,
        #[cfg(feature = "intl-datetime")] DATE_TIME_FORMAT_CTOR,
        #[cfg(feature = "intl-datetime")] DATE_TIME_FORMAT_PROTO,
        #[cfg(feature = "intl-number")] NUMBER_FORMAT_CTOR,
        #[cfg(feature = "intl-number")] NUMBER_FORMAT_PROTO,
        #[cfg(feature = "intl-number")] PLURAL_RULES_CTOR,
        #[cfg(feature = "intl-number")] PLURAL_RULES_PROTO,
        #[cfg(feature = "intl-number")] RELATIVE_TIME_CTOR,
        #[cfg(feature = "intl-number")] RELATIVE_TIME_PROTO,
        #[cfg(feature = "intl-number")] DURATION_FORMAT_CTOR,
        #[cfg(feature = "intl-number")] DURATION_FORMAT_PROTO]
        natives [super::intl::NAMESPACE, super::intl::LOCALE, super::intl::LIST_FORMAT, super::intl::LIST_STATICS,
            #[cfg(feature = "intl-segmenter")] super::intl::SEGMENTER,
            #[cfg(feature = "intl-segmenter")] super::intl::SEGMENTER_STATICS,
            #[cfg(feature = "intl-segmenter")] super::intl::SEGMENTS,
            #[cfg(feature = "intl-segmenter")] super::intl::SEGMENT_ITERATOR,
            #[cfg(feature = "intl-displaynames")] super::intl::DISPLAY_NAMES,
            #[cfg(feature = "intl-displaynames")] super::intl::DISPLAY_NAME_STATICS,
            #[cfg(feature = "intl-collator")] super::intl::COLLATOR,
            #[cfg(feature = "intl-collator")] super::intl::COLLATOR_STATICS,
            #[cfg(feature = "intl-collator")] super::intl::COLLATOR_COMPARE,
            #[cfg(feature = "intl-datetime")] super::intl::DATE_TIME_FORMAT,
            #[cfg(feature = "intl-datetime")] super::intl::DATE_TIME_STATICS,
            #[cfg(feature = "intl-datetime")] super::intl::DATE_TIME_INTERNAL,
            #[cfg(feature = "intl-number")] super::intl::NUMBER_FORMAT,
            #[cfg(feature = "intl-number")] super::intl::NUMBER_STATICS,
            #[cfg(feature = "intl-number")] super::intl::NUMBER_BOUND,
            #[cfg(feature = "intl-number")] super::intl::PLURAL_RULES,
            #[cfg(feature = "intl-number")] super::intl::PLURAL_STATICS,
            #[cfg(feature = "intl-number")] super::intl::RELATIVE_TIME_FORMAT,
            #[cfg(feature = "intl-number")] super::intl::RELATIVE_TIME_STATICS,
            #[cfg(feature = "intl-number")] super::intl::DURATION_FORMAT,
            #[cfg(feature = "intl-number")] super::intl::DURATION_STATICS];
    // A test family shaped as Temporal, a namespace holding four constructors,
    // each with a prototype and methods.
    #[cfg(test)]
    TemporalShaped: tests::create => [
        TS_NAMESPACE,
        TS_DATE, TS_DATE_PROTO,
        TS_TIME, TS_TIME_PROTO,
        TS_DURATION, TS_DURATION_PROTO,
        TS_INSTANT, TS_INSTANT_PROTO,
    ] natives [
        tests::NAMESPACE, tests::DATE, tests::TIME, tests::DURATION, tests::INSTANT,
        tests::INSTANT_STATICS,
    ];
}

impl crate::realm::Realm {
    /// The intrinsic if its family exists in this realm.
    pub(crate) fn created(&self, which: Intrinsic) -> Option<ObjId> {
        self.lazy
            .get(usize::from(which.index))
            .and_then(|value| value.as_object())
    }
}

impl<'s> ExecCtx<'_, 's> {
    /// The current realm's intrinsic, creating its family first if needed.
    #[inline]
    pub(crate) fn intrinsic(&mut self, which: Intrinsic) -> JsResult<ObjId> {
        let realm = self.realm_id();
        self.intrinsic_in(realm, which)
    }

    /// [`Self::intrinsic`], rooted.
    pub(crate) fn rooted_intrinsic(&mut self, which: Intrinsic) -> JsResult<Handle<'s>> {
        let object = self.intrinsic(which)?;
        self.root(Value::object(object))
    }

    /// `realm`'s intrinsic, creating its family there first if needed.
    #[inline]
    pub(crate) fn intrinsic_in(&mut self, realm: RealmId, which: Intrinsic) -> JsResult<ObjId> {
        if let Some(id) = self.heap().realm(realm).created(which) {
            return Ok(id);
        }
        create_family(self, realm, which)
    }
}

/// Creates the family of `which` in `realm` and returns `which`.
#[cold]
#[inline(never)]
fn create_family(ctx: &mut ExecCtx<'_, '_>, realm: RealmId, which: Intrinsic) -> JsResult<ObjId> {
    let family = &FAMILIES[usize::from(which.family)];
    let slots = family.slots();
    if ctx.heap().realm(realm).lazy.get(usize::from(which.index)) == Some(&CREATING) {
        debug_assert!(
            false,
            "{} reached its own object before making it",
            family.name
        );
        return Err(ctx.throw_error(
            crate::object::ErrorKind::Internal,
            "built-in reached before it was created",
        ));
    }
    // One poll per creation, whatever ran since the last.
    ctx.check_interrupt()?;
    ctx.allocate(|runtime| {
        let ledger = &runtime.heap.ledger;
        let lazy = &mut runtime.heap.realms.write(realm).unwrap().lazy;
        if lazy.len() < slots.end {
            lazy.try_reserve_exact(ledger, slots.end - lazy.len())?;
            while lazy.len() < slots.end {
                lazy.push_reserved(Value::UNDEFINED);
            }
        }
        Ok(())
    })?;
    let lazy = &mut ctx.runtime.heap.realms.write(realm).unwrap().lazy;
    lazy[slots.clone()].fill(CREATING);
    let building = std::mem::replace(&mut ctx.runtime.heap.building_shapes, true);
    let created = ctx.with_realm(realm, |ctx| (family.create)(ctx));
    ctx.runtime.heap.building_shapes = building;
    let finished = finish_shapes(ctx, realm, slots.clone(), created.is_ok());
    if let Err(error) = created.and(finished) {
        let lazy = &mut ctx.runtime.heap.realms.write(realm).unwrap().lazy;
        lazy[slots].fill(Value::UNDEFINED);
        return Err(error);
    }
    debug_assert!(
        ctx.heap().realm(realm).lazy[slots]
            .iter()
            .all(|v| v.as_object().is_some()),
        "{} left an object unmade",
        family.name
    );
    // A shape left building on an object outside the family means `create`
    // added properties there. Shapes no object holds, from an allocation that
    // failed after making one, are garbage and don't count.
    #[cfg(debug_assertions)]
    if !building {
        let heap = ctx.heap();
        assert!(
            heap.objects
                .iter()
                .all(|(_, object)| !heap.shape(object.shape).is_building()),
            "{} added properties to an object that isn't one of its intrinsics",
            family.name
        );
    }
    Ok(ctx.heap().realm(realm).created(which).unwrap())
}

/// Gives the family's objects shared-mode shapes with exact storage, as
/// `install_all` does for the objects it builds, and lookup tables if `done`.
///
/// Every shape leaves building mode before any lookup table is built, so a
/// table that fails to allocate leaves no object of the family building.
fn finish_shapes(
    ctx: &mut ExecCtx<'_, '_>,
    realm: RealmId,
    slots: Range<usize>,
    done: bool,
) -> JsResult<()> {
    let heap = &mut ctx.runtime.heap;
    let ledger = heap.ledger.clone();
    for slot in slots.clone() {
        let Some(id) = heap.realm(realm).lazy[slot].as_object() else {
            continue;
        };
        let object = heap.objects.write(id).unwrap();
        let len = object.props().len();
        object.props_mut().shrink_to(&ledger, len);
        let shape = object.shape;
        heap.shapes.write(shape).unwrap().clear_building(&ledger);
    }
    if !done {
        return Ok(());
    }
    ctx.allocate(|runtime| {
        let heap = &mut runtime.heap;
        for slot in slots.clone() {
            let id = heap.realm(realm).lazy[slot].as_object().unwrap();
            let shape = heap.objects.get(id).unwrap().shape;
            heap.shapes
                .write(shape)
                .unwrap()
                .ensure_lookup(&heap.ledger)?;
        }
        Ok(())
    })
}

/// Records `object` as the current realm's `which`, during its family's `create`.
pub(crate) fn set_intrinsic(ctx: &mut ExecCtx<'_, '_>, which: Intrinsic, object: ObjId) {
    let realm = ctx.realm_id();
    let slot = &mut ctx.runtime.heap.realms.write(realm).unwrap().lazy[usize::from(which.index)];
    debug_assert_eq!(*slot, CREATING, "an intrinsic is made once, by its family");
    *slot = Value::object(object);
}

/// Makes the prototype object `which`, inheriting from `parent`.
pub(crate) fn new_prototype<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    which: Intrinsic,
    parent: Option<ObjId>,
) -> JsResult<Handle<'s>> {
    let flags = ObjectFlags::EXTENSIBLE | ObjectFlags::IS_PROTOTYPE;
    let object = ctx.make_object(parent, flags, |_| Ok(ObjectKind::Ordinary))?;
    let id = ctx.object_id(object)?;
    set_intrinsic(ctx, which, id);
    Ok(object)
}

/// Makes the ordinary object `which`, such as a namespace like `Math`.
pub(crate) fn new_namespace<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    which: Intrinsic,
) -> JsResult<Handle<'s>> {
    let object = ctx.new_object()?;
    let id = ctx.object_id(object)?;
    set_intrinsic(ctx, which, id);
    Ok(object)
}

/// Makes the constructor `which` calling `function`, with `prototype`,
/// `length` and `name` in that order, and points `prototype.constructor` back.
pub(crate) fn new_constructor<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    which: Intrinsic,
    function: NativeFnId,
    name: &str,
    length: u32,
    prototype: Option<Handle<'s>>,
) -> JsResult<Handle<'s>> {
    let realm = ctx.realm_id();
    let proto = match prototype {
        Some(handle) => Some(ctx.object_id(handle)?),
        None => None,
    };
    let length = Value::int32(length as i32);
    let id = ctx.allocate(|runtime| {
        let heap = &mut runtime.heap;
        let name = Value::string(super::alloc_fn_name(heap, name, true)?);
        let (shape, props) = match proto {
            Some(proto) => {
                let mut props = PropSlots::new();
                props.try_reserve_exact(&heap.ledger, 3)?;
                props.push_reserved(Value::object(proto));
                props.push_reserved(length);
                props.push_reserved(name);
                (heap.realm(realm).ctor_shape, props)
            }
            None => (
                heap.realm(realm).native_fn_shape,
                PropSlots::two(length, name),
            ),
        };
        heap.objects.insert(
            &heap.ledger,
            JsObject::new(
                shape,
                props,
                ObjectFlags::EXTENSIBLE | ObjectFlags::IS_CONSTRUCTOR,
                ObjectKind::NativeFunction(NativeFunctionData { function, realm }),
            ),
        )
    })?;
    let ctor = ctx.root(Value::object(id))?;
    if let Some(prototype) = prototype {
        let key = crate::atom::Atom::get("constructor");
        super::define_data(
            ctx,
            prototype,
            key,
            ctor,
            PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
        )?;
    }
    set_intrinsic(ctx, which, id);
    Ok(ctor)
}

/// The `NativeFnId` of `table[index]`, for a table listed with a family.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn native_id(table: &'static [Native], index: usize) -> NativeFnId {
    debug_assert!(index < table.len());
    let base = table_base(table).expect("a native table is listed with its family");
    NativeFnId(base + index as u16)
}

#[cfg_attr(not(test), allow(dead_code))]
fn table_base(table: &'static [Native]) -> Option<u16> {
    let mut base = usize::from(NATIVE_BASE);
    for family in FAMILIES {
        for &listed in family.natives {
            if std::ptr::eq(listed, table) {
                return u16::try_from(base).ok();
            }
            base += listed.len();
        }
    }
    None
}

/// The function of a `NativeFnId` from a family's table.
pub(crate) fn native(id: NativeFnId) -> Option<NativeFn> {
    let mut offset = usize::from(id.0.checked_sub(NATIVE_BASE)?);
    for family in FAMILIES {
        for table in family.natives {
            if let Some(entry) = table.get(offset) {
                return Some(entry.call);
            }
            offset -= table.len();
        }
    }
    None
}

/// Installs a table's methods and getters on `target`. Its constructors are
/// made with [`new_constructor`] and [`native_id`] instead.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn install_natives<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    target: Handle<'s>,
    table: &'static [Native],
) -> JsResult<()> {
    let base = table_base(table).expect("a native table is listed with its family");
    for (index, entry) in table.iter().enumerate() {
        let id = NativeFnId(base + index as u16);
        let target = ctx.get(target);
        ctx.with_scope(|ctx| {
            let target = ctx.root(target)?;
            let key = ctx.intern_str(entry.name)?;
            match entry.kind {
                NativeKind::Method => {
                    super::install_method(ctx, target, key, id, entry.name, u32::from(entry.length))
                }
                NativeKind::Getter => {
                    let name = format!("get {}", entry.name);
                    super::install_accessor(ctx, target, key, Some((id, &name)), None, true)
                }
                NativeKind::Constructor => Ok(()),
            }
        })?;
    }
    Ok(())
}

/// Defines the global `name` for `which`, created when first read.
///
/// On a global that already has `name` or takes no new properties, such as a
/// realm whose built-ins are installed again, the family is created and
/// defined through the ordinary checks, so a non-configurable value stays.
pub(crate) fn define_lazy_global(
    ctx: &mut ExecCtx<'_, '_>,
    name: &str,
    which: Intrinsic,
    flags: PropFlags,
) -> JsResult<()> {
    define_lazy_property(ctx, ctx.realm().global_object, name, which, flags)
}

pub(crate) fn define_lazy_property(
    ctx: &mut ExecCtx<'_, '_>,
    target: ObjId,
    name: &str,
    which: Intrinsic,
    flags: PropFlags,
) -> JsResult<()> {
    let key = ctx.intern_str(name)?;
    let fresh = {
        let heap = ctx.heap();
        let object = heap.object(target);
        object.flags.contains(ObjectFlags::EXTENSIBLE)
            && !matches!(object.data, ObjectData::Proxy(_))
            && heap.shape(object.shape).find(key).is_none()
    };
    if fresh && let Some(sentinel) = Value::lazy_intrinsic(which.index, ctx.realm_id().index()) {
        return crate::ops::property::define_auto_native(ctx, target, key, flags, sentinel);
    }
    let object = ctx.intrinsic(which)?;
    let target = ctx.root(Value::object(target))?;
    let object = ctx.root(Value::object(object))?;
    super::define_data(ctx, target, key, object, flags)
}

/// The object a lazy intrinsic sentinel stands for, creating its family.
pub(crate) fn materialize(
    ctx: &mut ExecCtx<'_, '_>,
    index: u16,
    realm_index: u32,
) -> JsResult<ObjId> {
    let realm = ctx
        .heap()
        .realms
        .live_id(realm_index)
        .expect("missing lazy intrinsic realm");
    let family = FAMILIES
        .iter()
        .position(|family| family.slots().contains(&usize::from(index)))
        .expect("lazy intrinsic of no family");
    ctx.intrinsic_in(realm, Intrinsic::new(index, family as u8))
}

/// Whether `key` names a property that `define_lazy_global` gave a sentinel.
#[cfg(test)]
pub(crate) fn is_pending(ctx: &ExecCtx<'_, '_>, object: ObjId, key: crate::atom::PropKey) -> bool {
    let heap = ctx.heap();
    let object = heap.object(object);
    heap.shape(object.shape)
        .find(key)
        .is_some_and(|(slot, _)| object.props()[slot].as_lazy_intrinsic().is_some())
}

#[cfg(test)]
mod tests;
