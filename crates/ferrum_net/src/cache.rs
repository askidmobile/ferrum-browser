//! Bounded private HTTP cache. Cache lookups occur after request policy,
//! CORS preflight and cookie selection. A hit still passes through CORS
//! filtering, content policy and integrity verification.
mod disk;
use crate::CacheMode;
use crate::{SiteDataScope, site_data::Removals};
mod ranges;
use crate::cookie::{now_epoch_secs, parse_http_date_epoch};
use crate::{CspPolicy, HttpClient, HttpRequest, HttpResponse, ResourceKind, Sha2, Url};
pub use ranges::ByteRange;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type HeaderList = Vec<(String, String)>;
const MIB: usize = 1024 * 1024;
pub(crate) const MAX_BODY: usize = 16 * MIB;
const MAX_META: usize = 256 * 1024;
#[derive(Clone, Copy)]
struct Size {
    bytes: usize,
    entries: usize,
}
const RAM: [Size; 2] = [
    Size {
        bytes: 48 * MIB,
        entries: 768,
    },
    Size {
        bytes: 16 * MIB,
        entries: 128,
    },
];
const DISK: [Size; 2] = [
    Size {
        bytes: 256 * MIB,
        entries: 4096,
    },
    Size {
        bytes: 256 * MIB,
        entries: 1024,
    },
];

#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub url: String,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub encoded_body_size: usize,
    pub stored_epoch: u64,
    pub expires_epoch: u64,
    pub must_revalidate: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_access_seq: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CacheStats {
    pub entries: usize,
    pub total_bytes: usize,
    pub hits: u64,
    pub revalidations: u64,
    pub misses: u64,
    pub range_hits: u64,
    /// Encoded data held by live MSE buffers, separate from HTTP entries.
    pub mse_retained: usize,
    /// Total input to those buffers in this profile since startup/clear.
    pub mse_appended: u64,
    pub range_bytes: usize,
    pub disk_entries: usize,
    pub disk_bytes: usize,
    pub disk_range_bytes: usize,
    pub memory_limit: usize,
    pub disk_limit: usize,
}

pub enum CacheLookup {
    Fresh(HttpResponse),
    Stale {
        entry: CacheEntry,
        if_none_match: Option<String>,
        if_modified_since: Option<String>,
    },
    Miss,
}

struct VaryEntry {
    fields: Vec<String>,
    used: u64,
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<String, CacheEntry>,
    /// Bounded LRU index mapping a primary cache key (`Key::name`) to the
    /// sorted lowercase RFC 9111 `Vary` header names last observed for it.
    vary_map: HashMap<String, VaryEntry>,
    removals: Removals,
    sizes: [usize; 2],
    counts: [usize; 2],
    disk: Option<disk::Disk>,
    seq: u64,
    hits: u64,
    revalidations: u64,
    misses: u64,
    range_hits: u64,
    mse_retained: usize,
    mse_appended: u64,
}

const PUBLISH_STRIPES: usize = 64;

fn publish_stripe(name: &str) -> usize {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h as usize) & (PUBLISH_STRIPES - 1)
}

#[derive(Clone)]
pub struct HttpCache {
    pub(crate) preflight: crate::web_request::preflight::Cache,
    inner: Arc<Mutex<CacheInner>>,
    /// Per-key striped locks serialize `is_write_current` + `fs::rename` +
    /// `finish_write` for the same variant without holding `inner` over I/O.
    publish: Arc<[Mutex<()>; PUBLISH_STRIPES]>,
    loading: crate::flights::Flights,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self {
            preflight: Default::default(),
            inner: Arc::new(Mutex::new(CacheInner::default())),
            publish: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
            loading: Default::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum StaticAsset {
    Script,
    Style,
    Image,
    Font,
}

#[derive(Clone)]
struct Key {
    created: Instant,
    /// Primary key (URL + top-level site + Range + CORS/Origin + credential
    /// headers). Excludes `Cookie`, `Referer`, `Accept-Encoding`, etc., which
    /// are selected per RFC 9111 §4.1 `Vary` headers via `variant_name()`.
    name: String,
    base_bytes: Vec<u8>,
    /// `{group}-{url_fp}-{partition}` (67 bytes) for post-restart disk variant discovery.
    slot_prefix: String,
    url: String,
    partition: String,
    range: Option<String>,
    if_range: Option<String>,
    /// True for credential query params, custom credential headers, or history
    /// entries — strictly RAM-only, never persisted to disk.
    sensitive: bool,
    /// True when the request included a `Cookie` header.
    has_cookie: bool,
    history: bool,
    asset: Option<StaticAsset>,
    /// Effective request headers (lowercased names) for RFC 9111 `Vary` keying.
    req_fields: HeaderList,
    /// Request headers `Cache-Control` / `Pragma` control the exchange but
    /// are not part of the cache identity unless the response varies on them.
    controls: bool,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}
fn fingerprint(url: &str) -> String {
    hex(&Sha2::Sha256.hash(url.as_bytes())[..16])
}
/// A second digest allows per-site removal without opening every disk
/// record or writing the URL of the partition to a file. The full request
/// digest remains independent, including the scheme and private tab key.
fn partition_hash(site: &str, url: &str) -> String {
    let top = site.split('\0').next().unwrap_or("");
    let owner = if top.is_empty() { url } else { top };
    let scope = Url::parse(owner).ok().and_then(|u| SiteDataScope::site(&u));
    fingerprint(scope.as_ref().and_then(SiteDataScope::domain).unwrap_or(""))
}
fn scope_hash(scope: &SiteDataScope) -> Option<String> {
    scope.domain().map(fingerprint)
}
fn in_scope(name: &str, hash: Option<&str>) -> bool {
    hash.is_none_or(|h| name.get(35..67) == Some(h))
}
fn cache_url(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}
fn credential_header(name: &str) -> bool {
    [
        "authorization",
        "proxy-authorization",
        "x-api-key",
        "x-auth-token",
        "x-access-token",
    ]
    .iter()
    .any(|field| name.eq_ignore_ascii_case(field))
}
fn credential_query(url: &str) -> bool {
    let Some((_, query)) = url.split_once('?') else {
        return false;
    };
    query.split(['&', ';']).any(|part| {
        let name = part.split('=').next().unwrap_or("");
        let decoded = crate::url::percent_decode(name);
        let name = String::from_utf8_lossy(&decoded)
            .to_ascii_lowercase()
            .replace('-', "_");
        matches!(
            name.as_str(),
            "token"
                | "auth"
                | "authorization"
                | "password"
                | "secret"
                | "session"
                | "sessionid"
                | "session_id"
                | "key"
                | "api_key"
                | "apikey"
                | "sig"
                | "signature"
                | "code"
        ) || name.ends_with("_token")
            || name.ends_with("_signature")
            || name.ends_with("_credential")
            || name.ends_with("_secret")
    })
}
impl Key {
    fn new(url: &str, site: &str, fields: &[(String, String)]) -> Self {
        Self::build(url, site, fields)
    }

    fn build<'a>(
        url: &str,
        site: &str,
        fields: impl IntoIterator<Item = &'a (String, String)>,
    ) -> Self {
        let url = cache_url(url);
        let mut base_bytes = Vec::new();
        let add = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        add(&mut base_bytes, url);
        add(&mut base_bytes, site);
        // Primary cache identity includes URL, top-level site partition, Range,
        // CORS boundary headers (`origin`, `sec-fetch-mode`), and explicit
        // credential headers (`authorization`, `x-api-key`, etc.).
        // `Cookie` and other content-negotiation headers are NOT unconditionally
        // hashed here — they are honored strictly via RFC 9111 `Vary` headers
        // (and implicitly for `Cache-Control: private` / history entries).
        let mut range = None;
        let mut if_range = None;
        let mut sensitive = credential_query(url);
        let mut has_cookie = false;
        let mut controls = false;
        let mut req_fields = Vec::new();
        let mut primary_headers: Vec<(String, String)> = Vec::new();
        for (name, value) in fields {
            let lower = name.to_ascii_lowercase();
            if lower == "if-range" {
                if_range = Some(value.trim().to_owned());
                continue;
            }
            if matches!(lower.as_str(), "cache-control" | "pragma") {
                controls = true;
                req_fields.push((lower, value.clone()));
                continue;
            }
            if lower == "range" {
                range = Some(value.to_owned());
                primary_headers.push((lower.clone(), value.clone()));
            } else if lower == "cookie" {
                has_cookie = true;
            } else if credential_header(&lower) {
                sensitive = true;
                primary_headers.push((lower.clone(), value.clone()));
            } else if matches!(lower.as_str(), "origin" | "sec-fetch-mode") {
                primary_headers.push((lower.clone(), value.clone()));
            }
            req_fields.push((lower, value.clone()));
        }
        primary_headers.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, v) in &primary_headers {
            add(&mut base_bytes, k);
            add(&mut base_bytes, v);
        }
        let group = if range.is_some() { "r" } else { "o" };
        let partition = partition_hash(site, url);
        let slot_prefix = format!("{group}-{}-{partition}", fingerprint(url));
        let name = format!("{slot_prefix}-{}.frc", hex(&Sha2::Sha256.hash(&base_bytes)));
        Self {
            created: Instant::now(),
            name,
            base_bytes,
            slot_prefix,
            url: url.to_owned(),
            partition,
            range,
            if_range,
            sensitive,
            has_cookie,
            history: false,
            asset: None,
            req_fields,
            controls,
        }
    }

    /// Compute the RFC 9111 §4.1 variant cache key for a sorted, deduplicated
    /// list of lowercase `Vary` field names.
    fn variant_name(&self, vary_fields: &[String]) -> String {
        if vary_fields.is_empty() {
            return self.name.clone();
        }
        let mut bytes = Vec::with_capacity(self.base_bytes.len() + 64);
        bytes.extend_from_slice(&self.base_bytes);
        bytes.extend_from_slice(b"\0VARY\0");
        let push = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        for field in vary_fields {
            push(&mut bytes, field);
            let mut matched = Vec::new();
            for (k, v) in &self.req_fields {
                if k == field {
                    matched.push(v.trim());
                }
            }
            bytes.extend_from_slice(&(matched.len() as u32).to_le_bytes());
            for val in matched {
                push(&mut bytes, val);
            }
        }
        format!("{}-{}.frc", self.slot_prefix, hex(&Sha2::Sha256.hash(&bytes)))
    }

    fn effective_vary(&self, resp_headers: &HeaderList, cc: &Directives) -> Vec<String> {
        let mut fields = parse_vary_fields(resp_headers);
        // Protect `Cache-Control: private` and history responses from ever
        // leaking across cookie changes even if the server omitted `Vary: Cookie`.
        if (cc.private || self.history) && !fields.iter().any(|f| f == "cookie") {
            fields.push("cookie".to_owned());
            fields.sort();
        }
        fields
    }

    fn request(
        req: &HttpRequest,
        site: &str,
        fields: &HeaderList,
        start: Instant,
        generated_controls: bool,
    ) -> Self {
        let url = req.url.to_string();
        let mut key = Self::new(&url, site, fields);
        key.created = start;
        key.controls |= generated_controls;
        if key.range.is_none()
            && !req.is_top_level_nav
            && req.embedding.is_none()
            && (req.url.is_https() || req.url.is_loopback())
            && !key.sensitive
            && !fields.iter().any(|(k, _)| credential_header(k))
        {
            let ext = req
                .url
                .path
                .rsplit_once('.')
                .map(|(_, ext)| ext)
                .unwrap_or("");
            key.asset = match (req.resource.as_ref().map(|r| r.kind), ext) {
                (Some(ResourceKind::Image), _) => Some(StaticAsset::Image),
                (Some(ResourceKind::Style), "css") => Some(StaticAsset::Style),
                (Some(ResourceKind::Script), "js" | "mjs") => Some(StaticAsset::Script),
                (None, "woff2" | "woff" | "ttf" | "otf")
                    if values(fields, "sec-fetch-dest").any(|v| v == "font") =>
                {
                    Some(StaticAsset::Font)
                }
                (None, "js" | "mjs") if values(fields, "sec-fetch-dest").any(|v| v == "script") => {
                    Some(StaticAsset::Script)
                }
                _ => None,
            };
        }
        key
    }

    fn durable(&self, resp: &HttpResponse, cc: &Directives) -> bool {
        if cc.private
            || cc.no_store
            || self.history
            || self.sensitive
            || varies(&resp.headers, "*")
            || varies(&resp.headers, "cookie")
            || varies(&resp.headers, "authorization")
        {
            return false;
        }
        !self.has_cookie
            || (!cc.no_cache && cc.max_age.unwrap_or(0) > 0 && self.cacheable_asset(resp, cc))
    }

    fn cacheable_asset(&self, resp: &HttpResponse, cc: &Directives) -> bool {
        self.asset_headers(resp.status, &resp.headers, cc)
    }

    fn asset_headers(&self, status: u16, headers: &HeaderList, cc: &Directives) -> bool {
        if status != 200
            || cc.private
            || cc.no_store
            || values(headers, "content-disposition").next().is_some()
            || values(headers, "set-cookie2").next().is_some()
            || values(headers, "clear-site-data").next().is_some()
            || varies(headers, "*")
            || varies(headers, "cookie")
            || varies(headers, "authorization")
            || values(headers, "content-type").count() != 1
        {
            return false;
        }
        let mime = values(headers, "content-type")
            .next()
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match self.asset {
            Some(StaticAsset::Style) => mime == "text/css",
            Some(StaticAsset::Script) => crate::javascript_mime(&mime),
            Some(StaticAsset::Image) => mime.starts_with("image/"),
            Some(StaticAsset::Font) => matches!(
                mime.as_str(),
                "font/woff"
                    | "font/woff2"
                    | "font/ttf"
                    | "font/otf"
                    | "application/font-woff"
                    | "application/x-font-ttf"
            ),
            _ => false,
        }
    }

    fn may_validate_asset(&self, status: u16, headers: &HeaderList, cc: &Directives) -> bool {
        self.asset.is_some()
            && !cc.no_cache
            && cc.max_age.is_some_and(|age| age > 0)
            && self.asset_headers(status, headers, cc)
            && !varies(headers, "referer")
            && !varies_on_controls(headers)
            && !varies_on_validators(headers)
            && reliable_validator(headers)
    }
}

fn parse_vary_fields(headers: &[(String, String)]) -> Vec<String> {
    let mut fields = Vec::new();
    for v in values(headers, "vary") {
        for token in v.split(',') {
            let t = token.trim().to_ascii_lowercase();
            if !t.is_empty() && t != "*" {
                fields.push(t);
            }
        }
    }
    fields.sort();
    fields.dedup();
    fields
}

fn reliable_validator(headers: &HeaderList) -> bool {
    let mut tags = values(headers, "etag");
    if let Some(tag) = tags.next() {
        return tags.next().is_none() && ranges::strong_etag(tag);
    }
    let mut dates = values(headers, "last-modified");
    dates.next().and_then(parse_http_date_epoch).is_some() && dates.next().is_none()
}

#[derive(Default)]
struct Directives {
    no_store: bool,
    no_cache: bool,
    private: bool,
    max_age: Option<u64>,
}
fn values<'a>(headers: &'a [(String, String)], name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}
fn cacheable_status(status: u16) -> bool {
    matches!(
        status,
        200 | 203 | 204 | 300 | 301 | 302 | 303 | 307 | 308 | 404 | 410
    )
}
fn varies(headers: &[(String, String)], field: &str) -> bool {
    values(headers, "vary").any(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(field)))
}
fn varies_on_validators(headers: &HeaderList) -> bool {
    varies(headers, "if-none-match")
        || varies(headers, "if-modified-since")
        || varies(headers, "if-range")
}
fn varies_on_controls(headers: &[(String, String)]) -> bool {
    values(headers, "vary").any(|v| {
        v.split(',').any(|token| {
            matches!(
                token.trim().to_ascii_lowercase().as_str(),
                "cache-control" | "pragma"
            )
        })
    })
}
fn directives(fields: &[(String, String)]) -> Directives {
    let mut d = Directives::default();
    let mut explicit = false;
    for value in values(fields, "cache-control") {
        explicit = true;
        for part in value.split(',') {
            let (key, val) = part.split_once('=').unwrap_or((part, ""));
            match key.trim().to_ascii_lowercase().as_str() {
                "no-store" => d.no_store = true,
                "private" => d.private = true,
                "no-cache" => d.no_cache = true,
                "max-age" => {
                    let s = val.trim().trim_matches('"');
                    if let Ok(n) = s.parse::<u64>()
                        && s.bytes().all(|b| b.is_ascii_digit())
                        && d.max_age.is_none()
                    {
                        d.max_age = Some(n);
                    } else {
                        d.no_cache = true;
                    }
                }
                _ => {}
            }
        }
    }
    if !explicit
        && values(fields, "pragma").any(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("no-cache"))
        })
    {
        d.no_cache = true;
    }
    d
}
fn age(headers: &HeaderList, now: u64) -> u64 {
    let apparent = values(headers, "date")
        .next()
        .and_then(parse_http_date_epoch)
        .map_or(0, |v| now.saturating_sub(v));
    values(headers, "age")
        .map(|s| s.trim().parse::<u64>().unwrap_or(u64::MAX))
        .max()
        .unwrap_or(0)
        .max(apparent)
}

/// Streaming JS responses have a separate consumer. Do not make a second
/// multi-megabyte copy for a request already known to be uncacheable. The
/// full response still goes through the normal cache rules on completion.
pub(crate) fn stream_candidate(req: &HttpRequest, head: &crate::http1::Head) -> bool {
    if req.method != "GET"
        || req.body.is_some()
        || req.cache_mode == CacheMode::NoStore
        || directives(&req.headers).no_store
        || req.headers.iter().any(|(k, _)| {
            k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("proxy-authorization")
        })
        || !(cacheable_status(head.status) || head.status == 206)
        || varies(&head.fields, "*")
        || head.fields.iter().any(|(k, _)| {
            k.eq_ignore_ascii_case("set-cookie") || k.eq_ignore_ascii_case("clear-site-data")
        })
    {
        return false;
    }
    let cc = directives(&head.fields);
    if cc.no_store {
        return false;
    }
    let fresh = !cc.no_cache
        && cc.max_age.map_or_else(
            || values(&head.fields, "expires").any(|v| parse_http_date_epoch(v).is_some()),
            |age| age > 0,
        );
    let tag = values(&head.fields, "etag").next();
    if head.status == 206 {
        return fresh && tag.is_some_and(ranges::strong_etag);
    }
    fresh || tag.is_some() || values(&head.fields, "last-modified").next().is_some()
}

fn end_to_end(k: &str) -> bool {
    !matches!(
        k.to_ascii_lowercase().as_str(),
        "connection"
            | "transfer-encoding"
            | "upgrade"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "trailer"
            | "te"
            | "cookie"
            | "set-cookie"
            | "set-cookie2"
            | "clear-site-data"
    )
}

impl CacheEntry {
    fn from_response(key: &Key, resp: &HttpResponse, cc: &Directives) -> Option<Self> {
        let cookie_effect = !key.history && resp.header("set-cookie").is_some();
        if cc.no_store
            || resp.body.len() > MAX_BODY
            || resp.headers.len() > 1024
            || resp
                .headers
                .iter()
                .map(|(k, v)| k.len() + v.len() + 8)
                .sum::<usize>()
                + key.url.len()
                > MAX_META
            || values(&resp.headers, "vary").any(|v| v.split(',').any(|t| t.trim() == "*"))
            || (cookie_effect && !key.may_validate_asset(resp.status, &resp.headers, cc))
            || resp.header("set-cookie2").is_some()
            || resp.header("clear-site-data").is_some()
        {
            return None;
        }
        let now = now_epoch_secs();
        let etag = resp.header("etag").map(str::to_owned);
        let last_modified = resp.header("last-modified").map(str::to_owned);
        let lifetime = if let Some(t) = cc.max_age {
            t
        } else if let Some(exp) = resp.header("expires").and_then(parse_http_date_epoch) {
            exp.saturating_sub(
                resp.header("date")
                    .and_then(parse_http_date_epoch)
                    .unwrap_or(now),
            )
        } else {
            0
        };
        let ttl = lifetime
            .min(30 * 86400)
            .saturating_sub(age(&resp.headers, now));
        // RFC 9111 §7.3 allows caching a representation with Set-Cookie.
        // Retain only a validated static candidate, never replay a cookie
        // or reuse this first response without a server round trip.
        let must_revalidate = cc.no_cache || cookie_effect;
        if (ttl == 0 || must_revalidate) && etag.is_none() && last_modified.is_none() {
            return None;
        }
        if let Some(range) = &key.range {
            if ttl == 0
                || must_revalidate
                || !etag.as_deref().is_some_and(ranges::strong_etag)
                || !ByteRange::from_response(resp)?.satisfies(range)
            {
                return None;
            }
        } else if !cacheable_status(resp.status) || resp.header("content-range").is_some() {
            return None;
        } else if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
            && (resp.header("location").is_none()
                || (cc.max_age.is_none()
                    && resp.header("expires").is_none()
                    && etag.is_none()
                    && last_modified.is_none()))
        {
            return None;
        }
        let headers = resp
            .headers
            .iter()
            .filter(|(k, _)| end_to_end(k))
            .cloned()
            .collect();
        Some(Self {
            url: key.url.clone(),
            status: resp.status,
            reason: resp.reason.clone(),
            headers,
            body: resp.body.clone(),
            encoded_body_size: resp.encoded_body_size,
            stored_epoch: now,
            expires_epoch: now + ttl,
            must_revalidate,
            etag,
            last_modified,
            last_access_seq: 0,
        })
    }
    fn size(&self) -> usize {
        self.url.len()
            + self.body.len()
            + self
                .headers
                .iter()
                .map(|(k, v)| k.len() + v.len() + 48)
                .sum::<usize>()
            + 256
    }
    fn fresh(&self) -> bool {
        let now = now_epoch_secs();
        !self.must_revalidate && now >= self.stored_epoch && self.expires_epoch > now
    }
    fn into_response(self) -> HttpResponse {
        let final_url =
            Url::parse(&self.url).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
        let mut headers = self.headers;
        let current = age(&headers, self.stored_epoch)
            .saturating_add(now_epoch_secs().saturating_sub(self.stored_epoch));
        headers.retain(|(k, _)| end_to_end(k) && !k.eq_ignore_ascii_case("age"));
        headers.push(("Age".into(), current.to_string()));
        HttpResponse {
            final_url,
            status: self.status,
            reason: self.reason,
            csp: CspPolicy::from_headers(&headers),
            nosniff: nosniff(&headers),
            headers,
            body: self.body,
            encoded_body_size: self.encoded_body_size,
            duration_ms: 0,
            timing: Default::default(),
            from_cache: true,
            origin_tainted: false,
            version: None,
            tls_info: None,
        }
    }
}
fn nosniff(headers: &HeaderList) -> bool {
    values(headers, "x-content-type-options").any(|v| v.trim().eq_ignore_ascii_case("nosniff"))
}

impl CacheInner {
    fn invalidate_url(&mut self, url: &str, partition: Option<&str>) -> Vec<PathBuf> {
        let prefix = fingerprint(url);
        let victims = self
            .entries
            .iter()
            .filter(|(name, e)| {
                e.url == url && partition.is_none_or(|hash| in_scope(name, Some(hash)))
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for name in victims {
            self.forget(&name);
        }
        self.vary_map.retain(|k, _| {
            !(k.get(2..).is_some_and(|rest| rest.starts_with(&prefix))
                && partition.is_none_or(|hash| in_scope(k, Some(hash))))
        });
        if let Some(disk) = &mut self.disk {
            disk.invalidate_detached(&prefix, partition)
        } else {
            Vec::new()
        }
    }
    fn forget(&mut self, name: &str) {
        if let Some(previous) = self.entries.remove(name) {
            let group = (previous.status == 206) as usize;
            self.sizes[group] -= previous.size();
            self.counts[group] -= 1;
        }
    }
    fn discard_variant(&mut self, variant_name: &str) -> Option<PathBuf> {
        self.forget(variant_name);
        self.disk
            .as_mut()
            .and_then(|disk| disk.forget_detached(variant_name))
    }
    fn vary_limit(&self) -> usize {
        if self.disk.is_some() {
            DISK[0].entries + DISK[1].entries
        } else {
            RAM[0].entries + RAM[1].entries
        }
    }
    fn get_vary(&mut self, base_name: &str) -> Option<Vec<String>> {
        let next_seq = self.seq + 1;
        let entry = self.vary_map.get_mut(base_name)?;
        entry.used = next_seq;
        let fields = entry.fields.clone();
        self.seq = next_seq;
        Some(fields)
    }
    fn remember(
        &mut self,
        base_name: &str,
        slot_prefix: &str,
        variant_name: &str,
        vary_fields: &[String],
        mut entry: CacheEntry,
        prune_incompatible: bool,
    ) -> Vec<PathBuf> {
        let mut stale_disk = Vec::new();
        if prune_incompatible {
            let prev_vary = self.vary_map.get(base_name).map(|v| v.fields.as_slice());
            if !vary_fields.is_empty() && prev_vary.is_none() {
                // Transition from a non-varying record (stored under `base_name`)
                // to a varying representation: remove only the superseded exact
                // `base_name` copy without affecting other Ranges, Origins, or
                // sibling variants of the same Vary shape.
                self.forget(base_name);
                if let Some(disk) = &mut self.disk
                    && let Some(p) = disk.forget_detached(base_name)
                {
                    stale_disk.push(p);
                }
            } else if let Some(prev) = prev_vary
                && prev != vary_fields
                && !slot_prefix.starts_with('r')
            {
                // Explicit Vary shape change for a non-range resource: drop
                // prior RAM/disk variants of the same slot so restarts never
                // encounter superseded Vary shapes.
                let old_ram = self
                    .entries
                    .keys()
                    .filter(|k| k.starts_with(slot_prefix) && k.as_str() != variant_name)
                    .cloned()
                    .collect::<Vec<_>>();
                for old in old_ram {
                    self.forget(&old);
                }
                if let Some(disk) = &mut self.disk {
                    stale_disk.extend(disk.forget_slot_except(slot_prefix, variant_name));
                }
            }
        }
        self.forget(variant_name);
        self.seq += 1;
        let used = self.seq;
        if vary_fields.is_empty() {
            self.vary_map.remove(base_name);
        } else {
            let limit = self.vary_limit();
            if !self.vary_map.contains_key(base_name) && self.vary_map.len() >= limit
                && let Some(victim) = self
                    .vary_map
                    .iter()
                    .min_by_key(|(_, v)| v.used)
                    .map(|(k, _)| k.clone())
            {
                self.vary_map.remove(&victim);
            }
            self.vary_map.insert(
                base_name.to_owned(),
                VaryEntry {
                    fields: vary_fields.to_vec(),
                    used,
                },
            );
        }
        entry.last_access_seq = used;
        let group = (entry.status == 206) as usize;
        self.sizes[group] += entry.size();
        self.counts[group] += 1;
        self.entries.insert(variant_name.to_owned(), entry);
        while self.sizes[group] > RAM[group].bytes || self.counts[group] > RAM[group].entries {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(_, e)| (e.status == 206) as usize == group)
                .min_by_key(|(_, e)| e.last_access_seq)
                .map(|(name, _)| name.clone())
            else {
                break;
            };
            self.forget(&victim);
        }
        stale_disk
    }
}

/// One counter per SourceBuffer. A dropped tab releases its share of
/// the live total. No media data or resource identifiers are kept here.
pub struct SegmentCounter {
    cache: HttpCache,
    retained: usize,
}
impl SegmentCounter {
    pub fn update(&mut self, retained: usize, appended: usize) {
        if let Ok(mut g) = self.cache.inner.lock() {
            g.mse_retained = g
                .mse_retained
                .saturating_sub(self.retained)
                .saturating_add(retained);
            g.mse_appended = g.mse_appended.saturating_add(appended as u64);
            self.retained = retained;
        }
    }
}
impl Drop for SegmentCounter {
    fn drop(&mut self) {
        self.update(0, 0);
    }
}

impl HttpCache {
    /// Deletes detached disk files while serialized per-key with `save()`'s
    /// publication stripe. Re-checks under `inner` whether a newer writer has
    /// already published a live record at the same pathname so a delayed
    /// deletion can never unlink a newer replacement.
    fn remove_detached(&self, paths: Vec<PathBuf>) {
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let _stripe = self.publish[publish_stripe(name)]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let still_live = self
                .inner
                .lock()
                .ok()
                .is_some_and(|g| g.disk.as_ref().is_some_and(|d| d.has_file(name)));
            if !still_live {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    pub fn track_segments(&self) -> SegmentCounter {
        SegmentCounter {
            cache: self.clone(),
            retained: 0,
        }
    }
    pub fn new() -> Self {
        Self::default()
    }
    pub fn new_persistent(dir: PathBuf) -> Self {
        Self::with_limits(dir, DISK)
    }
    fn with_limits(dir: PathBuf, limits: [Size; 2]) -> Self {
        let inner = CacheInner {
            disk: disk::Disk::open(dir, limits).ok(),
            ..CacheInner::default()
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
            publish: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
            preflight: Default::default(),
            loading: Default::default(),
        }
    }
    pub fn stats(&self) -> CacheStats {
        let Ok(g) = self.inner.lock() else {
            return CacheStats::default();
        };
        let disk = g.disk.as_ref().map_or([0; 2], disk::Disk::bytes);
        CacheStats {
            entries: g.entries.len(),
            total_bytes: g.sizes.iter().sum(),
            hits: g.hits,
            misses: g.misses,
            revalidations: g.revalidations,
            range_hits: g.range_hits,
            mse_retained: g.mse_retained,
            mse_appended: g.mse_appended,
            range_bytes: g.sizes[1],
            disk_entries: g.disk.as_ref().map_or(0, disk::Disk::count),
            disk_bytes: disk.iter().sum(),
            disk_range_bytes: disk[1],
            memory_limit: RAM.iter().map(|s| s.bytes).sum(),
            disk_limit: DISK.iter().map(|s| s.bytes).sum(),
        }
    }
    pub fn list_entries(&self) -> Vec<(String, usize, Option<String>, bool)> {
        let Ok(g) = self.inner.lock() else {
            return Vec::new();
        };
        let mut entries = g
            .entries
            .values()
            .map(|e| (e.url.clone(), e.body.len(), e.etag.clone(), e.fresh()))
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }
    pub fn clear(&self) {
        let _ = self.clear_scope(&SiteDataScope::all());
    }

    /// Resident bytes and on-disk bytes can overlap. Report them separately.
    pub fn scope_bytes(&self, scope: &SiteDataScope) -> (usize, usize) {
        let Ok(g) = self.inner.lock() else {
            return (0, 0);
        };
        let hash = scope_hash(scope);
        let ram = g
            .entries
            .iter()
            .filter(|(k, _)| in_scope(k, hash.as_deref()))
            .map(|(_, e)| e.size())
            .sum();
        let disk = g
            .disk
            .as_ref()
            .map_or(0, |d| d.scope_bytes(hash.as_deref()));
        (ram, disk)
    }
    pub fn clear_scope(&self, scope: &SiteDataScope) -> bool {
        self.preflight.clear(scope);
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        let hash = scope_hash(scope);
        g.removals.record(scope);
        let ok = g
            .disk
            .as_mut()
            .is_none_or(|d| d.clear_scope(hash.as_deref()));
        if hash.is_none() {
            *g = CacheInner {
                disk: g.disk.take(),
                removals: std::mem::take(&mut g.removals),
                mse_retained: g.mse_retained,
                ..CacheInner::default()
            };
        } else {
            let victims = g
                .entries
                .keys()
                .filter(|k| in_scope(k, hash.as_deref()))
                .cloned()
                .collect::<Vec<_>>();
            for k in victims {
                g.forget(&k)
            }
            g.vary_map.retain(|k, _| !in_scope(k, hash.as_deref()));
        }
        ok
    }
    pub fn invalidate(&self, url: &str) {
        let url = cache_url(url);
        let paths = self
            .inner
            .lock()
            .map(|mut g| g.invalidate_url(url, None))
            .unwrap_or_default();
        self.remove_detached(paths);
    }
    fn invalidate_key(&self, key: &Key) {
        let paths = self
            .inner
            .lock()
            .map(|mut g| g.invalidate_url(&key.url, Some(&key.partition)))
            .unwrap_or_default();
        self.remove_detached(paths);
    }
    fn discard_key(&self, key: &Key) {
        let path = self.inner.lock().ok().and_then(|mut g| {
            let variant = g
                .vary_map
                .get(&key.name)
                .map(|v| key.variant_name(&v.fields))
                .unwrap_or_else(|| key.name.clone());
            g.discard_variant(&variant)
        });
        if let Some(p) = path {
            self.remove_detached(vec![p]);
        }
    }
    fn invalidate_partition(&self, url: &str, partition: &str) {
        let url = cache_url(url);
        let paths = self
            .inner
            .lock()
            .map(|mut g| g.invalidate_url(url, Some(partition)))
            .unwrap_or_default();
        self.remove_detached(paths);
    }
    fn record_hit(&self, range: bool) {
        if let Ok(mut g) = self.inner.lock() {
            if range {
                g.range_hits += 1;
            }
            g.hits += 1;
        }
    }
    fn record_miss(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.misses += 1;
        }
    }
    pub fn lookup(&self, url: &str) -> CacheLookup {
        self.find(&Key::new(url, "", &[]), false)
    }
    fn find(&self, key: &Key, refresh: bool) -> CacheLookup {
        self.find_constrained(key, refresh, None, false)
    }
    fn find_constrained(
        &self,
        key: &Key,
        refresh: bool,
        max_age: Option<u64>,
        allow_stale: bool,
    ) -> CacheLookup {
        let Ok(mut g) = self.inner.lock() else {
            return CacheLookup::Miss;
        };
        let known_vary = g.get_vary(&key.name);
        let mut variant_name = known_vary
            .as_deref()
            .map(|v| key.variant_name(v))
            .unwrap_or_else(|| key.name.clone());

        if !key.sensitive && !g.entries.contains_key(&variant_name) && g.disk.is_some() {
            let (tickets, exact_lookup) = {
                let disk = g.disk.as_mut().unwrap();
                if known_vary.is_some() {
                    (
                        disk.start_read_name(&variant_name).into_iter().collect::<Vec<_>>(),
                        true,
                    )
                } else if key.range.is_some() || disk.slot_count(&key.slot_prefix) <= 1 {
                    // Cold lookup (e.g. after browser restart) for byte ranges
                    // (which share slot_prefix across distinct Range offsets) or
                    // single-record slots: try common Vary shapes in O(1) first.
                    let common_variants = [
                        key.name.clone(),
                        key.variant_name(&["accept-encoding".to_owned()]),
                        key.variant_name(&["accept-encoding".to_owned(), "origin".to_owned()]),
                        key.variant_name(&["origin".to_owned()]),
                    ];
                    let mut fast = Vec::new();
                    for candidate in &common_variants {
                        if let Some(t) = disk.start_read_name(candidate) {
                            fast.push(t);
                            break;
                        }
                    }
                    if !fast.is_empty() {
                        (fast, true)
                    } else {
                        (disk.slot_tickets(&key.slot_prefix, 8), false)
                    }
                } else {
                    // Multiple variants exist for this slot on disk: inspect
                    // newest-first so a newer Vary selection always wins.
                    (disk.slot_tickets(&key.slot_prefix, 8), false)
                }
            };
            if !tickets.is_empty() {
                drop(g);
                let mut matched = None;
                let mut corrupt = None;
                let mut vary_hint: Option<Vec<String>> = None;
                for ticket in tickets {
                    match ticket.read_outcome(key) {
                        disk::ReadOutcome::Matched(decoded) => {
                            matched = Some((ticket, decoded));
                            break;
                        }
                        disk::ReadOutcome::VaryHint(fields) => {
                            // Found the slot's newest valid Vary header shape: jump
                            // directly in O(1) to this request's exact variant name.
                            if !exact_lookup {
                                vary_hint = Some(fields);
                                break;
                            }
                        }
                        disk::ReadOutcome::InvalidOrOtherKey => {
                            if exact_lookup {
                                corrupt = Some(ticket);
                            }
                        }
                    }
                }
                if matched.is_none()
                    && let Some(fields) = vary_hint
                {
                    let direct_name = key.variant_name(&fields);
                    let direct_ticket = self
                        .inner
                        .lock()
                        .ok()
                        .and_then(|mut locked| locked.disk.as_mut()?.start_read_name(&direct_name));
                    if let Some(ticket) = direct_ticket {
                        match ticket.read_outcome(key) {
                            disk::ReadOutcome::Matched(decoded) => {
                                matched = Some((ticket, decoded));
                            }
                            disk::ReadOutcome::InvalidOrOtherKey => {
                                corrupt = Some(ticket);
                            }
                            disk::ReadOutcome::VaryHint(_) => {}
                        }
                    }
                }
                let Ok(locked) = self.inner.lock() else {
                    return CacheLookup::Miss;
                };
                g = locked;
                let mut cleanup = Vec::new();
                if let Some((ticket, decoded)) = matched {
                    if let Some(disk) = &mut g.disk {
                        disk.touch_name(&ticket.name);
                    }
                    if !g.entries.contains_key(&decoded.variant_name)
                        && g.disk.as_ref().is_some_and(|disk| disk.current(&ticket))
                    {
                        variant_name = decoded.variant_name.clone();
                        cleanup.extend(g.remember(
                            &key.name,
                            &key.slot_prefix,
                            &decoded.variant_name,
                            &decoded.vary_fields,
                            decoded.entry,
                            false,
                        ));
                    } else if g.entries.contains_key(&decoded.variant_name) {
                        variant_name = decoded.variant_name;
                    }
                } else if let Some(ticket) = corrupt
                    && !g.entries.contains_key(&ticket.name)
                    && g.disk.as_ref().is_some_and(|disk| disk.current(&ticket))
                    && let Some(path) = g.discard_variant(&ticket.name)
                {
                    cleanup.push(path);
                }
                if !cleanup.is_empty() {
                    drop(g);
                    self.remove_detached(cleanup);
                    let Ok(locked) = self.inner.lock() else {
                        return CacheLookup::Miss;
                    };
                    g = locked;
                }
            }
        }

        g.seq += 1;
        let seq = g.seq;
        if let Some(entry) = g.entries.get_mut(&variant_name) {
            entry.last_access_seq = seq;
            let if_range_ok = match &key.if_range {
                None => true,
                Some(val) => {
                    if ranges::strong_etag(val) {
                        entry.etag.as_deref().map(str::trim) == Some(val.as_str())
                    } else if !val.starts_with('"') && !val.starts_with("W/") {
                        entry.last_modified.as_deref().map(str::trim) == Some(val.as_str())
                    } else {
                        false
                    }
                }
            };
            // A response that varies on a cache control was stored from a
            // request without one; it cannot answer a request carrying one.
            let controls_ok = !(key.controls && varies_on_controls(&entry.headers));
            let age_ok = max_age.is_none_or(|limit| {
                let now = now_epoch_secs();
                let current = age(&entry.headers, entry.stored_epoch)
                    .saturating_add(now.saturating_sub(entry.stored_epoch));
                current < limit
            });
            if controls_ok && !refresh && if_range_ok && age_ok && entry.fresh() {
                let entry = entry.clone();
                if key.range.is_some() {
                    g.range_hits += 1;
                }
                g.hits += 1;
                drop(g);
                return CacheLookup::Fresh(entry.into_response());
            }
            let validate = key.if_range.is_none()
                && entry.status != 206
                && (entry.etag.is_some() || entry.last_modified.is_some());
            if controls_ok && if_range_ok && (allow_stale || validate) {
                return CacheLookup::Stale {
                    if_none_match: validate.then(|| entry.etag.clone()).flatten(),
                    if_modified_since: validate
                        .then(|| entry.last_modified.clone())
                        .flatten(),
                    entry: entry.clone(),
                };
            }
        }
        g.misses += 1;
        CacheLookup::Miss
    }

    pub fn store(&self, url: &str, resp: &HttpResponse) {
        let _ = self.save(&Key::new(url, "", &[]), resp);
    }

    fn save(&self, key: &Key, resp: &HttpResponse) -> bool {
        let cc = directives(&resp.headers);
        if cc.no_store {
            self.invalidate_key(key);
            return false;
        }
        let vary_fields = key.effective_vary(&resp.headers, &cc);
        let variant_name = key.variant_name(&vary_fields);
        let entry = CacheEntry::from_response(key, resp, &cc);
        let durable = key.durable(resp, &cc) && self.inner.lock().is_ok_and(|g| g.disk.is_some());
        let record = entry
            .as_ref()
            .filter(|_| durable)
            .and_then(|e| disk::encode(key, &variant_name, &vary_fields, e));

        let stored = entry.is_some();
        let (write_plan, mut stale_paths) = {
            let Ok(mut g) = self.inner.lock() else {
                return false;
            };
            if g.removals.removed(key.created, |s| {
                in_scope(&key.name, scope_hash(s).as_deref())
            }) {
                return false;
            }
            let mut stale = if let Some(e) = entry {
                g.remember(
                    &key.name,
                    &key.slot_prefix,
                    &variant_name,
                    &vary_fields,
                    e,
                    true,
                )
            } else {
                // Replacement is uncacheable (e.g. `Vary: *`, non-cacheable status,
                // or `Set-Cookie`): discard the previously selected variant for this
                // request so a superseded representation cannot continue serving hits.
                let mut paths = Vec::new();
                let prev_variant = g
                    .vary_map
                    .get(&key.name)
                    .map(|v| key.variant_name(&v.fields))
                    .unwrap_or_else(|| key.name.clone());
                if let Some(p) = g.discard_variant(&prev_variant) {
                    paths.push(p);
                }
                if variant_name != prev_variant
                    && let Some(p) = g.discard_variant(&variant_name)
                {
                    paths.push(p);
                }
                if !key.slot_prefix.starts_with('r') && varies(&resp.headers, "*") {
                    let old_ram = g
                        .entries
                        .keys()
                        .filter(|k| k.starts_with(&key.slot_prefix))
                        .cloned()
                        .collect::<Vec<_>>();
                    for old in old_ram {
                        g.forget(&old);
                    }
                    g.vary_map.remove(&key.name);
                    if let Some(disk) = &mut g.disk {
                        paths.extend(disk.forget_slot_except(&key.slot_prefix, ""));
                    }
                } else if !g.entries.keys().any(|k| k.starts_with(&key.slot_prefix))
                    && g.disk
                        .as_ref()
                        .is_none_or(|d| d.slot_count(&key.slot_prefix) == 0)
                {
                    g.vary_map.remove(&key.name);
                }
                paths
            };
            if let Some(disk) = &mut g.disk {
                if let Some(rec) = record {
                    let ticket = disk.begin_write(&variant_name);
                    (Some((ticket, rec)), stale)
                } else {
                    if let Some(p) = disk.forget_detached(&variant_name) {
                        stale.push(p);
                    }
                    (None, stale)
                }
            } else {
                (None, stale)
            }
        };

        // Release `self.inner` Mutex BEFORE all synchronous disk I/O!
        self.remove_detached(std::mem::take(&mut stale_paths));
        if let Some((ticket, rec)) = write_plan {
            let record_len = rec.len();
            let tmp = match ticket.write_temp(&rec) {
                Ok(tmp) => tmp,
                Err(_) => {
                    let cleanup = self
                        .inner
                        .lock()
                        .ok()
                        .and_then(|mut g| {
                            g.disk
                                .as_mut()
                                .map(|d| d.finish_write(ticket, record_len, false, false))
                        })
                        .unwrap_or_default();
                    self.remove_detached(cleanup);
                    return stored;
                }
            };
            // Serialize validation + atomic rename + commit per variant stripe
            // so a paused older writer can never overwrite a newer publication,
            // while keeping `self.inner` completely unlocked during `fs::rename`.
            let _stripe_guard = self.publish[publish_stripe(&ticket.name)]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let still_valid = self.inner.lock().is_ok_and(|g| {
                !g.removals.removed(key.created, |s| {
                    in_scope(&key.name, scope_hash(s).as_deref())
                }) && g.disk.as_ref().is_some_and(|d| d.is_write_current(&ticket))
            });
            if !still_valid {
                drop(_stripe_guard);
                let _ = std::fs::remove_file(&tmp);
                return stored;
            }
            let rename_ok = std::fs::rename(&tmp, &ticket.path).is_ok();
            if !rename_ok {
                let _ = std::fs::remove_file(&tmp);
            }
            let cleanup = self
                .inner
                .lock()
                .ok()
                .and_then(|mut g| {
                    let removed = g.removals.removed(key.created, |s| {
                        in_scope(&key.name, scope_hash(s).as_deref())
                    });
                    g.disk
                        .as_mut()
                        .map(|d| d.finish_write(ticket, record_len, rename_ok, removed))
                })
                .unwrap_or_default();
            drop(_stripe_guard);
            self.remove_detached(cleanup);
        }
        stored
    }
    pub fn revalidate_304(
        &self,
        url: &str,
        stale: CacheEntry,
        resp: &HttpResponse,
    ) -> HttpResponse {
        self.refresh(&Key::new(url, "", &[]), stale, resp)
    }
    fn refresh(&self, key: &Key, stale: CacheEntry, resp: &HttpResponse) -> HttpResponse {
        let mut result = stale.into_response();
        // Replace a whole field name at once. Repeated CSP fields carry
        // independent policies, and must never collapse to the last one.
        let replacements = resp
            .headers
            .iter()
            .filter(|(k, _)| {
                end_to_end(k)
                    && !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "content-length" | "content-range" | "content-encoding"
                    )
            })
            .cloned()
            .collect::<Vec<_>>();
        let has_date = replacements
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("date"));
        result.headers.retain(|(k, _)| {
            end_to_end(k) && !k.eq_ignore_ascii_case("age")
                // A 304 without Date must not inherit the Date of the old
                // representation, or its freshly granted max-age would be
                // consumed by the old apparent age.
                && !(!has_date && k.eq_ignore_ascii_case("date"))
                && !replacements
                    .iter()
                    .any(|(other, _)| other.eq_ignore_ascii_case(k))
        });
        result.headers.extend(replacements);
        result.csp = CspPolicy::from_headers(&result.headers);
        result.nosniff = nosniff(&result.headers);
        result.tls_info.clone_from(&resp.tls_info);
        result.version = resp.version;
        result.final_url = resp.final_url.clone();
        result.duration_ms = resp.duration_ms;
        result.timing = resp.timing;
        if let Ok(mut g) = self.inner.lock() {
            g.revalidations += 1;
        }
        if resp.header("set-cookie").is_some()
            || resp.header("set-cookie2").is_some()
            || resp.header("clear-site-data").is_some()
            || (key.controls && varies_on_controls(&result.headers))
            || varies_on_validators(&result.headers)
        {
            self.invalidate_key(key);
        } else {
            let _ = self.save(key, &result);
        }
        result
    }
}

impl HttpClient {
    fn cached_head(&self, req: &HttpRequest, mode: CacheMode) -> Option<HttpResponse> {
        if req.bypass_cache
            || matches!(
                mode,
                CacheMode::Reload | CacheMode::NoStore | CacheMode::NoCache
            )
        {
            return None;
        }
        let fields = self.request_fields(req).ok()?;
        let cc = directives(&fields);
        if cc.no_store || cc.no_cache || cc.max_age == Some(0) {
            return None;
        }
        if fields.iter().any(|(k, _)| {
            let k = k.to_ascii_lowercase();
            k == "range"
                || (k.starts_with("if-") && k != "if-range")
                || matches!(k.as_str(), "authorization" | "proxy-authorization")
        }) {
            return None;
        }
        let site = self.cookies.for_request(req).partition_key(&req.url);
        let key = Key::request(req, &site, &fields, Instant::now(), false);
        match self.cache.find_constrained(&key, false, cc.max_age, false) {
            CacheLookup::Fresh(mut resp) => {
                resp.body.clear();
                resp.encoded_body_size = 0;
                resp.final_url = req.url.clone();
                Some(resp)
            }
            _ => None,
        }
    }
    pub(crate) fn send_single(
        &self,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<HttpResponse, String> {
        if req.url.blocked_port() {
            return Err("SecurityError: blocked request port".into());
        }
        let mode = req.cache_mode;
        // Cache retrieval is an actual request phase. A real transport
        // overwrites this stamp immediately before sending its headers.
        req.clock.request();
        let only = mode == CacheMode::OnlyIfCached;
        let miss = || "Fetch: no matching cached response".to_string();
        if only && (!req.same_origin_only || req.bypass_cache) {
            return Err(miss());
        }
        if req.method != "GET" || req.body.is_some() || self.force_version.is_some() {
            if req.method == "HEAD"
                && req.body.is_none()
                && self.force_version.is_none()
                && let Some(resp) = self.cached_head(req, mode)
            {
                return Ok(resp);
            }
            if only {
                return Err(miss());
            }
            let resp = self.send_uncached(req, start)?;
            if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS" | "TRACE")
                && (200..400).contains(&resp.status)
            {
                let url = req.url.to_string();
                let site = self.cookies.for_request(req).partition_key(&req.url);
                let partition = Key::new(&url, &site, &[]).partition;
                self.cache.invalidate_partition(&url, &partition);
                for header in ["location", "content-location"] {
                    if let Some(value) = resp.header(header)
                        && let Ok(next) = Url::parse_web(value, Some(&req.url))
                        && next.same_origin(&req.url)
                    {
                        self.cache
                            .invalidate_partition(&next.to_string(), &partition);
                    }
                }
            }
            return Ok(resp);
        }
        let fields = self.request_fields(req)?;
        let cc = directives(&fields);
        let mut actual = req.clone();
        // Synthetic cache controls affect the exchange, not the cache
        // identity. A response that varies on one of them is not reusable
        // as a response to an ordinary request.
        let mut headers = fields.clone();
        let has = |k: &str| fields.iter().any(|(n, _)| n.eq_ignore_ascii_case(k));
        if matches!(mode, CacheMode::Reload | CacheMode::NoStore) {
            if !has("pragma") {
                headers.push(("Pragma".into(), "no-cache".into()))
            }
            if !has("cache-control") {
                headers.push(("Cache-Control".into(), "no-cache".into()))
            }
        } else if mode == CacheMode::NoCache && !has("cache-control") {
            headers.push(("Cache-Control".into(), "max-age=0".into()))
        }
        let generated = fields.len() != headers.len();
        let range_count = values(&fields, "range").count();
        let if_range_count = values(&fields, "if-range").count();
        if mode == CacheMode::NoStore
            || cc.no_store
            || fields.iter().any(|(k, _)| {
                let k = k.to_ascii_lowercase();
                (k.starts_with("if-") && k != "if-range")
                    || matches!(k.as_str(), "authorization" | "proxy-authorization")
            })
            || range_count > 1
            || if_range_count > 1
            || (if_range_count == 1 && range_count == 0)
        {
            if only {
                return Err(miss());
            }
            actual.prepared = Some(headers);
            return self.send_uncached(&actual, start);
        }
        // Freeze the headers once, so concurrent cookie changes cannot
        // cause the cache key and the actual request to disagree.
        let site = self.cookies.for_request(req).partition_key(&req.url);
        let key = Key::request(req, &site, &fields, start, generated);
        // Coalesce only ordinary buffered subresource loads. A waiter
        // repeats normal cache selection after the first response. Nothing
        // from a no-store, failed or non-matching response is forwarded.
        let _loading = if mode == CacheMode::Default
            && !req.is_top_level_nav
            && !req.bypass_cache
            && req.progress.is_none()
            && !key.controls
            && key.if_range.is_none()
        {
            self.cache.loading.enter(
                &key.name,
                self.read_timeout.min(Duration::from_secs(1)),
                || self.request_cancelled(req),
            )
        } else {
            None
        };
        if self.request_cancelled(req) {
            return Err("Request cancelled".into());
        }
        // History traversal may reuse a fresh navigation response which set
        // cookies. Keep that copy in RAM only, under the exact post-response
        // request context and a private tab/document identity. Never replay
        // Set-Cookie. Ordinary navigations and fetches cannot access this key.
        let history = |headers: &HeaderList| {
            req.history_entry.map(|(tab, doc, _)| {
                let mut k = Key::new(&key.url, &format!("{site}\0{tab}\0{doc}"), headers);
                k.created = start;
                k.history = true;
                k.sensitive = true;
                k
            })
        };
        if req.history_entry.is_some_and(|(_, _, back)| back)
            && !req.bypass_cache
            && !matches!(
                mode,
                CacheMode::Reload | CacheMode::NoStore | CacheMode::NoCache
            )
            && !cc.no_cache
            && cc.max_age != Some(0)
            && let Some(k) = history(&fields)
            && let CacheLookup::Fresh(mut resp) =
                self.cache.find_constrained(&k, false, cc.max_age, false)
        {
            resp.final_url = req.url.clone();
            return Ok(resp);
        }
        let mut candidate = None;
        if !req.bypass_cache && mode != CacheMode::Reload {
            match self.cache.find_constrained(
                &key,
                mode == CacheMode::NoCache || cc.no_cache || cc.max_age == Some(0),
                cc.max_age,
                true,
            ) {
                CacheLookup::Fresh(mut resp) => {
                    resp.final_url = req.url.clone();
                    return Ok(resp);
                }
                CacheLookup::Stale {
                    entry,
                    if_none_match,
                    if_modified_since,
                } => {
                    if matches!(mode, CacheMode::ForceCache | CacheMode::OnlyIfCached)
                        && !entry.must_revalidate
                        && !cc.no_cache
                        && cc.max_age != Some(0)
                        && !values(&entry.headers, "cache-control").any(|v| {
                            v.split(',')
                                .any(|x| x.trim().eq_ignore_ascii_case("must-revalidate"))
                        })
                    {
                        let mut resp = entry.into_response();
                        resp.final_url = req.url.clone();
                        self.cache.record_hit(key.range.is_some());
                        return Ok(resp);
                    }
                    let mut conditional = false;
                    for (k, v) in [
                        ("If-None-Match", if_none_match),
                        ("If-Modified-Since", if_modified_since),
                    ] {
                        if let Some(value) = v
                            && crate::is_valid_header_value(&value)
                        {
                            headers.push((k.into(), value));
                            conditional = true;
                        }
                    }
                    if conditional {
                        candidate = Some(entry);
                    } else {
                        self.cache.record_miss();
                    }
                }
                CacheLookup::Miss => {}
            }
        }
        if only {
            return Err(miss());
        }
        actual.prepared = Some(headers);
        let resp = self.send_uncached(&actual, start)?;
        if resp.status == 304
            && let Some(entry) = candidate
        {
            if let (Some(old), Some(new)) = (&entry.etag, resp.header("etag"))
                && old.trim_start_matches("W/") != new.trim_start_matches("W/")
            {
                self.cache.invalidate_key(&key);
                return Err("Revalidation ETag changed without a body".into());
            }
            return Ok(self.cache.refresh(&key, entry, &resp));
        }
        if (varies_on_controls(&resp.headers) && key.controls)
            || varies_on_validators(&resp.headers)
        {
            self.cache.invalidate_key(&key);
            return Ok(resp);
        }
        if key.range.is_some() && resp.status == 200 {
            self.cache.invalidate_key(&key);
            return Ok(resp);
        }
        let cacheable = matches!(
            resp.status,
            200 | 203 | 204 | 206 | 300 | 301 | 302 | 303 | 307 | 308 | 404 | 410
        );
        let skip = actual.progress.as_ref().is_some_and(|p| p.skip_cache());
        let verified = crate::verify_integrity(&req.integrity, &resp.body);
        if cacheable && !skip && verified {
            let stored = self.cache.save(&key, &resp);
            if !stored && matches!(resp.status, 404 | 410) {
                self.cache.invalidate_key(&key);
            }
            if req.history_entry.is_some()
                && resp.status == 200
                && resp.header("set-cookie").is_some()
                && !values(&resp.headers, "vary").any(|v| {
                    v.split(',')
                        .any(|s| s.trim().eq_ignore_ascii_case("cookie"))
                })
                && let Some(k) = history(&self.request_fields(req)?)
            {
                let _ = self.cache.save(&k, &resp);
            }
        } else if matches!(resp.status, 301 | 302 | 303 | 307 | 308 | 404 | 410)
            || directives(&resp.headers).no_store
        {
            self.cache.invalidate_key(&key);
        } else if cacheable && skip && verified {
            self.cache.discard_key(&key);
        }
        Ok(resp)
    }
}
#[cfg(test)]
mod tests;
