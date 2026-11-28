// The time-zone tables and style mappings follow Ekuma's 0BSD adapters.

use std::collections::BTreeSet;

use sandbolt::{JsEngine, Persistent};

use super::list::array;
use super::source::{Row, Source, columns, from, literal, literals, table};
use crate::runner::{Group, Release, Suite, call, engine, function};

pub(super) fn register(suite: &mut Suite) {
    suite.add(
        Release::Cldr49,
        "format/time-zone/dtfmttst.cpp",
        date_format,
    );
    suite.add(Release::Cldr49, "format/time-zone/tzfmttst.cpp", cpp_format);
    suite.add(
        Release::Cldr49,
        "format/time-zone/TimeZoneFormatTest.java",
        java_format,
    );
    suite.add(Release::Cldr49, "format/time-zone/tztest.cpp", zone_cases);
}

struct Display {
    vm: JsEngine,
    text: Persistent,
}

impl Display {
    fn new() -> Self {
        let mut vm = engine();
        let text = function(
            &mut vm,
            r#"(locale, timeZone, at, style) => {
                if (!Intl.DateTimeFormat.supportedLocalesOf(locale).length) return '!locale';
                try {
                    if (style === 'id') return new Intl.DateTimeFormat(locale, {timeZone}).resolvedOptions().timeZone;
                    if (style === 'temporal id') return new Temporal.ZonedDateTime(0n, timeZone).timeZoneId;
                    const instant = at.includes('T') ? Date.parse(at) : +at;
                    if (!Number.isFinite(instant)) throw Error('Invalid fixture date ' + at);
                    if (style === 'full date and time') {
                        return new Intl.DateTimeFormat(locale, {timeZone, dateStyle:'full', timeStyle:'full'}).format(instant);
                    }
                    const fmt = new Intl.DateTimeFormat(locale, {timeZone, timeZoneName:style});
                    const parts = fmt.formatToParts(instant);
                    const names = parts.filter(p => p.type === 'timeZoneName');
                    if (names.length !== 1 || parts.map(p => p.value).join('') !== fmt.format(instant))
                        return 'Inconsistent time-zone parts: ' + JSON.stringify(parts);
                    return names[0].value;
                } catch (e) {
                    if (style.endsWith('id') && e instanceof RangeError) return e.name;
                    throw e;
                }
            }"#,
        );
        Self { vm, text }
    }

    fn identifier(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        id: &str,
        want: &str,
    ) {
        self.check(
            group,
            format_args!("{case}:intl"),
            "en",
            id,
            JAN,
            "id",
            want,
        );
        self.check(
            group,
            format_args!("{case}:temporal"),
            "en",
            id,
            JAN,
            "temporal id",
            want,
        );
    }

    #[expect(clippy::too_many_arguments)]
    fn check(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        locale: &str,
        zone: &str,
        at: &str,
        style: &str,
        want: &str,
    ) {
        let actual = call(
            &mut self.vm,
            &self.text,
            &[&locale.replace('_', "-"), zone, at, style],
        );
        if actual == "!locale" {
            group.exclude("Locale outside Sandbolt's DateTimeFormat coverage");
        } else {
            group.compare(case, want, &actual);
        }
    }
}

fn instant(row: Row<'_>) -> &str {
    row.text
        .split(|c: char| !c.is_ascii_digit())
        .find(|part| part.len() >= 12)
        .expect("ICU epoch milliseconds")
}

fn format_rows(group: &mut Group, display: &mut Display, block: &[Row<'_>], marker: &str) {
    let jan = instant(from(block, "dateJan =")[0]);
    let jul = instant(from(block, "dateJul =")[0]);
    let mut row_text = String::new();
    let mut line = 0;
    for row in table(block, marker) {
        if row_text.is_empty() {
            line = row.line;
        }
        row_text.push_str(row.text);
        if !row.text.trim_end_matches(',').ends_with('}') {
            continue;
        }
        let c = columns(&row_text, 6);
        if c[0] == "nullptr" {
            return;
        }
        let locale = literal(c[0]);
        let zone = literal(c[1]);
        let at = match c[2] {
            "dateJan" => jan,
            "dateJul" => jul,
            value => panic!("line {line}: unknown time-zone fixture instant {value}"),
        };
        let style = c[3]
            .strip_prefix("UTZFMT_STYLE_")
            .or_else(|| c[3].strip_prefix("Style."))
            .unwrap();
        match style {
            "SPECIFIC_LONG" => {
                display.check(group, line, &locale, &zone, at, "long", &literal(c[4]))
            }
            "GENERIC_LONG" => display.check(
                group,
                line,
                &locale,
                &zone,
                at,
                "longGeneric",
                &literal(c[4]),
            ),
            "ZONE_ID" => display.identifier(group, line, &zone, &literal(c[4])),
            "GENERIC_LOCATION" | "EXEMPLAR_LOCATION" | "ZONE_ID_SHORT" => {
                group.exclude("ICU exposes a location name or CLDR zone key directly");
            }
            _ => panic!("line {line}: unknown time-zone format style {style}"),
        }
        row_text.clear();
    }
    assert!(
        row_text.is_empty(),
        "incomplete time-zone fixture record at {line}"
    );
}

fn cpp_format(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/tzfmttst.cpp");
    let src = Source::new(&fixture);
    let mut display = Display::new();
    format_rows(
        group,
        &mut display,
        src.from("::TestFormat() {"),
        "FormatTestData DATA[]",
    );
}

fn java_format(group: &mut Group) {
    let fixture = group.fixture(
        "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/format/TimeZoneFormatTest.java",
    );
    let src = Source::new(&fixture);
    let mut display = Display::new();
    format_rows(
        group,
        &mut display,
        src.from("void TestFormat()"),
        "Object[][] TESTDATA",
    );
    let block = src.from("void TestInheritedFormat()");
    let zone = literal(from(block, "TimeZone.getTimeZone(")[0].text);
    let at = instant(from(block, "cal.setTimeInMillis(")[0]);
    let row = from(
        from(block, "fmt.format(cal, sb, fp)"),
        "if (!sb.toString().equals(",
    )[0];
    display.check(
        group,
        row.line,
        "en",
        &zone,
        at,
        "longOffset",
        &literal(row.text),
    );
}

const JAN: &str = "2013-01-15T00:00:00Z";
const JUL: &str = "2013-07-15T00:00:00Z";

fn zone_cases(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/tztest.cpp");
    let src = Source::new(&fixture);
    let extra = group.fixture("icu4c/source/tools/tzcode/icuzones");
    let icu_only: BTreeSet<_> = extra
        .lines()
        .filter_map(|line| {
            let mut words = line.split_ascii_whitespace();
            match words.next()? {
                "Zone" => words.next(),
                "Link" => words.nth(1),
                _ => None,
            }
        })
        .collect();
    let mut display = Display::new();
    for row in table(src.from("::TestAliasedNames()"), "} kData[]") {
        if row.text.starts_with("/*") {
            continue;
        }
        for (i, id) in literals(row.text).iter().enumerate() {
            let want = if icu_only.contains(id.as_str()) {
                "RangeError"
            } else {
                id
            };
            display.identifier(
                group,
                format!("{}:{i}", row.line),
                &id.to_ascii_lowercase(),
                want,
            );
        }
    }
    for row in table(src.from("::TestDisplayName()"), "} kData[]") {
        let c = columns(row.text, 3);
        let want = literal(c[2]);
        if want.is_empty() {
            break;
        }
        let at = if c[0] == "true" { JUL } else { JAN };
        let style = match c[1] {
            "TimeZone::SHORT" | "TimeZone::SHORT_COMMONLY_USED" => "short",
            "TimeZone::LONG" => "long",
            "TimeZone::SHORT_GENERIC" => "shortGeneric",
            "TimeZone::LONG_GENERIC" => "longGeneric",
            "TimeZone::LONG_GMT" => "longOffset",
            "TimeZone::SHORT_GMT" | "TimeZone::GENERIC_LOCATION" => {
                group.exclude("Intl does not select an RFC 822 offset or location name directly");
                continue;
            }
            style => panic!(
                "line {}: unknown displayed time-zone style {style}",
                row.line
            ),
        };
        display.check(
            group,
            row.line,
            "en",
            "America/Los_Angeles",
            at,
            style,
            &want,
        );
    }
    for row in src.table("zoneDisplayTestData []") {
        let text: String = row
            .text
            .split("/*")
            .enumerate()
            .filter_map(|(i, s)| {
                if i == 0 {
                    Some(s)
                } else {
                    s.split_once("*/").map(|(_, tail)| tail)
                }
            })
            .collect();
        let c = columns(&text, 5);
        if c[0] == "nullptr" {
            break;
        }
        let zone = literal(c[0]);
        let locale = literal(c[1]);
        let style = if c[3] == "TimeZone::LONG" {
            "long"
        } else {
            "short"
        };
        let at = if c[2] == "true" {
            match (zone.as_str(), style) {
                ("Australia/Perth", "long") => "2007-01-15T00:00:00Z",
                ("Australia/Perth" | "Pacific/Honolulu", _) => {
                    group.exclude("Intl selects daylight or standard from the actual instant");
                    continue;
                }
                _ => JUL,
            }
        } else if zone == "America/Sao_Paulo" {
            JUL
        } else {
            JAN
        };
        display.check(group, row.line, &locale, &zone, at, style, &literal(c[4]));
    }
}

fn date_format(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/dtfmttst.cpp");
    let src = Source::new(&fixture);
    let mut display = Display::new();
    for row in src.table("*fallbackTests[][6]") {
        let c = columns(row.text, 6);
        if c[0] == "nullptr" {
            break;
        }
        let locale = literal(c[0]);
        let zone = literal(c[1]);
        let at = literal(c[2]);
        let style = match literal(c[3]).as_str() {
            "z" => "short",
            "zzzz" => "long",
            "v" => "shortGeneric",
            "vvvv" => "longGeneric",
            "ZZZZ" | "OOOO" => "longOffset",
            "O" => "shortOffset",
            "V" | "VV" | "VVV" | "VVVV" => {
                group.exclude("ICU exposes a location name or identifier directly");
                continue;
            }
            p if p.starts_with(['Z', 'X', 'x']) => {
                group.exclude("Intl does not select an RFC 822 or ISO 8601 zone offset");
                continue;
            }
            p => panic!("line {}: unknown displayed time-zone pattern {p}", row.line),
        };
        display.check(group, row.line, &locale, &zone, &at, style, &literal(c[4]));
    }
    field_positions(group, &mut display, &src);
    let block = src.from("DateFormatTest::TestLocaleDateFormat()");
    for (locale, marker) in [
        ("en-US", "UnicodeString expectedUS"),
        ("fr", "UnicodeString expectedFRENCH"),
    ] {
        let row = from(block, marker)[0];
        display.check(
            group,
            row.line,
            locale,
            "America/Los_Angeles",
            "1997-09-15T07:00:00Z",
            "full date and time",
            &literal(row.text),
        );
    }
}

fn field_positions(group: &mut Group, display: &mut Display, src: &Source<'_>) {
    let fields = array(src.rows(), "char* DATEFORMAT_FIELD_NAMES[]");
    let block = src.from("::TestFieldPosition() {");
    let at = instant(from(block, "UDate aug13 =")[0]);
    let zone = literal(from(block, "TimeZone* PT =")[0].text);
    let mut index = 0;
    let mut alternate = false;
    for row in from(block, "char* EXPECTED[]").iter().skip(1) {
        match row.text {
            "};" => break,
            "#else" => alternate = true,
            "#endif" => alternate = false,
            _ if !alternate => {
                for (i, want) in literals(row.text).into_iter().enumerate() {
                    let kind = index / fields.len();
                    let field = &fields[index % fields.len()];
                    index += 1;
                    if want.is_empty() {
                        continue;
                    }
                    let locale = if kind == 1 { "fr-FR" } else { "en-US" };
                    let long = kind != 2;
                    let style = match (field.as_str(), long) {
                        ("TIMEZONE_FIELD", false) => "short",
                        ("TIMEZONE_FIELD", true) => "long",
                        ("GENERIC_TIMEZONE_FIELD", false) => "shortGeneric",
                        ("GENERIC_TIMEZONE_FIELD", true) => "longGeneric",
                        ("TIMEZONE_LOCALIZED_GMT_OFFSET_FIELD", false) => "shortOffset",
                        ("TIMEZONE_LOCALIZED_GMT_OFFSET_FIELD", true) => "longOffset",
                        _ => continue,
                    };
                    display.check(
                        group,
                        format!("{}:{i}", row.line),
                        locale,
                        &zone,
                        at,
                        style,
                        &want,
                    );
                }
            }
            _ => (),
        }
    }
    assert_eq!(index, fields.len() * 4);
}
