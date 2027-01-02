//! Web Animations. Keep effects separate from the inline style declaration:
//! cancelling an effect exposes the current cascade, even if a script changed
//! the style while it was playing.
mod css;
pub use css::CssAnimationNotice;
use crate::value::{ObjectKind, PromiseState};
use crate::web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node};
use crate::{JsRuntime, JsVal, ObjId, channels, declarations, events};
use ferrum_css::motion::{Easing, Frame, Timing};
use ferrum_css::{ComputedStyle, UnitContext};
use ferrum_html::NodeId;
use std::collections::{HashMap, HashSet, VecDeque};

type V = Result<JsVal, JsVal>;
const MAX_FRAMES: usize = 4096;
const MAX_ANIMATIONS: usize = 2048;

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PseudoTarget {
    #[default]
    None,
    Before,
    After,
}
impl PseudoTarget {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "" => Some(Self::None),
            "::before" | ":before" => Some(Self::Before),
            "::after" | ":after" => Some(Self::After),
            _ => None,
        }
    }
    pub(crate) fn css(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Before => Some("::before"),
            Self::After => Some("::after"),
        }
    }
    pub(crate) fn event_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Before => "::before",
            Self::After => "::after",
        }
    }
    pub(crate) fn style(self, base: &ComputedStyle) -> Option<&ComputedStyle> {
        match self {
            Self::None => Some(base),
            Self::Before => base.before_block.as_deref(),
            Self::After => base.after_block.as_deref(),
        }
    }
    pub(crate) fn style_mut(self, base: &mut ComputedStyle) -> Option<&mut ComputedStyle> {
        match self {
            Self::None => Some(base),
            Self::Before => base.before_block.as_deref_mut(),
            Self::After => base.promote_after_positioned(),
        }
    }
}

#[derive(Clone, Default)]
pub struct Effect {
    target: Option<NodeId>,
    pseudo: PseudoTarget,
    frames: std::sync::Arc<[Frame]>,
    transition: Option<(String, ferrum_css::motion::Value, ferrum_css::motion::Value)>,
    interval_easing: Option<String>,
    timing: Timing,
    owner: Option<ObjId>,
    /// CSS scroll/view timeline driving this effect; `None` is the document
    /// timeline (`animation-timeline: auto`).
    pub(crate) timeline: Option<ferrum_css::timeline::ScrollTimelineSpec>,
}
#[derive(Clone, Copy, PartialEq)]
enum Status {
    Idle,
    Playing,
    Paused,
    Finished,
}
impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Playing => "running",
            Self::Paused => "paused",
            Self::Finished => "finished",
        }
    }
}
#[derive(Clone)]
pub struct Playback {
    effect: ObjId,
    status: Status,
    start: f64,
    anchor: f64,
    rate: f64,
    paused_q: Option<f64>,
    finished: ObjId,
    ready: ObjId,
}
impl Playback {
    fn time(&self, now: f64) -> f64 {
        if self.status == Status::Playing {
            self.anchor + (now - self.start) * self.rate
        } else {
            self.anchor
        }
    }
    pub(crate) fn roots(&self) -> [ObjId; 3] {
        [self.effect, self.finished, self.ready]
    }
}
impl Effect {
    pub(crate) fn owner(&self) -> Option<ObjId> {
        self.owner
    }
    pub(crate) fn target(&self) -> Option<NodeId> {
        self.target
    }
}
/// Preserved CSS animation/transition playback state and prior computed styles
/// extracted from a visual mirror before snapshot refresh, keyed by live `NodeId`
/// so unrelated child DOM mutations never restart running or completed CSS
/// animations/transitions.
pub struct PreservedMirrorCssState {
    start_instant: std::time::Instant,
    tracks: Vec<css::PreservedTrack>,
    prev_styles: HashMap<NodeId, ComputedStyle>,
    pending_notices: Vec<CssAnimationNotice>,
}

/// Evaluated snapshot of a live Web Animation effect remapped to a mirror
/// document's `NodeId` so scriptless visual mirrors render child animations
/// (including persistent `fill: 'forwards'` results) accurately.
#[derive(Clone)]
pub struct MirroredAnimation {
    pub(crate) target: NodeId,
    pub(crate) pseudo: PseudoTarget,
    pub(crate) frames: std::sync::Arc<[Frame]>,
    pub(crate) transition: Option<(String, ferrum_css::motion::Value, ferrum_css::motion::Value)>,
    pub(crate) interval_easing: Option<String>,
    pub(crate) progress: f64,
}

/// A presentation-only copy. No realm, objects, promises, event listeners or
/// handles to the JS heap are accessible from the compositor.
pub struct CompositorAnimations {
    origin: std::time::Instant,
    viewport: (f32, f32),
    base: HashMap<NodeId, ComputedStyle>,
    tracks: Vec<(MirroredAnimation, Timing, f64, f64)>,
}

impl CompositorAnimations {
    pub fn targets(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.base.keys().copied()
    }

    pub fn sample(&mut self, now: std::time::Instant) -> HashMap<NodeId, ComputedStyle> {
        let mut styles = self.base.clone();
        let elapsed = now.saturating_duration_since(self.origin).as_secs_f64() * 1000.;
        for (track, timing, anchor, rate) in &mut self.tracks {
            if let Some((progress, _)) = timing.sample(*anchor + elapsed * *rate) {
                track.progress = progress;
                apply_mirrored_list(std::slice::from_ref(track), self.viewport, &mut styles);
            }
        }
        styles
    }
}

impl JsRuntime {
    /// Continue already running infinite CSS/WAAPI tracks during a long
    /// script task. Finite effects and anything requiring reflow stay on
    /// the document timeline, which also owns all animation events.
    pub fn compositor_animations(&self) -> Option<CompositorAnimations> {
        if self.reduced_motion || !self.page_visible || self.animations.active.is_empty() {
            return None;
        }
        let origin = std::time::Instant::now();
        let now = self
            .animations
            .sample_time_ms
            .get()
            .unwrap_or_else(|| self.now_ms());
        let mut base = HashMap::new();
        let mut tracks = Vec::new();
        let mut excluded = HashSet::new();
        let mut visible = HashSet::new();
        for &id in &self.animations.active {
            let Some(a) = animation(self, id) else { continue };
            let Some(e) = effect(self, a.effect) else { continue };
            let Some(target) = e.target else { continue };
            let Some(style) = self.animations.underlying.get(&target) else { continue };
            if a.status != Status::Playing || a.rate == 0.
                || e.timeline.is_some()
                || e.timing.end().is_finite() || e.timing.sample(a.time(now)).is_none()
                || e.transition.is_some() || e.pseudo != PseudoTarget::None
                || e.frames.is_empty() || e.frames.len() > 64
                || e.frames.iter().flat_map(|f| &f.values)
                    .any(|(k, _)| !matches!(k.as_str(), "opacity" | "transform" | "rotate"))
                || self.doc.nodes.get(target.0).is_none_or(|n| n.owner_doc != self.doc.root())
            {
                excluded.insert(target);
                continue;
            }
            if tracks.len() >= 64 {
                return None;
            }
            if !self.animations.culled.contains(&id) {
                visible.insert(target);
            }
            base.insert(target, style.clone());
            tracks.push((MirroredAnimation {
                target,
                pseudo: e.pseudo,
                frames: e.frames.clone(),
                transition: None,
                interval_easing: e.interval_easing.clone(),
                progress: 0.,
            }, e.timing.clone(), a.time(now), a.rate));
        }
        // Culling is evaluated at one instant. A loader may cross-fade
        // several rotating layers. A transform invisible now must still be
        // sampled when the opacity track on it or its parent reveals it.
        visible.retain(|id| !excluded.contains(id));
        base.retain(|id, _| {
            !excluded.contains(id) && (visible.contains(id)
                || self.doc.ancestors(*id).iter().any(|parent| visible.contains(parent)))
        });
        tracks.retain(|(t, ..)| base.contains_key(&t.target));
        (!tracks.is_empty()).then_some(CompositorAnimations {
            origin, viewport: self.viewport_size, base, tracks,
        })
    }
}

#[derive(Default)]
pub(crate) struct State {
    css: css::Tracks,
    dirty: bool,
    /// `now_ms()` timestamp used to sample the styles of the latest frame.
    /// The compositor captures its tracks at this instant so its local replay
    /// matches the committed pixels instead of sampling ahead of them.
    sample_time_ms: std::cell::Cell<Option<f64>>,
    underlying: HashMap<NodeId, ComputedStyle>,
    compositable: bool,
    timeline: Option<ObjId>,
    active: Vec<ObjId>,
    culled: HashSet<ObjId>,
    mirrored: Vec<MirroredAnimation>,
    running: bool,
    notices: VecDeque<(ObjId, &'static str)>,
    /// Last observed scroll/layout offset signature for scroll-driven CSS
    /// animations; a change invalidates sampled styles and the paint cache.
    scroll_signature: Option<u64>,
}
impl State {
    pub(crate) fn swap_realm_handles(&mut self, timeline: &mut Option<ObjId>) {
        std::mem::swap(&mut self.timeline, timeline);
    }
    pub(crate) fn busy(&self) -> bool {
        self.running || self.css.busy() || !self.notices.is_empty()
    }
    pub(crate) fn mark_scroll_dirty(&mut self) {
        self.dirty = true;
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &crate::value::HeapArena) {
        if realm == 0 {
            return;
        }
        self.active
            .retain(|id| heap.get(id.0).is_none_or(|o| o.realm != realm));
        self.culled
            .retain(|id| heap.get(id.0).is_none_or(|o| o.realm != realm));
        self.notices
            .retain(|(id, _)| heap.get(id.0).is_none_or(|o| o.realm != realm));
    }
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.timeline
            .into_iter()
            .chain(self.active.iter().copied())
            .chain(self.notices.iter().map(|m| m.0))
            .chain(self.css.roots())
    }
    pub(crate) fn pinned_nodes(&self, out: &mut HashSet<NodeId>) {
        out.extend(self.underlying.keys().copied());
        out.extend(self.mirrored.iter().map(|m| m.target));
        self.css.pinned_nodes(out);
    }
    pub(crate) fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.underlying.retain(|node, _| !freed.contains(node));
        self.mirrored.retain(|m| !freed.contains(&m.target));
        self.css.forget_nodes(freed);
    }
}
fn animation(rt: &JsRuntime, id: ObjId) -> Option<&Playback> {
    if let ObjectKind::Animation(p) = &rt.heap[id.0].kind {
        Some(p)
    } else {
        None
    }
}
fn effect(rt: &JsRuntime, id: ObjId) -> Option<&Effect> {
    if let ObjectKind::Effect(e) = &rt.heap[id.0].kind {
        Some(e)
    } else {
        None
    }
}

/// Progress of an effect on its own timeline (document time or a CSS scroll /
/// view timeline resolved against the current layout and scroll offsets).
pub(super) fn effect_progress(
    rt: &JsRuntime,
    a: &Playback,
    e: &Effect,
    now: f64,
) -> Option<(f64, f64)> {
    if let Some(spec) = &e.timeline {
        let q = if a.status == Status::Paused {
            a.paused_q.or_else(|| {
                e.target
                    .and_then(|target| crate::timeline::scroll_sample(rt, target, spec))
                    .map(|sample| sample.q)
            })?
        } else {
            let target = e.target?;
            crate::timeline::scroll_sample(rt, target, spec)?.q
        };
        e.timing.sample_range(q)
    } else {
        e.timing.sample(a.time(now))
    }
}

/// Raw scroll timeline state for lifecycle event handling in `css::tick`.
pub(crate) struct ScrollEffectState {
    pub q: f64,
    pub sampled: Option<(f64, f64)>,
}

pub(crate) fn scroll_effect_state(
    rt: &JsRuntime,
    a: &Playback,
    e: &Effect,
) -> Option<ScrollEffectState> {
    let spec = e.timeline.as_ref()?;
    let q = if a.status == Status::Paused {
        a.paused_q.or_else(|| {
            e.target
                .and_then(|target| crate::timeline::scroll_sample(rt, target, spec))
                .map(|sample| sample.q)
        })?
    } else {
        let target = e.target?;
        crate::timeline::scroll_sample(rt, target, spec)?.q
    };
    Some(ScrollEffectState {
        q,
        sampled: e.timing.sample_range(q),
    })
}
fn effect_id(rt: &mut JsRuntime, t: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = t
        && effect(rt, id).is_some()
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: expected a KeyframeEffect"))
}
fn playback_id(rt: &mut JsRuntime, t: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = t
        && animation(rt, id).is_some()
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: expected an Animation"))
}
fn get(rt: &mut JsRuntime, v: &JsVal, key: &str) -> V {
    if matches!(v, JsVal::Object(_)) {
        rt.get_prop(v, key)
    } else {
        Ok(JsVal::Undefined)
    }
}
fn option(rt: &mut JsRuntime, v: &JsVal, key: &str, base: &str) -> Result<String, JsVal> {
    let value = get(rt, v, key)?;
    Ok(if matches!(value, JsVal::Undefined) {
        base.to_owned()
    } else {
        rt.val_to_string(&value)
    })
}
fn number(rt: &mut JsRuntime, v: &JsVal, key: &str, base: f64) -> Result<f64, JsVal> {
    let value = get(rt, v, key)?;
    Ok(if matches!(value, JsVal::Undefined) {
        base
    } else if key == "duration" && matches!(&value,JsVal::Str(s)if &**s=="auto") {
        0.
    } else {
        value.to_number()
    })
}
fn timing(rt: &mut JsRuntime, v: &JsVal, mut t: Timing) -> Result<Timing, JsVal> {
    if let JsVal::Number(n) = v {
        t.duration = *n;
    } else if !v.is_nullish() {
        t.duration = number(rt, v, "duration", t.duration)?;
        t.delay = number(rt, v, "delay", t.delay)?;
        t.end_delay = number(rt, v, "endDelay", t.end_delay)?;
        t.iterations = number(rt, v, "iterations", t.iterations)?;
        t.iteration_start = number(rt, v, "iterationStart", t.iteration_start)?;
        t.fill = option(rt, v, "fill", &t.fill)?;
        t.direction = option(rt, v, "direction", &t.direction)?;
        t.easing = option(rt, v, "easing", &t.easing)?;
    }
    if t.duration < 0.
        || !t.duration.is_finite()
        || !t.delay.is_finite()
        || !t.end_delay.is_finite()
        || t.iterations.is_nan()
        || t.iterations < 0.
        || !t.iteration_start.is_finite()
        || t.iteration_start < 0.
        || !matches!(
            t.direction.as_str(),
            "normal" | "reverse" | "alternate" | "alternate-reverse"
        )
        || !matches!(
            t.fill.as_str(),
            "none" | "both" | "forwards" | "backwards" | "auto"
        )
        || Easing::parse(&t.easing).is_none()
    {
        return Err(rt.throw_str("TypeError: invalid timing options"));
    }
    Ok(t)
}
fn values(rt: &mut JsRuntime, v: &JsVal) -> Result<Vec<JsVal>, JsVal> {
    if let JsVal::Object(o) = v
        && let ObjectKind::Array(a) = &rt.heap[o.0].kind
    {
        if a.len() > MAX_FRAMES {
            return Err(rt.throw_str("RangeError: too many keyframes"));
        }
        rt.iterable_to_vec(v)
    } else {
        Ok(vec![v.clone()])
    }
}
fn offsets(rt: &mut JsRuntime, frames: &mut [Frame]) -> Result<(), JsVal> {
    if frames.is_empty() {
        return Ok(());
    }
    let last = frames.len() - 1;
    if frames[last].offset.is_nan() {
        frames[last].offset = 1.;
    }
    if frames[0].offset.is_nan() {
        frames[0].offset = 0.;
    }
    let mut prev = 0;
    for i in 0..frames.len() {
        if Easing::parse(&frames[i].easing).is_none() {
            return Err(rt.throw_str("TypeError: invalid keyframe easing"));
        }
        let x = frames[i].offset;
        if x.is_nan() {
            continue;
        }
        let p = frames[prev].offset;
        if !(0.0..=1.0).contains(&x) || x < p {
            return Err(rt.throw_str("TypeError: invalid keyframe offset"));
        }
        for k in prev + 1..i {
            frames[k].offset = p + (x - p) * (k - prev) as f64 / (i - prev) as f64;
        }
        prev = i;
    }
    Ok(())
}
fn keyframes(rt: &mut JsRuntime, v: &JsVal) -> Result<Vec<Frame>, JsVal> {
    if v.is_nullish() {
        return Ok(Vec::new());
    }
    let JsVal::Object(id) = v else {
        return Err(rt.throw_str("TypeError: expected keyframes"));
    };
    let mut list = Vec::new();
    if matches!(rt.heap[id.0].kind, ObjectKind::Array(_)) {
        for item in values(rt, v)? {
            let mut f = Frame::new(f64::NAN);
            for name in rt.enumerable_keys(&item) {
                let val = rt.get_prop(&item, &name)?;
                match name.as_str() {
                    "offset" => {
                        if !val.is_nullish() {
                            f.offset = val.to_number();
                            if !f.offset.is_finite() {
                                return Err(rt.throw_str("TypeError: invalid keyframe offset"));
                            }
                        }
                    }
                    "easing" => f.easing = rt.val_to_string(&val),
                    "composite" => {}
                    _ => f
                        .values
                        .push((declarations::property(&name), rt.val_to_string(&val))),
                }
            }
            list.push(f);
        }
    } else {
        let mut at = Vec::new();
        let mut easing = Vec::new();
        let mut tracks = Vec::new();
        for key in rt.enumerable_keys(v) {
            let raw = rt.get_prop(v, &key)?;
            let array = values(rt, &raw)?;
            match key.as_str() {
                "offset" => at = array,
                "easing" => easing = array,
                "composite" => {}
                _ => {
                    if tracks.len() + array.len() > MAX_FRAMES {
                        return Err(rt.throw_str("RangeError: too many keyframes"));
                    }
                    let n = array.len();
                    for (i, x) in array.into_iter().enumerate() {
                        let offset = if n < 2 { 1. } else { i as f64 / (n - 1) as f64 };
                        tracks.push((offset, declarations::property(&key), rt.val_to_string(&x)));
                    }
                }
            }
        }
        tracks.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (x, k, v) in tracks {
            if list.last().is_none_or(|f| f.offset != x) {
                list.push(Frame::new(x));
            }
            list.last_mut().unwrap().values.push((k, v));
        }
        if at.len() > list.len() {
            return Err(rt.throw_str("TypeError: too many offsets"));
        }
        for (i, f) in list.iter_mut().enumerate() {
            if !at.is_empty() {
                f.offset = at
                    .get(i)
                    .filter(|v| !v.is_nullish())
                    .map_or(f64::NAN, JsVal::to_number);
            }
            if !easing.is_empty() {
                f.easing = rt.val_to_string(&easing[i % easing.len()]);
            }
        }
    }
    offsets(rt, &mut list)?;
    Ok(list)
}
fn invalidate(rt: &mut JsRuntime) {
    rt.view.invalidate();
    rt.animations.dirty = true;
    if rt.realms.has_children() {
        rt.doc.mark_dirty();
    }
}

pub(crate) fn is_paint_only_property(name: &str) -> bool {
    let name = name.strip_prefix("-webkit-").unwrap_or(name);
    matches!(
        name,
        "opacity"
            | "transform"
            | "translate"
            | "rotate"
            | "scale"
            | "color"
            | "background-color"
            | "background-position"
            | "background-position-x"
            | "background-position-y"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "box-shadow"
            | "filter"
            | "clip-path"
            | "outline-color"
            | "outline-width"
            | "outline-style"
            | "outline-offset"
            | "text-decoration-color"
            | "text-emphasis-color"
            | "caret-color"
            | "column-rule-color"
            | "accent-color"
            | "fill"
            | "stroke"
            | "stop-color"
            | "flood-color"
            | "lighting-color"
            | "fill-opacity"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-dashoffset"
            | "stroke-dasharray"
    )
}

pub(crate) fn is_transform_property(name: &str) -> bool {
    let name = name.strip_prefix("-webkit-").unwrap_or(name);
    matches!(name, "transform" | "translate" | "rotate" | "scale")
}

fn effect_animates_transform(e: &Effect) -> bool {
    if let Some((key, _, _)) = &e.transition
        && is_transform_property(key)
    {
        return true;
    }
    e.frames
        .iter()
        .any(|f| f.values.iter().any(|(k, _)| is_transform_property(k)))
}

fn effect_animates_display(e: &Effect) -> bool {
    if let Some((key, _, _)) = &e.transition
        && key == "display"
    {
        return true;
    }
    e.frames
        .iter()
        .any(|f| f.values.iter().any(|(k, _)| k == "display"))
}

/// A running transition on a paint-only, non-transform property (the common
/// colour/background retarget) can never affect layout. Callers use this to
/// skip per-animation target/geometry checks on large transition sets.
fn paint_only_transition(e: &Effect) -> bool {
    // A real CSS transition carries no keyframes. Stay on the general walk
    // if a future call site attaches frames alongside a transition, so the
    // shortcut can never hide a layout-affecting keyframe.
    e.frames.is_empty()
        && e.transition.as_ref().is_some_and(|(key, _, _)| {
            let name = key.strip_prefix("-webkit-").unwrap_or(key);
            !is_transform_property(name) && is_paint_only_property(name)
        })
}

fn display_subtree_context_changed(
    old: ferrum_css::Display,
    new: ferrum_css::Display,
) -> bool {
    use ferrum_css::Display;
    if old == new || new == Display::None {
        return false;
    }
    let flex_grid = |d: Display| {
        matches!(
            d,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        )
    };
    old == Display::None
        || old == Display::Contents
        || new == Display::Contents
        || flex_grid(old) != flex_grid(new)
        || old.is_ruby_container() != new.is_ruby_container()
}

fn flat_parent_of(doc: &ferrum_html::Document, node: NodeId) -> Option<NodeId> {
    doc.assigned_slot(node)
        .or_else(|| doc.nodes.get(node.0).and_then(|n| n.parent))
        .or_else(|| doc.shadow(node).map(|s| s.host))
}

fn flat_depth_of(doc: &ferrum_html::Document, mut node: NodeId) -> usize {
    let mut depth = 0usize;
    while depth < 512 {
        let Some(p) = flat_parent_of(doc, node) else {
            break;
        };
        depth += 1;
        node = p;
    }
    depth
}

fn is_flat_descendant_of(doc: &ferrum_html::Document, anc: NodeId, mut node: NodeId) -> bool {
    for _ in 0..512 {
        let Some(p) = flat_parent_of(doc, node) else {
            return false;
        };
        if p == anc {
            return true;
        }
        node = p;
    }
    false
}

fn effect_animates_filter(e: &Effect) -> bool {
    let is_filter = |name: &str| {
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        name == "filter"
    };
    if let Some((key, _, _)) = &e.transition {
        return is_filter(key);
    }
    e.frames
        .iter()
        .any(|f| f.values.iter().any(|(k, _)| is_filter(k)))
}

fn effect_animates_property(e: &Effect, prop: &str) -> bool {
    if let Some((key, _, _)) = &e.transition {
        return key == prop;
    }
    e.frames
        .iter()
        .any(|f| f.values.iter().any(|(k, _)| k == prop))
}

/// Returns `true` only when `target` (for `pseudo`) and every non-`display: none`
/// descendant or pseudo-element in its affected subtree has `visibility: hidden`
/// (CSS `visibility` is inherited and overridable by descendants/pseudo-elements,
/// so hiding a parent alone does not guarantee its children are invisible).
fn target_subtree_visibility_hidden(
    rt: &JsRuntime,
    target: NodeId,
    pseudo: PseudoTarget,
    style: &ComputedStyle,
) -> bool {
    match pseudo {
        PseudoTarget::Before => {
            return style
                .before_block
                .as_deref()
                .map_or(style.visibility_hidden, |p| p.visibility_hidden);
        }
        PseudoTarget::After => {
            return style.after_positioned.is_none()
                && style
                    .after_block
                    .as_deref()
                    .map_or(style.visibility_hidden, |p| p.visibility_hidden);
        }
        PseudoTarget::None => {}
    }
    if !style.visibility_hidden {
        return false;
    }
    let has_visible_pseudo = |st: &ComputedStyle| -> bool {
        st.after_positioned.is_some()
            || st
                .before_block
                .as_deref()
                .is_some_and(|p| p.display != ferrum_css::Display::None && !p.visibility_hidden)
            || st
                .after_block
                .as_deref()
                .is_some_and(|p| p.display != ferrum_css::Display::None && !p.visibility_hidden)
    };
    let is_slot_or_shadow_host = |nid: NodeId| -> bool {
        rt.doc.shadow_root(nid).is_some()
            || rt
                .doc
                .as_element(nid)
                .is_some_and(|el| el.tag_name == "slot")
    };
    if has_visible_pseudo(style) || is_slot_or_shadow_host(target) {
        return false;
    }
    let mut stack = Vec::new();
    let mut child = rt.doc.nodes.get(target.0).and_then(|n| n.first_child);
    while let Some(c) = child {
        stack.push(c);
        child = rt.doc.nodes.get(c.0).and_then(|n| n.next_sibling);
    }
    let mut visited = 0usize;
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > 256 {
            return false;
        }
        let Some(node) = rt.doc.nodes.get(nid.0) else {
            continue;
        };
        if matches!(node.kind, ferrum_html::NodeKind::Element(_)) {
            let Some(st) = rt.view.styles.get(&nid) else {
                return false;
            };
            if st.display == ferrum_css::Display::None {
                continue;
            }
            if !st.visibility_hidden
                || has_visible_pseudo(st)
                || is_slot_or_shadow_host(nid)
            {
                return false;
            }
            let mut c = node.first_child;
            while let Some(k) = c {
                stack.push(k);
                c = rt.doc.nodes.get(k.0).and_then(|n| n.next_sibling);
            }
        }
    }
    true
}

/// Returns `true` when an infinite CSS/WAAPI animation targets an element that is
/// currently guaranteed invisible (`visibility: hidden`, `opacity: 0` on self or an
/// ancestor) or outside `viewport ± 128px` so ticking it would waste layout/paint work.
/// Elapsed time is always computed from `a.time(now)`, so the moment the target becomes
/// visible or scrolls back into view it resumes seamlessly at the exact elapsed phase.
fn is_infinite_animation_culled(rt: &JsRuntime, e: &Effect) -> bool {
    if e.timing.end().is_finite() {
        return false;
    }
    let Some(target) = e.target else {
        return false;
    };
    if rt
        .doc
        .nodes
        .get(target.0)
        .is_none_or(|n| n.owner_doc != rt.doc.root())
    {
        return false;
    }
    let (Some(tree), Some(style)) = (rt.view.layout.as_ref(), rt.view.styles.get(&target)) else {
        return false;
    };
    // Never cull layout/transform animations on targets that affect any element
    // observed by an active ResizeObserver or IntersectionObserver (including
    // observed descendants or IntersectionObserver roots, even under `opacity: 0`
    // or `visibility: hidden`).
    let animates_transform = effect_animates_transform(e);
    let affects_geometry =
        e.pseudo == PseudoTarget::None && (animates_transform || effect_needs_layout(rt, e));
    if affects_geometry && !rt.view.observers.active.is_empty() {
        for &obs_id in &rt.view.observers.active {
            if let ObjectKind::LayoutObserver(o) = &rt.heap[obs_id.0].kind
                && o.observes_subtree(&rt.doc, target)
            {
                return false;
            }
        }
    }
    // 1. Display / visibility / zero-opacity check (self and ancestors).
    let target_is_svg = rt
        .doc
        .as_element(target)
        .is_some_and(|el| el.namespace == ferrum_html::Namespace::Svg);
    let mut svg_ref_candidate = target_is_svg
        && rt
            .doc
            .as_element(target)
            .is_some_and(|el| el.get_attr("id").is_some_and(|v| !v.is_empty()));
    let mut anc = rt.doc.nodes[target.0].parent;
    let mut svg_root = None;
    let mut in_svg_defs = false;
    let mut anc_display_none = false;
    let mut anc_opacity_zero = false;
    let mut hops = 0usize;
    while let Some(p) = anc {
        if hops >= 256 {
            break;
        }
        hops += 1;
        if let Some(el) = rt.doc.as_element(p) {
            if el.tag_name == "svg" {
                svg_root = Some(p);
                if target_is_svg && el.get_attr("id").is_some_and(|v| !v.is_empty()) {
                    svg_ref_candidate = true;
                }
            } else if el.namespace == ferrum_html::Namespace::Svg {
                if matches!(
                    el.tag_name.as_str(),
                    "defs"
                        | "symbol"
                        | "clippath"
                        | "mask"
                        | "pattern"
                        | "lineargradient"
                        | "radialgradient"
                        | "filter"
                        | "marker"
                ) {
                    in_svg_defs = true;
                }
                if target_is_svg && el.get_attr("id").is_some_and(|v| !v.is_empty()) {
                    svg_ref_candidate = true;
                }
            }
        }
        if let Some(ps) = rt.view.styles.get(&p) {
            if ps.display == ferrum_css::Display::None && !in_svg_defs && !svg_ref_candidate {
                anc_display_none = true;
            }
            if ps.opacity <= 0.001 && !in_svg_defs && !svg_ref_candidate {
                anc_opacity_zero = true;
            }
        }
        anc = rt.doc.nodes.get(p.0).and_then(|n| n.parent);
    }
    // Elements inside SVG resource containers (`<defs>`, `<symbol>`, etc.) or
    // any SVG-namespace target whose self or SVG ancestor carries an `id` may
    // be rendered onscreen via `<use href="#id">` / `url(#id)` independently of
    // its source SVG's bounds or ancestor visibility.
    if in_svg_defs || svg_ref_candidate {
        return false;
    }
    // Never cull effects that animate `display` (e.g. an infinite WAAPI/CSS
    // animation alternating `display: none` with a visible display value).
    if effect_animates_display(e) {
        return false;
    }
    if style.display == ferrum_css::Display::None || anc_display_none {
        return true;
    }
    // `<html>` and `<body>` backgrounds propagate across the entire visible
    // viewport canvas regardless of their own border-box location or visibility.
    if e.pseudo == PseudoTarget::None
        && rt
            .doc
            .as_element(target)
            .is_some_and(|el| matches!(el.tag_name.as_str(), "html" | "body"))
    {
        return false;
    }
    // Layout-affecting animations (`height`, `margin`, `width`, `top`, etc.)
    // on in-flow elements with `opacity: 0`, `visibility: hidden`, or offscreen
    // bounds still shift visible siblings and scrollable geometry: only `display: none`
    // removes them from document flow.
    if effect_needs_layout(rt, e) {
        return false;
    }
    if (style.opacity <= 0.001 && !effect_animates_property(e, "opacity")) || anc_opacity_zero {
        return true;
    }
    if !effect_animates_property(e, "visibility")
        && target_subtree_visibility_hidden(rt, target, e.pseudo, style)
    {
        return true;
    }
    // 2. Offscreen viewport check (with generous ±128px margin).
    // Use `node_border_box_in_viewport` (unclipped, works under CSS `filter`/transforms)
    // so offscreen elements aren't collapsed to `Rect::default()` at `(0, 0)`.
    // For descendants inside an inline `<svg>` (e.g. `<circle>`, `<path>`, `<g>`),
    // `LayoutTree` only has a box for the outermost `<svg>` element — resolve to that
    // `<svg>` root so visible animated SVG spinners are never falsely culled!
    let box_target = svg_root.unwrap_or(target);
    let axes = ferrum_layout::ScrollAxes {
        x: &rt.view.offsets_x,
        y: &rt.view.offsets,
    };
    let Some(vr) = tree.node_border_box_in_viewport(
        box_target,
        rt.scroll_pos.0,
        rt.scroll_pos.1,
        Some(&axes),
    ) else {
        // `display: none` is already handled above; missing layout boxes (e.g.
        // flattened `display: inline` / `display: contents`) must not be culled.
        return false;
    };
    let (vw, vh) = rt.viewport_size;
    let margin = 128.0;
    let rect_offscreen = |r: ferrum_layout::Rect| -> bool {
        r.right() < -margin
            || r.x > vw + margin
            || r.bottom() < -margin
            || r.y > vh + margin
    };
    if !rect_offscreen(vr) {
        return false;
    }
    // Offscreen culling is only sound when the animated target (and any
    // descendants / pseudo-elements affected by the animation) cannot paint
    // outside `box_target`'s own border box into the visible viewport.
    // Animated `box-shadow` / `filter` can project arbitrary outset paint
    // into the viewport on later keyframes even when starting from `none`.
    if tree.node_has_filter_in_chain(box_target)
        || effect_animates_property(e, "box-shadow")
        || effect_animates_property(e, "-webkit-box-shadow")
        || effect_animates_property(e, "filter")
        || effect_animates_property(e, "-webkit-filter")
    {
        return false;
    }
    let paints_within_box = if e.pseudo != PseudoTarget::None {
        (e.pseudo != PseudoTarget::After || style.after_positioned.is_none())
            && (tree.node_clips_pseudo_children(box_target)
                || (!animates_transform && tree.node_is_leaf_or_clipped(box_target)))
    } else if svg_root.is_some() {
        // Inline `<svg>` rasterization clips its internal primitives strictly to its box.
        !tree.node_has_outset_paint(box_target)
    } else {
        style.after_positioned.is_none()
            && !style.display.is_list_item()
            && tree.node_is_leaf_or_clipped(box_target)
    };
    if !paints_within_box {
        return false;
    }
    // For infinite transform animations on the element itself (e.g. a repeating
    // horizontal marquee or a brief keyframe pass entering the viewport), prove
    // conservatively that EVERY keyframe interval stays offscreen before culling.
    if animates_transform && e.pseudo == PseudoTarget::None && box_target == target {
        let easing_unit_bounded = |raw: &str| match ferrum_css::motion::Easing::parse(raw) {
            Some(ferrum_css::motion::Easing::Bezier(_, y1, _, y2)) => {
                (0.0..=1.0).contains(&y1) && (0.0..=1.0).contains(&y2)
            }
            _ => true,
        };
        if !easing_unit_bounded(&e.timing.easing)
            || e.interval_easing
                .as_deref()
                .is_some_and(|raw| !easing_unit_bounded(raw))
            || e.frames.iter().any(|f| !easing_unit_bounded(&f.easing))
        {
            return false;
        }
        // Multiple concurrent transform animations on the same node compose
        // together; decline to cull independently when another is active.
        let concurrent_transform_anims = rt
            .animations
            .active
            .iter()
            .filter(|&&other_id| {
                animation(rt, other_id)
                    .and_then(|a| effect(rt, a.effect))
                    .is_some_and(|oe| {
                        oe.target == Some(target)
                            && oe.pseudo == PseudoTarget::None
                            && effect_animates_transform(oe)
                    })
            })
            .count();
        if concurrent_transform_anims > 1 {
            return false;
        }
        let Some((border, parent_world)) = tree.node_border_box_and_parent_world(
            box_target,
            rt.scroll_pos.0,
            rt.scroll_pos.1,
            Some(&axes),
        ) else {
            return false;
        };
        let map_affine = |r: ferrum_layout::Rect, m: ferrum_css::matrix::Affine| -> ferrum_layout::Rect {
            if m == ferrum_css::matrix::Affine::IDENTITY {
                return r;
            }
            let (x, y) = m.point(r.x, r.y);
            let (ax, ay) = (m.a * r.width, m.b * r.width);
            let (cx, cy) = (m.c * r.height, m.d * r.height);
            let xs = [x, x + ax, x + cx, x + ax + cx];
            let ys = [y, y + ay, y + cy, y + ay + cy];
            let x0 = xs.into_iter().fold(f32::INFINITY, f32::min);
            let y0 = ys.into_iter().fold(f32::INFINITY, f32::min);
            let x1 = xs.into_iter().fold(f32::NEG_INFINITY, f32::max);
            let y1 = ys.into_iter().fold(f32::NEG_INFINITY, f32::max);
            ferrum_layout::Rect {
                x: x0,
                y: y0,
                width: (x1 - x0).max(0.0),
                height: (y1 - y0).max(0.0),
            }
        };
        let cur_m = style.transforms.resolve(border.width, border.height);
        let untranslated = ferrum_layout::Rect {
            x: border.x - cur_m.e,
            y: border.y - cur_m.f,
            width: border.width,
            height: border.height,
        };
        if !rect_offscreen(map_affine(untranslated, parent_world)) {
            return false;
        }
        let mut offsets: Vec<f64> = Vec::with_capacity(e.frames.len() + 2);
        offsets.push(0.0);
        if e.transition.is_none() {
            let mut prev_frame_off: Option<f64> = None;
            for f in e.frames.iter() {
                if !f.offset.is_finite() || !(0.0..=1.0).contains(&f.offset) {
                    return false;
                }
                if prev_frame_off.is_some_and(|p| f.offset <= p) {
                    // Duplicate/unsorted keyframe offsets introduce step discontinuities.
                    return false;
                }
                prev_frame_off = Some(f.offset);
                if f.offset > 0.0 && f.offset < 1.0 {
                    offsets.push(f.offset);
                }
            }
        }
        offsets.push(1.0);
        let base_style = rt.animations.underlying.get(&target).unwrap_or(style);
        let ctx = UnitContext {
            font_size: base_style.font_size,
            viewport_w: vw,
            viewport_h: vh,
            ..Default::default()
        };
        let mut sample_st = base_style.clone();
        let mut states = Vec::with_capacity(offsets.len());
        for &p in &offsets {
            sample_st.transforms = base_style.transforms.clone();
            if let Some((key, from, to)) = &e.transition {
                from.clone()
                    .interpolate(to.clone(), p as f32)
                    .apply(key, &mut sample_st);
            } else {
                for (key, val) in ferrum_css::motion::sample(
                    &e.frames,
                    p,
                    base_style,
                    ctx,
                    e.interval_easing.as_deref(),
                ) {
                    if is_transform_property(&key) {
                        val.apply(&key, &mut sample_st);
                    }
                }
            }
            states.push(sample_st.transforms.clone());
        }
        for pair in states.windows(2) {
            let Some((min_x, min_y, max_x, max_y)) =
                ferrum_css::transform::Transforms::interval_bounds(
                    &pair[0],
                    &pair[1],
                    untranslated.width,
                    untranslated.height,
                )
            else {
                return false;
            };
            let interval_rect = ferrum_layout::Rect {
                x: untranslated.x + min_x,
                y: untranslated.y + min_y,
                width: (max_x - min_x).max(0.0),
                height: (max_y - min_y).max(0.0),
            };
            if !rect_offscreen(map_affine(interval_rect, parent_world)) {
                return false;
            }
        }
    }
    true
}

fn pseudo_has_layout_box(host: &ComputedStyle, pseudo: PseudoTarget) -> bool {
    let (p, text) = match pseudo {
        PseudoTarget::None => return true,
        PseudoTarget::Before => (
            host.before_block.as_deref(),
            host.before_content.as_deref().unwrap_or(""),
        ),
        PseudoTarget::After => {
            if host.after_positioned.is_some() {
                return false;
            }
            (
                host.after_block.as_deref(),
                host.after_content.as_deref().unwrap_or(""),
            )
        }
    };
    if matches!(
        host.display,
        ferrum_css::Display::None | ferrum_css::Display::Inline | ferrum_css::Display::Contents
    ) {
        return false;
    }
    let Some(p) = p else {
        return false;
    };
    if p.display == ferrum_css::Display::None {
        return false;
    }
    let out_of_flow = matches!(
        p.position,
        ferrum_css::Position::Absolute | ferrum_css::Position::Fixed
    );
    let is_block = matches!(
        p.display,
        ferrum_css::Display::Block
            | ferrum_css::Display::Flex
            | ferrum_css::Display::Grid
            | ferrum_css::Display::ListItem
            | ferrum_css::Display::Table
    ) || p.mask_image_url.is_some()
        || p.content_url.is_some()
        || (p.display == ferrum_css::Display::InlineBlock
            && (p.background_image_url.is_some()
                || !p.background_layers.is_empty()
                || p.background_gradient.is_some()
                || p.background_color.a > 0
                || !matches!(p.width, ferrum_css::LengthVal::Auto | ferrum_css::LengthVal::None)
                || !matches!(p.height, ferrum_css::LengthVal::Auto | ferrum_css::LengthVal::None)));
    let is_flex_item = matches!(
        host.display,
        ferrum_css::Display::Flex | ferrum_css::Display::InlineFlex
    );
    out_of_flow || is_block || is_flex_item || text.is_empty()
}

fn effect_needs_layout(rt: &JsRuntime, e: &Effect) -> bool {
    let Some(target) = e.target else {
        return false;
    };
    let Some(current) = rt.view.styles.get(&target) else {
        return false;
    };
    if !rt.animations.underlying.contains_key(&target) {
        return true;
    }
    if e.pseudo != PseudoTarget::None {
        if !pseudo_has_layout_box(current, e.pseudo) {
            return true;
        }
        let Some(pstyle) = e.pseudo.style(current) else {
            return true;
        };
        if effect_animates_filter(e) && pstyle.filters.is_none() {
            return true;
        }
        if let Some((key, _, _)) = &e.transition {
            return !is_paint_only_property(key);
        }
        return e
            .frames
            .iter()
            .any(|f| f.values.iter().any(|(k, _)| !is_paint_only_property(k)));
    }
    if effect_animates_filter(e) && current.filters.is_none() {
        return true;
    }
    if effect_animates_transform(e)
        && !current.transforms.active()
        && rt.doc.nodes.get(target.0).is_none_or(|n| n.first_child.is_some())
            || (effect_animates_transform(e)
                && !current.transforms.active()
                && rt.doc.shadow_root(target).is_some())
    {
        return true;
    }
    if let Some((key, _, _)) = &e.transition {
        return !is_paint_only_property(key);
    }
    e.frames
        .iter()
        .any(|f| f.values.iter().any(|(k, _)| !is_paint_only_property(k)))
}
fn make_effect(
    rt: &mut JsRuntime,
    target: Option<NodeId>,
    keys: &JsVal,
    options: &JsVal,
) -> Result<ObjId, JsVal> {
    let timing = timing(rt, options, Timing::default())?;
    let pseudo_val = get(rt, options, "pseudoElement")?;
    let pseudo = if pseudo_val.is_nullish() {
        PseudoTarget::None
    } else {
        let raw = rt.val_to_string(&pseudo_val);
        PseudoTarget::parse(&raw).ok_or_else(|| throw_dom_exception(rt, 12, "SyntaxError"))?
    };
    let frames = keyframes(rt, keys)?;
    let e = Effect {
        target,
        pseudo,
        frames: frames.into(),
        timing,
        ..Default::default()
    };
    Ok(attach_effect(rt, e))
}
fn attach_effect(rt: &mut JsRuntime, e: Effect) -> ObjId {
    let target = e.target;
    let pseudo = e.pseudo;
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces["KeyframeEffect"]),
        ObjectKind::Effect(Box::new(e)),
    );
    let node = target.map(|n| wrap_dom_node(rt, n)).unwrap_or(JsVal::Null);
    rt.set_prop_raw(id, "target", node);
    rt.set_prop_raw(
        id,
        "pseudoElement",
        pseudo.css().map(JsVal::str).unwrap_or(JsVal::Null),
    );
    rt.set_prop_raw(id, "composite", JsVal::str("replace"));
    rt.set_prop_raw(id, "iterationComposite", JsVal::str("replace"));
    id
}
fn make_animation(rt: &mut JsRuntime, e: ObjId, id: &str, play: bool) -> Result<ObjId, JsVal> {
    if rt.animations.active.len() >= MAX_ANIMATIONS {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let finished = rt.create_promise(PromiseState::Pending);
    let ready = rt.create_promise(PromiseState::Pending);
    let a = Playback {
        effect: e,
        finished,
        ready,
        status: if play { Status::Playing } else { Status::Idle },
        start: rt.now_ms(),
        anchor: 0.,
        rate: 1.,
        paused_q: None,
    };
    let o = rt.alloc_obj(
        Some(rt.dom_interfaces["Animation"]),
        ObjectKind::Animation(Box::new(a)),
    );
    if let ObjectKind::Effect(effect) = &mut rt.heap[e.0].kind {
        effect.owner = Some(o);
    }
    rt.set_prop_raw(o, "id", JsVal::str(id));
    rt.set_prop_raw(o, "effect", JsVal::Object(e));
    if let Some(t) = rt.animations.timeline {
        rt.set_prop_raw(o, "timeline", JsVal::Object(t));
    }
    rt.settle_promise(ready, JsVal::Object(o), false);
    if play {
        rt.animations.active.push(o);
        rt.animations.running = true;
        invalidate(rt);
    }
    Ok(o)
}
pub(crate) fn property(rt: &JsRuntime, id: ObjId, key: &str) -> Option<JsVal> {
    if rt.animations.timeline == Some(id) && key == "currentTime" {
        return Some(JsVal::Number(rt.now_ms()));
    }
    if let Some(e) = effect(rt, id) {
        return match key {
            "pseudoElement" => Some(e.pseudo.css().map(JsVal::str).unwrap_or(JsVal::Null)),
            _ => None,
        };
    }
    let a = animation(rt, id)?;
    Some(match key {
        "playState" => JsVal::str(a.status.name()),
        "pending" => JsVal::Bool(false),
        "replaceState" => JsVal::str("active"),
        "ready" => JsVal::Object(a.ready),
        "finished" => JsVal::Object(a.finished),
        "playbackRate" => JsVal::Number(a.rate),
        "startTime" if a.status == Status::Playing && a.rate != 0. => {
            JsVal::Number(a.start - a.anchor / a.rate)
        }
        "startTime" => JsVal::Null,
        "currentTime" if a.status == Status::Idle => JsVal::Null,
        "currentTime" => JsVal::Number(a.time(rt.now_ms())),
        _ => return None,
    })
}

fn set(rt: &mut JsRuntime, id: ObjId, a: Playback) {
    let running = a.status == Status::Playing && a.rate != 0.;
    if a.status == Status::Idle {
        rt.animations.active.retain(|&n| n != id);
    } else if !rt.animations.active.contains(&id) {
        rt.animations.active.push(id);
    }
    rt.heap[id.0].kind = ObjectKind::Animation(Box::new(a));
    rt.animations.running |= running;
    invalidate(rt);
}
pub(crate) fn write(rt: &mut JsRuntime, id: ObjId, key: &str, v: &JsVal) -> Result<bool, JsVal> {
    if matches!(rt.heap[id.0].kind, ObjectKind::Effect(_)) {
        return match key {
            "pseudoElement" => {
                let pseudo = if v.is_nullish() {
                    PseudoTarget::None
                } else {
                    let raw = rt.val_to_string(v);
                    PseudoTarget::parse(&raw)
                        .ok_or_else(|| throw_dom_exception(rt, 12, "SyntaxError"))?
                };
                if let ObjectKind::Effect(e) = &mut rt.heap[id.0].kind {
                    e.pseudo = pseudo;
                }
                rt.set_prop_raw(
                    id,
                    "pseudoElement",
                    pseudo.css().map(JsVal::str).unwrap_or(JsVal::Null),
                );
                invalidate(rt);
                Ok(true)
            }
            "target" => {
                let target = if v.is_nullish() {
                    None
                } else if let JsVal::Object(oid) = *v
                    && let ObjectKind::DomNode(nid) = rt.heap[oid.0].kind
                    && rt.doc.as_element(nid).is_some()
                {
                    Some(nid)
                } else {
                    return Err(
                        rt.throw_str("TypeError: KeyframeEffect.target must be an Element or null")
                    );
                };
                if let ObjectKind::Effect(e) = &mut rt.heap[id.0].kind {
                    e.target = target;
                }
                rt.set_prop_raw(
                    id,
                    "target",
                    if target.is_some() {
                        v.clone()
                    } else {
                        JsVal::Null
                    },
                );
                invalidate(rt);
                Ok(true)
            }
            _ => Ok(false),
        };
    }
    let Some(mut a) = animation(rt, id).cloned() else {
        return Ok(false);
    };
    let now = rt.now_ms();
    match key {
        "playState" | "ready" | "finished" | "pending" | "replaceState" => return Ok(true),
        "currentTime" | "startTime" | "playbackRate" => {
            if matches!(v, JsVal::Null) && key == "currentTime" && a.status == Status::Idle {
                return Ok(true);
            }
            let n = v.to_number();
            if !n.is_finite() {
                return Err(rt.throw_str("TypeError: invalid animation time"));
            }
            let time = a.time(now);
            a.start = now;
            if key == "currentTime" {
                a.anchor = n;
                if a.status == Status::Idle {
                    a.status = Status::Paused;
                }
                if a.status == Status::Finished {
                    a.finished = rt.create_promise(PromiseState::Pending);
                    a.status = Status::Playing;
                }
            } else if key == "playbackRate" {
                a.rate = n;
                a.anchor = time;
            } else if matches!(v, JsVal::Null) {
                a.anchor = time;
                a.status = Status::Paused;
            } else {
                a.start = n;
                a.anchor = 0.;
                a.status = Status::Playing;
            }
            set(rt, id, a);
            Ok(true)
        }
        _ => Ok(false),
    }
}
fn complete(rt: &mut JsRuntime, id: ObjId, mut a: Playback, time: f64) {
    let pid = a.finished;
    a.status = Status::Finished;
    a.anchor = time;
    set(rt, id, a);
    rt.settle_promise(pid, JsVal::Object(id), false);
    rt.animations.notices.push_back((id, "finish"));
    if rt.realms.has_children() {
        rt.doc.mark_dirty();
    }
}
fn control(rt: &mut JsRuntime, t: JsVal, action: &str) -> V {
    let id = playback_id(rt, t)?;
    let mut a = animation(rt, id).unwrap().clone();
    let e = effect(rt, a.effect).unwrap();
    let end = e.timing.end();
    let now = rt.now_ms();
    let time = a.time(now);
    match action {
        "finish" => {
            if a.rate == 0. || a.rate > 0. && !end.is_finite() {
                return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
            }
            if a.status != Status::Finished {
                let boundary = if a.rate > 0. { end } else { 0. };
                complete(rt, id, a, boundary);
            }
        }
        "cancel" => {
            if a.status != Status::Idle {
                let error = throw_dom_exception(rt, 20, "AbortError");
                rt.settle_promise(a.finished, error, true);
                a.finished = rt.create_promise(PromiseState::Pending);
                a.status = Status::Idle;
                a.anchor = 0.;
                a.paused_q = None;
                set(rt, id, a);
                rt.animations.notices.push_back((id, "cancel"));
            }
        }
        "pause" => {
            if a.status != Status::Paused {
                a.paused_q = e.timeline.as_ref().map(|spec| {
                    e.target
                        .and_then(|target| crate::timeline::scroll_sample(rt, target, spec))
                        .map_or(0.0, |sample| sample.q)
                });
            }
            a.anchor = time;
            if a.status == Status::Finished {
                a.finished = rt.create_promise(PromiseState::Pending);
            }
            a.status = Status::Paused;
            set(rt, id, a);
        }
        "play" | "reverse" => {
            if action == "reverse" {
                a.rate = -a.rate;
            }
            if a.status == Status::Finished {
                a.finished = rt.create_promise(PromiseState::Pending);
            }
            a.anchor = if a.rate < 0. && (time <= 0. || time > end) {
                end
            } else if a.rate >= 0. && (time < 0. || time >= end) {
                0.
            } else {
                time
            };
            if !a.anchor.is_finite() {
                return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
            }
            a.start = now;
            a.paused_q = None;
            a.status = Status::Playing;
            set(rt, id, a);
        }
        "commit" => {
            if e.pseudo != PseudoTarget::None {
                return Err(throw_dom_exception(rt, 7, "NoModificationAllowedError"));
            }
            if let Some(target) = e.target {
                let names = e
                    .frames
                    .iter()
                    .flat_map(|f| f.values.iter().map(|p| p.0.clone()))
                    .collect::<std::collections::BTreeSet<_>>();
                let values: Vec<_> = names
                    .into_iter()
                    .map(|k| {
                        let v = declarations::resolved(rt, target, 0, &k);
                        (k, v)
                    })
                    .collect();
                for (name, v) in values {
                    if !v.is_empty() {
                        declarations::update(rt, target, &name, &v, "");
                    }
                }
            }
        }
        _ => {}
    }
    Ok(JsVal::Undefined)
}
fn get_timing(rt: &mut JsRuntime, this: JsVal, computed: bool) -> V {
    let id = effect_id(rt, this)?;
    let e = effect(rt, id).unwrap();
    let t = e.timing.clone();
    let time = e
        .owner
        .and_then(|id| animation(rt, id))
        .filter(|a| a.status != Status::Idle)
        .map(|a| a.time(rt.now_ms()));
    let o = rt.alloc_plain_obj();
    for (k, v) in [
        ("duration", t.duration),
        ("delay", t.delay),
        ("endDelay", t.end_delay),
        ("iterations", t.iterations),
        ("iterationStart", t.iteration_start),
    ] {
        rt.set_prop_raw(o, k, JsVal::Number(v));
    }
    for (k, v) in [
        ("easing", &t.easing),
        ("direction", &t.direction),
        ("fill", &t.fill),
    ] {
        rt.set_prop_raw(o, k, JsVal::str(v));
    }
    if computed {
        let sample = time.and_then(|time| t.sample(time));
        rt.set_prop_raw(o, "localTime", time.map_or(JsVal::Null, JsVal::Number));
        rt.set_prop_raw(
            o,
            "progress",
            sample.map_or(JsVal::Null, |s| JsVal::Number(s.0)),
        );
        rt.set_prop_raw(
            o,
            "currentIteration",
            sample.map_or(JsVal::Null, |s| JsVal::Number(s.1)),
        );
        rt.set_prop_raw(o, "activeDuration", JsVal::Number(t.active()));
        rt.set_prop_raw(o, "endTime", JsVal::Number(t.end()));
    }
    Ok(JsVal::Object(o))
}
fn is_connected_in_doc(doc: &ferrum_html::Document, mut cur: NodeId, doc_root: NodeId) -> bool {
    for _ in 0..=doc.nodes.len() {
        if cur == doc_root {
            return true;
        }
        let Some(parent) = doc
            .nodes
            .get(cur.0)
            .and_then(|n| n.parent)
            .or_else(|| doc.shadow(cur).map(|s| s.host))
        else {
            return false;
        };
        cur = parent;
    }
    false
}

fn all(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> V {
    let Some(n) = unwrap_dom_node(rt, &t) else {
        return Err(rt.throw_str("TypeError: invalid animation target"));
    };
    let owner_doc = rt.doc.host_including_root(n);
    if owner_doc == rt.doc.root() {
        rt.flush_layout();
    } else if let Some(realm) = rt.realms.active_realm_for_doc(owner_doc).filter(|&r| r != 0) {
        rt.flush_child_realm_layout(realm);
    }
    let is_doc = matches!(
        rt.doc.nodes.get(n.0).map(|nd| &nd.kind),
        Some(ferrum_html::NodeKind::Document)
    );
    let is_shadow = rt.doc.shadow(n).is_some();
    let sub = is_doc
        || is_shadow
        || a.first()
            .is_some_and(|x| get(rt, x, "subtree").is_ok_and(|v| v.to_bool()));
    let mut result = Vec::new();
    for &id in &rt.animations.active {
        let Some(anim) = animation(rt, id) else {
            continue;
        };
        let Some(e) = effect(rt, anim.effect) else {
            continue;
        };
        let Some(target) = e.target else { continue };
        let matches_scope = if is_doc {
            is_connected_in_doc(&rt.doc, target, n)
        } else {
            target == n || sub && rt.doc.ancestors(target).contains(&n)
        };
        if matches_scope
            && anim.status != Status::Idle
            && (anim.status != Status::Finished
                || e.timeline.is_some()
                || e.timing.sample(anim.anchor).is_some())
        {
            result.push(JsVal::Object(id));
        }
    }
    Ok(JsVal::Object(rt.alloc_array(result)))
}
impl JsRuntime {
    /// Any running Web Animation/CSS transition or mirrored effect that may
    /// rewrite computed styles after the cascade pass.
    pub fn has_active_web_animations(&self) -> bool {
        !self.animations.active.is_empty() || !self.animations.mirrored.is_empty()
    }

    /// True when at least one active animation is driven by a CSS scroll/view
    /// timeline rather than document time.
    pub(crate) fn has_scroll_driven_animations(&self) -> bool {
        self.animations.active.iter().any(|&id| {
            animation(self, id)
                .and_then(|a| effect(self, a.effect))
                .is_some_and(|e| e.timeline.is_some())
        })
    }

    /// Cheap order-independent fingerprint of scroll offsets and content sizes
    /// used to detect when scroll-driven animation sampling must refresh.
    pub(crate) fn scroll_animation_signature(&self) -> u64 {
        fn mix(h: &mut u64, v: u64) {
            *h ^= v;
            *h = h.wrapping_mul(0x100000001b3);
        }
        let mut h = 0xcbf29ce484222325u64;
        mix(&mut h, self.scroll_pos.0.to_bits() as u64);
        mix(&mut h, self.scroll_pos.1.to_bits() as u64);
        mix(&mut h, self.view.content_size.0.to_bits() as u64);
        mix(&mut h, self.view.content_size.1.to_bits() as u64);
        mix(&mut h, self.viewport_size.0.to_bits() as u64);
        mix(&mut h, self.viewport_size.1.to_bits() as u64);
        let mut ys: Vec<(usize, u32)> = self
            .view
            .offsets
            .iter()
            .map(|(&node, &value)| (node.0, value.to_bits()))
            .collect();
        ys.sort_unstable();
        mix(&mut h, ys.len() as u64);
        for (node, value) in ys {
            mix(&mut h, node as u64);
            mix(&mut h, u64::from(value));
        }
        let mut xs: Vec<(usize, u32)> = self
            .view
            .offsets_x
            .iter()
            .map(|(&node, &value)| (node.0, value.to_bits()))
            .collect();
        xs.sort_unstable();
        mix(&mut h, xs.len() as u64);
        for (node, value) in xs {
            mix(&mut h, node as u64);
            mix(&mut h, u64::from(value));
        }
        h
    }

    /// Marks CSS scroll-driven animations for resampling after a synchronous
    /// scroll offset change (programmatic scroll or wheel gesture).
    pub(crate) fn notify_scroll_changed(&mut self) {
        if self.has_scroll_driven_animations() {
            self.animations.mark_scroll_dirty();
        }
    }

    pub fn any_node_has_active_animation(&self, nodes: &HashMap<NodeId, ComputedStyle>) -> bool {
        self.animations.active.iter().any(|&id| {
            animation(self, id)
                .and_then(|a| effect(self, a.effect))
                .and_then(|e| e.target)
                .is_some_and(|t| nodes.contains_key(&t))
        }) || self
            .animations
            .mirrored
            .iter()
            .any(|m| nodes.contains_key(&m.target))
    }

    /// Active animation/transition targeting a styled node whose sampled
    /// properties can change layout geometry (not only paint output).
    pub fn has_layout_affecting_animations(
        &self,
        nodes: &HashMap<NodeId, ComputedStyle>,
    ) -> bool {
        self.animations.active.iter().any(|&id| {
            animation(self, id)
                .and_then(|a| effect(self, a.effect))
                .is_some_and(|e| {
                    if paint_only_transition(e) {
                        return false;
                    }
                    e.target.is_some_and(|t| nodes.contains_key(&t))
                        && self.effect_layout_affecting(e, e.target.unwrap())
                })
        }) || self
            .animations
            .mirrored
            .iter()
            .any(|m| nodes.contains_key(&m.target))
    }

    /// Active animations that must force a full layout rebuild because they
    /// can change box tree structure (display) or text line layout, or flip a
    /// transformed containing block on a non-leaf. Geometry-only animations
    /// (width/top/max-height) can safely use the incremental layout update.
    pub fn has_full_layout_animations(&self, nodes: &HashMap<NodeId, ComputedStyle>) -> bool {
        self.animations.active.iter().any(|&id| {
            animation(self, id)
                .and_then(|a| effect(self, a.effect))
                .is_some_and(|e| {
                    if paint_only_transition(e) {
                        return false;
                    }
                    e.target.is_some_and(|t| nodes.contains_key(&t))
                        && self.effect_requires_full_layout_animation(e, e.target.unwrap())
                })
        }) || self
            .animations
            .mirrored
            .iter()
            .any(|m| nodes.contains_key(&m.target))
    }

    /// Active animations that can change font metrics and therefore require
    /// re-resolving `line-height: normal`.
    pub fn animations_affect_font_metrics(&self) -> bool {
        if !self.animations.mirrored.is_empty() {
            return true;
        }
        let font_prop = |name: &str| {
            let name = name.strip_prefix("-webkit-").unwrap_or(name);
            matches!(
                name,
                "all"
                    | "font"
                    | "font-size"
                    | "font-family"
                    | "font-weight"
                    | "font-style"
                    | "font-variant"
                    | "line-height"
            )
        };
        self.animations.active.iter().any(|&id| {
            animation(self, id)
                .and_then(|a| effect(self, a.effect))
                .is_some_and(|e| {
                    if let Some((key, _, _)) = &e.transition {
                        return font_prop(key);
                    }
                    e.frames.iter().any(|f| {
                        f.values.iter().any(|(k, _)| font_prop(k))
                    })
                })
        })
    }

    fn target_has_flat_children(&self, target: NodeId) -> bool {
        self.doc
            .nodes
            .get(target.0)
            .is_some_and(|n| n.first_child.is_some())
            || self.doc.shadow_root(target).is_some()
    }

    fn effect_layout_affecting(&self, e: &Effect, target: NodeId) -> bool {
        if effect_animates_display(e) {
            return true;
        }
        let affects = |name: &str| -> bool {
            let name = name.strip_prefix("-webkit-").unwrap_or(name);
            if is_transform_property(name) {
                // Only transform-like properties inspect the target's
                // children; keep the common paint-only transition fast.
                self.target_has_flat_children(target)
            } else {
                !is_paint_only_property(name)
            }
        };
        if let Some((key, _, _)) = &e.transition
            && affects(key)
        {
            return true;
        }
        // Keyframes normally exist only on the non-transition path; if a
        // caller attaches both, every property they animate must be checked.
        e.frames
            .iter()
            .any(|f| f.values.iter().any(|(key, _)| affects(key)))
    }

    fn effect_requires_full_layout_animation(&self, e: &Effect, target: NodeId) -> bool {
        if effect_animates_display(e) {
            return true;
        }
        let full_with_children = |name: &str, has_children: bool| -> bool {
            let name = name.strip_prefix("-webkit-").unwrap_or(name);
            (is_transform_property(name) && has_children)
                || matches!(
                    name,
                    "all"
                        | "font-size"
                        | "font-family"
                        | "font-weight"
                        | "font-style"
                        | "font-variant"
                        | "line-height"
                        | "letter-spacing"
                        | "word-spacing"
                        | "white-space"
                        | "content"
                        | "container-type"
                        | "container-name"
                )
        };
        if let Some((key, _, _)) = &e.transition {
            let name = key.strip_prefix("-webkit-").unwrap_or(key);
            let children = is_transform_property(name) && self.target_has_flat_children(target);
            if full_with_children(name, children) {
                return true;
            }
        }
        if e.frames.is_empty() {
            return false;
        }
        let children = self.target_has_flat_children(target);
        e.frames.iter().any(|f| {
            f.values
                .iter()
                .any(|(key, _)| full_with_children(key, children))
        })
    }

    /// Reconciles and samples CSS animations/transitions ONLY for `delta` nodes in
    /// O(|delta| + |active|) time without running a full-document `sample_animations`.
    /// Returns `false` if any active or newly started effect touches `display`.
    pub fn sample_animations_for_nodes(
        &mut self,
        base_styles: &HashMap<NodeId, ComputedStyle>,
        delta: &mut HashMap<NodeId, ComputedStyle>,
        sheets: &[std::rc::Rc<ferrum_css::Stylesheet>],
    ) -> bool {
        if !css::sync_nodes(self, base_styles, delta, sheets) {
            return false;
        }
        let mut active_nodes: HashSet<NodeId> = HashSet::new();
        for &id in &self.animations.active {
            if let Some(e) = animation(self, id).and_then(|a| effect(self, a.effect)) {
                if effect_animates_display(e) {
                    return false;
                }
                if let Some(n) = e.target {
                    active_nodes.insert(n);
                }
            }
        }
        // Prune inactive `underlying` entries ONLY for nodes in `delta` (whose fresh
        // unanimated cascade style is already in `delta`); retain non-`delta` entries
        // so recently stopped or cancelled animations on other nodes still emit their
        // restoring unanimated sample on the next `animation_samples()` pass.
        self.animations
            .underlying
            .retain(|n, _| !delta.contains_key(n) || active_nodes.contains(n));
        for &n in &active_nodes {
            if let Some(st) = delta.get(&n) {
                self.animations.underlying.insert(n, st.clone());
            } else if !self.animations.underlying.contains_key(&n)
                && let Some(st) = base_styles.get(&n)
            {
                self.animations.underlying.insert(n, st.clone());
            }
        }
        let delta_keys: Vec<NodeId> = delta.keys().copied().collect();
        for n in delta_keys {
            let Some(pre_disp) = delta.get(&n).map(|s| s.display) else {
                continue;
            };
            self.apply_effects_for_node(n, delta);
            if !self.animations.mirrored.is_empty() {
                let sub: Vec<MirroredAnimation> = self
                    .animations
                    .mirrored
                    .iter()
                    .filter(|m| m.target == n)
                    .cloned()
                    .collect();
                if !sub.is_empty() {
                    apply_mirrored_list(&sub, self.viewport_size, delta);
                }
            }
            if delta.get(&n).is_some_and(|s| s.display != pre_disp) {
                return false;
            }
        }
        // Recompute `self.animations.compositable` across active animations.
        let mut compositable = true;
        let time = self.now_ms();
        for &id in &self.animations.active {
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            let Some((progress, _)) = effect_progress(self, anim, e, time) else {
                continue;
            };
            let Some(host_style) = e.target.and_then(|n| {
                delta
                    .get(&n)
                    .or_else(|| self.animations.underlying.get(&n))
                    .or_else(|| base_styles.get(&n))
            }) else {
                continue;
            };
            if e.pseudo != PseudoTarget::None && !pseudo_has_layout_box(host_style, e.pseudo) {
                compositable = false;
                break;
            }
            let Some(style) = e.pseudo.style(host_style) else {
                continue;
            };
            let ctx = UnitContext {
                font_size: style.font_size,
                viewport_w: self.viewport_size.0,
                viewport_h: self.viewport_size.1,
                ..Default::default()
            };
            if let Some((key, _, _)) = &e.transition {
                compositable &= is_paint_only_property(key);
            } else {
                for (key, _) in ferrum_css::motion::sample(
                    &e.frames,
                    progress,
                    style,
                    ctx,
                    e.interval_easing.as_deref(),
                ) {
                    compositable &= is_paint_only_property(&key);
                }
            }
            if !compositable {
                break;
            }
        }
        self.animations.compositable = compositable;
        true
    }

    pub fn sample_animations(
        &mut self,
        styles: &mut HashMap<NodeId, ComputedStyle>,
        sheets: &[std::rc::Rc<ferrum_css::Stylesheet>],
    ) {
        // Nothing can be active and no computed style declares motion rules:
        // reconciliation and sampling would be a no-op O(N) scan.
        if self.animations.active.is_empty()
            && self.animations.mirrored.is_empty()
            && self.animations.css.is_empty()
            && self.view.cascade.summary_valid()
            && !self.view.cascade.has_motion()
        {
            self.animations.underlying.clear();
            self.animations.compositable = true;
            return;
        }
        css::sync(self, styles, sheets);
        let mut underlying = HashMap::new();
        let mut pre_displays: HashMap<NodeId, ferrum_css::Display> = HashMap::new();
        for &id in &self.animations.active {
            if let Some(n) = animation(self, id)
                .and_then(|a| effect(self, a.effect))
                .and_then(|e| e.target)
                && let Some(style) = styles.get(&n)
            {
                pre_displays.entry(n).or_insert(style.display);
                underlying.entry(n).or_insert_with(|| style.clone());
            }
        }
        for anim in &self.animations.mirrored {
            if let Some(style) = styles.get(&anim.target) {
                pre_displays.entry(anim.target).or_insert(style.display);
            }
        }
        self.animations.underlying = underlying;
        self.animations.compositable = self.apply_effects_inner(styles, true);
        if !self.animations.mirrored.is_empty() {
            apply_mirrored_list(&self.animations.mirrored, self.viewport_size, styles);
        }
        // Whenever an active animation/transition changes `display`, re-run CSS Display 3 §2.7
        // box adjustments on the target itself and recompute descendant styles whenever the
        // container's descendant-normalization context changed (e.g. `none -> block`,
        // `flex -> block`, `block -> flex`, `ruby -> block`, `contents <-> block`).
        let mut display_changed: Vec<(NodeId, ferrum_css::Display)> = pre_displays
            .into_iter()
            .filter(|&(n, old_d)| styles.get(&n).is_some_and(|s| s.display != old_d))
            .collect();
        if !display_changed.is_empty() {
            self.animations.compositable = false;
            display_changed.sort_by_key(|&(n, _)| flat_depth_of(&self.doc, n));
            let vp = ferrum_css::MediaViewport {
                width: self.viewport_size.0,
                height: self.viewport_size.1,
                dark_mode: self.dark_mode,
                reduced_motion: self.reduced_motion,
            };
            // Collect all active animation targets directly from `self.animations.active`
            // (including descendants that lacked styles prior to subtree materialization when
            // a `display: none` ancestor is revealed by a display animation).
            let mut active_targets: Vec<NodeId> = Vec::new();
            let mut seen_targets = std::collections::HashSet::new();
            for &id in &self.animations.active {
                if let Some(target) = animation(self, id)
                    .and_then(|a| effect(self, a.effect))
                    .and_then(|e| e.target)
                    && seen_targets.insert(target)
                {
                    active_targets.push(target);
                }
            }
            active_targets.sort_by_key(|&n| flat_depth_of(&self.doc, n));

            let mut queue: std::collections::VecDeque<(NodeId, ferrum_css::Display)> =
                display_changed.into_iter().collect();
            let mut expanded: HashMap<NodeId, ferrum_css::Display> = HashMap::new();
            while let Some((n, old_disp)) = queue.pop_front() {
                let doc_root = self.doc.tree_root(n);
                ferrum_css::style::adjust_box_for_node(&self.doc, doc_root, n, vp, styles);
                let new_disp = styles
                    .get(&n)
                    .map_or(ferrum_css::Display::None, |s| s.display);
                if display_subtree_context_changed(old_disp, new_disp)
                    && expanded.insert(n, new_disp) != Some(new_disp)
                {
                    ferrum_css::style::compute_subtree_styles(
                        &self.doc,
                        doc_root,
                        n,
                        sheets.iter().map(|s| s.as_ref()),
                        vp,
                        &self.view.sources.interaction,
                        styles,
                    );
                    // Reconcile CSS animations and transitions for descendants inside
                    // the freshly materialized subtree (preserving running tracks during
                    // discrete display exits and starting/stopping newly visible tracks).
                    css::sync_subtree(self, n, styles, sheets);
                    active_targets.clear();
                    seen_targets.clear();
                    for &id in &self.animations.active {
                        if let Some(target) = animation(self, id)
                            .and_then(|a| effect(self, a.effect))
                            .and_then(|e| e.target)
                            && seen_targets.insert(target)
                        {
                            active_targets.push(target);
                        }
                    }
                    active_targets.sort_by_key(|&t| flat_depth_of(&self.doc, t));
                    // Sample active animations targeting descendants inside the recomputed
                    // subtree, including newly materialized descendants of revealed parents.
                    for &desc in &active_targets {
                        if desc != n
                            && is_flat_descendant_of(&self.doc, n, desc)
                            && let Some(fresh) = styles.get(&desc).cloned()
                        {
                            let desc_old_disp = fresh.display;
                            self.animations.underlying.insert(desc, fresh);
                            self.apply_effects_for_node(desc, styles);
                            ferrum_css::style::adjust_box_for_node(
                                &self.doc,
                                self.doc.tree_root(desc),
                                desc,
                                vp,
                                styles,
                            );
                            let desc_new_disp = styles
                                .get(&desc)
                                .map_or(ferrum_css::Display::None, |s| s.display);
                            if desc_new_disp != desc_old_disp
                                && display_subtree_context_changed(desc_old_disp, desc_new_disp)
                            {
                                queue.push_back((desc, desc_old_disp));
                            }
                        }
                    }
                    if !self.animations.mirrored.is_empty() {
                        let sub_mirrored: Vec<MirroredAnimation> = self
                            .animations
                            .mirrored
                            .iter()
                            .filter(|m| m.target != n && is_flat_descendant_of(&self.doc, n, m.target))
                            .cloned()
                            .collect();
                        if !sub_mirrored.is_empty() {
                            let pre_mirror: Vec<(NodeId, ferrum_css::Display)> = sub_mirrored
                                .iter()
                                .filter_map(|m| styles.get(&m.target).map(|s| (m.target, s.display)))
                                .collect();
                            apply_mirrored_list(&sub_mirrored, self.viewport_size, styles);
                            for (target, m_old_disp) in pre_mirror {
                                ferrum_css::style::adjust_box_for_node(
                                    &self.doc,
                                    self.doc.tree_root(target),
                                    target,
                                    vp,
                                    styles,
                                );
                                let m_new_disp = styles
                                    .get(&target)
                                    .map_or(ferrum_css::Display::None, |s| s.display);
                                if m_new_disp != m_old_disp
                                    && display_subtree_context_changed(m_old_disp, m_new_disp)
                                {
                                    queue.push_back((target, m_old_disp));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    /// Installs remapped child-realm Web Animation samples on a visual mirror's runtime.
    pub fn set_mirrored_animations(&mut self, animations: Vec<MirroredAnimation>) {
        self.animations.mirrored = animations;
    }
    /// Snapshots CSS animation/transition playback tracks and prior computed styles
    /// from an existing visual mirror `JsRuntime`, keyed by live `NodeId`.
    pub fn snapshot_mirror_css_animations(
        &self,
        mirror_to_live: &HashMap<NodeId, NodeId>,
    ) -> PreservedMirrorCssState {
        let tracks = self.animations.css.snapshot(self, mirror_to_live);
        let mut prev_styles = HashMap::with_capacity(self.view.styles.len());
        for (&mirror_id, style) in self.view.styles.iter() {
            if let Some(&live_id) = mirror_to_live.get(&mirror_id) {
                prev_styles.insert(live_id, style.clone());
            }
        }
        let mut pending_notices = Vec::with_capacity(self.animations.css.pending_mirror_notices.len());
        for notice in &self.animations.css.pending_mirror_notices {
            if let Some(&live_id) = mirror_to_live.get(&notice.node) {
                pending_notices.push(CssAnimationNotice {
                    node: live_id,
                    ..notice.clone()
                });
            }
        }
        PreservedMirrorCssState {
            start_instant: self.start_instant,
            tracks,
            prev_styles,
            pending_notices,
        }
    }
    /// Restores preserved CSS animation/transition playback tracks and prior computed
    /// styles onto a freshly installed visual mirror `JsRuntime`, remapping them from
    /// live `NodeId`s to the new mirror `NodeId`s.
    pub fn restore_mirror_css_animations(
        &mut self,
        state: PreservedMirrorCssState,
        mirror_to_live: &HashMap<NodeId, NodeId>,
    ) {
        self.start_instant = state.start_instant;
        let live_to_mirror: HashMap<NodeId, NodeId> = mirror_to_live
            .iter()
            .map(|(&mirror, &live)| (live, mirror))
            .collect();
        if !state.prev_styles.is_empty() {
            let mut remapped = HashMap::with_capacity(state.prev_styles.len());
            for (live_id, style) in state.prev_styles {
                if let Some(&mirror_id) = live_to_mirror.get(&live_id) {
                    remapped.insert(mirror_id, style);
                }
            }
            self.view.styles = std::rc::Rc::new(remapped);
        }
        if !state.tracks.is_empty() {
            let mut tracks = std::mem::take(&mut self.animations.css);
            tracks.restore(self, state.tracks, &live_to_mirror);
            self.animations.css = tracks;
        }
        for notice in state.pending_notices {
            if let Some(&mirror_id) = live_to_mirror.get(&notice.node)
                && self.animations.css.pending_mirror_notices.len() < 4096
            {
                self.animations
                    .css
                    .pending_mirror_notices
                    .push(CssAnimationNotice {
                        node: mirror_id,
                        ..notice
                    });
            }
        }
    }
    /// Drains queued CSS animation/transition lifecycle notices produced by a
    /// scriptless visual mirror so the host can forward them to live child nodes.
    pub fn take_mirror_css_animation_notices(&mut self) -> Vec<CssAnimationNotice> {
        std::mem::take(&mut self.animations.css.pending_mirror_notices)
    }
    /// Dispatches a remapped CSS animation/transition lifecycle event on `live_node`
    /// inside its owning active child realm.
    pub fn dispatch_css_animation_notice(
        &mut self,
        realm: u16,
        live_node: NodeId,
        notice: CssAnimationNotice,
    ) {
        if realm != 0 && !self.realms.is_active(realm) {
            return;
        }
        if !crate::realms::is_connected_in_active_doc(self, live_node) {
            return;
        }
        self.with_realm(realm, |rt| {
            let ev = events::create(rt, notice.kind, true);
            let attr = if notice.kind.starts_with("animation") {
                "animationName"
            } else {
                "propertyName"
            };
            rt.set_prop_raw(ev, attr, JsVal::str(notice.name));
            rt.set_prop_raw(ev, "elapsedTime", JsVal::Number(notice.seconds));
            rt.set_prop_raw(ev, "pseudoElement", JsVal::str(notice.pseudo));
            rt.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
            events::dispatch_dom(rt, Some(live_node), ev);
            rt.drain_microtasks();
        });
    }
    /// Collects currently active/forwards Web Animation samples targeting nodes inside
    /// `sub_doc`, remapped through `mirror_to_live` to the mirror document's `NodeId`s.
    pub(crate) fn collect_mirrored_animations(
        &self,
        sub_doc: NodeId,
        mirror_to_live: &HashMap<NodeId, NodeId>,
    ) -> Vec<MirroredAnimation> {
        if self.animations.active.is_empty() {
            return Vec::new();
        }
        let live_to_mirror: HashMap<NodeId, NodeId> = mirror_to_live
            .iter()
            .map(|(&mirror, &live)| (live, mirror))
            .collect();
        let now = self.now_ms();
        let mut out = Vec::new();
        for &id in &self.animations.active {
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            let Some(live_target) = e.target else {
                continue;
            };
            if self
                .doc
                .nodes
                .get(live_target.0)
                .is_none_or(|n| n.owner_doc != sub_doc)
            {
                continue;
            }
            let Some(&mirror_target) = live_to_mirror.get(&live_target) else {
                continue;
            };
            let Some((progress, _)) = effect_progress(self, anim, e, now) else {
                continue;
            };
            out.push(MirroredAnimation {
                target: mirror_target,
                pseudo: e.pseudo,
                frames: e.frames.clone(),
                transition: e.transition.clone(),
                interval_easing: e.interval_easing.clone(),
                progress,
            });
        }
        out
    }
    /// Returns a deterministic fingerprint of active/forwards Web Animation samples
    /// targeting `sub_doc` so visual mirrors invalidate whenever child animations advance.
    pub(crate) fn child_animation_hash(&self, sub_doc: NodeId) -> u64 {
        if self.animations.active.is_empty() {
            return 0;
        }
        let now = self.now_ms();
        let mut h: u64 = 0;
        for &id in &self.animations.active {
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            let Some(target) = e.target else {
                continue;
            };
            if self
                .doc
                .nodes
                .get(target.0)
                .is_none_or(|n| n.owner_doc != sub_doc)
            {
                continue;
            }
            let Some((progress, _)) = effect_progress(self, anim, e, now) else {
                continue;
            };
            let q = (progress * 10_000.0).round() as i64 as u64;
            h = h.rotate_left(9)
                ^ ((target.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ ((e.pseudo as u64 + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9))
                ^ q.wrapping_mul(0x94d0_49bb_1331_11eb);
        }
        h
    }
    pub(crate) fn apply_mirrored_effects_for(
        animations: &[MirroredAnimation],
        viewport_size: (f32, f32),
        styles: &mut HashMap<NodeId, ComputedStyle>,
    ) {
        apply_mirrored_list(animations, viewport_size, styles);
    }
    pub fn animation_changed(&self) -> bool {
        self.animations.dirty
    }
    pub(crate) fn has_active_animation_targets(&self) -> bool {
        !self.animations.active.is_empty()
    }
    pub(crate) fn has_culled_animations(&self) -> bool {
        !self.animations.culled.is_empty()
    }
    pub fn acknowledge_animation(&mut self) {
        self.animations.dirty = false;
    }
    /// Resample properties which can reuse existing line breaks, containing
    /// blocks and resources. Other effects need the full layout pipeline.
    pub fn animation_sample(&self) -> Option<(HashMap<NodeId, ComputedStyle>,bool)> {
        self.animation_sample_inner(false)
    }

    pub(crate) fn animation_sample_including_culled(&self) -> Option<(HashMap<NodeId, ComputedStyle>, bool)> {
        self.animation_sample_inner(true)
    }

    fn animation_sample_inner(&self, include_culled: bool) -> Option<(HashMap<NodeId, ComputedStyle>, bool)> {
        // If an effect was just added to a rendered node, or any active effect
        // animates `display` (which can alter descendant box blockification /
        // visibility), fall back to the full cascade + `sample_animations` pass.
        for &id in &self.animations.active {
            if let Some(e) = animation(self, id).and_then(|a| effect(self, a.effect)) {
                if effect_animates_display(e) {
                    return None;
                }
                if let Some(n) = e.target
                    && self.view.styles.contains_key(&n)
                    && !self.animations.underlying.contains_key(&n)
                {
                    return None;
                }
            }
        }
        let mut samples = if include_culled || self.animations.culled.is_empty() {
            self.animations.underlying.clone()
        } else {
            let mut active_visible: HashSet<NodeId> = HashSet::new();
            let mut active_any: HashSet<NodeId> = HashSet::new();
            for &id in &self.animations.active {
                if let Some(n) = animation(self, id)
                    .and_then(|a| effect(self, a.effect))
                    .and_then(|e| e.target)
                {
                    active_any.insert(n);
                    if !self.animations.culled.contains(&id) {
                        active_visible.insert(n);
                    }
                }
            }
            let mut out = HashMap::with_capacity(active_visible.len());
            for (&n, st) in &self.animations.underlying {
                // Skip nodes whose ONLY active animations are culled offscreen/hidden;
                // retain nodes with visible animations or recently stopped animations.
                if active_visible.contains(&n) || !active_any.contains(&n) {
                    out.insert(n, st.clone());
                }
            }
            out
        };
        let mut paint_only = self.apply_effects_inner(&mut samples, include_culled)
            && self.animations.compositable;
        if samples.iter().any(|(id, st)| {
            self.view
                .styles
                .get(id)
                .is_some_and(|old| old.display != st.display)
        }) {
            return None;
        }
        if paint_only
            && samples.iter().any(|(id, st)| {
                self.view.styles.get(id).is_none_or(|old| {
                    let is_leaf = self
                        .doc
                        .nodes
                        .get(id.0)
                        .is_some_and(|n| n.first_child.is_none())
                        && self.doc.shadow_root(*id).is_none();
                    let pseudo_filter_changed = old
                        .before_block
                        .as_deref()
                        .map(|p| p.filters.is_some())
                        != st.before_block.as_deref().map(|p| p.filters.is_some())
                        || old.after_block.as_deref().map(|p| p.filters.is_some())
                            != st.after_block.as_deref().map(|p| p.filters.is_some());
                    (!is_leaf && old.transforms.active() != st.transforms.active())
                        || old.filters.is_some() != st.filters.is_some()
                        || pseudo_filter_changed
                })
            })
        {
            paint_only = false;
        }
        Some((samples,paint_only))
    }
    pub(crate) fn needs_transform_sync_for(&self, target: Option<NodeId>) -> bool {
        if self.animations.active.is_empty() {
            return false;
        }
        if !self.animations.dirty && self.animations.culled.is_empty() {
            return false;
        }
        let mut transform_targets = Vec::new();
        for &id in &self.animations.active {
            if !self.animations.dirty && !self.animations.culled.contains(&id) {
                continue;
            }
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            if let Some(node) = e.target
                && e.pseudo == PseudoTarget::None
                && effect_animates_transform(e)
            {
                transform_targets.push(node);
            }
        }
        if transform_targets.is_empty() {
            return false;
        }
        let Some(mut cur) = target else {
            return true;
        };
        for _ in 0..self.doc.nodes.len() {
            if transform_targets.contains(&cur) {
                return true;
            }
            let Some(parent) = self
                .doc
                .assigned_slot(cur)
                .or(self.doc.nodes[cur.0].parent)
                .or_else(|| self.doc.shadow(cur).map(|root| root.host))
            else {
                break;
            };
            cur = parent;
        }
        false
    }

    pub(crate) fn has_stale_display_animation(&self) -> bool {
        self.has_stale_display_animation_matching(None)
    }

    pub(crate) fn has_stale_display_animation_on_ancestor(&self, node: NodeId) -> bool {
        self.has_stale_display_animation_matching(Some(node))
    }

    fn has_stale_display_animation_matching(&self, descendant: Option<NodeId>) -> bool {
        if self.animations.active.is_empty() {
            return false;
        }
        for &id in &self.animations.active {
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            if e.pseudo != PseudoTarget::None || !effect_animates_display(e) {
                continue;
            }
            let Some(n) = e.target else {
                continue;
            };
            if let Some(desc) = descendant
                && !is_flat_descendant_of(&self.doc, n, desc)
            {
                continue;
            }
            let Some(sampled) = self.sample_node_animation(n) else {
                return true;
            };
            let cur = self.view.styles.get(&n).map(|s| s.display);
            match (cur, descendant) {
                (Some(old_d), Some(_)) => {
                    if display_subtree_context_changed(old_d, sampled.display) {
                        return true;
                    }
                }
                (Some(old_d), None) => {
                    if old_d != sampled.display {
                        return true;
                    }
                }
                (None, _) => return true,
            }
        }
        false
    }

    pub(crate) fn sample_node_animation(&self, node: NodeId) -> Option<ComputedStyle> {
        self.sample_node_animation_inner(node, 0, false)
    }

    pub(crate) fn sample_node_animation_for_pseudo(
        &self,
        node: NodeId,
        pseudo: i8,
    ) -> Option<ComputedStyle> {
        self.sample_node_animation_inner(node, pseudo, true)
    }

    fn sample_node_animation_inner(
        &self,
        node: NodeId,
        pseudo: i8,
        require_match: bool,
    ) -> Option<ComputedStyle> {
        let base = self
            .animations
            .underlying
            .get(&node)
            .or_else(|| self.view.styles.get(&node))?;
        let want_pseudo = match pseudo {
            -1 => PseudoTarget::Before,
            1 => PseudoTarget::After,
            _ => PseudoTarget::None,
        };
        let mut style = base.clone();
        let mut matched = false;
        let time = self.now_ms();
        self.animations.sample_time_ms.set(Some(time));
        for &id in &self.animations.active {
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            if e.target != Some(node) || e.pseudo != want_pseudo {
                continue;
            }
            let Some((progress, _)) = effect_progress(self, anim, e, time) else {
                continue;
            };
            matched = true;
            let Some(dst) = want_pseudo.style_mut(&mut style) else {
                continue;
            };
            let root_fs = self
                .doc
                .document_element()
                .and_then(|id| self.view.styles.get(&id))
                .map_or(16.0, |s| s.font_size.max(1.0));
            let ctx = UnitContext {
                font_size: dst.font_size,
                root_font_size: root_fs,
                viewport_w: self.viewport_size.0,
                viewport_h: self.viewport_size.1,
                ..Default::default()
            };
            let resolver = |name: &str, raw: &str, uctx: UnitContext| {
                self.resolve_registered_custom(name, raw, uctx)
            };
            let sampled = if let Some((key, from, to)) = &e.transition {
                vec![(
                    key.clone(),
                    from.clone().interpolate(to.clone(), progress as f32),
                )]
            } else {
                ferrum_css::motion::sample_with_registry(
                    &e.frames,
                    progress,
                    dst,
                    ctx,
                    e.interval_easing.as_deref(),
                    Some(&resolver),
                )
            };
            let mut custom_ov = Vec::new();
            let mut non_custom = Vec::new();
            for (key, val) in sampled {
                if key.starts_with("--") {
                    if let ferrum_css::motion::Value::Custom(ref text) = val {
                        custom_ov.push((key.clone(), text.clone()));
                    }
                    val.apply(&key, dst);
                } else {
                    non_custom.push((key, val));
                }
            }
            if want_pseudo == PseudoTarget::None
                && !custom_ov.is_empty()
                && Self::custom_deps_hit(dst, &custom_ov)
            {
                let parent_style = self
                    .doc
                    .nodes
                    .get(node.0)
                    .and_then(|n| n.parent)
                    .and_then(|p| self.view.styles.get(&p))
                    .cloned()
                    .unwrap_or_default();
                let vp = ferrum_css::MediaViewport {
                    width: self.viewport_size.0,
                    height: self.viewport_size.1,
                    dark_mode: self.dark_mode,
                    reduced_motion: self.reduced_motion,
                };
                *dst = self.view.cascade.recompute_with_custom_props(
                    &self.doc,
                    node,
                    &parent_style,
                    root_fs,
                    vp,
                    &custom_ov,
                );
            }
            for (key, val) in non_custom {
                val.apply(&key, dst);
            }
        }
        if require_match && !matched {
            return None;
        }
        if want_pseudo == PseudoTarget::None && style.display != base.display {
            let vp = ferrum_css::MediaViewport {
                width: self.viewport_size.0,
                height: self.viewport_size.1,
                dark_mode: self.dark_mode,
                reduced_motion: self.reduced_motion,
            };
            ferrum_css::style::adjust_box_style(
                &self.doc,
                self.doc.tree_root(node),
                node,
                vp,
                &self.view.styles,
                &mut style,
            );
        }
        Some(style)
    }

    fn resolve_registered_custom(
        &self,
        name: &str,
        raw: &str,
        ctx: UnitContext,
    ) -> Option<(String, ferrum_css::motion::CustomInterp)> {
        use ferrum_css::motion::CustomInterp;
        let doc_root = self.current_doc_root();
        let reg = self
            .doc
            .css_property_registry
            .get(&doc_root)
            .and_then(|map| map.get(name))
            .cloned()
            .or_else(|| self.view.cascade.registered_property(name));
        match reg {
            Some(reg) if reg.syntax.trim() == "<integer>" => {
                ferrum_css::registered::compute_value(&reg.syntax, raw, ctx)
                    .map(|val| (val, CustomInterp::Integer))
            }
            Some(reg) if reg.syntax.trim() != "*" => {
                ferrum_css::registered::compute_value(&reg.syntax, raw, ctx)
                    .map(|val| (val, CustomInterp::Continuous))
            }
            _ => Some((raw.to_owned(), CustomInterp::Discrete)),
        }
    }

    fn custom_prop_inherits(&self, name: &str) -> bool {
        let doc_root = self.current_doc_root();
        let reg = self
            .doc
            .css_property_registry
            .get(&doc_root)
            .and_then(|map| map.get(name))
            .cloned()
            .or_else(|| self.view.cascade.registered_property(name));
        reg.is_none_or(|reg| reg.inherits)
    }

    fn custom_deps_hit(style: &ComputedStyle, overrides: &[(String, String)]) -> bool {
        let Some(deps) = style.var_deps.as_deref() else {
            return false;
        };
        overrides.iter().any(|(name, _)| {
            let h = ferrum_css::variables::name_hash(name);
            deps.binary_search(&h).is_ok()
        })
    }

    fn node_depth(&self, node: NodeId) -> usize {
        let mut depth = 0usize;
        let mut cur = self.doc.nodes.get(node.0).and_then(|n| n.parent);
        while let Some(p) = cur {
            depth += 1;
            if depth >= 512 {
                break;
            }
            cur = self.doc.nodes.get(p.0).and_then(|n| n.parent);
        }
        depth
    }

    fn apply_effects_for_node(&self, target: NodeId, styles: &mut HashMap<NodeId, ComputedStyle>) {
        let time = self.now_ms();
        self.animations.sample_time_ms.set(Some(time));
        let root_fs = self
            .doc
            .document_element()
            .and_then(|id| styles.get(&id))
            .map_or(16.0, |s| s.font_size.max(1.0));
        let vp = ferrum_css::MediaViewport {
            width: self.viewport_size.0,
            height: self.viewport_size.1,
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let resolver = |name: &str, raw: &str, uctx: UnitContext| {
            self.resolve_registered_custom(name, raw, uctx)
        };
        let mut custom_ov: Vec<(String, String)> = Vec::new();
        let mut deferred_non_custom: Vec<(PseudoTarget, String, ferrum_css::motion::Value)> = Vec::new();
        for &id in &self.animations.active {
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            if e.target != Some(target) {
                continue;
            }
            let Some((progress, _)) = effect_progress(self, anim, e, time) else {
                continue;
            };
            let Some(host_style) = styles.get_mut(&target) else {
                continue;
            };
            let Some(style) = e.pseudo.style_mut(host_style) else {
                continue;
            };
            let ctx = UnitContext {
                font_size: style.font_size,
                root_font_size: root_fs,
                viewport_w: self.viewport_size.0,
                viewport_h: self.viewport_size.1,
                ..Default::default()
            };
            let sampled = if let Some((key, from, to)) = &e.transition {
                vec![(
                    key.clone(),
                    from.clone().interpolate(to.clone(), progress as f32),
                )]
            } else {
                ferrum_css::motion::sample_with_registry(
                    &e.frames,
                    progress,
                    style,
                    ctx,
                    e.interval_easing.as_deref(),
                    Some(&resolver),
                )
            };
            for (key, val) in sampled {
                if key.starts_with("--") {
                    if e.pseudo == PseudoTarget::None
                        && let ferrum_css::motion::Value::Custom(ref text) = val
                    {
                        custom_ov.push((key.clone(), text.clone()));
                    }
                    val.apply(&key, style);
                } else {
                    deferred_non_custom.push((e.pseudo, key, val));
                }
            }
        }
        if !custom_ov.is_empty()
            && styles
                .get(&target)
                .is_some_and(|st| Self::custom_deps_hit(st, &custom_ov))
        {
            let parent_style = self
                .doc
                .nodes
                .get(target.0)
                .and_then(|n| n.parent)
                .and_then(|p| styles.get(&p))
                .cloned()
                .unwrap_or_default();
            let recomputed = self.view.cascade.recompute_with_custom_props(
                &self.doc,
                target,
                &parent_style,
                root_fs,
                vp,
                &custom_ov,
            );
            styles.insert(target, recomputed);
        }
        if let Some(host_style) = styles.get_mut(&target) {
            for (pseudo, key, val) in deferred_non_custom {
                if let Some(style) = pseudo.style_mut(host_style) {
                    val.apply(&key, style);
                }
            }
        }
    }

    fn apply_effects_inner(
        &self,
        styles: &mut HashMap<NodeId, ComputedStyle>,
        include_culled: bool,
    ) -> bool {
        let mut layers = true;
        let time = self.now_ms();
        self.animations.sample_time_ms.set(Some(time));
        let root_fs = self
            .doc
            .document_element()
            .and_then(|id| styles.get(&id))
            .map_or(16.0, |s| s.font_size.max(1.0));
        let vp = ferrum_css::MediaViewport {
            width: self.viewport_size.0,
            height: self.viewport_size.1,
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let resolver = |name: &str, raw: &str, uctx: UnitContext| {
            self.resolve_registered_custom(name, raw, uctx)
        };
        // Pass 1: sample custom properties (resolving registered syntax values
        // against each element's font context) and record own overrides.
        let mut node_overrides: HashMap<NodeId, Vec<(String, String)>> = HashMap::new();
        let mut orig_custom: HashMap<NodeId, ferrum_css::variables::CustomProperties> =
            HashMap::new();
        let mut non_custom: Vec<(NodeId, PseudoTarget, String, ferrum_css::motion::Value)> =
            Vec::new();
        for &id in &self.animations.active {
            if !include_culled && self.animations.culled.contains(&id) {
                continue;
            }
            let Some(anim) = animation(self, id) else {
                continue;
            };
            let Some(e) = effect(self, anim.effect) else {
                continue;
            };
            let Some((progress, _)) = effect_progress(self, anim, e, time) else {
                continue;
            };
            let Some(target) = e.target else {
                continue;
            };
            let Some(host_style) = styles.get_mut(&target) else {
                // Detached and non-rendered targets have no layout to invalidate.
                continue;
            };
            if e.pseudo != PseudoTarget::None && !pseudo_has_layout_box(host_style, e.pseudo) {
                layers = false;
            }
            let Some(style) = e.pseudo.style_mut(host_style) else {
                continue;
            };
            let ctx = UnitContext {
                font_size: style.font_size,
                root_font_size: root_fs,
                viewport_w: self.viewport_size.0,
                viewport_h: self.viewport_size.1,
                ..Default::default()
            };
            let sampled = if let Some((key, from, to)) = &e.transition {
                vec![(
                    key.clone(),
                    from.clone().interpolate(to.clone(), progress as f32),
                )]
            } else {
                ferrum_css::motion::sample_with_registry(
                    &e.frames,
                    progress,
                    style,
                    ctx,
                    e.interval_easing.as_deref(),
                    Some(&resolver),
                )
            };
            for (key, val) in sampled {
                if key.starts_with("--") {
                    if e.pseudo == PseudoTarget::None
                        && let ferrum_css::motion::Value::Custom(ref text) = val
                    {
                        orig_custom
                            .entry(target)
                            .or_insert_with(|| style.custom_props.clone());
                        let entry = node_overrides.entry(target).or_default();
                        if let Some(slot) = entry.iter_mut().find(|(k, _)| k == &key) {
                            slot.1 = text.clone();
                        } else {
                            entry.push((key.clone(), text.clone()));
                        }
                    }
                    layers = false;
                    val.apply(&key, style);
                } else {
                    layers &= is_paint_only_property(&key);
                    non_custom.push((target, e.pseudo, key, val));
                }
            }
        }
        // Recompute dependent declarations on animated nodes and descendants
        // inheriting animated custom properties (shallowest ancestors first).
        if !node_overrides.is_empty() {
            let mut roots: Vec<NodeId> = node_overrides.keys().copied().collect();
            roots.sort_by_key(|&n| (self.node_depth(n), n.0));
            for node in roots {
                let own_ov = node_overrides[&node].clone();
                if styles
                    .get(&node)
                    .is_some_and(|st| Self::custom_deps_hit(st, &own_ov))
                {
                    let parent_style = self
                        .doc
                        .nodes
                        .get(node.0)
                        .and_then(|n| n.parent)
                        .and_then(|p| styles.get(&p))
                        .cloned()
                        .unwrap_or_default();
                    let recomputed = self.view.cascade.recompute_with_custom_props(
                        &self.doc,
                        node,
                        &parent_style,
                        root_fs,
                        vp,
                        &own_ov,
                    );
                    if let Some(old_st) = styles.get(&node) {
                        orig_custom
                            .entry(node)
                            .or_insert_with(|| old_st.custom_props.clone());
                    }
                    styles.insert(node, recomputed);
                    layers = false;
                }
                let inheritable: Vec<(String, String)> = own_ov
                    .iter()
                    .filter(|(k, _)| self.custom_prop_inherits(k))
                    .cloned()
                    .collect();
                if inheritable.is_empty() {
                    continue;
                }
                for desc in self.doc.descendants(node) {
                    if desc == node || !styles.contains_key(&desc) {
                        continue;
                    }
                    let desc_own = node_overrides
                        .get(&desc)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let unshadowed: Vec<(String, String)> = inheritable
                        .iter()
                        .filter(|(k, _)| {
                            if desc_own.iter().any(|(dk, _)| dk == k) {
                                return false;
                            }
                            let mut cur = desc;
                            let mut steps = 0usize;
                            while cur != node {
                                if node_overrides
                                    .get(&cur)
                                    .is_some_and(|ov| ov.iter().any(|(dk, _)| dk == k))
                                {
                                    return false;
                                }
                                let cur_parent = self.doc.nodes.get(cur.0).and_then(|n| n.parent);
                                let cur_cp = orig_custom
                                    .get(&cur)
                                    .or_else(|| styles.get(&cur).map(|st| &st.custom_props));
                                let parent_cp = cur_parent.and_then(|p| {
                                    orig_custom
                                        .get(&p)
                                        .or_else(|| styles.get(&p).map(|st| &st.custom_props))
                                });
                                if let (Some(ccp), Some(pcp)) = (cur_cp, parent_cp)
                                    && ccp.has_own_since(k, pcp)
                                {
                                    return false;
                                }
                                let Some(p) = cur_parent else {
                                    break;
                                };
                                cur = p;
                                steps += 1;
                                if steps > 512 {
                                    break;
                                }
                            }
                            true
                        })
                        .cloned()
                        .collect();
                    if unshadowed.is_empty() {
                        continue;
                    }
                    if let Some(desc_st) = styles.get(&desc)
                        && Self::custom_deps_hit(desc_st, &unshadowed)
                    {
                        orig_custom
                            .entry(desc)
                            .or_insert_with(|| desc_st.custom_props.clone());
                        let mut parent_style = self
                            .doc
                            .nodes
                            .get(desc.0)
                            .and_then(|n| n.parent)
                            .and_then(|p| styles.get(&p))
                            .cloned()
                            .unwrap_or_default();
                        parent_style.custom_props.apply_overrides(&unshadowed);
                        let recomputed = self.view.cascade.recompute_with_custom_props(
                            &self.doc,
                            desc,
                            &parent_style,
                            root_fs,
                            vp,
                            desc_own,
                        );
                        styles.insert(desc, recomputed);
                        layers = false;
                    }
                }
            }
        }
        // Pass 2: apply non-custom animated properties on top of updated styles.
        for (target, pseudo, key, val) in non_custom {
            if let Some(host_style) = styles.get_mut(&target)
                && let Some(style) = pseudo.style_mut(host_style)
            {
                val.apply(&key, style);
            }
        }
        layers
    }
}
fn apply_mirrored_list(
    animations: &[MirroredAnimation],
    viewport_size: (f32, f32),
    styles: &mut HashMap<NodeId, ComputedStyle>,
) {
    for anim in animations {
        let Some(host_style) = styles.get_mut(&anim.target) else {
            continue;
        };
        let Some(style) = anim.pseudo.style_mut(host_style) else {
            continue;
        };
        let ctx = UnitContext {
            font_size: style.font_size,
            viewport_w: viewport_size.0,
            viewport_h: viewport_size.1,
            ..Default::default()
        };
        if let Some((key, from, to)) = &anim.transition {
            from.clone()
                .interpolate(to.clone(), anim.progress as f32)
                .apply(key, style);
        } else {
            for (key, val) in ferrum_css::motion::sample(
                &anim.frames,
                anim.progress,
                style,
                ctx,
                anim.interval_easing.as_deref(),
            ) {
                val.apply(&key, style);
            }
        }
    }
}
pub(crate) fn tick(rt: &mut JsRuntime, now: f64) -> bool {
    let scroll_driven = rt.has_scroll_driven_animations();
    if !rt.animations.busy() && !scroll_driven {
        return false;
    }
    let mut scroll_changed = false;
    if scroll_driven {
        let sig = rt.scroll_animation_signature();
        if rt.animations.scroll_signature != Some(sig) {
            rt.animations.scroll_signature = Some(sig);
            rt.animations.dirty = true;
            scroll_changed = true;
        }
    }
    rt.animations.running = false;
    let mut child_changed = false;
    let mut any_visible_updated = false;
    let mut any_completed = false;
    for id in rt.animations.active.clone() {
        let Some(a) = animation(rt, id).cloned() else {
            rt.animations.culled.remove(&id);
            continue;
        };
        if a.status != Status::Playing || a.rate == 0. {
            rt.animations.culled.remove(&id);
            continue;
        }
        let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            rt.animations.active.retain(|&i| i != id);
            rt.animations.culled.remove(&id);
            continue;
        }
        let t = a.time(now);
        let e = effect(rt, a.effect).unwrap();
        if e.timeline.is_some() {
            // Scroll-driven animations never complete on document time; their
            // active/fill phase is derived from the current scroll position.
            continue;
        }
        let is_child = e
            .target
            .is_some_and(|n| rt.realms.is_connected_node(&rt.doc, n));
        let end = e.timing.end();
        if a.rate > 0. && t >= end || a.rate < 0. && t <= 0. {
            let boundary = if a.rate > 0. { end } else { 0. };
            let visible = e.timing.sample(boundary).is_some();
            rt.animations.culled.remove(&id);
            rt.with_realm(realm, |rt| complete(rt, id, a, boundary));
            if !visible {
                rt.animations.active.retain(|&i| i != id);
            }
            any_completed = true;
            if is_child {
                child_changed = true;
            }
        } else {
            if (!e.frames.is_empty() || e.transition.is_some()) && t >= e.timing.delay {
                if !is_child && is_infinite_animation_culled(rt, e) {
                    rt.animations.culled.insert(id);
                } else {
                    let needs_layout = effect_needs_layout(rt, e);
                    rt.animations.culled.remove(&id);
                    any_visible_updated = true;
                    if needs_layout {
                        invalidate(rt);
                    } else {
                        rt.animations.dirty = true;
                    }
                    if is_child {
                        child_changed = true;
                    }
                }
            }
            rt.animations.running = true;
        }
    }
    if child_changed {
        rt.doc.mark_dirty();
    }
    if any_completed || child_changed {
        rt.drain_microtasks();
    }
    if scroll_changed {
        any_visible_updated = true;
    }
    let css_dispatched = css::tick(rt, now);
    let count = rt.animations.notices.len();
    let notice_cap = rt
        .scroll_deadline
        .map(|d| (d - 2.0).max(rt.now_ms() + 0.5).min(rt.now_ms() + 1.0));
    let mut notice_ran = false;
    for _ in 0..count.min(1024) {
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (notice_ran
                && (crate::interrupt::yield_requested()
                    || notice_cap.is_some_and(|d| rt.now_ms() >= d)))
        {
            break;
        }
        let Some((id, ty)) = rt.animations.notices.pop_front() else {
            break;
        };
        let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            continue;
        }
        rt.with_realm(realm, |rt| {
            let ev = events::create(rt, ty, true);
            let time = property(rt, id, "currentTime").unwrap_or(JsVal::Null);
            rt.set_prop_raw(ev, "currentTime", time);
            rt.set_prop_raw(ev, "timelineTime", JsVal::Number(now));
            events::dispatch(rt, id, ev);
            rt.drain_microtasks();
        });
        notice_ran = true;
    }
    any_visible_updated || any_completed || child_changed || css_dispatched || notice_ran
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let (_, timeline) = channels::interface(
        rt,
        "DocumentTimeline",
        |rt, _, _| {
            let p = rt.dom_interfaces["DocumentTimeline"];
            Ok(JsVal::Object(
                rt.alloc_obj(Some(p), ObjectKind::DocumentTimeline),
            ))
        },
        false,
    );
    let clock = rt.alloc_obj(Some(timeline), ObjectKind::DocumentTimeline);
    rt.animations.timeline = Some(clock);
    if let JsVal::Object(doc) = wrap_dom_node(rt, rt.current_doc_root()) {
        rt.set_hidden(doc, "timeline", JsVal::Object(clock));
    }
    let (_, ep) = channels::interface(
        rt,
        "KeyframeEffect",
        |rt, _, a| {
            let target = a.first().and_then(|v| unwrap_dom_node(rt, v));
            let e = make_effect(
                rt,
                target,
                a.get(1).unwrap_or(&JsVal::Null),
                a.get(2).unwrap_or(&JsVal::Undefined),
            )?;
            Ok(JsVal::Object(e))
        },
        false,
    );
    let (_, ap) = channels::interface(
        rt,
        "Animation",
        |rt, _, a| {
            let e = match a.first() {
                Some(v) if !v.is_nullish() => effect_id(rt, v.clone())?,
                _ => make_effect(rt, None, &JsVal::Null, &JsVal::Undefined)?,
            };
            Ok(JsVal::Object(make_animation(rt, e, "", false)?))
        },
        true,
    );
    rt.set_native_method(ep, "getTiming", |rt, t, _| get_timing(rt, t, false));
    rt.set_native_method(ep, "getComputedTiming", |rt, t, _| get_timing(rt, t, true));
    rt.set_native_method(ep, "updateTiming", |rt, t, a| {
        let id = effect_id(rt, t)?;
        let old = effect(rt, id).unwrap().timing.clone();
        let new = timing(rt, a.first().unwrap_or(&JsVal::Undefined), old)?;
        if let ObjectKind::Effect(e) = &mut rt.heap[id.0].kind {
            e.timing = new;
        }
        invalidate(rt);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ep, "setKeyframes", |rt, t, a| {
        let id = effect_id(rt, t)?;
        let new = keyframes(rt, a.first().unwrap_or(&JsVal::Null))?;
        if let ObjectKind::Effect(e) = &mut rt.heap[id.0].kind {
            e.frames = new.into();
        }
        invalidate(rt);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ep, "getKeyframes", |rt, t, _| {
        let id = effect_id(rt, t)?;
        let list = effect(rt, id).unwrap().frames.clone();
        let mut objects = Vec::new();
        for frame in list.iter().cloned() {
            let f = rt.alloc_plain_obj();
            rt.set_prop_raw(f, "offset", JsVal::Number(frame.offset));
            rt.set_prop_raw(f, "computedOffset", JsVal::Number(frame.offset));
            rt.set_prop_raw(f, "easing", JsVal::str(frame.easing));
            rt.set_prop_raw(f, "composite", JsVal::str("auto"));
            for (k, v) in frame.values {
                let mut name = String::new();
                let mut upper = false;
                for c in k.chars() {
                    if c == '-' {
                        upper = true;
                    } else if upper {
                        name.push(c.to_ascii_uppercase());
                        upper = false;
                    } else {
                        name.push(c);
                    }
                }
                rt.set_prop_raw(f, &name, JsVal::str(v));
            }
            objects.push(JsVal::Object(f));
        }
        Ok(JsVal::Object(rt.alloc_array(objects)))
    });
    rt.set_native_method(ap, "play", |rt, t, _| control(rt, t, "play"));
    rt.set_native_method(ap, "pause", |rt, t, _| control(rt, t, "pause"));
    rt.set_native_method(ap, "reverse", |rt, t, _| control(rt, t, "reverse"));
    rt.set_native_method(ap, "cancel", |rt, t, _| control(rt, t, "cancel"));
    rt.set_native_method(ap, "finish", |rt, t, _| control(rt, t, "finish"));
    rt.set_native_method(ap, "commitStyles", |rt, t, _| control(rt, t, "commit"));
    rt.set_native_method(ap, "updatePlaybackRate", |rt, t, a| {
        let id = playback_id(rt, t)?;
        write(
            rt,
            id,
            "playbackRate",
            a.first().unwrap_or(&JsVal::Undefined),
        )?;
        Ok(JsVal::Undefined)
    });
    css::install(rt, ap);
    let el = rt.dom_interfaces["Element"];
    rt.set_native_method(el, "animate", |rt, t, a| {
        let n =
            unwrap_dom_node(rt, &t).ok_or_else(|| rt.throw_str("TypeError: expected Element"))?;
        let options = a.get(1).unwrap_or(&JsVal::Undefined);
        let e = make_effect(rt, Some(n), a.first().unwrap_or(&JsVal::Null), options)?;
        let name = option(rt, options, "id", "")?;
        Ok(JsVal::Object(make_animation(rt, e, &name, true)?))
    });
    rt.set_native_method(el, "getAnimations", all);
    if let Some(&p) = rt.dom_interfaces.get("Document") {
        rt.set_native_method(p, "getAnimations", all);
    }
    if let Some(&p) = rt.dom_interfaces.get("ShadowRoot") {
        rt.set_native_method(p, "getAnimations", all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_css::motion::{Frame, Value};
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    fn transition(key: &str) -> Effect {
        Effect {
            transition: Some((key.to_owned(), Value::Scalar(0.0), Value::Scalar(1.0))),
            ..Effect::default()
        }
    }

    fn keyframe_effect(key: &str, value: &str) -> Effect {
        let mut frame = Frame::new(0.0);
        frame.values.push((key.to_owned(), value.to_owned()));
        Effect {
            frames: vec![frame].into(),
            ..Effect::default()
        }
    }

    fn runtime() -> JsRuntime {
        JsRuntime::new(
            parse_html(
                "<!doctype html><body><div id=leaf></div><div id=box><span></span></div></body>",
            ),
            Url::parse("https://anim.test/").unwrap(),
            HttpClient::new(),
        )
    }

    #[test]
    fn paint_only_transition_shortcut_covers_only_paint_properties_without_frames() {
        for key in ["color", "background-color", "opacity", "-webkit-opacity"] {
            assert!(paint_only_transition(&transition(key)), "{key}");
        }
        for key in [
            "width",
            "height",
            "left",
            "top",
            "font-size",
            "font-family",
            "display",
            "transform",
            "-webkit-transform",
        ] {
            assert!(!paint_only_transition(&transition(key)), "{key}");
        }
        // Defensive: a transition effect that also carries keyframes must take
        // the general layout-affecting walk.
        let mut combined = transition("color");
        combined.frames = keyframe_effect("width", "10px").frames;
        assert!(!paint_only_transition(&combined));
    }

    #[test]
    fn layout_affection_classifies_transitions_and_keyframes() {
        let rt = runtime();
        let leaf = rt.doc.get_element_by_id("leaf").unwrap();
        let container = rt.doc.get_element_by_id("box").unwrap();
        for key in ["color", "background-color", "opacity"] {
            let e = transition(key);
            assert!(!rt.effect_layout_affecting(&e, leaf), "{key}");
            assert!(
                !rt.effect_requires_full_layout_animation(&e, leaf),
                "{key}"
            );
        }
        for key in ["width", "height", "left", "top"] {
            let e = transition(key);
            assert!(rt.effect_layout_affecting(&e, leaf), "{key}");
            assert!(
                !rt.effect_requires_full_layout_animation(&e, leaf),
                "{key} should stay on incremental layout"
            );
        }
        for key in ["font-size", "font-family", "display"] {
            let e = transition(key);
            assert!(rt.effect_layout_affecting(&e, leaf), "{key}");
            assert!(
                rt.effect_requires_full_layout_animation(&e, leaf),
                "{key} must force a full layout rebuild"
            );
        }
        for key in ["transform", "-webkit-transform"] {
            let e = transition(key);
            assert!(
                !rt.effect_layout_affecting(&e, leaf),
                "{key} on a leaf is paint-only"
            );
            assert!(
                rt.effect_layout_affecting(&e, container),
                "{key} on a container changes child geometry"
            );
            assert!(!rt.effect_requires_full_layout_animation(&e, leaf), "{key}");
            assert!(rt.effect_requires_full_layout_animation(&e, container), "{key}");
        }
        // A real transition never carries keyframes, but defensive checks
        // must still classify a mixed effect by every property it animates.
        let mut mixed = transition("color");
        mixed.frames = keyframe_effect("width", "10px").frames;
        assert!(rt.effect_layout_affecting(&mixed, leaf));
        assert!(!rt.effect_requires_full_layout_animation(&mixed, leaf));
        assert!(!rt.effect_layout_affecting(&keyframe_effect("opacity", "0"), container));
        assert!(rt.effect_layout_affecting(&keyframe_effect("width", "10px"), leaf));
        assert!(!rt.effect_requires_full_layout_animation(&keyframe_effect("width", "10px"), leaf));
        assert!(rt.effect_layout_affecting(
            &keyframe_effect("transform", "translateX(1px)"),
            container
        ));
        assert!(rt.effect_requires_full_layout_animation(
            &keyframe_effect("transform", "translateX(1px)"),
            container
        ));
        assert!(!rt.effect_layout_affecting(
            &keyframe_effect("transform", "translateX(1px)"),
            leaf
        ));
    }
}
