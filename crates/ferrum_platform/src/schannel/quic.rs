//! Recordless client TLS from Schannel. Input is the ordered CRYPTO stream
//! of a single connection. Certificate validation is automatic and uses
//! exactly the same policy as HTTPS over TCP.
use super::*;
use crate::quic_crypto::{Flight, TrafficSecret, wipe};

const SECBUFFER_ALERT: u32 = 17;
const SECBUFFER_SEND_GENERIC_TLS_EXTENSION: u32 = 25;
const SECBUFFER_FLAGS: u32 = 27;
const SECBUFFER_TRAFFIC_SECRETS: u32 = 28;
const ISC_REQ_MESSAGES: u64 = 1 << 32;
const SEC_I_CONTINUE_NEEDED_MESSAGE_OK: i32 = 0x00090366;
const TLS_EXTENSION_OFFSET: usize = 10;

#[repr(C)]
struct Extension {
    kind: u16,
    handshake: u16,
    flags: u32,
    len: u16,
    data: [u8; 1024],
}
#[repr(C)]
struct OutputSecret {
    algorithm: [u16; 64],
    mode: [u16; 64],
    hash: [u16; 64],
    key_len: u16,
    iv_len: u16,
    first: u16,
    last: u16,
    kind: u32,
    len: u16,
    bytes: [u8; 64],
}
impl Drop for OutputSecret {
    fn drop(&mut self) {
        wipe(&mut self.bytes);
    }
}
fn name(data: &[u16]) -> String {
    String::from_utf16_lossy(&data[..data.iter().position(|&v| v == 0).unwrap_or(data.len())])
}
impl OutputSecret {
    fn convert(&self, complete: bool) -> io::Result<Option<TrafficSecret>> {
        if self.kind == 0 {
            return Ok(None);
        }
        if !matches!(self.kind, 1 | 2)
            || self.iv_len != 12
            || name(&self.algorithm) != "AES"
            || name(&self.mode) != "ChainingModeGCM"
            || !matches!(
                (self.key_len, self.len, name(&self.hash).as_str()),
                (16, 32, "SHA256") | (32, 48, "SHA384")
            )
        {
            return Err(io::Error::other("Unsupported TLS 1.3 cipher suite"));
        }
        Ok(Some(TrafficSecret {
            client: self.kind == 1,
            // At Finished, Schannel can emit the client handshake key a
            // second time for the output token, followed by both application
            // keys. MsgSequenceEnd identifies that outgoing handshake token.
            application: complete && self.last == 0,
            key_len: self.key_len as usize,
            material: self.bytes[..self.len as usize].to_vec(),
        }))
    }
}
fn buffer(kind: u32, data: &mut [u8]) -> SecBuffer {
    SecBuffer {
        cb_buffer: data.len() as u32,
        buffer_type: kind,
        pv_buffer: if data.is_empty() {
            null_mut()
        } else {
            data.as_mut_ptr().cast()
        },
    }
}
fn fixed<T>(kind: u32, b: &mut T) -> SecBuffer {
    SecBuffer {
        cb_buffer: size_of::<T>() as u32,
        buffer_type: kind,
        pv_buffer: std::ptr::from_mut(b).cast(),
    }
}
fn desc(buf: &mut [SecBuffer]) -> SecBufferDesc {
    SecBufferDesc {
        ul_version: SECBUFFER_VERSION,
        c_buffers: buf.len() as u32,
        p_buffers: buf.as_mut_ptr(),
    }
}

pub struct Handshake {
    cred: Arc<SharedCred>,
    ctx: SecHandle,
    host: Vec<u16>,
    initialized: bool,
    authenticated: bool,
}
impl Drop for Handshake {
    fn drop(&mut self) {
        // SAFETY: ctx is owned by this instance and released once; cred is refcounted.
        unsafe {
            if self.initialized {
                DeleteSecurityContext(&mut self.ctx);
            }
        }
    }
}

impl Handshake {
    pub fn start(host: &str, params: &[u8]) -> io::Result<(Self, Flight)> {
        if host.is_empty()
            || host.contains('\0')
            || !host.is_ascii()
            || host.len() > 255
            || params.len() > 1024
        {
            return Err(io::Error::other("Invalid TLS target or QUIC parameters"));
        }
        let mut tls = Self {
            cred: shared_credentials(super::TlsMode::Tls13Only, "")?,
            ctx: SecHandle::default(),
            host: host.encode_utf16().chain([0]).collect(),
            initialized: false,
            authenticated: false,
        };
        let first = tls.step(&[], Some(params))?;
        if first.messages.first() != Some(&1)
            || first.messages.len() < 4
            || !first
                .messages
                .windows(5)
                .any(|b| b == [0, 3, 2, b'h', b'3'])
        {
            return Err(io::Error::other("TLS for QUIC unavailable"));
        }
        Ok((tls, first))
    }
    pub fn advance(&mut self, input: &[u8]) -> io::Result<Flight> {
        if !self.initialized || self.authenticated || input.is_empty() || input.len() > 1024 * 1024
        {
            return Err(io::Error::other("Invalid TLS handshake state"));
        }
        self.step(input, None)
    }
    fn step(&mut self, input: &[u8], parameters: Option<&[u8]>) -> io::Result<Flight> {
        let first = parameters.is_some();
        let mut token = input.to_vec();
        let mut alpn = application_protocols(&[b"h3"])?;
        let mut flags = ISC_REQ_MESSAGES;
        let mut extension = Extension {
            kind: 57,
            handshake: 1,
            flags: 0,
            len: 0,
            data: [0; 1024],
        };
        let mut ib = Vec::with_capacity(5);
        if let Some(params) = parameters {
            extension.len = params.len() as u16;
            extension.data[..params.len()].copy_from_slice(params);
            let mut extra = fixed(SECBUFFER_SEND_GENERIC_TLS_EXTENSION, &mut extension);
            extra.cb_buffer = (TLS_EXTENSION_OFFSET + params.len()) as u32;
            ib.push(buffer(SECBUFFER_APPLICATION_PROTOCOLS, &mut alpn));
            ib.push(extra);
        } else {
            ib.push(buffer(SECBUFFER_TOKEN, &mut token));
            ib.push(buffer(SECBUFFER_EMPTY, &mut []));
        }
        ib.push(fixed(SECBUFFER_FLAGS, &mut flags));
        let mut messages = vec![0; 65536];
        let mut alert = [0; 256];
        // SAFETY: OutputSecret contains only integer fields, so zero is
        // a valid initial state for every member. Its layout follows sspi.h.
        let mut secrets: [OutputSecret; 4] = std::array::from_fn(|_| unsafe { std::mem::zeroed() });
        let mut ob = vec![
            buffer(SECBUFFER_TOKEN, &mut messages),
            buffer(SECBUFFER_ALERT, &mut alert),
        ];
        for s in &mut secrets {
            ob.push(fixed(SECBUFFER_TRAFFIC_SECRETS, s));
        }
        let mut attrs = 0;
        let mut expiry = SecurityInteger::default();
        let ctx = std::ptr::addr_of_mut!(self.ctx);
        let requested = ISC_REQ_SEQUENCE_DETECT
            | ISC_REQ_REPLAY_DETECT
            | ISC_REQ_CONFIDENTIALITY
            | ISC_REQ_EXTENDED_ERROR
            | ISC_REQ_STREAM;
        let mut cred = self.cred.raw();
        // SAFETY: SSPI borrows all storage for the duration of the call.
        // The target is NUL-terminated and cannot be overridden by the peer.
        let status = unsafe {
            InitializeSecurityContextW(
                &mut cred,
                if first { null_mut() } else { ctx },
                self.host.as_ptr(),
                requested,
                0,
                0,
                &mut desc(&mut ib),
                0,
                ctx,
                &mut desc(&mut ob),
                &mut attrs,
                &mut expiry,
            )
        };
        if status == SEC_E_INCOMPLETE_MESSAGE {
            return Ok(Flight::default());
        }
        if !matches!(
            status,
            SEC_I_CONTINUE_NEEDED | SEC_I_CONTINUE_NEEDED_MESSAGE_OK | SEC_E_OK
        ) {
            return Err(io::Error::other(format!(
                "Schannel QUIC handshake: {status:#x}"
            )));
        }
        self.initialized = true;
        let unused = ib
            .iter()
            .find(|b| b.buffer_type == SECBUFFER_EXTRA)
            .map_or(0, |b| b.cb_buffer as usize);
        let consumed = input
            .len()
            .checked_sub(unused)
            .ok_or_else(|| io::Error::other("Invalid unconsumed TLS length"))?;
        if ob[0].cb_buffer as usize > messages.len() {
            return Err(io::Error::other("Invalid TLS output length"));
        }
        messages.truncate(ob[0].cb_buffer as usize);
        let mut secrets_out = Vec::new();
        for record in &secrets {
            if let Some(s) = record.convert(status == SEC_E_OK)? {
                secrets_out.push(s);
            }
        }
        if status == SEC_E_OK {
            let mut result = ApplicationProtocol {
                status: 0,
                extension: 0,
                size: 0,
                id: [0; 255],
            };
            // SAFETY: result has the fixed SecPkgContext_ApplicationProtocol layout.
            let rc = unsafe {
                QueryContextAttributesW(
                    &mut self.ctx,
                    SECPKG_ATTR_APPLICATION_PROTOCOL,
                    std::ptr::addr_of_mut!(result).cast(),
                )
            };
            if rc != SEC_E_OK
                || result.status != SEC_NEGOTIATION_SUCCESS
                || result.extension != SEC_NEGOTIATION_EXT_ALPN
                || &result.id[..result.size as usize] != b"h3"
            {
                return Err(io::Error::other("HTTP/3 ALPN not authenticated"));
            }
            self.authenticated = true;
        }
        Ok(Flight {
            messages,
            secrets: secrets_out,
            authenticated: self.authenticated,
            consumed,
        })
    }
}

#[test]
fn quic_tls_offers_h3_and_transport_parameters() {
    assert_eq!(std::mem::offset_of!(OutputSecret, bytes), 398);
    assert_eq!(std::mem::offset_of!(Extension, data), TLS_EXTENSION_OFFSET);
    let parameters = [0x0f, 0x04, 0x11, 0x22, 0x33, 0x44, 0x0c, 0];
    let (_, flight) = Handshake::start("example.test", &parameters).unwrap();
    let m = &flight.messages;
    assert_eq!(m[0], 1);
    assert_eq!(
        m.len() - 4,
        u32::from_be_bytes([0, m[1], m[2], m[3]]) as usize
    );
    assert!(m.windows(9).any(|s| s == b"\x00\x10\x00\x05\x00\x03\x02h3"));
    assert!(
        m.windows(12)
            .any(|s| s[..4] == [0, 57, 0, 8] && s[4..] == parameters)
    );
    assert!(!flight.authenticated);
}
