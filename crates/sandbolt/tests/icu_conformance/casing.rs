// The fixture mappings and contextual samples come from Ekuma (0BSD).
use std::collections::HashMap;

use sandbolt::{JsEngine, Persistent};

use super::runner::{Group, Release, Suite, call, engine, function, rows};
use super::source::{from, quoted};

const DATA: &str = "icu4c/source/data/unidata/UnicodeData.txt";
const SPECIAL: &str = "icu4c/source/data/unidata/SpecialCasing.txt";

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Unicode17, "UnicodeData.txt", |g| unicode(g, false));
    suite.add(Release::Unicode17, "SpecialCasing.txt", |g| {
        unicode(g, true)
    });
    suite.add(Release::Unicode17, "casing.txt", resources);
    suite.add(Release::Unicode17, "strcase.cpp", armenian);
}

struct Casing {
    lower: Persistent,
    upper: Persistent,
    engine: JsEngine,
}

impl Casing {
    fn new() -> Self {
        let mut engine = engine();
        let lower = function(
            &mut engine,
            "(s, tag) => tag ? s.toLocaleLowerCase(tag) : s.toLowerCase()",
        );
        let upper = function(
            &mut engine,
            "(s, tag) => tag ? s.toLocaleUpperCase(tag) : s.toUpperCase()",
        );
        Self {
            lower,
            upper,
            engine,
        }
    }

    fn map(&mut self, lower: bool, input: &str, locale: &str) -> String {
        call(
            &mut self.engine,
            if lower { &self.lower } else { &self.upper },
            &[input, locale],
        )
    }
}

fn codepoints(field: &str) -> String {
    field
        .split_ascii_whitespace()
        .map(|cp| char::from_u32(u32::from_str_radix(cp, 16).unwrap()).unwrap())
        .collect()
}

struct Rule<'a> {
    line: usize,
    ch: char,
    locale: &'a str,
    context: &'a str,
    mapping: [String; 2],
}

fn contexts(context: &str) -> &'static [(&'static str, &'static str)] {
    match context {
        "" => &[("@", "")],
        "Final_Sigma" => &[
            ("A\u{301}@\u{301}", "Final_Sigma"),
            ("A\u{301}@\u{301}B", ""),
            (".\u{301}@", ""),
        ],
        "After_Soft_Dotted" => &[("i\u{323}@", "After_Soft_Dotted"), ("i\u{301}@", "")],
        "More_Above" => &[("@\u{323}\u{301}", "More_Above"), ("@\u{323}A\u{301}", "")],
        "After_I" => &[("I\u{323}@", "After_I"), ("A\u{323}@", "")],
        "Not_Before_Dot" => &[
            ("@\u{301}\u{307}", "Not_Before_Dot"),
            ("@\u{307}", "After_I"),
        ],
        _ => panic!("unknown Unicode casing context {context}"),
    }
}

fn unicode(group: &mut Group, special: bool) {
    let data = group.fixture(DATA);
    let mut defaults: HashMap<char, [String; 2]> = HashMap::new();
    let mut simple = Vec::new();
    for (line, row) in rows(&data) {
        let fields: Vec<_> = row.split(';').collect();
        assert_eq!(fields.len(), 15, "UnicodeData.txt:{line}");
        if fields[12].is_empty() && fields[13].is_empty() {
            continue;
        }
        let input = codepoints(fields[0]);
        let ch = input.chars().next().unwrap();
        let mapping = [fields[13], fields[12]].map(|v| {
            if v.is_empty() {
                input.clone()
            } else {
                codepoints(v)
            }
        });
        defaults.insert(ch, mapping);
        simple.push((line, ch));
    }
    let fixture = group.fixture(SPECIAL);
    let rules: Vec<_> = rows(&fixture)
        .map(|(line, row)| {
            let mut columns = row.strip_suffix(';').unwrap().split(';').map(str::trim);
            let ch = codepoints(columns.next().unwrap()).chars().next().unwrap();
            let lower = codepoints(columns.next().unwrap());
            columns.next().unwrap();
            let upper = codepoints(columns.next().unwrap());
            let mut locale = "";
            let mut context = "";
            if let Some(conditions) = columns.next() {
                for item in conditions.split_ascii_whitespace() {
                    if matches!(item, "lt" | "tr" | "az") {
                        locale = item;
                    } else {
                        context = item;
                    }
                }
            }
            assert!(columns.next().is_none(), "SpecialCasing.txt:{line}");
            Rule {
                line,
                ch,
                locale,
                context,
                mapping: [lower, upper],
            }
        })
        .collect();
    for rule in &rules {
        if rule.locale.is_empty() && rule.context.is_empty() {
            defaults.insert(rule.ch, rule.mapping.clone());
        }
    }
    let mut casing = Casing::new();
    if !special {
        for (line, ch) in simple {
            let input = ch.to_string();
            let got = [casing.map(true, &input, ""), casing.map(false, &input, "")];
            group.compare(line, &defaults[&ch], &got);
        }
        return;
    }
    for rule in &rules {
        for (i, (pattern, active)) in contexts(rule.context).iter().enumerate() {
            let input = pattern.replace('@', &rule.ch.to_string());
            let locales = [rule.locale, "en"];
            let test_english = i == 0 && !rule.locale.is_empty();
            for locale in &locales[..1 + usize::from(test_english)] {
                let mut want = [String::new(), String::new()];
                for ch in input.chars() {
                    let conditional = rules.iter().find(|r| {
                        r.ch == ch
                            && (!r.locale.is_empty() || !r.context.is_empty())
                            && (r.locale.is_empty() || &r.locale == locale)
                            && (r.context.is_empty() || &r.context == active)
                    });
                    let mapping = conditional
                        .map(|r| &r.mapping)
                        .or_else(|| defaults.get(&ch));
                    for (j, text) in want.iter_mut().enumerate() {
                        if let Some(mapping) = mapping {
                            text.push_str(&mapping[j]);
                        } else {
                            text.push(ch);
                        }
                    }
                }
                let got = [
                    casing.map(true, &input, locale),
                    casing.map(false, &input, locale),
                ];
                group.compare(format_args!("{}:{i}:{locale}", rule.line), want, got);
            }
        }
    }
}

fn resources(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/testdata/casing.txt");
    let mut casing = Casing::new();
    let mut mode = "";
    for (i, row) in fixture.lines().enumerate() {
        let row = row.trim();
        if let Some(header) = row.strip_suffix(" {")
            && matches!(
                header,
                "lowercasing" | "uppercasing" | "titlecasing" | "casefolding"
            )
        {
            mode = header;
        }
        if !row.starts_with("{ \"") {
            continue;
        }
        if matches!(mode, "titlecasing" | "casefolding") {
            group.exclude("Titlecasing and case folding have no matching String methods");
            continue;
        }
        let [input, want, locale]: [Vec<u16>; 3] =
            quoted(row.split("//").next().unwrap()).try_into().unwrap();
        let [input, want, locale] =
            [input, want, locale].map(|units| String::from_utf16(&units).unwrap());
        let got = casing.map(mode == "lowercasing", &input, &locale);
        group.compare(i + 1, want, got);
    }
}

fn armenian(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/strcase.cpp");
    let (offset, body) = from(&fixture, "void StringCaseTest::TestArmenian() {");
    let mut casing = Casing::new();
    let (_, text) = from(body, "UnicodeString s(u\"");
    let input = String::from_utf16(&quoted(text.lines().next().unwrap())[0]).unwrap();
    for (i, row) in body.lines().take_while(|row| *row != "}").enumerate() {
        if row.contains("assertEquals(\"title ") {
            group.exclude("Titlecasing has no matching String method");
        }
        if !row.contains("assertEquals(\"upper ") {
            continue;
        }
        let strings = quoted(row);
        let operation = String::from_utf16(&strings[0]).unwrap();
        let want = String::from_utf16(&strings[1]).unwrap();
        let locale = operation.strip_prefix("upper ").unwrap();
        let got = casing.map(false, &input, if locale == "root" { "" } else { locale });
        group.compare(offset + i + 1, want, got);
    }
}
