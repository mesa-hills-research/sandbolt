#![cfg(feature = "intl")]
#![deny(unsafe_code)]

mod normalization;
mod runner;

#[test]
#[ignore = "needs the pinned ICU checkouts from fetch-icu.sh"]
fn icu_conformance() {
    let mut suite = runner::Suite::default();
    normalization::register(&mut suite);
    suite.check();
}
