// The fixture selection comes from Ekuma's ICU adapters (0BSD).
use std::cmp::Ordering;
use std::fmt::Display;

use sandbolt::{JsEngine, Persistent};

use super::runner::{Group, Release, Suite, engine, function, rows};
use super::source::{from, quoted, table, uchar};

const FIXTURES: &str = "icu4c/source/test/testdata/";

pub(super) fn register(suite: &mut Suite) {
    for (name, shifted) in [
        ("CollationTest_NON_IGNORABLE_SHORT.txt", false),
        ("CollationTest_SHIFTED_SHORT.txt", true),
    ] {
        let run: fn(&mut Group) = if shifted {
            |group: &mut Group| root(group, "CollationTest_SHIFTED_SHORT.txt", true)
        } else {
            |group: &mut Group| root(group, "CollationTest_NON_IGNORABLE_SHORT.txt", false)
        };
        suite.add(Release::Unicode17, name, run);
    }
    suite.add(Release::Unicode17, "locale-collation/riwords.txt", thai);
    suite.add(Release::Unicode17, "locale-collation/frcoll.cpp", french);
    suite.add(Release::Unicode17, "locale-collation/ficoll.cpp", |group| {
        let source = intltest(group, "ficoll.cpp");
        pair_tables(group, &source, "fi-FI", 4, false);
    });
    suite.add(Release::Unicode17, "locale-collation/trcoll.cpp", |group| {
        let source = intltest(group, "trcoll.cpp");
        pair_tables(group, &source, "tr", 8, false);
    });
    suite.add(
        Release::Unicode17,
        "locale-collation/lcukocol.cpp",
        |group| {
            let source = intltest(group, "lcukocol.cpp");
            pair_tables(group, &source, "ko-KR", 1, false);
        },
    );
    suite.add(Release::Unicode17, "locale-collation/jacoll.cpp", kana);
    suite.add(
        Release::Unicode17,
        "locale-collation/thcoll.cpp",
        thai_rules,
    );
    suite.add(
        Release::Unicode17,
        "locale-collation/regcoll.cpp",
        regressions,
    );
    suite.add(
        Release::Unicode17,
        "locale-collation/cmsccoll.c",
        long_numbers,
    );
    suite.add(
        Release::Unicode17,
        "locale-collation/CollationMiscTest.java",
        java_cases,
    );
    suite.add(Release::Unicode17, "collationtest.txt", matrix);
}

struct Collator {
    compare: Persistent,
    engine: JsEngine,
}

impl Collator {
    fn new(locale: &str, options: &str) -> Self {
        let mut engine = engine();
        let compare = function(
            &mut engine,
            &format!("new Intl.Collator({locale:?}, {options}).compare"),
        );
        Self { compare, engine }
    }

    fn order(&mut self, a: &[u16], b: &[u16]) -> Ordering {
        self.engine
            .scope(|scope| {
                let compare = scope.load_persistent(&self.compare)?;
                let this = scope.undefined()?;
                let a = scope.new_utf16(a)?;
                let b = scope.new_utf16(b)?;
                let result = scope.call(compare, this, &[a, b])?;
                Ok(scope
                    .as_f64(result)
                    .and_then(|number| number.partial_cmp(&0.0))
                    .expect("Intl.Collator.compare returns a signed number"))
            })
            .unwrap()
    }

    fn pair(&mut self, group: &mut Group, case: impl Display, a: &[u16], b: &[u16], want: &str) {
        let order = self.order(a, b);
        let reverse = self.order(b, a);
        if reverse != order.reverse() {
            group.compare(
                case,
                "antisymmetric comparison",
                "same sign in both directions",
            );
        } else {
            let got = if want == "<=" && order != Ordering::Greater {
                "<="
            } else {
                sign(order)
            };
            group.compare(case, want, got);
        }
    }
}

fn sign(order: Ordering) -> &'static str {
    match order {
        Ordering::Less => "<",
        Ordering::Equal => "=",
        Ordering::Greater => ">",
    }
}

fn intltest(group: &Group, name: &str) -> String {
    group.fixture(&format!("icu4c/source/test/intltest/{name}"))
}

fn pair_tables(group: &mut Group, source: &str, locale: &str, tertiary: usize, shifted: bool) {
    let sources = table(source, "::testSourceCases[][");
    let targets = table(source, "::testTargetCases[][");
    let results = table(source, "::results[] =");
    assert_eq!(sources.len(), targets.len());
    assert_eq!(sources.len(), results.len());
    let mut collator = Collator::new(locale, &format!("{{ignorePunctuation:{shifted}}}"));
    for (i, (((_, left), (_, right)), (line, result))) in
        sources.into_iter().zip(targets).zip(results).enumerate()
    {
        if i == tertiary {
            collator = Collator::new(
                locale,
                &format!("{{sensitivity:'base',ignorePunctuation:{shifted}}}"),
            );
        }
        let want = match result.trim_end_matches(',').trim() {
            "Collator::LESS" => "<",
            "Collator::EQUAL" => "=",
            "Collator::GREATER" => ">",
            _ => panic!("line {line} has unknown comparison {result}"),
        };
        collator.pair(group, line, &uchar(&left), &uchar(&right), want);
    }
}

fn french(group: &mut Group) {
    let source = intltest(group, "frcoll.cpp");
    let acute = table(&source, "::testAcute[][");
    let mut collator = Collator::new("fr-CA", "{sensitivity:'accent'}");
    for (i, (left, a)) in acute.iter().enumerate() {
        for (j, (right, b)) in acute.iter().enumerate() {
            collator.pair(
                group,
                format_args!("{left}:{right}"),
                &uchar(a),
                &uchar(b),
                sign(i.cmp(&j)),
            );
        }
    }
    pair_tables(group, &source, "fr-CA", 12, true);
    let regressions = table(&source, "::testBugs[][");
    let mut collator = Collator::new("fr-CA", "{}");
    for (i, (left, a)) in regressions.iter().enumerate() {
        for (right, b) in &regressions[i + 1..] {
            collator.pair(
                group,
                format_args!("{left}:{right}"),
                &uchar(a),
                &uchar(b),
                "<",
            );
        }
    }
}

fn kana(group: &mut Group) {
    let source = intltest(group, "jacoll.cpp");
    for (marker, sensitivity) in [
        ("::testBaseCases[][", "base"),
        ("::testPlainDakutenHandakutenCases[][", "accent"),
    ] {
        let mut collator = Collator::new("ja-JP", &format!("{{sensitivity:{sensitivity:?}}}"));
        for pair in table(&source, marker).windows(2) {
            collator.pair(
                group,
                pair[1].0,
                &uchar(&pair[0].1),
                &uchar(&pair[1].1),
                "<",
            );
        }
    }
}

fn thai_rules(group: &mut Group) {
    let source = intltest(group, "thcoll.cpp");
    for (marker, sensitivity) in [
        ("char* TESTS[] =", "variant"),
        ("char *tests[] =", "accent"),
    ] {
        let mut collator = Collator::new(
            "th-TH",
            &format!("{{sensitivity:{sensitivity:?},ignorePunctuation:true}}"),
        );
        for (line, row) in table(&source, marker) {
            let [left, want, right]: [Vec<u16>; 3] =
                quoted(&row.replace(r"\\", r"\")).try_into().unwrap();
            collator.pair(
                group,
                line,
                &left,
                &right,
                &String::from_utf16(&want).unwrap(),
            );
        }
    }
    group.exclude("ICU runtime tailoring rule & c < ab");
}

fn regressions(group: &mut Group) {
    let source = intltest(group, "regcoll.cpp");
    for (test, table_name, locale, sensitivity) in [
        ("Test4062418", "tests", "fr-CA", "accent"),
        ("Test4066696", "tests", "fr-CA", "accent"),
        ("Test4132736", "test1", "fr-CA", "variant"),
        ("Test4087241", "tests", "da-DK", "accent"),
    ] {
        let (offset, source) = from(&source, &format!("void CollationRegressionTest::{test}("));
        let mut collator = Collator::new(locale, &format!("{{sensitivity:{sensitivity:?}}}"));
        for (line, row) in table(source, &format!("const char16_t {table_name}[][")) {
            let parts: Vec<_> = row
                .split_inclusive('}')
                .filter_map(|part| part.find('{').map(|start| uchar(&part[start..])))
                .collect();
            let [a, want, b]: [Vec<u16>; 3] = parts.try_into().unwrap();
            collator.pair(
                group,
                line + offset,
                &a,
                &b,
                &String::from_utf16(&want).unwrap(),
            );
        }
    }
}

fn long_numbers(group: &mut Group) {
    let source = group.fixture("icu4c/source/test/cintltst/cmsccoll.c");
    let fixture = table(&source, "*longNumericStrings[]=");
    let mut collator = Collator::new("en", "{numeric:true}");
    for (i, (left, a)) in fixture.iter().enumerate() {
        for (right, b) in &fixture[i + 1..] {
            collator.pair(
                group,
                format_args!("{left}:{right}"),
                &quoted(a)[0],
                &quoted(b)[0],
                "<",
            );
        }
    }
}

fn java_cases(group: &mut Group) {
    let source = group.fixture(
        "icu4j/main/collate/src/test/java/com/ibm/icu/dev/test/collator/CollationMiscTest.java",
    );
    for (test, marker, locale, options, want) in [
        ("TestChMove", "String[] chTest =", "cs", "{}", "<"),
        (
            "TestPinyinProblem",
            "String test[]",
            "zh",
            "{collation:'pinyin'}",
            "<",
        ),
        (
            "TestNumericCollation",
            "String basicTestStrings[]",
            "en",
            "{numeric:true}",
            "<",
        ),
        (
            "TestNumericCollation",
            "String thirtyTwoBitNumericStrings[]",
            "en",
            "{numeric:true}",
            "<",
        ),
        (
            "TestNumericCollation",
            "String foreignDigits[]",
            "en",
            "{numeric:true}",
            "<",
        ),
        (
            "TestNumericCollation",
            "String supplementaryDigits[]",
            "en",
            "{numeric:true}",
            "<",
        ),
        (
            "TestNumericCollation",
            "String preZeroTestStrings[]",
            "en",
            "{numeric:true}",
            "=",
        ),
        (
            "TestNumericCollation",
            "String lastDigitDifferent[]",
            "en",
            "{numeric:true}",
            "<",
        ),
    ] {
        let (offset, body) = from(&source, &format!("public void {test}("));
        let fixture = table(body, marker);
        let line = offset + fixture[0].0;
        let values = fixture
            .iter()
            .flat_map(|(_, row)| quoted(row))
            .collect::<Vec<_>>();
        let mut collator = Collator::new(locale, options);
        if marker.contains("lastDigitDifferent") {
            assert_eq!(values.len() % 2, 0);
            for (i, pair) in values.chunks_exact(2).enumerate() {
                collator.pair(group, format_args!("{line}:{i}"), &pair[0], &pair[1], want);
            }
            continue;
        }
        for (i, a) in values.iter().enumerate() {
            for (j, b) in values.iter().enumerate().skip(i + 1) {
                collator.pair(group, format_args!("{line}:{i}:{j}"), a, b, want);
            }
        }
    }
}

struct Settings<'a> {
    locale: &'a str,
    strength: &'a str,
    case_first: Option<&'a str>,
    shifted: Option<bool>,
    numeric: bool,
    case_level: bool,
    backwards: bool,
    reorder: bool,
    max_variable: &'a str,
    unavailable: Option<&'static str>,
}

impl<'a> Settings<'a> {
    fn new(locale: &'a str) -> Self {
        Self {
            locale,
            strength: "tertiary",
            case_first: None,
            shifted: None,
            numeric: false,
            case_level: false,
            backwards: false,
            reorder: false,
            max_variable: "punct",
            unavailable: None,
        }
    }

    fn rules(rules: &str) -> Self {
        let mut settings = Self::new("en");
        match rules {
            "" | "[import el][reorder Zzzz]" | "[import el][reorder others]" => {}
            "[import el]" => settings.locale = "el",
            "[import und-u-co-search][import de-u-co-phonebk]"
            | "[import root-u-co-search][import de-u-co-phonebk]" => {
                settings.locale = "de-u-co-search"
            }
            "[maxVariable space][alternate shifted]" => {
                settings.max_variable = "space";
                settings.shifted = Some(true);
            }
            _ => settings.unavailable = Some("Custom ICU collation tailoring"),
        }
        settings
    }

    fn locale(id: &'a str) -> Self {
        let mut settings = Self::new(id);
        match id.to_ascii_lowercase().as_str() {
            "de@collation=phonebook" => settings.locale = "de-u-co-phonebk",
            "de-u-kv-space-ka-shifted-kn-kk-false-kf-upper-kc-true-ks-level4" => {
                settings.unavailable = Some("ICU shifts only spaces and disables normalization");
            }
            "fr@colbackwards=yes;colstrength=quaternary;kv=currency;colalternate=shifted" => {
                settings.unavailable =
                    Some("ICU enables backwards secondary and shifts through currency");
            }
            "el-u-kr-kana-symbol-grek-hani-cyrl-latn-digit-armn-deva-ethi-thai" => {
                settings.reorder = true
            }
            _ => {}
        }
        settings
    }

    fn option(&mut self, option: &'a str) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        match name {
            "strength" => self.strength = value,
            "caseFirst" => self.case_first = Some(value),
            "alternate" => self.shifted = Some(value == "shifted"),
            "numeric" => self.numeric = value == "on",
            "caseLevel" => self.case_level = value == "on",
            "backwards" => self.backwards = value == "on",
            "maxVariable" => self.max_variable = value,
            "reorder default" => self.reorder = false,
            name if name.starts_with("reorder ") => self.reorder = true,
            _ => panic!("unknown ICU collation setting {option}"),
        }
    }

    fn exclusion(&self) -> Option<&'static str> {
        self.unavailable.or_else(|| {
            if self.reorder {
                Some("Intl.Collator cannot set an explicit script order")
            } else if self.shifted == Some(true) && self.max_variable != "punct" {
                Some("Intl.Collator shifts spaces and punctuation together")
            } else if self.backwards {
                Some("Intl.Collator cannot enable backwards secondary independently of locale data")
            } else if self.case_level && self.strength != "primary" {
                Some("Intl.Collator cannot combine accents with a separate case level")
            } else {
                None
            }
        })
    }

    fn comparators(&self) -> Vec<(&'static str, Collator)> {
        let max = match self.strength {
            "primary" => 1,
            "secondary" => 2,
            "tertiary" | "quaternary" | "identical" => 3,
            _ => panic!("unknown ICU collation strength {}", self.strength),
        };
        let (locale, usage) = self
            .locale
            .strip_suffix("-u-co-search")
            .map_or((self.locale, "sort"), |locale| (locale, "search"));
        [("<1", "base"), ("<2", "accent"), ("<3", "variant")]
            .into_iter()
            .take(max)
            .chain(self.case_level.then_some(("<c", "case")))
            .map(|(level, sensitivity)| {
                let mut options = format!(
                    "{{usage:{usage:?},sensitivity:{sensitivity:?},numeric:{}",
                    self.numeric
                );
                if let Some(case) = self.case_first {
                    options.push_str(&format!(",caseFirst:{case:?}"));
                }
                if let Some(shifted) = self.shifted {
                    options.push_str(&format!(",ignorePunctuation:{shifted}"));
                }
                options.push('}');
                (level, Collator::new(locale, &options))
            })
            .collect()
    }
}

fn matrix(group: &mut Group) {
    let fixture = group.fixture(&format!("{FIXTURES}collationtest.txt"));
    let mut settings = Settings::new("en");
    let mut rules: Option<String> = None;
    let mut previous = Vec::new();
    let mut comparing = false;
    let mut comparators = Vec::new();
    for (line, row) in rows(&fixture) {
        let directive = row.starts_with(['@', '%', '*']);
        if let Some(body) = &mut rules {
            if !directive {
                body.push_str(row);
                continue;
            }
            settings = Settings::rules(body);
            rules = None;
        }
        if directive || row.starts_with("** test: ") {
            comparing = false;
        }
        if let Some(id) = row.strip_prefix("@ locale ") {
            settings = Settings::locale(id);
        } else if let Some(attribute) = row.strip_prefix("% ") {
            settings.option(attribute);
        } else if row == "@ root" {
            settings = Settings::new("en");
        } else if row == "@ rules" {
            rules = Some(String::new());
        } else if row == "* compare" {
            previous.clear();
            comparing = true;
            comparators = if settings.exclusion().is_none() {
                settings.comparators()
            } else {
                Vec::new()
            };
        } else if comparing {
            if let Some(reason) = settings.exclusion() {
                group.exclude(reason);
                continue;
            }
            let mut fields = row.split_whitespace();
            let want = fields.next().unwrap();
            let text = fields.next().unwrap();
            assert!(fields.next().is_none(), "collationtest.txt:{line}");
            let quoted_text = format!("\"{}\"", text.replace('"', "\\\""));
            let current = quoted(&quoted_text).pop().unwrap();
            let mut got = "=";
            for (level, compare) in &mut comparators {
                let forward = compare.order(&previous, &current);
                let backward = compare.order(&current, &previous);
                got = match forward {
                    _ if backward != forward.reverse() => "asymmetric",
                    Ordering::Greater => ">",
                    Ordering::Less if want == "<" => "<",
                    Ordering::Less if got == "=" => *level,
                    Ordering::Equal if got != "=" => "inconsistent levels",
                    _ => got,
                };
                if matches!(got, "asymmetric" | "inconsistent levels" | ">") {
                    break;
                }
            }
            // Intl does not expose the quaternary or identical tie-breaker.
            let want = if matches!(want, "<4" | "<i") {
                "="
            } else {
                want
            };
            group.compare(line, want, got);
            previous = current;
        } else if !row.starts_with("** test: ") {
            panic!("collationtest.txt:{line}: {row}");
        }
    }
}

fn root(group: &mut Group, name: &str, shifted: bool) {
    // The English sort inherits the root. Intl exposes tertiary strength, so a pair
    // ordered by ICU's quaternary or identical level may compare equal here.
    let mut collator = Collator::new(
        "en",
        &format!("{{caseFirst:'false',ignorePunctuation:{shifted}}}"),
    );
    let fixture = group.fixture(&format!("{FIXTURES}{name}"));
    let mut previous = Vec::new();
    for (line, row) in rows(&fixture) {
        let current: Vec<u16> = row
            .split_ascii_whitespace()
            .flat_map(|hex| {
                let cp = u32::from_str_radix(hex, 16).unwrap();
                let mut units = [0; 2];
                let len = match char::from_u32(cp) {
                    Some(ch) => ch.encode_utf16(&mut units).len(),
                    None => {
                        assert!((0xd800..=0xdfff).contains(&cp));
                        units[0] = cp as u16;
                        1
                    }
                };
                units.into_iter().take(len)
            })
            .collect();
        if !previous.is_empty() {
            collator.pair(group, line, &previous, &current, "<=");
        }
        previous = current;
    }
}

fn thai(group: &mut Group) {
    let mut collator = Collator::new("th-TH", "{ignorePunctuation:true}");
    let fixture = group.fixture(&format!("{FIXTURES}riwords.txt"));
    let mut previous = Vec::new();
    for (line, row) in rows(&fixture) {
        let current: Vec<u16> = row.encode_utf16().collect();
        if !previous.is_empty() {
            collator.pair(group, line, &previous, &current, "<=");
        }
        previous = current;
    }
}
