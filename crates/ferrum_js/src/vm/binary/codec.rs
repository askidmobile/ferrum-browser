//! Uint8Array text codecs. Keep the strict JS grammar separate from
//! forgiving network decoding. Each complete chunk commits directly to
//! the view so earlier writes survive a syntax error in a later chunk.
use super::*;
type Value = Result<JsVal, JsVal>;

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

#[derive(Default, Clone, Copy, PartialEq)]
enum Tail {
    #[default]
    Loose,
    Strict,
    Stop,
}
#[derive(Default)]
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
        let mut b = ferrum_net::base64::encode(input);
        if opts.omit {
            while b.ends_with('=') {
                b.pop();
            }
        }
        if opts.url {
            b.replace('+', "-").replace('/', "_")
        } else {
            b
        }
    } else {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(size);
        for &byte in input {
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 15)] as char);
        }
        out
    };
    Ok(JsVal::str(text))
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

fn sextet(c: u8, url: bool) -> Result<u8, ()> {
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
fn skip(input: &[u8], p: &mut usize) {
    while matches!(input.get(*p), Some(b' ' | 9 | 10 | 12 | 13)) {
        *p += 1
    }
}
fn base64(input: &[u8], out: &mut [u8], opt: &Options) -> Count {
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
        let digit = sextet(ch, opt.url).map_err(|_| count)?;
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
