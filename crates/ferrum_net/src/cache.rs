//! Bounded, adaptive, LZ4-compressed private HTTP cache with active-tab RAM
//! priority and background disk preloading.
//!
//! Cache lookups occur after request policy, CORS preflight and cookie
//! selection. A hit still passes through CORS filtering, content policy and
//! integrity verification.
mod budget;
mod disk;
mod ranges;

pub use budget::CacheBudgets;
use budget::MIB;
use crate::CacheMode;
use crate::cookie::{now_epoch_secs, parse_http_date_epoch};
use crate::{CspPolicy, HttpClient, HttpRequest, HttpResponse, ResourceKind, Sha2, Url};
use crate::{SiteDataScope, site_data::Removals};
pub use ranges::ByteRange;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

type HeaderList = Vec<(String, String)>;
pub(crate) const MAX_BODY: usize = 16 * MIB;
const MAX_META: usize = 256 * 1024;

const DEFAULT_PREFETCH_DEBOUNCE: Duration = Duration::from_millis(150);
const DEFAULT_INACTIVE_TRIM_DELAY: Duration = Duration::from_secs(12);
const DEFAULT_INACTIVE_IDLE_GRACE: Duration = Duration::from_secs(10);
const MAX_PREFETCH_ENTRIES_PER_SWITCH: usize = 512;
const MAX_WORKING_SET_PER_TAB: usize = 512;
const MAX_TRACKED_TABS: usize = 64;

/// Compact representation of a cached response body shared between RAM and disk
/// (`FRC8`). Using `Arc<[u8]>` keeps cache hits O(1) under the cache mutex and
/// lets background disk preloading install LZ4 bytes without recompression.
#[derive(Debug, Clone)]
pub(crate) enum StoredBody {
    Raw(Arc<[u8]>),
    Lz4 {
        compressed: Arc<[u8]>,
        raw_len: usize,
    },
}

impl StoredBody {
    pub(crate) fn from_slice(body: &[u8], status: u16, headers: &HeaderList) -> Self {
        if status != 206
            && crate::lz4::is_compressible_mime(values(headers, "content-type").next())
            && let Some(compressed) = crate::lz4::compress_if_worthwhile(body)
        {
            return Self::Lz4 {
                compressed: Arc::from(compressed),
                raw_len: body.len(),
            };
        }
        Self::Raw(Arc::from(body))
    }

    pub(crate) fn from_owned_raw(body: Vec<u8>, status: u16, headers: &HeaderList) -> Self {
        if status != 206
            && crate::lz4::is_compressible_mime(values(headers, "content-type").next())
            && let Some(compressed) = crate::lz4::compress_if_worthwhile(&body)
        {
            return Self::Lz4 {
                compressed: Arc::from(compressed),
                raw_len: body.len(),
            };
        }
        Self::Raw(Arc::from(body))
    }

    #[inline]
    pub(crate) fn stored_len(&self) -> usize {
        match self {
            Self::Raw(b) => b.len(),
            Self::Lz4 { compressed, .. } => compressed.len(),
        }
    }

    #[inline]
    pub(crate) fn raw_len(&self) -> usize {
        match self {
            Self::Raw(b) => b.len(),
            Self::Lz4 { raw_len, .. } => *raw_len,
        }
    }

    #[inline]
    pub(crate) fn stored_bytes(&self) -> &[u8] {
        match self {
            Self::Raw(b) => b,
            Self::Lz4 { compressed, .. } => compressed,
        }
    }

    #[inline]
    pub(crate) fn is_compressed(&self) -> bool {
        matches!(self, Self::Lz4 { .. })
    }

    pub(crate) fn decompress(&self) -> Result<Vec<u8>, &'static str> {
        match self {
            Self::Raw(b) => Ok(b.to_vec()),
            Self::Lz4 {
                compressed,
                raw_len,
            } => crate::lz4::decompress(compressed, *raw_len, MAX_BODY),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub url: String,
    pub(crate) base_name: String,
    pub(crate) partition: String,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub(crate) body: StoredBody,
    pub encoded_body_size: usize,
    pub stored_epoch: u64,
    pub expires_epoch: u64,
    pub must_revalidate: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_access_seq: u64,
    pub(crate) last_access_at: Instant,
    pub(crate) durable_on_disk: bool,
    pub(crate) from_disk: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CacheStats {
    pub entries: usize,
    /// Actual RAM footprint occupied by cached entries (compressed bodies + metadata).
    pub total_bytes: usize,
    /// Logical uncompressed RAM footprint equivalent before LZ4 compression.
    pub logical_bytes: usize,
    /// Number of RAM entries currently stored with LZ4 compression.
    pub compressed_entries: usize,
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
    pub memory_entry_limit: usize,
    pub disk_limit: usize,
    pub disk_entry_limit: usize,
    pub adaptive_limits: bool,
    pub active_tab_bytes: usize,
    pub active_tab_entries: usize,
    pub prefetched_entries: u64,
    pub prefetched_bytes: u64,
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

#[derive(Clone)]
struct WorkingEntry {
    url: String,
    partition: String,
    last_used: u64,
}

struct CacheInner {
    budgets: CacheBudgets,
    entries: HashMap<String, CacheEntry>,
    /// Bounded LRU index mapping a primary cache key (`Key::name`) to the
    /// sorted lowercase RFC 9111 `Vary` header names last observed for it.
    vary_map: HashMap<String, VaryEntry>,
    /// In-memory per-tab working set (`tab_id -> { variant_name -> WorkingEntry }`).
    /// Never serialized to disk; used for rapid background warming on tab switch.
    tab_working_sets: HashMap<u32, HashMap<String, WorkingEntry>>,
    removals: Removals,
    sizes: [usize; 2],
    logical_sizes: [usize; 2],
    counts: [usize; 2],
    compressed_count: usize,
    disk: Option<disk::Disk>,
    seq: u64,
    active_tab: Option<u32>,
    active_partition: Option<String>,
    focus_gen: u64,
    prefetch_debounce: Duration,
    inactive_trim_delay: Duration,
    inactive_idle_grace: Duration,
    hits: u64,
    revalidations: u64,
    misses: u64,
    range_hits: u64,
    mse_retained: usize,
    mse_appended: u64,
    prefetched_entries: u64,
    prefetched_bytes: u64,
}

impl Default for CacheInner {
    fn default() -> Self {
        Self::with_budgets(CacheBudgets::default_ram_only(), None)
    }
}

impl CacheInner {
    fn with_budgets(budgets: CacheBudgets, disk: Option<disk::Disk>) -> Self {
        Self {
            budgets,
            entries: HashMap::new(),
            vary_map: HashMap::new(),
            tab_working_sets: HashMap::new(),
            removals: Removals::default(),
            sizes: [0; 2],
            logical_sizes: [0; 2],
            counts: [0; 2],
            compressed_count: 0,
            disk,
            seq: 0,
            active_tab: None,
            active_partition: None,
            focus_gen: 0,
            prefetch_debounce: DEFAULT_PREFETCH_DEBOUNCE,
            inactive_trim_delay: DEFAULT_INACTIVE_TRIM_DELAY,
            inactive_idle_grace: DEFAULT_INACTIVE_IDLE_GRACE,
            hits: 0,
            revalidations: 0,
            misses: 0,
            range_hits: 0,
            mse_retained: 0,
            mse_appended: 0,
            prefetched_entries: 0,
            prefetched_bytes: 0,
        }
    }
}

struct PrefetchJob {
    focus_gen: u64,
    tab_id: u32,
    partition: String,
    run_at: Instant,
}

struct CoordinatorState {
    shutdown: bool,
    worker_started: bool,
    pending_prefetch: Option<PrefetchJob>,
    pending_trim_at: Option<Instant>,
}

struct PrefetchCoordinator {
    focus_gen: AtomicU64,
    shutdown_flag: AtomicBool,
    state: Mutex<CoordinatorState>,
    cvar: Condvar,
}

impl PrefetchCoordinator {
    fn new() -> Self {
        Self {
            focus_gen: AtomicU64::new(0),
            shutdown_flag: AtomicBool::new(false),
            state: Mutex::new(CoordinatorState {
                shutdown: false,
                worker_started: false,
                pending_prefetch: None,
                pending_trim_at: None,
            }),
            cvar: Condvar::new(),
        }
    }

    fn cancel_prefetch(&self, new_gen: u64) {
        self.focus_gen.store(new_gen, Ordering::Release);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_prefetch = None;
        self.cvar.notify_all();
    }
}

struct WorkerGuard {
    coordinator: Arc<PrefetchCoordinator>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.coordinator.shutdown_flag.store(true, Ordering::Release);
        let mut st = self
            .coordinator
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.shutdown = true;
        st.pending_prefetch = None;
        st.pending_trim_at = None;
        self.coordinator.cvar.notify_all();
    }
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
    coordinator: Arc<PrefetchCoordinator>,
    _worker_guard: Arc<WorkerGuard>,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::from_inner(CacheInner::default())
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
fn varies_on_controls(headers: &HeaderList) -> bool {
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
    fn from_response(
        key: &Key,
        resp: &HttpResponse,
        cc: &Directives,
    ) -> Option<Self> {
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
        let headers: HeaderList = resp
            .headers
            .iter()
            .filter(|(k, _)| end_to_end(k))
            .cloned()
            .collect();
        let body = StoredBody::from_slice(&resp.body, resp.status, &headers);
        Some(Self {
            url: key.url.clone(),
            base_name: key.name.clone(),
            partition: key.partition.clone(),
            status: resp.status,
            reason: resp.reason.clone(),
            headers,
            body,
            encoded_body_size: resp.encoded_body_size,
            stored_epoch: now,
            expires_epoch: now + ttl,
            must_revalidate,
            etag,
            last_modified,
            last_access_seq: 0,
            last_access_at: Instant::now(),
            durable_on_disk: false,
            from_disk: false,
        })
    }

    fn meta_overhead(&self) -> usize {
        self.url.len()
            + self
                .headers
                .iter()
                .map(|(k, v)| k.len() + v.len() + 48)
                .sum::<usize>()
            + 256
    }

    /// Actual RAM footprint (compressed body bytes + metadata).
    fn size(&self) -> usize {
        self.meta_overhead() + self.body.stored_len()
    }

    /// Logical uncompressed footprint (decoded body bytes + metadata).
    fn logical_size(&self) -> usize {
        self.meta_overhead() + self.body.raw_len()
    }

    fn fresh(&self) -> bool {
        let now = now_epoch_secs();
        !self.must_revalidate && now >= self.stored_epoch && self.expires_epoch > now
    }

    /// Materializes a potentially compressed body into `StoredBody::Raw` so
    /// subsequent `304 Not Modified` revalidation is guaranteed infallible.
    fn materialize_raw(mut self) -> Result<Self, &'static str> {
        if self.body.is_compressed() {
            let raw = self.body.decompress()?;
            self.body = StoredBody::Raw(Arc::from(raw));
        }
        Ok(self)
    }

    fn try_into_response(self, fallback_url: &str) -> Result<HttpResponse, &'static str> {
        let body = self.body.decompress()?;
        let url_str = if self.url.is_empty() {
            fallback_url
        } else {
            &self.url
        };
        let final_url =
            Url::parse(url_str).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
        let mut headers = self.headers;
        let current = age(&headers, self.stored_epoch)
            .saturating_add(now_epoch_secs().saturating_sub(self.stored_epoch));
        headers.retain(|(k, _)| end_to_end(k) && !k.eq_ignore_ascii_case("age"));
        headers.push(("Age".into(), current.to_string()));
        Ok(HttpResponse {
            final_url,
            status: self.status,
            reason: self.reason,
            csp: CspPolicy::from_headers(&headers),
            nosniff: nosniff(&headers),
            headers,
            body,
            encoded_body_size: self.encoded_body_size,
            duration_ms: 0,
            timing: Default::default(),
            from_cache: true,
            origin_tainted: false,
            version: None,
            tls_info: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn decoded_body(&self) -> Vec<u8> {
        self.body.decompress().expect("valid test cache body")
    }
}

fn nosniff(headers: &HeaderList) -> bool {
    values(headers, "x-content-type-options").any(|v| v.trim().eq_ignore_ascii_case("nosniff"))
}

#[inline]
fn update_min<'a>(slot: &mut Option<(u64, &'a str)>, seq: u64, name: &'a str) {
    if slot.is_none_or(|(best, _)| seq < best) {
        *slot = Some((seq, name));
    }
}

impl CacheInner {
    #[inline]
    fn is_active_entry(&self, entry: &CacheEntry) -> bool {
        self.active_partition
            .as_deref()
            .is_none_or(|part| entry.partition == part)
    }

    fn active_ram_usage(&self) -> (usize, usize) {
        let Some(part) = self.active_partition.as_deref() else {
            return (self.sizes[0] + self.sizes[1], self.counts[0] + self.counts[1]);
        };
        let mut bytes = 0usize;
        let mut count = 0usize;
        for e in self.entries.values() {
            if e.partition == part {
                bytes += e.size();
                count += 1;
            }
        }
        (bytes, count)
    }

    fn record_tab_working_set(
        &mut self,
        tab_id: u32,
        variant_name: &str,
        url: &str,
        partition: &str,
        used: u64,
    ) {
        if url.is_empty() {
            return;
        }
        if !self.tab_working_sets.contains_key(&tab_id)
            && self.tab_working_sets.len() >= MAX_TRACKED_TABS
            && let Some(oldest_tab) = self
                .tab_working_sets
                .iter()
                .min_by_key(|(_, map)| map.values().map(|w| w.last_used).max().unwrap_or(0))
                .map(|(&id, _)| id)
        {
            self.tab_working_sets.remove(&oldest_tab);
        }
        let set = self.tab_working_sets.entry(tab_id).or_default();
        if !set.contains_key(variant_name)
            && set.len() >= MAX_WORKING_SET_PER_TAB
            && let Some(victim) = set
                .iter()
                .min_by_key(|(_, w)| w.last_used)
                .map(|(k, _)| k.clone())
        {
            set.remove(&victim);
        }
        set.insert(
            variant_name.to_owned(),
            WorkingEntry {
                url: url.to_owned(),
                partition: partition.to_owned(),
                last_used: used,
            },
        );
    }

    fn invalidate_url(&mut self, url: &str, partition: Option<&str>) -> Vec<PathBuf> {
        let prefix = fingerprint(url);
        let victims = self
            .entries
            .iter()
            .filter(|(name, e)| {
                (e.url == url
                    || (e.url.is_empty() && name.get(2..).is_some_and(|r| r.starts_with(&prefix))))
                    && partition.is_none_or(|hash| in_scope(name, Some(hash)))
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
        for set in self.tab_working_sets.values_mut() {
            set.retain(|k, _| {
                !(k.get(2..).is_some_and(|rest| rest.starts_with(&prefix))
                    && partition.is_none_or(|hash| in_scope(k, Some(hash))))
            });
        }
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
            self.logical_sizes[group] -= previous.logical_size();
            self.counts[group] -= 1;
            if previous.body.is_compressed() {
                self.compressed_count -= 1;
            }
        }
    }

    fn discard_variant(&mut self, variant_name: &str) -> Option<PathBuf> {
        self.forget(variant_name);
        for set in self.tab_working_sets.values_mut() {
            set.remove(variant_name);
        }
        self.disk
            .as_mut()
            .and_then(|disk| disk.forget_detached(variant_name))
    }

    fn vary_limit(&self) -> usize {
        if self.disk.is_some() {
            self.budgets.disk_entries
        } else {
            self.budgets.memory_entries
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

    fn insert_vary(&mut self, base_name: &str, vary_fields: &[String], used: u64) {
        if vary_fields.is_empty() {
            return;
        }
        let limit = self.vary_limit();
        if !self.vary_map.contains_key(base_name)
            && self.vary_map.len() >= limit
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

    fn insert_ram_entry(&mut self, variant_name: &str, entry: CacheEntry) {
        self.forget(variant_name);
        let group = (entry.status == 206) as usize;
        self.sizes[group] += entry.size();
        self.logical_sizes[group] += entry.logical_size();
        self.counts[group] += 1;
        if entry.body.is_compressed() {
            self.compressed_count += 1;
        }
        self.entries.insert(variant_name.to_owned(), entry);
    }

    fn evict_to_budget(&mut self) {
        // 1. Enforce soft `206 Range` cap so media chunks cannot crowd out web assets.
        while self.sizes[1] > self.budgets.memory_range_bytes
            || self.counts[1] > self.budgets.memory_range_entries
        {
            let mut inactive_disk: Option<(u64, &str)> = None;
            let mut any_range: Option<(u64, &str)> = None;
            for (name, e) in &self.entries {
                if e.status != 206 {
                    continue;
                }
                if !self.is_active_entry(e) && e.durable_on_disk {
                    update_min(&mut inactive_disk, e.last_access_seq, name);
                }
                update_min(&mut any_range, e.last_access_seq, name);
            }
            let Some(victim) = inactive_disk.or(any_range).map(|(_, n)| n.to_owned()) else {
                break;
            };
            self.forget(&victim);
        }

        // 2. Enforce unified RAM budget with active-tab priority and 15% protected
        //    reserve for inactive RAM-only (`private`/`history`/background) entries.
        while self.sizes[0] + self.sizes[1] > self.budgets.memory_bytes
            || self.counts[0] + self.counts[1] > self.budgets.memory_entries
        {
            let mut tier1_inactive_disk: Option<(u64, &str)> = None;
            let mut tier2_inactive_ram_only: Option<(u64, &str)> = None;
            let mut tier3_active: Option<(u64, &str)> = None;
            let mut inactive_ram_only_bytes = 0usize;
            for (name, e) in &self.entries {
                if !self.is_active_entry(e) {
                    if e.durable_on_disk {
                        update_min(&mut tier1_inactive_disk, e.last_access_seq, name);
                    } else {
                        inactive_ram_only_bytes += e.size();
                        update_min(&mut tier2_inactive_ram_only, e.last_access_seq, name);
                    }
                } else {
                    update_min(&mut tier3_active, e.last_access_seq, name);
                }
            }
            let victim = if let Some((_, n)) = tier1_inactive_disk {
                Some(n.to_owned())
            } else if inactive_ram_only_bytes > self.budgets.memory_reserve_bytes
                && let Some((_, n)) = tier2_inactive_ram_only
            {
                Some(n.to_owned())
            } else if let Some((_, n)) = tier3_active {
                Some(n.to_owned())
            } else {
                tier2_inactive_ram_only.map(|(_, n)| n.to_owned())
            };
            let Some(victim) = victim else {
                break;
            };
            self.forget(&victim);
        }
    }

    /// Trims disk-backed entries belonging to inactive tabs after the configured
    /// switch delay, while preserving the protected 15% reserve for non-durable
    /// (`RAM-only`) entries and recently active background fetches.
    /// Returns `true` if any inactive disk-backed entries were kept because they
    /// were accessed within `idle_grace` (so the worker can retry once idle).
    fn trim_inactive_ram(&mut self, now: Instant, idle_grace: Duration) -> bool {
        if self.active_partition.is_none() || self.disk.is_none() {
            return false;
        }
        let mut to_evict = Vec::new();
        let mut has_busy_inactive = false;
        for (name, e) in &self.entries {
            if self.is_active_entry(e) || !e.durable_on_disk {
                continue;
            }
            if now.saturating_duration_since(e.last_access_at) < idle_grace {
                has_busy_inactive = true;
                continue;
            }
            to_evict.push(name.clone());
        }
        for name in to_evict {
            self.forget(&name);
        }

        // Also ensure inactive RAM-only entries stay within the 15% protected reserve.
        loop {
            let mut inactive_ram_only_bytes = 0usize;
            let mut oldest: Option<(u64, &str)> = None;
            for (name, e) in &self.entries {
                if !self.is_active_entry(e) && !e.durable_on_disk {
                    inactive_ram_only_bytes += e.size();
                    update_min(&mut oldest, e.last_access_seq, name);
                }
            }
            if inactive_ram_only_bytes <= self.budgets.memory_reserve_bytes {
                break;
            }
            let Some((_, victim)) = oldest else {
                break;
            };
            let victim = victim.to_owned();
            self.forget(&victim);
        }
        has_busy_inactive
    }

    fn install_prefetched(&mut self, decoded: disk::DecodedRecord) -> usize {
        self.seq += 1;
        let used = self.seq;
        let mut entry = decoded.entry;
        entry.last_access_seq = used;
        entry.last_access_at = Instant::now();
        entry.durable_on_disk = true;
        entry.from_disk = true;
        let installed_size = entry.size();
        if !decoded.vary_fields.is_empty() && !self.vary_map.contains_key(&decoded.base_name) {
            self.insert_vary(&decoded.base_name, &decoded.vary_fields, used);
        }
        self.insert_ram_entry(&decoded.variant_name, entry);
        self.prefetched_entries = self.prefetched_entries.saturating_add(1);
        self.prefetched_bytes = self.prefetched_bytes.saturating_add(installed_size as u64);
        self.evict_to_budget();
        installed_size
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
        self.seq += 1;
        let used = self.seq;
        if vary_fields.is_empty() {
            self.vary_map.remove(base_name);
        } else {
            self.insert_vary(base_name, vary_fields, used);
        }
        entry.last_access_seq = used;
        entry.last_access_at = Instant::now();
        self.insert_ram_entry(variant_name, entry);
        self.evict_to_budget();
        stale_disk
    }
}

fn prefetch_worker_loop(
    weak_inner: Weak<Mutex<CacheInner>>,
    coordinator: Arc<PrefetchCoordinator>,
) {
    loop {
        enum Action {
            Prefetch(PrefetchJob),
            Trim,
            Exit,
        }
        let action = {
            let mut st = coordinator.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.shutdown || weak_inner.strong_count() == 0 {
                    break Action::Exit;
                }
                let now = Instant::now();
                if st
                    .pending_prefetch
                    .as_ref()
                    .is_some_and(|j| j.run_at <= now)
                {
                    let job = st.pending_prefetch.take().unwrap();
                    break Action::Prefetch(job);
                }
                if st.pending_trim_at.is_some_and(|t| t <= now) {
                    st.pending_trim_at = None;
                    break Action::Trim;
                }
                let next_deadline = match (
                    st.pending_prefetch.as_ref().map(|j| j.run_at),
                    st.pending_trim_at,
                ) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                st = match next_deadline {
                    Some(deadline) => {
                        let wait = deadline.saturating_duration_since(now);
                        coordinator
                            .cvar
                            .wait_timeout(st, wait)
                            .unwrap_or_else(|e| e.into_inner())
                            .0
                    }
                    None => coordinator
                        .cvar
                        .wait(st)
                        .unwrap_or_else(|e| e.into_inner()),
                };
            }
        };

        let Some(inner) = weak_inner.upgrade() else {
            break;
        };
        match action {
            Action::Exit => break,
            Action::Prefetch(job) => run_prefetch_job(&inner, &coordinator, job),
            Action::Trim => {
                let reschedule = {
                    let Ok(mut g) = inner.lock() else {
                        break;
                    };
                    let grace = g.inactive_idle_grace;
                    let busy = g.trim_inactive_ram(Instant::now(), grace);
                    busy.then_some(g.inactive_trim_delay)
                };
                if let Some(delay) = reschedule {
                    let mut st = coordinator.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.shutdown && st.pending_trim_at.is_none() {
                        st.pending_trim_at = Some(Instant::now() + delay);
                    }
                }
            }
        }
    }
}

fn run_prefetch_job(
    inner: &Arc<Mutex<CacheInner>>,
    coordinator: &PrefetchCoordinator,
    job: PrefetchJob,
) {
    let (plan, target_bytes, target_entries) = {
        let Ok(g) = inner.lock() else {
            return;
        };
        if g.focus_gen != job.focus_gen
            || g.active_partition.as_deref() != Some(job.partition.as_str())
        {
            return;
        }
        let Some(disk) = g.disk.as_ref() else {
            return;
        };
        // Fill up to 80% of the memory budget for the active tab, keeping 20%
        // headroom for incoming network responses and the protected reserve.
        let target_bytes = (g.budgets.memory_bytes.saturating_mul(80) / 100).max(1);
        let target_entries = (g.budgets.memory_entries.saturating_mul(80) / 100).max(1);
        let (active_bytes, active_entries) = g.active_ram_usage();
        if active_bytes >= target_bytes || active_entries >= target_entries {
            return;
        }
        let rem_bytes = target_bytes.saturating_sub(active_bytes);
        let rem_entries = target_entries
            .saturating_sub(active_entries)
            .min(MAX_PREFETCH_ENTRIES_PER_SWITCH);

        let mut plan: Vec<(disk::ReadTicket, Option<String>)> = Vec::new();
        let mut planned_names: HashSet<String> = HashSet::new();
        let mut planned_bytes = 0usize;

        // Priority 1: resources previously used by this exact tab (newest first).
        if let Some(working) = g.tab_working_sets.get(&job.tab_id) {
            let mut items: Vec<(&String, &WorkingEntry)> = working
                .iter()
                .filter(|(name, w)| {
                    w.partition == job.partition && !g.entries.contains_key(*name)
                })
                .collect();
            items.sort_unstable_by(|(_, a), (_, b)| b.last_used.cmp(&a.last_used));
            for (name, w) in items {
                if plan.len() >= rem_entries {
                    break;
                }
                if let Some(ticket) = disk.prefetch_ticket(name) {
                    if ticket.bytes > rem_bytes {
                        continue;
                    }
                    if planned_bytes.saturating_add(ticket.bytes) > rem_bytes && !plan.is_empty() {
                        continue;
                    }
                    planned_bytes = planned_bytes.saturating_add(ticket.bytes);
                    planned_names.insert(name.clone());
                    plan.push((ticket, Some(w.url.clone())));
                }
            }
        }

        // Priority 2: remaining recent disk entries for the same site partition
        // (covers cold restart and freshly opened tabs on known sites).
        if plan.len() < rem_entries && planned_bytes < rem_bytes {
            let extra = disk.partition_prefetch_tickets(
                &job.partition,
                &g.entries,
                &planned_names,
                rem_entries - plan.len(),
                rem_bytes - planned_bytes,
            );
            for ticket in extra {
                plan.push((ticket, None));
            }
        }

        (plan, target_bytes, target_entries)
    };

    for (ticket, known_url) in plan {
        if coordinator.shutdown_flag.load(Ordering::Acquire)
            || coordinator.focus_gen.load(Ordering::Acquire) != job.focus_gen
        {
            break;
        }
        let Some(decoded) = ticket.read_prefetch(known_url) else {
            continue;
        };
        if !decoded.entry.fresh()
            && decoded.entry.etag.is_none()
            && decoded.entry.last_modified.is_none()
        {
            continue;
        }
        let Ok(mut g) = inner.lock() else {
            break;
        };
        if g.focus_gen != job.focus_gen
            || g.active_partition.as_deref() != Some(job.partition.as_str())
        {
            break;
        }
        if g.entries.contains_key(&decoded.variant_name)
            || !g.disk.as_ref().is_some_and(|d| d.current(&ticket))
        {
            continue;
        }
        let (active_bytes, active_entries) = g.active_ram_usage();
        if active_entries >= target_entries
            || active_bytes.saturating_add(decoded.entry.size()) > target_bytes
        {
            break;
        }
        g.install_prefetched(decoded);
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
    fn from_inner(inner: CacheInner) -> Self {
        let coordinator = Arc::new(PrefetchCoordinator::new());
        let worker_guard = Arc::new(WorkerGuard {
            coordinator: Arc::clone(&coordinator),
        });
        Self {
            preflight: Default::default(),
            inner: Arc::new(Mutex::new(inner)),
            publish: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
            loading: Default::default(),
            coordinator,
            _worker_guard: worker_guard,
        }
    }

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

    /// Opens a persistent disk-backed cache with adaptive RAM and disk budgets
    /// derived from host hardware capabilities (`ferrum_platform`).
    pub fn new_persistent(dir: PathBuf) -> Self {
        let budgets = CacheBudgets::detect_for_dir(&dir);
        Self::with_budgets(dir, budgets)
    }

    /// Opens a persistent disk-backed cache with explicit [`CacheBudgets`].
    pub fn with_budgets(dir: PathBuf, budgets: CacheBudgets) -> Self {
        let disk_limits = disk::DiskLimits {
            total_bytes: budgets.disk_bytes,
            total_entries: budgets.disk_entries,
            range_bytes: budgets.disk_range_bytes,
            range_entries: budgets.disk_range_entries,
        };
        let disk = disk::Disk::open(dir, disk_limits).ok();
        Self::from_inner(CacheInner::with_budgets(budgets, disk))
    }

    pub fn budgets(&self) -> CacheBudgets {
        self.inner
            .lock()
            .map(|g| g.budgets)
            .unwrap_or_else(|_| CacheBudgets::default_ram_only())
    }

    /// Notifies the cache which browser tab is currently active and what URL it
    /// displays. For `http`/`https` tabs, schedules debounced background warming
    /// from disk and delayed inactive-tab RAM trimming. Internal `about:` pages
    /// leave the last web site focus intact so inspecting `about:cache` does not
    /// flush the user's active web tab.
    pub fn set_active_tab(&self, tab_id: u32, url: Option<&Url>) {
        let partition = url
            .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
            .map(|u| {
                let s = u.to_string();
                partition_hash(&s, &s)
            })
            .filter(|p| !p.is_empty());

        let Some(partition) = partition else {
            return;
        };

        let schedule = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            if g.active_tab == Some(tab_id)
                && g.active_partition.as_deref() == Some(partition.as_str())
            {
                return;
            }
            g.active_tab = Some(tab_id);
            g.active_partition = Some(partition.clone());
            g.focus_gen = g.focus_gen.saturating_add(1);
            let focus_gen = g.focus_gen;
            (
                focus_gen,
                g.disk.is_some(),
                g.prefetch_debounce,
                g.inactive_trim_delay,
            )
        };

        let (focus_gen, has_disk, debounce, trim_delay) = schedule;
        self.coordinator.focus_gen.store(focus_gen, Ordering::Release);
        if !has_disk {
            return;
        }
        let now = Instant::now();
        let mut st = self
            .coordinator
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if st.shutdown {
            return;
        }
        st.pending_prefetch = Some(PrefetchJob {
            focus_gen,
            tab_id,
            partition,
            run_at: now + debounce,
        });
        st.pending_trim_at = Some(now + trim_delay);
        if !st.worker_started {
            let weak_inner = Arc::downgrade(&self.inner);
            let coord = Arc::clone(&self.coordinator);
            if std::thread::Builder::new()
                .name("Ferrum cache prefetcher".into())
                .spawn(move || prefetch_worker_loop(weak_inner, coord))
                .is_ok()
            {
                st.worker_started = true;
            }
        }
        self.coordinator.cvar.notify_all();
    }

    /// Drops the in-memory working-set tracker for a closed tab.
    pub fn on_tab_closed(&self, tab_id: u32) {
        if let Ok(mut g) = self.inner.lock() {
            g.tab_working_sets.remove(&tab_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_tab_policy_timings(
        &self,
        prefetch_debounce: Duration,
        inactive_trim_delay: Duration,
        inactive_idle_grace: Duration,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.prefetch_debounce = prefetch_debounce;
            g.inactive_trim_delay = inactive_trim_delay;
            g.inactive_idle_grace = inactive_idle_grace;
        }
    }

    pub fn stats(&self) -> CacheStats {
        let Ok(g) = self.inner.lock() else {
            return CacheStats::default();
        };
        let disk = g.disk.as_ref().map_or([0; 2], disk::Disk::bytes);
        let (active_tab_bytes, active_tab_entries) = if g.active_partition.is_some() {
            g.active_ram_usage()
        } else {
            (0, 0)
        };
        CacheStats {
            entries: g.entries.len(),
            total_bytes: g.sizes.iter().sum(),
            logical_bytes: g.logical_sizes.iter().sum(),
            compressed_entries: g.compressed_count,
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
            memory_limit: g.budgets.memory_bytes,
            memory_entry_limit: g.budgets.memory_entries,
            disk_limit: g.budgets.disk_bytes,
            disk_entry_limit: g.budgets.disk_entries,
            adaptive_limits: g.budgets.adaptive,
            active_tab_bytes,
            active_tab_entries,
            prefetched_entries: g.prefetched_entries,
            prefetched_bytes: g.prefetched_bytes,
        }
    }

    pub fn list_entries(&self) -> Vec<(String, usize, Option<String>, bool)> {
        let Ok(g) = self.inner.lock() else {
            return Vec::new();
        };
        let mut entries = g
            .entries
            .values()
            .filter(|e| !e.url.is_empty())
            .map(|e| (e.url.clone(), e.body.stored_len(), e.etag.clone(), e.fresh()))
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
        let (ok, new_gen) = {
            let Ok(mut g) = self.inner.lock() else {
                return false;
            };
            let hash = scope_hash(scope);
            g.removals.record(scope);
            g.focus_gen = g.focus_gen.saturating_add(1);
            let new_gen = g.focus_gen;
            let ok = g
                .disk
                .as_mut()
                .is_none_or(|d| d.clear_scope(hash.as_deref()));
            if hash.is_none() {
                let budgets = g.budgets;
                let disk = g.disk.take();
                let removals = std::mem::take(&mut g.removals);
                let mse_retained = g.mse_retained;
                let active_tab = g.active_tab;
                let active_partition = g.active_partition.take();
                let prefetch_debounce = g.prefetch_debounce;
                let inactive_trim_delay = g.inactive_trim_delay;
                let inactive_idle_grace = g.inactive_idle_grace;
                *g = CacheInner {
                    disk,
                    removals,
                    mse_retained,
                    active_tab,
                    active_partition,
                    focus_gen: new_gen,
                    prefetch_debounce,
                    inactive_trim_delay,
                    inactive_idle_grace,
                    ..CacheInner::with_budgets(budgets, None)
                };
            } else {
                let victims = g
                    .entries
                    .keys()
                    .filter(|k| in_scope(k, hash.as_deref()))
                    .cloned()
                    .collect::<Vec<_>>();
                for k in victims {
                    g.forget(&k);
                }
                g.vary_map.retain(|k, _| !in_scope(k, hash.as_deref()));
                for set in g.tab_working_sets.values_mut() {
                    set.retain(|k, _| !in_scope(k, hash.as_deref()));
                }
            }
            (ok, new_gen)
        };
        self.coordinator.cancel_prefetch(new_gen);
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

    fn discard_corrupt_variant(&self, variant_name: &str, was_hit: bool, was_range: bool) {
        let path = self.inner.lock().ok().and_then(|mut g| {
            if was_hit {
                g.hits = g.hits.saturating_sub(1);
                if was_range {
                    g.range_hits = g.range_hits.saturating_sub(1);
                }
            }
            g.misses = g.misses.saturating_add(1);
            g.discard_variant(variant_name)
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
        self.find_constrained(key, refresh, None, false, None)
    }

    fn find_constrained(
        &self,
        key: &Key,
        refresh: bool,
        max_age: Option<u64>,
        allow_stale: bool,
        tab_id: Option<u32>,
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
                        disk.start_read_name(&variant_name)
                            .into_iter()
                            .collect::<Vec<_>>(),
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
        let now_inst = Instant::now();
        let mut record_working = false;
        let mut added_url_bytes = 0usize;
        let mut added_group = 0usize;
        let outcome = if let Some(entry) = g.entries.get_mut(&variant_name) {
            let identity_ok = entry.base_name == key.name
                && !(key.sensitive && entry.from_disk)
                && (key.range.is_some() == (entry.status == 206));
            if !identity_ok {
                None
            } else {
                if entry.url.is_empty() && !key.url.is_empty() {
                    entry.url = key.url.clone();
                    added_url_bytes = entry.url.len();
                    added_group = (entry.status == 206) as usize;
                }
                entry.last_access_seq = seq;
                entry.last_access_at = now_inst;
                if tab_id.is_some() && !key.sensitive && !key.history && entry.durable_on_disk {
                    record_working = true;
                }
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
                    let cloned = entry.clone();
                    if key.range.is_some() {
                        g.range_hits += 1;
                    }
                    g.hits += 1;
                    Some(Ok(cloned))
                } else {
                    let validate = key.if_range.is_none()
                        && entry.status != 206
                        && (entry.etag.is_some() || entry.last_modified.is_some());
                    if controls_ok && if_range_ok && (allow_stale || validate) {
                        Some(Err((
                            entry.clone(),
                            validate.then(|| entry.etag.clone()).flatten(),
                            validate.then(|| entry.last_modified.clone()).flatten(),
                        )))
                    } else {
                        None
                    }
                }
            }
        } else {
            None
        };

        if added_url_bytes > 0 {
            g.sizes[added_group] += added_url_bytes;
            g.logical_sizes[added_group] += added_url_bytes;
            g.evict_to_budget();
        }

        if record_working && let Some(tid) = tab_id {
            g.record_tab_working_set(tid, &variant_name, &key.url, &key.partition, seq);
        }

        match outcome {
            Some(Ok(entry)) => {
                drop(g);
                // Decompress LZ4 body completely outside the cache Mutex.
                match entry.try_into_response(&key.url) {
                    Ok(resp) => CacheLookup::Fresh(resp),
                    Err(_) => {
                        self.discard_corrupt_variant(&variant_name, true, key.range.is_some());
                        CacheLookup::Miss
                    }
                }
            }
            Some(Err((entry, if_none_match, if_modified_since))) => {
                drop(g);
                // Materialize body before sending conditional request so 304
                // revalidation can never fail after the server omits a body.
                match entry.materialize_raw() {
                    Ok(materialized) => CacheLookup::Stale {
                        entry: materialized,
                        if_none_match,
                        if_modified_since,
                    },
                    Err(_) => {
                        self.discard_corrupt_variant(&variant_name, false, key.range.is_some());
                        CacheLookup::Miss
                    }
                }
            }
            None => {
                g.misses += 1;
                CacheLookup::Miss
            }
        }
    }

    pub fn store(&self, url: &str, resp: &HttpResponse) {
        let _ = self.save_for_tab(&Key::new(url, "", &[]), resp, None);
    }

    #[cfg(test)]
    fn save(&self, key: &Key, resp: &HttpResponse) -> bool {
        self.save_for_tab(key, resp, None)
    }

    fn save_for_tab(&self, key: &Key, resp: &HttpResponse, tab_id: Option<u32>) -> bool {
        let cc = directives(&resp.headers);
        if cc.no_store {
            self.invalidate_key(key);
            return false;
        }
        let vary_fields = key.effective_vary(&resp.headers, &cc);
        let variant_name = key.variant_name(&vary_fields);
        // LZ4 compression of the body runs completely outside `self.inner` lock.
        let entry = CacheEntry::from_response(key, resp, &cc);
        let durable = key.durable(resp, &cc) && self.inner.lock().is_ok_and(|g| g.disk.is_some());
        let record = entry
            .as_ref()
            .filter(|_| durable)
            .and_then(|e| disk::encode(key, &variant_name, &vary_fields, e));

        let stored = entry.is_some();
        let mut remembered_seq = 0u64;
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
                let paths = g.remember(
                    &key.name,
                    &key.slot_prefix,
                    &variant_name,
                    &vary_fields,
                    e,
                    true,
                );
                remembered_seq = g.seq;
                if let Some(tid) = tab_id
                    && durable
                    && !key.sensitive
                    && !key.history
                {
                    g.record_tab_working_set(
                        tid,
                        &variant_name,
                        &key.url,
                        &key.partition,
                        remembered_seq,
                    );
                }
                paths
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
                            let commit = g
                                .disk
                                .as_mut()?
                                .finish_write(ticket, record_len, false, false);
                            for evicted in &commit.evicted_names {
                                if let Some(ram) = g.entries.get_mut(evicted) {
                                    ram.durable_on_disk = false;
                                }
                            }
                            Some(commit.cleanup_paths)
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
                    let name = ticket.name.clone();
                    let commit = g
                        .disk
                        .as_mut()?
                        .finish_write(ticket, record_len, rename_ok, removed);
                    if commit.persisted
                        && let Some(ram) = g.entries.get_mut(&name)
                        && ram.last_access_seq >= remembered_seq
                    {
                        ram.durable_on_disk = true;
                    }
                    for evicted in &commit.evicted_names {
                        if let Some(ram) = g.entries.get_mut(evicted) {
                            ram.durable_on_disk = false;
                        }
                    }
                    Some(commit.cleanup_paths)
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
        self.refresh(&Key::new(url, "", &[]), stale, resp, None)
    }

    fn refresh(
        &self,
        key: &Key,
        stale: CacheEntry,
        resp: &HttpResponse,
        tab_id: Option<u32>,
    ) -> HttpResponse {
        let mut result = stale
            .try_into_response(&key.url)
            .unwrap_or_else(|_| HttpResponse {
                final_url: Url::parse(&key.url)
                    .unwrap_or_else(|_| Url::parse("about:blank").unwrap()),
                status: 200,
                reason: "OK".into(),
                headers: Vec::new(),
                body: Vec::new(),
                encoded_body_size: 0,
                duration_ms: 0,
                timing: Default::default(),
                from_cache: true,
                origin_tainted: false,
                csp: None,
                nosniff: false,
                version: None,
                tls_info: None,
            });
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
            let _ = self.save_for_tab(key, &result, tab_id);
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
        match self
            .cache
            .find_constrained(&key, false, cc.max_age, false, self.cache_tab)
        {
            CacheLookup::Fresh(mut resp) => {
                self.client_hints.observe(&req.url, &resp.headers);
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
                self.cache
                    .find_constrained(&k, false, cc.max_age, false, self.cache_tab)
        {
            self.client_hints.observe(&req.url, &resp.headers);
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
                self.cache_tab,
            ) {
                CacheLookup::Fresh(mut resp) => {
                    self.client_hints.observe(&req.url, &resp.headers);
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
                        if let Ok(mut resp) = entry.try_into_response(&key.url) {
                            self.client_hints.observe(&req.url, &resp.headers);
                            resp.final_url = req.url.clone();
                            self.cache.record_hit(key.range.is_some());
                            return Ok(resp);
                        }
                        self.cache.record_miss();
                    } else {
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
            let refreshed = self.cache.refresh(&key, entry, &resp, self.cache_tab);
            self.client_hints.observe(&req.url, &refreshed.headers);
            return Ok(refreshed);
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
            let stored = self.cache.save_for_tab(&key, &resp, self.cache_tab);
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
                let _ = self.cache.save_for_tab(&k, &resp, self.cache_tab);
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
