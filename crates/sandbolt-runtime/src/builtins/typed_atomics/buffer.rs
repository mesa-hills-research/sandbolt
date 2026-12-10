use super::*;
use crate::ledger::{TrackedBox, TrackedVec};
use crate::object::{ArrayBufferData, SharedArrayBufferData};

const IMMUTABLE: u16 = 13;
const TRANSFER_TO_IMMUTABLE: u16 = 14;
const SLICE_TO_IMMUTABLE: u16 = 15;

// QuickJS limits binary data blocks to INT32_MAX bytes.
const MAX_BUFFER_LEN: usize = i32::MAX as usize;

pub(crate) fn create_array_buffer(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let (ctor, proto) = class(ctx, false)?;
    let key = ctx.intern_str("isView")?;
    install_method(ctx, ctor, key, id(IS_VIEW), "isView", 1)?;
    getters(
        ctx,
        proto,
        BUFFER_START,
        &["byteLength", "maxByteLength", "resizable", "detached"],
    )?;
    methods(
        ctx,
        proto,
        BUFFER_START + 4,
        &[
            ("resize", 1),
            ("slice", 2),
            ("transfer", 0),
            ("transferToFixedLength", 0),
        ],
    )?;
    getters(ctx, proto, BUFFER_START + IMMUTABLE, &["immutable"])?;
    methods(
        ctx,
        proto,
        BUFFER_START + TRANSFER_TO_IMMUTABLE,
        &[("transferToImmutable", 0), ("sliceToImmutable", 2)],
    )
}

pub(crate) fn create_shared_array_buffer(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let (_, proto) = class(ctx, true)?;
    getters(
        ctx,
        proto,
        BUFFER_START + 8,
        &["byteLength", "maxByteLength", "growable"],
    )?;
    methods(ctx, proto, BUFFER_START + 11, &[("grow", 1), ("slice", 2)])
}

/// Makes a buffer constructor and its prototype, with `@@species` and the tag.
fn class<'s>(ctx: &mut ExecCtx<'_, 's>, shared: bool) -> JsResult<(Handle<'s>, Handle<'s>)> {
    let (offset, name, ctor, proto) = if shared {
        (
            SAB,
            "SharedArrayBuffer",
            family::SHARED_ARRAY_BUFFER_CTOR,
            family::SHARED_ARRAY_BUFFER_PROTO,
        )
    } else {
        (
            AB,
            "ArrayBuffer",
            family::ARRAY_BUFFER_CTOR,
            family::ARRAY_BUFFER_PROTO,
        )
    };
    let parent = ctx.realm().object_proto;
    let proto = family::new_prototype(ctx, proto, Some(parent))?;
    let ctor = family::new_constructor(ctx, ctor, id(offset), name, 1, Some(proto))?;
    species(ctx, ctor)?;
    tag(ctx, proto, name)?;
    Ok((ctor, proto))
}

/// The default prototype of a new buffer in the current realm.
fn default_proto(ctx: &mut ExecCtx<'_, '_>, shared: bool) -> JsResult<ObjId> {
    ctx.intrinsic(if shared {
        family::SHARED_ARRAY_BUFFER_PROTO
    } else {
        family::ARRAY_BUFFER_PROTO
    })
}

#[derive(Clone, Copy)]
pub(super) struct Info {
    pub(super) len: usize,
    pub(super) max: Option<usize>,
    pub(super) detached: bool,
    pub(super) shared: bool,
    pub(super) immutable: bool,
}

pub(super) fn info(heap: &Heap, obj: ObjId) -> Option<Info> {
    match &heap.object(obj).data {
        ObjectData::ArrayBuffer(data) => Some(Info {
            len: data.bytes.len(),
            max: data.max_byte_length,
            detached: data.detached,
            shared: false,
            immutable: data.immutable,
        }),
        ObjectData::SharedArrayBuffer(data) => Some(Info {
            len: data.backing.byte_length(),
            max: data.backing.max_byte_length(),
            detached: false,
            shared: true,
            immutable: false,
        }),
        _ => None,
    }
}

pub(super) fn require_mutable(ctx: &mut ExecCtx<'_, '_>, buffer: ObjId) -> JsResult<()> {
    if info(ctx.heap(), buffer).unwrap().immutable {
        return Err(ctx.throw_type_error("ArrayBuffer is immutable"));
    }
    Ok(())
}

pub(super) fn shared(heap: &Heap, obj: ObjId) -> Option<&Arc<SharedBufferBacking>> {
    if let ObjectData::SharedArrayBuffer(data) = &heap.object(obj).data {
        Some(&data.backing)
    } else {
        None
    }
}

pub(super) fn same_storage(heap: &Heap, a: ObjId, b: ObjId) -> bool {
    a == b
        || shared(heap, a)
            .zip(shared(heap, b))
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
}

pub(super) fn read(heap: &Heap, buffer: ObjId, offset: usize, out: &mut [u8]) {
    match &heap.object(buffer).data {
        ObjectData::ArrayBuffer(b) => out.copy_from_slice(&b.bytes[offset..][..out.len()]),
        ObjectData::SharedArrayBuffer(b) => b.backing.read(offset, out),
        _ => unreachable!(),
    }
}

pub(super) fn write(ctx: &mut ExecCtx<'_, '_>, buffer: ObjId, offset: usize, input: &[u8]) {
    match &mut ctx.runtime.heap.objects.write(buffer).unwrap().data {
        ObjectData::ArrayBuffer(b) => {
            debug_assert!(!b.immutable);
            b.bytes[offset..][..input.len()].copy_from_slice(input);
        }
        ObjectData::SharedArrayBuffer(b) => b.backing.write(offset, input),
        _ => unreachable!(),
    }
}

/// Copies `len` bytes a block at a time. When the ranges share storage and
/// the target lies after the source, it starts from the end, so each byte
/// is read before it's overwritten.
pub(super) fn copy(
    ctx: &mut ExecCtx<'_, '_>,
    source: ObjId,
    from: usize,
    target: ObjId,
    to: usize,
    len: usize,
) -> JsResult<()> {
    let backward = same_storage(ctx.heap(), source, target) && to > from;
    let in_place =
        source == target && matches!(ctx.heap().object(source).data, ObjectData::ArrayBuffer(_));
    // A copy within one ArrayBuffer moves bytes in place, in larger steps.
    let size = if in_place { 64 * BLOCK } else { BLOCK };
    let mut block = [0; BLOCK];
    let mut copied = 0;
    while copied < len {
        let n = (len - copied).min(size);
        let i = if backward { len - copied - n } else { copied };
        if in_place {
            let ObjectData::ArrayBuffer(b) =
                &mut ctx.runtime.heap.objects.write(source).unwrap().data
            else {
                unreachable!()
            };
            debug_assert!(!b.immutable);
            b.bytes.copy_within(from + i..from + i + n, to + i);
        } else {
            read(ctx.heap(), source, from + i, &mut block[..n]);
            write(ctx, target, to + i, &block[..n]);
        }
        copied += n;
        tick_bytes(ctx, n)?;
    }
    Ok(())
}

/// The bytes of the ArrayBuffer `obj`.
fn bytes_mut<'a>(ctx: &'a mut ExecCtx<'_, '_>, obj: ObjId) -> &'a mut TrackedVec<u8> {
    let ObjectData::ArrayBuffer(data) = &mut ctx.runtime.heap.objects.write(obj).unwrap().data
    else {
        unreachable!()
    };
    &mut data.bytes
}

/// Grows the bytes of the ArrayBuffer `obj` to `len` with zeros, a block at
/// a time so a stop can end it, and a stop leaves the bytes as they were.
/// Within the capacity the buffer kept, the bytes grow in place. Past it they
/// move to a new allocation, copied a block at a time too.
fn grow_bytes(ctx: &mut ExecCtx<'_, '_>, obj: ObjId, len: usize) -> JsResult<()> {
    static ZEROS: [u8; 64 * BLOCK] = [0; 64 * BLOCK];
    let old = bytes_mut(ctx, obj).len();
    if len > bytes_mut(ctx, obj).capacity() {
        let mut bytes = TrackedVec::new();
        ctx.allocate(|runtime| bytes.try_reserve_exact(&runtime.heap.ledger, len))?;
        while bytes.len() < old {
            let at = bytes.len();
            let n = (old - at).min(ZEROS.len());
            bytes.extend_from_slice_reserved(&bytes_mut(ctx, obj)[at..at + n]);
            tick_bytes(ctx, n)?;
        }
        *bytes_mut(ctx, obj) = bytes;
    }
    loop {
        let bytes = bytes_mut(ctx, obj);
        let n = (len - bytes.len()).min(ZEROS.len());
        if n == 0 {
            return Ok(());
        }
        bytes.extend_from_slice_reserved(&ZEROS[..n]);
        if let Err(stop) = tick_bytes(ctx, n) {
            bytes_mut(ctx, obj).truncate(old);
            return Err(stop);
        }
    }
}

#[cfg(any(test, feature = "internal"))]
pub(super) fn detach(ctx: &mut ExecCtx<'_, '_>, obj: ObjId) -> JsResult<()> {
    let ObjectData::ArrayBuffer(data) = &mut ctx.runtime.heap.objects.write(obj).unwrap().data
    else {
        return Err(ctx.throw_type_error("Expected an ArrayBuffer"));
    };
    data.detached = true;
    data.bytes = TrackedVec::new();
    Ok(())
}

pub(super) fn new_array_buffer<'s>(ctx: &mut ExecCtx<'_, 's>, len: usize) -> JsResult<Handle<'s>> {
    let proto = default_proto(ctx, false)?;
    allocate(ctx, proto, len, None, false)
}

fn allocate<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    proto: ObjId,
    len: usize,
    max: Option<usize>,
    shared: bool,
) -> JsResult<Handle<'s>> {
    check_size(ctx, len.max(max.unwrap_or(0)))?;
    // The buffer is made empty and then cleared a block at a time, so a stop
    // can end a large allocation.
    let buffer = ctx.make_object(Some(proto), ObjectFlags::EXTENSIBLE, |ledger| {
        if shared {
            let backing = SharedArrayBufferData::reserve(ledger, 0, None)?;
            Ok(ObjectKind::SharedArrayBuffer(TrackedBox::new(
                ledger, backing,
            )?))
        } else {
            Ok(ObjectKind::ArrayBuffer(TrackedBox::new(
                ledger,
                ArrayBufferData {
                    max_byte_length: max,
                    ..Default::default()
                },
            )?))
        }
    })?;
    let id = ctx.object_id(buffer)?;
    if shared {
        let mut backing =
            ctx.allocate(|rt| SharedArrayBufferData::reserve(&rt.heap.ledger, len, max))?;
        loop {
            match backing.clear_more(64 * BLOCK) {
                0 => break,
                n => tick_bytes(ctx, n)?,
            }
        }
        let ObjectData::SharedArrayBuffer(data) =
            &mut ctx.runtime.heap.objects.write(id).unwrap().data
        else {
            unreachable!()
        };
        let data: &mut SharedArrayBufferData = data;
        *data = backing;
    } else {
        grow_bytes(ctx, id, len)?;
    }
    Ok(buffer)
}

fn check_size(ctx: &mut ExecCtx<'_, '_>, len: usize) -> JsResult<()> {
    if len > MAX_BUFFER_LEN {
        return Err(ctx.throw_range_error("ArrayBuffer length is too large"));
    }
    Ok(())
}

#[cfg(any(test, feature = "internal"))]
pub(super) fn wrap_shared<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    backing: Arc<SharedBufferBacking>,
) -> JsResult<Handle<'s>> {
    let proto = default_proto(ctx, true)?;
    ctx.make_object(Some(proto), ObjectFlags::EXTENSIBLE, |ledger| {
        let data = SharedArrayBufferData::from_arc(ledger, backing.clone())?;
        Ok(ObjectKind::SharedArrayBuffer(TrackedBox::new(
            ledger, data,
        )?))
    })
}

pub(super) fn construct<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    target: Handle<'s>,
    args: Args<'s>,
    shared: bool,
) -> JsResult<Value> {
    let arg = item(ctx, args, 0)?;
    let len = index_arg(ctx, arg)?;
    let mut max = None;
    if let Some(options) = args.get(1).filter(|&h| ctx.get(h).as_object().is_some()) {
        let limit = named(ctx, options, "maxByteLength")?;
        if limit != Value::UNDEFINED {
            let limit = ctx.root(limit)?;
            max = Some(index_arg(ctx, limit)?);
        }
    }
    if max.is_some_and(|n| len > n) {
        return Err(ctx.throw_range_error("Length exceeds maxByteLength"));
    }
    let proto = proto_from_target(
        ctx,
        target,
        if shared {
            family::SHARED_ARRAY_BUFFER_PROTO
        } else {
            family::ARRAY_BUFFER_PROTO
        },
    )?;
    let proto = ctx.object_id(proto)?;
    let result = allocate(ctx, proto, len, max, shared)?;
    Ok(ctx.get(result))
}

pub(super) fn dispatch<'s>(
    op: u16,
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let obj = ctx.object_id(this)?;
    let shared = matches!(op, 8..=12);
    let state = info(ctx.heap(), obj)
        .filter(|i| i.shared == shared)
        .ok_or_else(|| {
            ctx.throw_type_error(if shared {
                "Expected a SharedArrayBuffer"
            } else {
                "Expected an ArrayBuffer"
            })
        })?;
    match op {
        0 | 8 => Ok(number(state.len)),
        1 | 9 => Ok(number(if state.detached {
            0
        } else {
            state.max.unwrap_or(state.len)
        })),
        2 | 10 => Ok(Value::bool(state.max.is_some())),
        3 => Ok(Value::bool(state.detached)),
        IMMUTABLE => Ok(Value::bool(state.immutable)),
        4 | 11 => {
            let Some(max) = state.max else {
                return Err(ctx.throw_type_error("Buffer has a fixed length"));
            };
            let arg = item(ctx, args, 0)?;
            let len = index_arg(ctx, arg)?;
            if info(ctx.heap(), obj).unwrap().detached {
                return Err(detached(ctx));
            }
            if shared {
                if !self::shared(ctx.heap(), obj).unwrap().grow(len) {
                    return Err(ctx.throw_range_error("Invalid SharedArrayBuffer length"));
                }
            } else {
                if len > max {
                    return Err(ctx.throw_range_error("Length exceeds maxByteLength"));
                }
                resize(ctx, obj, len)?;
            }
            Ok(Value::UNDEFINED)
        }
        5 | 12 | SLICE_TO_IMMUTABLE => slice(ctx, this, obj, state, args, op == SLICE_TO_IMMUTABLE),
        6 | 7 | TRANSFER_TO_IMMUTABLE => {
            let arg = item(ctx, args, 0)?;
            let len = if ctx.get(arg) == Value::UNDEFINED {
                state.len
            } else {
                index_arg(ctx, arg)?
            };
            require_mutable(ctx, obj)?;
            if info(ctx.heap(), obj).unwrap().detached {
                return Err(detached(ctx));
            }
            let max = if op == 6 { state.max } else { None };
            if max.is_some_and(|n| len > n) {
                return Err(ctx.throw_range_error("Length exceeds maxByteLength"));
            }
            let proto = default_proto(ctx, false)?;
            let result = allocate(ctx, proto, 0, max, false)?;
            resize(ctx, obj, len)?;
            let dest = ctx.object_id(result)?;
            let mut bytes = TrackedVec::new();
            let ObjectData::ArrayBuffer(src) =
                &mut ctx.runtime.heap.objects.write(obj).unwrap().data
            else {
                unreachable!()
            };
            std::mem::swap(&mut src.bytes, &mut bytes);
            src.detached = true;
            let ObjectData::ArrayBuffer(dst) =
                &mut ctx.runtime.heap.objects.write(dest).unwrap().data
            else {
                unreachable!()
            };
            dst.bytes = bytes;
            dst.immutable = op == TRANSFER_TO_IMMUTABLE;
            Ok(ctx.get(result))
        }
        _ => unreachable!(),
    }
}

/// Gives an ArrayBuffer `len` bytes. Shrinking keeps the capacity to grow
/// back into, unless the buffer empties.
fn resize(ctx: &mut ExecCtx<'_, '_>, obj: ObjId, len: usize) -> JsResult<()> {
    check_size(ctx, len)?;
    let bytes = bytes_mut(ctx, obj);
    if len > bytes.len() {
        grow_bytes(ctx, obj, len)
    } else {
        if len == 0 {
            *bytes = TrackedVec::new();
        } else {
            bytes.truncate(len);
        }
        Ok(())
    }
}

fn slice<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    source: ObjId,
    state: Info,
    args: Args<'s>,
    immutable: bool,
) -> JsResult<Value> {
    if state.detached {
        return Err(detached(ctx));
    }
    require_mutable(ctx, source)?;
    let start = item(ctx, args, 0)?;
    let start = relative(convert::to_integer_or_infinity(ctx, start)?, state.len);
    let end = item(ctx, args, 1)?;
    let end = if ctx.get(end) == Value::UNDEFINED {
        state.len
    } else {
        relative(convert::to_integer_or_infinity(ctx, end)?, state.len)
    };
    let count = end.saturating_sub(start);
    let ctor = if immutable {
        None
    } else {
        species_constructor(ctx, this)?
    };
    let dest = if let Some(ctor) = ctor {
        let len = ctx.root(number(count))?;
        let args = ctx.args(&[len])?;
        let result = call::construct(ctx, ctor, args, ctor)?;
        ctx.root(result)?
    } else {
        let proto = default_proto(ctx, state.shared)?;
        allocate(ctx, proto, count, None, state.shared)?
    };
    let target = ctx.object_id(dest)?;
    let target_info = info(ctx.heap(), target)
        .filter(|i| i.shared == state.shared && !i.detached && !i.immutable && i.len >= count);
    if target_info.is_none() || same_storage(ctx.heap(), source, target) {
        return Err(ctx.throw_type_error("Invalid buffer returned by species constructor"));
    }
    let src = info(ctx.heap(), source).unwrap();
    if src.detached {
        return Err(detached(ctx));
    }
    if immutable && src.len < end {
        return Err(ctx.throw_range_error("Slice exceeds buffer length"));
    }
    copy(
        ctx,
        source,
        start,
        target,
        0,
        count.min(src.len.saturating_sub(start)),
    )?;
    if immutable {
        let ObjectData::ArrayBuffer(data) =
            &mut ctx.runtime.heap.objects.write(target).unwrap().data
        else {
            unreachable!()
        };
        data.immutable = true;
    }
    Ok(ctx.get(dest))
}

pub(super) fn detached(ctx: &mut ExecCtx<'_, '_>) -> crate::Abrupt {
    ctx.throw_type_error("ArrayBuffer is detached")
}
