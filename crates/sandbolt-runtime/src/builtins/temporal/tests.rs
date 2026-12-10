use crate::EngineLimits;
use crate::api::{EvalOptions, JsEngine};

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
