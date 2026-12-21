//! System resource queries (CPU load, physical RAM and volume free space).
//!
//! Used by subsystems such as the adaptive HTTP cache to size memory and disk
//! budgets safely for the host machine without external dependencies.

use std::path::{Path, PathBuf};

mod pressure;
pub use pressure::cpu_saturated;

/// Host physical RAM totals reported by the operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemMemoryInfo {
    /// Total installed physical RAM in bytes.
    pub total_bytes: u64,
    /// Currently available physical RAM in bytes.
    pub available_bytes: u64,
}

/// Disk volume capacity and caller-available free space for a directory path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpaceInfo {
    /// Total volume capacity visible to the current user in bytes.
    pub total_bytes: u64,
    /// Free bytes currently available to the calling user (respecting quotas).
    pub available_bytes: u64,
}

/// Queries total and available physical RAM from the OS.
pub fn system_memory_info() -> Option<SystemMemoryInfo> {
    #[cfg(windows)]
    {
        windows_memory_info()
    }
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_proc_meminfo(&raw)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// Queries total and available free space on the filesystem containing `path`.
/// If `path` does not yet exist, walks up to the nearest existing ancestor directory.
pub fn disk_space_info(path: &Path) -> Option<DiskSpaceInfo> {
    let probe = nearest_existing_dir(path)?;
    #[cfg(windows)]
    {
        windows_disk_space(&probe)
    }
    #[cfg(not(windows))]
    {
        let _ = probe;
        None
    }
}

fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    for ancestor in abs.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(ancestor)
            && meta.is_dir()
        {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_meminfo(raw: &str) -> Option<SystemMemoryInfo> {
    let mut total_kib = None;
    let mut avail_kib = None;
    let mut free_kib = None;
    for line in raw.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let value = rest
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok());
        match key.trim() {
            "MemTotal" => total_kib = value,
            "MemAvailable" => avail_kib = value,
            "MemFree" => free_kib = value,
            _ => {}
        }
    }
    let total_bytes = total_kib?.checked_mul(1024)?;
    let available_bytes = avail_kib
        .or(free_kib)?
        .checked_mul(1024)?
        .min(total_bytes);
    if total_bytes == 0 {
        return None;
    }
    Some(SystemMemoryInfo {
        total_bytes,
        available_bytes,
    })
}

#[cfg(windows)]
fn windows_memory_info() -> Option<SystemMemoryInfo> {
    use std::mem::size_of;

    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        dw_length: size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };

    // SAFETY: `status` matches the Win32 `MEMORYSTATUSEX` ABI layout and
    // `dw_length` is initialized to its exact byte size.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok == 0 || status.ull_total_phys == 0 {
        return None;
    }
    Some(SystemMemoryInfo {
        total_bytes: status.ull_total_phys,
        available_bytes: status.ull_avail_phys.min(status.ull_total_phys),
    })
}

#[cfg(windows)]
fn windows_disk_space(dir: &Path) -> Option<DiskSpaceInfo> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return None;
    }
    wide.push(0);

    let mut free_available = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string and all output
    // pointers are valid aligned `u64` locals.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 || total_bytes == 0 {
        return None;
    }
    Some(DiskSpaceInfo {
        total_bytes,
        available_bytes: free_available.min(total_bytes),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_meminfo_parser_reads_total_and_available() {
        let sample = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    8192000 kB
Buffers:          512000 kB
";
        let info = parse_proc_meminfo(sample).unwrap();
        assert_eq!(info.total_bytes, 16_384_000 * 1024);
        assert_eq!(info.available_bytes, 8_192_000 * 1024);

        let fallback = "MemTotal: 4096000 kB\nMemFree: 1024000 kB\n";
        let info2 = parse_proc_meminfo(fallback).unwrap();
        assert_eq!(info2.total_bytes, 4_096_000 * 1024);
        assert_eq!(info2.available_bytes, 1_024_000 * 1024);

        assert!(parse_proc_meminfo("MemTotal: 0 kB\nMemAvailable: 0 kB\n").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_queries_live_ram_and_disk_space_including_nonexistent_child() {
        let mem = system_memory_info().expect("GlobalMemoryStatusEx should succeed");
        assert!(mem.total_bytes >= 64 * 1024 * 1024);
        assert!(mem.available_bytes <= mem.total_bytes);

        let probe = std::env::temp_dir().join("ferrum-nonexistent-subdir-probe/nested");
        let disk = disk_space_info(&probe).expect("GetDiskFreeSpaceExW should walk ancestors");
        assert!(disk.total_bytes > 0);
        assert!(disk.available_bytes <= disk.total_bytes);
    }
}
