//! Static per-language UI string tables.
//!
//! Each locale lives in its own module defining `pub(in crate::i18n) const STRINGS: Strings`
//! with an explicit struct literal so the compiler enforces 100% key coverage.

pub(super) mod ar;
pub(super) mod az;
pub(super) mod be;
pub(super) mod bg;
pub(super) mod cs;
pub(super) mod da;
pub(super) mod de;
pub(super) mod el;
pub(super) mod en;
pub(super) mod es;
pub(super) mod fi;
pub(super) mod fr;
pub(super) mod id;
pub(super) mod it;
pub(super) mod ja;
pub(super) mod ka;
pub(super) mod kk;
pub(super) mod ko;
pub(super) mod ky;
pub(super) mod nb;
pub(super) mod nl;
pub(super) mod pl;
pub(super) mod pt;
pub(super) mod ro;
pub(super) mod ro_md;
pub(super) mod ru;
pub(super) mod sv;
pub(super) mod tg;
pub(super) mod th;
pub(super) mod tr;
pub(super) mod tt;
pub(super) mod uk;
pub(super) mod uz;
pub(super) mod vi;
pub(super) mod zh_cn;
pub(super) mod zh_tw;
