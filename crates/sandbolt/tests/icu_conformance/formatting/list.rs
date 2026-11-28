// List fixtures and field mappings follow Ekuma's 0BSD ICU adapters.

use sandbolt::{JsEngine, Persistent};

use super::source::{Row, Source, columns, from, literal, literals, table};
use crate::runner::{Group, Release, Suite, call, engine, function};

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "format/listformattertest.cpp", cpp);
    suite.add(Release::Cldr49, "format/ulistfmttest.c", c);
    suite.add(Release::Cldr49, "format/ListFormatterTest.java", java);
}

struct Lists {
    vm: JsEngine,
    fmt: Persistent,
}

#[derive(Clone, Copy)]
struct Options<'a> {
    locale: &'a str,
    kind: &'a str,
    style: &'a str,
}

const EN: Options<'static> = Options {
    locale: "en",
    kind: "conjunction",
    style: "long",
};
const STYLES: [&str; 3] = ["long", "short", "narrow"];
const TYPES: [&str; 3] = ["conjunction", "disjunction", "unit"];

fn kind(value: &str) -> &'static str {
    match value {
        "ULISTFMT_TYPE_AND" => "conjunction",
        "ULISTFMT_TYPE_OR" => "disjunction",
        "ULISTFMT_TYPE_UNITS" => "unit",
        _ => panic!("unknown list type {value}"),
    }
}

fn style(value: &str) -> &'static str {
    match value {
        "ULISTFMT_WIDTH_WIDE" => "long",
        "ULISTFMT_WIDTH_SHORT" => "short",
        "ULISTFMT_WIDTH_NARROW" => "narrow",
        _ => panic!("unknown list width {value}"),
    }
}

impl Lists {
    fn new() -> Self {
        let mut vm = engine();
        let fmt = function(
            &mut vm,
            r#"(op, locale, type, style, values) => {
            const fmt = new Intl.ListFormat(locale || undefined, {type, style});
            const input = values ? values.slice(1).split("\0") : [];
            if (op === "text") return fmt.format(input);
            const parts = fmt.formatToParts(input);
            if (op === "count") return String(parts.filter(p => p.type === "element").length);
            return parts.map(p => p.type + " " + p.value).join("\n");
        }"#,
        );
        Self { vm, fmt }
    }

    fn compare(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        op: &str,
        opts: Options<'_>,
        input: &[String],
        want: &str,
    ) {
        assert!(input.iter().all(|s| !s.contains('\0')));
        let input = if input.is_empty() {
            String::new()
        } else {
            format!("\0{}", input.join("\0"))
        };
        let actual = call(
            &mut self.vm,
            &self.fmt,
            &[
                op,
                &opts.locale.replace('_', "-"),
                opts.kind,
                opts.style,
                &input,
            ],
        );
        group.compare(case, want, &actual);
    }

    fn annotated(
        &mut self,
        group: &mut Group,
        row: Row<'_>,
        opts: Options<'_>,
        input: &[String],
        fields: &[Row<'_>],
        mixed: bool,
    ) {
        let want = literal(row.text);
        self.compare(group, row.line, "text", opts, input, &want);
        let parts = field_parts(&want, input, fields, mixed);
        self.compare(
            group,
            format!("{}:parts", row.line),
            "parts",
            opts,
            input,
            &parts.join("\n"),
        );
    }
}

pub(super) fn array(rows: &[Row<'_>], marker: &str) -> Vec<String> {
    let mut values = Vec::new();
    for row in from(rows, marker) {
        let (text, end) = row
            .text
            .split_once("};")
            .map_or((row.text, false), |(text, _)| (text, true));
        values.extend(literals(text));
        if end {
            return values;
        }
    }
    panic!("unclosed list array {marker:?}")
}

fn number(value: &str) -> usize {
    value.parse().unwrap()
}

pub(super) fn field_parts(
    want: &str,
    input: &[String],
    fields: &[Row<'_>],
    mixed: bool,
) -> Vec<String> {
    let text = want.encode_utf16().collect::<Vec<_>>();
    let mut offset = 0;
    let mut parts = Vec::new();
    for row in fields {
        let cols = columns(row.text, if mixed { 4 } else { 3 });
        let start = number(cols[cols.len() - 2]);
        let end = number(cols[cols.len() - 1]);
        assert!(
            start == offset && start < end && end <= text.len(),
            "line {}: invalid list field offsets",
            row.line
        );
        let val = String::from_utf16(&text[start..end]).unwrap();
        if mixed && cols[0] == "UFIELD_CATEGORY_LIST_SPAN" {
            assert_eq!(input[number(cols[1])], val);
            continue;
        }
        if mixed {
            assert_eq!(cols[0], "UFIELD_CATEGORY_LIST");
        }
        let kind = match cols[usize::from(mixed)] {
            "ULISTFMT_ELEMENT_FIELD" => "element",
            "ULISTFMT_LITERAL_FIELD" => "literal",
            field => panic!("unknown list field {field}"),
        };
        parts.push(format!("{kind} {val}"));
        offset = end;
    }
    assert_eq!(text.len(), offset, "uncovered list text {want:?}");
    parts
}

fn mixed(checks: &mut Lists, group: &mut Group, block: &[Row<'_>], opts: Options<'_>) {
    let input = array(block, "inputs[] =");
    let row = from(block, "expectedString =")[0];
    checks.annotated(
        group,
        row,
        opts,
        &input,
        &table(block, "expectedFieldPositions[] ="),
        true,
    );
}

fn cpp(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/listformattertest.cpp");
    let src = Source::new(&data);
    let mut checks = Lists::new();
    let ctor = src.from("ListFormatterTest::ListFormatterTest()");
    let names = ["one", "two", "three", "four"];
    let input = names.map(|name| literals(from(ctor, &format!("{name}(\""))[0].text)[0].clone());
    let mut names = names
        .into_iter()
        .zip(input.iter().cloned())
        .collect::<std::collections::BTreeMap<_, _>>();
    for method in [
        "TestEnglish",
        "TestEnglishUS",
        "TestEnglishGB",
        "TestNynorsk",
        "TestChineseTradHK",
        "TestRussian",
        "TestMalayalam",
        "TestZulu",
    ] {
        let block = src.from(&format!("::{method}() {{"));
        let locale = literals(from(block, "CheckFourCases(")[0].text)[0].clone();
        for row in block
            .iter()
            .skip(1)
            .take_while(|row| !row.text.contains("results[4] ="))
        {
            if let Some((name, expr)) = row.text.split_once(" = UnicodeString(") {
                names.insert(
                    name.strip_prefix("UnicodeString ").unwrap_or(name),
                    literal(expr),
                );
            }
        }
        for (i, row) in table(block, "results[4] =").into_iter().enumerate() {
            let want: String = row
                .text
                .trim_end_matches(',')
                .split(" + ")
                .map(|token| {
                    if token.starts_with('"') {
                        literal(token)
                    } else {
                        names[token].clone()
                    }
                })
                .collect();
            checks.compare(
                group,
                row.line,
                "text",
                Options {
                    locale: &locale,
                    ..EN
                },
                &input[..=i],
                &want,
            );
            if method == "TestEnglishUS" {
                let bogus = from(src.from("::TestBogus() {"), "CheckFourCases(")[0];
                let locale = &literals(bogus.text)[0];
                checks.compare(
                    group,
                    format!("{}:{}", bogus.line, i + 1),
                    "text",
                    Options { locale, ..EN },
                    &input[..=i],
                    &want,
                );
            }
        }
    }
    let block = src.from("::Test9946() {");
    let row = from(block, "UnicodeString expected(")[0];
    checks.compare(
        group,
        row.line,
        "text",
        EN,
        &array(block, "data[3] ="),
        &literal(row.text),
    );

    let block = src.from("::TestDifferentStyles() {");
    let input = array(block, "input[4] =");
    for row in block
        .iter()
        .filter(|row| row.text.starts_with("DoTheRealListStyleTesting(locale,"))
    {
        let cols = row.text.splitn(6, ", ").collect::<Vec<_>>();
        checks.compare(
            group,
            row.line,
            "text",
            Options {
                locale: "fr",
                kind: kind(cols[3]),
                style: style(cols[4]),
            },
            &input,
            &literal(cols[5]),
        );
    }
    let block = src.from("::TestCreateStyled() {");
    let input = array(block, "inputs3[] =");
    for row in table(block, "} cases[] =") {
        let c = columns(row.text, 6);
        let opts = Options {
            locale: &literal(c[0]),
            kind: kind(c[1]),
            style: style(c[2]),
        };
        for n in 1..=input.len() {
            checks.compare(
                group,
                format!("{}:{n}", row.line),
                "text",
                opts,
                &input[..n],
                &literal(c[6 - n]),
            );
        }
    }
    let block = src.from("::TestContextual() {");
    let es = array(block, " es =");
    let he = array(block, " he =");
    let mut text = String::new();
    let mut start = 0;
    for row in table(block, "} cases[] =") {
        if text.is_empty() {
            start = row.line;
        } else {
            text.push(' ');
        }
        text.push_str(row.text);
        if !text.ends_with("},") {
            continue;
        }
        let c = columns(&text, 6);
        let input = literals(&c[3..].join(","));
        let locales = match c[0] {
            "es" => &es,
            "he" => &he,
            _ => panic!("unknown list locale {}", c[0]),
        };
        for locale in locales {
            for style in STYLES {
                checks.compare(
                    group,
                    format!("{start}:{locale}:{style}"),
                    "text",
                    Options {
                        locale,
                        kind: kind(c[1]),
                        style,
                    },
                    &input,
                    &literal(c[2]),
                );
            }
        }
        text.clear();
    }
    assert!(text.is_empty(), "unfinished contextual list test");

    for suffix in [
        "1Item",
        "2Items",
        "2ItemsPatternShift",
        "3Items",
        "3ItemsPatternShift",
    ] {
        let block = src.from(&format!("::TestFieldPositionIteratorWith{suffix}() {{"));
        let opts = if suffix.ends_with("PatternShift") {
            Options {
                locale: "ur-IN",
                kind: "unit",
                style: "narrow",
            }
        } else {
            EN
        };
        let row = from(block, "u\"")[0];
        checks.annotated(
            group,
            row,
            opts,
            &array(block, "UnicodeString data["),
            &table(block, "expected[] ="),
            false,
        );
    }
    let block = src.from("::TestFormattedValue() {");
    for (marker, opts) in [
        ("Field position test 1", EN),
        (
            "Field position test 2",
            Options {
                locale: "zh",
                kind: "unit",
                style: "short",
            },
        ),
        (
            "ICU-21383 Long list",
            Options {
                kind: "unit",
                style: "short",
                ..EN
            },
        ),
    ] {
        mixed(&mut checks, group, from(block, marker), opts);
    }
    let block = src.from("::TestNextPosition() {");
    let input = array(block, "inputs[] =");
    for locale in array(block, "locales =") {
        for kind in TYPES {
            for style in STYLES {
                for n in 1..=input.len() {
                    checks.compare(
                        group,
                        format!("{}:{locale}:{kind}:{style}:{n}", block[0].line),
                        "count",
                        Options {
                            locale: &locale,
                            kind,
                            style,
                        },
                        &input[..n],
                        &n.to_string(),
                    );
                }
            }
        }
    }
}

fn java(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/format/ListFormatterTest.java",
    );
    let src = Source::new(&data);
    let vals = literals(src.from(r#"assertEquals("5", strings[5]"#)[0].text);
    let input = &vals[1..];
    let mut checks = Lists::new();
    for (name, locales) in [
        ("EnglishTestData", &["en", "en-US", "", "xxx"][..]),
        ("EnglishGBTestData", &["en-GB"][..]),
        ("ChineseTradHKTestData", &["zh-Hant-HK"][..]),
        ("JapaneseTestData", &["ja"][..]),
    ] {
        let block = src.from(&format!("String[] {name} ="));
        let results = array(block, name);
        assert_eq!(results.len(), input.len() + 1);
        for (n, want) in results.into_iter().enumerate() {
            for locale in locales {
                checks.compare(
                    group,
                    format!("{}:{locale}:{n}", block[0].line),
                    "text",
                    Options { locale, ..EN },
                    &input[..n],
                    &want,
                );
            }
        }
    }
}

fn c(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/ulistfmttest.c");
    let src = Source::new(&data);
    let mut checks = Lists::new();
    let input: Vec<_> = (0..5)
        .map(|i| {
            let row = src.from(&format!("UChar str{i}[] ="))[0];
            let initializer = row
                .text
                .split_once('{')
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0;
            let chars = initializer
                .split(',')
                .map(str::trim)
                .map(|unit| {
                    unit.strip_prefix("0x")
                        .map_or_else(|| unit.parse::<u16>(), |unit| u16::from_str_radix(unit, 16))
                        .unwrap()
                })
                .take_while(|&unit| unit != 0)
                .collect::<Vec<_>>();
            String::from_utf16(&chars).unwrap()
        })
        .collect();
    for row in src.table("listFmtTestEntries[] =") {
        if row.text.starts_with("/*") || row.text.starts_with("{ NULL") {
            continue;
        }
        let cols = columns(row.text, 3);
        checks.compare(
            group,
            row.line,
            "text",
            Options {
                locale: &literal(cols[0]),
                ..EN
            },
            &input[..number(cols[1])],
            &literal(cols[2]),
        );
    }
    let block = src.from("static void TestUListFmtToValue(void) {");
    for (i, row) in block.iter().enumerate() {
        if row.text.starts_with("static void TestUListOpenStyled(") {
            break;
        }
        if row.text.starts_with("const UChar* expectedString =") {
            mixed(&mut checks, group, &block[i..], EN);
        }
    }
    mixed(
        &mut checks,
        group,
        src.from("static void TestUListOpenStyled(void) {"),
        Options {
            kind: "disjunction",
            style: "short",
            ..EN
        },
    );
    for method in ["TestUList21871_A", "TestUList21871_B"] {
        let block = src.from(&format!("static void {method}(void) {{"));
        let input = array(block, "strs[] =");
        let row = from(block, "assertUEquals(")[0];
        let want = &literals(row.text)[1];
        checks.compare(group, row.line, "text", EN, &input, want);
        let index = |label| {
            number(
                from(block, &format!("assertIntEquals(\"TEST {label}\","))[0]
                    .text
                    .split(',')
                    .nth(1)
                    .unwrap()
                    .trim(),
            )
        };
        let (start, end) = (index("beginIndex"), index("endIndex"));
        let text = want.encode_utf16().collect::<Vec<_>>();
        let value = |units: &[u16]| String::from_utf16(units).unwrap();
        assert!(start < end && end <= text.len());
        let parts = if input[0].is_empty() && end == text.len() {
            format!(
                "element \nliteral {}\nelement {}",
                value(&text[..start]),
                value(&text[start..end])
            )
        } else {
            assert!(input[1].is_empty() && start == 0);
            format!(
                "element {}\nliteral {}\nelement ",
                value(&text[..end]),
                value(&text[end..])
            )
        };
        checks.compare(
            group,
            format!("{}:parts", row.line),
            "parts",
            EN,
            &input,
            &parts,
        );
    }
}
