use crate::api::{EvalOptions, JsEngine};
use crate::{EngineError, EngineLimits};

fn eval(engine: &mut JsEngine, source: &str) -> String {
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap()
}

#[test]
#[cfg(feature = "intl-number")]
fn number_formats_exact_inputs_and_retains_bound_receiver() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const fmt = new Intl.NumberFormat('en-IN', { maximumFractionDigits: 20 });
        const bound = fmt.format;
        [bound === fmt.format, bound('987654321987654321.0000000000000001'), bound(0x10000000000000001n),
         new Intl.NumberFormat('en', {maximumFractionDigits: 2}).format(1.005)].join('|')
    "#
        ),
        "true|9,87,65,43,21,98,76,54,321.0000000000000001|1,84,46,74,40,73,70,95,51,617|1.01"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const cached = new Intl.NumberFormat('ar-u-nu-arab').format;
        Intl = null;
        [cached(93), (1234567n).toLocaleString('de-DE')].join('|')
    "#
        ),
        "٩٣|1.234.567"
    );
}

#[test]
#[cfg(feature = "intl-number")]
fn number_range_converts_left_before_reading_right() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const format = new Intl.NumberFormat('en');
        const end = { valueOf() { throw Error('right'); } };
        try { format.formatRange(Symbol(), end) } catch (err) { err.name }
    "#
        ),
        "TypeError"
    );
}

#[test]
#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
fn legacy_intl_constructors_throw_when_the_fallback_cannot_be_defined() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        for (const C of [Intl.NumberFormat, Intl.DateTimeFormat].filter(Boolean)) {
            const receiver = Object.create(C.prototype);
            if (C.call(receiver) !== receiver) throw Error(C.name + ' first call');
            const blocked = Object.preventExtensions(Object.create(C.prototype));
            const proxy = new Proxy(Object.create(C.prototype), {defineProperty() {return false}});
            for (const value of [receiver, blocked, proxy]) {
                let rejected = false;
                try { C.call(value); } catch (error) { rejected = error instanceof TypeError; }
                if (!rejected) throw Error(C.name + ' accepted a failed definition');
            }
        }
        true
        "#,
        ),
        "true"
    );
}

#[test]
#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
fn intl_legacy_symbol_is_traced_per_realm() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let a = engine.default_realm();
    let (key, b) = engine.runtime_mut().with_scope(a, |ctx| {
        (
            super::legacy_symbol(ctx).unwrap(),
            ctx.create_realm_with_builtins().unwrap(),
        )
    });
    engine.collect_garbage();
    let second = engine
        .runtime_mut()
        .with_scope(b, |ctx| super::legacy_symbol(ctx).unwrap());
    assert_ne!(key, second);
    assert_eq!(
        key,
        engine
            .runtime_mut()
            .with_scope(a, |ctx| super::legacy_symbol(ctx).unwrap())
    );
}

#[test]
#[cfg(feature = "intl-number")]
fn number_format_checks_interrupts_in_long_inputs() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    eval(
        &mut engine,
        "const format = new Intl.NumberFormat('en').format; const input = '5'.repeat(20_000);",
    );
    engine.set_interrupt_handler(Some(Box::new(|| true)));
    assert!(matches!(
        engine
            .eval_to_string("format(input)", EvalOptions::default())
            .unwrap_err(),
        EngineError::Interrupted { .. }
    ));
    engine.set_interrupt_handler(None);
    assert_eq!(eval(&mut engine, "format('1.25')"), "1.25");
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
#[cfg(feature = "intl-displaynames")]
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
#[cfg(feature = "intl-displaynames")]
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
#[cfg(feature = "intl-segmenter")]
fn eastern_armenian_uppercases_ech_yiwn_with_vew() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        ['և'.toUpperCase(), 'և'.toLocaleUpperCase('hy-AM'),
         'և'.toLocaleUpperCase('hyw'), 'և'.toLocaleLowerCase('hy-AM')].join('|')
    "#
        ),
        "ԵՒ|ԵՎ|ԵՒ|և"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn greek_uppercase_keeps_accents_that_distinguish_words_and_vowels() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        ['άλφα ή βήτα', 'άι α\u0301ι', 'α\u0313\u0345', 'η\u0301', 'άυ é'].map(
            text => text.toLocaleUpperCase('el-GR')).join('|')
    "#
        ),
        "ΑΛΦΑ Ή ΒΗΤΑ|ΑΪ ΑΙ\u{0308}|ΑΙ|Η\u{0301}|ΑΫ É"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn greek_sentence_segmentation_recognizes_both_question_marks() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const text = 'Πού; Εδώ; Ναι.';
        const gr = new Intl.Segmenter('el-CY', {granularity:'sentence'}).segment(text);
        const en = new Intl.Segmenter('en', {granularity:'sentence'}).segment(text);
        [Array.from(gr, s => s.index), gr.containing(5).segment, Array.from(en, s => s.index)].join('|')
    "#
        ),
        "0,5,10|Εδώ; |0"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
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
#[cfg(feature = "intl-segmenter")]
fn segment_word_dictionaries_follow_the_script() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const s = new Intl.Segmenter('en', {granularity: 'word'});
        const show = input => Array.from(s.segment(input), part => part.segment).join('/');
        [show('中だるみ蔵王の森'), show('芽キャベツ芽キャﾍﾞツ'), show('หนึ่งคำไทย'),
         show('តើលោកមកពីប្រទេសណា'), show('အလောင္မင္တရား')].join('|')
    "#
        ),
        "中だるみ/蔵王の森|芽キャベツ/芽キャﾍﾞツ|หนึ่ง/คำ/ไทย|តើ/លោក/មក/ពី/ប្រទេស/ណា|အ/လော/င္/မ/င္/တရား"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_continuations_do_not_start_dictionary_runs() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const s = new Intl.Segmenter('ja', {granularity:'word'});
        const words = text => Array.from(s.segment(text), x => x.segment).join('/');
        ['_ﾞﾋ', 'カ\u3099ﾞー', 'ヿ\u309aﾟエ', '〱ーセヌ', 'エヶ゠ﾞヹ'].map(words).join('|')
    "#
        ),
        "_ﾞﾋ|カ\u{3099}ﾞー|ヿ\u{309a}ﾟエ|〱ーセ/ヌ|エヶ゠ﾞヹ"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_hangul_syllables_stay_separate_from_other_letters() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const s = new Intl.Segmenter('ko', {granularity:'word'});
        const words = text => Array.from(s.segment(text), x => x.segment + ':' + (+x.isWordLike)).join('/');
        ['ก가', 'ក한', '가나a', '가나\u0301'].map(words).join('|')
    "#
        ),
        "ก:1/가:1|ក:1/한:1|가나:1/a:1|가나\u{0301}:0"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_keeps_dictionary_breaks_for_each_iterator() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const segments = new Intl.Segmenter('ja', {granularity:'word'}).segment('𠀩㌀𬐀今日');
        const a = segments[Symbol.iterator](), b = segments[Symbol.iterator]();
        [a.next().value.index, a.next().value.index, b.next().value.index].join('|')
    "#
        ),
        "0|2|0"
    );
    engine.collect_garbage();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        [segments.containing(4).index, segments.containing(2).segment,
         a.next().value.index, b.next().value.index, a.next().value.segment, a.next().done].join('|')
    "#
        ),
        "3|㌀|3|2|今日|true"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_containing_reuses_a_completed_dictionary_scan() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const segments = new Intl.Segmenter('ja', {granularity:'word'}).segment('日本語'.repeat(3000));
        segments.containing(3).segment;
    "#
        ),
        "日本語"
    );
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        polls == 30
    })));
    assert_eq!(
        engine.eval_to_string("segments.containing(2000).segment", EvalOptions::default()),
        Ok("日本語".into())
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_containing_agrees_with_iteration_after_reentrant_lookup() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const thai = 'ภาษาไทยทดสอบการตัดคำ'.repeat(5);
        const text = thai + ', 👩‍🚀 ' + thai;
        const segments = new Intl.Segmenter('th', {granularity:'word'}).segment(text);
        const entries = [...segments];
        const match = i => {
            const actual = segments.containing({valueOf() {segments.containing(text.length - i - 1); return i;}});
            const expected = entries.find(part => part.index <= i && i < part.index + part.segment.length);
            return JSON.stringify(actual) === JSON.stringify(expected);
        };
        [text.length-1, 0, thai.length+3, 8, thai.length-1, thai.length+9, 0].every(match);
    "#
        ),
        "true"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_dictionary_work_respects_the_heap_limit() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 2 * 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    eval(
        &mut engine,
        r#"
        const word = new Intl.Segmenter('ja', {granularity:'word'});
        const input = word.segment('中'.repeat(160000));
        const iter = input[Symbol.iterator]();
        'ready'
    "#,
    );
    for source in ["iter.next()", "input.containing(0)", "iter.next()"] {
        let result = engine.eval_to_string(source, EvalOptions::default());
        assert!(
            matches!(result, Err(EngineError::OutOfMemory { .. })),
            "{result:?}"
        );
    }
    assert_eq!(
        eval(&mut engine, "word.segment('今日').containing(1).segment"),
        "今日"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
fn segment_dictionary_runs_can_be_interrupted() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    eval(
        &mut engine,
        r#"
        const word = new Intl.Segmenter('ja', {granularity:'word'});
        const input = word.segment('日本語'.repeat(3000));
        const iter = input[Symbol.iterator]();
        'ready'
    "#,
    );
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        polls == 30
    })));
    assert!(matches!(
        engine.eval_to_string("iter.next()", EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
    engine.set_interrupt_handler(None);
    assert_eq!(eval(&mut engine, "iter.next().value.segment"), "日本語");
}

#[test]
#[cfg(feature = "intl-segmenter")]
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
        assert!(matches!(
            engine.eval_to_string(source, EvalOptions::default()),
            Err(EngineError::Interrupted { .. })
        ));
    }
    engine.set_interrupt_handler(None);
    assert_eq!(
        eval(&mut engine, "iter.next().value.segment.length"),
        "100003"
    );
}

#[test]
#[cfg(feature = "intl-segmenter")]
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
#[cfg(feature = "intl-collator")]
fn locale_lists_supported_sort_collations() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("de").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            "['de-AT', 'es-US', 'si', 'und-DE', 'qfz-DE', 'en-u-co-phonebk']
               .map(tag => new Intl.Locale(tag).getCollations().join(',')).join('|')",
        ),
        "emoji,eor,phonebk|emoji,eor,trad|dict,emoji,eor|emoji,eor|emoji,eor|phonebk"
    );
    assert_eq!(
        eval(
            &mut engine,
            "['de-AT', 'es-US', 'si'].every(tag =>
               new Intl.Locale(tag).getCollations().every(collation =>
                 new Intl.Collator(tag, {collation}).resolvedOptions().collation === collation))",
        ),
        "true"
    );
}

#[test]
#[cfg(feature = "intl-collator")]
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
#[cfg(feature = "intl-collator")]
fn collator_checks_for_stop_inside_a_long_comparison() {
    use crate::tests::Shared;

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
    for by_handle in [false, true] {
        let polls = Shared::new(0);
        let stop = engine.interrupt_handle();
        engine.set_interrupt_handler(Some(Box::new({
            let polls = polls.clone();
            move || {
                let count = polls.get() + 1;
                polls.set(count);
                if count < 4 {
                    return false;
                }
                if by_handle {
                    stop.interrupt();
                    false
                } else {
                    true
                }
            }
        })));
        let result = engine.eval_to_string("compare(a, b)", EvalOptions::default());
        assert!(matches!(result, Err(EngineError::Interrupted { .. })));
        assert_eq!(polls.get(), 4);
        engine.set_interrupt_handler(None);
        engine.clear_interrupt();
    }
    assert_eq!(eval(&mut engine, "compare(a, b)"), "-1");
}

#[test]
#[cfg(feature = "intl-number")]
fn number_format_checks_for_a_stop_during_a_long_input_copy() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    eval(
        &mut engine,
        "const format = new Intl.NumberFormat('en').format; const input = ' '.repeat(16384) + '12';",
    );
    let stop = engine.interrupt_handle();
    let mut polls = 0;
    engine.set_interrupt_handler(Some(Box::new(move || {
        polls += 1;
        if polls == 4 {
            stop.interrupt();
        }
        false
    })));
    assert!(matches!(
        engine.eval_to_string("format(input)", EvalOptions::default()),
        Err(EngineError::Interrupted { .. })
    ));
    engine.set_interrupt_handler(None);
    engine.clear_interrupt();
    assert_eq!(eval(&mut engine, "format(input)"), "12");
}

#[test]
#[cfg(feature = "intl-collator")]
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
        matches!(result, Err(EngineError::OutOfMemory { .. })),
        "{result:?}"
    );
    assert_eq!(eval(&mut engine, "compare('a', 'b')"), "-1");
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_format_function_keeps_its_receiver_alive() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const bound = (() => {
            const formatter = new Intl.DateTimeFormat('en-US-u-nu-arab', {
                timeZone: '+05:30', year: 'numeric', month: '2-digit', day: '2-digit',
                hour: '2-digit', minute: '2-digit', hourCycle: 'h23', timeZoneName: 'longOffset',
            });
            if (formatter.format !== formatter.format) throw 'changed function';
            return formatter.format;
        })();
        Object.getOwnPropertyNames(bound).join('|')
    "#
        ),
        "length|name"
    );
    engine.collect_garbage();
    assert_eq!(
        eval(&mut engine, "bound.call(null, 0)"),
        "٠١/٠١/١٩٧٠, ٠٥:٣٠ GMT+٠٥:٣٠"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_locale_methods_use_the_host_locale_and_time_zone_without_reading_intl() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("en-US").unwrap();
    engine.set_time_zone("+02:00").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const calendar = Intl.DateTimeFormat;
        Object.defineProperty(globalThis, 'Intl', { get() { throw 'read Intl'; } });
        const options = { timeStyle: 'short', hourCycle: 'h23' };
        const d = new Date(0);
        [d.toLocaleDateString(), d.toLocaleTimeString([], options),
         new calendar([], options).format(d)].join('|')
    "#
        ),
        "1/1/1970|02:00|02:00"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_formatter_uses_calendar_eras_and_month_codes() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = eval(
        &mut engine,
        r#"
        const parts = (locale, options, day) => new Intl.DateTimeFormat(locale, { timeZone: 'UTC', ...options })
            .formatToParts(Date.parse(day)).filter(p => p.type !== 'literal').map(p => `${p.type}:${p.value}`).join(' ');
        [parts('en-u-ca-japanese', { year: 'numeric', era: 'long' }, '2019-05-01'),
         parts('en-u-ca-hebrew', { year: 'numeric', month: 'numeric', day: 'numeric' }, '2024-03-15'),
         parts('zh-u-ca-chinese', { year: 'numeric' }, '2019-06-01'),
         parts('en-u-ca-dangi', { year: 'numeric', month: 'numeric', day: 'numeric' }, '2020-05-23')].join('|')
    "#,
    );
    assert_eq!(
        result,
        "year:1 era:Reiwa|day:5 month:Adar II year:5784|relatedYear:2019 yearName:己亥|month:4bis day:1 relatedYear:2020"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
#[cfg(feature = "intl-number")]
fn temporal_locale_methods_ignore_the_global_and_read_internal_fields() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const dt = new Intl.DateTimeFormat('en-US', {timeZone: '+05:30', timeStyle: 'short', hourCycle: 'h23'});
        const length = new Intl.DurationFormat('en-US', { style: 'long' });
        const plain = new Temporal.PlainDateTime(2024, 1, 1, 23, 45);
        const instant = Temporal.Instant.from('2024-01-01T23:45:00Z');
        const duration = new Temporal.Duration(1, 2, 0, 3);
        const durationText = length.format(duration);
        Object.defineProperty(Temporal.Duration.prototype, 'years', {get() { throw new Error('years'); }});
        Object.defineProperty(globalThis, 'Intl', {get() { throw new Error('Intl'); }});
        [dt.format(plain), dt.format(instant),
         plain.toLocaleString('en-US', {timeZone: '+05:30', timeStyle: 'short', hourCycle: 'h23'}),
         duration.toLocaleString('en-US', {style: 'long'}) === durationText].join('|')
    "#
        ),
        "23:45|05:15|23:45|true"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_option_storage_obeys_the_heap_limit() {
    let mut engine = JsEngine::new(EngineLimits {
        heap_bytes: 1024 * 1024,
        ..EngineLimits::default()
    })
    .unwrap();
    let result = engine.eval_to_string(
        "new Intl.DateTimeFormat('en', {calendar: 'aaa-'.repeat(8192) + 'aaa'})",
        EvalOptions::default(),
    );
    assert!(
        matches!(result, Err(EngineError::OutOfMemory { .. })),
        "{result:?}"
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Intl.DateTimeFormat('en', {timeZone: 'UTC'}).format(0)"
        ),
        "1/1/1970"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_strings_localize_named_zones_and_still_parse() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("de").unwrap();
    engine.set_time_zone("Europe/Madrid").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const d = new Date(1990, 0, 0), s = d.toString();
        [s, Date.parse(s) === +d, d.toTimeString(), d.toDateString()].join('|')
    "#
        ),
        "Sun Dec 31 1989 00:00:00 GMT+0100 (Mitteleuropäische Normalzeit)|true|00:00:00 GMT+0100 (Mitteleuropäische Normalzeit)|Sun Dec 31 1989"
    );
    engine.set_locale("uk").unwrap();
    engine.set_time_zone("Indian/Kerguelen").unwrap();
    assert_eq!(
        eval(&mut engine, "new Date(2019, 1, 1).toTimeString()"),
        "00:00:00 GMT+0500 (за часом на Французьких Південних і Антарктичних територіях)"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn local_date_names_follow_the_instant_and_host_settings() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("en-US").unwrap();
    engine.set_time_zone("Asia/Aqtau").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
            [0,6,0].map(month => new Date(Date.UTC(2024,month,15)).toTimeString()).join('|');
        "#
        ),
        "05:00:00 GMT+0500 (West Kazakhstan Time)|05:00:00 GMT+0500 (Kazakhstan Time)|05:00:00 GMT+0500 (West Kazakhstan Time)"
    );
    engine.set_time_zone("Europe/Madrid").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
            [0,6,0].map(month => new Date(Date.UTC(2024,month,15)).toTimeString()).join('|');
        "#
        ),
        "01:00:00 GMT+0100 (Central European Standard Time)|02:00:00 GMT+0200 (Central European Summer Time)|01:00:00 GMT+0100 (Central European Standard Time)"
    );
    engine.set_locale("de").unwrap();
    assert_eq!(
        eval(&mut engine, "new Date(Date.UTC(2024,0,15)).toTimeString()"),
        "01:00:00 GMT+0100 (Mitteleuropäische Normalzeit)"
    );
    engine.set_time_zone("+01:00").unwrap();
    assert_eq!(
        eval(&mut engine, "new Date(Date.UTC(2024,0,15)).toTimeString()"),
        "01:00:00 GMT+0100"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn local_date_zone_names_are_charged_until_the_zone_changes() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("en-US").unwrap();
    engine.set_time_zone("UTC").unwrap();
    assert!(engine.runtime().local_zone_names.is_none());
    assert_eq!(
        eval(&mut engine, "new Date(0).toTimeString()"),
        "00:00:00 GMT+0000 (Coordinated Universal Time)"
    );
    assert!(engine.runtime().local_zone_names.is_some());
    let with_cache = engine.runtime().heap.ledger.used_bytes();
    engine.clear_time_zone();
    assert!(engine.runtime().local_zone_names.is_none());
    assert!(engine.runtime().heap.ledger.used_bytes() < with_cache);
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_formatter_keeps_explicit_zone_aliases() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_time_zone("Etc/UTC").unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        [new Intl.DateTimeFormat().resolvedOptions().timeZone,
         new Intl.DateTimeFormat('en', {timeZone: 'Etc/UTC'}).resolvedOptions().timeZone].join('|')
    "#
        ),
        "UTC|Etc/UTC"
    );
}

#[test]
#[cfg(feature = "intl-datetime")]
fn date_ranges_share_fields_and_use_the_zone_offset_at_each_instant() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    assert_eq!(
        eval(
            &mut engine,
            r#"
        const date = new Intl.DateTimeFormat('en-US', { timeZone: 'UTC',
            year: 'numeric', month: 'short', day: 'numeric' });
        const clock = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York',
            hour: '2-digit', minute: '2-digit', hourCycle: 'h23', timeZoneName: 'long' });
        [date.formatRangeToParts(Date.UTC(2024, 0, 1), Date.UTC(2024, 0, 3))
            .filter(p => p.type !== 'literal').map(p => p.value + ':' + p.source).join(' '),
         clock.format(Date.UTC(2024, 0, 1, 15)), clock.format(Date.UTC(2024, 6, 1, 15))].join('|')
    "#
        ),
        "Jan:shared 1:startRange 3:endRange 2024:shared|10:00 Eastern Standard Time|11:00 Eastern Daylight Time"
    );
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
        matches!(result, Err(EngineError::OutOfMemory { .. })),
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
