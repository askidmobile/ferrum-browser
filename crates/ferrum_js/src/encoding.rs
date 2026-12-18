//! Encoding API. An encoder always writes UTF-8, and a decoder retains
//! incomplete code points only when requested through the stream option.
use crate::JsRuntime;
use crate::value::{JsString, JsVal, ObjectKind, TypedKind};
use ferrum_net::charset::{Encoding, TextDecoder};

fn option(rt: &mut JsRuntime, args: &[JsVal], key: &str) -> Result<bool, JsVal> {
    if let Some(v @ JsVal::Object(_)) = args.get(1) {
        Ok(rt.get_prop(v, key)?.to_bool())
    } else if matches!(args.get(1), None | Some(JsVal::Undefined | JsVal::Null)) {
        Ok(false)
    } else {
        Err(rt.throw_str("TypeError: encoding options must be an object"))
    }
}

fn assert_encoder(rt: &mut JsRuntime, t: JsVal) -> Result<(), JsVal> {
    if matches!(t,JsVal::Object(id) if matches!(rt.heap[id.0].kind,ObjectKind::TextEncoder)) {
        Ok(())
    } else {
        Err(rt.throw_str("TypeError: invalid TextEncoder receiver"))
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("TextEncoder", proto);
    let ctor = rt.alloc_native_fn("TextEncoder", |rt, _, _| {
        let obj = rt.alloc_obj(
            Some(rt.dom_interfaces["TextEncoder"]),
            ObjectKind::TextEncoder,
        );
        rt.set_prop_raw(obj, "encoding", JsVal::str("utf-8"));
        Ok(JsVal::Object(obj))
    });
    rt.set_prop_raw(proto, "constructor", JsVal::Object(ctor));
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_global("TextEncoder", JsVal::Object(ctor));
    rt.set_native_method(proto, "encode", |rt, t, args| {
        assert_encoder(rt, t)?;
        let text = args
            .first()
            .filter(|v| !matches!(v, JsVal::Undefined))
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        Ok(crate::blob::uint8(rt, text.into_bytes()))
    });
    rt.set_native_method(proto, "encodeInto", |rt, t, args| {
        assert_encoder(rt, t)?;
        let (owned, js_str);
        let text: &str = match args.first() {
            Some(JsVal::Str(s)) => {
                js_str = Some(s);
                s
            }
            v => {
                js_str = None;
                owned = rt.val_to_string(v.unwrap_or(&JsVal::Undefined));
                &owned
            }
        };
        let Some(JsVal::Object(dest)) = args.get(1) else {
            return Err(rt.throw_str("TypeError: expected a Uint8Array destination"));
        };
        let Some((TypedKind::Uint8,buffer,byte_offset,length))=rt.typed_info(*dest)
        else {
            return Err(rt.throw_str("TypeError: expected a Uint8Array destination"));
        };
        rt.require_mutable(&buffer)?;
        let mut written = text.len().min(length);
        while !text.is_char_boundary(written) {
            written -= 1;
        }
        // Only count the UTF-16 units of the prefix actually written into `dest`.
        let read = if written == text.len()
            && let Some(s) = js_str
        {
            s.utf16_len()
        } else {
            JsString::utf16_len_str(&text[..written])
        };
        buffer.write(byte_offset,&text.as_bytes()[..written]);
        let result = rt.alloc_plain_obj();
        rt.set_prop_raw(result, "read", JsVal::Number(read as f64));
        rt.set_prop_raw(result, "written", JsVal::Number(written as f64));
        Ok(JsVal::Object(result))
    });

    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("TextDecoder", proto);
    let ctor = rt.alloc_native_fn("TextDecoder", |rt, _, args| {
        let label = args
            .first()
            .filter(|v| !matches!(v, JsVal::Undefined))
            .map(|v| rt.val_to_string(v))
            .unwrap_or_else(|| "utf-8".into());
        let Some(encoding) = Encoding::parse(&label).filter(|e| *e != Encoding::Replacement) else {
            return Err(rt.throw_str("RangeError: unsupported encoding label"));
        };
        let fatal = option(rt, args, "fatal")?;
        let ignore = option(rt, args, "ignoreBOM")?;
        let decoder = TextDecoder::new(encoding, fatal, ignore);
        let obj = rt.alloc_obj(
            Some(rt.dom_interfaces["TextDecoder"]),
            ObjectKind::TextDecoder(Box::new(decoder)),
        );
        rt.set_prop_raw(obj, "encoding", JsVal::str(encoding.name()));
        rt.set_prop_raw(obj, "fatal", JsVal::Bool(fatal));
        rt.set_prop_raw(obj, "ignoreBOM", JsVal::Bool(ignore));
        Ok(JsVal::Object(obj))
    });
    rt.set_prop_raw(proto, "constructor", JsVal::Object(ctor));
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_global("TextDecoder", JsVal::Object(ctor));
    rt.set_native_method(proto, "decode", |rt, t, args| {
        let bytes = match args.first() {
            None | Some(JsVal::Undefined) => Vec::new(),
            Some(src) => rt
                .extract_buffer_source(src)
                .ok_or_else(|| rt.throw_str("TypeError: expected a BufferSource"))?,
        };
        let stream = option(rt, args, "stream")?;
        if let JsVal::Object(id) = t
            && let ObjectKind::TextDecoder(decoder) = &mut rt.heap[id.0].kind
        {
            return match decoder.decode(&bytes, stream) {
                Ok(s) => Ok(JsVal::str(s)),
                Err(_) => Err(rt.throw_str("TypeError: invalid encoded data")),
            };
        }
        Err(rt.throw_str("TypeError: invalid TextDecoder receiver"))
    });
}

#[cfg(test)]
mod tests {
    use crate::JsRuntime;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    fn eval_str(script: &str) -> String {
        let doc = parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = Url::parse("https://ferrum.local/").unwrap();
        let mut rt = JsRuntime::new(doc, url, HttpClient::new());
        let val = rt.eval_script(script).expect("script should succeed");
        rt.val_to_string(&val)
    }

    #[test]
    fn encode_into_handles_utf8_boundaries_surrogates_and_prefix_counting() {
        let out = eval_str(
            r#"
            const enc = new TextEncoder();
            function probe(str, cap) {
                const backing = new Uint8Array(cap + 2);
                backing.fill(0xAA);
                const dest = backing.subarray(1, 1 + cap);
                const r = enc.encodeInto(str, dest);
                // Guard bytes around subarray must stay untouched
                if (backing[0] !== 0xAA || backing[cap + 1] !== 0xAA) {
                    throw new Error("guard clobbered");
                }
                // Unwritten suffix in dest must remain 0xAA
                for (let i = r.written; i < cap; i++) {
                    if (dest[i] !== 0xAA) throw new Error("suffix clobbered at " + i);
                }
                return r.read + ":" + r.written;
            }
            const results = [
                // Empty and 0-byte dest
                probe("", 0),
                probe("hello", 0),
                // Splitting 2-byte BMP ("aé": 1 + 2 = 3 bytes, 2 UTF-16 units)
                probe("aé", 0),
                probe("aé", 1),
                probe("aé", 2),
                probe("aé", 3),
                probe("aé", 4),
                // Splitting 3-byte BMP ("a€b": 1 + 3 + 1 = 5 bytes, 3 UTF-16 units)
                probe("a€b", 1),
                probe("a€b", 2),
                probe("a€b", 3),
                probe("a€b", 4),
                probe("a€b", 5),
                // Splitting 4-byte astral surrogate pair ("a😀b": 1 + 4 + 1 = 6 bytes, 4 UTF-16 units)
                probe("a😀b", 1),
                probe("a😀b", 2),
                probe("a😀b", 3),
                probe("a😀b", 4),
                probe("a😀b", 5),
                probe("a😀b", 6),
                probe("a😀b", 10),
                // Wide string with lone surrogate ("a\uD800b" -> "a\uFFFD" 1+3+1=5 bytes, 3 UTF-16 units)
                probe("a\uD800b", 2),
                probe("a\uD800b", 3),
                probe("a\uD800b", 4),
                probe("a\uD800b", 5),
                // Long (> 128 bytes) exact fit & mid-emoji truncation
                probe("x".repeat(130) + "😀y", 135),
                probe("x".repeat(130) + "😀y", 134),
                probe("x".repeat(130) + "😀y", 133),
                // Non-string input converted via toString
                probe({ toString() { return "é😀"; } }, 2),
                probe({ toString() { return "é😀"; } }, 5),
                probe({ toString() { return "é😀"; } }, 6),
            ];
            results.join("|");
            "#,
        );
        assert_eq!(
            out,
            [
                "0:0", "0:0",
                "0:0", "1:1", "1:1", "2:3", "2:3",
                "1:1", "1:1", "1:1", "2:4", "3:5",
                "1:1", "1:1", "1:1", "1:1", "3:5", "4:6", "4:6",
                "1:1", "1:1", "2:4", "3:5",
                "133:135", "132:134", "130:130",
                "1:2", "1:2", "3:6",
            ]
            .join("|")
        );
    }
}
