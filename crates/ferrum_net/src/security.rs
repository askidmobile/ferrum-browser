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

/// Validates an HTTP header value (strictly rejects `\r`, `\n`, `\0` — blocks HTTP Response/Request Splitting).
pub fn is_valid_header_value(val: &str) -> bool {
    val.bytes().all(|b| b == b'\t' || b >= 32 && b != 127)
}

mod attachment;
pub use attachment::{extract_attachment_filename, sanitize_filename};
