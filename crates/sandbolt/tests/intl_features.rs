use sandbolt::EngineLimits;
use sandbolt::api::{EvalOptions, JsEngine};

const INTL: bool = cfg!(feature = "_intl");
const NUMBER: bool = cfg!(feature = "intl-number");
const DATETIME: bool = cfg!(feature = "intl-datetime");
const COLLATOR: bool = cfg!(feature = "intl-collator");
const DISPLAYNAMES: bool = cfg!(feature = "intl-displaynames");
const SEGMENTER: bool = cfg!(feature = "intl-segmenter");
const CALENDARS: bool = cfg!(feature = "intl-calendars");

fn eval(engine: &mut JsEngine, source: &str) -> String {
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap()
}

#[test]
fn intl_exposes_only_built_services() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(eval(&mut engine, "'Intl' in globalThis"), INTL.to_string());
    if !INTL {
        return;
    }
    for (name, enabled) in [
        ("Locale", true),
        ("ListFormat", true),
        ("getCanonicalLocales", true),
        ("supportedValuesOf", true),
        ("NumberFormat", NUMBER),
        ("PluralRules", NUMBER),
        ("RelativeTimeFormat", NUMBER),
        ("DurationFormat", NUMBER),
        ("DateTimeFormat", DATETIME),
        ("Collator", COLLATOR),
        ("DisplayNames", DISPLAYNAMES),
        ("Segmenter", SEGMENTER),
    ] {
        let source = format!("Object.hasOwn(Intl, '{name}') + ':' + typeof Intl.{name}");
        assert_eq!(
            eval(&mut engine, &source),
            if enabled {
                "true:function"
            } else {
                "false:undefined"
            },
            "Intl.{name}"
        );
    }
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.ListFormat('en-US').format(Intl.getCanonicalLocales(['EN-us', 'DE-de']))"
        ),
        "en-US and de-DE"
    );
}

#[test]
fn supported_values_reflect_the_built_services() {
    if !INTL {
        return;
    }
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    for (key, has_values) in [
        ("collation", COLLATOR),
        ("currency", NUMBER || DISPLAYNAMES),
        ("numberingSystem", NUMBER || DATETIME),
        ("unit", NUMBER),
        ("timeZone", true),
    ] {
        assert_eq!(
            eval(
                &mut engine,
                &format!("Intl.supportedValuesOf('{key}').length > 0")
            ),
            has_values.to_string(),
            "{key}"
        );
    }
    assert_eq!(
        eval(
            &mut engine,
            "Intl.supportedValuesOf('calendar').includes('japanese')"
        ),
        (CALENDARS || DATETIME).to_string()
    );
    assert_eq!(
        eval(
            &mut engine,
            "Intl.supportedValuesOf('calendar').includes('iso8601')"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.Locale('de').getCollations().length > 0"
        ),
        COLLATOR.to_string()
    );
}

#[test]
fn locale_methods_fall_back_without_their_service() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_time_zone("UTC").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            "[(1234).toLocaleString('en-US'), (1234n).toLocaleString('en-US'),\n\
              Temporal.Duration.from('PT1H').toLocaleString('en-US', {style: 'long'})].join('|')"
        ),
        if NUMBER {
            "1,234|1,234|1 hour"
        } else {
            "1234|1234|PT1H"
        }
    );
    assert_eq!(
        eval(
            &mut engine,
            "[new Date(0).toLocaleDateString('en-US'),\n\
              Temporal.PlainDate.from('1970-01-01').toLocaleString('en-US')].join('|')"
        ),
        if DATETIME {
            "1/1/1970|1/1/1970"
        } else {
            "01/01/1970|1970-01-01"
        }
    );
    assert_eq!(
        eval(&mut engine, "'ä'.localeCompare('z', 'en-US') < 0"),
        COLLATOR.to_string()
    );
    assert_eq!(
        eval(
            &mut engine,
            "'I'.toLocaleLowerCase('tr') + '|' + 'i'.toLocaleUpperCase('tr')"
        ),
        if SEGMENTER { "ı|İ" } else { "i|I" }
    );
}

#[test]
fn temporal_calendar_switch_is_independent_of_date_formatting() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            "try { Temporal.PlainDate.from('2019-05-01').withCalendar('japanese').era }\n\
             catch (error) { error.name }"
        ),
        if CALENDARS { "reiwa" } else { "RangeError" }
    );
    if DATETIME {
        assert_eq!(
            eval(
                &mut engine,
                "new Intl.DateTimeFormat('en-US', {timeZone: 'UTC', calendar: 'japanese',\n\
                    year: 'numeric', era: 'long', numberingSystem: 'arab'})\n\
                    .format(Date.UTC(2019, 4, 1))"
            ),
            "١ Reiwa"
        );
    }
}
