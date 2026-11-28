// Date generator tables and skeleton mappings follow Ekuma's 0BSD adapters.

use sandbolt::{JsEngine, Persistent};

use super::list::array;
use super::source::{Options, Row, Source, columns, from, literal, literals, table, uchars};
use crate::runner::{Group, Release, Suite, call, engine, function};

// 2006-03-04 01:05:07.891 UTC, with single-digit fields to expose padding.
const INSTANT: i64 = 1_141_434_307_891;
const MIDNIGHT: i64 = 1_141_430_400_000;
const AFTERNOON: i64 = INSTANT + 12 * 3_600_000;

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "format/date-pattern/dtptngts.cpp", cpp);
    suite.add(Release::Cldr49, "format/date-pattern/udatpg_test.c", c);
    suite.add(
        Release::Cldr49,
        "format/date-pattern/DateTimeGeneratorTest.java",
        java,
    );
}

struct Checks {
    vm: JsEngine,
    observe: Persistent,
}

struct Request {
    locale: String,
    calendar: String,
    numbers: &'static str,
    opts: Options,
}

struct Observation<'a> {
    at: i64,
    mode: &'a str,
    fields: &'a str,
}

impl Checks {
    fn new() -> Self {
        let mut vm = engine();
        let observe = function(
            &mut vm,
            r#"(locale, options, at, mode, fields) => {
            const opts = JSON.parse(options);
            const fmt = new Intl.DateTimeFormat(locale, opts);
            const parts = fmt.formatToParts(+at);
            const text = fmt.format(+at);
            if (parts.some(p => !p.value) || parts.map(p => p.value).join("") !== text)
                return "Inconsistent parts: " + JSON.stringify(parts);
            const resolved = fmt.resolvedOptions();
            if (resolved.calendar !== opts.calendar || resolved.numberingSystem !== opts.numberingSystem)
                return "Resolved calendar " + resolved.calendar + ", numbering system " + resolved.numberingSystem;
            const has = type => parts.some(p => p.type === type);
            const values = type => parts.filter(p => p.type === type).map(p => p.value);
            const latin = value => value.replace(/[٠-٩]/g, d => String("٠١٢٣٤٥٦٧٨٩".indexOf(d)));
            switch (mode) {
                case "text": return text;
                case "pattern": return parts.map(p => {
                    let value = fields.split(" ").includes(p.type) ? resolved[p.type] || "*" : p.value;
                    if (p.type === "era" && !opts.era) value = "*";
                    if (p.type === "hour") value += " " + resolved.hourCycle;
                    return p.type + " " + value;
                }).join("\n");
                case "includes": return fields.split(" ").some(has) ? "present" : parts.map(p => p.type).join(" ");
                case "fraction": return values("fractionalSecond").join(",");
                case "hour": return values("hour").map(s => Number(latin(s))).join(",");
                case "clock": return resolved.hourCycle + " " + Number(latin(values("hour")[0]));
                case "kind":
                    if (!has(fields) || !resolved[fields]) return JSON.stringify(parts);
                    if (fields === "dayPeriod") return "flexible";
                    return resolved.timeZoneName.replace(/^(short|long)/, "") || "specific";
                case "period": {
                    const a = values("dayPeriod")[0];
                    const b = fmt.formatToParts(+fields).find(p => p.type === "dayPeriod")?.value;
                    return a && b && a !== b ? "distinct" : JSON.stringify([a,b]);
                }
                case "iso": return /├|Minute/.test(text) ? text : "localized";
            }
            throw Error("Unknown observation " + mode);
        }"#,
        );
        Self { vm, observe }
    }

    fn compare(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        req: &Request,
        obs: Observation<'_>,
        want: &str,
    ) {
        let at = obs.at.to_string();
        let actual = call(
            &mut self.vm,
            &self.observe,
            &[&req.locale, &req.opts.json(), &at, obs.mode, obs.fields],
        );
        group.compare(case, want, &actual);
    }

    fn pattern(
        &mut self,
        group: &mut Group,
        line: usize,
        id: &str,
        skeleton: &str,
        pattern: &str,
        requested: bool,
    ) {
        let Some(mut req) = Request::new(id, skeleton, "UTC") else {
            return;
        };
        // ICU's append-item diagnostic text is not an Intl output format.
        // The day period and fraction are still independently observable.
        if pattern.contains('├') {
            let fraction = digits(req.numbers, &"891"[..skeleton.matches('S').count()]);
            for (mode, fields, want) in [
                ("kind", "dayPeriod", "flexible"),
                ("fraction", "", fraction.as_str()),
            ] {
                self.compare(
                    group,
                    format!("{line}:{mode}"),
                    &req,
                    Observation {
                        at: INSTANT,
                        mode,
                        fields,
                    },
                    want,
                );
            }
            return;
        }
        let mut fields = Vec::new();
        let mut parts = Vec::new();
        let mut quoted = false;
        let mut text = String::new();
        let mut chars = pattern.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.next_if_eq(&'\'').is_some() {
                    text.push('\'');
                } else {
                    quoted = !quoted;
                }
            } else if quoted || !c.is_ascii_alphabetic() {
                text.push(c);
            } else {
                if !text.is_empty() {
                    parts.push(format!("literal {text}"));
                    text.clear();
                }
                let mut n = 1;
                while chars.next_if_eq(&c).is_some() {
                    n += 1;
                }
                let (kind, value, by_width) = expected_field(c, n, &req);
                if !requested && kind == "hour" {
                    req.opts.text("hour", width(n));
                }
                if by_width {
                    fields.push(kind);
                }
                parts.push(format!("{kind} {value}"));
            }
        }
        assert!(!quoted, "line {line}: unclosed date pattern quote");
        if !text.is_empty() {
            parts.push(format!("literal {text}"));
        }
        self.compare(
            group,
            line,
            &req,
            Observation {
                at: INSTANT,
                mode: "pattern",
                fields: &fields.join(" "),
            },
            &parts.join("\n"),
        );
        if req.opts.has("dayPeriod") && matches!(req.locale.as_str(), "zh-TW" | "gu-IN") {
            self.compare(
                group,
                format!("{line}:period"),
                &req,
                Observation {
                    at: INSTANT,
                    mode: "period",
                    fields: &(INSTANT + 9 * 3_600_000).to_string(),
                },
                "distinct",
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fixed(
        &mut self,
        group: &mut Group,
        line: usize,
        id: &str,
        skeleton: &str,
        at: i64,
        zone: &str,
        want: &str,
    ) {
        let Some(mut req) = Request::new(id, skeleton, zone) else {
            return;
        };
        // getBestPattern's default matcher uses the locale's h width for
        // these English fixtures even when the input skeleton says hh.
        if id == "en" && zone == "UTC" && skeleton.contains("hh") {
            req.opts.text("hour", "numeric");
        }
        self.compare(
            group,
            line,
            &req,
            Observation {
                at,
                mode: "text",
                fields: "",
            },
            want,
        );
    }
}

fn width(n: usize) -> &'static str {
    if n == 2 { "2-digit" } else { "numeric" }
}
fn name_width(n: usize) -> &'static str {
    match n {
        4 => "long",
        5 => "narrow",
        _ => "short",
    }
}

impl Request {
    fn new(id: &str, skeleton: &str, zone: &str) -> Option<Self> {
        let (locale, keywords) = id.split_once('@').unwrap_or((id, ""));
        let locale = locale.replace('_', "-");
        let (mut calendar, numbers) = match locale.as_str() {
            "root" | "cn-ZH" | "und-IN" | "ja-TRADITIONAL" => return None,
            "ar-EG" => ("gregory", "arab"),
            "ars" => ("islamic-umalqura", "arab"),
            "ckb-IR" => ("persian", "arab"),
            "de-AT-u-ca-iso8601" | "de-CH-u-ca-iso8601" => ("iso8601", "latn"),
            _ => ("gregory", "latn"),
        };
        let mut opts = Options::default();
        opts.text("timeZone", zone);
        opts.text("numberingSystem", numbers);
        for kv in keywords.split(';').filter(|&part| !part.is_empty()) {
            let (key, value) = kv.split_once('=').unwrap();
            match key {
                "calendar" => calendar = value,
                "hours" => opts.text("hourCycle", value),
                "rg" => return None,
                _ => panic!("unknown ICU date keyword {key}"),
            }
        }
        // ICU's observational Hijri calendar is not one of the supported
        // CLDR calendar algorithms. Do not substitute another Hijri variant.
        if calendar == "islamic" {
            return None;
        }
        opts.text("calendar", calendar);
        for run in skeleton.as_bytes().chunk_by(|a, b| a == b) {
            let c = run[0];
            let n = run.len();
            let width = width(n);
            let name = name_width(n);
            match c {
                b'y' => opts.text("year", width),
                b'M' | b'L' => opts.text("month", if n > 2 { name } else { width }),
                b'd' if n <= 2 => opts.text("day", width),
                b'E' | b'e' | b'c' if n != 6 && (c == b'E' || n >= 3) => opts.text("weekday", name),
                b'G' => opts.text("era", name),
                b'H' | b'k' | b'h' | b'K' | b'j' | b'J' | b'C' => {
                    let mut width = width;
                    match c {
                        b'H' | b'k' | b'h' | b'K' => opts.raw("hour12", matches!(c, b'h' | b'K')),
                        b'J' if locale.starts_with("en") || locale == "zh-TW" => return None,
                        b'C' => {
                            if n.is_multiple_of(2) {
                                width = "2-digit";
                            }
                            match locale.as_str() {
                                "zh-TW" | "gu-IN" => {
                                    opts.text("dayPeriod", ["short", "long", "narrow"][(n - 1) / 2])
                                }
                                "en-BN" => return None,
                                "en" if n > 2 => return None,
                                _ => (),
                            }
                        }
                        _ => (),
                    }
                    opts.text("hour", width);
                }
                b'm' => opts.text("minute", width),
                b's' => opts.text("second", width),
                b'S' if n <= 3 => opts.raw("fractionalSecondDigits", n),
                b'B' => opts.text("dayPeriod", name),
                b'z' => opts.text("timeZoneName", name),
                b'v' => opts.text("timeZoneName", &format!("{name}Generic")),
                b'O' => opts.text("timeZoneName", &format!("{name}Offset")),
                b'Z' if n == 4 => opts.text("timeZoneName", "longOffset"),
                b'd' | b'S' | b'a' | b'b' | b'V' | b'X' | b'x' | b'Z' | b'Q' | b'q' | b'Y'
                | b'u' | b'U' | b'w' | b'W' | b'D' | b'F' | b'g' | b'A' | b'E' | b'e' | b'c' => {
                    return None;
                }
                _ => panic!("unknown ICU date field in {skeleton}"),
            }
        }
        Some(Self {
            locale,
            calendar: calendar.to_owned(),
            numbers,
            opts,
        })
    }
}

fn digits(system: &str, latin: &str) -> String {
    if system == "arab" {
        latin
            .chars()
            .map(|c| char::from_u32(u32::from(c) - u32::from('0') + u32::from('٠')).unwrap())
            .collect()
    } else {
        latin.to_owned()
    }
}

fn expected_field(c: char, n: usize, req: &Request) -> (&'static str, String, bool) {
    let english = req.locale == "en" || req.locale.starts_with("en-");
    let num = |value: usize| digits(req.numbers, &format!("{value:0n$}"));
    let name = |full: &str| match n {
        4 => full.to_owned(),
        5 => full[..1].to_owned(),
        _ => full[..3].to_owned(),
    };
    let by_width = |key| (key, name_width(n).to_owned(), true);
    match c {
        'y' | 'r' => {
            let year = match req.calendar.as_str() {
                "japanese" => 18,
                "buddhist" => 2549,
                "coptic" => 1722,
                _ => 2006,
            };
            (
                if c == 'y' { "year" } else { "relatedYear" },
                num(if n == 2 { year % 100 } else { year }),
                false,
            )
        }
        'U' => ("yearName", "*".to_owned(), true),
        'G' if !req.opts.has("era") => ("era", "*".to_owned(), true),
        'G' => by_width("era"),
        'M' | 'L' if n <= 2 => (
            "month",
            num(if req.calendar == "coptic" { 6 } else { 3 }),
            false,
        ),
        'M' | 'L' if english && matches!(req.calendar.as_str(), "gregory" | "iso8601") => {
            ("month", name("March"), false)
        }
        'M' | 'L' => by_width("month"),
        'd' => (
            "day",
            num(if req.calendar == "coptic" { 25 } else { 4 }),
            false,
        ),
        'e' | 'E' | 'c' if english => ("weekday", name("Saturday"), false),
        'e' | 'E' | 'c' => by_width("weekday"),
        'h' | 'H' | 'k' | 'K' => {
            let cycle = match c {
                'h' => "h12",
                'H' => "h23",
                'k' => "h24",
                _ => "h11",
            };
            ("hour", format!("{} {cycle}", num(1)), false)
        }
        'm' => ("minute", num(5), false),
        's' => ("second", num(7), false),
        'S' => ("fractionalSecond", num("891"[..n].parse().unwrap()), false),
        'a' if matches!(req.locale.as_str(), "en" | "en-US") => {
            ("dayPeriod", "AM".to_owned(), false)
        }
        'a' => ("dayPeriod", "*".to_owned(), true),
        'B' => by_width("dayPeriod"),
        'v' => ("timeZoneName", format!("{}Generic", name_width(n)), true),
        _ => panic!("unmapped expected date pattern field {c}"),
    }
}

fn cpp(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/dtptngts.cpp");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    fixed_tables(group, &mut checks, &src);
    for row in src.table("DTPtnGenOptionsData testData[]") {
        let c = columns(row.text, 4);
        let requested = match c[3] {
            "UDATPG_MATCH_NO_OPTIONS" => false,
            "UDATPG_MATCH_HOUR_FIELD_LENGTH" => true,
            flag => panic!("unknown date match flag {flag}"),
        };
        pattern_row(group, &mut checks, row, requested);
    }
    for (rows, requested) in [
        (src.table("tests[][3]"), true),
        (
            table(src.from("::testBestPattern() {"), "} testCases[]"),
            false,
        ),
        (src.table("DTPtnGenTwoDigitYearData testData[]"), false),
    ] {
        for row in rows {
            pattern_row(group, &mut checks, row, requested);
        }
    }
    all_fields(group, &mut checks, &src);
    let skeletons = array(src.rows(), "UnicodeString skeletons[kNumDateTimePatterns]");
    let mut locale = String::new();
    let mut i = 0;
    for row in src.table("DTPLocaleAndResults localeAndResults[]") {
        if row.text.contains("nullptr") {
            break;
        }
        if row.text.starts_with('{') && !locale.is_empty() {
            assert_eq!(i, skeletons.len());
        }
        let values = literals(row.text);
        let want = match &values[..] {
            [id, want] => {
                locale.clone_from(id);
                i = 0;
                want
            }
            [want] => want,
            _ => panic!("line {}: invalid combining pattern", row.line),
        };
        checks.pattern(group, row.line, &locale, &skeletons[i], want, false);
        i += 1;
    }
    for row in table(src.from("::test20640_HourCyclArsEnNH() {"), "} cases[]") {
        let c = values(row, 3);
        checks.pattern(group, row.line, &c[0], "j", &c[1], false);
    }
    for row in table(src.from("::testRegionOverride() {"), "} testCases[]") {
        let c = values(row, 2);
        checks.pattern(group, row.line, &c[0], "jmm", &c[1], false);
    }
    for row in table(src.from("::testISO8601() {"), "localeIDs[]") {
        let req = Request::new(&literal(row.text), "jms", "UTC").unwrap();
        checks.compare(
            group,
            row.line,
            &req,
            Observation {
                at: INSTANT,
                mode: "iso",
                fields: "",
            },
            "localized",
        );
    }
    let block = src.from("pattern = UnicodeString(\"hmv\")");
    let row = from(block, "UnicodeString expR =")[0];
    checks.pattern(
        group,
        row.line,
        "en",
        &literal(block[0].text),
        &literal(row.text),
        false,
    );
    let row = src.from("const char* testLocaleID = \"de_US\"")[0];
    let req = Request::new(&literal(row.text), "j", "UTC").unwrap();
    checks.compare(
        group,
        row.line,
        &req,
        Observation {
            at: MIDNIGHT,
            mode: "clock",
            fields: "",
        },
        "h23 0",
    );
}

fn values(row: Row<'_>, count: usize) -> Vec<String> {
    let values = literals(row.text);
    assert_eq!(
        values.len(),
        count,
        "line {}: invalid date generator row",
        row.line
    );
    values
}

fn pattern_row(group: &mut Group, checks: &mut Checks, row: Row<'_>, requested: bool) {
    let c = values(row, 3);
    checks.pattern(group, row.line, &c[0], &c[1], &c[2], requested);
}

fn fixed_tables(group: &mut Group, checks: &mut Checks, src: &Source<'_>) {
    let skeletons = array(src.rows(), "UnicodeString patternData[]");
    let locales = src.table("testLocale[MAX_LOCALE][4]");
    let results = src.table("patternResults[MAX_LOCALE]");
    assert_eq!(locales.len(), results.len());
    for (locale, result) in locales.into_iter().zip(results) {
        let v = values(locale, 4);
        let mut id = v[..3].join("-").trim_end_matches('-').to_owned();
        if !v[3].is_empty() {
            id.push('@');
            id.push_str(&v[3]);
        }
        let rows = src.table(&format!("{}[]", result.text.trim_end_matches(',')));
        assert_eq!(rows.len(), skeletons.len());
        for (row, skeleton) in rows.into_iter().zip(&skeletons) {
            // 1999-01-13 23:58:59.123 in Los Angeles.
            checks.fixed(
                group,
                row.line,
                &id,
                skeleton,
                916_300_739_123,
                "America/Los_Angeles",
                &literal(row.text),
            );
        }
    }
    let skeletons = array(src.rows(), "UnicodeString patternTests2[]");
    let rows = src.table("UnicodeString patternResults2[]");
    assert_eq!(rows.len(), skeletons.len());
    assert_eq!(skeletons.last().unwrap(), "");
    assert_eq!(literal(rows.last().unwrap().text), "");
    // 1999-10-13 23:58:59 in Los Angeles. ICU then displays UTC and Paris.
    let at = 939_884_339_000;
    for (row, skeleton) in rows[..rows.len() - 1].iter().zip(&skeletons) {
        checks.fixed(
            group,
            row.line,
            "en",
            skeleton,
            at,
            "UTC",
            &literal(row.text),
        );
    }
    let block = src.from("UnicodeString findPattern = gen->getBestPattern");
    let row = from(block, "expectedResult=UnicodeString(")[0];
    checks.fixed(
        group,
        row.line,
        "de-DE",
        &literal(block[0].text),
        at,
        "Europe/Paris",
        &literal(row.text),
    );
}

fn all_fields(group: &mut Group, checks: &mut Checks, src: &Source<'_>) {
    let block = src.from("::testAllFieldPatterns(");
    let locales = array(block, "localeNames[]");
    for row in table(block, "AllFieldsTestItem testData[]") {
        let text = row.text.strip_prefix('{').unwrap().trim();
        let letter = text.strip_prefix('\'').unwrap().chars().next().unwrap();
        let counts = text.split_once('{').unwrap().1.split_once('}').unwrap().0;
        let target = literal(text);
        for count in counts
            .split(',')
            .map(|v| v.trim().parse::<usize>().unwrap())
            .take_while(|&n| n != 0)
        {
            let skeleton = letter.to_string().repeat(count);
            for id in &locales {
                let Some(req) = Request::new(id, &skeleton, "UTC") else {
                    continue;
                };
                // The Chinese calendar has no separately selectable era in Intl.
                if letter == 'G' && req.calendar == "chinese" {
                    continue;
                }
                let (mode, fields, want, at) = match target.as_str() {
                    "hK" => ("hour", "".to_owned(), "1", AFTERNOON),
                    "Hk" => ("hour", "".to_owned(), "13", AFTERNOON),
                    "B" => ("kind", "dayPeriod".to_owned(), "flexible", INSTANT),
                    "z" | "v" | "O" | "Z" => (
                        "kind",
                        "timeZoneName".to_owned(),
                        match target.as_str() {
                            "z" => "specific",
                            "v" => "Generic",
                            _ => "Offset",
                        },
                        INSTANT,
                    ),
                    "S" => ("fraction", "".to_owned(), &"891"[..count], INSTANT),
                    _ => {
                        let fields = target
                            .chars()
                            .map(|c| match c {
                                'G' => "era",
                                'y' => "year",
                                'U' => "yearName",
                                'M' | 'L' => "month",
                                'd' => "day",
                                'E' | 'e' | 'c' => "weekday",
                                'h' | 'H' | 'K' | 'k' => "hour",
                                'm' => "minute",
                                's' => "second",
                                _ => panic!("unmapped date field list {target}"),
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        ("includes", fields, "present", INSTANT)
                    }
                };
                checks.compare(
                    group,
                    format!("{}:{id}:{skeleton}", row.line),
                    &req,
                    Observation {
                        at,
                        mode,
                        fields: &fields,
                    },
                    want,
                );
            }
        }
    }
}

fn c(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/udatpg_test.c");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    let row = src.from("sampleFormatted[]")[0];
    let at = src.from("UDate sampleDate =")[0]
        .text
        .split_once("= ")
        .unwrap()
        .1
        .trim_end_matches(';')
        .trim_end_matches(".0")
        .parse()
        .unwrap();
    checks.fixed(
        group,
        row.line,
        "fr",
        &uchars(src.from("skeleton[]")[0].text),
        at,
        "UTC",
        &uchars(row.text),
    );
    let row = src.from("expectingBestPattern[]")[0];
    checks.pattern(
        group,
        row.line,
        "fi",
        &uchars(src.from("testSkeleton1[]")[0].text),
        &uchars(row.text),
        false,
    );
    for row in table(src.from("void TestEras(void) {"), "localeIDs[] =") {
        let req = Request::new(&literal(row.text), "y", "UTC").unwrap();
        checks.compare(
            group,
            row.line,
            &req,
            Observation {
                at: INSTANT,
                mode: "includes",
                fields: "era",
            },
            "present",
        );
    }
    for row in src
        .table("HourCycleData testData[]")
        .into_iter()
        .filter(|row| !row.text.starts_with("/*"))
    {
        let cols = columns(row.text, 2);
        let Some(req) = Request::new(&literal(cols[0]), "j", "UTC") else {
            continue;
        };
        let cycle = cols[1].strip_prefix("UDAT_HOUR_CYCLE_").unwrap();
        let hour = match cycle {
            "11" | "23" => "0",
            "12" => "12",
            "24" => "24",
            _ => panic!("unknown hour cycle {cycle}"),
        };
        checks.compare(
            group,
            row.line,
            &req,
            Observation {
                at: MIDNIGHT,
                mode: "clock",
                fields: "",
            },
            &format!("h{cycle} {hour}"),
        );
    }
}

fn java(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/format/DateTimeGeneratorTest.java",
    );
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for row in table(src.from("void testISO8601More()"), "testCases =") {
        pattern_row(group, &mut checks, row, false);
    }
    let mut text = String::new();
    let mut start = 0;
    for row in src.table("TestOptionsItem[] testOptionsData") {
        if row.text.starts_with("new TestOptionsItem(") {
            text.clear();
            start = row.line;
        }
        text.push_str(row.text);
        if !row.text.ends_with("),") {
            continue;
        }
        let c = values(
            Row {
                line: start,
                text: &text,
            },
            3,
        );
        if c[0].starts_with("zh_TW") {
            let requested = if text.contains(".MATCH_NO_OPTIONS") {
                false
            } else {
                assert!(text.contains(".MATCH_ALL_FIELDS_LENGTH"));
                true
            };
            checks.pattern(group, start, &c[0], &c[1], &c[2], requested);
        }
    }
    for row in table(src.from("void testBestPattern()"), "String[] testCases")
        .into_iter()
        .filter(|row| row.text.contains("@calendar=islamic"))
    {
        pattern_row(group, &mut checks, row, false);
    }
}
