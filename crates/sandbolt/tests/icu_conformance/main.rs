#![cfg(feature = "intl")]
#![deny(unsafe_code)]

mod calendar;
mod collation;
mod locale;
mod normalization;
mod runner;
mod segment;

#[test]
#[ignore = "needs the pinned ICU checkouts from fetch-icu.sh"]
fn icu_conformance() {
    let mut suite = runner::Suite::default();
    calendar::register(&mut suite);
    collation::register(&mut suite);
    locale::register(&mut suite);
    normalization::register(&mut suite);
    segment::register(&mut suite);
    suite.check();
}
