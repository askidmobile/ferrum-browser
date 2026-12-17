//! Static per-language UI string tables.
//!
//! Each locale lives in its own module defining `pub(super) const STRINGS: Strings`
//! with an explicit struct literal so the compiler enforces 100% key coverage.

pub(super) mod en;
pub(super) mod ru;
