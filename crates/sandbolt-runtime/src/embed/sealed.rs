//! What the facade's sealed traits share.

/// Proof that a call comes from this crate, the only place that can make
/// one. A sealed trait's methods take it, so a host can name the trait in
/// bounds but can't call them.
#[derive(Clone, Copy)]
pub struct Token(pub(in crate::embed) ());
