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
    fn push_text(&mut self, s: &str) -> bool {
        if self.text.len() + self.units.len() * 2 + s.len() > MAX_CONCAT {
            return false;
        }
        if self.units.is_empty() {
            self.text.push_str(s);
        } else {
            self.units.extend(s.encode_utf16());
        }
        true
    }
    fn push(&mut self, item: &JsString) -> bool {
        if self.text.len() + self.units.len() * 2 + item.len() > MAX_CONCAT {
            return false;
        }
        if let Some(raw) = item.raw_units() {
            self.units.extend(self.text.encode_utf16());
            self.text.clear();
            self.units.extend_from_slice(raw);
        } else if self.units.is_empty() {
            self.text.push_str(item);
        } else {
            self.units.extend(item.encode_utf16());
        }
        true
    }
    fn append(&mut self, rt: &mut JsRuntime, item: &JsString) -> Result<(), JsVal> {
        if self.push(item) {
            Ok(())
        } else {
            Err(rt.throw_str("RangeError: invalid string length"))
        }
    }
    fn finish(self) -> JsVal {
        JsVal::Str(JsString::finish_literal(self.units, self.text))
    }
}

enum DenseStep {
    Done,
    Fallback,
    Overflow,
}

// Dense arrays of primitive values are the overwhelmingly common join input.
// Reading their slots directly avoids per-element generic property lookup,
// ToString dispatch and prototype walks. Any element that could run user code
// (objects, symbols, accessors, holes, sparse storage) aborts before any
// observable effect and falls back to the fully general JoinIndexedProperties.
fn dense_join(
    rt: &mut JsRuntime,
    id: ObjId,
    len: usize,
    separator: &JsString,
) -> Result<Option<JsVal>, JsVal> {
    {
        let o = &rt.heap[id.0];
        let ObjectKind::Array(items) = &o.kind else {
            return Ok(None);
        };
        if !o.props.is_empty()
            || o.has_holes()
            || o.sparse_len() as usize > len
            || items.len() != len
        {
            return Ok(None);
        }
    }
    // Fast path for the common case of a dense array of ASCII strings with
    // an ASCII separator: compute the exact output size in one validation
    // pass, then copy into a single pre-sized string.
    if separator.ascii_len().is_some() {
        enum AsciiStep {
            Done(JsVal),
            Fallback,
            Overflow,
        }
        let step = {
            let o = &rt.heap[id.0];
            let ObjectKind::Array(items) = &o.kind else {
                return Ok(None);
            };
            let sep_bytes = separator.len();
            let mut total = sep_bytes.saturating_mul(len.saturating_sub(1));
            let mut all_ascii = true;
            for slot in items.iter() {
                match slot {
                    JsVal::Str(s) => {
                        if let Some(n) = s.ascii_len() {
                            total = match total.checked_add(n) {
                                Some(v) => v,
                                None => {
                                    all_ascii = false;
                                    break;
                                }
                            };
                        } else {
                            all_ascii = false;
                            break;
                        }
                    }
                    _ => {
                        all_ascii = false;
                        break;
                    }
                }
            }
            if all_ascii {
                if total > MAX_CONCAT {
                    AsciiStep::Overflow
                } else {
                    let mut text = String::with_capacity(total);
                    for (i, slot) in items.iter().enumerate() {
                        if i > 0 {
                            text.push_str(separator);
                        }
                        if let JsVal::Str(s) = slot {
                            text.push_str(&s);
                        }
                    }
                    AsciiStep::Done(JsVal::Str(JsString::from_ascii_owned(text)))
                }
            } else {
                AsciiStep::Fallback
            }
        };
        match step {
            AsciiStep::Done(value) => return Ok(Some(value)),
            AsciiStep::Fallback => {}
            AsciiStep::Overflow => {
                return Err(rt.throw_str("RangeError: invalid string length"));
            }
        }
    }
    let mut out = Builder::default();
    let mut first = true;
    let mut i = 0usize;
    while i < len {
        // Process in bounded chunks so a huge pure join remains interruptible.
        let end = (i + 1024).min(len);
        let mut status = DenseStep::Done;
        {
            let o = &rt.heap[id.0];
            let ObjectKind::Array(items) = &o.kind else {
                return Ok(None);
            };
            for j in i..end {
                let Some(slot) = items.get(j) else {
                    status = DenseStep::Fallback;
                    break;
                };
                if !first && !out.push(separator) {
                    status = DenseStep::Overflow;
                    break;
                }
                first = false;
                let ok = match slot {
                    JsVal::Str(s) => out.push(&s),
                    JsVal::Number(n) => {
                        let text = crate::vm::format_js_number(n);
                        out.push_text(&text)
                    }
                    JsVal::Bool(b) => out.push_text(if b { "true" } else { "false" }),
                    JsVal::Null | JsVal::Undefined => true,
                    _ => {
                        status = DenseStep::Fallback;
                        break;
                    }
                };
                if !ok {
                    status = DenseStep::Overflow;
                    break;
                }
            }
        }
        match status {
            DenseStep::Done => {}
            DenseStep::Fallback => return Ok(None),
            DenseStep::Overflow => {
                return Err(rt.throw_str("RangeError: invalid string length"));
            }
        }
        i = end;
        rt.check_budget()?;
    }
    Ok(Some(out.finish()))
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
    if locale.is_none() && let Some(value) = dense_join(rt, id, len, &separator)? {
        return Ok(value);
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
