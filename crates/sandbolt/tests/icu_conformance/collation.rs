// The fixture selection comes from Ekuma's ICU adapters (0BSD).
use std::cmp::Ordering;

use sandbolt::{JsEngine, Persistent};

use super::runner::{Group, Release, Suite, engine, function, rows};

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

    fn ordered(&mut self, group: &mut Group, case: usize, a: &[u16], b: &[u16]) {
        let order = self.order(a, b);
        let reverse = self.order(b, a);
        if reverse != order.reverse() {
            group.compare(
                case,
                "antisymmetric comparison",
                "same sign in both directions",
            );
        } else {
            group.compare(
                case,
                "<=",
                if order == Ordering::Greater {
                    ">"
                } else {
                    "<="
                },
            );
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
            collator.ordered(group, line, &previous, &current);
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
            collator.ordered(group, line, &previous, &current);
        }
        previous = current;
    }
}
