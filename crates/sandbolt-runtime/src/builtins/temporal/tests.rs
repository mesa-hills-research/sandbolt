use crate::EngineLimits;
use crate::api::{EvalOptions, JsEngine};
use crate::builtins::time_zone::primary_identifiers;

fn eval(source: &str) -> String {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap_or_else(|error| panic!("{source}: {error:?}"))
}

// Pacific/Apia went from 2011-12-29 to 2011-12-31, and Asia/Manila from 1844-12-30 to 1845-01-01.
const SKIPPED_DAYS: &str = "
    const zoned = text => Temporal.ZonedDateTime.from(text);
    const show = call => { try { return String(call()); } catch (e) { return e.name; } };
    const noon = zoned('2011-12-31T12:00:00[Pacific/Apia]');
    const midnight = zoned('2011-12-31T00:00:00[Pacific/Apia]');
    const manilaNoon = zoned('1845-01-01T12:00:00+08:04[Asia/Manila]');
    const manilaMidnight = zoned('1845-01-01T00:00:00+08:04[Asia/Manila]');
    const back = Temporal.Duration.from({ hours: -12 });
";

#[test]
fn rounding_back_across_a_skipped_day_throws_a_range_error() {
    let source = format!(
        "{SKIPPED_DAYS}
        [() => noon.since(midnight, {{ smallestUnit: 'days' }}),
         () => noon.since(midnight, {{ smallestUnit: 'days', roundingMode: 'halfExpand' }}),
         () => noon.until(midnight, {{ smallestUnit: 'days', roundingMode: 'ceil' }}),
         () => noon.until(midnight, {{ largestUnit: 'months', smallestUnit: 'days' }}),
         () => back.total({{ unit: 'days', relativeTo: '2011-12-31T12:00[Pacific/Apia]' }}),
         () => back.round({{ smallestUnit: 'days', relativeTo: noon }}),
         () => back.round({{ largestUnit: 'months', smallestUnit: 'days', relativeTo: noon }}),
         () => manilaNoon.since(manilaMidnight,
             {{ largestUnit: 'months', smallestUnit: 'days', roundingMode: 'ceil' }}),
        ].map(show).join()"
    );
    assert_eq!(eval(&source), ["RangeError"; 8].join(","));
}

#[test]
fn whole_days_and_forward_rounding_next_to_a_skipped_day_keep_their_results() {
    let source = format!(
        "{SKIPPED_DAYS}
        const after = zoned('2012-01-01T12:00:00+14:00[Pacific/Apia]');
        const day = Temporal.Duration.from({{ days: -1 }});
        const before = zoned('2011-12-29T12:00[Pacific/Apia]');
        [() => day.round({{ smallestUnit: 'days', relativeTo: after }}),
         () => day.total({{ unit: 'days', relativeTo: after }}),
         () => after.until(after.add(day), {{ smallestUnit: 'days' }}),
         () => midnight.until(noon, {{ smallestUnit: 'days', roundingMode: 'ceil' }}),
         () => Temporal.Duration.from({{ hours: 25 }}).total({{ unit: 'days', relativeTo: before }}),
         () => Temporal.Duration.from({{ hours: 48 }}).total({{ unit: 'days', relativeTo: before }}),
         () => noon.round({{ smallestUnit: 'day' }}),
        ].map(show).join()"
    );
    assert_eq!(
        eval(&source),
        "-P1D,-1,-P1D,P1D,2.0416666666666665,3,2012-01-01T00:00:00+14:00[Pacific/Apia]"
    );
}

// The last transition the time zone data lists explicitly is in 2086, in Asia/Gaza and
// Asia/Hebron. Later ones repeat each zone's yearly rule.
const SWEEP_END_YEAR: u32 = 2087;

// Sweeps every zone `Intl.supportedValuesOf('timeZone')` lists with zone_sweep.js and returns how
// many transitions it swept with its summary. The transitions it printed show on a failure.
fn zone_sweep(day_jumps_only: bool) -> (usize, String) {
    let zones: Vec<String> = primary_identifiers().map(|id| format!("'{id}'")).collect();
    let source = format!(
        "const print = console.log;\n\
         const zones = [{}], endYear = {SWEEP_END_YEAR}, dayJumpsOnly = {day_jumps_only};\n{}",
        zones.join(","),
        include_str!("zone_sweep.js"),
    );
    let mut engine = crate::embed::Engine::builder()
        .console(|_, line| println!("{line}"))
        .build()
        .unwrap();
    // Collecting at each allocation would make a sweep this long take hours.
    #[cfg(feature = "gc_stress")]
    engine.0.runtime_mut().set_gc_stress_interval(usize::MAX);
    let summary = engine
        .eval_to_string(source)
        .unwrap_or_else(|error| panic!("{error:?}"));
    let swept = summary
        .split(", ")
        .nth(1)
        .and_then(|part| part.split(' ').next());
    (swept.unwrap().parse().unwrap(), summary)
}

#[test]
fn rounding_around_each_skipped_or_repeated_day_returns_or_throws_a_range_error() {
    let (swept, summary) = zone_sweep(true);
    // Pacific/Apia repeated 1892-07-04 and skipped 2011-12-30.
    assert!(swept >= 2, "{summary}");
}

#[test]
#[ignore = "sweeps every transition, which takes minutes in a release build"]
fn rounding_around_every_transition_returns_or_throws_a_range_error() {
    let (swept, summary) = zone_sweep(false);
    assert!(swept >= 2, "{summary}");
    eprintln!("{summary}");
}
