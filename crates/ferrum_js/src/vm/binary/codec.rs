//! Uint8Array text codecs. Keep the strict JS grammar separate from
//! forgiving network decoding. Each complete chunk commits directly to
//! the view so earlier writes survive a syntax error in a later chunk.
use super::*;
type Value = Result<JsVal, JsVal>;

const INVALID_U32: u32 = 0x8000_0000;
const INVALID_U8: u8 = 0xFF;

struct DecodeTables {
    d: [u32; 1024],
    scalar: [u8; 256],
}

const fn build_decode_tables(url: bool) -> DecodeTables {
    let mut d = [INVALID_U32; 1024];
    let mut scalar = [INVALID_U8; 256];

    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let val = match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' if !url => Some(62),
            b'/' if !url => Some(63),
            b'-' if url => Some(62),
            b'_' if url => Some(63),
            _ => None,
        };
        if let Some(s) = val {
            let v = s as u32;
            scalar[i] = s;
            d[i] = v << 2;
            d[256 + i] = (v >> 4) | ((v & 0x0F) << 12);
            d[512 + i] = ((v >> 2) << 8) | ((v & 0x03) << 22);
            d[768 + i] = v << 16;
        }
        i += 1;
    }

    DecodeTables { d, scalar }
}

const DECODE_STD: DecodeTables = build_decode_tables(false);
const DECODE_URL: DecodeTables = build_decode_tables(true);

const HEX_PAIRS: [[u8; 2]; 256] = {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut table = [[0u8; 2]; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = [DIGITS[i >> 4], DIGITS[i & 0x0F]];
        i += 1;
    }
    table
};

const HEX_INVALID_U16: u16 = 0x0100;

const HEX_HI: [u16; 256] = {
    let mut table = [HEX_INVALID_U16; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = match b {
            b'0'..=b'9' => ((b - b'0') as u16) << 4,
            b'A'..=b'F' => ((b - b'A' + 10) as u16) << 4,
            b'a'..=b'f' => ((b - b'a' + 10) as u16) << 4,
            _ => HEX_INVALID_U16,
        };
        i += 1;
    }
    table
};

const HEX_LO: [u16; 256] = {
    let mut table = [HEX_INVALID_U16; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = match b {
            b'0'..=b'9' => (b - b'0') as u16,
            b'A'..=b'F' => (b - b'A' + 10) as u16,
            b'a'..=b'f' => (b - b'a' + 10) as u16,
            _ => HEX_INVALID_U16,
        };
        i += 1;
    }
    table
};

pub(super) fn install(rt: &mut JsRuntime) {
    let proto = rt.dom_interfaces["Uint8Array"];
    let JsVal::Object(ctor) = rt.heap[proto.0].props["constructor"].value else {
        return;
    };
    for (owner, key, len, method) in [
        (ctor, "fromBase64", 1, decode::<true, false> as NativeFn),
        (ctor, "fromHex", 1, decode::<false, false>),
        (proto, "setFromBase64", 1, decode::<true, true>),
        (proto, "setFromHex", 1, decode::<false, true>),
        (proto, "toBase64", 0, encode::<true>),
        (proto, "toHex", 0, encode::<false>),
    ] {
        rt.set_native_method(owner, key, method);
        if let JsVal::Object(f) = rt.heap[owner.0].props[key].value {
            rt.heap[f.0].native_length = len;
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Tail {
    #[default]
    Loose,
    Strict,
    Stop,
}
#[derive(Default, Clone, Copy)]
struct Options {
    url: bool,
    omit: bool,
    tail: Tail,
}

fn options(rt: &mut JsRuntime, val: Option<&JsVal>, encode: bool) -> Result<Options, JsVal> {
    let Some(v) = val.filter(|v| !matches!(v, JsVal::Undefined)) else {
        return Ok(Options::default());
    };
    if !matches!(v, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: expected a Base64 options object"));
    }
    let url = match rt.get_prop(v, "alphabet")? {
        JsVal::Undefined => false,
        JsVal::Str(s) if &*s == "base64" => false,
        JsVal::Str(s) if &*s == "base64url" => true,
        _ => return Err(rt.throw_str("TypeError: invalid Base64 alphabet")),
    };
    if encode {
        return Ok(Options {
            url,
            omit: rt.get_prop(v, "omitPadding")?.to_bool(),
            tail: Tail::Loose,
        });
    }
    let tail = match rt.get_prop(v, "lastChunkHandling")? {
        JsVal::Undefined => Tail::Loose,
        JsVal::Str(s) if &*s == "loose" => Tail::Loose,
        JsVal::Str(s) if &*s == "strict" => Tail::Strict,
        JsVal::Str(s) if &*s == "stop-before-partial" => Tail::Stop,
        _ => return Err(rt.throw_str("TypeError: invalid Base64 chunk policy")),
    };
    Ok(Options {
        url,
        omit: false,
        tail,
    })
}

fn receiver(rt: &mut JsRuntime, t: &JsVal, write: bool) -> Result<BufferView, JsVal> {
    let (TypedKind::Uint8, view) = descriptor(rt, t)? else {
        return Err(rt.throw_str("TypeError: expected a Uint8Array"));
    };
    if write {
        rt.require_mutable(&view.buffer)?;
    }
    Ok(view)
}

#[inline]
fn hex_encode_into(input: &[u8], out: &mut [u8]) {
    let needed = input.len() * 2;
    assert!(
        out.len() >= needed,
        "hex output buffer too small: need {needed}, got {}",
        out.len()
    );
    let out = &mut out[..needed];
    for (&byte, dst) in input.iter().zip(out.chunks_exact_mut(2)) {
        let pair = HEX_PAIRS[byte as usize];
        dst[0] = pair[0];
        dst[1] = pair[1];
    }
}

fn hex_encode(input: &[u8]) -> String {
    let size = input.len() * 2;
    if size == 0 {
        return String::new();
    }
    let mut out = Vec::with_capacity(size);
    if size <= 64 {
        let mut buf = [0u8; 64];
        hex_encode_into(input, &mut buf[..size]);
        out.extend_from_slice(&buf[..size]);
    } else {
        let mut buf = [0u8; 256];
        let mut chunks = input.chunks_exact(128);
        for chunk in &mut chunks {
            hex_encode_into(chunk, &mut buf);
            out.extend_from_slice(&buf);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let rem_size = rem.len() * 2;
            hex_encode_into(rem, &mut buf[..rem_size]);
            out.extend_from_slice(&buf[..rem_size]);
        }
    }
    debug_assert_eq!(out.len(), size);
    // SAFETY: `hex_encode_into` only writes ASCII lowercase hex digits `'0'..='9'` and `'a'..='f'`.
    unsafe { String::from_utf8_unchecked(out) }
}

fn encode<const BASE64: bool>(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let view = receiver(rt, &t, false)?;
    let opts = if BASE64 {
        options(rt, args.first(), true)?
    } else {
        Options::default()
    };
    let n = live(rt, &view)?;
    let size = if BASE64 { n.div_ceil(3) * 4 } else { n * 2 };
    if size > MAX_CONCAT {
        return Err(rt.throw_str("RangeError: encoded text is too long"));
    }
    let raw = view.buffer.borrow();
    let input = &raw[view.byte_offset..view.byte_offset + n];
    let text = if BASE64 {
        ferrum_net::base64::encode_with_options(input, opts.url, opts.omit)
    } else {
        hex_encode(input)
    };
    Ok(JsVal::Str(JsString::from_ascii_owned(text)))
}

fn decode<const BASE64: bool, const INTO: bool>(
    rt: &mut JsRuntime,
    t: JsVal,
    args: &[JsVal],
) -> Value {
    let dest = if INTO {
        Some(receiver(rt, &t, true)?)
    } else {
        None
    };
    let Some(JsVal::Str(s)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a string"));
    };
    let opts = if BASE64 {
        options(rt, args.get(1), false)?
    } else {
        Options::default()
    };
    let run = |out: &mut [u8]| {
        if BASE64 {
            base64(s.as_bytes(), out, &opts)
        } else {
            hex(s, out)
        }
    };
    if let Some(view) = dest {
        // Options getters may resize or detach the original buffer.
        let n = live(rt, &view)?;
        let result = if view.buffer.is_shared() {
            // A syntax error still commits the decoded prefix. Do not
            // overwrite a concurrent store to an undecoded suffix.
            let mut bytes = allocate_bytes(rt, n.min(s.len()))?;
            let result = run(&mut bytes);
            let written = match result {
                Ok((_, count)) | Err(count) => count,
            };
            view.buffer.write(view.byte_offset, &bytes[..written]);
            result
        } else {
            run(&mut view.buffer.local_mut()[view.byte_offset..view.byte_offset + n])
        };
        let (read, written) =
            result.map_err(|_| rt.throw_str("SyntaxError: invalid encoded data"))?;
        let id = rt.alloc_plain_obj();
        rt.set_prop_raw(id, "read", JsVal::Number(read as f64));
        rt.set_prop_raw(id, "written", JsVal::Number(written as f64));
        Ok(JsVal::Object(id))
    } else {
        let max = if BASE64 {
            s.len().div_ceil(4) * 3
        } else {
            s.len() / 2
        };
        let mut data = allocate_bytes(rt, max)?;
        let (_, written) =
            run(&mut data).map_err(|_| rt.throw_str("SyntaxError: invalid encoded data"))?;
        data.truncate(written);
        Ok(wrap_view(rt, TypedKind::Uint8, BufferView::fixed(data)))
    }
}

type Count = Result<(usize, usize), usize>;
fn hex(input: &JsString, out: &mut [u8]) -> Count {
    if !input.utf16_len().is_multiple_of(2) {
        return Err(0);
    }
    let bytes = input.as_bytes();
    let max_bytes = out.len().min(bytes.len() / 2);
    let dst = &mut out[..max_bytes];
    let src = &bytes[..max_bytes * 2];
    let mut count = 0usize;

    // Fast path: 8 hex characters -> 4 output bytes (no bounds checks, no shifts, no spills).
    // On any invalid character, stop without writing so the scalar tail commits the exact valid prefix.
    for (out4, in8) in dst.chunks_exact_mut(4).zip(src.chunks_exact(8)) {
        let b0 = HEX_HI[in8[0] as usize] | HEX_LO[in8[1] as usize];
        let b1 = HEX_HI[in8[2] as usize] | HEX_LO[in8[3] as usize];
        let b2 = HEX_HI[in8[4] as usize] | HEX_LO[in8[5] as usize];
        let b3 = HEX_HI[in8[6] as usize] | HEX_LO[in8[7] as usize];
        if ((b0 | b1 | b2 | b3) & HEX_INVALID_U16) != 0 {
            break;
        }
        out4.copy_from_slice(&[b0 as u8, b1 as u8, b2 as u8, b3 as u8]);
        count += 4;
    }

    for (dst_byte, pair) in dst[count..].iter_mut().zip(src[count * 2..].chunks_exact(2)) {
        let v = HEX_HI[pair[0] as usize] | HEX_LO[pair[1] as usize];
        if (v & HEX_INVALID_U16) != 0 {
            return Err(count);
        }
        *dst_byte = v as u8;
        count += 1;
    }
    Ok((count * 2, count))
}

#[inline]
fn decode_block16_into(src: &[u8], dst: &mut [u8], d: &[u32; 1024]) -> bool {
    let n0 = d[src[0] as usize]
        | d[256 + src[1] as usize]
        | d[512 + src[2] as usize]
        | d[768 + src[3] as usize];
    let n1 = d[src[4] as usize]
        | d[256 + src[5] as usize]
        | d[512 + src[6] as usize]
        | d[768 + src[7] as usize];
    let n2 = d[src[8] as usize]
        | d[256 + src[9] as usize]
        | d[512 + src[10] as usize]
        | d[768 + src[11] as usize];
    let n3 = d[src[12] as usize]
        | d[256 + src[13] as usize]
        | d[512 + src[14] as usize]
        | d[768 + src[15] as usize];
    if ((n0 | n1 | n2 | n3) & INVALID_U32) != 0 {
        return false;
    }
    let w0 = n0 | (n1 << 24);
    let w1 = (n1 >> 8) | (n2 << 16);
    let w2 = (n2 >> 16) | (n3 << 8);
    dst[0..4].copy_from_slice(&w0.to_le_bytes());
    dst[4..8].copy_from_slice(&w1.to_le_bytes());
    dst[8..12].copy_from_slice(&w2.to_le_bytes());
    true
}

#[inline]
fn decode_block4(src: &[u8], d: &[u32; 1024]) -> Option<[u8; 3]> {
    let n = d[src[0] as usize]
        | d[256 + src[1] as usize]
        | d[512 + src[2] as usize]
        | d[768 + src[3] as usize];
    if (n & INVALID_U32) != 0 {
        return None;
    }
    let b = n.to_le_bytes();
    Some([b[0], b[1], b[2]])
}

#[inline]
fn skip(input: &[u8], p: &mut usize) {
    while matches!(input.get(*p), Some(b' ' | 9 | 10 | 12 | 13)) {
        *p += 1
    }
}

fn base64(input: &[u8], out: &mut [u8], opt: &Options) -> Count {
    let table = if opt.url { &DECODE_URL } else { &DECODE_STD };
    let d = &table.d;
    let (mut i, mut read, mut count) = (0, 0, 0);
    let (mut value, mut digits) = (0u32, 0usize);
    while count < out.len() {
        skip(input, &mut i);
        if digits == 0 {
            loop {
                let blocks = ((out.len() - count) / 12).min((input.len() - i) / 16);
                if blocks > 0 {
                    let mut done = 0usize;
                    let in_slice = &input[i..i + blocks * 16];
                    let out_slice = &mut out[count..count + blocks * 12];
                    for (src, dst) in in_slice.chunks_exact(16).zip(out_slice.chunks_exact_mut(12)) {
                        if !decode_block16_into(src, dst, d) {
                            break;
                        }
                        done += 1;
                    }
                    if done > 0 {
                        count += done * 12;
                        i += done * 16;
                        read = i;
                    }
                }
                let blocks4 = ((out.len() - count) / 3).min((input.len() - i) / 4);
                if blocks4 > 0 {
                    let mut done4 = 0usize;
                    let in_slice = &input[i..i + blocks4 * 4];
                    let out_slice = &mut out[count..count + blocks4 * 3];
                    for (src, dst) in in_slice.chunks_exact(4).zip(out_slice.chunks_exact_mut(3)) {
                        if let Some(block) = decode_block4(src, d) {
                            dst.copy_from_slice(&block);
                            done4 += 1;
                        } else {
                            break;
                        }
                    }
                    if done4 > 0 {
                        count += done4 * 3;
                        i += done4 * 4;
                        read = i;
                    }
                }
                if count == out.len() {
                    return Ok((read, count));
                }
                let before = i;
                skip(input, &mut i);
                if i == before {
                    break;
                }
            }
        }
        let Some(&ch) = input.get(i) else {
            if digits == 0 {
                return Ok((i, count));
            }
            if opt.tail == Tail::Stop {
                return Ok((read, count));
            }
            if opt.tail == Tail::Strict || digits == 1 {
                return Err(count);
            }
            break;
        };
        i += 1;
        if ch == b'=' {
            if digits < 2 {
                return Err(count);
            }
            skip(input, &mut i);
            if digits == 2 {
                if i == input.len() && opt.tail == Tail::Stop {
                    return Ok((read, count));
                }
                if input.get(i) != Some(&b'=') {
                    return Err(count);
                }
                i += 1;
                skip(input, &mut i);
            }
            if i != input.len() {
                return Err(count);
            }
            break;
        }
        let digit = table.scalar[ch as usize];
        if digit >= 64 {
            return Err(count);
        }
        if digits == out.len() - count + 1 {
            return Ok((read, count));
        }
        value = (value << 6) | u32::from(digit);
        digits += 1;
        if digits == 4 {
            out[count..count + 3].copy_from_slice(&value.to_be_bytes()[1..]);
            count += 3;
            read = i;
            digits = 0;
            value = 0;
        }
    }
    if count == out.len() {
        return Ok((read, count));
    }
    let bits = if digits == 2 { 4 } else { 2 };
    if opt.tail == Tail::Strict && value & ((1 << bits) - 1) != 0 {
        return Err(count);
    }
    let bytes = (value >> bits).to_be_bytes();
    let len = digits - 1;
    out[count..count + len].copy_from_slice(&bytes[4 - len..]);
    Ok((i, count + len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    fn hex_encode_ref(input: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(input.len() * 2);
        for &byte in input {
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 15)] as char);
        }
        out
    }

    fn hex_decode_ref(input: &JsString, out: &mut [u8]) -> Count {
        if !input.utf16_len().is_multiple_of(2) {
            return Err(0);
        }
        fn nibble(b: u8) -> Result<u8, ()> {
            match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'A'..=b'F' => Ok(b - b'A' + 10),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                _ => Err(()),
            }
        }
        let mut count = 0;
        for (dst, pair) in out.iter_mut().zip(input.as_bytes().chunks_exact(2)) {
            *dst = nibble(pair[0]).map_err(|_| count)? << 4 | nibble(pair[1]).map_err(|_| count)?;
            count += 1;
        }
        Ok((count * 2, count))
    }

    fn sextet_ref(c: u8, url: bool) -> Result<u8, ()> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' if !url => Ok(62),
            b'/' if !url => Ok(63),
            b'-' if url => Ok(62),
            b'_' if url => Ok(63),
            _ => Err(()),
        }
    }

    fn base64_decode_ref(input: &[u8], out: &mut [u8], opt: &Options) -> Count {
        let (mut i, mut read, mut count) = (0, 0, 0);
        let (mut value, mut digits) = (0u32, 0usize);
        while count < out.len() {
            skip(input, &mut i);
            let Some(&ch) = input.get(i) else {
                if digits == 0 {
                    return Ok((i, count));
                }
                if opt.tail == Tail::Stop {
                    return Ok((read, count));
                }
                if opt.tail == Tail::Strict || digits == 1 {
                    return Err(count);
                }
                break;
            };
            i += 1;
            if ch == b'=' {
                if digits < 2 {
                    return Err(count);
                }
                skip(input, &mut i);
                if digits == 2 {
                    if i == input.len() && opt.tail == Tail::Stop {
                        return Ok((read, count));
                    }
                    if input.get(i) != Some(&b'=') {
                        return Err(count);
                    }
                    i += 1;
                    skip(input, &mut i);
                }
                if i != input.len() {
                    return Err(count);
                }
                break;
            }
            let digit = sextet_ref(ch, opt.url).map_err(|_| count)?;
            if digits == out.len() - count + 1 {
                return Ok((read, count));
            }
            value = (value << 6) | u32::from(digit);
            digits += 1;
            if digits == 4 {
                out[count..count + 3].copy_from_slice(&value.to_be_bytes()[1..]);
                count += 3;
                read = i;
                digits = 0;
                value = 0;
            }
        }
        if count == out.len() {
            return Ok((read, count));
        }
        let bits = if digits == 2 { 4 } else { 2 };
        if opt.tail == Tail::Strict && value & ((1 << bits) - 1) != 0 {
            return Err(count);
        }
        let bytes = (value >> bits).to_be_bytes();
        let len = digits - 1;
        out[count..count + len].copy_from_slice(&bytes[4 - len..]);
        Ok((i, count + len))
    }

    fn to_base64_ref(input: &[u8], url: bool, omit: bool) -> String {
        let mut b = ferrum_net::base64::encode(input);
        if omit {
            while b.ends_with('=') {
                b.pop();
            }
        }
        if url {
            b.replace('+', "-").replace('/', "_")
        } else {
            b
        }
    }

    fn btoa_ref(s: &str) -> Result<String, ()> {
        if s.chars().any(|c| c as u32 > 255) {
            return Err(());
        }
        let latin1: Vec<u8> = s.chars().map(|c| c as u8).collect();
        Ok(ferrum_net::base64::encode(&latin1))
    }

    fn atob_ref(s: &str) -> Result<String, ()> {
        let clean = s.replace([' ', '\t', '\n', '\r', '\x0c'], "");
        let data = if clean.len().is_multiple_of(4) {
            clean
                .strip_suffix("==")
                .or_else(|| clean.strip_suffix('='))
                .unwrap_or(&clean)
        } else {
            &clean
        };
        if data.len() % 4 == 1
            || !data
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
        {
            return Err(());
        }
        let bytes = ferrum_net::base64::decode(data).map_err(|_| ())?;
        Ok(bytes.into_iter().map(|b| b as char).collect())
    }

    fn seeded_bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn test_rt() -> JsRuntime {
        let mut http = ferrum_net::HttpClient::new();
        http.embedder_policy = ferrum_net::EmbedderPolicy::RequireCorp;
        JsRuntime::new_document(
            ferrum_html::parse_html("<body>"),
            ferrum_net::Url::parse("https://test.example/").unwrap(),
            http,
            true,
        )
    }

    fn run_js(rt: &mut JsRuntime, code: &str) -> Result<String, String> {
        match rt.eval_script(code) {
            Ok(v) => Ok(rt.val_to_string(&v)),
            Err(e) => Err(format!("{e:?}")),
        }
    }

    #[test]
    fn rfc4648_base64_and_hex_vectors() {
        let b64_vectors: &[(&[u8], &str, &str)] = &[
            (b"", "", ""),
            (b"f", "Zg==", "66"),
            (b"fo", "Zm8=", "666f"),
            (b"foo", "Zm9v", "666f6f"),
            (b"foob", "Zm9vYg==", "666f6f62"),
            (b"fooba", "Zm9vYmE=", "666f6f6261"),
            (b"foobar", "Zm9vYmFy", "666f6f626172"),
            (&[0xFB, 0xFF, 0xFE], "+//+", "fbfffe"),
        ];
        for &(raw, std_b64, hex_str) in b64_vectors {
            assert_eq!(hex_encode(raw), hex_str);
            assert_eq!(hex_encode(raw), hex_encode_ref(raw));

            let mut out = vec![0xA5u8; raw.len() + 8];
            let res = hex(&JsString::from(hex_str), &mut out[4..4 + raw.len()]);
            assert_eq!(res, Ok((hex_str.len(), raw.len())));
            assert_eq!(&out[4..4 + raw.len()], raw);
            assert!(out[..4].iter().all(|&b| b == 0xA5));
            assert!(out[4 + raw.len()..].iter().all(|&b| b == 0xA5));

            let mut b64_out = vec![0xA5u8; raw.len() + 8];
            let opt = Options::default();
            let bres = base64(std_b64.as_bytes(), &mut b64_out[4..4 + raw.len()], &opt);
            assert_eq!(bres, Ok((std_b64.len(), raw.len())));
            assert_eq!(&b64_out[4..4 + raw.len()], raw);
            assert!(b64_out[..4].iter().all(|&b| b == 0xA5));
            assert!(b64_out[4 + raw.len()..].iter().all(|&b| b == 0xA5));
        }
    }

    #[test]
    fn hex_encode_and_decode_differential_lengths_and_guard_bytes() {
        const GUARD: u8 = 0xA5;
        const LEAD: usize = 32;
        const TRAIL: usize = 32;

        let mut lengths: Vec<usize> = (0..=100).collect();
        lengths.extend_from_slice(&[127, 128, 129, 255, 256, 257, 4095, 4096, 4097]);

        for &len in &lengths {
            let raw = seeded_bytes(0xAE00_0000 + len as u64, len);
            let expected = hex_encode_ref(&raw);
            let got = hex_encode(&raw);
            assert_eq!(got, expected, "hex_encode mismatch len={len}");

            let mut enc_buf = vec![GUARD; LEAD + len * 2 + TRAIL];
            hex_encode_into(&raw, &mut enc_buf[LEAD..LEAD + len * 2]);
            assert!(enc_buf[..LEAD].iter().all(|&b| b == GUARD));
            assert_eq!(&enc_buf[LEAD..LEAD + len * 2], expected.as_bytes());
            assert!(enc_buf[LEAD + len * 2..].iter().all(|&b| b == GUARD));

            // Mixed case hex decode across exact, shorter, and longer output capacities.
            let mixed: String = got
                .bytes()
                .enumerate()
                .map(|(idx, b)| {
                    if idx % 3 == 0 {
                        (b as char).to_ascii_uppercase()
                    } else {
                        b as char
                    }
                })
                .collect();
            let js = JsString::from(mixed);
            let out_lens: Vec<usize> = if len <= 20 {
                (0..=len + 2).collect()
            } else {
                vec![0, 1, 7, 8, 9, len - 1, len, len + 4]
            };
            for out_len in out_lens {
                let mut ref_buf = vec![GUARD; LEAD + out_len + TRAIL];
                let mut new_buf = vec![GUARD; LEAD + out_len + TRAIL];
                let r_ref = hex_decode_ref(&js, &mut ref_buf[LEAD..LEAD + out_len]);
                let r_new = hex(&js, &mut new_buf[LEAD..LEAD + out_len]);
                assert_eq!(r_new, r_ref, "hex decode len={len} out_len={out_len}");
                assert_eq!(new_buf, ref_buf, "hex buffer len={len} out_len={out_len}");
            }
        }

        // Sweep invalid bytes at every offset of a 24-char hex string (crossing the 16-char block)
        // and verify exact partial write + untouched suffix.
        let valid_hex = "0123456789abcdefABCDEF00";
        for pos in 0..valid_hex.len() {
            for bad in [b'g', b'G', b'/', b':', b' ', b'\n', b'=', 0x00, 0x7F] {
                let mut bytes = valid_hex.as_bytes().to_vec();
                bytes[pos] = bad;
                let js = JsString::from(String::from_utf8(bytes).unwrap());
                for out_len in [0, 1, 4, 8, 12, 16] {
                    let mut ref_buf = vec![GUARD; LEAD + out_len + TRAIL];
                    let mut new_buf = vec![GUARD; LEAD + out_len + TRAIL];
                    let r_ref = hex_decode_ref(&js, &mut ref_buf[LEAD..LEAD + out_len]);
                    let r_new = hex(&js, &mut new_buf[LEAD..LEAD + out_len]);
                    assert_eq!(r_new, r_ref, "bad hex pos={pos} byte={bad} out={out_len}");
                    assert_eq!(new_buf, ref_buf, "bad hex buf pos={pos} byte={bad} out={out_len}");
                }
            }
        }

        // Odd lengths, non-ASCII UTF-8, and lone surrogates (`Wide`).
        let edge_inputs = [
            JsString::from("a"),
            JsString::from("abc"),
            JsString::from("é"),      // 1 UTF-16 unit (odd), 2 UTF-8 bytes
            JsString::from("aaé"),    // 3 UTF-16 units (odd)
            JsString::from("aa😀"),   // 4 UTF-16 units (even)
            JsString::from("0123456789abcdef😀"),
            JsString::from_units(&[b'a' as u16, 0xD800]),
            JsString::from_units(&[b'6' as u16, b'1' as u16, 0xD800]),
            JsString::from_units(&[b'6' as u16, b'1' as u16, 0xD800, b'6' as u16]),
        ];
        for js in &edge_inputs {
            for out_len in [0, 1, 2, 10] {
                let mut ref_buf = vec![GUARD; LEAD + out_len + TRAIL];
                let mut new_buf = vec![GUARD; LEAD + out_len + TRAIL];
                let r_ref = hex_decode_ref(js, &mut ref_buf[LEAD..LEAD + out_len]);
                let r_new = hex(js, &mut new_buf[LEAD..LEAD + out_len]);
                assert_eq!(r_new, r_ref, "edge hex out={out_len}");
                assert_eq!(new_buf, ref_buf, "edge hex buf out={out_len}");
            }
        }
    }

    #[test]
    fn base64_decode_differential_all_options_boundaries_and_errors() {
        const GUARD: u8 = 0xA5;
        const LEAD: usize = 32;
        const TRAIL: usize = 32;

        let check_case = |input: &[u8], out_len: usize, opt: &Options, label: &str| {
            let mut ref_buf = vec![GUARD; LEAD + out_len + TRAIL];
            let mut new_buf = vec![GUARD; LEAD + out_len + TRAIL];
            let r_ref = base64_decode_ref(input, &mut ref_buf[LEAD..LEAD + out_len], opt);
            let r_new = base64(input, &mut new_buf[LEAD..LEAD + out_len], opt);
            assert_eq!(
                r_new, r_ref,
                "result mismatch {label} url={} tail={:?} out_len={out_len}",
                opt.url, opt.tail
            );
            assert_eq!(
                new_buf, ref_buf,
                "buffer mismatch {label} url={} tail={:?} out_len={out_len}",
                opt.url, opt.tail
            );
        };

        // Lengths 0..=100 plus block boundaries, both alphabets, with/without padding, all tail policies.
        let mut lengths: Vec<usize> = (0..=100).collect();
        lengths.extend_from_slice(&[143, 144, 145, 255, 256, 4095, 4096]);
        for &len in &lengths {
            let raw = seeded_bytes(0xB640_0000 + len as u64, len);
            for url in [false, true] {
                for omit in [false, true] {
                    let encoded = ferrum_net::base64::encode_with_options(&raw, url, omit);
                    assert_eq!(encoded, to_base64_ref(&raw, url, omit));
                    let out_lens: Vec<usize> = if len <= 20 {
                        (0..=len + 3).collect()
                    } else {
                        vec![0, 1, 2, 3, 11, 12, 13, len - 1, len, len + 3]
                    };
                    for tail in [Tail::Loose, Tail::Strict, Tail::Stop] {
                        let opt = Options { url, omit: false, tail };
                        for &out_len in &out_lens {
                            check_case(encoded.as_bytes(), out_len, &opt, "roundtrip");
                        }
                    }
                }
            }
        }

        // Exhaustive edge-case corpus: padding, trailing bits, whitespace, cross-alphabet, errors.
        let corpus: &[&[u8]] = &[
            b"",
            b"   \t\r\n\x0C  ",
            b"=",
            b"==",
            b"===",
            b"====",
            b"A",
            b"A=",
            b"A==",
            b"A===",
            b"AB",
            b"AB=",
            b"AB==",
            b"AB===",
            b"AB= ",
            b"A B = =",
            b"AB==  \r\n",
            b"AB==CD",
            b"AB=C",
            b"ABC",
            b"ABC=",
            b"ABC==",
            b"ABC=D",
            b"AA==",
            b"AAA=",
            b"AQ==",
            b"AB==", // non-zero trailing bits (4 bits)
            b"ABB=", // non-zero trailing bits (2 bits)
            b"QUJD   ",
            b"   QUJD   ",
            b"QUJD\r\nYWJj\tZGVm\x0C Z2hp",
            b"Q U J D Y W J j Z G V m",
            b"QUJDQUJDQUJDQUJD   ",
            b"QUJDQUJDQUJDQUJDQUJ=",
            b"QUJDQUJDQUJDQUJDQU==",
            b"QUJDQUJDQUJDQUJDQ===",
            b"QUJDQUJDQUJDQUJDQUJ!",
            b"QUJDQUJ!QUJDQUJDQUJD",
            b"+/+/+/+/+/+/+/+/+/+/",
            b"-_-_-_-_-_-_-_-_-_-_",
            b"QUJDQUJDQUJDQUJD+/==",
            b"QUJDQUJDQUJDQUJD-_==",
            b"QUJD\x0BYWJj", // VT is NOT HTML whitespace
            b"QUJD\xC2\xA0YWJj", // NBSP is NOT HTML whitespace
            b"QUJDQUJDQUJDQUJD\nQUJDQUJDQUJDQUJD\r\nAB==",
        ];
        for &case in corpus {
            for url in [false, true] {
                for tail in [Tail::Loose, Tail::Strict, Tail::Stop] {
                    let opt = Options { url, omit: false, tail };
                    for out_len in [0, 1, 2, 3, 4, 5, 11, 12, 13, 15, 24, 40] {
                        check_case(case, out_len, &opt, "corpus");
                    }
                }
            }
        }

        // Sweep every single byte 0..=255 at every offset inside a 24-char Base64 block (crossing 16-char boundary).
        let base_std = ferrum_net::base64::encode_with_options(&seeded_bytes(0x7777, 18), false, false);
        for pos in 0..base_std.len() {
            for b in 0u8..=255 {
                let mut mutated = base_std.as_bytes().to_vec();
                mutated[pos] = b;
                for url in [false, true] {
                    for tail in [Tail::Loose, Tail::Strict, Tail::Stop] {
                        let opt = Options { url, omit: false, tail };
                        for out_len in [0, 2, 3, 12, 18, 20] {
                            check_case(&mutated, out_len, &opt, "sweep");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn js_codec_contracts_resize_detach_shared_max_concat_and_atob_btoa() {
        let mut rt = test_rt();

        // 1. Resize & detach in options getters for toBase64 / setFromBase64.
        assert_eq!(
            run_js(
                &mut rt,
                r#"(() => {
                const out = [];
                // Shrink buffer in omitPadding getter before encoding
                const ab1 = new ArrayBuffer(8, { maxByteLength: 16 });
                const u1 = new Uint8Array(ab1);
                u1.set([102, 111, 111, 98, 97, 114, 1, 2]);
                out.push(u1.toBase64({ get omitPadding() { ab1.resize(3); return true; } }));

                // Shrink buffer in alphabet getter before setFromBase64
                const ab2 = new ArrayBuffer(8, { maxByteLength: 16 });
                const u2 = new Uint8Array(ab2);
                u2.fill(0xAA);
                const r2 = u2.setFromBase64("Zm9vYmFy", { get alphabet() { ab2.resize(3); return "base64"; } });
                out.push(`${r2.read}:${r2.written}:${u2.toHex()}`);

                // Detach buffer in lastChunkHandling getter -> TypeError
                const ab3 = new ArrayBuffer(8);
                const u3 = new Uint8Array(ab3);
                try {
                    u3.setFromBase64("Zm9v", { get lastChunkHandling() { ab3.transfer(); return "loose"; } });
                    out.push("no-throw");
                } catch (e) {
                    out.push(e.name);
                }

                // Detach buffer in toBase64 getter -> TypeError
                const ab4 = new ArrayBuffer(4);
                const u4 = new Uint8Array(ab4);
                try {
                    u4.toBase64({ get alphabet() { ab4.transfer(); return "base64"; } });
                    out.push("no-throw");
                } catch (e) {
                    out.push(e.name);
                }
                return out.join("|");
                })()"#
            )
            .unwrap(),
            "Zm9v|4:3:666f6f|TypeError|TypeError"
        );

        // 2. SharedArrayBuffer setFromBase64 / setFromHex partial write leaves suffix untouched.
        assert_eq!(
            run_js(
                &mut rt,
                r#"(() => {
                const sab = new SharedArrayBuffer(10);
                const full = new Uint8Array(sab);
                full.fill(0xEE);
                const view = full.subarray(1, 9);
                const res = [];
                try { view.setFromBase64("QUJD!!"); } catch (e) { res.push(e.name); }
                res.push(full.toHex());
                full.fill(0xDD);
                try { view.setFromHex("0102030405ZZ"); } catch (e) { res.push(e.name); }
                res.push(full.toHex());
                return res.join("|");
                })()"#
            )
            .unwrap(),
            "SyntaxError|ee414243eeeeeeeeeeee|SyntaxError|dd0102030405dddddddd"
        );

        // 3. MAX_CONCAT boundary check for toHex and toBase64.
        assert_eq!(
            run_js(
                &mut rt,
                r#"(() => {
                const errs = [];
                try { new Uint8Array(33554433).toHex(); errs.push("ok"); } catch (e) { errs.push(e.name); }
                try { new Uint8Array(50331649).toBase64(); errs.push("ok"); } catch (e) { errs.push(e.name); }
                return errs.join("|");
                })()"#
            )
            .unwrap(),
            "RangeError|RangeError"
        );

        // 4. Differential tests for global `btoa` and `atob` vs old reference implementation!
        // All Latin-1 bytes 0x00..=0xFF, lengths 0..=40, non-ASCII rejections, padding & whitespace.
        let mut all_latin1 = String::with_capacity(384);
        for b in 0u8..=255 {
            all_latin1.push(b as char);
        }
        let expected_latin1_b64 = btoa_ref(&all_latin1).unwrap();
        let js_latin1_lit = {
            let mut s = String::from("\"");
            for b in 0u8..=255 {
                s.push_str(&format!("\\x{b:02x}"));
            }
            s.push('"');
            s
        };
        let got_b64 = run_js(&mut rt, &format!("btoa({js_latin1_lit})")).unwrap();
        assert_eq!(got_b64, expected_latin1_b64);
        let roundtrip_ok = run_js(
            &mut rt,
            &format!("atob(btoa({js_latin1_lit})) === {js_latin1_lit}"),
        )
        .unwrap();
        assert_eq!(roundtrip_ok, "true");

        // Lengths 0..=64 ASCII and mixed Latin-1 through btoa/atob
        for len in 0..=64usize {
            let raw = seeded_bytes(0xA70B_0000 + len as u64, len);
            let latin1_str: String = raw.iter().map(|&b| b as char).collect();
            let lit = {
                let mut s = String::from("\"");
                for &b in &raw {
                    s.push_str(&format!("\\x{b:02x}"));
                }
                s.push('"');
                s
            };
            let ref_b64 = btoa_ref(&latin1_str).unwrap();
            let got = run_js(&mut rt, &format!("btoa({lit})")).unwrap();
            assert_eq!(got, ref_b64, "btoa mismatch len={len}");
            let got_rt = run_js(&mut rt, &format!("atob({got:?}) === {lit}")).unwrap();
            assert_eq!(got_rt, "true", "atob roundtrip mismatch len={len}");
        }

        // Mixed ASCII (>16 bytes) + Latin-1 + ASCII + invalid >0xFF at end
        assert_eq!(
            run_js(
                &mut rt,
                r#"(() => {
                const res = [];
                res.push(btoa());
                res.push(btoa(undefined));
                res.push(btoa(12345));
                res.push(btoa({ toString() { return "hi"; } }));
                res.push(atob());
                for (const bad of ["\u0100", "aaaaaaaaaaaaaaaa\u0100", "Ж", "😀", String.fromCharCode(0xD800)]) {
                    try { btoa(bad); res.push("ok"); } catch (e) { res.push(e.name); }
                }
                return res.join("|");
                })()"#
            )
            .unwrap(),
            "|dW5kZWZpbmVk|MTIzNDU=|aGk=||InvalidCharacterError|InvalidCharacterError|InvalidCharacterError|InvalidCharacterError|InvalidCharacterError"
        );

        // Differential test for `atob` on tricky padding, whitespace, URL alphabet, invalid chars.
        let atob_cases = [
            "",
            "   \t\r\n\x0C  ",
            "Zg",
            " Zg ",
            "Zg=",
            "Zg==",
            "Zg===",
            "Z g = =",
            "Zm8",
            "Zm8=",
            "Zm8==",
            "Zm9v",
            "Zm9v=",
            "Zm9v==",
            "AB==",
            "AB=C",
            "A",
            "A===",
            "====",
            "abc_",
            "abc-",
            "QUJD\r\nYWJj\tZGVm\x0C Z2hp",
            "QUJDQUJDQUJDQUJDQUJD\nYWJj",
            "QUJD\x0BYWJj",
            "QUJD\u{00A0}YWJj",
            "QUJDQUJDQUJDQUJD!",
            "+/+/",
            "////",
            "AAAAAAAAAAAAAAAA////BBBBBBBBBBBBBBBB==",
            "AAAAAAAAAAAAAAAA////BBBBBBBBBBBBBB==",
        ];
        for case in atob_cases {
            let expected = atob_ref(case);
            let lit = {
                let mut s = String::from("\"");
                for ch in case.chars() {
                    let cp = ch as u32;
                    if cp < 0x100 {
                        s.push_str(&format!("\\x{cp:02x}"));
                    } else {
                        s.push_str(&format!("\\u{:04x}", cp));
                    }
                }
                s.push('"');
                s
            };
            let actual = run_js(&mut rt, &format!("atob({lit})"));
            match (expected, actual) {
                (Ok(exp), Ok(act)) => assert_eq!(act, exp, "atob ok mismatch case={case:?}"),
                (Err(()), Err(_)) => {}
                (exp, act) => panic!("atob mismatch case={case:?}: ref={exp:?} new={act:?}"),
            }
        }
    }

    #[test]
    #[ignore = "CPU timing for release builds (§7.4)"]
    fn codec_a7_benchmark() {
        let sizes = [0usize, 16, 256, 4096, 1_048_576];
        let pairs = 11usize;

        fn stats(mut v: Vec<f64>) -> (f64, f64) {
            v.sort_by(|a, b| a.total_cmp(b));
            let med = v[v.len() / 2];
            let iqr = v[(v.len() * 3) / 4] - v[v.len() / 4];
            (med, iqr)
        }

        fn bench_ab_ba(
            pairs: usize,
            iters: usize,
            mut old_fn: impl FnMut(),
            mut new_fn: impl FnMut(),
        ) -> (f64, f64, f64, f64) {
            for _ in 0..3 {
                old_fn();
                new_fn();
            }
            let mut old_t = Vec::with_capacity(pairs);
            let mut new_t = Vec::with_capacity(pairs);
            for p in 0..pairs {
                let mut run_old = || {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        old_fn();
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let mut run_new = || {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        new_fn();
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    old_t.push(run_old());
                    new_t.push(run_new());
                } else {
                    new_t.push(run_new());
                    old_t.push(run_old());
                }
            }
            let (om, oiqr) = stats(old_t);
            let (nm, niqr) = stats(new_t);
            (om, oiqr, nm, niqr)
        }

        for &size in &sizes {
            let raw = seeded_bytes(0xC0DEC_0000 + size as u64, size);
            let b64_std = ferrum_net::base64::encode_with_options(&raw, false, false);
            let b64_url = ferrum_net::base64::encode_with_options(&raw, true, true);
            let hex_str = hex_encode(&raw);
            let hex_js = JsString::from(hex_str.clone());

            // Verify equivalence before timing
            assert_eq!(b64_url, to_base64_ref(&raw, true, true));
            assert_eq!(hex_str, hex_encode_ref(&raw));
            let mut out_a = vec![0u8; size];
            let mut out_b = vec![0u8; size];
            let opt_std = Options::default();
            assert_eq!(
                base64(b64_std.as_bytes(), &mut out_a, &opt_std),
                base64_decode_ref(b64_std.as_bytes(), &mut out_b, &opt_std)
            );
            assert_eq!(out_a, out_b);
            assert_eq!(
                hex(&hex_js, &mut out_a),
                hex_decode_ref(&hex_js, &mut out_b)
            );
            assert_eq!(out_a, out_b);

            let iters = match size {
                0..=256 => 20_000,
                4096 => 2_000,
                _ => 20,
            };

            let (om, oiqr, nm, niqr) = bench_ab_ba(
                pairs,
                iters,
                || {
                    black_box(to_base64_ref(black_box(&raw), true, true));
                },
                || {
                    black_box(ferrum_net::base64::encode_with_options(
                        black_box(&raw),
                        true,
                        true,
                    ));
                },
            );
            println!(
                "toBase64(url,omit) size={size}B: old={om:.1}ns (IQR {oiqr:.1}) new={nm:.1}ns (IQR {niqr:.1}) speedup={:.2}x",
                om / nm.max(1e-9)
            );

            let (om, oiqr, nm, niqr) = bench_ab_ba(
                pairs,
                iters,
                || {
                    black_box(hex_encode_ref(black_box(&raw)));
                },
                || {
                    black_box(hex_encode(black_box(&raw)));
                },
            );
            println!(
                "toHex size={size}B: old={om:.1}ns (IQR {oiqr:.1}) new={nm:.1}ns (IQR {niqr:.1}) speedup={:.2}x",
                om / nm.max(1e-9)
            );

            let mut dst1 = vec![0u8; size];
            let mut dst2 = vec![0u8; size];
            let (om, oiqr, nm, niqr) = bench_ab_ba(
                pairs,
                iters,
                || {
                    black_box(base64_decode_ref(
                        black_box(b64_std.as_bytes()),
                        black_box(&mut dst1),
                        &opt_std,
                    ))
                    .unwrap();
                },
                || {
                    black_box(base64(
                        black_box(b64_std.as_bytes()),
                        black_box(&mut dst2),
                        &opt_std,
                    ))
                    .unwrap();
                },
            );
            println!(
                "fromBase64(std) size={size}B: old={om:.1}ns (IQR {oiqr:.1}) new={nm:.1}ns (IQR {niqr:.1}) speedup={:.2}x",
                om / nm.max(1e-9)
            );

            let (om, oiqr, nm, niqr) = bench_ab_ba(
                pairs,
                iters,
                || {
                    black_box(hex_decode_ref(black_box(&hex_js), black_box(&mut dst1))).unwrap();
                },
                || {
                    black_box(hex(black_box(&hex_js), black_box(&mut dst2))).unwrap();
                },
            );
            println!(
                "fromHex size={size}B: old={om:.1}ns (IQR {oiqr:.1}) new={nm:.1}ns (IQR {niqr:.1}) speedup={:.2}x",
                om / nm.max(1e-9)
            );
        }

        // JS-visible end-to-end timing for 256B, 4096B and 1MB across Uint8Array codecs + btoa/atob.
        let mut rt = test_rt();
        for &(size, iters) in &[(256usize, 2000usize), (4096, 500), (1_048_576, 10)] {
            rt.eval_script(&format!(
                r#"
                var __buf = new Uint8Array({size});
                for (let i = 0; i < __buf.length; i++) __buf[i] = (i * 131 + 17) & 0xFF;
                var __b64 = __buf.toBase64();
                var __b64url = __buf.toBase64({{ alphabet: "base64url", omitPadding: true }});
                var __hex = __buf.toHex();
                var __dst = new Uint8Array({size});
                var __ascii = "A".repeat({size});
                var __ascii_b64 = btoa(__ascii);
                "#
            ))
            .unwrap();
            for (name, expr) in [
                ("js_toBase64_url_omit", "__buf.toBase64({ alphabet: 'base64url', omitPadding: true }).length"),
                ("js_fromBase64", "Uint8Array.fromBase64(__b64).length"),
                ("js_setFromBase64", "__dst.setFromBase64(__b64).written"),
                ("js_toHex", "__buf.toHex().length"),
                ("js_fromHex", "Uint8Array.fromHex(__hex).length"),
                ("js_setFromHex", "__dst.setFromHex(__hex).written"),
                ("js_btoa_ascii", "btoa(__ascii).length"),
                ("js_atob_ascii", "atob(__ascii_b64).length"),
            ] {
                let parsed = crate::vm::parse_script(expr).unwrap();
                for _ in 0..3 {
                    black_box(rt.eval_parsed(&parsed, 1_000_000).unwrap());
                }
                let mut samples = Vec::with_capacity(pairs);
                for _ in 0..pairs {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        black_box(rt.eval_parsed(&parsed, 1_000_000).unwrap());
                    }
                    samples.push(t0.elapsed().as_nanos() as f64 / iters as f64);
                }
                let (med, iqr) = stats(samples);
                println!("{name} size={size}B: median={med:.1}ns (IQR {iqr:.1}ns)");
            }
        }
    }
}
