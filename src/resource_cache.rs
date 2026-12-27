//! Bounded LRU caches for *processed* resources (decoded pixels, parsed CSS,
//! decoded fonts, pre-parsed scripts) shared across navigations/reloads and
//! between tabs of the same profile scope.
//!
//! Network caching already lives in `ferrum_net::HttpCache`. Re-parsing and
//! re-decoding the same bytes after F5/revisit dominates the remaining page
//! assembly time, so this layer stores the immutable result of that work.
//!
//! Validation uses a cryptographic SHA-256 digest of the freshly received
//! bytes (plus the byte length) and the representation URL, so an accidental
//! collision cannot slip substituted content past SRI/integrity checks. The
//! network request still runs for `reload`/`bypass_cache`; only a
//! byte-identical representation reuses the previous processed artifact.
//! Changed content never matches the old digest; representations of one URL
//! stay bounded by [`MAX_VARIANTS`] and the global LRU budget.
//!
//! What is never cached:
//! - document-specific state (`Stylesheet::owner`/`scope`, `ComputedStyle`,
//!   animation frame cursors, JS globals/realm);
//! - runtime-bound AST caches: cached scripts are handed out as
//!   [`PreParsedScript::cold_clone`]s, so inline caches, numeric-loop
//!   templates and lazy bytecode sites always start cold in each runtime;
//! - animated or tainted images, `vary: *`, `private`/`no-store` responses and
//!   responses that set cookies;
//! - more than [`MAX_VARIANTS`] representations of one URL (Vary variants).
//!
//! Scope: entries are keyed by [`BrowserStorage::resource_cache_scope`], a
//! monotonically assigned profile id copied to every tab of that profile.
//! Opaque/sandboxed contexts (an isolated `HttpCache`/`CookieJar`) and separate
//! profiles get their own scope, so they never observe each other's entries.
//! [`clear_scope`] runs when the last tab of a window closes and
//! [`clear_origin`] when the user clears one site's data.
//!
//! [`BrowserStorage::resource_cache_scope`]: crate::storage::BrowserStorage::resource_cache_scope

use ferrum_css::Stylesheet;
use ferrum_image::ImageResource;
use ferrum_js::PreParsedScript;
use ferrum_net::{HttpResponse, Sha2, SiteDataScope};
use ferrum_render::TrueTypeFont;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Total RAM budget across all scopes of this process.
pub const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
/// Maximum number of processed entries retained across all scopes.
pub const MAX_ENTRIES: usize = 1024;
/// Largest single decoded static image (retained RGBA + mip bytes).
pub const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;
/// Largest single parsed stylesheet (estimated AST bytes).
pub const MAX_STYLE_BYTES: usize = 16 * 1024 * 1024;
/// Largest single decoded web font (estimated storage bytes).
pub const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
/// Largest single pre-parsed classic script (parser-charged AST bytes).
pub const MAX_SCRIPT_BYTES: usize = 160 * 1024 * 1024;
/// Representations retained per `(scope, kind, url)` for `Vary` variants.
pub const MAX_VARIANTS: usize = 4;
/// Inline scripts cached per document (each also charges the global budget).
pub const MAX_INLINE_PER_DOCUMENT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub entries: usize,
    pub bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub evictions: u64,
    pub image_hits: u64,
    pub image_misses: u64,
    pub style_hits: u64,
    pub style_misses: u64,
    pub font_hits: u64,
    pub font_misses: u64,
    pub script_hits: u64,
    pub script_misses: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheKind {
    Image,
    Style,
    Font,
    Script,
    InlineScript,
}

impl CacheKind {
    pub(crate) fn slot(self) -> usize {
        match self {
            Self::Image => 0,
            Self::Style => 1,
            Self::Font => 2,
            Self::Script | Self::InlineScript => 3,
        }
    }
}

/// `url` is the representation URL (after redirects). `variant` names the
/// Vary-selected representation; inline scripts key on `{document_url}#inline-N`
/// plus their content digest, so several inline blocks coexist.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub(crate) scope: u64,
    pub(crate) kind: CacheKind,
    pub(crate) url: String,
    pub(crate) variant: [u8; 16],
}

#[derive(Clone)]
enum Value {
    Image(ImageResource),
    Style(Arc<Stylesheet>),
    Font(Arc<TrueTypeFont>),
    Script(Arc<PreParsedScript>),
}

struct Entry {
    /// Full SHA-256 of the representation bytes/text (integrity-grade).
    digest: [u8; 32],
    len: usize,
    bytes: usize,
    last_used: u64,
    value: Value,
}

#[derive(Default, Clone, Copy)]
struct ScopeCounters {
    hits: u64,
    misses: u64,
    inserts: u64,
    evictions: u64,
    kind_hits: [u64; 4],
    kind_misses: [u64; 4],
}

#[derive(Default)]
struct Store {
    entries: HashMap<Key, Entry>,
    scopes: HashMap<u64, ScopeCounters>,
    /// Global clear epoch. Every `clear_scope`/`clear_origin`/`clear_all`
    /// increments it, so background decode/parse work that captured an older
    /// value cannot insert stale results after a clear, including a scope that
    /// had no generation record yet. One global counter also avoids keeping a
    /// per-scope generation map entry for every short-lived ephemeral scope.
    epoch: u64,
    seq: u64,
}

impl Store {
    fn counters(&mut self, scope: u64) -> &mut ScopeCounters {
        self.scopes.entry(scope).or_default()
    }
}

fn global() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

fn lock_store() -> MutexGuard<'static, Store> {
    global().lock().unwrap_or_else(|e| e.into_inner())
}

/// High bit reserved for ephemeral opaque contexts (never a profile scope).
/// The host issues each document process a unique base in the ephemeral
/// range: `EPHEMERAL_FLAG | (index << 32)`; the renderer derives per-context
/// scopes as `base | offset`. The legacy `(1<<63)|n` layout is block 0,
/// which the host allocator never issues (`index` starts at 1), so ranges of
/// different processes never intersect.
pub(crate) const EPHEMERAL_FLAG: u64 = 1 << 63;
/// Low 32 bits of an ephemeral scope hold an offset inside the process base.
const EPHEMERAL_OFFSET_BITS: u32 = 32;
const EPHEMERAL_OFFSET_MASK: u64 = (1u64 << EPHEMERAL_OFFSET_BITS) - 1;
const EPHEMERAL_BASE_MASK: u64 = !EPHEMERAL_OFFSET_MASK;
const EPHEMERAL_INDEX_BITS_MASK: u64 = ((1u64 << 31) - 1) << EPHEMERAL_OFFSET_BITS;

/// Whether `scope` is a host-issued ephemeral base: high bit set, offset
/// bits cleared, and a non-zero block index (block 0 is the legacy layout).
pub(crate) fn is_ephemeral_base(base: u64) -> bool {
    base & EPHEMERAL_FLAG != 0
        && base & EPHEMERAL_OFFSET_MASK == 0
        && base & EPHEMERAL_INDEX_BITS_MASK != 0
}

/// The host-issued base part of an ephemeral scope (low offset bits dropped).
pub(crate) fn ephemeral_base_part(scope: u64) -> u64 {
    scope & EPHEMERAL_BASE_MASK
}

/// Builds an ephemeral base for host allocator index `index`. Returns `None`
/// for index 0/modulo wrap so block 0 (the legacy `(1<<63)|n` layout) is
/// never issued as a range.
pub(crate) fn ephemeral_base_for_index(index: u64) -> Option<u64> {
    let index = index & ((1u64 << 31) - 1);
    (index != 0).then(|| EPHEMERAL_FLAG | (index << EPHEMERAL_OFFSET_BITS))
}

static INSTALLED_EPHEMERAL_BASE: AtomicU64 = AtomicU64::new(0);
static FALLBACK_EPHEMERAL_BASE: AtomicU64 = AtomicU64::new(0);
static EPHEMERAL_OFFSETS: OnceLock<Mutex<HashMap<u64, u64>>> = OnceLock::new();

/// Installs the host-issued base this renderer process derives ephemeral
/// scopes from (`Init::ephemeral_scope_base`). Rejects a value outside the
/// ephemeral base layout so a bad frame cannot turn an ephemeral scope into
/// a profile scope.
pub(crate) fn set_ephemeral_scope_base(base: u64) -> bool {
    if !is_ephemeral_base(base) {
        return false;
    }
    INSTALLED_EPHEMERAL_BASE.store(base, Ordering::Relaxed);
    true
}

/// Base installed from `Init` in a renderer process, if any.
pub(crate) fn installed_ephemeral_base() -> Option<u64> {
    let base = INSTALLED_EPHEMERAL_BASE.load(Ordering::Relaxed);
    (base != 0).then_some(base)
}

#[cfg(test)]
pub(crate) fn clear_ephemeral_scope_base() {
    INSTALLED_EPHEMERAL_BASE.store(0, Ordering::Relaxed);
}

fn next_ephemeral_offset(base: u64) -> u64 {
    let offsets = EPHEMERAL_OFFSETS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = offsets.lock().unwrap_or_else(|e| e.into_inner());
    let next = map.entry(base).or_insert(0);
    loop {
        *next = next.wrapping_add(1);
        let offset = *next & EPHEMERAL_OFFSET_MASK;
        if offset != 0 {
            return offset;
        }
    }
}

/// Scope id inside the host-issued `base` range. Scopes of different bases
/// never collide because base ranges are disjoint and offsets are unique per
/// base within the owning process. A caller without a base (0) gets a scope
/// from the process fallback base, never from the `Init`-installed base of a
/// different owner.
pub(crate) fn ephemeral_scope_for(base: u64) -> u64 {
    let base = if is_ephemeral_base(base) {
        base
    } else {
        fallback_ephemeral_base()
    };
    base | next_ephemeral_offset(base)
}

fn fallback_ephemeral_base() -> u64 {
    let mut base = FALLBACK_EPHEMERAL_BASE.load(Ordering::Relaxed);
    if base == 0 {
        let fresh = crate::resource_cache_host::allocate_ephemeral_scope_base(0);
        match FALLBACK_EPHEMERAL_BASE.compare_exchange(
            0,
            fresh,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => base = fresh,
            Err(existing) => base = existing,
        }
    }
    base
}

/// Whether `scope` belongs to an ephemeral opaque context rather than a
/// profile. Ephemeral scopes are owned by one tab tree and released with it.
pub(crate) fn is_ephemeral_scope(scope: u64) -> bool {
    scope >> 63 == 1
}

/// Scope id that is never shared with a profile or another ephemeral context.
/// In a renderer process it derives from the base installed by
/// [`set_ephemeral_scope_base`]; elsewhere it uses a lazily allocated
/// host base for this process.
pub fn ephemeral_scope() -> u64 {
    let base = match installed_ephemeral_base() {
        Some(base) => base,
        None => fallback_ephemeral_base(),
    };
    ephemeral_scope_for(base)
}

/// Releases ephemeral scopes in `retired` that no surviving tab references
/// (`live`). Profile scopes are never touched here.
pub(crate) fn release_ephemeral_scopes(retired: &[u64], live: &[u64]) {
    let mut seen = std::collections::HashSet::new();
    for &scope in retired {
        if !is_ephemeral_scope(scope) || live.contains(&scope) || !seen.insert(scope) {
            continue;
        }
        clear_scope(scope);
    }
}

/// SHA-256 digest of the representation. Collision resistance matters here:
/// a cached artifact must never let substituted bytes bypass SRI/`integrity`.
pub fn content_digest(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha2::Sha256.hash(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub(crate) fn variant_tag(digest: &[u8; 32], len: usize) -> [u8; 16] {
    let mut tag = [0u8; 16];
    tag.copy_from_slice(&digest[..16]);
    tag[0] ^= (len as u8) ^ ((len >> 8) as u8) ^ ((len >> 16) as u8) ^ ((len >> 24) as u8);
    tag
}

/// First 16 bytes of the SHA-256 digest, hex-encoded (log/`variant` display).
fn digest_tag(digest: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// `Cache-Control: no-store` / `private`, which forbid retaining a
/// representation beyond the current request.
fn cache_control_forbids_storage(resp: &HttpResponse) -> bool {
    for (name, value) in &resp.headers {
        if !name.eq_ignore_ascii_case("cache-control") {
            continue;
        }
        for directive in value.split(',') {
            let key = directive.split('=').next().unwrap_or("").trim();
            if key.eq_ignore_ascii_case("no-store") || key.eq_ignore_ascii_case("private") {
                return true;
            }
        }
    }
    false
}

/// Whether the HTTP response may be retained in the processed cache.
///
/// Subresources only reach this layer from successful 2xx loads; `304`/`204`/
/// `206` never carry the full representation, `vary: *` is uncacheable and
/// `private`/`no-store`/`Set-Cookie` responses stay out of the shared cache.
pub(crate) fn response_cacheable(resp: &HttpResponse) -> bool {
    if !(200..300).contains(&resp.status) || matches!(resp.status, 204 | 205 | 206) {
        return false;
    }
    if resp.header("set-cookie").is_some() || cache_control_forbids_storage(resp) {
        return false;
    }
    let varies_star = resp
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("vary"))
        .flat_map(|(_, value)| value.split(','))
        .any(|field| field.trim() == "*");
    !varies_star
}

/// Whether a document's HTML response permits caching the processed results
/// of its inline scripts.
///
/// Unlike [`response_cacheable`] a `Set-Cookie` or a specific `Vary` list does
/// not forbid this: the script text is already part of the document itself.
/// `no-store`/`private` still do, because they forbid retaining anything from
/// that response beyond the current request.
pub(crate) fn document_allows_processed_cache(resp: &HttpResponse) -> bool {
    (200..300).contains(&resp.status)
        && !matches!(resp.status, 204 | 205 | 206)
        && !cache_control_forbids_storage(resp)
}

fn clone_value(value: &Value) -> Value {
    match value {
        Value::Image(image) => Value::Image(image.clone()),
        Value::Style(sheet) => Value::Style(Arc::clone(sheet)),
        Value::Font(font) => Value::Font(Arc::clone(font)),
        Value::Script(script) => Value::Script(Arc::clone(script)),
    }
}

fn lookup_value(
    scope: u64,
    kind: CacheKind,
    url: &str,
    variant: [u8; 16],
    digest: &[u8; 32],
    len: usize,
) -> Option<Value> {
    let mut store = lock_store();
    let key = Key {
        scope,
        kind,
        url: url.to_owned(),
        variant,
    };
    let seq = store.seq.wrapping_add(1);
    let hit = store.entries.get_mut(&key).and_then(|entry| {
        (entry.digest == *digest && entry.len == len).then(|| {
            let value = clone_value(&entry.value);
            entry.last_used = seq;
            value
        })
    });
    if let Some(value) = hit {
        store.seq = seq;
        let slot = kind.slot();
        let counters = store.counters(scope);
        counters.hits = counters.hits.saturating_add(1);
        counters.kind_hits[slot] = counters.kind_hits[slot].saturating_add(1);
        return Some(value);
    }
    let slot = kind.slot();
    let counters = store.counters(scope);
    counters.misses = counters.misses.saturating_add(1);
    counters.kind_misses[slot] = counters.kind_misses[slot].saturating_add(1);
    // A cached representation for this exact key whose bytes changed is
    // invalidated now; other Vary variants of the same URL stay intact.
    store.entries.remove(&key);
    None
}

/// Drops the least recently used entries until the budgets fit again.
fn enforce_budget(store: &mut Store) {
    loop {
        let total_bytes: usize = store.entries.values().map(|e| e.bytes).sum();
        let over_entries = store.entries.len() > MAX_ENTRIES;
        if !over_entries && total_bytes <= MAX_TOTAL_BYTES {
            break;
        }
        let Some(oldest) = store
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        if store.entries.remove(&oldest).is_some() {
            let counters = store.counters(oldest.scope);
            counters.evictions = counters.evictions.saturating_add(1);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_value(
    scope: u64,
    kind: CacheKind,
    url: &str,
    variant: [u8; 16],
    digest: [u8; 32],
    len: usize,
    value: Value,
    bytes: usize,
    max_entry: usize,
    guard_generation: Option<u64>,
    inline_prefix: Option<&str>,
) {
    let bytes = bytes.max(1);
    let key = Key {
        scope,
        kind,
        url: url.to_owned(),
        variant,
    };
    let mut store = lock_store();
    // Under the lock: a clear that raced the background parse must win, and
    // inline scripts from one document must stay within the per-document cap.
    if let Some(expected) = guard_generation
        && store.epoch != expected
    {
        return;
    }
    if let Some(prefix) = inline_prefix {
        // Count distinct inline blocks (not Vary variants of one block) and
        // exclude the block being replaced, so new code for an existing
        // `#inline-N` block still updates the cache at the cap.
        let blocks = {
            let mut urls = std::collections::HashSet::new();
            for existing in store.entries.keys() {
                if existing.scope == scope
                    && existing.kind == CacheKind::InlineScript
                    && existing.url.starts_with(prefix)
                    && existing.url.as_str() != key.url.as_str()
                {
                    urls.insert(existing.url.as_str());
                }
            }
            urls.len()
        };
        if blocks >= MAX_INLINE_PER_DOCUMENT {
            return;
        }
        // A block identity (`document#inline-N`) keeps only its latest
        // representation; older variants of a changed block are dropped
        // instead of accumulating against the per-document cap.
        store.entries.retain(|existing, _| {
            !(existing.scope == scope
                && existing.kind == CacheKind::InlineScript
                && existing.url == key.url)
        });
    }
    // Replacing this exact representation (or rejecting oversized content)
    // drops the stale artifact. Other variants of the same URL remain.
    store.entries.remove(&key);
    if bytes > max_entry || bytes > MAX_TOTAL_BYTES {
        let counters = store.counters(scope);
        counters.inserts = counters.inserts.saturating_add(1);
        return;
    }
    // Bound Vary variants per URL (oldest variant of this URL goes first).
    let siblings: Vec<Key> = store
        .entries
        .keys()
        .filter(|k| k.scope == scope && k.kind == kind && k.url == url)
        .cloned()
        .collect();
    let oldest_variant = if siblings.len() >= MAX_VARIANTS {
        siblings
            .into_iter()
            .min_by_key(|k| store.entries.get(k).map_or(0, |e| e.last_used))
    } else {
        None
    };
    if let Some(oldest) = oldest_variant {
        store.entries.remove(&oldest);
        let counters = store.counters(scope);
        counters.evictions = counters.evictions.saturating_add(1);
    }
    let seq = store.seq.wrapping_add(1);
    store.seq = seq;
    store.entries.insert(
        key,
        Entry {
            digest,
            len,
            bytes,
            last_used: seq,
            value,
        },
    );
    let counters = store.counters(scope);
    counters.inserts = counters.inserts.saturating_add(1);
    enforce_budget(&mut store);
}

fn scope_totals(store: &Store, scope: u64) -> (usize, usize) {
    let mut entries = 0usize;
    let mut bytes = 0usize;
    for (key, entry) in &store.entries {
        if key.scope == scope {
            entries += 1;
            bytes = bytes.saturating_add(entry.bytes);
        }
    }
    (entries, bytes)
}

fn stats_from(store: &Store, scope: Option<u64>) -> CacheStats {
    let mut stats = CacheStats::default();
    if let Some(scope) = scope {
        let counters = store.scopes.get(&scope).copied().unwrap_or_default();
        let (entries, bytes) = scope_totals(store, scope);
        stats.entries = entries;
        stats.bytes = bytes;
        stats.hits = counters.hits;
        stats.misses = counters.misses;
        stats.inserts = counters.inserts;
        stats.evictions = counters.evictions;
        stats.image_hits = counters.kind_hits[0];
        stats.image_misses = counters.kind_misses[0];
        stats.style_hits = counters.kind_hits[1];
        stats.style_misses = counters.kind_misses[1];
        stats.font_hits = counters.kind_hits[2];
        stats.font_misses = counters.kind_misses[2];
        stats.script_hits = counters.kind_hits[3];
        stats.script_misses = counters.kind_misses[3];
        return stats;
    }
    stats.entries = store.entries.len();
    stats.bytes = store.entries.values().map(|e| e.bytes).sum();
    for counters in store.scopes.values() {
        stats.hits = stats.hits.saturating_add(counters.hits);
        stats.misses = stats.misses.saturating_add(counters.misses);
        stats.inserts = stats.inserts.saturating_add(counters.inserts);
        stats.evictions = stats.evictions.saturating_add(counters.evictions);
        stats.image_hits = stats.image_hits.saturating_add(counters.kind_hits[0]);
        stats.image_misses = stats.image_misses.saturating_add(counters.kind_misses[0]);
        stats.style_hits = stats.style_hits.saturating_add(counters.kind_hits[1]);
        stats.style_misses = stats.style_misses.saturating_add(counters.kind_misses[1]);
        stats.font_hits = stats.font_hits.saturating_add(counters.kind_hits[2]);
        stats.font_misses = stats.font_misses.saturating_add(counters.kind_misses[2]);
        stats.script_hits = stats.script_hits.saturating_add(counters.kind_hits[3]);
        stats.script_misses = stats.script_misses.saturating_add(counters.kind_misses[3]);
    }
    stats
}

/// Global processed-cache counters across all scopes.
pub fn stats() -> CacheStats {
    let store = lock_store();
    stats_from(&store, None)
}

/// Counters and live entries for one profile scope.
pub fn stats_for_scope(scope: u64) -> CacheStats {
    let store = lock_store();
    stats_from(&store, Some(scope))
}

/// Drops all entries and counters belonging to one profile or ephemeral scope.
pub fn clear_scope(scope: u64) {
    let mut store = lock_store();
    store.entries.retain(|key, _| key.scope != scope);
    store.scopes.remove(&scope);
    store.epoch = store.epoch.wrapping_add(1);
}

/// Current clear epoch. Background decode/parse jobs capture this before
/// doing work and pass it to store helpers: any `clear_scope`,
/// `clear_origin`, or `clear_all` that happens meanwhile bumps the epoch
/// under the store lock, so a late insert of the stale work is dropped.
pub fn scope_generation(_scope: u64) -> u64 {
    lock_store().epoch
}

fn url_matches_site(scope: &SiteDataScope, url: &str) -> bool {
    scope.matches_storage(url.split('#').next().unwrap_or(url))
}

/// Drops every entry of `scope` whose representation URL belongs to `site`,
/// and matching entries in ephemeral opaque-context scopes too (an opaque
/// iframe/popup of that origin must not survive a site-data clear). Used when
/// the user clears one origin's site data; counters that describe the scope
/// stay monotonic, live byte totals are recomputed from entries.
pub fn clear_origin(scope: u64, site: &SiteDataScope) {
    let mut store = lock_store();
    store.entries.retain(|key, _| {
        !((key.scope == scope || is_ephemeral_scope(key.scope))
            && url_matches_site(site, &key.url))
    });
    store.epoch = store.epoch.wrapping_add(1);
}

/// Drops all processed-resource cache entries (used by tests/shutdown).
pub fn clear_all() {
    let mut store = lock_store();
    store.entries.clear();
    store.scopes.clear();
    store.epoch = store.epoch.wrapping_add(1);
    store.seq = 0;
}

pub(crate) fn lookup_image(
    scope: u64,
    url: &str,
    variant: [u8; 16],
    digest: &[u8; 32],
    len: usize,
) -> Option<ImageResource> {
    match lookup_value(scope, CacheKind::Image, url, variant, digest, len) {
        Some(Value::Image(image)) => Some(image),
        _ => None,
    }
}

/// Stores an untainted static image, charging the full lazy mip-pyramid
/// ceiling plus the key URL. `generation` is captured before decoding; a
/// `clear_scope`/`clear_origin`/`clear_all` that happened meanwhile wins and
/// the insert is dropped.
pub(crate) fn store_image(
    scope: u64,
    generation: u64,
    url: &str,
    variant: [u8; 16],
    digest: [u8; 32],
    len: usize,
    image: &ImageResource,
) {
    // Animated images keep a per-tab playback cursor; tainted pixels must
    // never be reused by a later readable response with the same bytes.
    if image.is_animated() || image.tainted() {
        return;
    }
    // Charge the full mip-pyramid ceiling so lazily built smaller levels
    // cannot grow a shared image past its budgeted size later.
    let bytes = image.retained_bytes_ceiling().saturating_add(url.len());
    if bytes > MAX_IMAGE_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Image,
        url,
        variant,
        digest,
        len,
        Value::Image(image.clone()),
        bytes,
        MAX_IMAGE_BYTES,
        Some(generation),
        None,
    );
}

/// Parsed stylesheet template plus its representation identity.
pub(crate) fn lookup_style(
    scope: u64,
    url: &str,
    variant: [u8; 16],
    digest: &[u8; 32],
    len: usize,
) -> Option<Stylesheet> {
    match lookup_value(scope, CacheKind::Style, url, variant, digest, len) {
        Some(Value::Style(sheet)) => Some(sheet.as_ref().clone()),
        _ => None,
    }
}

pub(crate) fn store_style(
    scope: u64,
    generation: u64,
    url: &str,
    variant: [u8; 16],
    digest: [u8; 32],
    len: usize,
    sheet: &Stylesheet,
) {
    // Never retain document-bound owner/scope on the shared template.
    let mut template = sheet.clone();
    template.owner = None;
    template.scope = None;
    let bytes = template.estimated_bytes() + url.len();
    if bytes > MAX_STYLE_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Style,
        url,
        variant,
        digest,
        len,
        Value::Style(Arc::new(template)),
        bytes,
        MAX_STYLE_BYTES,
        Some(generation),
        None,
    );
}

pub(crate) fn lookup_font(
    scope: u64,
    url: &str,
    variant: [u8; 16],
    digest: &[u8; 32],
    len: usize,
) -> Option<Arc<TrueTypeFont>> {
    match lookup_value(scope, CacheKind::Font, url, variant, digest, len) {
        Some(Value::Font(font)) => Some(font),
        _ => None,
    }
}

pub(crate) fn store_font(
    scope: u64,
    generation: u64,
    url: &str,
    variant: [u8; 16],
    digest: [u8; 32],
    len: usize,
    font: &Arc<TrueTypeFont>,
) {
    let bytes = font.storage_bytes() + url.len();
    if bytes > MAX_FONT_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Font,
        url,
        variant,
        digest,
        len,
        Value::Font(Arc::clone(font)),
        bytes,
        MAX_FONT_BYTES,
        Some(generation),
        None,
    );
}

pub(crate) fn lookup_script(
    scope: u64,
    url: &str,
    variant: [u8; 16],
    digest: &[u8; 32],
    len: usize,
) -> Option<PreParsedScript> {
    match lookup_value(scope, CacheKind::Script, url, variant, digest, len) {
        Some(Value::Script(script)) => Some(script.as_ref().cold_clone()),
        _ => None,
    }
}

pub(crate) fn store_script(
    scope: u64,
    generation: u64,
    url: &str,
    variant: [u8; 16],
    digest: [u8; 32],
    len: usize,
    script: &PreParsedScript,
) {
    let bytes = script.ast_bytes() + url.len();
    if bytes > MAX_SCRIPT_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Script,
        url,
        variant,
        digest,
        len,
        Value::Script(Arc::new(script.cold_clone())),
        bytes,
        MAX_SCRIPT_BYTES,
        Some(generation),
        None,
    );
}

/// Looks up one inline script block; `key_url` is `{document_url}#inline-N`.
pub(crate) fn lookup_inline_script(
    scope: u64,
    key_url: &str,
    variant: [u8; 16],
    digest: &[u8; 32],
    len: usize,
) -> Option<PreParsedScript> {
    match lookup_value(
        scope,
        CacheKind::InlineScript,
        key_url,
        variant,
        digest,
        len,
    ) {
        Some(Value::Script(script)) => Some(script.as_ref().cold_clone()),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_inline_script(
    scope: u64,
    generation: u64,
    document_url: &str,
    key_url: &str,
    variant: [u8; 16],
    digest: [u8; 32],
    len: usize,
    script: &PreParsedScript,
) {
    let bytes = script.ast_bytes() + key_url.len();
    if bytes > MAX_SCRIPT_BYTES {
        return;
    }
    let prefix = format!("{document_url}#inline-");
    insert_value(
        scope,
        CacheKind::InlineScript,
        key_url,
        variant,
        digest,
        len,
        Value::Script(Arc::new(script.cold_clone())),
        bytes,
        MAX_SCRIPT_BYTES,
        Some(generation),
        Some(&prefix),
    );
}

/// Decodes an image response or reuses a cached untainted decoded image.
/// `taint` is applied per response, so the shared artifact never weakens
/// CORS/SOP canvas isolation.
pub(crate) fn decode_image_response(
    resp: &HttpResponse,
    scope: u64,
    generation: u64,
    cacheable: bool,
    taint: bool,
) -> Option<ImageResource> {
    let len = resp.body.len();
    let digest = content_digest(&resp.body);
    let variant = variant_tag(&digest, len);
    let url = resp.final_url.to_string();
    if cacheable
        && let Some(image) = lookup_image(scope, &url, variant, &digest, len)
    {
        return Some(image.with_origin_taint(taint));
    }
    let image = ferrum_image::decode_image_resource(&resp.body).ok()?;
    image.prewarm_mip_pyramid();
    if cacheable {
        // Store the untainted decode; `taint` is per-request (CORS/SOP).
        store_image(scope, generation, &url, variant, digest, len, &image);
    }
    Some(image.with_origin_taint(taint))
}

/// Pre-parses a classic script response or reuses the cached AST.
/// `ast_budget` is the loading tab's AST budget: it bounds the parse and is
/// recorded on the script origin for nested parses.
/// Parse failures are never cached as success.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_script_response(
    resp: &HttpResponse,
    scope: u64,
    generation: u64,
    cacheable: bool,
    ast_budget: usize,
) -> Result<PreParsedScript, String> {
    let code = resp.text();
    let url = resp.final_url.to_string();
    parse_script_text(
        scope,
        url.clone(),
        &url,
        &code,
        cacheable,
        false,
        Some(generation),
        ast_budget,
    )
}

/// `cacheable` reflects the owning document's cache eligibility: a document
/// fetched with `no-store`/`private`, `cache_mode: no-store` or credentials
/// must not populate the shared cache through its inline scripts either.
/// `ast_budget` is the loading document's AST budget (see
/// [`parse_script_response`]).
pub(crate) fn parse_inline_script(
    scope: u64,
    generation: u64,
    document_url: &str,
    ordinal: u32,
    cacheable: bool,
    code: &str,
    ast_budget: usize,
) -> Result<PreParsedScript, String> {
    // The key includes the block position so two inline scripts with the same
    // document URL never evict each other and identical code at different
    // positions keeps independent origins; stack traces keep the plain URL.
    let cache_url = format!("{document_url}#inline-{ordinal}");
    parse_script_text(
        scope,
        cache_url,
        document_url,
        code,
        cacheable,
        true,
        Some(generation),
        ast_budget,
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_script_text(
    scope: u64,
    cache_url: String,
    origin_url: &str,
    code: &str,
    cacheable: bool,
    inline: bool,
    generation: Option<u64>,
    ast_budget: usize,
) -> Result<PreParsedScript, String> {
    // Capture the clear epoch before parsing if the caller did not already
    // capture it before dispatching the background work.
    let generation = generation.unwrap_or_else(|| scope_generation(scope));
    let len = code.len();
    let digest = content_digest(code.as_bytes());
    let variant = variant_tag(&digest, len);
    if cacheable {
        let cached = if inline {
            lookup_inline_script(scope, &cache_url, variant, &digest, len)
        } else {
            lookup_script(scope, &cache_url, variant, &digest, len)
        };
        if let Some(mut script) = cached {
            // The cached AST was parsed under the budget of whichever tab
            // loaded it first; nested parses in this document follow the
            // budget of the tab that receives the clone.
            script.set_ast_budget(ast_budget);
            return Ok(script);
        }
    }
    let parsed = ferrum_js::pre_parse_script_with_budget(code, Some(origin_url), ast_budget);
    if let Ok(script) = &parsed
        && cacheable
    {
        if inline {
            store_inline_script(
                scope,
                generation,
                origin_url,
                &cache_url,
                variant,
                digest,
                len,
                script,
            );
        } else {
            store_script(scope, generation, &cache_url, variant, digest, len, script);
        }
    }
    parsed
}

/// Digest tag for telemetry/tests: hex of the first 16 digest bytes.
pub fn representation_tag(bytes: &[u8]) -> String {
    digest_tag(&content_digest(bytes))
}

/// Serialises unit tests that inspect global cache budgets across modules.
#[cfg(test)]
pub(crate) fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_image::RgbaImage;
    use ferrum_net::Url;

    fn exclusive() -> MutexGuard<'static, ()> {
        super::test_lock()
    }

    fn image(w: u32, h: u32, shade: u8) -> ImageResource {
        let mut rgba = RgbaImage::new(w, h);
        for px in rgba.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[shade, shade, shade, 255]);
        }
        ImageResource::from(rgba)
    }

    fn store_simple_image(scope: u64, url: &str, bytes: &[u8], image: &ImageResource) {
        store_simple_image_at(scope, scope_generation(scope), url, bytes, image);
    }

    fn store_simple_image_at(
        scope: u64,
        generation: u64,
        url: &str,
        bytes: &[u8],
        image: &ImageResource,
    ) {
        let digest = content_digest(bytes);
        store_image(
            scope,
            generation,
            url,
            variant_tag(&digest, bytes.len()),
            digest,
            bytes.len(),
            image,
        );
    }

    fn lookup_simple_image(scope: u64, url: &str, bytes: &[u8]) -> Option<ImageResource> {
        let digest = content_digest(bytes);
        lookup_image(scope, url, variant_tag(&digest, bytes.len()), &digest, bytes.len())
    }

    fn http_response(url: &str, content_type: &str, body: &[u8], tainted: bool) -> HttpResponse {
        HttpResponse {
            final_url: Url::parse(url).unwrap(),
            version: None,
            status: 200,
            reason: String::from("OK"),
            headers: vec![(String::from("Content-Type"), content_type.to_owned())],
            body: body.to_vec(),
            encoded_body_size: body.len(),
            duration_ms: 0,
            timing: Default::default(),
            from_cache: false,
            origin_tainted: tainted,
            tls_info: None,
            csp: None,
            nosniff: false,
        }
    }

    #[test]
    fn digest_distinguishes_content_and_length() {
        let _guard = exclusive();
        assert_ne!(content_digest(b"abc"), content_digest(b"abd"));
        assert_ne!(content_digest(b"abc"), content_digest(b"abc\0"));
        assert_ne!(
            content_digest(b"0123456789abcdef"),
            content_digest(b"0123456789abcde")
        );
        assert_eq!(content_digest(b"same bytes"), content_digest(b"same bytes"));
        // Same length, different bytes: the SHA-256 digest differs.
        assert_ne!(content_digest(b"aaaaaaaa"), content_digest(b"aaaaaaab"));
        assert_eq!(representation_tag(b"x").len(), 32);
    }

    #[test]
    fn cache_hits_on_same_bytes_and_invalidates_on_changed_content() {
        let _guard = exclusive();
        let scope = 900_001;
        let bytes = b"\x89PNG_test_body";
        assert!(lookup_simple_image(scope, "https://cache.test/a.png", bytes).is_none());
        let first = image(2, 2, 10);
        store_simple_image(scope, "https://cache.test/a.png", bytes, &first);
        let hit = lookup_simple_image(scope, "https://cache.test/a.png", bytes).unwrap();
        assert_eq!(hit.width, 2);
        assert!(!hit.tainted());

        // Same URL, changed bytes: the fresh lookup never returns the old
        // artifact; the old variant stays addressable only by its own digest.
        let changed = b"different_body";
        assert!(lookup_simple_image(scope, "https://cache.test/a.png", changed).is_none());
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        assert_eq!(stats_for_scope(scope).image_misses, 2);
        assert_eq!(stats_for_scope(scope).entries, 1);
        clear_scope(scope);
    }

    #[test]
    fn same_length_changed_bytes_never_hit() {
        let _guard = exclusive();
        let scope = 900_050;
        let url = "https://cache.test/same-len.js";
        let first = http_response(url, "application/javascript", b"var a = 1;\n", false);
        let second = http_response(url, "application/javascript", b"var a = 2;\n", false);
        assert_eq!(first.body.len(), second.body.len());
        let generation = scope_generation(scope);
        let _ = parse_script_response(&first, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        let other = parse_script_response(&second, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        let mut rt = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.eval_pre_parsed(other).unwrap();
        let value = rt.eval_script("String(globalThis.a)").unwrap();
        assert_eq!(rt.val_to_string(&value), "2");
        assert_eq!(stats_for_scope(scope).script_hits, 0);
        clear_scope(scope);
    }

    #[test]
    fn animated_tainted_and_oversized_images_are_not_stored() {
        let _guard = exclusive();
        let scope = 900_002;
        let bytes = b"tiny";
        let still = image(4, 4, 1);
        store_simple_image(scope, "https://cache.test/still", bytes, &still);
        assert!(lookup_simple_image(scope, "https://cache.test/still", bytes).is_some());

        let animated = ImageResource::from_frames(
            vec![
                ferrum_image::AnimationFrame {
                    image: RgbaImage::new(1, 1),
                    delay_ms: 10,
                },
                ferrum_image::AnimationFrame {
                    image: RgbaImage::new(1, 1),
                    delay_ms: 10,
                },
            ],
            0,
        )
        .unwrap();
        store_simple_image(scope, "https://cache.test/gif", bytes, &animated);
        assert!(lookup_simple_image(scope, "https://cache.test/gif", bytes).is_none());

        let tainted = ImageResource::from(RgbaImage::new(2, 2)).with_origin_taint(true);
        store_simple_image(scope, "https://cache.test/tainted", bytes, &tainted);
        assert!(lookup_simple_image(scope, "https://cache.test/tainted", bytes).is_none());
        clear_scope(scope);
    }

    #[test]
    fn oversized_image_is_rejected() {
        let _guard = exclusive();
        let scope = 900_060;
        let bytes = b"huge";
        // 2600x2600 RGBA = 27.04 MB > MAX_IMAGE_BYTES (24 MiB).
        let oversized = ImageResource::from(RgbaImage::new(2600, 2600));
        assert!(oversized.retained_bytes() > MAX_IMAGE_BYTES);
        store_simple_image(scope, "https://cache.test/huge", bytes, &oversized);
        assert_eq!(stats_for_scope(scope).entries, 0);
        assert!(lookup_simple_image(scope, "https://cache.test/huge", bytes).is_none());
        clear_scope(scope);
    }

    #[test]
    fn decoded_image_cache_reapplies_taint_per_response() {
        let _guard = exclusive();
        let scope = 900_010;
        let mut pixels = RgbaImage::new(2, 2);
        for px in pixels.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[7, 8, 9, 255]);
        }
        let png = pixels.encode_png();
        let url = "https://cache.test/taint.png";
        let tainted = http_response(url, "image/png", &png, true);
        let generation = scope_generation(scope);
        let first = decode_image_response(&tainted, scope, generation, true, true).unwrap();
        assert!(first.tainted(), "a no-CORS cross-origin response must taint pixels");
        // A later CORS-readable response with identical bytes must not inherit
        // taint; the tainted decode was never stored.
        let readable = http_response(url, "image/png", &png, false);
        let second = decode_image_response(&readable, scope, generation, true, false).unwrap();
        assert!(!second.tainted());
        assert_eq!(second.get_pixel(0, 0), [7, 8, 9, 255]);
        // Both readable loads hit the cached untainted decode; the taint flag
        // is never baked into the shared pixels.
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        let third = decode_image_response(&readable, scope, generation, true, false).unwrap();
        assert!(!third.tainted());
        assert_eq!(stats_for_scope(scope).image_hits, 2);
        clear_scope(scope);
    }

    #[test]
    fn cache_control_private_no_store_and_cookies_are_not_cacheable() {
        let _guard = exclusive();
        let mut resp = http_response("https://cache.test/private.png", "image/png", b"x", false);
        assert!(response_cacheable(&resp));
        resp.headers.push((
            String::from("Cache-Control"),
            String::from("private, no-store"),
        ));
        assert!(!response_cacheable(&resp));

        let mut resp = http_response("https://cache.test/vary.png", "image/png", b"x", false);
        resp.headers.push((String::from("Vary"), String::from("*")));
        assert!(!response_cacheable(&resp));

        let mut resp = http_response("https://cache.test/cookie.png", "image/png", b"x", false);
        resp.headers
            .push((String::from("Set-Cookie"), String::from("a=b")));
        assert!(!response_cacheable(&resp));

        for status in [204u16, 205, 206, 304, 404] {
            let mut resp = http_response("https://cache.test/status", "image/png", b"x", false);
            resp.status = status;
            assert!(!response_cacheable(&resp), "status {status} must not be cached");
        }
    }

    #[test]
    fn script_cache_reuses_ast_but_each_runtime_gets_cold_sites() {
        let _guard = exclusive();
        let scope = 900_011;
        let source = b"var counter = 1; globalThis.seen = counter;";
        let resp = http_response(
            "https://cache.test/app.js",
            "application/javascript",
            source,
            false,
        );
        let generation = scope_generation(scope);
        let first = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        let second = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        assert_eq!(stats_for_scope(scope).script_hits, 1);

        let mut rt1 = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt1.eval_pre_parsed(first).unwrap();
        let seen1 = rt1.eval_script("String(globalThis.seen)").unwrap();
        assert_eq!(rt1.val_to_string(&seen1), "1");
        rt1.eval_script("globalThis.seen = 99").unwrap();

        let mut rt2 = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt2.eval_pre_parsed(second).unwrap();
        let seen2 = rt2.eval_script("String(globalThis.seen)").unwrap();
        assert_eq!(
            rt2.val_to_string(&seen2),
            "1",
            "cached AST must run with fresh globals and cold inline caches"
        );
        clear_scope(scope);
    }

    #[test]
    fn hot_loops_and_member_caches_do_not_leak_between_runtimes() {
        let _guard = exclusive();
        let scope = 900_070;
        let source = br#"
            function compute(n) {
                var sum = 0;
                for (var i = 0; i < n; i++) { sum += i; }
                var arr = [{v: 1}, {v: 2}, {v: 3}];
                for (var j = 0; j < arr.length; j++) { sum += arr[j].v; }
                return sum;
            }
            globalThis.compute = compute;
            globalThis.first = compute(5000);
        "#;
        let resp = http_response(
            "https://cache.test/hot.js",
            "application/javascript",
            source,
            false,
        );
        let generation = scope_generation(scope);
        let first = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        // Second runtime gets its AST from the cache (cold clone).
        let second = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        assert_eq!(stats_for_scope(scope).script_hits, 1);
        let mut results = Vec::new();
        for program in [first, second] {
            let mut rt = ferrum_js::JsRuntime::new(
                ferrum_html::parse_html("<!doctype html><body></body>"),
                Url::parse("https://cache.test/").unwrap(),
                ferrum_net::HttpClient::new(),
            );
            rt.eval_pre_parsed(program).unwrap();
            let value = rt
                .eval_script("String(globalThis.first + ':' + compute(5000))")
                .unwrap();
            results.push(rt.val_to_string(&value));
        }
        assert_eq!(results[0], results[1]);
        // compute(5000) = 0..5000 exclusive (12_497_500) + 1+2+3 (6).
        assert_eq!(results[0], "12497506:12497506", "{results:?}");
        clear_scope(scope);
    }

    #[test]
    fn script_parse_errors_are_not_cached_as_success() {
        let _guard = exclusive();
        let scope = 900_012;
        let resp = http_response(
            "https://cache.test/broken.js",
            "application/javascript",
            b"function (",
            false,
        );
        let generation = scope_generation(scope);
        assert!(parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).is_err());
        assert!(parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).is_err());
        let stats = stats_for_scope(scope);
        assert_eq!(stats.script_hits, 0);
        assert_eq!(stats.script_misses, 2);
        assert_eq!(stats.entries, 0);
        clear_scope(scope);
    }

    #[test]
    fn inline_scripts_coexist_per_document() {
        let _guard = exclusive();
        let scope = 900_080;
        let doc = "https://cache.test/inline.html";
        let a = "var inlineA = 1;";
        let b = "var inlineB = 2;";
        let generation = scope_generation(scope);
        for (ordinal, code) in [a, b].into_iter().enumerate() {
            let dig = content_digest(code.as_bytes());
            let variant = variant_tag(&dig, code.len());
            let _ = parse_inline_script(scope, generation, doc, ordinal as u32, true, code, ferrum_js::MAX_AST_BYTES).unwrap();
            let key_url = format!("{doc}#inline-{ordinal}");
            assert!(
                lookup_inline_script(scope, &key_url, variant, &dig, code.len()).is_some(),
                "each inline block keeps its own entry"
            );
        }
        let stats = stats_for_scope(scope);
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.script_misses, 2);
        // A parse that started before a clear must not repopulate the cache.
        let stale_generation = scope_generation(scope);
        clear_scope(scope);
        let _ = parse_inline_script(scope, stale_generation, doc, 2, true, "var late = 3;", ferrum_js::MAX_AST_BYTES).unwrap();
        assert_eq!(
            stats_for_scope(scope).entries,
            0,
            "late inline result after clear is dropped"
        );
        clear_scope(scope);
    }

    #[test]
    fn vary_variants_share_one_url_without_evicting_each_other() {
        let _guard = exclusive();
        let scope = 900_090;
        let url = "https://cache.test/vary.js";
        let first = b"var v = 'a';";
        let second = b"var v = 'b';";
        let generation = scope_generation(scope);
        for body in [first.as_slice(), second.as_slice()] {
            let resp = http_response(url, "application/javascript", body, false);
            let _ = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        }
        // Both variants remain addressable.
        let dig_a = content_digest(first);
        let dig_b = content_digest(second);
        assert!(lookup_script(scope, url, variant_tag(&dig_a, first.len()), &dig_a, first.len()).is_some());
        assert!(lookup_script(scope, url, variant_tag(&dig_b, second.len()), &dig_b, second.len()).is_some());
        assert_eq!(stats_for_scope(scope).entries, 2);
        clear_scope(scope);
    }

    #[test]
    fn clear_origin_removes_only_that_sites_entries() {
        let _guard = exclusive();
        let scope = 900_100;
        let bytes = b"body";
        let image = image(1, 1, 3);
        for url in [
            "https://a.example.com/x.png",
            "https://sub.a.example.com/y.png",
            "https://b.example.org/z.png",
        ] {
            store_simple_image(scope, url, bytes, &image);
        }
        assert_eq!(stats_for_scope(scope).entries, 3);
        let site = SiteDataScope::site(&Url::parse("https://a.example.com/").unwrap()).unwrap();
        clear_origin(scope, &site);
        let stats = stats_for_scope(scope);
        assert_eq!(stats.entries, 1, "only the other site survives");
        assert!(lookup_simple_image(scope, "https://a.example.com/x.png", bytes).is_none());
        assert!(lookup_simple_image(scope, "https://sub.a.example.com/y.png", bytes).is_none());
        assert!(lookup_simple_image(scope, "https://b.example.org/z.png", bytes).is_some());
        // `SiteDataScope::all()` is a full scope clear.
        clear_origin(scope, &SiteDataScope::all());
        assert_eq!(stats_for_scope(scope).entries, 0);
        clear_scope(scope);
    }

    #[test]
    fn lru_evicts_least_recently_used_entry_and_isolates_scopes() {
        let _guard = exclusive();
        let scope = 900_003;
        let other = 900_004;
        let key = |i: usize| format!("https://cache.test/{i}");
        let bytes = b"same tiny image";
        let tiny = image(1, 1, 3);
        store_simple_image(scope, &key(0), bytes, &tiny);
        store_simple_image(other, &key(0), bytes, &tiny);
        assert_eq!(stats_for_scope(scope).entries, 1);
        assert_eq!(stats_for_scope(other).entries, 1);
        let _ = lookup_simple_image(scope, &key(0), bytes).unwrap();
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        assert_eq!(stats_for_scope(other).image_hits, 0);
        clear_scope(scope);
        clear_scope(other);

        store_simple_image(scope, &key(0), bytes, &tiny);
        store_simple_image(scope, &key(1), bytes, &tiny);
        for i in 2..MAX_ENTRIES {
            store_simple_image(scope, &key(i), bytes, &tiny);
        }
        assert_eq!(stats_for_scope(scope).entries, MAX_ENTRIES);
        let _ = lookup_simple_image(scope, &key(0), bytes).unwrap();
        store_simple_image(scope, &key(MAX_ENTRIES), bytes, &tiny);
        assert_eq!(stats_for_scope(scope).entries, MAX_ENTRIES);
        assert!(stats_for_scope(scope).evictions >= 1);
        assert!(
            lookup_simple_image(scope, &key(0), bytes).is_some(),
            "recently used entry must survive LRU eviction"
        );
        assert!(
            lookup_simple_image(scope, &key(1), bytes).is_none(),
            "least recently used entry must be evicted"
        );
        clear_scope(scope);
    }

    #[test]
    fn byte_budget_counts_full_mip_pyramid_ceiling_and_url() {
        let _guard = exclusive();
        let scope = 900_110;
        let bytes = b"budget";
        let image = image(64, 64, 7);
        image.prewarm_mip_pyramid();
        let ceiling = image.retained_bytes_ceiling();
        let expected = ceiling + "https://cache.test/mips.png".len();
        store_simple_image(scope, "https://cache.test/mips.png", bytes, &image);
        let stats = stats_for_scope(scope);
        assert_eq!(
            stats.bytes, expected,
            "image accounting must charge the full lazy mip ceiling and the key URL"
        );
        assert!(ceiling > image.retained_bytes());
        assert!(image.retained_bytes() >= image.decoded_byte_len());
        // A later thumbnail pass that builds more levels cannot exceed the
        // budgeted size.
        let _ = image.for_display(1.0, 1.0);
        assert!(image.retained_bytes() <= ceiling);
        clear_scope(scope);
    }

    #[test]
    fn generation_guard_drops_late_external_inserts_after_clear() {
        let _guard = exclusive();
        let scope = 900_130;
        let url = "https://cache.test/late.png";
        let bytes = b"late image";
        let image = image(2, 2, 5);
        let stale = scope_generation(scope);
        clear_all();
        store_simple_image_at(scope, stale, url, bytes, &image);
        assert_eq!(
            stats_for_scope(scope).entries,
            0,
            "a clear that raced the decode must win over a late external insert"
        );
        let fresh = scope_generation(scope);
        store_simple_image_at(scope, fresh, url, bytes, &image);
        assert_eq!(stats_for_scope(scope).entries, 1);
        clear_scope(scope);
    }

    #[test]
    fn generation_guard_drops_late_script_parse_after_clear() {
        let _guard = exclusive();
        let scope = 900_131;
        let resp = http_response(
            "https://cache.test/late.js",
            "application/javascript",
            b"var late = 1;",
            false,
        );
        let stale = scope_generation(scope);
        clear_all();
        assert!(parse_script_response(&resp, scope, stale, true, ferrum_js::MAX_AST_BYTES).is_ok());
        assert_eq!(
            stats_for_scope(scope).entries,
            0,
            "a background parse captured before a clear must not repopulate the cache"
        );
        clear_scope(scope);
    }

    #[test]
    fn vary_variants_beyond_the_cap_evict_the_oldest() {
        let _guard = exclusive();
        let scope = 900_132;
        let url = "https://cache.test/vary5.js";
        let bodies: Vec<Vec<u8>> = (0..MAX_VARIANTS + 1)
            .map(|i| format!("var v = '{i}';").into_bytes())
            .collect();
        let generation = scope_generation(scope);
        for body in &bodies {
            let resp = http_response(url, "application/javascript", body, false);
            let _ = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        }
        assert_eq!(stats_for_scope(scope).entries, MAX_VARIANTS);
        let first = &bodies[0];
        let dig = content_digest(first);
        assert!(
            lookup_script(scope, url, variant_tag(&dig, first.len()), &dig, first.len()).is_none(),
            "the oldest Vary variant of one URL is evicted at the cap"
        );
        for body in &bodies[1..] {
            let dig = content_digest(body);
            assert!(
                lookup_script(scope, url, variant_tag(&dig, body.len()), &dig, body.len()).is_some()
            );
        }
        clear_scope(scope);
    }

    #[test]
    fn inline_cap_still_updates_an_existing_block() {
        let _guard = exclusive();
        let scope = 900_133;
        let doc = "https://cache.test/full-inline.html";
        let generation = scope_generation(scope);
        let code = "var block = 1;";
        for ordinal in 0..MAX_INLINE_PER_DOCUMENT as u32 {
            let _ = parse_inline_script(scope, generation, doc, ordinal, true, code, ferrum_js::MAX_AST_BYTES).unwrap();
        }
        assert_eq!(stats_for_scope(scope).entries, MAX_INLINE_PER_DOCUMENT);
        // A changed block with the same `#inline-0` identity is accepted at the
        // cap: it replaces the block instead of being silently dropped, and it
        // does not add a stale extra variant.
        let changed = "var block = 2;";
        let _ = parse_inline_script(scope, generation, doc, 0, true, changed, ferrum_js::MAX_AST_BYTES).unwrap();
        assert_eq!(stats_for_scope(scope).entries, MAX_INLINE_PER_DOCUMENT);
        let key_url = format!("{doc}#inline-0");
        let changed_digest = content_digest(changed.as_bytes());
        assert!(
            lookup_inline_script(
                scope,
                &key_url,
                variant_tag(&changed_digest, changed.len()),
                &changed_digest,
                changed.len(),
            )
            .is_some(),
            "an updated inline block must replace the cached one"
        );
        let stale_digest = content_digest(code.as_bytes());
        assert!(
            lookup_inline_script(
                scope,
                &key_url,
                variant_tag(&stale_digest, code.len()),
                &stale_digest,
                code.len(),
            )
            .is_none(),
            "the previous representation of that block is dropped"
        );
        clear_scope(scope);
    }

    #[test]
    fn clear_origin_also_clears_ephemeral_scope_records() {
        let _guard = exclusive();
        let profile = 900_134;
        let ephemeral = ephemeral_scope();
        let other = ephemeral_scope();
        let bytes = b"img";
        let pixel = image(1, 1, 4);
        let site = SiteDataScope::site(&Url::parse("https://a.example.com/").unwrap()).unwrap();
        store_simple_image(profile, "https://a.example.com/x.png", bytes, &pixel);
        store_simple_image(ephemeral, "https://a.example.com/x.png", bytes, &pixel);
        store_simple_image(other, "https://b.example.org/y.png", bytes, &pixel);
        clear_origin(profile, &site);
        assert_eq!(stats_for_scope(profile).entries, 0);
        assert_eq!(
            stats_for_scope(ephemeral).entries,
            0,
            "an opaque context of that origin must not survive a site-data clear"
        );
        assert_eq!(stats_for_scope(other).entries, 1);
        clear_scope(profile);
        clear_scope(ephemeral);
        clear_scope(other);
    }

    #[test]
    fn release_ephemeral_scopes_only_frees_unreferenced_scopes() {
        let _guard = exclusive();
        let profile = 900_135;
        let live = ephemeral_scope();
        let retired = ephemeral_scope();
        let bytes = b"img";
        let pixel = image(1, 1, 6);
        store_simple_image(live, "https://cache.test/live.png", bytes, &pixel);
        store_simple_image(retired, "https://cache.test/retired.png", bytes, &pixel);
        release_ephemeral_scopes(&[live, retired, retired, profile], &[profile, live]);
        assert_eq!(stats_for_scope(live).entries, 1);
        assert_eq!(stats_for_scope(retired).entries, 0);
        release_ephemeral_scopes(&[retired], &[profile]);
        assert_eq!(stats_for_scope(retired).entries, 0);
        clear_scope(profile);
        clear_scope(live);
    }

    #[test]
    fn installed_init_base_derives_unique_scopes_without_process_collisions() {
        let _guard = exclusive();
        // Two independent document processes get distinct host-issued bases,
        // as after Init in two renderer processes; `ephemeral_scope_for` must
        // yield B|1, B|2 within each base and never collide across bases.
        let base_a = crate::resource_cache_host::allocate_ephemeral_scope_base(0);
        let base_b = crate::resource_cache_host::allocate_ephemeral_scope_base(0);
        assert_ne!(base_a, base_b);
        assert!(is_ephemeral_base(base_a));
        assert!(is_ephemeral_base(base_b));
        let a1 = ephemeral_scope_for(base_a);
        let a2 = ephemeral_scope_for(base_a);
        let b1 = ephemeral_scope_for(base_b);
        let b2 = ephemeral_scope_for(base_b);
        assert_eq!(a1, base_a | 1);
        assert_eq!(a2, base_a | 2);
        assert_eq!(b1, base_b | 1);
        assert_eq!(b2, base_b | 2);
        assert_ne!(a1, b1);
        assert_ne!(a2, b2);
        assert_ne!(a1, a2);
        assert_ne!(b1, b2);
        // The legacy layout `(1<<63)|1` is not reached by any of them.
        assert_ne!(a1, (1u64 << 63) | 1);
        assert_ne!(b1, (1u64 << 63) | 1);
        clear_scope(a1);
        clear_scope(a2);
        clear_scope(b1);
        clear_scope(b2);
        // `set_ephemeral_scope_base` installs the Init base for this process
        // and `ephemeral_scope()` derives B|1, B|2 from it.
        let base_c = crate::resource_cache_host::allocate_ephemeral_scope_base(0);
        assert!(set_ephemeral_scope_base(base_c));
        assert_eq!(ephemeral_scope(), base_c | 1);
        assert_eq!(ephemeral_scope(), base_c | 2);
        assert!(!set_ephemeral_scope_base(0));
        assert!(!set_ephemeral_scope_base(42));
        clear_ephemeral_scope_base();
    }

    #[test]
    fn inline_scripts_are_bounded_per_document() {
        let _guard = exclusive();
        let scope = 900_120;
        let doc = "https://cache.test/many-inline.html";
        let generation = scope_generation(scope);
        let code = "var shared = 1;";
        let digest = content_digest(code.as_bytes());
        let variant = variant_tag(&digest, code.len());
        // Storing the same block repeatedly must not create extra entries.
        for _ in 0..3 {
            let _ = parse_inline_script(scope, generation, doc, 0, true, code, ferrum_js::MAX_AST_BYTES).unwrap();
        }
        assert_eq!(stats_for_scope(scope).entries, 1);
        // Distinct ordinals up to the cap are kept; the cap then rejects more.
        for ordinal in 1..(MAX_INLINE_PER_DOCUMENT as u32 + 4) {
            let _ = parse_inline_script(scope, generation, doc, ordinal, true, code, ferrum_js::MAX_AST_BYTES).unwrap();
        }
        let stats = stats_for_scope(scope);
        assert_eq!(
            stats.entries, MAX_INLINE_PER_DOCUMENT,
            "per-document inline cache must stay bounded"
        );
        for ordinal in 0..MAX_INLINE_PER_DOCUMENT as u32 {
            let key_url = format!("{doc}#inline-{ordinal}");
            assert!(
                lookup_inline_script(scope, &key_url, variant, &digest, code.len()).is_some(),
                "inline block {ordinal} must stay addressable"
            );
        }
        let over = format!("{doc}#inline-{}", MAX_INLINE_PER_DOCUMENT);
        assert!(lookup_inline_script(scope, &over, variant, &digest, code.len()).is_none());
        clear_scope(scope);
    }

    #[test]
    fn clear_origin_also_drops_inline_scripts_of_that_document() {
        let _guard = exclusive();
        let scope = 900_121;
        let doc = "https://a.example.com/page.html";
        let other = "https://b.example.org/page.html";
        let generation = scope_generation(scope);
        let code = "var marker = 1;";
        let digest = content_digest(code.as_bytes());
        let variant = variant_tag(&digest, code.len());
        for url in [doc, other] {
            let _ = parse_inline_script(scope, generation, url, 0, true, code, ferrum_js::MAX_AST_BYTES).unwrap();
        }
        assert_eq!(stats_for_scope(scope).entries, 2);
        let site = SiteDataScope::site(&Url::parse("https://a.example.com/").unwrap()).unwrap();
        clear_origin(scope, &site);
        assert_eq!(stats_for_scope(scope).entries, 1);
        let cleared = format!("{doc}#inline-0");
        assert!(lookup_inline_script(scope, &cleared, variant, &digest, code.len()).is_none());
        let kept = format!("{other}#inline-0");
        assert!(lookup_inline_script(scope, &kept, variant, &digest, code.len()).is_some());
        clear_scope(scope);
    }

    #[test]
    fn pre_parsed_clone_is_cold_for_a_second_runtime() {
        let _guard = exclusive();
        let scope = 900_122;
        let source = br#"
            var sum = 0;
            for (var i = 0; i < 200; i++) { sum += i; }
            globalThis.total = sum;
        "#;
        let resp = http_response("https://cache.test/clone.js", "application/javascript", source, false);
        let parsed = parse_script_response(&resp, scope, scope_generation(scope), true, ferrum_js::MAX_AST_BYTES).unwrap();
        let mut first = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        first.eval_pre_parsed(parsed.clone()).unwrap();
        let value = first.eval_script("String(globalThis.total)").unwrap();
        assert_eq!(first.val_to_string(&value), "19900");
        // `Clone` must deep-copy: the second runtime sees its own cold AST.
        let mut second = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        second.eval_pre_parsed(parsed).unwrap();
        let value = second.eval_script("String(globalThis.total)").unwrap();
        assert_eq!(second.val_to_string(&value), "19900");
        clear_scope(scope);
    }

    #[test]
    fn cold_cloned_scripts_get_distinct_tagged_template_sites() {
        let _guard = exclusive();
        let scope = 900_140;
        let source = br#"
            globalThis.__templateSeen = globalThis.__templateSeen || [];
            function __tag(strings) { __templateSeen.push(strings); return strings; }
            function __useTemplate() { return __tag`a${1}b`; }
            __useTemplate();
        "#;
        let resp = http_response(
            "https://cache.test/template.js",
            "application/javascript",
            source,
            false,
        );
        let generation = scope_generation(scope);
        let first = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        let second = parse_script_response(&resp, scope, generation, true, ferrum_js::MAX_AST_BYTES).unwrap();
        assert_eq!(stats_for_scope(scope).script_hits, 1);

        fn template_parts(
            stmts: &[ferrum_js::ast::JsStmt],
            out: &mut Vec<std::sync::Arc<ferrum_js::ast::TemplateParts>>,
        ) {
            for stmt in stmts {
                match stmt {
                    ferrum_js::ast::JsStmt::Expr(ferrum_js::ast::JsExpr::TaggedTemplate(tt))
                    | ferrum_js::ast::JsStmt::Return(Some(
                        ferrum_js::ast::JsExpr::TaggedTemplate(tt),
                    )) => {
                        out.push(std::sync::Arc::clone(&tt.parts));
                    }
                    ferrum_js::ast::JsStmt::FuncDecl(func) => template_parts(&func.body, out),
                    ferrum_js::ast::JsStmt::Block(list) => template_parts(list, out),
                    _ => {}
                }
            }
        }
        // Keep both parts allocations alive so the runtime cannot reuse the
        // first allocation's address for the second parse site.
        let mut first_parts = Vec::new();
        template_parts(first.stmts(), &mut first_parts);
        let mut second_parts = Vec::new();
        template_parts(second.stmts(), &mut second_parts);
        assert_eq!(first_parts.len(), 1);
        assert_eq!(second_parts.len(), 1);
        assert!(
            !std::sync::Arc::ptr_eq(&first_parts[0], &second_parts[0]),
            "a cached cold clone must not share the original's TemplateParts"
        );

        let mut rt = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.eval_pre_parsed(first).unwrap();
        let value = |rt: &mut ferrum_js::JsRuntime, expr: &str| {
            let value = rt.eval_script(expr).unwrap();
            rt.val_to_string(&value)
        };
        assert_eq!(value(&mut rt, "String(__templateSeen.length)"), "1");
        // A second load of the same cached script is a separate parse site:
        // it must receive its own template object, not the first load's.
        rt.eval_pre_parsed(second).unwrap();
        assert_eq!(value(&mut rt, "String(__templateSeen.length)"), "2");
        assert_eq!(
            value(&mut rt, "String(__templateSeen[1] === __templateSeen[0])"),
            "false",
            "separate cold clones must not share a template object"
        );
        // Re-entering the second parse site keeps its own template object.
        assert_eq!(
            value(&mut rt, "String(__useTemplate() === __templateSeen[1])"),
            "true"
        );
        assert_eq!(value(&mut rt, "String(__templateSeen.length)"), "3");
        assert_eq!(
            value(&mut rt, "String(__templateSeen[2] === __templateSeen[0])"),
            "false"
        );
        drop(first_parts);
        drop(second_parts);
        clear_scope(scope);
    }

    #[test]
    fn cached_script_follows_the_loading_tabs_ast_budget() {
        let _guard = exclusive();
        let scope = 900_141;
        let mib = 1024 * 1024;
        let resp = http_response(
            "https://cache.test/budget.js",
            "application/javascript",
            b"function f() { return eval('1 + 1'); }",
            false,
        );
        let generation = scope_generation(scope);
        let first = parse_script_response(&resp, scope, generation, true, 512 * mib).unwrap();
        assert_eq!(first.ast_budget(), 512 * mib);
        assert!(first.ast_bytes() > 0);
        assert_eq!(stats_for_scope(scope).script_misses, 1);
        // The stored AST was parsed under the first tab's budget; a hit hands
        // out a clone bound to the loading tab's own budget.
        let cached = parse_script_response(&resp, scope, generation, true, 1024 * mib).unwrap();
        assert_eq!(
            cached.ast_budget(),
            1024 * mib,
            "a cache hit re-binds the loading tab's budget"
        );
        assert_eq!(cached.ast_bytes(), first.ast_bytes());
        let again = parse_script_response(&resp, scope, generation, true, 256 * mib).unwrap();
        assert_eq!(again.ast_budget(), 256 * mib, "each hit binds its own budget");
        assert_eq!(first.ast_budget(), 512 * mib, "earlier clones are independent");
        clear_scope(scope);
    }

    #[test]
    fn generation_guard_drops_late_style_after_clear_origin() {
        let _guard = exclusive();
        let scope = 900_141;
        let css = "body{color:red}";
        let url = "https://a.example.com/site.css";
        let digest = content_digest(css.as_bytes());
        let variant = variant_tag(&digest, css.len());
        let sheet = ferrum_css::parse_stylesheet(css);
        let stale = scope_generation(scope);
        let site = SiteDataScope::site(&Url::parse("https://a.example.com/").unwrap()).unwrap();
        clear_origin(scope, &site);
        // The style parse captured `stale` before a site-data clear; it must
        // not repopulate the cleared scope.
        store_style(scope, stale, url, variant, digest, css.len(), &sheet);
        assert_eq!(stats_for_scope(scope).entries, 0);
        assert!(lookup_style(scope, url, variant, &digest, css.len()).is_none());
        let fresh = scope_generation(scope);
        store_style(scope, fresh, url, variant, digest, css.len(), &sheet);
        assert_eq!(stats_for_scope(scope).entries, 1);
        assert!(lookup_style(scope, url, variant, &digest, css.len()).is_some());
        clear_scope(scope);
    }

    #[test]
    fn cacheable_false_skips_lookup_and_store() {
        let _guard = exclusive();
        let scope = 900_123;
        let resp = http_response(
            "https://cache.test/no-store.js",
            "application/javascript",
            b"var secret = 1;",
            false,
        );
        let generation = scope_generation(scope);
        assert!(parse_script_response(&resp, scope, generation, false, ferrum_js::MAX_AST_BYTES).is_ok());
        assert!(parse_script_response(&resp, scope, generation, false, ferrum_js::MAX_AST_BYTES).is_ok());
        let stats = stats_for_scope(scope);
        assert_eq!(stats.entries, 0);
        assert_eq!(stats.script_hits, 0);
        assert_eq!(stats.script_misses, 0);
        clear_scope(scope);
    }
}
