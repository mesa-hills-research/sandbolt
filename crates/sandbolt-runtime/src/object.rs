use std::ops::{BitOr, BitOrAssign, Deref, DerefMut};

use crate::arena::ArenaItem;
#[cfg(feature = "intl-collator")]
use crate::builtins::intl::CollatorData;
#[cfg(feature = "intl-datetime")]
use crate::builtins::intl::DateTimeFormatData;
#[cfg(feature = "intl-displaynames")]
use crate::builtins::intl::DisplayNamesData;
#[cfg(feature = "intl-number")]
use crate::builtins::intl::{
    DurationFormatData, NumberFormatData, PluralRulesData, RelativeTimeFormatData,
};
#[cfg(feature = "_intl")]
use crate::builtins::intl::{ListFormatData, LocaleData};
#[cfg(feature = "intl-segmenter")]
use crate::builtins::intl::{SegmentIteratorData, SegmenterData, SegmentsData};
use crate::builtins::temporal::{
    DurationData, InstantData, PlainDateData, PlainDateTimeData, PlainMonthDayData, PlainTimeData,
    PlainYearMonthData, ZonedDateTimeData,
};
use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedBox};
use crate::value::{AccId, ObjId, ShapeId, Value};

pub use crate::host::{HostBox, HostFunctionData};
pub use crate::payloads::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ObjectFlags(u16);

impl ObjectFlags {
    pub const EXTENSIBLE: Self = Self(1);
    pub const IS_PROTOTYPE: Self = Self(2);
    pub const IS_CONSTRUCTOR: Self = Self(4);
    pub const IS_EXOTIC: Self = Self(8);
    pub const FAST_ARRAY: Self = Self(16);
    pub const IS_HTML_DDA: Self = Self(32);
    pub const IMMUTABLE_PROTO: Self = Self(64);
    pub(crate) const REGEXP_LEGACY: Self = Self(128);
    /// A realm's own error for running out of memory or stack, which the
    /// host reports as that limit wherever it was thrown.
    pub(crate) const EMERGENCY: Self = Self(256);

    /// Whether every flag in `flag` is set.
    pub const fn contains(self, flag: Self) -> bool {
        self.0 & flag.0 == flag.0
    }
    /// Whether any flag in `flags` is set.
    pub const fn intersects(self, flags: Self) -> bool {
        self.0 & flags.0 != 0
    }
    pub fn set(&mut self, flag: Self, on: bool) {
        if on {
            self.0 |= flag.0;
        } else {
            self.0 &= !flag.0;
        }
    }
}

impl BitOr for ObjectFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl BitOrAssign for ObjectFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        *self = *self | rhs;
    }
}

const INLINE_PROPS: usize = 2;
const SLOT_BYTES: usize = size_of::<Value>();

// The ledger's pointer niche leaves room for the tag without growing JsObject.
#[derive(Debug)]
enum SlotStorage {
    Inline {
        len: u8,
        slots: [Value; INLINE_PROPS],
    },
    Heap(Vec<Value>, HeapLedger),
}

#[derive(Debug)]
pub struct PropSlots(SlotStorage);

impl PropSlots {
    pub(crate) const fn new() -> Self {
        Self(SlotStorage::Inline {
            len: 0,
            slots: [Value::EMPTY; INLINE_PROPS],
        })
    }

    pub(crate) const fn one(value: Value) -> Self {
        Self(SlotStorage::Inline {
            len: 1,
            slots: [value, Value::EMPTY],
        })
    }

    pub(crate) const fn two(first: Value, second: Value) -> Self {
        Self(SlotStorage::Inline {
            len: 2,
            slots: [first, second],
        })
    }

    pub fn capacity(&self) -> usize {
        match &self.0 {
            SlotStorage::Inline { .. } => INLINE_PROPS,
            SlotStorage::Heap(data, _) => data.capacity(),
        }
    }

    #[cfg(any(test, feature = "internal"))]
    pub fn heap_capacity(&self) -> usize {
        match &self.0 {
            SlotStorage::Inline { .. } => 0,
            SlotStorage::Heap(data, _) => data.capacity(),
        }
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        match &mut self.0 {
            SlotStorage::Inline { len: old, .. } => *old = len.min(usize::from(*old)) as u8,
            SlotStorage::Heap(data, _) => data.truncate(len),
        }
    }

    pub(crate) fn remove(&mut self, index: usize) -> Value {
        match &mut self.0 {
            SlotStorage::Inline { len, slots } => {
                let live = &mut slots[..usize::from(*len)];
                let value = live[index];
                live.copy_within(index + 1.., index);
                *len -= 1;
                value
            }
            SlotStorage::Heap(data, _) => data.remove(index),
        }
    }

    pub(crate) fn push_reserved(&mut self, value: Value) {
        match &mut self.0 {
            SlotStorage::Inline { len, slots } => {
                slots[usize::from(*len)] = value;
                *len += 1;
            }
            SlotStorage::Heap(data, _) => {
                assert!(data.len() < data.capacity());
                data.push(value);
            }
        }
    }

    #[cfg(test)]
    fn push(&mut self, ledger: &HeapLedger, value: Value) -> AllocResult<()> {
        self.try_reserve(ledger, 1)?;
        self.push_reserved(value);
        Ok(())
    }

    #[inline]
    pub(crate) fn try_reserve(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
    ) -> AllocResult<()> {
        if fits(self.len(), additional, self.capacity()) {
            return Ok(());
        }
        self.grow(ledger, additional, false)
    }

    #[inline]
    pub(crate) fn try_reserve_exact(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
    ) -> AllocResult<()> {
        if fits(self.len(), additional, self.capacity()) {
            return Ok(());
        }
        self.grow(ledger, additional, true)
    }

    fn grow(&mut self, ledger: &HeapLedger, additional: usize, exact: bool) -> AllocResult<()> {
        self.check_account(ledger);
        let grow_to = (!exact).then(|| self.capacity().saturating_mul(2));
        if let Some(next) = grown_buffer(ledger, self, self.capacity(), additional, grow_to)? {
            self.replace_buffer(ledger, next);
        }
        Ok(())
    }

    pub(crate) fn shrink_to(&mut self, ledger: &HeapLedger, capacity: usize) {
        let target = capacity.max(self.len());
        if target >= self.capacity() {
            return;
        }
        if target <= INLINE_PROPS {
            if let SlotStorage::Heap(_, previous) = &self.0 {
                assert!(previous.same_account(ledger));
                let mut slots = [Value::EMPTY; INLINE_PROPS];
                slots[..self.len()].copy_from_slice(self);
                *self = Self(SlotStorage::Inline {
                    len: self.len() as u8,
                    slots,
                });
            }
        } else {
            self.check_account(ledger);
            if let Ok(next) = heap_buffer(ledger, self, target, true) {
                self.replace_buffer(ledger, next);
            }
        }
    }

    /// Slots that hold `values` in a charged heap buffer.
    fn from_buffer(ledger: &HeapLedger, values: Vec<Value>) -> Self {
        debug_assert!(values.capacity() > INLINE_PROPS);
        Self(SlotStorage::Heap(values, ledger.clone()))
    }

    fn check_account(&self, ledger: &HeapLedger) {
        if let SlotStorage::Heap(_, previous) = &self.0 {
            assert!(previous.same_account(ledger), "mismatched heap ledger");
        }
    }

    /// Swaps in a buffer from `heap_buffer`, releasing the old one's charge.
    fn replace_buffer(&mut self, ledger: &HeapLedger, next: Vec<Value>) {
        if let SlotStorage::Heap(data, _) = &mut self.0 {
            let old = data.capacity() * SLOT_BYTES;
            *data = next;
            ledger.release_bytes(old);
        } else {
            self.0 = SlotStorage::Heap(next, ledger.clone());
        }
    }
}

/// Whether `additional` more values fit beside `len` in room for `capacity`.
#[inline]
fn fits(len: usize, additional: usize, capacity: usize) -> bool {
    len.checked_add(additional)
        .is_some_and(|required| required <= capacity)
}

// The growth helpers are always inlined. Out of line, the buffer they make came back through
// memory as three words and was reloaded as wider ones, which can't forward from the stores.

/// Copies `values` into a new buffer of `target` slots, charged to `ledger`. The caller's old
/// buffer stays charged until it releases it, so both count while the copy is made.
#[inline(always)]
fn heap_buffer(
    ledger: &HeapLedger,
    values: &[Value],
    target: usize,
    emergency: bool,
) -> AllocResult<Vec<Value>> {
    let bytes = target
        .checked_mul(SLOT_BYTES)
        .filter(|&bytes| bytes <= isize::MAX as usize)
        .ok_or(AllocError::Limit)?;
    ledger.charge(bytes, emergency)?;
    let mut next = Vec::new();
    if next.try_reserve_exact(target).is_err() {
        ledger.release_bytes(bytes);
        return Err(AllocError::Allocator);
    }
    debug_assert_eq!(next.capacity(), target);
    next.extend_from_slice(values);
    #[cfg(feature = "ctor-counts")]
    crate::ctor_count::note(crate::ctor_count::Event::SlotBacking);
    Ok(next)
}

/// Allocates a larger buffer if `values` and `additional` new entries won't fit in `capacity`
/// slots. Without `grow_to`, allocates exactly enough space. Otherwise aims for at least
/// `grow_to` slots and falls back to the remaining heap space if that exceeds the limit.
#[inline(always)]
fn grown_buffer(
    ledger: &HeapLedger,
    values: &[Value],
    capacity: usize,
    additional: usize,
    grow_to: Option<usize>,
) -> AllocResult<Option<Vec<Value>>> {
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(AllocError::Limit)?;
    if required <= capacity {
        return Ok(None);
    }
    let target = grow_to.map_or(required, |grow_to| required.max(grow_to));
    match heap_buffer(ledger, values, target, false) {
        Err(AllocError::Limit) if target != required => {
            let available =
                (ledger.limit_bytes() - ledger.reserve_bytes()).saturating_sub(ledger.used_bytes());
            let capacity = available.min(isize::MAX as usize) / SLOT_BYTES;
            heap_buffer(ledger, values, capacity.max(required), false)
        }
        result => result,
    }
    .map(Some)
}

impl Deref for PropSlots {
    type Target = [Value];

    #[inline]
    fn deref(&self) -> &[Value] {
        match &self.0 {
            SlotStorage::Inline { len, slots } => &slots[..usize::from(*len)],
            SlotStorage::Heap(data, _) => data,
        }
    }
}

impl DerefMut for PropSlots {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Value] {
        match &mut self.0 {
            SlotStorage::Inline { len, slots } => &mut slots[..usize::from(*len)],
            SlotStorage::Heap(data, _) => data,
        }
    }
}

impl Drop for PropSlots {
    #[inline]
    fn drop(&mut self) {
        if let SlotStorage::Heap(..) = self.0 {
            self.release();
        }
    }
}

impl PropSlots {
    // Every special kind's drop holds a copy of `drop`, so the release stays out of line.
    #[inline(never)]
    fn release(&mut self) {
        if let SlotStorage::Heap(data, ledger) = &mut self.0 {
            let bytes = data.capacity() * SLOT_BYTES;
            drop(std::mem::take(data));
            ledger.release_bytes(bytes);
        }
    }
}

/// The number of property values an ordinary object stores inline before moving them to the
/// heap. It uses the space beside the tag that a special object uses for slots and its payload.
/// That space holds six values on 64-bit targets and five on 32-bit targets.
pub const ORDINARY_INLINE_PROPS: usize = size_of::<Special<NativeFunctionData>>() / SLOT_BYTES;

/// The room an ordinary object's first heap buffer has, the power of two past its inline values,
/// so that later growth doubles through the sizes slots with two inline values reach.
const SPILL_CAPACITY: usize = (ORDINARY_INLINE_PROPS + 1).next_power_of_two();

/// The size of an object, which holding ordinary values in place of a payload must not change.
#[cfg(target_pointer_width = "64")]
pub(crate) const OBJECT_BYTES: usize = 72;
#[cfg(target_pointer_width = "32")]
pub(crate) const OBJECT_BYTES: usize = 64;

const _: () = assert!(size_of::<JsObject>() == OBJECT_BYTES);
const _: () = assert!(size_of::<Option<JsObject>>() == OBJECT_BYTES);
const _: () = assert!(size_of::<ObjectData>() == (1 + ORDINARY_INLINE_PROPS) * SLOT_BYTES);

#[derive(Debug)]
pub struct JsObject {
    pub shape: ShapeId,
    pub flags: ObjectFlags,
    /// How many of an ordinary object's inline slots hold values. It sits in padding beside the
    /// flags, so that every variant of `data` starts its fields at the same aligned offset.
    inline_len: u8,
    /// The own property values, in the order of the shape's properties, and the payload.
    pub data: ObjectData,
}

impl JsObject {
    #[inline(always)]
    pub fn new(shape: ShapeId, props: PropSlots, flags: ObjectFlags, kind: ObjectKind) -> Self {
        let (data, inline_len) = ObjectData::new(props, kind);
        Self {
            shape,
            flags,
            inline_len,
            data,
        }
    }

    /// Creates an ordinary object with `values` stored inline if they fit. Otherwise allocates
    /// a heap buffer of exactly the required size.
    #[cfg(feature = "ctor-templates")]
    #[inline]
    pub(crate) fn ordinary_with(
        ledger: &HeapLedger,
        shape: ShapeId,
        flags: ObjectFlags,
        values: &[Value],
    ) -> AllocResult<Self> {
        let (data, inline_len) = if values.len() <= ORDINARY_INLINE_PROPS {
            ObjectData::inline(values)
        } else {
            let buffer = heap_buffer(ledger, values, values.len(), false)?;
            (
                ObjectData::OrdinarySpilled(PropSlots::from_buffer(ledger, buffer)),
                0,
            )
        };
        Ok(Self {
            shape,
            flags,
            inline_len,
            data,
        })
    }

    /// The own property values, in the order of the shape's properties.
    #[inline]
    pub fn props(&self) -> &[Value] {
        self.data.props_with(self.inline_len)
    }

    #[inline]
    pub fn props_mut(&mut self) -> PropsMut<'_> {
        PropsMut {
            data: &mut self.data,
            len: &mut self.inline_len,
        }
    }

    /// How many values fit before the next one needs a larger buffer.
    #[inline]
    pub fn props_capacity(&self) -> usize {
        self.data
            .slots()
            .map_or(ORDINARY_INLINE_PROPS, PropSlots::capacity)
    }

    /// The values the heap buffer has room for, if the object has one.
    #[cfg(any(test, feature = "internal"))]
    pub fn props_heap_capacity(&self) -> usize {
        self.data.slots().map_or(0, PropSlots::heap_capacity)
    }

    /// Replaces the own property values.
    pub(crate) fn set_props(&mut self, props: PropSlots) {
        if self.data.is_ordinary() {
            (self.data, self.inline_len) = ObjectData::ordinary(props);
        } else if let Some(slots) = self.data.slots_mut() {
            *slots = props;
        }
    }

    /// Changes the object's kind and payload but preserves its property values. Inline values
    /// from an ordinary object move to separate slots. If allocation fails, the object stays
    /// unchanged.
    pub(crate) fn set_kind(&mut self, ledger: &HeapLedger, kind: ObjectKind) -> AllocResult<()> {
        let props = match &mut self.data {
            ObjectData::Ordinary(slots) => {
                let values = &slots[..usize::from(self.inline_len)];
                if values.len() <= INLINE_PROPS {
                    let mut props = PropSlots::new();
                    values.iter().for_each(|&value| props.push_reserved(value));
                    props
                } else {
                    let buffer = heap_buffer(ledger, values, values.len(), false)?;
                    PropSlots::from_buffer(ledger, buffer)
                }
            }
            data => std::mem::replace(data.slots_mut().unwrap(), PropSlots::new()),
        };
        (self.data, self.inline_len) = ObjectData::new(props, kind);
        Ok(())
    }
}

impl ArenaItem for JsObject {
    type Id = ObjId;
}

impl Trace for JsObject {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.shape.trace(tracer);
        // One loop over the values for every kind, then the payload.
        self.props().trace(tracer);
        self.data.trace_payload(tracer);
    }
}

/// A payload with the property values of the object that holds it, in slots with room for two
/// before they move to the heap. It dereferences to the payload.
#[derive(Debug)]
#[repr(C)]
pub struct Special<T> {
    pub props: PropSlots,
    pub payload: T,
}

impl<T> Deref for Special<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.payload
    }
}

impl<T> DerefMut for Special<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.payload
    }
}

enum Backing<'a> {
    Inline(&'a mut u8, &'a mut [Value; ORDINARY_INLINE_PROPS]),
    Slots(&'a mut PropSlots),
}

/// Changes to an object's own property values, wherever the object keeps them.
pub struct PropsMut<'a> {
    data: &'a mut ObjectData,
    len: &'a mut u8,
}

impl PropsMut<'_> {
    pub fn capacity(&self) -> usize {
        self.data
            .slots()
            .map_or(ORDINARY_INLINE_PROPS, PropSlots::capacity)
    }

    pub(crate) fn clear(&mut self) {
        self.truncate(0);
    }

    pub(crate) fn truncate(&mut self, new_len: usize) {
        match self.data.backing(self.len) {
            Backing::Inline(len, _) => *len = new_len.min(usize::from(*len)) as u8,
            Backing::Slots(slots) => slots.truncate(new_len),
        }
    }

    pub(crate) fn remove(&mut self, index: usize) -> Value {
        match self.data.backing(self.len) {
            Backing::Inline(len, slots) => {
                let live = &mut slots[..usize::from(*len)];
                let value = live[index];
                live.copy_within(index + 1.., index);
                *len -= 1;
                value
            }
            Backing::Slots(slots) => slots.remove(index),
        }
    }

    #[inline]
    pub(crate) fn push_reserved(&mut self, value: Value) {
        match self.data.backing(self.len) {
            Backing::Inline(len, slots) => {
                slots[usize::from(*len)] = value;
                *len += 1;
            }
            Backing::Slots(slots) => slots.push_reserved(value),
        }
    }

    pub(crate) fn push(&mut self, ledger: &HeapLedger, value: Value) -> AllocResult<()> {
        self.try_reserve(ledger, 1)?;
        self.push_reserved(value);
        Ok(())
    }

    #[inline]
    pub(crate) fn try_reserve(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
    ) -> AllocResult<()> {
        self.reserve(ledger, additional, false)
    }

    #[inline]
    pub(crate) fn try_reserve_exact(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
    ) -> AllocResult<()> {
        self.reserve(ledger, additional, true)
    }

    #[inline]
    fn reserve(&mut self, ledger: &HeapLedger, additional: usize, exact: bool) -> AllocResult<()> {
        let next = match self.data.backing(self.len) {
            Backing::Inline(len, _)
                if fits(usize::from(*len), additional, ORDINARY_INLINE_PROPS) =>
            {
                return Ok(());
            }
            Backing::Inline(len, slots) => grown_buffer(
                ledger,
                &slots[..usize::from(*len)],
                ORDINARY_INLINE_PROPS,
                additional,
                (!exact).then_some(SPILL_CAPACITY),
            )?,
            Backing::Slots(slots) if exact => return slots.try_reserve_exact(ledger, additional),
            Backing::Slots(slots) => return slots.try_reserve(ledger, additional),
        };
        if let Some(next) = next {
            *self.data = ObjectData::OrdinarySpilled(PropSlots::from_buffer(ledger, next));
            *self.len = 0;
        }
        Ok(())
    }

    /// Shrinks the heap buffer toward `capacity`, moving an ordinary object's values back into
    /// the object once they fit.
    pub(crate) fn shrink_to(&mut self, ledger: &HeapLedger, capacity: usize) {
        if let ObjectData::OrdinarySpilled(slots) = &*self.data
            && capacity.max(slots.len()) <= ORDINARY_INLINE_PROPS
        {
            slots.check_account(ledger);
            // Dropping the slots releases their buffer.
            (*self.data, *self.len) = ObjectData::inline(slots);
            return;
        }
        if let Some(slots) = self.data.slots_mut() {
            slots.shrink_to(ledger, capacity);
        }
    }
}

impl Deref for PropsMut<'_> {
    type Target = [Value];

    #[inline]
    fn deref(&self) -> &[Value] {
        self.data.props_with(*self.len)
    }
}

impl DerefMut for PropsMut<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Value] {
        self.data.props_slice_mut_with(*self.len)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Accessor {
    pub getter: Value,
    pub setter: Value,
}
impl Default for Accessor {
    fn default() -> Self {
        Self {
            getter: Value::UNDEFINED,
            setter: Value::UNDEFINED,
        }
    }
}
impl ArenaItem for Accessor {
    type Id = AccId;
}
impl Trace for Accessor {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.getter.trace(tracer);
        self.setter.trace(tracer);
    }
}

macro_rules! object_data {
    ($( $(#[$attr:meta])* $variant:ident($payload:ty) ),+ $(,)?) => {
        /// The kind of object to create. An object can be ordinary or a special kind with a
        /// payload. It keeps this information in its [`ObjectData`] alongside its property
        /// values.
        #[derive(Debug)]
        pub enum ObjectKind {
            Ordinary,
            $( $(#[$attr])* $variant($payload), )+
        }

        /// An object's own property values together with its kind and payload. Ordinary objects
        /// keep their values in the room the payload takes in other objects.
        #[derive(Debug)]
        pub enum ObjectData {
            /// An ordinary object whose values fit in the object. The object's `inline_len` says
            /// how many of the slots they fill.
            Ordinary([Value; ORDINARY_INLINE_PROPS]),
            /// An ordinary object whose values moved to the heap.
            OrdinarySpilled(PropSlots),
            $( $(#[$attr])* $variant(Special<$payload>), )+
        }

        impl ObjectData {
            // Inlined so that a caller with a known kind writes that variant directly.
            /// The data for an object of `kind` with `props`, and how many inline slots they fill.
            #[inline(always)]
            fn new(props: PropSlots, kind: ObjectKind) -> (Self, u8) {
                match kind {
                    ObjectKind::Ordinary => Self::ordinary(props),
                    $( $(#[$attr])* ObjectKind::$variant(payload) => {
                        (Self::$variant(Special { props, payload }), 0)
                    } )+
                }
            }

            // The arms that find a PropSlots only name it, and the slice comes after the match.
            // Arms that do the same thing compile to one, so the match is a single test of the
            // tag and not a jump table.

            /// The own property values, given how many inline slots an ordinary object fills.
            #[inline]
            fn props_with(&self, len: u8) -> &[Value] {
                let props: &PropSlots = match self {
                    Self::Ordinary(slots) => return &slots[..usize::from(len)],
                    Self::OrdinarySpilled(props) => props,
                    $( $(#[$attr])* Self::$variant(special) => &special.props, )+
                };
                props
            }

            #[inline]
            fn props_slice_mut_with(&mut self, len: u8) -> &mut [Value] {
                let props: &mut PropSlots = match self {
                    Self::Ordinary(slots) => return &mut slots[..usize::from(len)],
                    Self::OrdinarySpilled(props) => props,
                    $( $(#[$attr])* Self::$variant(special) => &mut special.props, )+
                };
                props
            }

            /// The slots of an object that doesn't hold its values in itself.
            #[inline]
            fn slots(&self) -> Option<&PropSlots> {
                let props: &PropSlots = match self {
                    Self::Ordinary(_) => return None,
                    Self::OrdinarySpilled(props) => props,
                    $( $(#[$attr])* Self::$variant(special) => &special.props, )+
                };
                Some(props)
            }

            #[inline]
            fn slots_mut(&mut self) -> Option<&mut PropSlots> {
                let props: &mut PropSlots = match self {
                    Self::Ordinary(_) => return None,
                    Self::OrdinarySpilled(props) => props,
                    $( $(#[$attr])* Self::$variant(special) => &mut special.props, )+
                };
                Some(props)
            }

            #[inline]
            fn backing<'a>(&'a mut self, len: &'a mut u8) -> Backing<'a> {
                let props: &mut PropSlots = match self {
                    Self::Ordinary(slots) => return Backing::Inline(len, slots),
                    Self::OrdinarySpilled(props) => props,
                    $( $(#[$attr])* Self::$variant(special) => &mut special.props, )+
                };
                Backing::Slots(props)
            }

            /// Checks whether dropping the data can run host code through a finalizer or the
            /// destructors of a closure's captures.
            pub(crate) fn runs_host_code(&self) -> bool {
                matches!(self, Self::Embedder(_) | Self::HostFunction(_))
            }
        }

        impl ObjectData {
            /// Traces the payload. The object traces the values.
            fn trace_payload(&self, tracer: &Tracer<'_>) {
                match self {
                    Self::Ordinary(_) | Self::OrdinarySpilled(_) => {}
                    $( $(#[$attr])* Self::$variant(special) => special.payload.trace(tracer), )+
                }
            }
        }
    };
}

impl ObjectData {
    /// Ordinary storage for `props`, in the object when they and any room reserved for more fit.
    #[inline(always)]
    fn ordinary(props: PropSlots) -> (Self, u8) {
        if props.capacity() > ORDINARY_INLINE_PROPS {
            (Self::OrdinarySpilled(props), 0)
        } else {
            Self::inline(&props)
        }
    }

    #[inline(always)]
    fn inline(values: &[Value]) -> (Self, u8) {
        let mut slots = [Value::EMPTY; ORDINARY_INLINE_PROPS];
        slots[..values.len()].copy_from_slice(values);
        (Self::Ordinary(slots), values.len() as u8)
    }

    /// Returns whether the object is ordinary and has no payload.
    #[inline]
    pub fn is_ordinary(&self) -> bool {
        matches!(self, Self::Ordinary(_) | Self::OrdinarySpilled(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_slots_stay_inline_until_the_third_value() {
        assert_eq!(size_of::<PropSlots>(), 32);
        assert_eq!(size_of::<JsObject>(), 72);
        let ledger = HeapLedger::new(1024, 32).unwrap();
        let base = ledger.used_bytes();
        let mut slots = PropSlots::new();
        assert!(slots.is_empty());
        ledger.fail_after(Some(0));
        slots.push(&ledger, Value::EMPTY).unwrap();
        slots.push(&ledger, Value::int32(2)).unwrap();
        assert_eq!(&*slots, &[Value::EMPTY, Value::int32(2)]);
        assert_eq!(ledger.used_bytes(), base);
        assert_eq!(
            slots.push(&ledger, Value::int32(3)),
            Err(AllocError::Failpoint)
        );
        assert_eq!(&*slots, &[Value::EMPTY, Value::int32(2)]);
        assert_eq!(ledger.used_bytes(), base);
        slots.push(&ledger, Value::int32(3)).unwrap();
        slots.push(&ledger, Value::int32(4)).unwrap();
        assert_eq!(ledger.used_bytes(), base + 4 * SLOT_BYTES);
        ledger.fail_after(Some(0));
        assert_eq!(
            slots.push(&ledger, Value::int32(5)),
            Err(AllocError::Failpoint)
        );
        assert_eq!(slots.len(), 4);
        slots.push(&ledger, Value::int32(5)).unwrap();
        assert_eq!(ledger.peak_bytes(), base + (4 + 8) * SLOT_BYTES);
        assert_eq!(ledger.used_bytes(), base + 8 * SLOT_BYTES);
        ledger.fail_after(Some(0));
        slots.shrink_to(&ledger, 0);
        assert!(ledger.failpoint_armed());
        assert_eq!(ledger.used_bytes(), base + 5 * SLOT_BYTES);
        slots.truncate(2);
        slots.shrink_to(&ledger, 2);
        assert_eq!(&*slots, &[Value::EMPTY, Value::int32(2)]);
        assert_eq!(slots.heap_capacity(), 0);
        assert_eq!(ledger.used_bytes(), base);
        assert_eq!(slots.remove(0), Value::EMPTY);
        assert_eq!(&*slots, &[Value::int32(2)]);
        ledger.fail_after(None);
        slots.try_reserve_exact(&ledger, 2).unwrap();
        assert_eq!(ledger.used_bytes(), base + 3 * SLOT_BYTES);
        drop(slots);
        assert_eq!(ledger.used_bytes(), base);
    }

    fn ordinary(props: PropSlots) -> JsObject {
        let shape = ShapeId::from_parts(0, 0);
        JsObject::new(shape, props, ObjectFlags::EXTENSIBLE, ObjectKind::Ordinary)
    }

    fn ints(values: std::ops::Range<i32>) -> Vec<Value> {
        values.map(Value::int32).collect()
    }

    #[test]
    fn ordinary_objects_hold_values_in_place_of_a_payload() {
        let n = ORDINARY_INLINE_PROPS;
        #[cfg(target_pointer_width = "64")]
        assert_eq!(n, 6);
        let ledger = HeapLedger::new(4096, 32).unwrap();
        let base = ledger.used_bytes();
        let mut object = ordinary(PropSlots::new());
        for i in 0..n as i32 {
            object.props_mut().push(&ledger, Value::int32(i)).unwrap();
        }
        assert_eq!(object.props(), ints(0..n as i32));
        assert_eq!(object.props_capacity(), n);
        assert_eq!(object.props_heap_capacity(), 0);
        assert_eq!(ledger.used_bytes(), base);

        // A spill that fails to allocate leaves the values where they were.
        ledger.fail_after(Some(0));
        let next = Value::int32(n as i32);
        assert_eq!(
            object.props_mut().push(&ledger, next),
            Err(AllocError::Failpoint)
        );
        assert!(matches!(object.data, ObjectData::Ordinary(_)));
        assert_eq!(object.props(), ints(0..n as i32));
        assert_eq!(ledger.used_bytes(), base);

        object.props_mut().push(&ledger, next).unwrap();
        assert!(matches!(object.data, ObjectData::OrdinarySpilled(_)));
        assert!(object.data.is_ordinary());
        assert_eq!(object.props(), ints(0..n as i32 + 1));
        assert_eq!(object.props_heap_capacity(), SPILL_CAPACITY);
        assert_eq!(ledger.used_bytes(), base + SPILL_CAPACITY * SLOT_BYTES);

        // Once they fit again, shrinking moves them back and releases the buffer.
        assert_eq!(object.props_mut().remove(0), Value::int32(0));
        object.props_mut().shrink_to(&ledger, 0);
        assert!(matches!(object.data, ObjectData::Ordinary(_)));
        assert_eq!(object.props(), ints(1..n as i32 + 1));
        assert_eq!(ledger.used_bytes(), base);

        object.props_mut().truncate(1);
        assert_eq!(object.props(), ints(1..2));
        object
            .props_mut()
            .try_reserve_exact(&ledger, n + 2)
            .unwrap();
        assert_eq!(object.props_heap_capacity(), n + 3);
        assert_eq!(ledger.used_bytes(), base + (n + 3) * SLOT_BYTES);
        drop(object);
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn ordinary_storage_keeps_the_room_its_slots_reserved() {
        let n = ORDINARY_INLINE_PROPS;
        let ledger = HeapLedger::new(4096, 32).unwrap();
        let base = ledger.used_bytes();
        let mut props = PropSlots::new();
        props.try_reserve_exact(&ledger, n + 3).unwrap();
        let mut object = ordinary(props);
        assert_eq!(object.props_capacity(), n + 3);
        for i in 0..n as i32 + 3 {
            object.props_mut().push_reserved(Value::int32(i));
        }
        assert_eq!(object.props(), ints(0..n as i32 + 3));
        drop(object);

        // Room for fewer than the object holds goes back to the heap.
        let mut props = PropSlots::new();
        props.try_reserve_exact(&ledger, 3).unwrap();
        props.push_reserved(Value::int32(7));
        assert_eq!(ledger.used_bytes(), base + 3 * SLOT_BYTES);
        let mut object = ordinary(props);
        assert!(matches!(object.data, ObjectData::Ordinary(_)));
        assert_eq!(object.props(), ints(7..8));
        assert_eq!(ledger.used_bytes(), base);

        let mut spilled = PropSlots::new();
        spilled.try_reserve_exact(&ledger, n + 1).unwrap();
        object.set_props(spilled);
        assert!(matches!(object.data, ObjectData::OrdinarySpilled(_)));
        assert!(object.props().is_empty());
        object.set_props(PropSlots::two(Value::int32(1), Value::int32(2)));
        assert!(matches!(object.data, ObjectData::Ordinary(_)));
        assert_eq!(object.props(), ints(1..3));
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn a_new_kind_keeps_the_values_and_moves_them_out_of_the_object() {
        let ledger = HeapLedger::new(4096, 32).unwrap();
        let base = ledger.used_bytes();
        let function = || NativeFunctionData {
            function: crate::realm::NativeFnId(0),
            realm: crate::value::RealmId::from_parts(0, 0),
        };
        let mut object = ordinary(PropSlots::new());
        for i in 0..3 {
            object.props_mut().push(&ledger, Value::int32(i)).unwrap();
        }
        ledger.fail_after(Some(0));
        let kind = ObjectKind::NativeFunction(function());
        assert_eq!(object.set_kind(&ledger, kind), Err(AllocError::Failpoint));
        assert!(matches!(object.data, ObjectData::Ordinary(_)));
        assert_eq!(ledger.used_bytes(), base);

        let kind = ObjectKind::NativeFunction(function());
        object.set_kind(&ledger, kind).unwrap();
        assert!(matches!(object.data, ObjectData::NativeFunction(_)));
        assert!(!object.data.is_ordinary());
        assert_eq!(object.props(), ints(0..3));
        assert_eq!(object.props_capacity(), 3);
        assert_eq!(ledger.used_bytes(), base + 3 * SLOT_BYTES);

        // A special object keeps its slots when its payload changes.
        let realm = crate::value::RealmId::from_parts(1, 0);
        let kind = ObjectKind::NativeFunction(NativeFunctionData {
            realm,
            ..function()
        });
        object.set_kind(&ledger, kind).unwrap();
        let ObjectData::NativeFunction(special) = &object.data else {
            panic!("expected a native function");
        };
        assert_eq!(special.realm, realm);
        assert_eq!(object.props(), ints(0..3));
        assert_eq!(ledger.used_bytes(), base + 3 * SLOT_BYTES);

        // Two values fit in the special object's own slots.
        let mut object = ordinary(PropSlots::two(Value::int32(1), Value::int32(2)));
        let kind = ObjectKind::NativeFunction(function());
        object.set_kind(&ledger, kind).unwrap();
        assert_eq!(object.props(), ints(1..3));
        assert_eq!(object.props_heap_capacity(), 0);
        assert_eq!(ledger.used_bytes(), base + 3 * SLOT_BYTES);
    }

    #[test]
    fn values_past_the_live_length_are_not_traced() {
        let mut runtime = crate::Runtime::new(crate::EngineLimits::default()).unwrap();
        let heap = &mut runtime.heap;
        let ordinary_flags = ObjectFlags::EXTENSIBLE;
        let holder = heap
            .insert_object(None, ordinary_flags, ObjectKind::Ordinary)
            .unwrap();
        let kept = heap
            .insert_object(None, ordinary_flags, ObjectKind::Ordinary)
            .unwrap();
        let dropped = heap
            .insert_object(None, ordinary_flags, ObjectKind::Ordinary)
            .unwrap();
        let ledger = heap.ledger.clone();
        let mut props = heap.objects.write(holder).unwrap().props_mut();
        props.push(&ledger, Value::object(kept)).unwrap();
        props.push(&ledger, Value::object(dropped)).unwrap();
        props.truncate(1);
        runtime.vm.stack.push_reserved(Value::object(holder));
        runtime.collect();
        assert!(runtime.heap.objects.get_weak(kept).is_some());
        assert!(runtime.heap.objects.get_weak(dropped).is_none());
        runtime.vm.stack.clear();
    }
}

object_data!(
    NativeFunction(NativeFunctionData),
    RegExp(RegExpData),
    // A host object, whose Rust data the host defined.
    Embedder(HostBox),
    Array(TrackedBox<ArrayData>),
    BytecodeFunction(TrackedBox<BytecodeFunctionData>),
    BoundFunction(TrackedBox<BoundFunctionData>),
    WrappedFunction(TrackedBox<WrappedFunctionData>),
    Arguments(TrackedBox<ArgumentsData>),
    MappedArguments(TrackedBox<MappedArgumentsData>),
    StringObject(TrackedBox<StringObjectData>),
    NumberObject(TrackedBox<NumberObjectData>),
    BooleanObject(TrackedBox<BooleanObjectData>),
    SymbolObject(TrackedBox<SymbolObjectData>),
    BigIntObject(TrackedBox<BigIntObjectData>),
    Error(TrackedBox<ErrorData>),
    CallSite(TrackedBox<ErrorFrame>),
    Date(TrackedBox<DateData>),
    PlainDate(TrackedBox<PlainDateData>),
    PlainTime(TrackedBox<PlainTimeData>),
    PlainDateTime(TrackedBox<PlainDateTimeData>),
    PlainYearMonth(TrackedBox<PlainYearMonthData>),
    PlainMonthDay(TrackedBox<PlainMonthDayData>),
    Duration(TrackedBox<DurationData>),
    Instant(TrackedBox<InstantData>),
    ZonedDateTime(TrackedBox<ZonedDateTimeData>),
    #[cfg(feature = "_intl")]
    Locale(TrackedBox<LocaleData>),
    #[cfg(feature = "_intl")]
    ListFormat(TrackedBox<ListFormatData>),
    #[cfg(feature = "intl-collator")]
    Collator(TrackedBox<CollatorData>),
    #[cfg(feature = "intl-datetime")]
    DateTimeFormat(TrackedBox<DateTimeFormatData>),
    #[cfg(feature = "intl-segmenter")]
    Segmenter(TrackedBox<SegmenterData>),
    #[cfg(feature = "intl-segmenter")]
    Segments(TrackedBox<SegmentsData>),
    #[cfg(feature = "intl-segmenter")]
    SegmentIterator(TrackedBox<SegmentIteratorData>),
    #[cfg(feature = "intl-displaynames")]
    DisplayNames(TrackedBox<DisplayNamesData>),
    #[cfg(feature = "intl-number")]
    NumberFormat(TrackedBox<NumberFormatData>),
    #[cfg(feature = "intl-number")]
    PluralRules(TrackedBox<PluralRulesData>),
    #[cfg(feature = "intl-number")]
    RelativeTimeFormat(TrackedBox<RelativeTimeFormatData>),
    #[cfg(feature = "intl-number")]
    DurationFormat(TrackedBox<DurationFormatData>),
    ArrayBuffer(TrackedBox<ArrayBufferData>),
    SharedArrayBuffer(TrackedBox<SharedArrayBufferData>),
    TypedArray(TrackedBox<TypedArrayData>),
    DataView(TrackedBox<DataViewData>),
    Map(TrackedBox<MapData>),
    Set(TrackedBox<SetData>),
    CollectionIterator(TrackedBox<CollectionIteratorData>),
    WeakMap(TrackedBox<WeakMapData>),
    WeakSet(TrackedBox<WeakSetData>),
    WeakRef(TrackedBox<WeakRefData>),
    FinalizationRegistry(TrackedBox<FinalizationRegistryData>),
    Proxy(TrackedBox<ProxyData>),
    ShadowRealm(TrackedBox<ShadowRealmData>),
    Promise(TrackedBox<PromiseData>),
    Generator(TrackedBox<GeneratorData>),
    AsyncFunction(TrackedBox<AsyncFunctionData>),
    AsyncGenerator(TrackedBox<AsyncGeneratorData>),
    Iterator(TrackedBox<IteratorData>),
    ForInIterator(TrackedBox<ForInIteratorData>),
    StringIterator(TrackedBox<StringIteratorData>),
    RegExpStringIterator(TrackedBox<RegExpStringIteratorData>),
    DisposableStack(TrackedBox<DisposableStackData>),
    AsyncDisposableStack(TrackedBox<AsyncDisposableStackData>),
    ModuleNamespace(TrackedBox<ModuleNamespaceData>),
    ModuleSource(TrackedBox<ModuleSourceData>),
    DomException(TrackedBox<DomExceptionData>),
    Performance(TrackedBox<PerformanceData>),
    Internal(TrackedBox<InternalData>),
    HostFunction(TrackedBox<HostFunctionData>),
);
