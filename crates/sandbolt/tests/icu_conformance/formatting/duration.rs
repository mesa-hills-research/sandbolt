// MeasureFormat mappings follow Ekuma's 0BSD ICU adapters.

use sandbolt::{JsEngine, Persistent};

use super::list::{array, field_parts};
use super::source::{Row, Source, columns, from, literal, literals, resource, table};
use crate::runner::{Group, Release, Suite, call, engine, function};

const UNITS: [&str; 10] = [
    "year",
    "month",
    "week",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "format/duration/measfmttest.cpp", cpp);
    suite.add(
        Release::Cldr49,
        "format/duration/MeasureUnitTest.java",
        java,
    );
    suite.add(
        Release::Cldr49,
        "format/duration/TimeUnitTest.java",
        time_units,
    );
    suite.add(Release::Cldr49, "format/duration/ICUDurationTest.java", xml);
    suite.add(
        Release::Cldr49,
        "format/duration/numbertest_api.cpp",
        negatives,
    );
    suite.add(
        Release::Cldr49,
        "format/duration/listformattertest.cpp",
        joined,
    );
    for (name, run) in [
        (
            "format/duration/testdata_ar_EG.txt",
            ar_eg as fn(&mut Group),
        ),
        ("format/duration/testdata_en.txt", en),
        ("format/duration/testdata_es.txt", es),
        ("format/duration/testdata_he_IL.txt", he_il),
        ("format/duration/testdata_ko.txt", ko),
        ("format/duration/testdata_th.txt", th),
        ("format/duration/testdata_zh_Hans.txt", zh_hans),
        ("format/duration/testdata_zh_Hans_SG.txt", zh_hans_sg),
    ] {
        suite.add(Release::Cldr49, name, run);
    }
}

struct Checks {
    vm: JsEngine,
    format: Persistent,
}

type Measure<'a> = (&'a str, &'a str);

struct Duration<'a> {
    locale: &'a str,
    style: &'a str,
    measures: &'a [Measure<'a>],
    digits: Option<usize>,
}

impl Checks {
    fn new() -> Self {
        let mut vm = engine();
        let format = function(
            &mut vm,
            r#"(locale, style, measures, digits, parts) => {
            const fields = {}, options = {style};
            const subsecond = ["second", "millisecond", "microsecond", "nanosecond"];
            const entries = measures.split(" ").map(s => s.split("="));
            for (const [unit, amount] of entries) {
                const field = unit + "s";
                fields[field] = Math.trunc(Number(amount));
                const [whole, fraction = ""] = amount.split(".");
                if (fraction.replace(/0/g, "") !== "") {
                    const index = subsecond.indexOf(unit);
                    if (index < 0 || fraction.length > 3 * (3 - index)) throw Error("Invalid fraction " + unit);
                    const zeros = fraction.padEnd(3 * (3 - index), "0");
                    for (let i = index + 1; i < subsecond.length; i++) {
                        const j = (i - index - 1) * 3;
                        const part = Number(zeros.slice(j, j + 3));
                        if (part) fields[subsecond[i] + "s"] = whole.startsWith("-") ? -part : part;
                    }
                }
                if (!Number(amount)) options[field + "Display"] = "always";
                if (fraction.replace(/0/g, "") !== "") {
                    options[subsecond[subsecond.indexOf(unit) + 1] + "s"] = "numeric";
                }
            }
            const units = entries.map(([unit]) => unit);
            if (style === "digital") {
                if (units.length === 1 || !units.includes("minute") && !units.includes("second")) {
                    options.style = "narrow";
                } else if (units[0] === "minute") {
                    options.hours = "short";
                    options.hoursDisplay = "auto";
                    options.minutes = "numeric";
                } else if (!units.includes("second")) {
                    options.secondsDisplay = "auto";
                }
            }
            const hasFraction = entries.some(([, value]) => !Number.isInteger(+value));
            if (digits !== "" && (style !== "digital" || hasFraction)) options.fractionalDigits = +digits;
            if (style !== "digital" && digits !== "" && units.length === 1) {
                options[subsecond[subsecond.indexOf(units[0]) + 1] + "s"] = "numeric";
                if (locale === "th" && units[0] === "millisecond") options.milliseconds = "numeric";
            }
            const fmt = new Intl.DurationFormat(locale, options);
            return parts ? fmt.formatToParts(fields).map(p => p.type + ("unit" in p ? "[" + p.unit + "]" : "") + " " + p.value).join("\n") : fmt.format(fields);
        }"#,
        );
        Self { vm, format }
    }

    fn compare(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        input: &Duration<'_>,
        want: &str,
        parts: bool,
    ) {
        let measures = input
            .measures
            .iter()
            .map(|(unit, amount)| format!("{unit}={amount}"))
            .collect::<Vec<_>>()
            .join(" ");
        let digits = input.digits.map(|d| d.to_string()).unwrap_or_default();
        let result = call(
            &mut self.vm,
            &self.format,
            &[
                input.locale,
                input.style,
                &measures,
                &digits,
                if parts { "1" } else { "" },
            ],
        );
        group.compare(case, want, &result);
    }

    fn sequence(&mut self, group: &mut Group, line: usize, input: &Duration<'_>, want: &str) {
        let mut units = Vec::new();
        let mut fractional = false;
        for &(unit, amount) in input.measures {
            let idx = UNITS.iter().position(|u| *u == unit).unwrap();
            if units.last().is_some_and(|&prev| prev >= idx) || amount.starts_with('-') {
                return;
            }
            units.push(idx);
            if amount.trim_end_matches(".0").contains('.') {
                if unit != "second" {
                    return;
                }
                fractional = true;
            }
        }
        self.compare(group, line, input, want, false);
        if input.style == "digital"
            && units.len() > 1
            && units
                .iter()
                .any(|&i| matches!(UNITS[i], "minute" | "second"))
        {
            if units == [4, 6] {
                units = vec![4, 5, 6];
            }
            let tokens = numbers_and_separators(want);
            let n = units.len() * 2 - 1 + usize::from(fractional) * 2;
            assert_eq!(
                tokens.len(),
                n,
                "line {line}: wrong clock fields for {want:?}"
            );
            let mut parts = Vec::new();
            for (i, index) in units.into_iter().enumerate() {
                if i != 0 {
                    parts.push(format!("literal {}", tokens[2 * i - 1]));
                }
                parts.push(format!("integer[{}] {}", UNITS[index], tokens[2 * i]));
            }
            if fractional {
                parts.push(format!("decimal[second] {}", tokens[n - 2]));
                parts.push(format!("fraction[second] {}", tokens[n - 1]));
            }
            self.compare(
                group,
                format!("{line}:parts"),
                input,
                &parts.join("\n"),
                true,
            );
        }
    }
}

fn numbers_and_separators(text: &str) -> Vec<String> {
    let mut last = None;
    let mut parts = Vec::<String>::new();
    for c in text.chars() {
        let is_digit = c.is_numeric();
        if last != Some(is_digit) {
            parts.push(String::new());
        }
        parts.last_mut().unwrap().push(c);
        last = Some(is_digit);
    }
    parts
}

fn measure_array(rows: &[Row<'_>], name: &str) -> Vec<(String, String)> {
    let block = from(rows, &format!("Measure {name}[] ="));
    let end = block
        .iter()
        .position(|row| row.text.contains("};"))
        .unwrap();
    let body = block[..=end]
        .iter()
        .map(|row| row.text)
        .collect::<Vec<_>>()
        .join(" ");
    let measures: Vec<_> = body
        .split("Measure(")
        .skip(1)
        .map(|part| {
            let (amount, unit) = part.trim_start().split_once(',').unwrap();
            let amount = amount
                .strip_prefix("static_cast<double>(")
                .map_or(amount, |a| a.strip_suffix(')').unwrap());
            let unit = if let Some(unit) = unit.trim().strip_prefix("MeasureUnit::create") {
                unit.split_once('(').unwrap().0
            } else {
                unit.split_once("TimeUnit::UTIMEUNIT_")
                    .unwrap()
                    .1
                    .split_once(',')
                    .unwrap()
                    .0
            };
            (unit.to_ascii_lowercase(), amount.trim().to_owned())
        })
        .collect();
    assert!(!measures.is_empty());
    measures
}

fn cpp(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/measfmttest.cpp");
    let src = Source::new(&data);
    let block = src.from("::TestFormatPeriodEn() {");
    let mut checks = Checks::new();
    for (name, locale, style) in [
        ("fullData", "en", "long"),
        ("abbrevData", "en", "short"),
        ("narrowData", "en", "narrow"),
        ("numericData", "en", "digital"),
        ("fullDataDe", "de", "long"),
        ("numericDataDe", "de", "digital"),
        ("numericDataBn", "bn", "digital"),
        ("numericDataBnLatn", "bn-u-nu-latn", "digital"),
    ] {
        for row in table(block, &format!("ExpectedResult {name}[] =")) {
            let c = columns(row.text, 3);
            let measures = measure_array(block, c[0]);
            let measures = measures
                .iter()
                .map(|(u, a)| (u.as_str(), a.as_str()))
                .collect::<Vec<_>>();
            checks.sequence(
                group,
                row.line,
                &Duration {
                    locale,
                    style,
                    measures: &measures,
                    digits: None,
                },
                &literal(c[2]),
            );
        }
    }
    let block = src.from("::TestManyLocaleDurations() {");
    let measures = measure_array(block, "measures");
    let measures = measures
        .iter()
        .map(|(u, a)| (u.as_str(), a.as_str()))
        .collect::<Vec<_>>();
    for row in from(block, "helperTestManyLocaleDurations(\"")
        .iter()
        .take_while(|row| row.text != "}")
    {
        if row.text.starts_with("helperTestManyLocaleDurations(") {
            let values = literals(row.text);
            let style = if row.text.contains("UMEASFMT_WIDTH_NUMERIC") {
                "digital"
            } else {
                assert!(row.text.contains("UMEASFMT_WIDTH_NARROW"));
                "narrow"
            };
            checks.sequence(
                group,
                row.line,
                &Duration {
                    locale: &values[0].replace('_', "-"),
                    style,
                    measures: &measures,
                    digits: None,
                },
                &values[1],
            );
        }
    }
    let row = from(src.from("::Test21223_FrenchDuration() {"), "assertEquals(")[0];
    checks.compare(
        group,
        row.line,
        &Duration {
            locale: "fr-FR",
            style: "narrow",
            measures: &[("hour", "5"), ("minute", "10")],
            digits: None,
        },
        &literals(row.text)[1],
        false,
    );
    let rows = table(src.from("::TestGreek() {"), "const char *expected[] =");
    assert_eq!(rows.len(), 56);
    let mut rows = rows.into_iter();
    for locale in ["el-GR", "el"] {
        for value in ["1", "7"] {
            for style in ["long", "short"] {
                for unit in UNITS[..7].iter().rev() {
                    let row = rows.next().unwrap();
                    checks.compare(
                        group,
                        row.line,
                        &Duration {
                            locale,
                            style,
                            measures: &[(unit, value)],
                            digits: None,
                        },
                        &literal(row.text),
                        false,
                    );
                }
            }
        }
    }
}

fn java(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/format/MeasureUnitTest.java",
    );
    let src = Source::new(&data);
    let mut checks = Checks::new();
    let row = from(src.from("void TestNumericTimeNonLatin()"), "assertEquals(")[0];
    checks.sequence(
        group,
        row.line,
        &Duration {
            locale: "bn",
            style: "digital",
            measures: &[("minute", "12"), ("second", "39.12345")],
            digits: Some(3),
        },
        &literals(row.text)[1],
    );
    let mut amounts = std::collections::BTreeMap::new();
    for row in src
        .from("void TestNumericTime()")
        .iter()
        .take_while(|row| row.text != "}")
    {
        if let Some(def) = row.text.strip_prefix("Measure ") {
            let (name, expr) = def.split_once(" = new Measure(").unwrap();
            let (amount, unit) = expr
                .strip_suffix(");")
                .unwrap()
                .split_once(", MeasureUnit.")
                .unwrap();
            amounts.insert(name, (unit.to_ascii_lowercase(), amount));
        } else if row.text.starts_with("Assert.assertEquals(") {
            let (_, args) = row.text.split_once("fmt.formatMeasures(").unwrap();
            let values = args
                .strip_suffix("));")
                .unwrap()
                .split(", ")
                .map(|key| {
                    let (unit, amount) = &amounts[key];
                    (unit.as_str(), *amount)
                })
                .collect::<Vec<_>>();
            checks.sequence(
                group,
                row.line,
                &Duration {
                    locale: "en",
                    style: "digital",
                    measures: &values,
                    digits: Some(3),
                },
                &literal(row.text),
            );
        }
    }
}

fn time_units(group: &mut Group) {
    let data = group
        .fixture("icu4j/main/core/src/test/java/com/ibm/icu/dev/test/format/TimeUnitTest.java");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for (method, locale) in [
        ("TestClone", "en"),
        ("TestBritishShortHourFallback", "en-GB"),
    ] {
        let row = from(src.from(&format!("void {method}()")), "assertEquals(")[0];
        checks.compare(
            group,
            row.line,
            &Duration {
                locale,
                style: "short",
                measures: &[("hour", "1")],
                digits: None,
            },
            &literals(row.text)[1],
            false,
        );
    }
}

fn xml(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/duration/ICUDurationTest.java",
    );
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for (id, value, digits) in [
        ("PT10.00099S", "10.00099", Some(0)),
        ("PT10S", "10", None),
        ("#10000", "10", None),
    ] {
        let row = from(src.from("void TestXMLDuration()"), &format!("\"{id}\""))[0];
        let values = literals(row.text);
        checks.compare(
            group,
            row.line,
            &Duration {
                locale: &values[0],
                style: "long",
                measures: &[("second", value)],
                digits,
            },
            &values[2],
            false,
        );
    }
}

fn negatives(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/numbertest_api.cpp");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for (label, locale, fields) in [
        (
            "Negative numbers: time",
            "de-DE",
            &[("hour", "-1"), ("minute", "-14"), ("second", "-24")][..],
        ),
        (
            "Negative numbers: minute-and-second",
            "nl-NL",
            &[("minute", "-1"), ("second", "-18")][..],
        ),
        (
            "Negative numbers: media seconds",
            "nl-NL",
            &[("second", "-2.7")][..],
        ),
    ] {
        let row = from(src.from(label), "u\"-")[0];
        let want = literal(row.text);
        let input = Duration {
            locale,
            style: "short",
            measures: fields,
            digits: None,
        };
        checks.compare(group, row.line, &input, &want, false);
        if fields.len() == 1 {
            let (number, unit) = want.split_once(' ').unwrap();
            let parts = numbers_and_separators(number);
            assert_eq!(parts.len(), 4);
            let want = format!(
                "minusSign[second] {}\ninteger[second] {}\ndecimal[second] {}\nfraction[second] {}\nliteral[second]  \nunit[second] {unit}",
                parts[0], parts[1], parts[2], parts[3]
            );
            checks.compare(group, format!("{}:parts", row.line), &input, &want, true);
        }
    }
}

fn joined(group: &mut Group) {
    use std::fmt::Write;

    let data = group.fixture("icu4c/source/test/intltest/listformattertest.cpp");
    let src = Source::new(&data);
    let block = src.from("ICU-21383 Long list");
    let input = array(block, "inputs[] =");
    assert_eq!(input.len(), 9);
    let row = from(block, "expectedString =")[0];
    let fields = field_parts(
        &literal(row.text),
        &input,
        &table(block, "expectedFieldPositions[] ="),
        true,
    );
    let unit_data = group.fixture("icu4c/source/data/unit/en.txt");
    let unit_data = resource(&unit_data);
    let patterns = unit_data.child("unitsShort").child("duration");
    let amounts = ["0", "-1", "-2", "-3", "-4", "-5", "-6", "-7", "-8"];
    let measures: Vec<_> = UNITS.into_iter().zip(amounts).collect();
    let mut want = String::new();
    let mut parts = Vec::new();
    for part in fields {
        let (kind, value) = part.split_once(' ').unwrap();
        if kind == "literal" {
            want.push_str(value);
            parts.push(part);
            continue;
        }
        let i = input.iter().position(|s| s == value).unwrap();
        let unit = UNITS[i];
        let plural = if i == 1 { "one" } else { "other" };
        let pattern = patterns.child(unit).child(plural).values[0];
        let name = pattern.strip_prefix("{0} ").unwrap();
        if i == 0 {
            want.push('-');
            parts.push(format!("minusSign[{unit}] -"));
        }
        write!(want, "{i} {name}").unwrap();
        parts.push(format!("integer[{unit}] {i}"));
        parts.push(format!("literal[{unit}]  "));
        parts.push(format!("unit[{unit}] {name}"));
    }
    let duration = Duration {
        locale: "en",
        style: "short",
        measures: &measures,
        digits: None,
    };
    let mut checks = Checks::new();
    checks.compare(group, row.line, &duration, &want, false);
    checks.compare(
        group,
        format!("{}:parts", row.line),
        &duration,
        &parts.join("\n"),
        true,
    );
}

fn periods(group: &mut Group, fixture_id: &str) {
    let path = format!(
        "icu4j/main/core/src/test/resources/com/ibm/icu/dev/test/duration/testdata/testdata_{fixture_id}.txt"
    );
    let data = group.fixture(&path);
    let src = Source::new(&data);
    let counts = src.from("=fractionalUnitCounts");
    let targets = src.from("=fractionalUnitTargets");
    let values = &counts[1..targets[0].line - counts[0].line];
    assert_eq!(
        from(targets, "=multipleUnitTargets")[0].line - targets[0].line - 1,
        8 * values.len()
    );
    let locale = fixture_id.replace('_', "-");
    let mut checks = Checks::new();
    // The PeriodFormatter's legacy resource is distinct from CLDR unit data.
    // Skip spellings and unit conversions without an Intl equivalent.
    for (index, unit) in ["second", "millisecond"].into_iter().enumerate() {
        for (i, value) in values.iter().enumerate() {
            let amount = value.text;
            if matches!(
                (fixture_id, unit, amount),
                ("es", _, "1.0")
                    | ("ar_EG", "second", "1.0")
                    | ("he_IL", "second", "0.025")
                    | ("zh_Hans_SG", "second", _)
                    | ("ar_EG" | "he_IL" | "ko", "millisecond", _)
            ) {
                continue;
            }
            let row = targets[1 + (6 + index) * values.len() + i];
            let digits = if locale == "th" && unit == "millisecond" {
                3
            } else {
                2
            };
            checks.compare(
                group,
                row.line,
                &Duration {
                    locale: &locale,
                    style: "long",
                    measures: &[(unit, amount)],
                    digits: Some(digits),
                },
                row.text,
                false,
            );
        }
    }
}

fn ar_eg(group: &mut Group) {
    periods(group, "ar_EG");
}
fn en(group: &mut Group) {
    periods(group, "en");
}
fn es(group: &mut Group) {
    periods(group, "es");
}
fn he_il(group: &mut Group) {
    periods(group, "he_IL");
}
fn ko(group: &mut Group) {
    periods(group, "ko");
}
fn th(group: &mut Group) {
    periods(group, "th");
}
fn zh_hans(group: &mut Group) {
    periods(group, "zh_Hans");
}
fn zh_hans_sg(group: &mut Group) {
    periods(group, "zh_Hans_SG");
}
