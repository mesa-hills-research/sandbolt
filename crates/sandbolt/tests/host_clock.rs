//! A host that fixes the time and the random numbers a script sees, so its
//! runs repeat.

#![deny(unsafe_code)]

use std::time::{Duration, UNIX_EPOCH};

use sandbolt::{EngineLimits, EvalOptions, JsEngine};

fn fixed_engine() -> JsEngine {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let noon = UNIX_EPOCH + Duration::from_secs(1_767_268_800);
    engine.set_clock(Some(Box::new(move || noon)));
    engine.set_time_zone("UTC").unwrap();
    let mut state = 7_u64;
    engine.set_random_source(Some(Box::new(move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state
    })));
    engine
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
