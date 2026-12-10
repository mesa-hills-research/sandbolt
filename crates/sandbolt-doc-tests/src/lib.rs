//! The Rust examples in the README and in `docs/` run as this crate's doc
//! tests, with `cargo test -p sandbolt-doc-tests --doc`. The files sit
//! outside the published crates, so the tests live in this unpublished one.

#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;

#[cfg(doctest)]
#[doc = include_str!("../../../docs/embedding.md")]
struct Embedding;
