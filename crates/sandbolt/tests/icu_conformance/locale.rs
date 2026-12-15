// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use std::collections::BTreeSet;

use super::runner::{Group, Release, Suite, call, engine, function, rows};
use super::source::{quoted, resource, resource_entries, table};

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
    suite.add(Release::Cldr49, "ccaltst.c", iana_ids);
    suite.add(
        Release::Cldr49,
        "locale-info/supplementalData.txt",
        supplemental,
    );
    suite.add(
        Release::Cldr49,
        "locale-info/numberingSystems.txt",
        numbering_systems,
    );
    suite.add(Release::Cldr49, "locale-info/ar_EG.txt", |group| {
        numbering_default(group, "ar_EG")
    });
    suite.add(Release::Cldr49, "locale-info/ar_MA.txt", |group| {
        numbering_default(group, "ar_MA")
    });
    suite.add(Release::Cldr49, "locale-info/bn.txt", |group| {
        numbering_default(group, "bn")
    });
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

fn supplemental(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/data/misc/supplementalData.txt");
    let mut engine = engine();
    let weeks = function(
        &mut engine,
        "tag => {const {firstDay, weekend} = new Intl.Locale(tag).getWeekInfo(); return JSON.stringify([firstDay, weekend]);}",
    );
    let (line, data) = resource(&fixture, "weekData{");
    for (line, name, body) in resource_entries(data, line) {
        let region = name.strip_suffix(":intvector").unwrap();
        let data: [u32; 6] = body
            .trim()
            .trim_end_matches(',')
            .split(',')
            .map(|n| n.trim().parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        if data[3] != 0 || data[5] != 86_400_000 {
            group.exclude("Partial-day weekend boundaries have no Intl.Locale representation");
            continue;
        }
        let weekday = |n: u32| (n + 5) % 7 + 1;
        let (first, start, end) = (weekday(data[0]), weekday(data[2]), weekday(data[4]));
        let weekend = (1..=7)
            .filter(|&day| (day + 7 - start) % 7 <= (end + 7 - start) % 7)
            .map(|day| day.to_string())
            .collect::<Vec<_>>();
        let mut check = |tag: &str, first: u32| {
            let got = call(&mut engine, &weeks, &[tag]);
            group.compare(
                format_args!("{line}:{tag}"),
                format!("[{first},[{}]]", weekend.join(",")),
                got,
            );
        };
        check(&format!("und-{region}"), first);
        if region == "AF" {
            check("en-US-u-rg-afzzzz", first);
            check("en-US-u-fw-tue-rg-afzzzz", 2);
        }
        if region == "IR" {
            check("fa", first);
        }
    }
    let hours = function(
        &mut engine,
        "tag => new Intl.Locale(tag).getHourCycles()[0]",
    );
    let (line, data) = resource(&fixture, "timeData{");
    for (line, locale, body) in resource_entries(data, line) {
        if !locale.contains('_') {
            continue;
        }
        let (offset, preferred) = resource(body, "preferred{");
        let which = String::from_utf16(&quoted(preferred)[0]).unwrap();
        let want = match which.as_str() {
            "K" => "h11",
            "h" => "h12",
            "H" => "h23",
            "k" => "h24",
            _ => panic!("invalid hour symbol {which}"),
        };
        let got = call(&mut engine, &hours, &[&locale.replace('_', "-")]);
        group.compare(
            format_args!("{}:{locale}", line + offset),
            want,
            got.as_str(),
        );
    }
    let calendars = function(
        &mut engine,
        "tag => new Intl.Locale(tag).getCalendars().join(' ')",
    );
    let (line, data) = resource(&fixture, "calendarPreferenceData{");
    for (line, region, body) in resource_entries(data, line) {
        let want = quoted(body)
            .iter()
            .map(|units| match String::from_utf16(units).unwrap() {
                name if name == "gregorian" => "gregory".to_owned(),
                name if name == "ethiopic-amete-alem" => "ethioaa".to_owned(),
                name => name,
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mut check = |tag: &str, want: &str| {
            let got = call(&mut engine, &calendars, &[tag]);
            group.compare(format_args!("{line}:{tag}"), want, got.as_str());
        };
        check(&format!("und-{region}"), &want);
        if region == "TH" {
            for tag in [
                "th",
                "en-US-u-rg-thzzzz",
                "en-u-sd-th10",
                "th-TH-u-rg-uszzzz",
            ] {
                check(tag, &want);
            }
            check("th-u-ca-gregory", "gregory");
        }
        if region == "001" {
            check("en-US", &want);
        }
    }
}

fn numbering_systems(group: &mut Group) {
    let data = group.fixture("icu4c/source/data/misc/numberingSystems.txt");
    let (line, body) = resource(&data, "numberingSystems{");
    let mut names = Vec::new();
    for (_, name, data) in resource_entries(body, line) {
        if data.contains("algorithmic:int{0}") {
            names.push(name);
        } else {
            assert!(data.contains("algorithmic:int{1}"));
            group.exclude("Algorithmic numbering systems have no decimal digit mapping");
        }
    }
    names.sort_unstable();
    let mut engine = engine();
    let supported = function(
        &mut engine,
        "() => Intl.supportedValuesOf('numberingSystem').join(' ')",
    );
    group.compare(
        line + 1,
        names.join(" "),
        call(&mut engine, &supported, &[]),
    );
}

fn numbering_default(group: &mut Group, icu_name: &str) {
    let data = group.fixture(&format!("icu4c/source/data/locales/{icu_name}.txt"));
    let (line, block) = resource(&data, "NumberElements{");
    let (offset, value) = resource(block, "default{");
    let want = String::from_utf16(&quoted(value)[0]).unwrap();
    let mut engine = engine();
    let numbers = function(
        &mut engine,
        "tag => new Intl.Locale(tag).getNumberingSystems().join(' ')",
    );
    let mut check = |tag: &str| {
        let got = call(&mut engine, &numbers, &[tag]);
        group.compare(format_args!("{}:{tag}", line + offset + 1), &want, &got);
    };
    check(&icu_name.replace('_', "-"));
    if icu_name == "bn" {
        check("bn-BD-1996");
        check(&format!("ar-EG-u-nu-{want}"));
    }
}

fn zone_services() -> [(&'static str, &'static str); 2] {
    [
        (
            "Intl.DateTimeFormat",
            "new Intl.DateTimeFormat('en', {timeZone}).resolvedOptions().timeZone",
        ),
        (
            "Temporal.ZonedDateTime",
            "new Temporal.ZonedDateTime(0n, timeZone).timeZoneId",
        ),
    ]
}

fn zone_resolver(engine: &mut sandbolt::Engine, expression: &str) -> sandbolt::Persistent {
    function(
        engine,
        &format!(
            "timeZone => {{try {{return {expression}}} catch(e) {{if (e instanceof RangeError) return e.name; throw e;}}}}"
        ),
    )
}

fn iana_ids(group: &mut Group) {
    let source = group.fixture("icu4c/source/test/cintltst/ccaltst.c");
    let mut engine = engine();
    for (service, expression) in zone_services() {
        let resolve = zone_resolver(&mut engine, expression);
        for (line, row) in table(&source, "IanaTimeZoneIDTestData TESTDATA[]") {
            let row = row.trim_start_matches('{').trim_end_matches('}');
            let (id, expected) = row.split_once(',').unwrap();
            let (id, expected) = (id.trim(), expected.trim());
            if expected == "0" {
                assert_eq!(id, "0");
                break;
            }
            if id == "0" {
                group.exclude("A null C pointer is not a JS time zone identifier");
                continue;
            }
            let id = if id == "UNKNOWN" {
                "Etc/Unknown".to_owned()
            } else {
                String::from_utf16(&quoted(id)[0]).unwrap()
            };
            // ECMA-402 preserves link IDs here. ICU's
            // ucal_getIanaTimeZoneID follows them.
            let want = if expected == "UNKNOWN" {
                "RangeError"
            } else {
                &id
            };
            let got = call(&mut engine, &resolve, &[&id.to_ascii_lowercase()]);
            group.compare(format_args!("{line}:{service}"), want, got.as_str());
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
    for (service, expression) in zone_services() {
        let resolve = zone_resolver(&mut engine, expression);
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
