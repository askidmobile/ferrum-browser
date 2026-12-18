//! RFC 6455 over HTTP/1.1 and Schannel. No extensions are offered.
use super::{Command, Event, MAX_QUEUED_BYTES, Request, Worker, websocket_accept};
use crate::{HttpRequest, HttpVersion, base64, is_valid_header_name, transport::Stream};
use ferrum_platform::secure_random;
use std::io::{self, BufReader, Read, Write};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn handshake(
    worker: &Worker,
    request: &Request,
    protocols: &[String],
) -> Result<(BufReader<Stream>, String), String> {
    let start = Instant::now();
    let mut target = request.url.clone();
    target.scheme = match target.scheme.as_str() {
        "ws" => "http",
        "wss" => "https",
        _ => return Err("Unsupported WebSocket scheme".into()),
    }
    .into();
    worker.upgrade(&mut target);
    if target.fragment.is_some()
        || protocols.len() > 128
        || protocols
            .iter()
            .enumerate()
            .any(|(i, p)| !is_valid_header_name(p) || p.len() > 1024 || protocols[..i].contains(p))
    {
        return Err("Invalid WebSocket request".into());
    }
    if request.origin.is_https()
        && !target.is_https()
        && !matches!(
            target.host.as_str(),
            "localhost" | "127.0.0.1" | "::1" | "[::1]"
        )
    {
        return Err("Blocked mixed-content WebSocket".into());
    }
    if let Some(csp) = &request.csp
        && !csp.allows_socket(&request.origin, &target)
    {
        return Err("WebSocket blocked by connect-src".into());
    }
    let partition = worker
        .client
        .cookies
        .for_top_level(&request.origin)
        .partition_key(&target);
    let tcp = worker.tcp(&target)?;
    let stream = Stream::connect_partitioned(&target, tcp, &partition)?;
    worker.check()?;
    let mut nonce = [0; 16];
    secure_random(&mut nonce).map_err(|e| e.to_string())?;
    let key = base64::encode(&nonce);
    let mut req = HttpRequest::subresource_get(target, &request.origin);
    let origin = if matches!(request.origin.scheme.as_str(), "http" | "https") {
        request.origin.origin()
    } else {
        "null".into()
    };
    req.headers = vec![
        ("Origin".into(), origin),
        ("Sec-WebSocket-Version".into(), "13".into()),
        ("Sec-WebSocket-Key".into(), key.clone()),
        ("Sec-Fetch-Mode".into(), "websocket".into()),
        ("Sec-Fetch-Dest".into(), "empty".into()),
        ("Cache-Control".into(), "no-cache".into()),
    ];
    if !protocols.is_empty() {
        req.headers
            .push(("Sec-WebSocket-Protocol".into(), protocols.join(", ")));
    }
    let (head, reader) = worker
        .client
        .send_h1_head(stream, &req, HttpVersion::Http11, true)?;
    let values = |name: &str| {
        head.fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
    };
    let contains = |name: &str, token: &str| {
        values(name)
            .iter()
            .any(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
    };
    if head.status != 101
        || !contains("connection", "upgrade")
        || !contains("upgrade", "websocket")
        || values("sec-websocket-accept") != [websocket_accept(&key).as_str()]
        || !values("sec-websocket-extensions").is_empty()
        || !values("transfer-encoding").is_empty()
        || !values("content-length").is_empty()
    {
        return Err("WebSocket upgrade was not accepted".into());
    }
    let selected = values("sec-websocket-protocol");
    let protocol = match selected.as_slice() {
        [] if protocols.is_empty() => String::new(),
        [p] if protocols.iter().any(|item| item == *p) => p.to_string(),
        _ => return Err("Invalid WebSocket subprotocol".into()),
    };
    worker.client.record_headers(&req, &head.fields, start);
    reader.get_ref().timeout(Duration::from_millis(25))?;
    Ok((reader, protocol))
}

fn write_frame(writer: &mut impl Write, opcode: u8, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_QUEUED_BYTES || (opcode >= 8 && bytes.len() > 125) {
        return Err("WebSocket frame too large".into());
    }
    let mut encoded = Vec::with_capacity(bytes.len() + 14);
    encoded.push(0x80 | opcode);
    match bytes.len() {
        n @ 0..=125 => encoded.push(0x80 | n as u8),
        n @ 126..=65535 => {
            encoded.push(0xfe);
            encoded.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            encoded.push(0xff);
            encoded.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    // A fresh unpredictable key is required even for empty control frames.
    let mut mask = [0u8; 4];
    secure_random(&mut mask).map_err(|e| e.to_string())?;
    encoded.extend_from_slice(&mask);
    encoded.extend(bytes.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    writer
        .write_all(&encoded)
        .and_then(|_| writer.flush())
        .map_err(|e| e.to_string())
}

struct Frame<'a> {
    opcode: u8,
    fin: bool,
    payload: &'a [u8],
    used: usize,
}

fn parse(buf: &[u8]) -> Result<Option<Frame<'_>>, u16> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let opcode = buf[0] & 15;
    let fin = buf[0] & 0x80 != 0;
    if buf[0] & 0x70 != 0
        || buf[1] & 0x80 != 0
        || !matches!(opcode,0..=2|8..=10)
        || (opcode >= 8 && (!fin || buf[1] > 125))
    {
        return Err(1002);
    }
    let (n, start) = match buf[1] {
        126 if buf.len() < 4 => return Ok(None),
        127 if buf.len() < 10 => return Ok(None),
        126 => {
            let n = u16::from_be_bytes([buf[2], buf[3]]);
            if n < 126 {
                return Err(1002);
            }
            (n as u64, 4)
        }
        127 => {
            let n = u64::from_be_bytes(buf[2..10].try_into().unwrap());
            if n < 65536 || n >> 63 != 0 {
                return Err(1002);
            }
            (n, 10)
        }
        n => (n as u64, 2),
    };
    if n > MAX_QUEUED_BYTES as u64 {
        return Err(1009);
    }
    let used = start + n as usize;
    if buf.len() < used {
        return Ok(None);
    }
    Ok(Some(Frame {
        opcode,
        fin,
        payload: &buf[start..used],
        used,
    }))
}

fn decode_close(payload: &[u8]) -> Result<Event, u16> {
    if payload.is_empty() {
        return Ok(Event::Closed {
            code: 1005,
            reason: String::new(),
        });
    }
    if payload.len() < 2 {
        return Err(1002);
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    if !matches!(code,1000..=1003|1007..=1014|3000..=4999) {
        return Err(1002);
    }
    let reason = std::str::from_utf8(&payload[2..])
        .map_err(|_| 1007u16)?
        .to_owned();
    Ok(Event::Closed { code, reason })
}

#[derive(Default)]
struct Message {
    opcode: Option<u8>,
    bytes: Vec<u8>,
}
impl Message {
    fn accept(&mut self, frame: &Frame<'_>, origin: &str) -> Result<Option<Event>, u16> {
        match (self.opcode, frame.opcode) {
            (None, 1 | 2) => self.opcode = Some(frame.opcode),
            (Some(_), 0) => {}
            _ => return Err(1002),
        }
        if self.bytes.len() + frame.payload.len() > MAX_QUEUED_BYTES {
            return Err(1009);
        }
        self.bytes.extend_from_slice(frame.payload);
        if !frame.fin {
            return Ok(None);
        }
        let bytes = std::mem::take(&mut self.bytes);
        Ok(Some(if self.opcode.take() == Some(1) {
            Event::Message {
                event: "message".into(),
                data: String::from_utf8(bytes).map_err(|_| 1007u16)?,
                id: String::new(),
                origin: origin.into(),
            }
        } else {
            Event::Binary(bytes)
        }))
    }
}

pub(super) fn run(worker: &Worker, request: &Request, protocols: &[String]) -> Result<(), String> {
    let (mut reader, protocol) = handshake(worker, request, protocols)?;
    worker.emit(Event::Open { protocol })?;
    let mut incoming = Vec::new();
    let mut fragment = Message::default();
    let mut scratch = [0; 16384];
    let mut closing: Option<Instant> = None;
    let origin = request.url.origin();
    loop {
        worker.check()?;
        if let Some(start) = closing {
            if start.elapsed() > Duration::from_secs(5) {
                return Err("WebSocket close timeout".into());
            }
        } else {
            for cmd in worker.commands.try_iter().take(32) {
                match cmd {
                    Command::Send { binary, bytes } => {
                        write_frame(reader.get_mut(), if binary { 2 } else { 1 }, &bytes)?;
                        worker
                            .shared
                            .outbound
                            .fetch_sub(bytes.len(), Ordering::AcqRel);
                    }
                    Command::Close(code, reason) => {
                        if code.is_some_and(|c| c != 1000 && !(3000..=4999).contains(&c))
                            || reason.len() > 123
                        {
                            return Err("Invalid close request".into());
                        }
                        let mut payload = Vec::new();
                        if let Some(code) = code.or_else(|| (!reason.is_empty()).then_some(1000)) {
                            payload.extend_from_slice(&code.to_be_bytes());
                            payload.extend_from_slice(reason.as_bytes());
                        }
                        write_frame(reader.get_mut(), 8, &payload)?;
                        closing = Some(Instant::now());
                        break;
                    }
                }
            }
        }
        match reader.read(&mut scratch) {
            Ok(0) => return Err("Server closed without close frame".into()),
            Ok(n) => incoming.extend_from_slice(&scratch[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
        let mut used = 0;
        loop {
            let mut fail = |code: u16| {
                if closing.is_none() {
                    let _ = write_frame(reader.get_mut(), 8, &code.to_be_bytes());
                }
                format!("WebSocket protocol error {code}")
            };
            let Some(frame) = parse(&incoming[used..]).map_err(&mut fail)? else {
                break;
            };
            used += frame.used;
            match frame.opcode {
                8 => {
                    let closed = decode_close(frame.payload).map_err(fail)?;
                    if closing.is_none() {
                        write_frame(reader.get_mut(), 8, frame.payload)?;
                    }
                    return worker.emit(closed);
                }
                9 => write_frame(reader.get_mut(), 10, frame.payload)?,
                10 => {}
                _ => {
                    if closing.is_none()
                        && let Some(event) = fragment.accept(&frame, &origin).map_err(fail)?
                    {
                        worker.emit(event)?;
                    }
                }
            }
        }
        incoming.drain(..used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_validate_lengths_direction_control_and_continuations() {
        for bad in [
            &[0x81, 0x80][..],
            &[0xc1, 0],
            &[0x09, 0],
            &[0x8f, 0],
            &[0x81, 126, 0, 1, 0],
            &[0x88, 126],
        ] {
            assert!(matches!(parse(bad), Err(1002)));
        }
        assert!(matches!(
            parse(&[0x82, 127, 0, 0, 0, 0, 1, 0, 0, 0]),
            Err(1009)
        ));
        assert!(parse(&[0x81, 3, 2]).unwrap().is_none());
        let mut m = Message::default();
        let f = parse(&[0x80, 1, 0xff]).unwrap().unwrap();
        assert!(matches!(m.accept(&f, ""), Err(1002)));
        let f = parse(&[0x81, 1, 0xff]).unwrap().unwrap();
        assert!(matches!(m.accept(&f, ""), Err(1007)));
        assert!(matches!(decode_close(&[3, 238]), Err(1002)));
    }
}
