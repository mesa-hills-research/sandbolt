// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use std::collections::BTreeSet;

use super::runner::{Group, Release, Suite, call, engine, function, rows};

const LIKELY: &str = "icu4c/source/test/testdata/cldr/localeIdentifiers/likelySubtags.txt";
const CANONICAL: &str =
    "icu4c/source/test/testdata/cldr/localeIdentifiers/localeCanonicalization.txt";
const DISPLAY: &str = "icu4c/source/test/testdata/cldr/localeIdentifiers/localeDisplayName.txt";
const ZONES: &str =
    "icu4j/main/core/src/test/resources/com/ibm/icu/dev/test/format/TimeZoneAliases.txt";

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "likelySubtags.txt", likely);
    suite.add(Release::Cldr49, "localeCanonicalization.txt", canonical);
    suite.add(Release::Cldr49, "localeDisplayName.txt", display);
    suite.add(Release::Cldr49, "TimeZoneAliases.txt", zones);
}

fn fields<const N: usize>(line: usize, row: &str) -> [&str; N] {
    row.split(';')
        .map(str::trim)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap_or_else(|_| panic!("ICU locale fixture line {line} needs {N} fields"))
}

fn likely(group: &mut Group) {
    let mut engine = engine();
    let maximize = function(
        &mut engine,
        "tag => new Intl.Locale(tag).maximize().toString()",
    );
    let minimize = function(
        &mut engine,
        "tag => new Intl.Locale(tag).minimize().toString()",
    );
    for (line, row) in rows(&group.fixture(LIKELY)) {
        let [input, added, script, region] = fields(line, row);
        let added = if added == "FAIL" { input } else { added };
        let removed = [region, script, added]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap();
        let got = [
            call(&mut engine, &maximize, &[input]),
            call(&mut engine, &minimize, &[input]),
        ];
        group.compare(line, [added, removed], got.each_ref().map(String::as_str));
    }
}

fn canonical(group: &mut Group) {
    let mut engine = engine();
    let canonical = function(
        &mut engine,
        "tag => {try { return Intl.getCanonicalLocales(tag)[0]; } catch (e) { if (e instanceof RangeError) return e.name; throw e; }}",
    );
    for (line, row) in rows(&group.fixture(CANONICAL)) {
        let [input, want] = fields(line, row);
        let got = call(&mut engine, &canonical, &[&input.replace('_', "-")]);
        group.compare(line, want.replace('_', "-"), got);
    }
}

fn display(group: &mut Group) {
    let mut engine = engine();
    let supported = function(
        &mut engine,
        "tag => Intl.DisplayNames.supportedLocalesOf(tag).length",
    );
    let of = function(
        &mut engine,
        "(locale, languageDisplay, code) => new Intl.DisplayNames(locale, {type:'language', languageDisplay}).of(code)",
    );
    let mut locale = String::new();
    let mut mode = "";
    let mut available = false;
    let fixture = group.fixture(DISPLAY);
    for (line, row) in rows(&fixture) {
        if let Some(tag) = row.strip_prefix("@locale=") {
            locale = tag.replace('_', "-");
            available = locale != "root" && call(&mut engine, &supported, &[&locale]) == "1";
            continue;
        }
        if let Some(value) = row.strip_prefix("@languageDisplay=") {
            assert!(matches!(value, "dialect" | "standard"));
            mode = value;
            continue;
        }
        let [input, want] = fields(line, row);
        if locale == "root" {
            group.exclude("Intl.DisplayNames cannot select ICU's root locale");
        } else if !available {
            group.exclude("Locale outside Sandbolt's DisplayNames coverage");
        } else if input.split('-').any(|part| part.len() == 1) {
            group.exclude("Intl.DisplayNames language codes exclude extensions");
        } else {
            let got = call(&mut engine, &of, &[&locale, mode, input]);
            group.compare(line, want, got.as_str());
        }
    }
}

fn zones(group: &mut Group) {
    let extra = group.fixture("icu4c/source/tools/tzcode/icuzones");
    let icu_only: BTreeSet<_> = rows(&extra)
        .filter_map(|(_, row)| {
            let mut cols = row.split_whitespace();
            match cols.next() {
                Some("Zone") => cols.next(),
                Some("Link") => cols.nth(1),
                _ => None,
            }
        })
        .collect();
    let mut engine = engine();
    for (service, expression) in [
        (
            "Intl.DateTimeFormat",
            "new Intl.DateTimeFormat('en', {timeZone}).resolvedOptions().timeZone",
        ),
        (
            "Temporal.ZonedDateTime",
            "new Temporal.ZonedDateTime(0n, timeZone).timeZoneId",
        ),
    ] {
        let resolve = function(
            &mut engine,
            &format!(
                "timeZone => {{try {{return {expression}}} catch(e) {{if (e instanceof RangeError) return e.name; throw e;}}}}"
            ),
        );
        for (line, row) in rows(&group.fixture(ZONES)) {
            for (i, id) in fields::<2>(line, row).into_iter().enumerate() {
                let want = if icu_only.contains(id) {
                    "RangeError"
                } else {
                    id
                };
                let got = call(&mut engine, &resolve, &[id]);
                group.compare(format_args!("{line}:{i}:{service}"), want, got.as_str());
            }
        }
    }
}
