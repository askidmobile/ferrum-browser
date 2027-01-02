//! Platform-isolated W^X executable code buffer for the baseline JIT tier.
//!
//! Security guarantees:
//! - Strictly W^X: pages are allocated `PAGE_READWRITE`, populated, sealed to
//!   `PAGE_EXECUTE_READ`, and flushed via `FlushInstructionCache`. `RWX`
//!   (`PAGE_EXECUTE_READWRITE`) is never requested.
//! - Sandboxed processes with Arbitrary Code Guard (ACG /
//!   `PROHIBIT_DYNAMIC_CODE`) deny `VirtualProtect(..., PAGE_EXECUTE_READ)`
//!   with `ERROR_DYNAMIC_CODE_BLOCKED` (1655). This module never weakens the
//!   sandbox; instead it frees the RW buffer and returns
//!   [`JitMemError::DynamicCodeBlocked`] so the caller falls back cleanly to
//!   the portable interpreter or static native VM.
//! - Total size per allocation is capped at [`MAX_JIT_REGION_BYTES`].

use std::fmt;

/// Maximum executable region size for a single compiled function (16 MiB).
pub const MAX_JIT_REGION_BYTES: usize = 16 * 1024 * 1024;

const PAGE_SIZE: usize = 4096;

/// Error returned when sealing machine code into executable memory fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitMemError {
    /// Emitted machine code slice was empty.
    InvalidSize,
    /// Requested region exceeds [`MAX_JIT_REGION_BYTES`] or overflows `usize`.
    TooLarge { len: usize, cap: usize },
    /// `VirtualAlloc` failed with the reported Win32 error code.
    AllocFailed(u32),
    /// Dynamic executable memory is prohibited by process mitigation policy (ACG).
    DynamicCodeBlocked(u32),
    /// `VirtualProtect` failed with the reported Win32 error code.
    ProtectFailed(u32),
    /// Target OS/architecture does not provide a W^X executable buffer backend.
    Unsupported,
}

impl fmt::Display for JitMemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize => write!(f, "JIT code buffer must be non-empty"),
            Self::TooLarge { len, cap } => {
                write!(f, "JIT code buffer ({len} bytes) exceeds cap ({cap} bytes)")
            }
            Self::AllocFailed(err) => write!(f, "VirtualAlloc failed (error {err})"),
            Self::DynamicCodeBlocked(err) => {
                write!(f, "dynamic executable code blocked by ACG (error {err})")
            }
            Self::ProtectFailed(err) => write!(f, "VirtualProtect failed (error {err})"),
            Self::Unsupported => write!(f, "W^X JIT memory is unsupported on this target"),
        }
    }
}

impl std::error::Error for JitMemError {}

/// Returns `true` when this target supports attempting W^X RX code buffers.
///
/// Even when this returns `true`, a sandboxed process with ACG enabled may
/// still return [`JitMemError::DynamicCodeBlocked`] from [`JitCode::from_bytes`].
#[inline]
pub const fn target_supports_wx() -> bool {
    cfg!(all(target_os = "windows", target_arch = "x86_64"))
}

/// Immutable, sealed W^X executable memory region holding compiled machine code.
pub struct JitCode {
    ptr: *mut u8,
    len: usize,
    page_bytes: usize,
}

// SAFETY: After `JitCode::from_bytes` finishes sealing the mapping to RX, the
// backing pages are strictly immutable and released only on `Drop`.
unsafe impl Send for JitCode {}
// SAFETY: Concurrent reads/calls into immutable RX pages are data-race free.
unsafe impl Sync for JitCode {}

impl fmt::Debug for JitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JitCode")
            .field("len", &self.len)
            .field("page_bytes", &self.page_bytes)
            .finish()
    }
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod win64 {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const MEM_COMMIT: u32 = 0x0000_1000;
    const MEM_RESERVE: u32 = 0x0000_2000;
    const MEM_RELEASE: u32 = 0x0000_8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const ERROR_DYNAMIC_CODE_BLOCKED: u32 = 1655;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            lpAddress: *mut c_void,
            dwSize: usize,
            flAllocationType: u32,
            flProtect: u32,
        ) -> *mut c_void;
        fn VirtualProtect(
            lpAddress: *mut c_void,
            dwSize: usize,
            flNewProtect: u32,
            lpflOldProtect: *mut u32,
        ) -> i32;
        fn VirtualFree(lpAddress: *mut c_void, dwSize: usize, dwFreeType: u32) -> i32;
        fn FlushInstructionCache(
            hProcess: *mut c_void,
            lpBaseAddress: *const c_void,
            dwSize: usize,
        ) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetLastError() -> u32;
    }

    pub(super) fn seal_bytes(bytes: &[u8], page_bytes: usize) -> Result<JitCode, JitMemError> {
        let len = bytes.len();

        // SAFETY: `page_bytes` is non-zero, page-aligned, and bounded by
        // `MAX_JIT_REGION_BYTES`. We strictly allocate RW (never RWX).
        let raw = unsafe { VirtualAlloc(null_mut(), page_bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if raw.is_null() {
            // SAFETY: `GetLastError` reads the calling thread's error slot.
            return Err(JitMemError::AllocFailed(unsafe { GetLastError() }));
        }

        // SAFETY: `raw` is a fresh writable allocation of `page_bytes >= len`.
        // Copy code bytes, leave trailing padding zeroed (already zero from VirtualAlloc).
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), raw.cast::<u8>(), len);
        }

        let mut old_protect: u32 = 0;
        // SAFETY: `raw` was returned by `VirtualAlloc` with size `page_bytes`.
        // Transition RW -> RX (strict W^X).
        let ok = unsafe { VirtualProtect(raw, page_bytes, PAGE_EXECUTE_READ, &mut old_protect) };
        if ok == 0 {
            // SAFETY: Query error before releasing memory; `VirtualFree` with
            // `dwSize == 0` and `MEM_RELEASE` frees the entire allocation.
            let err = unsafe { GetLastError() };
            unsafe {
                let _ = VirtualFree(raw, 0, MEM_RELEASE);
            }
            return Err(if err == ERROR_DYNAMIC_CODE_BLOCKED {
                JitMemError::DynamicCodeBlocked(err)
            } else {
                JitMemError::ProtectFailed(err)
            });
        }

        // SAFETY: Flushing the instruction cache on our newly sealed RX pages
        // ensures coherence before any call enters the region.
        unsafe {
            let _ = FlushInstructionCache(GetCurrentProcess(), raw, len);
        }

        Ok(JitCode {
            ptr: raw.cast::<u8>(),
            len,
            page_bytes,
        })
    }

    pub(super) unsafe fn free_bytes(ptr: *mut u8) {
        if !ptr.is_null() {
            // SAFETY: Caller guarantees `ptr` came from `VirtualAlloc` in `seal_bytes`.
            unsafe {
                let _ = VirtualFree(ptr.cast::<c_void>(), 0, MEM_RELEASE);
            }
        }
    }
}

impl JitCode {
    /// Copies `bytes` into a fresh RW page allocation, transitions it strictly
    /// to RX (`PAGE_EXECUTE_READ`), flushes the instruction cache, and returns
    /// an immutable handle that frees the pages on drop.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, JitMemError> {
        let len = bytes.len();
        if len == 0 {
            return Err(JitMemError::InvalidSize);
        }
        let page_bytes = len
            .checked_add(PAGE_SIZE - 1)
            .map(|n| n & !(PAGE_SIZE - 1))
            .ok_or(JitMemError::TooLarge {
                len,
                cap: MAX_JIT_REGION_BYTES,
            })?;
        if page_bytes > MAX_JIT_REGION_BYTES {
            return Err(JitMemError::TooLarge {
                len: page_bytes,
                cap: MAX_JIT_REGION_BYTES,
            });
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            win64::seal_bytes(bytes, page_bytes)
        }
        #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
        {
            let _ = (bytes, page_bytes);
            Err(JitMemError::Unsupported)
        }
    }

    /// Raw pointer to the start of the immutable RX code region.
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    /// Returns a pointer at byte offset `offset` if it lies strictly inside the code bytes.
    #[inline]
    pub fn code_addr(&self, offset: usize) -> Option<*const u8> {
        if offset < self.len {
            // SAFETY: `offset < self.len <= self.page_bytes` within the live RX allocation.
            Some(unsafe { self.ptr.add(offset) })
        } else {
            None
        }
    }

    /// Length of the emitted machine code in bytes.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Always `false` for successfully constructed buffers.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Page-rounded backing allocation size in bytes.
    #[inline]
    pub fn page_bytes(&self) -> usize {
        self.page_bytes
    }
}

impl Drop for JitCode {
    fn drop(&mut self) {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        // SAFETY: `self.ptr` was allocated by `win64::seal_bytes` and is freed once.
        unsafe {
            win64::free_bytes(self.ptr);
        }
        self.ptr = std::ptr::null_mut();
        self.len = 0;
        self.page_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_oversized_buffers() {
        assert_eq!(JitCode::from_bytes(&[]).unwrap_err(), JitMemError::InvalidSize);
        let too_big = vec![0xC3u8; MAX_JIT_REGION_BYTES + 1];
        if target_supports_wx() {
            assert!(matches!(
                JitCode::from_bytes(&too_big),
                Err(JitMemError::TooLarge { .. })
            ));
        } else {
            assert_eq!(
                JitCode::from_bytes(&too_big).unwrap_err(),
                JitMemError::Unsupported
            );
        }
    }

    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    #[test]
    fn wx_buffer_executes_or_reports_acg_block() {
        // `mov eax, ecx; add eax, edx; ret` (Win64 ABI: i32(i32, i32) -> i32).
        const CODE: [u8; 5] = [0x89, 0xC8, 0x01, 0xD0, 0xC3];
        match JitCode::from_bytes(&CODE) {
            Ok(buf) => {
                assert_eq!(buf.len(), CODE.len());
                assert_eq!(buf.page_bytes(), PAGE_SIZE);
                assert!(buf.code_addr(CODE.len()).is_none());
                let entry_ptr = buf.code_addr(0).expect("entry address");
                // SAFETY: `CODE` is a valid Win64 leaf function matching `extern "C" fn(i32, i32) -> i32`.
                let f: extern "C" fn(i32, i32) -> i32 = unsafe { std::mem::transmute(entry_ptr) };
                assert_eq!(f(19, 23), 42);
                assert_eq!(f(-10, 4), -6);
            }
            Err(JitMemError::DynamicCodeBlocked(_)) => {
                // Expected inside an ACG-protected AppContainer process.
            }
            Err(e) => panic!("unexpected W^X failure: {e}"),
        }
    }
}
