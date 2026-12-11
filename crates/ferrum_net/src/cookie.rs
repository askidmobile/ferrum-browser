//! Production RFC 6265 & 6265bis Cookie Jar with full modern browser security semantics:
//! - Strict `HttpOnly` isolation between HTTP transport and JavaScript `document.cookie`
//! - Cross-domain injection prevention & Public Suffix (eTLD) supercookie rejection
//! - `HostOnly`, `Secure`, `__Secure-` & `__Host-` cookie prefix validation
//! - `SameSite=Strict | Lax | None` CSRF protection (`Lax` default)
//! - `Max-Age` & RFC 7231 `Expires` parsing, expiration pruning, per-domain & global caps
//! - Persistent disk storage strictly inside `./browser_data/cookies.tsv`

use crate::url::{is_public_suffix, Url};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_COOKIE_BYTES: usize = 4096;
const MAX_COOKIES_PER_DOMAIN: usize = 150;
const MAX_TOTAL_COOKIES: usize = 3000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

impl SameSite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }

    pub fn from_str_ci(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "strict" => Some(Self::Strict),
            "lax" => Some(Self::Lax),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SameSiteContext {
    pub same_site: bool,
    pub is_top_level_safe_nav: bool,
}

impl Default for SameSiteContext {
    fn default() -> Self {
        Self {
            same_site: true,
            is_top_level_safe_nav: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    /// Unix timestamp in seconds (`None` = session cookie, not persisted to disk).
    pub expires_epoch: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    inner: Arc<Mutex<Vec<Cookie>>>,
    persist_path: Arc<Mutex<Option<PathBuf>>>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `CookieJar` backed by a persistent TSV file (e.g. `./browser_data/cookies.tsv`).
    pub fn load_persistent(path: PathBuf) -> Self {
        let jar = Self::new();
        if let Ok(mut p) = jar.persist_path.lock() {
            *p = Some(path.clone());
        }
        if let Ok(text) = fs::read_to_string(&path) {
            let now = now_epoch_secs();
            let mut loaded = Vec::new();
            for line in text.lines() {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 9 {
                    let expires = cols[8].parse::<u64>().ok();
                    if let Some(exp) = expires
                        && exp <= now
                    {
                        continue;
                    }
                    loaded.push(Cookie {
                        name: cols[0].to_owned(),
                        value: cols[1].to_owned(),
                        domain: cols[2].to_owned(),
                        host_only: cols[3] == "1",
                        path: cols[4].to_owned(),
                        secure: cols[5] == "1",
                        http_only: cols[6] == "1",
                        same_site: SameSite::from_str_ci(cols[7]).unwrap_or(SameSite::Lax),
                        expires_epoch: expires,
                    });
                }
            }
            if let Ok(mut list) = jar.inner.lock() {
                *list = loaded;
            }
        }
        jar
    }

    pub fn save(&self) {
        let path_opt = self.persist_path.lock().ok().and_then(|p| p.clone());
        let Some(path) = path_opt else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let now = now_epoch_secs();
        let Ok(list) = self.inner.lock() else {
            return;
        };
        let mut out = String::new();
        for c in list.iter() {
            if let Some(exp) = c.expires_epoch
                && exp > now
            {
                out.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    clean_tsv(&c.name),
                    clean_tsv(&c.value),
                    clean_tsv(&c.domain),
                    u8::from(c.host_only),
                    clean_tsv(&c.path),
                    u8::from(c.secure),
                    u8::from(c.http_only),
                    c.same_site.as_str(),
                    exp
                ));
            }
        }
        let _ = fs::write(path, out);
    }

    pub fn clear(&self) {
        if let Ok(mut list) = self.inner.lock() {
            list.clear();
        }
        self.save();
    }

    pub fn count_for_url(&self, url: &Url) -> usize {
        self.matching_cookies(url, false, SameSiteContext::default())
            .len()
    }

    pub fn total_count(&self) -> usize {
        self.inner.lock().map(|l| l.len()).unwrap_or(0)
    }

    /// Stores a cookie received from an HTTP `Set-Cookie` response header.
    pub fn store_from_header(&self, url: &Url, set_cookie: &str) -> bool {
        self.store_internal(url, set_cookie, false)
    }

    /// Stores a cookie set from JavaScript `document.cookie = "..."`.
    /// Enforces RFC 6265: JS cannot create `HttpOnly` cookies or overwrite existing `HttpOnly` cookies!
    pub fn store_from_js(&self, url: &Url, cookie_str: &str) -> bool {
        self.store_internal(url, cookie_str, true)
    }

    fn store_internal(&self, url: &Url, raw: &str, from_js: bool) -> bool {
        if url.host.is_empty() || raw.len() > MAX_COOKIE_BYTES {
            return false;
        }
        if raw.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return false;
        }

        let mut parts = raw.split(';');
        let Some(first) = parts.next() else {
            return false;
        };
        let Some((raw_name, raw_val)) = first.split_once('=') else {
            return false;
        };
        let name = raw_name.trim().to_owned();
        let value = raw_val.trim().to_owned();
        if name.is_empty() {
            return false;
        }

        let req_host = url.host.to_ascii_lowercase();
        let mut domain = req_host.clone();
        let mut host_only = true;
        let mut path = default_cookie_path(&url.path);
        let mut explicit_path = false;
        let mut secure = false;
        let mut http_only = false;
        let mut same_site = SameSite::Lax;
        let mut expires_epoch: Option<u64> = None;
        let mut has_max_age = false;
        let mut expired_immediately = false;

        let now = now_epoch_secs();

        for attr in parts {
            let attr = attr.trim();
            if attr.is_empty() {
                continue;
            }
            if attr.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if attr.eq_ignore_ascii_case("httponly") {
                if from_js {
                    // RFC 6265 §5.3: non-HTTP APIs (JS) cannot set HttpOnly cookies
                    return false;
                }
                http_only = true;
            } else if let Some((k, v)) = attr.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("domain") {
                    let cand = v.trim_start_matches('.').to_ascii_lowercase();
                    if cand.is_empty() {
                        continue;
                    }
                    // CRITICAL SECURITY CHECK 1: Reject Public Suffix supercookies (e.g. `.com`, `.co.uk`, `.github.io`)
                    if is_public_suffix(&cand) && cand != req_host {
                        return false;
                    }
                    // CRITICAL SECURITY CHECK 2: Request host MUST domain-match the requested `Domain`!
                    if !domain_matches(&req_host, &cand) {
                        return false;
                    }
                    domain = cand;
                    host_only = false;
                } else if k.eq_ignore_ascii_case("path") {
                    if v.starts_with('/') {
                        path = v.to_owned();
                        explicit_path = true;
                    }
                } else if k.eq_ignore_ascii_case("samesite") {
                    if let Some(ss) = SameSite::from_str_ci(v) {
                        same_site = ss;
                    }
                } else if k.eq_ignore_ascii_case("max-age") {
                    if let Ok(secs) = v.parse::<i64>() {
                        has_max_age = true;
                        if secs <= 0 {
                            expired_immediately = true;
                        } else {
                            // Cap max lifetime at 400 days (modern Chrome/RFC 6265bis cap)
                            let capped = (secs as u64).min(400 * 86400);
                            expires_epoch = Some(now.saturating_add(capped));
                        }
                    }
                } else if k.eq_ignore_ascii_case("expires") && !has_max_age {
                    if let Some(ts) = parse_http_date_epoch(v) {
                        if ts <= now {
                            expired_immediately = true;
                        } else {
                            let max_ts = now.saturating_add(400 * 86400);
                            expires_epoch = Some(ts.min(max_ts));
                        }
                    }
                }
            }
        }

        // Modern browser rule: `SameSite=None` REQUIRES `Secure`
        if same_site == SameSite::None && !secure {
            return false;
        }

        // RFC 6265bis Cookie Prefixes (`__Secure-` and `__Host-`)
        if name.starts_with("__Secure-") && (!secure || !url.is_https()) {
            return false;
        }
        if name.starts_with("__Host-")
            && (!secure || !url.is_https() || !host_only || !explicit_path || path != "/")
        {
            return false;
        }
        // Reject setting `Secure` cookies from insecure HTTP origin
        if secure && !url.is_https() {
            return false;
        }

        let mut mutated = false;
        if let Ok(mut list) = self.inner.lock() {
            // Prune expired cookies
            list.retain(|c| c.expires_epoch.map(|e| e > now).unwrap_or(true));

            // Check if JS is trying to overwrite or delete an existing `HttpOnly` cookie!
            if from_js
                && list.iter().any(|c| {
                    c.http_only && c.name == name && c.domain == domain && c.path == path
                })
            {
                return false;
            }

            list.retain(|c| !(c.name == name && c.domain == domain && c.path == path));
            mutated = true;

            if !expired_immediately {
                // Enforce per-domain cap
                let domain_count = list.iter().filter(|c| c.domain == domain).count();
                if domain_count >= MAX_COOKIES_PER_DOMAIN {
                    if let Some(pos) = list.iter().position(|c| c.domain == domain) {
                        list.remove(pos);
                    }
                }
                // Enforce global cap
                if list.len() >= MAX_TOTAL_COOKIES {
                    list.remove(0);
                }
                list.push(Cookie {
                    name,
                    value,
                    domain,
                    host_only,
                    path,
                    secure,
                    http_only,
                    same_site,
                    expires_epoch,
                });
            }
        }

        if mutated && expires_epoch.is_some() {
            self.save();
        }
        mutated
    }

    /// Generates `Cookie:` HTTP request header respecting `Secure`, `HostOnly`, `Path`, `Expires`, and `SameSite`.
    pub fn cookie_header_for_http(&self, url: &Url, ctx: SameSiteContext) -> Option<String> {
        let matched = self.matching_cookies(url, false, ctx);
        if matched.is_empty() {
            None
        } else {
            Some(
                matched
                    .into_iter()
                    .map(|c| format!("{}={}", c.name, c.value))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        }
    }

    /// Backwards-compatible default same-site HTTP cookie header helper.
    pub fn cookie_header_for(&self, url: &Url) -> Option<String> {
        self.cookie_header_for_http(url, SameSiteContext::default())
    }

    /// Generates `document.cookie` string strictly excluding all `HttpOnly` cookies!
    pub fn cookie_header_for_js(&self, url: &Url) -> String {
        self.matching_cookies(url, true, SameSiteContext::default())
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn matching_cookies(&self, url: &Url, for_js: bool, ctx: SameSiteContext) -> Vec<Cookie> {
        let Ok(mut list) = self.inner.lock() else {
            return Vec::new();
        };
        let now = now_epoch_secs();
        list.retain(|c| c.expires_epoch.map(|e| e > now).unwrap_or(true));

        let req_host = url.host.to_ascii_lowercase();
        let req_path = if url.path.is_empty() { "/" } else { &url.path };

        let mut matched: Vec<Cookie> = list
            .iter()
            .filter(|c| {
                if for_js && c.http_only {
                    return false;
                }
                if c.secure && !url.is_https() {
                    return false;
                }
                let host_ok = if c.host_only {
                    req_host == c.domain
                } else {
                    domain_matches(&req_host, &c.domain)
                };
                if !host_ok || !path_matches(req_path, &c.path) {
                    return false;
                }
                if !for_js && !ctx.same_site {
                    match c.same_site {
                        SameSite::Strict => return false,
                        SameSite::Lax if !ctx.is_top_level_safe_nav => return false,
                        _ => {}
                    }
                }
                true
            })
            .cloned()
            .collect();

        // RFC 6265: longer paths take precedence
        matched.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
        matched
    }
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    if host == cookie_domain {
        return true;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    host.ends_with(cookie_domain)
        && host
            .as_bytes()
            .get(host.len().saturating_sub(cookie_domain.len() + 1))
            == Some(&b'.')
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        if cookie_path.ends_with('/') {
            return true;
        }
        return req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn default_cookie_path(req_path: &str) -> String {
    if !req_path.starts_with('/') {
        return String::from("/");
    }
    match req_path.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(idx) => req_path[..idx].to_owned(),
    }
}

fn clean_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], "")
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parses standard RFC 7231 / IMF-fixdate strings like `Wed, 21 Oct 2026 07:28:00 GMT`
/// into Unix epoch seconds.
pub fn parse_http_date_epoch(raw: &str) -> Option<u64> {
    let clean = raw.replace('-', " ");
    let parts: Vec<&str> = clean
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    // Skip leading weekday name if present (`Mon`, `Wed`, etc.)
    let start = if parts.first().is_some_and(|w| w.chars().all(|c| c.is_ascii_alphabetic())) {
        1
    } else {
        0
    };
    if parts.len() < start + 4 {
        return None;
    }
    let day: i64 = parts[start].parse().ok()?;
    let month: i64 = match parts[start + 1].to_ascii_lowercase().get(..3)? {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut year: i64 = parts[start + 2].parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let time_parts: Vec<&str> = parts[start + 3].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: i64 = time_parts[0].parse().ok()?;
    let min: i64 = time_parts[1].parse().ok()?;
    let sec: i64 = time_parts[2].parse().ok()?;
    if !(1..=31).contains(&day) || !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }

    // Howard Hinnant civil-from-days inverse algorithm (exact Gregorian epoch days)
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days_since_epoch = era * 146097 + doe - 719468;
    let total_secs = days_since_epoch * 86400 + hour * 3600 + min * 60 + sec;
    if total_secs < 0 {
        Some(0)
    } else {
        Some(total_secs as u64)
    }
}
