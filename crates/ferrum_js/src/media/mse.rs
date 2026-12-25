//! Window-side Media Source Extensions. A SourceBuffer owns its parser,
//! pending operation and encoded bytes. Only an immutable index and shared
//! byte slices cross the boundary into the playback worker.
use super::*;
use crate::{channels, events, value::PropSlot};
use ferrum_media::{
    MediaType,
    segments::{Buffer, Feed, MAX_APPEND, MAX_BUFFER_BYTES, Ranges},
};

const MAX_DOCUMENT: usize = 192 * 1024 * 1024;
const MAX_TASKS: usize = 4096;

#[derive(Default)]
pub(super) struct Registry {
    sources: HashMap<ObjId, Media>,
    buffers: HashMap<ObjId, Slot>,
    tasks: VecDeque<(ObjId, Action)>,
    serial: u64,
}
impl Registry {
    pub(super) fn pinned_nodes(&self, out: &mut std::collections::HashSet<NodeId>) {
        out.extend(self.sources.values().filter_map(|media| media.node));
    }
    pub(super) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.sources
            .retain(|_, media| media.node.is_none_or(|node| !freed.contains(&node)));
    }
    pub(super) fn retained_bytes(&self) -> usize {
        self.buffers
            .values()
            .map(|slot| {
                slot.buffer.bytes()
                    + match &slot.operation {
                        Some((_, Operation::Append(data))) => data.len(),
                        _ => 0,
                    }
            })
            .sum()
    }
}
struct Media {
    node: Option<NodeId>,
    feed: Feed,
    ended: bool,
    duration: Option<i64>,
    live: Option<(i64, i64)>,
    list: ObjId,
    active_list: ObjId,
    ids: Vec<ObjId>,
}
impl Media {
    fn state(&self) -> &'static str {
        if self.node.is_none() {
            "closed"
        } else if self.ended {
            "ended"
        } else {
            "open"
        }
    }
}
struct Slot {
    counter: ferrum_net::cache::SegmentCounter,
    owner: ObjId,
    buffer: Buffer,
    // Preserve the Web IDL double values across reads. The coded frame
    // index uses microseconds, which cannot round-trip arbitrary setters.
    timestamp_offset: f64,
    append_window: (f64, f64),
    active: bool,
    operation: Option<(u64, Operation)>,
}
enum Operation {
    Append(Vec<u8>),
    Remove(i64, i64),
}
enum Action {
    Event(&'static str),
    Complete(u64),
}

fn trace_buffer(rt: &JsRuntime, sb: ObjId, event: &'static str, cause: &'static str,
                completed: Option<(u64, usize)>) {
    if ferrum_media::trace_start().is_none() { return; }
    let reg = &rt.media.mse;
    let Some(slot) = reg.buffers.get(&sb) else { return };
    let m = &reg.sources[&slot.owner];
    let e = m.node.and_then(|node| rt.media.items.get(&node));
    let pos = e.map_or(0, Element::position);
    let (op, size, lo, hi) = match &slot.operation {
        Some((serial, Operation::Append(data))) => (*serial, data.len(), -1, -1),
        Some((serial, Operation::Remove(lo, hi))) => (*serial, 0, *lo, *hi),
        None => {
            let (serial, bytes) = completed.unwrap_or_default();
            (serial, bytes, -1, -1)
        }
    };
    let b = &slot.buffer;
    let total = reg.buffers.values().map(|slot| slot.buffer.bytes() + match &slot.operation {
        Some((_, Operation::Append(data))) => data.len(),
        _ => 0,
    }).sum::<usize>();
    let ranges = m.feed.buffered();
    ferrum_media::trace(format_args!(
        "event={event} cause={cause} js_ms={:.3} node={} source={} sb={} player={} op={op} bytes={size} from_us={lo} to_us={hi} pos_us={pos} pending_bytes={} retained_bytes={} document_bytes={total} append_limit={MAX_APPEND} buffer_limit={MAX_BUFFER_BYTES} document_limit={MAX_DOCUMENT} tasks={} task_limit={MAX_TASKS} offset_us={} window_us={}:{} active={} updating={} ranges={} gap_us={}",
        rt.now_ms(), m.node.map_or(0, |n| n.0), slot.owner.0, sb.0,
        e.and_then(|e| e.player.as_ref()).map_or(0, Player::trace_id),
        b.pending(), b.bytes(), reg.tasks.len(), b.timestamp_offset, b.window.0, b.window.1,
        slot.active, b.updating, ferrum_media::segments::TraceRanges(&ranges),
        ferrum_media::segments::gap_at(&ranges, pos),
    ));
    if completed.is_some() {
        b.trace_tracks(format_args!("source={} sb={} op={op} pos_us={pos}", slot.owner.0, sb.0), pos);
    }
}

impl Registry {
    pub fn owns(&self, id: ObjId) -> bool {
        self.sources.contains_key(&id)
    }
    fn updating(&self, id: ObjId) -> bool {
        self.sources[&id]
            .ids
            .iter()
            .any(|x| self.buffers[x].buffer.updating)
    }
    fn post(&mut self, id: ObjId, ty: &'static str) {
        if self.tasks.len() < MAX_TASKS {
            self.tasks.push_back((id, Action::Event(ty)));
        }
    }
    fn publish(&self, id: ObjId) -> Result<(), String> {
        let m = &self.sources[&id];
        let refs = m
            .ids
            .iter()
            .map(|x| &self.buffers[x].buffer)
            .collect::<Vec<_>>();
        m.feed.publish(&refs, m.duration, m.ended)
    }
    fn reopen(&mut self, id: ObjId) {
        if let Some(m) = self.sources.get_mut(&id)
            && m.ended
        {
            m.ended = false;
            self.post(id, "sourceopen");
            let _ = self.publish(id);
        }
    }
    fn start(&mut self, id: ObjId, op: Operation) {
        self.serial = self.serial.wrapping_add(1);
        let slot = self.buffers.get_mut(&id).unwrap();
        slot.buffer.updating = true;
        slot.operation = Some((self.serial, op));
        self.post(id, "updatestart");
        self.tasks.push_back((id, Action::Complete(self.serial)));
    }
    fn stop(&mut self, id: ObjId) {
        if let Some(slot) = self.buffers.get_mut(&id) {
            slot.buffer.abort();
            slot.append_window = (0., f64::INFINITY);
            slot.counter.update(slot.buffer.bytes(), 0);
            if slot.operation.take().is_some() {
                self.post(id, "abort");
                self.post(id, "updateend");
            }
        }
    }
    pub fn busy(&self) -> bool {
        !self.tasks.is_empty()
    }
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.tasks.iter().map(|&(id, _)| id)
    }
    pub fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.sources.keys().chain(self.buffers.keys()).copied()
    }
    pub fn edges(&self, id: ObjId) -> impl Iterator<Item = ObjId> + '_ {
        self.sources
            .get(&id)
            .into_iter()
            .flat_map(|m| {
                [m.list, m.active_list]
                    .into_iter()
                    .chain(m.ids.iter().copied())
            })
            .chain(self.buffers.get(&id).map(|s| s.owner))
    }
    pub fn sweep(&mut self, marked: &[bool]) {
        self.sources.retain(|id, _| marked.get(id.0) == Some(&true));
        self.buffers.retain(|id, _| marked.get(id.0) == Some(&true));
    }
    pub fn duration(&self, id: ObjId) -> f64 {
        self.sources
            .get(&id)
            .and_then(|m| m.duration)
            .map_or(f64::NAN, as_time)
    }
    pub fn ranges(&self, id: ObjId, seek: bool) -> Ranges {
        let Some(m) = self.sources.get(&id) else {
            return Vec::new();
        };
        if !seek {
            return m.feed.buffered();
        }
        if let Some(d) = m.duration
            && d != i64::MAX
        {
            return if d > 0 { vec![(0, d)] } else { vec![] };
        }
        let buffered = m.feed.buffered();
        match (m.live, buffered.first(), buffered.last()) {
            (Some((a, b)), Some(&(start, _)), Some(&(_, end))) => vec![(a.min(start), b.max(end))],
            (Some(range), _, _) => vec![range],
            (_, _, Some(&(_, end))) => vec![(0, end)],
            _ => vec![],
        }
    }
    pub fn buffered_end(&self, id: ObjId, position: i64) -> i64 {
        self.sources
            .get(&id)
            .and_then(|m| m.feed.buffered_end(position))
            .unwrap_or(0)
    }
    /// MSE SourceBuffer monitoring. Allow at least half a second of wall
    /// time for the app to refill an open range before running out of data.
    pub fn data_state(&self, id: ObjId, position: i64, rate: f64, waiting: bool) -> u8 {
        let Some(m) = self.sources.get(&id) else { return 0 };
        let Some(end) = m.feed.buffered_end(position) else { return 1 };
        if waiting {
            return 2;
        }
        if m.ended && m.duration == Some(end) {
            return 4;
        }
        if end == position {
            2
        } else if end - position < micros(0.5 * rate) {
            3
        } else {
            4
        }
    }
    pub fn metadata(&self, id: ObjId) -> Option<(u32, u32)> {
        let m = self.sources.get(&id)?;
        if m.ids.is_empty() || m.ids.iter().any(|key| !self.buffers[key].active) {
            return None;
        }
        Some(
            m.ids
                .iter()
                .filter_map(|key| self.buffers[key].buffer.initialization())
                .flat_map(|init| &init.tracks)
                .find_map(|t| t.dimensions())
                .unwrap_or_default(),
        )
    }
}
fn as_time(n: i64) -> f64 {
    if n == i64::MAX {
        f64::INFINITY
    } else {
        seconds(n)
    }
}
fn invalid(rt: &mut JsRuntime) -> JsVal {
    throw_dom_exception(rt, 11, "InvalidStateError")
}
fn limit(rt: &mut JsRuntime) -> JsVal {
    throw_dom_exception(rt, 22, "QuotaExceededError")
}
fn source(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.media.mse.owns(id)
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: expected a MediaSource"))
}
fn slot(rt: &mut JsRuntime, this: JsVal) -> Result<(ObjId, ObjId), JsVal> {
    if let JsVal::Object(id) = this
        && let Some(sb) = rt.media.mse.buffers.get(&id)
    {
        return Ok((id, sb.owner));
    }
    Err(invalid(rt))
}
fn fixed(rt: &mut JsRuntime, id: ObjId, key: &str, value: JsVal) {
    let mut slot = PropSlot::data(value);
    slot.writable = false;
    slot.configurable = false;
    rt.heap[id.0].put(key, slot);
}
fn list(rt: &mut JsRuntime) -> ObjId {
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces["SourceBufferList"]),
        ObjectKind::Ordinary,
    );
    fixed(rt, id, "length", num(0));
    id
}
fn refresh_lists(rt: &mut JsRuntime, id: ObjId) {
    let m = &rt.media.mse.sources[&id];
    let ids = m.ids.clone();
    let active = ids
        .iter()
        .copied()
        .filter(|x| rt.media.mse.buffers[x].active)
        .collect::<Vec<_>>();
    for (list, values) in [(m.list, ids), (m.active_list, active)] {
        for i in values.len()..16 {
            rt.heap[list.0].props.remove(&i.to_string());
        }
        fixed(rt, list, "length", num(values.len() as f64));
        for (i, &key) in values.iter().enumerate() {
            fixed(rt, list, &i.to_string(), JsVal::Object(key));
        }
    }
}
fn construct(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultVal {
    if rt.media.mse.sources.len() >= 256 {
        return Err(limit(rt));
    }
    let id = rt.alloc_obj(Some(rt.dom_interfaces["MediaSource"]), ObjectKind::Ordinary);
    let m = Media {
        node: None,
        feed: Feed::default(),
        ended: false,
        duration: None,
        live: None,
        list: list(rt),
        active_list: list(rt),
        ids: vec![],
    };
    rt.media.mse.sources.insert(id, m);
    Ok(JsVal::Object(id))
}

pub(super) fn attach(rt: &mut JsRuntime, id: ObjId, node: NodeId) -> Result<Player, String> {
    let m = rt
        .media
        .mse
        .sources
        .get_mut(&id)
        .ok_or("Unknown media source")?;
    if m.node.is_some() {
        return Err("Source already attached".into());
    }
    m.feed = Feed::default();
    let player = Player::open(Source::Segmented(m.feed.clone()))?;
    m.node = Some(node);
    m.ended = false;
    rt.media.items.entry(node).or_default().attached = Some(id);
    rt.media.mse.post(id, "sourceopen");
    Ok(player)
}
pub(super) fn detach(rt: &mut JsRuntime, node: NodeId) {
    let Some(id) = rt
        .media
        .items
        .get_mut(&node)
        .and_then(|e| e.attached.take())
    else {
        return;
    };
    let Some(m) = rt.media.mse.sources.get_mut(&id) else {
        return;
    };
    m.node = None;
    m.ended = false;
    m.duration = None;
    m.live = None;
    m.feed = Feed::default();
    for sb in m.ids.clone() {
        unlink(rt, id, sb);
    }
    rt.media.mse.post(id, "sourceclose");
}
fn unlink(rt: &mut JsRuntime, id: ObjId, sb: ObjId) {
    trace_buffer(rt, sb, "buffer_unlink", "detach_or_remove", None);
    let reg = &mut rt.media.mse;
    reg.stop(sb);
    let Some(slot) = reg.buffers.remove(&sb) else {
        return;
    };
    let m = reg.sources.get_mut(&id).unwrap();
    m.ids.retain(|&key| key != sb);
    let (list, active) = (m.list, m.active_list);
    if slot.active {
        reg.post(active, "removesourcebuffer");
    }
    reg.post(list, "removesourcebuffer");
    refresh_lists(rt, id);
}

fn parse(rt: &mut JsRuntime, args: &[JsVal]) -> Result<MediaType, JsVal> {
    let mime = args
        .first()
        .map(|val| rt.val_to_string(val))
        .unwrap_or_default();
    if mime.is_empty() {
        return Err(rt.throw_str("TypeError: missing MIME type"));
    }
    MediaType::parse(&mime)
        .filter(MediaType::mse_enabled)
        .ok_or_else(|| throw_dom_exception(rt, 9, "NotSupportedError"))
}
fn add(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = source(rt, this)?;
    let kind = parse(rt, args)?;
    let m = &rt.media.mse.sources[&id];
    if m.state() != "open" {
        return Err(invalid(rt));
    }
    if m.ids.len() >= 16 || rt.media.mse.buffers.len() >= 64 {
        return Err(limit(rt));
    }
    let list = m.list;
    let buffer = Buffer::new(&kind).map_err(|_| throw_dom_exception(rt, 9, "NotSupportedError"))?;
    let sb = rt.alloc_obj(
        Some(rt.dom_interfaces["SourceBuffer"]),
        ObjectKind::Ordinary,
    );
    rt.media.mse.buffers.insert(
        sb,
        Slot {
            counter: rt.http_client.cache.track_segments(),
            owner: id,
            buffer,
            timestamp_offset: 0.,
            append_window: (0., f64::INFINITY),
            active: false,
            operation: None,
        },
    );
    rt.media.mse.sources.get_mut(&id).unwrap().ids.push(sb);
    refresh_lists(rt, id);
    rt.media.mse.post(list, "addsourcebuffer");
    trace_buffer(rt, sb, "buffer_add", "script", None);
    Ok(JsVal::Object(sb))
}
fn drop_buffer(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = source(rt, this)?;
    let Some(&JsVal::Object(sb)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a source buffer"));
    };
    if !rt.media.mse.sources[&id].ids.contains(&sb) {
        return Err(throw_dom_exception(rt, 8, "NotFoundError"));
    }
    unlink(rt, id, sb);
    let _ = rt.media.mse.publish(id);
    Ok(JsVal::Undefined)
}

fn duration(rt: &mut JsRuntime, id: ObjId, new: i64) {
    let m = rt.media.mse.sources.get_mut(&id).unwrap();
    if m.duration != Some(new) {
        m.duration = Some(new);
        if let Some(node) = m.node {
            rt.media.post(node, "durationchange");
        }
    }
}
fn set_duration(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = source(rt, this)?;
    let d = args.first().map_or(f64::NAN, JsVal::to_number);
    if d.is_nan() || d < 0. {
        return Err(rt.throw_str("TypeError: invalid duration"));
    }
    let m = &rt.media.mse.sources[&id];
    if m.state() != "open" || rt.media.mse.updating(id) {
        return Err(invalid(rt));
    }
    let mut value = micros(d);
    for sb in &m.ids {
        let b = &rt.media.mse.buffers[sb].buffer;
        if micros(d) < b.highest_pts() {
            return Err(invalid(rt));
        }
        value = value.max(b.duration());
    }
    duration(rt, id, value);
    rt.media.mse.publish(id).map_err(|_| invalid(rt))?;
    Ok(JsVal::Undefined)
}
fn end(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = source(rt, this)?;
    let error = args
        .first()
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map(|v| rt.val_to_string(v));
    if error
        .as_deref()
        .is_some_and(|s| !matches!(s, "network" | "decode"))
    {
        return Err(rt.throw_str("TypeError: invalid endOfStream reason"));
    }
    let m = &rt.media.mse.sources[&id];
    if m.state() != "open" || rt.media.mse.updating(id) {
        return Err(invalid(rt));
    }
    let node = m.node;
    let end = m
        .ids
        .iter()
        .map(|sb| rt.media.mse.buffers[sb].buffer.duration())
        .max()
        .unwrap_or(0);
    if let Some(node) = node {
        trace_element(rt, node, "end_of_stream", match error.as_deref() {
            Some("decode") => "decode", Some("network") => "network", _ => "normal",
        });
    }
    rt.media.mse.sources.get_mut(&id).unwrap().ended = true;
    rt.media.mse.post(id, "sourceended");
    if let (Some(why), Some(n)) = (error, node) {
        fail(
            rt,
            n,
            if why == "network" { 2 } else { 3 },
            "MediaSource stream error",
        );
    } else {
        duration(rt, id, end);
        rt.media.mse.publish(id).map_err(|_| invalid(rt))?;
    }
    Ok(JsVal::Undefined)
}
fn live(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], clear: bool) -> ResultVal {
    let id = source(rt, this)?;
    let m = rt.media.mse.sources.get_mut(&id).unwrap();
    if m.state() != "open" {
        return Err(invalid(rt));
    }
    m.live = if clear {
        None
    } else {
        let a = args.first().map_or(f64::NAN, JsVal::to_number);
        let b = args.get(1).map_or(f64::NAN, JsVal::to_number);
        if !a.is_finite() || !b.is_finite() || a < 0. || b < a {
            return Err(rt.throw_str("TypeError: invalid live range"));
        }
        Some((micros(a), micros(b)))
    };
    Ok(JsVal::Undefined)
}
fn append(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (sb, id) = slot(rt, this)?;
    let reg = &rt.media.mse;
    let slot = &reg.buffers[&sb];
    if slot.buffer.updating
        || reg.sources[&id]
            .node
            .is_none_or(|n| rt.media.items.get(&n).is_none_or(|e| e.error.is_some()))
    {
        trace_buffer(rt, sb, "append_reject", "invalid_state", None);
        return Err(invalid(rt));
    }
    let Some(bytes) = args.first().and_then(|v| rt.extract_buffer_source(v)) else {
        return Err(rt.throw_str("TypeError: appendBuffer requires a BufferSource"));
    };
    let document_used = |reg: &Registry| -> usize {
        reg.buffers
            .values()
            .map(|b| {
                b.buffer.bytes()
                    + match &b.operation {
                        Some((_, Operation::Append(v))) => v.len(),
                        _ => 0,
                    }
            })
            .sum()
    };
    let mut used = document_used(reg);
    let mut slot_bytes = reg.buffers[&sb].buffer.bytes();
    if bytes.len() <= MAX_APPEND
        && reg.tasks.len() <= MAX_TASKS - 8
        && (slot_bytes + bytes.len() > MAX_BUFFER_BYTES || used + bytes.len() > MAX_DOCUMENT)
    {
        // W3C MSE §3.5.4 Coded Frame Eviction Algorithm: before throwing
        // QuotaExceededError, evict already-played GOPs/coded frames safely
        // behind `currentTime - 2.0s` and publish the updated buffered ranges.
        let current_pos_us = rt.media.mse.sources[&id]
            .node
            .and_then(|n| rt.media.items.get(&n))
            .map_or(0, Element::position);
        let mut evicted_any = false;
        if slot_bytes + bytes.len() > MAX_BUFFER_BYTES || used + bytes.len() > MAX_DOCUMENT {
            let doc_cap_for_slot = MAX_DOCUMENT
                .saturating_sub(used.saturating_sub(slot_bytes))
                .min(MAX_BUFFER_BYTES);
            let slot_mut = rt.media.mse.buffers.get_mut(&sb).unwrap();
            let freed = slot_mut
                .buffer
                .evict_played(current_pos_us, bytes.len(), doc_cap_for_slot);
            if freed > 0 {
                slot_mut.counter.update(slot_mut.buffer.bytes(), 0);
                evicted_any = true;
            }
        }
        used = document_used(&rt.media.mse);
        if used + bytes.len() > MAX_DOCUMENT {
            let siblings: Vec<ObjId> = rt.media.mse.sources[&id]
                .ids
                .iter()
                .copied()
                .filter(|&other| other != sb)
                .collect();
            for other in siblings {
                if used + bytes.len() <= MAX_DOCUMENT {
                    break;
                }
                let need_to_free = (used + bytes.len()).saturating_sub(MAX_DOCUMENT);
                if let Some(other_slot) = rt.media.mse.buffers.get_mut(&other)
                    && !other_slot.buffer.updating
                {
                    let cur_other = other_slot.buffer.bytes();
                    let target_limit = cur_other.saturating_sub(need_to_free);
                    let freed = other_slot
                        .buffer
                        .evict_played(current_pos_us, 0, target_limit);
                    if freed > 0 {
                        other_slot.counter.update(other_slot.buffer.bytes(), 0);
                        used = used.saturating_sub(freed);
                        evicted_any = true;
                    }
                }
            }
            used = document_used(&rt.media.mse);
        }
        if evicted_any {
            let _ = rt.media.mse.publish(id);
            trace_buffer(rt, sb, "append_evict", "coded_frame_eviction", None);
        }
        slot_bytes = rt.media.mse.buffers[&sb].buffer.bytes();
    }
    let reg = &rt.media.mse;
    if bytes.len() > MAX_APPEND
        || used + bytes.len() > MAX_DOCUMENT
        || slot_bytes + bytes.len() > MAX_BUFFER_BYTES
        || reg.tasks.len() > MAX_TASKS - 8
    {
        if ferrum_media::trace_start().is_some() {
            ferrum_media::trace(format_args!("event=append_reject cause=quota source={} sb={} bytes={} used_bytes={used} tasks={}",
                id.0, sb.0, bytes.len(), reg.tasks.len()));
        }
        return Err(limit(rt));
    }
    rt.media.mse.reopen(id);
    rt.media.mse.start(sb, Operation::Append(bytes));
    trace_buffer(rt, sb, "append_start", "script", None);
    Ok(JsVal::Undefined)
}
fn remove(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (sb, id) = slot(rt, this)?;
    let reg = &mut rt.media.mse;
    if reg.buffers[&sb].buffer.updating {
        return Err(invalid(rt));
    }
    let start = args.first().map_or(f64::NAN, JsVal::to_number);
    let end = args.get(1).map_or(f64::NAN, JsVal::to_number);
    if !start.is_finite()
        || start < 0.
        || end.is_nan()
        || end <= start
        || reg.sources[&id].duration.is_none_or(|d| micros(start) > d)
    {
        return Err(rt.throw_str("TypeError: invalid removal range"));
    }
    if reg.tasks.len() > MAX_TASKS - 8 {
        return Err(limit(rt));
    }
    reg.reopen(id);
    reg.start(sb, Operation::Remove(micros(start), micros(end)));
    trace_buffer(rt, sb, "remove_start", "script", None);
    Ok(JsVal::Undefined)
}
fn abort(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let (sb, id) = slot(rt, this)?;
    trace_buffer(rt, sb, "abort_call", "script", None);
    let reg = &mut rt.media.mse;
    if reg.sources[&id].state() != "open"
        || matches!(reg.buffers[&sb].operation, Some((_, Operation::Remove(..))))
    {
        return Err(invalid(rt));
    }
    reg.stop(sb);
    Ok(JsVal::Undefined)
}
fn change(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let kind = parse(rt, args)?;
    let (sb, id) = slot(rt, this)?;
    let reg = &mut rt.media.mse;
    if reg.buffers[&sb].buffer.updating {
        return Err(invalid(rt));
    }
    reg.reopen(id);
    reg.buffers
        .get_mut(&sb)
        .unwrap()
        .buffer
        .change_type(&kind)
        .map_err(|_| throw_dom_exception(rt, 9, "NotSupportedError"))?;
    Ok(JsVal::Undefined)
}
fn read_source(rt: &mut JsRuntime, this: JsVal, key: &str) -> ResultVal {
    let id = source(rt, this)?;
    let reg = &rt.media.mse;
    let m = &reg.sources[&id];
    Ok(match key {
        "duration" => num(reg.duration(id)),
        "sourceBuffers" => JsVal::Object(m.list),
        "activeSourceBuffers" => JsVal::Object(m.active_list),
        _ => JsVal::str(m.state()),
    })
}
fn read_buffer(rt: &mut JsRuntime, this: JsVal, key: &str) -> ResultVal {
    let (sb, owner) = slot(rt, this)?;
    let slot = &rt.media.mse.buffers[&sb];
    let b = &slot.buffer;
    Ok(match key {
        "updating" => JsVal::Bool(b.updating),
        "buffered" => {
            let r = b.ranges_for_state(rt.media.mse.sources[&owner].ended);
            time_ranges(rt, r)
        }
        "mode" => JsVal::str(if b.sequence { "sequence" } else { "segments" }),
        "timestampOffset" => num(slot.timestamp_offset),
        "appendWindowStart" => num(slot.append_window.0),
        _ => num(slot.append_window.1),
    })
}
fn write_buffer(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], key: &str) -> ResultVal {
    let value = args.first().unwrap_or(&JsVal::Undefined);
    let mode = if key == "mode" {
        // An invalid enum value assigned through an IDL attribute is
        // ignored without entering the setter or reopening an ended source.
        match rt.val_to_string(value).as_str() {
            "sequence" => Some(true),
            "segments" => Some(false),
            _ => return Ok(JsVal::Undefined),
        }
    } else {
        None
    };
    let (sb, id) = slot(rt, this)?;
    let reg = &mut rt.media.mse;
    if reg.buffers[&sb].buffer.updating {
        return Err(invalid(rt));
    }
    let n = value.to_number();
    if mode.is_none() && !n.is_finite() && !(key == "appendWindowEnd" && n == f64::INFINITY) {
        return Err(rt.throw_str("TypeError: invalid media time"));
    }
    if key == "mode" || key == "timestampOffset" {
        if reg.buffers[&sb].buffer.pending() != 0 {
            return Err(invalid(rt));
        }
        reg.reopen(id);
    }
    let slot = reg.buffers.get_mut(&sb).unwrap();
    let b = &mut slot.buffer;
    match key {
        "mode" => b.set_sequence_mode(mode.unwrap()),
        "timestampOffset" => {
            slot.timestamp_offset = n;
            b.set_sequence_start(micros(n));
        }
        "appendWindowStart" if n >= 0. && n < slot.append_window.1 => {
            slot.append_window.0 = n;
            b.window.0 = micros(n);
        }
        "appendWindowEnd" if n > slot.append_window.0 => {
            slot.append_window.1 = n;
            b.window.1 = micros(n);
        }
        _ => return Err(rt.throw_str("TypeError: invalid append window")),
    }
    Ok(JsVal::Undefined)
}

fn complete(rt: &mut JsRuntime, sb: ObjId, serial: u64) {
    let Some(id) = rt.media.mse.buffers.get(&sb).and_then(|slot| {
        matches!(slot.operation, Some((ticket, _)) if ticket == serial).then_some(slot.owner)
    }) else {
        return;
    };
    let pos_us = rt
        .media
        .mse
        .sources
        .get(&id)
        .and_then(|m| m.node)
        .and_then(|n| rt.media.items.get(&n))
        .map(Element::position);
    let reg = &mut rt.media.mse;
    let Some(slot) = reg.buffers.get_mut(&sb) else {
        return;
    };
    let event = if matches!(&slot.operation, Some((_, Operation::Append(_)))) {
        "append_end"
    } else {
        "remove_end"
    };
    let mut appended = 0;
    let res = match slot.operation.take().unwrap().1 {
        Operation::Append(bytes) => {
            appended = bytes.len();
            slot.buffer.append_at(&bytes, pos_us)
        }
        Operation::Remove(a, b) => {
            slot.buffer.remove(a, b);
            Ok(())
        }
    };
    slot.counter.update(slot.buffer.bytes(), appended);
    if slot.buffer.timestamp_offset != micros(slot.timestamp_offset) {
        slot.timestamp_offset = seconds(slot.buffer.timestamp_offset);
    }
    slot.buffer.updating = false;
    let was_active = slot.active;
    let init_duration = slot.buffer.initialization().map(|m| m.duration);
    let highest = slot.buffer.duration();
    if res.is_ok() && init_duration.is_some() {
        slot.active = true;
    }
    let new_active = !was_active && slot.active;
    let m = &reg.sources[&id];
    let node = m.node;
    let active_list = m.active_list;
    let old = m.duration;
    if res.is_ok() {
        if new_active {
            reg.post(active_list, "addsourcebuffer");
            refresh_lists(rt, id);
        }
        if let Some(hint) = init_duration {
            let d = old.unwrap_or(if hint > 0 { hint } else { i64::MAX });
            duration(rt, id, d.max(highest));
        }
    }
    let failure = match res {
        Err(err) => Some(("parse_error", err)),
        Ok(()) => rt
            .media
            .mse
            .publish(id)
            .err()
            .map(|err| ("publish_error", err)),
    };
    if let Some((cause, detail)) = failure {
        trace_buffer(rt, sb, event, cause, Some((serial, appended)));
        let reg = &mut rt.media.mse;
        let slot = reg.buffers.get_mut(&sb).unwrap();
        slot.buffer.abort();
        slot.append_window = (0., f64::INFINITY);
        slot.counter.update(slot.buffer.bytes(), 0);
        reg.post(sb, "error");
        reg.post(sb, "updateend");
        reg.sources.get_mut(&id).unwrap().ended = true;
        reg.post(id, "sourceended");
        let msg = super::sanitize_media_error(&detail, "Invalid media segment", false);
        if let Some(n) = node {
            fail(rt, n, 3, &msg);
        } else {
            rt.push_console_entry(crate::value::ConsoleEntry {
                level: crate::value::LogLevel::Warn,
                text: format!("MSE {cause}: {msg}"),
            });
        }
        return;
    }
    trace_buffer(rt, sb, event, "ok", Some((serial, appended)));
    if let Some(node) = node {
        if let Some(dims) = rt.media.mse.metadata(id)
            && let Some(e) = rt.media.items.get_mut(&node)
            && e.metadata.is_none()
        {
            e.metadata = Some(dims);
            rt.media.post(node, "loadedmetadata");
            if dims.0 != 0 {
                rt.media.post(node, "resize");
            }
        }
        rt.media.post(node, "progress");
    }
    rt.media.mse.post(sb, "update");
    rt.media.mse.post(sb, "updateend");
}
pub(super) fn tick(rt: &mut JsRuntime) {
    let len = rt.media.mse.tasks.len().min(128);
    let start = rt.now_ms();
    for _ in 0..len {
        let Some((id, action)) = rt.media.mse.tasks.pop_front() else {
            break;
        };
        match action {
            Action::Event(name) => {
                if ferrum_media::trace_start().is_some() {
                    ferrum_media::trace(format_args!("event=mse_dispatch cause={name} js_ms={:.3} target={} tasks={}",
                        rt.now_ms(), id.0, rt.media.mse.tasks.len()));
                }
                let ev = events::create(rt, name, true);
                events::dispatch(rt, id, ev);
                rt.drain_microtasks();
            }
            Action::Complete(serial) => {
                complete(rt, id, serial);
                rt.drain_microtasks();
            }
        }
        if rt.now_ms() - start > 12. {
            break;
        }
    }
}
fn illegal(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultVal {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (ctor, p) = channels::interface(rt, "MediaSource", construct, true);
    let (_, b) = channels::interface(rt, "SourceBuffer", illegal, true);
    let (_, l) = channels::interface(rt, "SourceBufferList", illegal, true);
    for name in ["onsourceopen", "onsourceclose", "onsourceended"] {
        rt.set_hidden(p, name, JsVal::Null);
    }
    for name in [
        "onupdatestart",
        "onupdate",
        "onupdateend",
        "onabort",
        "onerror",
    ] {
        rt.set_hidden(b, name, JsVal::Null);
    }
    for name in ["onaddsourcebuffer", "onremovesourcebuffer"] {
        rt.set_hidden(l, name, JsVal::Null);
    }
    fixed(
        rt,
        ctor,
        "canConstructInDedicatedWorker",
        JsVal::Bool(false),
    );
    rt.set_native_method(ctor, "isTypeSupported", |rt, _, args| {
        let kind = args
            .first()
            .and_then(|v| MediaType::parse(&rt.val_to_string(v)));
        Ok(JsVal::Bool(kind.is_some_and(|k| k.mse_enabled())))
    });
    rt.set_native_method(p, "addSourceBuffer", add);
    rt.set_native_method(p, "removeSourceBuffer", drop_buffer);
    rt.set_native_method(p, "endOfStream", end);
    rt.set_native_method(p, "setLiveSeekableRange", |rt, t, args| {
        live(rt, t, args, false)
    });
    rt.set_native_method(p, "clearLiveSeekableRange", |rt, t, args| {
        live(rt, t, args, true)
    });
    rt.set_native_method(b, "appendBuffer", append);
    rt.set_native_method(b, "remove", remove);
    rt.set_native_method(b, "abort", abort);
    rt.set_native_method(b, "changeType", change);
    macro_rules! getters {
        ($proto:expr, $reader:ident, $($key:literal),*)=>{$({
            let get=rt.alloc_native_fn(concat!("get ",$key), |rt,t,_|$reader(rt,t,$key));
            rt.heap[$proto.0].accessor($key,get,true,true);
        })*};
    }
    getters!(
        p,
        read_source,
        "readyState",
        "duration",
        "sourceBuffers",
        "activeSourceBuffers"
    );
    getters!(
        b,
        read_buffer,
        "updating",
        "buffered",
        "mode",
        "timestampOffset",
        "appendWindowStart",
        "appendWindowEnd"
    );
    let set = rt.alloc_native_fn("set duration", set_duration);
    rt.heap[p.0].accessor("duration", set, false, true);
    macro_rules! setters {
        ($($key:literal),*)=>{$({
            let set=rt.alloc_native_fn(concat!("set ",$key),|rt,t,args|write_buffer(rt,t,args,$key));
            rt.heap[b.0].accessor($key,set,false,true);
        })*};
    }
    setters!(
        "mode",
        "timestampOffset",
        "appendWindowStart",
        "appendWindowEnd"
    );
}
