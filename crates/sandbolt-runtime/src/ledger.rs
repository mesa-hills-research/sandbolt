use std::cell::Cell;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicUsize};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllocError {
    Limit,
    Failpoint,
    Allocator,
}

pub type AllocResult<T> = Result<T, AllocError>;

/// The failpoint countdown when no failpoint is armed.
const DISARMED: usize = usize::MAX;

/// The counts behind a ledger. `used_bytes` includes live charges and any
/// credit reserved for a running engine. Shared ledgers charge exact amounts.
/// Dedicated engines reserve a batch at a time, then account for its use on
/// the running thread. Either path reserves from the same capped counter.
#[derive(Debug)]
struct Account {
    used_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
    limit_bytes: usize,
    gc_threshold: AtomicUsize,
    gc_allocated: AtomicUsize,
    reserve_bytes: usize,
    failpoint_countdown: AtomicUsize,
    local_credit: AtomicBool,
}

const CREDIT_CHUNK: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct Credit {
    account: usize,
    available: usize,
    observed_used: usize,
    peak: usize,
    exact: bool,
}

const NO_CREDIT: Credit = Credit {
    account: 0,
    available: 0,
    observed_used: 0,
    peak: 0,
    exact: true,
};

thread_local! {
    // The active entry holds the account alive. Nested entries save the old
    // credit and return their own unused credit before restoring it.
    static CREDIT: Cell<Credit> = const { Cell::new(NO_CREDIT) };
}

impl Account {
    #[inline]
    fn id(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    fn flush(&self, credit: &mut Credit) {
        let available = std::mem::take(&mut credit.available);
        let reserved = if available == 0 {
            self.used_bytes.load(Relaxed)
        } else {
            self.used_bytes.fetch_sub(available, Relaxed)
        };
        credit.observed_used = reserved - available;
        if credit.peak > self.peak_bytes.load(Relaxed) {
            self.peak_bytes.fetch_max(credit.peak, Relaxed);
        }
        credit.peak = credit.observed_used;
    }

    fn suspend_local_credit(&self) {
        let mut credit = CREDIT.get();
        if credit.account == self.id() && !credit.exact {
            self.flush(&mut credit);
            credit.exact = true;
            CREDIT.set(credit);
        }
    }

    #[inline]
    fn charge_local(&self, bytes: usize, limit: usize) -> Option<AllocResult<()>> {
        let mut credit = CREDIT.get();
        if credit.account != self.id() || credit.exact {
            return None;
        }
        if credit.available < bytes {
            let shortage = bytes - credit.available;
            let batch = CREDIT_CHUNK.min(limit / 64);
            let mut refill = 0;
            let previous = self.used_bytes.fetch_update(Relaxed, Relaxed, |reserved| {
                let free = limit.saturating_sub(reserved);
                refill = free.min(shortage.max(batch));
                (refill >= shortage).then(|| reserved + refill)
            });
            let Ok(previous) = previous else {
                return Some(Err(AllocError::Limit));
            };
            credit.observed_used = previous - credit.available;
            credit.available += refill;
        }
        credit.available -= bytes;
        credit.observed_used = credit.observed_used.saturating_add(bytes);
        credit.peak = credit.peak.max(credit.observed_used);
        CREDIT.set(credit);
        Some(Ok(()))
    }
}

struct RestoreCredit<'a> {
    account: &'a Account,
    previous: Credit,
}

impl Drop for RestoreCredit<'_> {
    fn drop(&mut self) {
        let mut credit = CREDIT.replace(self.previous);
        debug_assert_eq!(credit.account, self.account.id());
        self.account.flush(&mut credit);
    }
}

#[derive(Clone, Debug)]
pub struct HeapLedger(Arc<Account>);

impl HeapLedger {
    pub fn new(limit_bytes: usize, reserve_bytes: usize) -> AllocResult<Self> {
        Self::new_inner(limit_bytes, reserve_bytes, false)
    }

    pub(crate) fn new_local(limit_bytes: usize, reserve_bytes: usize) -> AllocResult<Self> {
        Self::new_inner(limit_bytes, reserve_bytes, true)
    }

    fn new_inner(
        limit_bytes: usize,
        reserve_bytes: usize,
        local_credit: bool,
    ) -> AllocResult<Self> {
        let used_bytes = size_of::<Account>() + 2 * size_of::<usize>();
        if used_bytes > limit_bytes.saturating_sub(reserve_bytes) {
            return Err(AllocError::Limit);
        }
        Ok(Self(Arc::new(Account {
            used_bytes: AtomicUsize::new(used_bytes),
            peak_bytes: AtomicUsize::new(used_bytes),
            limit_bytes,
            gc_threshold: AtomicUsize::new((limit_bytes - reserve_bytes).min(2 * 1024 * 1024)),
            gc_allocated: AtomicUsize::new(used_bytes),
            reserve_bytes,
            failpoint_countdown: AtomicUsize::new(DISARMED),
            local_credit: AtomicBool::new(local_credit),
        })))
    }

    pub(crate) fn share(&self) {
        self.0.local_credit.store(false, Relaxed);
        self.0.suspend_local_credit();
    }

    pub(crate) fn with_local_credit<R>(&self, run: impl FnOnce() -> R) -> R {
        let account = &*self.0;
        if !account.local_credit.load(Relaxed) || CREDIT.get().account == account.id() {
            return run();
        }
        let used = account.used_bytes.load(Relaxed);
        if used > account.limit_bytes - account.reserve_bytes {
            // Existing emergency allocations must not become ordinary credit.
            return run();
        }
        let _restore = RestoreCredit {
            account,
            previous: CREDIT.replace(Credit {
                account: account.id(),
                available: 0,
                observed_used: used,
                peak: used,
                exact: false,
            }),
        };
        run()
    }

    /// Returns unused capacity and includes releases made on another thread.
    pub(crate) fn flush_local_credit(&self) {
        let mut credit = CREDIT.get();
        if credit.account == self.0.id() {
            self.0.flush(&mut credit);
            CREDIT.set(credit);
        }
    }

    pub(crate) fn same_account(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn used_bytes(&self) -> usize {
        let credit = CREDIT.get();
        if credit.account == self.0.id() && !credit.exact {
            credit.observed_used
        } else {
            self.0.used_bytes.load(Relaxed)
        }
    }
    pub fn peak_bytes(&self) -> usize {
        let stored = self.0.peak_bytes.load(Relaxed);
        let credit = CREDIT.get();
        if credit.account == self.0.id() && !credit.exact {
            stored.max(credit.peak)
        } else {
            stored
        }
    }
    pub fn limit_bytes(&self) -> usize {
        self.0.limit_bytes
    }
    pub fn reserve_bytes(&self) -> usize {
        self.0.reserve_bytes
    }
    pub fn gc_threshold(&self) -> usize {
        self.0.gc_threshold.load(Relaxed)
    }
    pub fn set_gc_threshold(&self, bytes: usize) {
        self.0.gc_threshold.store(bytes, Relaxed);
    }
    #[inline]
    pub(crate) fn gc_allocated(&self) -> usize {
        self.0.gc_allocated.load(Relaxed)
    }
    #[inline]
    pub(crate) fn reset_gc_allocated(&self, baseline: usize) {
        self.0.gc_allocated.store(baseline, Relaxed);
    }
    #[inline]
    pub(crate) fn note_slot_allocation(&self, bytes: usize) {
        let allocated = &self.0.gc_allocated;
        allocated.store(allocated.load(Relaxed).saturating_add(bytes), Relaxed);
    }
    /// Fails the charge after `successful_charges` more succeed, once.
    pub fn fail_after(&self, successful_charges: Option<usize>) {
        let countdown = successful_charges.map_or(DISARMED, |n| n.min(DISARMED - 1));
        self.0.failpoint_countdown.store(countdown, Relaxed);
    }
    pub fn failpoint_armed(&self) -> bool {
        self.0.failpoint_countdown.load(Relaxed) != DISARMED
    }

    pub fn charge_bytes(&self, bytes: usize) -> AllocResult<()> {
        self.charge(bytes, false)
    }

    pub(crate) fn charge(&self, bytes: usize, emergency: bool) -> AllocResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        let account = &*self.0;
        let countdown = if emergency {
            DISARMED
        } else {
            account.failpoint_countdown.load(Relaxed)
        };
        if countdown == 0 {
            account.failpoint_countdown.store(DISARMED, Relaxed);
            return Err(AllocError::Failpoint);
        }
        let limit = if emergency {
            account.limit_bytes
        } else {
            account.limit_bytes - account.reserve_bytes
        };
        if emergency {
            // Do not recycle the emergency reserve into ordinary credit.
            account.suspend_local_credit();
        } else if let Some(result) = account.charge_local(bytes, limit) {
            result?;
            if countdown != DISARMED {
                account.failpoint_countdown.store(countdown - 1, Relaxed);
            }
            return Ok(());
        }
        let used = account
            .used_bytes
            .fetch_update(Relaxed, Relaxed, |used| {
                used.checked_add(bytes).filter(|used| *used <= limit)
            })
            .map_err(|_| AllocError::Limit)?
            + bytes;
        if countdown != DISARMED {
            account.failpoint_countdown.store(countdown - 1, Relaxed);
        }
        if used > account.peak_bytes.load(Relaxed) {
            account.peak_bytes.fetch_max(used, Relaxed);
        }
        Ok(())
    }

    pub fn release_bytes(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut credit = CREDIT.get();
        if credit.account == self.0.id() && !credit.exact {
            credit.available += bytes;
            credit.observed_used = credit.observed_used.saturating_sub(bytes);
            CREDIT.set(credit);
            return;
        }
        let previous = self.0.used_bytes.fetch_sub(bytes, Relaxed);
        assert!(previous >= bytes, "heap charge underflow");
    }
}

/// Bytes charged against a heap's cap, released when the charge is dropped.
///
/// Host data that owns memory outside the engine, such as a `Vec`'s buffer,
/// holds one so that memory counts toward the cap for as long as it lives.
#[derive(Debug)]
pub struct HeapCharge {
    ledger: HeapLedger,
    bytes: usize,
}

impl HeapCharge {
    /// Charges `bytes`, without collecting first. `ExecCtx::charge_bytes`
    /// collects and retries once when the cap is reached.
    pub fn new(ledger: &HeapLedger, bytes: usize) -> AllocResult<Self> {
        ledger.charge_bytes(bytes)?;
        Ok(Self {
            ledger: ledger.clone(),
            bytes,
        })
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Grows or shrinks the charge to `bytes`. Growth past the cap fails and
    /// leaves the charge as it was. It doesn't collect, so growth that should
    /// collect first takes a charge from `ExecCtx::charge_bytes` and merges it.
    pub fn resize(&mut self, bytes: usize) -> AllocResult<()> {
        if bytes > self.bytes {
            self.ledger.charge_bytes(bytes - self.bytes)?;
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
    fn a_local_credit_refunds_the_unused_balance_after_unwind() {
        let ledger = HeapLedger::new_local(4 * CREDIT_CHUNK, 64).unwrap();
        let initial = ledger.used_bytes();
        let peak = initial + 57;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ledger.with_local_credit(|| {
                let _charge = HeapCharge::new(&ledger, 57).unwrap();
                assert_eq!(ledger.used_bytes(), peak);
                assert_eq!(ledger.peak_bytes(), peak);
                assert!(ledger.0.used_bytes.load(Relaxed) > peak);
                panic!("stop");
            });
        }));
        assert!(result.is_err());
        assert_eq!(ledger.used_bytes(), initial);
        assert_eq!(ledger.peak_bytes(), peak);
    }

    #[test]
    fn a_collection_refunds_credit_and_folds_in_a_foreign_release() {
        let ledger = HeapLedger::new_local(4 * CREDIT_CHUNK, 64).unwrap();
        let initial = ledger.used_bytes();
        let charge = HeapCharge::new(&ledger, CREDIT_CHUNK).unwrap();
        ledger.with_local_credit(|| {
            let _local = HeapCharge::new(&ledger, 42).unwrap();
            std::thread::spawn(move || drop(charge)).join().unwrap();
            ledger.flush_local_credit();
            assert_eq!(ledger.used_bytes(), initial + 42);
            assert_eq!(ledger.0.used_bytes.load(Relaxed), initial + 42);
        });
        assert_eq!(ledger.used_bytes(), initial);
    }

    #[test]
    fn sharing_an_active_ledger_refunds_its_local_credit() {
        let ledger = HeapLedger::new_local(4 * CREDIT_CHUNK, 64).unwrap();
        let initial = ledger.used_bytes();
        ledger.with_local_credit(|| {
            let _charge = HeapCharge::new(&ledger, 57).unwrap();
            ledger.share();
            assert_eq!(ledger.0.used_bytes.load(Relaxed), initial + 57);
        });
        assert_eq!(ledger.used_bytes(), initial);
    }

    #[test]
    fn an_entry_above_the_ordinary_limit_keeps_the_emergency_reserve() {
        let ledger = HeapLedger::new_local(4 * CREDIT_CHUNK, 64).unwrap();
        let room = ledger.limit_bytes() - ledger.reserve_bytes() - ledger.used_bytes();
        let _charge = HeapCharge::new(&ledger, room).unwrap();
        ledger.charge(20, true).unwrap();
        ledger.with_local_credit(|| {
            ledger.release_bytes(10);
            assert_eq!(ledger.charge_bytes(10), Err(AllocError::Limit));
        });
        ledger.release_bytes(10);
    }

    #[test]
    fn emergency_bytes_do_not_turn_into_ordinary_credit() {
        let ledger = HeapLedger::new_local(4 * CREDIT_CHUNK, 64).unwrap();
        let room = ledger.limit_bytes() - ledger.reserve_bytes() - ledger.used_bytes();
        ledger.with_local_credit(|| {
            let _charge = HeapCharge::new(&ledger, room).unwrap();
            assert_eq!(ledger.charge_bytes(1), Err(AllocError::Limit));
            ledger.charge(10, true).unwrap();
            ledger.release_bytes(10);
            assert_eq!(ledger.charge_bytes(1), Err(AllocError::Limit));
        });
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
