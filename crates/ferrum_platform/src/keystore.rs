//! OS-backed secret protection (Windows DPAPI) and zero-on-drop byte buffers.
//!
//! Security guarantees:
//! - On Windows, secrets are encrypted for the current OS user account via
//!   `CryptProtectData` / `CryptUnprotectData` (`crypt32.dll`) with
//!   `CRYPTPROTECT_UI_FORBIDDEN` and caller-supplied domain-binding entropy.
//! - On platforms without a wired OS keystore, `protect` and `unprotect`
//!   return `io::ErrorKind::Unsupported` — never a plaintext fallback.
//! - Decrypted buffers returned by `unprotect` live in [`SecretBytes`], which
//!   redacts `Debug` output and overwrites memory with volatile writes on drop.

use std::fmt;
use std::io;
use std::ops::Deref;
use std::sync::atomic::{Ordering, compiler_fence};

/// Maximum plaintext secret length accepted by [`protect`] (64 KiB).
pub const MAX_SECRET_BYTES: usize = 64 * 1024;
/// Maximum entropy length accepted by [`protect`] and [`unprotect`] (64 KiB).
pub const MAX_ENTROPY_BYTES: usize = 64 * 1024;
/// Maximum ciphertext length accepted by [`unprotect`] (256 KiB).
pub const MAX_CIPHERTEXT_BYTES: usize = 256 * 1024;

/// Overwrites `bytes` with zeros using volatile stores so the optimizer cannot
/// elide the wipe before the buffer is freed.
pub fn zeroize(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusively borrowed byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Sensitive byte buffer that redacts `Debug` formatting and wipes its backing
/// memory on drop.
#[derive(Clone)]
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn from_utf8_string(mut s: String) -> Self {
        let bytes = s.as_bytes().to_vec();
        // SAFETY: overwriting UTF-8 bytes with ASCII NUL (0x00) stays valid UTF-8.
        zeroize(unsafe { s.as_bytes_mut() });
        drop(s);
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.0)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Constant-time equality comparison for secret bytes.
    pub fn constant_time_eq(&self, other: &[u8]) -> bool {
        if self.0.len() != other.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&a, &b) in self.0.iter().zip(other.iter()) {
            diff |= a ^ b;
        }
        std::hint::black_box(diff) == 0
    }
}

impl Deref for SecretBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        zeroize(&mut self.0);
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBytes([REDACTED])")
    }
}

/// Returns `true` when this build has a real OS-backed secret protector.
#[inline]
pub const fn is_supported() -> bool {
    cfg!(target_os = "windows")
}

/// Encrypts `plaintext` using the OS keystore, cryptographically bound to
/// `entropy` (for example, application name + exact credential origin).
pub fn protect(plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    if plaintext.len() > MAX_SECRET_BYTES || entropy.len() > MAX_ENTROPY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "secret or entropy exceeds maximum supported length",
        ));
    }
    #[cfg(target_os = "windows")]
    {
        dpapi::protect(plaintext, entropy)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = entropy;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "OS keystore (DPAPI) is only implemented on Windows",
        ))
    }
}

/// Decrypts a blob produced by [`protect`] with the matching `entropy`.
/// Fails if the blob belongs to another OS user, was tampered with, or the
/// entropy does not match.
pub fn unprotect(ciphertext: &[u8], entropy: &[u8]) -> io::Result<SecretBytes> {
    if ciphertext.is_empty()
        || ciphertext.len() > MAX_CIPHERTEXT_BYTES
        || entropy.len() > MAX_ENTROPY_BYTES
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ciphertext or entropy length out of bounds",
        ));
    }
    #[cfg(target_os = "windows")]
    {
        dpapi::unprotect(ciphertext, entropy)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = entropy;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "OS keystore (DPAPI) is only implemented on Windows",
        ))
    }
}

#[cfg(target_os = "windows")]
mod dpapi {
    use super::{SecretBytes, zeroize};
    use std::ffi::c_void;
    use std::io;
    use std::ptr::{null, null_mut};

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;

        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    fn make_blob(bytes: &[u8]) -> DataBlob {
        DataBlob {
            cb_data: bytes.len() as u32,
            pb_data: if bytes.is_empty() {
                null_mut()
            } else {
                bytes.as_ptr() as *mut u8
            },
        }
    }

    pub(super) fn protect(plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        let input = make_blob(plaintext);
        let entropy_blob = make_blob(entropy);
        let entropy_ptr = if entropy.is_empty() {
            null()
        } else {
            &entropy_blob
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: null_mut(),
        };
        // SAFETY: input and optional entropy blobs borrow valid slices for
        // the duration of this synchronous Win32 call; output is initialized
        // by CryptProtectData and released with LocalFree below.
        let ok = unsafe {
            CryptProtectData(
                &input,
                null(),
                entropy_ptr,
                null_mut(),
                null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(io::Error::other(format!(
                "CryptProtectData failed (Win32 error {code:#x})"
            )));
        }
        let result = if output.pb_data.is_null() || output.cb_data == 0 {
            Vec::new()
        } else {
            // SAFETY: DPAPI returned a live heap allocation of `cb_data` bytes.
            unsafe { std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec() }
        };
        if !output.pb_data.is_null() {
            // SAFETY: pointer was allocated by CryptProtectData and is freed once.
            unsafe { LocalFree(output.pb_data.cast()) };
        }
        Ok(result)
    }

    pub(super) fn unprotect(ciphertext: &[u8], entropy: &[u8]) -> io::Result<SecretBytes> {
        let input = make_blob(ciphertext);
        let entropy_blob = make_blob(entropy);
        let entropy_ptr = if entropy.is_empty() {
            null()
        } else {
            &entropy_blob
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: null_mut(),
        };
        // SAFETY: input and optional entropy blobs borrow valid slices for
        // this synchronous call; ppsz_data_descr is null so no description
        // allocation is requested. Output buffer is zeroized before LocalFree.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                null_mut(),
                entropy_ptr,
                null_mut(),
                null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("CryptUnprotectData failed (Win32 error {code:#x})"),
            ));
        }
        let plaintext = if output.pb_data.is_null() || output.cb_data == 0 {
            Vec::new()
        } else {
            // SAFETY: DPAPI returned a live writable heap allocation of `cb_data` bytes.
            let slice =
                unsafe { std::slice::from_raw_parts_mut(output.pb_data, output.cb_data as usize) };
            let copy = slice.to_vec();
            zeroize(slice);
            copy
        };
        if !output.pb_data.is_null() {
            // SAFETY: pointer was allocated by CryptUnprotectData and is freed once.
            unsafe { LocalFree(output.pb_data.cast()) };
        }
        Ok(SecretBytes::new(plaintext))
    }
}
