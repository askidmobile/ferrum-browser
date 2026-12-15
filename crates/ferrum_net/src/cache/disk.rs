//! Single-file atomic cache records. The key is a digest of the URL,
//! top-level site and request fields. Request cookies and URLs are not
//! serialized. A checksum detects corruption and mismatched files.
use super::{CacheEntry, HeaderList, Key, MAX_BODY, MAX_META, Size};
use crate::{Sha2, is_valid_header_name, is_valid_header_value};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    time::SystemTime,
};

const MAGIC: &[u8] = b"FRC4";
const MAX_RECORD: u64 = (MAX_BODY + MAX_META) as u64;
#[derive(Clone, Copy)]
struct Item {
    bytes: usize,
    used: u64,
    range: bool,
}

pub(super) struct Disk {
    dir: PathBuf,
    files: HashMap<String, Item>,
    used: [usize; 2],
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
            range,
        };
        if let Some(prev) = self.files.insert(name, item) {
            self.used[group] -= prev.bytes;
        }
        self.used[group] += size;
        let limit = self.limits[group];
        while self.used[group] > limit.bytes
            || self.files.values().filter(|e| e.range == range).count() > limit.entries
        {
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
        for item in self.files.values() {
            self.used[item.range as usize] += item.bytes;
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
    pub fn read(&mut self, key: &Key) -> Option<CacheEntry> {
        let name = &key.name;
        let item = self.files.get_mut(name)?;
        self.seq += 1;
        item.used = self.seq;
        let path = self.dir.join(name);
        let result = (|| {
            let file = fs::File::open(&path).ok()?;
            if file.metadata().ok()?.len() != item.bytes as u64 || item.bytes as u64 > MAX_RECORD {
                return None;
            }
            let mut bytes = Vec::with_capacity(item.bytes);
            file.take(MAX_RECORD + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() != item.bytes {
                return None;
            }
            decode(key, bytes)
        })();
        if result.is_none() {
            self.forget(name);
        } else if let Ok(f) = fs::OpenOptions::new().write(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
        result
    }
    pub fn write(&mut self, key: &Key, record: &[u8]) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let name = &key.name;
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
            self.remember(name.clone(), record.len());
        } else {
            let _ = fs::remove_file(tmp);
            self.forget(name);
        }
    }
}

// Length prefixes keep empty fields, Unicode, and repeated fields distinct.
fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}
pub(super) fn encode(key: &Key, e: &CacheEntry) -> Option<Vec<u8>> {
    if key.sensitive || e.headers.len() > 1024 || e.body.len() > MAX_BODY {
        return None;
    }
    let mut out = Vec::with_capacity(e.body.len() + 1024);
    out.extend_from_slice(MAGIC);
    put(&mut out, &key.name);
    out.extend_from_slice(&e.status.to_be_bytes());
    out.extend_from_slice(&e.stored_epoch.to_be_bytes());
    out.extend_from_slice(&e.expires_epoch.to_be_bytes());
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
fn decode(key: &Key, mut bytes: Vec<u8>) -> Option<CacheEntry> {
    let (mut input, hash) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
    if Sha2::Sha256.hash(input) != hash {
        return None;
    }
    input = input.strip_prefix(MAGIC)?;
    if string(&mut input)? != key.name {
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
    let must_revalidate = take::<1>(&mut input)?[0] != 0;
    let reason = string(&mut input)?;
    if !is_valid_header_value(&reason) {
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
        headers,
        body: bytes,
        stored_epoch,
        expires_epoch,
        must_revalidate,
        last_access_seq: 0,
    })
}
