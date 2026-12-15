//! OS TLS and AEAD primitives for Ferrum's QUIC client. All transport,
//! key schedules, packets and HTTP semantics belong to ferrum_net.
#[cfg(windows)]
mod aes;
#[cfg(windows)]
pub use super::schannel::quic::Handshake;
#[cfg(windows)]
pub use aes::AesKey;

pub struct TrafficSecret {
    pub client: bool,
    pub application: bool,
    pub key_len: usize,
    pub(crate) material: Vec<u8>,
}
impl TrafficSecret {
    pub fn as_bytes(&self) -> &[u8] {
        &self.material
    }
}
impl Drop for TrafficSecret {
    fn drop(&mut self) {
        wipe(&mut self.material);
    }
}

/// Best-effort erasure of transient key material. Do not derive Debug
/// or serialize any structure holding these bytes.
pub fn wipe(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: each byte is exclusively borrowed and in bounds.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}
#[derive(Default)]
pub struct Flight {
    pub messages: Vec<u8>,
    pub secrets: Vec<TrafficSecret>,
    pub authenticated: bool,
    pub consumed: usize,
}

#[cfg(not(windows))]
mod unsupported {
    use super::*;
    use std::io::{Error, ErrorKind, Result};
    fn unavailable<T>() -> Result<T> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "No TLS 1.3 QUIC provider available",
        ))
    }
    pub struct Handshake;
    impl Handshake {
        pub fn start(_host: &str, _parameters: &[u8]) -> Result<(Self, Flight)> {
            unavailable()
        }
        pub fn advance(&mut self, _data: &[u8]) -> Result<Flight> {
            unavailable()
        }
    }
    pub struct AesKey;
    impl AesKey {
        pub fn gcm(_key: &[u8]) -> Result<Self> {
            unavailable()
        }
        pub fn header(_key: &[u8]) -> Result<Self> {
            unavailable()
        }
        pub fn mask(&self, _sample: &[u8; 16]) -> Result<[u8; 16]> {
            unavailable()
        }
        pub fn seal(&self, _nonce: &[u8; 12], _aad: &[u8], _data: &[u8]) -> Result<Vec<u8>> {
            unavailable()
        }
        pub fn open(&self, _nonce: &[u8; 12], _aad: &[u8], _data: &[u8]) -> Result<Vec<u8>> {
            unavailable()
        }
    }
}
#[cfg(not(windows))]
pub use unsupported::{AesKey, Handshake};
