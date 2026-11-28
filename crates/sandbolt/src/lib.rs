//! Sandbolt is a pure-Rust port of QuickJS-ng v0.17.0, a small embeddable
//! JavaScript engine.
//!
//! Every crate builds under `#![deny(unsafe_code)]` with no external
//! dependencies. Use [`api::JsEngine`] with [`EngineLimits`] to cap heap and
//! stack usage, [`api::JsEngine::set_interrupt_handler`] for an uncatchable
//! stop, and [`api::JsEngine::install_host_bridge`] or
//! [`api::JsEngine::set_print_callback`] to expose host functions.
//!
//! ```
//! use sandbolt::api::{EvalOptions, JsEngine};
//! use sandbolt::{EngineError, EngineLimits};
//!
//! fn main() -> Result<(), EngineError> {
//!     let mut engine = JsEngine::new(EngineLimits {
//!         heap_bytes: 4 * 1024 * 1024,
//!         stack_bytes: 256 * 1024,
//!     })?;
//!
//!     let sum = engine.eval_to_string(
//!         "[1, 2, 3].reduce((a, b) => a + b, 0)",
//!         EvalOptions::default(),
//!     )?;
//!     assert_eq!(sum, "6");
//!
//!     let err = engine.eval_to_string(
//!         "throw new TypeError('bad input')",
//!         EvalOptions::default(),
//!     );
//!     assert!(matches!(
//!         err,
//!         Err(EngineError::Thrown { ref message, .. }) if message == "TypeError: bad input"
//!     ));
//!
//!     Ok(())
//! }
//! ```
//!
//! # Intl features
//!
//! `intl` is on by default and includes every service below. Each service also
//! includes `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.ListFormat` and
//! `Intl.supportedValuesOf`. Use `JsEngine::set_locale` to set the default locale.
//!
//! | Feature | Service | Stripped size (MiB) |
//! |---|---|---:|
//! | None | ISO-only Temporal and locale methods without Intl | 4.44 |
//! | `intl-number` | NumberFormat, PluralRules, RelativeTimeFormat, DurationFormat, and Number and BigInt locale methods | 8.30 |
//! | `intl-datetime` | DateTimeFormat and locale methods on Date and Temporal date and time types | 8.08 |
//! | `intl-collator` | Collator and locale-aware `localeCompare` | 7.11 |
//! | `intl-displaynames` | DisplayNames | 7.96 |
//! | `intl-segmenter` | Segmenter and locale-aware case conversion | 5.45 |
//! | `intl-calendars` | Non-ISO calendars in Temporal | 5.41 |
//! | `intl` | All six services | 15.38 |
//!
//! Sizes are for the release `sandbolt-runtime` `bench` example on Linux x86-64
//! with Rust 1.97.1 and `CARGO_PROFILE_RELEASE_STRIP=symbols`. Each `intl-*` row
//! shows that feature on its own. Sizes aren't additive because services share data.
//!
//! For a small sandbox engine, use `cargo add sandbolt --no-default-features`.
//! Add `--features intl-collator`, for example, to enable just collation and the
//! shared services. Omitted constructors are absent, and locale methods use
//! their non-Intl behavior when their service isn't built. DateTimeFormat uses
//! digits and calendars even without `intl-number` or `intl-calendars`.

pub use sandbolt_runtime::*;
