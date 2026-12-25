//! The browser, never the renderer, owns this directory. Each committed
//! database consists of a snapshot followed by a bounded insert journal.
//! Check frame metadata on startup and every payload before releasing bytes.
use super::broker::{DATABASE_LIMIT, MAX_FILES, NAME_LIMIT, Name};
use ferrum_net::digest::Sha2;
use ferrum_platform::{
    ipc::{self, Wire},
    wire_fields,
};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 4] = b"FID2";
pub(super) const MAX_PATCHES: usize = 512;
const JOURNAL: usize = 4 + 8 + 8 + 4 + 32;
const FOOTER: usize = 4 + 32;
const HEADER_LIMIT: usize = 2 * NAME_LIMIT + 128;

#[derive(Clone, Default)]
pub(super) struct Header {
    pub key: Name,
    pub version: u64,
    pub revision: u64,
    pub len: usize,
    checksum: Vec<u8>,
}
wire_fields!(Header {
    key,
    version,
    revision,
    len,
    checksum
});

pub(super) struct Directory(PathBuf);

fn regular(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.file_type().is_file() {
        return Err(ipc::invalid());
    }
    File::open(path)
}
struct Scan {
    header: Header,
    end: u64,
    patches: usize,
    payload: Vec<u8>,
}
/// A short final write has no commit marker. It is not part of the visible
/// revision and the next writer truncates it while holding the profile lock.
fn inspect(file: &mut File, read_payload: bool) -> io::Result<Scan> {
    let mut prefix = [0u8; 8];
    file.read_exact(&mut prefix)?;
    let len = u32::from_le_bytes(prefix[4..].try_into().unwrap()) as usize;
    if len > HEADER_LIMIT {
        return Err(ipc::invalid());
    }
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes)?;
    let mut h = match &prefix[..4] {
        b"FID1" => {
            // Previous default storage layout, before named buckets.
            let ((origin, name), version, revision, len, checksum) =
                <((String, String), u64, u64, usize, Vec<u8>)>::decode(&bytes)?;
            Header {
                key: (origin, name, 0),
                version,
                revision,
                len,
                checksum,
            }
        }
        b"FID2" => Header::decode(&bytes)?,
        _ => return Err(ipc::invalid()),
    };
    let file_len = file.metadata()?.len();
    let mut end = (8 + len + h.len.min(DATABASE_LIMIT)) as u64;
    if h.key.0.len() > NAME_LIMIT
        || h.key.1.len() > NAME_LIMIT
        || h.len > DATABASE_LIMIT
        || h.checksum.len() != 32
        || h.version == 0
        || h.revision == 0
        || file_len < end
        || file_len
            > (2 * DATABASE_LIMIT + HEADER_LIMIT + MAX_PATCHES * (JOURNAL + FOOTER) + 256) as u64
    {
        return Err(ipc::invalid());
    }
    let mut data = Vec::new();
    if read_payload {
        data.resize(h.len, 0);
        file.read_exact(&mut data)?;
        if Sha2::Sha256.hash(&data) != h.checksum {
            return Err(ipc::invalid());
        }
    } else if file_len > end {
        file.seek(SeekFrom::Start(end))?;
    }
    let mut patches = 0;
    while file_len - end >= JOURNAL as u64 {
        let mut hdr = [0u8; JOURNAL];
        file.read_exact(&mut hdr)?;
        let prev = u64::from_le_bytes(hdr[4..12].try_into().unwrap());
        let rev = u64::from_le_bytes(hdr[12..20].try_into().unwrap());
        let n = u32::from_le_bytes(hdr[20..24].try_into().unwrap()) as usize;
        if &hdr[..4] != b"FJR1"
            || prev != h.revision
            || rev <= prev
            || n == 0
            || n > DATABASE_LIMIT - h.len
            || patches == MAX_PATCHES
        {
            return Err(ipc::invalid());
        }
        let next = end + (JOURNAL + n + FOOTER) as u64;
        if next > file_len {
            break;
        }
        if read_payload {
            data.resize(h.len + n, 0);
            file.read_exact(&mut data[h.len..])?;
            if Sha2::Sha256.hash(&data[h.len..]) != hdr[24..] {
                return Err(ipc::invalid());
            }
        } else {
            file.seek(SeekFrom::Current(n as i64))?;
        }
        let mut trailer = [0u8; FOOTER];
        file.read_exact(&mut trailer)?;
        if trailer[..4] != *b"FEND" || Sha2::Sha256.hash(&hdr) != trailer[4..] {
            return Err(ipc::invalid());
        }
        end = next;
        h.revision = rev;
        h.len += n;
        patches += 1;
    }
    Ok(Scan {
        header: h,
        end,
        patches,
        payload: data,
    })
}
impl Directory {
    pub(super) fn new(path: PathBuf) -> Self {
        Self(path)
    }
    fn ensure(&self) -> io::Result<()> {
        if !self.0.try_exists()? {
            fs::create_dir_all(&self.0)?;
        }
        if !self.0.symlink_metadata()?.file_type().is_dir() {
            return Err(ipc::invalid());
        }
        Ok(())
    }
    fn path(&self, key: &Name) -> io::Result<PathBuf> {
        let bytes = if key.2 == 0 {
            (key.0.clone(), key.1.clone()).encode()?
        } else {
            key.encode()?
        };
        let digest = Sha2::Sha256.hash(&bytes);
        let mut name = String::with_capacity(68);
        const HEX: &[u8] = b"0123456789abcdef";
        for b in digest {
            name.push(HEX[(b >> 4) as usize] as char);
            name.push(HEX[(b & 15) as usize] as char);
        }
        name.push_str(".fdb");
        Ok(self.0.join(name))
    }
    pub(super) fn list(&self) -> io::Result<Vec<Header>> {
        if !self.0.try_exists()? {
            return Ok(Vec::new());
        }
        self.ensure()?;
        let mut files = Vec::new();
        for e in self.0.read_dir()? {
            let path = e?.path();
            if path.extension().is_none_or(|ext| ext != "fdb") {
                continue;
            }
            // A damaged file must not prevent access to unrelated origins.
            // It remains in place. A fresh commit will never overwrite it.
            if let Ok(h) = regular(&path).and_then(|mut f| inspect(&mut f, false).map(|s| s.header))
                && self.path(&h.key)? == path
            {
                if files.len() >= MAX_FILES {
                    return Err(ipc::invalid());
                }
                files.push(h);
            }
        }
        Ok(files)
    }
    pub(super) fn load(&self, key: &Name, revision: u64) -> io::Result<Vec<u8>> {
        self.ensure()?;
        let scan = inspect(&mut regular(&self.path(key)?)?, true)?;
        if scan.header.key != *key || scan.header.revision != revision {
            return Err(ipc::invalid());
        }
        Ok(scan.payload)
    }
    fn lock(&self) -> io::Result<File> {
        let lock_path = self.0.join(".writer");
        if lock_path.try_exists()? && !lock_path.symlink_metadata()?.file_type().is_file() {
            return Err(ipc::invalid());
        }
        let guard = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        guard.try_lock()?;
        Ok(guard)
    }
    pub(super) fn append(
        &self,
        key: &Name,
        expected: u64,
        revision: u64,
        bytes: &[u8],
    ) -> io::Result<()> {
        if bytes.is_empty() || bytes.len() > DATABASE_LIMIT || revision <= expected {
            return Err(ipc::invalid());
        }
        self.ensure()?;
        let path = self.path(key)?;
        let _lock = self.lock()?;
        if !path.symlink_metadata()?.file_type().is_file() {
            return Err(ipc::invalid());
        }
        let mut file = File::options().read(true).write(true).open(path)?;
        let scan = inspect(&mut file, false)?;
        if scan.header.key != *key
            || scan.header.revision != expected
            || scan.patches >= MAX_PATCHES
            || bytes.len() > DATABASE_LIMIT - scan.header.len
        {
            return Err(ipc::invalid());
        }
        let mut header = Vec::with_capacity(JOURNAL);
        header.extend_from_slice(b"FJR1");
        header.extend_from_slice(&expected.to_le_bytes());
        header.extend_from_slice(&revision.to_le_bytes());
        header.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        header.extend_from_slice(&Sha2::Sha256.hash(bytes));
        let seal = Sha2::Sha256.hash(&header);
        if file.metadata()?.len() != scan.end {
            file.set_len(scan.end)?;
        }
        file.seek(SeekFrom::Start(scan.end))?;
        let result = (|| {
            file.write_all(&header)?;
            file.write_all(bytes)?;
            file.write_all(b"FEND")?;
            file.write_all(&seal)?;
            file.sync_all()
        })();
        if result.is_err() {
            let _ = file.set_len(scan.end);
            let _ = file.sync_all();
        }
        result
    }
    pub(super) fn update(
        &self,
        key: &Name,
        expected: u64,
        version: u64,
        revision: u64,
        bytes: &[u8],
    ) -> io::Result<()> {
        self.ensure()?;
        let path = self.path(key)?;
        // Also serialize writers in distinct browser instances. A stale
        // process fails its transaction rather than replacing newer data.
        let _lock = self.lock()?;
        if expected == 0 {
            if path.try_exists()? {
                return Err(ipc::invalid());
            }
        } else {
            let prior = inspect(&mut regular(&path)?, false)?.header;
            if prior.key != *key || prior.revision != expected {
                return Err(ipc::invalid());
            }
        }
        if version == 0 {
            return if expected == 0 {
                Ok(())
            } else {
                fs::remove_file(path)
            };
        }
        let header = Header {
            key: key.clone(),
            version,
            revision,
            len: bytes.len(),
            checksum: Sha2::Sha256.hash(bytes),
        }
        .encode()?;
        if header.len() > HEADER_LIMIT || bytes.len() > DATABASE_LIMIT {
            return Err(ipc::invalid());
        }
        let tmp = self
            .0
            .join(format!(".{}.{}.tmp", std::process::id(), revision));
        let mut file = File::create_new(&tmp)?;
        let result = (|| {
            file.write_all(MAGIC)?;
            file.write_all(&(header.len() as u32).to_le_bytes())?;
            file.write_all(&header)?;
            file.write_all(bytes)?;
            file.sync_all()
        })();
        drop(file);
        let result = result.and_then(|()| fs::rename(&tmp, &path));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    // SystemTime resolution on Windows is coarse enough for parallel tests to
    // observe the same nanosecond; the counter keeps every directory distinct.
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    fn temp_dir() -> Directory {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        Directory::new(
            std::env::temp_dir().join(format!(
                "ferrum-journal-{}-{now}-{seq}",
                std::process::id()
            )),
        )
    }
    fn finish(dir: Directory) {
        fs::remove_file(dir.0.join(".writer")).unwrap();
        fs::remove_dir(dir.0).unwrap();
    }
    #[test]
    fn missing_tail_never_publishes_a_torn_transaction() {
        let dir = temp_dir();
        let k = ("https://db.example".to_owned(), "db".to_owned(), 0);
        dir.update(&k, 0, 1, 3, b"base").unwrap();
        dir.append(&k, 3, 4, b"first").unwrap();
        let path = dir.path(&k).unwrap();
        let base = fs::read(&path).unwrap();
        dir.append(&k, 4, 5, b"second").unwrap();
        let mut full = fs::read(&path).unwrap();
        assert_eq!(dir.load(&k, 5).unwrap(), b"basefirstsecond");
        // Inspect each possible cutoff in the final record including the
        // header, payload and commit seal.
        for i in base.len()..full.len() {
            fs::write(&path, &full[..i]).unwrap();
            assert_eq!(dir.load(&k, 4).unwrap(), b"basefirst", "cutoff {i}");
            assert!(dir.load(&k, 5).is_err());
        }
        dir.append(&k, 4, 6, b"replacement").unwrap();
        assert_eq!(dir.load(&k, 6).unwrap(), b"basefirstreplacement");
        assert!(dir.append(&k, 4, 7, b"stale").is_err());
        assert!(dir.update(&k, 4, 0, 7, b"").is_err());
        full[base.len() + JOURNAL] ^= 0x80;
        fs::write(&path, &full).unwrap();
        assert!(dir.load(&k, 5).is_err());
        full[base.len() + JOURNAL] ^= 0x80;
        *full.last_mut().unwrap() ^= 1;
        fs::write(&path, &full).unwrap();
        assert!(dir.load(&k, 5).is_err());
        fs::remove_file(path).unwrap();
        finish(dir)
    }
    #[test]
    fn separate_writers_cannot_publish_the_same_base_revision_twice() {
        use std::sync::Barrier;
        let dir = temp_dir();
        let k = ("https://origin.test".to_string(), "orders".to_string(), 0);
        dir.update(&k, 0, 1, 5, b"head").unwrap();
        let gate = Barrier::new(2);
        let win = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                gate.wait();
                dir.append(&k, 5, 6, b"a").is_ok()
            });
            let b = scope.spawn(|| {
                gate.wait();
                dir.append(&k, 5, 7, b"b").is_ok()
            });
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(win.0, win.1);
        let revision = if win.0 { 6 } else { 7 };
        assert_eq!(
            dir.load(&k, revision).unwrap(),
            if win.0 { b"heada" } else { b"headb" }
        );
        dir.update(&k, revision, 0, 10, &[]).unwrap();
        finish(dir);
    }
    #[test]
    fn previous_default_storage_files_are_readable_and_upgradable() {
        let dir = temp_dir();
        dir.ensure().unwrap();
        let pair = ("https://example.test".to_string(), "shopping".to_string());
        let key = (pair.0.clone(), pair.1.clone(), 0);
        let bytes = b"old";
        let legacy = (pair, 1u64, 12u64, bytes.len(), Sha2::Sha256.hash(bytes))
            .encode()
            .unwrap();
        let mut data = b"FID1".to_vec();
        data.extend_from_slice(&(legacy.len() as u32).to_le_bytes());
        data.extend(legacy);
        data.extend(bytes);
        fs::write(dir.path(&key).unwrap(), data).unwrap();
        assert_eq!(dir.load(&key, 12).unwrap(), bytes);
        dir.append(&key, 12, 13, b"3").unwrap();
        assert_eq!(dir.load(&key, 13).unwrap(), b"old3");
        dir.update(&key, 13, 2, 14, b"new").unwrap();
        assert_eq!(dir.load(&key, 14).unwrap(), b"new");
        dir.update(&key, 14, 0, 15, &[]).unwrap();
        finish(dir);
    }
}
