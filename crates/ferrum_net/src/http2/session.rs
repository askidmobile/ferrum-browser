//! A single owner reads and writes one negotiated connection. HPACK and
//! the connection window are shared by streams, response bytes are not.
use super::{Job, MAX_ACTIVE, PEER_STREAMS_UNLIMITED, PEER_STREAMS_UNKNOWN, hpack};
use crate::{
    HttpVersion,
    http::MAX_RESPONSE_BODY_BYTES,
    http1::{self, Fields, Head, MAX_HEADER_BYTES},
    is_valid_header_name, is_valid_header_value,
    transport::Stream,
};
use ferrum_platform::{SocketWaiter, WaitResult};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Maximum concurrent idempotent bodyless streams allowed before the server's
/// initial SETTINGS frame arrives (RFC 9113 §3.4 allows immediate HEADERS).
const INITIAL_PRE_SETTINGS_STREAMS: usize = 6;

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const PRIORITY: u8 = 2;
const RST: u8 = 3;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW: u8 = 8;
const CONT: u8 = 9;
const END: u8 = 1;
const ACK: u8 = 1;
const BLOCK_END: u8 = 4;
const PADDED: u8 = 8;
const HAS_PRIORITY: u8 = 32;
const FRAME: usize = 16384;
const MAX_WINDOW: i64 = 0x7fff_ffff;
const STREAM_WINDOW: u32 = 2 * 1024 * 1024;
const CONN_WINDOW: u32 = 8 * 1024 * 1024;
const MAX_BUFFERED: usize = 128 * 1024 * 1024;
// Reuse an established connection across short pauses in browsing.
// An incomplete handshake or a peer refusing all streams gets no extension.
const IDLE_LIMIT: Duration = Duration::from_secs(45);
// Probe pooled connections that have been silent >=10s with an HTTP/2 PING so
// NAT/firewall-dropped sockets fail fast and retry instead of hanging 15,000 ms.
const IDLE_PING_THRESHOLD: Duration = Duration::from_secs(10);
const PING_ACK_TIMEOUT: Duration = Duration::from_millis(1500);

fn frame(out: &mut Vec<u8>, kind: u8, flags: u8, id: u32, payload: &[u8]) {
    debug_assert!(payload.len() <= FRAME);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(payload);
}
fn uint(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes[..4].try_into().unwrap())
}
fn stream_id(bytes: &[u8]) -> u32 {
    uint(bytes) & 0x7fff_ffff
}

fn preface() -> Vec<u8> {
    let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    let mut settings = Vec::new();
    for (id, value) in [
        (2u16, 0u32),
        (4, STREAM_WINDOW),
        (6, MAX_HEADER_BYTES as u32),
    ] {
        settings.extend_from_slice(&id.to_be_bytes());
        settings.extend_from_slice(&value.to_be_bytes());
    }
    frame(&mut out, SETTINGS, 0, 0, &settings);
    frame(&mut out, WINDOW, 0, 0, &(CONN_WINDOW - 65535).to_be_bytes());
    out
}

struct Response {
    job: Job,
    sent: usize,
    window: i64,
    received: u32,
    interim: usize,
    head: Option<Head>,
    len: Option<u64>,
    raw: Vec<u8>,
}
struct Block {
    id: u32,
    ended: bool,
    data: Vec<u8>,
}
struct Session {
    next: u32,
    max_streams: usize,
    initial: i64,
    window: i64,
    received: u32,
    buffered: usize,
    pending: Option<Block>,
    waiting: Option<Job>,
    decoder: hpack::Decoder,
    streams: BTreeMap<u32, Response>,
    out: Vec<u8>,
    settings: bool,
    draining: bool,
    timeout: Duration,
}
impl Session {
    fn idle_limit(&self) -> Duration {
        if self.settings && !self.draining && self.max_streams > 0 && self.pending.is_none() {
            IDLE_LIMIT
        } else {
            self.timeout.min(Duration::from_secs(15))
        }
    }

    fn new(timeout: Duration) -> Self {
        Self {
            next: 1,
            max_streams: MAX_ACTIVE,
            initial: 65535,
            window: 65535,
            received: 0,
            buffered: 0,
            pending: None,
            waiting: None,
            decoder: hpack::Decoder::default(),
            streams: BTreeMap::new(),
            out: preface(),
            settings: false,
            draining: false,
            timeout,
        }
    }
    fn start(&mut self, mut job: Job) {
        job.tx.request();
        let id = self.next;
        self.next += 2;
        let mut pieces = job.headers.chunks(FRAME).peekable();
        let mut first = true;
        while let Some(bytes) = pieces.next() {
            let kind = if first { HEADERS } else { CONT };
            let mut flags = if pieces.peek().is_none() {
                BLOCK_END
            } else {
                0
            };
            if first && job.payload.is_empty() {
                flags |= END;
            }
            frame(&mut self.out, kind, flags, id, bytes);
            first = false;
        }
        job.headers = Vec::new();
        self.streams.insert(
            id,
            Response {
                job,
                sent: 0,
                window: self.initial,
                received: 0,
                interim: 0,
                head: None,
                len: None,
                raw: Vec::new(),
            },
        );
    }

    fn has_writable_body(&self) -> bool {
        self.window > 0
            && self
                .streams
                .values()
                .any(|r| r.sent < r.job.payload.len() && r.window > 0)
    }

    fn pre_settings_allows(&self, job: &Job) -> bool {
        if self.streams.is_empty() {
            return true;
        }
        self.streams.len() < INITIAL_PRE_SETTINGS_STREAMS
            && job.payload.is_empty()
            && matches!(job.method.as_str(), "GET" | "HEAD")
    }

    fn write_bodies(&mut self) {
        while self.window > 0 && self.out.len() < 512 * 1024 {
            let mut progress = false;
            for (&id, r) in &mut self.streams {
                let left = r.job.payload.len() - r.sent;
                if left == 0 || r.window <= 0 || self.window <= 0 {
                    continue;
                }
                let len = left.min(FRAME).min(self.window.min(r.window) as usize);
                frame(
                    &mut self.out,
                    DATA,
                    if len == left { END } else { 0 },
                    id,
                    &r.job.payload[r.sent..r.sent + len],
                );
                r.sent += len;
                self.window -= len as i64;
                r.window -= len as i64;
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    fn remove(&mut self, id: u32) -> Option<Response> {
        let r = self.streams.remove(&id)?;
        self.buffered -= r.raw.len();
        Some(r)
    }

    fn reject_with(&mut self, id: u32, reason: &str, reset: Option<u32>, retryable_if_unheaded: bool) {
        if let Some(r) = self.remove(id) {
            if let Some(code) = reset {
                frame(&mut self.out, RST, 0, id, &code.to_be_bytes());
            }
            if retryable_if_unheaded && r.head.is_none() {
                r.job.retryable(reason);
            } else {
                r.job.fail(reason);
            }
        }
    }

    fn reject(&mut self, id: u32, reason: &str, reset: Option<u32>) {
        self.reject_with(id, reason, reset, false);
    }

    fn finish(&mut self, id: u32) {
        let Some(r) = self.remove(id) else {
            return;
        };
        let Some(head) = r.head else {
            r.job.fail("Missing final HTTP/2 headers");
            return;
        };
        if r.len.is_some_and(|n| n != r.raw.len() as u64) {
            r.job.fail("Incomplete HTTP/2 body");
            return;
        }
        if r.sent < r.job.payload.len() {
            frame(&mut self.out, RST, 0, id, &0u32.to_be_bytes());
        }
        r.job.tx.send(Ok((head, r.raw)));
    }

    fn settings(
        &mut self,
        flags: u8,
        payload: &[u8],
        peer_max_streams: Option<&AtomicUsize>,
    ) -> Result<(), String> {
        if flags & ACK != 0 {
            if !payload.is_empty() || !self.settings {
                return Err("Invalid HTTP/2 settings ACK".into());
            }
            return Ok(());
        }
        if payload.len() % 6 != 0 {
            return Err("Invalid HTTP/2 settings length".into());
        }
        let mut saw_max_streams = false;
        for pair in payload.chunks_exact(6) {
            let n = uint(&pair[2..]);
            match u16::from_be_bytes([pair[0], pair[1]]) {
                2 if n > 1 => return Err("Invalid HTTP/2 push setting".into()),
                3 => {
                    saw_max_streams = true;
                    self.max_streams = (n as usize).min(MAX_ACTIVE);
                    if let Some(shared) = peer_max_streams {
                        shared.store(
                            (n as usize).min(PEER_STREAMS_UNLIMITED),
                            Ordering::Release,
                        );
                    }
                }
                4 => {
                    if i64::from(n) > MAX_WINDOW {
                        return Err("Invalid initial window".into());
                    }
                    let change = i64::from(n) - self.initial;
                    for s in self.streams.values_mut() {
                        s.window += change;
                        if s.window > MAX_WINDOW {
                            return Err("Stream window overflow".into());
                        }
                    }
                    self.initial = i64::from(n);
                }
                5 if !(16384..=16777215).contains(&n) => {
                    return Err("Invalid frame size setting".into());
                }
                _ => {}
            }
        }
        if !saw_max_streams && let Some(shared) = peer_max_streams {
            let _ = shared.compare_exchange(
                PEER_STREAMS_UNKNOWN,
                PEER_STREAMS_UNLIMITED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        self.settings = true;
        frame(&mut self.out, SETTINGS, ACK, 0, &[]);
        Ok(())
    }

    fn window(&mut self, id: u32, payload: &[u8]) -> Result<(), String> {
        if payload.len() != 4 {
            return Err("Invalid WINDOW_UPDATE".into());
        }
        let change = i64::from(stream_id(payload));
        if id == 0 {
            if change == 0 || self.window + change > MAX_WINDOW {
                return Err("HTTP/2 connection window overflow".into());
            }
            self.window += change;
        } else if let Some(r) = self.streams.get_mut(&id) {
            if change == 0 || r.window + change > MAX_WINDOW {
                self.reject(id, "HTTP/2 stream window overflow", Some(3));
            } else {
                r.window += change;
            }
        }
        Ok(())
    }

    fn recv_data(&mut self, id: u32, flags: u8, payload: &[u8]) -> Result<(), String> {
        let data = without_padding(flags, payload)?;
        self.received += payload.len() as u32;
        if self.received >= 128 * 1024 {
            frame(&mut self.out, WINDOW, 0, 0, &self.received.to_be_bytes());
            self.received = 0;
        }
        let Some(r) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        r.received += payload.len() as u32;
        if r.received >= 64 * 1024 && flags & END == 0 {
            frame(&mut self.out, WINDOW, 0, id, &r.received.to_be_bytes());
            r.received = 0;
        }
        let size = r.raw.len() + data.len();
        if r.head.is_none() || r.len.is_some_and(|n| size as u64 > n) {
            self.reject(id, "Unexpected HTTP/2 response data", Some(1));
        } else if size > MAX_RESPONSE_BODY_BYTES || self.buffered + data.len() > MAX_BUFFERED {
            self.reject(id, "HTTP/2 response limit", Some(8));
        } else {
            r.raw.extend_from_slice(data);
            r.job.tx.data(&r.raw);
            self.buffered += data.len();
            if flags & END != 0 {
                self.finish(id);
            }
        }
        Ok(())
    }

    fn headers(&mut self, kind: u8, id: u32, flags: u8, payload: &[u8]) -> Result<(), String> {
        let mut block = if kind == HEADERS {
            Block {
                id,
                ended: flags & END != 0,
                data: Vec::new(),
            }
        } else {
            self.pending.take().ok_or("Unexpected CONTINUATION frame")?
        };
        let part = if kind == HEADERS {
            let fields = without_padding(flags, payload)?;
            if flags & HAS_PRIORITY != 0 {
                if fields.len() < 5 || stream_id(fields) == id {
                    return Err("Invalid header priority".into());
                }
                &fields[5..]
            } else {
                fields
            }
        } else {
            payload
        };
        if block.data.len() + part.len() > MAX_HEADER_BYTES {
            return Err("Compressed field section too large".into());
        }
        block.data.extend_from_slice(part);
        if flags & BLOCK_END == 0 {
            self.pending = Some(block);
            return Ok(());
        }
        // Even a recently reset stream may have changed the connection's
        // compression state. Always decode before looking up the stream.
        let fields = self.decoder.decode(&block.data)?;
        let Some(r) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        let trailers = r.head.is_some();
        let parsed = validate_fields(fields, trailers);
        match parsed {
            Err(e) => self.reject(id, e, Some(1)),
            Ok(None) if !block.ended => self.reject(id, "Unterminated HTTP/2 trailers", Some(1)),
            Ok(None) => self.finish(id),
            Ok(Some(head)) if head.status < 200 => {
                r.interim += 1;
                if r.interim > 16 || block.ended {
                    self.reject(id, "Invalid interim HTTP/2 response", Some(1));
                }
            }
            Ok(Some(head)) => {
                let len = if head.bodyless(&r.job.method) {
                    Some(0)
                } else {
                    http1::content_length(&head.fields).map_err(|e| e.to_string())?
                };
                if len.is_some_and(|n| n > MAX_RESPONSE_BODY_BYTES as u64) {
                    self.reject(id, "HTTP/2 Content-Length exceeds safety cap", Some(8));
                } else {
                    r.len = len;
                    r.job.tx.headers(&head, &r.job.method, None);
                    r.head = Some(head);
                    if block.ended {
                        self.finish(id);
                    }
                }
            }
        }
        Ok(())
    }

    fn handle(
        &mut self,
        kind: u8,
        flags: u8,
        id: u32,
        data: &[u8],
        peer_max_streams: Option<&AtomicUsize>,
    ) -> Result<(), String> {
        if !self.settings && kind != SETTINGS {
            return Err("Missing server SETTINGS preface".into());
        }
        if let Some(block) = &self.pending
            && (kind != CONT || block.id != id)
        {
            return Err("Interleaved HTTP/2 header block".into());
        }
        if matches!(kind, DATA | HEADERS | PRIORITY | RST | CONT) && id == 0
            || matches!(kind, SETTINGS | PING | GOAWAY) && id != 0
            || matches!(kind, DATA | HEADERS | RST | WINDOW | CONT)
                && id != 0
                && (id >= self.next || id % 2 == 0)
        {
            return Err("Invalid HTTP/2 stream identifier".into());
        }
        if let Some(r) = self.streams.get_mut(&id)
            && matches!(kind, HEADERS | CONT | DATA)
            && !data.is_empty()
        {
            r.job.deadline = Instant::now() + self.timeout;
        }
        match kind {
            DATA => self.recv_data(id, flags, data)?,
            HEADERS | CONT => self.headers(kind, id, flags, data)?,
            SETTINGS => self.settings(flags, data, peer_max_streams)?,
            PRIORITY if data.len() != 5 || stream_id(data) == id => {
                return Err("Invalid PRIORITY".into());
            }
            PUSH_PROMISE => return Err("Unexpected server push".into()),
            RST => {
                if data.len() != 4 {
                    return Err("Invalid RST_STREAM".into());
                }
                let code = uint(data);
                if code == 7 && self.streams.get(&id).is_some_and(|r| r.head.is_some()) {
                    self.reject(id, "HTTP/2 refusal after response headers", None);
                } else if code == 7 {
                    self.reject_with(id, "HTTP/2 stream reset (7)", None, true);
                } else {
                    self.reject(id, &format!("HTTP/2 stream reset ({code})"), None);
                }
            }
            WINDOW => self.window(id, data)?,
            PING => {
                if data.len() != 8 {
                    return Err("Invalid PING".into());
                }
                if flags & ACK == 0 {
                    frame(&mut self.out, PING, ACK, 0, data);
                }
            }
            GOAWAY => {
                if data.len() < 8 {
                    return Err("Invalid GOAWAY".into());
                }
                self.draining = true;
                let last = stream_id(data);
                let refused = self
                    .streams
                    .keys()
                    .copied()
                    .filter(|&id| id > last)
                    .collect::<Vec<_>>();
                for id in refused {
                    if self.streams.get(&id).is_some_and(|r| r.head.is_some()) {
                        self.reject(id, "HTTP/2 GOAWAY after response headers", None);
                    } else {
                        self.reject_with(id, "HTTP/2 connection draining", None, true);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn parse(
        &mut self,
        buf: &mut Vec<u8>,
        peer_max_streams: Option<&AtomicUsize>,
    ) -> Result<(), String> {
        let mut offset = 0;
        while buf.len() - offset >= 9 {
            let header = &buf[offset..offset + 9];
            let len = (uint(header) >> 8) as usize;
            if len > FRAME {
                return Err("HTTP/2 frame size limit".into());
            }
            if buf.len() - offset < 9 + len {
                break;
            }
            self.handle(
                header[3],
                header[4],
                stream_id(&header[5..]),
                &buf[offset + 9..offset + 9 + len],
                peer_max_streams,
            )?;
            offset += 9 + len;
        }
        buf.drain(..offset);
        Ok(())
    }

    fn run(
        &mut self,
        stream: &mut Stream,
        jobs: &mpsc::Receiver<Job>,
        waiter: &mut SocketWaiter,
        open: &AtomicBool,
        peer_max_streams: &AtomicUsize,
    ) -> Result<(), String> {
        let mut data = [0; 32768];
        let mut input = Vec::new();
        let mut last_use = Instant::now();
        let mut last_rx = last_use;
        let mut ping_deadline: Option<Instant> = None;
        let mut ping_seq: u64 = 1;
        let mut first = true;
        loop {
            let now = Instant::now();
            if self.draining {
                open.store(false, Ordering::Release);
            }
            if ping_deadline.is_some_and(|dl| now >= dl) {
                open.store(false, Ordering::Release);
                return Err("HTTP/2 idle connection unresponsive".into());
            }
            let expired = self
                .streams
                .iter()
                .filter(|(_, r)| now >= r.job.deadline || r.job.tx.abandoned())
                .map(|(&id, _)| id)
                .collect::<Vec<_>>();
            for id in expired {
                self.reject(id, "HTTP/2 stream timed out", Some(8));
            }
            // Clear the wake signal BEFORE draining `jobs` so a job enqueued
            // concurrently after `try_recv()` leaves the event latched.
            waiter.clear_wake();
            // Per RFC 9113 §3.4, send initial HEADERS immediately after client
            // preface + SETTINGS without waiting +1 RTT for server SETTINGS.
            let stream_limit = if self.settings {
                self.max_streams
            } else {
                INITIAL_PRE_SETTINGS_STREAMS
            };
            while !self.draining
                && self.streams.len() < stream_limit
                && self.out.len() < MAX_HEADER_BYTES
            {
                let next = if let Some(job) = self.waiting.take() {
                    Ok(job)
                } else {
                    jobs.try_recv()
                };
                match next {
                    Ok(job) if job.tx.abandoned() => continue,
                    Ok(job) if job.deadline <= now => job.fail("HTTP/2 queue timeout"),
                    Ok(job) => {
                        if !self.settings && !self.pre_settings_allows(&job) {
                            self.waiting = Some(job);
                            break;
                        }
                        self.start(job);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.draining = true;
                        break;
                    }
                }
            }
            if self.streams.is_empty() {
                if !first && (self.draining || last_use.elapsed() >= self.idle_limit()) {
                    return Ok(());
                }
            } else {
                if self.settings
                    && ping_deadline.is_none()
                    && now.saturating_duration_since(last_rx) >= IDLE_PING_THRESHOLD
                {
                    let token = ping_seq.to_be_bytes();
                    ping_seq = ping_seq.wrapping_add(1);
                    frame(&mut self.out, PING, 0, 0, &token);
                    ping_deadline = Some(now + self.timeout.min(PING_ACK_TIMEOUT));
                }
                last_use = now;
            }
            self.write_bodies();
            if !self.out.is_empty() {
                stream
                    .write_all(&self.out)
                    .and_then(|_| stream.flush())
                    .map_err(|e| format!("HTTP/2 write: {e}"))?;
                self.out.clear();
                for r in self.streams.values_mut() {
                    r.job.tx.upload(r.sent)
                }
            }
            first = false;
            let more_upload = self.has_writable_body();

            let can_accept_jobs = !self.draining
                && self.waiting.is_none()
                && self.streams.len() < stream_limit
                && self.out.len() < MAX_HEADER_BYTES;
            let wait_timeout = if !self.streams.is_empty() {
                let mut nearest = self
                    .streams
                    .values()
                    .map(|r| r.job.deadline.saturating_duration_since(now))
                    .min()
                    .unwrap_or(Duration::from_millis(50));
                if let Some(pdl) = ping_deadline {
                    nearest = nearest.min(pdl.saturating_duration_since(now));
                }
                nearest
                    .min(Duration::from_millis(50))
                    .max(Duration::from_millis(1))
            } else {
                let idle_rem = self.idle_limit().saturating_sub(last_use.elapsed());
                if idle_rem.is_zero() {
                    return Ok(());
                }
                idle_rem
                    .min(Duration::from_millis(250))
                    .max(Duration::from_millis(1))
            };

            // Between bounded upload batches, poll the socket non-blocking without
            // sleeping so early responses (e.g. 413), RST_STREAM, GOAWAY, or sibling
            // stream frames are serviced immediately even with large peer windows.
            let should_read = if stream.has_buffered_data() || more_upload {
                true
            } else {
                match waiter
                    .wait(stream.tcp_ref(), can_accept_jobs, wait_timeout)
                    .map_err(|e| format!("HTTP/2 wait: {e}"))?
                {
                    WaitResult::Readable => true,
                    WaitResult::Woken | WaitResult::TimedOut => false,
                }
            };
            if should_read {
                stream
                    .set_nonblocking(true)
                    .map_err(|e| format!("HTTP/2 socket: {e}"))?;
                let mut read_err = None;
                for _ in 0..32 {
                    match stream.read(&mut data) {
                        Ok(0) => {
                            read_err = Some("HTTP/2 connection closed".to_string());
                            break;
                        }
                        Ok(n) => {
                            last_rx = Instant::now();
                            ping_deadline = None;
                            input.extend_from_slice(&data[..n]);
                            if let Err(e) = self.parse(&mut input, Some(peer_max_streams)) {
                                read_err = Some(e);
                                break;
                            }
                            if self.out.len() >= 64 * 1024 {
                                break;
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::Interrupted
                            ) =>
                        {
                            break;
                        }
                        Err(e) => {
                            read_err = Some(format!("HTTP/2 read: {e}"));
                            break;
                        }
                    }
                }
                let _ = stream.set_nonblocking(false);
                if let Some(err) = read_err {
                    return Err(err);
                }
            }
        }
    }
}

fn without_padding(flags: u8, bytes: &[u8]) -> Result<&[u8], String> {
    if flags & PADDED == 0 {
        return Ok(bytes);
    }
    let (&pad, rest) = bytes.split_first().ok_or("Missing HTTP/2 pad length")?;
    let size = rest
        .len()
        .checked_sub(pad as usize)
        .ok_or("Invalid HTTP/2 padding")?;
    Ok(&rest[..size])
}

#[test]
fn only_an_established_usable_session_gets_the_longer_idle_budget() {
    let timeout = Duration::from_secs(5);
    let mut session = Session::new(timeout);
    assert_eq!(session.idle_limit(), timeout);
    session.settings(0, &[], None).unwrap();
    assert!(session.idle_limit() > Duration::from_secs(17));
    assert!(session.idle_limit() <= Duration::from_secs(60));
    session.settings(0, &[0, 3, 0, 0, 0, 0], None).unwrap();
    assert_eq!(session.idle_limit(), timeout);
}

pub(crate) fn validate_fields(
    mut fields: Fields,
    trailers: bool,
) -> Result<Option<Head>, &'static str> {
    let status = if !trailers {
        let Some((k, v)) = fields.first() else {
            return Err("Missing :status");
        };
        let status = v.parse::<u16>().map_err(|_| "Invalid :status")?;
        if k != ":status" || v.len() != 3 || !(100..600).contains(&status) || status == 101 {
            return Err("Invalid :status");
        }
        fields.remove(0);
        status
    } else {
        0
    };
    for (key, value) in &fields {
        if !is_valid_header_name(key)
            || key.bytes().any(|b| b.is_ascii_uppercase())
            || !is_valid_header_value(value)
            || value.starts_with([' ', '\t'])
            || value.ends_with([' ', '\t'])
            || matches!(
                key.as_str(),
                "connection"
                    | "proxy-connection"
                    | "keep-alive"
                    | "upgrade"
                    | "transfer-encoding"
                    | "te"
            )
        {
            return Err("Invalid HTTP response field");
        }
    }
    http1::content_length(&fields).map_err(|_| "Invalid HTTP response Content-Length")?;
    if trailers {
        return Ok(None);
    }
    Ok(Some(Head {
        version: HttpVersion::Http2,
        status,
        reason: String::new(),
        fields,
    }))
}

pub(super) fn drive(
    mut stream: Stream,
    jobs: mpsc::Receiver<Job>,
    mut waiter: SocketWaiter,
    open: Arc<AtomicBool>,
    peer_max_streams: Arc<AtomicUsize>,
    timeout: Duration,
) {
    let mut state = Session::new(timeout);
    let result = state.run(&mut stream, &jobs, &mut waiter, &open, &peer_max_streams);
    open.store(false, Ordering::Release);
    let reason = result
        .as_ref()
        .err()
        .map(String::as_str)
        .unwrap_or("HTTP/2 connection closed");
    let transport_death = reason == "HTTP/2 connection closed"
        || reason == "HTTP/2 idle connection unresponsive"
        || reason.starts_with("HTTP/2 read:")
        || reason.starts_with("HTTP/2 write:");
    for r in state.streams.into_values() {
        if transport_death && r.head.is_none() {
            r.job.retryable(reason);
        } else {
            r.job.fail(reason);
        }
    }
    if let Some(job) = state.waiting {
        job.not_sent(reason);
    }
    for job in jobs.try_iter() {
        job.not_sent(reason);
    }
}
