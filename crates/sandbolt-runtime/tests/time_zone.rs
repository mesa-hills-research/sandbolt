use sandbolt_runtime::internal::EngineLimits;
use sandbolt_runtime::internal::api::{EvalOptions, JsEngine, TimeZoneError};

fn eval(engine: &mut JsEngine, js: &str) -> f64 {
    engine
        .eval_to_string(js, EvalOptions::default())
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn date_reads_the_default_time_zone_from_its_engine() {
    let mut east = JsEngine::new(EngineLimits::default()).unwrap();
    let mut west = JsEngine::new(EngineLimits::default()).unwrap();
    let platform = eval(&mut east, "new Date(0).getTimezoneOffset()");
    east.set_time_zone("+05:45").unwrap();
    west.set_time_zone("-08:00").unwrap();
    assert_eq!(eval(&mut east, "new Date(0).getTimezoneOffset()"), -345.0);
    assert_eq!(eval(&mut west, "new Date(0).getTimezoneOffset()"), 480.0);
    assert_eq!(
        eval(&mut east, "new Date(1970, 0, 1).getTime()"),
        -20_700_000.0
    );
    assert_eq!(
        eval(&mut west, "Date.parse('1970-01-01T00:00')"),
        28_800_000.0
    );
    for name in [
        "/etc/localtime",
        "Europe/../UTC",
        "../UTC",
        "Europe//Paris",
        "Europe\\Paris",
        "+25:00",
        "+00:00:01",
    ] {
        assert_eq!(
            east.set_time_zone(name),
            Err(TimeZoneError::InvalidIdentifier),
            "{name}"
        );
    }
    assert_eq!(
        east.set_time_zone("Example/Missing"),
        Err(TimeZoneError::Unavailable)
    );
    assert_eq!(eval(&mut east, "new Date(0).getTimezoneOffset()"), -345.0);
    east.clear_time_zone();
    assert_eq!(eval(&mut east, "new Date(0).getTimezoneOffset()"), platform);
}

#[test]
fn default_zone_memory_is_charged_and_a_failed_change_keeps_the_old_zone() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_time_zone("+05:45").unwrap();
    let used = engine.heap_bytes();
    engine.runtime().heap().ledger.fail_after(Some(0));
    assert_eq!(
        engine.set_time_zone("America/New_York"),
        Err(TimeZoneError::HeapLimit)
    );
    assert_eq!(engine.heap_bytes(), used);
    let zone = engine
        .eval_to_string("Temporal.Now.timeZoneId()", EvalOptions::default())
        .unwrap();
    assert_eq!(zone, "+05:45");
    let used = engine.heap_bytes();
    engine.set_time_zone("America/New_York").unwrap();
    assert!(engine.heap_bytes() > used);
    engine.clear_time_zone();
    assert_eq!(engine.heap_bytes(), used);
}

#[test]
fn now_uses_the_engines_default_zone_unless_a_zone_is_given() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_time_zone("+05:45").unwrap();
    let zone = engine.eval_to_string("[Temporal.Now.timeZoneId(), Temporal.Now.zonedDateTimeISO().timeZoneId, Temporal.Now.zonedDateTimeISO('utc').timeZoneId].join(',')", EvalOptions::default()).unwrap();
    assert_eq!(zone, "+05:45,+05:45,UTC");
}

#[test]
fn zoned_date_time_walks_transitions_without_rounding_away_offset_seconds() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine
        .eval_to_string(
            r#"
        const paris = Temporal.ZonedDateTime.from('1890-01-01T00:00+00:09[Europe/Paris]');
        const ny = Temporal.ZonedDateTime.from('2024-03-10T00:00[America/New_York]');
        const at = ny.getTimeZoneTransition('next');
        const justAfter = at.add({ nanoseconds: 1 });
        [paris.offset, at.toInstant(), justAfter.getTimeZoneTransition('previous').equals(at),
         at.getTimeZoneTransition('previous').equals(at), ny.hoursInDay, ny.add({ days: 1 }).hour,
         ny.add({ hours: 24 }).hour].join(',');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(result, "+00:09:21,2024-03-10T07:00:00Z,true,false,23,0,1");
}

#[test]
fn zoned_fields_use_the_calendar_slot_of_a_plain_year_month() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(r#"
        const fields = new Temporal.PlainYearMonth(2024, 1);
        fields.day = 2;
        fields.timeZone = 'UTC';
        Object.defineProperty(fields, 'calendar', { get() { throw Error('unexpected calendar read'); } });
        Temporal.ZonedDateTime.from(fields).toString();
    "#, EvalOptions::default()).unwrap();
    assert_eq!(result, "2024-01-02T00:00:00+00:00[UTC]");
}

#[test]
fn relative_duration_uses_the_length_of_a_day_in_its_zone() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(r#"
        const relativeTo = '2024-03-10T00:00[America/New_York]';
        const day = Temporal.Duration.from('P1D');
        const half = Temporal.Duration.from('PT11H30M');
        [day.total({unit:'hours', relativeTo}), Temporal.Duration.compare(day, 'PT23H', {relativeTo}),
         half.total({unit:'days', relativeTo}),
         half.round({smallestUnit:'days', relativeTo}).toString()].join(',');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(result, "23,0,0.5,P1D");
}

#[test]
fn named_links_keep_their_names_and_compare_by_primary_zone() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(r#"
        const pair = (a, b) => new Temporal.ZonedDateTime(0n, a).equals(new Temporal.ZonedDateTime(0n, b));
        [new Temporal.ZonedDateTime(0n, 'us/eastern').timeZoneId, pair('US/Eastern', 'America/New_York'),
         new Temporal.ZonedDateTime(0n, 'etc/gmt').timeZoneId, pair('Etc/GMT', 'UTC'),
         pair('Europe/Bratislava', 'Europe/Prague')].join(',');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(result, "US/Eastern,true,Etc/GMT,true,false");
}

#[test]
fn date_uses_second_resolution_and_the_future_rule() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_time_zone("europe/paris").unwrap();
    assert_eq!(
        eval(&mut engine, "new Date('1890-01-01T00:00Z').getSeconds()"),
        21.0
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Date('1890-01-01T00:00Z').getTimezoneOffset()"
        ),
        -9.35
    );
    engine.set_time_zone("UTC").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            "Object.is(new Date(0).getTimezoneOffset(), 0) ? 1 : 0"
        ),
        1.0
    );
    engine.set_time_zone("America/New_York").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            "new Date('2050-03-13T07:00Z').getTimezoneOffset()"
        ),
        240.0
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Date('2050-03-13T06:59Z').getTimezoneOffset()"
        ),
        300.0
    );
    assert_eq!(
        eval(&mut engine, "new Date(2050, 2, 13, 2, 30).getHours()"),
        3.0
    );
}
