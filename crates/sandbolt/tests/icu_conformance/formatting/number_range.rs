// NumberRangeFormatter fixture mappings follow Ekuma's 0BSD adapters.

use std::collections::BTreeMap;

use sandbolt::{JsEngine, Persistent};

use super::number::{scale, skeleton_options};
use super::source::{
    Row, Source, Span, columns, from, literal, literals, number_field, positioned_parts, table,
};
use crate::runner::{Group, Release, Suite, call, engine, function};

const JAVA: &str = "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/";

pub(super) fn register(suite: &mut Suite) {
    suite.add(
        Release::Cldr49,
        "format/NumberRangeFormatterTest.java",
        java,
    );
    suite.add(Release::Cldr49, "format/PluralRangesTest.java", plural);
    suite.add(Release::Cldr49, "format/numbertest_range.cpp", cpp);
    suite.add(Release::Cldr49, "format/unumberrangeformattertst.c", c);
}

struct Checks {
    vm: JsEngine,
    fmt: Persistent,
}

#[derive(Clone, Copy)]
struct Range<'a> {
    locale: &'a str,
    skeleton: &'a str,
    a: &'a str,
    b: &'a str,
}

impl Checks {
    fn new() -> Self {
        let mut vm = engine();
        let fmt = function(
            &mut vm,
            r#"(op, locale, options, start, end) => {
            const fmt = new Intl.NumberFormat(locale, JSON.parse(options));
            if (op === "text") return fmt.formatRange(start, end);
            const parts = fmt.formatRangeToParts(start, end);
            if (op === "sources") return [...new Set(parts.map(p => p.source))].join(" ");
            if (op === "minusSign" || op === "currency") return parts.filter(p => p.type === op).map(p => p.source).join(" ");
            return parts.map(p => [p.source, p.type, p.value].join(" ")).join("\n");
        }"#,
        );
        Self { vm, fmt }
    }

    fn compare(&mut self, group: &mut Group, line: usize, op: &str, input: Range<'_>, want: &str) {
        let (opts, divisor) = skeleton_options(input.skeleton).unwrap();
        let a = if divisor == 1 {
            input.a.to_owned()
        } else {
            scale(input.a, 1, divisor)
        };
        let b = if divisor == 1 {
            input.b.to_owned()
        } else {
            scale(input.b, 1, divisor)
        };
        let actual = call(
            &mut self.vm,
            &self.fmt,
            &[op, input.locale, &opts.json(), &a, &b],
        );
        let case = if op == "text" {
            line.to_string()
        } else {
            format!("{line}:{op}")
        };
        group.compare(case, want, &actual);
    }

    fn assertion(&mut self, group: &mut Group, block: &[Row<'_>], message: &str, input: Range<'_>) {
        let rows = from(block, &format!("\"{message}\""));
        let strings = literals(rows[0].text);
        let (line, want) = if let Some(want) = strings.get(1) {
            (rows[0].line, want.clone())
        } else {
            (rows[1].line, literal(rows[1].text))
        };
        self.compare(group, line, "text", input, &want);
    }

    fn annotated(
        &mut self,
        group: &mut Group,
        block: &[Row<'_>],
        result: Row<'_>,
        input: Range<'_>,
    ) {
        let want = literal(result.text);
        let text = want.encode_utf16().collect::<Vec<_>>();
        let mut fields = Vec::new();
        let mut sources = Vec::new();
        for row in table(block, "expectedFieldPositions[] =") {
            let c = columns(row.text, 4);
            let start = c[2].parse().unwrap();
            let end = c[3].parse().unwrap();
            match c[0] {
                "UFIELD_CATEGORY_NUMBER_RANGE_SPAN" => {
                    let label = match c[1] {
                        "0" => "startRange",
                        "1" => "endRange",
                        _ => panic!("unknown range span {}", c[1]),
                    };
                    sources.push(Span { label, start, end });
                }
                "UFIELD_CATEGORY_NUMBER" => fields.push(Span {
                    label: number_field(c[1], &text[start..end]),
                    start,
                    end,
                }),
                category => panic!("unknown field category {category}"),
            }
        }
        self.compare(group, result.line, "text", input, &want);
        self.compare(
            group,
            result.line,
            "parts",
            input,
            &positioned_parts(&text, &fields, Some(&sources)),
        );
    }
}

fn cpp(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/numbertest_range.cpp");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    let infinity = src.from("::testNaNInfinity() {");
    for (label, a, b) in [
        ("0 - inf", "-Infinity", "0"),
        ("-inf - 0", "0", "Infinity"),
        ("-inf - inf", "-Infinity", "Infinity"),
        ("1000 - inf", "1000", "Infinity"),
    ] {
        checks.assertion(
            group,
            infinity,
            label,
            Range {
                locale: "en",
                skeleton: "",
                a,
                b,
            },
        );
    }
    let fields = src.from("::testFieldPositions() {");
    for (label, skeleton, a, b) in [
        (
            "Field position test 1",
            "meter compact-short",
            "3000",
            "5000",
        ),
        ("Field position test 2", "", "87654321", "98765432"),
        ("Field position with approximately sign", "", "-100", "-100"),
    ] {
        let block = from(fields, &format!("\"{label}\""));
        checks.annotated(
            group,
            block,
            from(block, "expectedString =")[0],
            Range {
                locale: "en-US",
                skeleton,
                a,
                b,
            },
        );
    }
    let copy = src.from("::testCopyMove() {");
    for (block, label, locale, skeleton, a, b) in [
        (copy, "Currency behavior", "fr-FR", "currency/USD", "1", "5"),
        (
            copy,
            "FormattedNumberRange move assignment",
            "fr-FR",
            "currency/USD",
            "3",
            "6",
        ),
        (
            src.rows(),
            "object API test, const lvalue",
            "en",
            "",
            "5",
            "7",
        ),
        (
            src.rows(),
            "Range: Formatted string should be as expected",
            "en",
            "currency/USD",
            "1",
            "5",
        ),
        (
            src.rows(),
            "Identity: Formatted string should be as expected",
            "en",
            "currency/USD",
            "3",
            "3",
        ),
    ] {
        checks.assertion(
            group,
            block,
            label,
            Range {
                locale,
                skeleton,
                a,
                b,
            },
        );
    }
    // Reuse the same formatter so earlier cases can affect the result.
    let state = function(
        &mut checks.vm,
        r#"(() => {
        const fmt = new Intl.NumberFormat("en", {roundingMode: "halfEven", maximumFractionDigits: 6});
        return (op, a, b) => {
            if (op === "text") return fmt.formatRange(a,b);
            const parts = fmt.formatRangeToParts(a,b);
            const fields = parts.filter(p => p.type !== "literal");
            const endpoints = new Set(parts.map(p => p.source).filter(source => source !== "shared"));
            return String(fields.length + endpoints.size);
        };
    })()"#,
    );
    for row in src.table("} ranges[] =") {
        let c = columns(row.text, 4);
        group.compare(
            row.line,
            literal(c[2]),
            call(&mut checks.vm, &state, &["text", c[0], c[1]]),
        );
        group.compare(
            format!("{}:fields", row.line),
            c[3],
            &call(&mut checks.vm, &state, &["fields", c[0], c[1]]),
        );
    }
}

fn c(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/unumberrangeformattertst.c");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for (method, skeleton) in [
        ("TestExampleCode", "currency/USD precision-integer"),
        ("TestGetDecimalNumbers", "currency/USD"),
    ] {
        let block = src.from(&format!("static void {method}(void) {{"));
        checks.assertion(
            group,
            block,
            "Should produce expected string result",
            Range {
                locale: "en-US",
                skeleton,
                a: "3",
                b: "5",
            },
        );
    }
    let block = src.from("static void TestFormattedValue(void) {");
    let input = literals(from(block, "unumrf_formatDecimalRange(")[0].text);
    assert_eq!(input.len(), 2);
    let result = from(from(from(block, "checkMixedFormattedValue("), "fv,"), "u\"")[0];
    checks.annotated(
        group,
        block,
        result,
        Range {
            locale: "en-US",
            skeleton: "compact-short",
            a: &input[0],
            b: &input[1],
        },
    );
}

fn java(group: &mut Group) {
    let data = group.fixture(&format!("{JAVA}number/NumberRangeFormatterTest.java"));
    let src = Source::new(&data);
    let mut checks = Checks::new();
    let helper = src.from("static void assertFormatRange(");
    let pairs: Vec<_> = helper
        .iter()
        .skip_while(|row| {
            !row.text
                .starts_with("assertFormattedRangeEquals(message, l, ")
        })
        .map_while(|row| {
            row.text
                .strip_prefix("assertFormattedRangeEquals(message, l, ")
        })
        .map(|row| {
            let c = row.split(", ").collect::<Vec<_>>();
            assert_eq!(c.len(), 3);
            (c[0], c[1])
        })
        .collect();
    assert_eq!(pairs.len(), 10);
    let mut defaults = BTreeMap::new();
    for (i, row) in src
        .rows()
        .iter()
        .enumerate()
        .filter(|(_, row)| row.text == "assertFormatRange(")
    {
        let label = literal(src.rows()[i + 1].text);
        let mut locale = String::new();
        let mut settings = String::new();
        let mut results = Vec::new();
        for row in &src.rows()[i + 2..] {
            if row.text.starts_with("new ULocale(")
                || row.text.starts_with("ULocale.forLanguageTag(")
            {
                locale = literal(row.text);
            } else if row.text.starts_with('"') {
                results.push((row.line, literal(row.text)));
            } else {
                settings.push_str(row.text);
            }
            if row.text.ends_with(");") {
                break;
            }
        }
        assert!(
            !locale.is_empty() && results.len() == pairs.len(),
            "line {}: invalid range matrix",
            row.line
        );
        if settings.contains(".numberFormatterFirst(") || settings.contains("MeasureUnit.KELVIN") {
            continue;
        }
        let mut skeleton = java_skeleton(&settings);
        if let Some((base, ns)) = locale.split_once("@numbers=") {
            // The ICU keyword is explicit even when the locale falls back.
            skeleton.push_str(&format!(" numbering-system/{ns}"));
            locale = base.to_owned();
        }
        let collapse = settings.contains(".collapse(")
            && !(skeleton == "scientific" && settings.contains("RangeCollapse.NONE"));
        let fallback = settings.contains(".identityFallback(")
            && !settings.contains(".identityFallback(null)");
        for (index, ((a, b), (line, want))) in pairs.iter().copied().zip(results).enumerate() {
            let key = (locale.clone(), skeleton.clone(), a, b);
            if let Some(prior) = defaults.get(&key) {
                assert!(
                    *prior == want || collapse || fallback,
                    "line {line}: conflicting range expectations"
                );
                continue;
            }
            if fallback && settings.contains("APPROXIMATELY_OR_SINGLE_VALUE") && a == b {
                continue;
            }
            assert!(
                !collapse && (!fallback || settings.contains("APPROXIMATELY_OR_SINGLE_VALUE")),
                "line {line}: no default range equivalent"
            );
            let input = Range {
                locale: &locale,
                skeleton: &skeleton,
                a,
                b,
            };
            checks.compare(group, line, "text", input, &want);
            if label == "Basic" && index == 1 {
                checks.compare(group, line, "sources", input, "shared");
            }
            if index == 0 {
                match label.as_str() {
                    "Default collapse on currency" => {
                        checks.compare(group, line, "currency", input, "startRange endRange")
                    }
                    "Default collapse on currency ISO code" => {
                        checks.compare(group, line, "currency", input, "shared")
                    }
                    _ => (),
                }
            }
            defaults.insert(key, want);
        }
    }
    for row in table(src.from("void testPlurals()"), "new Object[][] {") {
        let c = columns(row.text, 3);
        if c[0] != c[1] {
            checks.compare(
                group,
                row.line,
                "text",
                Range {
                    locale: "sl",
                    skeleton: "currency/GBP unit-width-full-name precision-integer",
                    a: c[0],
                    b: c[1],
                },
                &literal(c[2]),
            );
        }
    }
    let section = src.from("void test21358_SignPosition()");
    let mut locale = String::new();
    let mut skeleton = String::new();
    for (i, row) in section.iter().enumerate() {
        if row
            .text
            .contains("NumberRangeFormatter.withLocale(ULocale.forLanguageTag(")
        {
            locale = literal(row.text);
            skeleton.clear();
        } else if row.text.contains("forSkeleton(\"%\")") {
            skeleton = "percent".to_owned();
        } else if row.text.contains(".### rounding-mode-half-up")
            || row.text.contains("forSkeleton(\"numbering-system/arab\")")
        {
            skeleton = literal(row.text);
        } else if let Some(args) = row.text.strip_prefix("String actual = lnrf.formatRange(") {
            let (a, b) = args
                .strip_suffix(").toString();")
                .unwrap()
                .split_once(", ")
                .unwrap();
            let next = section[i + 1];
            let want = literals(next.text);
            assert_eq!(want.len(), 2);
            let input = Range {
                locale: &locale,
                skeleton: &skeleton,
                a,
                b,
            };
            checks.compare(group, next.line, "text", input, &want[1]);
            if a.starts_with('-') || b.starts_with('-') {
                checks.compare(
                    group,
                    next.line,
                    "minusSign",
                    input,
                    if a.starts_with('-') {
                        "startRange"
                    } else {
                        "endRange"
                    },
                );
            }
        }
    }
}

fn java_skeleton(settings: &str) -> String {
    let mut tokens = Vec::new();
    for (i, _) in settings.match_indices('.') {
        let Some((method, rest)) = settings[i + 1..].split_once('(') else {
            continue;
        };
        if !matches!(
            method,
            "unit" | "unitWidth" | "notation" | "precision" | "forSkeleton"
        ) {
            continue;
        }
        let raw = rest.split_once(')').unwrap().0.trim();
        let value = raw.split_once('.').map_or(raw, |(_, v)| v);
        let token = match value {
            "CHF" | "GBP" | "PTE" | "USD" => format!("currency/{value}"),
            "METER" | "FAHRENHEIT" => value.to_ascii_lowercase(),
            "FULL_NAME" => "unit-width-full-name".to_owned(),
            "ISO_CODE" => "unit-width-iso-code".to_owned(),
            "compactLong(" => "compact-long".to_owned(),
            "compactShort(" => "compact-short".to_owned(),
            "scientific(" => "scientific".to_owned(),
            "integer(" => "precision-integer".to_owned(),
            _ if raw.starts_with('"') => literal(raw),
            _ => panic!("unmapped ICU number range setting {raw}"),
        };
        tokens.push(token);
    }
    tokens.join(" ")
}

fn plural(group: &mut Group) {
    let data = group.fixture(&format!("{JAVA}format/PluralRangesTest.java"));
    let src = Source::new(&data);
    let mut checks = Checks::new();
    let mut entry = String::new();
    for row in table(src.from("void TestFormatting()"), "Object[][] tests =") {
        entry.push(' ');
        entry.push_str(row.text);
        if !(row.text.ends_with('}') || row.text.ends_with("},")) {
            continue;
        }
        let c = columns(&entry, 6);
        let locale = match c[2] {
            "ULocale.ENGLISH" => "en",
            "ULocale.FRENCH" => "fr",
            "ULocale.FRANCE" => "fr-FR",
            "ULocale.CHINESE" => "zh",
            value => panic!("unknown ICU locale {value}"),
        };
        let mut skeleton = if let Some(unit) = c[4].strip_prefix("MeasureUnit.") {
            unit.to_ascii_lowercase()
        } else {
            format!("currency/{}", literal(c[4]))
        };
        skeleton.push_str(match c[3] {
            "UnitWidth.FULL_NAME" => " unit-width-full-name",
            "UnitWidth.NARROW" => " unit-width-narrow",
            "UnitWidth.SHORT" => "",
            value => panic!("unknown ICU unit width {value}"),
        });
        checks.compare(
            group,
            row.line,
            "text",
            Range {
                locale,
                skeleton: &skeleton,
                a: c[0],
                b: c[1],
            },
            &literal(c[5]),
        );
        entry.clear();
    }
    assert!(entry.is_empty());
}
