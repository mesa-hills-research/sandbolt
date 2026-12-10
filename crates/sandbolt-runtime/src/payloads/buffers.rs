use std::collections::LinkedList;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedVec};
use crate::value::ObjId;

#[derive(Debug, Default)]
pub struct ArrayBufferData {
    pub(crate) bytes: TrackedVec<u8>,
    pub(crate) max_byte_length: Option<usize>,
    pub(crate) detached: bool,
    pub immutable: bool,
}

#[derive(Debug)]
pub struct SharedArrayBufferData {
    pub backing: Arc<SharedBufferBacking>,
    _charge: BackingCharge,
}

#[derive(Debug)]
struct BackingCharge {
    ledger: HeapLedger,
    bytes: usize,
}

impl BackingCharge {
    fn new(ledger: &HeapLedger, bytes: usize) -> AllocResult<Self> {
        ledger.charge_bytes(bytes)?;
        Ok(Self {
            ledger: ledger.clone(),
            bytes,
        })
    }
}

impl Drop for BackingCharge {
    fn drop(&mut self) {
        self.ledger.release_bytes(self.bytes);
    }
}

impl SharedArrayBufferData {
    /// A buffer of `len` bytes that can grow to `max`, with its memory
    /// charged and reserved. It holds no bytes until [`Self::clear_more`]
    /// clears them.
    pub(crate) fn reserve(
        ledger: &HeapLedger,
        len: usize,
        max: Option<usize>,
    ) -> AllocResult<Self> {
        let capacity = max.unwrap_or(len);
        let charge = BackingCharge::new(ledger, SharedBufferBacking::allocation_size(capacity)?)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| AllocError::Allocator)?;
        Ok(Self {
            backing: Arc::new(SharedBufferBacking {
                bytes,
                len: AtomicUsize::new(len),
                max,
                state: Mutex::default(),
                changed: Condvar::new(),
            }),
            _charge: charge,
        })
    }

    /// Clears up to `step` more bytes of a buffer [`Self::reserve`] made,
    /// and gives how many, 0 once it holds them all. No other buffer shares
    /// its bytes before then.
    pub(crate) fn clear_more(&mut self, step: usize) -> usize {
        let backing = Arc::get_mut(&mut self.backing).expect("a buffer being cleared is unshared");
        let capacity = backing.max.unwrap_or(*backing.len.get_mut());
        let n = (capacity - backing.bytes.len()).min(step);
        backing
            .bytes
            .extend(std::iter::repeat_with(|| AtomicU8::new(0)).take(n));
        n
    }

    #[cfg(any(test, feature = "internal"))]
    pub(crate) fn from_arc(
        ledger: &HeapLedger,
        backing: Arc<SharedBufferBacking>,
    ) -> AllocResult<Self> {
        let bytes = SharedBufferBacking::allocation_size(backing.bytes.capacity())?;
        Ok(Self {
            backing,
            _charge: BackingCharge::new(ledger, bytes)?,
        })
    }
}

#[derive(Debug)]
pub struct SharedBufferBacking {
    bytes: Vec<AtomicU8>,
    len: AtomicUsize,
    max: Option<usize>,
    // Word accesses and the waiter list use the same lock. Coercions and
    // interrupt callbacks run outside it.
    state: Mutex<SharedState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct SharedState {
    waiters: LinkedList<Waiter>,
    next_id: u64,
}

#[derive(Debug)]
struct Waiter {
    id: u64,
    offset: usize,
    notified: bool,
    /// When an `Atomics.waitAsync` times out, in the waiting engine's time.
    /// Only that engine reads it, since engines sharing the buffer may have
    /// different clocks.
    async_deadline: Option<Duration>,
}

pub(crate) struct AsyncWait {
    backing: Arc<SharedBufferBacking>,
    id: u64,
    _charge: BackingCharge,
}

impl AsyncWait {
    pub(crate) fn has_deadline(&self) -> bool {
        let state = self.backing.state.lock().unwrap();
        state
            .waiters
            .iter()
            .any(|waiter| waiter.id == self.id && waiter.async_deadline.is_some())
    }

    /// How the wait ended, if it has, with `now` the waiting engine's time
    /// when the wait has a deadline. A notify before the engine sees its
    /// deadline still wakes it, as the timeout's job hasn't run.
    pub(crate) fn status(&self, now: Option<Duration>) -> Option<WaitResult> {
        let state = self.backing.state.lock().unwrap();
        let waiter = state.waiters.iter().find(|w| w.id == self.id).unwrap();
        if waiter.notified {
            Some(WaitResult::Ok)
        } else if waiter
            .async_deadline
            .is_some_and(|end| now.is_some_and(|now| now >= end))
        {
            Some(WaitResult::TimedOut)
        } else {
            None
        }
    }
}

impl Drop for AsyncWait {
    fn drop(&mut self) {
        self.backing.state.lock().unwrap().remove(self.id);
    }
}

impl SharedState {
    fn push(&mut self, offset: usize, async_deadline: Option<Duration>) -> u64 {
        let id = self.next_id;
        self.next_id = id.wrapping_add(1);
        self.waiters.push_back(Waiter {
            id,
            offset,
            notified: false,
            async_deadline,
        });
        id
    }

    fn remove(&mut self, id: u64) {
        let index = self.waiters.iter().position(|w| w.id == id).unwrap();
        let mut tail = self.waiters.split_off(index);
        tail.pop_front();
        self.waiters.append(&mut tail);
    }
}

fn charge_waiter(ledger: &HeapLedger) -> AllocResult<BackingCharge> {
    BackingCharge::new(ledger, size_of::<Waiter>() + 2 * size_of::<usize>())
}

pub(crate) enum WaitResult {
    Ok,
    NotEqual,
    TimedOut,
    Interrupted,
}

impl WaitResult {
    pub(crate) fn text(self) -> Option<&'static str> {
        match self {
            Self::Ok => Some("ok"),
            Self::NotEqual => Some("not-equal"),
            Self::TimedOut => Some("timed-out"),
            Self::Interrupted => None,
        }
    }
}

impl SharedBufferBacking {
    fn allocation_size(capacity: usize) -> AllocResult<usize> {
        capacity
            .checked_add(size_of::<Self>() + 2 * size_of::<usize>())
            .ok_or(AllocError::Limit)
    }

    pub fn byte_length(&self) -> usize {
        self.len.load(SeqCst)
    }

    pub fn max_byte_length(&self) -> Option<usize> {
        self.max
    }

    pub(crate) fn grow(&self, len: usize) -> bool {
        self.max.is_some_and(|max| {
            len <= max
                && self
                    .len
                    .fetch_update(SeqCst, SeqCst, |old| (len >= old).then_some(len))
                    .is_ok()
        })
    }

    fn read_locked(&self, offset: usize, out: &mut [u8]) {
        let bytes = &self.bytes[offset..][..out.len()];
        for (out, byte) in out.iter_mut().zip(bytes) {
            *out = byte.load(SeqCst);
        }
    }

    fn write_locked(&self, offset: usize, input: &[u8]) {
        for (byte, &value) in self.bytes[offset..][..input.len()].iter().zip(input) {
            byte.store(value, SeqCst);
        }
    }

    pub(crate) fn read(&self, offset: usize, out: &mut [u8]) {
        let _state = self.state.lock().unwrap();
        self.read_locked(offset, out);
    }

    pub(crate) fn write(&self, offset: usize, input: &[u8]) {
        let _state = self.state.lock().unwrap();
        self.write_locked(offset, input);
    }

    pub(crate) fn update_word(
        &self,
        offset: usize,
        size: usize,
        op: impl FnOnce(u64) -> Option<u64>,
    ) -> u64 {
        let _state = self.state.lock().unwrap();
        let old = self.word_locked(offset, size);
        if let Some(new) = op(old) {
            self.write_locked(offset, &new.to_le_bytes()[..size]);
        }
        old
    }

    fn word_locked(&self, offset: usize, size: usize) -> u64 {
        let mut bytes = [0; 8];
        self.read_locked(offset, &mut bytes[..size]);
        u64::from_le_bytes(bytes)
    }

    pub(crate) fn notify(&self, offset: usize, count: usize) -> usize {
        let mut state = self.state.lock().unwrap();
        let mut n = 0;
        for waiter in &mut state.waiters {
            if n == count {
                break;
            }
            if waiter.offset == offset && !waiter.notified {
                waiter.notified = true;
                n += 1;
            }
        }
        if n != 0 {
            self.changed.notify_all();
        }
        n
    }

    pub(crate) fn wait_async(
        self: &Arc<Self>,
        ledger: &HeapLedger,
        offset: usize,
        size: usize,
        expected: u64,
        timeout: Option<Duration>,
        deadline: Option<Duration>,
    ) -> AllocResult<Result<AsyncWait, WaitResult>> {
        let mut state = self.state.lock().unwrap();
        if self.word_locked(offset, size) != expected {
            return Ok(Err(WaitResult::NotEqual));
        }
        if timeout == Some(Duration::ZERO) {
            return Ok(Err(WaitResult::TimedOut));
        }
        let charge = charge_waiter(ledger)?;
        let id = state.push(offset, deadline);
        Ok(Ok(AsyncWait {
            backing: self.clone(),
            id,
            _charge: charge,
        }))
    }

    /// Blocks until a notify, the timeout or a stop. `poll` checks for a
    /// stop, giving `None` to end the wait, and otherwise gives the engine's
    /// time when asked for it, as it is whenever there's a timeout. It runs
    /// outside the lock, between real sleeps of at most 10 ms, so a clock
    /// that runs slow or stands still stretches the timeout to match.
    pub(crate) fn wait(
        &self,
        ledger: &HeapLedger,
        offset: usize,
        size: usize,
        expected: u64,
        timeout: Option<Duration>,
        mut poll: impl FnMut(bool) -> Option<Duration>,
    ) -> AllocResult<WaitResult> {
        let timed = timeout.is_some_and(|limit| !limit.is_zero());
        let Some(start) = poll(timed) else {
            return Ok(WaitResult::Interrupted);
        };
        let mut state = self.state.lock().unwrap();
        if self.word_locked(offset, size) != expected {
            return Ok(WaitResult::NotEqual);
        }
        if timeout == Some(Duration::ZERO) {
            return Ok(WaitResult::TimedOut);
        }
        let _charge = charge_waiter(ledger)?;
        let id = state.push(offset, None);
        let mut now = start;
        let result = loop {
            if state.waiters.iter().any(|w| w.id == id && w.notified) {
                break WaitResult::Ok;
            }
            let remaining = timeout.map(|limit| limit.saturating_sub(now.saturating_sub(start)));
            if remaining == Some(Duration::ZERO) {
                break WaitResult::TimedOut;
            }
            let poll_after = Duration::from_millis(10);
            let delay = remaining.map_or(poll_after, |d| d.min(poll_after));
            let (guard, _) = self.changed.wait_timeout(state, delay).unwrap();
            drop(guard);
            let polled = poll(timed);
            state = self.state.lock().unwrap();
            match polled {
                Some(time) => now = time,
                None => break WaitResult::Interrupted,
            }
        };
        state.remove(id);
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    BigInt64,
    BigUint64,
    Float16,
    Float32,
    Float64,
}

impl TypedArrayKind {
    pub(crate) const ALL: [Self; 12] = [
        Self::Int8,
        Self::Uint8,
        Self::Uint8Clamped,
        Self::Int16,
        Self::Uint16,
        Self::Int32,
        Self::Uint32,
        Self::BigInt64,
        Self::BigUint64,
        Self::Float16,
        Self::Float32,
        Self::Float64,
    ];

    pub(crate) fn name(self) -> &'static str {
        [
            "Int8Array",
            "Uint8Array",
            "Uint8ClampedArray",
            "Int16Array",
            "Uint16Array",
            "Int32Array",
            "Uint32Array",
            "BigInt64Array",
            "BigUint64Array",
            "Float16Array",
            "Float32Array",
            "Float64Array",
        ][self as usize]
    }

    pub(crate) const fn size(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::BigInt64 | Self::BigUint64 | Self::Float64 => 8,
        }
    }

    pub(crate) const fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TypedArrayData {
    pub(crate) buffer: ObjId,
    pub(crate) byte_offset: usize,
    pub(crate) length: Option<usize>,
    pub(crate) kind: TypedArrayKind,
}

#[derive(Clone, Copy, Debug)]
pub struct DataViewData {
    pub(crate) buffer: ObjId,
    pub(crate) byte_offset: usize,
    pub(crate) byte_length: Option<usize>,
}

impl Trace for ArrayBufferData {
    fn trace(&self, _: &Tracer<'_>) {}
}
impl Trace for SharedArrayBufferData {
    fn trace(&self, _: &Tracer<'_>) {}
}
impl Trace for DataViewData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.buffer.trace(tracer);
    }
}
impl Trace for TypedArrayData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.buffer.trace(tracer);
    }
}
