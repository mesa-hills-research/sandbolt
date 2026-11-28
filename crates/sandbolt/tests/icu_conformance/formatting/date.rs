// The resource and interval mappings follow Ekuma's 0BSD adapters.

use sandbolt::{JsEngine, Persistent};

use super::source::{Source, columns, from, literal, resource, table};
use crate::runner::{Group, call, engine, function};

pub(super) fn formats(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/testdata/format.txt");
    let data = resource(&data);
    let mut vm = engine();
    let fun = function(
        &mut vm,
        r#"(locale, calendar, zone, spec, date) => {
        const opts = {calendar, timeZone: zone};
        const pattern = spec.startsWith("PATTERN=");
        if (pattern) {
            opts.era = "short";
            opts.year = spec === "PATTERN=G yy" ? "2-digit" : "numeric";
        } else {
            for (const setting of spec.split(",")) {
                const [key, style] = setting.split("=");
                opts[key.toLowerCase() + "Style"] = style.replace("RELATIVE_", "").toLowerCase();
            }
        }
        let ms;
        if (date.startsWith("MILLIS=")) {
            ms = Number(date.slice(7));
        } else {
            const relative = date.startsWith("RELATIVE_ADD:");
            const fields = Object.fromEntries((relative ? date.slice(13) : date).split(",").map(s => s.split("=")));
            const months = ["JANUARY", "FEBRUARY", "MARCH", "APRIL", "MAY", "JUNE", "JULY", "AUGUST",
                            "SEPTEMBER", "OCTOBER", "NOVEMBER", "DECEMBER"];
            const m = fields.MONTH ?? "0";
            const month = Number.isNaN(+m) ? months.indexOf(m) + 1 : +m + 1;
            const monthCode = "M" + String(month).padStart(2, "0") + (fields.IS_LEAP_MONTH === "1" ? "L" : "");
            const bag = {calendar, timeZone: zone, monthCode, day: relative ? 1 : +(fields.DATE ?? 1),
                         hour: +(fields.HOUR_OF_DAY ?? 0), minute: +(fields.MINUTE ?? 0), second: +(fields.SECOND ?? 0)};
            if (fields.ERA !== undefined) {
                bag.era = (calendar === "roc" ? ["broc", "roc"] : ["bce", "ce"])[+fields.ERA];
                bag.eraYear = +fields.YEAR;
            } else {
                bag.year = relative ? 2000 : +(fields.EXTENDED_YEAR ?? fields.YEAR);
            }
            ms = Temporal.ZonedDateTime.from(bag).epochMilliseconds;
        }
        const fmt = new Intl.DateTimeFormat(locale, opts);
        if (!pattern) return fmt.format(ms);
        const parts = fmt.formatToParts(ms);
        return ["era", "year"].map(type => parts.find(p => p.type === type).value).join(" ");
    }"#,
    );
    for section in &data.child("TestData").children {
        if !section
            .child("Settings")
            .children
            .iter()
            .any(|row| row.child("Type").values == ["date_format"])
        {
            continue;
        }
        assert_eq!(
            section.child("Headers").values,
            ["locale", "zone", "spec", "date", "str"]
        );
        for row in &section.child("Cases").children {
            let [locale, zone, spec, date, want] = row.values[..] else {
                panic!("invalid date case at {}", row.line)
            };
            if (spec.starts_with("PATTERN=") && !matches!(spec, "PATTERN=G y" | "PATTERN=G yy"))
                || spec.contains("RELATIVE_")
                    && (date.starts_with("RELATIVE_") || spec.contains(','))
            {
                continue;
            }
            let (locale, calendar) = locale
                .split_once("@calendar=")
                .unwrap_or((locale, "gregory"));
            let calendar = if calendar == "gregorian" {
                "gregory"
            } else {
                calendar
            };
            let zone = if zone.is_empty() {
                "America/Los_Angeles"
            } else {
                zone
            };
            let actual = call(
                &mut vm,
                &fun,
                &[&locale.replace('_', "-"), calendar, zone, spec, date],
            );
            group.compare(row.line, want, &actual);
        }
    }
}

struct Intervals {
    vm: JsEngine,
    format: Persistent,
}

const PACIFIC: &str = "America/Los_Angeles";

impl Intervals {
    fn new() -> Self {
        let mut vm = engine();
        let format = function(
            &mut vm,
            r#"(locale, skeleton, zone, a, b) => {
            const options = {timeZone: zone, calendar: "gregory"};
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
                    case "m": options.minute = width; break;
                    case "s": options.second = width; break;
                    case "S": options.fractionalSecondDigits = n; break;
                    default: throw Error("Unmapped date field " + field);
                }
            }
            const ms = input => {
                if (!input.includes(" ")) return Number(input);
                const [year, month, day, hour, minute, second, millisecond] = input.split(" ").map(Number);
                return Temporal.ZonedDateTime.from({year, month, day, hour, minute, second, millisecond,
                                                    timeZone: zone}).epochMilliseconds;
            };
            return new Intl.DateTimeFormat(locale, options).formatRange(ms(a), ms(b));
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
        } = input;
        let actual = call(
            &mut self.vm,
            &self.format,
            &[locale, skeleton, zone, start, end],
        );
        group.compare(case, want, &actual);
    }
}

struct Range<'a> {
    locale: &'a str,
    skeleton: &'a str,
    zone: &'a str,
    start: &'a str,
    end: &'a str,
}

pub(super) fn cpp_intervals(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/dtifmtts.cpp");
    let src = Source::new(&data);
    let mut checks = Intervals::new();
    for row in table(src.from("::testFormatMillisecond() {"), "kTestCases [] =") {
        let c = columns(row.text, 13);
        if c[11] == "nullptr" {
            continue;
        }
        let skeleton = literal(c[11]);
        // A change in a larger unit outside the skeleton needs a separate
        // adaptation of ICU's range identity tests.
        let fields = ['h', 'm', 's', 'S'];
        let first = fields
            .iter()
            .position(|&field| skeleton.contains(field))
            .unwrap();
        if (0..first).any(|i| c[3 + i] != c[7 + i]) {
            continue;
        }
        let endpoint = |time: &[&str]| {
            format!(
                "{} {} {} {}",
                c[0],
                c[1].parse::<i64>().unwrap() + 1,
                c[2],
                time.join(" ")
            )
        };
        checks.compare(
            group,
            row.line,
            Range {
                locale: "en",
                skeleton: &skeleton,
                zone: PACIFIC,
                start: &endpoint(&c[3..7]),
                end: &endpoint(&c[7..11]),
            },
            &literal(c[12]),
        );
    }
}

pub(super) fn java_intervals(group: &mut Group) {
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
                },
                &literal(want.text),
            );
        }
    }
}
