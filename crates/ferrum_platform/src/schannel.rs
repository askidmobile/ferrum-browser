//! Native Windows x64 SSPI / Schannel TLS 1.2 & TLS 1.3 Client Stream.
#![allow(non_snake_case, non_camel_case_types)]
//!
//! Uses `secur32.dll` (`Microsoft Unified Security Protocol Provider`) to establish
//! real HTTPS connections with SNI and OS root certificate chain verification.

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ptr::{null, null_mut};

type DWORD = u32;
type SECURITY_STATUS = i32;

const SECPKG_CRED_OUTBOUND: DWORD = 0x0000_0002;
const SCHANNEL_CRED_VERSION: DWORD = 4;
const SCH_CRED_NO_DEFAULT_CREDS: DWORD = 0x0000_0010;
const SCH_CRED_AUTO_CRED_VALIDATION: DWORD = 0x0000_0020;
const SCH_CRED_IGNORE_NO_REVOCATION_CHECK: DWORD = 0x0000_0080;
const SCH_CRED_IGNORE_REVOCATION_OFFLINE: DWORD = 0x0000_0100;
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

const SECPKG_ATTR_STREAM_SIZES: DWORD = 4;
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

pub struct SchannelStream {
    tcp: TcpStream,
    cred: SecHandle,
    ctx: SecHandle,
    has_cred: bool,
    has_ctx: bool,
    sizes: SecPkgContextStreamSizes,
    conn_info: TlsConnectionInfo,
    enc_in: Vec<u8>,
    dec_out: Vec<u8>,
    dec_pos: usize,
    eof: bool,
    host_wide: Vec<u16>,
}

impl SchannelStream {
    pub fn connect(host: &str, tcp: TcpStream) -> io::Result<Self> {
        let pkg_name: Vec<u16> = "Microsoft Unified Security Protocol Provider\0"
            .encode_utf16()
            .collect();
        let host_wide: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();

        let base_flags = SCH_CRED_NO_DEFAULT_CREDS
            | SCH_CRED_AUTO_CRED_VALIDATION
            | SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
            | SCH_CRED_IGNORE_NO_REVOCATION_CHECK
            | SCH_CRED_IGNORE_REVOCATION_OFFLINE
            | SCH_USE_STRONG_CRYPTO;

        // Prefer explicit TLS 1.2 + TLS 1.3; fallback to TLS 1.2 if OS build rejects TLS 1.3 bit
        let proto_candidates = [
            SP_PROT_TLS1_2_CLIENT | SP_PROT_TLS1_3_CLIENT,
            SP_PROT_TLS1_2_CLIENT,
        ];

        let mut cred = SecHandle::default();
        let mut last_status = SEC_E_OK;
        for protos in proto_candidates {
            let schannel_cred = SchannelCred {
                dw_version: SCHANNEL_CRED_VERSION,
                c_creds: 0,
                pa_cred: null(),
                h_root_store: null_mut(),
                c_mappers: 0,
                aph_mappers: null_mut(),
                c_supported_algs: 0,
                palg_supported_algs: null(),
                grbit_enabled_protocols: protos,
                dw_minimum_cipher_strength: 128,
                dw_maximum_cipher_strength: 0,
                dw_session_lifespan: 0,
                dw_flags: base_flags,
                dw_cred_format: 0,
            };

            let mut expiry = SecurityInteger::default();
            last_status = unsafe {
                AcquireCredentialsHandleW(
                    null(),
                    pkg_name.as_ptr(),
                    SECPKG_CRED_OUTBOUND,
                    null(),
                    (&schannel_cred as *const SchannelCred).cast(),
                    null(),
                    null(),
                    &mut cred,
                    &mut expiry,
                )
            };
            if last_status == SEC_E_OK {
                break;
            }
        }

        if last_status != SEC_E_OK {
            return Err(io::Error::other(format!(
                "Schannel AcquireCredentialsHandleW failed: 0x{:08X}",
                last_status as u32
            )));
        }

        let mut stream = Self {
            tcp,
            cred,
            ctx: SecHandle::default(),
            has_cred: true,
            has_ctx: false,
            sizes: SecPkgContextStreamSizes::default(),
            conn_info: TlsConnectionInfo {
                protocol: String::from("TLS"),
                cipher_bits: 0,
            },
            enc_in: Vec::with_capacity(16 * 1024),
            dec_out: Vec::with_capacity(16 * 1024),
            dec_pos: 0,
            eof: false,
            host_wide,
        };

        stream.perform_handshake()?;
        Ok(stream)
    }

    pub fn connection_info(&self) -> &TlsConnectionInfo {
        &self.conn_info
    }

    fn perform_handshake(&mut self) -> io::Result<()> {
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

            let mut attrs: DWORD = 0;
            let mut expiry = SecurityInteger::default();

            let status = unsafe {
                InitializeSecurityContextW(
                    &mut self.cred,
                    if first { null_mut() } else { &mut self.ctx },
                    self.host_wide.as_ptr(),
                    flags,
                    0,
                    0,
                    if first && self.enc_in.is_empty() {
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
                if ci_status == SEC_E_OK {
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

            if self.enc_in.is_empty() {
                let mut scratch = [0u8; 16 * 1024];
                let n = self.tcp.read(&mut scratch)?;
                if n == 0 {
                    self.eof = true;
                    return Ok(0);
                }
                self.enc_in.extend_from_slice(&scratch[..n]);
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
                } else {
                    self.enc_in.clear();
                }
            } else {
                self.enc_in.clear();
            }

            match status {
                SEC_E_OK => {}
                SEC_I_CONTEXT_EXPIRED => {
                    self.eof = true;
                }
                SEC_I_RENEGOTIATE => {
                    self.perform_handshake()?;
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
            if self.has_cred {
                let _ = FreeCredentialsHandle(&mut self.cred);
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
}
