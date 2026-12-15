//! QUIC version 1 integers, packet boundaries and transport parameters.
use std::collections::HashSet;
pub(super) type Res<T> = Result<T, String>;
pub(super) const INITIAL: usize = 0;
pub(super) const HANDSHAKE: usize = 1;
pub(super) const APP: usize = 2;
pub(super) const MAX_PACKET: usize = 1200;
pub(super) const MAX_DATAGRAM: usize = 1472;
pub(super) const STREAM_WINDOW: u64 = 4 * 1024 * 1024;
pub(super) const RECEIVE_WINDOW: u64 = 16 * 1024 * 1024;
pub(super) const CONTROL_WINDOW: u64 = 256 * 1024;
pub(super) const MAX_CONTROL: u64 = 16;
pub(super) const INVALID: &str = "Invalid QUIC packet";
pub(super) fn take<'a>(input: &mut &'a [u8], n: usize) -> Res<&'a [u8]> {
    let (head, tail) = input.split_at_checked(n).ok_or(INVALID)?;
    *input = tail;
    Ok(head)
}
pub(super) fn get(input: &mut &[u8]) -> Res<u64> {
    let first = take(input, 1)?[0];
    let n = 1usize << (first >> 6);
    let mut x = (first & 63) as u64;
    for &b in take(input, n - 1)? {
        x = (x << 8) | b as u64;
    }
    Ok(x)
}
pub(super) fn put(v: &mut Vec<u8>, number: u64) {
    match number {
        0..=63 => v.push(number as u8),
        64..=16383 => v.extend_from_slice(&((number as u16) | 0x4000).to_be_bytes()),
        16384..=1073741823 => v.extend_from_slice(&((number as u32) | 0x80000000).to_be_bytes()),
        _ => v.extend_from_slice(&(number | (3 << 62)).to_be_bytes()),
    }
}
pub(super) fn values(numbers: &[u64]) -> Vec<u8> {
    let mut result = Vec::new();
    for &n in numbers {
        put(&mut result, n);
    }
    result
}
pub(super) fn block<'a>(input: &mut &'a [u8]) -> Res<&'a [u8]> {
    let n = get(input)? as usize;
    take(input, n)
}
pub(super) fn frame(kind: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = values(&[kind, payload.len() as u64]);
    out.extend_from_slice(payload);
    out
}
fn id<'a>(input: &mut &'a [u8]) -> Res<&'a [u8]> {
    let n = take(input, 1)?[0] as usize;
    if n > 20 {
        return Err(INVALID.into());
    }
    take(input, n)
}
pub(super) enum Packet<'a> {
    Retry {
        cid: &'a [u8],
        token: &'a [u8],
    },
    Protected {
        space: usize,
        cid: &'a [u8],
        data: &'a [u8],
        offset: usize,
    },
}
pub(super) fn split_packet<'a>(input: &mut &'a [u8], source: &[u8]) -> Res<Packet<'a>> {
    let start = *input;
    let first = take(input, 1)?[0];
    if first & 0x40 == 0 {
        return Err(INVALID.into());
    }
    if first & 0x80 == 0 {
        if take(input, source.len())? != source {
            return Err(INVALID.into());
        }
        let offset = start.len() - input.len();
        *input = &[];
        return Ok(Packet::Protected {
            space: APP,
            cid: &[],
            data: start,
            offset,
        });
    }
    if take(input, 4)? != [0, 0, 0, 1] || id(input)? != source {
        return Err(INVALID.into());
    }
    let cid = id(input)?;
    let space = match (first >> 4) & 3 {
        0 => {
            if !block(input)?.is_empty() {
                return Err(INVALID.into());
            }
            INITIAL
        }
        2 => HANDSHAKE,
        3 => {
            if input.len() <= 16 {
                return Err(INVALID.into());
            }
            let token = &input[..input.len() - 16];
            *input = &[];
            return Ok(Packet::Retry { cid, token });
        }
        _ => return Err(INVALID.into()),
    };
    let size = get(input)? as usize;
    let offset = start.len() - input.len();
    take(input, size)?;
    Ok(Packet::Protected {
        space,
        cid,
        data: &start[..offset + size],
        offset,
    })
}

pub(super) fn header(
    space: usize,
    dest: &[u8],
    source: &[u8],
    token: &[u8],
    plain: &mut Vec<u8>,
) -> Res<Vec<u8>> {
    // Four bytes for the packet number, a 16-byte authentication tag,
    // and a two-byte length field in all long headers.
    if space == APP {
        let mut v = vec![0x43];
        v.extend_from_slice(dest);
        if v.len() + 20 + plain.len() > MAX_PACKET {
            return Err("QUIC frame too large".into());
        }
        return Ok(v);
    }
    let mut v = vec![if space == INITIAL { 0xc3 } else { 0xe3 }, 0, 0, 0, 1];
    for id in [dest, source] {
        v.push(id.len() as u8);
        v.extend_from_slice(id);
    }
    if space == INITIAL {
        put(&mut v, token.len() as u64);
        v.extend_from_slice(token);
    }
    if v.len() + 22 + plain.len() > MAX_PACKET {
        return Err("QUIC long header too large".into());
    }
    if space == INITIAL {
        plain.resize(MAX_PACKET - v.len() - 22, 0);
    }
    v.extend_from_slice(&((plain.len() as u16 + 20) | 0x4000).to_be_bytes());
    Ok(v)
}
pub(super) fn offer(cid: &[u8]) -> Vec<u8> {
    let mut params = frame(15, cid);
    for (kind, n) in [
        (1, 30000),
        (3, MAX_DATAGRAM as u64),
        (4, RECEIVE_WINDOW),
        (5, STREAM_WINDOW),
        (6, 0),
        (7, CONTROL_WINDOW),
        (8, 0),
        (9, MAX_CONTROL),
        (10, 3),
        (11, 20),
        (14, 4),
    ] {
        params.extend(frame(kind, &values(&[n])));
    }
    params.extend(frame(12, &[]));
    params
}
#[derive(Default, Debug)]
pub(super) struct Limits {
    pub connection: u64,
    pub stream: u64,
    pub uni: u64,
    pub count: u64,
    pub uni_count: u64,
    pub idle: u64,
    pub delay_exponent: u32,
    pub max_delay: u64,
}
pub(super) fn extensions(
    mut message: &[u8],
    original: &[u8],
    server: &[u8],
    retry: Option<&[u8]>,
) -> Res<Limits> {
    let len = u16::from_be_bytes(take(&mut message, 2)?.try_into().unwrap()) as usize;
    if len != message.len() {
        return Err("Malformed encrypted extensions".into());
    }
    let mut params = None;
    while !message.is_empty() {
        let ty = u16::from_be_bytes(take(&mut message, 2)?.try_into().unwrap());
        let n = u16::from_be_bytes(take(&mut message, 2)?.try_into().unwrap()) as usize;
        let value = take(&mut message, n)?;
        if ty == 57 && params.replace(value).is_some() {
            return Err("Duplicate transport extension".into());
        }
    }
    parameters(
        params.ok_or("Missing QUIC transport parameters")?,
        original,
        server,
        retry,
    )
}
fn parameters(
    mut input: &[u8],
    original: &[u8],
    server: &[u8],
    retry: Option<&[u8]>,
) -> Res<Limits> {
    let mut known = HashSet::new();
    let mut limits = Limits {
        delay_exponent: 3,
        max_delay: 25,
        ..Limits::default()
    };
    let err = "Invalid QUIC transport parameters";
    while !input.is_empty() {
        let ty = get(&mut input)?;
        if !known.insert(ty) {
            return Err(err.into());
        }
        let payload = block(&mut input)?;
        let number = || -> Res<u64> {
            let mut payload = payload;
            let n = get(&mut payload)?;
            if !payload.is_empty() {
                return Err(err.into());
            }
            Ok(n)
        };
        match ty {
            0 if payload != original => return Err(err.into()),
            1 => limits.idle = number()?,
            2 if payload.len() != 16 => return Err(err.into()),
            3 if number()? < 1200 => return Err(err.into()),
            4 => limits.connection = number()?,
            5 => {
                number()?;
            }
            6 => limits.stream = number()?,
            7 => limits.uni = number()?,
            8 => limits.count = number()?,
            9 => limits.uni_count = number()?,
            10 => limits.delay_exponent = number()?.try_into().map_err(|_| err)?,
            11 => limits.max_delay = number()?,
            12 if !payload.is_empty() => return Err(err.into()),
            14 if number()? < 2 => return Err(err.into()),
            15 if payload != server => return Err(err.into()),
            16 if Some(payload) != retry => return Err(err.into()),
            _ => {}
        }
    }
    if !known.contains(&0)
        || !known.contains(&15)
        || known.contains(&16) != retry.is_some()
        || limits.count > 1 << 60
        || limits.uni_count > 1 << 60
        || limits.max_delay >= 16384
        || limits.delay_exponent > 20
    {
        return Err(err.into());
    }
    Ok(limits)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn variable_integer_boundaries_and_truncation() {
        for n in [
            0,
            63,
            64,
            255,
            16383,
            16384,
            1073741823,
            1073741824,
            (1 << 62) - 1,
        ] {
            let bytes = values(&[n]);
            for end in 0..bytes.len() {
                assert!(get(&mut &bytes[..end]).is_err());
            }
            assert_eq!(get(&mut &bytes[..]).unwrap(), n);
        }
    }
    #[test]
    fn parameters_bind_all_connection_ids() {
        let mut p = offer(b"server");
        p.extend(frame(0, b"original"));
        assert!(parameters(&p, b"other", b"server", None).is_err());
        assert!(parameters(&p, b"original", b"server", None).is_ok());
        assert!(parameters(&p, b"original", b"server", Some(b"retry")).is_err());
        p.extend(frame(16, b"retry"));
        assert!(parameters(&p, b"original", b"server", Some(b"retry")).is_ok());
        p.extend(frame(16, b"retry"));
        assert!(parameters(&p, b"original", b"server", Some(b"retry")).is_err());
    }
}
