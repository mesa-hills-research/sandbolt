use std::time::{Duration, SystemTime};

/// The engine's source of wall time and monotonic time. Pass a clock to
/// [`EngineBuilder::clock`](super::EngineBuilder::clock) for repeatable
/// runs or to supply the time on a target without a system clock.
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
/// use std::time::{Duration, SystemTime, UNIX_EPOCH};
///
/// use sandbolt_runtime::embed::{Clock, Engine};
///
/// /// Counts milliseconds added by the host since a fixed instant.
/// #[derive(Clone, Default)]
/// struct Steps(Arc<AtomicU64>);
///
/// impl Clock for Steps {
///     fn system_time(&mut self) -> SystemTime {
///         UNIX_EPOCH + Duration::from_secs(1_700_000_000) + self.monotonic()
///     }
///     fn monotonic(&mut self) -> Duration {
///         Duration::from_millis(self.0.load(Relaxed))
///     }
/// }
///
/// let clock = Steps::default();
/// let mut engine = Engine::builder().clock(clock.clone()).build().unwrap();
/// clock.0.fetch_add(1500, Relaxed);
/// let read = engine.eval_to_string("[Date.now(), performance.now()].join()");
/// assert_eq!(read.unwrap(), "1700000001500,1500");
/// ```
pub trait Clock: Send + 'static {
    /// Returns the current wall time for `Date`, `Temporal.Now`, the
    /// default date of `Intl.DateTimeFormat`, and `performance.timeOrigin`.
    fn system_time(&mut self) -> SystemTime;

    /// Returns the elapsed time since an origin chosen by the clock. The
    /// engine uses this for `performance.now`, timeouts in `Atomics.wait`
    /// and `Atomics.waitAsync`, and the engine's deadline. The engine keeps
    /// its own time monotonic even if this clock moves backwards.
    fn monotonic(&mut self) -> Duration;
}

/// The engine's default clock. It uses the system clocks. This type is
/// unavailable on wasm32-unknown-unknown because the target lacks system
/// clocks.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
impl Clock for SystemClock {
    fn system_time(&mut self) -> SystemTime {
        StdClock.system_time()
    }

    fn monotonic(&mut self) -> Duration {
        StdClock.monotonic()
    }
}

/// A clock that stands still at one instant, for a host that wants scripts
/// to see no time pass. `performance.now` stays at 0, and a positive
/// timeout or deadline never comes, while a zero one comes at once.
///
/// ```
/// use std::time::{Duration, UNIX_EPOCH};
///
/// use sandbolt_runtime::embed::{Engine, FixedClock};
///
/// let noon = UNIX_EPOCH + Duration::from_secs(1_767_268_800);
/// let mut engine = Engine::builder().clock(FixedClock::new(noon)).build().unwrap();
/// let read = engine.eval_to_string("[Date.now(), performance.now()].join()");
/// assert_eq!(read.unwrap(), "1767268800000,0");
/// ```
#[derive(Clone, Copy, Debug)]
pub struct FixedClock(SystemTime);

impl FixedClock {
    /// A clock that always reads `time`.
    pub fn new(time: SystemTime) -> Self {
        Self(time)
    }
}

impl Clock for FixedClock {
    fn system_time(&mut self) -> SystemTime {
        self.0
    }

    fn monotonic(&mut self) -> Duration {
        Duration::ZERO
    }
}

/// The standard library's clocks, which an engine reads when the host gave
/// none. On wasm32-unknown-unknown, reading them panics, so an engine there
/// starts only with a clock of the host's.
pub(crate) struct StdClock;

impl Clock for StdClock {
    fn system_time(&mut self) -> SystemTime {
        SystemTime::now()
    }

    fn monotonic(&mut self) -> Duration {
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        ORIGIN.get_or_init(std::time::Instant::now).elapsed()
    }
}
