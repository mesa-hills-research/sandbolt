#![cfg(feature = "intl")]

use sandbolt::{EngineLimits, EvalOptions, JsEngine};

fn eval(source: &str) -> String {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    engine.set_locale("ja-JP").unwrap();
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap()
}

#[test]
fn region_only_tags_use_their_likely_scripts() {
    assert_eq!(
        eval(
            r#"
        ['zh-TW', 'sr-ME'].map(locale => [
            new Intl.DisplayNames(locale, {type:'region'}).of('US'),
            new Intl.DisplayNames(locale, {type:'region'}).resolvedOptions().locale,
            new Intl.ListFormat(locale, {type:'unit'}).format(['a', 'b', 'c']),
            new Intl.ListFormat(locale).resolvedOptions().locale,
            new Intl.Segmenter(locale).resolvedOptions().locale,
        ].join('|')).join(' / ');
    "#
        ),
        "美國|zh-TW|a b c|zh-TW|zh-TW / Sjedinjene Države|sr-ME|a, b i c|sr-ME|sr-ME"
    );
}

#[test]
#[ignore = "generate Intl data with tools/example-locales.json first"]
fn requested_locales_are_exposed_without_fallback_parents() {
    assert_eq!(
        eval(
            r#"
        const requested = ['en-US', 'fr-CA', 'gl', 'gl-ES', 'zh-TW'];
        const hidden = ['en', 'es', 'fr', 'fr-FR', 'ja-JP', 'zh', 'zh-Hant', 'zh-Hant-TW'];
        const services = [Intl.Collator, Intl.DateTimeFormat, Intl.DisplayNames, Intl.DurationFormat,
                          Intl.ListFormat, Intl.NumberFormat, Intl.PluralRules, Intl.RelativeTimeFormat,
                          Intl.Segmenter];
        services.filter(ctor =>
            ctor.supportedLocalesOf([...requested, ...hidden], {localeMatcher:'lookup'}).join() !== requested.join()
        ).map(ctor => ctor.name).join();
    "#
        ),
        ""
    );
    assert_eq!(
        eval(
            r#"
        [new Intl.DateTimeFormat(['ja-JP', 'fr-CA']).resolvedOptions().locale,
         new Intl.NumberFormat('ja-JP').resolvedOptions().locale,
         new Intl.Segmenter('zh-TW').resolvedOptions().locale,
         Intl.getCanonicalLocales('iw-IL')[0],
         new Intl.Locale('zh-TW').maximize().baseName].join('|');
    "#
        ),
        "fr-CA|en-US|zh-TW|he-IL|zh-Hant-TW"
    );
}

#[test]
#[ignore = "generate Intl data with tools/example-locales.json first"]
fn selected_locales_keep_inherited_formats_and_imported_collations() {
    assert_eq!(
        eval(
            r#"
        const date = Date.UTC(2024, 6, 1);
        const roc = new Intl.DateTimeFormat('zh-TW', {timeZone:'UTC', calendar:'roc', era:'short', year:'numeric'});
        const sydney = new Intl.DateTimeFormat('zh-TW', {timeZone:'Australia/Sydney', timeZoneName:'shortGeneric'});
        [roc.formatToParts(date).find(p => p.type === 'era').value,
         sydney.formatToParts(date).find(p => p.type === 'timeZoneName').value,
         new Intl.DisplayNames('zh-TW', {type:'region'}).of('US'),
         new Intl.RelativeTimeFormat('fr-CA', {numeric:'auto'}).format(-1, 'day'),
         new Intl.PluralRules('fr-CA').select(0),
         new Intl.Collator('gl').compare('ñ','nz'),
         new Intl.Collator('en-US').compare('ñ','nz')].join('|');
    "#
        ),
        "民國|雪梨時間|美國|hier|one|1|-1"
    );
}

#[test]
#[ignore = "generate Intl data with tools/example-locales.json first"]
fn selected_aliases_use_their_own_duration_list_patterns() {
    assert_eq!(
        eval(
            r#"
        new Intl.DurationFormat('zh-TW', {style:'long'}).format({hours:1, minutes:2, seconds:3});
    "#
        ),
        "1 小時 2 分鐘 3 秒"
    );
}
