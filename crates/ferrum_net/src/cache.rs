//! Bounded private HTTP cache. Cache lookups occur after request policy,
//! CORS preflight and cookie selection. A hit still passes through CORS
//! filtering, content policy and integrity verification.
mod disk;
use crate::CacheMode;
use crate::{SiteDataScope, site_data::Removals};
mod ranges;
use crate::cookie::{now_epoch_secs, parse_http_date_epoch};
use crate::{CspPolicy, HttpClient, HttpRequest, HttpResponse, Sha2, Url};
pub use ranges::ByteRange;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

#[derive(Default)]
struct CacheInner {
    entries: HashMap<String, CacheEntry>,
    removals: Removals,
    sizes: [usize; 2],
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
}

struct Key {
    created: Instant,
    name: String,
    url: String,
    partition: String,
    range: Option<String>,
    if_range: Option<String>,
    sensitive: bool,
    history: bool,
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
impl Key {
    fn new(url: &str, site: &str, fields: &[(String, String)]) -> Self {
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
        let mut sensitive = false;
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
            if matches!(
                name.as_str(),
                "cookie" | "authorization" | "proxy-authorization"
            ) {
                sensitive = true;
            }
            add(&name);
            add(value);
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
            controls,
        }
    }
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
            | "set-cookie"
            | "set-cookie2"
            | "clear-site-data"
    )
}

impl CacheEntry {
    fn from_response(key: &Key, resp: &HttpResponse, cc: &Directives) -> Option<Self> {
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
            || resp.header("set-cookie").is_some() && !key.history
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
        let must_revalidate = cc.no_cache;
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
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("age"));
        headers.push(("Age".into(), current.to_string()));
        HttpResponse {
            final_url,
            status: self.status,
            reason: self.reason,
            csp: CspPolicy::from_headers(&headers),
            nosniff: nosniff(&headers),
            headers,
            body: self.body,
            duration_ms: 0,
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
            self.sizes[(previous.status == 206) as usize] -= previous.size();
        }
    }
    fn remember(&mut self, name: String, mut entry: CacheEntry) {
        self.forget(&name);
        self.seq += 1;
        entry.last_access_seq = self.seq;
        let group = (entry.status == 206) as usize;
        let status = entry.status;
        self.sizes[group] += entry.size();
        self.entries.insert(name, entry);
        while self.sizes[group] > RAM[group].bytes
            || self.entries.values().filter(|e| e.status == status).count() > RAM[group].entries
        {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(_, e)| e.status == status)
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
            g.forget(&key.name);
            if let Some(disk) = &mut g.disk {
                disk.forget(&key.name);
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
        if !key.sensitive
            && !g.entries.contains_key(&key.name)
            && let Some(disk) = &mut g.disk
            && let Some(e) = disk.read(key)
        {
            g.remember(key.name.clone(), e);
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
    pub fn store(&self, url: &str, resp: &HttpResponse) {
        let _ = self.save(&Key::new(url, "", &[]), resp);
    }
    fn save(&self, key: &Key, resp: &HttpResponse) -> bool {
        let cc = directives(&resp.headers);
        if cc.no_store {
            self.invalidate_key(key);
            return false;
        }
        let entry = CacheEntry::from_response(key, resp, &cc);
        let durable =
            !cc.private && !key.sensitive && self.inner.lock().is_ok_and(|g| g.disk.is_some());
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
        let stored = entry.is_some();
        if let Some(e) = entry {
            g.remember(key.name.clone(), e);
        } else {
            g.forget(&key.name);
        }
        if let Some(disk) = &mut g.disk {
            if let Some(record) = record {
                disk.write(key, &record);
            } else {
                disk.forget(&key.name);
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
            !k.eq_ignore_ascii_case("age")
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
        if let Ok(mut g) = self.inner.lock() {
            g.revalidations += 1;
        }
        if resp.header("set-cookie").is_some() {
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
        let key = Key::new(&req.url.to_string(), &site, &fields);
        match self.cache.find_constrained(&key, false, cc.max_age, false) {
            CacheLookup::Fresh(mut resp) => {
                resp.body.clear();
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
        let mut key = Key::new(&req.url.to_string(), &site, &fields);
        key.created = start;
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
        if varies_on_controls(&resp.headers) && (generated || key.controls) {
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
        } else if skip && verified {
            self.cache.discard_key(&key);
        }
        Ok(resp)
    }
}
#[cfg(test)]
mod tests;
