//! Detach on the JS thread, decode into owned planes on a worker, and
//! settle the promise and callback together on a media task in the owner realm.
use super::{
    AudioEventKind, JsRuntime, JsVal, MAX_AUDIO_BUFFER_BYTES, ObjId, ObjectKind, PromiseState,
    alloc_audio_buffer, queue_audio_event, require_context, throw_dom_exception,
};
use std::{
    collections::VecDeque,
    sync::{Arc, mpsc},
};

const MAX_INPUT: usize = 32 * 1024 * 1024;
const MAX_JOBS: usize = 32;
type Output = Result<Vec<Vec<f32>>, String>;

struct Job {
    ctx: ObjId,
    promise: ObjId,
    success: Option<ObjId>,
    failure: Option<ObjId>,
    rate: f32,
    size: usize,
    bytes: Vec<u8>,
}

// One decoder per runtime, including the completed result waiting for the
// event loop. Calls from a callback join the queue before the next start.
#[derive(Default)]
pub(super) struct Queue {
    jobs: VecDeque<Job>,
    running: Option<mpsc::Receiver<Output>>,
    completing: Option<Job>,
    lifetime: Arc<()>,
    bytes: usize,
}

impl Queue {
    pub(super) fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub(super) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        for job in self.jobs.iter().chain(self.completing.iter()) {
            mark(job.ctx);
            mark(job.promise);
            if let Some(id) = job.success {
                mark(id);
            }
            if let Some(id) = job.failure {
                mark(id);
            }
        }
    }

    fn start(&mut self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        let Some(job) = self.jobs.front_mut() else {
            return;
        };
        let rate = job.rate;
        let bytes = std::mem::take(&mut job.bytes);
        let alive = Arc::downgrade(&self.lifetime);
        let (tx, rx) = mpsc::channel();
        self.running = Some(rx);
        // A spawn failure disconnects the receiver and follows the same
        // error path as an unavailable platform decoder.
        let on_failure = wake.clone();
        let worker = std::thread::Builder::new()
            .name("ferrum-audio-buffer".into())
            .spawn(move || {
                let mut src: Arc<[u8]> = bytes.into();
                let result = ferrum_media::Movie::decode_audio_data(
                    &mut src,
                    rate,
                    (MAX_AUDIO_BUFFER_BYTES / 4) as usize,
                    || alive.strong_count() == 0,
                );
                if tx.send(result).is_ok()
                    && let Some(wake) = wake
                {
                    wake();
                }
            });
        if worker.is_err()
            && let Some(wake) = on_failure
        {
            wake();
        }
    }
}

fn callback(rt: &mut JsRuntime, value: Option<&JsVal>) -> Result<Option<ObjId>, JsVal> {
    match value {
        None | Some(JsVal::Null | JsVal::Undefined) => Ok(None),
        Some(JsVal::Object(id)) if rt.is_callable(*id) => Ok(Some(*id)),
        _ => Err(rt.throw_str("TypeError: decodeAudioData callback must be callable")),
    }
}

fn enqueue(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<ObjId, JsVal> {
    let ctx = require_context(rt, &this)?;
    let Some(&JsVal::Object(id)) = args.first() else {
        return Err(rt.throw_str("TypeError: decodeAudioData requires an ArrayBuffer"));
    };
    if !matches!(&rt.heap[id.0].kind, ObjectKind::ArrayBuffer(b) if !b.is_shared()) {
        return Err(rt.throw_str("TypeError: decodeAudioData requires an ArrayBuffer"));
    }
    let success = callback(rt, args.get(1))?;
    let failure = callback(rt, args.get(2))?;
    let realm = rt.heap[ctx.0].realm;
    if !rt.is_live_context_realm(realm) {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    rt.with_realm(realm, |rt| {
        let bytes = rt.take_buffer(id);
        let error = match &bytes {
            None => Some(throw_dom_exception(rt, 25, "DataCloneError")),
            Some(data)
                if rt.web_audio.decodes.jobs.len() >= MAX_JOBS
                    || data.capacity() > MAX_INPUT - rt.web_audio.decodes.bytes =>
            {
                Some(throw_dom_exception(rt, 22, "QuotaExceededError"))
            }
            _ => None,
        };
        if let Some(err) = error {
            if let (Some(callback), JsVal::Object(error)) = (failure, &err) {
                queue_audio_event(
                    rt,
                    ctx,
                    AudioEventKind::DecodeFailure {
                        callback,
                        error: *error,
                    },
                );
            }
            return Ok(rt.create_promise(PromiseState::Rejected(err)));
        }
        let bytes = bytes.unwrap();
        let promise = rt.create_promise(PromiseState::Pending);
        let queue = &mut rt.web_audio.decodes;
        queue.bytes += bytes.capacity();
        queue.jobs.push_back(Job {
            ctx,
            promise,
            success,
            failure,
            rate: rt.web_audio.contexts[&ctx].sample_rate,
            size: bytes.capacity(),
            bytes,
        });
        if queue.jobs.len() == 1 && queue.completing.is_none() {
            queue.start(rt.requests.net_waker.clone());
        }
        Ok(promise)
    })
}

pub(super) fn decode_audio_data(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let p = enqueue(rt, this, args)
        .unwrap_or_else(|err| rt.create_promise(PromiseState::Rejected(err)));
    Ok(JsVal::Object(p))
}

pub(super) fn invoke(rt: &mut JsRuntime, callback: ObjId, value: JsVal) {
    if let Err(err) = rt.call_function(callback, JsVal::Undefined, &[value]) {
        rt.report_exception(err);
    }
}

pub(super) fn tick(rt: &mut JsRuntime) -> bool {
    let queue = &mut rt.web_audio.decodes;
    let Some(rx) = queue.running.as_ref() else {
        return false;
    };
    let outcome = match rx.try_recv() {
        Err(mpsc::TryRecvError::Empty) => return false,
        Err(mpsc::TryRecvError::Disconnected) => Err("Decoder stopped".into()),
        Ok(result) => result,
    };
    queue.running = None;
    // Release input quota before callbacks can enqueue more work, but keep
    // the completing job rooted across script execution and nested GC.
    let job = queue.jobs.pop_front().unwrap();
    queue.bytes -= job.size;
    let Job {
        ctx,
        promise,
        success,
        failure,
        rate,
        ..
    } = job;
    queue.completing = Some(job);
    let realm = rt.heap[ctx.0].realm;
    if rt.is_live_context_realm(realm) {
        rt.with_realm(realm, |rt| {
            let (value, callback, rejected) = match outcome {
                Ok(planes) => {
                    let buffer = alloc_audio_buffer(
                        rt,
                        None,
                        planes.len() as u32,
                        planes[0].len() as u32,
                        rate,
                        Some(&planes),
                    );
                    (JsVal::Object(buffer), success, false)
                }
                Err(_) => (throw_dom_exception(rt, 0, "EncodingError"), failure, true),
            };
            rt.settle_promise(promise, value.clone(), rejected);
            if let Some(cb) = callback {
                invoke(rt, cb, value);
            }
            rt.drain_microtasks();
        });
    }
    rt.web_audio.decodes.completing = None;
    // A queued iframe can disappear before it ever reaches the decoder.
    while let Some(job) = rt.web_audio.decodes.jobs.front() {
        if rt.is_live_context_realm(rt.heap[job.ctx.0].realm) {
            rt.web_audio.decodes.start(rt.requests.net_waker.clone());
            break;
        }
        let queue = &mut rt.web_audio.decodes;
        queue.bytes -= queue.jobs.pop_front().unwrap().size;
    }
    true
}
