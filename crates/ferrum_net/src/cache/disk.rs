//! Single-file atomic cache records. The key is a digest of the URL,
//! top-level site and request fields. Request cookies and URLs are not
//! serialized. A checksum detects corruption and mismatched files.
use super::{CacheEntry, HeaderList, Key, MAX_BODY, MAX_META, Size};
use crate::{Sha2, is_valid_header_name, is_valid_header_value, is_valid_reason_phrase};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    time::SystemTime,
};

const MAGIC: &[u8] = b"FRC5";
const BOUND_MAGIC: &[u8] = b"FRC6";
const MAX_RECORD: u64 = (MAX_BODY + MAX_META) as u64;
#[derive(Clone, Copy)]
struct Item {
    bytes: usize,
    used: u64,
    revision: u64,
    range: bool,
}

/// Files are read and checksummed without holding the profile lock. The
/// original index revision must still exist before installing the result.
pub(super) struct ReadTicket {
    path: PathBuf,
    bytes: usize,
    revision: u64,
}

pub(super) struct Disk {
    dir: PathBuf,
    files: HashMap<String, Item>,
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
        for (_, name, size) in files {
            disk.remember(name, size);
        }
        Ok(disk)
    }
    pub fn count(&self) -> usize {
        self.files.len()
    }
    pub fn contains(&self, name: &str) -> bool {
        self.files.contains_key(name)
    }
    pub fn bytes(&self) -> [usize; 2] {
        self.used
    }
    fn remember(&mut self, name: String, size: usize) {
        let range = name.starts_with('r');
        let group = range as usize;
        self.seq += 1;
        let item = Item {
            bytes: size,
            used: self.seq,
            revision: self.seq,
            range,
        };
        if let Some(prev) = self.files.insert(name, item) {
            self.used[group] -= prev.bytes;
        } else {
            self.counts[group] += 1;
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
            self.forget(&victim);
        }
    }
    pub fn forget(&mut self, name: &str) {
        if let Some(prev) = self.files.remove(name) {
            self.used[prev.range as usize] -= prev.bytes;
            self.counts[prev.range as usize] -= 1;
            let _ = fs::remove_file(self.dir.join(name));
        }
    }
    pub fn invalidate(&mut self, prefix: &str, partition: Option<&str>) {
        let names = self
            .files
            .keys()
            .filter(|k| {
                k[2..].starts_with(prefix)
                    && partition.is_none_or(|hash| super::in_scope(k, Some(hash)))
            })
            .cloned()
            .collect::<Vec<_>>();
        for name in names {
            self.forget(&name);
        }
    }
    pub fn scope_bytes(&self, hash: Option<&str>) -> usize {
        self.files
            .iter()
            .filter(|(k, _)| super::in_scope(k, hash))
            .map(|(_, item)| item.bytes)
            .sum()
    }
    pub fn clear_scope(&mut self, hash: Option<&str>) -> bool {
        self.files.retain(|k, _| !super::in_scope(k, hash));
        self.used = [0; 2];
        self.counts = [0; 2];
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
    pub fn start_read(&mut self, key: &Key) -> Option<ReadTicket> {
        let item = self.files.get_mut(key.disk_name())?;
        self.seq += 1;
        item.used = self.seq;
        Some(ReadTicket {
            path: self.dir.join(key.disk_name()),
            bytes: item.bytes,
            revision: item.revision,
        })
    }
    pub fn current(&self, key: &Key, ticket: &ReadTicket) -> bool {
        self.files
            .get(key.disk_name())
            .is_some_and(|e| e.revision == ticket.revision)
    }
    pub fn write(&mut self, key: &Key, record: &[u8]) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let name = key.disk_name();
        let path = self.dir.join(name);
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!(
            "{}.{unique}.{seq}.tmp",
            std::process::id()
        ));
        let result = (|| -> io::Result<()> {
            let mut f = fs::File::create_new(&tmp)?;
            f.write_all(record)?;
            f.flush()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if result.is_ok() {
            self.remember(name.to_owned(), record.len());
        } else {
            let _ = fs::remove_file(tmp);
            self.forget(name);
        }
    }
}

impl ReadTicket {
    pub fn read(&self, key: &Key) -> Option<CacheEntry> {
        self.load(key, false)
    }
    pub fn read_variant(&self, key: &Key) -> Option<CacheEntry> {
        self.load(key, true)
    }
    fn load(&self, key: &Key, validation_only: bool) -> Option<CacheEntry> {
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
            .or_else(|_| fs::File::open(&self.path))
            .ok()?;
        if file.metadata().ok()?.len() != self.bytes as u64 || self.bytes as u64 > MAX_RECORD {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.bytes);
        if key.disk_name() != key.name && !validation_only {
            // Reject a different credential digest before reading a large
            // body. The separate validation path verifies the entire record.
            bytes.resize(8 + key.name.len(), 0);
            file.read_exact(&mut bytes).ok()?;
            if &bytes[8..] != key.name.as_bytes() {
                return None;
            }
        }
        (&file).take(MAX_RECORD + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() != self.bytes {
            return None;
        }
        let result = decode(key, bytes, validation_only)?;
        // Touch the verified handle, not a replacement at the same path.
        let _ = file.set_modified(SystemTime::now());
        Some(result)
    }
}

// Length prefixes keep empty fields, Unicode, and repeated fields distinct.
fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}
pub(super) fn encode(key: &Key, e: &CacheEntry) -> Option<Vec<u8>> {
    if !key.disk_candidate() || e.headers.len() > 1024 || e.body.len() > MAX_BODY {
        return None;
    }
    let mut out = Vec::with_capacity(e.body.len() + 1024);
    let bound = key.disk_name() != key.name;
    out.extend_from_slice(if bound { BOUND_MAGIC } else { MAGIC });
    put(&mut out, &key.name);
    if bound {
        put(&mut out, key.disk_name());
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
fn decode(key: &Key, mut bytes: Vec<u8>, validation_only: bool) -> Option<CacheEntry> {
    let (mut input, hash) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
    if Sha2::Sha256.hash(input) != hash {
        return None;
    }
    let legacy = input.starts_with(b"FRC4");
    let bound = input.starts_with(BOUND_MAGIC);
    input = input.strip_prefix(if legacy {
        b"FRC4".as_slice()
    } else if bound {
        BOUND_MAGIC
    } else {
        MAGIC
    })?;
    let stored = string(&mut input)?;
    if bound && (key.disk_name() == key.name || string(&mut input)? != key.disk_name()) {
        return None;
    }
    if validation_only {
        if !bound || !owned(&stored) || stored == key.name || stored.get(..68) != key.name.get(..68)
        {
            return None;
        }
    } else if stored != key.name {
        return None;
    }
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
    Some(CacheEntry {
        url: key.url.clone(),
        status,
        reason,
        etag: field("etag"),
        last_modified: field("last-modified"),
        // FRC4 kept only the decoded body and original response headers.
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
    })
}
