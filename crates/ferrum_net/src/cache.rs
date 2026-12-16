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

struct AssetVariant {
    name: String,
    credentialed: bool,
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<String, CacheEntry>,
    /// Maps a static asset to the most recent candidate for a conditional
    /// request. Neither the keys nor the values contain raw cookie data.
    validators: HashMap<String, AssetVariant>,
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

#[derive(Clone, Default)]
pub struct HttpCache {
    pub(crate) preflight:crate::web_request::preflight::Cache,
    inner: Arc<Mutex<CacheInner>>,
    loading: crate::flights::Flights,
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
    name: String,
    url: String,
    partition: String,
    range: Option<String>,
    if_range: Option<String>,
    sensitive: bool,
    history: bool,
    /// A cookie-bearing static element may qualify for private disk storage.
    /// Its full Cookie header remains in the digest, never the record.
    asset: Option<StaticAsset>,
    validator_key: Option<String>,
    anonymous_name: Option<String>,
    /// Secondary identity used only when the server selects on Referer.
    by_referer: Option<Box<Key>>,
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
        Self::build(url, site, fields, false)
    }
    fn build<'a>(
        url: &str,
        site: &str,
        fields: impl IntoIterator<Item = &'a (String, String)>,
        share_referer: bool,
    ) -> Self {
        let url = cache_url(url);
        let mut bytes = Vec::new();
        let mut add = |s: &str| {
            bytes.extend_from_slice(&(s.len() as u64).to_le_bytes());
            bytes.extend_from_slice(s.as_bytes());
        };
        add(url);
        add(site);
        // Key by the complete set of effective request headers. This is
        // conservative for Vary, including repeated header fields. Cache
        // controls (`Cache-Control`, `Pragma`) are handled separately: they
        // must be able to validate or reload an existing entry without
        // creating a disjoint cache identity.
        let mut range = None;
        let mut if_range = None;
        let mut sensitive = credential_query(url);
        let mut controls = false;
        for (name, value) in fields {
            let name = name.to_ascii_lowercase();
            if name == "if-range" {
                if_range = Some(value.trim().to_owned());
                continue;
            }
            if matches!(name.as_str(), "cache-control" | "pragma") {
                controls = true;
                continue;
            }
            if name == "range" {
                range = Some(value.to_owned());
            }
            if name == "cookie" || credential_header(&name) {
                sensitive = true;
            }
            add(&name);
            // This sentinel cannot occur in a validated HTTP field.
            if share_referer && name == "referer" {
                add("\0same-origin");
            } else {
                add(value);
            }
        }
        let group = if range.is_some() { "r" } else { "o" };
        let partition = partition_hash(site, url);
        let name = format!(
            "{group}-{}-{}-{}.frc",
            fingerprint(url),
            partition,
            hex(&Sha2::Sha256.hash(&bytes))
        );
        Self {
            created: Instant::now(),
            name,
            url: url.to_owned(),
            partition,
            range,
            if_range,
            sensitive,
            history: false,
            asset: None,
            validator_key: None,
            anonymous_name: None,
            by_referer: None,
            controls,
        }
    }

    fn request(
        req: &HttpRequest,
        site: &str,
        fields: &HeaderList,
        start: Instant,
        generated_controls: bool,
    ) -> Self {
        let url = req.url.to_string();
        // Fields generated by the browser have a deterministic order. For
        // multiple caller fields, normalize distinct names while preserving
        // the exact order of repeated values (including Cookie pairs).
        let mut ordered;
        let fields = if req
            .headers
            .iter()
            .filter(|(name, _)| {
                !["cache-control", "pragma", "if-range"]
                    .iter()
                    .any(|n| name.eq_ignore_ascii_case(n))
            })
            .take(2)
            .count()
            > 1
        {
            ordered = fields.clone();
            ordered.sort_by_cached_key(|(name, _)| name.to_ascii_lowercase());
            &ordered
        } else {
            fields
        };
        let mut exact = Self::new(&url, site, fields);
        exact.created = start;
        exact.controls |= generated_controls;
        if req.is_top_level_nav
            || req.embedding.is_some()
            || !req
                .initiator_url
                .as_ref()
                .is_some_and(|u| u.same_origin(&req.url))
        {
            return exact;
        }
        if exact.range.is_none()
            && (req.url.is_https() || req.url.is_loopback())
            && req.url.query.is_none()
            && !req.url.path.contains([';', '%'])
            && !fields.iter().any(|(k, _)| credential_header(k))
        {
            let ext = req
                .url
                .path
                .rsplit_once('.')
                .map(|(_, ext)| ext)
                .unwrap_or("");
            exact.asset = match (req.resource.as_ref().map(|r| r.kind), ext) {
                (Some(ResourceKind::Style), "css") => Some(StaticAsset::Style),
                (Some(ResourceKind::Script), "js" | "mjs") => Some(StaticAsset::Script),
                (
                    Some(ResourceKind::Image),
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "svg" | "ico",
                ) => Some(StaticAsset::Image),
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
        // A path change in the referring page need not duplicate all of
        // its scripts and styles. Retain every other effective field, the
        // entire partition, and the distinction from a missing Referer.
        let share = req
            .referrer
            .as_ref()
            .is_some_and(|u| u.same_origin(&req.url))
            && values(fields, "referer").count() == 1;
        let mut key = if share {
            let mut shared = Self::build(&url, site, fields, true);
            shared.created = start;
            shared.controls = exact.controls;
            shared.asset = exact.asset;
            shared.by_referer = Some(Box::new(exact));
            shared
        } else {
            exact
        };
        if key.asset.is_some() {
            // One slot for rotating Cookie values, distinct from the
            // anonymous file and every valid header value. The full digest
            // (including the exact Cookie) remains inside each disk record.
            let marker = ("cookie".to_owned(), "\0credentialed-asset".to_owned());
            let anonymous = fields
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("cookie"));
            if key.sensitive {
                key.anonymous_name = Some(Self::build(&url, site, anonymous.clone(), share).name);
            }
            let projected = anonymous.chain([&marker]);
            key.validator_key = Some(Self::build(&url, site, projected, share).name);
        }
        key
    }

    fn disk_candidate(&self) -> bool {
        !self.sensitive || self.asset.is_some()
    }
    fn disk_name(&self) -> &str {
        if self.sensitive
            && let Some(slot) = &self.validator_key
        {
            return slot;
        }
        &self.name
    }

    fn durable(&self, resp: &HttpResponse, cc: &Directives) -> bool {
        if cc.private || cc.no_store || self.history {
            return false;
        }
        !self.sensitive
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
        self.validator_key.is_some()
            && !cc.no_cache
            && cc.max_age.is_some_and(|age| age > 0)
            && self.asset_headers(status, headers, cc)
            && !varies(headers, "referer")
            && !varies_on_controls(headers)
            && !varies_on_validators(headers)
            && reliable_validator(headers)
    }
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
    fn invalidate_url(&mut self, url: &str, partition: Option<&str>) {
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
        if let Some(disk) = &mut self.disk {
            disk.invalidate(&fingerprint(url), partition);
        }
    }
    fn forget(&mut self, name: &str) {
        if let Some(previous) = self.entries.remove(name) {
            self.validators.retain(|_, source| source.name != name);
            let group = (previous.status == 206) as usize;
            self.sizes[group] -= previous.size();
            self.counts[group] -= 1;
        }
    }
    fn discard(&mut self, key: &Key) {
        self.forget(&key.name);
        if let Some(disk) = &mut self.disk {
            disk.forget(key.disk_name());
        }
    }
    fn remember(&mut self, key: &Key, mut entry: CacheEntry, eligible: bool) {
        self.forget(&key.name);
        if let Some(slot) = key.validator_key.as_ref().filter(|_| eligible) {
            // A 304 under a new Cookie replaces the old credentialed copy.
            // An anonymous representation stays independent. Vary: Cookie,
            // private and non-static responses never enter this index.
            if key.sensitive
                && let Some(old) = self.validators.remove(slot)
                && old.credentialed
            {
                self.forget(&old.name);
            }
            self.validators
                .entry(slot.clone())
                .or_insert_with(|| AssetVariant {
                    name: key.name.clone(),
                    credentialed: key.sensitive,
                });
        }
        self.seq += 1;
        entry.last_access_seq = self.seq;
        let group = (entry.status == 206) as usize;
        self.sizes[group] += entry.size();
        self.counts[group] += 1;
        self.entries.insert(key.name.clone(), entry);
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
            preflight:Default::default(),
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
        }
        ok
    }
    pub fn invalidate(&self, url: &str) {
        let url = cache_url(url);
        if let Ok(mut g) = self.inner.lock() {
            g.invalidate_url(url, None);
        }
    }
    fn invalidate_key(&self, key: &Key) {
        if let Ok(mut g) = self.inner.lock() {
            g.invalidate_url(&key.url, Some(&key.partition));
        }
    }
    fn discard_key(&self, key: &Key) {
        if let Ok(mut g) = self.inner.lock() {
            g.discard(key);
            if let Some(exact) = &key.by_referer {
                g.discard(exact);
            }
        }
    }
    fn invalidate_partition(&self, url: &str, partition: &str) {
        let url = cache_url(url);
        if let Ok(mut g) = self.inner.lock() {
            g.invalidate_url(url, Some(partition));
        }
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
        let key = if let Some(exact) = &key.by_referer
            && !g.entries.contains_key(&key.name)
            && !g
                .disk
                .as_ref()
                .is_some_and(|disk| disk.contains(key.disk_name()))
        {
            exact.as_ref()
        } else {
            key
        };
        let other_cookie = key.sensitive
            && key
                .validator_key
                .as_ref()
                .and_then(|slot| g.validators.get(slot))
                .is_some_and(|v| v.credentialed && v.name != key.name);
        if key.disk_candidate()
            && !other_cookie
            && !g.entries.contains_key(&key.name)
            && let Some(disk) = &mut g.disk
            && let Some(ticket) = disk.start_read(key)
        {
            drop(g);
            let result = ticket.read(key);
            let Ok(locked) = self.inner.lock() else {
                return CacheLookup::Miss;
            };
            g = locked;
            // A clear, eviction or replacement during I/O wins, even when
            // the replacement happens to have the same size and timestamp.
            if !g.entries.contains_key(&key.name)
                && g.disk
                    .as_ref()
                    .is_some_and(|disk| disk.current(key, &ticket))
            {
                if let Some(entry) = result {
                    g.remember(key, entry, key.sensitive);
                } else if key.disk_name() == key.name {
                    // A credentialed slot may contain another Cookie's
                    // perfectly valid record. A miss must not delete it.
                    g.discard(key);
                }
            }
        }
        g.seq += 1;
        let seq = g.seq;
        if let Some(entry) = g.entries.get_mut(&key.name) {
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
    /// Changing a Cookie must always require a new request. Only a normal
    /// same-origin static load may send a previously observed validator.
    /// A different body is never returned without a matching 304, and an
    /// anonymous request never inherits a credentialed validator.
    fn validation_candidate(&self, key: &Key) -> Option<CacheEntry> {
        if !key.sensitive {
            return None;
        }
        let slot = key.validator_key.as_ref()?;
        let eligible = |e: &CacheEntry| {
            let now = now_epoch_secs();
            e.url == key.url
                && e.stored_epoch <= now
                && now < e.expires_epoch
                && key.may_validate_asset(e.status, &e.headers, &directives(&e.headers))
        };
        {
            let g = self.inner.lock().ok()?;
            if let Some(source) = g.validators.get(slot)
                && source.name != key.name
                && let Some(entry) = g.entries.get(&source.name)
                && eligible(entry)
            {
                return Some(entry.clone());
            }
            g.disk.as_ref()?;
        }
        // After a restart there is no RAM index. A credentialed slot must
        // prove its cookie-independent identity inside the checksum. An
        // anonymous file must match the complete no-Cookie digest instead.
        // This path never publishes a local hit, even in offline mode.
        let mut anonymous = key.clone();
        anonymous.name = key.anonymous_name.clone()?;
        anonymous.sensitive = false;
        for source in [key, &anonymous] {
            let ticket = self.inner.lock().ok()?.disk.as_mut()?.start_read(source);
            let Some(ticket) = ticket else { continue };
            let result = if source.sensitive {
                ticket.read_variant(source)
            } else {
                ticket.read(source)
            };
            if let Some(entry) = result
                && eligible(&entry)
                && self
                    .inner
                    .lock()
                    .ok()?
                    .disk
                    .as_ref()?
                    .current(source, &ticket)
            {
                return Some(entry);
            }
        }
        None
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
        let (key, other) = match &key.by_referer {
            Some(exact) if varies(&resp.headers, "referer") => (exact.as_ref(), Some(key)),
            Some(exact) => (key, Some(exact.as_ref())),
            None => (key, None),
        };
        let entry = CacheEntry::from_response(key, resp, &cc);
        let asset = key.validator_key.is_some()
            && key.cacheable_asset(resp, &cc)
            && !varies(&resp.headers, "referer");
        let durable = key.durable(resp, &cc) && self.inner.lock().is_ok_and(|g| g.disk.is_some());
        let record = entry
            .as_ref()
            .filter(|_| durable)
            .and_then(|e| disk::encode(key, e));
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        if g.removals.removed(key.created, |s| {
            in_scope(&key.name, scope_hash(s).as_deref())
        }) {
            return false;
        }
        if let Some(other) = other {
            g.discard(other);
        }
        let stored = entry.is_some();
        if let Some(e) = entry {
            g.remember(key, e, asset);
        } else {
            g.forget(&key.name);
        }
        if let Some(disk) = &mut g.disk {
            if let Some(record) = record {
                disk.write(key, &record);
            } else {
                disk.forget(key.disk_name());
            }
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
            let exact = key.by_referer.as_deref().unwrap_or(&key);
            self.cache.loading.enter(
                &exact.name,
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
        let mut changed_cookie = false;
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
                CacheLookup::Miss => {
                    if mode == CacheMode::Default
                        && !key.controls
                        && let Some(entry) = self.cache.validation_candidate(&key)
                    {
                        if let Some(tag) = entry.etag.as_deref().filter(|s| ranges::strong_etag(s))
                        {
                            headers.push(("If-None-Match".into(), tag.to_owned()));
                        } else if let Some(date) = entry.last_modified.as_deref()
                            && parse_http_date_epoch(date).is_some()
                        {
                            headers.push(("If-Modified-Since".into(), date.to_owned()));
                        }
                        changed_cookie = true;
                        candidate = Some(entry);
                    }
                }
            }
        }
        if only {
            return Err(miss());
        }
        actual.prepared = Some(headers);
        let mut resp = self.send_uncached(&actual, start)?;
        if resp.status == 304 && changed_cookie {
            let cc = directives(&resp.headers);
            let conflicts = candidate.as_ref().is_none_or(|entry| {
                let conflict = |name: &str| {
                    let mut new = values(&resp.headers, name);
                    new.next().is_some_and(|v| {
                        new.next().is_some() || values(&entry.headers, name).next() != Some(v)
                    })
                };
                conflict("etag")
                    || conflict("last-modified")
                    || conflict("content-type")
                    || conflict("content-encoding")
            });
            if cc.no_store
                || cc.private
                || varies(&resp.headers, "cookie")
                || varies(&resp.headers, "*")
                || varies(&resp.headers, "authorization")
                || varies(&resp.headers, "referer")
                || varies_on_controls(&resp.headers)
                || varies_on_validators(&resp.headers)
                || conflicts
                || resp.header("clear-site-data").is_some()
                || resp.header("content-disposition").is_some()
                || resp.header("content-range").is_some()
                || resp.header("set-cookie2").is_some()
            {
                // The server changed its selection or privacy policy. Ask
                // for a complete body before replacing any stored variant.
                if resp.header("set-cookie").is_some() {
                    self.cache.invalidate_key(&key);
                    return self.send_uncached(req, start);
                }
                actual.prepared = Some(fields);
                candidate = None;
                resp = self.send_uncached(&actual, start)?;
            }
        }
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
