//! Native Windows x64 SSPI / Schannel TLS 1.2 & TLS 1.3 Client Stream.
#![allow(non_snake_case, non_camel_case_types)]
//!
//! Uses `secur32.dll` (`Microsoft Unified Security Protocol Provider`) to establish
//! real HTTPS connections with SNI and OS root certificate chain verification.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) mod quic;
type DWORD = u32;
type SECURITY_STATUS = i32;

const SECPKG_CRED_OUTBOUND: DWORD = 0x0000_0002;
const SCHANNEL_CRED_VERSION: DWORD = 4;
const SCH_CRED_NO_DEFAULT_CREDS: DWORD = 0x0000_0010;
const SCH_CRED_AUTO_CRED_VALIDATION: DWORD = 0x0000_0020;
const SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT: DWORD = 0x0000_0400;
const SCH_USE_STRONG_CRYPTO: DWORD = 0x0040_0000;

const SP_PROT_TLS1_2_CLIENT: DWORD = 0x0000_0800;
const SP_PROT_TLS1_3_CLIENT: DWORD = 0x0000_2000;

const ISC_REQ_REPLAY_DETECT: DWORD = 0x0000_0004;
const ISC_REQ_SEQUENCE_DETECT: DWORD = 0x0000_0008;
const ISC_REQ_CONFIDENTIALITY: DWORD = 0x0000_0010;
const ISC_REQ_ALLOCATE_MEMORY: DWORD = 0x0000_0100;
const ISC_REQ_EXTENDED_ERROR: DWORD = 0x0000_4000;
const ISC_REQ_STREAM: DWORD = 0x0000_8000;

const SECBUFFER_VERSION: DWORD = 0;
const SECBUFFER_EMPTY: DWORD = 0;
const SECBUFFER_DATA: DWORD = 1;
const SECBUFFER_TOKEN: DWORD = 2;
const SECBUFFER_EXTRA: DWORD = 5;
const SECBUFFER_STREAM_TRAILER: DWORD = 6;
const SECBUFFER_STREAM_HEADER: DWORD = 7;

const SECBUFFER_APPLICATION_PROTOCOLS: DWORD = 18;
const SECPKG_ATTR_APPLICATION_PROTOCOL: DWORD = 35;
const SEC_NEGOTIATION_EXT_ALPN: DWORD = 2;
const SEC_NEGOTIATION_SUCCESS: DWORD = 1;
const SECPKG_ATTR_STREAM_SIZES: DWORD = 4;

#[repr(C)]
struct ApplicationProtocol {
    status: DWORD,
    extension: DWORD,
    size: u8,
    id: [u8; 255],
}

// SSPI uses native-endian byte counts followed by TLS opaque protocol IDs.
// Pack the variable tail without the padding of a C structure with a single
// placeholder element.
fn application_protocols(ids: &[&[u8]]) -> io::Result<Vec<u8>> {
    if ids.is_empty() {return Ok(Vec::new());}
    let mut list=Vec::with_capacity(32);
    for &id in ids {
        if id.is_empty() || id.len()>255 || list.len()+1+id.len()>u16::MAX as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"Invalid ALPN list"));
        }
        list.push(id.len() as u8);
        list.extend_from_slice(id);
    }
    let mut data=Vec::with_capacity(list.len()+10);
    data.extend_from_slice(&(6+list.len() as u32).to_ne_bytes());
    data.extend_from_slice(&SEC_NEGOTIATION_EXT_ALPN.to_ne_bytes());
    data.extend_from_slice(&(list.len() as u16).to_ne_bytes());
    data.extend_from_slice(&list);
    Ok(data)
}
const SECPKG_ATTR_CONNECTION_INFO: DWORD = 90;

const SEC_E_OK: SECURITY_STATUS = 0;
const SEC_I_CONTINUE_NEEDED: SECURITY_STATUS = 0x0009_0312;
const SEC_I_CONTEXT_EXPIRED: SECURITY_STATUS = 0x0009_0317;
const SEC_I_RENEGOTIATE: SECURITY_STATUS = 0x0009_0321;
const SEC_E_INCOMPLETE_MESSAGE: SECURITY_STATUS = 0x8009_0318u32 as i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SecPkgContextConnectionInfo {
    pub dw_protocol: DWORD,
    pub ai_cipher: DWORD,
    pub dw_cipher_strength: DWORD,
    pub ai_hash: DWORD,
    pub dw_hash_strength: DWORD,
    pub ai_exch: DWORD,
    pub dw_exch_strength: DWORD,
}

#[derive(Debug, Clone)]
pub struct TlsConnectionInfo {
    pub protocol: String,
    pub cipher_bits: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SecHandle {
    pub dw_lower: usize,
    pub dw_upper: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SecurityInteger {
    pub low_part: u32,
    pub high_part: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SecBuffer {
    pub cb_buffer: DWORD,
    pub buffer_type: DWORD,
    pub pv_buffer: *mut c_void,
}

#[repr(C)]
pub struct SecBufferDesc {
    pub ul_version: DWORD,
    pub c_buffers: DWORD,
    pub p_buffers: *mut SecBuffer,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SecPkgContextStreamSizes {
    pub cb_header: DWORD,
    pub cb_trailer: DWORD,
    pub cb_maximum_message: DWORD,
    pub c_buffers: DWORD,
    pub cb_block_size: DWORD,
}

#[repr(C)]
pub struct SchannelCred {
    pub dw_version: DWORD,
    pub c_creds: DWORD,
    pub pa_cred: *const *const c_void,
    pub h_root_store: *mut c_void,
    pub c_mappers: DWORD,
    pub aph_mappers: *mut *mut c_void,
    pub c_supported_algs: DWORD,
    pub palg_supported_algs: *const DWORD,
    pub grbit_enabled_protocols: DWORD,
    pub dw_minimum_cipher_strength: DWORD,
    pub dw_maximum_cipher_strength: DWORD,
    pub dw_session_lifespan: DWORD,
    pub dw_flags: DWORD,
    pub dw_cred_format: DWORD,
}

#[link(name = "secur32")]
unsafe extern "system" {
    fn AcquireCredentialsHandleW(
        pszPrincipal: *const u16,
        pszPackage: *const u16,
        fCredentialUse: DWORD,
        pvLogonId: *const c_void,
        pAuthData: *const c_void,
        pGetKeyFn: *const c_void,
        pvGetKeyArgument: *const c_void,
        phCredential: *mut SecHandle,
        ptsExpiry: *mut SecurityInteger,
    ) -> SECURITY_STATUS;

    fn InitializeSecurityContextW(
        phCredential: *mut SecHandle,
        phContext: *mut SecHandle,
        pszTargetName: *const u16,
        fContextReq: DWORD,
        Reserved1: DWORD,
        TargetDataRep: DWORD,
        pInput: *mut SecBufferDesc,
        Reserved2: DWORD,
        phNewContext: *mut SecHandle,
        pOutput: *mut SecBufferDesc,
        pfContextAttr: *mut DWORD,
        ptsExpiry: *mut SecurityInteger,
    ) -> SECURITY_STATUS;

    fn QueryContextAttributesW(
        phContext: *mut SecHandle,
        ulAttribute: DWORD,
        pBuffer: *mut c_void,
    ) -> SECURITY_STATUS;

    fn EncryptMessage(
        phContext: *mut SecHandle,
        fQOP: DWORD,
        pMessage: *mut SecBufferDesc,
        MessageSeqNo: DWORD,
    ) -> SECURITY_STATUS;

    fn DecryptMessage(
        phContext: *mut SecHandle,
        pMessage: *mut SecBufferDesc,
        MessageSeqNo: DWORD,
        pfQOP: *mut DWORD,
    ) -> SECURITY_STATUS;

    fn FreeContextBuffer(pvContextBuffer: *mut c_void) -> SECURITY_STATUS;
    fn DeleteSecurityContext(phContext: *mut SecHandle) -> SECURITY_STATUS;
    fn FreeCredentialsHandle(phCredential: *mut SecHandle) -> SECURITY_STATUS;
}

pub(crate) struct SharedCred {
    handle: SecHandle,
}
// SAFETY: Outbound Schannel CredHandles are thread-safe for concurrent
// InitializeSecurityContextW calls and are freed exactly once when the last
// Arc<SharedCred> drops.
unsafe impl Send for SharedCred {}
unsafe impl Sync for SharedCred {}

impl SharedCred {
    #[inline]
    pub(crate) fn raw(&self) -> SecHandle {
        self.handle
    }
}

impl Drop for SharedCred {
    fn drop(&mut self) {
        // SAFETY: Owned exclusively by this SharedCred; freed once on last drop.
        unsafe {
            let _ = FreeCredentialsHandle(&mut self.handle);
        }
    }
}

const MAX_CACHED_CREDS: usize = 64;
const CRED_CACHE_TTL: Duration = Duration::from_secs(3600);

struct CachedCred {
    cred: Arc<SharedCred>,
    created: Instant,
    used: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TlsMode {
    Default,
    Tls13Only,
    Tls12Only,
}

#[derive(Default)]
struct CredCache {
    entries: HashMap<(TlsMode, String), CachedCred>,
    seq: u64,
}

impl CredCache {
    #[cfg(test)]
    fn get_or_acquire(&mut self, mode: TlsMode, partition: &str) -> io::Result<Arc<SharedCred>> {
        let now = Instant::now();
        let key = (mode, partition.to_owned());
        if let Some(entry) = self.entries.get_mut(&key) {
            if now.saturating_duration_since(entry.created) < CRED_CACHE_TTL {
                self.seq += 1;
                entry.used = self.seq;
                return Ok(Arc::clone(&entry.cred));
            }
            self.entries.remove(&key);
        }
        let handle = credentials(mode)?;
        let cred = Arc::new(SharedCred { handle });
        if self.entries.len() >= MAX_CACHED_CREDS
            && let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&victim);
        }
        self.seq += 1;
        self.entries.insert(
            key,
            CachedCred {
                cred: Arc::clone(&cred),
                created: now,
                used: self.seq,
            },
        );
        Ok(cred)
    }
}

pub(crate) fn shared_credentials(mode: TlsMode, partition: &str) -> io::Result<Arc<SharedCred>> {
    if partition.is_empty() {
        // Unpartitioned / opaque-origin connections must never share a
        // process-global Schannel credential handle or TLS session ticket cache.
        return Ok(Arc::new(SharedCred {
            handle: credentials(mode)?,
        }));
    }
    static CACHE: OnceLock<Mutex<CredCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(CredCache::default()));
    let now = Instant::now();
    let key = (mode, partition.to_owned());
    {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let next_seq = guard.seq + 1;
        if let Some(entry) = guard.entries.get_mut(&key) {
            if now.saturating_duration_since(entry.created) < CRED_CACHE_TTL {
                entry.used = next_seq;
                let cred = Arc::clone(&entry.cred);
                guard.seq = next_seq;
                return Ok(cred);
            }
            guard.entries.remove(&key);
        }
    }
    // Acquire outside the lock so SSPI never blocks other threads.
    let handle = credentials(mode)?;
    let fresh = Arc::new(SharedCred { handle });
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let next_seq = guard.seq + 1;
    if let Some(entry) = guard.entries.get_mut(&key)
        && now.saturating_duration_since(entry.created) < CRED_CACHE_TTL
    {
        entry.used = next_seq;
        let cred = Arc::clone(&entry.cred);
        guard.seq = next_seq;
        return Ok(cred);
    }
    if guard.entries.len() >= MAX_CACHED_CREDS
        && let Some(victim) = guard
            .entries
            .iter()
            .min_by_key(|(_, e)| e.used)
            .map(|(k, _)| k.clone())
    {
        guard.entries.remove(&victim);
    }
    guard.seq += 1;
    let seq = guard.seq;
    guard.entries.insert(
        key,
        CachedCred {
            cred: Arc::clone(&fresh),
            created: now,
            used: seq,
        },
    );
    Ok(fresh)
}

pub struct SchannelStream {
    tcp: TcpStream,
    cred: Arc<SharedCred>,
    ctx: SecHandle,
    has_ctx: bool,
    sizes: SecPkgContextStreamSizes,
    conn_info: TlsConnectionInfo,
    enc_in: Vec<u8>,
    enc_in_needs_more: bool,
    nonblocking: AtomicBool,
    dec_out: Vec<u8>,
    dec_pos: usize,
    eof: bool,
    host_wide: Vec<u16>,
    alpn: Vec<u8>,
}

const CLIENT_FLAGS: DWORD = SCH_CRED_NO_DEFAULT_CREDS
    | SCH_CRED_AUTO_CRED_VALIDATION
    | SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
    | SCH_USE_STRONG_CRYPTO;

#[repr(C)]
struct TlsParameters {
    alpn_count: DWORD,
    alpn_ids:*mut c_void,
    disabled_protocols: DWORD,
    disabled_count:DWORD,
    disabled_crypto:*mut c_void,
    flags:DWORD,
}

#[repr(C)]
struct SchCredentials {
    version:DWORD,
    format:DWORD,
    count:DWORD,
    certificates:*const *const c_void,
    root_store:*mut c_void,
    mappers:DWORD,
    mapper_list:*mut *mut c_void,
    lifespan:DWORD,
    flags:DWORD,
    parameter_count:DWORD,
    parameters:*mut TlsParameters,
}

fn credentials(mode: TlsMode) -> io::Result<SecHandle> {
    let package:Vec<u16>="Microsoft Unified Security Protocol Provider\0".encode_utf16().collect();
    let mut params=TlsParameters{
        alpn_count:0,alpn_ids:null_mut(),
        // SSL 2/3, TLS 1.0/1.1 are always disabled. TLS 1.3 recordless mode is QUIC-only.
        disabled_protocols: 0x0000_02aa
            | match mode {
                TlsMode::Default => 0,
                TlsMode::Tls13Only => SP_PROT_TLS1_2_CLIENT,
                TlsMode::Tls12Only => SP_PROT_TLS1_3_CLIENT,
            },
        disabled_count:0,disabled_crypto:null_mut(),flags:0,
    };
    let modern=SchCredentials{
        version:5,format:0,count:0,certificates:null(),root_store:null_mut(),
        mappers:0,mapper_list:null_mut(),lifespan:0,flags:CLIENT_FLAGS,
        parameter_count:1,parameters:&mut params,
    };
    let legacy=SchannelCred{
        dw_version:SCHANNEL_CRED_VERSION,c_creds:0,pa_cred:null(),h_root_store:null_mut(),
        c_mappers:0,aph_mappers:null_mut(),c_supported_algs:0,palg_supported_algs:null(),
        grbit_enabled_protocols:SP_PROT_TLS1_2_CLIENT,dw_minimum_cipher_strength:128,
        dw_maximum_cipher_strength:0,dw_session_lifespan:0,dw_flags:CLIENT_FLAGS,dw_cred_format:0,
    };
    let mut status=SEC_E_OK;
    // Use SCH_CREDENTIALS for TLS 1.3 support. Legacy systems can still
    // acquire TLS 1.2 credentials, with the same certificate policy.
    for data in [(&modern as *const SchCredentials).cast::<c_void>(), (&legacy as *const SchannelCred).cast()]{
        let mut cred=SecHandle::default();
        let mut expiry=SecurityInteger::default();
        // SAFETY: Each data pointer identifies its structure using dwVersion,
        // and the credential and parameter storage outlives this call.
        status=unsafe{AcquireCredentialsHandleW(null(),package.as_ptr(),SECPKG_CRED_OUTBOUND,
            null(),data,null(),null(),&mut cred,&mut expiry)};
        if status==SEC_E_OK{return Ok(cred);}
        if mode == TlsMode::Tls13Only {break;}
    }
    Err(io::Error::other(format!("Schannel AcquireCredentialsHandleW failed: 0x{:08X}",status as u32)))
}

impl SchannelStream {
    pub fn connect(host: &str, tcp: TcpStream) -> io::Result<Self> {
        Self::connect_alpn_partitioned(host, tcp, &[], "")
    }

    pub fn connect_partitioned(host: &str, tcp: TcpStream, partition: &str) -> io::Result<Self> {
        Self::connect_alpn_partitioned(host, tcp, &[], partition)
    }

    pub fn connect_alpn(host: &str, tcp: TcpStream, protocols: &[&[u8]]) -> io::Result<Self> {
        Self::connect_alpn_partitioned(host, tcp, protocols, "")
    }

    pub fn connect_alpn_partitioned(
        host: &str,
        tcp: TcpStream,
        protocols: &[&[u8]],
        partition: &str,
    ) -> io::Result<Self> {
        Self::connect_with_mode(host, tcp, protocols, partition, TlsMode::Default)
    }

    /// Connects with TLS 1.2 only (still enforcing strong ciphers >= 128-bit and
    /// full OS certificate chain/revocation validation) for safe retry against
    /// TLS 1.3-intolerant peers/middleboxes that reset connections during ClientHello.
    pub fn connect_alpn_tls12_partitioned(
        host: &str,
        tcp: TcpStream,
        protocols: &[&[u8]],
        partition: &str,
    ) -> io::Result<Self> {
        Self::connect_with_mode(host, tcp, protocols, partition, TlsMode::Tls12Only)
    }

    fn connect_with_mode(
        host: &str,
        tcp: TcpStream,
        protocols: &[&[u8]],
        partition: &str,
        mode: TlsMode,
    ) -> io::Result<Self> {
        let mut offer = application_protocols(protocols)?;
        if host.is_empty() || host.contains('\0') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"Invalid TLS host"));
        }
        let host_wide: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
        let cred = shared_credentials(mode, partition)?;

        let mut stream = Self {
            tcp,
            cred,
            ctx: SecHandle::default(),
            has_ctx: false,
            sizes: SecPkgContextStreamSizes::default(),
            conn_info: TlsConnectionInfo {
                protocol: String::from("TLS"),
                cipher_bits: 0,
            },
            enc_in: Vec::with_capacity(16 * 1024),
            enc_in_needs_more: false,
            nonblocking: AtomicBool::new(false),
            dec_out: Vec::with_capacity(16 * 1024),
            dec_pos: 0,
            eof: false,
            host_wide,
            alpn: Vec::new(),
        };

        stream.perform_handshake(&mut offer)?;
        if !offer.is_empty() {
            let mut result = ApplicationProtocol {status:0, extension:0, size:0, id:[0;255]};
            // SAFETY: SSPI writes the fixed SecPkgContext_ApplicationProtocol
            // structure. The context remains owned by stream for the call.
            let status = unsafe {
                QueryContextAttributesW(&mut stream.ctx, SECPKG_ATTR_APPLICATION_PROTOCOL,
                    (&mut result as *mut ApplicationProtocol).cast())
            };
            if status != SEC_E_OK {
                return Err(io::Error::other(format!("Cannot query ALPN: 0x{:08X}",status as u32)));
            }
            if result.status == SEC_NEGOTIATION_SUCCESS {
                let selected=&result.id[..result.size as usize];
                if result.extension != SEC_NEGOTIATION_EXT_ALPN || !protocols.contains(&selected) {
                    return Err(io::Error::other("TLS selected an unadvertised protocol"));
                }
                stream.alpn.extend_from_slice(selected);
            }
        }
        Ok(stream)
    }

    pub fn negotiated_protocol(&self) -> &[u8] {
        &self.alpn
    }

    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.tcp.set_read_timeout(timeout)
    }

    pub(super) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.tcp.set_nonblocking(nonblocking)?;
        self.nonblocking.store(nonblocking, Ordering::Release);
        Ok(())
    }

    pub(super) fn tcp_ref(&self) -> &TcpStream {
        &self.tcp
    }

    pub(super) fn has_buffered_data(&self) -> bool {
        self.eof
            || self.dec_pos < self.dec_out.len()
            || (!self.enc_in.is_empty() && !self.enc_in_needs_more)
    }

    pub(super) fn is_idle(&mut self) -> io::Result<bool> {
        if self.eof || !self.enc_in.is_empty() || self.dec_pos < self.dec_out.len() {
            return Ok(false);
        }
        super::tcp_idle(&mut self.tcp)
    }

    pub fn connection_info(&self) -> &TlsConnectionInfo {
        &self.conn_info
    }

    fn perform_handshake(&mut self, offer: &mut [u8]) -> io::Result<()> {
        let flags = ISC_REQ_SEQUENCE_DETECT
            | ISC_REQ_REPLAY_DETECT
            | ISC_REQ_CONFIDENTIALITY
            | ISC_REQ_EXTENDED_ERROR
            | ISC_REQ_ALLOCATE_MEMORY
            | ISC_REQ_STREAM;

        let mut first = !self.has_ctx;
        let mut read_scratch = [0u8; 16 * 1024];

        loop {
            let mut out_buf = SecBuffer {
                cb_buffer: 0,
                buffer_type: SECBUFFER_TOKEN,
                pv_buffer: null_mut(),
            };
            let mut out_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 1,
                p_buffers: &mut out_buf,
            };

            let mut in_bufs = [
                SecBuffer {
                    cb_buffer: self.enc_in.len() as DWORD,
                    buffer_type: SECBUFFER_TOKEN,
                    pv_buffer: if self.enc_in.is_empty() {
                        null_mut()
                    } else {
                        self.enc_in.as_mut_ptr().cast()
                    },
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: null_mut(),
                },
            ];
            let mut in_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 2,
                p_buffers: in_bufs.as_mut_ptr(),
            };

            let mut protocols = SecBuffer {
                cb_buffer: offer.len() as DWORD,
                buffer_type: SECBUFFER_APPLICATION_PROTOCOLS,
                pv_buffer: offer.as_mut_ptr().cast(),
            };
            let mut protocol_desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 1,
                p_buffers: &mut protocols,
            };
            let mut attrs: DWORD = 0;
            let mut expiry = SecurityInteger::default();

            let mut cred = self.cred.raw();
            let status = unsafe {
                InitializeSecurityContextW(
                    &mut cred,
                    if first { null_mut() } else { &mut self.ctx },
                    self.host_wide.as_ptr(),
                    flags,
                    0,
                    0,
                    if first && !offer.is_empty() {
                        &mut protocol_desc
                    } else if first && self.enc_in.is_empty() {
                        null_mut()
                    } else {
                        &mut in_desc
                    },
                    0,
                    &mut self.ctx,
                    &mut out_desc,
                    &mut attrs,
                    &mut expiry,
                )
            };

            if first && (status == SEC_E_OK || status == SEC_I_CONTINUE_NEEDED) {
                self.has_ctx = true;
                first = false;
            }

            if status == SEC_E_INCOMPLETE_MESSAGE {
                if !out_buf.pv_buffer.is_null() {
                    unsafe {
                        let _ = FreeContextBuffer(out_buf.pv_buffer);
                    }
                }
                let n = self.tcp.read(&mut read_scratch)?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "TLS handshake peer closed connection prematurely",
                    ));
                }
                self.enc_in.extend_from_slice(&read_scratch[..n]);
                continue;
            }

            // Send any generated TLS handshake token to server
            if out_buf.cb_buffer > 0 && !out_buf.pv_buffer.is_null() {
                let token = unsafe {
                    std::slice::from_raw_parts(
                        out_buf.pv_buffer as *const u8,
                        out_buf.cb_buffer as usize,
                    )
                };
                let write_res = self.tcp.write_all(token);
                unsafe {
                    let _ = FreeContextBuffer(out_buf.pv_buffer);
                }
                write_res?;
                self.tcp.flush()?;
            } else if !out_buf.pv_buffer.is_null() {
                unsafe {
                    let _ = FreeContextBuffer(out_buf.pv_buffer);
                }
            }

            // Preserve any extra unconsumed bytes after the TLS handshake record
            if in_bufs[1].buffer_type == SECBUFFER_EXTRA && in_bufs[1].cb_buffer > 0 {
                let extra = in_bufs[1].cb_buffer as usize;
                let total = self.enc_in.len();
                if extra <= total {
                    self.enc_in.copy_within(total - extra..total, 0);
                    self.enc_in.truncate(extra);
                }
            } else if !first {
                self.enc_in.clear();
            }

            if status == SEC_E_OK {
                let qstatus = unsafe {
                    QueryContextAttributesW(
                        &mut self.ctx,
                        SECPKG_ATTR_STREAM_SIZES,
                        (&mut self.sizes as *mut SecPkgContextStreamSizes).cast(),
                    )
                };
                if qstatus != SEC_E_OK {
                    return Err(io::Error::other(format!(
                        "QueryContextAttributesW failed: 0x{:08X}",
                        qstatus as u32
                    )));
                }
                let mut ci = SecPkgContextConnectionInfo::default();
                let ci_status = unsafe {
                    QueryContextAttributesW(
                        &mut self.ctx,
                        SECPKG_ATTR_CONNECTION_INFO,
                        (&mut ci as *mut SecPkgContextConnectionInfo).cast(),
                    )
                };
                if ci_status != SEC_E_OK {
                    return Err(io::Error::other("No verified TLS connection information"));
                }
                {
                    // Reject deprecated protocols (< TLS 1.2) or weak ciphers (< 128-bit)
                    if (ci.dw_protocol & (SP_PROT_TLS1_2_CLIENT | SP_PROT_TLS1_3_CLIENT)) == 0 {
                        return Err(io::Error::other(format!(
                            "Insecure TLS protocol negotiated (0x{:X}); TLS 1.2+ required",
                            ci.dw_protocol
                        )));
                    }
                    if ci.dw_cipher_strength > 0 && ci.dw_cipher_strength < 128 {
                        return Err(io::Error::other(format!(
                            "Weak TLS cipher strength ({} bits); >= 128 bits required",
                            ci.dw_cipher_strength
                        )));
                    }
                    let proto_name = if (ci.dw_protocol & SP_PROT_TLS1_3_CLIENT) != 0 {
                        "TLS 1.3"
                    } else {
                        "TLS 1.2"
                    };
                    self.conn_info = TlsConnectionInfo {
                        protocol: proto_name.to_owned(),
                        cipher_bits: ci.dw_cipher_strength,
                    };
                }
                return Ok(());
            } else if status == SEC_I_CONTINUE_NEEDED {
                if self.enc_in.is_empty() {
                    let n = self.tcp.read(&mut read_scratch)?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Connection closed during TLS handshake",
                        ));
                    }
                    self.enc_in.extend_from_slice(&read_scratch[..n]);
                }
            } else {
                return Err(io::Error::other(format!(
                    "TLS handshake failed for host: SSPI status 0x{:08X}",
                    status as u32
                )));
            }
        }
    }
}

impl Read for SchannelStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.dec_pos < self.dec_out.len() {
                let avail = self.dec_out.len() - self.dec_pos;
                let n = avail.min(out.len());
                out[..n].copy_from_slice(&self.dec_out[self.dec_pos..self.dec_pos + n]);
                self.dec_pos += n;
                if self.dec_pos == self.dec_out.len() {
                    self.dec_out.clear();
                    self.dec_pos = 0;
                }
                return Ok(n);
            }

            if self.eof {
                return Ok(0);
            }

            if self.enc_in.is_empty() || self.enc_in_needs_more {
                let mut scratch = [0u8; 16 * 1024];
                let n = self.tcp.read(&mut scratch)?;
                if n == 0 {
                    self.eof = true;
                    return Ok(0);
                }
                self.enc_in.extend_from_slice(&scratch[..n]);
                self.enc_in_needs_more = false;
            }

            let mut bufs = [
                SecBuffer {
                    cb_buffer: self.enc_in.len() as DWORD,
                    buffer_type: SECBUFFER_DATA,
                    pv_buffer: self.enc_in.as_mut_ptr().cast(),
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: null_mut(),
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: null_mut(),
                },
                SecBuffer {
                    cb_buffer: 0,
                    buffer_type: SECBUFFER_EMPTY,
                    pv_buffer: null_mut(),
                },
            ];
            let mut desc = SecBufferDesc {
                ul_version: SECBUFFER_VERSION,
                c_buffers: 4,
                p_buffers: bufs.as_mut_ptr(),
            };

            let status = unsafe { DecryptMessage(&mut self.ctx, &mut desc, 0, null_mut()) };

            if status == SEC_E_INCOMPLETE_MESSAGE {
                self.enc_in_needs_more = true;
                if self.enc_in.len() > 256 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Oversized incomplete TLS record",
                    ));
                }
                let mut scratch = [0u8; 16 * 1024];
                let n = self.tcp.read(&mut scratch)?;
                if n == 0 {
                    self.eof = true;
                    return Ok(0);
                }
                self.enc_in.extend_from_slice(&scratch[..n]);
                self.enc_in_needs_more = false;
                continue;
            }

            let mut extra_slice: Option<(usize, usize)> = None;
            let base_ptr = self.enc_in.as_ptr() as usize;
            for b in &bufs {
                if b.buffer_type == SECBUFFER_DATA && b.cb_buffer > 0 && !b.pv_buffer.is_null() {
                    let slice = unsafe {
                        std::slice::from_raw_parts(b.pv_buffer as *const u8, b.cb_buffer as usize)
                    };
                    self.dec_out.extend_from_slice(slice);
                } else if b.buffer_type == SECBUFFER_EXTRA
                    && b.cb_buffer > 0
                    && !b.pv_buffer.is_null()
                {
                    if let Some(offset) = (b.pv_buffer as usize).checked_sub(base_ptr) {
                        extra_slice = Some((offset, b.cb_buffer as usize));
                    }
                }
            }

            if let Some((offset, len)) = extra_slice {
                if offset.checked_add(len).is_some_and(|end| end <= self.enc_in.len()) {
                    self.enc_in.copy_within(offset..offset + len, 0);
                    self.enc_in.truncate(len);
                    self.enc_in_needs_more = false;
                } else {
                    self.enc_in.clear();
                    self.enc_in_needs_more = false;
                }
            } else {
                self.enc_in.clear();
                self.enc_in_needs_more = false;
            }

            match status {
                SEC_E_OK => {}
                SEC_I_CONTEXT_EXPIRED => {
                    self.eof = true;
                }
                SEC_I_RENEGOTIATE => {
                    // TLS 1.3 NewSessionTicket / KeyUpdate triggers SEC_I_RENEGOTIATE.
                    // Run perform_handshake in blocking mode, then restore the caller's
                    // non-blocking mode so the next loop iteration never stalls for SO_RCVTIMEO.
                    let was_nb = self.nonblocking.load(Ordering::Acquire);
                    if was_nb {
                        let _ = self.tcp.set_nonblocking(false);
                    }
                    let res = self.perform_handshake(&mut []);
                    if was_nb {
                        let _ = self.tcp.set_nonblocking(true);
                    }
                    res?;
                }
                err => {
                    return Err(io::Error::other(format!(
                        "Schannel DecryptMessage failed: 0x{:08X}",
                        err as u32
                    )));
                }
            }
        }
    }
}

impl Write for SchannelStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let max_msg = (self.sizes.cb_maximum_message as usize).max(1024);
        let chunk_len = buf.len().min(max_msg);
        let header_len = self.sizes.cb_header as usize;
        let trailer_len = self.sizes.cb_trailer as usize;

        let mut packet = vec![0u8; header_len + chunk_len + trailer_len];
        packet[header_len..header_len + chunk_len].copy_from_slice(&buf[..chunk_len]);

        let (hdr_part, rest) = packet.split_at_mut(header_len);
        let (data_part, trl_part) = rest.split_at_mut(chunk_len);

        let mut bufs = [
            SecBuffer {
                cb_buffer: header_len as DWORD,
                buffer_type: SECBUFFER_STREAM_HEADER,
                pv_buffer: hdr_part.as_mut_ptr().cast(),
            },
            SecBuffer {
                cb_buffer: chunk_len as DWORD,
                buffer_type: SECBUFFER_DATA,
                pv_buffer: data_part.as_mut_ptr().cast(),
            },
            SecBuffer {
                cb_buffer: trailer_len as DWORD,
                buffer_type: SECBUFFER_STREAM_TRAILER,
                pv_buffer: trl_part.as_mut_ptr().cast(),
            },
            SecBuffer {
                cb_buffer: 0,
                buffer_type: SECBUFFER_EMPTY,
                pv_buffer: null_mut(),
            },
        ];
        let mut desc = SecBufferDesc {
            ul_version: SECBUFFER_VERSION,
            c_buffers: 4,
            p_buffers: bufs.as_mut_ptr(),
        };

        let status = unsafe { EncryptMessage(&mut self.ctx, 0, &mut desc, 0) };
        if status != SEC_E_OK {
            return Err(io::Error::other(format!(
                "Schannel EncryptMessage failed: 0x{:08X}",
                status as u32
            )));
        }

        let actual_total =
            (bufs[0].cb_buffer + bufs[1].cb_buffer + bufs[2].cb_buffer) as usize;
        self.tcp.write_all(&packet[..actual_total])?;
        Ok(chunk_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

impl Drop for SchannelStream {
    fn drop(&mut self) {
        unsafe {
            if self.has_ctx {
                let _ = DeleteSecurityContext(&mut self.ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_sspi_x64_struct_sizes() {
        assert_eq!(std::mem::size_of::<SecHandle>(), 16);
        assert_eq!(std::mem::size_of::<SecBuffer>(), 16);
        assert_eq!(std::mem::size_of::<SecBufferDesc>(), 16);
        assert_eq!(std::mem::size_of::<SecPkgContextStreamSizes>(), 20);
        assert_eq!(std::mem::size_of::<SchannelCred>(), 80);
    }

    #[test]
    fn shared_credentials_reuse_per_partition_and_isolate_across_partitions() {
        let a1 = shared_credentials(TlsMode::Default, "site-a.test").unwrap();
        let a2 = shared_credentials(TlsMode::Default, "site-a.test").unwrap();
        let a12 = shared_credentials(TlsMode::Tls12Only, "site-a.test").unwrap();
        let b = shared_credentials(TlsMode::Default, "site-b.test").unwrap();
        let unpart1 = shared_credentials(TlsMode::Default, "").unwrap();
        let unpart2 = shared_credentials(TlsMode::Default, "").unwrap();
        assert!(Arc::ptr_eq(&a1, &a2), "same partition must reuse CredHandle");
        assert!(
            !Arc::ptr_eq(&a1, &a12),
            "distinct TLS modes must not share CredHandle"
        );
        assert!(
            !Arc::ptr_eq(&a1, &b),
            "different top-level partitions must not share TLS session cache"
        );
        assert!(
            !Arc::ptr_eq(&unpart1, &unpart2),
            "empty/opaque partition must never share TLS session cache"
        );
        // Verify bounded LRU eviction in a private cache instance without leaking handles.
        let mut local = CredCache::default();
        let first = local.get_or_acquire(TlsMode::Default, "p0").unwrap();
        for i in 1..=(MAX_CACHED_CREDS + 8) {
            let _ = local.get_or_acquire(TlsMode::Default, &format!("p{i}")).unwrap();
        }
        assert!(local.entries.len() <= MAX_CACHED_CREDS);
        // Existing live Arc remains valid until dropped.
        assert_ne!(first.raw().dw_lower | first.raw().dw_upper, 0);
    }
}

#[test]
fn alpn_input_has_sspi_lengths_and_network_order_ids() {
    assert_eq!(std::mem::size_of::<ApplicationProtocol>(),264);
    let bytes=application_protocols(&[b"h2",b"http/1.1"]).unwrap();
    assert_eq!(&bytes[10..],b"\x02h2\x08http/1.1");
    assert_eq!(u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as usize,bytes.len()-4);
    assert!(application_protocols(&[b""]).is_err());
    assert!(application_protocols(&[&[1;256]]).is_err());
}

#[test]
#[ignore = "Requires live TLS sites with ALPN"]
fn negotiate_live_application_protocol(){
    use std::net::ToSocketAddrs;
    use std::time::Duration;
    let mut count=0;
    let timeout=Duration::from_secs(6);
    for host in ["example.com","www.google.com","www.cloudflare.com"]{
        let Ok(addresses)=(host,443).to_socket_addrs()else{continue;};
        let Some(tcp)=addresses.into_iter().find_map(|addr| TcpStream::connect_timeout(&addr,timeout).ok())else{continue;};
        tcp.set_read_timeout(Some(timeout)).unwrap();
        tcp.set_write_timeout(Some(timeout)).unwrap();
        match SchannelStream::connect_alpn(host,tcp,&[b"h2",b"http/1.1"]){
            Ok(tls)=>{
                println!("{host} {} ALPN {:?}",tls.connection_info().protocol,String::from_utf8_lossy(tls.negotiated_protocol()));
                if tls.negotiated_protocol()==b"h2"{count+=1;}
            }
            Err(e)=>println!("{host} {e}"),
        }
    }
    assert!(count>0);
}
