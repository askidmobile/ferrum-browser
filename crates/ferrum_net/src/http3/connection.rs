//! QUIC v1 client connection. One connected UDP socket per peer. The
//! application gets a writable connection only after certificate, ALPN and
//! transport parameters are authenticated. No 0-RTT or datagram migration.
use super::{
    crypto::{self, Keys},
    recovery::{Recovery, Space},
    streams::Stream,
    wire::*,
};
use crate::Url;
use ferrum_platform::{
    quic_crypto::{Flight, Handshake},
    secure_random,
};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

const MAX_TLS: u64 = 1024 * 1024;
const MAX_CID: u64 = 4;
fn err(e: io::Error) -> String {
    e.to_string()
}
fn random_id() -> Res<Vec<u8>> {
    let mut v = vec![0; 8];
    secure_random(&mut v).map_err(err)?;
    Ok(v)
}
pub(super) struct Connection {
    socket: UdpSocket,
    // One full receive buffer per socket. Windows reports an error for an
    // oversized datagram if the offered buffer is too small. Reusing it
    // avoids clearing 64 KiB for every normal ~1.4 KiB QUIC packet.
    datagram: Vec<u8>,
    original: Vec<u8>,
    source: Vec<u8>,
    dest: Vec<u8>,
    server_id: Option<Vec<u8>>,
    retry: Option<Vec<u8>>,
    token: Vec<u8>,
    spaces: [Space; 3],
    recovery: Recovery,
    tls: Option<Handshake>,
    hello: Vec<u8>,
    crypto_offset: [u64; 3],
    pub limits: Limits,
    parameters: bool,
    authenticated: bool,
    confirmed: bool,
    pub bits: usize,
    pub received: HashMap<u64, Stream>,
    cids: HashMap<u64, Vec<u8>>,
    active: u64,
    retired: u64,
    pub next_request: u64,
    pub max_send: HashMap<u64, u64>,
    pub sent: u64,
    // None marks a send half which was already reset by either side.
    pub send_offsets: HashMap<u64, Option<u64>>,
    stream_window: HashMap<u64, u64>,
    highest: u64,
    announced: u64,
    pub accepting: bool,
}

impl Connection {
    pub fn connect(
        url: &Url, port: u16, deadline: Instant, clock: &crate::timing::Clock,
        resolver: &crate::Resolver, key: &str, cancelled: impl Fn() -> bool,
    ) -> Res<Self> {
        if !url.is_https() || url.blocked_port() || port == 0 {
            return Err("QUIC requires a permitted HTTPS URL".into());
        }
        let host = url.host.trim_matches(['[', ']']);
        let addrs = resolver.resolve(key, host, port, deadline.saturating_duration_since(Instant::now()),
            clock, cancelled)?;
        let address = *addrs.first().ok_or("No QUIC endpoint")?;
        // QUIC establishes transport and TLS together (Fetch §2.6).
        clock.stamp(|t, at| {
            t.connect_start = Some(at);
            t.secure_start = Some(at);
        });
        let mut conn = Self::open(address, host)?;
        while !conn.authenticated {
            conn.progress(deadline)?;
        }
        conn.flush()?;
        clock.stamp(|t, at| t.connect_end = Some(at));
        Ok(conn)
    }
    fn open(addr: SocketAddr, host: &str) -> Res<Self> {
        let socket = UdpSocket::bind(if addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        })
        .map_err(err)?;
        socket.connect(addr).map_err(err)?;
        socket
            .set_read_timeout(Some(Duration::from_millis(12)))
            .map_err(err)?;
        let original = random_id()?;
        let source = random_id()?;
        let (tls, client) = Handshake::start(host, &offer(&source)).map_err(err)?;
        let mut conn = Self {
            socket,
            datagram: vec![0; 65536],
            original: original.clone(),
            source,
            dest: original,
            server_id: None,
            retry: None,
            token: Vec::new(),
            spaces: Default::default(),
            recovery: Default::default(),
            tls: Some(tls),
            hello: client.messages,
            crypto_offset: [0; 3],
            limits: Default::default(),
            parameters: false,
            authenticated: false,
            confirmed: false,
            bits: 0,
            received: HashMap::new(),
            cids: HashMap::new(),
            active: 0,
            retired: 0,
            next_request: 0,
            max_send: HashMap::new(),
            sent: 0,
            send_offsets: HashMap::new(),
            stream_window: HashMap::new(),
            highest: 0,
            announced: RECEIVE_WINDOW,
            accepting: true,
        };
        conn.initial()?;
        Ok(conn)
    }
    fn initial(&mut self) -> Res<()> {
        let (tx, rx) = crypto::initial(&self.dest).map_err(err)?;
        self.spaces[INITIAL].discard(&mut self.recovery);
        self.spaces[INITIAL].tx = Some(tx);
        self.spaces[INITIAL].rx = Some(rx);
        self.crypto_offset[INITIAL] = 0;
        self.crypto_send(INITIAL, &self.hello.clone());
        Ok(())
    }
    fn crypto_send(&mut self, space: usize, bytes: &[u8]) {
        for chunk in bytes.chunks(900) {
            let mut frame = values(&[6, self.crypto_offset[space], chunk.len() as u64]);
            frame.extend_from_slice(chunk);
            self.spaces[space].pending.push_back(frame);
            self.crypto_offset[space] += chunk.len() as u64;
        }
    }
    fn flight(&mut self, space: usize, response: Flight) -> Res<()> {
        for secret in response.secrets {
            let level = if secret.application { APP } else { HANDSHAKE };
            let slot = if secret.client {
                &mut self.spaces[level].tx
            } else {
                &mut self.spaces[level].rx
            };
            if slot.is_some() && !(level == HANDSHAKE && response.authenticated && secret.client) {
                return Err("Duplicate TLS traffic key".into());
            }
            self.bits = secret.key_len * 8;
            *slot = Some(Keys::from_secret(&secret).map_err(err)?);
        }
        if !response.messages.is_empty() {
            self.crypto_send(space, &response.messages);
        }
        if response.authenticated {
            if !self.parameters
                || space != HANDSHAKE
                || self.spaces[APP].tx.is_none()
                || self.spaces[APP].rx.is_none()
            {
                return Err("Incomplete QUIC handshake".into());
            }
            self.authenticated = true;
            self.tls = None;
        }
        Ok(())
    }
    fn crypto_receive(&mut self, space: usize, offset: u64, data: &[u8]) -> Res<()> {
        self.spaces[space]
            .crypto
            .insert(offset, data, false, MAX_TLS)?;
        if space == APP {
            // NewSessionTicket is not used, as early data is disabled.
            self.spaces[space].crypto.ready.clear();
            return Ok(());
        }
        loop {
            let ready = &self.spaces[space].crypto.ready;
            if ready.len() < 4 {
                break;
            }
            let n = u32::from_be_bytes([0, ready[1], ready[2], ready[3]]) as usize + 4;
            if n > MAX_TLS as usize {
                return Err("Oversized TLS handshake message".into());
            }
            if n > ready.len() {
                break;
            }
            if ready[0] == 8 && !self.parameters {
                self.limits = extensions(
                    &ready[4..n],
                    &self.original,
                    self.server_id.as_deref().ok_or(INVALID)?,
                    self.retry.as_deref(),
                )?;
                self.recovery.acks_ms = self.limits.max_delay;
                self.recovery.ack_exponent = self.limits.delay_exponent;
                self.parameters = true;
            }
            let Some(tls) = &mut self.tls else {
                return Err("Unexpected post-handshake TLS message".into());
            };
            let response = tls
                .advance(&ready[..n])
                .map_err(|e| format!("TLS message {}: {e}", ready[0]))?;
            if response.consumed != n {
                return Err(format!("TLS did not consume message {}", ready[0]));
            }
            self.spaces[space].crypto.ready.drain(..n);
            self.flight(space, response)?;
        }
        Ok(())
    }

    pub fn queued(&self) -> usize {
        self.spaces[APP].pending.len()
    }
    pub fn queue(&mut self, frame: Vec<u8>) {
        self.spaces[APP].pending.push_back(frame);
    }
    pub fn flush(&mut self) -> Res<()> {
        let now = Instant::now();
        if let Some(rx) = self.spaces[APP].rx.as_mut() {
            rx.expire(now);
        }
        self.recovery.tick(&mut self.spaces, now);
        for id in 0..3 {
            if id == APP && !self.authenticated {
                break;
            }
            while let Some(packet) = self.spaces[id].transmit(
                &mut self.recovery,
                id,
                &self.dest,
                &self.source,
                &self.token,
            )? {
                self.socket.send(&packet).map_err(err)?;
                if id == HANDSHAKE && self.spaces[INITIAL].tx.is_some() {
                    self.spaces[INITIAL].discard(&mut self.recovery);
                }
            }
        }
        Ok(())
    }
    pub fn progress(&mut self, deadline: Instant) -> Res<()> {
        if Instant::now() >= deadline {
            let phase = if self.authenticated {
                "response"
            } else if self.server_id.is_some() {
                "TLS"
            } else {
                "Initial"
            };
            return Err(format!("QUIC {phase} timed out"));
        }
        self.flush()?;
        let n = match self.socket.recv(&mut self.datagram) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(());
            }
            Err(e) => return Err(err(e)),
        };
        if n > MAX_DATAGRAM {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.datagram);
        let result = self.process_datagram(&bytes[..n]);
        self.datagram = bytes;
        result
    }

    fn process_datagram(&mut self, mut input: &[u8]) -> Res<()> {
        while !input.is_empty() {
            let start = input;
            let Ok(packet) = split_packet(&mut input, &self.source) else {
                break;
            };
            match packet {
                Packet::Retry { cid, token } => {
                    if self.server_id.is_some()
                        || self.retry.is_some()
                        || cid == self.original
                        || token.len() > 180
                        || !crypto::valid_retry(&self.original, start)
                    {
                        continue;
                    }
                    self.retry = Some(cid.to_vec());
                    self.dest = cid.to_vec();
                    self.token = token.to_vec();
                    self.initial()?;
                }
                Packet::Protected {
                    space,
                    cid,
                    data,
                    offset,
                } => {
                    if space != APP && self.server_id.as_ref().is_some_and(|s| s != cid) {
                        continue;
                    }
                    let state = &mut self.spaces[space];
                    let Some(rx) = &state.rx else {
                        continue;
                    };
                    let Ok((pn, plain, update)) = rx.unprotect(data, offset, state.expected) else {
                        continue;
                    };
                    if update {
                        if space != APP || !self.authenticated {
                            return Err(INVALID.into());
                        }
                        // Promote both traffic secrets before ACKing the packet.
                        let until = Instant::now() + self.recovery.old_key_lifetime();
                        state
                            .rx
                            .as_mut()
                            .ok_or(INVALID)?
                            .advance(pn, Some(until))
                            .map_err(err)?;
                        state
                            .tx
                            .as_mut()
                            .ok_or(INVALID)?
                            .advance(state.next, None)
                            .map_err(err)?;
                    }
                    if !state.note(pn) {
                        continue;
                    }
                    if space == INITIAL && self.server_id.is_none() {
                        self.server_id = Some(cid.to_vec());
                        self.dest = cid.to_vec();
                        self.cids.insert(0, cid.to_vec());
                    }
                    self.parse_frames(space, &plain)?;
                    if self.queued() > 4096 {
                        return Err("Excessive QUIC output queue".into());
                    }
                }
            }
        }
        Ok(())
    }
    fn new_id(&mut self, input: &mut &[u8]) -> Res<()> {
        let sequence = get(input)?;
        let prior = get(input)?;
        let n = take(input, 1)?[0] as usize;
        if prior > sequence || !(1..=20).contains(&n) || self.dest.is_empty() {
            return Err("Invalid NEW_CONNECTION_ID".into());
        }
        let id = take(input, n)?;
        take(input, 16)?;
        if sequence < self.retired {
            return Ok(());
        }
        if self.cids.get(&sequence).is_some_and(|cid| cid != id) {
            return Err("Changed connection identifier".into());
        }
        self.cids.insert(sequence, id.to_vec());
        if prior > self.retired {
            let old = self
                .cids
                .keys()
                .copied()
                .filter(|&s| s < prior)
                .collect::<Vec<_>>();
            for s in old {
                self.cids.remove(&s);
                self.queue(values(&[0x19, s]));
            }
            self.retired = prior;
            if self.active < prior {
                self.active = sequence;
                self.dest = id.to_vec();
            }
        }
        if self.cids.len() > MAX_CID as usize {
            return Err("Too many QUIC connection IDs".into());
        }
        Ok(())
    }

    fn parse_frames(&mut self, space: usize, mut input: &[u8]) -> Res<()> {
        if input.is_empty() {
            return Err(INVALID.into());
        }
        let mut eliciting = false;
        while !input.is_empty() {
            let before = input.len();
            let kind = get(&mut input)?;
            if before - input.len() != 1 || (space != APP && !matches!(kind, 0..=3 | 6 | 0x1c)) {
                return Err("Invalid QUIC frame in packet number space".into());
            }
            if !matches!(kind, 0 | 2 | 3 | 0x1c | 0x1d) {
                eliciting = true;
            }
            match kind {
                0 | 1 => {}
                2 | 3 => self.spaces[space].on_ack(
                    &mut self.recovery,
                    &mut input,
                    kind == 3,
                    space == APP,
                )?,
                4 => {
                    let id = get(&mut input)?;
                    let code = get(&mut input)?;
                    let size = get(&mut input)?;
                    let uni = id % 4 == 3;
                    if !(uni && id / 4 < MAX_CONTROL || id % 4 == 0 && id < self.next_request) {
                        return Err("Invalid RESET_STREAM".into());
                    }
                    let limit = *self.stream_window.entry(id).or_insert(if uni {
                        CONTROL_WINDOW
                    } else {
                        STREAM_WINDOW
                    });
                    let added = self
                        .received
                        .entry(id)
                        .or_default()
                        .reset(code, size, limit)?;
                    self.account(added)?;
                }
                5 => {
                    let id = get(&mut input)?;
                    let code = get(&mut input)?;
                    if id % 4 != 0 || id >= self.next_request {
                        return Err("Invalid STOP_SENDING on closed or critical stream".into());
                    }
                    // STOP_SENDING shuts down only the request half. A complete
                    // HTTP response on the same stream remains usable.
                    self.stop_upload(id, code);
                }
                6 => {
                    let off = get(&mut input)?;
                    self.crypto_receive(space, off, block(&mut input)?)?;
                }
                7 => {
                    if block(&mut input)?.is_empty() {
                        return Err(INVALID.into());
                    }
                }
                8..=15 => {
                    let id = get(&mut input)?;
                    let offset = if kind & 4 != 0 { get(&mut input)? } else { 0 };
                    let bytes = if kind & 2 != 0 {
                        block(&mut input)?
                    } else {
                        std::mem::take(&mut input)
                    };
                    self.stream(id, offset, bytes, kind & 1 != 0)?;
                }
                0x10 => self.limits.connection = self.limits.connection.max(get(&mut input)?),
                0x11 => {
                    let id = get(&mut input)?;
                    let n = get(&mut input)?;
                    if !(id % 4 == 0 && id < self.next_request || matches!(id, 2 | 6 | 10)) {
                        return Err(INVALID.into());
                    }
                    let entry = self.max_send.entry(id).or_default();
                    *entry = (*entry).max(n);
                }
                0x12 | 0x13 => {
                    let n = get(&mut input)?;
                    if n > 1 << 60 {
                        return Err(INVALID.into());
                    }
                    let count = if kind == 0x12 {
                        &mut self.limits.count
                    } else {
                        &mut self.limits.uni_count
                    };
                    *count = (*count).max(n);
                }
                0x14 | 0x16 | 0x17 => {
                    get(&mut input)?;
                }
                0x15 => {
                    get(&mut input)?;
                    get(&mut input)?;
                }
                0x18 => self.new_id(&mut input)?,
                0x1a => {
                    let mut response = vec![0x1b];
                    response.extend_from_slice(take(&mut input, 8)?);
                    self.queue(response);
                }
                0x1b => {
                    take(&mut input, 8)?;
                }
                0x1c | 0x1d => {
                    let code = get(&mut input)?;
                    if kind == 0x1c {
                        get(&mut input)?;
                    }
                    block(&mut input)?;
                    return Err(format!("QUIC peer closed connection ({code:#x})"));
                }
                0x1e => {
                    if !self.authenticated {
                        return Err(INVALID.into());
                    }
                    self.confirmed = true;
                    self.spaces[HANDSHAKE].discard(&mut self.recovery);
                }
                _ => return Err(format!("Unsupported QUIC frame {kind:#x}")),
            }
        }
        if eliciting {
            self.spaces[space].acknowledge(space != APP);
        }
        Ok(())
    }

    fn stream(&mut self, id: u64, offset: u64, data: &[u8], fin: bool) -> Res<()> {
        let uni = id % 4 == 3;
        if !(uni && id / 4 < MAX_CONTROL || id % 4 == 0 && id < self.next_request) {
            return Err("Unexpected QUIC stream ID".into());
        }
        let limit = self.stream_window.entry(id).or_insert(if uni {
            CONTROL_WINDOW
        } else {
            STREAM_WINDOW
        });
        let stream = self.received.entry(id).or_default();
        let added = stream.insert(offset, data, fin, *limit)?;
        if !uni
            && stream.received + STREAM_WINDOW / 2 > *limit
            && !stream.done()
            && stream.reset.is_none()
        {
            *limit = stream.received + STREAM_WINDOW;
            self.spaces[APP]
                .pending
                .push_back(values(&[0x11, id, *limit]));
        }
        self.account(added)
    }
    fn account(&mut self, added: u64) -> Res<()> {
        if self.highest + added > self.announced {
            return Err("QUIC connection flow limit".into());
        }
        self.highest += added;
        if self.highest + RECEIVE_WINDOW / 2 > self.announced {
            self.announced += RECEIVE_WINDOW / 2;
            self.queue(values(&[0x10, self.announced]));
        }
        Ok(())
    }

    pub fn stop_upload(&mut self, id: u64, code: u64) {
        if let Some(size) = self.send_offsets.entry(id).or_insert(Some(0)).take() {
            self.spaces[APP].retire_stream(id);
            self.queue(values(&[4, id, code, size]));
        }
    }
    pub fn cancel(&mut self, id: u64, code: u64) {
        let stream = self.received.entry(id).or_default();
        let ask = stream.reset.is_none() && !stream.done();
        stream.discard();
        if ask {
            self.queue(values(&[5, id, code]));
        }
        self.stop_upload(id, code);
    }
    pub fn close(&mut self) {
        if self.authenticated
            && let Some(tx) = &self.spaces[APP].tx
        {
            let mut close = values(&[0x1d, 0x100, 0]); // H3_NO_ERROR
            if let Ok(h) = header(APP, &self.dest, &self.source, &[], &mut close)
                && let Ok(packet) = tx.protect(h, self.spaces[APP].next, &close)
            {
                self.spaces[APP].next += 1;
                let _ = self.socket.send(&packet);
            }
        }
        self.authenticated = false;
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

#[test]
#[ignore = "Live QUIC handshake requires outbound UDP/443 and Windows TLS 1.3"]
fn live_quic_handshake() {
    let url = Url::parse("https://www.google.com/").unwrap();
    let mut conn = Connection::connect(&url, 443, Instant::now() + Duration::from_secs(6),
        &Default::default(), &Default::default(), &url.origin(), || false).unwrap();
    println!("{} h3, TLS 1.3 AES-{}-GCM", url.host, conn.bits);
    assert!(conn.authenticated);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !conn.confirmed {
        conn.progress(deadline).unwrap();
    }
}
