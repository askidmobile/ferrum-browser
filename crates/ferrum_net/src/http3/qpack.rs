//! QPACK with SETTINGS_QPACK_MAX_TABLE_CAPACITY = 0. Static references,
//! Huffman strings and literal fields never wait for a dynamic insert.
use super::{table::STATIC, wire::Res};
use crate::{
    http1::{Fields, MAX_FIELDS, MAX_HEADER_BYTES},
    http2::hpack::{integer, put_int, put_str, string},
};
const INVALID: &str = "Invalid QPACK field section";
/// The table capacity advertised in `session::initialize`. `encode` emits
/// only static references and literals, so every request field section
/// declares Required Insert Count zero and never needs an acknowledgment.
pub(super) const ADVERTISED_TABLE_CAPACITY: u64 = 0;

pub fn encode(fields: &Fields, limit: usize) -> Res<Vec<u8>> {
    if fields.len() > MAX_FIELDS {
        return Err(INVALID.into());
    }
    let mut out = vec![0, 0];
    let mut total = 0;
    for (k, v) in fields {
        total += k.len() + v.len() + 32;
        if total > limit.min(MAX_HEADER_BYTES) {
            return Err("HTTP/3 request headers too large".into());
        }
        let key = k.to_ascii_lowercase();
        let sensitive = matches!(
            key.as_str(),
            "authorization" | "proxy-authorization" | "cookie"
        );
        let value = v.trim_matches([' ', '\t']);
        if !sensitive && let Some(i) = STATIC.iter().position(|(n, v)| *n == key && *v == value) {
            put_int(&mut out, 0xc0, 6, i);
            continue;
        }
        if let Some(i) = STATIC.iter().position(|(n, _)| *n == key) {
            put_int(&mut out, if sensitive { 0x70 } else { 0x50 }, 4, i);
        } else {
            put_int(&mut out, if sensitive { 0x30 } else { 0x20 }, 3, key.len());
            out.extend_from_slice(key.as_bytes());
        }
        put_str(&mut out, value);
    }
    Ok(out)
}
pub fn decode(mut data: &[u8]) -> Res<Fields> {
    if data.len() > MAX_HEADER_BYTES
        || integer(&mut data, 8)? != 0
        || data.first().is_none_or(|b| b & 128 != 0)
        || integer(&mut data, 7)? != 0
    {
        return Err(INVALID.into());
    }
    let mut total = 0;
    let mut fields = Vec::new();
    while let Some(&kind) = data.first() {
        let (key, value) = if kind & 0xc0 == 0xc0 {
            let &(name, value) = STATIC.get(integer(&mut data, 6)?).ok_or(INVALID)?;
            (name.to_owned(), value.to_owned())
        } else {
            let key = if kind & 0xd0 == 0x50 {
                STATIC
                    .get(integer(&mut data, 4)?)
                    .ok_or(INVALID)?
                    .0
                    .to_owned()
            } else if kind & 0xe0 == 0x20 {
                String::from_utf8(string(&mut data, 3)?).map_err(|_| INVALID)?
            } else {
                return Err(INVALID.into());
            };
            let value = string(&mut data, 7)?;
            (key, crate::http1::field_text(&value))
        };
        total += key.len() + value.len() + 32;
        if total > MAX_HEADER_BYTES || fields.len() >= MAX_FIELDS {
            return Err(INVALID.into());
        }
        fields.push((key, value));
    }
    Ok(fields)
}
#[test]
fn static_literal_and_huffman_headers() {
    // RFC 9204 Appendix B.1, literal with name reference.
    let mut section = vec![0, 0, 0x51, 0x0b];
    section.extend_from_slice(b"/index.html");
    assert_eq!(
        decode(&section).unwrap(),
        [(":path".into(), "/index.html".into())]
    );
    assert_eq!(
        decode(&[0, 0, 0xd9]).unwrap(),
        [(":status".into(), "200".into())]
    );
    let huff = [
        0, 0, 0x50, 0x8c, 0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff,
    ];
    assert_eq!(decode(&huff).unwrap()[0].1, "www.example.com");
    let fields = vec![
        (":method".into(), "GET".into()),
        ("cookie".into(), "a=b".into()),
        ("x-demo".into(), "42".into()),
    ];
    let encoded = encode(&fields, 4096).unwrap();
    assert_eq!(encoded[3] & 0xf0, 0x70);
    assert_eq!(decode(&encoded).unwrap(), fields);
    for bad in [
        &[1, 0, 0x80][..],
        &[0, 0, 0x80],
        &[0, 0, 0x10],
        &[0, 0, 0xff, 0x7f],
        &[0, 0, 0x50, 0x89],
    ] {
        assert!(decode(bad).is_err());
    }
}
