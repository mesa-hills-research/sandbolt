use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllocError {
    Limit,
    Failpoint,
    Allocator,
    /// The string would be longer than [`crate::string::MAX_STRING_LEN`].
    /// A collection can't help, and scripts see a RangeError.
    StringLength,
    /// A collection made for the allocation found that the running code
    /// must stop, so the operation ends without it.
    Interrupted,
}

pub type AllocResult<T> = Result<T, AllocError>;

const DISARMED: usize = usize::MAX;

#[derive(Clone, Copy, Debug)]
struct Snapshot {
    used: usize,
    peak: usize,
    failpoint: usize,
}

impl Snapshot {
    const EMPTY: Self = Self {
        used: 0,
        peak: 0,
        failpoint: DISARMED,
    };
}

#[derive(Debug)]
struct PlainCounts {
    used: Cell<usize>,
    peak: Cell<usize>,
    failpoint: Cell<usize>,
    // An armed failpoint sends all nonzero charges through the full check.
    fast_limit: Cell<usize>,
}

impl PlainCounts {
    const fn new(n: Snapshot) -> Self {
        Self {
            used: Cell::new(n.used),
            peak: Cell::new(n.peak),
            failpoint: Cell::new(n.failpoint),
            fast_limit: Cell::new(0),
        }
    }

    fn replace(&self, n: Snapshot) -> Snapshot {
        Snapshot {
            used: self.used.replace(n.used),
            peak: self.peak.replace(n.peak),
            failpoint: self.failpoint.replace(n.failpoint),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            used: self.used.get(),
            peak: self.peak.get(),
            failpoint: self.failpoint.get(),
        }
    }

    fn refresh_fast_limit(&self, ceiling: usize) {
        self.fast_limit.set(if self.failpoint.get() == DISARMED {
            ceiling
        } else {
            0
        });
    }

    #[inline]
    fn try_fast_charge(&self, bytes: usize) -> bool {
        let Some(used) = self.used.get().checked_add(bytes) else {
            return false;
        };
        if used > self.fast_limit.get() {
            return false;
        }
        self.used.set(used);
        self.peak.set(self.peak.get().max(used));
        true
    }

    #[inline]
    fn charge(&self, bytes: usize, limit: usize, emergency: bool) -> AllocResult<()> {
        let countdown = if emergency {
            DISARMED
        } else {
            self.failpoint.get()
        };
        if countdown == 0 {
            self.failpoint.set(DISARMED);
            return Err(AllocError::Failpoint);
        }
        let used = self
            .used
            .get()
            .checked_add(bytes)
            .filter(|&n| n <= limit)
            .ok_or(AllocError::Limit)?;
        self.used.set(used);
        self.peak.set(self.peak.get().max(used));
        if countdown != DISARMED {
            self.failpoint.set(countdown - 1);
        }
        Ok(())
    }

    /// Charges idle counts that still hold `pending` released bytes, which
    /// stay for the next entry to fold.
    fn charge_with_pending(
        &self,
        bytes: usize,
        limit: usize,
        emergency: bool,
        pending: usize,
    ) -> AllocResult<()> {
        let countdown = if emergency {
            DISARMED
        } else {
            self.failpoint.get()
        };
        if countdown == 0 {
            self.failpoint.set(DISARMED);
            return Err(AllocError::Failpoint);
        }
        let held = self
            .used
            .get()
            .saturating_sub(pending)
            .checked_add(bytes)
            .filter(|&n| n <= limit)
            .ok_or(AllocError::Limit)?;
        let used = self
            .used
            .get()
            .checked_add(bytes)
            .ok_or(AllocError::Limit)?;
        self.used.set(used);
        self.peak.set(self.peak.get().max(held));
        if countdown != DISARMED {
            self.failpoint.set(countdown - 1);
        }
        Ok(())
    }

    #[inline]
    fn release(&self, bytes: usize) {
        self.used.set(
            self.used
                .get()
                .checked_sub(bytes)
                .expect("heap charge underflow"),
        );
    }
}

thread_local! {
    // Only dedicated accounts take this slot. Keep the owning reference
    // separate so only entry and exit touch its TLS slot.
    static ACTIVE: (Cell<usize>, PlainCounts) = const { (Cell::new(0), PlainCounts::new(Snapshot::EMPTY)) };
    static ACTIVE_OWNER: Cell<Option<HeapLedger>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CountState {
    Idle,
    Active,
    Parked(std::thread::ThreadId),
}

#[derive(Debug)]
struct Idle {
    state: CountState,
    counts: PlainCounts,
}

#[derive(Debug)]
struct Dedicated {
    // The guard is used only while copying or inspecting the checkpoint.
    // No engine or host code runs with the guard held.
    idle: Mutex<Idle>,
    released: AtomicUsize,
}

impl Dedicated {
    /// The account's counts while no thread has them. The lock guards plain
    /// counters that every step writes whole, so a lock a panic poisoned
    /// still holds counts as good as any, and it's taken as it is.
    fn idle(&self) -> MutexGuard<'_, Idle> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bytes released away from the thread that has the account, which the
    /// next entry folds into its counts.
    fn pending(&self) -> usize {
        self.released.load(Relaxed)
    }

    #[cold]
    #[inline(never)]
    fn read_idle<R>(&self, run: impl FnOnce(&PlainCounts) -> R) -> R {
        run(&self.idle().counts)
    }

    /// Folds the pending releases into `counts`, the thread's while the
    /// account is active there. It holds the ledger's one check, that an
    /// account never releases more than it holds.
    fn fold(&self, counts: &PlainCounts) {
        if self.pending() != 0 {
            counts.release(self.released.swap(0, Relaxed));
        }
    }

    /// Copies the account's counts into the thread's and names it there,
    /// returning the state it was in. Nothing here can fail.
    fn activate(&self, owner: &HeapLedger) -> CountState {
        let mut idle = self.idle();
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::LedgerActivate);
        ACTIVE.with(|(id, counts)| {
            counts.replace(idle.counts.snapshot());
            counts.refresh_fast_limit(owner.ceiling());
            id.set(owner.account_id());
        });
        std::mem::replace(&mut idle.state, CountState::Active)
    }

    /// Stores counts the thread held for the account, which then is in
    /// `state`. Nothing here can fail.
    fn store(&self, counts: Snapshot, state: CountState) {
        let mut idle = self.idle();
        #[cfg(any(test, feature = "internal"))]
        crate::panics::reach(crate::panics::PanicPoint::LedgerLeave);
        idle.counts.replace(counts);
        idle.state = state;
    }

    /// Runs `run` with the account active on the thread. A guard records
    /// how far entry got and undoes that much however `run` ends, so a
    /// fault in entry, in `run`, or in leaving leaves the thread's cells as
    /// they were before.
    fn enter<R>(&self, owner: &HeapLedger, run: impl FnOnce() -> R) -> R {
        if owner.while_active(|_| ()).is_some() {
            return run();
        }
        let thread = std::thread::current().id();
        let previous = ACTIVE_OWNER.with(|slot| slot.replace(Some(owner.clone())));
        let mut restore = Restore {
            account: self,
            id: owner.account_id(),
            stage: Stage::Owner,
            previous,
        };
        if let Some(previous) = &restore.previous {
            // A host can still use its outer scope while it runs another
            // engine, so the outer account parks with its counts.
            let theirs = take_counts(previous.account_id());
            if let Some(counts) = theirs {
                restore.stage = Stage::Unnamed;
                previous
                    .dedicated()
                    .store(counts, CountState::Parked(thread));
                restore.stage = Stage::Parked;
            }
        }
        let state = self.activate(owner);
        restore.stage = Stage::Active(state);
        ACTIVE.with(|(_, counts)| self.fold(counts));
        run()
    }

    fn parked_here(&self) -> bool {
        matches!(self.idle().state, CountState::Parked(owner)
            if owner == std::thread::current().id())
    }

    fn charge_idle(&self, bytes: usize, limit: usize, emergency: bool) -> AllocResult<()> {
        let idle = self.idle();
        match idle.state {
            CountState::Idle => (),
            CountState::Parked(owner) if owner == std::thread::current().id() => (),
            _ => return Err(AllocError::Limit),
        }
        idle.counts
            .charge_with_pending(bytes, limit, emergency, self.pending())
    }
}

/// How far `Dedicated::enter` got.
#[derive(Clone, Copy)]
enum Stage {
    /// The thread's owner slot names the account.
    Owner,
    /// The thread's counts still hold the previous account's, unnamed.
    Unnamed,
    /// The previous account, if any, is parked with its counts.
    Parked,
    /// The account is active, and it was in this state before.
    Active(CountState),
}

/// Undoes what `Dedicated::enter` did. It writes the thread's cells before
/// it copies any counter, so a fault in a copy still leaves them clean.
struct Restore<'a> {
    account: &'a Dedicated,
    id: usize,
    stage: Stage,
    previous: Option<HeapLedger>,
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let ours = match self.stage {
            Stage::Active(state) => take_counts(self.id).map(|counts| (counts, state)),
            _ => None,
        };
        if let (Stage::Unnamed, Some(previous)) = (self.stage, &previous) {
            // The previous account's counts never left the thread.
            ACTIVE.with(|(id, _)| id.set(previous.account_id()));
        }
        ACTIVE_OWNER.with(|slot| slot.set(previous.clone()));
        if let (Stage::Parked | Stage::Active(_), Some(previous)) = (self.stage, &previous) {
            let parked = previous.dedicated();
            parked.activate(previous);
            // What it released meanwhile, without the check, which no drop
            // may fail.
            ACTIVE.with(|(_, counts)| {
                let released = parked.released.swap(0, Relaxed);
                counts.used.set(counts.used.get().saturating_sub(released));
            });
        }
        if let Some((counts, state)) = ours {
            self.account.store(counts, state);
        }
    }
}

/// Takes the thread's counts if the account `id` is active on it, leaving
/// none active.
fn take_counts(id: usize) -> Option<Snapshot> {
    ACTIVE.with(|(active, counts)| {
        (active.get() == id).then(|| {
            active.set(0);
            counts.snapshot()
        })
    })
}

#[derive(Debug)]
struct Shared {
    used: AtomicUsize,
    peak: AtomicUsize,
    failpoint: AtomicUsize,
}

impl Shared {
    fn charge(&self, bytes: usize, limit: usize, emergency: bool) -> AllocResult<()> {
        let countdown = if emergency {
            DISARMED
        } else {
            self.failpoint.load(Relaxed)
        };
        if countdown == 0 {
            self.failpoint.store(DISARMED, Relaxed);
            return Err(AllocError::Failpoint);
        }
        let used = self
            .used
            .fetch_update(Relaxed, Relaxed, |used| {
                used.checked_add(bytes).filter(|&n| n <= limit)
            })
            .map_err(|_| AllocError::Limit)?
            + bytes;
        if countdown != DISARMED {
            self.failpoint.store(countdown - 1, Relaxed);
        }
        if used > self.peak.load(Relaxed) {
            self.peak.fetch_max(used, Relaxed);
        }
        Ok(())
    }
}

#[derive(Debug)]
enum Counts {
    Dedicated(Dedicated),
    Shared(Shared),
}

#[derive(Debug)]
struct Account {
    limit: usize,
    reserve: usize,
    counts: Counts,
    hash_seed: u64,
    /// The next table seed's splitmix64 state, which starts from
    /// `hash_seed`. See [`HeapLedger::table_seed`].
    table_seeds: AtomicU64,
}

#[derive(Clone, Debug)]
pub struct HeapLedger(Arc<Account>);

impl HeapLedger {
    #[cfg(any(test, feature = "internal"))]
    pub fn new(limit: usize, reserve: usize) -> AllocResult<Self> {
        Self::new_inner(limit, reserve, false, crate::hash::default_seed())
    }

    #[cfg(test)]
    pub(crate) fn new_local(limit: usize, reserve: usize) -> AllocResult<Self> {
        Self::new_seeded(limit, reserve, crate::hash::default_seed())
    }

    /// A ledger for one heap, whose tables draw their seeds from `hash_seed`.
    pub(crate) fn new_seeded(limit: usize, reserve: usize, hash_seed: u64) -> AllocResult<Self> {
        Self::new_inner(limit, reserve, true, hash_seed)
    }

    fn new_inner(
        limit: usize,
        reserve: usize,
        dedicated: bool,
        hash_seed: u64,
    ) -> AllocResult<Self> {
        let used = size_of::<Account>() + 2 * size_of::<usize>();
        let normal = limit.saturating_sub(reserve);
        if used > normal {
            return Err(AllocError::Limit);
        }
        let counts = if dedicated {
            Counts::Dedicated(Dedicated {
                idle: Mutex::new(Idle {
                    state: CountState::Idle,
                    counts: PlainCounts::new(Snapshot {
                        used,
                        peak: used,
                        failpoint: DISARMED,
                    }),
                }),
                released: AtomicUsize::new(0),
            })
        } else {
            Counts::Shared(Shared {
                used: AtomicUsize::new(used),
                peak: AtomicUsize::new(used),
                failpoint: AtomicUsize::new(DISARMED),
            })
        };
        Ok(Self(Arc::new(Account {
            limit,
            reserve,
            counts,
            hash_seed,
            table_seeds: AtomicU64::new(crate::hash::mix64(hash_seed)),
        })))
    }

    /// The seed every table seed comes from.
    pub(crate) fn hash_seed(&self) -> u64 {
        self.0.hash_seed
    }

    /// A new seed for one hash table, drawn from the heap's hash seed. The
    /// draws are a splitmix64 stream, so no two tables share a seed, even
    /// tables of heaps that share the account, and keys that collide in one
    /// table collide in another only by chance.
    pub(crate) fn table_seed(&self) -> u64 {
        const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
        crate::hash::mix64(
            self.0
                .table_seeds
                .fetch_add(GAMMA, Relaxed)
                .wrapping_add(GAMMA),
        )
    }

    #[inline]
    fn account_id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    #[inline]
    fn while_active<R>(&self, run: impl FnOnce(&PlainCounts) -> R) -> Option<R> {
        ACTIVE.with(|(id, counts)| (id.get() == self.account_id()).then(|| run(counts)))
    }

    fn read_local<R>(&self, local: &Dedicated, run: impl FnOnce(&PlainCounts) -> R) -> R {
        ACTIVE.with(|(id, counts)| {
            if id.get() == self.account_id() {
                run(counts)
            } else {
                local.read_idle(run)
            }
        })
    }

    #[inline]
    fn ceiling(&self) -> usize {
        self.0.limit - self.0.reserve
    }

    fn dedicated(&self) -> &Dedicated {
        match &self.0.counts {
            Counts::Dedicated(local) => local,
            Counts::Shared(_) => unreachable!(),
        }
    }

    pub(crate) fn is_shared(&self) -> bool {
        matches!(&self.0.counts, Counts::Shared(_))
    }

    pub(crate) fn needs_local_counts(&self) -> bool {
        match &self.0.counts {
            Counts::Dedicated(_) => self.while_active(|_| ()).is_none(),
            Counts::Shared(_) => false,
        }
    }

    pub(crate) fn with_local_counts<R>(&self, run: impl FnOnce() -> R) -> R {
        match &self.0.counts {
            Counts::Dedicated(local) => local.enter(self, run),
            Counts::Shared(_) => run(),
        }
    }

    /// Folds releases made on other threads into the counts of a call that
    /// runs on this one. Otherwise they stay pending, and readers subtract
    /// them.
    pub(crate) fn fold_releases(&self) {
        if let Counts::Dedicated(local) = &self.0.counts {
            self.while_active(|counts| local.fold(counts));
        }
    }

    pub(crate) fn same_account(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[inline]
    pub fn used_bytes(&self) -> usize {
        self.while_active(|counts| counts.used.get())
            .unwrap_or_else(|| self.used_bytes_slow())
    }

    #[cold]
    #[inline(never)]
    fn used_bytes_slow(&self) -> usize {
        match &self.0.counts {
            Counts::Dedicated(local) => local
                .read_idle(|counts| counts.used.get())
                .saturating_sub(local.pending()),
            Counts::Shared(shared) => shared.used.load(Relaxed),
        }
    }
    #[cfg(any(test, feature = "internal"))]
    pub fn peak_bytes(&self) -> usize {
        match &self.0.counts {
            Counts::Dedicated(local) => self.read_local(local, |counts| counts.peak.get()),
            Counts::Shared(shared) => shared.peak.load(Relaxed),
        }
    }
    pub fn limit_bytes(&self) -> usize {
        self.0.limit
    }
    pub fn reserve_bytes(&self) -> usize {
        self.0.reserve
    }
    /// Fails the charge after `successful_charges` more succeed, once.
    #[cfg(any(test, feature = "internal"))]
    pub fn fail_after(&self, successful_charges: Option<usize>) {
        let countdown = successful_charges.map_or(DISARMED, |n| n.min(DISARMED - 1));
        match &self.0.counts {
            Counts::Dedicated(local) => self.read_local(local, |counts| {
                counts.failpoint.set(countdown);
                counts.refresh_fast_limit(self.ceiling());
            }),
            Counts::Shared(shared) => shared.failpoint.store(countdown, Relaxed),
        }
    }
    pub fn failpoint_armed(&self) -> bool {
        match &self.0.counts {
            Counts::Dedicated(local) => {
                self.read_local(local, |counts| counts.failpoint.get() != DISARMED)
            }
            Counts::Shared(shared) => shared.failpoint.load(Relaxed) != DISARMED,
        }
    }

    #[inline]
    pub fn charge_bytes(&self, bytes: usize) -> AllocResult<()> {
        self.charge(bytes, false)
    }

    #[inline]
    pub(crate) fn charge(&self, bytes: usize, emergency: bool) -> AllocResult<()> {
        if bytes == 0
            || (!emergency
                && self
                    .while_active(|counts| counts.try_fast_charge(bytes))
                    .unwrap_or(false))
        {
            return Ok(());
        }
        self.charge_slow(bytes, emergency)
    }

    #[cold]
    #[inline(never)]
    fn charge_slow(&self, bytes: usize, emergency: bool) -> AllocResult<()> {
        let limit = if emergency {
            self.0.limit
        } else {
            self.ceiling()
        };
        match &self.0.counts {
            Counts::Dedicated(local) => self
                .while_active(|counts| {
                    let result = counts.charge(bytes, limit, emergency);
                    if !emergency {
                        counts.refresh_fast_limit(limit);
                    }
                    result
                })
                .unwrap_or_else(|| local.charge_idle(bytes, limit, emergency)),
            Counts::Shared(shared) => shared.charge(bytes, limit, emergency),
        }
    }

    fn charge_host(&self, bytes: usize) -> AllocResult<()> {
        if let Counts::Dedicated(local) = &self.0.counts
            && self.while_active(|_| ()).is_none()
            && !local.parked_here()
        {
            return Err(AllocError::Limit);
        }
        self.charge_bytes(bytes)
    }

    #[inline]
    pub fn release_bytes(&self, bytes: usize) {
        if bytes != 0 && self.while_active(|counts| counts.release(bytes)).is_none() {
            self.release_slow(bytes);
        }
    }

    #[cold]
    #[inline(never)]
    fn release_slow(&self, bytes: usize) {
        match &self.0.counts {
            Counts::Dedicated(local) => {
                local.released.fetch_add(bytes, Relaxed);
            }
            Counts::Shared(shared) => {
                let previous = shared.used.fetch_sub(bytes, Relaxed);
                assert!(previous >= bytes, "heap charge underflow");
            }
        }
    }
}

/// A charge against the heap cap. Dropping the charge releases it.
///
/// Keep a charge in host data for any memory it owns outside the engine.
/// For example, holding a charge for a `Vec` buffer counts the buffer
/// against the cap for its lifetime.
#[derive(Debug)]
pub struct HeapCharge {
    ledger: HeapLedger,
    bytes: usize,
}

impl HeapCharge {
    /// Charges `bytes` without collecting first. `ExecCtx::charge_bytes`
    /// collects and retries once when the cap is reached.
    pub fn new(ledger: &HeapLedger, bytes: usize) -> AllocResult<Self> {
        ledger.charge_host(bytes)?;
        Ok(Self {
            ledger: ledger.clone(),
            bytes,
        })
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Resizes the charge to `bytes`. If the increase exceeds the cap, the
    /// operation fails without changing the charge. This method doesn't
    /// collect garbage. To collect before growing, charge the increase
    /// with `ExecCtx::charge_bytes` and merge the two charges.
    ///
    /// A dedicated charge can grow only in its engine's scope but can
    /// shrink or drop anywhere. A charge from a shared ledger can also grow
    /// anywhere.
    pub fn resize(&mut self, bytes: usize) -> AllocResult<()> {
        if bytes > self.bytes {
            self.ledger.charge_host(bytes - self.bytes)?;
        } else {
            self.ledger.release_bytes(self.bytes - bytes);
        }
        self.bytes = bytes;
        Ok(())
    }

    /// Adds the bytes of `other`, a charge against the same heap.
    ///
    /// # Panics
    ///
    /// When `other` was charged to another ledger.
    pub fn merge(&mut self, mut other: HeapCharge) {
        assert!(
            self.ledger.same_account(&other.ledger),
            "merged charges of different heaps"
        );
        self.bytes += std::mem::take(&mut other.bytes);
    }
}

impl Drop for HeapCharge {
    fn drop(&mut self) {
        self.ledger.release_bytes(self.bytes);
    }
}

pub struct TrackedVec<T> {
    data: Vec<T>,
    charge: Option<HeapLedger>,
}

impl<T> TrackedVec<T> {
    pub const fn new() -> Self {
        Self {
            data: Vec::new(),
            charge: None,
        }
    }
    pub fn capacity(&self) -> usize {
        self.data.capacity()
    }
    pub fn clear(&mut self) {
        self.data.clear();
    }

    pub(crate) fn shrink_to(&mut self, ledger: &HeapLedger, capacity: usize) {
        let old = self.capacity();
        let target = capacity.max(self.len());
        if target >= old || size_of::<T>() == 0 {
            return;
        }
        assert!(self.charge.as_ref().is_some_and(|l| l.same_account(ledger)));
        let bytes = target * size_of::<T>();
        // Keep both buffers charged while moving elements. The new buffer
        // may use the reserve until the old charge is released.
        if ledger.charge(bytes, true).is_err() {
            return;
        }
        let mut next = Vec::new();
        if next.try_reserve_exact(target).is_err() {
            ledger.release_bytes(bytes);
            return;
        }
        debug_assert_eq!(next.capacity(), target);
        next.append(&mut self.data);
        self.data = next;
        ledger.release_bytes(old * size_of::<T>());
    }
    pub fn truncate(&mut self, len: usize) {
        self.data.truncate(len);
    }
    pub fn pop(&mut self) -> Option<T> {
        self.data.pop()
    }
    pub fn remove(&mut self, index: usize) -> T {
        self.data.remove(index)
    }
    pub fn swap_remove(&mut self, index: usize) -> T {
        self.data.swap_remove(index)
    }
    pub fn retain(&mut self, f: impl FnMut(&T) -> bool) {
        self.data.retain(f);
    }

    pub fn try_reserve(&mut self, ledger: &HeapLedger, additional: usize) -> AllocResult<()> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(AllocError::Limit)?;
        if required <= self.capacity() {
            return Ok(());
        }
        let target = required.max(self.capacity().saturating_mul(2)).max(4);
        match self.grow(ledger, target, false) {
            Err(AllocError::Limit) if target != required => {
                // The old buffer remains charged until the copy finishes. Use the
                // space that fits beside it instead of copying for each new item.
                let ceiling = ledger.limit_bytes() - ledger.reserve_bytes();
                let available = ceiling.saturating_sub(ledger.used_bytes());
                let capacity = available
                    .min(isize::MAX as usize)
                    .checked_div(size_of::<T>())
                    .unwrap_or(required);
                self.grow(ledger, capacity.max(required), false)
            }
            result => result,
        }
    }

    pub fn try_reserve_exact(&mut self, ledger: &HeapLedger, additional: usize) -> AllocResult<()> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(AllocError::Limit)?;
        self.grow(ledger, required, false)
    }

    pub(crate) fn try_reserve_emergency(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
    ) -> AllocResult<()> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(AllocError::Limit)?;
        self.grow(ledger, required, true)
    }

    fn grow(&mut self, ledger: &HeapLedger, target: usize, emergency: bool) -> AllocResult<()> {
        if let Some(previous) = &self.charge {
            assert!(previous.same_account(ledger), "mismatched heap ledger");
        }
        let old = self.capacity();
        if target <= old {
            return Ok(());
        }
        let bytes = target
            .checked_mul(size_of::<T>())
            .filter(|bytes| *bytes <= isize::MAX as usize)
            .ok_or(AllocError::Limit)?;
        ledger.charge(bytes, emergency)?;
        let mut next = Vec::new();
        if next.try_reserve_exact(target).is_err() {
            ledger.release_bytes(bytes);
            return Err(AllocError::Allocator);
        }
        debug_assert_eq!(next.capacity(), target);
        next.append(&mut self.data);
        self.data = next;
        if self.charge.is_none() {
            self.charge = Some(ledger.clone());
        }
        ledger.release_bytes(old * size_of::<T>());
        Ok(())
    }

    pub fn push(&mut self, ledger: &HeapLedger, value: T) -> AllocResult<()> {
        self.try_reserve(ledger, 1)?;
        self.push_reserved(value);
        Ok(())
    }

    pub(crate) fn push_reserved(&mut self, value: T) {
        assert!(self.len() < self.capacity());
        self.data.push(value);
    }

    // Keep construction and the destination store in the same function when a large item
    // would otherwise travel through a stack slot. Use this only at sites that build the item.
    #[inline(always)]
    pub(crate) fn push_reserved_with(&mut self, make: impl FnOnce() -> T) {
        assert!(self.len() < self.capacity());
        self.data.push(make());
    }

    pub(crate) fn extend_reserved(&mut self, items: impl ExactSizeIterator<Item = T>) {
        assert!(self.capacity() - self.len() >= items.len());
        self.data.extend(items);
    }

    pub(crate) fn extend_from_slice_reserved(&mut self, items: &[T])
    where
        T: Copy,
    {
        assert!(self.capacity() - self.len() >= items.len());
        self.data.extend_from_slice(items);
    }

    pub fn extend_from_slice(&mut self, ledger: &HeapLedger, items: &[T]) -> AllocResult<()>
    where
        T: Copy,
    {
        self.try_reserve(ledger, items.len())?;
        self.data.extend_from_slice(items);
        Ok(())
    }

    pub fn from_slice(ledger: &HeapLedger, items: &[T]) -> AllocResult<Self>
    where
        T: Copy,
    {
        let mut result = Self::new();
        result.try_reserve_exact(ledger, items.len())?;
        result.data.extend_from_slice(items);
        Ok(result)
    }
}

impl<T> Default for TrackedVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for TrackedVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.data.fmt(f)
    }
}

impl<T> Deref for TrackedVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.data
    }
}

impl<T> DerefMut for TrackedVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.data
    }
}

impl<T> Drop for TrackedVec<T> {
    fn drop(&mut self) {
        if let Some(ledger) = &self.charge {
            let bytes = self.capacity() * size_of::<T>();
            drop(std::mem::take(&mut self.data));
            ledger.release_bytes(bytes);
        }
    }
}

/// A queue taken from the front whose buffer counts toward the heap cap, as
/// a [`TrackedVec`]'s does.
pub(crate) struct TrackedDeque<T> {
    data: VecDeque<T>,
    charge: Option<HeapLedger>,
}

impl<T> TrackedDeque<T> {
    pub(crate) const fn new() -> Self {
        Self {
            data: VecDeque::new(),
            charge: None,
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    pub(crate) fn capacity(&self) -> usize {
        self.data.capacity()
    }
    pub(crate) fn front(&self) -> Option<&T> {
        self.data.front()
    }
    pub(crate) fn pop_front(&mut self) -> Option<T> {
        self.data.pop_front()
    }
    pub(crate) fn iter(&self) -> std::collections::vec_deque::Iter<'_, T> {
        self.data.iter()
    }

    /// Makes room for `additional` more items, growing as a [`TrackedVec`]
    /// does.
    pub(crate) fn try_reserve(
        &mut self,
        ledger: &HeapLedger,
        additional: usize,
    ) -> AllocResult<()> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(AllocError::Limit)?;
        if required <= self.capacity() {
            return Ok(());
        }
        let target = required.max(self.capacity().saturating_mul(2)).max(4);
        match self.grow(ledger, target) {
            Err(AllocError::Limit) if target != required => {
                let ceiling = ledger.limit_bytes() - ledger.reserve_bytes();
                let available = ceiling.saturating_sub(ledger.used_bytes());
                let capacity = available
                    .min(isize::MAX as usize)
                    .checked_div(size_of::<T>())
                    .unwrap_or(required);
                self.grow(ledger, capacity.max(required))
            }
            result => result,
        }
    }

    fn grow(&mut self, ledger: &HeapLedger, target: usize) -> AllocResult<()> {
        if let Some(previous) = &self.charge {
            assert!(previous.same_account(ledger), "mismatched heap ledger");
        }
        let old = self.capacity();
        if target <= old {
            return Ok(());
        }
        let bytes = target
            .checked_mul(size_of::<T>())
            .filter(|bytes| *bytes <= isize::MAX as usize)
            .ok_or(AllocError::Limit)?;
        ledger.charge(bytes, false)?;
        let mut next = VecDeque::new();
        if next.try_reserve_exact(target).is_err() {
            ledger.release_bytes(bytes);
            return Err(AllocError::Allocator);
        }
        debug_assert_eq!(next.capacity(), target);
        next.append(&mut self.data);
        self.data = next;
        if self.charge.is_none() {
            self.charge = Some(ledger.clone());
        }
        ledger.release_bytes(old * size_of::<T>());
        Ok(())
    }

    pub(crate) fn push(&mut self, ledger: &HeapLedger, value: T) -> AllocResult<()> {
        self.try_reserve(ledger, 1)?;
        self.push_reserved(value);
        Ok(())
    }

    pub(crate) fn push_reserved(&mut self, value: T) {
        assert!(self.len() < self.capacity());
        self.data.push_back(value);
    }
}

impl<T> Default for TrackedDeque<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for TrackedDeque<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.data.fmt(f)
    }
}

impl<T> std::ops::Index<usize> for TrackedDeque<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T {
        &self.data[index]
    }
}

impl<T> Drop for TrackedDeque<T> {
    fn drop(&mut self) {
        if let Some(ledger) = &self.charge {
            let bytes = self.capacity() * size_of::<T>();
            drop(std::mem::take(&mut self.data));
            ledger.release_bytes(bytes);
        }
    }
}

#[derive(Debug)]
pub struct TrackedBox<T>(Box<[TrackedBoxInner<T>; 1]>);

#[derive(Debug)]
struct TrackedBoxInner<T> {
    value: T,
    // Fields drop in declaration order. Keep the charge until after value drops.
    _charge: BoxCharge<T>,
}

#[derive(Debug)]
struct BoxCharge<T>(HeapLedger, std::marker::PhantomData<T>);

impl<T> Drop for BoxCharge<T> {
    fn drop(&mut self) {
        self.0.release_bytes(size_of::<TrackedBoxInner<T>>());
    }
}

impl<T> TrackedBox<T> {
    pub fn new(ledger: &HeapLedger, value: T) -> AllocResult<Self> {
        let bytes = size_of::<TrackedBoxInner<T>>();
        ledger.charge_bytes(bytes)?;
        let mut slot = Vec::new();
        if slot.try_reserve_exact(1).is_err() {
            ledger.release_bytes(bytes);
            return Err(AllocError::Allocator);
        }
        debug_assert_eq!(slot.capacity(), 1);
        slot.push(TrackedBoxInner {
            value,
            _charge: BoxCharge(ledger.clone(), std::marker::PhantomData),
        });
        let boxed = slot
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one boxed element"));
        Ok(Self(boxed))
    }
}

impl<T> Deref for TrackedBox<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0[0].value
    }
}

impl<T> DerefMut for TrackedBox<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0[0].value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether the thread's cells name no account.
    fn thread_is_clear() -> bool {
        let owner = ACTIVE_OWNER.take();
        let clear = owner.is_none() && ACTIVE.with(|(id, _)| id.get() == 0);
        ACTIVE_OWNER.set(owner);
        clear
    }

    #[test]
    fn a_fault_as_an_account_leaves_still_clears_the_thread() {
        use crate::panics::{PanicPoint, panic_at};
        let mut engine = crate::embed::Engine::new().unwrap();
        let mut other = crate::embed::Engine::new().unwrap();
        panic_at(Some(PanicPoint::LedgerLeave));
        let error = engine.run("").unwrap_err();
        assert!(error.to_string().contains("LedgerLeave"), "{error}");
        assert!(thread_is_clear());
        assert_eq!(other.eval::<f64>("42"), Ok(42.0));
        assert!(thread_is_clear());
    }

    #[test]
    fn a_fault_as_an_outer_account_parks_gives_it_back() {
        use crate::panics::{PanicPoint, panic_at};
        let mut outer = crate::embed::Engine::new().unwrap();
        let mut inner = crate::embed::Engine::new().unwrap();
        let read = outer.scope(|scope| {
            panic_at(Some(PanicPoint::LedgerLeave));
            let error = inner.run("").unwrap_err();
            assert!(error.to_string().contains("LedgerLeave"), "{error}");
            let list = scope.new_array()?;
            scope.set(list, 0, "x".repeat(1000))?;
            scope.get::<String>(list, 0)
        });
        assert_eq!(read.map(|text| text.len()), Ok(1000));
        assert!(thread_is_clear());
        assert_eq!(outer.eval::<f64>("42"), Ok(42.0));
    }

    #[test]
    fn growth_charges_simultaneous_buffers() {
        let ledger = HeapLedger::new(1024, 32).unwrap();
        let base = ledger.used_bytes();
        {
            let mut buf = TrackedVec::<u64>::new();
            buf.try_reserve_exact(&ledger, 8).unwrap();
            buf.push_reserved(42);
            buf.try_reserve_exact(&ledger, 15).unwrap();
            assert_eq!(buf.capacity(), 16);
            assert_eq!(buf[0], 42);
            assert_eq!(ledger.used_bytes(), base + 128);
            assert_eq!(ledger.peak_bytes(), base + 64 + 128);
        }
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn growth_uses_available_capacity_when_doubling_cannot_fit() {
        let ledger = HeapLedger::new(1024, 32).unwrap();
        let base = ledger.used_bytes();
        let mut buf = TrackedVec::<u64>::new();
        buf.try_reserve_exact(&ledger, 50).unwrap();
        for i in 0..50 {
            buf.push_reserved(i);
        }
        let before = ledger.used_bytes();
        let capacity = (ledger.limit_bytes() - ledger.reserve_bytes() - before) / size_of::<u64>();
        assert!((51..100).contains(&capacity));
        buf.push(&ledger, 50).unwrap();
        assert_eq!(buf.capacity(), capacity);
        assert!(buf.iter().copied().eq(0..51));
        assert_eq!(ledger.peak_bytes(), before + capacity * size_of::<u64>());
        assert_eq!(ledger.used_bytes(), base + capacity * size_of::<u64>());
    }

    #[test]
    fn shrinking_preserves_elements_and_returns_capacity_charge() {
        let ledger = HeapLedger::new(1024, 32).unwrap();
        let base = ledger.used_bytes();
        let mut buf = TrackedVec::<u64>::new();
        buf.try_reserve_exact(&ledger, 64).unwrap();
        for value in 0..8 {
            buf.push_reserved(value);
        }
        let old = ledger.used_bytes();
        ledger.fail_after(Some(0));
        buf.shrink_to(&ledger, 4);
        assert!(ledger.failpoint_armed());
        assert_eq!(buf.capacity(), 8);
        assert!(buf.iter().copied().eq(0..8));
        let bytes = buf.capacity() * size_of::<u64>();
        assert_eq!(ledger.used_bytes(), base + bytes);
        assert_eq!(ledger.peak_bytes(), old + bytes);
        buf.clear();
        buf.shrink_to(&ledger, 0);
        assert_eq!(buf.capacity(), 0);
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn box_keeps_its_charge_until_after_payload_drop() {
        struct Payload {
            ledger: HeapLedger,
            expected: usize,
        }
        impl Drop for Payload {
            fn drop(&mut self) {
                assert_eq!(self.ledger.used_bytes(), self.expected);
            }
        }

        let ledger = HeapLedger::new(1024, 32).unwrap();
        let base = ledger.used_bytes();
        let expected = base + size_of::<TrackedBoxInner<Payload>>();
        let boxed = TrackedBox::new(
            &ledger,
            Payload {
                ledger: ledger.clone(),
                expected,
            },
        )
        .unwrap();
        assert_eq!(size_of::<TrackedBox<Payload>>(), size_of::<usize>());
        assert_eq!(ledger.used_bytes(), expected);
        drop(boxed);
        assert_eq!(ledger.used_bytes(), base);

        ledger.fail_after(Some(0));
        let failed = TrackedBox::new(
            &ledger,
            Payload {
                ledger: ledger.clone(),
                expected: base,
            },
        );
        assert!(matches!(failed, Err(AllocError::Failpoint)));
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn unwinding_restores_the_counters_of_a_dedicated_ledger() {
        let ledger = HeapLedger::new_local(4096, 64).unwrap();
        let initial = ledger.used_bytes();
        let peak = initial + 57;
        let result = std::panic::catch_unwind(|| {
            ledger.with_local_counts(|| {
                let _charge = HeapCharge::new(&ledger, 57).unwrap();
                assert_eq!(ledger.used_bytes(), peak);
                assert_eq!(ledger.peak_bytes(), peak);
                panic!("stop");
            });
        });
        assert!(result.is_err());
        assert_eq!(ledger.used_bytes(), initial);
        assert_eq!(ledger.peak_bytes(), peak);
    }

    #[test]
    fn collection_folds_in_a_release_made_on_another_thread() {
        let ledger = HeapLedger::new_local(4096, 64).unwrap();
        let initial = ledger.used_bytes();
        let charge = ledger.with_local_counts(|| HeapCharge::new(&ledger, 1024).unwrap());
        ledger.with_local_counts(|| {
            let _local = HeapCharge::new(&ledger, 42).unwrap();
            std::thread::spawn(move || drop(charge)).join().unwrap();
            ledger.fold_releases();
            assert_eq!(ledger.used_bytes(), initial + 42);
        });
        assert_eq!(ledger.used_bytes(), initial);
    }

    #[test]
    fn a_dedicated_charge_can_only_grow_in_its_engine() {
        let ledger = HeapLedger::new_local(4096, 64).unwrap();
        let initial = ledger.used_bytes();
        let mut charge = ledger.with_local_counts(|| HeapCharge::new(&ledger, 1024).unwrap());
        let charge = ledger.with_local_counts(|| {
            let mut charge = std::thread::spawn(move || {
                assert_eq!(charge.resize(2048), Err(AllocError::Limit));
                charge.resize(512).unwrap();
                charge
            })
            .join()
            .unwrap();
            ledger.fold_releases();
            assert_eq!(ledger.used_bytes(), initial + 512);
            charge.resize(768).unwrap();
            charge
        });
        assert_eq!(ledger.used_bytes(), initial + 768);
        drop(charge);
        assert_eq!(ledger.used_bytes(), initial);
    }

    #[test]
    fn an_inner_engine_restores_the_callers_dedicated_counts() {
        let outer = HeapLedger::new_local(4096, 64).unwrap();
        let inner = HeapLedger::new_local(4096, 64).unwrap();
        let initial = outer.used_bytes();
        outer.with_local_counts(|| {
            let _charge = HeapCharge::new(&outer, 57).unwrap();
            inner.with_local_counts(|| {
                let _other = HeapCharge::new(&inner, 99).unwrap();
                assert!(!inner.needs_local_counts());
                assert!(outer.needs_local_counts());
            });
            assert_eq!(outer.used_bytes(), initial + 57);
        });
        assert_eq!(outer.used_bytes(), initial);
    }

    #[test]
    fn a_parked_engine_keeps_its_cap_and_releases() {
        let outer = HeapLedger::new_local(4096, 64).unwrap();
        let inner = HeapLedger::new_local(4096, 64).unwrap();
        let initial = outer.used_bytes();
        let room = outer.limit_bytes() - outer.reserve_bytes() - initial;
        outer.with_local_counts(|| {
            let charge = HeapCharge::new(&outer, room).unwrap();
            inner.with_local_counts(|| {
                assert_eq!(HeapCharge::new(&outer, 1).unwrap_err(), AllocError::Limit);
                std::thread::spawn(move || {
                    let mut charge = charge;
                    charge.resize(64).unwrap();
                    assert_eq!(charge.resize(65), Err(AllocError::Limit));
                })
                .join()
                .unwrap();
                outer.fold_releases();
                assert_eq!(outer.used_bytes(), initial);
                let charge = HeapCharge::new(&outer, room).unwrap();
                let stopped = std::panic::catch_unwind(|| {
                    outer.with_local_counts(|| {
                        assert_eq!(outer.used_bytes(), initial + room);
                        panic!("stop the re-entered engine");
                    });
                });
                assert!(stopped.is_err());
                assert!(!inner.needs_local_counts());
                assert_eq!(outer.used_bytes(), initial + room);
                drop(charge);
            });
            assert_eq!(outer.used_bytes(), initial);
        });
    }

    #[test]
    fn active_charges_see_failpoints_set_before_and_during_entry() {
        let owner = HeapLedger::new_local(4096, 64).unwrap();
        let inner = HeapLedger::new_local(4096, 64).unwrap();
        owner.fail_after(Some(1));
        owner.with_local_counts(|| {
            assert_eq!(owner.charge_bytes(0), Ok(()));
            assert_eq!(owner.charge(1, true), Ok(()));
            assert_eq!(owner.charge_bytes(1), Ok(()));
            assert_eq!(owner.charge_bytes(1), Err(AllocError::Failpoint));
            assert_eq!(owner.charge_bytes(1), Ok(()));
            inner.with_local_counts(|| owner.fail_after(Some(0)));
            assert_eq!(owner.charge_bytes(1), Err(AllocError::Failpoint));
            owner.fail_after(Some(0));
            owner.fail_after(None);
            assert_eq!(owner.charge_bytes(1), Ok(()));
            owner.release_bytes(4);
        });
    }

    #[test]
    fn an_entry_above_the_ordinary_limit_keeps_the_emergency_reserve() {
        let ledger = HeapLedger::new_local(4096, 64).unwrap();
        let room = ledger.limit_bytes() - ledger.reserve_bytes() - ledger.used_bytes();
        ledger.charge_bytes(room).unwrap();
        ledger.charge(20, true).unwrap();
        ledger.with_local_counts(|| {
            ledger.release_bytes(10);
            assert_eq!(ledger.charge_bytes(10), Err(AllocError::Limit));
        });
        ledger.release_bytes(room + 10);
    }

    #[test]
    fn a_shared_charge_can_grow_outside_an_engine() {
        let ledger = HeapLedger::new(4096, 64).unwrap();
        let initial = ledger.used_bytes();
        let mut charge = HeapCharge::new(&ledger, 128).unwrap();
        let charge = std::thread::spawn(move || {
            charge.resize(256).unwrap();
            charge
        })
        .join()
        .unwrap();
        assert_eq!(ledger.used_bytes(), initial + 256);
        drop(charge);
        assert_eq!(ledger.used_bytes(), initial);
    }

    #[test]
    fn threads_sharing_a_ledger_never_pass_its_cap_together() {
        let ledger = HeapLedger::new(64 * 1024, 1024).unwrap();
        let base = ledger.used_bytes();
        let room = ledger.limit_bytes() - ledger.reserve_bytes() - base;
        let filling = std::sync::Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (ledger, filling) = (ledger.clone(), filling.clone());
                std::thread::spawn(move || {
                    for _ in 0..20_000 {
                        ledger.charge_bytes(3).unwrap();
                        ledger.release_bytes(3);
                    }
                    filling.wait();
                    let mut held = 0;
                    while ledger.charge_bytes(8).is_ok() {
                        held += 8;
                    }
                    held
                })
            })
            .collect();
        let held: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
        assert_eq!(ledger.used_bytes(), base + held);
        assert!(room - held < 8, "{held} of {room} bytes charged");
        assert!(ledger.peak_bytes() <= ledger.limit_bytes() - ledger.reserve_bytes());
        ledger.release_bytes(held);
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn a_deque_charges_its_buffer_and_keeps_order_across_wraps() {
        let ledger = HeapLedger::new(4096, 64).unwrap();
        let base = ledger.used_bytes();
        {
            let mut queue = TrackedDeque::<u64>::new();
            queue.try_reserve(&ledger, 8).unwrap();
            assert_eq!(queue.capacity(), 8);
            assert_eq!(ledger.used_bytes(), base + 64);
            for value in 0..6 {
                queue.push_reserved(value);
            }
            assert_eq!(queue.pop_front(), Some(0));
            assert_eq!(queue.pop_front(), Some(1));
            // These wrap around the end of the buffer.
            for value in 6..10 {
                queue.push_reserved(value);
            }
            assert_eq!(queue.len(), 8);
            assert_eq!(ledger.used_bytes(), base + 64);
            queue.push(&ledger, 10).unwrap();
            assert_eq!(queue.capacity(), 16);
            assert_eq!(ledger.used_bytes(), base + 128);
            assert_eq!(ledger.peak_bytes(), base + 64 + 128);
            assert_eq!(queue[0], 2);
            assert!(queue.iter().copied().eq(2..11));
            while queue.pop_front().is_some() {}
            assert_eq!(ledger.used_bytes(), base + 128);
        }
        assert_eq!(ledger.used_bytes(), base);
    }

    #[test]
    fn a_deque_grows_into_the_room_left_when_doubling_cannot_fit() {
        let ledger = HeapLedger::new(1024, 32).unwrap();
        let base = ledger.used_bytes();
        let mut queue = TrackedDeque::<u64>::new();
        queue.try_reserve(&ledger, 50).unwrap();
        for value in 0..50 {
            queue.push_reserved(value);
        }
        let before = ledger.used_bytes();
        let capacity = (ledger.limit_bytes() - ledger.reserve_bytes() - before) / size_of::<u64>();
        assert!((51..100).contains(&capacity));
        queue.push(&ledger, 50).unwrap();
        assert_eq!(queue.capacity(), capacity);
        assert!(queue.iter().copied().eq(0..51));
        assert_eq!(ledger.used_bytes(), base + capacity * size_of::<u64>());
        ledger.fail_after(Some(0));
        let full = queue.capacity() - queue.len();
        assert_eq!(
            queue.try_reserve(&ledger, full + 1),
            Err(AllocError::Failpoint)
        );
        assert_eq!(queue.capacity(), capacity);
        assert!(queue.iter().copied().eq(0..51));
    }

    #[test]
    fn failures_leave_capacity_and_contents_unchanged() {
        let ledger = HeapLedger::new(256, 32).unwrap();
        let mut buf = TrackedVec::<u64>::new();
        buf.try_reserve_exact(&ledger, 8).unwrap();
        buf.push_reserved(42);
        let before = ledger.used_bytes();
        assert_eq!(buf.try_reserve_exact(&ledger, 20), Err(AllocError::Limit));
        ledger.fail_after(Some(0));
        assert_eq!(
            buf.try_reserve_exact(&ledger, 8),
            Err(AllocError::Failpoint)
        );
        assert_eq!(buf.capacity(), 8);
        assert_eq!(&*buf, &[42]);
        assert_eq!(ledger.used_bytes(), before);
        assert!(ledger.peak_bytes() <= ledger.limit_bytes());
    }
}
