//! Single-file atomic cache records (`FRC8`, with backward-compatible read
//! support for `FRC7` and `FRC4`). The key is a digest of the URL, top-level
//! site, and RFC 9111 Vary-selected request fields. Request cookies and URLs
//! are never serialized. A SHA-256 checksum detects corruption and mismatches.
//!
//! Bodies are stored in the same compact LZ4/Raw representation used in RAM so
//! background disk-to-RAM warming copies compressed bytes directly without
//! decompression or recompression.
//!
//! All file reads are strictly read-only (no `set_modified` NTFS metadata
//! writes) and all file writes/renames/deletes execute outside the global cache
//! Mutex.
use super::{CacheEntry, HeaderList, Key, MAX_BODY, MAX_META, StoredBody};
use crate::{Sha2, is_valid_header_name, is_valid_header_value, is_valid_reason_phrase};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime},
};

const MAGIC_V8: &[u8] = b"FRC8";
const MAGIC_V7: &[u8] = b"FRC7";
const MAGIC_V4: &[u8] = b"FRC4";
const BODY_CODEC_RAW: u8 = 0;
const BODY_CODEC_LZ4: u8 = 1;
const MAX_RECORD: u64 = (MAX_BODY + MAX_META) as u64;
const SLOT_PREFIX_LEN: usize = 67;

#[derive(Clone, Copy)]
pub(super) struct DiskLimits {
    pub(super) total_bytes: usize,
    pub(super) total_entries: usize,
    pub(super) range_bytes: usize,
    pub(super) range_entries: usize,
}

#[derive(Clone, Copy)]
struct Item {
    bytes: usize,
    used: u64,
    revision: u64,
    range: bool,
}

/// Files are read and checksummed without holding the cache lock. The
/// original index revision must still exist before installing the result.
pub(super) struct ReadTicket {
    pub(super) name: String,
    path: PathBuf,
    pub(super) bytes: usize,
    revision: u64,
}

/// Captures everything needed to write and atomically rename a cache record
/// completely outside the global cache Mutex.
pub(super) struct WriteTicket {
    pub(super) name: String,
    pub(super) path: PathBuf,
    ticket_id: u64,
}

pub(super) struct DecodedRecord {
    pub(super) base_name: String,
    pub(super) variant_name: String,
    pub(super) vary_fields: Vec<String>,
    pub(super) entry: CacheEntry,
}

pub(super) struct WriteCommit {
    pub(super) persisted: bool,
    pub(super) evicted_names: Vec<String>,
    pub(super) cleanup_paths: Vec<PathBuf>,
}

pub(super) struct Disk {
    dir: PathBuf,
    files: HashMap<String, Item>,
    by_slot: HashMap<String, Vec<String>>,
    by_partition: HashMap<String, HashSet<String>>,
    /// Ordered by `(used_seq, name)` per group (`0 = ordinary`, `1 = 206 range`)
    /// for `O(log N)` LRU eviction at scale.
    lru: [BTreeSet<(u64, String)>; 2],
    pending_writes: HashMap<String, u64>,
    used: [usize; 2],
    counts: [usize; 2],
    limits: DiskLimits,
    seq: u64,
}

pub(super) fn owned(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 136
        && name.ends_with(".frc")
        && matches!(b[0], b'o' | b'r')
        && b[1] == b'-'
        && b[34] == b'-'
        && b[67] == b'-'
        && b[2..34]
            .iter()
            .chain(&b[35..67])
            .chain(&b[68..132])
            .all(u8::is_ascii_hexdigit)
}

fn partition_of(name: &str) -> Option<&str> {
    name.get(35..67)
}

fn legacy(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() == 103
        && name.ends_with(".frc")
        && matches!(b[0], b'o' | b'r')
        && b[1] == b'-'
        && b[34] == b'-'
        && b[2..34].iter().chain(&b[35..99]).all(u8::is_ascii_hexdigit)
    {
        return true;
    }
    name.split_once('.').is_some_and(|(old, ext)| {
        old.len() == 16
            && old.bytes().all(|b| b.is_ascii_hexdigit())
            && matches!(ext, "body" | "meta")
    })
}

impl Disk {
    pub fn open(dir: PathBuf, limits: DiskLimits) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let mut disk = Self {
            dir,
            files: HashMap::new(),
            by_slot: HashMap::new(),
            by_partition: HashMap::new(),
            lru: [BTreeSet::new(), BTreeSet::new()],
            pending_writes: HashMap::new(),
            used: [0; 2],
            counts: [0; 2],
            limits,
            seq: 0,
        };
        let mut files = Vec::new();
        for f in fs::read_dir(&disk.dir)?.flatten() {
            let Ok(name) = f.file_name().into_string() else {
                continue;
            };
            if !owned(&name) || !f.file_type().is_ok_and(|v| v.is_file()) {
                continue;
            }
            if let Ok(m) = f.metadata() {
                if m.len() > MAX_RECORD {
                    let _ = fs::remove_file(f.path());
                    continue;
                }
                files.push((m.modified().ok(), name, m.len() as usize));
            }
        }
        files.sort_unstable();
        let mut evicted_names = Vec::new();
        let mut evicted_paths = Vec::new();
        for (_, name, size) in files {
            disk.remember(name, size, &mut evicted_names, &mut evicted_paths);
        }
        for p in evicted_paths {
            let _ = fs::remove_file(p);
        }
        Ok(disk)
    }

    pub fn count(&self) -> usize {
        self.files.len()
    }

    pub fn bytes(&self) -> [usize; 2] {
        self.used
    }

    fn index_name(&mut self, name: &str) {
        if let Some(prefix) = name.get(..SLOT_PREFIX_LEN) {
            let list = self.by_slot.entry(prefix.to_owned()).or_default();
            if !list.iter().any(|existing| existing == name) {
                list.push(name.to_owned());
            }
        }
        if let Some(part) = partition_of(name) {
            self.by_partition
                .entry(part.to_owned())
                .or_default()
                .insert(name.to_owned());
        }
    }

    fn unindex_name(&mut self, name: &str) {
        if let Some(prefix) = name.get(..SLOT_PREFIX_LEN)
            && let Some(list) = self.by_slot.get_mut(prefix)
        {
            list.retain(|existing| existing != name);
            if list.is_empty() {
                self.by_slot.remove(prefix);
            }
        }
        if let Some(part) = partition_of(name)
            && let Some(set) = self.by_partition.get_mut(part)
        {
            set.remove(name);
            if set.is_empty() {
                self.by_partition.remove(part);
            }
        }
    }

    fn remember(
        &mut self,
        name: String,
        size: usize,
        evicted_names: &mut Vec<String>,
        remove_paths: &mut Vec<PathBuf>,
    ) {
        let range = name.starts_with('r');
        let group = range as usize;
        self.seq += 1;
        let used = self.seq;
        let item = Item {
            bytes: size,
            used,
            revision: used,
            range,
        };
        if let Some(prev) = self.files.insert(name.clone(), item) {
            self.used[group] -= prev.bytes;
            self.lru[group].remove(&(prev.used, name.clone()));
        } else {
            self.counts[group] += 1;
            self.index_name(&name);
        }
        self.used[group] += size;
        self.lru[group].insert((used, name));

        // 1. Enforce soft cap on `206 Range` segments first so media chunks
        //    cannot push out all regular web assets.
        while self.used[1] > self.limits.range_bytes || self.counts[1] > self.limits.range_entries {
            let Some((_, victim)) = self.lru[1].first().cloned() else {
                break;
            };
            if let Some(path) = self.forget_detached(&victim) {
                evicted_names.push(victim);
                remove_paths.push(path);
            }
        }

        // 2. Enforce unified total disk budget across both groups in O(log N).
        while self.used[0] + self.used[1] > self.limits.total_bytes
            || self.counts[0] + self.counts[1] > self.limits.total_entries
        {
            let next0 = self.lru[0].first();
            let next1 = self.lru[1].first();
            let victim = match (next0, next1) {
                (Some((u0, n0)), Some((u1, n1))) => {
                    if u0 <= u1 {
                        n0.clone()
                    } else {
                        n1.clone()
                    }
                }
                (Some((_, n0)), None) => n0.clone(),
                (None, Some((_, n1))) => n1.clone(),
                (None, None) => break,
            };
            if let Some(path) = self.forget_detached(&victim) {
                evicted_names.push(victim);
                remove_paths.push(path);
            }
        }
    }

    pub fn forget_detached(&mut self, name: &str) -> Option<PathBuf> {
        self.pending_writes.remove(name);
        if let Some(prev) = self.files.remove(name) {
            let group = prev.range as usize;
            self.lru[group].remove(&(prev.used, name.to_owned()));
            self.unindex_name(name);
            self.used[group] -= prev.bytes;
            self.counts[group] -= 1;
            return Some(self.dir.join(name));
        }
        None
    }

    pub fn invalidate_detached(&mut self, prefix: &str, partition: Option<&str>) -> Vec<PathBuf> {
        self.pending_writes.retain(|k, _| {
            !(k[2..].starts_with(prefix)
                && partition.is_none_or(|hash| super::in_scope(k, Some(hash))))
        });
        let names = self
            .files
            .keys()
            .filter(|k| {
                k[2..].starts_with(prefix)
                    && partition.is_none_or(|hash| super::in_scope(k, Some(hash)))
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut paths = Vec::with_capacity(names.len());
        for name in names {
            if let Some(p) = self.forget_detached(&name) {
                paths.push(p);
            }
        }
        paths
    }

    pub fn scope_bytes(&self, hash: Option<&str>) -> usize {
        if let Some(h) = hash {
            return self.by_partition.get(h).map_or(0, |names| {
                names
                    .iter()
                    .filter_map(|n| self.files.get(n))
                    .map(|item| item.bytes)
                    .sum()
            });
        }
        self.used[0] + self.used[1]
    }

    pub fn clear_scope(&mut self, hash: Option<&str>) -> bool {
        self.pending_writes.retain(|k, _| !super::in_scope(k, hash));
        if let Some(h) = hash {
            if let Some(names) = self.by_partition.remove(h) {
                for name in names {
                    if let Some(prev) = self.files.remove(&name) {
                        let group = prev.range as usize;
                        self.lru[group].remove(&(prev.used, name.clone()));
                        if let Some(prefix) = name.get(..SLOT_PREFIX_LEN)
                            && let Some(list) = self.by_slot.get_mut(prefix)
                        {
                            list.retain(|existing| existing != &name);
                            if list.is_empty() {
                                self.by_slot.remove(prefix);
                            }
                        }
                        self.used[group] -= prev.bytes;
                        self.counts[group] -= 1;
                    }
                }
            }
        } else {
            self.files.clear();
            self.by_slot.clear();
            self.by_partition.clear();
            self.lru[0].clear();
            self.lru[1].clear();
            self.used = [0; 2];
            self.counts = [0; 2];
        }
        // Scan disk too, to retry previously locked entries. Legacy
        // records lack a partition index and require an explicit global clear.
        let Ok(files) = fs::read_dir(&self.dir) else {
            return false;
        };
        let mut ok = true;
        for f in files {
            let Ok(f) = f else {
                ok = false;
                continue;
            };
            let Ok(name) = f.file_name().into_string() else {
                continue;
            };
            if (owned(&name) && super::in_scope(&name, hash)) || (hash.is_none() && legacy(&name)) {
                if !f.file_type().is_ok_and(|t| t.is_file()) {
                    ok = false;
                    continue;
                }
                if let Err(e) = fs::remove_file(f.path())
                    && e.kind() != io::ErrorKind::NotFound
                {
                    ok = false;
                }
            }
        }
        ok
    }

    pub fn start_read_name(&mut self, name: &str) -> Option<ReadTicket> {
        let next_seq = self.seq + 1;
        let item = self.files.get_mut(name)?;
        let old_used = item.used;
        let group = item.range as usize;
        item.used = next_seq;
        let bytes = item.bytes;
        let revision = item.revision;
        self.seq = next_seq;
        self.lru[group].remove(&(old_used, name.to_owned()));
        self.lru[group].insert((next_seq, name.to_owned()));
        Some(ReadTicket {
            name: name.to_owned(),
            path: self.dir.join(name),
            bytes,
            revision,
        })
    }

    /// Creates a read-only ticket for background preloading without altering
    /// disk LRU ordering.
    pub fn prefetch_ticket(&self, name: &str) -> Option<ReadTicket> {
        let item = self.files.get(name)?;
        Some(ReadTicket {
            name: name.to_owned(),
            path: self.dir.join(name),
            bytes: item.bytes,
            revision: item.revision,
        })
    }

    /// Selects disk tickets belonging to `partition` not already present in
    /// `in_ram`, prioritizing regular assets (`o-`) over `206` ranges (`r-`)
    /// and newest records first, bounded by `max_entries` and `max_bytes`.
    pub fn partition_prefetch_tickets(
        &self,
        partition: &str,
        in_ram: &HashMap<String, CacheEntry>,
        already_planned: &HashSet<String>,
        max_entries: usize,
        max_bytes: usize,
    ) -> Vec<ReadTicket> {
        let Some(names) = self.by_partition.get(partition) else {
            return Vec::new();
        };
        let mut candidates: Vec<(&String, &Item)> = names
            .iter()
            .filter(|name| !in_ram.contains_key(*name) && !already_planned.contains(*name))
            .filter_map(|name| self.files.get(name).map(|item| (name, item)))
            .collect();
        // Regular assets first, then newest LRU sequence first.
        candidates.sort_unstable_by(|(_, a), (_, b)| {
            a.range.cmp(&b.range).then_with(|| b.used.cmp(&a.used))
        });
        let mut tickets = Vec::new();
        let mut planned_bytes = 0usize;
        for (name, item) in candidates {
            if tickets.len() >= max_entries {
                break;
            }
            if planned_bytes.saturating_add(item.bytes) > max_bytes && !tickets.is_empty() {
                continue;
            }
            if item.bytes > max_bytes {
                continue;
            }
            planned_bytes = planned_bytes.saturating_add(item.bytes);
            tickets.push(ReadTicket {
                name: name.clone(),
                path: self.dir.join(name),
                bytes: item.bytes,
                revision: item.revision,
            });
        }
        tickets
    }

    pub fn slot_count(&self, slot_prefix: &str) -> usize {
        self.by_slot.get(slot_prefix).map_or(0, Vec::len)
    }

    pub fn touch_name(&mut self, name: &str) {
        let next_seq = self.seq + 1;
        if let Some(item) = self.files.get_mut(name) {
            let old_used = item.used;
            let group = item.range as usize;
            item.used = next_seq;
            self.seq = next_seq;
            self.lru[group].remove(&(old_used, name.to_owned()));
            self.lru[group].insert((next_seq, name.to_owned()));
        }
    }

    pub fn slot_tickets(&self, slot_prefix: &str, limit: usize) -> Vec<ReadTicket> {
        let Some(mut names) = self.by_slot.get(slot_prefix).cloned() else {
            return Vec::new();
        };
        // Inspect newest records first so a newer Vary shape always beats an
        // older record, without mutating LRU `used` counters during probing.
        names.sort_by(|a, b| {
            let ua = self.files.get(a).map_or(0, |i| i.used);
            let ub = self.files.get(b).map_or(0, |i| i.used);
            ub.cmp(&ua)
        });
        let mut tickets = Vec::new();
        for name in names.into_iter().take(limit) {
            if let Some(item) = self.files.get(&name) {
                tickets.push(ReadTicket {
                    path: self.dir.join(&name),
                    name,
                    bytes: item.bytes,
                    revision: item.revision,
                });
            }
        }
        tickets
    }

    pub fn forget_slot_except(&mut self, slot_prefix: &str, keep: &str) -> Vec<PathBuf> {
        // Cancel any in-flight unpublished writes for incompatible variants in
        // this slot so an older ticket cannot publish after a newer Vary shape.
        self.pending_writes
            .retain(|k, _| !(k.starts_with(slot_prefix) && k != keep));
        let Some(names) = self.by_slot.get(slot_prefix).cloned() else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        for name in names {
            if name != keep
                && let Some(p) = self.forget_detached(&name)
            {
                paths.push(p);
            }
        }
        paths
    }

    pub fn has_file(&self, name: &str) -> bool {
        self.files.contains_key(name)
    }

    pub fn current(&self, ticket: &ReadTicket) -> bool {
        self.files
            .get(&ticket.name)
            .is_some_and(|e| e.revision == ticket.revision)
    }

    pub fn begin_write(&mut self, name: &str) -> WriteTicket {
        self.seq += 1;
        let ticket_id = self.seq;
        self.pending_writes.insert(name.to_owned(), ticket_id);
        WriteTicket {
            name: name.to_owned(),
            path: self.dir.join(name),
            ticket_id,
        }
    }

    pub fn is_write_current(&self, ticket: &WriteTicket) -> bool {
        self.pending_writes.get(&ticket.name) == Some(&ticket.ticket_id)
    }

    pub fn finish_write(
        &mut self,
        ticket: WriteTicket,
        record_len: usize,
        rename_ok: bool,
        removed: bool,
    ) -> WriteCommit {
        let mut evicted_names = Vec::new();
        let mut cleanup_paths = Vec::new();
        let mut persisted = false;
        let still_current = self.pending_writes.get(&ticket.name) == Some(&ticket.ticket_id);
        if still_current {
            self.pending_writes.remove(&ticket.name);
        }
        if rename_ok && still_current && !removed {
            let name = ticket.name.clone();
            self.remember(ticket.name, record_len, &mut evicted_names, &mut cleanup_paths);
            persisted = self.files.contains_key(&name);
        } else if rename_ok {
            // Write was cleared/invalidated during rename. Only delete the path
            // if no newer write superseded it and it is not tracked as live.
            if !self.pending_writes.contains_key(&ticket.name)
                && !self.files.contains_key(&ticket.name)
            {
                cleanup_paths.push(ticket.path);
            }
        } else if still_current
            && let Some(path) = self.forget_detached(&ticket.name)
        {
            cleanup_paths.push(path);
        }
        WriteCommit {
            persisted,
            evicted_names,
            cleanup_paths,
        }
    }
}

impl WriteTicket {
    /// Writes `record` to a unique sibling temporary file. Runs completely
    /// outside the global cache Mutex.
    pub fn write_temp(&self, record: &[u8]) -> io::Result<PathBuf> {
        static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self.path.with_extension(format!(
            "{}.{unique}.{seq}.tmp",
            std::process::id()
        ));
        let res = (|| -> io::Result<()> {
            let mut f = fs::File::create_new(&tmp)?;
            f.write_all(record)?;
            f.flush()?;
            Ok(())
        })();
        match res {
            Ok(()) => Ok(tmp),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }
}

pub(super) enum ReadOutcome {
    Matched(DecodedRecord),
    VaryHint(Vec<String>),
    InvalidOrOtherKey,
}

impl ReadTicket {
    #[cfg(test)]
    pub fn read(&self, key: &Key) -> Option<DecodedRecord> {
        match self.read_outcome(key) {
            ReadOutcome::Matched(decoded) => Some(decoded),
            _ => None,
        }
    }

    fn read_raw_bytes(&self) -> Option<Vec<u8>> {
        let file = fs::File::open(&self.path).ok()?;
        let meta = file.metadata().ok()?;
        if meta.len() != self.bytes as u64 || self.bytes as u64 > MAX_RECORD {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.bytes);
        if (&file).take(MAX_RECORD + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() != self.bytes
        {
            return None;
        }
        Some(bytes)
    }

    /// Strictly read-only file open with no `set_modified` NTFS metadata write.
    /// LRU recency is tracked in memory by `Disk::start_read_name` / `touch_name`.
    pub fn read_outcome(&self, key: &Key) -> ReadOutcome {
        let Some(bytes) = self.read_raw_bytes() else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        decode_outcome(key, bytes)
    }

    /// Read-only disk decode for background active-tab preloading. Verifies
    /// SHA-256 and structural invariants without needing a live `HttpRequest`,
    /// preserving LZ4 bytes directly into RAM with zero recompression.
    pub fn read_prefetch(&self, known_url: Option<String>) -> Option<DecodedRecord> {
        let bytes = self.read_raw_bytes()?;
        decode_prefetch(&self.name, known_url, bytes)
    }
}

// Length prefixes keep empty fields, Unicode, and repeated fields distinct.
fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

pub(super) fn encode(
    key: &Key,
    variant_name: &str,
    vary_fields: &[String],
    e: &CacheEntry,
) -> Option<Vec<u8>> {
    let raw_len = e.body.raw_len();
    let stored = e.body.stored_bytes();
    if key.sensitive
        || e.headers.len() > 1024
        || raw_len > MAX_BODY
        || stored.len() > MAX_BODY
        || vary_fields.len() > 64
    {
        return None;
    }
    let codec = if e.body.is_compressed() {
        BODY_CODEC_LZ4
    } else {
        BODY_CODEC_RAW
    };
    let mut out = Vec::with_capacity(stored.len() + 1024);
    out.extend_from_slice(MAGIC_V8);
    put(&mut out, variant_name);
    put(&mut out, &key.name);
    out.extend_from_slice(&(vary_fields.len() as u32).to_be_bytes());
    for field in vary_fields {
        put(&mut out, field);
    }
    out.extend_from_slice(&e.status.to_be_bytes());
    out.extend_from_slice(&e.stored_epoch.to_be_bytes());
    out.extend_from_slice(&e.expires_epoch.to_be_bytes());
    out.extend_from_slice(&(e.encoded_body_size as u64).to_be_bytes());
    out.push(e.must_revalidate as u8);
    out.push(codec);
    out.extend_from_slice(&(raw_len as u32).to_be_bytes());
    put(&mut out, &e.reason);
    out.extend_from_slice(&(e.headers.len() as u32).to_be_bytes());
    for (k, v) in &e.headers {
        put(&mut out, k);
        put(&mut out, v);
    }
    if out.len() + 32 > MAX_META {
        return None;
    }
    out.extend_from_slice(stored);
    let digest = Sha2::Sha256.hash(&out);
    out.extend_from_slice(&digest);
    Some(out)
}

fn take<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = input.split_at_checked(N)?;
    *input = rest;
    head.try_into().ok()
}

fn string(input: &mut &[u8]) -> Option<String> {
    let n = u32::from_be_bytes(take(input)?) as usize;
    if n > MAX_META {
        return None;
    }
    let (head, rest) = input.split_at_checked(n)?;
    *input = rest;
    Some(std::str::from_utf8(head).ok()?.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormatVersion {
    Frc4,
    Frc7,
    Frc8,
}

fn parse_vary_list(input: &mut &[u8]) -> Option<Vec<String>> {
    let vary_len = u32::from_be_bytes(take(input)?) as usize;
    if vary_len > 64 {
        return None;
    }
    let mut vary_fields = Vec::with_capacity(vary_len);
    for _ in 0..vary_len {
        let f = string(input)?;
        if !is_valid_header_name(&f) || f.eq_ignore_ascii_case("cookie") {
            return None;
        }
        vary_fields.push(f);
    }
    Some(vary_fields)
}

fn decode_outcome(key: &Key, bytes: Vec<u8>) -> ReadOutcome {
    let Some((mut input, hash)) = bytes.len().checked_sub(32).and_then(|n| bytes.split_at_checked(n))
    else {
        return ReadOutcome::InvalidOrOtherKey;
    };
    if Sha2::Sha256.hash(input) != hash {
        return ReadOutcome::InvalidOrOtherKey;
    }
    let (version, stored_variant, stored_base, vary_fields) = if let Some(rest) = input.strip_prefix(MAGIC_V4) {
        input = rest;
        let Some(stored) = string(&mut input) else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        if stored != key.name {
            return ReadOutcome::InvalidOrOtherKey;
        }
        (FormatVersion::Frc4, stored.clone(), stored, Vec::new())
    } else {
        let (version, rest) = if let Some(r) = input.strip_prefix(MAGIC_V8) {
            (FormatVersion::Frc8, r)
        } else if let Some(r) = input.strip_prefix(MAGIC_V7) {
            (FormatVersion::Frc7, r)
        } else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        input = rest;
        let (Some(stored_variant), Some(stored_base)) = (string(&mut input), string(&mut input))
        else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        if stored_base != key.name
            || !owned(&stored_variant)
            || stored_base.get(..SLOT_PREFIX_LEN) != stored_variant.get(..SLOT_PREFIX_LEN)
        {
            return ReadOutcome::InvalidOrOtherKey;
        }
        let Some(vary_fields) = parse_vary_list(&mut input) else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        // Verify the current request's Vary-nominated headers produce the exact
        // variant digest stored inside the checksummed record. If not, return
        // `VaryHint` so cold discovery can jump directly in O(1) to the exact
        // variant for this request even when a slot holds >8 persisted variants.
        if key.variant_name(&vary_fields) != stored_variant {
            return ReadOutcome::VaryHint(vary_fields);
        }
        (version, stored_variant, stored_base, vary_fields)
    };
    let remaining_offset = bytes.len() - 32 - input.len();
    match decode_rest(
        version,
        key.range.is_some(),
        key.url.clone(),
        stored_variant,
        stored_base,
        vary_fields,
        remaining_offset,
        bytes,
    ) {
        Some(decoded) => ReadOutcome::Matched(decoded),
        None => ReadOutcome::InvalidOrOtherKey,
    }
}

fn decode_prefetch(
    expected_variant: &str,
    known_url: Option<String>,
    bytes: Vec<u8>,
) -> Option<DecodedRecord> {
    let (mut input, hash) = bytes
        .len()
        .checked_sub(32)
        .and_then(|n| bytes.split_at_checked(n))?;
    if Sha2::Sha256.hash(input) != hash {
        return None;
    }
    let (version, rest) = if let Some(r) = input.strip_prefix(MAGIC_V8) {
        (FormatVersion::Frc8, r)
    } else if let Some(r) = input.strip_prefix(MAGIC_V7) {
        (FormatVersion::Frc7, r)
    } else {
        return None;
    };
    input = rest;
    let stored_variant = string(&mut input)?;
    let stored_base = string(&mut input)?;
    if stored_variant != expected_variant
        || !owned(&stored_variant)
        || !owned(&stored_base)
        || stored_base.get(..SLOT_PREFIX_LEN) != stored_variant.get(..SLOT_PREFIX_LEN)
    {
        return None;
    }
    let vary_fields = parse_vary_list(&mut input)?;
    let remaining_offset = bytes.len() - 32 - input.len();
    decode_rest(
        version,
        expected_variant.starts_with('r'),
        known_url.unwrap_or_default(),
        stored_variant,
        stored_base,
        vary_fields,
        remaining_offset,
        bytes,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_rest(
    version: FormatVersion,
    is_range: bool,
    url: String,
    stored_variant: String,
    stored_base: String,
    vary_fields: Vec<String>,
    offset: usize,
    mut bytes: Vec<u8>,
) -> Option<DecodedRecord> {
    let mut input = &bytes[offset..bytes.len() - 32];
    let status = u16::from_be_bytes(take(&mut input)?);
    if if is_range {
        status != 206
    } else {
        !matches!(
            status,
            200 | 203 | 204 | 300 | 301 | 302 | 303 | 307 | 308 | 404 | 410
        )
    } {
        return None;
    }
    let stored_epoch = u64::from_be_bytes(take(&mut input)?);
    let expires_epoch = u64::from_be_bytes(take(&mut input)?);
    let encoded = if version == FormatVersion::Frc4 {
        None
    } else {
        Some(usize::try_from(u64::from_be_bytes(take(&mut input)?)).ok()?)
    };
    let must_revalidate = take::<1>(&mut input)?[0] != 0;
    let v8_body_info = if version == FormatVersion::Frc8 {
        let codec = take::<1>(&mut input)?[0];
        let raw_len = u32::from_be_bytes(take(&mut input)?) as usize;
        if raw_len > MAX_BODY || !matches!(codec, BODY_CODEC_RAW | BODY_CODEC_LZ4) {
            return None;
        }
        Some((codec, raw_len))
    } else {
        None
    };
    let reason = string(&mut input)?;
    if !is_valid_reason_phrase(&reason) {
        return None;
    }
    let n = u32::from_be_bytes(take(&mut input)?);
    if n > 1024 {
        return None;
    }
    let mut headers = HeaderList::new();
    for _ in 0..n {
        let k = string(&mut input)?;
        let v = string(&mut input)?;
        if !is_valid_header_name(&k)
            || !is_valid_header_value(&v)
            || k.eq_ignore_ascii_case("set-cookie")
            || k.eq_ignore_ascii_case("set-cookie2")
            || k.eq_ignore_ascii_case("cookie")
            || k.eq_ignore_ascii_case("clear-site-data")
        {
            return None;
        }
        headers.push((k, v));
    }
    if input.len() > MAX_BODY || bytes.len() - input.len() > MAX_META {
        return None;
    }
    let prefix = bytes.len() - input.len() - 32;
    let payload_len = input.len();
    bytes.copy_within(prefix..prefix + payload_len, 0);
    bytes.truncate(payload_len);

    let (body, raw_len) = match v8_body_info {
        Some((BODY_CODEC_RAW, raw_len)) => {
            if payload_len != raw_len {
                return None;
            }
            (StoredBody::Raw(Arc::from(bytes)), raw_len)
        }
        Some((BODY_CODEC_LZ4, raw_len)) => {
            if (raw_len > 0 && payload_len == 0) || (raw_len == 0 && payload_len > 1) {
                return None;
            }
            (
                StoredBody::Lz4 {
                    compressed: Arc::from(bytes),
                    raw_len,
                },
                raw_len,
            )
        }
        Some(_) => return None,
        None => {
            // Legacy FRC7 / FRC4 stored uncompressed bytes; compress on load
            // into RAM when worthwhile so old caches benefit seamlessly.
            let raw_len = bytes.len();
            (StoredBody::from_owned_raw(bytes, status, &headers), raw_len)
        }
    };

    let field = |k: &str| {
        headers
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(k))
            .map(|p| p.1.clone())
    };
    let partition = partition_of(&stored_variant)?.to_owned();
    Some(DecodedRecord {
        base_name: stored_base.clone(),
        variant_name: stored_variant,
        vary_fields,
        entry: CacheEntry {
            url,
            base_name: stored_base,
            partition,
            status,
            reason,
            etag: field("etag"),
            last_modified: field("last-modified"),
            encoded_body_size: encoded.unwrap_or_else(|| {
                if field("content-encoding").is_some() {
                    field("content-length")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0)
                } else {
                    raw_len
                }
            }),
            headers,
            body,
            stored_epoch,
            expires_epoch,
            must_revalidate,
            last_access_seq: 0,
            last_access_at: Instant::now(),
            durable_on_disk: true,
            from_disk: true,
        },
    })
}
