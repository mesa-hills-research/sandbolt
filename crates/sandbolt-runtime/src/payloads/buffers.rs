use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::gc::{Trace, Tracer};
use crate::ledger::{AllocError, AllocResult, HeapCharge, HeapLedger, TrackedDeque, TrackedVec};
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
                state: Mutex::new(SharedState::new(ledger)),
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

// The waiter bookkeeping, here for each buffer and in each engine for its
// own waits (`realm::AsyncWaits`), holds these at all times.
//
// 1. Starting a wait, waking one, timing one out and cancelling one each
//    take constant time, amortized, and an engine's deadline heap O(log n).
// 2. An engine's pass over its ready waits takes time in proportion to the
//    waits it delivers.
// 3. Every byte of capacity is charged to a heap before it's allocated, and
//    its charge goes when it's freed. While new storage replaces old, both
//    are charged.
// 4. A notify never allocates.
// 5. Storage doubles when it's full and halves only once a quarter of it or
//    less is used. The location table, which probes, grows past half full
//    and halves below an eighth. So no run of alternating operations makes
//    any of it resize again and again.
// 6. A failure or a stop partway leaves every structure consistent.
//
// A buffer keeps its waiters in slots, linked into a queue for each
// location with the oldest first, with a table from location to queue and a
// free list that has room for every slot. Only starting a wait grows,
// shrinks or renumbers them, in the waiting engine's scope, charging that
// engine's heap for exactly what it allocates. A notify, a timeout or a
// cancellation only unlinks a waiter, and once no one waits everything is
// freed. An engine keeps its waits in slots, its deadlines in a heap and
// its woken slots in a queue, all in tracked buffers that it grows before a
// wait starts.

/// Numbers every wait on every buffer in the order the waits began.
static NEXT_WAITER: AtomicU64 = AtomicU64::new(0);

/// No slot, at either end of a queue.
const NONE: u32 = u32::MAX;

#[derive(Debug)]
struct SharedState {
    /// Each waiter at its slot.
    slots: Charged<Option<Waiter>>,
    /// The slots no waiter holds, with room for every slot.
    free: Charged<u32>,
    queues: Queues,
    waiting: usize,
    /// The waiters notifies have looked at, and how often the storage was
    /// replaced, for tests that count the work.
    #[cfg(test)]
    looked_at: usize,
    #[cfg(test)]
    resized: usize,
}

#[derive(Debug)]
struct Waiter {
    ticket: Arc<Ticket>,
    offset: usize,
    /// The slots before and after it in its location's queue.
    before: u32,
    after: u32,
}

const WAITING: u8 = 0;
const NOTIFIED: u8 = 1;
const TIMED_OUT: u8 = 2;
const GONE: u8 = 3;

/// How one wait stands. It leaves `WAITING` once, under its buffer's lock.
#[derive(Debug)]
struct Ticket {
    state: AtomicU8,
    /// The waiter's slot while it waits, changed under the buffer's lock.
    slot: AtomicU32,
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
    /// Takes the wait out of its queue. A lock a panic poisoned leaves the
    /// waiters suspect, and the wait stays where it is.
    fn drop(&mut self) {
        if let Ok(mut state) = self.backing.state.lock() {
            state.stop(&self.ticket, GONE);
        }
    }
}

impl SharedState {
    /// The waiter state of a new buffer, whose table of locations draws its
    /// seed from `ledger`.
    fn new(ledger: &HeapLedger) -> Self {
        Self {
            slots: Charged::default(),
            free: Charged::default(),
            queues: Queues::new(ledger),
            waiting: 0,
            #[cfg(test)]
            looked_at: 0,
            #[cfg(test)]
            resized: 0,
        }
    }

    /// Starts a wait at `offset`. All that can fail comes first, so a
    /// failure leaves the waiters as they were.
    fn push(&mut self, ledger: &HeapLedger, offset: usize) -> AllocResult<(u64, Arc<Ticket>)> {
        self.make_room(ledger, offset)?;
        let id = NEXT_WAITER.fetch_add(1, SeqCst);
        let slot = self.free.pop().unwrap_or_else(|| {
            debug_assert!(self.slots.len() < self.slots.capacity());
            self.slots.push(None);
            (self.slots.len() - 1) as u32
        });
        let ticket = Arc::new(Ticket {
            state: AtomicU8::new(WAITING),
            slot: AtomicU32::new(slot),
            reports: Mutex::new(None),
        });
        let before = match self.queues.get_mut(offset) {
            Some(queue) => std::mem::replace(&mut queue.last, slot),
            None => {
                self.queues.insert(Queue {
                    offset,
                    first: slot,
                    last: slot,
                });
                NONE
            }
        };
        if before != NONE {
            self.waiter_mut(before).after = slot;
        }
        self.slots[slot as usize] = Some(Waiter {
            ticket: ticket.clone(),
            offset,
            before,
            after: NONE,
        });
        self.waiting += 1;
        Ok((id, ticket))
    }

    /// Shrinks what has room for four times what it holds, and grows what
    /// a new waiter at `offset` would find full.
    fn make_room(&mut self, ledger: &HeapLedger, offset: usize) -> AllocResult<()> {
        if self.waiting * 4 < self.slots.len() {
            self.renumber(ledger)?;
        }
        if self.queues.len * 8 < self.queues.table.len() && self.queues.table.len() > 4 {
            let size = (self.queues.len * 4).next_power_of_two().max(4);
            self.queues.resize(size, ledger)?;
            self.count_resize();
        }
        if self.free.is_empty() && self.slots.len() == self.slots.capacity() {
            let capacity = (self.slots.capacity() * 2).max(4);
            // The free list grows first, so it has room for every slot
            // whichever of the two fails.
            self.free.reallocate(capacity, ledger)?;
            self.slots.reallocate(capacity, ledger)?;
            self.count_resize();
        }
        if self.queues.find(offset).is_none() && (self.queues.len + 1) * 2 > self.queues.table.len()
        {
            let size = (self.queues.table.len() * 2).max(4);
            self.queues.resize(size, ledger)?;
            self.count_resize();
        }
        Ok(())
    }

    fn count_resize(&mut self) {
        #[cfg(test)]
        {
            self.resized += 1;
        }
    }

    /// Moves the waiters to the first slots, in new storage with room for
    /// twice as many, and frees the old. The new storage is charged and
    /// allocated before anything moves.
    fn renumber(&mut self, ledger: &HeapLedger) -> AllocResult<()> {
        let capacity = (self.waiting * 2).max(4);
        let mut slots = Charged::default();
        slots.reallocate(capacity, ledger)?;
        let mut free = Charged::default();
        free.reallocate(capacity, ledger)?;
        // Each ticket learns its new slot first, so the links and queues
        // can be read in the new numbering while the old slots hold everyone.
        for (next, waiter) in self.slots.iter().flatten().enumerate() {
            waiter.ticket.slot.store(next as u32, SeqCst);
        }
        let renumbered = |old: &[Option<Waiter>], slot: u32| match slot {
            NONE => NONE,
            slot => old[slot as usize]
                .as_ref()
                .unwrap()
                .ticket
                .slot
                .load(SeqCst),
        };
        let old = &self.slots;
        self.queues.renumber(|slot| renumbered(old, slot));
        for i in 0..self.slots.len() {
            let Some(waiter) = &self.slots[i] else {
                continue;
            };
            let before = renumbered(&self.slots, waiter.before);
            let after = renumbered(&self.slots, waiter.after);
            let waiter = self.waiter_mut(i as u32);
            waiter.before = before;
            waiter.after = after;
        }
        let mut old = std::mem::replace(&mut self.slots, slots);
        for waiter in old.drain(..).flatten() {
            self.slots.push(Some(waiter));
        }
        // The old storage goes, and then its charge.
        drop(old);
        self.free = free;
        self.count_resize();
        Ok(())
    }

    fn waiter_mut(&mut self, slot: u32) -> &mut Waiter {
        self.slots[slot as usize].as_mut().unwrap()
    }

    /// Ends a wait that is still waiting as `end`, and forgets where it
    /// reports.
    fn stop(&mut self, ticket: &Ticket, end: u8) {
        if ticket.state() == WAITING {
            ticket.state.store(end, SeqCst);
            self.unlink(ticket.slot.load(SeqCst));
        }
        if let Ok(mut reports) = ticket.reports.lock() {
            reports.take();
        }
    }

    /// Takes the waiter at `slot` out of its queue and frees the slot,
    /// without allocating. Once no one waits, it frees all the storage.
    fn unlink(&mut self, slot: u32) -> Waiter {
        let waiter = self.slots[slot as usize].take().unwrap();
        let (before, after) = (waiter.before, waiter.after);
        if before == NONE && after == NONE {
            self.queues.remove(waiter.offset);
        } else {
            match before {
                NONE => self.queues.get_mut(waiter.offset).unwrap().first = after,
                before => self.waiter_mut(before).after = after,
            }
            match after {
                NONE => self.queues.get_mut(waiter.offset).unwrap().last = before,
                after => self.waiter_mut(after).before = before,
            }
        }
        debug_assert!(self.free.len() < self.free.capacity());
        self.free.push(slot);
        self.waiting -= 1;
        if self.waiting == 0 {
            self.slots = Charged::default();
            self.free = Charged::default();
            self.queues.clear();
        }
        waiter
    }
}

/// A location's queue: its first and last waiters' slots.
#[derive(Clone, Copy, Debug)]
struct Queue {
    offset: usize,
    first: u32,
    last: u32,
}

/// The queues by location, in a table of a power-of-two size with open
/// addressing. Starting a wait doubles it past half full and halves it below
/// an eighth, so it holds a quarter to a half after either.
#[derive(Debug)]
struct Queues {
    table: Charged<Option<Queue>>,
    len: usize,
    seed: u64,
}

impl Queues {
    fn new(ledger: &HeapLedger) -> Self {
        Self {
            table: Charged::default(),
            len: 0,
            seed: ledger.table_seed(),
        }
    }

    fn home(&self, offset: usize) -> usize {
        crate::hash::mix64(offset as u64 ^ self.seed) as usize & (self.table.len() - 1)
    }

    fn find(&self, offset: usize) -> Option<usize> {
        if self.table.is_empty() {
            return None;
        }
        let mut place = self.home(offset);
        loop {
            match self.table[place] {
                None => return None,
                Some(queue) if queue.offset == offset => return Some(place),
                Some(_) => place = (place + 1) & (self.table.len() - 1),
            }
        }
    }

    fn first(&self, offset: usize) -> Option<u32> {
        self.find(offset)
            .map(|place| self.table[place].unwrap().first)
    }

    fn get_mut(&mut self, offset: usize) -> Option<&mut Queue> {
        let place = self.find(offset)?;
        self.table[place].as_mut()
    }

    /// Adds a queue, which the table has room for.
    fn insert(&mut self, queue: Queue) {
        debug_assert!((self.len + 1) * 2 <= self.table.len());
        self.place(queue);
        self.len += 1;
    }

    fn place(&mut self, queue: Queue) {
        let mut place = self.home(queue.offset);
        while self.table[place].is_some() {
            place = (place + 1) & (self.table.len() - 1);
        }
        self.table[place] = Some(queue);
    }

    /// Takes a queue out, without allocating.
    fn remove(&mut self, offset: usize) {
        let mask = self.table.len() - 1;
        let mut hole = self.find(offset).unwrap();
        self.table[hole] = None;
        self.len -= 1;
        // Moves back each queue after the hole that the hole is on the way to.
        let mut next = (hole + 1) & mask;
        while let Some(queue) = self.table[next] {
            let home = self.home(queue.offset);
            if (hole.wrapping_sub(home) & mask) < (next.wrapping_sub(home) & mask) {
                self.table[hole] = self.table[next].take();
                hole = next;
            }
            next = (next + 1) & mask;
        }
    }

    /// Moves the queues to a new table of `size` places, charged before
    /// it's allocated, and frees the old one.
    fn resize(&mut self, size: usize, ledger: &HeapLedger) -> AllocResult<()> {
        let mut table = Charged::default();
        table.reallocate(size, ledger)?;
        table.resize(size, None);
        let old = std::mem::replace(&mut self.table, table);
        for queue in old.iter().flatten() {
            self.place(*queue);
        }
        Ok(())
    }

    fn clear(&mut self) {
        self.table = Charged::default();
        self.len = 0;
    }

    fn renumber(&mut self, new: impl Fn(u32) -> u32) {
        for queue in self.table.iter_mut().flatten() {
            queue.first = new(queue.first);
            queue.last = new(queue.last);
        }
    }
}

/// Storage for a fixed number of items, charged to the heap that allocated
/// it, before it's allocated, until it's freed. New storage from another
/// engine is charged to that engine's heap, and the old storage's charge
/// goes with it.
#[derive(Debug)]
struct Charged<T> {
    // Fields drop in order, so the storage is freed before its charge goes.
    items: Vec<T>,
    charge: Option<HeapCharge>,
}

impl<T> Default for Charged<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            charge: None,
        }
    }
}

impl<T> Charged<T> {
    /// Moves the items to new storage with room for `capacity` of them,
    /// charged to `ledger`, and frees the old storage.
    fn reallocate(&mut self, capacity: usize, ledger: &HeapLedger) -> AllocResult<()> {
        debug_assert!(capacity >= self.items.len());
        let bytes = capacity
            .checked_mul(size_of::<T>())
            .filter(|&bytes| bytes <= isize::MAX as usize)
            .ok_or(AllocError::Limit)?;
        let charge = HeapCharge::new(ledger, bytes)?;
        let mut items = Vec::new();
        items
            .try_reserve_exact(capacity)
            .map_err(|_| AllocError::Allocator)?;
        debug_assert_eq!(items.capacity(), capacity);
        items.append(&mut self.items);
        self.items = items;
        self.charge = Some(charge);
        Ok(())
    }

    /// The bytes charged for the storage.
    #[cfg(test)]
    fn charged(&self) -> usize {
        self.charge.as_ref().map_or(0, HeapCharge::bytes)
    }
}

impl<T> std::ops::Deref for Charged<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        &self.items
    }
}

impl<T> std::ops::DerefMut for Charged<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.items
    }
}

/// What a waiter's own charge pays for: its ticket. The rest of its storage
/// is charged to whichever heap grew it.
const WAITER_BYTES: usize = size_of::<Ticket>() + 2 * size_of::<usize>();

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

    /// How many waiters are waiting, the bytes their storage takes, the bytes
    /// charged for it, and how often it was replaced.
    #[cfg(test)]
    pub(crate) fn waiter_bookkeeping(&self) -> (usize, usize, usize, usize) {
        let state = self.state.lock().unwrap();
        let bytes = state.slots.capacity() * size_of::<Option<Waiter>>()
            + state.free.capacity() * size_of::<u32>()
            + state.queues.table.capacity() * size_of::<Option<Queue>>();
        let charged = state.slots.charged() + state.free.charged() + state.queues.table.charged();
        (state.waiting, bytes, charged, state.resized)
    }

    /// How many waiters notifies have looked at.
    #[cfg(test)]
    pub(crate) fn waiters_looked_at(&self) -> usize {
        self.state.lock().unwrap().looked_at
    }

    /// Wakes up to `count` of the waiters at `offset`, the earliest first,
    /// and says how many it woke.
    pub(crate) fn notify(&self, offset: usize, count: usize) -> usize {
        let mut state = self.state.lock().unwrap();
        let mut n = 0;
        while n < count {
            let Some(first) = state.queues.first(offset) else {
                break;
            };
            #[cfg(test)]
            {
                state.looked_at += 1;
            }
            let waiter = state.unlink(first);
            waiter.ticket.state.store(NOTIFIED, SeqCst);
            if let Some((wakes, slot)) = waiter.ticket.reports.lock().unwrap().take() {
                wakes.push(slot);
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
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::HeldLock);
        if self.word_locked(offset, size) != expected {
            return Ok(Err(WaitResult::NotEqual));
        }
        if timeout == Some(Duration::ZERO) {
            return Ok(Err(WaitResult::TimedOut));
        }
        let charge = charge_waiter(ledger)?;
        let (id, ticket) = state.push(ledger, offset)?;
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
        let (_, ticket) = state.push(ledger, offset)?;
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
