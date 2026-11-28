// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use std::collections::BTreeMap;

use super::runner::{Group, Release, Suite, call, engine, function};
use super::source::table;

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "calendar.txt", resource);
    suite.add(Release::Cldr49, "caltestdata.h", lunar);
    suite.add(
        Release::Cldr49,
        "calendar-arithmetic/PersianTest.java",
        persian,
    );
}

fn month_code(month: i32, leap: i32) -> String {
    format!("M{month:02}{}", if leap == 1 { "L" } else { "" })
}

fn persian(group: &mut Group) {
    let fixture = group
        .fixture("icu4j/main/core/src/test/java/com/ibm/icu/dev/test/calendar/PersianTest.java");
    let mut engine = engine();
    let convert = function(
        &mut engine,
        r#"(calendar, year, month, day, target) => {
        try {
            const d = Temporal.PlainDate.from({calendar, year: +year, month: +month, day: +day}, {overflow:'reject'}).withCalendar(target);
            return [d.year, d.month, d.day].join(' ');
        } catch(e) {
            if (e instanceof RangeError) return e.name;
            throw e;
        }
    }"#,
    );
    for (line, row) in table(&fixture, "final int[] DATA =") {
        let [gy, gm, gd, py, pm, pd]: [&str; 6] = row
            .split(',')
            .map(str::trim)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        for (orig, target, [y, m, d], want) in [
            ("iso8601", "persian", [gy, gm, gd], [py, pm, pd]),
            ("persian", "iso8601", [py, pm, pd], [gy, gm, gd]),
        ] {
            let got = call(&mut engine, &convert, &[orig, y, m, d, target]);
            group.compare(format_args!("{line}:{orig}"), want.join(" "), got);
        }
    }
}

fn lunar(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/caltestdata.h");
    let mut rows = fixture
        .lines()
        .enumerate()
        .skip_while(|(_, row)| !row.contains("static const GregoToLunar gregoToLunar[] = {"));
    assert!(
        rows.next().is_some(),
        "caltestdata.h is missing the lunar mapping table"
    );
    let mut engine = engine();
    let convert = function(
        &mut engine,
        r#"(calendar, year, monthCode, day, target) => {
        try {
            const d = Temporal.PlainDate.from({calendar, year: +year, monthCode, day: +day}, {overflow:'reject'}).withCalendar(target);
            return [d.year, d.monthCode, d.day].join(' ');
        } catch (e) {
            if (e instanceof RangeError) return e.name;
            throw e;
        }
    }"#,
    );
    for (i, row) in rows {
        let line = i + 1;
        if row.trim_start().starts_with("//#") {
            group.exclude("ICU disables this lunar mapping");
            continue;
        }
        let row = row.split("//").next().unwrap().trim();
        if row.is_empty() {
            continue;
        }
        let [gy, gm, gd, cycle, lm, lp, ld]: [i32; 7] = row
            .trim_matches(['{', '}', ',', ' '])
            .split(',')
            .map(|v| v.trim().parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        if gy == 0 {
            return;
        }
        let cy = if (gy - 1864) % 60 + 1 == cycle {
            gy
        } else {
            gy - 1
        };
        assert_eq!((cy - 1864) % 60 + 1, cycle, "caltestdata.h:{line}");
        let solar = (gy.to_string(), month_code(gm, 0), gd.to_string());
        let lunar = (cy.to_string(), month_code(lm, lp), ld.to_string());
        for (from, to, input, output) in [
            ("gregory", "chinese", &solar, &lunar),
            ("chinese", "gregory", &lunar, &solar),
        ] {
            let got = call(
                &mut engine,
                &convert,
                &[from, &input.0, &input.1, &input.2, to],
            );
            group.compare(
                format_args!("{line}:{from}"),
                format!("{} {} {}", output.0, output.1, output.2),
                got,
            );
        }
    }
    panic!("caltestdata.h is missing the lunar table terminator");
}

type Fields<'a> = BTreeMap<&'a str, i32>;

fn fields<'a>(text: &'a str, inherit: &Fields<'_>) -> Fields<'a> {
    text.split(',')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap();
            let value = match value {
                "" => inherit[key],
                "JANUARY" => 0,
                "FEBRUARY" => 1,
                "JUNE" => 5,
                "AUGUST" => 7,
                "OCTOBER" => 9,
                _ => value.parse().unwrap(),
            };
            (key, value)
        })
        .collect()
}

fn calendar_result(calendar: &str, fields: &Fields<'_>) -> (String, String, String, String) {
    let year = fields
        .get("EXTENDED_YEAR")
        .or_else(|| fields.get("YEAR"))
        .unwrap()
        .to_string();
    let era = match (calendar, fields.get("ERA")) {
        ("roc", Some(0)) => "broc",
        ("roc", Some(1)) => "roc",
        ("gregory", Some(0)) => "bce",
        ("gregory", Some(1)) => "ce",
        (_, None) => "",
        _ => panic!("unexpected calendar {calendar} era"),
    };
    let code = month_code(
        fields["MONTH"] + 1,
        fields.get("IS_LEAP_MONTH").copied().unwrap_or(0),
    );
    (year, era.to_owned(), code, fields["DATE"].to_string())
}

fn resource(group: &mut Group) {
    let mut engine = engine();
    let plain = function(
        &mut engine,
        r#"(calendar, y, era, monthCode, d, target, eraResult, amount, unit) => {
        try {
            const yearFields = era ? {era, eraYear: +y} : {year: +y};
            let date = Temporal.PlainDate.from({calendar, ...yearFields, monthCode, day: +d}, {overflow:'reject'});
            if (unit) date = date.add({[unit]: +amount});
            date = date.withCalendar(target);
            return [eraResult ? date.era + ' ' + date.eraYear : date.year, date.monthCode, date.day].join(' ');
        } catch (e) {
            if (e instanceof RangeError) return e.name;
            throw e;
        }
    }"#,
    );
    let zoned = function(
        &mut engine,
        "(ms, years) => Temporal.Instant.fromEpochMilliseconds(+ms).toZonedDateTimeISO('America/Los_Angeles').withCalendar('hebrew').add({years:+years}).epochMilliseconds.toString()",
    );
    let fixture = group.fixture("icu4c/source/test/testdata/calendar.txt");
    let mut cases = false;
    let mut fields_in_case = Vec::new();
    let mut first = 0;
    for (i, row) in fixture.lines().enumerate() {
        let line = i + 1;
        let row = row.split("//").next().unwrap().trim();
        if row == "Cases {" {
            cases = true;
            continue;
        }
        if !cases {
            continue;
        }
        if let Some(row) = row.strip_prefix('"') {
            let (value, _) = row.split_once('"').unwrap();
            if fields_in_case.is_empty() {
                first = line;
            }
            fields_in_case.push(value);
            continue;
        }
        if row != "}," {
            if row == "}" {
                assert!(
                    fields_in_case.is_empty(),
                    "calendar.txt:{line} has an incomplete case"
                );
                cases = false;
            }
            continue;
        }
        let (locale, input, output, amount, unit) = match fields_in_case.as_slice() {
            [locale, input, output] => (*locale, *input, *output, "", ""),
            [_, _, "roll", _, _] => {
                group.exclude("Temporal has no field roll operation");
                fields_in_case.clear();
                continue;
            }
            [locale, input, "add", params, output] => {
                let (field, amount) = params.split_once('=').unwrap();
                let unit = match field {
                    "DATE" => "days",
                    "MONTH" => "months",
                    "YEAR" => "years",
                    _ => panic!("calendar.txt:{first}: {field}"),
                };
                (*locale, *input, *output, amount, unit)
            }
            _ => panic!("calendar.txt:{first} unexpected case fields"),
        };
        let (_, calendar) = locale.split_once("@calendar=").unwrap();
        fields_in_case.clear();
        if let Some(ms) = input.strip_prefix("MILLIS=") {
            assert_eq!((calendar, unit), ("hebrew", "years"));
            let got = call(&mut engine, &zoned, &[ms, amount]);
            group.compare(first, output.strip_prefix("MILLIS=").unwrap(), got.as_str());
            continue;
        }
        let input = fields(input, &Fields::new());
        let output = fields(output, &input);
        let target = if unit.is_empty() { "gregory" } else { calendar };
        let check =
            |group: &mut Group, engine: &mut sandbolt::JsEngine, from, to, input, output| {
                let (y, era, m, d) = calendar_result(from, input);
                let (want_y, want_era, want_m, want_d) = calendar_result(to, output);
                let want = if want_era.is_empty() {
                    format!("{want_y} {want_m} {want_d}")
                } else {
                    format!("{want_era} {want_y} {want_m} {want_d}")
                };
                let got = call(
                    engine,
                    &plain,
                    &[from, &y, &era, &m, &d, to, &want_era, amount, unit],
                );
                group.compare(format_args!("{first}:{from}"), want, got);
            };
        check(group, &mut engine, calendar, target, &input, &output);
        if unit.is_empty() {
            check(group, &mut engine, target, calendar, &output, &input);
        }
    }
}
