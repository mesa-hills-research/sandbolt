// ICU number field mappings follow Ekuma's 0BSD adapters.

use std::collections::BTreeMap;

use sandbolt::{JsEngine, Persistent};

use super::number::skeleton_options;
use super::source::{
    Row, Source, Span, columns, from, lines, literal, literals, number_field, positioned_parts,
    table,
};
use crate::runner::{Group, Release, Suite, call, engine, function};

const C_FORMATTER: &str = "unumberformattertst.c";
const CPP_FORMATTER: &str = "numbertest_api.cpp";
const ACCOUNTING: &str = "NumberFormatTest.java";
const REFERENCES: &str = include_str!("number-fields.txt");

pub(super) fn register(suite: &mut Suite) {
    suite.add(
        Release::Cldr49,
        "format/number-parts/unumberformattertst.c",
        c,
    );
    suite.add(
        Release::Cldr49,
        "format/number-parts/numbertest_api.cpp",
        cpp,
    );
    suite.add(
        Release::Cldr49,
        "format/number-parts/numbertest_simple.cpp",
        simple,
    );
    suite.add(
        Release::Cldr49,
        "format/number-parts/numfmtst.cpp",
        attributes,
    );
    suite.add(
        Release::Cldr49,
        "format/number-parts/NumberFormatTest.java",
        accounting,
    );
}

struct Checks {
    vm: JsEngine,
    fmt: Persistent,
    references: BTreeMap<usize, Vec<Span<'static>>>,
}

struct Number<'a> {
    locale: &'a str,
    skeleton: &'a str,
    input: &'a str,
}

impl Checks {
    fn new(file: &str) -> Self {
        let mut vm = engine();
        let fmt = function(
            &mut vm,
            r#"(locale, options, input) => new Intl.NumberFormat(locale, JSON.parse(options))
            .formatToParts(input).map(p => p.type + " " + p.value).join("\n")"#,
        );
        let mut references = BTreeMap::new();
        for (_, row) in
            lines(REFERENCES).filter(|(_, row)| !row.starts_with('#') && !row.is_empty())
        {
            let mut words = row.split_ascii_whitespace();
            let (path, line) = words.next().unwrap().split_once(':').unwrap();
            if path != file {
                continue;
            }
            let fields = words
                .map(|field| {
                    let (label, bounds) = field.split_once(':').unwrap();
                    let (start, end) = bounds.split_once('-').unwrap();
                    Span {
                        label,
                        start: start.parse().unwrap(),
                        end: end.parse().unwrap(),
                    }
                })
                .collect::<Vec<_>>();
            assert!(!fields.is_empty());
            assert!(references.insert(line.parse().unwrap(), fields).is_none());
        }
        Self {
            vm,
            fmt,
            references,
        }
    }

    fn compare(
        &mut self,
        group: &mut Group,
        line: usize,
        number: Number<'_>,
        want: &str,
        rows: Option<&[Row<'_>]>,
    ) {
        let units: Vec<_> = want.encode_utf16().collect();
        let fields = if let Some(rows) = rows {
            rows.iter()
                .map(|row| {
                    let c = columns(row.text, 3);
                    let start = c[1].parse().unwrap();
                    let end = c[2].parse().unwrap();
                    Span {
                        label: number_field(c[0], &units[start..end]),
                        start,
                        end,
                    }
                })
                .collect()
        } else {
            self.references
                .remove(&line)
                .expect("missing ICU reference offsets")
        };
        assert!(!fields.is_empty());
        let expected = positioned_parts(&units, &fields, None);
        let (opts, divisor) = skeleton_options(number.skeleton).unwrap();
        assert_eq!(divisor, 1);
        let actual = call(
            &mut self.vm,
            &self.fmt,
            &[number.locale, &opts.json(), number.input],
        );
        group.compare(line, expected, actual);
    }

    fn finish(self) {
        assert!(
            self.references.is_empty(),
            "unused ICU reference offsets: {:?}",
            self.references.keys()
        );
    }
}

fn c(group: &mut Group) {
    let data = group.fixture(&format!("icu4c/source/test/cintltst/{C_FORMATTER}"));
    let src = Source::new(&data);
    let block = src.from("void TestSkeletonFormatToString(void) {");
    let args = literals(from(block, "u\"")[0].text);
    let mut input = String::new();
    let mut checks = Checks::new(C_FORMATTER);
    for row in block
        .iter()
        .take_while(|row| !row.text.starts_with("unumf_closeResult("))
    {
        if row.text.starts_with("unumf_format") {
            let arg = row.text.split(',').nth(1).unwrap().trim();
            input = if row.text.starts_with("unumf_formatDecimal(") {
                literal(arg)
            } else {
                arg.to_owned()
            };
        } else if row.text.starts_with("assertUEquals(") {
            checks.compare(
                group,
                row.line,
                Number {
                    locale: &args[1],
                    skeleton: &args[0],
                    input: &input,
                },
                &literals(row.text)[1],
                None,
            );
        }
    }
    for (method, table_name) in [
        ("TestSkeletonFormatToFields", "expectedFields[] ="),
        ("TestFormattedValue", "expectedFieldPositions[] ="),
    ] {
        let block = src.from(&format!("void {method}(void) {{"));
        let args = literals(from(block, "u\"")[0].text);
        let row = from(block, "unumf_formatInt(")[0];
        let input = row
            .text
            .split(',')
            .nth(1)
            .unwrap()
            .trim()
            .trim_end_matches('L');
        let want = if method == "TestFormattedValue" {
            literal(from(from(block, "checkFormattedValue("), "u\"")[0].text)
        } else {
            let raw = lines(&data).nth(row.line - 1).unwrap().1;
            literal(raw.split_once("//").unwrap().1)
        };
        checks.compare(
            group,
            row.line,
            Number {
                locale: &args[1],
                skeleton: &args[0],
                input,
            },
            &want,
            Some(&table(block, table_name)),
        );
    }
    checks.finish();
}

fn cpp(group: &mut Group) {
    let data = group.fixture(&format!("icu4c/source/test/intltest/{CPP_FORMATTER}"));
    let src = Source::new(&data);
    let mut checks = Checks::new(CPP_FORMATTER);
    let mut single = |call: &[Row<'_>], skeleton: &str, fields: Option<&[Row<'_>]>| {
        let i = call
            .iter()
            .position(|row| row.text.ends_with("\");"))
            .unwrap();
        let locale = match call[i - 2].text {
            "Locale::getEnglish()," => "en".to_owned(),
            "Locale::getCanada()," => "en-CA".to_owned(),
            "Locale::getUS()," => "en-US".to_owned(),
            expr => literal(expr).replace('_', "-"),
        };
        let input = call[i - 1].text.trim_end_matches(',');
        checks.compare(
            group,
            call[i].line,
            Number {
                locale: &locale,
                skeleton,
                input,
            },
            &literal(call[i].text),
            fields,
        );
    };
    let block = src.from("::fieldPositionLogic() {");
    for (i, row) in block
        .iter()
        .take_while(|row| {
            !row.text
                .starts_with("void NumberFormatterApiTest::toFormat(")
        })
        .enumerate()
    {
        if !row.text.ends_with("= assertFormatSingle(") {
            continue;
        }
        let call = &block[i..];
        let skeleton = literal(call[2].text);
        if matches!(
            skeleton.as_str(),
            "measure-unit/temperature-kelvin"
                | "measure-unit/length-meter per-measure-unit/duration-second unit-width-full-name"
        ) {
            continue;
        }
        single(
            call,
            &skeleton,
            Some(&table(call, "expectedFieldPositions[] =")),
        );
    }
    for label in [
        "Currency Difference between Narrow and Short (Narrow Version)",
        "Currency Difference between Narrow and Short (Short Version)",
        "Sign position on negative number with pattern spacing",
        "Sign position on negative number with currency spacing",
        "Sign Accounting Negative Iso Code",
        "Sign Accounting Negative Full Name",
    ] {
        let block = src.from(&format!("u\"{label}\""));
        single(block, &literal(block[1].text), None);
    }
    let digits = src.from("u\"Math Numbering System with French Data\"");
    let row = from(digits, "Locale::getFrench(),")[1];
    checks.compare(
        group,
        row.line,
        Number {
            locale: "fr",
            skeleton: &literal(digits[1].text),
            input: "87650",
        },
        &literal(row.text),
        None,
    );
    let types = src.from("::formatTypes() {");
    let dec = from(types, "formatter.formatDecimal(");
    let row = from(dec, "assertEquals(\"Format decNumber\"")[0];
    checks.compare(
        group,
        row.line,
        Number {
            locale: "en",
            skeleton: "",
            input: &literal(dec[0].text),
        },
        &literals(row.text)[1],
        None,
    );
    let row = from(types, "static const char* str =")[0];
    let input = literal(row.text);
    checks.compare(
        group,
        row.line,
        Number {
            locale: "en",
            skeleton: "precision-unlimited",
            input: &input,
        },
        &input,
        None,
    );
    checks.finish();
}

fn simple(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/numbertest_simple.cpp");
    let src = Source::new(&data);
    let block = src.from("void SimpleNumberFormatterTest::testBasic() {");
    let locale = literal(from(block, "SimpleNumberFormatter::forLocale(")[0].text);
    let row = from(block, "snf.formatInt64(")[0];
    let input = row
        .text
        .split_once("snf.formatInt64(")
        .unwrap()
        .1
        .split(',')
        .next()
        .unwrap();
    let result = from(from(from(block, "checkFormattedValue("), "result,"), "u\"")[0];
    Checks::new("").compare(
        group,
        row.line,
        Number {
            locale: &locale,
            skeleton: "",
            input,
        },
        &literal(result.text),
        Some(&table(block, "expectedFieldPositions[] =")),
    );
}

fn attributes(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/numfmtst.cpp");
    let src = Source::new(&data);
    let block = src.from("::TestFormatAttributes() {");
    let mut checks = Checks::new("");
    // ICU checks only fields here. These strings are from the pinned formatter.
    for (marker, skeleton, want) in [
        ("double val = ", "currency/USD", "$12,345.67"),
        ("val = -", "scientific", "-1.23E-5"),
    ] {
        let values = from(block, marker);
        let input = values[0]
            .text
            .split_once("= ")
            .unwrap()
            .1
            .trim_end_matches(';');
        checks.compare(
            group,
            values[0].line,
            Number {
                locale: "en-US",
                skeleton,
                input,
            },
            want,
            Some(&table(values, "int32_t expected[] =")),
        );
    }
}

fn accounting(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/format/NumberFormatTest.java",
    );
    let src = Source::new(&data);
    let mut checks = Checks::new(ACCOUNTING);
    let mut values = Vec::new();
    let mut start = 0;
    for row in table(
        src.from("void TestAccountingCurrency()"),
        "String[][] tests =",
    ) {
        let strings = literals(row.text);
        if values.is_empty() && !strings.is_empty() {
            start = row.line;
        }
        values.extend(strings);
        if !row.text.contains('}') {
            continue;
        }
        let [locale, input, _, _, want, _] = &values[..] else {
            panic!("invalid accounting row {start}")
        };
        let currency = match locale.as_str() {
            "en_US" => "USD",
            "ja_JP" => "JPY",
            "de_DE" => "EUR",
            "en_ID" => "IDR",
            "sh_ME" => "EUR",
            locale if locale.contains("@cf=") => {
                values.clear();
                continue;
            }
            _ => panic!("unknown accounting locale {locale}"),
        };
        checks.compare(
            group,
            start,
            Number {
                locale: &locale.replace('_', "-"),
                skeleton: &format!("currency/{currency} sign-accounting"),
                input,
            },
            want,
            None,
        );
        values.clear();
    }
    checks.finish();
}
