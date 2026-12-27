//! Host-side (L2) store for *processed* resources shared by every tab of a
//! profile. T-017 keeps the live L1 cache inside the renderer process, which
//! on Windows AppContainer is a fresh process per document (including F5), so
//! L1 starts empty on every reload. This store lives in the browser (host)
//! process and will receive serialized artifacts produced by the host in the
//! later T-030 phases.
//!
//! Key: `(scope, kind, url, variant)` with the same types and semantics as
//! the T-017 key (`resource_cache::Key`): `scope` is the profile id
//! or an ephemeral opaque-context id, `url` is the representation URL after
//! redirects, and `variant` is the first half of the representation digest
//! mixed with its length, so changed bytes never match an old artifact.
//! Value: an immutable byte blob (`Arc<[u8]>`). Serialization codecs in
//! T030-2..T030-5 fill the blobs.
//!
//! Budget: [`MAX_TOTAL_BYTES`] (256 MiB) is the default across all scopes.
//! That matches the T-017 L1 ceiling and the blueprint decision for the host
//! process: it bounds the UI-process resident memory to a quarter of a
//! gigabyte even with several large decoded images/fonts, while keeping
//! enough room for a typical page's artifacts. Every entry charges its blob
//! length plus the URL key length. [`MAX_ENTRIES`] bounds metadata and small
//! entries, and [`crate::resource_cache::MAX_VARIANTS`] bounds Vary variants
//! of one URL. Eviction is global LRU (oldest `last_used` first).
//!
//! Generation guard: [`scope_generation`] captures the store epoch. A
//! background encode running outside the store lock passes it to [`insert`];
//! any `clear_scope`/`clear_origin`/release of an ephemeral owner that
//! happened meanwhile bumps the epoch under the store lock, so late work
//! cannot repopulate a cleared scope.
//!
//! Ephemeral scopes: opaque/sandboxed contexts never share artifacts with
//! the profile or each other. The host allocates a unique base range per
//! document process ([`allocate_ephemeral_scope_base`]); the renderer
//! derives scopes as `base | offset`, and the host remembers which owner
//! (tab) got each base so [`release_ephemeral_scopes`] drops all of that
//! tab's ephemeral artifacts when it closes.

use crate::resource_cache::{
    CacheKind, CacheStats, Key, MAX_VARIANTS, ephemeral_base_part, is_ephemeral_scope,
};
use ferrum_net::SiteDataScope;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Default total budget across all scopes (bytes charged, not blob size only).
/// 256 MiB keeps the UI-process resident memory bounded to a quarter
/// gigabyte while holding a typical page's processed artifacts; it matches
/// the T-017 L1 ceiling and the T-030 blueprint decision.
pub const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
/// Maximum number of L2 entries retained across all scopes.
pub const MAX_ENTRIES: usize = 1024;

/// Blob entry retained by the host store.
struct Entry {
    kind: CacheKind,
    bytes: usize,
    last_used: u64,
    blob: Arc<[u8]>,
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
    /// Host-issued ephemeral base range -> owner (tab id).
    bases: HashMap<u64, u64>,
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

static NEXT_EPHEMERAL_BASE_INDEX: AtomicU64 = AtomicU64::new(1);
static NEXT_EPHEMERAL_OWNER: AtomicU64 = AtomicU64::new(1);

/// Unique UI-process owner token for a tab tree. Tabs of separate sessions
/// in one process never share an owner, so releasing one tab cannot drop
/// another session's ephemeral artifacts.
pub(crate) fn next_ephemeral_owner() -> u64 {
    NEXT_EPHEMERAL_OWNER.fetch_add(1, Ordering::Relaxed).max(1)
}

/// Allocates a host-unique ephemeral base range for `owner` (tab token). The
/// base has the ephemeral high bit set and a zero 32-bit offset field, so
/// scopes derived from it (`base | offset`) never collide with another base
/// or with the legacy `(1<<63)|n` layout (whose low bits are non-zero).
pub fn allocate_ephemeral_scope_base(owner: u64) -> u64 {
    loop {
        let index =
            NEXT_EPHEMERAL_BASE_INDEX.fetch_add(1, Ordering::Relaxed) & ((1u64 << 31) - 1);
        let Some(base) = crate::resource_cache::ephemeral_base_for_index(index) else {
            continue;
        };
        let mut store = lock_store();
        store.bases.insert(base, owner);
        return base;
    }
}

/// Releases every ephemeral scope base issued to `owner` and drops all
/// entries (and counters) in those ranges. Profile scopes and other owners
/// are untouched.
pub fn release_ephemeral_scopes(owner: u64) {
    let mut store = lock_store();
    let bases: HashSet<u64> = store
        .bases
        .iter()
        .filter(|&(_, &base_owner)| base_owner == owner)
        .map(|(&base, _)| base)
        .collect();
    if bases.is_empty() {
        return;
    }
    store
        .bases
        .retain(|&base, _| !bases.contains(&base));
    store.entries.retain(|key, _| {
        !(is_ephemeral_scope(key.scope) && bases.contains(&ephemeral_base_part(key.scope)))
    });
    store.scopes.retain(|&scope, _| {
        !(is_ephemeral_scope(scope) && bases.contains(&ephemeral_base_part(scope)))
    });
    store.epoch = store.epoch.wrapping_add(1);
}

/// Releases one ephemeral base range (a previous document process's opaque
/// contexts) before the next document process of the same tab gets a new
/// range. The base stays mapped to its owner if the tab still owns others.
pub(crate) fn release_ephemeral_base(base: u64) {
    let mut store = lock_store();
    if store.bases.remove(&base).is_none() {
        return;
    }
    store.entries.retain(|key, _| {
        !(is_ephemeral_scope(key.scope) && ephemeral_base_part(key.scope) == base)
    });
    store.scopes.retain(|&scope, _| {
        !(is_ephemeral_scope(scope) && ephemeral_base_part(scope) == base)
    });
    store.epoch = store.epoch.wrapping_add(1);
}

/// Releases ephemeral scopes in `retired` that no surviving tab references
/// (`live`), mirroring the L1 frame-retirement cleanup. Profile scopes are
/// never touched. Used when an opaque iframe or child tab is dropped.
pub(crate) fn release_retired_ephemeral_scopes(retired: &[u64], live: &[u64]) {
    let mut seen = HashSet::new();
    for &scope in retired {
        if !is_ephemeral_scope(scope) || live.contains(&scope) || !seen.insert(scope) {
            continue;
        }
        clear_scope(scope);
    }
}

/// Current clear epoch. Background encoding captures it before work and
/// passes it to [`insert`]: a clear that raced the work wins.
pub fn scope_generation(_scope: u64) -> u64 {
    lock_store().epoch
}

fn url_matches_site(site: &SiteDataScope, url: &str) -> bool {
    site.matches_storage(url.split('#').next().unwrap_or(url))
}

/// Looks up a host artifact. On a miss the scope counters are updated.
pub fn lookup(
    scope: u64,
    kind: CacheKind,
    url: &str,
    variant: [u8; 16],
) -> Option<(CacheKind, Arc<[u8]>)> {
    let key = Key {
        scope,
        kind,
        url: url.to_owned(),
        variant,
    };
    let mut store = lock_store();
    let slot = kind.slot();
    if let Some(hit) = lookup_in(&mut store, &key) {
        let counters = store.counters(scope);
        counters.hits = counters.hits.saturating_add(1);
        counters.kind_hits[slot] = counters.kind_hits[slot].saturating_add(1);
        return Some(hit);
    }
    let counters = store.counters(scope);
    counters.misses = counters.misses.saturating_add(1);
    counters.kind_misses[slot] = counters.kind_misses[slot].saturating_add(1);
    None
}

/// Finds `key` in `store` and makes the entry the most recently used one, so
/// budget and per-URL variant eviction follow real reuse, not insertion
/// order.
fn lookup_in(store: &mut Store, key: &Key) -> Option<(CacheKind, Arc<[u8]>)> {
    let seq = store.seq.wrapping_add(1);
    store.entries.get_mut(key).map(|entry| {
        entry.last_used = seq;
        store.seq = seq;
        (entry.kind, Arc::clone(&entry.blob))
    })
}

/// Drops least recently used entries until both budgets fit again.
fn enforce_budget(store: &mut Store, max_total_bytes: usize, max_entries: usize) {
    loop {
        let total_bytes: usize = store.entries.values().map(|e| e.bytes).sum();
        let over_entries = store.entries.len() > max_entries;
        if !over_entries && total_bytes <= max_total_bytes {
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
fn insert_into(
    store: &mut Store,
    max_total_bytes: usize,
    max_entries: usize,
    scope: u64,
    generation: u64,
    kind: CacheKind,
    url: &str,
    variant: [u8; 16],
    blob: Arc<[u8]>,
) -> bool {
    let bytes = blob.len().saturating_add(url.len()).max(1);
    let key = Key {
        scope,
        kind,
        url: url.to_owned(),
        variant,
    };
    if store.epoch != generation {
        return false;
    }
    // Replacing the same representation drops the old entry first.
    store.entries.remove(&key);
    if bytes > max_total_bytes {
        let counters = store.counters(scope);
        counters.inserts = counters.inserts.saturating_add(1);
        return false;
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
            kind,
            bytes,
            last_used: seq,
            blob,
        },
    );
    let counters = store.counters(scope);
    counters.inserts = counters.inserts.saturating_add(1);
    enforce_budget(store, max_total_bytes, max_entries);
    true
}

/// Inserts a blob under `(scope, kind, url, variant)`. `generation` must be
/// captured via [`scope_generation`] before producing the blob; if the epoch
/// changed meanwhile the insert is dropped and `false` is returned.
pub fn insert(
    scope: u64,
    generation: u64,
    kind: CacheKind,
    url: &str,
    variant: [u8; 16],
    blob: Arc<[u8]>,
) -> bool {
    let mut store = lock_store();
    insert_into(
        &mut store,
        MAX_TOTAL_BYTES,
        MAX_ENTRIES,
        scope,
        generation,
        kind,
        url,
        variant,
        blob,
    )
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
    let add = |stats: &mut CacheStats, counters: &ScopeCounters| {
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
    };
    if let Some(scope) = scope {
        let counters = store.scopes.get(&scope).copied().unwrap_or_default();
        let (entries, bytes) = scope_totals(store, scope);
        stats.entries = entries;
        stats.bytes = bytes;
        add(&mut stats, &counters);
        return stats;
    }
    stats.entries = store.entries.len();
    stats.bytes = store.entries.values().map(|e| e.bytes).sum();
    for counters in store.scopes.values() {
        add(&mut stats, counters);
    }
    stats
}

/// Global L2 counters across all scopes.
pub fn stats() -> CacheStats {
    let store = lock_store();
    stats_from(&store, None)
}

/// Counters and live entries for one profile or ephemeral scope.
pub fn stats_for_scope(scope: u64) -> CacheStats {
    let store = lock_store();
    stats_from(&store, Some(scope))
}

/// Total charged bytes currently retained by the host cache (all scopes).
pub fn memory_usage() -> usize {
    lock_store().entries.values().map(|e| e.bytes).sum()
}

/// Drops all L2 entries and counters of one profile or ephemeral scope.
pub fn clear_scope(scope: u64) {
    let mut store = lock_store();
    store.entries.retain(|key, _| key.scope != scope);
    store.scopes.remove(&scope);
    store.epoch = store.epoch.wrapping_add(1);
}

/// Drops every L2 entry of `scope` whose URL belongs to `site`, and matching
/// entries in ephemeral scopes too, mirroring the L1 cleanup so a site-data
/// removal cannot leave a host artifact behind.
pub fn clear_origin(scope: u64, site: &SiteDataScope) {
    let mut store = lock_store();
    store.entries.retain(|key, _| {
        !((key.scope == scope || is_ephemeral_scope(key.scope))
            && url_matches_site(site, &key.url))
    });
    store.epoch = store.epoch.wrapping_add(1);
}

/// Drops every L2 entry and counter (tests/shutdown).
pub fn clear_all() {
    let mut store = lock_store();
    store.entries.clear();
    store.scopes.clear();
    store.bases.clear();
    store.epoch = store.epoch.wrapping_add(1);
    store.seq = 0;
}

/// Serialises unit tests that inspect global cache budgets across modules.
/// Shares the L1 test lock so L1/L2 state never races across test modules.
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::resource_cache::test_lock()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exclusive() -> std::sync::MutexGuard<'static, ()> {
        super::test_lock()
    }

    fn blob(bytes: &[u8]) -> Arc<[u8]> {
        Arc::from(bytes)
    }

    fn variant_for(bytes: &[u8]) -> [u8; 16] {
        let digest = crate::resource_cache::content_digest(bytes);
        crate::resource_cache::variant_tag(&digest, bytes.len())
    }

    fn store_bytes(scope: u64, url: &str, bytes: &[u8]) -> bool {
        let generation = scope_generation(scope);
        insert(
            scope,
            generation,
            CacheKind::Image,
            url,
            variant_for(bytes),
            blob(bytes),
        )
    }

    fn lookup_bytes(scope: u64, url: &str, bytes: &[u8]) -> Option<Arc<[u8]>> {
        lookup(scope, CacheKind::Image, url, variant_for(bytes)).map(|(_, blob)| blob)
    }

    #[test]
    fn scope_a_never_sees_entries_of_scope_b() {
        let _guard = exclusive();
        let scope_a = 8_000_010;
        let scope_b = 8_000_011;
        let url = "https://cache.test/shared-name.bin";
        let bytes_a = b"artifact for scope A";
        let bytes_b = b"artifact for scope B";
        store_bytes(scope_a, url, bytes_a);
        assert!(lookup_bytes(scope_a, url, bytes_a).is_some());
        assert!(
            lookup_bytes(scope_b, url, bytes_a).is_none(),
            "scope B must not observe scope A's artifact"
        );
        store_bytes(scope_b, url, bytes_b);
        let a_hit = lookup_bytes(scope_a, url, bytes_a).unwrap();
        let b_hit = lookup_bytes(scope_b, url, bytes_b).unwrap();
        assert_eq!(&a_hit[..], &bytes_a[..]);
        assert_eq!(&b_hit[..], &bytes_b[..]);
        assert_eq!(stats_for_scope(scope_a).entries, 1);
        assert_eq!(stats_for_scope(scope_b).entries, 1);
        // Clearing one scope leaves the other intact.
        clear_scope(scope_a);
        assert!(lookup_bytes(scope_a, url, bytes_a).is_none());
        assert!(lookup_bytes(scope_b, url, bytes_b).is_some());
        clear_scope(scope_b);
    }

    #[test]
    fn insert_lookup_and_changed_bytes_do_not_hit() {
        let _guard = exclusive();
        let scope = 8_000_001;
        let url = "https://cache.test/a.png";
        let first = b"first blob";
        let second = b"second blob";
        assert!(lookup_bytes(scope, url, first).is_none());
        assert!(store_bytes(scope, url, first));
        let hit = lookup_bytes(scope, url, first).unwrap();
        assert_eq!(&hit[..], &first[..]);
        // Different bytes at the same URL are a different variant.
        assert!(lookup_bytes(scope, url, second).is_none());
        let stats = stats_for_scope(scope);
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.image_hits, 1);
        assert_eq!(stats.image_misses, 2);
        clear_scope(scope);
    }

    #[test]
    fn lru_evicts_least_recently_used_entry_and_isolates_scopes() {
        let _guard = exclusive();
        clear_all();
        let scope = 8_000_002;
        let other = 8_000_003;
        let key = |i: usize| format!("https://cache.test/{i}");
        let bytes = b"same tiny blob";
        store_bytes(scope, &key(0), bytes);
        store_bytes(other, &key(0), bytes);
        assert_eq!(stats_for_scope(scope).entries, 1);
        assert_eq!(stats_for_scope(other).entries, 1);
        assert!(lookup_bytes(scope, &key(0), bytes).is_some());
        assert_eq!(stats_for_scope(scope).image_hits, 1);
        assert_eq!(stats_for_scope(other).image_hits, 0);
        clear_scope(scope);
        clear_scope(other);

        for i in 0..=MAX_ENTRIES {
            store_bytes(scope, &key(i), bytes);
        }
        assert_eq!(stats_for_scope(scope).entries, MAX_ENTRIES);
        assert!(stats_for_scope(scope).evictions >= 1);
        assert!(
            lookup_bytes(scope, &key(0), bytes).is_none(),
            "least recently used entry must be evicted"
        );
        assert!(lookup_bytes(scope, &key(MAX_ENTRIES), bytes).is_some());
        clear_scope(scope);
    }

    #[test]
    fn hit_refreshes_lru_stamp_for_budget_and_variant_eviction() {
        // Insert A, insert B, read A, then overflow the budget: B is the least
        // recently used entry and goes first, not the older-but-reused A.
        let scope = 8_000_030;
        let mut store = Store::default();
        let max_total = 1300usize;
        let max_entries = 16usize;
        let generation = store.epoch;
        let a = vec![1u8; 600];
        let b = vec![2u8; 500];
        let c = vec![3u8; 400];
        let put = |store: &mut Store, url: &str, bytes: &[u8]| {
            assert!(insert_into(
                store,
                max_total,
                max_entries,
                scope,
                generation,
                CacheKind::Image,
                url,
                variant_for(bytes),
                Arc::from(bytes),
            ));
        };
        put(&mut store, "https://cache.test/a.bin", &a);
        put(&mut store, "https://cache.test/b.bin", &b);
        let key = |url: &str, bytes: &[u8]| Key {
            scope,
            kind: CacheKind::Image,
            url: url.to_owned(),
            variant: variant_for(bytes),
        };
        assert!(lookup_in(&mut store, &key("https://cache.test/a.bin", &a)).is_some());
        put(&mut store, "https://cache.test/c.bin", &c);
        assert!(
            store.entries.contains_key(&key("https://cache.test/a.bin", &a)),
            "the entry read after B must survive the overflow"
        );
        assert!(
            !store.entries.contains_key(&key("https://cache.test/b.bin", &b)),
            "the least recently used entry is evicted"
        );
        assert!(store.entries.contains_key(&key("https://cache.test/c.bin", &c)));

        // The same for Vary variants of one URL: reading the oldest variant
        // keeps it when the next variant pushes the per-URL bound.
        let url = "https://cache.test/variants.bin";
        let variants: Vec<Vec<u8>> = (0..=MAX_VARIANTS).map(|i| vec![10 + i as u8; 40]).collect();
        for bytes in &variants[..MAX_VARIANTS] {
            put(&mut store, url, bytes);
        }
        assert!(lookup_in(&mut store, &key(url, &variants[0])).is_some());
        put(&mut store, url, &variants[MAX_VARIANTS]);
        assert!(
            store.entries.contains_key(&key(url, &variants[0])),
            "the oldest variant must survive once it has been read again"
        );
        assert!(
            !store.entries.contains_key(&key(url, &variants[1])),
            "the least recently used variant is evicted"
        );
        for bytes in &variants[2..] {
            assert!(store.entries.contains_key(&key(url, bytes)));
        }
    }

    #[test]
    fn byte_budget_evicts_oldest_and_rejects_oversized_blob() {
        let _guard = exclusive();
        let scope = 8_000_004;
        // Use a small budget so the test never allocates a quarter gigabyte.
        let mut store = Store::default();
        let max_total = 1000usize;
        let max_entries = 16usize;
        let generation = store.epoch;
        let url_a = "https://cache.test/a.bin";
        let url_b = "https://cache.test/b.bin";
        let a = vec![7u8; 600];
        let b = vec![7u8; 500];
        assert!(insert_into(
            &mut store,
            max_total,
            max_entries,
            scope,
            generation,
            CacheKind::Image,
            url_a,
            variant_for(&a),
            Arc::from(a.as_slice()),
        ));
        assert!(insert_into(
            &mut store,
            max_total,
            max_entries,
            scope,
            generation,
            CacheKind::Image,
            url_b,
            variant_for(&b),
            Arc::from(b.as_slice()),
        ));
        // 600 + 500 + url lengths exceed 1000: only the newer entry remains.
        assert_eq!(store.entries.len(), 1, "byte budget must evict the older entry");
        let (_, total) = scope_totals(&store, scope);
        assert!(total <= max_total);
        let oldest_gone = !store.entries.contains_key(&Key {
            scope,
            kind: CacheKind::Image,
            url: url_a.to_owned(),
            variant: variant_for(&a),
        });
        assert!(oldest_gone, "least recently used entry is evicted on byte overflow");
        // A single blob over the whole budget is rejected outright.
        let oversized = vec![1u8; max_total + 1];
        assert!(!insert_into(
            &mut store,
            max_total,
            max_entries,
            scope,
            generation,
            CacheKind::Image,
            "https://cache.test/huge.bin",
            variant_for(&oversized),
            Arc::from(oversized.as_slice()),
        ));
        clear_scope(scope);
    }

    #[test]
    fn generation_guard_drops_late_inserts_after_clear() {
        let _guard = exclusive();
        let scope = 8_000_005;
        let url = "https://cache.test/late.png";
        let bytes = b"late blob";
        let stale = scope_generation(scope);
        clear_all();
        assert!(!insert(
            scope,
            stale,
            CacheKind::Image,
            url,
            variant_for(bytes),
            blob(bytes),
        ));
        assert_eq!(
            stats_for_scope(scope).entries,
            0,
            "a clear that raced the background work must win"
        );
        let fresh = scope_generation(scope);
        assert!(insert(
            scope,
            fresh,
            CacheKind::Image,
            url,
            variant_for(bytes),
            blob(bytes),
        ));
        assert_eq!(stats_for_scope(scope).entries, 1);
        clear_scope(scope);
        // Also after clear_origin.
        let stale = scope_generation(scope);
        let site = SiteDataScope::site(&ferrum_net::Url::parse("https://cache.test/").unwrap())
            .unwrap();
        clear_origin(scope, &site);
        assert!(!insert(
            scope,
            stale,
            CacheKind::Image,
            url,
            variant_for(bytes),
            blob(bytes),
        ));
        assert_eq!(stats_for_scope(scope).entries, 0);
        clear_scope(scope);
    }

    #[test]
    fn clear_origin_removes_only_that_sites_entries_and_ephemeral_matches() {
        let _guard = exclusive();
        clear_all();
        let scope = 8_000_006;
        let owner = 900_001u64;
        let ephemeral_base = allocate_ephemeral_scope_base(owner);
        let ephemeral = ephemeral_base | 1;
        let other_ephemeral = allocate_ephemeral_scope_base(owner) | 1;
        let bytes = b"body";
        for url in [
            "https://a.example.com/x.png",
            "https://sub.a.example.com/y.png",
            "https://b.example.org/z.png",
        ] {
            store_bytes(scope, url, bytes);
        }
        store_bytes(ephemeral, "https://a.example.com/x.png", bytes);
        store_bytes(other_ephemeral, "https://b.example.org/z.png", bytes);
        let site =
            SiteDataScope::site(&ferrum_net::Url::parse("https://a.example.com/").unwrap())
                .unwrap();
        clear_origin(scope, &site);
        assert_eq!(stats_for_scope(scope).entries, 1);
        assert!(lookup_bytes(scope, "https://a.example.com/x.png", bytes).is_none());
        assert!(lookup_bytes(scope, "https://sub.a.example.com/y.png", bytes).is_none());
        assert!(lookup_bytes(scope, "https://b.example.org/z.png", bytes).is_some());
        assert_eq!(stats_for_scope(ephemeral).entries, 0);
        assert_eq!(stats_for_scope(other_ephemeral).entries, 1);
        // `SiteDataScope::all()` is a full scope clear.
        clear_origin(scope, &SiteDataScope::all());
        assert_eq!(stats_for_scope(scope).entries, 0);
        clear_all();
    }

    #[test]
    fn memory_usage_tracks_budgeted_bytes() {
        let _guard = exclusive();
        clear_all();
        let scope = 8_000_007;
        assert_eq!(memory_usage(), 0);
        let url = "https://cache.test/mem.bin";
        let bytes = b"0123456789";
        store_bytes(scope, url, bytes);
        let expected = bytes.len() + url.len();
        assert_eq!(memory_usage(), expected);
        assert_eq!(stats_for_scope(scope).bytes, expected);
        clear_scope(scope);
        assert_eq!(memory_usage(), 0);
    }

    #[test]
    fn ephemeral_bases_are_disjoint_and_never_the_legacy_layout() {
        let _guard = exclusive();
        clear_all();
        assert!(crate::resource_cache::ephemeral_base_for_index(0).is_none());
        let owner = 900_002u64;
        let first = allocate_ephemeral_scope_base(owner);
        let second = allocate_ephemeral_scope_base(owner);
        assert_ne!(first, second);
        assert_eq!(first >> 63, 1);
        assert_eq!(second >> 63, 1);
        assert_ne!(first, (1u64 << 63) | 1);
        assert_ne!(second, (1u64 << 63) | 1);
        assert_ne!(first, (1u64 << 63) | 2);
        assert_ne!(second, (1u64 << 63) | 2);
        assert_eq!(first & 0xffff_ffff, 0, "offset field of a base is empty");
        assert_eq!(second & 0xffff_ffff, 0);
        // The 32-bit offset range of the first base does not reach the second.
        assert!(first + (1u64 << 32) <= second);
        clear_all();
    }

    #[test]
    fn release_ephemeral_scopes_only_frees_the_owners_ranges() {
        let _guard = exclusive();
        clear_all();
        let owner = 900_003u64;
        let other_owner = 900_004u64;
        let base = allocate_ephemeral_scope_base(owner);
        let second = allocate_ephemeral_scope_base(owner);
        let kept_base = allocate_ephemeral_scope_base(other_owner);
        let bytes = b"img";
        store_bytes(base | 1, "https://cache.test/a.png", bytes);
        store_bytes(second | 7, "https://cache.test/b.png", bytes);
        store_bytes(kept_base | 1, "https://cache.test/c.png", bytes);
        // Profile scope with an id that looks unrelated must survive too.
        let profile = 900_005u64;
        store_bytes(profile, "https://cache.test/d.png", bytes);
        release_ephemeral_scopes(owner);
        assert_eq!(stats_for_scope(base | 1).entries, 0);
        assert_eq!(stats_for_scope(second | 7).entries, 0);
        assert_eq!(stats_for_scope(kept_base | 1).entries, 1);
        assert_eq!(stats_for_scope(profile).entries, 1);
        // Releasing again is a no-op.
        release_ephemeral_scopes(owner);
        assert_eq!(stats_for_scope(kept_base | 1).entries, 1);
        release_ephemeral_scopes(other_owner);
        assert_eq!(stats_for_scope(kept_base | 1).entries, 0);
        clear_scope(profile);
        clear_all();
    }
}
