//! RFC 7541. Only the decoder needs a dynamic table: encode request fields
//! using static references and literals, without indexing credentials.
use super::tables::{LENGTHS, STATIC};
use crate::http1::{Fields, MAX_FIELDS, MAX_HEADER_BYTES};
use std::collections::VecDeque;
use std::sync::OnceLock;

const TABLE_LIMIT: usize = 4096;
const INVALID: &str = "Invalid HPACK encoding";

#[derive(Default)]
struct Node {
    child: [usize; 2],
    symbol: Option<u16>,
}
fn tree() -> &'static [Node] {
    static TREE: OnceLock<Vec<Node>> = OnceLock::new();
    TREE.get_or_init(|| {
        let mut nodes = vec![Node::default()];
        let mut code = 0u32;
        for length in 1..=30 {
            code <<= 1;
            for (symbol, &bits) in LENGTHS.iter().enumerate() {
                if bits != length {
                    continue;
                }
                let mut node = 0;
                for shift in (0..length).rev() {
                    let bit = ((code >> shift) & 1) as usize;
                    if nodes[node].child[bit] == 0 {
                        nodes[node].child[bit] = nodes.len();
                        nodes.push(Node::default());
                    }
                    node = nodes[node].child[bit];
                }
                nodes[node].symbol = Some(symbol as u16);
                code += 1;
            }
        }
        nodes
    })
}

pub(crate) fn unhuffman(input: &[u8]) -> Result<Vec<u8>, String> {
    let nodes = tree();
    let mut out = Vec::with_capacity(input.len());
    let mut node = 0;
    let mut pad = 0;
    let mut ones = true;
    for &byte in input {
        for shift in (0..8).rev() {
            let bit = usize::from((byte >> shift) & 1);
            pad += 1;
            ones &= bit == 1;
            node = nodes[node].child[bit];
            if node == 0 {
                return Err(INVALID.into());
            }
            if let Some(symbol) = nodes[node].symbol {
                if symbol == 256 || out.len() >= MAX_HEADER_BYTES {
                    return Err(INVALID.into());
                }
                out.push(symbol as u8);
                node = 0;
                pad = 0;
                ones = true;
            }
        }
    }
    if pad > 7 || !ones {
        return Err("Invalid HPACK Huffman padding".into());
    }
    Ok(out)
}

fn byte(data: &mut &[u8]) -> Result<u8, String> {
    let (&b, rest) = data.split_first().ok_or(INVALID)?;
    *data = rest;
    Ok(b)
}

pub(crate) fn integer(input: &mut &[u8], bits: u8) -> Result<usize, String> {
    let mask = 255usize >> (8 - bits);
    let mut n = byte(input)? as usize & mask;
    if n < mask {
        return Ok(n);
    }
    for shift in (0..=28).step_by(7) {
        let b = byte(input)?;
        let part = ((b & 127) as u64) << shift;
        n = n
            .checked_add(usize::try_from(part).map_err(|_| INVALID)?)
            .ok_or(INVALID)?;
        if n > u32::MAX as usize {
            return Err(INVALID.into());
        }
        if b & 128 == 0 {
            return Ok(n);
        }
    }
    Err(INVALID.into())
}

pub(crate) fn string(input: &mut &[u8], bits: u8) -> Result<Vec<u8>, String> {
    let encoded = input.first().ok_or(INVALID)? & (1 << bits) != 0;
    let len = integer(input, bits)?;
    let (s, rest) = input.split_at_checked(len).ok_or(INVALID)?;
    *input = rest;
    if encoded {
        unhuffman(s)
    } else {
        Ok(s.to_vec())
    }
}

pub(crate) fn put_int(out: &mut Vec<u8>, flags: u8, bits: u8, mut n: usize) {
    let mask = 255usize >> (8 - bits);
    if n < mask {
        out.push(flags | n as u8);
        return;
    }
    out.push(flags | mask as u8);
    n -= mask;
    while n >= 128 {
        out.push((n & 127) as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
pub(crate) fn put_str(out: &mut Vec<u8>, s: &str) {
    let bytes = crate::http1::field_bytes(s);
    put_int(out, 0, 7, bytes.len());
    out.extend_from_slice(&bytes);
}
pub fn encode(fields: &Fields) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(512);
    let mut total = 0;
    for (k, v) in fields {
        total += k.len() + v.len() + 32;
        if total > MAX_HEADER_BYTES {
            return Err("Excessive HTTP/2 request headers".into());
        }
        let name = k.to_ascii_lowercase();
        let sensitive = matches!(
            name.as_str(),
            "authorization" | "cookie" | "proxy-authorization"
        );
        if !sensitive
            && let Some(index) = STATIC
                .iter()
                .position(|(key, value)| *key == name && *value == v)
        {
            put_int(&mut out, 0x80, 7, index + 1);
            continue;
        }
        let index = STATIC
            .iter()
            .position(|(key, _)| *key == name)
            .map_or(0, |i| i + 1);
        put_int(&mut out, if sensitive { 0x10 } else { 0 }, 4, index);
        if index == 0 {
            put_str(&mut out, &name);
        }
        put_str(&mut out, v.trim_matches([' ', '\t']));
    }
    Ok(out)
}

pub struct Decoder {
    entries: VecDeque<(Vec<u8>, Vec<u8>)>,
    size: usize,
    limit: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            size: 0,
            limit: TABLE_LIMIT,
        }
    }
}

impl Decoder {
    fn lookup(&self, index: usize) -> Result<(&[u8], &[u8]), String> {
        let num = index.checked_sub(1).ok_or(INVALID)?;
        if let Some(&(k, v)) = STATIC.get(num) {
            return Ok((k.as_bytes(), v.as_bytes()));
        }
        let (k, v) = self.entries.get(num - STATIC.len()).ok_or(INVALID)?;
        Ok((k, v))
    }
    fn evict(&mut self) {
        while self.size > self.limit {
            let Some((key, value)) = self.entries.pop_back() else {
                break;
            };
            self.size -= 32 + key.len() + value.len();
        }
    }

    pub fn decode(&mut self, mut data: &[u8]) -> Result<Fields, String> {
        let mut fields = Vec::new();
        let mut total = 0;
        let mut updates = 0;
        while let Some(&first) = data.first() {
            if first & 0xe0 == 0x20 {
                let n = integer(&mut data, 5)?;
                if !fields.is_empty()
                    || n > TABLE_LIMIT
                    || updates >= 2
                    || (updates == 1 && n < self.limit)
                {
                    return Err("Invalid dynamic header table update".into());
                }
                self.limit = n;
                self.evict();
                updates += 1;
                continue;
            }
            let indexed = first & 0x80 != 0;
            let add = !indexed && first & 0x40 != 0;
            let index = integer(
                &mut data,
                if indexed {
                    7
                } else if add {
                    6
                } else {
                    4
                },
            )?;
            let (key, value) = if indexed {
                let (k, v) = self.lookup(index)?;
                (k.to_owned(), v.to_owned())
            } else {
                let key = if index == 0 {
                    string(&mut data, 7)?
                } else {
                    self.lookup(index)?.0.to_vec()
                };
                (key, string(&mut data, 7)?)
            };
            let size = key.len() + value.len() + 32;
            total += size;
            if fields.len() >= MAX_FIELDS || total > MAX_HEADER_BYTES {
                return Err("HTTP/2 field section too large".into());
            }
            let name = std::str::from_utf8(&key).map_err(|_| INVALID)?.to_owned();
            fields.push((name, crate::http1::field_text(&value)));
            if add {
                self.entries.push_front((key, value));
                self.size += size;
                self.evict();
            }
        }
        Ok(fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hex(s: &str) -> Vec<u8> {
        s.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc7541_huffman_requests_reuse_dynamic_entries() {
        let mut d = Decoder::default();
        let a = d
            .decode(&hex("828684418cf1e3c2e5f23a6ba0ab90f4ff"))
            .unwrap();
        assert_eq!(a[3], (":authority".into(), "www.example.com".into()));
        let b = d.decode(&hex("828684be5886a8eb10649cbf")).unwrap();
        assert_eq!(b[3], a[3]);
        assert_eq!(b[4], ("cache-control".into(), "no-cache".into()));
        let c = d
            .decode(&hex("828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf"))
            .unwrap();
        assert_eq!(c[3], a[3]);
        assert_eq!(c[4], ("custom-key".into(), "custom-value".into()));
        assert_eq!(d.size, 164);
        d.decode(&[0x20]).unwrap();
        assert!(d.decode(&[0xbe]).is_err());
    }
    #[test]
    fn hpack_decoder_rejects_oversized_integers_eos_bad_padding_and_indexes() {
        for s in [
            "80",
            "ff808080808000",
            "ff",
            "00",
            "4001ff",
            "4081ff",
            "3fe21f",
            "8220",
            "ffff0100",
        ] {
            assert!(Decoder::default().decode(&hex(s)).is_err(), "{s}");
        }
        for s in ["ff", "ffffffff", "00", "fffffff8"] {
            assert!(unhuffman(&hex(s)).is_err());
        }
        let mut encoded = Vec::new();
        put_int(&mut encoded, 0, 5, 1337);
        assert_eq!(encoded, vec![31, 154, 10]);
        assert_eq!(integer(&mut encoded.as_slice(), 5).unwrap(), 1337);
    }
    #[test]
    fn literal_requests_never_insert_credentials() {
        let pairs: Fields = vec![
            (":method".into(), "GET".into()),
            ("cookie".into(), "a=1".into()),
            ("x-name".into(), "test".repeat(200)),
        ];
        let bytes = encode(&pairs).unwrap();
        let mut d = Decoder::default();
        assert_eq!(d.decode(&bytes).unwrap(), pairs);
        assert_eq!(d.size, 0);
        assert_eq!(bytes[1] & 0xf0, 0x10);
    }
}
