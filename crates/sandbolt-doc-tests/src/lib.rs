//! Runs the Rust examples from the README and `docs/` as doc tests. These
//! files are outside the published crates, so their tests live in this
//! unpublished crate.
//!
//! Run `cargo test -p sandbolt-doc-tests --doc`.

#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;

#[cfg(doctest)]
#[doc = include_str!("../../../docs/embedding.md")]
struct Embedding;
