// The date interval tables and field mappings follow Ekuma's 0BSD adapters.

use std::collections::BTreeMap;

use sandbolt::{Engine, Persistent};

use super::source::{Row, Source, Span, columns, from, literal, literals, positioned_parts, table};
use crate::runner::{Group, Release, Suite, call, engine, function};

pub(super) fn register(suite: &mut Suite) {
    suite.add(
        Release::Cldr49,
        "format/cdateintervalformattest.c",
        c_intervals,
    );
    suite.add(Release::Cldr49, "format/dtifmtts.cpp", cpp_intervals);
    suite.add(
        Release::Cldr49,
        "format/JavaTimeFormatTest.java",
        java_intervals,
    );
}

struct Intervals {
    vm: Engine,
    format: Persistent,
}

const PACIFIC: &str = "America/Los_Angeles";

impl Intervals {
    fn new() -> Self {
        let mut vm = engine();
        let format = function(
            &mut vm,
            r#"(locale, skeleton, zone, a, b, clock, op) => {
            const lang = locale.split("-")[0];
            const calendar = locale.includes("-ca-japanese") ? "japanese" : locale.includes("-ca-roc") ? "roc" : lang === "th" ? "buddhist" : "gregory";
            const options = {timeZone: zone, calendar};
            for (const field of skeleton.match(/(.)\1*/g)) {
                const ch = field[0], n = field.length;
                const width = n === 2 ? "2-digit" : "numeric";
                const name = n === 4 ? "long" : n === 5 ? "narrow" : "short";
                switch (ch) {
                    case "y": options.year = width; break;
                    case "M": options.month = n > 2 ? name : width; break;
                    case "d": options.day = width; break;
                    case "E": case "e": options.weekday = name; break;
                    case "G": options.era = name; break;
                    case "H": case "h": case "K": case "k": case "j": case "J": case "C": {
                        options.hourCycle = clock;
                        options.hour = (clock === "h23" || clock === "h24") && lang !== "ja" ? "2-digit" : "numeric";
                        if (ch === "C" && lang === "hi") options.dayPeriod = "short";
                        break;
                    }
                    case "a": break;
                    case "B": options.dayPeriod = name; break;
                    case "m": options.minute = width; break;
                    case "s": options.second = width; break;
                    case "S": options.fractionalSecondDigits = n; break;
                    case "z": options.timeZoneName = name; break;
                    case "v": options.timeZoneName = name + "Generic"; break;
                    default: throw Error("Unmapped date field " + field);
                }
            }
            const ms = input => {
                if (!input.includes(" ")) return Number(input);
                const [year, month, day, hour, minute, second, millisecond] = input.split(" ").map(Number);
                return Temporal.ZonedDateTime.from({year, month, day, hour, minute, second, millisecond,
                                                    timeZone: zone}).epochMilliseconds;
            };
            const fmt = new Intl.DateTimeFormat(locale, options);
            if (op === "format") return fmt.formatRange(ms(a), ms(b));
            const parts = fmt.formatRangeToParts(ms(a), ms(b));
            if (parts.map(p => p.value).join("") !== fmt.formatRange(ms(a), ms(b)))
                return "Inconsistent parts: " + JSON.stringify(parts);
            if (op === "minute") {
                let offset = 0;
                for (const part of parts) {
                    if (part.type === "minute") return [offset, offset + part.value.length, part.value].join(":");
                    offset += part.value.length;
                }
                return "0:0:";
            }
            if (op === "sources") return [...new Set(parts.map(p => p.source))].sort().join(" ");
            if (op === "clock") return ["second", "hour"].map(type => parts.find(p => p.type === type)?.value).join(" ");
            if (op === "startSpan") {
                let offset = 0, start = -1, end = -1;
                for (const part of parts) {
                    if (part.source === "startRange") {
                        if (start < 0) start = offset;
                        end = offset + part.value.length;
                    }
                    offset += part.value.length;
                }
                return start + ":" + end;
            }
            return parts.map(p => [p.source, p.type, p.value].join(" ")).join("\n");
        }"#,
        );
        Self { vm, format }
    }

    fn compare(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        input: Range<'_>,
        want: &str,
    ) {
        let Range {
            locale,
            skeleton,
            zone,
            start,
            end,
            op,
        } = input;
        if locale == "root" {
            group.exclude("Intl.DateTimeFormat cannot select ICU’s root locale");
            return;
        }
        let mut clock = "";
        let mut i = 0;
        while i < skeleton.len() {
            let ch = skeleton.as_bytes()[i];
            let n = skeleton.as_bytes()[i..]
                .iter()
                .take_while(|&&c| c == ch)
                .count();
            if matches!(ch, b'H' | b'h' | b'K' | b'k' | b'j' | b'J' | b'C') {
                clock = hour_cycle(locale, ch);
                if matches!(clock, "h11" | "h12") && (ch == b'J' || n > 2) {
                    group.exclude(
                        "Intl cannot suppress the 12-hour period or set its fixed AM/PM width",
                    );
                    return;
                }
            }
            if ch == b'b' || ch == b'a' && n > 3 || ch == b'y' && n > 2 {
                group.exclude(
                    "ICU requests noon/midnight, fixed AM/PM width, or minimum year width",
                );
                return;
            }
            i += n;
        }
        let actual = call(
            &mut self.vm,
            &self.format,
            &[locale, skeleton, zone, start, end, clock, op],
        );
        group.compare(case, want, &actual);
    }
}

#[derive(Clone, Copy)]
struct Range<'a> {
    locale: &'a str,
    skeleton: &'a str,
    zone: &'a str,
    start: &'a str,
    end: &'a str,
    op: &'a str,
}

fn hour_cycle(locale: &str, ch: u8) -> &'static str {
    let lang = locale.split('-').next().unwrap();
    let preferred = locale.split_once("-hc-").map_or("", |(_, v)| v);
    if matches!(ch, b'j' | b'J') {
        match preferred {
            "h11" => return "h11",
            "h12" => return "h12",
            "h23" => return "h23",
            "h24" => return "h24",
            _ => (),
        }
    }
    let use_24 = match ch {
        b'H' | b'k' => true,
        b'h' | b'K' => false,
        _ => lang == "de",
    };
    match (use_24, preferred, lang) {
        (true, "h24", _) => "h24",
        (true, _, _) => "h23",
        (false, "h11", _) | (false, _, "ja") => "h11",
        _ => "h12",
    }
}

fn integer(s: &str) -> i64 {
    s.trim().trim_end_matches(".0").parse().unwrap()
}

fn c_intervals(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/cdateintervalformattest.c");
    let src = Source::new(&data);
    let mut dates = BTreeMap::new();
    let mut zones = BTreeMap::new();
    for row in src.rows() {
        if let Some(def) = row.text.strip_prefix("#define Date") {
            let mut words = def.split_ascii_whitespace();
            let name = format!("Date{}", words.next().unwrap());
            dates.insert(name, integer(words.next().unwrap()));
        } else if let Some(def) = row.text.strip_prefix("static const char tz") {
            let name = format!("tz{}", def.split_once("[]").unwrap().0);
            zones.insert(name, literal(row.text));
        }
    }
    let mut checks = Intervals::new();
    for row in src.table("DateIntervalFormatTestItem testItems[]") {
        let c = columns(row.text, 7);
        if c[0] == "NULL" {
            continue;
        }
        if c[2] != "CAP_NONE" {
            group.exclude("Intl does not select an ICU capitalization context");
            continue;
        }
        let (base, delta) = c[5].split_once(" + ").unwrap();
        let (value, unit) = delta.split_once('*').unwrap();
        let unit = match unit {
            "_HOUR" => 3_600_000,
            "_DAY" => 86_400_000,
            _ => panic!("unknown interval unit {unit}"),
        };
        let end = dates[base] + integer(value) * unit;
        checks.compare(
            group,
            row.line,
            Range {
                locale: &literal(c[0]),
                skeleton: &literal(c[1]),
                zone: &zones[c[3]],
                start: &dates[c[4]].to_string(),
                end: &end.to_string(),
                op: "format",
            },
            &literal(c[6]),
        );
    }
    minute_positions(group, &mut checks, &src);
    let block = src.from("static void TestFormatToResult(void) {");
    let start = dates["Date201009270800"];
    let input = Range {
        locale: "de",
        skeleton: "dMMMMyHHmm",
        zone: "UTC",
        start: &start.to_string(),
        end: &dates["Date201103021030"].to_string(),
        op: "format",
    };
    result_parts(
        group,
        &mut checks,
        from(block, "Field position test 1"),
        input,
    );
    result_parts(
        group,
        &mut checks,
        from(block, "Field position test 2"),
        Range {
            end: &(start + 7 * 3_600_000).to_string(),
            ..input
        },
    );
    // The calendar overload repeats the first two cases. The third assumes
    // Julian dates before the cutover. Only the fourth uses the proleptic
    // Gregorian calendar.
    group.exclude("ICU’s non-proleptic Gregorian cutover is not an Intl calendar");
    result_parts(
        group,
        &mut checks,
        from(
            src.from("static void TestFormatCalendarToResult(void) {"),
            "Field position test 4",
        ),
        Range {
            start: &dates["Date158210140000"].to_string(),
            end: &dates["Date158210160000"].to_string(),
            ..input
        },
    );
}

fn minute_positions(group: &mut Group, checks: &mut Intervals, src: &Source<'_>) {
    let start = src.from("UDate startTime =")[0]
        .text
        .split_once('=')
        .unwrap()
        .1;
    let start = integer(start.trim_end_matches(';'));
    let deltas = src
        .table("double deltas[]")
        .into_iter()
        .map(|row| integer(row.text.trim_end_matches(',')))
        .take_while(|&delta| delta >= 0)
        .collect::<Vec<_>>();
    for row in src.table("LocaleAndSkeletonItem locSkelItems[]") {
        let c = columns(row.text, 4);
        if c[0] == "NULL" {
            continue;
        }
        assert_eq!(c[2], "UDAT_MINUTE_FIELD");
        let locale = literal(c[0]);
        let skeleton = literal(c[1]);
        let cases = src.table(&format!("ExpectPosAndFormat {}[", c[3]));
        assert_eq!(cases.len(), deltas.len());
        let single = literal(columns(cases[0].text, 3)[2]);
        for (case, delta) in cases.into_iter().zip(&deltas) {
            let col = columns(case.text, 3);
            let want = literal(col[2]);
            let input = Range {
                locale: &locale,
                skeleton: &skeleton,
                zone: "UTC",
                start: &start.to_string(),
                end: &(start + delta).to_string(),
                op: "format",
            };
            checks.compare(group, case.line, input, &want);
            let begin: usize = col[0].parse().unwrap();
            let end: usize = col[1].parse().unwrap();
            let units = want.encode_utf16().collect::<Vec<_>>();
            let minute = String::from_utf16(&units[begin..end]).unwrap();
            checks.compare(
                group,
                format!("{}:minute", case.line),
                Range {
                    op: "minute",
                    ..input
                },
                &format!("{begin}:{end}:{minute}"),
            );
            if *delta != 0 && want == single {
                checks.compare(
                    group,
                    format!("{}:sources", case.line),
                    Range {
                        op: "sources",
                        ..input
                    },
                    "shared",
                );
            }
        }
    }
}

fn result_parts(group: &mut Group, checks: &mut Intervals, block: &[Row<'_>], input: Range<'_>) {
    let block = from(block, "expectedString = ");
    let row = block[0];
    let want = literal(row.text);
    checks.compare(group, row.line, input, &want);
    let mut fields = Vec::new();
    let mut sources = Vec::new();
    let units = want.encode_utf16().collect::<Vec<_>>();
    for row in table(block, "expectedFieldPositions[]") {
        let c = columns(row.text, 4);
        let start = c[2].parse().unwrap();
        let end = c[3].parse().unwrap();
        let label = match (c[0], c[1]) {
            ("UFIELD_CATEGORY_DATE_INTERVAL_SPAN", "0") => "startRange",
            ("UFIELD_CATEGORY_DATE_INTERVAL_SPAN", "1") => "endRange",
            ("UFIELD_CATEGORY_DATE", "UDAT_DATE_FIELD") => "day",
            ("UFIELD_CATEGORY_DATE", "UDAT_MONTH_FIELD") => "month",
            ("UFIELD_CATEGORY_DATE", "UDAT_YEAR_FIELD") => "year",
            ("UFIELD_CATEGORY_DATE", "UDAT_HOUR_OF_DAY0_FIELD") => "hour",
            ("UFIELD_CATEGORY_DATE", "UDAT_MINUTE_FIELD") => "minute",
            // ICU labels the 24-hour clock's Uhr suffix as AM/PM. Intl
            // treats it as literal text, so leave the UTF-16 interval
            // untyped.
            ("UFIELD_CATEGORY_DATE", "UDAT_AM_PM_FIELD")
                if input.locale == "de"
                    && String::from_utf16(&units[start..end]).unwrap() == "Uhr" =>
            {
                continue;
            }
            ("UFIELD_CATEGORY_DATE", "UDAT_AM_PM_FIELD") => "dayPeriod",
            _ => panic!("line {}: unknown date interval field", row.line),
        };
        let span = Span { label, start, end };
        if c[0] == "UFIELD_CATEGORY_DATE_INTERVAL_SPAN" {
            sources.push(span);
        } else {
            fields.push(span);
        }
    }
    checks.compare(
        group,
        format!("{}:parts", row.line),
        Range {
            op: "parts",
            ..input
        },
        &positioned_parts(&units, &fields, Some(&sources)),
    );
}

fn era_date(input: &str, buddhist: bool) -> String {
    let parts: Vec<_> = input.split_ascii_whitespace().collect();
    let (era, values) = if parts.len() == 5 {
        (parts[0], &parts[1..])
    } else {
        ("", parts.as_slice())
    };
    let [year, month, day, time] = *values else {
        panic!("unknown interval endpoint {input:?}")
    };
    let offset = if buddhist {
        -543
    } else {
        match era {
            "CE" => 0,
            "S" => 1925,
            "H" => 1988,
            "R" => 2018,
            _ => panic!("unknown interval era {input:?}"),
        }
    };
    format!(
        "{} {month} {day} {} 0",
        integer(year) + offset,
        time.replace(':', " ")
    )
}

fn cpp_intervals(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/dtifmtts.cpp");
    let src = Source::new(&data);
    let defs = group.fixture("icu4c/source/i18n/unicode/udat.h");
    let defs = Source::new(&defs);
    let mut checks = Intervals::new();
    let narrow = defs.from("#define JP_ERA_2019_NARROW")[0]
        .text
        .split_ascii_whitespace()
        .nth(2)
        .unwrap();
    let root = defs.from("#define JP_ERA_2019_ROOT")[0]
        .text
        .split_ascii_whitespace()
        .nth(2)
        .unwrap();
    for marker in ["::testFormat() {", "::testHourMetacharacters() {"] {
        let rows = table(src.from(marker), "char* DATA[]");
        assert_eq!(literal(rows[0].text), "GGGGG y MM dd HH:mm:ss");
        for row in &rows[1..] {
            let text = row
                .text
                .replace("JP_ERA_2019_NARROW", narrow)
                .replace("JP_ERA_2019_ROOT", root);
            let c = columns(&text, 5);
            let locale = literal(c[0]).replace('_', "-");
            let start = era_date(&literal(c[1]), locale == "th");
            let end = era_date(&literal(c[2]), locale == "th");
            checks.compare(
                group,
                row.line,
                Range {
                    locale: &locale,
                    skeleton: &literal(c[3]),
                    zone: PACIFIC,
                    start: &start,
                    end: &end,
                    op: "format",
                },
                &literal(c[4]),
            );
        }
    }
    for row in table(src.from("::testFormatMillisecond() {"), "kTestCases [] =") {
        let c = columns(row.text, 13);
        if c[11] == "nullptr" {
            continue;
        }
        let endpoint =
            |time: &[&str]| format!("{} {} {} {}", c[0], integer(c[1]) + 1, c[2], time.join(" "));
        checks.compare(
            group,
            row.line,
            Range {
                locale: "en",
                skeleton: &literal(c[11]),
                zone: PACIFIC,
                start: &endpoint(&c[3..7]),
                end: &endpoint(&c[7..11]),
                op: "format",
            },
            &literal(c[12]),
        );
    }
    let section = src.from("::testTicket20707() {");
    let locales = literals(from(section, "Locale locales[]")[0].text);
    let skeletons = literals(from(section, "for (const UnicodeString skeleton :")[0].text);
    let rows = table(section, "UnicodeString expected[][7]");
    assert_eq!(locales.len(), rows.len());
    for (locale, row) in locales.iter().zip(rows) {
        for (want, skel) in columns(row.text, skeletons.len())
            .into_iter()
            .zip(&skeletons)
        {
            let want = literal(want);
            let (op, want) = if let Some((seconds, hour)) = want.split_once(" (hour: ") {
                // The ICU append-item label is not a JavaScript clock field.
                // Its seconds and hour are observable without the label.
                (
                    "clock",
                    format!("{seconds} {}", hour.strip_suffix(')').unwrap()),
                )
            } else {
                ("format", want)
            };
            checks.compare(
                group,
                format!("{}:{skel}", row.line),
                Range {
                    locale,
                    skeleton: skel,
                    zone: "UTC",
                    start: "1563235200000",
                    end: "1563235200000",
                    op,
                },
                &want,
            );
        }
    }
    cpp_parts(group, &mut checks, &src);
    calendar_intervals(group, &mut checks, &src);
}

fn calendar_intervals(group: &mut Group, checks: &mut Intervals, src: &Source<'_>) {
    let block = src.from("::testTicket11583_2() {");
    let row = from(block, "UnicodeString expected(")[0];
    checks.compare(
        group,
        row.line,
        Range {
            locale: "es-US",
            skeleton: "yMMM",
            zone: PACIFIC,
            start: "1232364615000",
            end: "1328787015000",
            op: "format",
        },
        &literal(row.text),
    );
    // The inputs are Gregorian wall dates at 06:00 GMT. ICU then switches
    // to the ROC or Japanese calendar for the formatted range.
    for (marker, locale, cases) in [
        (
            "::testTicket21222ROCEraDiff() {",
            "zh-Hant-TW-u-ca-roc",
            [
                (
                    "both dates in MG Era",
                    "1912 1 2 6 0 0 0",
                    "1913 1 2 6 0 0 0",
                ),
                (
                    "prior MG Era and in MG Era",
                    "1911 1 2 6 0 0 0",
                    "1913 1 2 6 0 0 0",
                ),
                (
                    "both dates prior MG Era",
                    "1910 1 2 6 0 0 0",
                    "1911 1 2 6 0 0 0",
                ),
            ],
        ),
        (
            "::testTicket21222JapaneseEraDiff() {",
            "ja-u-ca-japanese",
            [
                (
                    "both dates in Reiwa",
                    "2019 5 4 6 0 0 0",
                    "2019 6 5 6 0 0 0",
                ),
                (
                    "both dates before Reiwa",
                    "2019 3 2 6 0 0 0",
                    "2019 4 3 6 0 0 0",
                ),
                (
                    "date before and in Reiwa",
                    "2019 3 2 6 0 0 0",
                    "2019 5 4 6 0 0 0",
                ),
            ],
        ),
    ] {
        for (label, start, end) in cases {
            let row = from(src.from(marker), label)[1];
            checks.compare(
                group,
                row.line,
                Range {
                    locale,
                    skeleton: "h",
                    zone: "UTC",
                    start,
                    end,
                    op: "format",
                },
                &literal(row.text),
            );
        }
    }
}

fn cpp_parts(group: &mut Group, checks: &mut Intervals, src: &Source<'_>) {
    let block = src.from("::testFormattedDateInterval() {");
    let input = Range {
        locale: "en-US",
        skeleton: "dMMMMy",
        zone: PACIFIC,
        start: "2018 7 20 0 0 0 0",
        end: "2018 7 25 0 0 0 0",
        op: "format",
    };
    result_parts(
        group,
        checks,
        from(block, "FormattedDateInterval test 1"),
        input,
    );
    result_parts(
        group,
        checks,
        from(block, "FormattedDateInterval identical dates"),
        Range {
            end: input.start,
            ..input
        },
    );
    let sample = from(block, "Expected output from format");
    let row = sample[1];
    let input = Range {
        end: "2018 8 3 0 0 0 0",
        ..input
    };
    checks.compare(group, row.line, input, &literal(row.text));
    let span_index = |marker| {
        from(sample, marker)[0]
            .text
            .split(',')
            .nth(1)
            .unwrap()
            .trim()
    };
    let span = format!(
        "{}:{}",
        span_index("Expect start index"),
        span_index("Expect end index")
    );
    checks.compare(
        group,
        format!("{}:startSpan", row.line),
        Range {
            op: "startSpan",
            ..input
        },
        &span,
    );
    let block = src.from("::testTicket20710_FieldIdentity() {");
    let row = from(block, "Span field should be in non-identity")[0];
    let input = Range {
        locale: "de-CH",
        skeleton: "eeeeMMMddyyhhmma",
        zone: "CET",
        start: "1563235200000",
        end: "1564235200000",
        op: "sources",
    };
    checks.compare(group, row.line, input, "endRange shared startRange");
    let row = from(block, "Span field should not be in identity")[0];
    checks.compare(
        group,
        row.line,
        Range {
            end: input.start,
            ..input
        },
        "shared",
    );
}

fn java_intervals(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/format/JavaTimeFormatTest.java",
    );
    let src = Source::new(&data);
    let section = src.from("void testDateIntervalFormat()");
    let skeleton = literal(from(section, "String intervalSkeleton =")[0].text);
    let mut checks = Intervals::new();
    let mut start = String::new();
    let mut end = String::new();
    let months = [
        "JANUARY",
        "FEBRUARY",
        "MARCH",
        "APRIL",
        "MAY",
        "JUNE",
        "JULY",
        "AUGUST",
        "SEPTEMBER",
        "OCTOBER",
        "NOVEMBER",
        "DECEMBER",
    ];
    for (i, row) in section.iter().enumerate() {
        if row.text.starts_with("LocalDateTime fromDt") {
            break;
        }
        if let Some((left, right)) = row.text.split_once("= LocalDate.of(") {
            let c = columns(right.strip_suffix(");").unwrap(), 3);
            let month = months
                .iter()
                .position(|&month| Some(month) == c[1].strip_prefix("Month."))
                .unwrap()
                + 1;
            let value = format!("{} {month} {} 0 0 0 0", c[0], c[2]);
            if left.ends_with("from ") {
                start = value;
            } else {
                end = value;
            }
        } else if row.text.starts_with("di.format(from, to,") {
            let want = section[i - 1];
            checks.compare(
                group,
                want.line,
                Range {
                    locale: "fr",
                    skeleton: &skeleton,
                    zone: "UTC",
                    start: &start,
                    end: &end,
                    op: "format",
                },
                &literal(want.text),
            );
        }
    }
}
