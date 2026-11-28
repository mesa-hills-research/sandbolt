use crate::api::{EvalOptions, JsEngine};
use crate::{EngineError, EngineLimits};

fn eval(engine: &mut JsEngine, source: &str) -> String {
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap()
}

#[test]
fn intl_materializes_on_read() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let realm = engine.default_realm();
    let pending = |engine: &mut JsEngine| {
        engine.runtime_mut().with_scope(realm, |ctx| {
            let key = ctx.intern_str("Intl").unwrap();
            super::family::is_pending(ctx, ctx.realm().global_object, key)
        })
    };
    assert!(pending(&mut engine));
    assert_eq!(
        eval(&mut engine, "Reflect.ownKeys(globalThis).includes('Intl')"),
        "true"
    );
    assert!(pending(&mut engine));
    assert_eq!(
        eval(&mut engine, "Object.prototype.toString.call(Intl)"),
        "[object Intl]"
    );
    assert!(!pending(&mut engine));
}

#[test]
fn host_locale_changes_new_formatters_but_not_existing_ones() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let before = engine.heap_bytes();
    engine.set_locale("ES-mx").unwrap();
    assert!(engine.heap_bytes() > before);
    assert_eq!(
        eval(
            &mut engine,
            "const previous = new Intl.ListFormat(); previous.resolvedOptions().locale"
        ),
        "es-MX"
    );
    assert_eq!(
        engine.set_locale("es_MX"),
        Err(crate::LocaleError::InvalidIdentifier)
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.ListFormat().resolvedOptions().locale"
        ),
        "es-MX"
    );
    engine.set_locale("fr-FR").unwrap();
    assert_eq!(
        eval(&mut engine, "previous.format(['pan', 'higos'])"),
        "pan e higos"
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.ListFormat(['qfz']).resolvedOptions().locale"
        ),
        "fr-FR"
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.ListFormat(['qfz', 'en-GB-u-nu-latn']).resolvedOptions().locale"
        ),
        "en-GB"
    );
    engine.clear_locale();
    assert!(engine.runtime().locale.is_none());
}

#[test]
fn locale_retains_its_tag_across_collection_and_ignores_user_to_string() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const loc = new Intl.Locale('sr-' + 'latn' + '-RS-u-co-phonebk');
        loc.toString = () => { throw 0; };
        Intl.getCanonicalLocales(loc)[0]
    "#
        ),
        "sr-Latn-RS-u-co-phonebk"
    );
    engine.collect_garbage();
    assert_eq!(
        eval(&mut engine, "loc.minimize().toString()"),
        "sr-Latn-u-co-phonebk"
    );
}

#[test]
fn list_parts_keep_unpaired_surrogates_and_empty_elements() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const f = new Intl.ListFormat('en-US');
        const parts = f.formatToParts(['\ud800', '']);
        [parts[0].type, parts[0].value.charCodeAt(0), parts[1].value,
            parts[2].type, parts[2].value.length, f.format(['\ud800', '']).charCodeAt(0)].join('|')
    "#
        ),
        "element|55296| and |element|0|55296"
    );
}

#[test]
fn supported_values_enumerates_names_from_their_services() {
    use crate::builtins::time_zone::primary_identifiers;

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    for name in primary_identifiers() {
        engine
            .set_time_zone(name)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"const zones = Intl.supportedValuesOf('timeZone');
            const currencies = Intl.supportedValuesOf({toString() { return 'currency'; }});
            const english = new Intl.DisplayNames('en', {type:'currency', fallback:'none'});
            [zones.includes('UTC'), zones.includes('Etc/GMT+12'), zones.includes('Etc/UTC'),
             currencies.includes('USD'), currencies.includes('ZMK'),
             currencies.every(code => english.of(code) !== undefined),
             currencies !== Intl.supportedValuesOf('currency')].join('|')"#,
        ),
        "true|true|false|true|true|true|true"
    );
}

#[test]
fn display_names_resolve_codes_styles_and_inherited_names() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"const dn = (locale, type, options) => new Intl.DisplayNames(locale, {type, ...options});
            [dn('fr-CA', 'currency').of('usd'), dn('fr', 'region').of('us'),
             dn('fr', 'script').of('lATn'), dn('en', 'calendar').of('GREGORY'),
             dn('en', 'dateTimeField', {style:'short'}).of('timeZoneName'),
             dn('en', 'language', {style:'short'}).of('en-GB'),
             dn('en', 'language', {languageDisplay:'standard'}).of('en-GB'),
             dn('en', 'region', {fallback:'none'}).of('qq') === undefined,
             dn('en', 'currency').of('qrz')].join('|')"#,
        ),
        "dollar des États-Unis|États-Unis|latin|Gregorian Calendar|zone|UK English|English (United Kingdom)|true|QRZ"
    );
}

#[test]
fn segment_iterator_keeps_input_alive_and_counts_utf16_units() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"const makeSegments = () => new Intl.Segmenter('en').segment('A' + '👩‍👩‍👧' + '\ud800' + 'Z');
            const segments = makeSegments();
            const a = segments[Symbol.iterator](), b = segments[Symbol.iterator]();
            [a.next().value.segment, segments.containing(2).segment, b.next().value.index].join('|')"#,
        ),
        "A|👩‍👩‍👧|0"
    );
    engine.collect_garbage();
    assert_eq!(
        eval(
            &mut engine,
            "[a.next().value.index, a.next().value.segment.charCodeAt(0), a.next().value.index, a.next().done, b.next().value.index].join('|')",
        ),
        "1|55296|10|true|1"
    );
}

#[test]
fn segment_scans_and_lookahead_can_be_interrupted() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    eval(
        &mut engine,
        r#"const word = new Intl.Segmenter('en', {granularity: 'word'});
        const segments = word.segment('a.' + '\u0301'.repeat(100000) + 'b');
        const iter = segments[Symbol.iterator]();
        true"#,
    );
    for source in ["iter.next()", "segments.containing(50000)"] {
        let mut polls = 0;
        engine.set_interrupt_handler(Some(Box::new(move || {
            polls += 1;
            polls > 3
        })));
        assert_eq!(
            engine.eval_to_string(source, EvalOptions::default()),
            Err(EngineError::Interrupted)
        );
    }
    engine.set_interrupt_handler(None);
    assert_eq!(
        eval(&mut engine, "iter.next().value.segment.length"),
        "100003"
    );
}

#[test]
fn case_mapping_uses_the_first_locale_and_keeps_utf16() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("tr-CY").unwrap();
    assert_eq!(eval(&mut engine, "'i'.toLocaleUpperCase()"), "İ");
    assert_eq!(
        eval(&mut engine, "'i'.toLocaleUpperCase(['qfz', 'tr'])"),
        "I"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"Intl = null;
            ["I\u0323\u0307Σ".toLocaleLowerCase('az-Latn'),
             "i\u0323\u0307".toLocaleUpperCase('lt'),
             "I\u0301\u0307".toLocaleLowerCase('tr'),
             "\ud800I".toLocaleLowerCase('tr').charCodeAt(0)].join('|')"#,
        ),
        "i\u{323}ς|I\u{323}|ı\u{301}\u{307}|55296"
    );
}

#[test]
fn array_locale_string_passes_two_arguments_and_the_primitive_receiver() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        'use strict';
        const options = {};
        Object.defineProperty(Number.prototype, 'toLocaleString', {
            get() {
                if (typeof this !== 'number') throw 'boxed receiver';
                return function(locales, opts) {
                    if (arguments.length !== 2 || this !== 3) throw 'bad call';
                    return locales === 'en' && opts === options ? 'given' :
                        (locales === undefined && opts === undefined ? 'missing' : 'bad args');
                };
            }
        });
        [[3, null].toLocaleString('en', options, 1), new Uint8Array([3]).toLocaleString('en', options),
         new Uint8Array([3]).toLocaleString()].join('|');
    "#
        ),
        "given,|given|missing"
    );
}

#[test]
fn collator_caches_its_compare_and_traces_both_directions() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("sv").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        let collator = new Intl.Collator();
        const compare = collator.compare;
        [compare === collator.compare, collator.resolvedOptions().locale, compare('z', 'ä')].join('|')
    "#
        ),
        "true|sv|-1"
    );
    engine.set_locale("de").unwrap();
    engine.collect_garbage();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        [compare === collator.compare, 'z'.localeCompare('ä'), collator.resolvedOptions().locale].join('|')
    "#
        ),
        "true|1|sv"
    );
    eval(&mut engine, "collator = null");
    engine.collect_garbage();
    assert_eq!(eval(&mut engine, "compare('z', 'ä')"), "-1");
    assert_eq!(eval(&mut engine, "compare('a\\ud800', 'a\\ud801')"), "-1");
}

#[test]
fn collator_checks_for_stop_inside_a_long_comparison() {
    use std::{cell::Cell, rc::Rc};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    eval(
        &mut engine,
        r#"
        const compare = new Intl.Collator('en', {numeric: true}).compare;
        const a = '1'.repeat(10000);
        const b = '2'.repeat(10000);
        'ready'
    "#,
    );
    let polls = Rc::new(Cell::new(0));
    engine.set_interrupt_handler(Some(Box::new({
        let polls = polls.clone();
        move || {
            polls.set(polls.get() + 1);
            polls.get() >= 4
        }
    })));
    let result = engine.eval_to_string("compare(a, b)", EvalOptions::default());
    assert!(
        matches!(result, Err(EngineError::Interrupted)),
        "{result:?}"
    );
    assert_eq!(polls.get(), 4);
    engine.set_interrupt_handler(None);
    assert_eq!(eval(&mut engine, "compare(a, b)"), "-1");
}

#[test]
fn collator_scratch_respects_the_heap_limit() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 2 * 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    eval(
        &mut engine,
        r#"
        const compare = new Intl.Collator('en').compare;
        const a = 'a'.repeat(180000);
        const b = 'b'.repeat(180000);
        'ready'
    "#,
    );
    let result = engine.eval_to_string("compare(a, b)", EvalOptions::default());
    assert!(
        matches!(result, Err(EngineError::OutOfMemory)),
        "{result:?}"
    );
    assert_eq!(eval(&mut engine, "compare('a', 'b')"), "-1");
}

#[test]
fn long_locale_parsing_obeys_the_heap_limit() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    let result = engine.eval_to_string(
        "new Intl.Locale('en-x-' + 'a-'.repeat(10000) + 'a').language",
        EvalOptions::default(),
    );
    assert!(
        matches!(result, Err(EngineError::OutOfMemory)),
        "{result:?}"
    );
    assert_eq!(eval(&mut engine, "new Intl.Locale('de').language"), "de");

    engine.set_locale("de").unwrap();
    let long_tag = format!("en-x-{}a", "a-".repeat(10000));
    assert_eq!(
        engine.set_locale(&long_tag),
        Err(crate::LocaleError::OutOfMemory)
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.ListFormat().resolvedOptions().locale"
        ),
        "de"
    );
}
