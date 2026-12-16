//! HTML audio/video elements. Data and the playback clock live on a
//! worker. All DOM events, promises and video callbacks stay on this VM.
use crate::{
    JsRuntime,
    value::{ConsoleEntry, JsVal, LogLevel, ObjId, ObjectKind, PromiseState},
    web_apis::{
        DomEventInit, dispatch_dom_event, is_connected_to_main_doc, throw_dom_exception,
        unwrap_dom_node,
    },
};
use ferrum_html::{NodeId, dom::MediaSurface};
use ferrum_media::{Player, Snapshot, Source, can_play_type};
use ferrum_net::{Credentials, HttpRequest, ResourceKind, ResourcePolicy, Url};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

mod mse;

type ResultVal = Result<JsVal, JsVal>;
fn seconds(t: i64) -> f64 {
    t as f64 / 1e6
}
fn micros(t: f64) -> i64 {
    (t * 1e6).round() as i64
}
fn num(n: impl Into<f64>) -> JsVal {
    JsVal::Number(n.into())
}

struct Element {
    selected: String,
    current: String,
    player: Option<Player>,
    snap: Snapshot,
    volume: f32,
    muted: Option<bool>,
    rate: f64,
    default_rate: f64,
    error: Option<ObjId>,
    request: bool,
    awaiting: bool,
    want_play: bool,
    played: bool,
    paused_by_user: bool,
    pending_seek: Option<i64>,
    promises: Vec<ObjId>,
    callbacks: BTreeMap<u32, ObjId>,
    last_time: f64,
    generation: u64,
    object: Option<ObjId>,
    attached: Option<ObjId>,
    metadata: Option<(u32, u32)>,
    was_attached: bool,
    last_audio_error: Option<String>,
    cached_rgba_serial: u64,
    cached_rgba: Option<Arc<[u8]>>,
}
impl Default for Element {
    fn default() -> Self {
        Self {
            selected: String::new(),
            current: String::new(),
            player: None,
            snap: Default::default(),
            volume: 1.,
            muted: None,
            rate: 1.,
            default_rate: 1.,
            error: None,
            request: false,
            awaiting: false,
            want_play: false,
            played: false,
            paused_by_user: false,
            pending_seek: None,
            promises: Vec::new(),
            callbacks: BTreeMap::new(),
            last_time: 0.,
            generation: 0,
            object: None,
            attached: None,
            metadata: None,
            was_attached: false,
            last_audio_error: None,
            cached_rgba_serial: 0,
            cached_rgba: None,
        }
    }
}
impl Element {
    fn active(&self) -> bool {
        self.awaiting || self.want_play || self.pending_seek.is_some() || self.request
    }
    fn position(&self) -> i64 {
        self.pending_seek.unwrap_or(self.snap.position)
    }
}
#[derive(Default)]
pub(crate) struct State {
    mse: mse::Registry,
    items: HashMap<NodeId, Element>,
    queue: VecDeque<(NodeId, u64, &'static str)>,
    ranges: HashMap<ObjId, Vec<(i64, i64)>>,
    urls: HashMap<String, ObjId>,
    dirty_nodes: Vec<NodeId>,
    frame_waker: Option<Arc<dyn Fn() + Send + Sync>>,
    gpu_video_overlay: bool,
    next_callback: u32,
    activated: bool,
    generation: u64,
}
impl State {
    pub fn busy(&self) -> bool {
        self.mse.busy() || !self.queue.is_empty() || self.items.values().any(Element::active)
    }
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.urls
            .values()
            .copied()
            .chain(self.items.values().flat_map(|e| {
                e.promises
                    .iter()
                    .copied()
                    .chain(e.error)
                    .chain(e.object)
                    .chain(e.attached)
                    .chain(e.callbacks.values().copied())
            }))
            .chain(self.mse.roots())
    }
    pub fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.mse.owners()
    }
    pub fn edges(&self, id: ObjId) -> impl Iterator<Item = ObjId> + '_ {
        self.mse.edges(id)
    }
    pub fn sweep(&mut self, marked: &[bool]) {
        self.mse.sweep(marked);
        self.ranges.retain(|id, _| marked.get(id.0) == Some(&true));
    }
    fn post(&mut self, id: NodeId, event: &'static str) {
        let generation = self.items.get(&id).map_or(0, |e| e.generation);
        if self.queue.len() < 4096 {
            self.queue.push_back((id, generation, event));
        }
    }
}
fn media(rt: &JsRuntime, id: NodeId) -> bool {
    rt.doc
        .as_element(id)
        .is_some_and(|e| matches!(e.tag_name.as_str(), "audio" | "video"))
}
fn node(rt: &mut JsRuntime, this: JsVal) -> Result<NodeId, JsVal> {
    unwrap_dom_node(rt, &this)
        .filter(|&id| media(rt, id))
        .ok_or_else(|| rt.throw_str("TypeError: expected a media element"))
}
fn attr(rt: &JsRuntime, id: NodeId, key: &str) -> bool {
    rt.doc
        .as_element(id)
        .and_then(|e| e.get_attr(key))
        .is_some()
}
fn muted(rt: &JsRuntime, id: NodeId) -> bool {
    rt.media
        .items
        .get(&id)
        .and_then(|e| e.muted)
        .unwrap_or_else(|| attr(rt, id, "muted"))
}
fn audible(rt: &JsRuntime, id: NodeId) -> bool {
    !muted(rt, id) && rt.media.items.get(&id).is_none_or(|e| e.volume > 0.)
}
fn settle(rt: &mut JsRuntime, id: NodeId, error: Option<&str>) {
    let Some(e) = rt.media.items.get_mut(&id) else {
        return;
    };
    let promises = std::mem::take(&mut e.promises);
    for p in promises {
        let value = if let Some(name) = error {
            throw_dom_exception(rt, if name == "AbortError" { 20 } else { 9 }, name)
        } else {
            JsVal::Undefined
        };
        rt.settle_promise(p, value, error.is_some());
    }
}
fn request_play(rt: &mut JsRuntime, id: NodeId) {
    let e = rt.media.items.entry(id).or_default();
    let fire = !e.want_play;
    e.want_play = true;
    e.paused_by_user = false;
    e.request = true;
    if e.snap.ended {
        e.snap.ended = false;
        e.pending_seek = Some(0);
    }
    if let Some(player) = &e.player {
        player.play();
    }
    if fire {
        rt.media.post(id, "play");
    }
}
fn pause(rt: &mut JsRuntime, id: NodeId) {
    let e = rt.media.items.entry(id).or_default();
    e.paused_by_user = true;
    if e.want_play {
        e.want_play = false;
        if let Some(player) = &e.player {
            player.pause();
        }
        rt.media.post(id, "timeupdate");
        rt.media.post(id, "pause");
    }
    settle(rt, id, Some("AbortError"));
}
fn seek(rt: &mut JsRuntime, id: NodeId, value: f64) -> Result<(), JsVal> {
    if !value.is_finite() {
        return Err(rt.throw_str("TypeError: expected finite media time"));
    }
    let e = rt.media.items.entry(id).or_default();
    let to = micros(value).clamp(
        0,
        if e.snap.ready {
            e.snap.duration.max(0)
        } else {
            i64::MAX
        },
    );
    let first = e.pending_seek.is_none();
    e.snap.ended = false;
    e.pending_seek = Some(to);
    if let Some(player) = &e.player {
        player.seek(to);
    }
    if first && e.snap.ready {
        rt.media.post(id, "seeking");
    }
    Ok(())
}

fn bounds(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], end: bool) -> ResultVal {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: expected TimeRanges"));
    };
    let i = args.first().map_or(0, |v| v.to_number() as i64);
    let Some(&(left, right)) = rt.media.ranges.get(&id).and_then(|r| r.get(i as usize)) else {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    };
    Ok(num(seconds(if end { right } else { left })))
}
fn time_ranges(rt: &mut JsRuntime, ranges: Vec<(i64, i64)>) -> JsVal {
    let o = rt.alloc_plain_obj();
    rt.set_prop_raw(o, "length", num(ranges.len() as f64));
    rt.set_native_method(o, "start", |rt, this, args| bounds(rt, this, args, false));
    rt.set_native_method(o, "end", |rt, this, args| bounds(rt, this, args, true));
    rt.media.ranges.insert(o, ranges);
    JsVal::Object(o)
}

fn object_url(rt: &mut JsRuntime, value: &JsVal) -> ResultVal {
    let JsVal::Object(id) = *value else {
        return Err(rt.throw_str("TypeError: invalid object URL source"));
    };
    if !rt.media.mse.owns(id) && crate::blob::read(rt, value).is_none() {
        return Err(rt.throw_str("TypeError: expected a Blob or MediaSource"));
    }
    if rt.media.urls.len() >= 2048 {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let mut bytes = [0u8; 16];
    ferrum_platform::secure_random(&mut bytes)
        .map_err(|_| throw_dom_exception(rt, 0, "OperationError"))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let token = u128::from_be_bytes(bytes);
    let uuid = format!("{token:032x}");
    let origin = if matches!(rt.base_url.scheme.as_str(), "http" | "https") {
        rt.base_url.origin()
    } else {
        "null".into()
    };
    let url = format!(
        "blob:{origin}/{}-{}-{}-{}-{}",
        &uuid[..8],
        &uuid[8..12],
        &uuid[12..16],
        &uuid[16..20],
        &uuid[20..]
    );
    rt.media.urls.insert(url.clone(), id);
    Ok(JsVal::str(url))
}
pub(crate) fn lookup_blob(rt: &JsRuntime, url: &str) -> Option<std::rc::Rc<crate::blob::Blob>> {
    let id = *rt.media.urls.get(url.split('#').next()?)?;
    crate::blob::read(rt, &JsVal::Object(id))
}
pub(crate) fn install_urls(rt:&mut JsRuntime) {
    let global = JsVal::Object(rt.global_obj);
    if let Ok(JsVal::Object(ctor)) = rt.get_prop(&global, "URL") {
        rt.set_native_method(ctor, "createObjectURL", |rt, _, args| {
            object_url(rt, args.first().unwrap_or(&JsVal::Undefined))
        });
        rt.set_native_method(ctor, "revokeObjectURL", |rt, _, args| {
            if let Some(url) = args.first() {
                let s = rt.val_to_string(url);
                rt.media.urls.remove(&s);
            }
            Ok(JsVal::Undefined)
        });
    }
}
pub(crate) fn install(rt: &mut JsRuntime) {
    mse::install(rt);
    let global = JsVal::Object(rt.global_obj);
    if let Ok(JsVal::Object(ctor)) = rt.get_prop(&global, "Audio") {
        rt.set_prop_raw(
            ctor,
            "prototype",
            JsVal::Object(rt.dom_interfaces["HTMLAudioElement"]),
        );
    }
    install_urls(rt);
    let proto = rt.dom_interfaces["HTMLMediaElement"];
    let ctor = rt.get_prop(&global, "HTMLMediaElement").ok();
    for (name, n) in [
        ("HAVE_NOTHING", 0),
        ("HAVE_METADATA", 1),
        ("HAVE_CURRENT_DATA", 2),
        ("HAVE_FUTURE_DATA", 3),
        ("HAVE_ENOUGH_DATA", 4),
        ("NETWORK_EMPTY", 0),
        ("NETWORK_IDLE", 1),
        ("NETWORK_LOADING", 2),
        ("NETWORK_NO_SOURCE", 3),
    ] {
        rt.set_prop_raw(proto, name, num(n));
        if let Some(JsVal::Object(c)) = ctor {
            rt.set_prop_raw(c, name, num(n));
        }
    }
    rt.set_native_method(proto, "canPlayType", |rt, this, args| {
        if unwrap_dom_node(rt, &this).is_none_or(|id| !media(rt, id)) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        let mime = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        Ok(JsVal::str(can_play_type(&mime)))
    });
    rt.set_native_method(proto, "play", |rt, this, _| {
        let id = node(rt, this)?;
        let p = rt.create_promise(PromiseState::Pending);
        let error = if !rt.media.activated && audible(rt, id) {
            Some("NotAllowedError")
        } else if rt.media.items.get(&id).is_some_and(|e| e.error.is_some()) {
            Some("NotSupportedError")
        } else {
            None
        };
        if let Some(error) = error {
            let value =
                throw_dom_exception(rt, if error == "NotAllowedError" { 0 } else { 9 }, error);
            rt.settle_promise(p, value, true);
        } else {
            rt.media.items.entry(id).or_default().promises.push(p);
            request_play(rt, id);
        }
        Ok(JsVal::Object(p))
    });
    rt.set_native_method(proto, "pause", |rt, this, _| {
        let id = node(rt, this)?;
        pause(rt, id);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "load", |rt, this, _| {
        let id = node(rt, this)?;
        reset(rt, id, true);
        rt.media.items.entry(id).or_default().request = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "fastSeek", |rt, this, args| {
        let id = node(rt, this)?;
        seek(rt, id, args.first().map_or(0., JsVal::to_number))?;
        Ok(JsVal::Undefined)
    });
    let proto = rt.dom_interfaces["HTMLVideoElement"];
    rt.set_native_method(proto, "getVideoPlaybackQuality", |rt, this, _| {
        let id = node(rt, this)?;
        let o = rt.alloc_plain_obj();
        let (total, dropped) = rt
            .media
            .items
            .get(&id)
            .map_or((0, 0), |e| (e.snap.decoded, e.snap.dropped));
        rt.set_prop_raw(o, "creationTime", num(rt.now_ms()));
        rt.set_prop_raw(o, "totalVideoFrames", num(total as f64));
        rt.set_prop_raw(o, "droppedVideoFrames", num(dropped as f64));
        rt.set_prop_raw(o, "corruptedVideoFrames", num(0));
        Ok(JsVal::Object(o))
    });
    rt.set_native_method(proto, "requestVideoFrameCallback", |rt, this, args| {
        let id = node(rt, this)?;
        let Some(&JsVal::Object(cb)) = args.first().filter(
            |v| matches!(v,JsVal::Object(o) if matches!(rt.heap[o.0].kind,ObjectKind::Function(_))),
        ) else {
            return Err(rt.throw_str("TypeError: expected callback"));
        };
        rt.media.next_callback = rt.media.next_callback.wrapping_add(1).max(1);
        let handle = rt.media.next_callback;
        rt.media
            .items
            .entry(id)
            .or_default()
            .callbacks
            .insert(handle, cb);
        Ok(num(handle))
    });
    rt.set_native_method(proto, "cancelVideoFrameCallback", |rt, this, args| {
        let id = node(rt, this)?;
        if let Some(v) = args.first() {
            rt.media
                .items
                .entry(id)
                .or_default()
                .callbacks
                .remove(&(v.to_number() as u32));
        }
        Ok(JsVal::Undefined)
    });
}

fn resolve(rt: &JsRuntime, src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    Url::parse_web(src, Some(&rt.document_base_url))
        .map_or_else(|_| src.to_owned(), |u| u.to_string())
}
fn reflected(key: &str) -> Option<&'static str> {
    Some(match key {
        "autoplay" => "autoplay",
        "loop" => "loop",
        "controls" => "controls",
        "playsInline" => "playsinline",
        "defaultMuted" => "muted",
        "disablePictureInPicture" => "disablepictureinpicture",
        "disableRemotePlayback" => "disableremoteplayback",
        _ => return None,
    })
}
pub(crate) fn get(rt: &mut JsRuntime, id: NodeId, key: &str) -> Option<JsVal> {
    if !media(rt, id) {
        return None;
    }
    if let Some(attr_name) = reflected(key) {
        return Some(JsVal::Bool(attr(rt, id, attr_name)));
    }
    let e = rt.media.items.get(&id);
    let ready = e.is_some_and(|e| e.snap.ready);
    let attachment = e.and_then(|e| e.attached);
    let metadata = e.and_then(|e| e.metadata);
    let position = e.map_or(0, Element::position);
    let time = seconds(position);
    Some(match key {
        "currentTime" => num(time),
        "duration" if attachment.is_some() => num(rt.media.mse.duration(attachment.unwrap())),
        "duration" => num(e
            .filter(|_| ready)
            .map_or(f64::NAN, |e| seconds(e.snap.duration))),
        "paused" => JsVal::Bool(!e.is_some_and(|e| e.want_play)),
        "ended" => JsVal::Bool(e.is_some_and(|e| e.snap.ended)),
        "muted" => JsVal::Bool(muted(rt, id)),
        "volume" => num(e.map_or(1., |e| e.volume as f64)),
        "playbackRate" => num(e.map_or(1., |e| e.rate)),
        "defaultPlaybackRate" => num(e.map_or(1., |e| e.default_rate)),
        "seeking" => JsVal::Bool(ready && e.is_some_and(|e| e.pending_seek.is_some())),
        "videoWidth" | "videoHeight" => {
            let p = e.and_then(|e| e.snap.picture.as_ref());
            num(p.map_or_else(
                || metadata.map_or(0, |d| if key == "videoWidth" { d.0 } else { d.1 }),
                |p| {
                    if key == "videoWidth" {
                        p.width
                    } else {
                        p.height
                    }
                },
            ))
        }
        "src" | "poster" => JsVal::str(resolve(
            rt,
            &rt.doc.get_attribute(id, key).unwrap_or_default(),
        )),
        "currentSrc" => JsVal::str(e.map_or("", |e| e.current.as_str())),
        "preload" => JsVal::str(match rt.doc.get_attribute(id, key).as_deref() {
            Some("none") => "none",
            Some("auto" | "") => "auto",
            _ => "metadata",
        }),
        "srcObject" => e.and_then(|e| e.object).map_or(JsVal::Null, JsVal::Object),
        "error" => e.and_then(|e| e.error).map_or(JsVal::Null, JsVal::Object),
        "readyState" => num(if ready && e.is_some_and(|e| !e.snap.waiting) {
            4
        } else if metadata.is_some() {
            1
        } else {
            0
        }),
        "networkState" => num(if e.is_some_and(|e| e.error.is_some()) {
            3
        } else if ready {
            1
        } else if e.is_some_and(|e| e.awaiting) {
            2
        } else {
            0
        }),
        "webkitDecodedFrameCount" => num(e.map_or(0, |e| e.snap.decoded) as f64),
        "webkitDroppedFrameCount" => num(e.map_or(0, |e| e.snap.dropped) as f64),
        "buffered" | "seekable" if attachment.is_some() => {
            let ranges = rt.media.mse.ranges(attachment.unwrap(), key == "seekable");
            time_ranges(rt, ranges)
        }
        "buffered" | "seekable" | "played" => {
            let ranges = if let Some(e) = e.filter(|_| ready) {
                match key {
                    "buffered" => e.snap.buffered.clone(),
                    "played" if e.played && position > 0 => vec![(0, position)],
                    "seekable" => vec![(0, e.snap.duration)],
                    _ => vec![],
                }
            } else {
                vec![]
            };
            time_ranges(rt, ranges)
        }
        _ => return None,
    })
}

pub(crate) fn attr_changed(rt: &mut JsRuntime, id: NodeId, name: &str) {
    if media(rt, id) && name.eq_ignore_ascii_case("src") {
        reset(rt, id, true);
        rt.media.items.entry(id).or_default().request = true;
    }
}

pub(crate) fn set(rt: &mut JsRuntime, id: NodeId, key: &str, value: &JsVal) -> Result<bool, JsVal> {
    if !media(rt, id) {
        return Ok(false);
    }
    if let Some(name) = reflected(key) {
        if value.to_bool() {
            rt.doc.set_attribute(id, name, "");
        } else {
            rt.doc.remove_attribute(id, name);
        }
        rt.dom_mutated = true;
        return Ok(true);
    }
    match key {
        "currentTime" => seek(rt, id, value.to_number())?,
        "src" | "poster" | "preload" => {
            let s = rt.val_to_string(value);
            rt.doc.set_attribute(id, key, &s);
            if key == "src" {
                reset(rt, id, true);
                rt.media.items.entry(id).or_default().request = true;
            }
            rt.dom_mutated = true;
        }
        "srcObject" => {
            let object = match value {
                JsVal::Null => None,
                JsVal::Object(o)
                    if rt.media.mse.owns(*o) || crate::blob::read(rt, value).is_some() =>
                {
                    Some(*o)
                }
                _ => return Err(rt.throw_str("TypeError: unsupported media provider")),
            };
            reset(rt, id, true);
            let item = rt.media.items.entry(id).or_default();
            item.object = object;
            item.request = true;
        }
        "volume" | "muted" => {
            let e = rt.media.items.entry(id).or_default();
            if key == "volume" {
                let n = value.to_number();
                if !n.is_finite() {
                    return Err(rt.throw_str("TypeError: volume must be finite"));
                }
                if !(0.0..=1.0).contains(&n) {
                    return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
                }
                if e.volume == n as f32 {
                    return Ok(true);
                }
                e.volume = n as f32;
            } else {
                let mute = value.to_bool();
                if e.muted == Some(mute) {
                    return Ok(true);
                }
                e.muted = Some(mute);
            }
            rt.media.post(id, "volumechange");
            if audible(rt, id) && !rt.media.activated {
                pause(rt, id);
            }
            let is_muted = muted(rt, id);
            let activated = rt.media.activated;
            if let Some(e) = rt.media.items.get(&id)
                && let Some(player) = &e.player
            {
                player.configure(if is_muted || !activated { 0. } else { e.volume }, e.rate);
            }
        }
        "playbackRate" | "defaultPlaybackRate" => {
            let n = value.to_number();
            if !n.is_finite() {
                return Err(rt.throw_str("TypeError: rate must be finite"));
            }
            if !(0.25..=4.0).contains(&n) {
                return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
            }
            let is_muted = muted(rt, id);
            let activated = rt.media.activated;
            let e = rt.media.items.entry(id).or_default();
            if key == "playbackRate" {
                e.rate = n;
                if let Some(player) = &e.player {
                    player.configure(if is_muted || !activated { 0. } else { e.volume }, e.rate);
                }
            } else {
                e.default_rate = n;
            }
            rt.media.post(id, "ratechange");
        }
        "duration" | "paused" | "ended" | "seeking" | "videoWidth" | "videoHeight"
        | "currentSrc" | "error" | "readyState" | "networkState" | "buffered" | "seekable"
        | "played" => {}
        _ => return Ok(false),
    }
    Ok(true)
}

fn reset(rt: &mut JsRuntime, id: NodeId, explicit: bool) {
    mse::detach(rt, id);
    if explicit {
        settle(rt, id, Some("AbortError"));
    }
    let e = rt.media.items.entry(id).or_default();
    let notify = e.snap.ready || e.awaiting;
    if explicit {
        e.paused_by_user = false;
        e.want_play = false;
        e.pending_seek = None;
    }
    e.selected.clear();
    e.current.clear();
    e.snap = Snapshot::default();
    e.metadata = None;
    e.error = None;
    e.player = None;
    e.awaiting = false;
    e.played = false;
    e.last_audio_error = None;
    e.cached_rgba_serial = 0;
    e.cached_rgba = None;
    e.generation = e.generation.wrapping_add(1);
    if rt.doc.media_surfaces.remove(&id).is_some() {
        rt.view.invalidate();
        rt.dom_mutated = true;
    }
    if notify {
        rt.media.post(id, "emptied");
    }
}
fn fail(rt: &mut JsRuntime, id: NodeId, code: u32, message: &str) {
    let error = rt.alloc_plain_obj();
    for (n, label) in [
        "MEDIA_ERR_ABORTED",
        "MEDIA_ERR_NETWORK",
        "MEDIA_ERR_DECODE",
        "MEDIA_ERR_SRC_NOT_SUPPORTED",
    ]
    .into_iter()
    .enumerate()
    {
        rt.set_prop_raw(error, label, num(n as u32 + 1));
    }
    rt.set_prop_raw(error, "code", num(code));
    rt.set_prop_raw(error, "message", JsVal::str(message));
    let e = rt.media.items.entry(id).or_default();
    e.error = Some(error);
    e.awaiting = false;
    e.want_play = false;
    e.player = None;
    e.request = false;
    e.pending_seek = None;
    rt.media.post(id, "error");
    settle(rt, id, Some("NotSupportedError"));
}
fn candidate(rt: &JsRuntime, id: NodeId) -> Option<String> {
    if let Some(src) = rt.doc.get_attribute(id, "src") {
        return Some(resolve(rt, &src));
    }
    for child in rt.doc.element_children(id) {
        let Some(el) = rt.doc.as_element(child).filter(|e| e.tag_name == "source") else {
            continue;
        };
        if let Some(src) = el.get_attr("src").filter(|s| !s.is_empty())
            && el
                .get_attr("type")
                .is_none_or(|t| t.is_empty() || !can_play_type(t).is_empty())
        {
            return Some(resolve(rt, src));
        }
    }
    None
}
fn open(
    rt: &mut JsRuntime,
    id: NodeId,
    src: &str,
    object: Option<ObjId>,
) -> Result<Player, String> {
    let url = Url::parse_web(src, Some(&rt.document_base_url))?;
    if let Some(object) = object.or_else(|| rt.media.urls.get(src).copied()) {
        if rt
            .csp
            .as_ref()
            .is_some_and(|c| !c.allows_url("media-src", &rt.base_url, &url))
        {
            return Err("Blocked media URL".into());
        }
        if rt.media.mse.owns(object) {
            return mse::attach(rt, object, id);
        }
        let blob = crate::blob::read(rt, &JsVal::Object(object)).ok_or("Invalid media source")?;
        return Player::open(Source::Memory(Arc::from(blob.bytes())));
    }
    if !matches!(url.scheme.as_str(), "https" | "http" | "data" | "file") {
        return Err("Unavailable URL".into());
    }
    let mut request = HttpRequest::subresource_get(url, &rt.base_url);
    let mut policy = ResourcePolicy::new(ResourceKind::Media, rt.csp.clone());
    policy.cors = rt.doc.get_attribute(id, "crossorigin").map(|s| {
        if s.eq_ignore_ascii_case("use-credentials") {
            Credentials::Include
        } else {
            Credentials::SameOrigin
        }
    });
    request.resource = Some(policy);
    Player::open(Source::network(rt.http_client.clone(), request))
}
fn select(rt: &mut JsRuntime, id: NodeId, attached: bool) {
    let object = rt.media.items.get(&id).and_then(|e| e.object);
    let src = if let Some(o) = object {
        Some(format!("blob:null/element-{}", o.0))
    } else {
        candidate(rt, id)
    };
    let chosen = src.as_deref().unwrap_or_default();
    let changed = rt.media.items.get(&id).is_some_and(|e| {
        (e.selected != chosen && (!e.selected.is_empty() || e.error.is_some()))
            || (src.is_none() && (!e.selected.is_empty() || e.error.is_some() || e.player.is_some()))
    });
    if changed {
        reset(rt, id, true);
    }
    let autoplay = attached && attr(rt, id, "autoplay") && (!audible(rt, id) || rt.media.activated);
    let defer = rt
        .doc
        .get_attribute(id, "preload")
        .is_some_and(|v| v == "none");
    let e = rt.media.items.entry(id).or_default();
    if !attached && e.was_attached && e.want_play {
        e.was_attached = false;
        pause(rt, id);
        return;
    }
    e.was_attached = attached;
    e.request = false;
    if e.error.is_some() || e.player.is_some() {
        return;
    }
    let Some(src) = src else {
        return;
    };
    if defer && !autoplay && !e.want_play && e.pending_seek.is_none() && !src.starts_with("blob:") {
        return;
    }
    if src.is_empty() {
        fail(rt, id, 4, "Empty media URL");
        return;
    }
    e.selected = src.clone();
    e.current = if object.is_some() {
        String::new()
    } else {
        src.clone()
    };
    e.awaiting = true;
    let automatic = autoplay && !e.paused_by_user;
    rt.media.post(id, "loadstart");
    let Ok(player) = open(rt, id, &src, object) else {
        fail(rt, id, 4, "Unsupported media source");
        return;
    };
    if let Some(waker) = &rt.media.frame_waker {
        player.set_frame_waker(Arc::clone(waker));
    }
    let has_controls = attr(rt, id, "controls");
    player.set_gpu_nv12_mode(rt.media.gpu_video_overlay && !has_controls);
    let is_muted = muted(rt, id);
    let activated = rt.media.activated;
    let e = rt.media.items.get_mut(&id).unwrap();
    player.configure(if is_muted || !activated { 0. } else { e.volume }, e.rate);
    if let Some(time) = e.pending_seek {
        player.seek(time);
    }
    if e.want_play || automatic {
        if !e.want_play {
            e.want_play = true;
            rt.media.post(id, "play");
        }
        player.play();
    }
    rt.media.items.get_mut(&id).unwrap().player = Some(player);
}

fn present(rt: &mut JsRuntime, id: NodeId, now: f64) -> bool {
    let is_muted = muted(rt, id);
    let looping = attr(rt, id, "loop");
    let has_controls = attr(rt, id, "controls");
    let mut events = Vec::new();
    let mut repaint = false;
    let mut success = false;
    let mut callbacks = BTreeMap::new();
    let Some(e) = rt.media.items.get_mut(&id) else {
        return false;
    };
    let want_gpu_nv12 = rt.media.gpu_video_overlay && !has_controls;
    if let Some(player) = &e.player {
        player.set_gpu_nv12_mode(want_gpu_nv12);
        player.configure(
            if is_muted || !rt.media.activated {
                0.
            } else {
                e.volume
            },
            e.rate,
        );
        let next = player.snapshot();
        if next.failed.is_some() {
            let ready = e.snap.ready;
            fail(
                rt,
                id,
                if ready { 3 } else { 4 },
                "Could not load or decode media",
            );
            return true;
        }
        if next.audio_error != e.last_audio_error {
            e.last_audio_error = next.audio_error.clone();
            if let Some(msg) = &e.last_audio_error {
                rt.console.push(ConsoleEntry {
                    level: LogLevel::Warn,
                    text: format!("Media audio warning: {msg}"),
                });
            }
        }
        if next.waiting {
            if e.want_play && !e.snap.waiting {
                events.push("waiting");
            }
            e.snap = next;
        } else if next.ready && !next.seeking {
            if !e.snap.ready {
                e.awaiting = false;
                if e.metadata.is_none() {
                    events.extend(["durationchange", "loadedmetadata"]);

                }
                events.extend(["loadeddata", "progress", "canplay", "canplaythrough"]);
                rt.dom_mutated = true;
            } else if e.snap.waiting {
                events.push("canplay");
            }
            if e.pending_seek.take().is_some() {
                events.extend(["timeupdate", "seeked"]);
                e.last_time = now;
            }
            if next.running && e.want_play {
                if !e.snap.running || !e.played {
                    events.push("playing");
                }
                e.played = true;
                success = true;
            }
            if next.ended && !e.snap.ended && e.want_play {
                if looping {
                    player.play();
                    e.pending_seek = Some(0);
                } else {
                    e.want_play = false;
                    e.paused_by_user = true;
                    events.extend(["timeupdate", "pause", "ended"]);
                }
            } else if next.running && now - e.last_time >= 250. {
                e.last_time = now;
                events.push("timeupdate");
            }
            if next.picture.as_ref().is_some_and(|p| {
                e.snap.picture.as_ref().is_none_or(|q| {
                    p.serial != q.serial
                        || (!p.rgba.is_empty() && !Arc::ptr_eq(&p.rgba, &q.rgba))
                })
            }) {
                let prev=e.snap.picture.as_ref().map(|p|(p.width,p.height)).or(e.metadata);
                let dims=next.picture.as_ref().map(|p|(p.width,p.height));
                if dims!=prev {
                    events.push("resize");
                    rt.view.invalidate();
                    rt.dom_mutated=true;
                }
                callbacks = std::mem::take(&mut e.callbacks);
                repaint = true;
            }
            if next.buffered != e.snap.buffered && e.snap.ready {
                events.push("progress");
            }
            e.snap = next;
        }
    }
    let pic = e.snap.picture.as_ref();
    let has_nv12 = pic.and_then(|p| p.nv12.as_ref()).is_some_and(|f| f.is_valid());
    let has_rgba = pic.is_some_and(|p| !p.rgba.is_empty());
    let next_gpu_overlay = want_gpu_nv12 && has_nv12 && !has_rgba;
    let surface = rt.doc.media_surfaces.entry(id).or_default();
    let time = seconds(e.position());
    let mut surface_updated = false;
    if surface.playing != e.want_play
        || surface.muted != is_muted
        || surface.failed != e.error.is_some()
        || surface.gpu_overlay != next_gpu_overlay
        || (has_controls && ((surface.time - time).abs() >= 0.05 || !events.is_empty()))
        || repaint
    {
        let rgba = if next_gpu_overlay {
            None
        } else if has_rgba {
            pic.map(|p| p.rgba.clone())
        } else if let Some(p) = pic {
            if e.cached_rgba_serial != p.serial {
                e.cached_rgba = p.to_rgba();
                e.cached_rgba_serial = p.serial;
            }
            e.cached_rgba.clone()
        } else {
            None
        };
        *surface = MediaSurface {
            width: pic.map_or(0, |p| p.width),
            height: pic.map_or(0, |p| p.height),
            rgba,
            gpu_overlay: next_gpu_overlay,
            duration: seconds(e.snap.duration),
            time,
            buffered: e
                .snap
                .buffered
                .iter()
                .find(|(a, b)| *a <= e.position() && e.position() <= *b)
                .map_or(0., |v| seconds(v.1)),
            playing: e.want_play,
            muted: is_muted,
            failed: e.error.is_some(),
            tainted: e.snap.origin_tainted,
        };
        repaint = true;
        surface_updated = true;
    }
    let (width, height, media_time, total) = (
        surface.width,
        surface.height,
        pic.map_or(time, |p| seconds(p.pts)),
        e.snap.decoded.saturating_sub(e.snap.dropped),
    );
    if surface_updated && !rt.media.dirty_nodes.contains(&id) {
        rt.media.dirty_nodes.push(id);
    }
    for event in events {
        rt.media.post(id, event);
    }
    if success {
        settle(rt, id, None);
        rt.drain_microtasks();
    }
    for cb in callbacks.into_values() {
        let meta = rt.alloc_plain_obj();
        for (key, value) in [
            ("mediaTime", media_time),
            ("width", width as f64),
            ("height", height as f64),
            ("presentationTime", now),
            ("expectedDisplayTime", now),
            ("presentedFrames", total as f64),
        ] {
            rt.set_prop_raw(meta, key, num(value));
        }
        let _ = rt.call_function(cb, JsVal::Undefined, &[num(now), JsVal::Object(meta)]);
    }
    repaint
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let before_mutated = rt.dom_mutated;
    mse::tick(rt);
    let mut repaint = rt.dom_mutated && !before_mutated;
    if rt.doc.media_elements.is_empty() {
        return repaint;
    }
    let changed = rt.media.generation != rt.doc.dirty_generation;
    rt.media.generation = rt.doc.dirty_generation;
    let now = rt.now_ms();
    let ids = rt.doc.media_elements.clone();
    for id in ids {
        let requested = rt.media.items.get(&id).is_some_and(|e| e.request);
        if changed || requested {
            let attached = is_connected_to_main_doc(&rt.doc, id);
            if attached || requested || rt.media.items.contains_key(&id) {
                select(rt, id, attached);
            }
        }
        repaint |= present(rt, id, now);
    }
    for _ in 0..rt.media.queue.len().min(256) {
        let Some((id, g, event)) = rt.media.queue.pop_front() else {
            break;
        };
        if rt
            .media
            .items
            .get(&id)
            .is_some_and(|item| item.generation == g)
        {
            dispatch_dom_event(
                rt,
                Some(id),
                DomEventInit {
                    event_type: event.into(),
                    ..Default::default()
                },
            );
            rt.drain_microtasks();
            if attr(rt, id, "controls") || rt.dom_mutated {
                repaint = true;
            }
        }
    }
    repaint
}
impl JsRuntime {
    fn activate_media(&mut self) {
        let newly_activated = !self.media.activated;
        self.media.activated = true;
        if newly_activated {
            let ids: Vec<NodeId> = self.media.items.keys().copied().collect();
            for id in ids {
                let is_muted = muted(self, id);
                if let Some(e) = self.media.items.get(&id)
                    && let Some(player) = &e.player
                {
                    player.configure(if is_muted { 0. } else { e.volume }, e.rate);
                }
            }
        }
    }
    /// Only the embedding UI calls this for actual user input. A DOM
    /// dispatch, including a scripted click, cannot unlock sound.
    pub fn note_user_input(&mut self) {
        self.activate_media();
        self.fullscreen.note();
    }
    /// Restores sticky media autoplay activation inherited from a prior real
    /// user gesture in the same tab across same-tab renderer swaps, without
    /// granting transient fullscreen capability.
    pub fn restore_media_activation(&mut self) {
        self.activate_media();
    }
    /// Returns and clears the DOM `NodeId`s whose `MediaSurface` updated since
    /// the last call so `Tab` can clip partial repaints to the dirty `<video>`
    /// rect(s) when nothing else in the document mutated.
    pub fn take_dirty_media_nodes(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.media.dirty_nodes)
    }
    /// True while any media element is actively playing, used to enable frame-budget
    /// time-slicing during heavy page hydration so video frames present smoothly.
    pub fn has_playing_media(&self) -> bool {
        self.media.items.values().any(|e| {
            e.player.is_some()
                && e.want_play
                && !e.paused_by_user
                && !e.snap.ended
                && e.error.is_none()
        })
    }
    /// Registers a wake callback invoked by background media workers as soon as a
    /// new video `Picture` or playback state transition is published.
    pub fn set_media_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.media.frame_waker = Some(Arc::clone(&waker));
        for e in self.media.items.values() {
            if let Some(player) = &e.player {
                player.set_frame_waker(Arc::clone(&waker));
            }
        }
    }
    /// Enables or disables direct GPU NV12 video overlay delivery. When enabled,
    /// eligible `<video>` elements without native controls skip CPU NV12->RGBA
    /// conversion and publish raw NV12 planes directly for D3D11 compositing.
    pub fn set_gpu_video_overlay(&mut self, enabled: bool) {
        if self.media.gpu_video_overlay == enabled {
            return;
        }
        self.media.gpu_video_overlay = enabled;
        let ids: Vec<NodeId> = self.media.items.keys().copied().collect();
        for id in ids {
            let has_controls = attr(self, id, "controls");
            if let Some(e) = self.media.items.get(&id)
                && let Some(player) = &e.player
            {
                player.set_gpu_nv12_mode(enabled && !has_controls);
            }
        }
    }
    /// Returns all connected `<video>` elements that currently hold a valid raw NV12 frame
    /// and do not use native browser controls.
    pub fn active_video_nv12_nodes(&self) -> Vec<(NodeId, ferrum_platform::Nv12Frame)> {
        let mut out = Vec::new();
        for &id in &self.doc.media_elements {
            let Some(el) = self.doc.as_element(id) else {
                continue;
            };
            if el.tag_name != "video" || el.get_attr("controls").is_some() {
                continue;
            }
            if !is_connected_to_main_doc(&self.doc, id) {
                continue;
            }
            if let Some(e) = self.media.items.get(&id)
                && let Some(pic) = e.snap.picture.as_ref()
                && let Some(nv12) = pic.nv12.as_ref()
                && nv12.is_valid()
            {
                out.push((id, nv12.clone()));
            }
        }
        out
    }
    /// Synchronizes `doc.media_surfaces` so only `promoted` punches a transparent GPU
    /// video hole (`gpu_overlay = true`), while any non-promoted video materializes
    /// cached RGBA pixels cleanly for software/transformed/multi-video painting.
    /// Returns `true` if any surface toggled between GPU hole and CPU RGBA.
    pub fn sync_video_overlay_surfaces(&mut self, promoted: Option<NodeId>) -> bool {
        let mut changed = false;
        let ids: Vec<NodeId> = self.media.items.keys().copied().collect();
        for id in ids {
            let is_promoted = promoted == Some(id);
            let Some(surface) = self.doc.media_surfaces.get_mut(&id) else {
                continue;
            };
            if is_promoted {
                if !surface.gpu_overlay || surface.rgba.is_some() {
                    surface.gpu_overlay = true;
                    surface.rgba = None;
                    changed = true;
                }
            } else if surface.gpu_overlay || (surface.rgba.is_none() && surface.width > 0 && surface.height > 0) {
                if let Some(e) = self.media.items.get_mut(&id)
                    && let Some(pic) = e.snap.picture.as_ref()
                {
                    let rgba = if !pic.rgba.is_empty() {
                        Some(Arc::clone(&pic.rgba))
                    } else {
                        if e.cached_rgba_serial != pic.serial {
                            e.cached_rgba = pic.to_rgba();
                            e.cached_rgba_serial = pic.serial;
                        }
                        e.cached_rgba.clone()
                    };
                    if surface.gpu_overlay || surface.rgba.is_none() != rgba.is_none() {
                        changed = true;
                    }
                    surface.gpu_overlay = false;
                    surface.rgba = rgba;
                } else if surface.gpu_overlay {
                    surface.gpu_overlay = false;
                    changed = true;
                }
            }
        }
        changed
    }
    /// Fast lock-free check for whether any active video worker has published a
    /// newer frame than what is currently presented in the DOM snapshot.
    pub fn has_pending_video_frame(&self) -> bool {
        self.media.items.values().any(|e| {
            let Some(player) = &e.player else {
                return false;
            };
            let latest = player.frame_serial();
            let presented = e.snap.picture.as_ref().map_or(0, |p| p.serial);
            latest != 0 && latest != presented
        })
    }
    /// Runs only media presentation and pending MSE updates without executing
    /// unrelated page timers/rAF/idle callbacks, allowing 30-60 FPS video frame
    /// delivery during heavy page hydration.
    pub fn tick_media_only(&mut self) -> bool {
        self.begin_task();
        self.view.begin_tick();
        tick(self)
    }
}

impl JsRuntime {
    pub fn media_action(&mut self, id: NodeId, action: ferrum_layout::MediaAction) {
        if !media(self, id) || !attr(self, id, "controls") {
            return;
        }
        self.note_user_input();
        match action {
            ferrum_layout::MediaAction::PlayPause => {
                if self.media.items.get(&id).is_some_and(|e| e.want_play) {
                    pause(self, id);
                } else {
                    if self.media.items.get(&id).is_some_and(|e| e.error.is_some()) {
                        reset(self, id, true);
                    }
                    request_play(self, id);
                }
            }
            ferrum_layout::MediaAction::Mute => {
                let next = !muted(self, id);
                let _ = set(self, id, "muted", &JsVal::Bool(next));
            }
            ferrum_layout::MediaAction::Seek(fraction) => {
                if let Some(e) = self.media.items.get(&id).filter(|e| e.snap.ready) {
                    let _ = seek(self, id, seconds(e.snap.duration) * fraction.clamp(0., 1.));
                }
            }
        }
    }
    pub fn media_key(&mut self, key: &str) -> bool {
        let Some(id) = self
            .focused_node
            .filter(|&id| media(self, id) && attr(self, id, "controls"))
        else {
            return false;
        };
        match key {
            "Space" | "Enter" => self.media_action(id, ferrum_layout::MediaAction::PlayPause),
            "KeyM" => self.media_action(id, ferrum_layout::MediaAction::Mute),
            "ArrowLeft" | "ArrowRight" => {
                let at = self
                    .media
                    .items
                    .get(&id)
                    .map_or(0., |e| seconds(e.position()));
                let _ = seek(self, id, at + if key == "ArrowLeft" { -5. } else { 5. });
            }
            "ArrowUp" | "ArrowDown" => {
                let level = self.media.items.get(&id).map_or(1., |e| e.volume as f64);
                let _ = set(
                    self,
                    id,
                    "volume",
                    &num((level + if key == "ArrowUp" { 0.05 } else { -0.05 }).clamp(0., 1.)),
                );
            }
            _ => return false,
        }
        true
    }
}
