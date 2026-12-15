use std::cell::Cell;

use sandbolt_bytecode::{BuiltinAtom, UnitAtom};

use crate::arena::Arena;
use crate::atom::{Atom, AtomTable, KeyKind, PropKey};
use crate::heap::Heap;
use crate::object::{JsObject, ObjectData, ObjectFlags};
use crate::shape::{PropFlags, Shape};
use crate::string::JsString;
use crate::symbol::{SymbolData, SymbolRegistry};
use crate::value::*;
use crate::vm::{CompiledFunc, InlineCache, PrimCacheTag};

#[inline]
pub(super) fn get_field(
    heap: &Heap,
    function: &CompiledFunc,
    cell: &Cell<InlineCache>,
    atom: UnitAtom,
    receiver: Value,
    realm: RealmId,
) -> Option<Value> {
    match cell.get() {
        InlineCache::Own { shape, slot, .. } => {
            let id = receiver.as_object()?;
            let object = heap.object(id);
            if object.shape == shape {
                let value = object.props()[slot as usize];
                if !value.is_auto_native() {
                    return Some(value);
                }
                return None;
            }
        }
        InlineCache::Proto1 {
            shape,
            holder,
            holder_shape,
            slot,
        } => {
            let id = receiver.as_object()?;
            let object = heap.object(id);
            if object.shape == shape {
                // The live object traces its shape, which traces its prototype `holder`.
                let proto = heap.object(holder);
                if proto.shape == holder_shape {
                    let value = proto.props()[slot as usize];
                    if !value.is_auto_native() {
                        return Some(value);
                    }
                    return None;
                }
            }
        }
        InlineCache::Proto2 {
            shape,
            middle,
            middle_shape,
            holder,
            holder_shape,
            slot,
        } => {
            let id = receiver.as_object()?;
            let object = heap.object(id);
            if object.shape == shape && ordinary_cache_object(object) {
                // Each matching live shape traces the next object in the chain.
                let proto = heap.object(middle);
                if proto.shape == middle_shape && ordinary_cache_object(proto) {
                    let proto = heap.object(holder);
                    if proto.shape == holder_shape && ordinary_cache_object(proto) {
                        let value = proto.props()[slot as usize];
                        return (!value.is_auto_native()).then_some(value);
                    }
                }
            }
        }
        InlineCache::Primitive {
            tag,
            realm: cached_realm,
            holder,
            holder_shape,
            slot,
        } => {
            if realm == cached_realm && tag_matches(tag, receiver) {
                // The active realm traces its intrinsic prototype `holder`.
                let proto = heap.object(holder);
                if proto.shape == holder_shape {
                    let value = proto.props()[slot as usize];
                    if !value.is_auto_native() {
                        return Some(value);
                    }
                    return None;
                }
            }
        }
        InlineCache::ArrayLength => {
            if let Some(id) = receiver.as_object()
                && let ObjectData::Array(array) = &heap.object(id).data
            {
                return Some(length_value(array.length));
            }
        }
        InlineCache::StringLength => {
            if let ValueKind::String(id) = receiver.decode() {
                return Some(Value::int32(heap.string(id).len() as i32));
            }
        }
        InlineCache::OwnExoticKey { shape, slot } => {
            let id = receiver.as_object()?;
            let object = heap.object(id);
            if object.shape == shape && ordinary_cache_object(object) {
                let value = object.props()[slot as usize];
                return (!value.is_auto_native()).then_some(value);
            }
        }
        InlineCache::Proto1ExoticKey {
            shape,
            holder,
            holder_shape,
            slot,
        } => {
            let id = receiver.as_object()?;
            let object = heap.object(id);
            if object.shape == shape && ordinary_cache_object(object) {
                let proto = heap.object(holder);
                if proto.shape == holder_shape {
                    let value = proto.props()[slot as usize];
                    return (!value.is_auto_native()).then_some(value);
                }
            }
        }
        _ => {}
    }
    fill_get_field(heap, function, cell, atom, receiver, realm)
}

#[inline]
pub(super) fn length_value(len: u32) -> Value {
    if len <= i32::MAX as u32 {
        Value::int32(len as i32)
    } else {
        Value::number(f64::from(len))
    }
}

#[inline]
fn is_plain_for_key(heap: &Heap, object: &JsObject, key: crate::atom::PropKey) -> bool {
    if matches!(object.data, ObjectData::MappedArguments(_)) {
        return false;
    }
    if !object.flags.contains(ObjectFlags::IS_EXOTIC) {
        return true;
    }
    matches!(
        object.data,
        ObjectData::Array(_) | ObjectData::StringObject(_)
    ) && heap.array_index(key).is_none()
        && key != crate::atom::PropKey::atom(Atom::LENGTH)
}

/// Whether an exotic object can answer `key` itself rather than from its
/// shape. Arrays and String objects answer `length` and array indices, mapped
/// `arguments` answer indices, and typed arrays answer canonical numeric
/// strings. Proxies and module namespaces answer every key, but their shapes
/// hold no key such a read can name and lead to no prototype.
fn exotic_key(atoms: &AtomTable, strings: &Arena<JsString>, key: PropKey) -> bool {
    key == PropKey::atom(Atom::LENGTH) || atoms.canonical_numeric(strings, key).is_some()
}

/// Checks for keys that could need special handling on an `Own` write hit.
/// A hit requires a writable property in the receiver's shape. Array shapes
/// omit `length`, String objects make it read-only, and typed array shapes
/// omit numeric keys. An array index in the shape is already below
/// `length`, so only the slot needs updating.
///
/// That leaves mapped indices of `arguments`. They all fit in inline index
/// keys. Skipping these keys when filling the cache avoids a check on each
/// hit. The test needs no string lookup, so the write path needs no extra
/// arguments.
fn exotic_write_key(key: PropKey) -> bool {
    matches!(key.decode(), KeyKind::Index(_))
}

#[inline]
fn ordinary_cache_object(object: &JsObject) -> bool {
    !object.flags.contains(ObjectFlags::IS_EXOTIC)
        && !matches!(object.data, ObjectData::MappedArguments(_))
}

#[inline]
fn tag_matches(tag: PrimCacheTag, value: Value) -> bool {
    match tag {
        PrimCacheTag::String => matches!(value.decode(), ValueKind::String(_)),
        PrimCacheTag::Number => value.is_number(),
    }
}

#[cold]
fn fill_get_field(
    heap: &Heap,
    function: &CompiledFunc,
    cell: &Cell<InlineCache>,
    atom: UnitAtom,
    receiver: Value,
    realm: RealmId,
) -> Option<Value> {
    if atom.raw() == BuiltinAtom::Length as u32 {
        if let Some(id) = receiver.as_object()
            && let ObjectData::Array(array) = &heap.object(id).data
        {
            cell.set(InlineCache::ArrayLength);
            return Some(length_value(array.length));
        }
        if let ValueKind::String(id) = receiver.decode() {
            cell.set(InlineCache::StringLength);
            return Some(Value::int32(heap.string(id).len() as i32));
        }
    }
    if let Some(id) = receiver.as_object() {
        let object = heap.object(id);
        let key = super::compiled_key(heap, function, atom);
        if !is_plain_for_key(heap, object, key) {
            return None;
        }
        let shape = heap.shape(object.shape);
        if shape.is_mutable() {
            return None;
        }
        if let Some((slot, flags)) = shape.find(key) {
            if flags.contains(PropFlags::ACCESSOR) {
                return None;
            }
            let value = object.props()[slot];
            if value.is_auto_native() {
                return None;
            }
            let shape = object.shape;
            let slot = slot as u32;
            cell.set(if exotic_key(&heap.atoms, &heap.strings, key) {
                InlineCache::OwnExoticKey { shape, slot }
            } else {
                InlineCache::Own { shape, slot, flags }
            });
            return Some(value);
        }
        let holder = shape.proto?;
        let proto = heap.object(holder);
        if !is_plain_for_key(heap, proto, key) {
            return None;
        }
        let proto_shape = heap.shape(proto.shape);
        if proto_shape.is_mutable() {
            return None;
        }
        let Some((slot, flags)) = proto_shape.find(key) else {
            if !ordinary_cache_object(object) || !ordinary_cache_object(proto) {
                return None;
            }
            let middle = holder;
            let middle_shape = proto.shape;
            let holder = proto_shape.proto?;
            let proto = heap.object(holder);
            let proto_shape = heap.shape(proto.shape);
            if !ordinary_cache_object(proto) || proto_shape.is_mutable() {
                return None;
            }
            let (slot, flags) = proto_shape.find(key)?;
            let value = proto.props()[slot];
            if flags.contains(PropFlags::ACCESSOR) || value.is_auto_native() {
                return None;
            }
            cell.set(InlineCache::Proto2 {
                shape: object.shape,
                middle,
                middle_shape,
                holder,
                holder_shape: proto.shape,
                slot: slot as u32,
            });
            return Some(value);
        };
        if flags.contains(PropFlags::ACCESSOR) {
            return None;
        }
        let value = proto.props()[slot];
        if value.is_auto_native() {
            return None;
        }
        let (shape, holder_shape, slot) = (object.shape, proto.shape, slot as u32);
        cell.set(if exotic_key(&heap.atoms, &heap.strings, key) {
            InlineCache::Proto1ExoticKey {
                shape,
                holder,
                holder_shape,
                slot,
            }
        } else {
            InlineCache::Proto1 {
                shape,
                holder,
                holder_shape,
                slot,
            }
        });
        return Some(value);
    }

    let (tag, holder) = match receiver.decode() {
        ValueKind::String(_) => {
            let key = super::compiled_key(heap, function, atom);
            if heap.array_index(key).is_some() || key == crate::atom::PropKey::atom(Atom::LENGTH) {
                return None;
            }
            (PrimCacheTag::String, heap.realm(realm).string_proto)
        }
        ValueKind::Int32(_) | ValueKind::Float64(_) => {
            (PrimCacheTag::Number, heap.realm(realm).number_proto)
        }
        _ => return None,
    };
    let key = super::compiled_key(heap, function, atom);
    let proto = heap.object(holder);
    if !is_plain_for_key(heap, proto, key) {
        return None;
    }
    let proto_shape = heap.shape(proto.shape);
    if proto_shape.is_mutable() {
        return None;
    }
    let (slot, flags) = proto_shape.find(key)?;
    if flags.contains(PropFlags::ACCESSOR) {
        return None;
    }
    let value = proto.props()[slot];
    if value.is_auto_native() {
        return None;
    }
    cell.set(InlineCache::Primitive {
        tag,
        realm,
        holder,
        holder_shape: proto.shape,
        slot: slot as u32,
    });
    Some(value)
}

#[derive(Clone, Copy, Debug)]
pub(super) enum PutFieldResult {
    Done,
    TransitionGrow { id: ObjId, to_shape: ShapeId },
    Slow,
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn put_field(
    objects: &mut Arena<JsObject>,
    shapes: &Arena<Shape>,
    symbols: &Arena<SymbolData>,
    symbol_registry: &SymbolRegistry,
    building_shapes: bool,
    function: &CompiledFunc,
    cell: &Cell<InlineCache>,
    atom: UnitAtom,
    receiver: Value,
    value: Value,
) -> PutFieldResult {
    let Some(id) = receiver.as_object() else {
        return PutFieldResult::Slow;
    };
    match cell.get() {
        InlineCache::Own { shape, slot, flags } => {
            let object = objects.write(id).unwrap();
            if object.shape == shape && flags.contains(PropFlags::WRITABLE) {
                object.props_mut()[slot as usize] = value;
                return PutFieldResult::Done;
            }
        }
        InlineCache::Transition {
            from_shape,
            to_shape,
            slot,
            proto,
            proto_shape,
        } => {
            if !building_shapes && shapes.get_weak(to_shape).is_some() {
                let shape_ok = {
                    let object = objects.get(id).unwrap();
                    object.shape == from_shape
                        && object.flags.contains(ObjectFlags::EXTENSIBLE)
                        && !object.flags.contains(ObjectFlags::IS_PROTOTYPE)
                        && !object.flags.contains(ObjectFlags::IS_EXOTIC)
                        && !matches!(object.data, ObjectData::MappedArguments(_))
                        && object.props().len() == slot as usize
                };
                if shape_ok
                    && proto.is_none_or(|p_id| {
                        objects
                            .get_weak(p_id)
                            .is_some_and(|p| p.shape == proto_shape)
                    })
                {
                    let object = objects.write(id).unwrap();
                    if object.props().len() < object.props_capacity() {
                        object.props_mut().push_reserved(value);
                        object.shape = to_shape;
                        #[cfg(feature = "ctor-counts")]
                        crate::ctor_count::pend(crate::ctor_count::Event::AddCacheHit);
                        return PutFieldResult::Done;
                    }
                    return PutFieldResult::TransitionGrow { id, to_shape };
                }
            }
        }
        InlineCache::ArrayLength => {
            if let ValueKind::Int32(n) = value.decode()
                && n >= 0
            {
                let object = objects.write(id).unwrap();
                if object.flags.contains(ObjectFlags::FAST_ARRAY)
                    && !object.flags.contains(ObjectFlags::IS_PROTOTYPE)
                    && let ObjectData::Array(array) = &mut object.data
                    && array.length_writable
                    && (n as u32) <= array.length
                {
                    let n = n as u32;
                    if (n as usize) < array.elements.len() {
                        array.elements.truncate(n as usize);
                    }
                    array.length = n;
                    return PutFieldResult::Done;
                }
            }
            return PutFieldResult::Slow;
        }
        _ => {}
    }
    fill_put_field(
        objects,
        shapes,
        symbols,
        symbol_registry,
        building_shapes,
        function,
        cell,
        atom,
        id,
        value,
    )
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn fill_put_field(
    objects: &mut Arena<JsObject>,
    shapes: &Arena<Shape>,
    symbols: &Arena<SymbolData>,
    symbol_registry: &SymbolRegistry,
    building_shapes: bool,
    function: &CompiledFunc,
    cell: &Cell<InlineCache>,
    atom: UnitAtom,
    id: ObjId,
    value: Value,
) -> PutFieldResult {
    // A two-link add entry hits here, so put_field's own hits keep their code.
    #[cfg(feature = "inherited-adds")]
    if let Some(result) = chain_add(objects, shapes, building_shapes, cell.get(), id, value) {
        return result;
    }
    if atom.raw() == BuiltinAtom::Length as u32
        && matches!(objects.get(id).unwrap().data, ObjectData::Array(_))
    {
        if let ValueKind::Int32(n) = value.decode()
            && n >= 0
        {
            let object = objects.write(id).unwrap();
            if object.flags.contains(ObjectFlags::FAST_ARRAY)
                && !object.flags.contains(ObjectFlags::IS_PROTOTYPE)
                && let ObjectData::Array(array) = &mut object.data
                && array.length_writable
                && (n as u32) <= array.length
            {
                let n = n as u32;
                if (n as usize) < array.elements.len() {
                    array.elements.truncate(n as usize);
                }
                array.length = n;
                cell.set(InlineCache::ArrayLength);
                return PutFieldResult::Done;
            }
        }
        return PutFieldResult::Slow;
    }
    let object = objects.get(id).unwrap();
    if object.flags.contains(ObjectFlags::IS_EXOTIC)
        || object.flags.contains(ObjectFlags::IS_PROTOTYPE)
        || matches!(object.data, ObjectData::MappedArguments(_))
    {
        return PutFieldResult::Slow;
    }
    let shape_id = object.shape;
    let shape = shapes.get(shape_id).unwrap();
    if shape.is_mutable() {
        return PutFieldResult::Slow;
    }
    let key = super::compiled_key_parts(symbols, symbol_registry, function, atom);
    let Some((slot, flags)) = shape.find(key) else {
        if !building_shapes
            && object.flags.contains(ObjectFlags::EXTENSIBLE)
            && shape.props.len() < crate::shape::MAX_SHARED_SHAPE_PROPS
        {
            let change = crate::shape::ShapeProp {
                key,
                flags: PropFlags::DEFAULT_DATA,
            };
            if let Some(to_shape) =
                shape.find_transition(change, |target| shapes.get_weak(target).is_some())
            {
                #[cfg(feature = "inherited-adds")]
                let proto_ok = match add_links(objects, shapes, shape.proto, key) {
                    Some(AddLinks::Null) => Some((None, shape_id)),
                    Some(AddLinks::One(proto, proto_shape)) => Some((Some(proto), proto_shape)),
                    Some(AddLinks::Two {
                        middle,
                        middle_shape,
                        holder_shape,
                    }) => {
                        let slot = shape.props.len() as u32;
                        cell.set(InlineCache::TransitionChain {
                            from_shape: shape_id,
                            to_shape,
                            slot,
                            middle,
                            middle_shape,
                            holder_shape,
                        });
                        let obj = objects.write(id).unwrap();
                        if obj.props().len() == slot as usize {
                            if obj.props().len() < obj.props_capacity() {
                                obj.props_mut().push_reserved(value);
                                obj.shape = to_shape;
                                #[cfg(feature = "ctor-counts")]
                                crate::ctor_count::pend(crate::ctor_count::Event::AddCacheFill);
                                return PutFieldResult::Done;
                            }
                            return PutFieldResult::TransitionGrow { id, to_shape };
                        }
                        return PutFieldResult::Slow;
                    }
                    None => None,
                };
                #[cfg(not(feature = "inherited-adds"))]
                let proto_ok = match shape.proto {
                    None => Some((None, shape_id)),
                    Some(p_id) => {
                        let p = objects.get(p_id).unwrap();
                        if !p.flags.contains(ObjectFlags::IS_EXOTIC)
                            && !matches!(p.data, ObjectData::MappedArguments(_))
                        {
                            let ps = shapes.get(p.shape).unwrap();
                            if !ps.is_mutable() && ps.proto.is_none() && ps.find(key).is_none() {
                                Some((Some(p_id), p.shape))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                };
                if let Some((proto, proto_shape)) = proto_ok {
                    let slot = shape.props.len() as u32;
                    cell.set(InlineCache::Transition {
                        from_shape: shape_id,
                        to_shape,
                        slot,
                        proto,
                        proto_shape,
                    });
                    let obj = objects.write(id).unwrap();
                    if obj.props().len() == slot as usize {
                        if obj.props().len() < obj.props_capacity() {
                            obj.props_mut().push_reserved(value);
                            obj.shape = to_shape;
                            #[cfg(feature = "ctor-counts")]
                            crate::ctor_count::pend(crate::ctor_count::Event::AddCacheFill);
                            return PutFieldResult::Done;
                        }
                        return PutFieldResult::TransitionGrow { id, to_shape };
                    }
                }
            }
        }
        return PutFieldResult::Slow;
    };
    if flags.contains(PropFlags::ACCESSOR) || !flags.contains(PropFlags::WRITABLE) {
        return PutFieldResult::Slow;
    }
    // The receiver is ordinary, so this write is right, but an entry for an
    // exotic write key could answer for an exotic receiver later.
    if !exotic_write_key(key) {
        cell.set(InlineCache::Own {
            shape: shape_id,
            slot: slot as u32,
            flags,
        });
    }
    objects.write(id).unwrap().props_mut()[slot] = value;
    PutFieldResult::Done
}

/// Applies a `TransitionChain` entry if the receiver still has the source
/// shape and enough space. The first prototype must retain its immutable
/// shape. That shape identifies the second prototype and the cache checks
/// its shape too.
#[cfg(feature = "inherited-adds")]
fn chain_add(
    objects: &mut Arena<JsObject>,
    shapes: &Arena<Shape>,
    building_shapes: bool,
    entry: InlineCache,
    id: ObjId,
    value: Value,
) -> Option<PutFieldResult> {
    let InlineCache::TransitionChain {
        from_shape,
        to_shape,
        slot,
        middle,
        middle_shape,
        holder_shape,
    } = entry
    else {
        return None;
    };
    if building_shapes || shapes.get_weak(to_shape).is_none() {
        return None;
    }
    let object = objects.get(id).unwrap();
    let receiver_ok = object.shape == from_shape
        && object.flags.contains(ObjectFlags::EXTENSIBLE)
        && !object.flags.contains(ObjectFlags::IS_PROTOTYPE)
        && ordinary_cache_object(object)
        && object.props().len() == slot as usize;
    if !receiver_ok
        || objects
            .get_weak(middle)
            .is_none_or(|p| p.shape != middle_shape)
    {
        return None;
    }
    let holder = shapes.get_weak(middle_shape)?.proto?;
    if objects
        .get_weak(holder)
        .is_none_or(|h| h.shape != holder_shape)
    {
        return None;
    }
    #[cfg(test)]
    super::fixed_ctor::bump(&super::fixed_ctor::CONTROL_HITS);
    let object = objects.write(id).unwrap();
    if object.props().len() < object.props_capacity() {
        object.props_mut().push_reserved(value);
        object.shape = to_shape;
        #[cfg(feature = "ctor-counts")]
        crate::ctor_count::pend(crate::ctor_count::Event::AddCacheHit);
        return Some(PutFieldResult::Done);
    }
    Some(PutFieldResult::TransitionGrow { id, to_shape })
}

/// The prototypes an add cache checks when it hits.
#[cfg(feature = "inherited-adds")]
enum AddLinks {
    /// The receiver has no prototype.
    Null,
    /// The prototype holds the key as writable data, or ends the chain.
    One(ObjId, ShapeId),
    /// The prototype lacks the key, and its prototype, the holder, holds it
    /// as writable data or ends the chain.
    Two {
        middle: ObjId,
        middle_shape: ShapeId,
        holder_shape: ShapeId,
    },
}

/// Checks whether an ordinary [[Set]] of `key` adds an own data property to
/// an extensible ordinary receiver with prototype `proto`. Examines up to
/// two ordinary prototypes with immutable shapes. The chain must end or its
/// first matching descriptor must be writable data.
///
/// A setter, read-only property, exotic object, or third prototype rules
/// out this optimization. The new property shadows any inherited value, so
/// there's no need to read it.
#[cfg(feature = "inherited-adds")]
fn add_links(
    objects: &Arena<JsObject>,
    shapes: &Arena<Shape>,
    proto: Option<ObjId>,
    key: crate::atom::PropKey,
) -> Option<AddLinks> {
    // `Some((shape, None))` means the key is writable data here.
    // `Some((shape, Some(next)))` means it's missing and the chain
    // continues at `next`.
    let link = |id: ObjId| -> Option<(ShapeId, Option<Option<ObjId>>)> {
        let object = objects.get(id)?;
        if !ordinary_cache_object(object) {
            return None;
        }
        let shape = shapes.get(object.shape)?;
        if shape.is_mutable() {
            return None;
        }
        match shape.find(key) {
            Some((_, flags)) => {
                let writable =
                    !flags.contains(PropFlags::ACCESSOR) && flags.contains(PropFlags::WRITABLE);
                #[cfg(test)]
                if writable {
                    super::fixed_ctor::bump(&super::fixed_ctor::CONTROL_HITS);
                }
                writable.then_some((object.shape, None))
            }
            None => Some((object.shape, Some(shape.proto))),
        }
    };
    let Some(middle) = proto else {
        return Some(AddLinks::Null);
    };
    let (middle_shape, next) = link(middle)?;
    let Some(Some(holder)) = next else {
        return Some(AddLinks::One(middle, middle_shape));
    };
    let (holder_shape, after) = link(holder)?;
    matches!(after, None | Some(None)).then_some(AddLinks::Two {
        middle,
        middle_shape,
        holder_shape,
    })
}

/// Where a global name's binding is.
#[derive(Clone, Copy)]
pub(super) enum GlobalBinding {
    /// A data property of the global object, at `slot`.
    Property { slot: usize, key: Value },
    /// A lexical binding of the global scope.
    Lexical {
        binding: VarRefId,
        writable: bool,
        key: Value,
    },
}

#[inline]
fn global_data_slot(
    object: &JsObject,
    slot: usize,
    flags: PropFlags,
    writing: bool,
    want_ref_key: bool,
) -> bool {
    !flags.contains(PropFlags::ACCESSOR)
        && (!writing || flags.contains(PropFlags::WRITABLE))
        && (writing || want_ref_key || !object.props()[slot].is_auto_native())
}

#[inline]
fn dictionary_global_data_slot(
    heap: &Heap,
    object: &JsObject,
    slot: usize,
    key: PropKey,
    writing: bool,
    want_ref_key: bool,
) -> bool {
    // Deletion and compaction can change the slot without changing the shape ID.
    // Writes to a prototype also have to run the intrinsic invalidators.
    (!writing || !object.flags.contains(ObjectFlags::IS_PROTOTYPE))
        && heap
            .shape(object.shape)
            .props
            .get(slot)
            .is_some_and(|prop| {
                prop.key == key
                    && !prop.is_deleted()
                    && global_data_slot(object, slot, prop.flags, writing, want_ref_key)
            })
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn global_slot(
    heap: &Heap,
    function: &CompiledFunc,
    cell: &Cell<InlineCache>,
    atom: UnitAtom,
    object: &JsObject,
    writing: bool,
    want_ref_key: bool,
    epoch: usize,
    modules: &[ModId],
    realm: RealmId,
) -> Option<GlobalBinding> {
    match cell.get() {
        InlineCache::Global {
            realm: cached_realm,
            shape,
            slot,
            flags,
            epoch: cached_epoch,
            key,
        } if cached_realm == realm
            && cached_epoch == epoch
            && shape == object.shape
            && (!writing || flags.contains(PropFlags::WRITABLE))
            && (!want_ref_key || key != Value::EMPTY)
            && (writing || want_ref_key || !object.props()[slot as usize].is_auto_native()) =>
        {
            return Some(GlobalBinding::Property {
                slot: slot as usize,
                key,
            });
        }
        InlineCache::GlobalDict {
            realm: cached_realm,
            shape,
            slot,
            prop_key,
            epoch: cached_epoch,
            key,
        } if cached_realm == realm
            && cached_epoch == epoch
            && shape == object.shape
            && (!want_ref_key || key != Value::EMPTY)
            && dictionary_global_data_slot(
                heap,
                object,
                slot as usize,
                prop_key,
                writing,
                want_ref_key,
            ) =>
        {
            return Some(GlobalBinding::Property {
                slot: slot as usize,
                key,
            });
        }
        InlineCache::GlobalLexical {
            realm: cached_realm,
            epoch: cached_epoch,
            binding,
            writable,
            key,
        } if cached_realm == realm
            && cached_epoch == epoch
            && (!want_ref_key || key != Value::EMPTY) =>
        {
            return Some(GlobalBinding::Lexical {
                binding,
                writable,
                key,
            });
        }
        _ => {}
    }
    fill_global(
        heap,
        function,
        cell,
        atom,
        object,
        writing,
        want_ref_key,
        epoch,
        modules,
        realm,
    )
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn fill_global(
    heap: &Heap,
    function: &CompiledFunc,
    cell: &Cell<InlineCache>,
    atom: UnitAtom,
    object: &JsObject,
    writing: bool,
    want_ref_key: bool,
    epoch: usize,
    modules: &[ModId],
    realm: RealmId,
) -> Option<GlobalBinding> {
    let key = super::compiled_key(heap, function, atom);
    let ref_value = if want_ref_key {
        let crate::atom::KeyKind::String(atom) = key.decode() else {
            return None;
        };
        Value::string(heap.atoms.dynamic_string(atom)?)
    } else {
        Value::EMPTY
    };
    if let Some((binding, writable)) = super::bindings::lexical_in(heap, modules, realm, key) {
        cell.set(InlineCache::GlobalLexical {
            realm,
            epoch,
            binding,
            writable,
            key: ref_value,
        });
        return Some(GlobalBinding::Lexical {
            binding,
            writable,
            key: ref_value,
        });
    }
    if object.flags.contains(ObjectFlags::IS_EXOTIC)
        || (writing && object.flags.contains(ObjectFlags::IS_PROTOTYPE))
    {
        return None;
    }
    let shape = heap.shape(object.shape);
    if shape.is_building() {
        return None;
    }
    let (slot, flags) = shape.find(key)?;
    if !global_data_slot(object, slot, flags, writing, want_ref_key) {
        return None;
    }
    cell.set(if shape.is_dictionary() {
        InlineCache::GlobalDict {
            realm,
            shape: object.shape,
            slot: slot as u32,
            prop_key: key,
            epoch,
            key: ref_value,
        }
    } else {
        InlineCache::Global {
            realm,
            shape: object.shape,
            slot: slot as u32,
            flags,
            epoch,
            key: ref_value,
        }
    });
    Some(GlobalBinding::Property {
        slot,
        key: ref_value,
    })
}

#[inline]
pub(super) fn resolved_ref_slot(
    heap: &Heap,
    cell: &Cell<InlineCache>,
    object: &JsObject,
    writing: bool,
    str_id: StrId,
    realm: RealmId,
) -> Option<usize> {
    let target = Value::string(str_id);
    match cell.get() {
        InlineCache::ResolvedRef {
            realm: cached_realm,
            shape,
            slot,
            flags,
            key,
        } if cached_realm == realm
            && shape == object.shape
            && key == target
            && (!writing || flags.contains(PropFlags::WRITABLE))
            && (writing || !object.props()[slot as usize].is_auto_native()) =>
        {
            return Some(slot as usize);
        }
        InlineCache::ResolvedRefDict {
            realm: cached_realm,
            shape,
            slot,
            prop_key,
            key,
        } if cached_realm == realm
            && shape == object.shape
            && key == target
            && dictionary_global_data_slot(
                heap,
                object,
                slot as usize,
                prop_key,
                writing,
                false,
            ) =>
        {
            return Some(slot as usize);
        }
        _ => {}
    }
    fill_resolved_ref(heap, cell, object, writing, str_id, realm)
}

#[cold]
fn fill_resolved_ref(
    heap: &Heap,
    cell: &Cell<InlineCache>,
    object: &JsObject,
    writing: bool,
    str_id: StrId,
    realm: RealmId,
) -> Option<usize> {
    if object.flags.contains(ObjectFlags::IS_EXOTIC)
        || (writing && object.flags.contains(ObjectFlags::IS_PROTOTYPE))
    {
        return None;
    }
    let key = heap.atoms.find(&heap.strings, str_id)?;
    let shape = heap.shape(object.shape);
    if shape.is_building() {
        return None;
    }
    let (slot, flags) = shape.find(key)?;
    if !global_data_slot(object, slot, flags, writing, false) {
        return None;
    }
    cell.set(if shape.is_dictionary() {
        InlineCache::ResolvedRefDict {
            realm,
            shape: object.shape,
            slot: slot as u32,
            prop_key: key,
            key: Value::string(str_id),
        }
    } else {
        InlineCache::ResolvedRef {
            realm,
            shape: object.shape,
            slot: slot as u32,
            flags,
            key: Value::string(str_id),
        }
    });
    Some(slot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{EvalOptions, JsEngine};
    use crate::atom::KeyKind;
    use crate::object::PropSlots;
    use crate::shape::ShapeProp;
    use crate::{EngineError, EngineLimits};

    fn cache_has(engine: &JsEngine, name: &str, predicate: impl Fn(InlineCache) -> bool) -> bool {
        let function = fast_code(engine.runtime().heap(), engine, name);
        function
            .fast
            .as_ref()
            .unwrap()
            .caches
            .iter()
            .any(|cell| predicate(cell.get()))
    }

    fn global_value(heap: &Heap, realm: crate::value::RealmId, name: &str) -> Value {
        let global = heap.object(heap.realm(realm).global_object);
        let key = heap.atoms.find_str(&heap.strings, name).unwrap();
        let (slot, _) = heap.shape(global.shape).find(key).unwrap();
        global.props()[slot]
    }

    fn fast_code<'a>(heap: &'a Heap, engine: &JsEngine, name: &str) -> &'a crate::vm::CompiledFunc {
        let id = global_value(heap, engine.default_realm(), name)
            .as_object()
            .unwrap();
        let ObjectData::BytecodeFunction(function) = &heap.object(id).data else {
            panic!("expected a bytecode function");
        };
        heap.bytecode
            .get(function.code)
            .unwrap()
            .compiled
            .as_ref()
            .unwrap()
    }

    fn second_prototype(engine: &JsEngine, name: &str) -> Option<(ObjId, ObjId)> {
        let function = fast_code(engine.runtime().heap(), engine, name);
        function
            .fast
            .as_ref()
            .unwrap()
            .caches
            .iter()
            .find_map(|cell| match cell.get() {
                InlineCache::Proto2 { middle, holder, .. } => Some((middle, holder)),
                _ => None,
            })
    }

    #[test]
    fn cached_prototype_length_does_not_shadow_array_length() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let options = EvalOptions::default();
        let warm = r#"
            const p = { length: 99 };
            const o = Object.create(p);
            const a = [1, 2, 3];
            Object.setPrototypeOf(a, p);
            function getLen(x) { return x.length; }
            getLen(o);
        "#;
        assert_eq!(engine.eval_to_string(warm, options.clone()).unwrap(), "99");
        assert!(cache_has(&engine, "getLen", |ic| matches!(
            ic,
            InlineCache::Proto1ExoticKey { .. }
        )));
        assert_eq!(engine.eval_to_string("getLen(a)", options).unwrap(), "3");
    }

    #[test]
    fn exotic_receivers_miss_ordinary_caches() {
        for (name, warm, read, expected, proto) in [
            (
                "array index",
                r#"
                const p = {0: 99};
                const o = Object.setPrototypeOf({}, p);
                const a = Object.setPrototypeOf([1, 2, 3], p);
                function read(x) { const {0: value} = x; return value; }
                read(o);
            "#,
                "read(a)",
                "1",
                true,
            ),
            (
                "array constructed with prototype",
                r#"
                function Ctor() {}
                Ctor.prototype = {length: 99};
                const o = Object.create(Ctor.prototype);
                const a = Reflect.construct(Array, [1, 2, 3], Ctor);
                function read(x) { return x.length; }
                read(o);
            "#,
                "read(a)",
                "3",
                true,
            ),
            (
                "string reparented length",
                r#"
                const p = {length: 99};
                const o = Object.create(p);
                const s = Object.setPrototypeOf(new String('abc'), p);
                function read(x) { return x.length; }
                read(o);
            "#,
                "read(s)",
                "3",
                true,
            ),
            (
                "string constructed index",
                r#"
                function Ctor() {}
                Ctor.prototype = {0: 99};
                const o = Object.create(Ctor.prototype);
                Object.defineProperty(o, 'length', {value: 0});
                const s = Reflect.construct(String, ['abc'], Ctor);
                function read(x) { const {0: value} = x; return value; }
                read(o);
            "#,
                "read(s)",
                "a",
                true,
            ),
            (
                "string own length",
                r#"
                function Ctor() {}
                Ctor.prototype = {};
                const o = Object.create(Ctor.prototype);
                Object.defineProperty(o, 'length', {value: 99});
                const s = Reflect.construct(String, ['abc'], Ctor);
                function read(x) { return x.length; }
                read(o);
            "#,
                "read(s)",
                "3",
                false,
            ),
            (
                "typed array length",
                r#"
                const p = {length: 99};
                const o = Object.create(p);
                const a = Object.setPrototypeOf(new Uint8Array([1, 2, 3]), p);
                function read(x) { return x.length; }
                read(o);
            "#,
                "read(a)",
                "99",
                true,
            ),
            (
                "typed array index",
                r#"
                const p = {0: 99};
                const o = Object.create(p);
                const a = Object.setPrototypeOf(new Uint8Array([1, 2, 3]), p);
                function read(x) { const {0: value} = x; return value; }
                read(o);
            "#,
                "read(a)",
                "1",
                true,
            ),
            (
                "typed array from array cache",
                r#"
                const p = {NaN: 99};
                const a = Object.setPrototypeOf([], p);
                const t = Object.setPrototypeOf(new Uint8Array(1), p);
                function read(x) { return x.NaN; }
                read(a);
            "#,
                "read(t)",
                "undefined",
                true,
            ),
            (
                "typed array negative zero from array cache",
                r#"
                const p = {'-0': 99};
                const a = Object.setPrototypeOf([], p);
                const t = Object.setPrototypeOf(new Uint8Array(1), p);
                function read(x) { const {'-0': value} = x; return value; }
                read(a);
            "#,
                "read(t)",
                "undefined",
                true,
            ),
            (
                "typed array fraction from array cache",
                r#"
                const p = {'1.5': 99};
                const a = Object.setPrototypeOf([], p);
                const t = Object.setPrototypeOf(new Uint8Array(1), p);
                function read(x) { const {'1.5': value} = x; return value; }
                read(a);
            "#,
                "read(t)",
                "undefined",
                true,
            ),
            (
                "typed array infinity from array cache",
                r#"
                const p = {Infinity: 99};
                const a = Object.setPrototypeOf([], p);
                const t = Object.setPrototypeOf(new Uint8Array(1), p);
                function read(x) { return x.Infinity; }
                read(a);
            "#,
                "read(t)",
                "undefined",
                true,
            ),
            (
                "mapped arguments index read",
                r#"
                const o = {0: 99};
                Object.defineProperties(o, {
                    length: {value: 1, writable: true, configurable: true},
                    callee: {value: undefined, writable: true, configurable: true},
                    [Symbol.iterator]: {value: undefined, writable: true, configurable: true}
                });
                function makeArgs(x) { x = 31; return arguments; }
                const a = makeArgs(7);
                function read(x) { const {0: value} = x; return value; }
                read(o);
            "#,
                "read(a)",
                "31",
                false,
            ),
            (
                "unmapped arguments index read",
                r#"
                function makeArgs(x) { 'use strict'; x = 31; return arguments; }
                const a = makeArgs(7);
                const o = Object.defineProperties({}, Object.getOwnPropertyDescriptors(a));
                function read(x) { const {0: value} = x; return value; }
                read(o);
            "#,
                "read(a)",
                "7",
                false,
            ),
        ] {
            let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
            let options = EvalOptions::default();
            let warm_value = engine.eval_to_string(warm, options.clone()).unwrap();
            let cache = cache_has(&engine, "read", |ic| {
                if proto {
                    matches!(
                        ic,
                        InlineCache::Proto1 { .. } | InlineCache::Proto1ExoticKey { .. }
                    )
                } else {
                    matches!(
                        ic,
                        InlineCache::Own { .. } | InlineCache::OwnExoticKey { .. }
                    )
                }
            });
            let result = engine.eval_to_string(read, options).unwrap();
            assert_eq!(
                result, expected,
                "{name}: warmed {warm_value}, cache entry present {cache}"
            );
        }
    }

    #[test]
    fn exotic_keys_are_length_and_canonical_numeric_strings() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let exotic = [
            "length",
            "0",
            "7",
            "4294967294",
            "4294967295",
            "-1",
            "-0",
            "1.5",
            "NaN",
            "Infinity",
            "-Infinity",
            "1e+21",
        ];
        let plain = [
            "push", "x", "01", "1.50", "+1", "-", "0x1", "1e21", " 1", "nan",
        ];
        let script = exotic
            .iter()
            .chain(&plain)
            .map(|key| format!("o[{key:?}] = 1;"))
            .collect::<String>();
        engine
            .eval(&format!("var o = {{}}; {script}"), EvalOptions::default())
            .unwrap();
        let heap = engine.runtime().heap();
        let key = |text: &str| heap.atoms.find_str(&heap.strings, text).unwrap();
        for text in exotic {
            assert!(exotic_key(&heap.atoms, &heap.strings, key(text)), "{text}");
            let index = matches!(text, "0" | "7");
            assert_eq!(exotic_write_key(key(text)), index, "{text}");
        }
        for text in plain {
            assert!(!exotic_key(&heap.atoms, &heap.strings, key(text)), "{text}");
            assert!(!exotic_write_key(key(text)), "{text}");
        }
    }

    #[test]
    fn array_method_reads_keep_the_prototype_hit() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let warm = r#"
            var arr = [1, 2, 3];
            function methods(a) { return [a.push, a.pop]; }
            methods(arr);
            methods(arr)[0] === Array.prototype.push;
        "#;
        assert_eq!(
            engine.eval_to_string(warm, EvalOptions::default()).unwrap(),
            "true"
        );
        let heap = engine.runtime().heap();
        let function = fast_code(heap, &engine, "methods");
        let fast = function.fast.as_ref().unwrap();
        let site = |name: &str| {
            let key = heap.atoms.find_str(&heap.strings, name).unwrap();
            (0..fast.caches.len())
                .find(|&i| super::super::compiled_key(heap, function, fast.ic_atoms[i]) == key)
                .unwrap()
        };
        let (push, pop) = (site("push"), site("pop"));
        let entry = fast.caches[push].get();
        let InlineCache::Proto1 { holder, slot, .. } = entry else {
            panic!("expected a first-prototype entry for push, found {entry:?}");
        };
        let push_fn = heap.object(holder).props()[slot as usize];
        let receiver = global_value(heap, engine.default_realm(), "arr");
        // A hit answers from the entry without the key, so it gets the `pop`
        // site's key. A miss would refill the entry and answer with `pop`.
        let value = super::get_field(
            heap,
            function,
            &fast.caches[push],
            fast.ic_atoms[pop],
            receiver,
            engine.default_realm(),
        );
        assert_eq!(value, Some(push_fn));
        assert!(matches!(
            fast.caches[push].get(),
            InlineCache::Proto1 { holder: h, slot: s, .. } if h == holder && s == slot
        ));
    }

    #[test]
    fn write_fills_leave_index_keys_uncached() {
        // Scripts name no index key in a field write, so this points a
        // compiled write at index 0 by hand.
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let script = "var o = {0: 1}; function w(x) { x.zz = 2; } w({zz: 0});";
        engine.eval(script, EvalOptions::default()).unwrap();
        // Once the script entry is collected, w alone owns this atom table.
        engine.collect_garbage();
        let realm = engine.default_realm();
        let heap = &mut engine.runtime_mut().heap;
        let receiver = global_value(heap, realm, "o");
        let w = global_value(heap, realm, "w").as_object().unwrap();
        let ObjectData::BytecodeFunction(w) = &heap.object(w).data else {
            panic!("expected a bytecode function");
        };
        let code = w.code;
        let zz = heap.atoms.find_str(&heap.strings, "zz").unwrap();
        let zero = PropKey::index(0).unwrap();
        let compiled = heap
            .bytecode
            .write(code)
            .unwrap()
            .compiled
            .as_mut()
            .unwrap();
        let metadata = std::sync::Arc::get_mut(&mut compiled.metadata).unwrap();
        let named = metadata.atoms.iter().position(|&key| key == zz).unwrap();
        metadata.atoms[named] = zero;
        let function = heap.bytecode.get(code).unwrap().compiled.as_ref().unwrap();
        let fast = function.fast.as_ref().unwrap();
        let site = (0..fast.caches.len())
            .find(|&i| function.key(fast.ic_atoms[i]) == zero)
            .unwrap();
        let cell = Cell::new(InlineCache::Empty);
        let result = put_field(
            &mut heap.objects,
            &heap.shapes,
            &heap.symbols,
            &heap.symbol_registry,
            heap.building_shapes,
            function,
            &cell,
            fast.ic_atoms[site],
            receiver,
            Value::int32(5),
        );
        assert!(matches!(result, PutFieldResult::Done));
        assert!(matches!(cell.get(), InlineCache::Empty));
        let object = heap.object(receiver.as_object().unwrap());
        let (slot, _) = heap.shape(object.shape).find(zero).unwrap();
        assert_eq!(object.props()[slot], Value::int32(5));
    }

    #[test]
    fn two_link_read_follows_the_live_chain() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let options = EvalOptions::default();
        let warm = r#"
            var top = { answer: 1 }, mid = Object.create(top), bottom = Object.create(mid);
            function readTwo(o) { return o.answer; }
            readTwo(bottom);
        "#;
        assert_eq!(engine.eval_to_string(warm, options.clone()).unwrap(), "1");
        assert!(second_prototype(&engine, "readTwo").is_some());
        let changes = r#"
            top.answer = 2;
            const update = readTwo(bottom);
            mid.answer = 3;
            const shadow = readTwo(bottom);
            delete mid.answer;
            const unshadow = readTwo(bottom);
            Object.setPrototypeOf(mid, {answer: 4});
            const reparent = readTwo(bottom);
            bottom.marker = 5;
            Object.setPrototypeOf(mid, {get answer() { return this.marker; }});
            const getter = readTwo(bottom);
            const otherReceiver = Reflect.get(bottom, 'answer', {marker: 6});
            const superReceiver = { __proto__: mid, marker: 7, read() { return super.answer; } }.read();
            [update, shadow, unshadow, reparent, getter, otherReceiver, superReceiver].join('|');
        "#;
        assert_eq!(
            engine.eval_to_string(changes, options).unwrap(),
            "2|3|2|4|5|6|7"
        );
    }

    #[test]
    fn two_link_cache_leaves_dictionary_proxy_and_deeper_reads_to_lookup() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let script = r#"
            function dictionaryRead(o) { return o.answer; }
            function proxyRead(o) { return o.answer; }
            function deepRead(o) { return o.answer; }
            function lazyRead(o) { return o.Temporal; }
            const top = { answer: 1 }, mid = Object.create(top), bottom = Object.create(mid);
            for (let i = 0; i < 160; i++) mid['padding' + i] = i;
            const fromDictionary = dictionaryRead(bottom);
            const proxy = new Proxy(top, {get(target, key, receiver) { return receiver.marker; }});
            const proxyChild = Object.create(Object.create(proxy));
            Object.defineProperty(proxyChild, 'marker', { value: 2 });
            const fromProxy = proxyRead(proxyChild);
            const fromDeep = deepRead(Object.create(Object.create(Object.create({answer: 3}))));
            const lazy = lazyRead(Object.create(Object.create(globalThis)));
            [fromDictionary, fromProxy, fromDeep, typeof lazy].join('|');
        "#;
        assert_eq!(
            engine
                .eval_to_string(script, EvalOptions::default())
                .unwrap(),
            "1|2|3|object"
        );
        for name in ["dictionaryRead", "proxyRead", "deepRead", "lazyRead"] {
            assert!(second_prototype(&engine, name).is_none(), "{name}");
        }
    }

    #[test]
    fn two_link_witnesses_are_weak_and_hits_do_not_allocate() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<InlineCache>(), 48);
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let options = EvalOptions::default();
        let warm = r#"
            var old = Object.create(Object.create({answer: 1}));
            function readWeak(o) { return o.answer; }
            readWeak(old);
        "#;
        assert_eq!(engine.eval_to_string(warm, options.clone()).unwrap(), "1");
        let (middle, holder) = second_prototype(&engine, "readWeak").unwrap();
        {
            let heap = engine.runtime().heap();
            let function = fast_code(heap, &engine, "readWeak");
            let fast = function.fast.as_ref().unwrap();
            let site = fast
                .caches
                .iter()
                .position(|c| matches!(c.get(), InlineCache::Proto2 { .. }))
                .unwrap();
            let receiver = global_value(heap, engine.default_realm(), "old");
            let bytes = heap.ledger.used_bytes();
            heap.ledger.fail_after(Some(0));
            assert_eq!(
                super::get_field(
                    heap,
                    function,
                    &fast.caches[site],
                    fast.ic_atoms[site],
                    receiver,
                    engine.default_realm()
                ),
                Some(Value::int32(1))
            );
            assert!(heap.ledger.failpoint_armed());
            heap.ledger.fail_after(None);
            assert_eq!(heap.ledger.used_bytes(), bytes);
        }
        engine.eval("old = null;", options.clone()).unwrap();
        engine.collect_garbage();
        let heap = engine.runtime().heap();
        assert!(heap.objects.get_weak(middle).is_none());
        assert!(heap.objects.get_weak(holder).is_none());
        assert_eq!(
            second_prototype(&engine, "readWeak"),
            Some((middle, holder))
        );
        assert_eq!(
            engine
                .eval_to_string(
                    "readWeak(Object.create(Object.create({answer: 2})));",
                    options
                )
                .unwrap(),
            "2"
        );
        assert_ne!(
            second_prototype(&engine, "readWeak"),
            Some((middle, holder))
        );
    }

    #[test]
    fn a_warm_two_link_read_loop_polls_for_stop_requests() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine
            .eval(
                r#"
            var bottom = Object.create(Object.create({answer: 1}));
            function loopRead(o, n) {
                let sum = 0;
                for (let i = 0; i < n; i++) sum += o.answer;
                return sum;
            }
            loopRead(bottom, 100);
        "#,
                EvalOptions::default(),
            )
            .unwrap();
        assert!(second_prototype(&engine, "loopRead").is_some());
        let stop = engine.interrupt_handle();
        let mut polls = 0;
        engine.set_interrupt_handler(Some(Box::new(move || {
            polls += 1;
            if polls == 32 {
                stop.interrupt();
            }
            false
        })));
        assert!(matches!(
            engine.eval("loopRead(bottom, 1000000);", EvalOptions::default()),
            Err(EngineError::Interrupted { .. })
        ));
        engine.clear_interrupt();
        engine.set_interrupt_handler(None);
        assert_eq!(
            engine
                .eval_to_string("loopRead(bottom, 3)", EvalOptions::default())
                .unwrap(),
            "3"
        );
    }

    #[test]
    fn dictionary_globals_follow_compaction_and_live_descriptors() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let opts = EvalOptions::default();
        let script = r#"
            function readCached() { return globalTarget; }
            function setCached(value) { globalTarget = value; }
            function addCached(rhs) { globalTarget += rhs(); }
            function strictSet(rhs) { 'use strict'; globalTarget = rhs(); }
            for (let i = 0; i < 512; i++) globalThis['padding' + i] = i;
            globalThis.globalTarget = 1;
            setCached(2);
            addCached(() => 3);
            strictSet(() => 9);
            readCached();
        "#;
        assert_eq!(engine.eval_to_string(script, opts.clone()).unwrap(), "9");
        for name in ["readCached", "setCached", "strictSet"] {
            assert!(
                cache_has(&engine, name, |ic| matches!(
                    ic,
                    InlineCache::GlobalDict { .. }
                )),
                "{name}"
            );
        }
        assert!(cache_has(&engine, "strictSet", |ic| matches!(
            ic,
            InlineCache::ResolvedRefDict { slot, .. } if slot >= 512
        )));
        let compact = r#"
            strictSet(() => {
                for (let i = 0; i < 512; i++) delete globalThis['padding' + i];
                return 10;
            });
            readCached();
        "#;
        assert_eq!(engine.eval_to_string(compact, opts.clone()).unwrap(), "10");
        assert!(cache_has(&engine, "strictSet", |ic| matches!(
            ic,
            InlineCache::ResolvedRefDict { slot, .. } if slot < 512
        )));
        engine
            .eval("setCached({marker: 'rooted'});", opts.clone())
            .unwrap();
        engine.collect_garbage();
        assert_eq!(
            engine
                .eval_to_string("readCached().marker", opts.clone())
                .unwrap(),
            "rooted"
        );
        let redefine = r#"
            setCached(10);
            let caught = false;
            try {
                strictSet(() => {
                    Object.defineProperty(globalThis, 'globalTarget', { writable: false });
                    return 1;
                });
            } catch (error) { caught = error instanceof TypeError; }
            addCached(() => 1);
            let saved;
            strictSet(() => {
                Object.defineProperty(globalThis, 'globalTarget', {
                    get() { return this === globalThis ? 30 : -1; },
                    set(value) { saved = [this === globalThis, value]; }
                });
                return 12;
            });
            const accessor = readCached();
            delete globalThis.globalTarget;
            Object.setPrototypeOf(globalThis, { globalTarget: 40 });
            [caught, saved, accessor, readCached()].join('|');
        "#;
        assert_eq!(
            engine.eval_to_string(redefine, opts).unwrap(),
            "true|true,12|30|40"
        );
    }

    #[test]
    fn global_name_cache_observes_lexical_initialization_across_scripts() {
        for padding in [0, 160] {
            let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
            let script = format!(
                "for (let i = 0; i < {padding}; i++) globalThis['padding' + i] = i;\
                globalThis.lexicalTarget = 11; function readLexical() {{ return lexicalTarget; }} readLexical();"
            );
            assert_eq!(
                engine
                    .eval_to_string(&script, EvalOptions::default())
                    .unwrap(),
                "11"
            );
            let shadow = r#"
                let tdz = false;
                try { readLexical(); } catch (e) { tdz = e instanceof ReferenceError; }
                let lexicalTarget = 22;
                [tdz, readLexical(), globalThis.lexicalTarget].join('|');
            "#;
            assert_eq!(
                engine
                    .eval_to_string(shadow, EvalOptions::default())
                    .unwrap(),
                "true|22|11"
            );
        }
    }

    #[test]
    fn dictionary_reference_hint_survives_failed_growth() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let realm = engine.default_realm();
        engine.runtime_mut().with_scope(realm, |ctx| {
            let prop_key = ctx.intern_str("dictionary target").unwrap();
            let KeyKind::String(atom) = prop_key.decode() else {
                unreachable!()
            };
            let heap = &mut ctx.runtime.heap;
            let id = heap.realm(realm).global_object;
            let str_id = heap.atoms.dynamic_string(atom).unwrap();
            let props = (0..128)
                .map(|i| PropKey::index(i).unwrap())
                .chain([prop_key])
                .map(|key| ShapeProp {
                    key,
                    flags: PropFlags::DEFAULT_DATA,
                });
            let shape = Shape::build(&heap.ledger, None, 129, props, 0, true).unwrap();
            let shape_id = heap.shapes.insert(&heap.ledger, shape).unwrap();
            let mut values = PropSlots::new();
            values.try_reserve_exact(&heap.ledger, 129).unwrap();
            for i in 0..129 {
                values.push_reserved(Value::int32(i));
            }
            let object = heap.objects.write(id).unwrap();
            object.shape = shape_id;
            object.set_props(values);
            let cell = Cell::new(InlineCache::Empty);
            assert_eq!(
                resolved_ref_slot(heap, &cell, heap.object(id), false, str_id, realm),
                Some(128)
            );
            assert!(matches!(cell.get(), InlineCache::ResolvedRefDict { .. }));
            let before = heap.ledger.used_bytes();
            heap.ledger.fail_after(Some(0));
            let prop = ShapeProp {
                key: PropKey::index(129).unwrap(),
                flags: PropFlags::DEFAULT_DATA,
            };
            let shape = heap.shapes.write(shape_id).unwrap();
            let object = heap.objects.write(id).unwrap();
            assert!(
                shape
                    .dict_insert(
                        &heap.ledger,
                        &mut object.props_mut(),
                        prop,
                        Value::UNDEFINED
                    )
                    .is_err()
            );
            assert!(!heap.ledger.failpoint_armed());
            assert_eq!(heap.ledger.used_bytes(), before);
            heap.ledger.fail_after(Some(0));
            assert_eq!(
                resolved_ref_slot(heap, &cell, heap.object(id), true, str_id, realm),
                Some(128)
            );
            assert!(heap.ledger.failpoint_armed());
            assert_eq!(heap.ledger.used_bytes(), before);
            heap.ledger.fail_after(None);
            assert_eq!(heap.object(id).props()[128], Value::int32(128));
        });
    }

    #[test]
    fn interrupt_stops_warm_dictionary_global_loop() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        engine
            .eval(
                r#"
            for (let i = 0; i < 160; i++) globalThis['padding' + i] = i;
            globalThis.loopTarget = 0;
            function workCached(limit) { for (let i = 0; i < limit; i++) loopTarget++; }
            workCached(100);
        "#,
                EvalOptions::default(),
            )
            .unwrap();
        assert!(cache_has(&engine, "workCached", |ic| matches!(
            ic,
            InlineCache::GlobalDict { .. }
        )));
        let stop = engine.interrupt_handle();
        let mut polls = 0;
        engine.set_interrupt_handler(Some(Box::new(move || {
            polls += 1;
            if polls == 32 {
                stop.interrupt();
            }
            false
        })));
        assert!(matches!(
            engine.eval("workCached(1000000);", EvalOptions::default()),
            Err(EngineError::Interrupted { .. })
        ));
        engine.clear_interrupt();
        engine.set_interrupt_handler(None);
        let count: u32 = engine
            .eval_to_string("loopTarget", EvalOptions::default())
            .unwrap()
            .parse()
            .unwrap();
        assert!((101..1_000_100).contains(&count));
    }

    #[test]
    fn property_caches_follow_layout_changes_across_collection() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let first = "function read(o) { return o.x; } function write(o, v) { o.x = v; }\
                     (() => { const a = { x: 1, y: 2 }; write(a, 3); return read(a); })();";
        assert_eq!(
            engine
                .eval_to_string(first, EvalOptions::default())
                .unwrap(),
            "3"
        );
        engine.collect_garbage();
        let second = "const b = { y: 4, x: 5 }; const before = read(b);\
                      write(b, 6); [before, read(b), b.y].join('|');";
        assert_eq!(
            engine
                .eval_to_string(second, EvalOptions::default())
                .unwrap(),
            "5|6|4"
        );
    }

    #[test]
    fn prototype_and_primitive_caches_invalidate_on_shadow_and_mutation() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let script = r#"
            function callFoo(o) { return o.foo; }
            const p = { foo: 10 };
            const a = Object.create(p);
            const r1 = callFoo(a);
            a.foo = 20;
            const r2 = callFoo(a);
            const b = Object.create(p);
            const r3 = callFoo(b);
            p.foo = 30;
            const r4 = callFoo(b);
            delete p.foo;
            const r5 = String(callFoo(b));
            function strLen(s) { return s.length; }
            function slice1(s) { return s.slice(1); }
            const r6 = strLen("hello") + ":" + slice1("hello");
            String.prototype.slice = function() { return "patched"; };
            const r7 = slice1("hello");
            [r1, r2, r3, r4, r5, r6, r7].join("|");
        "#;
        assert_eq!(
            engine
                .eval_to_string(script, EvalOptions::default())
                .unwrap(),
            "10|20|10|30|undefined|5:ello|patched"
        );
    }
}
