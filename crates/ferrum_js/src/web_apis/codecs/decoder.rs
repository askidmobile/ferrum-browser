use super::*;
use ferrum_media::{Codec, Decoder};
use std::{collections::VecDeque, sync::mpsc::TryRecvError};
use worker::{Command, Notice, Pipe};

pub(super) struct Handle {
    output: ObjId,
    error: ObjId,
    closed: bool,
    key_required: bool,
    pipe: Option<Pipe>,
    queued: usize,
    pending: usize,
    flushes: VecDeque<ObjId>,
    notify: bool,
}
impl Handle {
    pub(super) fn busy(&self) -> bool {
        self.pending != 0 || self.notify
    }
    pub(super) fn edges(&self) -> impl Iterator<Item = ObjId> + '_ {
        [self.error, self.output]
            .into_iter()
            .chain(self.flushes.iter().copied())
    }
    fn state(&self) -> &'static str {
        if self.closed {
            "closed"
        } else if self.pipe.is_some() {
            "configured"
        } else {
            "unconfigured"
        }
    }
    fn submit(&mut self, cmd: Command) -> bool {
        if self.pending >= worker::MAX_PENDING {
            return false;
        }
        if self
            .pipe
            .as_ref()
            .is_some_and(|s| s.commands.try_send(cmd).is_ok())
        {
            self.pending += 1;
            true
        } else {
            false
        }
    }
}
fn decoder(rt: &mut JsRuntime, t: &JsVal) -> Result<ObjId, JsVal> {
    let id = object(rt, t)?;
    if rt.video_codecs.decoders.contains_key(&id) {
        Ok(id)
    } else {
        Err(invalid(rt))
    }
}
fn create(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ResultVal {
    let init = first(a);
    object(rt, init)?;
    let mut cb = |name: &str| {
        let func = rt.get_prop(init, name)?;
        let f = object(rt, &func)?;
        if rt.is_callable(f) {
            Ok(f)
        } else {
            Err(invalid(rt))
        }
    };
    let error = cb("error")?;
    let output = cb("output")?;
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces["VideoDecoder"]),
        ObjectKind::Ordinary,
    );
    rt.video_codecs.decoders.insert(
        id,
        Handle {
            output,
            error,
            closed: false,
            key_required: true,
            pipe: None,
            pending: 0,
            queued: 0,
            flushes: VecDeque::new(),
            notify: false,
        },
    );
    Ok(JsVal::Object(id))
}
fn vp9(codec: &str) -> bool {
    let Some(rest) = codec.strip_prefix("vp09.00.") else {
        return false;
    };
    let mut fields = rest.split('.');
    if !matches!(
        fields.next(),
        Some("10" | "11" | "20" | "21" | "30" | "31" | "40" | "41" | "50" | "51" | "52")
    ) || fields.next() != Some("08")
    {
        return false;
    }
    // Optional chroma, primaries, transfer, matrix, and range fields.
    let Some(chroma) = fields.next() else {
        return true;
    };
    matches!(chroma, "00" | "01")
        && matches!(fields.next(), Some("01" | "02" | "06"))
        && matches!(fields.next(), Some("01" | "02" | "06" | "13"))
        && matches!(fields.next(), Some("01" | "02" | "06"))
        && matches!(fields.next(), Some("00" | "01"))
        && fields.next().is_none()
}
fn config(rt: &mut JsRuntime, v: &JsVal) -> Result<(bool, ObjId), JsVal> {
    object(rt, v)?;
    let codec = rt.get_prop(v, "codec")?;
    if matches!(codec, JsVal::Undefined) {
        return Err(invalid(rt));
    }
    let codec = rt.checked_text(&codec)?;
    if codec.trim().is_empty() {
        return Err(invalid(rt));
    }
    let copy = rt.alloc_plain_obj();
    let mut eligible = vp9(&codec);
    rt.set_prop_raw(copy, "codec", JsVal::Str(codec));
    for (a, b) in [
        ("codedWidth", "codedHeight"),
        ("displayAspectWidth", "displayAspectHeight"),
    ] {
        if let Some((x, y)) = size(rt, v, a, b)? {
            eligible &= a == "codedWidth" && worker::supported_size(x, y);
            rt.set_prop_raw(copy, a, JsVal::Number(x as f64));
            rt.set_prop_raw(copy, b, JsVal::Number(y as f64));
        }
    }
    let accel = rt.get_prop(v, "hardwareAcceleration")?;
    if !matches!(accel, JsVal::Undefined) {
        let value = rt.checked_text(&accel)?;
        match &*value {
            "no-preference" => {}
            "prefer-hardware" | "prefer-software" => eligible = false,
            _ => return Err(invalid(rt)),
        }
        rt.set_prop_raw(copy, "hardwareAcceleration", JsVal::Str(value));
    }
    let latency = rt.get_prop(v, "optimizeForLatency")?;
    if !matches!(latency, JsVal::Undefined) {
        rt.set_prop_raw(copy, "optimizeForLatency", JsVal::Bool(latency.to_bool()))
    }
    let desc = rt.get_prop(v, "description")?;
    if !matches!(desc, JsVal::Undefined) {
        let (buf, at, len) = view(rt, &desc)?;
        if len > MAX_CHUNK {
            return Err(quota(rt));
        }
        let bytes = rt.alloc_obj(None, ObjectKind::ArrayBuffer(buf.copy(at..at + len).into()));
        rt.set_prop_raw(copy, "description", JsVal::Object(bytes));
    }
    for k in ["colorSpace", "rotation", "flip"] {
        let x = rt.get_prop(v, k)?;
        if !matches!(x, JsVal::Undefined) {
            eligible &= match k {
                "rotation" => rt.number_checked(&x)? == 0.,
                "flip" => !x.to_bool(),
                _ => false,
            };
        }
    }
    Ok((eligible && Decoder::supports(Codec::Vp9), copy))
}
fn supports(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ResultVal {
    let result = config(rt, first(a)).map(|(supported, dict)| {
        let o = rt.alloc_plain_obj();
        rt.set_prop_raw(o, "config", JsVal::Object(dict));
        rt.set_prop_raw(o, "supported", JsVal::Bool(supported));
        JsVal::Object(o)
    });
    promise(rt, result)
}
fn configure(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    let id = decoder(rt, &t)?;
    let (supported, _) = config(rt, first(a))?;
    if rt.video_codecs.decoders[&id].closed {
        return Err(state_error(rt));
    }
    if rt.video_codecs.decoders[&id].pipe.is_none() {
        let pipe = worker::spawn(rt)?;
        rt.video_codecs.decoders.get_mut(&id).unwrap().pipe = Some(pipe);
    }
    let h = rt.video_codecs.decoders.get_mut(&id).unwrap();
    if !h.submit(Command::Configure(supported)) {
        return Err(quota(rt));
    }
    h.key_required = true;
    Ok(JsVal::Undefined)
}
fn decode(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    let id = decoder(rt, &t)?;
    let input = chunk(rt, first(a))?;
    let h = rt.video_codecs.decoders.get_mut(&id).unwrap();
    if h.pipe.is_none() {
        return Err(state_error(rt));
    }
    if h.key_required && !input.key || input.key && worker::dimensions(&input.data.data).is_none() {
        return Err(dom(rt, 0, "DataError"));
    }
    if !h.submit(Command::Decode(input)) {
        return Err(quota(rt));
    }
    h.key_required = false;
    h.queued += 1;
    Ok(JsVal::Undefined)
}
fn flush(rt: &mut JsRuntime, t: &JsVal) -> ResultVal {
    let id = decoder(rt, t)?;
    let h = rt.video_codecs.decoders.get_mut(&id).unwrap();
    if h.pipe.is_none() {
        return Err(state_error(rt));
    }
    if !h.submit(Command::Flush) {
        return Err(quota(rt));
    }
    h.key_required = true;
    let p = rt.create_promise(PromiseState::Pending);
    rt.video_codecs
        .decoders
        .get_mut(&id)
        .unwrap()
        .flushes
        .push_back(p);
    Ok(JsVal::Object(p))
}
fn stop(rt: &mut JsRuntime, id: ObjId, closed: bool, err: Option<JsVal>) {
    let h = rt.video_codecs.decoders.get_mut(&id).unwrap();
    h.pipe = None;
    h.closed = closed;
    h.notify |= h.queued != 0;
    h.pending = 0;
    h.queued = 0;
    let flushes = std::mem::take(&mut h.flushes);
    if !flushes.is_empty() {
        let error = err.unwrap_or_else(|| dom(rt, 20, "AbortError"));
        for p in flushes {
            rt.settle_promise(p, error.clone(), true)
        }
    }
}
fn reset(rt: &mut JsRuntime, t: JsVal, closed: bool) -> ResultVal {
    let id = decoder(rt, &t)?;
    if rt.video_codecs.decoders[&id].closed {
        return Err(state_error(rt));
    }
    stop(rt, id, closed, None);
    Ok(JsVal::Undefined)
}
fn call(rt: &mut JsRuntime, cb: ObjId, v: JsVal) {
    if let Err(e) = rt.call_function(cb, JsVal::Undefined, &[v]) {
        rt.report_exception(e)
    }
}
fn process(rt: &mut JsRuntime, id: ObjId) -> bool {
    let Some(h) = rt.video_codecs.decoders.get_mut(&id) else {
        return false;
    };
    if std::mem::take(&mut h.notify) {
        let ev = crate::events::create(rt, "dequeue", true);
        crate::events::dispatch(rt, id, ev);
        return true;
    }
    let Some(pipe) = &h.pipe else { return false };
    let notice = match pipe.notices.try_recv() {
        Ok(msg) => msg,
        Err(TryRecvError::Empty) => return false,
        Err(TryRecvError::Disconnected) => Notice::Error("EncodingError"),
    };
    match notice {
        Notice::Configured => h.pending -= 1,
        Notice::Consumed => {
            h.queued -= 1;
            h.pending -= 1;
            h.notify = true;
        }
        Notice::Output(f) => {
            let cb = h.output;
            let out = frame::wrap(rt, f);
            call(rt, cb, out)
        }
        Notice::Flushed => {
            h.pending -= 1;
            if let Some(p) = h.flushes.pop_front() {
                rt.settle_promise(p, JsVal::Undefined, false)
            }
        }
        Notice::Error(name) => {
            let cb = h.error;
            let err = dom(
                rt,
                match name {
                    "NotSupportedError" => 9,
                    "QuotaExceededError" => 22,
                    _ => 0,
                },
                name,
            );
            stop(rt, id, true, Some(err.clone()));
            call(rt, cb, err);
        }
    }
    true
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let ids: Vec<_> = rt
        .video_codecs
        .decoders
        .iter()
        .filter_map(|(&id, h)| h.busy().then_some(id))
        .collect();
    let mut ran = false;
    for id in ids {
        let realm = rt.heap[id.0].realm;
        if !rt.is_live_context_realm(realm) {
            stop(rt, id, true, None);
            rt.video_codecs.decoders.get_mut(&id).unwrap().notify = false;
            continue;
        }
        ran |= rt.with_realm(realm, |rt| {
            let mut any = false;
            for _ in 0..8 {
                if crate::interrupt::requested() || crate::interrupt::yield_requested() {
                    break;
                }
                rt.step_budget = rt.task_budget();
                if !process(rt, id) {
                    break;
                }
                rt.drain_microtasks();
                any = true;
            }
            any
        });
    }
    ran
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (c, p) = channels::interface(rt, "VideoDecoder", create, true);
    getter(rt, p, "state", "get state", |rt, t, _| {
        let id = decoder(rt, &t)?;
        Ok(JsVal::str(rt.video_codecs.decoders[&id].state()))
    });
    getter(
        rt,
        p,
        "decodeQueueSize",
        "get decodeQueueSize",
        |rt, t, _| {
            let id = decoder(rt, &t)?;
            Ok(JsVal::Number(rt.video_codecs.decoders[&id].queued as f64))
        },
    );
    rt.set_hidden(p, "ondequeue", JsVal::Null);
    rt.set_native_method(c, "isConfigSupported", supports);
    rt.set_native_method(p, "configure", configure);
    rt.set_native_method(p, "decode", decode);
    rt.set_native_method(p, "flush", |rt, t, _| match flush(rt, &t) {
        Ok(p) => Ok(p),
        Err(e) => promise(rt, Err(e)),
    });
    rt.set_native_method(p, "reset", |rt, t, _| reset(rt, t, false));
    rt.set_native_method(p, "close", |rt, t, _| reset(rt, t, true));
    idl::finish(
        rt,
        "VideoDecoder",
        Some("EventTarget"),
        1,
        "isConfigSupported configure decode",
        "",
    );
}
