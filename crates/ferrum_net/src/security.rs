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

#[derive(Debug, Clone, Default)]
pub struct CspPolicy {
    pub raw: String,
    pub directives: HashMap<String, Vec<String>>,
}

impl CspPolicy {
    pub fn parse(header_val: &str) -> Self {
        let mut directives: HashMap<String, Vec<String>> = HashMap::new();
        for part in header_val.split(';') {
            let tokens: Vec<&str> = part.split_whitespace().collect();
            if tokens.is_empty() {
                continue;
            }
            let name = tokens[0].to_ascii_lowercase();
            let sources: Vec<String> = tokens[1..]
                .iter()
                .map(|s| {
                    // Preserve exact base64 case for `'nonce-...'` and `'sha256-...'` / `'sha384-...'` / `'sha512-...'`
                    let low = s.to_ascii_lowercase();
                    if low.starts_with("'nonce-")
                        || low.starts_with("'sha256-")
                        || low.starts_with("'sha384-")
                        || low.starts_with("'sha512-")
                    {
                        (*s).to_owned()
                    } else {
                        low
                    }
                })
                .collect();
            directives.entry(name).or_insert(sources);
        }
        Self {
            raw: header_val.to_owned(),
            directives,
        }
    }

    fn effective_sources(&self, directive: &str) -> Option<&[String]> {
        let primary = match directive {
            "script-src" => self
                .directives
                .get("script-src-elem")
                .or_else(|| self.directives.get("script-src")),
            "style-src" => self
                .directives
                .get("style-src-elem")
                .or_else(|| self.directives.get("style-src")),
            other => self.directives.get(other),
        };
        primary
            .or_else(|| self.directives.get("default-src"))
            .map(Vec::as_slice)
    }

    fn matches_nonce(srcs: &[String], nonce: Option<&str>) -> bool {
        let Some(n) = nonce.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        srcs.iter().any(|s| {
            if let Some(inner) = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
                if inner.len() > 6 && inner[..6].eq_ignore_ascii_case("nonce-") {
                    return &inner[6..] == n;
                }
            }
            false
        })
    }

    pub fn allows_inline_script(&self) -> bool {
        self.allows_inline_script_with_nonce(None)
    }

    pub fn allows_inline_script_with_nonce(&self, nonce: Option<&str>) -> bool {
        let Some(srcs) = self.effective_sources("script-src") else {
            return true;
        };
        if srcs.iter().any(|s| s == "'none'") {
            return false;
        }
        if Self::matches_nonce(srcs, nonce) {
            return true;
        }
        srcs.iter().any(|s| s == "'unsafe-inline'")
    }

    pub fn allows_script_url_with_nonce(
        &self,
        page_url: &Url,
        target: &Url,
        nonce: Option<&str>,
    ) -> bool {
        let Some(srcs) = self.effective_sources("script-src") else {
            return true;
        };
        if srcs.iter().any(|s| s == "'none'") {
            return false;
        }
        if Self::matches_nonce(srcs, nonce) {
            return true;
        }
        self.allows_url("script-src", page_url, target)
    }

    pub fn allows_eval(&self) -> bool {
        let Some(srcs) = self.effective_sources("script-src") else {
            return true;
        };
        if srcs.iter().any(|s| s == "'none'") {
            return false;
        }
        srcs.iter().any(|s| s == "'unsafe-eval'")
    }

    pub fn allows_url(&self, directive: &str, page_url: &Url, target: &Url) -> bool {
        let Some(srcs) = self.effective_sources(directive) else {
            return true;
        };
        if srcs.iter().any(|s| s == "'none'") {
            return false;
        }
        for expr in srcs {
            if expr == "*" && matches!(target.scheme.as_str(), "http" | "https") {
                return true;
            }
            if expr == "'self'" && page_url.same_origin(target) {
                return true;
            }
            if let Some(scheme_only) = expr.strip_suffix(':') {
                if target.scheme == scheme_only {
                    return true;
                }
            }
            if let Some(wild_host) = expr.strip_prefix("*.") {
                let wild_host = wild_host.split('/').next().unwrap_or(wild_host);
                let wild_host = wild_host.split(':').next().unwrap_or(wild_host);
                if target.host == wild_host || target.host.ends_with(&format!(".{wild_host}")) {
                    return true;
                }
            } else if let Some((scheme_part, rest)) = expr.split_once("://") {
                if target.scheme == scheme_part {
                    let host_port = rest.split('/').next().unwrap_or("");
                    let host_expr = host_port.split(':').next().unwrap_or("");
                    if let Some(wild_host) = host_expr.strip_prefix("*.") {
                        if target.host == wild_host
                            || target.host.ends_with(&format!(".{wild_host}"))
                        {
                            return true;
                        }
                    } else if target.host == host_expr {
                        return true;
                    }
                }
            } else if !expr.starts_with('\'') {
                let host_port = expr.split('/').next().unwrap_or("");
                let host_expr = host_port.split(':').next().unwrap_or("");
                if target.host == host_expr {
                    return true;
                }
            }
        }
        false
    }
}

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
    !val.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

/// Extracts and path-sanitizes an attachment filename from `Content-Disposition: attachment; filename="..."`.
pub fn extract_attachment_filename(content_disposition: &str, fallback_url: &Url) -> Option<String> {
    let low = content_disposition.to_ascii_lowercase();
    if !low.starts_with("attachment") {
        return None;
    }
    let mut raw_name = None;
    for part in content_disposition.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("filename")
        {
            raw_name = Some(v.trim().trim_matches('"').trim_matches('\'').to_owned());
            break;
        }
    }
    let base = raw_name.unwrap_or_else(|| {
        fallback_url
            .path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("download.bin")
            .to_owned()
    });
    Some(sanitize_filename(&base))
}

/// Neutralizes path traversal (`../`, `\\`, drive prefixes, Windows reserved chars/names).
pub fn sanitize_filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or("download.bin");
    let mut clean: String = leaf
        .chars()
        .filter(|&c| {
            c >= ' ' && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();
    clean = clean.trim_matches('.').trim().to_owned();
    if clean.is_empty() {
        clean = String::from("download.bin");
    }
    let stem = clean.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "LPT1" | "LPT2"
    ) {
        clean = format!("_{clean}");
    }
    clean
}
