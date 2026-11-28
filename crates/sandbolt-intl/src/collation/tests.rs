use std::convert::Infallible;

use super::*;

impl<T> Workspace<T> for Vec<T> {
    type Error = Infallible;

    fn push(&mut self, item: T) -> Result<(), Self::Error> {
        Vec::push(self, item);
        Ok(())
    }

    fn clear(&mut self) {
        Vec::clear(self);
    }

    fn slice(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

fn opts(locale: &str, search: bool) -> Collation {
    let locale = Locale::parse(locale).unwrap();
    let found = CollationLocale::lookup(&locale).unwrap();
    let tailoring = locale.keyword("co").map_or_else(
        || found.default_collation(search),
        |name| found.collation(name).unwrap().1,
    );
    Collation {
        tailoring,
        sensitivity: Sensitivity::Variant,
        case_first: CaseFirst::Off,
        ignore_punctuation: false,
        numeric: false,
    }
}

fn input(units: impl Iterator<Item = u16>) -> Vec<Point> {
    let mut points = vec![];
    prepare(units, &mut points, &mut vec![], || Ok(())).unwrap();
    points
}

fn compare(collation: Collation, a: &str, b: &str) -> Ordering {
    collation
        .compare(
            &input(a.encode_utf16()),
            &input(b.encode_utf16()),
            &mut [vec![], vec![]],
            || Ok(()),
        )
        .unwrap()
}

#[test]
fn locale_tailorings() {
    for (lang, a, b) in [
        ("sv", "z", "å"),
        ("sv", "ä", "ö"),
        ("de", "ä", "ae"),
        ("de-u-co-phonebk", "ae", "ä"),
        ("cs", "h", "ch"),
        ("cs", "ch", "i"),
        ("es-u-co-trad", "cz", "ch"),
        ("tr", "ı", "i"),
        ("zh", "阿", "中"),
        ("zh-TW", "丨", "丁"),
        ("zh-u-co-unihan", "丁", "丨"),
        ("fr-CA", "côte", "coté"),
        ("ru", "я", "a"),
        ("ja", "あ", "中"),
        ("bn", "ক", "a"),
    ] {
        assert_eq!(
            compare(opts(lang, false), a, b),
            Ordering::Less,
            "{lang}: {a} < {b}"
        );
    }
    assert_eq!(compare(opts("de", true), "AE", "Ä"), Ordering::Less);
    assert_eq!(compare(opts("ja", false), "あ", "ア"), Ordering::Equal);
    let sv_base = Collation {
        sensitivity: Sensitivity::Base,
        ..opts("sv", false)
    };
    assert_eq!(compare(sv_base, "a\u{323}\u{30a}", "å"), Ordering::Equal);
}

#[test]
fn canonical_case_punctuation_and_numeric_weights() {
    let root = opts("en", false);
    for (a, b) in [
        ("é", "e\u{301}"),
        ("똠", "똠"),
        ("a\u{301}\u{323}", "a\u{323}\u{301}"),
    ] {
        assert_eq!(compare(root, a, b), Ordering::Equal);
    }
    let ascending = ["", "a", "A", "á", "b", "é"];
    for pair in ascending.windows(2) {
        assert_eq!(compare(root, pair[0], pair[1]), Ordering::Less);
    }
    let upper = Collation {
        case_first: CaseFirst::Upper,
        ..root
    };
    assert_eq!(compare(upper, "A", "a"), Ordering::Less);
    let numeric = Collation {
        numeric: true,
        ..root
    };
    assert_eq!(compare(numeric, "n9", "n10"), Ordering::Less);
    assert_eq!(compare(numeric, "n000٠٠١٢٣", "n123"), Ordering::Equal);
    assert_eq!(
        compare(numeric, &"9".repeat(1000), &"1".repeat(1001)),
        Ordering::Less
    );
    let ignore = Collation {
        ignore_punctuation: true,
        ..root
    };
    assert_eq!(compare(ignore, "a-b", "ab"), Ordering::Equal);
    assert_eq!(compare(ignore, "a💛b", "ab"), Ordering::Less);
}

#[test]
#[ignore = "set CLDR_UCA_TESTS to the extracted common/uca directory"]
fn cldr_root_order() {
    use std::io::BufRead;
    use std::path::PathBuf;

    let dir = PathBuf::from(std::env::var_os("CLDR_UCA_TESTS").expect("CLDR_UCA_TESTS"));
    for (mode, ignore_punctuation) in [("NON_IGNORABLE", false), ("SHIFTED", true)] {
        let path = dir.join(format!("CollationTest_CLDR_{mode}_SHORT.txt"));
        let file = std::io::BufReader::new(std::fs::File::open(path).unwrap());
        let mut previous = vec![];
        let mut previous_label = String::new();
        let mut failures = 0;
        let mut tested = 0;
        let collation = Collation {
            ignore_punctuation,
            ..opts("en", false)
        };
        let mut buffers = [vec![], vec![]];
        for (n, line) in file.lines().enumerate() {
            let line = line.unwrap();
            let text = line.split('#').next().unwrap().trim();
            if text.is_empty() {
                continue;
            }
            let raw = text.split_whitespace().flat_map(|s| {
                let cp = u32::from_str_radix(s, 16).unwrap();
                let mut buf = [0; 2];
                let len =
                    char::from_u32(cp).map_or_else(|| 0, |ch| ch.encode_utf16(&mut buf).len());
                if len == 0 {
                    buf[0] = cp as u16;
                }
                buf.into_iter().take(len.max(1))
            });
            let current = input(raw);
            if !previous.is_empty() {
                tested += 1;
                if collation
                    .compare_inner(&previous, &current, &mut buffers, || Ok(()), true)
                    .unwrap()
                    == Ordering::Greater
                {
                    failures += 1;
                    if failures <= 12 {
                        eprintln!("{mode} {}: {previous_label} > {text}", n + 1);
                    }
                }
            }
            previous = current;
            previous_label = text.to_string();
        }
        eprintln!("{mode}: {failures} inversions in {tested} comparisons");
        assert_eq!(failures, 0, "{mode}");
    }
}
