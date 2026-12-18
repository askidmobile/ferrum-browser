//! Strict base64url and JWK (RFC 7517 / W3C WebCrypto) helpers.
use crate::{JsRuntime, JsVal, ObjId};
use ferrum_net::base64;
use std::collections::HashSet;

use super::{dom_err, ec, usage_names, usages_mask_to_js_array};

pub(crate) fn b64url_encode(bytes: &[u8]) -> String {
    base64::encode_with_options(bytes, true, true)
}

/// Strict RFC 7515 / JWK unpadded base64url decoder.
/// Rejects standard `+`/`/`, padding `=`, whitespace, and non-zero trailing bits.
pub(crate) fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let rem = bytes.len() % 4;
    if rem == 1 {
        return None;
    }
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3 + rem.saturating_sub(1));
    let mut chunks = bytes.chunks_exact(4);
    for chunk in chunks.by_ref() {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let c = val(chunk[2])?;
        let d = val(chunk[3])?;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    let tail = chunks.remainder();
    match tail.len() {
        0 => {}
        2 => {
            let a = val(tail[0])?;
            let b = val(tail[1])?;
            if (b & 0x0f) != 0 {
                return None;
            }
            out.push(((a << 2) | (b >> 4)) as u8);
        }
        3 => {
            let a = val(tail[0])?;
            let b = val(tail[1])?;
            let c = val(tail[2])?;
            if (c & 0x03) != 0 {
                return None;
            }
            let n = (a << 12) | (b << 6) | c;
            out.push(((n >> 10) & 0xff) as u8);
            out.push(((n >> 2) & 0xff) as u8);
        }
        _ => unreachable!(),
    }
    Some(out)
}

pub(crate) fn str_opt(rt: &mut JsRuntime, obj: &JsVal, key: &str) -> Result<Option<String>, JsVal> {
    let v = rt.get_prop(obj, key)?;
    if matches!(v, JsVal::Undefined) {
        return Ok(None);
    }
    Ok(Some(rt.checked_text(&v)?.to_string()))
}

pub(crate) fn bool_opt(rt: &mut JsRuntime, obj: &JsVal, key: &str) -> Result<Option<bool>, JsVal> {
    let v = rt.get_prop(obj, key)?;
    if matches!(v, JsVal::Undefined) {
        return Ok(None);
    }
    Ok(Some(v.to_bool()))
}

pub(crate) fn key_ops_opt(rt: &mut JsRuntime, obj: &JsVal) -> Result<Option<Vec<String>>, JsVal> {
    let v = rt.get_prop(obj, "key_ops")?;
    if matches!(v, JsVal::Undefined) {
        return Ok(None);
    }
    let items = rt.iterable_to_vec(&v)?;
    let mut ops = Vec::with_capacity(items.len());
    for item in items {
        ops.push(rt.checked_text(&item)?.to_string());
    }
    Ok(Some(ops))
}

pub(crate) fn b64url_field(rt: &mut JsRuntime, obj: &JsVal, key: &str) -> Result<Vec<u8>, JsVal> {
    let Some(text) = str_opt(rt, obj, key)? else {
        return Err(dom_err(rt, "DataError", &format!("JWK missing '{key}'")));
    };
    b64url_decode(&text)
        .ok_or_else(|| dom_err(rt, "DataError", &format!("Invalid base64url in JWK '{key}'")))
}

pub(crate) fn check_common(
    rt: &mut JsRuntime,
    obj: &JsVal,
    expected_use: &str,
    extractable: bool,
    usages: u8,
) -> Result<(), JsVal> {
    if let Some(u) = str_opt(rt, obj, "use")?
        && usages != 0
        && u != expected_use
    {
        return Err(dom_err(rt, "DataError", "JWK 'use' does not match algorithm"));
    }
    if let Some(ops) = key_ops_opt(rt, obj)? {
        let mut seen = HashSet::with_capacity(ops.len());
        for op in &ops {
            if !seen.insert(op.as_str()) {
                return Err(dom_err(rt, "DataError", "JWK 'key_ops' contains duplicates"));
            }
        }
        for name in usage_names(usages) {
            if !seen.contains(name) {
                return Err(dom_err(
                    rt,
                    "DataError",
                    "Requested key usages are not permitted by JWK 'key_ops'",
                ));
            }
        }
    }
    if let Some(false) = bool_opt(rt, obj, "ext")?
        && extractable
    {
        return Err(dom_err(rt, "DataError", "JWK 'ext' is false"));
    }
    Ok(())
}

pub(crate) fn export_oct(rt: &mut JsRuntime, raw: &[u8], alg: &str, usages: u8) -> JsVal {
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "kty", JsVal::str("oct"));
    rt.set_prop_raw(obj, "k", JsVal::str(b64url_encode(raw)));
    rt.set_prop_raw(obj, "alg", JsVal::str(alg));
    let ops = usages_mask_to_js_array(rt, usages);
    rt.set_prop_raw(obj, "key_ops", JsVal::Object(ops));
    rt.set_prop_raw(obj, "ext", JsVal::Bool(true));
    JsVal::Object(obj)
}

pub(crate) fn export_ec(
    rt: &mut JsRuntime,
    curve: ec::Curve,
    x: &[u8],
    y: &[u8],
    d: Option<&[u8]>,
    usages: u8,
) -> JsVal {
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "kty", JsVal::str("EC"));
    rt.set_prop_raw(obj, "crv", JsVal::str(curve.name()));
    rt.set_prop_raw(obj, "x", JsVal::str(b64url_encode(x)));
    rt.set_prop_raw(obj, "y", JsVal::str(b64url_encode(y)));
    if let Some(d_bytes) = d {
        rt.set_prop_raw(obj, "d", JsVal::str(b64url_encode(d_bytes)));
    }
    let ops = usages_mask_to_js_array(rt, usages);
    rt.set_prop_raw(obj, "key_ops", JsVal::Object(ops));
    rt.set_prop_raw(obj, "ext", JsVal::Bool(true));
    JsVal::Object(obj)
}

pub(crate) fn export_jwk_bytes(rt: &mut JsRuntime, obj: ObjId) -> Result<Vec<u8>, JsVal> {
    let json = crate::vm::json_stringify(rt, JsVal::Undefined, &[JsVal::Object(obj)])?;
    let JsVal::Str(s) = json else {
        return Err(dom_err(rt, "OperationError", "Failed to serialize JWK"));
    };
    Ok(s.to_string().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_b64url_roundtrip_and_rejection() {
        for raw in [b"".as_slice(), b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0xfb, 0xff, 0xfe]] {
            let enc = b64url_encode(raw);
            assert!(!enc.contains(['=', '+', '/']));
            assert_eq!(b64url_decode(&enc).as_deref(), Some(raw));
        }
        // Padding, standard alphabet, whitespace, invalid length, non-zero trailing bits must fail.
        for bad in ["Zg==", "Zm8=", "+A", "/A", "Zm 8", "A", "AB", "AAB"] {
            assert!(b64url_decode(bad).is_none(), "should reject {bad:?}");
        }
    }
}
