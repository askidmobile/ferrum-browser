//! Web Security Policies:
//! - HSTS (`Strict-Transport-Security`) automatic HTTPS upgrade store
//! - Content-Security-Policy (`CSP`) directive parser & runtime enforcer
//! - HTTP Header CRLF Injection sanitizer
//! - Safe Download `Content-Disposition` filename sanitizer (path-traversal proof)

use crate::cookie::now_epoch_secs;
use crate::url::Url;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

// ============================================================================
// 1. HSTS (`Strict-Transport-Security`) Store
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct HstsRecord {
    expires_epoch: u64,
    include_subdomains: bool,
}

#[derive(Clone, Default)]
pub struct HstsStore {
    entries: Arc<Mutex<HashMap<String, HstsRecord>>>,
    persist_path: Arc<Mutex<Option<PathBuf>>>,
}

impl HstsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_persistent(path: PathBuf) -> Self {
        let store = Self::new();
        if let Ok(mut p) = store.persist_path.lock() {
            *p = Some(path.clone());
        }
        if let Ok(text) = fs::read_to_string(&path) {
            let now = now_epoch_secs();
            if let Ok(mut map) = store.entries.lock() {
                for line in text.lines() {
                    let cols: Vec<&str> = line.split('\t').collect();
                    if cols.len() >= 3
                        && let Ok(exp) = cols[1].parse::<u64>()
                        && exp > now
                    {
                        map.insert(
                            cols[0].to_owned(),
                            HstsRecord {
                                expires_epoch: exp,
                                include_subdomains: cols[2] == "1",
                            },
                        );
                    }
                }
            }
        }
        store
    }

    pub fn record_header(&self, url: &Url, hdr: &str) {
        if !url.is_https() || url.host.is_empty() || url.host.parse::<std::net::IpAddr>().is_ok() {
            return;
        }
        let mut max_age: Option<u64> = None;
        let mut include_sub = false;
        for part in hdr.split(';') {
            let p = part.trim().to_ascii_lowercase();
            if p == "includesubdomains" {
                include_sub = true;
            } else if let Some(v) = p.strip_prefix("max-age=")
                && let Ok(secs) = v.trim_matches('"').parse::<u64>()
            {
                max_age = Some(secs);
            }
        }
        let Some(secs) = max_age else {
            return;
        };
        let host = url.host.to_ascii_lowercase();
        if let Ok(mut map) = self.entries.lock() {
            if secs == 0 {
                map.remove(&host);
            } else {
                let exp = now_epoch_secs().saturating_add(secs.min(86400 * 365 * 2));
                map.insert(
                    host,
                    HstsRecord {
                        expires_epoch: exp,
                        include_subdomains: include_sub,
                    },
                );
            }
        }
        self.save();
    }

    pub fn should_upgrade_to_https(&self, host: &str) -> bool {
        let Ok(map) = self.entries.lock() else {
            return false;
        };
        let now = now_epoch_secs();
        let h = host.to_ascii_lowercase();
        if let Some(rec) = map.get(&h)
            && rec.expires_epoch > now
        {
            return true;
        }
        // Check ancestor domains with `includeSubDomains`
        let mut slice = h.as_str();
        while let Some(dot) = slice.find('.') {
            slice = &slice[dot + 1..];
            if let Some(rec) = map.get(slice)
                && rec.include_subdomains
                && rec.expires_epoch > now
            {
                return true;
            }
        }
        false
    }

    fn save(&self) {
        let path_opt = self.persist_path.lock().ok().and_then(|p| p.clone());
        let Some(path) = path_opt else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let now = now_epoch_secs();
        let Ok(map) = self.entries.lock() else {
            return;
        };
        let mut out = String::new();
        for (h, r) in map.iter() {
            if r.expires_epoch > now {
                out.push_str(&format!(
                    "{h}\t{}\t{}\n",
                    r.expires_epoch,
                    u8::from(r.include_subdomains)
                ));
            }
        }
        let _ = fs::write(path, out);
    }
}

// ============================================================================
// 2. Content-Security-Policy (CSP) Parser & Enforcer
// ============================================================================

mod csp;
pub use csp::CspPolicy;

// ============================================================================
// 3. CRLF Header & Download Filename Sanitizers
// ============================================================================

/// Validates an HTTP header name against RFC 7230 token characters (blocks CRLF injection).
pub fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^'
                        | b'_' | b'`' | b'|' | b'~'
                )
        })
}

/// Validates an HTTP header value per WHATWG Fetch §2.2.2 / RFC 9113 §8.2.1:
/// strictly rejects `0x00` (NUL), `0x0A` (LF), and `0x0D` (CR) to block HTTP
/// request/response splitting and header smuggling, while allowing other bytes
/// (`0x01..=0x08`, `0x09`, `0x0B`, `0x0C`, `0x0E..=0x1F`, `0x20..=0x7E`, `0x7F`,
/// and `obs-text` `0x80..=0xFF`).
pub fn is_valid_header_value(val: &str) -> bool {
    !val.bytes().any(|b| matches!(b, 0x00 | b'\r' | b'\n'))
}

/// Validates an HTTP status reason-phrase per RFC 9110 §15.1 / WHATWG Fetch §5.4:
/// permits only `HTAB` (`0x09`), `SP` (`0x20`), `VCHAR` (`0x21..=0x7E`), and
/// `obs-text` (`0x80..=0xFF`), strictly rejecting all other C0 controls and `0x7F` (DEL).
pub fn is_valid_reason_phrase(val: &str) -> bool {
    val.bytes().all(|b| b == b'\t' || (b >= 32 && b != 127))
}

mod attachment;
pub use attachment::{extract_attachment_filename, sanitize_filename};

#[cfg(test)]
mod tests {
    use super::{is_valid_header_name, is_valid_header_value, is_valid_reason_phrase};

    #[test]
    fn header_name_validation_enforces_rfc9110_tokens() {
        for valid in [
            "X-Test",
            "Content-Type",
            "!#$%&'*+-.^_`|~",
            "val0",
            "HEYA",
        ] {
            assert!(is_valid_header_name(valid), "expected valid name: {valid:?}");
        }
        for invalid in [
            "",
            "Bad Name",
            "Bad:Name",
            "Bad\tName",
            "Bad\rName",
            "Bad\nName",
            "Bad\r\nX-Injected",
            "Bad\0Name",
            "Bad\x01Name",
            "Bad\x0bName",
            "Bad\x0cName",
            "Bad\x7fName",
            "Bad\u{80}Name",
        ] {
            assert!(
                !is_valid_header_name(invalid),
                "expected invalid name: {invalid:?}"
            );
        }
        for b in 0u8..=0x1f {
            let s = format!("x{}y", char::from(b));
            assert!(!is_valid_header_name(&s), "control byte 0x{b:02x} in name");
        }
        assert!(!is_valid_header_name("x\x7fy"));
    }

    #[test]
    fn header_value_validation_blocks_nul_cr_lf_and_allows_fetch_bytes() {
        for bad in [
            "\0",
            "\r",
            "\n",
            "safe\r\nX-Injected: pwned",
            "safe\nX-Injected: pwned",
            "safe\rX-Injected: pwned",
            "safe\0tail",
            "\0leading",
            "trailing\0",
            "\rleading",
            "trailing\r",
            "\nleading",
            "trailing\n",
        ] {
            assert!(
                !is_valid_header_value(bad),
                "SECURITY: must reject {bad:?}"
            );
        }

        for b in 0u8..=0xff {
            let ch = char::from(b);
            let expected = !matches!(b, 0x00 | 0x0a | 0x0d);
            for sample in [
                ch.to_string(),
                format!("x{ch}"),
                format!("{ch}x"),
                format!("x{ch}x"),
            ] {
                assert_eq!(
                    is_valid_header_value(&sample),
                    expected,
                    "byte 0x{b:02x} in {sample:?}"
                );
            }
        }
    }

    #[test]
    fn reason_phrase_validation_enforces_rfc9110() {
        for b in 0u8..=0xff {
            let ch = char::from(b);
            let expected = b == b'\t' || (b >= 32 && b != 127);
            for sample in [ch.to_string(), format!("OK{ch}x")] {
                assert_eq!(
                    is_valid_reason_phrase(&sample),
                    expected,
                    "reason-phrase byte 0x{b:02x} in {sample:?}"
                );
            }
        }
        assert!(is_valid_reason_phrase(""));
        assert!(is_valid_reason_phrase("OK\twith space \u{80}\u{ff}"));
        for bad in ["\0", "\x01", "\x0b", "\x0c", "\x1f", "\x7f", "OK\r\nEvil"] {
            assert!(!is_valid_reason_phrase(bad), "must reject reason {bad:?}");
        }
    }
}
