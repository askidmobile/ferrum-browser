//! Encoding API. An encoder always writes UTF-8, and a decoder retains
//! incomplete code points only when requested through the stream option.
use crate::JsRuntime;
use crate::value::{JsVal, ObjectKind, TypedKind};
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
        let text = rt.val_to_string(args.first().unwrap_or(&JsVal::Undefined));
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
        let read = text[..written].encode_utf16().count();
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
            ObjectKind::TextDecoder(decoder),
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
