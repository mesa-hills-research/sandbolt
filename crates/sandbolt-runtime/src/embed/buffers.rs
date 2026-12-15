//! Arrays, `ArrayBuffer` contents, and typed arrays.

use crate::atom::PropKey;
use crate::builtins::family::{self, Intrinsic};
use crate::ledger::{TrackedBox, TrackedVec};
use crate::object::{ArrayBufferData, ObjectData, ObjectFlags, ObjectKind};
use crate::ops::{call, convert};
use crate::payloads::TypedArrayKind as Kind;
use crate::root::{ExecCtx, Handle};
use crate::value::{Abrupt, JsResult as RawResult, ObjId, Value};

use super::property::{PropertyDescriptor, define_property, get_value};
use super::scope::{range_error, type_error};
use super::value::{FromJs, IntoJs, expected};
use super::{JsResult, Scope};

/// The largest `ArrayBuffer` the engine makes, as for `new ArrayBuffer(n)`.
const MAX_BUFFER_LEN: usize = i32::MAX as usize;

/// How many elements a conversion reads between polls for a stop.
const POLL_EVERY: usize = 4096;

/// The element type of a typed array.
///
/// ```
/// use sandbolt_runtime::embed::{Engine, TypedArrayKind};
///
/// let mut engine = Engine::new().unwrap();
/// let kind = engine.eval_with("new Float32Array(4)", |scope, array| {
///     Ok(scope.typed_array_kind(array))
/// });
/// assert_eq!(kind, Ok(Some(TypedArrayKind::Float32)));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TypedArrayKind {
    /// `Int8Array`.
    Int8,
    /// `Uint8Array`.
    Uint8,
    /// `Uint8ClampedArray`.
    Uint8Clamped,
    /// `Int16Array`.
    Int16,
    /// `Uint16Array`.
    Uint16,
    /// `Int32Array`.
    Int32,
    /// `Uint32Array`.
    Uint32,
    /// `BigInt64Array`.
    BigInt64,
    /// `BigUint64Array`.
    BigUint64,
    /// `Float16Array`.
    Float16,
    /// `Float32Array`.
    Float32,
    /// `Float64Array`.
    Float64,
}

impl TypedArrayKind {
    /// The size of one element in bytes.
    pub fn element_size(self) -> usize {
        self.internal().size()
    }

    fn internal(self) -> Kind {
        match self {
            Self::Int8 => Kind::Int8,
            Self::Uint8 => Kind::Uint8,
            Self::Uint8Clamped => Kind::Uint8Clamped,
            Self::Int16 => Kind::Int16,
            Self::Uint16 => Kind::Uint16,
            Self::Int32 => Kind::Int32,
            Self::Uint32 => Kind::Uint32,
            Self::BigInt64 => Kind::BigInt64,
            Self::BigUint64 => Kind::BigUint64,
            Self::Float16 => Kind::Float16,
            Self::Float32 => Kind::Float32,
            Self::Float64 => Kind::Float64,
        }
    }

    fn from_internal(kind: Kind) -> Self {
        match kind {
            Kind::Int8 => Self::Int8,
            Kind::Uint8 => Self::Uint8,
            Kind::Uint8Clamped => Self::Uint8Clamped,
            Kind::Int16 => Self::Int16,
            Kind::Uint16 => Self::Uint16,
            Kind::Int32 => Self::Int32,
            Kind::Uint32 => Self::Uint32,
            Kind::BigInt64 => Self::BigInt64,
            Kind::BigUint64 => Self::BigUint64,
            Kind::Float16 => Self::Float16,
            Kind::Float32 => Self::Float32,
            Kind::Float64 => Self::Float64,
        }
    }

    /// The constructor this realm made for the kind, not the global a script
    /// may have replaced.
    fn constructor(self) -> Intrinsic {
        match self {
            Self::Int8 => family::INT8_ARRAY_CTOR,
            Self::Uint8 => family::UINT8_ARRAY_CTOR,
            Self::Uint8Clamped => family::UINT8_CLAMPED_ARRAY_CTOR,
            Self::Int16 => family::INT16_ARRAY_CTOR,
            Self::Uint16 => family::UINT16_ARRAY_CTOR,
            Self::Int32 => family::INT32_ARRAY_CTOR,
            Self::Uint32 => family::UINT32_ARRAY_CTOR,
            Self::BigInt64 => family::BIG_INT64_ARRAY_CTOR,
            Self::BigUint64 => family::BIG_UINT64_ARRAY_CTOR,
            Self::Float16 => family::FLOAT16_ARRAY_CTOR,
            Self::Float32 => family::FLOAT32_ARRAY_CTOR,
            Self::Float64 => family::FLOAT64_ARRAY_CTOR,
        }
    }
}

mod sealed {
    pub(super) use crate::embed::sealed::Token;

    pub trait Element: Copy {
        const KIND: super::TypedArrayKind;
        const SIZE: usize;
        fn read(bytes: &[u8], token: Token) -> Self;
        fn write(self, out: &mut [u8], token: Token);
    }
}

use sealed::Token;

/// A Rust numeric type supported by typed arrays. The supported types are
/// `i8`, `u8`, `i16`, `u16`, `i32`, `u32`, `i64`, `u64`, `f32`, and `f64`.
/// `BigInt64Array` stores `i64` elements and `BigUint64Array` stores `u64`
/// elements. This trait is sealed, so you can use it in bounds but can't
/// call its methods:
///
/// ```compile_fail
/// use sandbolt_runtime::embed::TypedArrayElement;
/// fn read<T: TypedArrayElement>(bytes: &[u8]) -> T {
///     T::read(bytes)
/// }
/// ```
pub trait TypedArrayElement: sealed::Element {}

macro_rules! elements {
    ($($t:ty => $kind:ident),*) => {$(
        impl sealed::Element for $t {
            const KIND: TypedArrayKind = TypedArrayKind::$kind;
            const SIZE: usize = size_of::<$t>();
            fn read(bytes: &[u8], _: Token) -> Self {
                <$t>::from_le_bytes(bytes.try_into().expect("one element's bytes"))
            }
            fn write(self, out: &mut [u8], _: Token) {
                out.copy_from_slice(&self.to_le_bytes());
            }
        }
        impl TypedArrayElement for $t {}
    )*};
}

elements!(
    i8 => Int8, u8 => Uint8, i16 => Int16, u16 => Uint16, i32 => Int32, u32 => Uint32,
    i64 => BigInt64, u64 => BigUint64, f32 => Float32, f64 => Float64
);

/// Where a view's bytes are, once its buffer is checked.
enum ViewBytes {
    /// Bytes of an `ArrayBuffer`, an empty range when detached or out of bounds.
    Owned(ObjId, std::ops::Range<usize>),
    /// Bytes of a `SharedArrayBuffer`, which another agent may write.
    Shared(ObjId, std::ops::Range<usize>),
}

impl<'s> Scope<'s> {
    /// Makes an empty array.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let length = engine.scope(|scope| {
    ///     let array = scope.new_array()?;
    ///     scope.set(array, 2, "c")?;
    ///     scope.get::<u32>(array, "length")
    /// });
    /// assert_eq!(length, Ok(3));
    /// ```
    pub fn new_array(&mut self) -> JsResult<Handle<'s>> {
        self.engine(|ctx| ctx.new_array())
    }

    /// Makes an array of the given values.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let global = scope.global()?;
    ///     let pair = scope.new_array_from(&[global, global])?;
    ///     scope.define_global("pair", pair)
    /// }).unwrap();
    /// let same = engine.eval_to_string("pair[0] === globalThis && pair.length");
    /// assert_eq!(same.unwrap(), "2");
    /// ```
    pub fn new_array_from(&mut self, values: &[Handle<'s>]) -> JsResult<Handle<'s>> {
        self.engine(|ctx| {
            let array = ctx.new_array()?;
            for (index, &value) in values.iter().enumerate() {
                define_element(ctx, array, index, value)?;
            }
            Ok(array)
        })
    }

    /// Checks whether `value` is an array. Like `Array.isArray`, this looks
    /// through proxies and throws a TypeError for a revoked proxy.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let found = engine.eval_with("[[], new Proxy([], {}), new Uint8Array(1)]", |scope, list| {
    ///     let mut found = Vec::new();
    ///     for i in 0..3 {
    ///         let item = scope.get(list, i)?;
    ///         found.push(scope.is_array(item)?);
    ///     }
    ///     Ok(found)
    /// });
    /// assert_eq!(found, Ok(vec![true, true, false]));
    /// ```
    pub fn is_array(&mut self, value: Handle<'s>) -> JsResult<bool> {
        self.engine(|ctx| is_array(ctx, value))
    }

    /// Creates an `ArrayBuffer` with a copy of `bytes`. The copy counts
    /// against the heap cap. Like `new ArrayBuffer`, this throws a
    /// RangeError for buffers larger than 2<sup>31</sup> − 1 bytes.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let buffer = scope.new_array_buffer(b"\x01\x02\x03")?;
    ///     scope.define_global("buffer", buffer)
    /// }).unwrap();
    /// let sum = engine.eval_to_string("new Uint8Array(buffer).reduce((a, b) => a + b)");
    /// assert_eq!(sum.unwrap(), "6");
    /// ```
    pub fn new_array_buffer(&mut self, bytes: &[u8]) -> JsResult<Handle<'s>> {
        self.engine(|ctx| {
            make_array_buffer(ctx, bytes.len(), |data| {
                data.extend_from_slice_reserved(bytes)
            })
        })
    }

    /// Borrows the bytes of an `ArrayBuffer`. Detached buffers have no
    /// bytes. JavaScript can't run during the borrow, so the buffer can't
    /// be detached or resized.
    ///
    /// A `SharedArrayBuffer` throws a TypeError because another thread
    /// might write to it. Any other value that isn't an `ArrayBuffer` also
    /// throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "new Uint8Array([104, 105]).buffer";
    /// let copied = engine.eval_with(source, |scope, buffer| {
    ///     Ok(scope.array_buffer_bytes(buffer)?.to_vec())
    /// });
    /// assert_eq!(copied, Ok(b"hi".to_vec()));
    /// ```
    pub fn array_buffer_bytes(&mut self, buffer: Handle<'s>) -> JsResult<&[u8]> {
        let id = self.engine(|ctx| array_buffer(ctx, buffer))?;
        match &self.frame().heap().object(id).data {
            ObjectData::ArrayBuffer(data) => Ok(&data.bytes[..]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Borrows the bytes of an `ArrayBuffer` for writing. Throws a
    /// TypeError for an immutable buffer. End the borrow before calling
    /// into JavaScript:
    ///
    /// ```compile_fail
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let buffer = scope.new_array_buffer(&[0; 4])?;
    ///     let callback = scope.new_raw_function("f", 0, |scope, _| scope.undefined())?;
    ///     let bytes = scope.array_buffer_bytes_mut(buffer)?;
    ///     scope.call(callback, buffer, &[])?;
    ///     bytes[0] = 1;
    ///     Ok(())
    /// }).unwrap();
    /// ```
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let buffer = scope.new_array_buffer(&[0; 4])?;
    ///     scope.array_buffer_bytes_mut(buffer)?.copy_from_slice(&7_u32.to_le_bytes());
    ///     scope.define_global("buffer", buffer)
    /// }).unwrap();
    /// let read = engine.eval_to_string("new DataView(buffer).getUint32(0, true)");
    /// assert_eq!(read.unwrap(), "7");
    /// ```
    pub fn array_buffer_bytes_mut(&mut self, buffer: Handle<'s>) -> JsResult<&mut [u8]> {
        let id = self.engine(|ctx| {
            let id = array_buffer(ctx, buffer)?;
            writable(ctx, id)?;
            Ok(id)
        })?;
        // The gate can't hand back a borrow, so the checked buffer is
        // borrowed after it.
        let heap = &mut self.engine_frame().runtime.heap;
        let object = heap.objects.write(id).expect("live buffer");
        match &mut object.data {
            ObjectData::ArrayBuffer(data) => Ok(&mut data.bytes[..]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Creates a typed array of `kind` over `buffer` as in `new
    /// Uint8Array(buffer, byteOffset, length)`. If you omit the length, the
    /// array covers the rest of the buffer and tracks changes in length for
    /// a resizable buffer.
    ///
    /// `buffer` must be an `ArrayBuffer` or `SharedArrayBuffer`. A proxy
    /// for one of these or any other value throws a TypeError. An offset
    /// that isn't a multiple of the element size or a view extending beyond
    /// the buffer throws a RangeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine, TypedArrayKind};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let tail = engine.scope(|scope| {
    ///     let buffer = scope.new_array_buffer(&[1, 0, 2, 0, 3, 0])?;
    ///     let view = scope.new_typed_array(TypedArrayKind::Uint16, buffer, 2, Some(2))?;
    ///     scope.typed_array_to_vec::<u16>(view)
    /// });
    /// assert_eq!(tail, Ok(vec![2, 3]));
    /// ```
    pub fn new_typed_array(
        &mut self,
        kind: TypedArrayKind,
        buffer: Handle<'s>,
        byte_offset: usize,
        length: Option<usize>,
    ) -> JsResult<Handle<'s>> {
        self.engine(|ctx| new_typed_array(ctx, kind, buffer, byte_offset, length))
    }

    /// Creates a typed array with a copy of `elements` in its own buffer.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let samples = scope.new_typed_array_from(&[0.5_f32, -1.0, 2.0])?;
    ///     scope.define_global("samples", samples)
    /// }).unwrap();
    /// let text = engine.eval_to_string("samples.constructor.name + ' ' + samples.join()");
    /// assert_eq!(text.unwrap(), "Float32Array 0.5,-1,2");
    /// ```
    pub fn new_typed_array_from<T: TypedArrayElement>(
        &mut self,
        elements: &[T],
    ) -> JsResult<Handle<'s>> {
        self.engine(|ctx| {
            // Encoded a block at a time straight into the charged buffer.
            let buffer = make_array_buffer(ctx, size_of_val(elements), |data| {
                let mut block = [0; 256];
                for chunk in elements.chunks(block.len() / T::SIZE) {
                    let encoded = &mut block[..chunk.len() * T::SIZE];
                    for (&element, out) in chunk.iter().zip(encoded.chunks_exact_mut(T::SIZE)) {
                        element.write(out, Token(()));
                    }
                    data.extend_from_slice_reserved(encoded);
                }
            })?;
            new_typed_array(ctx, T::KIND, buffer, 0, None)
        })
    }

    /// The element type of a typed array, or `None` for any other value.
    pub fn typed_array_kind(&self, value: Handle<'s>) -> Option<TypedArrayKind> {
        typed_array_kind(self.frame(), value)
    }

    /// Borrows the bytes of a typed array or `DataView` in the engine's
    /// little-endian element order. A detached buffer or a view left out of
    /// bounds by a resize yields an empty slice.
    ///
    /// A view of a `SharedArrayBuffer` throws a TypeError because another
    /// thread might write to the buffer. Use [`Self::typed_array_to_vec`]
    /// to copy a shared typed array. Any value other than a typed array or
    /// `DataView` also throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "new Uint8Array([9, 8, 7, 6]).subarray(1, 3)";
    /// let bytes = engine.eval_with(source, |scope, view| {
    ///     Ok(scope.view_bytes(view)?.to_vec())
    /// });
    /// assert_eq!(bytes, Ok(vec![8, 7]));
    /// ```
    pub fn view_bytes(&mut self, view: Handle<'s>) -> JsResult<&[u8]> {
        let (buffer, range) = self.engine(|ctx| owned_view(ctx, view))?;
        match &self.frame().heap().object(buffer).data {
            ObjectData::ArrayBuffer(data) => Ok(&data.bytes[range]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Borrows the bytes of a typed array or `DataView` for writing. A view
    /// of an immutable buffer throws a TypeError.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// engine.scope(|scope| {
    ///     let pixels = scope.new_typed_array_from(&[0_u8; 4])?;
    ///     scope.view_bytes_mut(pixels)?.fill(255);
    ///     scope.define_global("pixels", pixels)
    /// }).unwrap();
    /// let text = engine.eval_to_string("pixels.join()");
    /// assert_eq!(text.unwrap(), "255,255,255,255");
    /// ```
    pub fn view_bytes_mut(&mut self, view: Handle<'s>) -> JsResult<&mut [u8]> {
        let (buffer, range) = self.engine(|ctx| {
            let (buffer, range) = owned_view(ctx, view)?;
            writable(ctx, buffer)?;
            Ok((buffer, range))
        })?;
        // The gate can't hand back a borrow, so the checked buffer is
        // borrowed after it.
        let heap = &mut self.engine_frame().runtime.heap;
        let object = heap.objects.write(buffer).expect("live buffer");
        match &mut object.data {
            ObjectData::ArrayBuffer(data) => Ok(&mut data.bytes[range]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Copies the elements of a typed array. `T` must match the element
    /// type or the call throws a TypeError. `u8` accepts both `Uint8Array`
    /// and `Uint8ClampedArray`. For a view of a `SharedArrayBuffer`, the
    /// engine copies all elements in one read while holding the buffer
    /// lock.
    ///
    /// ```
    /// use sandbolt_runtime::embed::{Engine};
    ///
    /// let mut engine = Engine::new().unwrap();
    /// let source = "new BigInt64Array([-1n, 2n ** 40n])";
    /// let read = engine.eval_with(source, |scope, array| {
    ///     scope.typed_array_to_vec::<i64>(array)
    /// });
    /// assert_eq!(read, Ok(vec![-1, 1 << 40]));
    /// ```
    pub fn typed_array_to_vec<T: TypedArrayElement>(
        &mut self,
        array: Handle<'s>,
    ) -> JsResult<Vec<T>> {
        self.engine(|ctx| typed_array_to_vec(ctx, array))
    }
}

/// Whether `value` is an array, as [`Scope::is_array`] tests.
fn is_array<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> RawResult<bool> {
    let Some(mut id) = ctx.get(value).as_object() else {
        return Ok(false);
    };
    loop {
        match &ctx.heap().object(id).data {
            ObjectData::Array(_) => return Ok(true),
            ObjectData::Proxy(proxy) => match proxy.target {
                Some(target) => id = target,
                None => return Err(type_error(ctx, "Proxy is revoked")),
            },
            _ => return Ok(false),
        }
    }
}

/// Makes an `ArrayBuffer` of `len` bytes, which `fill` appends to the
/// reserved buffer. The heap charges the bytes before they're made, and
/// `fill` runs again if a collection retries the allocation.
fn make_array_buffer<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    len: usize,
    fill: impl Fn(&mut TrackedVec<u8>),
) -> RawResult<Handle<'s>> {
    if len > MAX_BUFFER_LEN {
        return Err(range_error(ctx, "ArrayBuffer length is too large"));
    }
    // An intrinsic stays alive with its realm.
    let proto = ctx.intrinsic(family::ARRAY_BUFFER_PROTO)?;
    ctx.make_object(Some(proto), ObjectFlags::EXTENSIBLE, |ledger| {
        let mut bytes = TrackedVec::new();
        bytes.try_reserve_exact(ledger, len)?;
        fill(&mut bytes);
        debug_assert_eq!(bytes.len(), len);
        Ok(ObjectKind::ArrayBuffer(TrackedBox::new(
            ledger,
            ArrayBufferData {
                bytes,
                ..Default::default()
            },
        )?))
    })
}

/// A typed array of `kind` over `buffer`, as [`Scope::new_typed_array`]
/// makes it.
fn new_typed_array<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    kind: TypedArrayKind,
    buffer: Handle<'s>,
    byte_offset: usize,
    length: Option<usize>,
) -> RawResult<Handle<'s>> {
    // The constructor also takes lengths, iterables, and array-likes, so
    // anything else is refused before it can pick another overload.
    let id = ctx.get(buffer).as_object();
    let is_buffer = id.is_some_and(|id| {
        matches!(
            ctx.heap().object(id).data,
            ObjectData::ArrayBuffer(_) | ObjectData::SharedArrayBuffer(_)
        )
    });
    if !is_buffer {
        return Err(expected(ctx, "an ArrayBuffer or SharedArrayBuffer", buffer));
    }
    let constructor = ctx.intrinsic(kind.constructor())?;
    let constructor = ctx.root(Value::object(constructor))?;
    let offset = IntoJs::raw(byte_offset, ctx, Token(()))?;
    let length = IntoJs::raw(length, ctx, Token(()))?;
    let args = ctx.args(&[buffer, offset, length])?;
    let value = call::construct(ctx, constructor, args, constructor)?;
    ctx.root(value)
}

/// The element type of a typed array, or `None` for any other value.
fn typed_array_kind<'s>(ctx: &ExecCtx<'_, 's>, value: Handle<'s>) -> Option<TypedArrayKind> {
    let id = ctx.get(value).as_object()?;
    match &ctx.heap().object(id).data {
        ObjectData::TypedArray(view) => Some(TypedArrayKind::from_internal(view.kind)),
        _ => None,
    }
}

/// A copy of a typed array's elements, as [`Scope::typed_array_to_vec`]
/// makes it.
fn typed_array_to_vec<'s, T: TypedArrayElement>(
    ctx: &mut ExecCtx<'_, 's>,
    array: Handle<'s>,
) -> RawResult<Vec<T>> {
    let kind = typed_array_kind(ctx, array);
    let matches = kind == Some(T::KIND)
        || (kind == Some(TypedArrayKind::Uint8Clamped) && T::KIND == TypedArrayKind::Uint8);
    if !matches {
        let wanted = T::KIND.internal().name();
        let article = if wanted.starts_with("Int") { "an" } else { "a" };
        return Err(type_error(ctx, &format!("expected {article} {wanted}")));
    }
    let (buffer, range, shared) = match view(ctx, array)? {
        ViewBytes::Owned(buffer, range) => (buffer, range, false),
        ViewBytes::Shared(buffer, range) => (buffer, range, true),
    };
    let mut copied = Vec::new();
    let mut shared_bytes = Vec::new();
    let reserved = copied.try_reserve_exact(range.len() / T::SIZE).is_ok()
        && (!shared || shared_bytes.try_reserve_exact(range.len()).is_ok());
    if !reserved {
        return Err(ctx.throw_oom());
    }
    let bytes = match &ctx.heap().object(buffer).data {
        ObjectData::ArrayBuffer(data) => &data.bytes[range],
        ObjectData::SharedArrayBuffer(data) => {
            shared_bytes.resize(range.len(), 0);
            data.backing.read(range.start, &mut shared_bytes);
            &shared_bytes[..]
        }
        _ => unreachable!("a view of a buffer"),
    };
    copied.extend(
        bytes
            .chunks_exact(T::SIZE)
            .map(|bytes| T::read(bytes, Token(()))),
    );
    Ok(copied)
}

/// The `ArrayBuffer` behind `buffer`, or a TypeError.
fn array_buffer<'s>(ctx: &mut ExecCtx<'_, 's>, buffer: Handle<'s>) -> RawResult<ObjId> {
    let id = ctx.get(buffer).as_object();
    match id.map(|id| &ctx.heap().object(id).data) {
        Some(ObjectData::ArrayBuffer(_)) => Ok(id.unwrap()),
        Some(ObjectData::SharedArrayBuffer(_)) => Err(shared_bytes(ctx)),
        _ => Err(type_error(ctx, "expected an ArrayBuffer")),
    }
}

/// Where a typed array's or `DataView`'s bytes are, or a TypeError.
fn view<'s>(ctx: &mut ExecCtx<'_, 's>, view: Handle<'s>) -> RawResult<ViewBytes> {
    let id = ctx.get(view).as_object();
    let heap = ctx.heap();
    // The buffer, the offset, the fixed length in bytes if any, and the
    // element size.
    let (buffer, offset, fixed, size) = match id.map(|id| &heap.object(id).data) {
        Some(ObjectData::TypedArray(view)) => {
            let size = view.kind.size();
            let fixed = view.length.map(|length| length.saturating_mul(size));
            (view.buffer, view.byte_offset, fixed, size)
        }
        Some(ObjectData::DataView(view)) => (view.buffer, view.byte_offset, view.byte_length, 1),
        _ => return Err(type_error(ctx, "expected a typed array or DataView")),
    };
    let (available, shared) = match &heap.object(buffer).data {
        ObjectData::ArrayBuffer(data) if data.detached => (0, false),
        ObjectData::ArrayBuffer(data) => (data.bytes.len(), false),
        ObjectData::SharedArrayBuffer(data) => (data.backing.byte_length(), true),
        _ => unreachable!("a view of a buffer"),
    };
    // A fixed view past the end, after a resize, is out of bounds and
    // covers nothing. A length-tracking one covers whole elements.
    let range = match (fixed, available.checked_sub(offset)) {
        (_, None) => 0..0,
        (Some(bytes), Some(rest)) if bytes > rest => 0..0,
        (Some(bytes), Some(_)) => offset..offset + bytes,
        (None, Some(rest)) => offset..offset + rest / size * size,
    };
    Ok(if shared {
        ViewBytes::Shared(buffer, range)
    } else {
        ViewBytes::Owned(buffer, range)
    })
}

/// The `ArrayBuffer` and range a view's bytes are in, or a TypeError for a
/// view of a `SharedArrayBuffer`, whose bytes can't be borrowed.
fn owned_view<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    view_handle: Handle<'s>,
) -> RawResult<(ObjId, std::ops::Range<usize>)> {
    match view(ctx, view_handle)? {
        ViewBytes::Owned(buffer, range) => Ok((buffer, range)),
        ViewBytes::Shared(..) => Err(shared_bytes(ctx)),
    }
}

/// A TypeError unless `buffer` can be written.
fn writable(ctx: &mut ExecCtx<'_, '_>, buffer: ObjId) -> RawResult<()> {
    match &ctx.heap().object(buffer).data {
        ObjectData::ArrayBuffer(data) if data.immutable => {
            Err(type_error(ctx, "ArrayBuffer is immutable"))
        }
        _ => Ok(()),
    }
}

fn shared_bytes(ctx: &mut ExecCtx<'_, '_>) -> Abrupt {
    type_error(ctx, "a SharedArrayBuffer's bytes can't be borrowed")
}

/// A Rust `Vec` becomes a new array of its converted elements. Each element
/// converts in a scope of its own, so a long `Vec` needs no more roots than
/// a short one. That's why the elements are Rust values rather than
/// handles. [`Scope::new_array_from`] makes an array of handles.
impl<'s, T: for<'a> IntoJs<'a>> IntoJs<'s> for Vec<T> {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        if <T as IntoJs<'s>>::own(Token(())) {
            return scope.engine(|ctx| IntoJs::raw(self, ctx, Token(())));
        }
        let array = scope.new_array()?;
        for (index, element) in self.into_iter().enumerate() {
            if index % POLL_EVERY == POLL_EVERY - 1 {
                scope.check_interrupt()?;
            }
            scope.with_scope([array], |scope, [array]| {
                let element = element.into_js(scope)?;
                scope.engine(|ctx| define_element(ctx, array, index, element))
            })?;
        }
        Ok(array)
    }

    fn own(token: Token) -> bool {
        <T as IntoJs<'s>>::own(token)
    }

    fn raw(self, ctx: &mut ExecCtx<'_, 's>, token: Token) -> RawResult<Handle<'s>> {
        let array = ctx.new_array()?;
        let at = array.index();
        for (index, element) in self.into_iter().enumerate() {
            if index % POLL_EVERY == POLL_EVERY - 1 {
                ctx.check_interrupt()?;
            }
            ctx.with_scope(|ctx| {
                let element = IntoJs::raw(element, ctx, token)?;
                define_element(ctx, Handle::at(at), index, element)
            })?;
        }
        Ok(array)
    }
}

/// Sets `array[index]` to `value` with the same property attributes as an
/// array literal. Throws a RangeError if `index` exceeds the largest array
/// index.
fn define_element<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    array: Handle<'s>,
    index: usize,
    value: Handle<'s>,
) -> RawResult<()> {
    let index = u32::try_from(index)
        .ok()
        .filter(|&index| index < u32::MAX)
        .ok_or_else(|| range_error(ctx, "too many elements for an array"))?;
    let key = PropKey::index(index).expect("an array index");
    let element = PropertyDescriptor::new()
        .with_value(value)
        .with_writable(true)
        .with_enumerable(true)
        .with_configurable(true);
    define_property(ctx, array, key, element)
}

/// Converts an array or a proxy for one to a `Vec` of Rust values. The
/// conversion follows the same steps as `Array.from` on an array-like
/// object without an iterator. It reads `length` once, applies ToLength,
/// and uses Get for each element. Getters and proxy traps run normally. A
/// missing element yields `undefined`.
///
/// The `Vec` counts toward the heap cap while it fills. If a sparse array
/// is too long, the conversion throws an out-of-memory error instead of
/// exhausting host memory.
///
/// Each element converts in its own scope, so the `Vec` cannot hold
/// handles. Use [`Scope::get`] to keep elements as JavaScript values.
impl<'s, T: for<'a> FromJs<'a>> FromJs<'s> for Vec<T> {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        if <T as FromJs<'s>>::own(Token(())) {
            return scope.engine(|ctx| <Self as FromJs<'s>>::raw(ctx, value, Token(())));
        }
        let (length, _charge) = scope.engine(|ctx| reserve_elements::<T>(ctx, value))?;
        let mut elements = Vec::new();
        if elements.try_reserve_exact(length).is_err() {
            return Err(scope.throw_out_of_memory());
        }
        for index in 0..length {
            if index % POLL_EVERY == POLL_EVERY - 1 {
                scope.check_interrupt()?;
            }
            let element = scope.with_scope([value], |scope, [array]| {
                let element = scope.engine(|ctx| element_at(ctx, array, index))?;
                T::from_js(scope, element)
            });
            elements.push(element?);
        }
        Ok(elements)
    }

    fn own(token: Token) -> bool {
        <T as FromJs<'s>>::own(token)
    }

    fn raw(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>, token: Token) -> RawResult<Self> {
        let (length, _charge) = reserve_elements::<T>(ctx, value)?;
        let mut elements = Vec::new();
        if elements.try_reserve_exact(length).is_err() {
            return Err(ctx.throw_oom());
        }
        let at = value.index();
        for index in 0..length {
            if index % POLL_EVERY == POLL_EVERY - 1 {
                ctx.check_interrupt()?;
            }
            let element = ctx.with_scope(|ctx| {
                let element = element_at(ctx, Handle::at(at), index)?;
                <T as FromJs<'_>>::raw(ctx, element, token)
            });
            elements.push(element?);
        }
        Ok(elements)
    }
}

/// Returns the array length and charges the heap for that many elements of
/// `T` until the caller finishes reading them. Throws a TypeError if
/// `value` is not an array.
fn reserve_elements<'s, T>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
) -> RawResult<(usize, crate::ledger::HeapCharge)> {
    if !is_array(ctx, value)? {
        return Err(expected(ctx, "an array", value));
    }
    let length = get_value(ctx, value, "length")?;
    let length = convert::to_length(ctx, length)?;
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    let bytes = length.saturating_mul(size_of::<T>().max(1));
    Ok((length, ctx.charge_bytes(bytes)?))
}

/// Reads `array[index]` with Get.
fn element_at<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    array: Handle<'s>,
    index: usize,
) -> RawResult<Handle<'s>> {
    match u32::try_from(index) {
        Ok(index) => get_value(ctx, array, index),
        Err(_) => get_value(ctx, array, index.to_string()),
    }
}
