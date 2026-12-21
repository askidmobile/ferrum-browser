//! HTTP/3 framing. Parsing is incremental, including when the type and
//! length integers are split across several STREAM frames.
use super::{qpack, wire::*};
use crate::{
    HttpVersion,
    http::MAX_RESPONSE_BODY_BYTES,
    http1::{self, Head, MAX_HEADER_BYTES},
    http2,
};
use std::collections::{HashMap, HashSet};

fn prefix(input: &[u8]) -> Res<Option<(u64, usize, usize)>> {
    let mut rest = input;
    let Ok(ty) = get(&mut rest) else {
        return Ok(None);
    };
    let Ok(length) = get(&mut rest) else {
        return Ok(None);
    };
    let size = usize::try_from(length).map_err(|_| "HTTP/3 frame too large")?;
    if size > MAX_RESPONSE_BODY_BYTES || ty != 0 && size > MAX_HEADER_BYTES {
        return Err("HTTP/3 frame too large".into());
    }
    Ok(Some((ty, size, input.len() - rest.len())))
}
fn next(input: &[u8]) -> Res<Option<(u64, &[u8], usize)>> {
    let Some((ty, size, used)) = prefix(input)? else {
        return Ok(None);
    };
    let mut rest = &input[used..];
    let Ok(body) = take(&mut rest, size) else {
        return Ok(None);
    };
    Ok(Some((ty, body, input.len() - rest.len())))
}
/// HPACK prefixed integer (RFC 9204 Section 4.1.1). `Ok(None)` means the
/// buffer ended inside the integer; parsing must wait for more bytes.
fn prefixed(input: &mut &[u8], bits: u8) -> Res<Option<u64>> {
    let Some((&first, mut rest)) = input.split_first() else {
        return Ok(None);
    };
    let mask = 255u64 >> (8 - bits);
    let mut n = first as u64 & mask;
    if n < mask {
        *input = rest;
        return Ok(Some(n));
    }
    for shift in (0..=56).step_by(7) {
        let Some(&byte) = rest.first() else {
            return Ok(None);
        };
        rest = &rest[1..];
        n = n
            .checked_add(((byte & 127) as u64) << shift)
            .ok_or("Invalid QPACK instruction")?;
        if byte & 128 == 0 {
            *input = rest;
            return Ok(Some(n));
        }
    }
    Err("Invalid QPACK instruction".into())
}
/// The peer's encoder stream (RFC 9204 Section 4.3). The client advertises
/// a zero-capacity dynamic table, so the encoder must not insert (Section
/// 3.2.3) and Set Dynamic Table Capacity must stay within the advertised
/// limit (Section 4.3.1). Returns the length consumed by complete
/// instructions; a trailing partial instruction stays buffered.
fn encoder_instructions(ready: &[u8]) -> Res<usize> {
    let mut at = 0;
    while let Some(&op) = ready.get(at) {
        let mut rest = &ready[at..];
        if op & 0xe0 != 0x20 {
            return Err(match op & 0xe0 {
                0 => "QPACK Duplicate instruction on a zero-capacity dynamic table".into(),
                0x40 => {
                    "QPACK Insert With Literal Name on a zero-capacity dynamic table".into()
                }
                _ => "QPACK Insert With Name Reference on a zero-capacity dynamic table".into(),
            });
        }
        let Some(capacity) = prefixed(&mut rest, 5)? else {
            break;
        };
        if capacity > qpack::ADVERTISED_TABLE_CAPACITY {
            return Err(format!(
                "QPACK dynamic table capacity {capacity} exceeds the advertised limit"
            ));
        }
        at = ready.len() - rest.len();
    }
    Ok(at)
}
/// The peer's decoder stream (RFC 9204 Section 4.4). It decodes our request
/// fields, which declare Required Insert Count zero on every stream, so a
/// Section Acknowledgment has nothing to acknowledge (Section 4.4.1), an
/// Insert Count Increment exceeds the zero insertions our encoder sent
/// (Section 4.4.3), and only Stream Cancellation after we reset or stop a
/// request legitimately arrives. Returns the length consumed by complete
/// instructions; a trailing partial instruction stays buffered.
fn decoder_instructions(ready: &[u8]) -> Res<usize> {
    let mut at = 0;
    while let Some(&op) = ready.get(at) {
        let mut rest = &ready[at..];
        if op & 0x80 != 0 {
            let Some(stream) = prefixed(&mut rest, 7)? else {
                break;
            };
            return Err(format!(
                "Unexpected QPACK Section Acknowledgment for stream {stream}"
            ));
        } else if op & 0xc0 == 0x40 {
            if prefixed(&mut rest, 6)?.is_none() {
                break;
            }
            // Stream Cancellation (Section 4.4.2): no dynamic references
            // are outstanding, so unknown and repeated stream IDs stay
            // legal no-ops and only free encoder-side tracking state.
        } else {
            let Some(increment) = prefixed(&mut rest, 6)? else {
                break;
            };
            return Err(format!(
                "Invalid QPACK Insert Count Increment {increment}"
            ));
        }
        at = ready.len() - rest.len();
    }
    Ok(at)
}

pub(super) enum Fragment<'a> {
    Headers(&'a Head),
    Body(&'a [u8]),
}
#[derive(Default)]
pub(super) struct Response {
    remaining: usize,
    length: Option<u64>,
    head: Option<Head>,
    trailers: bool,
    body: Vec<u8>,
    frames: usize,
    interim: usize,
}
impl Response {
    pub fn parse(
        &mut self,
        data: &mut Vec<u8>,
        method: &str,
        fin: bool,
        mut emit: impl FnMut(Fragment<'_>),
    ) -> Res<Option<(Head, Vec<u8>)>> {
        let mut at = 0;
        loop {
            if self.remaining != 0 {
                let n = self.remaining.min(data.len() - at);
                if n == 0 {
                    break;
                }
                self.body.extend_from_slice(&data[at..at + n]);
                self.remaining -= n;
                at += n;
                emit(Fragment::Body(&self.body));
                continue;
            }
            let Some((ty, length, used)) = prefix(&data[at..])? else {
                break;
            };
            if ty != 0 && data.len() - at - used < length {
                break;
            }
            self.frames += 1;
            if self.frames > 131072 {
                return Err("Excessive HTTP/3 frame count".into());
            }
            at += used;
            if ty == 0 {
                // A DATA frame may cover a large or slow download. Deliver
                // contiguous fragments as QUIC makes them available.
                let head = self.head.as_ref().ok_or("HTTP/3 data without headers")?;
                let total = self.body.len() + length;
                if self.trailers
                    || head.bodyless(method)
                    || total > MAX_RESPONSE_BODY_BYTES
                    || self.length.is_some_and(|len| total as u64 > len)
                {
                    return Err("Invalid HTTP/3 data".into());
                }
                self.remaining = length;
                continue;
            }
            let bytes = &data[at..at + length];
            at += length;
            match ty {
                1 => {
                    if self.trailers {
                        return Err("Duplicate HTTP/3 trailers".into());
                    }
                    let fields = qpack::decode(bytes)?;
                    if let Some(mut head) = http2::validate_fields(fields, self.head.is_some())? {
                        head.version = HttpVersion::Http3;
                        if head.status >= 200 {
                            if !head.bodyless(method) {
                                self.length = http1::content_length(&head.fields)
                                    .map_err(|e| e.to_string())?;
                                if self
                                    .length
                                    .is_some_and(|n| n > MAX_RESPONSE_BODY_BYTES as u64)
                                {
                                    return Err("HTTP/3 Content-Length exceeds safety cap".into());
                                }
                            }
                            emit(Fragment::Headers(&head));
                            self.head = Some(head);
                        } else {
                            self.interim += 1;
                            if self.interim > 16 {
                                return Err("Excessive informational responses".into());
                            }
                        }
                    } else {
                        self.trailers = true;
                    }
                }
                2..=9 | 13 => return Err("Unexpected HTTP/3 response frame".into()),
                _ => {}
            }
        }
        if at > 0 {
            data.drain(..at);
        }
        if !fin {
            return Ok(None);
        }
        if !data.is_empty() || self.remaining != 0 {
            return Err("Truncated HTTP/3 frame".into());
        }
        let head = self.head.take().ok_or("Incomplete HTTP/3 headers")?;
        if self.length.is_some_and(|n| n != self.body.len() as u64) {
            return Err("HTTP/3 content length mismatch".into());
        }
        Ok(Some((head, std::mem::take(&mut self.body))))
    }
}
#[derive(Default)]
pub(super) struct Control {
    kinds: HashMap<u64, u64>,
    settings: bool,
    pub limit: Option<usize>,
    pub goaway: Option<u64>,
}
impl Control {
    pub fn parse(&mut self, id: u64, ready: &mut Vec<u8>, fin: bool) -> Res<()> {
        if !self.kinds.contains_key(&id) {
            let mut data = &ready[..];
            let Ok(kind) = get(&mut data) else {
                return Ok(());
            };
            if matches!(kind, 0 | 2 | 3) && self.kinds.values().any(|&k| k == kind) {
                return Err("Duplicate HTTP/3 control stream".into());
            }
            self.kinds.insert(id, kind);
            ready.drain(..ready.len() - data.len());
        }
        let kind = self.kinds[&id];
        if matches!(kind, 0 | 2 | 3) && fin {
            return Err("Closed critical HTTP/3 stream".into());
        }
        match kind {
            0 => {
                let mut at = 0;
                while let Some((ty, mut payload, used)) = next(&ready[at..])? {
                    at += used;
                    if !self.settings && ty != 4 {
                        return Err("HTTP/3 SETTINGS not first".into());
                    }
                    match ty {
                        4 if !self.settings => {
                            self.settings = true;
                            let mut params = HashSet::new();
                            while !payload.is_empty() {
                                let k = get(&mut payload)?;
                                let value = get(&mut payload)?;
                                if !params.insert(k) || matches!(k, 2..=5) {
                                    return Err("Invalid HTTP/3 settings".into());
                                }
                                if k == 6 {
                                    self.limit = Some(value as usize);
                                }
                            }
                        }
                        7 => {
                            let first = get(&mut payload)?;
                            if !payload.is_empty()
                                || first % 4 != 0
                                || self.goaway.is_some_and(|n| first > n)
                            {
                                return Err("Invalid HTTP/3 GOAWAY".into());
                            }
                            self.goaway = Some(first);
                        }
                        0..=9 | 13 => return Err("Unexpected HTTP/3 control frame".into()),
                        _ => {}
                    }
                }
                if at > 0 {
                    ready.drain(..at);
                }
                return Ok(());
            }
            1 => return Err("HTTP/3 push was not enabled".into()),
            2 => {
                let at = encoder_instructions(ready)?;
                ready.drain(..at);
            }
            3 => {
                let at = decoder_instructions(ready)?;
                ready.drain(..at);
            }
            _ => ready.clear(),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decoder_stream_cancellation_is_a_bounded_no_op() {
        let mut c = Control::default();
        let mut ready = vec![3];
        c.parse(7, &mut ready, false).unwrap();
        assert!(ready.is_empty());
        // Cancellation of request stream 4 after a reset: 0x40 | 4.
        ready = vec![0x44];
        c.parse(7, &mut ready, false).unwrap();
        assert!(ready.is_empty());
        // Cancellation of request stream 200 needs a multi-byte integer.
        ready = vec![0x7f, 0x89, 0x01];
        c.parse(7, &mut ready, false).unwrap();
        assert!(ready.is_empty());
    }
    #[test]
    fn qpack_instructions_parse_incrementally_at_every_boundary() {
        let mut c = Control::default();
        let mut ready = vec![3];
        c.parse(11, &mut ready, false).unwrap();
        // Cancellation of stream 4, of stream 200 (multi-byte), then of
        // stream 5. Every split point must parse cleanly, retain the tail
        // of an incomplete instruction and finish once the rest arrives.
        let raw = [0x44, 0x7f, 0x89, 0x01, 0x45];
        for end in 0..=raw.len() {
            ready = raw[..end].to_vec();
            c.parse(11, &mut ready, false).unwrap();
            assert!(ready.len() <= end, "a tail must stay buffered");
            ready.extend_from_slice(&raw[end..]);
            c.parse(11, &mut ready, false).unwrap();
            assert!(ready.is_empty());
        }
    }
    #[test]
    fn decoder_stream_rejects_acks_and_out_of_range_increments() {
        let mut c = Control::default();
        let mut ready = vec![3];
        c.parse(19, &mut ready, false).unwrap();
        // Our field sections declare Required Insert Count zero, so no
        // acknowledgment can ever be outstanding (RFC 9204 4.4.1): stream
        // 4 directly, stream 200 via the multi-byte encoding.
        for ack in [&[0x84][..], &[0xff, 0x49][..]] {
            ready = ack.to_vec();
            assert!(c.parse(19, &mut ready, false).is_err());
        }
        // An increment of zero is invalid in its own right, and so is any
        // increment beyond the zero insertions our encoder sent (4.4.3).
        for increment in [&[0x00][..], &[0x01][..], &[0x3f, 0x25][..]] {
            ready = increment.to_vec();
            assert!(c.parse(19, &mut ready, false).is_err());
        }
    }
    #[test]
    fn encoder_stream_accepts_only_capacity_within_the_advertised_limit() {
        let mut c = Control::default();
        let mut ready = vec![2];
        c.parse(15, &mut ready, false).unwrap();
        // Set Dynamic Table Capacity 0 is the only legal instruction.
        ready = vec![0x20];
        c.parse(15, &mut ready, false).unwrap();
        assert!(ready.is_empty());
        // Capacity 1 exceeds the advertised zero (RFC 9204 4.3.1).
        ready = vec![0x21];
        assert!(c.parse(15, &mut ready, false).is_err());
        // Capacity 40 in the multi-byte encoding (0x3f + continuation).
        ready = vec![0x3f, 0x09];
        assert!(c.parse(15, &mut ready, false).is_err());
        // Inserts and duplicates are prohibited at zero capacity (3.2.3):
        // name reference static/dynamic, literal name, duplicate.
        for op in [0x80, 0xc0, 0x40, 0x00] {
            ready = vec![op, 0x20, b'a'];
            assert!(c.parse(15, &mut ready, false).is_err(), "op {op:#04x}");
        }
    }
    #[test]
    fn a_truncated_qpack_instruction_waits_for_more_bytes() {
        let mut c = Control::default();
        let mut ready = vec![3];
        c.parse(23, &mut ready, false).unwrap();
        // Cancellation of stream 200 with the last continuation missing.
        ready = vec![0x7f, 0x89];
        c.parse(23, &mut ready, false).unwrap();
        assert_eq!(ready, [0x7f, 0x89]);
        ready.push(0x01);
        c.parse(23, &mut ready, false).unwrap();
        assert!(ready.is_empty());
    }
    #[test]
    fn critical_streams_must_not_end_and_push_stays_disabled() {
        let mut c = Control::default();
        for (id, kind) in [(3u64, 0u8), (7, 2), (11, 3)] {
            let mut ready = vec![kind];
            assert!(c.parse(id, &mut ready, true).is_err());
        }
        let mut ready = vec![1];
        assert!(c.parse(27, &mut ready, false).is_err());
    }
    #[test]
    fn unknown_unidirectional_stream_types_are_discarded() {
        let mut c = Control::default();
        let mut ready = vec![0x41, 0x01];
        c.parse(31, &mut ready, false).unwrap();
        assert!(ready.is_empty());
    }
    #[test]
    fn response_fragmentation_info_and_trailers() {
        let mut raw = frame(1, &[0, 0, 0xd8]);
        raw.extend(frame(1, &[0, 0, 0xd9, 0x54, 1, b'5']));
        raw.extend(frame(0, b"hello"));
        raw.extend(frame(1, &[0, 0, 0xc7]));
        for cut in 0..=raw.len() {
            let mut r = Response::default();
            let mut bytes = raw[..cut].to_vec();
            assert!(r.parse(&mut bytes, "GET", false, |_| {}).unwrap().is_none());
            bytes.extend_from_slice(&raw[cut..]);
            let (head, body) = r.parse(&mut bytes, "GET", true, |_| {}).unwrap().unwrap();
            assert_eq!((head.version, head.status), (HttpVersion::Http3, 200));
            assert_eq!(body, b"hello");
        }
    }
    #[test]
    fn data_progresses_before_a_large_frame_or_its_stream_finishes() {
        let mut raw = frame(1, &[0, 0, 0xd8]); // informational
        raw.extend(frame(1, &[0, 0, 0xd9, 0x54, 2, b'7', b'0']));
        raw.extend(frame(0, &[]));
        raw.extend(frame(0, b"start"));
        let payload: Vec<u8> = (0..65).collect();
        raw.extend(frame(0, &payload)); // two-byte length
        let mut response = Response::default();
        let mut input = Vec::new();
        let mut headers = Vec::new();
        let mut lengths = Vec::new();
        for byte in raw {
            input.push(byte);
            let result = response
                .parse(&mut input, "GET", false, |part| match part {
                    Fragment::Headers(head) => headers.push(head.status),
                    Fragment::Body(body) => lengths.push(body.len()),
                })
                .unwrap();
            assert!(result.is_none());
        }
        assert!(input.is_empty());
        assert_eq!(headers, [200]);
        assert_eq!(lengths, (1..=70).collect::<Vec<_>>());
        let (_, body) = response
            .parse(&mut input, "GET", true, |_| panic!("duplicate"))
            .unwrap()
            .unwrap();
        assert_eq!(body, [&b"start"[..], &payload].concat());
    }
    #[test]
    fn invalid_data_length_is_rejected_before_excess_bytes_are_published() {
        let mut raw = frame(1, &[0, 0, 0xd9, 0x54, 1, b'2']);
        raw.extend(frame(0, b"abc"));
        let mut headers = 0;
        assert!(
            Response::default()
                .parse(&mut raw, "GET", false, |part| match part {
                    Fragment::Headers(_) => headers += 1,
                    Fragment::Body(_) => panic!("body exceeds declared length"),
                })
                .is_err()
        );
        assert_eq!(headers, 1);
    }
    #[test]
    fn response_rejects_frames_out_of_order_and_truncation() {
        for mut bytes in [
            frame(0, b"x"),
            frame(1, &[0, 0, 0xd9, 0x54, 1, b'1']),
            [frame(1, &[0, 0, 0xd9]), vec![0, 2, 1]].concat(),
            [frame(1, &[0, 0, 0xd9]), frame(4, &[])].concat(),
            [
                frame(1, &[0, 0, 0xd9]),
                frame(1, &[0, 0, 0xc7]),
                frame(0, b"x"),
            ]
            .concat(),
        ] {
            assert!(
                Response::default()
                    .parse(&mut bytes, "GET", true, |_| {})
                    .is_err()
            );
        }
    }
}
