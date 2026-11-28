// The relative-time fixture selection follows Ekuma's 0BSD adapters.

use sandbolt::{JsEngine, Persistent};

use super::source::{Row, Source, columns, from, literal, literals, table};
use crate::runner::{Group, Release, Suite, call, engine, function};

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "format/reldatefmttest.cpp", cpp);
    suite.add(Release::Cldr49, "format/crelativedateformattest.c", c);
    suite.add(
        Release::Cldr49,
        "format/RelativeDateTimeFormatterTest.java",
        java,
    );
}

struct Checks {
    vm: JsEngine,
    fmt: Persistent,
}

struct Relative<'a> {
    locale: &'a str,
    style: &'a str,
    numeric: &'a str,
    offset: &'a str,
    unit: &'a str,
}

impl Checks {
    fn new() -> Self {
        let mut vm = engine();
        let fmt = function(
            &mut vm,
            r#"(locale, style, numeric, offset, unit, parts) => {
            const fmt = new Intl.RelativeTimeFormat(locale, {style, numeric});
            if (!parts) return fmt.format(Number(offset), unit);
            return fmt.formatToParts(Number(offset), unit).map(p =>
                (Object.hasOwn(p, "unit") ? p.type + "[" + p.unit + "]" : p.type) + " " + p.value
            ).join("\n");
        }"#,
        );
        Self { vm, fmt }
    }

    fn compare(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        input: &Relative<'_>,
        want: &str,
        parts: bool,
    ) {
        let Relative {
            locale,
            style,
            numeric,
            offset,
            unit,
        } = *input;
        let actual = call(
            &mut self.vm,
            &self.fmt,
            &[
                locale,
                style,
                numeric,
                offset,
                unit,
                if parts { "parts" } else { "" },
            ],
        );
        group.compare(case, want, &actual);
    }

    fn quantity(
        &mut self,
        group: &mut Group,
        row: Row<'_>,
        locale: &str,
        style: &str,
        direction_prefix: &str,
        unit_prefix: &str,
    ) {
        let c = columns(row.text, 4);
        let unit = c[2]
            .strip_prefix(unit_prefix)
            .unwrap()
            .strip_suffix('S')
            .unwrap()
            .to_ascii_lowercase();
        let offset = signed(c[0], c[1].strip_prefix(direction_prefix).unwrap());
        self.compare(
            group,
            row.line,
            &Relative {
                locale,
                style,
                numeric: "always",
                offset: &offset,
                unit: &unit,
            },
            &literal(c[3]),
            false,
        );
    }

    fn annotated(
        &mut self,
        group: &mut Group,
        block: &[Row<'_>],
        marker: &str,
        input: &Relative<'_>,
    ) {
        let row = from(block, marker)[0];
        let want = literal(row.text);
        self.compare(group, row.line, input, &want, false);
        let parts = mixed_parts(
            &want,
            input.unit,
            &table(block, "expectedFieldPositions[] ="),
        );
        self.compare(group, format!("{}:parts", row.line), input, &parts, true);
    }
}

fn signed(offset: &str, direction: &str) -> String {
    assert!(offset.parse::<f64>().unwrap() >= 0.0);
    match direction {
        "LAST" => format!("-{offset}"),
        "NEXT" => offset.to_owned(),
        _ => panic!("unknown relative direction {direction}"),
    }
}

fn weekday(unit: &str) -> bool {
    matches!(
        unit,
        "monday" | "tuesday" | "wednesday" | "thursday" | "friday" | "saturday" | "sunday"
    )
}

fn cpp(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/intltest/reldatefmttest.cpp");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for (name, locale, style) in [
        ("kEnglish", "en", "long"),
        ("kEnglishShort", "en", "short"),
        ("kEnglishNarrow", "en", "narrow"),
        ("kSerbian", "sr", "long"),
        ("kSerbianNarrow", "sr", "narrow"),
        ("kAfrikaans", "af", "long"),
    ] {
        for row in src.table(&format!("{name}[] =")) {
            checks.quantity(
                group,
                row,
                locale,
                style,
                "UDAT_DIRECTION_",
                "UDAT_RELATIVE_",
            );
        }
    }
    for (name, locale, style) in [
        ("kEnglishNoQuantity", "en", "long"),
        ("kEnglishNoQuantityShort", "en", "short"),
        ("kEnglishNoQuantityNarrow", "en", "narrow"),
        ("kSpanishNoQuantity", "es", "long"),
        ("kAfrikaansNoQuantity", "af", "long"),
    ] {
        for row in src.table(&format!("{name}[] =")) {
            let c = columns(row.text, 3);
            let direction = c[0].strip_prefix("UDAT_DIRECTION_").unwrap();
            let unit = c[1]
                .strip_prefix("UDAT_ABSOLUTE_")
                .unwrap()
                .to_ascii_lowercase();
            let want = literal(c[2]);
            if weekday(&unit) || want.is_empty() {
                continue;
            }
            let (unit, offset) = match (unit.as_str(), direction) {
                ("now", "PLAIN") => ("second", "0"),
                (_, "PLAIN") => continue,
                (unit, "LAST_2") => (unit, "-2"),
                (unit, "LAST") => (unit, "-1"),
                (unit, "THIS") => (unit, "0"),
                (unit, "NEXT") => (unit, "1"),
                (unit, "NEXT_2") => (unit, "2"),
                _ => panic!("unknown relative direction {direction}"),
            };
            checks.compare(
                group,
                row.line,
                &Relative {
                    locale,
                    style,
                    numeric: "auto",
                    offset,
                    unit,
                },
                &want,
                false,
            );
        }
    }
    for (name, locale, numeric) in [
        ("kEnglishFormat", "en", "auto"),
        ("kEnglishFormatNumeric", "en", "always"),
        ("kAfrikaansFormatNumeric", "af", "always"),
    ] {
        for row in src.table(&format!("{name}[] =")) {
            let c = columns(row.text, 3);
            let unit = c[1]
                .strip_prefix("UDAT_REL_UNIT_")
                .unwrap()
                .to_ascii_lowercase();
            if weekday(&unit) {
                continue;
            }
            checks.compare(
                group,
                row.line,
                &Relative {
                    locale,
                    style: "long",
                    numeric,
                    offset: c[0],
                    unit: &unit,
                },
                &literal(c[2]),
                false,
            );
        }
    }
    let block = src.from("::TestSidewaysDataLoading() {");
    for (marker, delta, numeric, unit, offset) in [
        (
            "fmt.format(3.0, UDAT_DIRECTION_NEXT, UDAT_RELATIVE_MONTHS",
            1,
            "always",
            "month",
            "3",
        ),
        (
            "fmt.format(3.0, UDAT_DIRECTION_LAST, UDAT_RELATIVE_DAYS",
            1,
            "always",
            "day",
            "-3",
        ),
        (
            "fmt.format(UDAT_DIRECTION_NEXT, UDAT_ABSOLUTE_YEAR",
            -1,
            "auto",
            "year",
            "1",
        ),
    ] {
        let target = from(block, marker)[0].line.wrapping_add_signed(delta);
        let row = block[target - block[0].line];
        checks.compare(
            group,
            row.line,
            &Relative {
                locale: "en-GB",
                style: "narrow",
                numeric,
                offset,
                unit,
            },
            &literal(row.text),
            false,
        );
    }
    let block = src.from("::TestFields() {");
    for (marker, locale, numeric, unit, offset) in [
        (
            "fmt.formatToValue(1, UDAT_REL_UNIT_DAY",
            "en-US",
            "auto",
            "day",
            "1",
        ),
        (
            "fmt.formatToValue(3, UDAT_REL_UNIT_DAY",
            "en-US",
            "auto",
            "day",
            "3",
        ),
        (
            "fmt.formatNumericToValue(1.5, UDAT_REL_UNIT_WEEK",
            "en-US",
            "always",
            "week",
            "1.5",
        ),
        (
            "fmt.formatToValue(12, UDAT_DIRECTION_LAST, UDAT_RELATIVE_HOURS",
            "en-US",
            "always",
            "hour",
            "-12",
        ),
        (
            "fmt.formatToValue(12, UDAT_REL_UNIT_HOUR",
            "sw",
            "auto",
            "hour",
            "12",
        ),
    ] {
        checks.annotated(
            group,
            from(block, marker),
            "expectedString = ",
            &Relative {
                locale,
                style: "long",
                numeric,
                offset,
                unit,
            },
        );
    }
}

fn mixed_parts(want: &str, unit: &str, rows: &[Row<'_>]) -> String {
    let text = want.encode_utf16().collect::<Vec<_>>();
    let mut relative = vec![""; text.len()];
    let mut kinds = vec!["literal"; text.len()];
    for row in rows {
        let c = columns(row.text, 4);
        let start = c[2].parse::<usize>().unwrap();
        let end = c[3].parse::<usize>().unwrap();
        assert!(start < end && end <= text.len());
        match c[0] {
            "UFIELD_CATEGORY_RELATIVE_DATETIME" => relative[start..end].fill(c[1]),
            "UFIELD_CATEGORY_NUMBER" => {
                let kind = match c[1] {
                    "UNUM_INTEGER_FIELD" => "integer",
                    "UNUM_DECIMAL_SEPARATOR_FIELD" => "decimal",
                    "UNUM_FRACTION_FIELD" => "fraction",
                    _ => panic!("unknown number field {}", c[1]),
                };
                kinds[start..end].fill(kind);
            }
            _ => panic!("unknown relative field category {}", c[0]),
        }
    }
    for ((&unit, category), &kind) in text.iter().zip(relative).zip(&kinds) {
        assert_eq!(category == "UDAT_REL_NUMERIC_FIELD", kind != "literal");
        assert!(
            category == "UDAT_REL_LITERAL_FIELD"
                || category == "UDAT_REL_NUMERIC_FIELD"
                || category.is_empty() && char::from_u32(u32::from(unit)).unwrap().is_whitespace()
        );
    }
    let mut offset = 0;
    kinds
        .chunk_by(|a, b| a == b)
        .map(|run| {
            let end = offset + run.len();
            let text = String::from_utf16(&text[offset..end]).unwrap();
            offset = end;
            let kind = run[0];
            if kind == "literal" {
                format!("{kind} {text}")
            } else {
                format!("{kind}[{unit}] {text}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn offset_rows<'a>(src: &Source<'a>, table: &str, n: usize) -> Vec<Row<'a>> {
    let mut rows = src.table(&format!("{table}[kNumOffsets*2] ="));
    for row in &mut rows {
        if let Some((text, _)) = row.text.split_once("/*") {
            row.text = text.trim();
        }
    }
    rows.retain(|row| !row.text.is_empty());
    assert_eq!(rows.len(), n, "wrong number of rows in {table}");
    rows
}

fn span_parts(span: &str, want: &str, unit: &str) -> String {
    let c = columns(span, 3);
    if c == ["-1", "-1", "-1"] {
        return format!("literal {want}");
    }
    assert_eq!(c[0], "UDAT_REL_NUMERIC_FIELD");
    let start = c[1].parse::<usize>().unwrap();
    let end = c[2].parse::<usize>().unwrap();
    let text = want.encode_utf16().collect::<Vec<_>>();
    assert!(start < end && end <= text.len());
    let mut parts = Vec::new();
    if start != 0 {
        parts.push(format!(
            "literal {}",
            String::from_utf16(&text[..start]).unwrap()
        ));
    }
    // The C fixture spans identify the whole number. The selected English and
    // French examples contain no grouping and have at most one decimal point.
    let number = String::from_utf16(&text[start..end]).unwrap();
    if let Some(i) = number.find([',', '.']) {
        parts.push(format!("integer[{unit}] {}", &number[..i]));
        parts.push(format!("decimal[{unit}] {}", &number[i..i + 1]));
        parts.push(format!("fraction[{unit}] {}", &number[i + 1..]));
    } else {
        parts.push(format!("integer[{unit}] {number}"));
    }
    if end != text.len() {
        parts.push(format!(
            "literal {}",
            String::from_utf16(&text[end..]).unwrap()
        ));
    }
    parts.join("\n")
}

fn c(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/crelativedateformattest.c");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    let line = src.from("double offsets[] =")[0].text;
    let offsets = line
        .split_once('{')
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0
        .split(',')
        .map(str::trim)
        .collect::<Vec<_>>();
    for item in src.table("fmtTestItems[] =").chunks(2) {
        if item[0].text.starts_with("{ NULL") {
            break;
        }
        let row = [item[0].text, item[1].text].concat();
        let c = columns(&row, 7);
        let unit = c[4]
            .strip_prefix("UDAT_REL_UNIT_")
            .unwrap()
            .to_ascii_lowercase();
        if weekday(&unit) || c[1] != "-1" || c[3] == "UDISPCTX_CAPITALIZATION_FOR_STANDALONE" {
            continue;
        }
        assert_eq!(c[3], "UDISPCTX_CAPITALIZATION_FOR_MIDDLE_OF_SENTENCE");
        let locale = literal(c[0]).replace("@calendar=iso8601", "-u-ca-iso8601");
        let style = c[2]
            .strip_prefix("UDAT_STYLE_")
            .unwrap()
            .to_ascii_lowercase();
        let results = offset_rows(&src, c[5], offsets.len());
        let fields = offset_rows(&src, c[6], offsets.len());
        for ((offset, result), field) in offsets.iter().zip(results).zip(fields) {
            let wants = literals(result.text);
            let spans = field
                .text
                .trim_end_matches(',')
                .split("},")
                .collect::<Vec<_>>();
            assert_eq!(wants.len(), 2);
            assert_eq!(spans.len(), 2);
            for ((want, span), numeric) in wants.iter().zip(spans).zip(["auto", "always"]) {
                let input = Relative {
                    locale: &locale,
                    style: &style,
                    numeric,
                    offset,
                    unit: &unit,
                };
                let section = item[0].line;
                checks.compare(
                    group,
                    format!("{}:{section}:{numeric}", result.line),
                    &input,
                    want,
                    false,
                );
                checks.compare(
                    group,
                    format!("{}:{section}:{numeric}:parts", field.line),
                    &input,
                    &span_parts(span, want, &unit),
                    true,
                );
            }
        }
    }
    let block = src.from("ureldatefmt_formatToResult(fmt, -1, UDAT_REL_UNIT_WEEK");
    checks.annotated(
        group,
        block,
        "u\"",
        &Relative {
            locale: "en-US",
            style: "short",
            numeric: "auto",
            offset: "-1",
            unit: "week",
        },
    );
}

fn java(group: &mut Group) {
    let data = group.fixture("icu4j/main/core/src/test/java/com/ibm/icu/dev/test/format/RelativeDateTimeFormatterTest.java");
    let src = Source::new(&data);
    let mut checks = Checks::new();
    // The Java legacy quantity API also supports quarters.
    for (suffix, style) in [("", "long"), ("Short", "short"), ("Narrow", "narrow")] {
        let block = src.from(&format!("void TestRelativeDateWithQuantity{suffix}()"));
        for row in table(block, "Object[][] data =")
            .into_iter()
            .filter(|row| row.text.contains("RelativeUnit.QUARTERS"))
        {
            checks.quantity(group, row, "en-US", style, "Direction.", "RelativeUnit.");
        }
    }
    let block = src.from("void TestSidewaysDataLoading()");
    for (i, row) in block.iter().take_while(|row| row.text != "}").enumerate() {
        let Some((_, args)) = row.text.split_once(" = fmt.format(") else {
            continue;
        };
        let c = columns(args.strip_suffix(");").unwrap(), 3);
        let unit = c[2]
            .strip_prefix("RelativeUnit.")
            .unwrap()
            .strip_suffix('S')
            .unwrap()
            .to_ascii_lowercase();
        let offset = signed(c[0], c[1].strip_prefix("Direction.").unwrap());
        checks.compare(
            group,
            row.line,
            &Relative {
                locale: "en-GB",
                style: "narrow",
                numeric: "always",
                offset: &offset,
                unit: &unit,
            },
            &literals(block[i + 1].text)[1],
            false,
        );
    }
    let block = src.from("void TestJavaLocale()");
    let line = from(block, "double amount = ")[0].text;
    let offset = format!(
        "-{}",
        line.split_once(" = ")
            .unwrap()
            .1
            .strip_suffix("d;")
            .unwrap()
    );
    let row = from(block, "assertEquals(")[0];
    checks.compare(
        group,
        row.line,
        &Relative {
            locale: "en-US",
            style: "long",
            numeric: "always",
            offset: &offset,
            unit: "second",
        },
        &literals(row.text)[1],
        false,
    );
}
