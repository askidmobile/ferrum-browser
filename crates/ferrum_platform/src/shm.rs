//! Zero-copy Windows shared-memory ring regions (`CreateFileMappingW` + `DuplicateHandle`)
//! for transferring rendered BGRA frames and decoded NV12 video planes from zero-capability
//! AppContainer renderer processes to the browser broker without pushing megabytes through
//! kernel pipes.
//!
//! Security model:
//! - Sections are strictly anonymous (`lpName = NULL`) and non-executable (`PAGE_READWRITE`),
//!   preserving `MITIGATION_DYNAMIC_CODE_DISABLE` and zero AppContainer capabilities.
//! - The broker maps its view `FILE_MAP_READ` only and duplicates a non-inheritable
//!   `FILE_MAP_READ | FILE_MAP_WRITE` handle into the specific renderer process.
//! - All geometry, slot indices, strides, and dirty ranges travel over the private pipe
//!   and are bounds-checked by the broker before reading raw pixel bytes from shared memory.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{Ordering, fence};

const INVALID_HANDLE_VALUE: RawHandle = (-1isize) as RawHandle;
const PAGE_READWRITE: u32 = 0x04;
const FILE_MAP_WRITE: u32 = 0x0002;
const FILE_MAP_READ: u32 = 0x0004;
const FILE_MAP_RW: u32 = FILE_MAP_READ | FILE_MAP_WRITE;

/// Hard upper bound per shared-memory mapping (256 MiB across all slots).
pub const MAX_SHM_TOTAL_BYTES: usize = 256 * 1024 * 1024;
/// Maximum number of ring slots per shared-memory region.
pub const MAX_SHM_SLOTS: usize = 8;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(
        hFile: RawHandle,
        lpFileMappingAttributes: *const c_void,
        flProtect: u32,
        dwMaximumSizeHigh: u32,
        dwMaximumSizeLow: u32,
        lpName: *const u16,
    ) -> RawHandle;
    fn MapViewOfFile(
        hFileMappingObject: RawHandle,
        dwDesiredAccess: u32,
        dwFileOffsetHigh: u32,
        dwFileOffsetLow: u32,
        dwNumberOfBytesToMap: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(lpBaseAddress: *const c_void) -> i32;
    fn DuplicateHandle(
        hSourceProcessHandle: RawHandle,
        hSourceHandle: RawHandle,
        hTargetProcessHandle: RawHandle,
        lpTargetHandle: *mut RawHandle,
        dwDesiredAccess: u32,
        bInheritHandle: i32,
        dwOptions: u32,
    ) -> i32;
    fn GetCurrentProcess() -> RawHandle;
}

#[inline]
pub fn align_up(value: usize, align: usize) -> Option<usize> {
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

fn validate_layout(slot_bytes: usize, slot_count: usize) -> io::Result<usize> {
    if slot_bytes == 0 || slot_count == 0 || slot_count > MAX_SHM_SLOTS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid shared-memory slot geometry",
        ));
    }
    let total = slot_bytes
        .checked_mul(slot_count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "SHM size overflow"))?;
    if total > MAX_SHM_TOTAL_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SHM mapping exceeds 256 MiB cap",
        ));
    }
    Ok(total)
}

/// Broker-owned anonymous shared memory mapped read-only (`FILE_MAP_READ`).
pub struct ShmBrokerRegion {
    section: OwnedHandle,
    base: NonNull<u8>,
    slot_bytes: usize,
    slot_count: usize,
    total_bytes: usize,
}

// SAFETY: The mapped address range belongs exclusively to this `ShmBrokerRegion`
// for its entire lifetime and is only unmapped in `Drop`. Accessors expose strictly
// bounds-checked read-only views/copies.
unsafe impl Send for ShmBrokerRegion {}
unsafe impl Sync for ShmBrokerRegion {}

impl ShmBrokerRegion {
    /// Allocates an unnamed, pagefile-backed `PAGE_READWRITE` section sized for
    /// `slot_count` slots of `slot_bytes` (aligned up to 64 bytes) and maps it
    /// read-only into the broker.
    pub fn new(slot_bytes: usize, slot_count: usize) -> io::Result<Self> {
        let aligned_slot = align_up(slot_bytes.max(64), 64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "SHM slot overflow"))?;
        let total_bytes = validate_layout(aligned_slot, slot_count)?;
        let size_u64 = total_bytes as u64;
        let hi = (size_u64 >> 32) as u32;
        let lo = size_u64 as u32;

        // SAFETY: unnamed pagefile section with non-executable PAGE_READWRITE protection.
        let raw_section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                hi,
                lo,
                null(),
            )
        };
        if raw_section.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateFileMappingW` returned a fresh owned kernel handle.
        let section = unsafe { OwnedHandle::from_raw_handle(raw_section) };

        // SAFETY: `section` is valid and `total_bytes` fits inside the section size.
        let mapped = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_READ, 0, 0, total_bytes) };
        let Some(base) = NonNull::new(mapped.cast::<u8>()) else {
            return Err(io::Error::last_os_error());
        };

        Ok(Self {
            section,
            base,
            slot_bytes: aligned_slot,
            slot_count,
            total_bytes,
        })
    }

    #[inline]
    pub fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// Duplicates a non-inheritable `FILE_MAP_READ | FILE_MAP_WRITE` handle for
    /// this section into `target_process` (e.g., an AppContainer renderer process).
    ///
    /// SAFETY: `target_process` must be a valid process handle with `PROCESS_DUP_HANDLE`.
    pub unsafe fn duplicate_for_process(&self, target_process: RawHandle) -> io::Result<u64> {
        if target_process.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Null target process handle",
            ));
        }
        let mut dup: RawHandle = null_mut();
        // SAFETY: source handle is owned by us, target process handle is valid per caller,
        // and we explicitly restrict access to `FILE_MAP_READ | FILE_MAP_WRITE` (non-exec, non-inherit).
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.section.as_raw_handle(),
                target_process,
                &mut dup,
                FILE_MAP_RW,
                0,
                0,
            )
        };
        if ok == 0 || dup.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(dup as usize as u64)
    }

    /// Returns a read-only byte slice of `[offset .. offset + len]` within `slot`.
    #[inline]
    pub fn slot_slice(&self, slot: usize, offset: usize, len: usize) -> Option<&[u8]> {
        if slot >= self.slot_count {
            return None;
        }
        let end = offset.checked_add(len)?;
        if end > self.slot_bytes {
            return None;
        }
        let byte_off = slot.checked_mul(self.slot_bytes)?.checked_add(offset)?;
        if byte_off + len > self.total_bytes {
            return None;
        }
        fence(Ordering::Acquire);
        // SAFETY: `byte_off + len <= self.total_bytes` within our mapped view.
        Some(unsafe { std::slice::from_raw_parts(self.base.as_ptr().add(byte_off), len) })
    }

    /// Returns a read-only `&[u32]` pixel slice of `count` pixels from the start of `slot`.
    #[inline]
    pub fn slot_pixels_u32(&self, slot: usize, count: usize) -> Option<&[u32]> {
        if slot >= self.slot_count {
            return None;
        }
        let byte_len = count.checked_mul(4)?;
        if byte_len > self.slot_bytes {
            return None;
        }
        let byte_off = slot.checked_mul(self.slot_bytes)?;
        if byte_off + byte_len > self.total_bytes {
            return None;
        }
        fence(Ordering::Acquire);
        let ptr = unsafe { self.base.as_ptr().add(byte_off) };
        if !(ptr as usize).is_multiple_of(align_of::<u32>()) {
            return None;
        }
        // SAFETY: `ptr` is 64-byte aligned (slots are 64-byte aligned from page-aligned base),
        // `byte_off + count * 4 <= self.total_bytes`, and every 32-bit pattern is a valid `u32`.
        Some(unsafe { std::slice::from_raw_parts(ptr.cast::<u32>(), count) })
    }
}

impl Drop for ShmBrokerRegion {
    fn drop(&mut self) {
        // SAFETY: `self.base` was returned by `MapViewOfFile` once.
        unsafe {
            let _ = UnmapViewOfFile(self.base.as_ptr().cast());
        }
    }
}

/// Renderer-owned writable mapping opened from a broker-duplicated section handle.
pub struct ShmWorkerRegion {
    _section: OwnedHandle,
    base: NonNull<u8>,
    slot_bytes: usize,
    slot_count: usize,
    total_bytes: usize,
}

// SAFETY: Exclusively owned writable view; unmapped in `Drop`.
unsafe impl Send for ShmWorkerRegion {}

impl ShmWorkerRegion {
    /// Takes ownership of a section handle duplicated into this process by the broker
    /// and maps it read-write (`FILE_MAP_READ | FILE_MAP_WRITE`). Always closes the
    /// handle on error so no kernel handle is leaked.
    ///
    /// SAFETY: `raw_handle` must be a valid section handle duplicated into this process
    /// that is not owned by any other wrapper.
    pub unsafe fn from_duplicated_handle(
        raw_handle: u64,
        slot_bytes: usize,
        slot_count: usize,
    ) -> io::Result<Self> {
        let raw = raw_handle as usize as RawHandle;
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid duplicated SHM handle",
            ));
        }
        // Wrap immediately so every error path closes the kernel handle.
        let section = unsafe { OwnedHandle::from_raw_handle(raw) };
        let total_bytes = validate_layout(slot_bytes, slot_count)?;

        // SAFETY: `section` is valid; non-executable `FILE_MAP_READ | FILE_MAP_WRITE`.
        let mapped = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_RW, 0, 0, total_bytes) };
        let Some(base) = NonNull::new(mapped.cast::<u8>()) else {
            return Err(io::Error::last_os_error());
        };

        Ok(Self {
            _section: section,
            base,
            slot_bytes,
            slot_count,
            total_bytes,
        })
    }

    #[inline]
    pub fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// Copies rows `[y0, y1)` of a `width * height` BGRA32 framebuffer into `slot`
    /// at the matching row offset, followed by a release fence.
    pub fn write_bgra_rows(
        &mut self,
        slot: usize,
        pixels: &[u32],
        width: u32,
        height: u32,
        y0: u32,
        y1: u32,
    ) -> bool {
        if slot >= self.slot_count {
            return false;
        }
        let w = width as usize;
        let h = height as usize;
        let Some(total_px) = w.checked_mul(h) else {
            return false;
        };
        let Some(frame_bytes) = total_px.checked_mul(4) else {
            return false;
        };
        if frame_bytes > self.slot_bytes || pixels.len() < total_px {
            return false;
        }
        let y0 = (y0 as usize).min(h);
        let y1 = (y1 as usize).min(h);
        if y1 <= y0 {
            fence(Ordering::Release);
            return true;
        }
        let start_px = y0 * w;
        let copy_bytes = (y1 - y0) * w * 4;
        let dst_off = slot * self.slot_bytes + start_px * 4;
        if dst_off + copy_bytes > self.total_bytes {
            return false;
        }
        // SAFETY: source and destination ranges are disjoint, bounds-checked, and valid.
        unsafe {
            std::ptr::copy_nonoverlapping(
                pixels.as_ptr().add(start_px).cast::<u8>(),
                self.base.as_ptr().add(dst_off),
                copy_bytes,
            );
        }
        fence(Ordering::Release);
        true
    }

    /// Writes contiguous Y and UV planes into `slot`, aligning the UV plane offset
    /// to 64 bytes. Returns `Some((y_len, uv_offset, uv_len))` on success.
    pub fn write_nv12(
        &mut self,
        slot: usize,
        y_plane: &[u8],
        uv_plane: &[u8],
    ) -> Option<(usize, usize, usize)> {
        if slot >= self.slot_count || y_plane.is_empty() || uv_plane.is_empty() {
            return None;
        }
        let uv_offset = align_up(y_plane.len(), 64)?;
        let needed = uv_offset.checked_add(uv_plane.len())?;
        if needed > self.slot_bytes {
            return None;
        }
        let slot_off = slot.checked_mul(self.slot_bytes)?;
        if slot_off + needed > self.total_bytes {
            return None;
        }
        // SAFETY: disjoint bounds-checked writes inside this worker's mapped slot.
        unsafe {
            let dst = self.base.as_ptr().add(slot_off);
            std::ptr::copy_nonoverlapping(y_plane.as_ptr(), dst, y_plane.len());
            std::ptr::copy_nonoverlapping(uv_plane.as_ptr(), dst.add(uv_offset), uv_plane.len());
        }
        fence(Ordering::Release);
        Some((y_plane.len(), uv_offset, uv_plane.len()))
    }
}

impl Drop for ShmWorkerRegion {
    fn drop(&mut self) {
        // SAFETY: `self.base` was returned by `MapViewOfFile` once.
        unsafe {
            let _ = UnmapViewOfFile(self.base.as_ptr().cast());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_and_worker_roundtrip_bgra_and_nv12_zero_copy() {
        let broker = ShmBrokerRegion::new(64 * 1024, 3).expect("ShmBrokerRegion::new");
        let dup = unsafe { broker.duplicate_for_process(GetCurrentProcess()) }
            .expect("duplicate_for_process");
        let mut worker = unsafe {
            ShmWorkerRegion::from_duplicated_handle(dup, broker.slot_bytes(), broker.slot_count())
        }
        .expect("ShmWorkerRegion::from_duplicated_handle");

        let pixels = vec![0xFF12_3456u32; 64 * 32];
        assert!(worker.write_bgra_rows(1, &pixels, 64, 32, 0, 32));
        let read_back = broker.slot_pixels_u32(1, 64 * 32).expect("slot_pixels_u32");
        assert_eq!(read_back, pixels.as_slice());

        // Partial row update inside the same slot preserves untouched rows.
        let mut updated = pixels.clone();
        for px in &mut updated[64 * 8..64 * 12] {
            *px = 0xFFAA_BBCC;
        }
        assert!(worker.write_bgra_rows(1, &updated, 64, 32, 8, 12));
        let read_back2 = broker.slot_pixels_u32(1, 64 * 32).unwrap();
        assert_eq!(read_back2[64 * 7], 0xFF12_3456);
        assert_eq!(read_back2[64 * 8], 0xFFAA_BBCC);
        assert_eq!(read_back2[64 * 12], 0xFF12_3456);

        // NV12 Y + UV plane write/read.
        let y_data = vec![0x80u8; 64 * 32];
        let uv_data = vec![0x42u8; 64 * 16];
        let (y_len, uv_off, uv_len) = worker
            .write_nv12(2, &y_data, &uv_data)
            .expect("write_nv12");
        assert_eq!(y_len, y_data.len());
        assert_eq!(uv_len, uv_data.len());
        assert_eq!(broker.slot_slice(2, 0, y_len).unwrap(), y_data.as_slice());
        assert_eq!(
            broker.slot_slice(2, uv_off, uv_len).unwrap(),
            uv_data.as_slice()
        );
    }
}
