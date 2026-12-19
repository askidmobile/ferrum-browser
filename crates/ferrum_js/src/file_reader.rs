//! Asynchronous FileReader for in-memory Blob and File values. The task
//! carries an immutable byte range. A replacement read invalidates the old
//! generation, including loadend after a callback starts another read.
use crate::{
    JsRuntime, JsVal, ObjId, blob, channels, events, value::ObjectKind,
    web_apis::throw_dom_exception,
};
use ferrum_net::charset::{Encoding, TextDecoder};
use std::rc::Rc;

enum Output {
    Text(Option<Encoding>),
    DataUrl,
    Bytes,
    BinaryString,
}
pub(crate) struct Read {
    pub(crate) id: ObjId,
    serial: u64,
    blob: Rc<blob::Blob>,
    output: Output,
}
type V = Result<JsVal, JsVal>;
fn current(rt: &JsRuntime, id: ObjId, serial: u64) -> bool {
    matches!(rt.heap[id.0].kind,ObjectKind::FileReader{serial:n,..} if n==serial)
}
fn reader(rt: &mut JsRuntime, this: JsVal) -> Result<(ObjId, u64, u8), JsVal> {
    if let JsVal::Object(o) = this
        && let ObjectKind::FileReader { serial, state } = rt.heap[o.0].kind
    {
        return Ok((o, serial, state));
    }
    Err(rt.throw_str("TypeError: expected a FileReader"))
}
fn update(rt: &mut JsRuntime, id: ObjId, serial: u64, state: u8, result: JsVal) {
    rt.heap[id.0].kind = ObjectKind::FileReader { serial, state };
    rt.set_prop_raw(id, "readyState", JsVal::Number(state as f64));
    rt.set_prop_raw(id, "result", result);
    rt.set_prop_raw(id, "error", JsVal::Null);
}
fn start(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], output: Output) -> V {
    let (id, serial, state) = reader(rt, this)?;
    let Some(blob) = args.first().and_then(|v| blob::read(rt, v)) else {
        return Err(rt.throw_str("TypeError: expected a Blob"));
    };
    if state == 1 {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    if rt.reads.len() >= 512 {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let serial = serial.wrapping_add(1);
    update(rt, id, serial, 1, JsVal::Null);
    rt.reads.push_back(Read {
        id,
        serial,
        blob,
        output,
    });
    Ok(JsVal::Undefined)
}
fn fire(rt: &mut JsRuntime, id: ObjId, ty: &str, loaded: usize, total: usize) {
    let ev = events::progress(rt, ty, loaded, total as u64);
    events::dispatch(rt, id, ev);
    rt.drain_microtasks();
}
fn abort(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> V {
    let (id, serial, state) = reader(rt, this)?;
    if state == 1 {
        rt.reads.retain(|r| r.id != id);
        let n = serial.wrapping_add(1);
        update(rt, id, n, 2, JsVal::Null);
        let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        rt.with_realm(realm, |rt| {
            fire(rt, id, "abort", 0, 0);
            if current(rt, id, n) {
                fire(rt, id, "loadend", 0, 0);
            }
        });
    } else {
        rt.set_prop_raw(id, "result", JsVal::Null);
    }
    Ok(JsVal::Undefined)
}
fn decode(data: &[u8], mime: &str, label: Option<Encoding>) -> String {
    let enc = if data.starts_with(&[0xef, 0xbb, 0xbf]) {
        Encoding::Utf8
    } else if data.starts_with(&[0xff, 0xfe]) {
        Encoding::Utf16Le
    } else if data.starts_with(&[0xfe, 0xff]) {
        Encoding::Utf16Be
    } else {
        label
            .or_else(|| {
                mime.split(';').skip(1).find_map(|item| {
                    let (k, v) = item.split_once('=')?;
                    if k.trim().eq_ignore_ascii_case("charset") {
                        Encoding::parse(v.trim().trim_matches('"'))
                    } else {
                        None
                    }
                })
            })
            .unwrap_or(Encoding::Utf8)
    };
    TextDecoder::new(enc, false, false)
        .decode(data, false)
        .unwrap_or_default()
}
fn finish(rt: &mut JsRuntime, read: Read) {
    let Read {
        id,
        serial,
        blob,
        output,
    } = read;
    let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
    if !current(rt, id, serial) || (realm != 0 && !rt.realms.is_active(realm)) {
        return;
    }
    let bytes = blob.bytes();
    let total = bytes.len();
    fire(rt, id, "loadstart", 0, total);
    if !current(rt, id, serial) || (realm != 0 && !rt.realms.is_active(realm)) {
        return;
    }
    if total != 0 {
        fire(rt, id, "progress", total, total);
        if !current(rt, id, serial) || (realm != 0 && !rt.realms.is_active(realm)) {
            return;
        }
    }
    let result = match output {
        Output::Text(label) => JsVal::str(decode(bytes, &blob.mime, label)),
        Output::DataUrl => JsVal::str(format!(
            "data:{};base64,{}",
            blob.mime,
            ferrum_net::base64::encode(bytes)
        )),
        Output::Bytes => blob::buffer(rt, bytes.to_vec()),
        Output::BinaryString => {
            JsVal::str(bytes.iter().copied().map(char::from).collect::<String>())
        }
    };
    update(rt, id, serial, 2, result);
    fire(rt, id, "load", total, total);
    if current(rt, id, serial) && (realm == 0 || rt.realms.is_active(realm)) {
        fire(rt, id, "loadend", total, total);
    }
}
pub(crate) fn discard_realm(rt: &mut JsRuntime, realm: u16) {
    rt.reads
        .retain(|r| rt.heap.get(r.id.0).map_or(0, |o| o.realm) != realm);
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let deadline = rt.now_ms() + 16.0;
    tick_inner(rt, deadline, 32, false)
}

pub(crate) fn tick_budgeted(rt: &mut JsRuntime, deadline: f64, max_reads: usize) -> bool {
    tick_inner(rt, deadline, max_reads.max(1), true)
}

fn tick_inner(rt: &mut JsRuntime, deadline: f64, max_reads: usize, respect_yield: bool) -> bool {
    let batch = rt.reads.len();
    if batch == 0 {
        return false;
    }
    let mut ran = false;
    for _ in 0..batch.min(max_reads) {
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (ran
                && ((respect_yield && crate::interrupt::yield_requested())
                    || rt.now_ms() >= deadline))
        {
            break;
        }
        let Some(task) = rt.reads.pop_front() else {
            break;
        };
        let realm = rt.heap.get(task.id.0).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            continue;
        }
        ran = true;
        rt.step_budget = rt.task_budget();
        rt.with_realm(realm, |rt| finish(rt, task));
    }
    ran
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let (ctor, p) = channels::interface(
        rt,
        "FileReader",
        |rt, _, _| {
            let id = rt.alloc_obj(Some(rt.dom_interfaces["FileReader"]), ObjectKind::Ordinary);
            update(rt, id, 0, 0, JsVal::Null);
            Ok(JsVal::Object(id))
        },
        true,
    );
    for (name, value) in [("EMPTY", 0.), ("LOADING", 1.), ("DONE", 2.)] {
        for o in [ctor, p] {
            rt.set_prop_raw(o, name, JsVal::Number(value));
        }
    }
    for k in [
        "onabort",
        "onload",
        "onloadstart",
        "onprogress",
        "onloadend",
        "onerror",
    ] {
        rt.set_hidden(p, k, JsVal::Null);
    }
    rt.set_native_method(p, "abort", abort);
    rt.set_native_method(p, "readAsDataURL", |rt, t, a| {
        start(rt, t, a, Output::DataUrl)
    });
    rt.set_native_method(p, "readAsArrayBuffer", |rt, t, a| {
        start(rt, t, a, Output::Bytes)
    });
    rt.set_native_method(p, "readAsBinaryString", |rt, t, a| {
        start(rt, t, a, Output::BinaryString)
    });
    rt.set_native_method(p, "readAsText", |rt, t, a| {
        let label = a.get(1).and_then(|v| Encoding::parse(&rt.val_to_string(v)));
        start(rt, t, a, Output::Text(label))
    });
}
