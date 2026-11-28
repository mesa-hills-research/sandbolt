// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use sandbolt::Persistent;

use super::runner::{Group, Release, Suite, call, engine, function};
use super::source::{from, quoted, resource, resource_entries, table, uchar};

pub(super) fn register(suite: &mut Suite) {
    for (name, check) in [
        ("display-names/es.txt", spanish as fn(&mut Group)),
        ("display-names/en.txt", english),
        ("display-names/bn.txt", bengali),
        ("display-names/dtptngts.cpp", field_names),
        ("display-names/CurrencyTest.java", currency_names),
        ("display-names/ULocaleTest.java", calendar_names),
        ("display-names/locnmtst.cpp", components),
        ("display-names/cloctst.c", c_locale_names),
        (
            "display-names/TestLocaleNamePackaging.java",
            packaged_regions,
        ),
    ] {
        suite.add(Release::Cldr49, name, check);
    }
}

fn display() -> (sandbolt::JsEngine, Persistent) {
    let mut js = engine();
    let of = function(
        &mut js,
        "(locale, type, code, style, fallback) => { const value = new Intl.DisplayNames(locale, {type, style, fallback}).of(code); return value === undefined ? '0' : '1' + value; }",
    );
    (js, of)
}

fn strings(source: &str) -> Vec<String> {
    quoted(source)
        .iter()
        .map(|units| String::from_utf16(units).unwrap())
        .collect()
}

fn compare(
    group: &mut Group,
    (js, of): &mut (sandbolt::JsEngine, Persistent),
    line: usize,
    args @ [_, _, code, style, fallback]: [&str; 5],
    want: &str,
) {
    let got = call(js, of, &args);
    group.compare(
        format_args!("{line}:{}:{}:{code}:{style}:{fallback}", args[0], args[1]),
        Some(want),
        got.strip_prefix('1'),
    );
}

fn missing(
    group: &mut Group,
    (js, of): &mut (sandbolt::JsEngine, Persistent),
    line: usize,
    locale: &str,
    kind: &str,
    code: &str,
) {
    let got = call(js, of, &[locale, kind, code, "long", "none"]);
    group.compare(
        format_args!("{line}:{locale}:{kind}:{code}:missing"),
        None,
        got.strip_prefix('1'),
    );
}

fn first_line<'a>(source: &'a str, marker: &str) -> (usize, &'a str) {
    let (i, rest) = from(source, marker);
    (i + 1, rest.lines().next().unwrap())
}

fn spanish(group: &mut Group) {
    let source = group.fixture("icu4c/source/data/region/es.txt");
    names(group, &mut display(), &source, "Countries", "es", "region");
}

fn names(
    group: &mut Group,
    js: &mut (sandbolt::JsEngine, Persistent),
    source: &str,
    key: &str,
    locale: &str,
    kind: &str,
) {
    let (line, long) = resource(source, &format!("{key}{{"));
    let long = resource_entries(long, line);
    let (line, short) = resource(source, &format!("{key}%short{{"));
    let short = resource_entries(short, line);
    assert!(!short.is_empty());
    for (line, code, abbrev) in short {
        let &(long_line, _, full) = long.iter().find(|entry| entry.1 == code).unwrap();
        compare(
            group,
            js,
            long_line,
            [locale, kind, code, "long", "code"],
            &strings(full)[0],
        );
        for style in ["short", "narrow"] {
            compare(
                group,
                js,
                line,
                [locale, kind, code, style, "code"],
                &strings(abbrev)[0],
            );
        }
    }
}

fn english(group: &mut Group) {
    let source = group.fixture("icu4c/source/data/lang/en.txt");
    let mut js = display();
    names(group, &mut js, &source, "Scripts", "en", "script");
    let (line, scripts) = resource(&source, "Scripts{");
    let (offset, body) = resource(scripts, "Kawi{");
    compare(
        group,
        &mut js,
        line + offset + 1,
        ["en", "script", "Kawi", "long", "none"],
        &strings(body)[0],
    );
    let types = group.fixture("icu4c/source/data/misc/keyTypeData.txt");
    let (_, types) = resource(&types, "typeMap{");
    let (line, types) = resource(types, "calendar{");
    let types = resource_entries(types, line);
    let (line, locale_types) = resource(&source, "Types{");
    let (offset, locale_types) = resource(locale_types, "calendar{");
    for (line, legacy, body) in resource_entries(locale_types, line + offset) {
        let (_, _, mapped) = types.iter().find(|entry| entry.1 == legacy).unwrap();
        let mapped = &strings(mapped)[0];
        let code = if mapped.is_empty() { legacy } else { mapped };
        compare(
            group,
            &mut js,
            line,
            ["en", "calendar", code, "long", "none"],
            &strings(body)[0],
        );
    }
}

fn bengali(group: &mut Group) {
    let source = group.fixture("icu4c/source/data/locales/bn.txt");
    let (line, fields) = resource(&source, "fields{");
    let mut js = display();
    for (line, name, body) in resource_entries(fields, line) {
        let Some((line, _, dn)) = resource_entries(body, line - 1)
            .into_iter()
            .find(|row| row.1 == "dn")
        else {
            continue;
        };
        let (code, style) = name.split_once('-').unwrap_or((name, "long"));
        let code = match code {
            "week" => "weekOfYear",
            "zone" => "timeZoneName",
            "dayperiod" => "dayPeriod",
            "dayOfYear" | "weekOfMonth" | "weekdayOfMonth" => {
                group.exclude("ICU field has no Intl.DisplayNames code");
                continue;
            }
            code => code,
        };
        compare(
            group,
            &mut js,
            line,
            ["bn", "dateTimeField", code, style, "code"],
            &strings(dn)[0],
        );
    }
}

fn field_names(group: &mut Group) {
    let source = group.fixture("icu4c/source/test/intltest/dtptngts.cpp");
    let mut js = display();
    for (line, row) in table(&source, "FieldDisplayNameData testData[]") {
        let cols: Vec<_> = row.split(',').map(str::trim).collect();
        assert_eq!(cols.len(), 4);
        let [locale, want]: [String; 2] = strings(&row).try_into().unwrap();
        let code = match cols[1] {
            "UDATPG_QUARTER_FIELD" => "quarter",
            "UDATPG_SECOND_FIELD" => "second",
            "UDATPG_DAY_OF_WEEK_IN_MONTH_FIELD" => {
                group.exclude("Weekday of the month has no Intl.DisplayNames code");
                continue;
            }
            code => panic!("unmapped ICU field: {code}"),
        };
        let style = match cols[2] {
            "UDATPG_WIDE" => "long",
            "UDATPG_ABBREVIATED" => "short",
            "UDATPG_NARROW" => "narrow",
            style => panic!("unmapped ICU field width: {style}"),
        };
        compare(
            group,
            &mut js,
            line,
            [&locale, "dateTimeField", code, style, "code"],
            &want,
        );
    }
}

const JAVA_UTIL: &str = "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/util";

fn currency_names(group: &mut Group) {
    let source = group.fixture(&format!("{JAVA_UTIL}/CurrencyTest.java"));
    let mut js = display();
    for (code, locale) in [("USD", "en"), ("USX", "en-US")] {
        let (line, call) = from(&source, &format!("\"{code}.getName(LONG_NAME"));
        let want = strings(call.lines().nth(1).unwrap());
        compare(
            group,
            &mut js,
            line + 2,
            [locale, "currency", code, "long", "code"],
            &want[0],
        );
    }
    let (line, row) = first_line(&source, "assertEquals(\"currency name mismatch\", \"");
    compare(
        group,
        &mut js,
        line,
        ["en-CA", "currency", "CNY", "long", "code"],
        &strings(row)[1],
    );
    let (i, tests) = from(&source, "void TestCurrencyDisplayNames()");
    let mut locale = String::new();
    let mut fallback = "code";
    for (j, row) in tests.lines().enumerate() {
        if row.contains("getInstance(Locale.GERMANY") {
            break;
        }
        if row.contains("CurrencyDisplayNames.getInstance(") {
            locale = if row.contains("forLanguageTag") {
                strings(row).remove(0)
            } else {
                "de-DE".to_owned()
            };
            fallback = if row.contains(", true)") {
                "none"
            } else {
                "code"
            };
        } else if row.contains("cdn.getName(") {
            let values = strings(row);
            let code = values.last().unwrap();
            if row.trim().starts_with("assertEquals(") {
                compare(
                    group,
                    &mut js,
                    i + j + 1,
                    [&locale, "currency", code, "long", fallback],
                    &values[1],
                );
            } else {
                assert!(row.trim().starts_with("assertNull("));
                missing(group, &mut js, i + j + 1, &locale, "currency", code);
            }
        } else if row.contains("cdn.getSymbol(") || row.contains("cdn.getPluralName(") {
            group.exclude("Currency symbols and plural names are not DisplayNames values");
        }
    }
    for (line, row) in table(&source, "String[][] DISPNAME_TESTDATA") {
        let values = strings(&row);
        if values[0] != "USD" {
            compare(
                group,
                &mut js,
                line,
                ["en-US", "currency", &values[0], "long", "code"],
                &values[1],
            );
        }
        group.exclude("Intl.DisplayNames cannot select ICU's root locale");
        group.exclude("Fixture does not give the Japanese name");
    }
}

fn calendar_names(group: &mut Group) {
    let source = group.fixture(&format!("{JAVA_UTIL}/ULocaleTest.java"));
    let (_, tests) = from(&source, "void TestDisplayKeyword()");
    let mut js = display();
    for (_, row) in table(tests, "String[] data =") {
        let tag = strings(&row).remove(0);
        let (_, code) = tag.split_once(";calendar=").unwrap();
        for (table, locale) in [(0, "en-US"), (1, "zh-CN")] {
            let (line, row) = first_line(&source, &format!("h[{table}].put(\"{code}\","));
            compare(
                group,
                &mut js,
                line,
                [locale, "calendar", code, "long", "code"],
                &strings(row)[1],
            );
        }
        group.exclude("ICU asks for the stand-alone Hans script name");
    }
}

fn components(group: &mut Group) {
    let source = group.fixture("icu4c/source/test/intltest/locnmtst.cpp");
    let (i, tests) = from(&source, "::TestUldnComponents() {");
    let mut js = display();
    for (kind, marker) in [
        ("script", "uldn_scriptDisplayName(ldn,"),
        ("region", "uldn_regionDisplayName(ldn,"),
        (
            "calendar",
            "uldn_keyValueDisplayName(ldn, \"calendar\", \"gregorian\"",
        ),
    ] {
        let (j, call) = from(tests, marker);
        let (line, want) = first_line(call, "test_assert_equal(");
        let code = if kind == "calendar" {
            "gregory".to_owned()
        } else {
            strings(call.lines().next().unwrap()).remove(0)
        };
        compare(
            group,
            &mut js,
            i + j + line,
            ["de-DE", kind, &code, "long", "code"],
            &strings(want)[0],
        );
    }
    for _ in 0..2 {
        group.exclude("Variant and keyword key have no Intl.DisplayNames type");
        group.exclude("Currency keyword appears inside a compound locale name");
    }
    group.exclude("Script enum repeats the string code case");
    for (_, row) in table(&source, "LocNameDispContextItem ctxtItems[]") {
        if row.starts_with("{ \"") {
            group.exclude("ICU capitalization and length contexts on language or compound names");
        }
    }
    let (i, numeric) = from(&source, "::TestNumericRegionID() {");
    let (numeric, _) = numeric
        .split_once('\n')
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap();
    let mut locale = String::new();
    let mut code = String::new();
    for (j, row) in numeric.lines().enumerate() {
        if row.contains("uldn_open(") {
            locale = strings(row)[0].replace('_', "-");
        } else if row.contains("uldn_regionDisplayName(") {
            code = strings(row).remove(0);
        } else if row.contains("test_assert_equal(") {
            compare(
                group,
                &mut js,
                i + j + 2,
                [&locale, "region", &code, "long", "code"],
                &strings(row)[0],
            );
        }
    }
    let (i, with) = from(&source, "::VerifySubstitute(");
    let (j, without) = from(&source, "::VerifyNoSubstitute(");
    for (kind, variable) in [
        ("region", "unknown_region"),
        ("script", "unknown_script"),
        ("calendar", "unknown_ca_value"),
    ] {
        let (_, decl) = first_line(&source, &format!("char {variable}[]"));
        let code = strings(decl).remove(0);
        let want = match kind {
            "region" => code.to_ascii_uppercase(),
            "script" => code[..1].to_ascii_uppercase() + &code[1..],
            _ => code.clone(),
        };
        let (line, _) = first_line(with, &format!("test_assert_equal({variable}, temp)"));
        compare(
            group,
            &mut js,
            i + line,
            ["de-DE", kind, &code, "long", "code"],
            &want,
        );
        let (offset, call) = from(without, &format!("{variable}, temp)"));
        let (line, _) = first_line(call, "test_assert(true == temp.isBogus())");
        missing(group, &mut js, j + offset + line, "de-DE", kind, &code);
    }
}

fn c_locale_names(group: &mut Group) {
    let source = group.fixture("icu4c/source/test/cintltst/cloctst.c");
    let source = source.replace(r"\\u", r"\u");
    let mut js = display();
    let country_row = |marker: &str| {
        let (line, rest) = from(&source, marker);
        let mut cells = Vec::new();
        for (offset, row) in rest.lines().enumerate().skip(1) {
            cells.extend(
                strings(row)
                    .into_iter()
                    .map(|text| (line + offset + 1, text)),
            );
            if row.contains('}') {
                break;
            }
        }
        assert_eq!(cells.len(), 9);
        cells
    };
    let codes = country_row("/* country code */");
    for (language, locale) in [
        ("English", "en-US"),
        ("French", "fr-FR"),
        ("Catalan", "ca-ES"),
        ("Greek", "el-GR"),
    ] {
        let names = country_row(&format!("/* display country ({language}) */"));
        for ((_, code), (line, want)) in codes.iter().zip(names) {
            if code.is_empty() {
                group.exclude("Locale has no region subtag");
            } else {
                compare(
                    group,
                    &mut js,
                    line,
                    [locale, "region", code, "long", "code"],
                    &want,
                );
            }
        }
        group.exclude("ICU asks for the stand-alone Hans script name");
    }
    for (line, row) in table(&source, "displayNameBracketsItems[]") {
        if row.starts_with("{ NULL,") {
            break;
        }
        let [locale, code, tag, want, _]: [String; 5] = strings(&row).try_into().unwrap();
        if tag != "my_Mymr_MM" {
            compare(
                group,
                &mut js,
                line,
                [&locale, "region", &code, "long", "code"],
                &want,
            );
        } else {
            group.exclude("Repeats the same region in another compound name");
        }
    }
    let (i, no_sub) = from(&source, "uldn_openForContext(\"en\", contexts, 1, &status)");
    for kind in ["script", "region"] {
        let (line, row) = first_line(no_sub, &format!("uldn_{kind}DisplayName(ldn,"));
        missing(group, &mut js, i + line, "en", kind, &strings(row)[0]);
    }
    group.exclude("Two-letter calendar keyword is not an Intl.DisplayNames code");
    let (i, warnings) = from(&source, "TestUsingDefaultWarning(void) {");
    for kind in ["script", "region"] {
        let (j, decl) = from(warnings, &format!("const char* {kind} ="));
        let code = strings(decl.lines().next().unwrap()).remove(0);
        let code = code.strip_prefix("und-").unwrap();
        let (k, call) = from(decl, "length = uloc_getDisplay");
        let (line, want) = first_line(call, "u_strcmp(buff,");
        compare(
            group,
            &mut js,
            i + j + k + line,
            [
                &strings(call.lines().next().unwrap())[0],
                kind,
                code,
                "long",
                "code",
            ],
            &strings(want)[0],
        );
    }
    c_keyword_names(group, &mut js, &source);
}

fn c_keyword_names(group: &mut Group, js: &mut (sandbolt::JsEngine, Persistent), source: &str) {
    let (offset, cases) = from(source, "TestDisplayKeywordValues(void){");
    let rows = table(cases, "} testCases[] =");
    for pair in rows.windows(2) {
        let values = strings(&pair[0].1);
        let Some((_, keyword)) = values.first().and_then(|s| s.split_once('@')) else {
            continue;
        };
        let (kind, code) = keyword.split_once('=').unwrap();
        if kind == "collation" {
            group.exclude("Collations have no Intl.DisplayNames type");
        } else {
            let (line, row) = &pair[1];
            compare(
                group,
                js,
                offset + line,
                [&values[1].replace('_', "-"), kind, code, "long", "code"],
                &String::from_utf16(&uchar(row)).unwrap(),
            );
        }
    }
    let (i, multi) = from(
        source,
        "localeID = \"es@collation=phonebook;calendar=buddhist;currency=DEM\"",
    );
    let (_, row) = first_line(multi, "const char* displayLocale =");
    let locale = strings(row).remove(0);
    let rows = table(multi, "UChar expected[][50]");
    for (index, kind, code) in [(0, "calendar", "buddhist"), (2, "currency", "DEM")] {
        let (line, row) = &rows[index];
        compare(
            group,
            js,
            i + line,
            [&locale, kind, code, "long", "code"],
            &String::from_utf16(&uchar(row)).unwrap(),
        );
    }
    group.exclude("Collations have no Intl.DisplayNames type");
}

fn packaged_regions(group: &mut Group) {
    let source = group.fixture(
        "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/TestLocaleNamePackaging.java",
    );
    let locales = ["root", "en-US", "es-ES", "de-DE", "und-TH"];
    let regions = ["", "US", "ES", "DE", "TH"];
    let rows = table(&source, "String[] expectedWithRegionData");
    assert_eq!(rows.len(), locales.len() * regions.len());
    let mut js = display();
    for (i, (line, row)) in rows.iter().enumerate() {
        let locale = locales[i / regions.len()];
        let code = regions[i % regions.len()];
        match (locale, code) {
            ("root" | "und-TH", _) => group.exclude("ICU root or language-less display locale"),
            (_, "") => group.exclude("Locale has no region subtag"),
            _ => compare(
                group,
                &mut js,
                *line,
                [locale, "region", code, "long", "code"],
                &strings(row)[0],
            ),
        }
    }
}
