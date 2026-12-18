//! Single-file atomic cache records. The key is a digest of the URL,
//! top-level site, and RFC 9111 Vary-selected request fields. Request cookies
//! and URLs are never serialized. A checksum detects corruption and mismatches.
//!
//! All file reads are strictly read-only (no `set_modified` NTFS metadata writes)
//! and all file writes/renames/deletes execute outside the global cache Mutex.
use super::{CacheEntry, HeaderList, Key, MAX_BODY, MAX_META, Size};
use crate::{Sha2, is_valid_header_name, is_valid_header_value, is_valid_reason_phrase};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

const MAGIC: &[u8] = b"FRC7";
const MAX_RECORD: u64 = (MAX_BODY + MAX_META) as u64;
const SLOT_PREFIX_LEN: usize = 67;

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
    bytes: usize,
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
    pub(super) variant_name: String,
    pub(super) vary_fields: Vec<String>,
    pub(super) entry: CacheEntry,
}

pub(super) struct Disk {
    dir: PathBuf,
    files: HashMap<String, Item>,
    by_slot: HashMap<String, Vec<String>>,
    pending_writes: HashMap<String, u64>,
    used: [usize; 2],
    counts: [usize; 2],
    limits: [Size; 2],
    seq: u64,
}

fn owned(name: &str) -> bool {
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
    pub fn open(dir: PathBuf, limits: [Size; 2]) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let mut disk = Self {
            dir,
            files: HashMap::new(),
            by_slot: HashMap::new(),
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
        let mut evicted = Vec::new();
        for (_, name, size) in files {
            disk.remember(name, size, &mut evicted);
        }
        for p in evicted {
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

    fn index_slot(&mut self, name: &str) {
        if let Some(prefix) = name.get(..SLOT_PREFIX_LEN) {
            let list = self.by_slot.entry(prefix.to_owned()).or_default();
            if !list.iter().any(|existing| existing == name) {
                list.push(name.to_owned());
            }
        }
    }

    fn unindex_slot(&mut self, name: &str) {
        if let Some(prefix) = name.get(..SLOT_PREFIX_LEN)
            && let Some(list) = self.by_slot.get_mut(prefix)
        {
            list.retain(|existing| existing != name);
            if list.is_empty() {
                self.by_slot.remove(prefix);
            }
        }
    }

    fn remember(&mut self, name: String, size: usize, remove_paths: &mut Vec<PathBuf>) {
        let range = name.starts_with('r');
        let group = range as usize;
        self.seq += 1;
        let item = Item {
            bytes: size,
            used: self.seq,
            revision: self.seq,
            range,
        };
        if let Some(prev) = self.files.insert(name.clone(), item) {
            self.used[group] -= prev.bytes;
        } else {
            self.counts[group] += 1;
            self.index_slot(&name);
        }
        self.used[group] += size;
        let limit = self.limits[group];
        while self.used[group] > limit.bytes || self.counts[group] > limit.entries {
            let Some(victim) = self
                .files
                .iter()
                .filter(|(_, e)| e.range == range)
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(path) = self.forget_detached(&victim) {
                remove_paths.push(path);
            }
        }
    }

    pub fn forget_detached(&mut self, name: &str) -> Option<PathBuf> {
        self.pending_writes.remove(name);
        if let Some(prev) = self.files.remove(name) {
            self.unindex_slot(name);
            self.used[prev.range as usize] -= prev.bytes;
            self.counts[prev.range as usize] -= 1;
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
        self.files
            .iter()
            .filter(|(k, _)| super::in_scope(k, hash))
            .map(|(_, item)| item.bytes)
            .sum()
    }

    pub fn clear_scope(&mut self, hash: Option<&str>) -> bool {
        self.pending_writes.retain(|k, _| !super::in_scope(k, hash));
        self.files.retain(|k, _| !super::in_scope(k, hash));
        self.by_slot.clear();
        self.used = [0; 2];
        self.counts = [0; 2];
        let keys: Vec<String> = self.files.keys().cloned().collect();
        for k in keys {
            self.index_slot(&k);
        }
        for item in self.files.values() {
            self.used[item.range as usize] += item.bytes;
            self.counts[item.range as usize] += 1;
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
                    ok = false
                }
            }
        }
        ok
    }

    pub fn start_read_name(&mut self, name: &str) -> Option<ReadTicket> {
        let next_seq = self.seq + 1;
        let item = self.files.get_mut(name)?;
        item.used = next_seq;
        let bytes = item.bytes;
        let revision = item.revision;
        self.seq = next_seq;
        Some(ReadTicket {
            name: name.to_owned(),
            path: self.dir.join(name),
            bytes,
            revision,
        })
    }

    pub fn slot_count(&self, slot_prefix: &str) -> usize {
        self.by_slot.get(slot_prefix).map_or(0, Vec::len)
    }

    pub fn touch_name(&mut self, name: &str) {
        let next_seq = self.seq + 1;
        if let Some(item) = self.files.get_mut(name) {
            item.used = next_seq;
            self.seq = next_seq;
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
    ) -> Vec<PathBuf> {
        let mut cleanup = Vec::new();
        let still_current = self.pending_writes.get(&ticket.name) == Some(&ticket.ticket_id);
        if still_current {
            self.pending_writes.remove(&ticket.name);
        }
        if rename_ok && still_current && !removed {
            self.remember(ticket.name, record_len, &mut cleanup);
        } else if rename_ok {
            // Write was cleared/invalidated during rename. Only delete the path
            // if no newer write superseded it and it is not tracked as live.
            if !self.pending_writes.contains_key(&ticket.name)
                && !self.files.contains_key(&ticket.name)
            {
                cleanup.push(ticket.path);
            }
        } else if still_current
            && let Some(path) = self.forget_detached(&ticket.name)
        {
            cleanup.push(path);
        }
        cleanup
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

    /// Strictly read-only file open with no `set_modified` NTFS metadata write.
    /// LRU recency is tracked in memory by `Disk::start_read_name` / `touch_name`.
    pub fn read_outcome(&self, key: &Key) -> ReadOutcome {
        let Ok(file) = fs::File::open(&self.path) else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        let Ok(meta) = file.metadata() else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        if meta.len() != self.bytes as u64 || self.bytes as u64 > MAX_RECORD {
            return ReadOutcome::InvalidOrOtherKey;
        }
        let mut bytes = Vec::with_capacity(self.bytes);
        if (&file).take(MAX_RECORD + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() != self.bytes
        {
            return ReadOutcome::InvalidOrOtherKey;
        }
        decode_outcome(key, bytes)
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
    if key.sensitive || e.headers.len() > 1024 || e.body.len() > MAX_BODY || vary_fields.len() > 64 {
        return None;
    }
    let mut out = Vec::with_capacity(e.body.len() + 1024);
    out.extend_from_slice(MAGIC);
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
    put(&mut out, &e.reason);
    out.extend_from_slice(&(e.headers.len() as u32).to_be_bytes());
    for (k, v) in &e.headers {
        put(&mut out, k);
        put(&mut out, v);
    }
    if out.len() + 32 > MAX_META {
        return None;
    }
    out.extend_from_slice(&e.body);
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

fn decode_outcome(key: &Key, bytes: Vec<u8>) -> ReadOutcome {
    let Some((mut input, hash)) = bytes.len().checked_sub(32).and_then(|n| bytes.split_at_checked(n))
    else {
        return ReadOutcome::InvalidOrOtherKey;
    };
    if Sha2::Sha256.hash(input) != hash {
        return ReadOutcome::InvalidOrOtherKey;
    }
    let legacy = input.starts_with(b"FRC4");
    let (stored_variant, vary_fields) = if legacy {
        let Some(rest) = input.strip_prefix(b"FRC4") else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        input = rest;
        let Some(stored) = string(&mut input) else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        if stored != key.name {
            return ReadOutcome::InvalidOrOtherKey;
        }
        (stored, Vec::new())
    } else {
        let Some(rest) = input.strip_prefix(MAGIC) else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        input = rest;
        let (Some(stored_variant), Some(stored_base)) = (string(&mut input), string(&mut input))
        else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        if stored_base != key.name || !owned(&stored_variant) {
            return ReadOutcome::InvalidOrOtherKey;
        }
        let Some(vary_len_bytes) = take(&mut input) else {
            return ReadOutcome::InvalidOrOtherKey;
        };
        let vary_len = u32::from_be_bytes(vary_len_bytes) as usize;
        if vary_len > 64 {
            return ReadOutcome::InvalidOrOtherKey;
        }
        let mut vary_fields = Vec::with_capacity(vary_len);
        for _ in 0..vary_len {
            let Some(f) = string(&mut input) else {
                return ReadOutcome::InvalidOrOtherKey;
            };
            if !is_valid_header_name(&f) || f.eq_ignore_ascii_case("cookie") {
                return ReadOutcome::InvalidOrOtherKey;
            }
            vary_fields.push(f);
        }
        // Verify the current request's Vary-nominated headers produce the exact
        // variant digest stored inside the checksummed record. If not, return
        // `VaryHint` so cold discovery can jump directly in O(1) to the exact
        // variant for this request even when a slot holds >8 persisted variants.
        if key.variant_name(&vary_fields) != stored_variant {
            return ReadOutcome::VaryHint(vary_fields);
        }
        (stored_variant, vary_fields)
    };
    let remaining_offset = bytes.len() - 32 - input.len();
    match decode_rest(key, legacy, stored_variant, vary_fields, remaining_offset, bytes) {
        Some(decoded) => ReadOutcome::Matched(decoded),
        None => ReadOutcome::InvalidOrOtherKey,
    }
}

fn decode_rest(
    key: &Key,
    legacy: bool,
    stored_variant: String,
    vary_fields: Vec<String>,
    offset: usize,
    mut bytes: Vec<u8>,
) -> Option<DecodedRecord> {
    let mut input = &bytes[offset..bytes.len() - 32];
    let status = u16::from_be_bytes(take(&mut input)?);
    if if key.range.is_some() {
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
    let encoded = if legacy {
        None
    } else {
        Some(usize::try_from(u64::from_be_bytes(take(&mut input)?)).ok()?)
    };
    let must_revalidate = take::<1>(&mut input)?[0] != 0;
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
    let len = input.len();
    bytes.copy_within(prefix..prefix + len, 0);
    bytes.truncate(len);
    let field = |k: &str| {
        headers
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(k))
            .map(|p| p.1.clone())
    };
    Some(DecodedRecord {
        variant_name: stored_variant,
        vary_fields,
        entry: CacheEntry {
            url: key.url.clone(),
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
                    len
                }
            }),
            headers,
            body: bytes,
            stored_epoch,
            expires_epoch,
            must_revalidate,
            last_access_seq: 0,
        },
    })
}
