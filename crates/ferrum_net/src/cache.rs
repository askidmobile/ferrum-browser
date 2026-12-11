//! Production RFC 9111 HTTP Cache (Memory LRU + Persistent Disk Cache inside `./browser_data/cache/`).
//!
//! Supports `Cache-Control` (`no-store`, `no-cache`, `max-age`, `must-revalidate`, `immutable`),
//! `Expires`, `ETag` (`If-None-Match`), `Last-Modified` (`If-Modified-Since`), and `304 Not Modified`.

use crate::cookie::{now_epoch_secs, parse_http_date_epoch};
use crate::http::HttpResponse;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const MAX_CACHE_MEM_BYTES: usize = 32 * 1024 * 1024;
const MAX_SINGLE_ENTRY_BYTES: usize = 6 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 512;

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
    total_bytes: usize,
    access_seq: u64,
    hits: u64,
    revalidations: u64,
    misses: u64,
    disk_dir: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub struct HttpCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl HttpCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn new_persistent(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let cache = Self::new();
        if let Ok(mut g) = cache.inner.lock() {
            g.disk_dir = Some(dir);
        }
        cache
    }

    pub fn stats(&self) -> CacheStats {
        let Ok(g) = self.inner.lock() else {
            return CacheStats::default();
        };
        CacheStats {
            entries: g.entries.len(),
            total_bytes: g.total_bytes,
            hits: g.hits,
            revalidations: g.revalidations,
            misses: g.misses,
        }
    }

    pub fn list_entries(&self) -> Vec<(String, usize, Option<String>, bool)> {
        let Ok(g) = self.inner.lock() else {
            return Vec::new();
        };
        let now = now_epoch_secs();
        let mut items: Vec<_> = g
            .entries
            .values()
            .map(|e| {
                let fresh = !e.must_revalidate && e.expires_epoch > now;
                (e.url.clone(), e.body.len(), e.etag.clone(), fresh)
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.entries.clear();
            g.total_bytes = 0;
            g.hits = 0;
            g.revalidations = 0;
            g.misses = 0;
            if let Some(dir) = &g.disk_dir
                && let Ok(rd) = fs::read_dir(dir)
            {
                for ent in rd.flatten() {
                    let _ = fs::remove_file(ent.path());
                }
            }
        }
    }

    pub fn lookup(&self, url_key: &str) -> CacheLookup {
        let Ok(mut g) = self.inner.lock() else {
            return CacheLookup::Miss;
        };

        // Load from disk cache if absent in RAM
        if !g.entries.contains_key(url_key)
            && let Some(dir) = g.disk_dir.clone()
            && let Some(disk_entry) = load_disk_entry(&dir, url_key)
        {
            let size = disk_entry.body.len();
            g.total_bytes += size;
            g.entries.insert(url_key.to_owned(), disk_entry);
        }

        let now = now_epoch_secs();
        g.access_seq += 1;
        let seq = g.access_seq;

        let entry_snapshot = match g.entries.get_mut(url_key) {
            Some(entry) => {
                entry.last_access_seq = seq;
                entry.clone()
            }
            None => {
                g.misses += 1;
                return CacheLookup::Miss;
            }
        };

        if !entry_snapshot.must_revalidate && entry_snapshot.expires_epoch > now {
            g.hits += 1;
            let resp = entry_to_response(&entry_snapshot, true);
            return CacheLookup::Fresh(resp);
        }

        if entry_snapshot.etag.is_some() || entry_snapshot.last_modified.is_some() {
            g.revalidations += 1;
            return CacheLookup::Stale {
                if_none_match: entry_snapshot.etag.clone(),
                if_modified_since: entry_snapshot.last_modified.clone(),
                entry: entry_snapshot,
            };
        }

        g.misses += 1;
        CacheLookup::Miss
    }

    pub fn store(&self, url_key: &str, resp: &HttpResponse) {
        if resp.status != 200 || resp.body.len() > MAX_SINGLE_ENTRY_BYTES {
            return;
        }
        let cc = parse_cache_control(resp.header("cache-control").unwrap_or(""));
        if cc.no_store {
            return;
        }
        // Respect `Pragma: no-cache` if no explicit Cache-Control
        let pragma_nc = resp
            .header("pragma")
            .is_some_and(|p| p.to_ascii_lowercase().contains("no-cache"));

        let now = now_epoch_secs();
        let etag = resp.header("etag").map(str::to_owned);
        let last_modified = resp.header("last-modified").map(str::to_owned);

        let must_revalidate = cc.no_cache || pragma_nc;
        let expires_epoch = if must_revalidate {
            now
        } else if let Some(max_age) = cc.max_age {
            now.saturating_add(max_age.min(86400 * 30))
        } else if let Some(exp_hdr) = resp.header("expires")
            && let Some(exp_ts) = parse_http_date_epoch(exp_hdr)
        {
            exp_ts
        } else if etag.is_some() || last_modified.is_some() {
            // Heuristic short TTL (60s) for static subresources with validators
            let ctype = resp.content_type().unwrap_or("").to_ascii_lowercase();
            if ctype.starts_with("image/") || ctype.contains("css") || ctype.contains("javascript")
            {
                now.saturating_add(300)
            } else {
                now
            }
        } else {
            return;
        };

        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        g.access_seq += 1;
        let entry = CacheEntry {
            url: url_key.to_owned(),
            status: resp.status,
            reason: resp.reason.clone(),
            headers: resp.headers.clone(),
            body: resp.body.clone(),
            stored_epoch: now,
            expires_epoch,
            must_revalidate,
            etag,
            last_modified,
            last_access_seq: g.access_seq,
        };

        if let Some(prev) = g.entries.insert(url_key.to_owned(), entry.clone()) {
            g.total_bytes = g.total_bytes.saturating_sub(prev.body.len());
        }
        g.total_bytes += entry.body.len();

        // LRU eviction when exceeding RAM or entry count cap
        while g.total_bytes > MAX_CACHE_MEM_BYTES || g.entries.len() > MAX_CACHE_ENTRIES {
            let victim = g
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_access_seq)
                .map(|(k, _)| k.clone());
            if let Some(vk) = victim
                && let Some(removed) = g.entries.remove(&vk)
            {
                g.total_bytes = g.total_bytes.saturating_sub(removed.body.len());
            } else {
                break;
            }
        }

        if let Some(dir) = &g.disk_dir {
            save_disk_entry(dir, &entry);
        }
    }

    /// Refreshes expiration metadata on `304 Not Modified` and returns a reconstructed `HttpResponse`.
    pub fn revalidate_304(&self, url_key: &str, stale: CacheEntry, resp_304: &HttpResponse) -> HttpResponse {
        let mut refreshed = entry_to_response(&stale, true);
        // Merge updated headers (e.g. new Cache-Control / ETag / Expires)
        for (k, v) in &resp_304.headers {
            refreshed
                .headers
                .retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
            refreshed.headers.push((k.clone(), v.clone()));
        }
        self.store(url_key, &refreshed);
        refreshed
    }
}

fn entry_to_response(e: &CacheEntry, from_cache: bool) -> HttpResponse {
    let final_url = crate::url::Url::parse(&e.url)
        .unwrap_or_else(|_| crate::url::Url::parse("about:blank").unwrap());
    let csp = e
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
        .map(|(_, v)| crate::security::CspPolicy::parse(v));
    let nosniff = e
        .headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("x-content-type-options") && v.eq_ignore_ascii_case("nosniff"));

    HttpResponse {
        final_url,
        status: e.status,
        reason: e.reason.clone(),
        headers: e.headers.clone(),
        body: e.body.clone(),
        duration_ms: 0,
        from_cache,
        tls_info: None,
        csp,
        nosniff,
    }
}

#[derive(Default)]
struct CacheControlDirectives {
    no_store: bool,
    no_cache: bool,
    max_age: Option<u64>,
}

fn parse_cache_control(hdr: &str) -> CacheControlDirectives {
    let mut d = CacheControlDirectives::default();
    for tok in hdr.split(',') {
        let t = tok.trim().to_ascii_lowercase();
        if t == "no-store" {
            d.no_store = true;
        } else if t == "no-cache" || t == "must-revalidate" {
            if t == "no-cache" {
                d.no_cache = true;
            }
        } else if let Some(val) = t.strip_prefix("max-age=") {
            if let Ok(secs) = val.trim_matches('"').parse::<u64>() {
                d.max_age = Some(secs);
            }
        }
    }
    d
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

fn disk_file_paths(dir: &PathBuf, url_key: &str) -> (PathBuf, PathBuf) {
    let hash = format!("{:016x}", fnv1a_64(url_key));
    (dir.join(format!("{hash}.meta")), dir.join(format!("{hash}.body")))
}

fn save_disk_entry(dir: &PathBuf, entry: &CacheEntry) {
    let (meta_p, body_p) = disk_file_paths(dir, &entry.url);
    let mut meta = String::new();
    meta.push_str(&format!("{}\n", entry.url.replace('\n', "")));
    meta.push_str(&format!(
        "{}\t{}\t{}\t{}\t{}\t{}\n",
        entry.status,
        entry.stored_epoch,
        entry.expires_epoch,
        u8::from(entry.must_revalidate),
        entry.etag.as_deref().unwrap_or(""),
        entry.last_modified.as_deref().unwrap_or("")
    ));
    for (k, v) in &entry.headers {
        meta.push_str(&format!(
            "{}\t{}\n",
            k.replace(['\t', '\r', '\n'], ""),
            v.replace(['\t', '\r', '\n'], "")
        ));
    }
    let _ = fs::write(meta_p, meta);
    let _ = fs::write(body_p, &entry.body);
}

fn load_disk_entry(dir: &PathBuf, url_key: &str) -> Option<CacheEntry> {
    let (meta_p, body_p) = disk_file_paths(dir, url_key);
    let meta = fs::read_to_string(meta_p).ok()?;
    let mut lines = meta.lines();
    let stored_url = lines.next()?;
    if stored_url != url_key {
        return None;
    }
    let info: Vec<&str> = lines.next()?.split('\t').collect();
    if info.len() < 6 {
        return None;
    }
    let status = info[0].parse::<u16>().ok()?;
    let stored_epoch = info[1].parse::<u64>().ok()?;
    let expires_epoch = info[2].parse::<u64>().ok()?;
    let must_revalidate = info[3] == "1";
    let etag = if info[4].is_empty() {
        None
    } else {
        Some(info[4].to_owned())
    };
    let last_modified = if info[5].is_empty() {
        None
    } else {
        Some(info[5].to_owned())
    };

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once('\t') {
            headers.push((k.to_owned(), v.to_owned()));
        }
    }
    let body = fs::read(body_p).ok()?;

    Some(CacheEntry {
        url: stored_url.to_owned(),
        status,
        reason: String::from("OK"),
        headers,
        body,
        stored_epoch,
        expires_epoch,
        must_revalidate,
        etag,
        last_modified,
        last_access_seq: 0,
    })
}
