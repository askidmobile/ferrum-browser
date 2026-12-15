//! JoinIndexedProperties observes the original length and reads the current
//! value of each property. A getter, a conversion, or a locale method can
//! change the receiver before its next element is read.
use super::*;

#[derive(Default)]
struct Builder {
    units: Vec<u16>,
    text: String,
}
impl Builder {
    fn append(&mut self, rt: &mut JsRuntime, item: &JsString) -> Result<(), JsVal> {
        if self.text.len() + self.units.len() * 2 + item.len() > MAX_CONCAT {
            return Err(rt.throw_str("RangeError: invalid string length"));
        }
        if let Some(raw) = item.raw_units() {
            self.units.extend(self.text.encode_utf16());
            self.text.clear();
            self.units.extend_from_slice(raw);
        } else {
            self.text.push_str(item)
        }
        Ok(())
    }
    fn finish(self) -> JsVal {
        JsVal::Str(JsString::finish_literal(self.units, self.text))
    }
}

pub(in crate::vm) fn indexed(
    rt: &mut JsRuntime,
    receiver: JsVal,
    len: usize,
    separator: JsString,
    locale: Option<&[JsVal]>,
) -> ValueResult {
    let JsVal::Object(id) = receiver else {
        unreachable!()
    };
    if rt.joining.contains(&id) {
        return Ok(JsVal::str(""));
    }
    let options = locale.map(|args| {
        [
            args.first().cloned().unwrap_or(JsVal::Undefined),
            args.get(1).cloned().unwrap_or(JsVal::Undefined),
        ]
    });
    rt.joining.push(id);
    let result = (|| {
        let mut out = Builder::default();
        for i in 0..len {
            if i % 128 == 0 {
                rt.check_budget()?
            }
            if i > 0 {
                out.append(rt, &separator)?
            }
            let mut val = rt.get_computed(&receiver, JsVal::Number(i as f64))?;
            if val.is_nullish() {
                continue;
            }
            if let Some(args) = &options {
                let JsVal::Object(method) = rt.get_prop(&val, "toLocaleString")? else {
                    return Err(rt.throw_str("TypeError: expected toLocaleString"));
                };
                val = rt.call_function(method, val, args)?;
            }
            let text = rt.checked_text(&val)?;
            out.append(rt, &text)?;
        }
        Ok(out.finish())
    })();
    rt.joining.pop();
    result
}
fn join(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], locale: bool) -> ValueResult {
    if t.is_nullish() {
        return Err(rt.throw_str("TypeError: invalid array receiver"));
    }
    let obj = primitives::object(rt, JsVal::Undefined, &[t])?;
    let n = length(rt, &obj)?;
    let sep = if !locale && let Some(v) = args.first().filter(|v| !matches!(v, JsVal::Undefined)) {
        rt.checked_text(v)?
    } else {
        JsString::from(",")
    };
    indexed(rt, obj, n, sep, locale.then_some(args))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let proto = rt.array_proto;
    rt.set_native_method(proto, "join", |rt, t, a| join(rt, t, a, false));
    rt.set_native_method(proto, "toLocaleString", |rt, t, a| join(rt, t, a, true));
    if let JsVal::Object(id) = rt.heap[proto.0].props["join"].value {
        rt.heap[id.0].native_length = 1;
    }
}
