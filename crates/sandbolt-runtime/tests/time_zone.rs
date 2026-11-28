use sandbolt_runtime::EngineLimits;
use sandbolt_runtime::api::{EvalOptions, JsEngine, TimeZoneError};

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
fn date_uses_second_resolution_and_the_future_rule() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_time_zone("europe/paris").unwrap();
    assert_eq!(
        eval(&mut engine, "new Date('1890-01-01T00:00Z').getSeconds()"),
        21.0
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
