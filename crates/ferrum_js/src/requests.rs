//! Web requests share one policy and a bounded dispatch queue per document.
//! Only owned HTTP data crosses a thread boundary. All JS runs on the document thread.
use crate::value::*;
use crate::vm::JsRuntime;
use crate::{body, byte_stream, events, pairs};
mod download;
use ferrum_net::{Credentials, HttpRequest, HttpResponse};
use std::collections::{HashMap, VecDeque};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

const MAX_RUNNING_PER_ORIGIN: usize = 6;
const MAX_RUNNING_TOTAL: usize = 32;
const MAX_PENDING: usize = 128;
type Response = Result<HttpResponse, String>;

static NEXT_NET_REQ_ID: AtomicU64 = AtomicU64::new(1);
static NET_REQ_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Seeds the high 30 bits (`bits 32..62`, leaving bit 63 reserved for broker
/// provisional navigation rows) of [`NEXT_NET_REQ_ID`] for a freshly spawned
/// out-of-process renderer incarnation so request IDs never collide across
/// cross-origin process swaps under `preserve_net_log`.
#[inline]
pub fn seed_net_request_namespace(epoch: u32) {
    NET_REQ_EPOCH.store(epoch, Ordering::Relaxed);
    let base = ((u64::from(epoch) & 0x3FFF_FFFF) << 32) | 1;
    NEXT_NET_REQ_ID.store(base, Ordering::Relaxed);
}

/// Returns the seeded renderer process incarnation epoch (`0` when in-process).
#[inline]
pub fn current_net_request_epoch() -> u32 {
    NET_REQ_EPOCH.load(Ordering::Relaxed)
}

/// Allocates a globally unique, strictly monotonic network request ID across
/// document tabs, child frames, `JsRuntime` realms, and Web Worker threads.
#[inline]
pub fn next_net_request_id() -> u64 {
    NEXT_NET_REQ_ID.fetch_add(1, Ordering::Relaxed)
}

/// Returns the latest allocated network request ID (`0` if none yet).
#[inline]
pub fn current_net_request_id() -> u64 {
    NEXT_NET_REQ_ID.load(Ordering::Relaxed).saturating_sub(1)
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum TransferState {
    Queued = 0,
    Pending = 1,
    Streaming = 2,
    #[default]
    Done = 3,
    Failed = 4,
    Canceled = 5,
    Opaque = 6,
}

impl TransferState {
    #[inline]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Pending | Self::Streaming)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum TransferKind {
    Document = 0,
    Style = 1,
    Script = 2,
    Module = 3,
    #[default]
    Fetch = 4,
    Xhr = 5,
    Beacon = 6,
    Image = 7,
    Font = 8,
    Media = 9,
    Worker = 10,
    Iframe = 11,
    Preload = 12,
    Other = 13,
}

fn origin_key(url: &ferrum_net::Url) -> String {
    url.origin()
}

#[derive(Clone, Debug)]
pub struct Transfer {
    pub id: u64,
    pub state: TransferState,
    pub kind: TransferKind,
    pub method: String,
    pub url: String,
    pub status: u16,
    pub from_cache: bool,
    pub content_type: String,
    pub size_bytes: usize,
    pub encoded_body_size: usize,
    pub transfer_size: usize,
    pub started_at: Instant,
    pub duration_ms: u64,
}
impl Transfer {
    pub(crate) fn with_kind(req: &HttpRequest, kind: TransferKind, started_at: Instant) -> Self {
        Self::with_id_and_kind(next_net_request_id(), req, kind, TransferState::Queued, started_at)
    }
    pub(crate) fn with_id_and_kind(
        id: u64,
        req: &HttpRequest,
        kind: TransferKind,
        state: TransferState,
        started_at: Instant,
    ) -> Self {
        Self {
            id,
            state,
            kind,
            method: req.method.clone(),
            url: req.url.to_string(),
            status: 0,
            from_cache: false,
            content_type: String::new(),
            size_bytes: 0,
            encoded_body_size: 0,
            transfer_size: 0,
            started_at,
            duration_ms: 0,
        }
    }
    pub(crate) fn finish(self, result: &Response, start: Instant) -> Self {
        self.finish_ex(result, start, false)
    }
    pub(crate) fn finish_ex(mut self, result: &Response, start: Instant, canceled: bool) -> Self {
        self.duration_ms = start.elapsed().as_millis() as u64;
        if let Ok(r) = result {
            // An opaque response has no exposed URL. The inspector already
            // knows the requested URL and must not show the internal sentinel.
            if r.status != 0 {
                self.url = r.final_url.to_string();
                self.state = TransferState::Done;
            } else {
                self.state = TransferState::Opaque;
            }
            self.status = r.status;
            self.from_cache = r.from_cache;
            self.content_type = r.content_type().unwrap_or_default().to_owned();
            self.size_bytes += r.body.len();
            self.encoded_body_size = r.encoded_body_size;
            self.transfer_size = r.transfer_size();
        } else if let Err(error) = result {
            // Keep the same failure information as HTML subresource requests
            // for the browser's inspector. Never expose it to the JS promise.
            self.state = if canceled {
                TransferState::Canceled
            } else {
                TransferState::Failed
            };
            self.content_type = error.chars().take(256).collect();
        }
        self
    }
    pub(crate) fn cancel(mut self, start: Instant) -> Self {
        self.duration_ms = start.elapsed().as_millis() as u64;
        self.state = TransferState::Canceled;
        self
    }
}

struct Pending {
    alive: Arc<()>,
    done: Arc<std::sync::OnceLock<Instant>>,
    incoming: Option<download::Inbox>,
    // A worker may finish while its fragments are still waiting for JS.
    // Keep the terminal event in the same lifetime as its pending request.
    terminal: Option<Box<Response>>,
    stream: Option<ObjId>,
    owner: ObjId,
    realm: crate::realms::RealmId,
    signal: Option<ObjId>,
    start: Instant,
    deadline: Option<Instant>,
    info: Transfer,
    xhr: bool,
    keepalive_bytes: Option<usize>,
}
struct Job {
    id: u64,
    blob: Option<std::rc::Rc<crate::blob::Blob>>,
    req: HttpRequest,
    origin: ferrum_net::Url,
    csp: Option<ferrum_net::CspPolicy>,
    credentials: Credentials,
}

pub(crate) struct Requests {
    pub(crate) json: crate::vm::async_json::Queue,
    serial: u64,
    pub(crate) activity_gen: u64,
    sender: mpsc::Sender<(u64, Response)>,
    receiver: mpsc::Receiver<(u64, Response)>,
    active: usize,
    active_by_origin: HashMap<String, usize>,
    running_origin: HashMap<u64, String>,
    pending: HashMap<u64, Pending>,
    queue: VecDeque<Job>,
    window: Window,
    last_delivery: u64,
    pub(crate) net_waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub xhr: HashMap<ObjId, crate::xhr::State>,
    pub targets: HashMap<ObjId, HashMap<&'static str, ObjId>>,
}
impl Default for Requests {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            json: Default::default(),
            serial: 0,
            activity_gen: 0,
            sender,
            receiver,
            active: 0,
            active_by_origin: HashMap::new(),
            running_origin: HashMap::new(),
            pending: HashMap::new(),
            queue: VecDeque::new(),
            window: Window::default(),
            last_delivery: 0,
            net_waker: None,
            xhr: HashMap::new(),
            targets: HashMap::new(),
        }
    }
}
impl JsRuntime {
    /// Registers a wake callback invoked by background JS network workers
    /// (`fetch()`, `XMLHttpRequest`, ES module imports) as soon as response
    /// progress or completion is queued for delivery on the document thread.
    pub fn set_net_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.channels.update_waker(&waker);
        self.workers.set_net_waker(&waker);
        self.requests.net_waker = Some(waker);
    }

    /// Snapshots all currently queued, pending, or actively streaming transfers
    /// across `fetch()`, `XMLHttpRequest`, `sendBeacon()`, ES modules, media,
    /// `<object>` frame fetches, and dedicated Web Workers.
    pub fn collect_active_transfers(&self) -> Vec<Transfer> {
        let mut out = Vec::new();
        self.requests.collect_active(&mut out);
        self.collect_active_module_transfers(&mut out);
        self.collect_active_frame_transfers(&mut out);
        self.collect_active_media_transfers(&mut out);
        self.workers.collect_active_transfers(&mut out);
        out.sort_by_key(|t| (t.started_at, t.id));
        out
    }

    /// Fast O(1) count of active background transfers across this runtime and its Workers.
    pub fn active_transfer_count(&self) -> usize {
        self.requests.pending.len()
            + self.modules_active_count()
            + self.active_frame_transfer_count()
            + self.active_media_transfer_count()
            + self.workers.active_transfer_count()
    }

    /// Monotonic generation bumped whenever any JS network transfer changes state
    /// or receives headers/chunks.
    pub fn net_activity_gen(&self) -> u64 {
        self.requests
            .activity_gen
            .wrapping_add(self.modules_activity_gen())
            .wrapping_add(self.frame_activity_gen)
            .wrapping_add(self.media_activity_gen())
            .wrapping_add(self.workers.activity_gen())
    }

    /// Aborts all queued/in-flight JS transfers on user Stop, settling live
    /// `fetch()` promises / response body streams with `AbortError`, running
    /// `XMLHttpRequest` abort transitions, and recording each as `Canceled`.
    pub fn cancel_all_requests_for_stop(&mut self) {
        crate::vm::async_json::stop(self);
        let mut ids: Vec<u64> = self.requests.pending.keys().copied().collect();
        ids.sort_unstable();
        self.requests.queue.clear();
        for id in ids {
            let Some((is_xhr, is_beacon, owner, realm)) =
                self.requests.pending.get(&id).map(|p| {
                    (
                        p.xhr,
                        p.info.kind == TransferKind::Beacon,
                        p.owner,
                        p.realm,
                    )
                })
            else {
                continue;
            };
            if is_xhr {
                crate::xhr::abort_for_stop(self, owner, id, realm);
            } else if is_beacon {
                self.requests.cancel(id, &mut self.transfers);
            } else {
                let abort_err = self.with_realm(realm, |rt| {
                    crate::web_apis::throw_dom_exception(rt, 20, "AbortError")
                });
                complete(
                    self,
                    id,
                    Err("Request cancelled".into()),
                    false,
                    Some(abort_err),
                );
            }
        }
        self.cancel_in_flight_frame_transfers();
        self.cancel_pending_media_transfers();
    }
}
impl Requests {
    #[inline]
    pub(crate) fn bump_activity(&mut self) {
        self.activity_gen = self.activity_gen.wrapping_add(1);
    }
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.pending
            .values()
            .flat_map(|p| std::iter::once(p.owner).chain(p.signal).chain(p.stream))
            .chain(self.json.roots())
    }
    pub fn busy(&self) -> bool {
        !self.pending.is_empty() || self.active != 0
    }
    pub fn next_id(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
    pub fn set_timeout(&mut self, id: u64, ms: u32) {
        if let Some(p) = self.pending.get_mut(&id) {
            p.deadline = (ms != 0).then(|| p.start + Duration::from_millis(ms as u64));
        }
    }
    pub fn cancel(&mut self, id: u64, transfers: &mut Vec<Transfer>) {
        if let Some(p) = self.pending.remove(&id) {
            transfers.push(p.info.cancel(p.start));
            self.bump_activity();
        }
        self.queue.retain(|job| job.id != id);
    }
    pub(crate) fn collect_active(&self, out: &mut Vec<Transfer>) {
        if self.pending.is_empty() {
            return;
        }
        for (&id, p) in &self.pending {
            let mut snap = p.info.clone();
            snap.duration_ms = p.start.elapsed().as_millis() as u64;
            let is_queued = self.queue.iter().any(|j| j.id == id);
            let mut inbox_bytes = 0usize;
            let mut inbox_has_head = false;
            if let Some(inbox) = &p.incoming
                && let Ok(batch) = inbox.try_lock()
            {
                inbox_bytes = batch.queued_bytes();
                if let Some(head) = batch.peek_head() {
                    inbox_has_head = true;
                    snap.status = head.status;
                    snap.from_cache = head.from_cache;
                    if head.status != 0 {
                        snap.url = head.final_url.to_string();
                        snap.content_type = head.content_type().unwrap_or_default().to_owned();
                    }
                }
            }
            snap.size_bytes = snap.size_bytes.saturating_add(inbox_bytes);
            if is_queued {
                snap.state = TransferState::Queued;
            } else if p.stream.is_some()
                || snap.state == TransferState::Streaming
                || snap.size_bytes > 0
                || inbox_has_head
                || snap.status != 0
            {
                snap.state = TransferState::Streaming;
                snap.encoded_body_size = snap.encoded_body_size.max(snap.size_bytes);
            } else {
                snap.state = TransferState::Pending;
            }
            out.push(snap);
        }
    }
    pub(crate) fn discard_realm(
        &mut self,
        realm: u16,
        heap: &[crate::value::JsObject],
        transfers: &mut Vec<Transfer>,
    ) {
        if realm == 0 {
            return;
        }
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|(&id, p)| (p.realm == realm).then_some(id))
            .collect();
        for id in ids {
            self.cancel(id, transfers);
        }
        self.xhr
            .retain(|id, _| heap.get(id.0).is_none_or(|o| o.realm != realm));
        self.json.discard_realm(realm, heap);
        self.targets
            .retain(|id, _| heap.get(id.0).is_none_or(|o| o.realm != realm));
    }
}
pub(crate) fn encode_body(rt: &mut JsRuntime, body: &JsVal) -> Result<(String, Vec<u8>), JsVal> {
    if let JsVal::Object(o) = body
        && let ObjectKind::Pairs(p) = &rt.heap[o.0].kind
    {
        match p.kind {
            crate::pairs::Kind::Query(_) => {
                return Ok((
                    "application/x-www-form-urlencoded;charset=UTF-8".into(),
                    p.query_string().into_bytes(),
                ));
            }
            crate::pairs::Kind::Form => {
                return crate::multipart::encode(rt, p).map_err(|e| rt.throw_str(e));
            }
            _ => {}
        }
    }
    if let Some(b) = crate::blob::read(rt, body) {
        return Ok((b.mime.clone(), b.bytes().to_vec()));
    }
    if let JsVal::Object(id) = body {
        // BodyInit's BufferSource is neither [AllowShared] nor
        // [AllowResizable]. Web IDL copies zero bytes from a detached
        // buffer or view. It must not fall through to string conversion.
        let storage = match &rt.heap[id.0].kind {
            ObjectKind::ArrayBuffer(b) if !b.is_shared() => Some(b),
            ObjectKind::TypedArray { view, .. } | ObjectKind::DataView { view } => {
                Some(&view.buffer)
            }
            _ => None,
        };
        if let Some(buffer) = storage {
            let limits = rt.buffer_limits(buffer);
            if buffer.is_shared() || limits.maximum.is_some() {
                return Err(rt.throw_str("TypeError: Body requires a fixed, non-shared buffer"));
            }
            let bytes = if limits.detached {
                Vec::new()
            } else {
                rt.extract_buffer_source(body)
                    .ok_or_else(|| rt.throw_str("TypeError: Invalid body buffer view"))?
            };
            return Ok((String::new(), bytes));
        }
    }
    Ok((
        "text/plain;charset=UTF-8".into(),
        rt.checked_text(body)?.to_string().into_bytes(),
    ))
}

pub(crate) fn set_body(
    rt: &mut JsRuntime,
    req: &mut HttpRequest,
    body: &JsVal,
) -> Result<(), JsVal> {
    if !body.is_nullish() {
        let (ty, data) = encode_body(rt, body)?;
        if !ty.is_empty()
            && !req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            req.headers.push(("Content-Type".into(), ty));
        }
        req.body = Some(data);
    }
    Ok(())
}

fn document_origin_url(rt: &JsRuntime) -> ferrum_net::Url {
    if !rt.frames.opaque
        && rt.base_url.scheme == "about"
        && rt.base_url.opaque.as_deref() == Some("blank")
        && let Some(ref origin) = rt.frames.inherited_origin
        && let Ok(parsed) = ferrum_net::Url::parse(origin)
        && matches!(parsed.scheme.as_str(), "http" | "https")
    {
        return parsed;
    }
    rt.base_url.clone()
}

fn realm_origin_url(rt: &JsRuntime, realm: crate::realms::RealmId) -> ferrum_net::Url {
    let doc_origin = document_origin_url(rt);
    if realm == 0 {
        return doc_origin;
    }
    if let Some(raw) = rt.realms.doc_url_for(realm)
        && let Ok(parsed) = ferrum_net::Url::parse(raw)
        && matches!(parsed.scheme.as_str(), "http" | "https")
        && parsed.same_origin(&doc_origin)
    {
        return parsed;
    }
    let base = rt
        .realms
        .document_base_url_for(realm, &rt.document_base_url);
    let same_origin = if matches!(doc_origin.scheme.as_str(), "http" | "https") {
        matches!(base.scheme.as_str(), "http" | "https") && base.same_origin(&doc_origin)
    } else {
        base.scheme == doc_origin.scheme && base == &doc_origin
    };
    if same_origin {
        base.clone()
    } else {
        doc_origin
    }
}

pub(crate) fn sync(rt: &mut JsRuntime, req: HttpRequest, credentials: Credentials) -> Response {
    let start = Instant::now();
    let info = Transfer::with_kind(&req, TransferKind::Xhr, start);
    let origin = realm_origin_url(rt, rt.realms.current);
    let result = if req.url.scheme == "blob" {
        blob_response(&origin, rt.csp.as_ref(), &req, resolve_blob(rt, &req).as_deref())
    } else {
        rt.http_client
            .send_for_script(req, &origin, rt.csp.as_ref(), credentials)
    };
    if let Ok(response) = &result {
        rt.record_resource(&info.url, response, "xmlhttprequest");
    }
    rt.transfers.push(info.finish(&result, start));
    rt.requests.bump_activity();
    result
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue(
    rt: &mut JsRuntime,
    id: u64,
    owner: ObjId,
    req: HttpRequest,
    credentials: Credentials,
    timeout_ms: Option<u32>,
    signal: Option<ObjId>,
    kind: TransferKind,
) -> Result<(), String> {
    enqueue_with_snapshot(rt, id, owner, req, credentials, timeout_ms, signal, None, kind)
}

#[allow(clippy::too_many_arguments)]
fn enqueue_with_snapshot(
    rt: &mut JsRuntime,
    id: u64,
    owner: ObjId,
    req: HttpRequest,
    credentials: Credentials,
    timeout_ms: Option<u32>,
    signal: Option<ObjId>,
    snapshot: Option<(ferrum_net::Url, Option<ferrum_net::CspPolicy>)>,
    kind: TransferKind,
) -> Result<(), String> {
    if rt.requests.pending.len() >= MAX_PENDING {
        return Err("Too many pending requests".into());
    }
    let start = Instant::now();
    // Keepalive jobs handed to the global worker queue may survive the page.
    // Refuse excess jobs instead of losing them in a departing page's queue.
    // The keepalive limit is a 64 KiB *body* quota: concurrency slots are
    // handled by the queue, not a reason to reject the request.
    let keepalive_bytes = req.keepalive.then(|| req.body.as_ref().map_or(0, Vec::len));
    if let Some(n) = keepalive_bytes {
        let queued: usize = rt
            .requests
            .pending
            .values()
            .filter_map(|p| p.keepalive_bytes)
            .sum();
        if n.saturating_add(queued) > 65536 {
            return Err("TypeError: Keepalive quota exceeded".into());
        }
    }
    let deadline = timeout_ms
        .filter(|&n| n > 0)
        .map(|n| start + Duration::from_millis(u64::from(n)));
    let info = Transfer::with_kind(&req, kind, start);
    let realm = rt.heap[owner.0].realm;
    let (origin, csp) = snapshot.unwrap_or_else(|| {
        (
            realm_origin_url(rt, realm),
            rt.realms.csp_for(realm, &rt.csp).cloned(),
        )
    });
    rt.requests.pending.insert(
        id,
        Pending {
            alive: Arc::new(()),
            done: Default::default(),
            incoming: None,
            terminal: None,
            stream: None,
            owner,
            realm,
            signal,
            start,
            deadline,
            info,
            xhr: timeout_ms.is_some(),
            keepalive_bytes,
        },
    );
    let job = Job {
        id,
        blob: resolve_blob(rt, &req),
        req,
        origin,
        csp,
        credentials,
    };
    if keepalive_bytes.is_some() {
        rt.requests.queue.push_front(job)
    } else {
        rt.requests.queue.push_back(job)
    }
    rt.requests.bump_activity();
    run_queue(rt);
    Ok(())
}
fn run_queue(rt: &mut JsRuntime) {
    while rt.requests.active < MAX_RUNNING_TOTAL {
        let Some(pos) = rt.requests.queue.iter().position(|job| {
            if !rt.requests.pending.contains_key(&job.id) {
                return true;
            }
            let key = origin_key(&job.req.url);
            rt.requests
                .active_by_origin
                .get(&key)
                .copied()
                .unwrap_or(0)
                < MAX_RUNNING_PER_ORIGIN
        }) else {
            break;
        };
        let job = rt.requests.queue.remove(pos).unwrap();
        let Job {
            id,
            blob,
            req,
            origin,
            csp,
            credentials,
        } = job;
        if !rt.requests.pending.contains_key(&id) {
            continue;
        }
        let key = origin_key(&req.url);
        rt.requests.active += 1;
        *rt.requests
            .active_by_origin
            .entry(key.clone())
            .or_insert(0) += 1;
        rt.requests.running_origin.insert(id, key);
        let tx = rt.requests.sender.clone();
        let waker = rt.requests.net_waker.clone();
        if req.url.scheme == "blob" {
            if let Some(p) = rt.requests.pending.get_mut(&id) {
                p.info.state = TransferState::Pending;
            }
            rt.requests.bump_activity();
            let response = blob_response(&origin, csp.as_ref(), &req, blob.as_deref());
            let _ = rt.requests.pending[&id].done.set(Instant::now());
            let _ = tx.send((id, response));
            if let Some(wake) = &waker {
                wake();
            }
            continue;
        }
        let client = rt.http_client.clone();
        let pending = rt.requests.pending.get_mut(&id).unwrap();
        pending.info.state = TransferState::Pending;
        let done = pending.done.clone();
        let alive = Arc::downgrade(&pending.alive);
        let progress = if req.keepalive {
            None
        } else {
            Some(download::attach(pending, waker.clone()))
        };
        rt.requests.bump_activity();
        ferrum_net::dispatch_http(
            move || {
                if !req.keepalive && alive.upgrade().is_none() {
                    return Err("Request cancelled".into());
                }
                let client = client.with_request_lifetime(alive);
                if let Some(receive) = progress {
                    client.send_for_script_streaming(
                        req,
                        &origin,
                        csp.as_ref(),
                        credentials,
                        receive,
                    )
                } else {
                    client.send_for_script(req, &origin, csp.as_ref(), credentials)
                }
            },
            move |result| {
                let _ = done.set(Instant::now());
                let _ = tx.send((id, result));
                if let Some(wake) = &waker {
                    wake();
                }
            },
        );
    }
}

fn aborted(rt: &JsRuntime, signal: ObjId) -> Option<JsVal> {
    events::reason(rt, signal)
}
fn complete(rt: &mut JsRuntime, id: u64, result: Response, timed_out: bool, reason: Option<JsVal>) {
    let Some(p) = rt.requests.pending.remove(&id) else {
        return;
    };
    rt.step_budget = rt.task_budget();
    let initial = p.info.url.clone();
    let method = p.info.method.clone();
    let realm = p.realm;
    let size_bytes = p.info.size_bytes;
    let was_canceled = !timed_out
        && (reason.is_some()
            || matches!(
                result.as_ref().err().map(String::as_str),
                Some("Request cancelled" | "Navigation cancelled")
            ));
    rt.transfers
        .push(p.info.finish_ex(&result, p.start, was_canceled));
    rt.requests.bump_activity();
    rt.with_realm(realm, |rt| {
        if let Ok(response) = &result {
            rt.record_resource_bytes(
                &initial,
                response,
                if p.xhr { "xmlhttprequest" } else { "fetch" },
                response.body.len() + size_bytes,
            );
        }
        if p.xhr {
            if rt.is_live_context_realm(realm) {
                crate::xhr::finish(rt, p.owner, id, result, timed_out);
            }
        } else if let Some(stream) = p.stream {
            let reason = reason.or_else(|| {
                result
                    .err()
                    .map(|e| rt.throw_str(format!("TypeError: {e}")))
            });
            byte_stream::finish_incoming(rt, stream, reason);
        } else if let Some(e) = reason {
            rt.settle_promise(p.owner, e, true);
        } else {
            match result {
                Ok(r) => {
                    let value = body::received(rt, r, &initial, &method, None);
                    rt.settle_promise(p.owner, value, false);
                }
                Err(e) => {
                    let err = rt.throw_str(format!("TypeError: {e}"));
                    rt.settle_promise(p.owner, err, true);
                }
            }
        }
    });
    rt.drain_microtasks_reclaiming();
}

// One shared allowance even if the event loop calls drain again while
// pumping ready messages. Time is checked only between complete tasks.
struct Window {
    bytes: usize,
    parts: usize,
    remaining_ms: f64,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            bytes: 512 * 1024,
            parts: MAX_RUNNING_TOTAL,
            remaining_ms: 4.0,
        }
    }
}

impl Requests {
    pub(crate) fn begin_delivery_window(&mut self) {
        self.window = Window::default();
    }

    fn accept_completions(&mut self) {
        while let Ok((id, result)) = self.receiver.try_recv() {
            self.active -= 1;
            if let Some(origin) = self.running_origin.remove(&id)
                && let Some(count) = self.active_by_origin.get_mut(&origin)
            {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.active_by_origin.remove(&origin);
                }
            }
            if let Some(p) = self.pending.get_mut(&id) {
                p.terminal = Some(Box::new(result));
            }
        }
    }
}

fn step(rt: &mut JsRuntime, id: u64, bytes: &mut usize) -> bool {
    let Some(p) = rt.requests.pending.get(&id) else {
        return false;
    };
    // Deadlines apply to the transport. A busy document delaying the
    // delivery of a timely response cannot turn it into a timeout.
    let timeout = p
        .deadline
        .is_some_and(|d| d <= p.done.get().copied().unwrap_or_else(Instant::now));
    let reason = p.signal.and_then(|s| aborted(rt, s));
    if timeout || reason.is_some() {
        rt.requests.queue.retain(|j| j.id != id);
        complete(rt, id, Err("Request cancelled".into()), timeout, reason);
        return true;
    }
    if download::deliver(rt, id, bytes) {
        return true;
    }
    // A terminal is queued by the worker strictly after its last fragment.
    // Since no fragment was taken above, no data can follow this event.
    if let Some(end) = rt
        .requests
        .pending
        .get_mut(&id)
        .and_then(|p| p.terminal.take())
    {
        complete(rt, id, *end, false, None);
        return true;
    }
    false
}

pub(crate) fn drain(rt: &mut JsRuntime) -> bool {
    if !rt.requests.busy() {
        return false;
    }
    rt.requests.accept_completions();
    let mut window = std::mem::take(&mut rt.requests.window);
    let start = rt.now_ms();
    let mut changed = false;
    let mut ids: Vec<u64> = rt.requests.pending.keys().copied().collect();
    // Round robin by request, preserving the FIFO order within a stream.
    ids.sort_unstable();
    let split = ids.partition_point(|&id| id <= rt.requests.last_delivery);
    ids.rotate_left(split);
    'rounds: loop {
        let mut progress = false;
        for &id in &ids {
            if window.parts == 0
                || window.bytes == 0
                || window.remaining_ms <= 0.
                || rt.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || crate::interrupt::yield_requested()
                || (changed
                    && (rt.now_ms() - start >= window.remaining_ms
                        || rt.scroll_deadline.is_some_and(|d| rt.now_ms() >= d)))
            {
                break 'rounds;
            }
            if step(rt, id, &mut window.bytes) {
                rt.requests.last_delivery = id;
                window.parts -= 1;
                progress = true;
                changed = true;
            }
        }
        if !progress {
            break;
        }
    }
    window.remaining_ms -= (rt.now_ms() - start).max(0.);
    rt.requests.window = window;
    run_queue(rt);
    changed
}

pub(crate) fn prepare_fetch(
    rt: &mut JsRuntime,
    args: &[JsVal],
    constructing: bool,
) -> Result<(HttpRequest, Credentials, Option<ObjId>, Option<ObjId>), JsVal> {
    use ferrum_net::RedirectMode;
    let Some(input) = args.first() else {
        return Err(rt.throw_str("TypeError: Missing URL"));
    };
    let (mut req, mut credentials, mut signal, mut inherited) =
        if let Some((req, creds, source, stream)) = body::request_input(rt, input) {
            (req, creds, Some(source), stream)
        } else {
            let text = rt.val_to_string(input);
            let url = ferrum_net::Url::parse_web(&text, Some(&rt.document_base_url))
                .map_err(|_| rt.throw_str("TypeError: Invalid request URL"))?;
            if url.includes_credentials() {
                return Err(rt.throw_str("TypeError: URL must not contain credentials"));
            }
            let initiator = realm_origin_url(rt, rt.realms.current);
            (
                HttpRequest::subresource_get(url, &initiator),
                Credentials::SameOrigin,
                None,
                None,
            )
        };
    let mut supplied = None;
    if let Some(opts @ JsVal::Object(_)) = args.get(1) {
        let method = rt.get_prop(opts, "method")?;
        if !matches!(method, JsVal::Undefined) {
            let value = rt.val_to_string(&method);
            let upper = value.to_ascii_uppercase();
            if !ferrum_net::is_valid_header_name(&value)
                || matches!(upper.as_str(), "CONNECT" | "TRACE" | "TRACK")
            {
                return Err(rt.throw_str("TypeError: Forbidden or invalid request method"));
            }
            req.method = if matches!(
                upper.as_str(),
                "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS"
            ) {
                upper
            } else {
                value
            };
        }
        let creds = rt.get_prop(opts, "credentials")?;
        if !matches!(creds, JsVal::Undefined) {
            credentials = match rt.val_to_string(&creds).as_str() {
                "omit" => Credentials::Omit,
                "include" => Credentials::Include,
                "same-origin" => Credentials::SameOrigin,
                _ => return Err(rt.throw_str("TypeError: Invalid credentials mode")),
            };
        }
        match rt.get_prop(opts, "signal")? {
            JsVal::Undefined => {}
            JsVal::Null => signal = None,
            JsVal::Object(s) if events::is_signal(rt, s) => signal = Some(s),
            _ => return Err(rt.throw_str("TypeError: Expected an AbortSignal")),
        }
        if let JsVal::Str(policy) = rt.get_prop(opts, "referrerPolicy")?
            && !policy.is_empty()
        {
            req.referrer_policy = Some(
                ferrum_net::ReferrerPolicy::parse(&policy)
                    .ok_or_else(|| rt.throw_str("TypeError: Invalid referrer policy"))?,
            );
        }
        let referrer = rt.get_prop(opts, "referrer")?;
        if !matches!(referrer, JsVal::Undefined) {
            let text = rt.checked_text(&referrer)?;
            if text.is_empty() {
                req.referrer_policy = Some(ferrum_net::ReferrerPolicy::NoReferrer)
            } else if ferrum_net::Url::parse_web(&text, Some(&rt.document_base_url)).is_err() {
                return Err(rt.throw_str("TypeError: Invalid referrer"));
            }
        }
        if let JsVal::Str(mode) = rt.get_prop(opts, "mode")? {
            if !matches!(&*mode, "cors" | "no-cors" | "same-origin") {
                return Err(rt.throw_str("TypeError: Invalid request mode"));
            }
            req.same_origin_only = &*mode == "same-origin";
            req.no_cors = &*mode == "no-cors";
        }
        if let JsVal::Str(redirect) = rt.get_prop(opts, "redirect")? {
            req.redirect = match &*redirect {
                "follow" => RedirectMode::Follow,
                "manual" => RedirectMode::Manual,
                "error" => RedirectMode::Error,
                _ => return Err(rt.throw_str("TypeError: Invalid redirect mode")),
            };
        }
        let cache = rt.get_prop(opts, "cache")?;
        if !matches!(cache, JsVal::Undefined) {
            req.cache_mode = ferrum_net::CacheMode::parse(&rt.checked_text(&cache)?)
                .ok_or_else(|| rt.throw_str("TypeError: Invalid request cache mode"))?;
        }
        let priority = rt.get_prop(opts, "priority")?;
        if !matches!(priority, JsVal::Undefined)
            && !matches!(&*rt.checked_text(&priority)?, "high" | "low" | "auto")
        {
            return Err(rt.throw_str("TypeError: Invalid request priority"));
        }
        if !rt.get_prop(opts, "window")?.is_nullish() {
            return Err(rt.throw_str("TypeError: Request window must be null"));
        }
        let integrity = rt.get_prop(opts, "integrity")?;
        if !matches!(integrity, JsVal::Undefined) {
            req.integrity = rt.val_to_string(&integrity);
        }
        let keepalive = rt.get_prop(opts, "keepalive")?;
        if !matches!(keepalive, JsVal::Undefined) {
            req.keepalive = keepalive.to_bool();
        }
        let headers = rt.get_prop(opts, "headers")?;
        if !matches!(headers, JsVal::Undefined) {
            let guard = if req.no_cors {
                pairs::Guard::NoCors
            } else {
                pairs::Guard::Request
            };
            req.headers = pairs::init_headers(rt, &headers, guard)?;
        }
        let body = rt.get_prop(opts, "body")?;
        let duplex = rt.get_prop(opts, "duplex")?;
        let half = !matches!(duplex, JsVal::Undefined);
        if half && &*rt.checked_text(&duplex)? != "half" {
            return Err(rt.throw_str("TypeError: Unsupported duplex option"));
        }
        if !body.is_nullish() {
            inherited = None;
            req.stream_body = false;
            if let Some(id) = crate::streams::extract(rt, &body)? {
                if !half {
                    return Err(rt.throw_str("TypeError: A stream request requires duplex half"));
                }
                supplied = Some(id);
                req.stream_body = true;
            } else {
                set_body(rt, &mut req, &body)?;
            }
        }
    }
    if req.no_cors {
        if !matches!(req.method.as_str(), "GET" | "HEAD" | "POST") {
            return Err(rt.throw_str("TypeError: Invalid no-cors method"));
        }
        req.headers
            .retain(|(name, v)| ferrum_net::simple_header(name, v));
    }
    if (supplied.is_some() || inherited.is_some() || req.body.is_some())
        && matches!(req.method.as_str(), "GET" | "HEAD")
    {
        return Err(rt.throw_str("TypeError: GET/HEAD cannot have a request body"));
    }
    if req.cache_mode == ferrum_net::CacheMode::OnlyIfCached && !req.same_origin_only {
        return Err(rt.throw_str("TypeError: only-if-cached requires same-origin mode"));
    }
    if req.stream_body && (req.keepalive || req.no_cors) {
        return Err(rt.throw_str("TypeError: Invalid keepalive or mode for a stream request"));
    }
    if let Some(stream) = inherited {
        crate::streams::extract(rt, &JsVal::Object(stream))?;
        if req.stream_body || !crate::byte_stream::buffered(rt, stream) {
            supplied = Some(if constructing {
                crate::streams::forward(rt, stream)?
            } else {
                stream
            });
        } else {
            req.body = Some(std::rc::Rc::unwrap_or_clone(crate::byte_stream::data(
                rt, stream, true,
            )?))
        }
    }
    Ok((req, credentials, signal, supplied))
}
fn validate_same_origin_mode(
    rt: &mut JsRuntime,
    req: &mut HttpRequest,
    snapshot_origin: Option<&ferrum_net::Url>,
) -> Result<(), JsVal> {
    if !req.same_origin_only {
        return Ok(());
    }
    if matches!(req.url.scheme.as_str(), "blob" | "data") {
        req.same_origin_only = false;
        return Ok(());
    }
    let opaque = rt.frames.opaque
        || (rt.realms.current != 0
            && !crate::realms::sandbox_allows_chain(rt, rt.realms.current, "allow-same-origin"));
    let origin = snapshot_origin
        .cloned()
        .unwrap_or_else(|| realm_origin_url(rt, rt.realms.current));
    if opaque
        || !matches!(origin.scheme.as_str(), "http" | "https")
        || !origin.same_origin(&req.url)
    {
        return Err(rt.throw_str("TypeError: Cross-origin request"));
    }
    Ok(())
}

pub(crate) fn fetch(rt: &mut JsRuntime, _this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let parsed = match prepare_fetch(rt, args, false) {
        Ok((mut req, credentials, signal, Some(stream))) => {
            if let Err(e) = validate_same_origin_mode(rt, &mut req, None) {
                return crate::blob::promise(rt, Err(e));
            }
            let realm = rt.realms.current;
            let origin = realm_origin_url(rt, realm);
            let csp = rt.realms.csp_for(realm, &rt.csp).cloned();
            let target =
                crate::streams::Target::Upload(Box::new(req), credentials, signal, origin, csp);
            return match crate::streams::consume(rt, stream, target) {
                Ok(v) => Ok(v),
                Err(e) => crate::blob::promise(rt, Err(e)),
            };
        }
        Ok((req, credentials, signal, None)) => Ok((req, credentials, signal)),
        Err(e) => Err(e),
    };
    Ok(JsVal::Object(submit(rt, parsed)))
}
pub(crate) fn submit(
    rt: &mut JsRuntime,
    parsed: Result<(HttpRequest, Credentials, Option<ObjId>), JsVal>,
) -> ObjId {
    submit_with_snapshot(rt, parsed, None)
}
pub(crate) fn submit_with_snapshot(
    rt: &mut JsRuntime,
    parsed: Result<(HttpRequest, Credentials, Option<ObjId>), JsVal>,
    snapshot: Option<(ferrum_net::Url, Option<ferrum_net::CspPolicy>)>,
) -> ObjId {
    let p = rt.create_promise(PromiseState::Pending);
    let id = rt.requests.next_id();
    let result = parsed.and_then(|(mut req, credentials, signal)| {
        if let Some(reason) = signal.and_then(|s| aborted(rt, s)) {
            return Err(reason);
        }
        validate_same_origin_mode(rt, &mut req, snapshot.as_ref().map(|(u, _)| u))?;
        enqueue_with_snapshot(
            rt,
            id,
            p,
            req,
            credentials,
            None,
            signal,
            snapshot,
            TransferKind::Fetch,
        )
        .map_err(|e| rt.throw_str(e))
    });
    if let Err(e) = result {
        rt.settle_promise(p, e, true);
    }
    p
}

pub(crate) fn beacon(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(arg) = args.first() else {
        return Err(rt.throw_str("TypeError: Missing beacon URL"));
    };
    let raw = rt.val_to_string(arg);
    let url = ferrum_net::Url::parse_web(&raw, Some(&rt.document_base_url))
        .ok()
        .filter(|u| !u.includes_credentials() && matches!(u.scheme.as_str(), "http" | "https"))
        .ok_or_else(|| rt.throw_str("TypeError: Invalid beacon URL"))?;
    let initiator = realm_origin_url(rt, rt.realms.current);
    let mut req = HttpRequest::subresource_get(url, &initiator);
    req.method = "POST".into();
    req.keepalive = true;
    if let Some(body) = args.get(1) {
        set_body(rt, &mut req, body)?
    }
    req.no_cors = req
        .headers
        .iter()
        .all(|(k, v)| ferrum_net::simple_header(k, v));
    let owner = rt.create_promise(PromiseState::Pending);
    let id = rt.requests.next_id();
    Ok(JsVal::Bool(
        enqueue(
            rt,
            id,
            owner,
            req,
            Credentials::Include,
            None,
            None,
            TransferKind::Beacon,
        )
        .is_ok(),
    ))
}

// A blob URL is an entry in this realm's object URL store. Never send an
// unknown or revoked URL through the network broker. The selected Blob is
// pinned before queueing so revoking a URL does not cancel an active read.
fn resolve_blob(rt: &JsRuntime, req: &HttpRequest) -> Option<std::rc::Rc<crate::blob::Blob>> {
    if req.url.scheme != "blob" {
        return None;
    }
    crate::media::lookup_blob(rt, &req.url.to_string())
}
fn blob_response(
    origin: &ferrum_net::Url,
    csp: Option<&ferrum_net::CspPolicy>,
    req: &HttpRequest,
    blob: Option<&crate::blob::Blob>,
) -> Response {
    let blob = blob.ok_or("Unknown or revoked object URL")?;
    if req.method != "GET" {
        return Err("Object URLs only allow GET".into());
    }
    if let Some(policy) = csp
        && !policy.allows_url("connect-src", origin, &req.url)
    {
        return Err("Blocked by Content Security Policy".into());
    }
    let mut headers = vec![("Content-Type".into(), blob.mime.clone())];
    let bytes = blob.bytes();
    let mut ranges = req
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("range"));
    let (data, status, reason) = if let Some((_, s)) = ranges.next() {
        let (start, end) = single_range(s, bytes.len())
            .filter(|_| ranges.next().is_none())
            .ok_or("Invalid blob byte range")?;
        headers.push((
            "Content-Range".into(),
            format!("bytes {start}-{end}/{}", bytes.len()),
        ));
        (&bytes[start..=end], 206, "Partial Content")
    } else {
        (bytes, 200, "OK")
    };
    if !req.integrity.is_empty() && !ferrum_net::verify_integrity(&req.integrity, data) {
        return Err("Integrity mismatch".into());
    }
    headers.push(("Content-Length".into(), data.len().to_string()));
    let mut url = req.url.clone();
    url.fragment = None;
    Ok(HttpResponse {
        final_url: url,
        version: None,
        status,
        reason: reason.into(),
        headers,
        body: data.to_vec(),
        encoded_body_size: data.len(),
        duration_ms: 0,
        timing: Default::default(),
        from_cache: false,
        origin_tainted: false,
        tls_info: None,
        csp: None,
        nosniff: false,
    })
}

fn single_range(value: &str, n: usize) -> Option<(usize, usize)> {
    let trim = |c: char| matches!(c, ' ' | '\t');
    let (unit, spec) = value.split_once('=')?;
    if !unit.trim_matches(trim).eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (lo, hi) = spec.split_once('-')?;
    let (lo, hi) = (lo.trim_matches(trim), hi.trim_matches(trim));
    let parse = |s: &str| -> Option<usize> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(s.bytes().fold(0usize, |n, c| {
            n.saturating_mul(10).saturating_add((c - b'0') as usize)
        }))
    };
    let last = n.checked_sub(1)?;
    let (a, b) = if lo.is_empty() {
        (n.saturating_sub(parse(hi)?), last)
    } else {
        (
            parse(lo)?,
            if hi.is_empty() {
                last
            } else {
                parse(hi)?.min(last)
            },
        )
    };
    (a <= b).then_some((a, b))
}
