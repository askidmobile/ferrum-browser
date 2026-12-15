//! Local resources are restricted to ordinary public files below the
//! launch directory. The local browser profile is never a web resource.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path};

pub fn reserved_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "AUX" | "CON" | "PRN" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Not a public local file")
}
fn public(name: &str) -> bool {
    !(name.is_empty()
        || name.starts_with('.') && name != ".well-known"
        || name.ends_with([' ', '.'])
        || name.contains([':', '\\', '/', '<', '>', '|', '?', '*', '"'])
        || name.chars().any(char::is_control)
        || name.eq_ignore_ascii_case("browser_data")
        || reserved_device_name(name))
}
fn validate(relative: &Path) -> io::Result<()> {
    for part in relative.components() {
        match part {
            Component::Normal(p) if p.to_str().is_some_and(public) => {}
            _ => return Err(denied()),
        }
    }
    Ok(())
}

pub fn read_public(root: &Path, relative: &Path, limit: usize) -> io::Result<Vec<u8>> {
    validate(relative)?;
    let root = fs::canonicalize(root)?;
    let mut path = root.clone();
    for name in relative.components() {
        path.push(name.as_os_str());
        let info = fs::symlink_metadata(&path)?;
        if info.is_symlink() {
            return Err(denied());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if info.file_attributes() & 0x400 != 0 {
                return Err(denied());
            }
        }
    }
    let path = fs::canonicalize(path)?;
    validate(path.strip_prefix(&root).map_err(|_| denied())?)?;
    let info = fs::metadata(&path)?;
    if !info.is_file() {
        return Err(denied());
    }
    let file = File::open(&path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(denied());
    }
    #[cfg(windows)]
    {
        let actual = windows_file(&file)?;
        validate(actual.strip_prefix(&root).map_err(|_| denied())?)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.dev() != info.dev() || meta.ino() != info.ino() {
            return Err(denied());
        }
    }
    if meta.len() > limit as u64 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

#[cfg(windows)]
fn windows_file(file: &File) -> io::Result<std::path::PathBuf> {
    use std::ffi::{OsString, c_void};
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    #[derive(Default)]
    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        times: [u32; 6],
        serial: u32,
        size: [u32; 2],
        links: u32,
        index: [u32; 2],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut FileInformation) -> i32;
        fn GetFinalPathNameByHandleW(
            handle: *mut c_void,
            buf: *mut u16,
            count: u32,
            flags: u32,
        ) -> u32;
    }
    let mut info = FileInformation::default();
    let mut buf = vec![0u16; 32768];
    let handle = file.as_raw_handle();
    // SAFETY: both APIs borrow a live file handle. The C record has the
    // BY_HANDLE_FILE_INFORMATION layout. Buffer length is in UTF-16 units.
    let len = unsafe {
        if GetFileInformationByHandle(handle, &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.links != 1 {
            return Err(denied());
        }
        GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    if len == 0 || len >= buf.len() {
        return Err(denied());
    }
    Ok(OsString::from_wide(&buf[..len]).into())
}

/// Apply the Internet zone before writing any bytes of an attachment.
/// No source query parameters or referrer are stored in the zone stream.
pub fn mark_download(_target: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::io::Write;
        let mut stream = _target.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let mut zone = File::create_new(stream)?;
        zone.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
        zone.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_devices_streams_and_aliases_are_not_page_resources() {
        for name in [
            "example...",
            "CON.txt",
            "aux.000",
            "LPT5",
            "Lpt².dat",
            "COM9",
            "PRN .doc",
            "browser_data",
            "BROWSER_DATA.",
            ".git",
            ".env",
            "local.html:stream",
            "a.txt::$DATA",
        ] {
            assert!(!public(name), "{name}");
        }
        for name in [
            "local.html",
            "a b.js",
            "привет.txt",
            "product.aux.txt",
            "compact",
            "base.min.css",
        ] {
            assert!(public(name), "{name}");
        }
        let mut random = [0; 16];
        crate::secure_random(&mut random).unwrap();
        let root =
            std::env::temp_dir().join(format!("ferrum-files-{:032x}", u128::from_le_bytes(random)));
        fs::create_dir(&root).unwrap();
        let private = root.join("browser_data");
        fs::create_dir(&private).unwrap();
        let secret = private.join("sample.txt");
        fs::write(&secret, b"test private").unwrap();
        let alias = root.join("alias.txt");
        let hard_link = fs::hard_link(&secret, &alias).is_ok();
        let file = root.join("document.html");
        fs::write(&file, b"test local").unwrap();
        let read = |path: &str, limit| read_public(&root, Path::new(path), limit);
        assert_eq!(read("document.html", 10).unwrap(), b"test local");
        assert!(read("document.html", 9).is_err());
        for path in [
            "../document.html",
            "browser_data/sample.txt",
            "browser_data",
            "document.html:zone.identifier",
            "alias.txt",
        ] {
            assert!(read(path, 128).is_err(), "{path}");
        }
        #[cfg(windows)]
        {
            mark_download(&file).unwrap();
            assert_eq!(
                fs::read_to_string(root.join("document.html:Zone.Identifier")).unwrap(),
                "[ZoneTransfer]\r\nZoneId=3\r\n"
            );
            assert!(read("document.html:Zone.Identifier", 128).is_err());
        }
        #[cfg(unix)]
        {
            let link = root.join("link.txt");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(read("link.txt", 128).is_err());
            fs::remove_file(link).unwrap();
        }
        if hard_link {
            fs::remove_file(alias).unwrap();
        }
        fs::remove_file(file).unwrap();
        fs::remove_file(secret).unwrap();
        fs::remove_dir(private).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
