//! Arrays, `ArrayBuffer` contents and typed arrays.

use crate::builtins::family::{self, Intrinsic};
use crate::ledger::{TrackedBox, TrackedVec};
use crate::object::{ArrayBufferData, ObjectData, ObjectFlags, ObjectKind};
use crate::ops::convert;
use crate::payloads::TypedArrayKind as Kind;
use crate::root::Handle;
use crate::value::{ObjId, Value};

use super::property::PropertyDescriptor;
use super::value::{FromJs, IntoJs};
use super::{JsError, JsResult, Scope};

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

/// A Rust number type that typed arrays store: `i8`, `u8`, `i16`, `u16`,
/// `i32`, `u32`, `i64`, `u64`, `f32` and `f64`. `i64` and `u64` are the
/// elements of `BigInt64Array` and `BigUint64Array`. The trait is sealed,
/// so a host can name it in bounds but can't call its methods:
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
        self.0.new_array().map_err(JsError)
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
        let array = self.new_array()?;
        for (index, &value) in values.iter().enumerate() {
            let index = array_index(self, index)?;
            self.define_property(array, index, element_descriptor(value))?;
        }
        Ok(array)
    }

    /// Whether `value` is an array, as `Array.isArray` tests, looking through
    /// proxies. A revoked proxy throws a TypeError.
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
        let Some(mut id) = self.0.get(value).as_object() else {
            return Ok(false);
        };
        loop {
            match &self.0.heap().object(id).data {
                ObjectData::Array(_) => return Ok(true),
                ObjectData::Proxy(proxy) => match proxy.target {
                    Some(target) => id = target,
                    None => return Err(self.throw_type_error("Proxy is revoked")),
                },
                _ => return Ok(false),
            }
        }
    }

    /// Makes an `ArrayBuffer` holding a copy of `bytes`. The copy counts
    /// toward the heap cap. A buffer over 2<sup>31</sup> − 1 bytes throws a
    /// RangeError, as `new ArrayBuffer` does.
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
        self.make_array_buffer(bytes.len(), |data| data.extend_from_slice_reserved(bytes))
    }

    /// Makes an `ArrayBuffer` of `len` bytes, which `fill` appends to the
    /// reserved buffer. The heap charges the bytes before they're made, and
    /// `fill` runs again if a collection retries the allocation.
    fn make_array_buffer(
        &mut self,
        len: usize,
        fill: impl Fn(&mut TrackedVec<u8>),
    ) -> JsResult<Handle<'s>> {
        if len > MAX_BUFFER_LEN {
            return Err(self.throw_range_error("ArrayBuffer length is too large"));
        }
        // An intrinsic stays alive with its realm.
        let proto = self
            .0
            .intrinsic(family::ARRAY_BUFFER_PROTO)
            .map_err(JsError)?;
        let buffer = self
            .0
            .make_object(Some(proto), ObjectFlags::EXTENSIBLE, |ledger| {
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
            });
        buffer.map_err(JsError)
    }

    /// Borrows the bytes of an `ArrayBuffer`. A detached buffer has none.
    /// While the borrow lasts, no JavaScript can run, so nothing can detach
    /// or resize the buffer. A `SharedArrayBuffer`, whose bytes another
    /// thread may write, throws a TypeError, and so does any other value.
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
        let id = self.array_buffer(buffer)?;
        match &self.0.heap().object(id).data {
            ObjectData::ArrayBuffer(data) => Ok(&data.bytes[..]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Borrows the bytes of an `ArrayBuffer` to change them. An immutable
    /// buffer throws a TypeError. End the borrow before calling into
    /// JavaScript:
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
        let id = self.array_buffer(buffer)?;
        self.writable(id)?;
        let object = self.0.runtime.heap.objects.write(id).expect("live buffer");
        match &mut object.data {
            ObjectData::ArrayBuffer(data) => Ok(&mut data.bytes[..]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Makes a typed array of `kind` over `buffer`, as
    /// `new Uint8Array(buffer, byteOffset, length)` does. With no length it
    /// covers the rest of the buffer, and follows a resizable buffer's
    /// length. The buffer must be an `ArrayBuffer` or a `SharedArrayBuffer`,
    /// not a proxy of one, or it throws a TypeError. An offset that isn't a
    /// multiple of the element size, or a view past the buffer's end, throws
    /// a RangeError.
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
        // The constructor also takes lengths, iterables and array-likes, so
        // anything else is refused before it can pick another overload.
        let id = self.0.get(buffer).as_object();
        let is_buffer = id.is_some_and(|id| {
            matches!(
                self.0.heap().object(id).data,
                ObjectData::ArrayBuffer(_) | ObjectData::SharedArrayBuffer(_)
            )
        });
        if !is_buffer {
            return Err(self.expected("an ArrayBuffer or SharedArrayBuffer", buffer));
        }
        let constructor = self.0.intrinsic(kind.constructor()).map_err(JsError)?;
        let constructor = self.0.root(Value::object(constructor)).map_err(JsError)?;
        let offset = self.to_js(byte_offset)?;
        let length = self.to_js(length)?;
        self.construct(constructor, &[buffer, offset, length])
    }

    /// Makes a typed array holding a copy of `elements`, with its own buffer.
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
        // Encoded a block at a time straight into the charged buffer.
        let buffer = self.make_array_buffer(size_of_val(elements), |data| {
            let mut block = [0; 256];
            for chunk in elements.chunks(block.len() / T::SIZE) {
                let encoded = &mut block[..chunk.len() * T::SIZE];
                for (&element, out) in chunk.iter().zip(encoded.chunks_exact_mut(T::SIZE)) {
                    element.write(out, Token(()));
                }
                data.extend_from_slice_reserved(encoded);
            }
        })?;
        self.new_typed_array(T::KIND, buffer, 0, None)
    }

    /// The element type of a typed array, or `None` for any other value.
    pub fn typed_array_kind(&self, value: Handle<'s>) -> Option<TypedArrayKind> {
        let id = self.0.get(value).as_object()?;
        match &self.0.heap().object(id).data {
            ObjectData::TypedArray(view) => Some(TypedArrayKind::from_internal(view.kind)),
            _ => None,
        }
    }

    /// Borrows the bytes a typed array or `DataView` covers, in the engine's
    /// little-endian element order. A view whose buffer is detached, or that
    /// a resize left out of bounds, covers none. A view of a
    /// `SharedArrayBuffer` throws a TypeError, since another thread may write
    /// its bytes, as does any other value. Use [`Self::typed_array_to_vec`]
    /// to copy one.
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
        let ViewBytes::Owned(buffer, range) = self.view(view)? else {
            return Err(self.shared_bytes());
        };
        match &self.0.heap().object(buffer).data {
            ObjectData::ArrayBuffer(data) => Ok(&data.bytes[range]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Borrows the bytes a typed array or `DataView` covers, to change them.
    /// A view of an immutable buffer throws a TypeError.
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
        let ViewBytes::Owned(buffer, range) = self.view(view)? else {
            return Err(self.shared_bytes());
        };
        self.writable(buffer)?;
        let object = self
            .0
            .runtime
            .heap
            .objects
            .write(buffer)
            .expect("live buffer");
        match &mut object.data {
            ObjectData::ArrayBuffer(data) => Ok(&mut data.bytes[range]),
            _ => unreachable!("checked ArrayBuffer"),
        }
    }

    /// Copies a typed array's elements. `T` must match its kind, with `u8`
    /// reading `Uint8Array` and `Uint8ClampedArray`, or it throws a
    /// TypeError. A typed array of a `SharedArrayBuffer` is copied in one
    /// read under the buffer's lock.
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
        let kind = self.typed_array_kind(array);
        let matches = kind == Some(T::KIND)
            || (kind == Some(TypedArrayKind::Uint8Clamped) && T::KIND == TypedArrayKind::Uint8);
        if !matches {
            let wanted = T::KIND.internal().name();
            let article = if wanted.starts_with("Int") { "an" } else { "a" };
            return Err(self.throw_type_error(&format!("expected {article} {wanted}")));
        }
        let (buffer, range, shared) = match self.view(array)? {
            ViewBytes::Owned(buffer, range) => (buffer, range, false),
            ViewBytes::Shared(buffer, range) => (buffer, range, true),
        };
        let mut copied = Vec::new();
        let mut shared_bytes = Vec::new();
        let reserved = copied.try_reserve_exact(range.len() / T::SIZE).is_ok()
            && (!shared || shared_bytes.try_reserve_exact(range.len()).is_ok());
        if !reserved {
            return Err(JsError(self.0.throw_oom()));
        }
        let bytes = match &self.0.heap().object(buffer).data {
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
    fn array_buffer(&mut self, buffer: Handle<'s>) -> JsResult<ObjId> {
        let id = self.0.get(buffer).as_object();
        match id.map(|id| &self.0.heap().object(id).data) {
            Some(ObjectData::ArrayBuffer(_)) => Ok(id.unwrap()),
            Some(ObjectData::SharedArrayBuffer(_)) => Err(self.shared_bytes()),
            _ => Err(self.throw_type_error("expected an ArrayBuffer")),
        }
    }

    /// Where a typed array's or `DataView`'s bytes are, or a TypeError.
    fn view(&mut self, view: Handle<'s>) -> JsResult<ViewBytes> {
        let id = self.0.get(view).as_object();
        let heap = self.0.heap();
        // The buffer, the offset, the fixed length in bytes if any, and the
        // element size.
        let (buffer, offset, fixed, size) = match id.map(|id| &heap.object(id).data) {
            Some(ObjectData::TypedArray(view)) => {
                let size = view.kind.size();
                let fixed = view.length.map(|length| length.saturating_mul(size));
                (view.buffer, view.byte_offset, fixed, size)
            }
            Some(ObjectData::DataView(view)) => {
                (view.buffer, view.byte_offset, view.byte_length, 1)
            }
            _ => return Err(self.throw_type_error("expected a typed array or DataView")),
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

    /// A TypeError unless `buffer` can be written.
    fn writable(&mut self, buffer: ObjId) -> JsResult<()> {
        match &self.0.heap().object(buffer).data {
            ObjectData::ArrayBuffer(data) if data.immutable => {
                Err(self.throw_type_error("ArrayBuffer is immutable"))
            }
            _ => Ok(()),
        }
    }

    fn shared_bytes(&mut self) -> JsError {
        self.throw_type_error("a SharedArrayBuffer's bytes can't be borrowed")
    }
}

/// A Rust `Vec` becomes a new array of its converted elements. Each element
/// converts in a scope of its own, so a long `Vec` needs no more roots than
/// a short one. That's why the elements are Rust values rather than
/// handles. [`Scope::new_array_from`] makes an array of handles.
impl<'s, T: for<'a> IntoJs<'a>> IntoJs<'s> for Vec<T> {
    fn into_js(self, scope: &mut Scope<'s>) -> JsResult<Handle<'s>> {
        vec_into_js(self, scope, |element, scope| element.into_js(scope))
    }

    fn own(token: Token) -> bool {
        <T as IntoJs<'s>>::own(token)
    }

    fn raw(self, scope: &mut Scope<'s>, token: Token) -> JsResult<Handle<'s>> {
        vec_into_js(self, scope, |element, scope| {
            IntoJs::raw(element, scope, token)
        })
    }
}

/// A new array of `elements`, each converted with `convert`.
fn vec_into_js<'s, T>(
    elements: Vec<T>,
    scope: &mut Scope<'s>,
    convert: impl for<'a> Fn(T, &mut Scope<'a>) -> JsResult<Handle<'a>>,
) -> JsResult<Handle<'s>> {
    let array = scope.new_array()?;
    for (index, element) in elements.into_iter().enumerate() {
        let index = array_index(scope, index)?;
        if index % POLL_EVERY as u32 == POLL_EVERY as u32 - 1 {
            scope.check_interrupt()?;
        }
        scope.with_scope([array], |scope, [array]| {
            let element = convert(element, scope)?;
            scope.define_property(array, index, element_descriptor(element))
        })?;
    }
    Ok(array)
}

/// `index` as an array index, or a RangeError past the last one.
fn array_index(scope: &mut Scope<'_>, index: usize) -> JsResult<u32> {
    u32::try_from(index)
        .ok()
        .filter(|&index| index < u32::MAX)
        .ok_or_else(|| scope.throw_range_error("too many elements for an array"))
}

/// A writable, enumerable, configurable element, as an array literal makes.
fn element_descriptor(value: Handle<'_>) -> PropertyDescriptor<'_> {
    PropertyDescriptor::new()
        .with_value(value)
        .with_writable(true)
        .with_enumerable(true)
        .with_configurable(true)
}

/// An array, or a proxy of one, reads as a `Vec` of its elements. It reads
/// `length` once, converting it as `Array.from` does for an array-like, and
/// each element with Get, so getters and proxy traps run as they would for
/// `Array.from` with iteration left out. Holes read as `undefined`. The `Vec`
/// counts toward the heap cap while it fills, so a sparse array with a vast
/// length throws the out-of-memory error rather than exhaust the host. Each
/// element converts in a scope of its own, so the elements are Rust values
/// rather than handles. Read elements that stay JavaScript values with
/// [`Scope::get`].
impl<'s, T: for<'a> FromJs<'a>> FromJs<'s> for Vec<T> {
    fn from_js(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<Self> {
        vec_from_js(scope, value, |scope, element| T::from_js(scope, element))
    }

    fn own(token: Token) -> bool {
        <T as FromJs<'s>>::own(token)
    }

    fn raw(scope: &mut Scope<'s>, value: Handle<'s>, token: Token) -> JsResult<Self> {
        vec_from_js(scope, value, |scope, element| {
            <T as FromJs<'_>>::raw(scope, element, token)
        })
    }
}

/// The elements of the array `value`, each read with `convert`.
fn vec_from_js<'s, T>(
    scope: &mut Scope<'s>,
    value: Handle<'s>,
    convert: impl for<'a> Fn(&mut Scope<'a>, Handle<'a>) -> JsResult<T>,
) -> JsResult<Vec<T>> {
    {
        if !scope.is_array(value)? {
            return Err(scope.expected("an array", value));
        }
        let length = scope.get(value, "length")?;
        let length = convert::to_length(&mut scope.0, length).map_err(JsError)?;
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        let bytes = length.saturating_mul(size_of::<T>().max(1));
        let _charge = scope.charge_bytes(bytes)?;
        let mut elements = Vec::new();
        if elements.try_reserve_exact(length).is_err() {
            return Err(JsError(scope.0.throw_oom()));
        }
        for index in 0..length {
            if index % POLL_EVERY == POLL_EVERY - 1 {
                scope.check_interrupt()?;
            }
            let element = scope.with_scope([value], |scope, [array]| {
                let element = match u32::try_from(index) {
                    Ok(index) => scope.get(array, index)?,
                    Err(_) => scope.get(array, index.to_string())?,
                };
                convert(scope, element)
            });
            elements.push(element?);
        }
        Ok(elements)
    }
}
