use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::SeqCst};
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
    pub(crate) fn new(ledger: &HeapLedger, len: usize, max: Option<usize>) -> AllocResult<Self> {
        let capacity = max.unwrap_or(len);
        let charge = BackingCharge::new(ledger, SharedBufferBacking::allocation_size(capacity)?)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| AllocError::Allocator)?;
        bytes.resize_with(capacity, || AtomicU8::new(0));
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

/// Numbers every waiter on every buffer in the order the waits began, so an
/// engine can name its waits on all buffers by one number.
static NEXT_WAITER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
struct SharedState {
    /// The waiters still waiting, by location and then in the order they
    /// began. A notify takes the ones it wakes out.
    waiters: BTreeMap<(usize, u64), Waiter>,
}

#[derive(Debug)]
struct Waiter {
    ticket: Arc<Ticket>,
    /// The engine an `Atomics.waitAsync` belongs to, once it holds the wait.
    wakes: Option<Arc<Wakes>>,
}

const WAITING: u8 = 0;
const NOTIFIED: u8 = 1;
const TIMED_OUT: u8 = 2;

/// How one wait stands. It leaves `WAITING` once, under the buffer's lock,
/// as its waiter leaves the list.
#[derive(Debug)]
struct Ticket(AtomicU8);

/// The `Atomics.waitAsync` calls of one engine that notifies woke, in the
/// order they woke, until the engine queues their results.
#[derive(Debug, Default)]
pub(crate) struct Wakes(Mutex<VecDeque<u64>>);

impl Wakes {
    pub(crate) fn first(&self) -> Option<u64> {
        self.0.lock().unwrap().front().copied()
    }

    pub(crate) fn pop_first(&self) {
        self.0.lock().unwrap().pop_front();
    }

    fn push(&self, id: u64) {
        self.0.lock().unwrap().push_back(id);
    }
}

pub(crate) struct AsyncWait {
    backing: Arc<SharedBufferBacking>,
    offset: usize,
    id: u64,
    ticket: Arc<Ticket>,
    /// When the wait times out, in the waiting engine's time. Only that
    /// engine reads it, since engines sharing the buffer may have different
    /// clocks.
    deadline: Option<Duration>,
    _charge: BackingCharge,
}

impl AsyncWait {
    /// The number the engine knows this wait by, unique across buffers.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn deadline(&self) -> Option<Duration> {
        self.deadline
    }

    #[cfg(feature = "internal")]
    pub(crate) fn has_deadline(&self) -> bool {
        self.deadline.is_some()
    }

    /// Tells later notifies to report this wait to `wakes`, and reports it
    /// now if a notify already woke it.
    pub(crate) fn report_to(&self, wakes: &Arc<Wakes>) {
        let mut state = self.backing.state.lock().unwrap();
        match state.waiters.get_mut(&(self.offset, self.id)) {
            Some(waiter) => waiter.wakes = Some(wakes.clone()),
            None if self.ticket.0.load(SeqCst) == NOTIFIED => wakes.push(self.id),
            None => {}
        }
    }

    /// Ends the wait as timed out unless a notify woke it first, and says
    /// whether it timed out, now or before. A notify before the engine sees
    /// its deadline still wakes it, as the timeout's job hasn't run.
    pub(crate) fn time_out(&self) -> bool {
        let mut state = self.backing.state.lock().unwrap();
        if state.waiters.remove(&(self.offset, self.id)).is_some() {
            self.ticket.0.store(TIMED_OUT, SeqCst);
        }
        self.ticket.0.load(SeqCst) == TIMED_OUT
    }
}

impl Drop for AsyncWait {
    fn drop(&mut self) {
        // A settled wait has already left the list.
        if self.ticket.0.load(SeqCst) == WAITING {
            let mut state = self.backing.state.lock().unwrap();
            state.waiters.remove(&(self.offset, self.id));
        }
    }
}

impl SharedState {
    fn push(&mut self, offset: usize) -> (u64, Arc<Ticket>) {
        let id = NEXT_WAITER.fetch_add(1, SeqCst);
        let ticket = Arc::new(Ticket(AtomicU8::new(WAITING)));
        let waiter = Waiter {
            ticket: ticket.clone(),
            wakes: None,
        };
        self.waiters.insert((offset, id), waiter);
        (id, ticket)
    }
}

/// What a waiter costs while it waits: its entry in the buffer's list, its
/// ticket and, for an `Atomics.waitAsync`, its entries in its engine. Each
/// map entry counts twice for the room a tree's nodes keep spare.
const WAITER_BYTES: usize = 2 * size_of::<((usize, u64), Waiter)>()
    + size_of::<Ticket>()
    + 2 * size_of::<usize>()
    + 2 * size_of::<(u64, crate::realm::PendingAsyncWait)>()
    + 2 * size_of::<(Duration, u64)>()
    + 2 * size_of::<u64>();

fn charge_waiter(ledger: &HeapLedger) -> AllocResult<BackingCharge> {
    BackingCharge::new(ledger, WAITER_BYTES)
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

    /// Wakes up to `count` of the waiters at `offset`, the earliest first,
    /// and says how many it woke.
    pub(crate) fn notify(&self, offset: usize, count: usize) -> usize {
        let mut state = self.state.lock().unwrap();
        let mut n = 0;
        while n < count {
            let Some(entry) = state.waiters.range((offset, 0)..=(offset, u64::MAX)).next() else {
                break;
            };
            let key = *entry.0;
            let waiter = state.waiters.remove(&key).unwrap();
            waiter.ticket.0.store(NOTIFIED, SeqCst);
            if let Some(wakes) = waiter.wakes {
                wakes.push(key.1);
            }
            n += 1;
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
        let (id, ticket) = state.push(offset);
        Ok(Ok(AsyncWait {
            backing: self.clone(),
            offset,
            id,
            ticket,
            deadline,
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
        let (id, ticket) = state.push(offset);
        let mut now = start;
        let result = loop {
            if ticket.0.load(SeqCst) == NOTIFIED {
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
        // A notify has already taken out the waiter it woke.
        state.waiters.remove(&(offset, id));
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
