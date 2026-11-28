use super::source::{Resource, lines, resource};
use crate::runner::{Group, call, engine, function};

const SAMPLES: &str = "icu4c/source/data/misc/plurals.txt";
const RANGES: &str = "icu4c/source/data/misc/pluralRanges.txt";
const PHRASES: &str = "icu4j/main/core/src/test/resources/com/ibm/icu/dev/test/format/plurals.txt";
const LOCALE_PROBE: &str = r#"id => {
    const requested = new Intl.Locale(id);
    const resolved = new Intl.Locale(new Intl.PluralRules(id).resolvedOptions().locale);
    return String(requested.language === resolved.language &&
                  (!requested.region || requested.region === resolved.region));
}"#;

struct Sample {
    value: String,
    digits: usize,
    compact: bool,
}

fn decimals(value: &str) -> usize {
    value
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len())
}

fn examples(category: &Resource<'_>) -> Vec<Sample> {
    let text = category.values.concat();
    let mut samples = Vec::new();
    for section in text.split('@').skip(1) {
        let (_, items) = section.split_once(' ').unwrap();
        for item in items.split(',').map(str::trim).filter(|item| *item != "…") {
            if let Some((mantissa, exponent)) = item.split_once('c') {
                samples.push(Sample {
                    value: format!("{mantissa}e{exponent}"),
                    digits: decimals(mantissa).saturating_sub(exponent.parse().unwrap()),
                    compact: true,
                });
            } else if let Some((lo, hi)) = item.split_once('~') {
                let digits = decimals(lo);
                assert_eq!(digits, decimals(hi));
                let endpoint = |s: &str| s.replace('.', "").parse::<u64>().unwrap();
                for value in endpoint(lo)..=endpoint(hi) {
                    let mut value = format!("{value:0width$}", width = digits + 1);
                    if digits != 0 {
                        value.insert(value.len() - digits, '.');
                    }
                    samples.push(Sample {
                        value,
                        digits,
                        compact: false,
                    });
                }
            } else {
                samples.push(Sample {
                    value: item.to_owned(),
                    digits: decimals(item),
                    compact: false,
                });
            }
        }
    }
    samples
}

pub(super) fn samples(group: &mut Group) {
    let data = group.fixture(SAMPLES);
    let data = resource(&data);
    let mut vm = engine();
    let probe = function(&mut vm, LOCALE_PROBE);
    let select = function(
        &mut vm,
        r#"(locale, type, digits, notation, value) =>
        new Intl.PluralRules(locale, {
            type, notation, compactDisplay: "long",
            minimumFractionDigits: +digits, maximumFractionDigits: +digits
        }).select(Number(value))"#,
    );
    // ICU's root has no Intl locale tag. Some languages have CLDR rules but
    // no matching locale in the formatter's coverage.
    for (kind, mappings) in [("cardinal", "locales"), ("ordinal", "locales_ordinals")] {
        for mapping in &data.child(mappings).children {
            let locale = mapping.name.replace('_', "-");
            if locale == "root" || call(&mut vm, &probe, &[&locale]) == "false" {
                continue;
            }
            for category in &data.child("rules").child(mapping.values[0]).children {
                for (i, sample) in examples(category).into_iter().enumerate() {
                    let notation = if sample.compact {
                        "compact"
                    } else {
                        "standard"
                    };
                    let actual = call(
                        &mut vm,
                        &select,
                        &[
                            &locale,
                            kind,
                            &sample.digits.to_string(),
                            notation,
                            &sample.value,
                        ],
                    );
                    group.compare(
                        format!("{}:{locale}:{kind}:{i}", category.line),
                        category.name,
                        &actual,
                    );
                }
            }
        }
    }
}

fn range_operands<'a>(
    left: &'a [Sample],
    right: &'a [Sample],
) -> Option<(&'a str, &'a str, usize, usize)> {
    for a in left.iter().filter(|s| !s.compact) {
        for b in right.iter().filter(|s| !s.compact) {
            let minimum = [a, b]
                .into_iter()
                .filter(|s| s.digits != 0 && s.value.ends_with('0'))
                .map(|s| s.digits)
                .max()
                .unwrap_or(0);
            if minimum <= a.digits.min(b.digits)
                && a.value.parse::<f64>().unwrap() != b.value.parse::<f64>().unwrap()
            {
                return Some((&a.value, &b.value, minimum, a.digits.max(b.digits)));
            }
        }
    }
    None
}

pub(super) fn ranges(group: &mut Group) {
    let ranges = group.fixture(RANGES);
    let ranges = resource(&ranges);
    let cardinals = group.fixture(SAMPLES);
    let cardinals = resource(&cardinals);
    let mut vm = engine();
    let probe = function(&mut vm, LOCALE_PROBE);
    let select = function(
        &mut vm,
        r#"(locale, min, max, a, b) =>
        new Intl.PluralRules(locale, {minimumFractionDigits: +min, maximumFractionDigits: +max})
            .selectRange(Number(a), Number(b))"#,
    );
    for mapping in &ranges.child("locales").children {
        let locale = mapping.name;
        if call(&mut vm, &probe, &[locale]) == "false" {
            continue;
        }
        let rules = cardinals
            .child("rules")
            .child(cardinals.child("locales").child(locale).values[0]);
        for row in &ranges.child("rules").child(mapping.values[0]).children {
            let [start, end, want] = row.values[..] else {
                panic!("invalid plural range at {}", row.line)
            };
            let first = rules.child(start);
            let left = examples(first);
            let right = examples(rules.child(end));
            let Some((a, b, min, max)) = range_operands(&left, &right) else {
                // ECMA-402 selects the singleton category when the values format alike.
                assert_eq!(start, end, "line {}", row.line);
                assert_eq!(
                    first.values.concat().split('@').next().unwrap().trim(),
                    "n = 1",
                    "line {}",
                    row.line
                );
                continue;
            };
            let actual = call(
                &mut vm,
                &select,
                &[locale, &min.to_string(), &max.to_string(), a, b],
            );
            group.compare(format!("{}:{locale}", row.line), want, &actual);
        }
    }
}

pub(super) fn phrases(group: &mut Group) {
    let rules = group.fixture(SAMPLES);
    let rules = resource(&rules);
    let data = group.fixture(PHRASES);
    let mut vm = engine();
    let select = function(
        &mut vm,
        r#"(locale, digits, value) => new Intl.PluralRules(locale,
        {minimumFractionDigits: +digits, maximumFractionDigits: +digits}).select(Number(value))"#,
    );
    for (line, row) in lines(&data).filter(|(_, row)| !row.is_empty() && !row.starts_with('#')) {
        let (locale, phrase) = row.split_once('\t').unwrap();
        // ICU4J's WritePluralRulesData reads the first decimal in the phrase.
        let start = phrase.find(|c: char| c.is_ascii_digit()).unwrap();
        let tail = &phrase[start..];
        let whole = tail.split(|c: char| !c.is_ascii_digit()).next().unwrap();
        let fraction = tail[whole.len()..]
            .strip_prefix('.')
            .unwrap_or("")
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap();
        let digits = fraction.len();
        let value = &tail[..whole.len() + (digits + usize::from(digits > 0))];
        let mappings = rules.child("locales");
        let mapping = mappings
            .find(locale)
            .unwrap_or_else(|| mappings.child(locale.split('_').next().unwrap()));
        let rules = rules.child("rules").child(mapping.values[0]);
        let want = rules
            .children
            .iter()
            .filter(|cat| cat.name != "other")
            .find(|cat| {
                let text = cat.values.concat();
                let condition = text.split('@').next().unwrap().trim();
                matches_rule(condition, whole, fraction)
            })
            .map_or("other", |cat| cat.name);
        let actual = call(
            &mut vm,
            &select,
            &[&locale.replace('_', "-"), &digits.to_string(), value],
        );
        group.compare(line, want, &actual);
    }
}

fn matches_rule(condition: &str, whole: &str, fraction: &str) -> bool {
    let parse = |s: &str| s.parse::<u64>().unwrap();
    let fraction_number = if fraction.is_empty() {
        0
    } else {
        parse(fraction)
    };
    condition.split(" or ").any(|alternative| {
        alternative.split(" and ").all(|relation| {
            let mut words = relation.split_ascii_whitespace();
            let mut value = match words.next().unwrap() {
                "n" => (fraction_number == 0).then(|| parse(whole)),
                "i" => Some(parse(whole)),
                "v" => Some(fraction.len() as u64),
                "f" => Some(fraction_number),
                "t" => Some(fraction.trim_end_matches('0').parse().unwrap_or(0)),
                "e" => Some(0),
                operand => panic!("unexpected plural operand {operand}"),
            };
            let mut op = words.next().unwrap();
            if op == "%" {
                let modulus = parse(words.next().unwrap());
                value = value.map(|n| n % modulus);
                op = words.next().unwrap();
            }
            assert!(matches!(op, "=" | "!="));
            let member = words.next().unwrap().split(',').any(|range| {
                let (lo, hi) = range.split_once("..").unwrap_or((range, range));
                value.is_some_and(|n| (parse(lo)..=parse(hi)).contains(&n))
            });
            assert!(words.next().is_none());
            member == (op == "=")
        })
    })
}
