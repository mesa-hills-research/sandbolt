use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedDeque, TrackedVec};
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

/// Numbers every wait on every buffer in the order the waits began.
static NEXT_WAITER: AtomicU64 = AtomicU64::new(0);

/// The buffer's waiters in the order they began. One that stopped waiting
/// stays until a notify passes it, or until those that stopped outnumber
/// those still waiting, when the list sheds them all.
#[derive(Debug, Default)]
struct SharedState {
    waiters: Vec<Waiter>,
    /// How many of `waiters` have stopped waiting.
    gone: usize,
}

#[derive(Debug)]
struct Waiter {
    offset: usize,
    ticket: Arc<Ticket>,
}

const WAITING: u8 = 0;
const NOTIFIED: u8 = 1;
const TIMED_OUT: u8 = 2;
const GONE: u8 = 3;

/// How one wait stands. It leaves `WAITING` once, under its buffer's lock.
#[derive(Debug)]
struct Ticket {
    state: AtomicU8,
    /// For an `Atomics.waitAsync` an engine holds, where a notify reports
    /// it: the engine's wakes and the wait's slot in that engine. Read and
    /// changed under the buffer's lock, which is taken before this one.
    reports: Mutex<Option<(Arc<Wakes>, u32)>>,
}

impl Ticket {
    fn state(&self) -> u8 {
        self.state.load(SeqCst)
    }
}

/// The slots of one engine's `Atomics.waitAsync` calls that notifies woke,
/// in the order they woke, until the engine queues their results. The
/// engine keeps room for a slot of every wait it holds, so a notify never
/// allocates. Its lock is taken after a buffer's and a ticket's.
#[derive(Debug, Default)]
pub(crate) struct Wakes(Mutex<TrackedDeque<u32>>);

impl Wakes {
    pub(crate) fn first(&self) -> Option<u32> {
        self.0.lock().unwrap().front().copied()
    }

    pub(crate) fn pop_first(&self) {
        self.0.lock().unwrap().pop_front();
    }

    /// Makes room for a wake from each of `waits` waits.
    pub(crate) fn reserve(&self, ledger: &HeapLedger, waits: usize) -> AllocResult<()> {
        let mut queue = self.0.lock().unwrap();
        let additional = waits.saturating_sub(queue.len());
        queue.try_reserve(ledger, additional)
    }

    fn push(&self, slot: u32) {
        self.0.lock().unwrap().push_reserved(slot);
    }
}

pub(crate) struct AsyncWait {
    backing: Arc<SharedBufferBacking>,
    id: u64,
    ticket: Arc<Ticket>,
    /// When the wait times out, in the waiting engine's time. Only that
    /// engine reads it, since engines sharing the buffer may have different
    /// clocks.
    deadline: Option<Duration>,
    _charge: BackingCharge,
}

impl AsyncWait {
    /// The number of this wait, unique across buffers.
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

    /// Tells later notifies to report this wait to `wakes` as `slot`, and
    /// reports it now if a notify already woke it. `wakes` has room for it.
    pub(crate) fn report_to(&self, wakes: &Arc<Wakes>, slot: u32) {
        let _state = self.backing.state.lock().unwrap();
        match self.ticket.state() {
            WAITING => *self.ticket.reports.lock().unwrap() = Some((wakes.clone(), slot)),
            NOTIFIED => wakes.push(slot),
            _ => {}
        }
    }

    /// Ends the wait as timed out unless a notify woke it first, and says
    /// whether it timed out, now or before. A notify before the engine sees
    /// its deadline still wakes it, as the timeout's job hasn't run.
    pub(crate) fn time_out(&self) -> bool {
        let mut state = self.backing.state.lock().unwrap();
        state.stop(&self.ticket, TIMED_OUT);
        self.ticket.state() == TIMED_OUT
    }
}

impl Drop for AsyncWait {
    fn drop(&mut self) {
        let mut state = self.backing.state.lock().unwrap();
        state.stop(&self.ticket, GONE);
    }
}

impl SharedState {
    fn push(&mut self, offset: usize) -> (u64, Arc<Ticket>) {
        let id = NEXT_WAITER.fetch_add(1, SeqCst);
        let ticket = Arc::new(Ticket {
            state: AtomicU8::new(WAITING),
            reports: Mutex::new(None),
        });
        self.waiters.push(Waiter {
            offset,
            ticket: ticket.clone(),
        });
        (id, ticket)
    }

    /// Ends a wait that is still waiting as `end`, and forgets where it
    /// reports.
    fn stop(&mut self, ticket: &Ticket, end: u8) {
        if ticket.state() == WAITING {
            ticket.state.store(end, SeqCst);
            self.left(1);
        }
        ticket.reports.lock().unwrap().take();
    }

    /// Counts `count` more waiters that stopped waiting, and sheds them all
    /// once they outnumber those still waiting. The list then holds at most
    /// twice as many waiters as are waiting, and its buffer at most four
    /// times as many as it holds.
    fn left(&mut self, count: usize) {
        self.gone += count;
        if self.gone * 2 > self.waiters.len() {
            self.waiters
                .retain(|waiter| waiter.ticket.state() == WAITING);
            self.gone = 0;
            if self.waiters.capacity() > 4 * self.waiters.len() {
                self.waiters.shrink_to(2 * self.waiters.len());
            }
        }
    }
}

/// What a waiter costs while it waits: by the bounds in [`SharedState::left`],
/// eight places in its buffer's list, and two tickets for itself and one that
/// stopped waiting but hasn't been shed.
const WAITER_BYTES: usize =
    8 * size_of::<Waiter>() + 2 * (size_of::<Ticket>() + 2 * size_of::<usize>());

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

    /// How many waiters are waiting, how many the list holds and how many it
    /// has room for.
    #[cfg(test)]
    pub(crate) fn waiter_room(&self) -> (usize, usize, usize) {
        let state = self.state.lock().unwrap();
        let held = state.waiters.len();
        (held - state.gone, held, state.waiters.capacity())
    }

    /// Wakes up to `count` of the waiters at `offset`, the earliest first,
    /// and says how many it woke.
    pub(crate) fn notify(&self, offset: usize, count: usize) -> usize {
        let mut state = self.state.lock().unwrap();
        let mut n = 0;
        for waiter in &state.waiters {
            if n == count {
                break;
            }
            if waiter.offset == offset && waiter.ticket.state() == WAITING {
                waiter.ticket.state.store(NOTIFIED, SeqCst);
                if let Some((wakes, slot)) = waiter.ticket.reports.lock().unwrap().take() {
                    wakes.push(slot);
                }
                n += 1;
            }
        }
        state.left(n);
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
        let (_, ticket) = state.push(offset);
        let mut now = start;
        let result = loop {
            if ticket.state() == NOTIFIED {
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
        state.stop(&ticket, GONE);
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
