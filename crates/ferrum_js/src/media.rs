//! HTML audio/video elements. Data and the playback clock live on a
//! worker. All DOM events, promises and video callbacks stay on this VM.
use crate::{
    JsRuntime,
    requests::{Transfer, TransferKind, TransferState, next_net_request_id},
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
use std::time::Instant;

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

/// A gap between two confirmed submissions represents missed display
/// deadlines among pictures the video clock already counted in the total.
#[derive(Default)]
struct DisplayLoss {
    dropped: u64,
    floor: u64,
}

impl DisplayLoss {
    fn discontinuity(&mut self, serial: u64) {
        self.floor = serial.saturating_add(1);
    }

    fn record(&mut self, latest: u64, previous: u64, current: u64) {
        let player = latest >> 40;
        if player == 0
            || previous >> 40 != player
            || current >> 40 != player
            || current > latest
            || previous < self.floor
            || previous >= current
        {
            return;
        }
        self.floor = current;
        self.dropped = self.dropped.saturating_add(current - previous - 1);
    }
}

struct Element {
    selected: String,
    current: String,
    player: Option<Player>,
    snap: Snapshot,
    display_loss: DisplayLoss,
    volume: f64,
    muted: Option<bool>,
    rate: f64,
    default_rate: f64,
    error: Option<ObjId>,
    request: bool,
    awaiting: bool,
    want_play: bool,
    played: Vec<(i64, i64)>,
    playing_notified: bool,
    waiting_notified: bool,
    suspend_notified: bool,
    paused_by_user: bool,
    pending_seek: Option<i64>,
    promises: Vec<ObjId>,
    callbacks: BTreeMap<u32, ObjId>,
    last_time: f64,
    generation: u64,
    object: Option<ObjId>,
    attached: Option<ObjId>,
    text_tracks: Option<ObjId>,
    metadata: Option<(u32, u32)>,
    last_ready_state: u8,
    was_attached: bool,
    last_audio_error: Option<String>,
    cached_rgba_serial: u64,
    cached_rgba: Option<Arc<[u8]>>,
    net_transfer: Option<Transfer>,
}
impl Default for Element {
    fn default() -> Self {
        Self {
            selected: String::new(),
            current: String::new(),
            player: None,
            snap: Default::default(),
            display_loss: DisplayLoss::default(),
            volume: 1.,
            muted: None,
            rate: 1.,
            default_rate: 1.,
            error: None,
            request: false,
            awaiting: false,
            want_play: false,
            played: Vec::new(),
            playing_notified: false,
            waiting_notified: false,
            suspend_notified: false,
            paused_by_user: false,
            pending_seek: None,
            promises: Vec::new(),
            callbacks: BTreeMap::new(),
            last_time: 0.,
            generation: 0,
            object: None,
            attached: None,
            text_tracks: None,
            metadata: None,
            last_ready_state: 0,
            was_attached: false,
            last_audio_error: None,
            cached_rgba_serial: 0,
            cached_rgba: None,
            net_transfer: None,
        }
    }
}
impl Element {
    fn record_playback(&mut self, next: &Snapshot) {
        if (!self.snap.running && !next.running) || self.snap.waiting || self.snap.seeking || next.seeking
            || self.pending_seek.is_some() || next.position <= self.snap.position
        {
            return;
        }
        let (start, end) = (self.snap.position, next.position);
        if let Some(last) = self.played.last_mut() && last.1 == start {
            last.1 = end;
            return;
        }
        // After a backward seek a replay can extend or bridge old ranges.
        // Never include the unplayed interval crossed by a forward seek.
        let first = self.played.partition_point(|&(_, b)| b < start);
        let after = self.played.partition_point(|&(a, _)| a <= end);
        if first == after {
            self.played.insert(first, (start, end));
        } else {
            self.played[first] = (self.played[first].0.min(start), self.played[after - 1].1.max(end));
            self.played.drain(first + 1..after);
        }
    }

    fn video_quality(&self) -> (u64, u64) {
        let (total, dropped) = self.player.as_ref().map_or_else(
            || (self.snap.presented.saturating_add(self.snap.dropped), self.snap.dropped),
            Player::playback_quality,
        );
        (total, total.min(dropped.saturating_add(self.display_loss.dropped)))
    }

    fn active(&self) -> bool {
        self.awaiting || self.want_play || self.pending_seek.is_some() || self.request
    }
    fn position(&self) -> i64 {
        self.pending_seek.unwrap_or(self.snap.position)
    }
    fn ready_state(&self, sources: &mse::Registry, snap: &Snapshot, position: i64) -> u8 {
        if !snap.ready {
            return u8::from(self.metadata.is_some());
        }
        let Some(id) = self.attached else {
            return if snap.waiting { 1 } else { 4 };
        };
        // B-frame preroll may put the first picture just after time zero.
        // Use the same initial tolerance as the media clock.
        let position = if position == 0 && !snap.waiting {
            snap.buffered.first().map_or(0, |&(start, _)| {
                if start <= 100_000 { start } else { 0 }
            })
        } else {
            position
        };
        sources.data_state(id, position, self.rate, snap.waiting)
    }
}
struct MediaTask {
    id: NodeId,
    generation: u64,
    event: Option<&'static str>,
    promises: Vec<ObjId>,
    rejection: Option<&'static str>,
}

#[derive(Default)]
pub(crate) struct State {
    defer_start: bool,
    mse: mse::Registry,
    items: HashMap<NodeId, Element>,
    queue: VecDeque<MediaTask>,
    dispatching: Vec<ObjId>,
    ranges: HashMap<ObjId, Vec<(i64, i64)>>,
    urls: HashMap<String, (u16, ObjId)>,
    dirty_nodes: Vec<NodeId>,
    frame_waker: Option<Arc<dyn Fn() + Send + Sync>>,
    gpu_video_overlay: bool,
    next_callback: u32,
    activated: bool,
    tab_muted: bool,
    generation: u64,
    activity_gen: u64,
}
impl State {
    pub fn busy(&self) -> bool {
        self.mse.busy() || !self.queue.is_empty() || self.items.values().any(Element::active)
    }
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.urls
            .values()
            .map(|&(_, id)| id)
            .chain(self.items.values().flat_map(|e| {
                e.promises
                    .iter()
                    .copied()
                    .chain(e.error)
                    .chain(e.object)
                    .chain(e.attached)
                    .chain(e.text_tracks)
                    .chain(e.callbacks.values().copied())
            }))
            .chain(self.queue.iter().flat_map(|task| task.promises.iter().copied()))
            .chain(self.dispatching.iter().copied())
            .chain(self.mse.roots())
    }
    pub(crate) fn pinned_nodes(&self, out: &mut std::collections::HashSet<NodeId>) {
        out.extend(self.items.keys().copied());
        out.extend(self.queue.iter().map(|task| task.id));
        out.extend(self.dirty_nodes.iter().copied());
        self.mse.pinned_nodes(out);
    }
    pub(crate) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.items.retain(|node, _| !freed.contains(node));
        self.queue.retain(|task| !freed.contains(&task.id));
        self.dirty_nodes.retain(|node| !freed.contains(node));
        self.mse.forget_nodes(freed);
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
    pub(crate) fn discard_realm(
        &mut self,
        realm: u16,
        doc: &ferrum_html::Document,
        doc_root: Option<NodeId>,
    ) {
        self.urls.retain(|_, (owner_realm, _)| *owner_realm != realm);
        if let Some(root) = doc_root {
            let belongs = |nid: NodeId| doc.nodes.get(nid.0).is_some_and(|n| n.owner_doc == root);
            self.items.retain(|&nid, _| !belongs(nid));
            self.queue.retain(|t| !belongs(t.id));
            self.dirty_nodes.retain(|&nid| !belongs(nid));
        }
    }
    fn post(&mut self, id: NodeId, event: &'static str) {
        let generation = self.items.get(&id).map_or(0, |e| e.generation);
        if self.queue.len() < 4096 {
            self.queue.push_back(MediaTask {
                id, generation, event: Some(event), promises: Vec::new(), rejection: None,
            });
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
fn effective_muted(rt: &JsRuntime, id: NodeId) -> bool {
    rt.media.tab_muted || muted(rt, id)
}
fn audible(rt: &JsRuntime, id: NodeId) -> bool {
    !muted(rt, id) && rt.media.items.get(&id).is_none_or(|e| e.volume > 0.)
}
fn trace_element(rt: &JsRuntime, id: NodeId, event: &'static str, cause: &'static str) {
    if ferrum_media::trace_start().is_none() { return; }
    let e = rt.media.items.get(&id);
    let src = e.and_then(|e| e.attached);
    let position = e.map_or(0, Element::position);
    let end = src.map_or(0, |s| rt.media.mse.buffered_end(s, position));
    ferrum_media::trace(format_args!(
        "event={event} cause={cause} js_ms={:.3} node={} source={} player={} gen={} pos_us={position} buffered_end_us={end} ready={} play={} waiting={} seeking={} error={} presented={} dropped={} pending_play={}",
        rt.now_ms(), id.0, src.map_or(0, |s| s.0),
        e.and_then(|e| e.player.as_ref()).map_or(0, Player::trace_id),
        e.map_or(0, |e| e.generation), e.map_or(0, |e| e.ready_state(&rt.media.mse, &e.snap, position)),
        e.is_some_and(|e| e.want_play), e.is_some_and(|e| e.snap.waiting),
        e.is_some_and(|e| e.pending_seek.is_some()), e.is_some_and(|e| e.error.is_some()),
        e.map_or(0, |e| e.snap.presented), e.map_or(0, |e| e.snap.dropped.saturating_add(e.display_loss.dropped)),
        e.map_or(0, |e| e.promises.len()),
    ));
}
fn settle(rt: &mut JsRuntime, id: NodeId, error: Option<&str>) {
    let Some(e) = rt.media.items.get_mut(&id) else {
        return;
    };
    let promises = std::mem::take(&mut e.promises);
    settle_list(rt, promises, error);
}

fn settle_list(rt: &mut JsRuntime, promises: Vec<ObjId>, error: Option<&str>) {
    for p in promises {
        let value = if let Some(name) = error {
            throw_dom_exception(rt, if name == "AbortError" { 20 } else { 9 }, name)
        } else {
            JsVal::Undefined
        };
        rt.settle_promise(p, value, error.is_some());
    }
}

/// HTML's notify-about-playing and internal pause steps take the current
/// promise list before queuing the task. A listener may pause, play again,
/// change the source or run GC before the original promises are settled.
fn post_play_result(
    rt: &mut JsRuntime,
    id: NodeId,
    event: Option<&'static str>,
    rejection: Option<&'static str>,
) {
    let Some(e) = rt.media.items.get_mut(&id) else { return };
    let promises = std::mem::take(&mut e.promises);
    if event.is_none() && promises.is_empty() {
        return;
    }
    if rt.media.queue.len() < 4096 {
        rt.media.queue.push_back(MediaTask { id, generation: e.generation, event, promises, rejection });
    } else {
        settle_list(rt, promises, rejection);
    }
}

fn request_play(rt: &mut JsRuntime, id: NodeId) {
    trace_element(rt, id, "play_call", "request");
    let e = rt.media.items.entry(id).or_default();
    let fire = !e.want_play;
    e.want_play = true;
    e.paused_by_user = false;
    e.request = true;
    if e.snap.ended {
        e.snap.ended = false;
        e.pending_seek = Some(0);
        if let Some(player) = &e.player {
            e.display_loss.discontinuity(player.frame_serial());
        }
    }
    if let Some(player) = &e.player {
        player.play();
    }
    if fire {
        let waiting = e.ready_state(&rt.media.mse, &e.snap, e.position()) <= 2;
        e.waiting_notified = waiting;
        e.playing_notified = false;
        rt.media.post(id, "play");
        if waiting {
            rt.media.post(id, "waiting");
        }
    }
}
fn pause(rt: &mut JsRuntime, id: NodeId, cause: &'static str) {
    trace_element(rt, id, "pause_call", cause);
    let e = rt.media.items.entry(id).or_default();
    e.paused_by_user = true;
    if e.want_play {
        e.want_play = false;
        e.waiting_notified = false;
        e.playing_notified = false;
        if let Some(player) = &e.player {
            player.pause();
        }
        rt.media.post(id, "timeupdate");
        post_play_result(rt, id, Some("pause"), Some("AbortError"));
    }
}
fn seek(rt: &mut JsRuntime, id: NodeId, value: f64) -> Result<(), JsVal> {
    if !value.is_finite() {
        return Err(rt.throw_str("TypeError: expected finite media time"));
    }
    let e = rt.media.items.entry(id).or_default();
    // A live MSE timeline can extend well past the last received fragment,
    // and MediaSource.duration changes synchronously before the worker wakes.
    let (first_time, last_time) = if let Some(source) = e.attached
        && (e.snap.ready || e.metadata.is_some())
    {
        // MediaSource.seekable is either empty or one normalized range,
        // including any live range declared by the application.
        let Some(bounds) = rt.media.mse.ranges(source, true).first().copied() else {
            return Ok(());
        };
        bounds
    } else if e.snap.ready {
        (0, e.snap.duration.max(0))
    } else {
        (0, i64::MAX)
    };
    let to = micros(value).clamp(first_time, last_time);
    let first = e.pending_seek.is_none();
    e.snap.ended = false;
    e.pending_seek = Some(to);
    if e.attached.is_none() && (e.snap.ready || e.metadata.is_some()) {
        e.last_ready_state = e.last_ready_state.min(2);
    }
    if let Some(player) = &e.player {
        e.display_loss.discontinuity(player.frame_serial());
        player.seek(to);
    }
    if ferrum_media::trace_start().is_some() {
        ferrum_media::trace(format_args!("event=seek_call node={} from_us={} to_us={to} requested_us={}",
            id.0, e.snap.position, micros(value)));
    }
    if first && (e.snap.ready || e.metadata.is_some()) {
        rt.media.post(id, "seeking");
    }
    Ok(())
}

fn bounds(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], end: bool) -> ResultVal {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: expected TimeRanges"));
    };
    let Some(ranges) = rt.media.ranges.get(&id) else {
        return Err(rt.throw_str("TypeError: expected TimeRanges"));
    };
    let Some(index) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a range index"));
    };
    let Some(&(left, right)) = ranges.get(index.to_u32() as usize) else {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    };
    Ok(num(seconds(if end { right } else { left })))
}
fn time_ranges(rt: &mut JsRuntime, ranges: Vec<(i64, i64)>) -> JsVal {
    let o = rt.alloc_obj(Some(rt.dom_interfaces["TimeRanges"]), ObjectKind::Ordinary);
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
    rt.media.urls.insert(url.clone(), (rt.realms.current, id));
    Ok(JsVal::str(url))
}
pub(crate) fn lookup_blob(rt: &JsRuntime, url: &str) -> Option<std::rc::Rc<crate::blob::Blob>> {
    let (_, id) = *rt.media.urls.get(url.split('#').next()?)?;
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
    // Each read is a fresh static snapshot. Its methods and read-only
    // length descriptor belong to the interface, not each polling result.
    let (_, ranges) = crate::channels::interface(rt, "TimeRanges", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    }, false);
    let length = rt.alloc_native_fn("get length", |rt, this, _| {
        if let JsVal::Object(id) = this && let Some(values) = rt.media.ranges.get(&id) {
            Ok(num(values.len() as f64))
        } else {
            Err(rt.throw_str("TypeError: expected TimeRanges"))
        }
    });
    rt.heap[ranges.0].accessor("length", length, true, true);
    rt.set_native_method(ranges, "start", |rt, this, args| bounds(rt, this, args, false));
    rt.set_native_method(ranges, "end", |rt, this, args| bounds(rt, this, args, true));
    let (_, text_tracks) = crate::channels::interface(rt, "TextTrackList", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    }, true);
    let tracks_length = rt.alloc_native_fn("get length", |rt, this, _| {
        if let JsVal::Object(id) = this
            && rt.media.items.values().any(|e| e.text_tracks == Some(id))
        {
            Ok(num(0.0))
        } else {
            Err(rt.throw_str("TypeError: expected TextTrackList"))
        }
    });
    rt.heap[text_tracks.0].accessor("length", tracks_length, true, true);
    rt.set_native_method(text_tracks, "item", |rt, this, _| {
        if let JsVal::Object(id) = this
            && rt.media.items.values().any(|e| e.text_tracks == Some(id))
        {
            Ok(JsVal::Null)
        } else {
            Err(rt.throw_str("TypeError: expected TextTrackList"))
        }
    });
    rt.set_native_method(text_tracks, "getTrackById", |rt, this, _| {
        if let JsVal::Object(id) = this
            && rt.media.items.values().any(|e| e.text_tracks == Some(id))
        {
            Ok(JsVal::Null)
        } else {
            Err(rt.throw_str("TypeError: expected TextTrackList"))
        }
    });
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
        pause(rt, id, "script");
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "load", |rt, this, _| {
        let id = node(rt, this)?;
        reset(rt, id, "load");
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
            .map_or((0, 0), Element::video_quality);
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

fn resolve_for(rt: &JsRuntime, id: NodeId, src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    let base = rt.node_base_url(id);
    Url::parse_web(src, Some(&base)).map_or_else(|_| src.to_owned(), |u| u.to_string())
}

/// HTML non-negative integer parsing for reflected `width`/`height`:
/// leading whitespace, an optional `+`, digits up to the first non-digit;
/// an error (missing digits, a negative sign or a value above i32::MAX) is 0.
fn parse_reflected_dimension(raw: &str) -> u32 {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\x0C' | b'\r') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    let start = i;
    let mut value: u64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(u64::from(bytes[i] - b'0'));
        if value > i64::from(i32::MAX) as u64 {
            return 0;
        }
        i += 1;
    }
    if i == start {
        0
    } else {
        value as u32
    }
}

fn attached_realm(rt: &JsRuntime, id: NodeId) -> Option<u16> {
    if is_connected_to_main_doc(&rt.doc, id) {
        Some(0)
    } else {
        rt.realms.connected_realm_for_node(&rt.doc, id)
    }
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
    if key == "textTracks" {
        if let Some(obj) = rt.media.items.get(&id).and_then(|e| e.text_tracks) {
            return Some(JsVal::Object(obj));
        }
        let proto = rt.dom_interfaces["TextTrackList"];
        let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
        rt.media.items.entry(id).or_default().text_tracks = Some(obj);
        return Some(JsVal::Object(obj));
    }
    if let Some(attr_name) = reflected(key) {
        return Some(JsVal::Bool(attr(rt, id, attr_name)));
    }
    if matches!(key, "width" | "height")
        && rt
            .doc
            .as_element(id)
            .is_some_and(|el| el.tag_name == "video")
    {
        let value = rt
            .doc
            .get_attribute(id, key)
            .map_or(0, |raw| parse_reflected_dimension(&raw));
        return Some(num(value as f64));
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
        "volume" => num(e.map_or(1., |e| e.volume)),
        "playbackRate" => num(e.map_or(1., |e| e.rate)),
        "defaultPlaybackRate" => num(e.map_or(1., |e| e.default_rate)),
        "seeking" => JsVal::Bool((ready || metadata.is_some()) && e.is_some_and(|e| e.pending_seek.is_some())),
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
        "src" | "poster" => JsVal::str(resolve_for(
            rt,
            id,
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
        "readyState" => num(e.map_or(0, |e| e.ready_state(&rt.media.mse, &e.snap, position))),
        "networkState" => num(if e.is_some_and(|e| e.error.is_some()) {
            3
        } else if ready {
            1
        } else if e.is_some_and(|e| e.awaiting) {
            2
        } else if e.is_some_and(|e| !e.selected.is_empty()) {
            1
        } else {
            0
        }),
        "webkitDecodedFrameCount" => num(e.map_or(0, |e| e.snap.decoded) as f64),
        "webkitDroppedFrameCount" => num(e.map_or(0, |e| e.video_quality().1) as f64),
        "buffered" | "seekable" if attachment.is_some() => {
            let ranges = rt.media.mse.ranges(attachment.unwrap(), key == "seekable");
            time_ranges(rt, ranges)
        }
        "buffered" | "seekable" | "played" => {
            let ranges = if let Some(e) = e.filter(|_| ready) {
                match key {
                    "buffered" => e.snap.buffered.clone(),
                    "played" => e.played.clone(),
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
        reset(rt, id, "src_attribute");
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
                reset(rt, id, "src_property");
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
            reset(rt, id, "src_object");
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
                if e.volume == n {
                    return Ok(true);
                }
                e.volume = n;
            } else {
                let mute = value.to_bool();
                if e.muted == Some(mute) {
                    return Ok(true);
                }
                e.muted = Some(mute);
            }
            rt.media.post(id, "volumechange");
            if audible(rt, id) && !rt.media.activated {
                pause(rt, id, "audible_policy");
            }
            let is_muted = effective_muted(rt, id);
            let activated = rt.media.activated;
            if let Some(e) = rt.media.items.get(&id)
                && let Some(player) = &e.player
            {
                player.configure(if is_muted || !activated { 0. } else { e.volume as f32 }, e.rate);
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
            let is_muted = effective_muted(rt, id);
            let activated = rt.media.activated;
            let e = rt.media.items.entry(id).or_default();
            if key == "playbackRate" {
                e.rate = n;
                if let Some(player) = &e.player {
                    player.configure(if is_muted || !activated { 0. } else { e.volume as f32 }, e.rate);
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

fn reset(rt: &mut JsRuntime, id: NodeId, cause: &'static str) {
    trace_element(rt, id, "reset", cause);
    mse::detach(rt, id);
    settle(rt, id, Some("AbortError"));
    let e = rt.media.items.entry(id).or_default();
    if let Some(t) = e.net_transfer.take() {
        let start = t.started_at;
        rt.transfers.push(t.cancel(start));
        rt.media.activity_gen = rt.media.activity_gen.wrapping_add(1);
    }
    let report_emptied = if e.error.is_some() {
        true
    } else if e.snap.ready {
        true
    } else if e.awaiting {
        true
    } else if !e.selected.is_empty() {
        true
    } else if e.player.is_some() {
        true
    } else {
        false
    };
    // The load algorithm fires `abort` only from NETWORK_IDLE or NETWORK_LOADING;
    // a failed resource (NETWORK_NO_SOURCE) fires `emptied` alone.
    let report_abort = if e.error.is_some() {
        false
    } else if e.snap.ready || !e.selected.is_empty() || e.player.is_some() {
        true
    } else {
        e.awaiting
    };
    let reset_rate = e.rate != e.default_rate;
    e.paused_by_user = false;
    e.want_play = false;
    e.pending_seek = None;
    e.selected.clear();
    e.current.clear();
    e.snap = Snapshot::default();
    e.display_loss = DisplayLoss::default();
    e.metadata = None;
    e.last_ready_state = 0;
    e.error = None;
    e.player = None;
    e.awaiting = false;
    e.played.clear();
    e.playing_notified = false;
    e.waiting_notified = false;
    e.suspend_notified = false;
    e.last_audio_error = None;
    e.cached_rgba_serial = 0;
    e.cached_rgba = None;
    if reset_rate {
        e.rate = e.default_rate;
    }
    e.generation = e.generation.wrapping_add(1);
    if rt.doc.media_surfaces.remove(&id).is_some() {
        rt.doc.media_generation = rt.doc.media_generation.wrapping_add(1);
        rt.view.invalidate();
        rt.dom_mutated = true;
    }
    if report_abort {
        rt.media.post(id, "abort");
    }
    if report_emptied {
        rt.media.post(id, "emptied");
    }
    if reset_rate {
        rt.media.post(id, "ratechange");
    }
}
const MEDIA_ERROR_MAX_CHARS: usize = 256;

fn is_sensitive_token(raw: &str) -> bool {
    let token = raw.trim_matches(|c: char| {
        matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';' | '.')
    });
    if token.is_empty() {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    if lower.contains("://")
        || lower.starts_with("file:")
        || lower.starts_with("data:")
        || lower.starts_with("\\\\")
    {
        return true;
    }
    let bytes = token.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return true;
    }
    if token.starts_with('/') && token[1..].contains('/') {
        return true;
    }
    if let Some((lhs, _)) = lower.split_once('=') {
        let key = lhs.rsplit(['&', '?', ';']).next().unwrap_or(lhs);
        if matches!(
            key,
            "token"
                | "access_token"
                | "auth"
                | "authorization"
                | "key"
                | "api_key"
                | "apikey"
                | "secret"
                | "sig"
                | "signature"
                | "password"
                | "passwd"
                | "cookie"
                | "session"
        ) {
            return true;
        }
    }
    false
}

/// Keeps real `ferrum_media` / MSE diagnostic messages while preventing
/// cross-origin response leaks, control characters, local paths, URLs, or
/// credential query tokens from surfacing in `MediaError.message` or logs.
pub(super) fn sanitize_media_error(detail: &str, fallback: &str, tainted: bool) -> String {
    if tainted {
        return fallback.to_owned();
    }
    let mut out = String::new();
    let mut has_plain = false;
    for raw in detail
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|s| !s.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        if is_sensitive_token(raw) {
            out.push_str("[redacted]");
        } else {
            has_plain = true;
            out.push_str(raw);
        }
    }
    if !has_plain || out.is_empty() {
        return fallback.to_owned();
    }
    if out.chars().count() > MEDIA_ERROR_MAX_CHARS {
        let keep = MEDIA_ERROR_MAX_CHARS.saturating_sub(3);
        let cut = out
            .char_indices()
            .nth(keep)
            .map_or(out.len(), |(idx, _)| idx);
        out.truncate(cut);
        out.push_str("...");
    }
    out
}

fn fail(rt: &mut JsRuntime, id: NodeId, code: u32, message: &str) {
    trace_element(rt, id, "element_error", match code {
        1 => "aborted", 2 => "network", 3 => "decode", _ => "unsupported",
    });
    if code != 1 {
        rt.push_console_entry(ConsoleEntry {
            level: LogLevel::Warn,
            text: format!("Media error (code {code}): {message}"),
        });
    }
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
    if let Some(t) = e.net_transfer.take() {
        let start = t.started_at;
        let finished = if code == 1 {
            t.cancel(start)
        } else {
            t.finish(&Err(message.to_owned()), start)
        };
        rt.transfers.push(finished);
        rt.media.activity_gen = rt.media.activity_gen.wrapping_add(1);
    }
    e.error = Some(error);
    e.awaiting = false;
    e.want_play = false;
    e.player = None;
    e.request = false;
    e.pending_seek = None;
    if code == 1 {
        post_play_result(rt, id, Some("abort"), Some("AbortError"));
    } else {
        post_play_result(rt, id, Some("error"), Some("NotSupportedError"));
    }
}
fn candidate(rt: &JsRuntime, id: NodeId) -> Option<String> {
    if let Some(src) = rt.doc.get_attribute(id, "src") {
        return Some(resolve_for(rt, id, &src));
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
            return Some(resolve_for(rt, id, src));
        }
    }
    None
}
fn open(
    rt: &mut JsRuntime,
    id: NodeId,
    src: &str,
    object: Option<ObjId>,
) -> Result<(Player, Option<Transfer>), String> {
    let url = Url::parse_web(src, Some(rt.node_base_url(id)))?;
    if let Some(object) = object.or_else(|| rt.media.urls.get(src).map(|&(_, id)| id)) {
        if rt
            .csp
            .as_ref()
            .is_some_and(|c| !c.allows_url("media-src", &rt.base_url, &url))
        {
            return Err("Blocked media URL".into());
        }
        if rt.media.mse.owns(object) {
            return mse::attach(rt, object, id).map(|p| (p, None));
        }
        let blob = crate::blob::read(rt, &JsVal::Object(object)).ok_or("Invalid media source")?;
        return Player::open(Source::Memory(Arc::from(blob.bytes()))).map(|p| (p, None));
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
    let net_transfer = matches!(request.url.scheme.as_str(), "http" | "https" | "file").then(|| {
        Transfer::with_id_and_kind(
            next_net_request_id(),
            &request,
            TransferKind::Media,
            TransferState::Pending,
            Instant::now(),
        )
    });
    match Player::open(Source::network(rt.http_client.clone(), request)) {
        Ok(player) => Ok((player, net_transfer)),
        Err(err) => {
            if let Some(t) = net_transfer {
                let start = t.started_at;
                rt.transfers.push(t.finish(&Err(err.clone()), start));
                rt.media.activity_gen = rt.media.activity_gen.wrapping_add(1);
            }
            Err(err)
        }
    }
}
fn select(rt: &mut JsRuntime, id: NodeId, attached: bool) {
    let object = rt.media.items.get(&id).and_then(|e| e.object);
    let src = if let Some(o) = object {
        Some(format!("blob:null/element-{}", o.0))
    } else {
        candidate(rt, id)
    };
    let chosen = src.as_deref().unwrap_or_default();
    let explicit = rt.media.items.get(&id).is_some_and(|e| e.request);
    let changed = rt.media.items.get(&id).is_some_and(|e| {
        (e.selected != chosen && (!e.selected.is_empty() || e.error.is_some()))
            || (src.is_none() && (!e.selected.is_empty() || e.error.is_some() || e.player.is_some()))
    });
    // Replacing a deferred selection is not an abort: nothing was opened and
    // a pending play() request must carry over to the new source.
    let deferred_only = rt.media.items.get(&id).is_some_and(|e| {
        !e.selected.is_empty()
            && e.player.is_none()
            && !e.awaiting
            && !e.snap.ready
            && e.error.is_none()
    });
    let has_source = src.as_deref().is_some_and(|s| !s.is_empty());
    if changed && !(deferred_only && has_source) {
        reset(rt, id, "source_changed");
    }
    let autoplay = attached && attr(rt, id, "autoplay") && (!audible(rt, id) || rt.media.activated);
    let defer = rt
        .doc
        .get_attribute(id, "preload")
        .is_some_and(|v| v == "none");
    if let Some(e) = rt.media.items.get_mut(&id)
        && !attached
        && e.was_attached
        && e.want_play
    {
        e.was_attached = false;
        pause(rt, id, "detached");
        return;
    }
    let Some(src) = src else {
        if let Some(e) = rt.media.items.get_mut(&id) {
            e.was_attached = attached;
            e.request = false;
        }
        return;
    };
    let e = rt.media.items.entry(id).or_default();
    e.was_attached = attached;
    e.request = false;
    if e.error.is_some() || e.player.is_some() {
        return;
    }
    let selected_url = if object.is_some() {
        String::new()
    } else {
        src.clone()
    };
    if defer && !explicit && !autoplay && !e.want_play && e.pending_seek.is_none() && !src.starts_with("blob:") {
        e.selected = src.clone();
        e.current = selected_url;
        return;
    }
    if src.is_empty() {
        fail(rt, id, 4, "Empty media URL");
        return;
    }
    e.selected = src.clone();
    e.current = selected_url;
    e.awaiting = true;
    let automatic = autoplay && !e.paused_by_user;
    rt.media.post(id, "loadstart");
    let (player, net_transfer) = match open(rt, id, &src, object) {
        Ok(pair) => pair,
        Err(detail) => {
            let msg = sanitize_media_error(&detail, "Unsupported media source", false);
            fail(rt, id, 4, &msg);
            return;
        }
    };
    if let Some(waker) = &rt.media.frame_waker {
        player.set_frame_waker(Arc::clone(waker));
    }
    let has_controls = attr(rt, id, "controls");
    let main_doc_node = rt.doc.nodes[id.0].owner_doc == rt.doc.root();
    player.set_gpu_nv12_mode(rt.media.gpu_video_overlay && !has_controls && main_doc_node);
    let is_muted = effective_muted(rt, id);
    let activated = rt.media.activated;
    let e = rt.media.items.get_mut(&id).unwrap();
    player.configure(if is_muted || !activated { 0. } else { e.volume as f32 }, e.rate);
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
    let item = rt.media.items.get_mut(&id).unwrap();
    item.player = Some(player);
    if net_transfer.is_some() {
        item.net_transfer = net_transfer;
        rt.media.activity_gen = rt.media.activity_gen.wrapping_add(1);
    }
    trace_element(rt, id, "player_open", "select");
}

fn present(rt: &mut JsRuntime, id: NodeId, now: f64) -> bool {
    let is_muted = muted(rt, id);
    let out_muted = effective_muted(rt, id);
    let looping = attr(rt, id, "loop");
    let has_controls = attr(rt, id, "controls");
    let mut events = Vec::new();
    let mut repaint = false;
    let mut success = false;
    let mut callbacks = BTreeMap::new();
    let Some(e) = rt.media.items.get_mut(&id) else {
        return false;
    };
    let main_doc_node = rt.doc.nodes[id.0].owner_doc == rt.doc.root();
    let want_gpu_nv12 = rt.media.gpu_video_overlay && !has_controls && main_doc_node;
    if let Some(player) = &e.player {
        player.set_gpu_nv12_mode(want_gpu_nv12);
        player.configure(
            if out_muted || !rt.media.activated {
                0.
            } else {
                e.volume as f32
            },
            e.rate,
        );
        let next = player.snapshot();
        if let Some(detail) = next.failed.as_deref() {
            let ready = e.snap.ready;
            let tainted = next.origin_tainted || e.snap.origin_tainted;
            let msg = sanitize_media_error(detail, "Could not load or decode media", tainted);
            fail(rt, id, if ready { 3 } else { 4 }, &msg);
            return true;
        }
        if let Some(t) = e.net_transfer.as_mut() {
            let prev_bytes = t.size_bytes;
            let prev_state = t.state;
            t.duration_ms = t.started_at.elapsed().as_millis() as u64;
            t.status = next.net_status;
            t.from_cache = next.net_from_cache;
            if next.net_bytes > 0 {
                t.size_bytes = next.net_bytes as usize;
                t.encoded_body_size = next.net_bytes as usize;
                t.transfer_size = if next.net_from_cache {
                    0
                } else {
                    next.net_bytes as usize
                };
            }
            if !next.net_content_type.is_empty() {
                t.content_type.clone_from(&next.net_content_type);
            }
            if !next.net_final_url.is_empty() {
                t.url.clone_from(&next.net_final_url);
            }
            if next.ready {
                if next.net_complete {
                    let mut done = e.net_transfer.take().unwrap();
                    done.state = if next.origin_tainted && next.net_status == 0 {
                        TransferState::Opaque
                    } else {
                        TransferState::Done
                    };
                    rt.transfers.push(done);
                    rt.media.activity_gen = rt.media.activity_gen.wrapping_add(1);
                } else {
                    t.state = TransferState::Streaming;
                    if prev_state != TransferState::Streaming || prev_bytes != t.size_bytes {
                        rt.media.activity_gen = rt.media.activity_gen.wrapping_add(1);
                    }
                }
            }
        }
        if next.audio_error != e.last_audio_error {
            e.last_audio_error = next.audio_error.clone();
            if let Some(msg) = &e.last_audio_error {
                crate::vm::push_console_vec(
                    &mut rt.console,
                    ConsoleEntry {
                        level: LogLevel::Warn,
                        text: format!("Media audio warning: {msg}"),
                    },
                );
            }
        }
        e.record_playback(&next);
        if next.waiting {
            if e.want_play && !e.waiting_notified {
                if e.snap.running {
                    events.push("timeupdate");
                }
                events.push("waiting");
                e.waiting_notified = true;
            }
            e.playing_notified = false;
            e.last_ready_state = e.ready_state(&rt.media.mse, &next, next.position);
            e.snap = next;
        } else if next.ready && !next.seeking {
            let ready_state = e.ready_state(&rt.media.mse, &next, next.position);
            if !e.snap.ready {
                e.awaiting = false;
                if e.metadata.is_none() {
                    events.extend(["durationchange", "loadedmetadata"]);
                }
                events.extend(["loadeddata", "progress"]);
                rt.dom_mutated = true;
            }
            if e.pending_seek.take().is_some() {
                events.extend(["timeupdate", "seeked"]);
                e.last_time = now;
            }
            if ready_state >= 3 && e.last_ready_state < 3 {
                events.push("canplay");
            }
            if next.running && e.want_play && ready_state >= 3 {
                if !e.playing_notified {
                    events.push("playing");
                    e.playing_notified = true;
                }
                e.waiting_notified = false;
                success = !e.promises.is_empty();
            }
            if ready_state == 4 && e.last_ready_state < 4 {
                events.push("canplaythrough");
            }
            if next.net_complete && !e.suspend_notified && e.snap.ready {
                e.suspend_notified = true;
                events.push("suspend");
            }
            if ready_state == 4 && !e.suspend_notified {
                e.suspend_notified = true;
                events.push("suspend");
            }
            e.last_ready_state = ready_state;
            if next.ended && !e.snap.ended && e.want_play {
                if looping {
                    let player = e.player.as_ref().unwrap();
                    e.display_loss.discontinuity(player.frame_serial());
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
    let existed = rt.doc.media_surfaces.contains_key(&id);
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
        let dims_changed = existed
            && (surface.width != pic.map_or(0, |p| p.width)
                || surface.height != pic.map_or(0, |p| p.height));
        // Any first frame or resolution change advances the generation —
        // including the GPU-overlay branch, which skips the RGBA paths.
        if !existed || dims_changed {
            rt.doc.media_generation = rt.doc.media_generation.wrapping_add(1);
        }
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
    // While paused there may be no new picture for minutes. MSE's published
    // ranges can still grow or shrink before the decode worker wakes. Keep
    // the metadata in sync with video.buffered without dirtying the video.
    if !e.want_play && !has_controls {
        let position = e.position();
        surface.buffered = seconds(if let Some(source) = e.attached {
            rt.media.mse.buffered_end(source, position)
        } else {
            e.snap.buffered.iter()
                .find(|&&(start, end)| start <= position && position <= end)
                .map_or(0, |&(_, end)| end)
        });
    }
    let (width, height, media_time, total) = (
        surface.width,
        surface.height,
        pic.map_or(time, |p| seconds(p.pts)),
        e.snap.presented,
    );
    if surface_updated && !rt.media.dirty_nodes.contains(&id) {
        rt.media.dirty_nodes.push(id);
    }
    for event in events {
        if event == "playing" {
            post_play_result(rt, id, Some(event), None);
            success = false;
        } else {
            rt.media.post(id, event);
        }
    }
    if success {
        post_play_result(rt, id, None, None);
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
    if rt.doc.media_elements.is_empty() && rt.media.queue.is_empty() {
        return repaint;
    }
    let changed = rt.media.generation != rt.doc.dirty_generation;
    if !rt.media.defer_start {
        rt.media.generation = rt.doc.dirty_generation;
    }
    let now = rt.now_ms();
    let ids = rt.doc.media_elements.clone();
    for id in ids {
        let requested = rt.media.items.get(&id).is_some_and(|e| e.request);
        let realm_opt = attached_realm(rt, id);
        let attached = realm_opt.is_some();
        let run_realm = realm_opt
            .or_else(|| crate::realms::active_realm_for_node(rt, id))
            .unwrap_or(0);
        if !rt.media.defer_start && (changed || requested) {
            if attached || requested || rt.media.items.contains_key(&id) {
                rt.with_realm(run_realm, |rt| select(rt, id, attached));
            }
        }
        repaint |= rt.with_realm(run_realm, |rt| present(rt, id, now));
    }
    for _ in 0..rt.media.queue.len().min(256) {
        let Some(MediaTask { id, generation, event, promises, rejection }) = rt.media.queue.pop_front() else {
            break;
        };
        let base = rt.media.dispatching.len();
        rt.media.dispatching.extend_from_slice(&promises);
        let target_realm = crate::realms::active_realm_for_node(rt, id).unwrap_or(0);
        rt.with_realm(target_realm, |rt| {
            if let Some(event) = event && rt
                .media
                .items
                .get(&id)
                .is_some_and(|item| item.generation == generation)
            {
                if event != "timeupdate" {
                    trace_element(rt, id, "element_dispatch", event);
                }
                dispatch_dom_event(
                    rt,
                    Some(id),
                    DomEventInit {
                        event_type: event.into(),
                        ..Default::default()
                    },
                );
                if attr(rt, id, "controls") || rt.dom_mutated {
                    repaint = true;
                }
            }
            settle_list(rt, promises, rejection);
        });
        rt.media.dispatching.truncate(base);
        rt.drain_microtasks();
    }
    repaint
}
impl JsRuntime {
    /// Feedback from two successful submissions of the same visible video
    /// in one document. Serial numbers are renderer-local, not GPU cache IDs.
    pub fn note_video_submission_gap(&mut self, previous: u64, current: u64) {
        for e in self.media.items.values_mut() {
            if let Some(player) = &e.player {
                let latest = player.frame_serial();
                if latest >> 40 == current >> 40 && latest != 0 {
                    if e.pending_seek.is_none() {
                        e.display_loss.record(latest, previous, current);
                    }
                    break;
                }
            }
        }
    }

    fn activate_media(&mut self) {
        let newly_activated = !self.media.activated;
        self.media.activated = true;
        if newly_activated {
            let ids: Vec<NodeId> = self.media.items.keys().copied().collect();
            for id in ids {
                let is_muted = effective_muted(self, id);
                if let Some(e) = self.media.items.get(&id)
                    && let Some(player) = &e.player
                {
                    player.configure(if is_muted { 0. } else { e.volume as f32 }, e.rate);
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
    /// Browser-level tab audio mute gate. Silences OS audio output without
    /// altering page-observable `HTMLMediaElement.muted` state.
    pub fn set_tab_muted(&mut self, tab_muted: bool) {
        if self.media.tab_muted == tab_muted {
            return;
        }
        self.media.tab_muted = tab_muted;
        let activated = self.media.activated;
        let ids: Vec<NodeId> = self.media.items.keys().copied().collect();
        for id in ids {
            let is_muted = effective_muted(self, id);
            if let Some(e) = self.media.items.get(&id)
                && let Some(player) = &e.player
            {
                player.configure(
                    if is_muted || !activated {
                        0.
                    } else {
                        e.volume as f32
                    },
                    e.rate,
                );
            }
        }
    }
    /// Returns and clears the DOM `NodeId`s whose `MediaSurface` updated since
    /// the last call so `Tab` can clip partial repaints to the dirty `<video>`
    /// rect(s) when nothing else in the document mutated.
    pub fn take_dirty_media_nodes(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.media.dirty_nodes)
    }
    /// The visible renderer can hold source selection until it has drawn
    /// the document. Retain pending play requests and media events in order.
    pub fn defer_media_start(&mut self, defer: bool) {
        self.media.defer_start = defer;
    }

    /// A stop before first paint must not start the pending players later.
    pub fn cancel_deferred_media(&mut self) {
        if std::mem::take(&mut self.media.defer_start) {
            for id in self.doc.media_elements.clone() {
                if self.media.items.get(&id).is_some_and(|e| e.request || e.want_play) {
                    reset(self, id, "stop_before_paint");
                    if let Some(item) = self.media.items.get_mut(&id) {
                        item.request = false;
                    }
                }
            }
            self.media.generation = self.doc.dirty_generation;
        }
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
            let main_doc_node = self.doc.nodes[id.0].owner_doc == self.doc.root();
            if let Some(e) = self.media.items.get(&id)
                && let Some(player) = &e.player
            {
                player.set_gpu_nv12_mode(enabled && !has_controls && main_doc_node);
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
        let root = self.doc.root();
        self.media.items.iter().any(|(&id, e)| {
            if self.doc.nodes.get(id.0).is_none_or(|n| n.owner_doc != root) {
                return false;
            }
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
        self.with_canvas_batch(tick)
    }

    pub(crate) fn collect_active_media_transfers(&self, out: &mut Vec<Transfer>) {
        for e in self.media.items.values() {
            if let Some(t) = &e.net_transfer {
                out.push(t.clone());
            }
        }
    }

    pub(crate) fn active_media_transfer_count(&self) -> usize {
        self.media
            .items
            .values()
            .filter(|e| e.net_transfer.is_some())
            .count()
    }

    pub(crate) fn media_activity_gen(&self) -> u64 {
        self.media.activity_gen
    }

    pub(crate) fn cancel_pending_media_transfers(&mut self) {
        let mut ids: Vec<NodeId> = self
            .media
            .items
            .iter()
            .filter_map(|(&id, e)| e.net_transfer.is_some().then_some(id))
            .collect();
        ids.sort_unstable_by_key(|n| n.0);
        for id in ids {
            fail(self, id, 1, "Media fetching aborted by user");
        }
    }

    /// Total MSE SourceBuffer + decoded fallback RGBA bytes retained by media elements.
    pub fn retained_media_bytes(&self) -> u64 {
        let mut total = self.media.mse.retained_bytes() as u64;
        for e in self.media.items.values() {
            if let Some(rgba) = &e.cached_rgba {
                total = total.saturating_add(rgba.len() as u64);
            }
        }
        for s in self.doc.media_surfaces.values() {
            if let Some(rgba) = &s.rgba {
                total = total.saturating_add(rgba.len() as u64);
            }
        }
        total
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
                    pause(self, id, "controls");
                } else {
                    if self.media.items.get(&id).is_some_and(|e| e.error.is_some()) {
                        reset(self, id, "controls_retry");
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
                let level = self.media.items.get(&id).map_or(1., |e| e.volume);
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

#[cfg(test)]
mod error_message_tests {
    use super::sanitize_media_error;

    #[test]
    fn sanitize_preserves_media_diagnostics_and_redacts_sensitive_data() {
        assert_eq!(
            sanitize_media_error("Invalid MP4 box size", "fallback", false),
            "Invalid MP4 box size"
        );
        assert_eq!(
            sanitize_media_error("IMFTransform::ProcessInput: HRESULT 0xc00d36b4", "fallback", false),
            "IMFTransform::ProcessInput: HRESULT 0xc00d36b4"
        );
        assert_eq!(
            sanitize_media_error("Failed loading https://user:pass@cdn.example/v.mp4?token=abc", "fallback", false),
            "Failed loading [redacted]"
        );
        assert_eq!(
            sanitize_media_error("Cannot open C:\\Users\\Alice\\secret.mp4", "fallback", false),
            "Cannot open [redacted]"
        );
        assert_eq!(
            sanitize_media_error("Query failed token=supersecret123", "fallback", false),
            "Query failed [redacted]"
        );
        assert_eq!(
            sanitize_media_error("Encrypted media\n\tis unsupported", "fallback", false),
            "Encrypted media is unsupported"
        );
        assert_eq!(
            sanitize_media_error("   ", "fallback", false),
            "fallback"
        );
        assert_eq!(
            sanitize_media_error("Invalid MP4 box size", "Could not load or decode media", true),
            "Could not load or decode media"
        );
        let long = "A".repeat(400);
        let truncated = sanitize_media_error(&long, "fallback", false);
        assert_eq!(truncated.chars().count(), 256);
        assert!(truncated.ends_with("..."));
    }
}
