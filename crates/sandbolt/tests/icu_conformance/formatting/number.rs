// ICU pattern and skeleton mappings follow Ekuma's 0BSD adapters.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::source::{Source, columns, from, lines, literal, literals, table};
use crate::runner::{Group, Release, Suite, call, engine, function};
use sandbolt::{JsEngine, Persistent};

const FORMAT: &str = r#"(locale, options, input, plural) => plural
    ? new Intl.PluralRules(locale, JSON.parse(options)).select(Number(input))
    : new Intl.NumberFormat(locale, JSON.parse(options)).format(input)"#;
const ICU_C: &str = "icu4c/source/test/testdata/";
const ICU_J: &str = "icu4j/main/core/src/test/resources/com/ibm/icu/dev/test/format/";
const JAVA: &str = "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/";

pub(super) fn register(suite: &mut Suite) {
    suite.add(
        Release::Cldr49,
        "format/numberpermutationtest.txt",
        permutations,
    );
    suite.add(Release::Cldr49, "format/dcfmtest.txt", decimal);
    suite.add(
        Release::Cldr49,
        "format/numberformattestspecification.txt",
        specification,
    );
    suite.add(Release::Cldr49, "format/NumberFormatTestCases.txt", c_cases);
    suite.add(
        Release::Cldr49,
        "format/icu4j-NumberFormatTestCases.txt",
        java_cases,
    );
    suite.add(Release::Cldr49, "format/unumberformattertst.c", increment);
    suite.add(
        Release::Cldr49,
        "format/NumberFormatterApiTest.java",
        precision,
    );
    suite.add(
        Release::Cldr49,
        "format/currtest.c",
        currency_fraction_digits,
    );
    suite.add(
        Release::Cldr49,
        "format/CompactDecimalFormatTest.java",
        compact_serbian,
    );
}

#[derive(Default)]
pub(super) struct Options(BTreeMap<&'static str, String>);

impl Options {
    fn text(&mut self, key: &'static str, value: &str) {
        self.0.insert(key, format!("{value:?}"));
    }

    fn raw(&mut self, key: &'static str, value: impl ToString) {
        self.0.insert(key, value.to_string());
    }

    fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    fn precision(&mut self, kind: Precision, min: usize, max: usize) {
        let (min_key, max_key) = match kind {
            Precision::Fraction => ("minimumFractionDigits", "maximumFractionDigits"),
            Precision::Significant => ("minimumSignificantDigits", "maximumSignificantDigits"),
        };
        self.raw(min_key, min);
        self.raw(max_key, max);
    }

    pub(super) fn json(&self) -> String {
        let mut json = String::from("{");
        for (i, (key, value)) in self.0.iter().enumerate() {
            if i != 0 {
                json.push(',');
            }
            write!(json, "{key:?}:{value}").unwrap();
        }
        json.push('}');
        json
    }
}

#[derive(Clone, Copy)]
enum Precision {
    Fraction,
    Significant,
}
use Precision::{Fraction, Significant};

// All scaled inputs in these fixtures have integral multiplier and terminating quotient.
pub(super) fn scale(input: &str, numerator: i128, denominator: i128) -> String {
    if matches!(input, "NaN" | "Infinity" | "-Infinity") {
        return match (input, numerator < 0) {
            ("Infinity", true) => "-Infinity",
            ("-Infinity", true) => "Infinity",
            _ => input,
        }
        .to_owned();
    }
    let (mantissa, exp) = input.split_once(['e', 'E']).unwrap_or((input, "0"));
    let fraction = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
    let n = mantissa.replace('.', "").parse::<i128>().unwrap() * numerator;
    let mut exp = exp.parse::<i32>().unwrap() - i32::try_from(fraction).unwrap();
    let mut n = n.unsigned_abs();
    let denominator = u128::try_from(denominator).unwrap();
    while !n.is_multiple_of(denominator) {
        n *= 10;
        exp -= 1;
    }
    let sign = if input.starts_with('-') != (numerator < 0) {
        "-"
    } else {
        ""
    };
    format!("{sign}{}e{exp}", n / denominator)
}

pub(super) fn skeleton_options(skeleton: &str) -> Option<(Options, i128)> {
    let parts = skeleton.split_ascii_whitespace().collect::<Vec<_>>();
    let mut opts = Options::default();
    opts.text("roundingMode", "halfEven");
    let (mut currency, mut unit, mut width) = ("", "", "");
    let mut per_day = false;
    let mut compact = false;
    let mut divisor = 1;
    for part in &parts {
        let part = part.strip_suffix("/w").map_or(*part, |precision| {
            opts.text("trailingZeroDisplay", "stripIfInteger");
            precision
        });
        match part {
            "compact-short" | "compact-long" => {
                compact = true;
                opts.text("notation", "compact");
                opts.text("compactDisplay", part.strip_prefix("compact-").unwrap());
            }
            "scientific" => opts.text("notation", part),
            "scientific/+ee/sign-always"
            | "measure-unit/length-furlong"
            | "integer-width/##00"
            | "decimal-always" => return None,
            "percent" if parts.contains(&"unit-width-full-name") => unit = part,
            "percent" | "%x100" => {
                opts.text("style", "percent");
                // The percent skeleton adds a symbol without scaling its input.
                if part == "percent" {
                    divisor *= 100;
                }
            }
            "meter" | "fahrenheit" | "inch" => unit = part,
            "per-measure-unit/duration-day" => per_day = true,
            "precision-integer" => opts.precision(Fraction, 0, 0),
            "precision-currency-standard" => (),
            "precision-increment/0.05" => {
                opts.raw("roundingIncrement", 5);
                opts.precision(Fraction, 2, 2);
            }
            ".00" | ".000" => opts.precision(Fraction, part.len() - 1, part.len() - 1),
            "precision-unlimited" => opts.raw("maximumFractionDigits", 100),
            ".###" => opts.raw("maximumFractionDigits", 3),
            ".##/@@@+" | ".00/@@@*" => {
                opts.precision(Fraction, part.bytes().filter(|&c| c == b'0').count(), 2);
                opts.precision(Significant, 1, 3);
                opts.text("roundingPriority", "morePrecision");
            }
            "@@" => opts.precision(Significant, 2, 2),
            "rounding-mode-floor" => opts.text("roundingMode", "floor"),
            "rounding-mode-half-up" => opts.text("roundingMode", "halfExpand"),
            "scale/0.5" => divisor *= 2,
            "group-on-aligned" => opts.text("useGrouping", "always"),
            "latin" => opts.text("numberingSystem", "latn"),
            "sign-always" => opts.text("signDisplay", "always"),
            "sign-accounting" => opts.text("currencySign", "accounting"),
            "sign-accounting-except-zero" => {
                opts.text("signDisplay", "exceptZero");
                opts.text("currencySign", "accounting");
            }
            _ if part.starts_with("currency/") => currency = &part[9..],
            _ if part.starts_with("measure-unit/") => unit = part[13..].split_once('-').unwrap().1,
            _ if part.starts_with("unit-width-") => width = &part[11..],
            _ if part.starts_with("numbering-system/") => opts.text("numberingSystem", &part[17..]),
            _ => panic!("unmapped number skeleton {part:?}"),
        }
    }
    if !currency.is_empty() {
        opts.text("style", "currency");
        opts.text("currency", currency);
        match width {
            "narrow" => opts.text("currencyDisplay", "narrowSymbol"),
            "full-name" => opts.text("currencyDisplay", "name"),
            "iso-code" => opts.text("currencyDisplay", "code"),
            "" | "short" => (),
            _ => panic!("unknown currency width {width}"),
        }
    } else if !unit.is_empty() {
        opts.text("style", "unit");
        let unit = if per_day {
            format!("{unit}-per-day")
        } else {
            unit.to_owned()
        };
        opts.text("unit", &unit);
        match width {
            "full-name" => opts.text("unitDisplay", "long"),
            "narrow" => opts.text("unitDisplay", "narrow"),
            "" | "short" => (),
            _ => panic!("unknown unit width {width}"),
        }
    }
    if !compact
        && currency.is_empty()
        && !opts.has("maximumSignificantDigits")
        && !opts.has("maximumFractionDigits")
    {
        opts.raw("maximumFractionDigits", 6);
    }
    Some((opts, divisor))
}

pub(super) fn permutations(group: &mut Group) {
    let data = group.fixture(&format!("{ICU_C}numberpermutationtest.txt"));
    let mut vm = engine();
    let fun = function(&mut vm, FORMAT);
    // The same formatDouble inputs appear in each locale block of ICU's reader.
    let inputs = ["0", "91827.3645", "-0.22222"];
    let locales = ["es-MX", "zh-TW", "bn-BD"];
    let mut rows = lines(&data).filter(|(_, row)| !row.is_empty() && !row.starts_with('#'));
    while let Some((line, skeleton)) = rows.next() {
        assert!(
            !skeleton.starts_with(' '),
            "line {line}: expected a skeleton"
        );
        let settings = skeleton_options(skeleton);
        for locale in locales {
            assert_eq!(rows.next().unwrap().1, format!("  {locale}"));
            for input in inputs {
                let (line, row) = rows.next().unwrap();
                let want = row.strip_prefix("    ").unwrap();
                if let Some((opts, divisor)) = &settings {
                    let value = if *divisor == 1 {
                        input.to_owned()
                    } else {
                        scale(input, 1, *divisor)
                    };
                    let actual = call(&mut vm, &fun, &[locale, &opts.json(), &value, ""]);
                    group.compare(line, want, &actual);
                }
            }
        }
    }
}

fn decimal_options<'a>(mut pattern: &str, get: impl Fn(&str) -> &'a str) -> Option<Options> {
    let mut opts = Options::default();
    let mode = match get("roundingMode").to_ascii_lowercase().as_str() {
        "" | "default" | "halfeven" => "halfEven",
        "ceiling" => "ceil",
        "floor" => "floor",
        "up" => "expand",
        "down" => "trunc",
        "halfup" => "halfExpand",
        "halfdown" => "halfTrunc",
        "halfceiling" => "halfCeil",
        "halffloor" => "halfFloor",
        "halfodd" | "unnecessary" => return None,
        mode => panic!("unknown rounding mode {mode}"),
    };
    opts.text("roundingMode", mode);
    opts.raw("useGrouping", false);
    let set = |key| !get(key).is_empty();
    if pattern.contains('*')
        || pattern.ends_with('.')
        || [
            "formatWidth",
            "padPosition",
            "positivePrefix",
            "negativePrefix",
            "positiveSuffix",
            "negativeSuffix",
        ]
        .into_iter()
        .any(set)
        || get("currencyUsage") == "cash"
        || get("decimalSeparatorAlwaysShown") == "1"
        || get("exponentSignAlwaysShown") == "1"
        || get("minimumExponentDigits").parse::<usize>().unwrap_or(1) > 1
    {
        return None;
    }
    if get("signAlwaysShown") == "1" || pattern == "+0;-#" {
        opts.text("signDisplay", "always");
    }
    if pattern == "0;0" {
        opts.text("signDisplay", "never");
    }
    pattern = match pattern {
        "+0;-#" | "0;0" => "0",
        _ => pattern.strip_suffix(';').unwrap_or(pattern),
    };
    let mut currency = false;
    if pattern.starts_with('¤') && pattern.matches('¤').count() == 1 && get("locale") == "en" {
        currency = true;
        opts.text("style", "currency");
        opts.text("currency", get("currency"));
        pattern = pattern.strip_prefix('¤').unwrap();
    } else if pattern.ends_with('%') && get("locale") == "en" {
        opts.text("style", "percent");
        pattern = pattern.strip_suffix('%').unwrap();
    }
    if !pattern
        .bytes()
        .all(|c| c.is_ascii_digit() || b"#@.,E+".contains(&c))
    {
        return None;
    }
    if pattern.is_empty() {
        opts.raw("maximumFractionDigits", 100);
        return Some(opts);
    }
    let (mantissa, exponent) = pattern.split_once('E').unwrap_or((pattern, ""));
    if !matches!(exponent, "" | "0") {
        return None;
    }
    let scientific = !exponent.is_empty() || get("useScientific") == "1";
    if !scientific && set("maxIntegerDigits") {
        return None;
    }
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let setting = |key, default| {
        if get(key).is_empty() {
            default
        } else {
            get(key).parse::<usize>().unwrap()
        }
    };
    let groups = whole.split(',').collect::<Vec<_>>();
    if groups.len() > 1 || get("useGrouping") == "1" {
        let primary = setting("grouping", groups.last().unwrap().len());
        let secondary = setting(
            "grouping2",
            if groups.len() > 2 {
                groups[groups.len() - 2].len()
            } else {
                primary
            },
        );
        if primary != 3 || secondary != 3 {
            return None;
        }
        opts.text(
            "useGrouping",
            if get("minGroupingDigits") == "2" {
                "min2"
            } else {
                "always"
            },
        );
    }
    if get("useGrouping") == "0" {
        opts.raw("useGrouping", false);
    }
    let whole = whole.replace(',', "");
    let min_int = setting("minIntegerDigits", whole.trim_start_matches('#').len());
    let max_int = setting("maxIntegerDigits", whole.len());
    let min_frac = setting("minFractionDigits", fraction.trim_end_matches('#').len());
    let max_frac = setting("maxFractionDigits", min_frac.max(fraction.len()));
    let mut min_sig = setting("minSigDigits", whole.matches('@').count());
    let mut max_sig = setting("maxSigDigits", whole.trim_start_matches('#').len());
    if scientific {
        if whole.contains('@') || max_int <= 1 || max_int > 8 && min_int <= 1 {
            opts.text("notation", "scientific");
        } else if max_int == 3 && min_int < 3 {
            opts.text("notation", "engineering");
        } else {
            return None;
        }
        if min_int == 0 && (whole.is_empty() || max_int == 0 && max_frac != 0) {
            return None;
        }
        if !whole.contains('@') && !set("maxSigDigits") {
            // DecimalFormat rounds the mantissa to the sum of the minimum
            // integer width and the fraction digits.
            min_sig = (min_int + min_frac).max(1);
            max_sig = min_int + max_frac;
            if max_int > min_int && min_int > 1 {
                min_sig = 1 + min_frac;
            }
            if min_int == 0 && min_frac == 0 && max_frac > 0 {
                max_sig += 1;
            }
            if max_sig == 0 {
                max_sig = 21;
            }
            max_sig = max_sig.max(min_sig);
        }
    } else {
        if !whole.contains('@')
            && min_int == 0
            && (whole.is_empty() || min_frac > 0 || mantissa.ends_with('.'))
        {
            return None;
        }
        if !whole.contains('@') {
            opts.raw("minimumIntegerDigits", min_int.max(1));
        }
    }
    if scientific || min_sig != 0 || set("maxSigDigits") {
        if max_sig > 21 {
            return None;
        }
        opts.precision(Significant, min_sig.max(1), max_sig.max(1));
    } else if !currency {
        opts.precision(Fraction, min_frac, max_frac);
    }
    let increment = if set("roundingIncrement") {
        get("roundingIncrement").to_owned()
    } else if mantissa.bytes().any(|c| matches!(c, b'1'..=b'9')) {
        mantissa.replace(['#', ','], "")
    } else {
        String::new()
    };
    if !increment.is_empty() {
        let inc = increment.replace('.', "").parse::<usize>().ok()?;
        if ![
            1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
        ]
        .contains(&inc)
            || whole.contains('@')
            || set("maxSigDigits")
            || min_frac != max_frac
            || scientific && (min_int != 1 || max_int != 1)
        {
            return None;
        }
        opts.0.remove("minimumSignificantDigits");
        opts.0.remove("maximumSignificantDigits");
        opts.precision(Fraction, min_frac, max_frac);
        opts.raw("roundingIncrement", inc);
    }
    Some(opts)
}

struct Checks {
    vm: JsEngine,
    fun: Persistent,
}

impl Checks {
    fn new() -> Self {
        let mut vm = engine();
        let fun = function(&mut vm, FORMAT);
        Self { vm, fun }
    }

    fn format(
        &mut self,
        group: &mut Group,
        case: impl std::fmt::Display,
        locale: &str,
        opts: &Options,
        input: &str,
        want: &str,
    ) {
        let actual = call(&mut self.vm, &self.fun, &[locale, &opts.json(), input, ""]);
        group.compare(case, want, &actual);
    }

    fn decimal<'a>(
        &mut self,
        group: &mut Group,
        line: usize,
        get: impl Fn(&str) -> Option<&'a str>,
    ) {
        let present = |key: &str| get(key).unwrap_or("");
        let Some(options) = decimal_options(get("pattern").unwrap_or("0"), present) else {
            return;
        };
        let locale = get("locale")
            .filter(|s| !s.is_empty())
            .unwrap_or("en")
            .replace('_', "-");
        let input = match present("format") {
            "Inf" => "Infinity",
            "-Inf" => "-Infinity",
            s => s,
        };
        let multiplier = get("multiplier")
            .filter(|s| !s.is_empty())
            .unwrap_or("1")
            .parse::<i128>()
            .unwrap();
        // ICU4C ignores a zero multiplier and ICU4J rejects it.
        if multiplier == 0 {
            return;
        }
        let value = if multiplier == 1 {
            input.to_owned()
        } else {
            scale(input, multiplier, 1)
        };
        let plural = if present("plural").is_empty() {
            ""
        } else {
            "true"
        };
        let want = if plural.is_empty() {
            present("output")
        } else {
            present("plural")
        };
        let actual = call(
            &mut self.vm,
            &self.fun,
            &[&locale, &options.json(), &value, plural],
        );
        group.compare(line, want, &actual);
    }
}

pub(super) fn decimal(group: &mut Group) {
    let data = group.fixture(&format!("{ICU_C}dcfmtest.txt"));
    let mut checks = Checks::new();
    for (line, row) in lines(&data)
        .map(|(line, row)| (line, row.trim()))
        .filter(|(_, row)| !row.is_empty() && !row.starts_with('#') && !row.starts_with("parse "))
    {
        let fields = tokens(row);
        let ["format", pattern, mode, input, want, ..] = fields[..] else {
            panic!("line {line}: invalid decimal test")
        };
        checks.decimal(group, line, |key| match key {
            "locale" => Some("en-US"),
            "pattern" => Some(pattern),
            "roundingMode" => Some(mode),
            "format" => Some(input),
            "output" => Some(want),
            _ => None,
        });
    }
}

fn tokens(mut text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    loop {
        text = text.trim_start();
        if text.is_empty() {
            break;
        }
        if let Some(quoted) = text.strip_prefix('"') {
            let (word, rest) = quoted.split_once('"').unwrap();
            words.push(word);
            text = rest;
        } else {
            let i = text.find(char::is_whitespace).unwrap_or(text.len());
            words.push(&text[..i]);
            text = &text[i..];
        }
    }
    words
}

fn decode(mut s: &str) -> String {
    let mut result = String::new();
    while let Some((before, after)) = s.split_once("\\u") {
        result.push_str(before);
        let (hex, rest) = after.split_at(4);
        result.push(char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap());
        s = rest;
    }
    result.push_str(s);
    result
}

pub(super) fn specification(group: &mut Group) {
    let data = group.fixture(&format!("{ICU_C}numberformattestspecification.txt"));
    let mut defaults = BTreeMap::new();
    let mut headers = Vec::new();
    let mut next_header = false;
    let mut checks = Checks::new();
    for (line, row) in lines(&data) {
        if row.trim().is_empty() || row.starts_with("//") {
            continue;
        }
        if row.starts_with("test ") {
            defaults.clear();
            headers.clear();
        } else if let Some(setting) = row.strip_prefix("set ") {
            let (key, value) = setting.split_once(' ').unwrap();
            defaults.insert(key, decode(value));
        } else if row == "begin" {
            next_header = true;
        } else if next_header {
            headers = row.split('\t').collect();
            next_header = false;
        } else {
            let mut settings = defaults.clone();
            for key in &headers {
                settings.remove(key);
            }
            let fields = row.split('\t').collect::<Vec<_>>();
            assert!(
                !headers.is_empty() && fields.len() <= headers.len(),
                "line {line}"
            );
            settings.extend(headers.iter().copied().zip(fields.into_iter().map(decode)));
            let get = |key: &str| settings.get(key).map(String::as_str);
            if get("parse").is_some()
                || get("toPattern").is_some_and(|s| !s.is_empty())
                || get("toLocalizedPattern").is_some_and(|s| !s.is_empty())
                || get("output") == Some("fail")
            {
                continue;
            }
            assert!(
                get("format").is_some_and(|s| !s.is_empty()),
                "line {line}: invalid number specification"
            );
            checks.decimal(group, line, get);
        }
    }
}

fn format_cases(group: &mut Group, dir: &str) {
    let data = group.fixture(&format!("{dir}NumberFormatTestCases.txt"));
    let mut checks = Checks::new();
    let mut locale = "en-US".to_owned();
    let (mut pattern, mut currency_locale) = (String::new(), String::new());
    for (line, row) in lines(&data)
        .map(|(line, row)| (line, row.trim()))
        .filter(|(_, row)| !row.is_empty() && !row.starts_with('#'))
    {
        let words = tokens(row).into_iter().map(decode).collect::<Vec<_>>();
        match words[0].as_str() {
            "ref=" => assert_eq!(words[1], "#.#"),
            "loc=" => locale = words[1].replace('_', "-"),
            "strict=" | "pat:" | "p:" => (),
            "fp:" | "rt:" | "f:" => {
                if words[1] != "-" {
                    pattern.clone_from(&words[1]);
                }
                checks.decimal(group, line, |key| match key {
                    "locale" => Some(&locale),
                    "pattern" => Some(&pattern),
                    "format" => Some(&words[2]),
                    "output" => Some(&words[3]),
                    _ => None,
                });
            }
            "fpc:" => {
                if words[1] != "-" {
                    currency_locale = words[1].replace('_', "-");
                }
                let (input, currency) = words[2].split_once('/').unwrap();
                let mut opts = Options::default();
                opts.text("style", "currency");
                opts.text("currency", currency);
                opts.text("roundingMode", "halfEven");
                let actual = call(
                    &mut checks.vm,
                    &checks.fun,
                    &[&currency_locale, &opts.json(), input, ""],
                );
                group.compare(line, &words[3], &actual);
            }
            directive => panic!("line {line}: unknown number directive {directive}"),
        }
    }
}

pub(super) fn c_cases(group: &mut Group) {
    format_cases(group, ICU_C);
}
pub(super) fn java_cases(group: &mut Group) {
    format_cases(group, ICU_J);
}

fn increment(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/unumberformattertst.c");
    let src = Source::new(&data);
    let block = src.from("void Test21674_State(void) {");
    let settings = literals(from(block, "unumf_openForSkeletonAndLocale(")[0].text);
    let (opts, divisor) = skeleton_options(&settings[0]).unwrap();
    assert_eq!(divisor, 1);
    let mut vm = engine();
    let format = function(
        &mut vm,
        &format!(
            "new Intl.NumberFormat({:?}, {}).format",
            settings[1],
            opts.json()
        ),
    );
    for row in table(block, "TestCase cases[] =") {
        let c = columns(row.text, 2);
        group.compare(row.line, literal(c[1]), call(&mut vm, &format, &[c[0]]));
    }
}

fn precision(group: &mut Group) {
    let data = group.fixture(&format!("{JAVA}number/NumberFormatterApiTest.java"));
    let src = Source::new(&data);
    let mut checks = Checks::new();
    for name in [
        "Hide If Whole A",
        "Hide If Whole B",
        "Hide If Whole with Rounding Mode A (ICU-21881)",
        "Hide If Whole with Rounding Mode B (ICU-21881)",
        "FracSig with Trailing Zero Display",
    ] {
        let block = src.from(&format!("\"{name}\""));
        let (opts, divisor) = skeleton_options(&literal(block[1].text)).unwrap();
        assert_eq!(divisor, 1);
        let args = from(block, "ULocale.ENGLISH,");
        checks.format(
            group,
            args[2].line,
            "en",
            &opts,
            args[1].text.trim_end_matches(','),
            &literal(args[2].text),
        );
    }
    let block = src.from("\"Currency Standard with Trailing Zero Display\"");
    let (opts, divisor) = skeleton_options(&literal(block[1].text)).unwrap();
    assert_eq!(divisor, 1);
    let results = from(block, "ULocale.ENGLISH,");
    let inputs = from(
        src.from("static void assertFormatDescending("),
        "new double[] {",
    )[0]
    .text;
    let values = inputs
        .strip_prefix("new double[] {")
        .unwrap()
        .strip_suffix("};")
        .unwrap();
    for (i, input) in values.split(',').map(str::trim).enumerate() {
        let result = results[i + 1];
        checks.format(
            group,
            result.line,
            "en",
            &opts,
            input,
            &literal(result.text),
        );
    }
    let block = src.from("void testCurrencyPrecisionCacheMutation()");
    let currency = literal(from(block, "Currency.getInstance(")[0].text);
    for name in ["actual1", "actual2", "actual3"] {
        let call = from(block, &format!("String {name} ="));
        let input = from(call, ".format(");
        let mut skeleton = format!("currency/{currency} precision-currency-standard");
        if call[..input[0].line - call[0].line]
            .iter()
            .any(|row| row.text.contains("TrailingZeroDisplay.HIDE_IF_WHOLE"))
        {
            skeleton.push_str("/w");
        }
        let (opts, divisor) = skeleton_options(&skeleton).unwrap();
        assert_eq!(divisor, 1);
        let value = input[0]
            .text
            .strip_prefix(".format(")
            .unwrap()
            .strip_suffix(')')
            .unwrap();
        let result = from(input, "assertEquals(")[0];
        checks.format(
            group,
            result.line,
            "en-US",
            &opts,
            value,
            &literals(result.text)[1],
        );
    }
    let block = src.from("void roundingPriorityCoverageTest()");
    for row in table(block, "new String[][] {") {
        let c = columns(row.text, 5);
        let value = literal(c[0]);
        for (i, min_frac, min_sig, priority) in [
            (1, 0, 1, "morePrecision"),
            (2, 0, 1, "lessPrecision"),
            (3, 1, 3, "morePrecision"),
            (4, 1, 3, "lessPrecision"),
        ] {
            let mut opts = Options::default();
            opts.precision(Fraction, min_frac, 1);
            opts.precision(Significant, min_sig, 3);
            opts.text("roundingPriority", priority);
            opts.text("roundingMode", "halfEven");
            opts.raw("useGrouping", false);
            checks.format(
                group,
                format!("{}:{i}", row.line),
                "en",
                &opts,
                &value,
                &literal(c[i]),
            );
        }
    }
}

fn currency_fraction_digits(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/currtest.c");
    let src = Source::new(&data);
    let block = src.from("static void TestFractionDigitOverride(void) {");
    let locale = literal(from(block, "unum_open(")[0].text).replace('_', "-");
    let mut opts = Options::default();
    opts.text("style", "currency");
    opts.text("currency", "HUF");
    let mut input = "";
    let mut checks = Checks::new();
    for row in block
        .iter()
        .take_while(|row| !row.text.starts_with("unum_close("))
    {
        if let Some(digits) = row
            .text
            .strip_prefix("unum_setAttribute(fmt, UNUM_FRACTION_DIGITS, ")
        {
            let digits = digits.strip_suffix(");").unwrap().parse().unwrap();
            opts.precision(Fraction, digits, digits);
        } else if row.text.starts_with("unum_formatDouble(") {
            input = row.text.split(',').nth(1).unwrap().trim();
        } else if let Some(args) = row.text.strip_prefix("u_unescape(") {
            let name = args.split(',').next().unwrap();
            let expected = from(block, &format!("const char {name}[] ="))[0];
            checks.format(
                group,
                row.line,
                &locale,
                &opts,
                input,
                &literal(expected.text),
            );
        }
    }
}

fn compact_serbian(group: &mut Group) {
    let data = group.fixture(&format!("{JAVA}format/CompactDecimalFormatTest.java"));
    let src = Source::new(&data);
    let mut opts = Options::default();
    opts.text("notation", "compact");
    opts.text("compactDisplay", "long");
    opts.raw("maximumSignificantDigits", 2);
    let mut checks = Checks::new();
    for row in src.table("Object[][] SerbianTestDataLongNegative =") {
        let c = columns(row.text, 2);
        let input = c[0].strip_suffix('f').map_or_else(
            || c[0].to_owned(),
            |value| f64::from(value.parse::<f32>().unwrap()).to_string(),
        );
        checks.format(group, row.line, "sr", &opts, &input, &literal(c[1]));
    }
}
