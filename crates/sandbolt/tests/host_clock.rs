//! A host that fixes the time and the random numbers a script sees, so its
//! runs repeat.

#![deny(unsafe_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sandbolt::{Clock, Engine, EvalOptions};

/// Noon on 1 January 2026, standing still.
struct Noon;

impl Clock for Noon {
    fn system_time(&mut self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_767_268_800)
    }
    fn monotonic(&mut self) -> Duration {
        Duration::ZERO
    }
}

fn fixed_engine() -> Engine {
    Engine::builder()
        .clock(Noon)
        .time_zone("UTC")
        .random_seed(7)
        .build()
        .unwrap()
}

#[test]
fn runs_repeat_with_a_fixed_clock_and_random_source() {
    let source = "[new Date().toISOString(), Temporal.Now.plainDateISO().toString(), \
                  Math.floor(Math.random() * 1e6), Math.floor(Math.random() * 1e6)].join(' ')";
    let first = fixed_engine().eval_to_string(source, EvalOptions::default());
    let second = fixed_engine().eval_to_string(source, EvalOptions::default());
    let first = first.unwrap();
    assert!(
        first.starts_with("2026-01-01T12:00:00.000Z 2026-01-01 "),
        "{first}"
    );
    assert_eq!(Ok(first), second);
}

#[cfg(feature = "intl-datetime")]
#[test]
fn date_time_format_defaults_to_the_host_clock() {
    let mut engine = fixed_engine();
    engine.set_locale("en-US").unwrap();
    let source =
        "new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeZone: 'UTC' }).format()";
    let text = engine.eval_to_string(source, EvalOptions::default());
    assert_eq!(text.unwrap(), "Jan 1, 2026");
}
