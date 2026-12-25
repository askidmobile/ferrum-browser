//! Bounded LRU caches for *processed* resources (decoded pixels, parsed CSS,
//! decoded fonts, pre-parsed scripts) shared across navigations/reloads and
//! between tabs of the same profile scope.
//!
//! Network caching already lives in `ferrum_net::HttpCache`. Re-parsing and
//! re-decoding the same bytes after F5/revisit dominates the remaining page
//! assembly time, so this layer stores the immutable result of that work.
//!
//! Every entry is validated against a 128-bit fingerprint of the freshly
//! received bytes (plus the byte length) and a URL. Reload/bypass still runs
//! the normal network request; only when the returned representation is
//! byte-identical is the previous processed artifact reused. Changed content
//! invalidates the old entry. Document-specific state (`Stylesheet::owner`/
//! `scope`, `ComputedStyle`, animation frame cursors, JS globals/realm) is
//! never stored here.
//!
//! Scope: entries are keyed by [`BrowserStorage::resource_cache_scope`], a
//! random-ish monotonically assigned id copied to tabs of one profile. An
//! isolated `new_isolated` session, an opaque popup (fresh `HttpCache`) and
//! private/separate profiles therefore never observe each other's entries.
//!
//! [`BrowserStorage::resource_cache_scope`]: crate::storage::BrowserStorage::resource_cache_scope

use ferrum_css::Stylesheet;
use ferrum_image::ImageResource;
use ferrum_js::PreParsedScript;
use ferrum_net::HttpResponse;
use ferrum_render::TrueTypeFont;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Total RAM budget across all scopes of this process.
pub const MAX_TOTAL_BYTES: usize = 192 * 1024 * 1024;
/// Maximum number of processed entries retained across all scopes.
pub const MAX_ENTRIES: usize = 1024;
/// Largest single decoded static image (RGBA bytes) accepted into the cache.
pub const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;
/// Largest single parsed stylesheet (estimated AST bytes).
pub const MAX_STYLE_BYTES: usize = 16 * 1024 * 1024;
/// Largest single decoded web font (estimated storage bytes).
pub const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
/// Largest single pre-parsed classic script (estimated AST bytes, ~12x source).
pub const MAX_SCRIPT_BYTES: usize = 160 * 1024 * 1024;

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
enum CacheKind {
    Image,
    Style,
    Font,
    Script,
    InlineScript,
}

impl CacheKind {
    fn slot(self) -> usize {
        match self {
            Self::Image => 0,
            Self::Style => 1,
            Self::Font => 2,
            Self::Script | Self::InlineScript => 3,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    scope: u64,
    kind: CacheKind,
    url: String,
}

#[derive(Clone)]
enum Value {
    Image(ImageResource),
    Style(Arc<Stylesheet>),
    Font(Arc<TrueTypeFont>),
    Script(Arc<PreParsedScript>),
}

struct Entry {
    fingerprint: u128,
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

/// Deterministic fast 128-bit content fingerprint (two independent mixed
/// lanes). Used only to confirm that freshly received bytes are byte-identical
/// to the cached representation; it is not an integrity/security hash.
pub fn content_fingerprint(bytes: &[u8]) -> u128 {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        h1 ^= word.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h1 = h1.rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
        h2 ^= word.rotate_left(31).wrapping_add(h1);
        h2 = h2.rotate_left(23).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    let rest = chunks.remainder();
    let mut tail = [0u8; 8];
    tail[..rest.len()].copy_from_slice(rest);
    let word = u64::from_le_bytes(tail);
    h1 ^= word ^ (rest.len() as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    h1 = h1.rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h1 ^ (bytes.len() as u64).rotate_left(17);
    h2 = h2.rotate_left(23).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h1 ^= h2;
    h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (u128::from(h1) << 64) | u128::from(h2)
}

/// Whether the HTTP response may be retained in the processed cache.
/// `Cache-Control: no-store` responses are never stored (nor reused).
pub(crate) fn response_cacheable(resp: &HttpResponse) -> bool {
    if resp.status == 0 || resp.status >= 400 {
        return false;
    }
    let no_store = resp.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("cache-control")
            && value.split(',').any(|part| {
                part.trim()
                    .split('=')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("no-store")
            })
    });
    !no_store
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
    fingerprint: u128,
    len: usize,
) -> Option<Value> {
    let mut store = lock_store();
    let key = Key {
        scope,
        kind,
        url: url.to_owned(),
    };
    let seq = store.seq.wrapping_add(1);
    let hit = store.entries.get_mut(&key).and_then(|entry| {
        (entry.fingerprint == fingerprint && entry.len == len).then(|| {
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
    // A cached artifact for this URL whose bytes changed is invalidated now.
    store.entries.remove(&key);
    None
}

fn insert_value(
    scope: u64,
    kind: CacheKind,
    url: &str,
    fingerprint: u128,
    len: usize,
    value: Value,
    bytes: usize,
    max_entry: usize,
) {
    let bytes = bytes.max(1);
    let key = Key {
        scope,
        kind,
        url: url.to_owned(),
    };
    let mut store = lock_store();
    // Replacing the same URL (or rejecting oversized content) drops any stale
    // artifact so a changed resource never keeps its old processed copy.
    let _ = store.entries.remove(&key);
    if bytes > max_entry || bytes > MAX_TOTAL_BYTES {
        let counters = store.counters(scope);
        counters.inserts = counters.inserts.saturating_add(1);
        return;
    }
    let seq = store.seq.wrapping_add(1);
    store.seq = seq;
    store.entries.insert(
        key,
        Entry {
            fingerprint,
            len,
            bytes,
            last_used: seq,
            value,
        },
    );
    let counters = store.counters(scope);
    counters.inserts = counters.inserts.saturating_add(1);
    loop {
        let total_bytes: usize = store.entries.values().map(|e| e.bytes).sum();
        if store.entries.len() <= MAX_ENTRIES && total_bytes <= MAX_TOTAL_BYTES {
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
        if let Some(old) = store.entries.remove(&oldest) {
            let counters = store.counters(oldest.scope);
            counters.evictions = counters.evictions.saturating_add(1);
        }
    }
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

/// Drops all entries and counters belonging to one profile scope.
pub fn clear_scope(scope: u64) {
    let mut store = lock_store();
    store.entries.retain(|key, _| key.scope != scope);
    store.scopes.remove(&scope);
}

/// Drops all processed-resource cache entries (used by tests/shutdown).
pub fn clear_all() {
    let mut store = lock_store();
    store.entries.clear();
    store.scopes.clear();
    store.seq = 0;
}

pub(crate) fn lookup_image(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
) -> Option<ImageResource> {
    match lookup_value(scope, CacheKind::Image, url, fingerprint, len) {
        Some(Value::Image(image)) => Some(image),
        _ => None,
    }
}

pub(crate) fn store_image(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
    image: &ImageResource,
) {
    // Animated images keep a per-tab playback cursor and can be very large;
    // they are always decoded fresh instead of retained here. Tainted pixels
    // (no-CORS cross-origin) are never stored, so a later readable response
    // with identical bytes cannot inherit taint from another request.
    if image.is_animated() || image.tainted() {
        return;
    }
    let bytes = image.decoded_byte_len();
    if bytes > MAX_IMAGE_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Image,
        url,
        fingerprint,
        len,
        Value::Image(image.clone()),
        bytes,
        MAX_IMAGE_BYTES,
    );
}

pub(crate) fn lookup_style(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
) -> Option<Stylesheet> {
    match lookup_value(scope, CacheKind::Style, url, fingerprint, len) {
        Some(Value::Style(sheet)) => Some(sheet.as_ref().clone()),
        _ => None,
    }
}

fn estimate_style_bytes(sheet: &Stylesheet, source_len: usize) -> usize {
    let mut bytes = 256usize.saturating_add(sheet.rules.len().saturating_mul(96));
    for rule in &sheet.rules {
        bytes = bytes
            .saturating_add(rule.selectors.len().saturating_mul(64))
            .saturating_add(rule.declarations.len().saturating_mul(48));
        if let Some(media) = &rule.media_condition {
            bytes = bytes.saturating_add(media.len());
        }
        for decl in &rule.declarations {
            bytes = bytes
                .saturating_add(decl.property.len())
                .saturating_add(decl.value.len())
                .saturating_add(32);
        }
    }
    for face in &sheet.font_faces {
        bytes = bytes
            .saturating_add(face.family.len())
            .saturating_add(64)
            .saturating_add(face.ranges.len().saturating_mul(8));
        for source in &face.sources {
            bytes = bytes.saturating_add(source.len()).saturating_add(24);
        }
    }
    for import in &sheet.imports {
        bytes = bytes.saturating_add(import.len()).saturating_add(16);
    }
    for rule in &sheet.import_rules {
        bytes = bytes
            .saturating_add(rule.url.len())
            .saturating_add(rule.layer.as_ref().map_or(0, String::len))
            .saturating_add(rule.supports.as_ref().map_or(0, String::len))
            .saturating_add(rule.media.as_ref().map_or(0, String::len))
            .saturating_add(96);
    }
    bytes.saturating_add(sheet.keyframes.len().saturating_mul(128))
        .saturating_add(source_len / 2)
}

pub(crate) fn store_style(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
    source_len: usize,
    sheet: &Stylesheet,
) {
    // Never retain document-bound owner/scope on the shared template.
    let mut template = sheet.clone();
    template.owner = None;
    template.scope = None;
    let bytes = estimate_style_bytes(&template, source_len);
    if bytes > MAX_STYLE_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Style,
        url,
        fingerprint,
        len,
        Value::Style(Arc::new(template)),
        bytes,
        MAX_STYLE_BYTES,
    );
}

pub(crate) fn lookup_font(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
) -> Option<Arc<TrueTypeFont>> {
    match lookup_value(scope, CacheKind::Font, url, fingerprint, len) {
        Some(Value::Font(font)) => Some(font),
        _ => None,
    }
}

pub(crate) fn store_font(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
    font: &Arc<TrueTypeFont>,
) {
    let bytes = font.storage_bytes();
    if bytes > MAX_FONT_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Font,
        url,
        fingerprint,
        len,
        Value::Font(Arc::clone(font)),
        bytes,
        MAX_FONT_BYTES,
    );
}

fn script_cache_bytes(source_len: usize) -> usize {
    // AST allocation is roughly an order of magnitude larger than source
    // (large real-world bundles measured ~12x in parser budget comments).
    source_len.saturating_mul(12).saturating_add(512)
}

pub(crate) fn lookup_script(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
) -> Option<PreParsedScript> {
    match lookup_value(scope, CacheKind::Script, url, fingerprint, len) {
        Some(Value::Script(script)) => Some(script.as_ref().clone()),
        _ => None,
    }
}

pub(crate) fn store_script(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
    source_len: usize,
    script: &PreParsedScript,
) {
    let bytes = script_cache_bytes(source_len);
    if bytes > MAX_SCRIPT_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::Script,
        url,
        fingerprint,
        len,
        Value::Script(Arc::new(script.clone())),
        bytes,
        MAX_SCRIPT_BYTES,
    );
}

pub(crate) fn lookup_inline_script(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
) -> Option<PreParsedScript> {
    match lookup_value(scope, CacheKind::InlineScript, url, fingerprint, len) {
        Some(Value::Script(script)) => Some(script.as_ref().clone()),
        _ => None,
    }
}

pub(crate) fn store_inline_script(
    scope: u64,
    url: &str,
    fingerprint: u128,
    len: usize,
    source_len: usize,
    script: &PreParsedScript,
) {
    let bytes = script_cache_bytes(source_len);
    if bytes > MAX_SCRIPT_BYTES {
        return;
    }
    insert_value(
        scope,
        CacheKind::InlineScript,
        url,
        fingerprint,
        len,
        Value::Script(Arc::new(script.clone())),
        bytes,
        MAX_SCRIPT_BYTES,
    );
}

/// Decodes an image response or reuses a cached untainted decoded image.
/// `taint` is applied per response, so the shared artifact never weakens
/// CORS/SOP canvas isolation.
pub(crate) fn decode_image_response(
    resp: &HttpResponse,
    scope: u64,
    cacheable: bool,
    taint: bool,
) -> Option<ImageResource> {
    let len = resp.body.len();
    let fingerprint = content_fingerprint(&resp.body);
    let url = resp.final_url.to_string();
    if cacheable
        && let Some(image) = lookup_image(scope, &url, fingerprint, len)
    {
        return Some(image.with_origin_taint(taint));
    }
    let image = ferrum_image::decode_image_resource(&resp.body).ok()?;
    image.prewarm_mip_pyramid();
    if cacheable {
        // Store the untainted decode; `taint` is per-request (CORS/SOP).
        store_image(scope, &url, fingerprint, len, &image);
    }
    Some(image.with_origin_taint(taint))
}

/// Pre-parses a classic script response or reuses the cached AST. Parse
/// failures are returned but never cached as success.
pub(crate) fn parse_script_response(
    resp: &HttpResponse,
    scope: u64,
    cacheable: bool,
) -> Result<PreParsedScript, String> {
    let code = resp.text();
    parse_script_text(scope, &resp.final_url.to_string(), &code, cacheable, false)
}

pub(crate) fn parse_inline_script(
    scope: u64,
    document_url: &str,
    code: &str,
) -> Result<PreParsedScript, String> {
    parse_script_text(scope, document_url, code, true, true)
}

fn parse_script_text(
    scope: u64,
    url: &str,
    code: &str,
    cacheable: bool,
    inline: bool,
) -> Result<PreParsedScript, String> {
    let len = code.len();
    let fingerprint = content_fingerprint(code.as_bytes());
    if cacheable {
        let cached = if inline {
            lookup_inline_script(scope, url, fingerprint, len)
        } else {
            lookup_script(scope, url, fingerprint, len)
        };
        if let Some(script) = cached {
            return Ok(script);
        }
    }
    let parsed = ferrum_js::pre_parse_script_with_url(code, Some(url));
    if let Ok(script) = &parsed
        && cacheable
    {
        if inline {
            store_inline_script(scope, url, fingerprint, len, len, script);
        } else {
            store_script(scope, url, fingerprint, len, len, script);
        }
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_image::RgbaImage;

    fn exclusive() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn image(w: u32, h: u32, shade: u8) -> ImageResource {
        let mut rgba = RgbaImage::new(w, h);
        for px in rgba.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[shade, shade, shade, 255]);
        }
        ImageResource::from(rgba)
    }

    #[test]
    fn fingerprint_distinguishes_content_and_length() {
        let _guard = exclusive();
        assert_ne!(content_fingerprint(b"abc"), content_fingerprint(b"abd"));
        assert_ne!(content_fingerprint(b"abc"), content_fingerprint(b"abc\0"));
        assert_ne!(
            content_fingerprint(b"0123456789abcdef"),
            content_fingerprint(b"0123456789abcde")
        );
        assert_eq!(
            content_fingerprint(b"same bytes"),
            content_fingerprint(b"same bytes")
        );
    }

    #[test]
    fn cache_hits_on_same_bytes_and_invalidates_on_changed_content() {
        let _guard = exclusive();
        let scope = 900_001;
        let bytes = b"\x89PNG_test_body";
        let fp = content_fingerprint(bytes);
        assert!(lookup_image(scope, "https://cache.test/a.png", fp, bytes.len()).is_none());
        let first = image(2, 2, 10);
        store_image(scope, "https://cache.test/a.png", fp, bytes.len(), &first);
        let hit = lookup_image(scope, "https://cache.test/a.png", fp, bytes.len()).unwrap();
        assert_eq!(hit.width, 2);
        assert!(!hit.tainted());

        // Changed bytes at the same URL miss and drop the old artifact.
        let changed = content_fingerprint(b"different");
        assert!(lookup_image(scope, "https://cache.test/a.png", changed, 9).is_none());
        assert_eq!(stats_for_scope(scope).entries, 0);
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        assert_eq!(stats_for_scope(scope).image_misses, 2);
        clear_scope(scope);
    }

    #[test]
    fn animated_and_oversized_images_are_not_stored() {
        let _guard = exclusive();
        let scope = 900_002;
        let fp = content_fingerprint(b"x");
        let big = image(4, 4, 1);
        store_image(scope, "https://cache.test/anim", fp, 1, &big);
        assert!(lookup_image(scope, "https://cache.test/anim", fp, 1).is_some());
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
        store_image(scope, "https://cache.test/gif", fp, 1, &animated);
        assert!(lookup_image(scope, "https://cache.test/gif", fp, 1).is_none());
        clear_scope(scope);
    }

    fn http_response(url: &str, content_type: &str, body: &[u8], tainted: bool) -> HttpResponse {
        HttpResponse {
            final_url: ferrum_net::Url::parse(url).unwrap(),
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
        let first = decode_image_response(&tainted, scope, true, true).unwrap();
        assert!(first.tainted(), "a no-CORS cross-origin response must taint pixels");
        // A later CORS-readable response with identical bytes must not inherit
        // taint from the cached artifact.
        let readable = http_response(url, "image/png", &png, false);
        let second = decode_image_response(&readable, scope, true, false).unwrap();
        assert!(!second.tainted(), "cache hit kept stale taint from another request");
        assert_eq!(second.get_pixel(0, 0), [7, 8, 9, 255]);
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        clear_scope(scope);
    }

    #[test]
    fn no_store_responses_are_not_cacheable() {
        let _guard = exclusive();
        let mut resp = http_response("https://cache.test/private.png", "image/png", b"x", false);
        assert!(response_cacheable(&resp));
        resp.headers.push((
            String::from("Cache-Control"),
            String::from("private, no-store"),
        ));
        assert!(!response_cacheable(&resp));
    }

    #[test]
    fn script_cache_reuses_ast_but_each_evaluation_gets_a_fresh_realm() {
        let _guard = exclusive();
        let scope = 900_011;
        let source = b"var counter = 1; globalThis.seen = counter;";
        let resp = http_response(
            "https://cache.test/app.js",
            "application/javascript",
            source,
            false,
        );
        let first = parse_script_response(&resp, scope, true).unwrap();
        let second = parse_script_response(&resp, scope, true).unwrap();
        assert_eq!(stats_for_scope(scope).script_hits, 1);

        let mut rt1 = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            ferrum_net::Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt1.eval_pre_parsed(first).unwrap();
        let seen1 = rt1.eval_script("String(globalThis.seen)").unwrap();
        assert_eq!(rt1.val_to_string(&seen1), "1");
        rt1.eval_script("globalThis.seen = 99").unwrap();

        let mut rt2 = ferrum_js::JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            ferrum_net::Url::parse("https://cache.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt2.eval_pre_parsed(second).unwrap();
        let seen2 = rt2.eval_script("String(globalThis.seen)").unwrap();
        assert_eq!(
            rt2.val_to_string(&seen2),
            "1",
            "cached AST must run in a fresh realm without previous globals"
        );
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
        assert!(parse_script_response(&resp, scope, true).is_err());
        assert!(parse_script_response(&resp, scope, true).is_err());
        let stats = stats_for_scope(scope);
        assert_eq!(stats.script_hits, 0);
        assert_eq!(stats.script_misses, 2);
        assert_eq!(stats.entries, 0);
        clear_scope(scope);
    }

    #[test]
    fn lru_evicts_least_recently_used_entry_and_isolates_scopes() {
        let _guard = exclusive();
        let scope = 900_003;
        let other = 900_004;
        let key = |i: usize| format!("https://cache.test/{i}");
        let fp = content_fingerprint(b"same tiny image");
        let tiny = image(1, 1, 3);
        // Scope isolation.
        store_image(scope, &key(0), fp, 16, &tiny);
        store_image(other, &key(0), fp, 16, &tiny);
        assert_eq!(stats_for_scope(scope).entries, 1);
        assert_eq!(stats_for_scope(other).entries, 1);
        let _ = lookup_image(scope, &key(0), fp, 16).unwrap();
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        assert_eq!(stats_for_scope(other).image_hits, 0);
        clear_scope(scope);
        clear_scope(other);

        // Fill to the entry cap, touch key 0, then overflow by one entry.
        store_image(scope, &key(0), fp, 16, &tiny);
        store_image(scope, &key(1), fp, 16, &tiny);
        for i in 2..MAX_ENTRIES {
            store_image(scope, &key(i), fp, 16, &tiny);
        }
        assert_eq!(stats_for_scope(scope).entries, MAX_ENTRIES);
        let _ = lookup_image(scope, &key(0), fp, 16).unwrap();
        store_image(scope, &key(MAX_ENTRIES), fp, 16, &tiny);
        assert_eq!(stats_for_scope(scope).entries, MAX_ENTRIES);
        assert!(stats_for_scope(scope).evictions >= 1);
        assert!(
            lookup_image(scope, &key(0), fp, 16).is_some(),
            "recently used entry must survive LRU eviction"
        );
        assert!(
            lookup_image(scope, &key(1), fp, 16).is_none(),
            "least recently used entry must be evicted"
        );
        clear_scope(scope);
    }
}
