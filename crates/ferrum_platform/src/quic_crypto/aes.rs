//! CNG AES-GCM and single-block AES for QUIC header protection.
//! The ECB provider is used only for the RFC 9001 header mask, never
//! for payload encryption.
use std::{
    ffi::c_void,
    io::{self, Result},
    ptr::{null, null_mut},
};
type Handle = *mut c_void;

#[repr(C)]
struct Auth {
    size: u32,
    version: u32,
    nonce: *const u8,
    nonce_len: u32,
    aad: *const u8,
    aad_len: u32,
    tag: *mut u8,
    tag_len: u32,
    mac: *mut u8,
    mac_len: u32,
    processed_aad: u32,
    processed_data: u64,
    flags: u32,
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptOpenAlgorithmProvider(
        out: *mut Handle,
        name: *const u16,
        provider: *const u16,
        flags: u32,
    ) -> i32;
    fn BCryptCloseAlgorithmProvider(h: Handle, flags: u32) -> i32;
    fn BCryptSetProperty(h: Handle, name: *const u16, data: *const u8, len: u32, flags: u32)
    -> i32;
    fn BCryptGenerateSymmetricKey(
        h: Handle,
        key: *mut Handle,
        object: *mut u8,
        object_len: u32,
        secret: *const u8,
        len: u32,
        flags: u32,
    ) -> i32;
    fn BCryptDestroyKey(h: Handle) -> i32;
    fn BCryptEncrypt(
        key: Handle,
        input: *const u8,
        len: u32,
        padding: *mut Auth,
        iv: *mut u8,
        iv_len: u32,
        output: *mut u8,
        capacity: u32,
        used: *mut u32,
        flags: u32,
    ) -> i32;
    fn BCryptDecrypt(
        key: Handle,
        input: *const u8,
        len: u32,
        padding: *mut Auth,
        iv: *mut u8,
        iv_len: u32,
        output: *mut u8,
        capacity: u32,
        used: *mut u32,
        flags: u32,
    ) -> i32;
}
fn check(status: i32) -> Result<()> {
    if status < 0 {
        Err(io::Error::other(format!("CNG AES status {status:#x}")))
    } else {
        Ok(())
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
struct Algorithm(Handle);
impl Drop for Algorithm {
    fn drop(&mut self) {
        // SAFETY: uniquely owned provider, all keys have already been destroyed.
        unsafe {
            BCryptCloseAlgorithmProvider(self.0, 0);
        }
    }
}
pub struct AesKey {
    key: Handle,
    _provider: Algorithm,
    aead: bool,
}
impl Drop for AesKey {
    fn drop(&mut self) {
        // SAFETY: this handle is created once per instance and never cloned.
        unsafe {
            BCryptDestroyKey(self.key);
        }
    }
}
impl AesKey {
    pub fn gcm(key: &[u8]) -> Result<Self> {
        Self::new(key, true)
    }
    pub fn header(key: &[u8]) -> Result<Self> {
        Self::new(key, false)
    }
    fn new(key: &[u8], aead: bool) -> Result<Self> {
        if !matches!(key.len(), 16 | 32) {
            return Err(io::Error::other("Invalid QUIC AES key length"));
        }
        let mut h = null_mut();
        // SAFETY: wide strings are nul-terminated and all input buffers
        // remain alive for the call. CNG manages the key object allocation.
        unsafe {
            check(BCryptOpenAlgorithmProvider(
                &mut h,
                wide("AES").as_ptr(),
                null(),
                0,
            ))?;
            let provider = Algorithm(h);
            let mode = wide(if aead {
                "ChainingModeGCM"
            } else {
                "ChainingModeECB"
            });
            check(BCryptSetProperty(
                h,
                wide("ChainingMode").as_ptr(),
                mode.as_ptr().cast(),
                (mode.len() * 2) as u32,
                0,
            ))?;
            let mut handle = null_mut();
            check(BCryptGenerateSymmetricKey(
                h,
                &mut handle,
                null_mut(),
                0,
                key.as_ptr(),
                key.len() as u32,
                0,
            ))?;
            Ok(Self {
                key: handle,
                _provider: provider,
                aead,
            })
        }
    }

    pub fn mask(&self, sample: &[u8; 16]) -> Result<[u8; 16]> {
        if self.aead {
            return Err(io::Error::other("AES block key required"));
        }
        let mut out = [0; 16];
        let mut used = 0;
        // SAFETY: one complete AES block in and out, no padding or IV.
        unsafe {
            check(BCryptEncrypt(
                self.key,
                sample.as_ptr(),
                16,
                null_mut(),
                null_mut(),
                0,
                out.as_mut_ptr(),
                16,
                &mut used,
                0,
            ))?;
        }
        if used != 16 {
            return Err(io::Error::other("Incomplete QUIC header mask"));
        }
        Ok(out)
    }

    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], input: &[u8]) -> Result<Vec<u8>> {
        self.crypt(nonce, aad, input, None)
    }
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], input: &[u8]) -> Result<Vec<u8>> {
        let Some((data, tag)) = input.split_last_chunk::<16>() else {
            return Err(io::Error::other("Truncated packet tag"));
        };
        self.crypt(nonce, aad, data, Some(*tag))
    }
    fn crypt(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        input: &[u8],
        auth: Option<[u8; 16]>,
    ) -> Result<Vec<u8>> {
        if !self.aead || input.len() > 65535 || aad.len() > 65535 {
            return Err(io::Error::other("Invalid QUIC packet length or key"));
        }
        let mut tag = auth.unwrap_or_default();
        let mut info = Auth {
            size: size_of::<Auth>() as u32,
            version: 1,
            nonce: nonce.as_ptr(),
            nonce_len: 12,
            aad: if aad.is_empty() { null() } else { aad.as_ptr() },
            aad_len: aad.len() as u32,
            tag: tag.as_mut_ptr(),
            tag_len: 16,
            mac: null_mut(),
            mac_len: 0,
            processed_aad: 0,
            processed_data: 0,
            flags: 0,
        };
        let f = if auth.is_some() {
            BCryptDecrypt
        } else {
            BCryptEncrypt
        };
        let mut out = vec![0u8; input.len()];
        let len = out.len() as u32;
        let mut used = 0;
        // SAFETY: all pointer lifetimes cover the CNG call. For integrity
        // checks on Retry packets both message pointers must be null.
        let status = unsafe {
            f(
                self.key,
                if len == 0 { null() } else { input.as_ptr() },
                len,
                &mut info,
                null_mut(),
                0,
                if len == 0 {
                    null_mut()
                } else {
                    out.as_mut_ptr()
                },
                len,
                &mut used,
                0,
            )
        };
        if check(status).is_err() || used != len {
            super::wipe(&mut out);
            return Err(io::Error::other("QUIC packet authentication failed"));
        }
        if auth.is_none() {
            out.extend_from_slice(&tag);
        }
        Ok(out)
    }
}

#[test]
fn aes_gcm_known_answers_and_tamper() {
    let g = AesKey::gcm(&[0; 16]).unwrap();
    let nonce = [0; 12];
    for (plain, answer) in [
        (&[][..], "58e2fccefa7e3061367f1d57a4e7455a"),
        (
            &[0; 16][..],
            "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf",
        ),
    ] {
        let mut result = g.seal(&nonce, &[], plain).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>(),
            answer
        );
        assert_eq!(g.open(&nonce, &[], &result).unwrap(), plain);
        result[0] ^= 1;
        assert!(g.open(&nonce, &[], &result).is_err());
    }
}
