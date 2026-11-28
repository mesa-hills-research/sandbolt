#![cfg(feature = "intl")]
#![deny(unsafe_code)]

mod calendar;
mod calendar_arithmetic;
mod casing;
mod collation;
mod display_names;
mod formatting;
mod locale;
mod locale_values;
mod normalization;
mod runner;
mod segment;
mod source;
mod transitions;

#[test]
#[ignore = "needs the pinned ICU checkouts from fetch-icu.sh"]
fn icu_conformance() {
    let mut suite = runner::Suite::default();
    calendar::register(&mut suite);
    calendar_arithmetic::register(&mut suite);
    casing::register(&mut suite);
    collation::register(&mut suite);
    display_names::register(&mut suite);
    formatting::register(&mut suite);
    locale::register(&mut suite);
    locale_values::register(&mut suite);
    normalization::register(&mut suite);
    segment::register(&mut suite);
    transitions::register(&mut suite);
    suite.check();
}
