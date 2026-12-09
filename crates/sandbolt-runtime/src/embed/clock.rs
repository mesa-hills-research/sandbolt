use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

/// Where an engine reads the time. Give one to
/// [`EngineBuilder::clock`](super::EngineBuilder::clock) to fix the time for
/// repeatable runs, or to supply it on a target without a system clock.
///
/// ```
/// use std::time::{Duration, SystemTime, UNIX_EPOCH};
///
/// use sandbolt_runtime::embed::{Clock, Engine};
///
/// /// Starts at a fixed instant and moves a millisecond per reading.
/// struct Ticking(Duration);
///
/// impl Clock for Ticking {
///     fn system_time(&mut self) -> SystemTime {
///         self.0 += Duration::from_millis(1);
///         UNIX_EPOCH + Duration::from_secs(1_700_000_000) + self.0
///     }
///     fn monotonic(&mut self) -> Duration {
///         self.0
///     }
/// }
///
/// let mut engine = Engine::builder().clock(Ticking(Duration::ZERO)).build().unwrap();
/// let now = engine.eval_to_string("Date.now()", Default::default()).unwrap();
/// assert_eq!(now, "1700000000001");
/// ```
pub trait Clock: Send + 'static {
    /// The current wall time, for `Date`, `Temporal.Now` and the default
    /// date of `Intl.DateTimeFormat`.
    fn system_time(&mut self) -> SystemTime;

    /// The time since an origin of the clock's choosing, never going back,
    /// for measuring time rather than telling it.
    fn monotonic(&mut self) -> Duration;
}

/// The system's clocks, which an engine reads unless given another.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn system_time(&mut self) -> SystemTime {
        SystemTime::now()
    }

    fn monotonic(&mut self) -> Duration {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        ORIGIN.get_or_init(Instant::now).elapsed()
    }
}
