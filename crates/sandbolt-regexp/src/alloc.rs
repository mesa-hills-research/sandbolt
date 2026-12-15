use crate::{RegExpError, RegExpHost};
use std::mem::size_of;

type Result<T> = std::result::Result<T, RegExpError>;
/// Steps of compiling, checking, or lowering a pattern between polls.
const STEPS_PER_POLL: u32 = 1024;

pub(crate) struct Budget<'a> {
    pub(crate) host: &'a mut dyn RegExpHost,
    charged: usize,
    steps: u32,
    hash_seed: Option<u64>,
}

impl<'a> Budget<'a> {
    pub(crate) fn new(host: &'a mut dyn RegExpHost) -> Self {
        Self {
            host,
            charged: 0,
            steps: 0,
            hash_seed: None,
        }
    }

    /// The seed of this compile's tables, which the host gives the first
    /// time one is needed.
    pub(crate) fn hash_seed(&mut self) -> u64 {
        if let Some(seed) = self.hash_seed {
            return seed;
        }
        let seed = self.host.hash_seed();
        self.hash_seed = Some(seed);
        seed
    }

    /// Counts one step of work that grows with the pattern, and asks the host
    /// whether to stop every `STEPS_PER_POLL` steps.
    #[inline]
    pub(crate) fn step(&mut self) -> Result<()> {
        self.steps(1)
    }

    /// Counts `n` steps of work done at once, such as the elements a set
    /// operation reads or every 64 bytes of code it moves, so a poll comes
    /// in proportion to the time spent and not to the tokens read.
    #[inline]
    pub(crate) fn steps(&mut self, n: usize) -> Result<()> {
        let total = (self.steps as usize).saturating_add(n);
        if total < STEPS_PER_POLL as usize {
            self.steps = total as u32;
            return Ok(());
        }
        self.steps = 0;
        if self.host.poll_interrupt() {
            Err(RegExpError::Interrupted)
        } else {
            Ok(())
        }
    }

    /// Counts the steps of moving `bytes` bytes of code.
    #[inline]
    pub(crate) fn moved(&mut self, bytes: usize) -> Result<()> {
        self.steps(bytes / 64)
    }

    pub(crate) fn charge(&mut self, bytes: usize) -> Result<()> {
        let total = self
            .charged
            .checked_add(bytes)
            .ok_or(RegExpError::OutOfMemory)?;
        if bytes != 0 {
            self.host.charge(bytes)?;
        }
        self.charged = total;
        Ok(())
    }

    /// The bytes charged and not yet released.
    #[cfg(test)]
    pub(crate) fn charged(&self) -> usize {
        self.charged
    }

    pub(crate) fn release(&mut self, bytes: usize) {
        if bytes != 0 {
            self.host.release(bytes);
        }
        self.charged -= bytes;
    }

    pub(crate) fn reserve<T>(&mut self, vec: &mut Vec<T>, additional: usize) -> Result<()> {
        let need = vec
            .len()
            .checked_add(additional)
            .ok_or(RegExpError::OutOfMemory)?;
        let old = vec.capacity();
        if need <= old || size_of::<T>() == 0 {
            return Ok(());
        }
        let target = need.max(old + old / 2).max(4);
        let bytes = (target - old)
            .checked_mul(size_of::<T>())
            .ok_or(RegExpError::OutOfMemory)?;
        self.charge(bytes)?;
        if vec.try_reserve_exact(target - vec.len()).is_err() {
            self.release(bytes);
            return Err(RegExpError::OutOfMemory);
        }
        Ok(())
    }

    pub(crate) fn push<T>(&mut self, vec: &mut Vec<T>, value: T) -> Result<()> {
        self.reserve(vec, 1)?;
        vec.push(value);
        Ok(())
    }

    pub(crate) fn extend<T: Copy>(&mut self, vec: &mut Vec<T>, values: &[T]) -> Result<()> {
        self.reserve(vec, values.len())?;
        vec.extend_from_slice(values);
        Ok(())
    }

    pub(crate) fn free<T>(&mut self, vec: Vec<T>) {
        let bytes = vec.capacity().saturating_mul(size_of::<T>());
        drop(vec);
        self.release(bytes);
    }
}

impl Drop for Budget<'_> {
    fn drop(&mut self) {
        if self.charged != 0 {
            self.host.release(self.charged);
        }
    }
}
