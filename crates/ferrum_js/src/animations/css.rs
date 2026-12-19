//! Match CSS-generated effects across successive cascades. Recomputing
//! layout must not restart a transition or replay a completed entrance.
use super::*;
use ferrum_css::motion::{Spec, Value};
use ferrum_css::{Display, MediaViewport, Stylesheet};
use std::{rc::Rc, sync::Arc};

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    node: NodeId,
    pseudo: PseudoTarget,
    name: String,
    index: usize,
    transition: bool,
}
struct Track {
    id: ObjId,
    source: Option<Arc<[Frame]>>,
    spec: Spec,
    destination: Option<Value>,
    iteration: Option<u64>,
    ended: bool,
}
/// A CSS animation or transition lifecycle event queued by a scriptless visual
/// mirror so `Tab` can forward it to the corresponding live node in its child realm.
#[derive(Clone, Debug)]
pub struct CssAnimationNotice {
    pub node: NodeId,
    pub pseudo: &'static str,
    pub kind: &'static str,
    pub name: String,
    pub seconds: f64,
}
struct Notice {
    node: NodeId,
    pseudo: PseudoTarget,
    kind: &'static str,
    name: String,
    seconds: f64,
}
pub(super) struct PreservedTrack {
    live_node: NodeId,
    pseudo: PseudoTarget,
    name: String,
    index: usize,
    transition: bool,
    source: Option<Arc<[Frame]>>,
    spec: Spec,
    destination: Option<Value>,
    transition_values: Option<(String, Value, Value)>,
    iteration: Option<u64>,
    ended: bool,
    status: Status,
    start: f64,
    anchor: f64,
    rate: f64,
    in_active: bool,
}
#[derive(Default)]
pub(super) struct Tracks {
    tracked: HashMap<Key, Track>,
    notices: VecDeque<Notice>,
    pub(super) pending_mirror_notices: Vec<CssAnimationNotice>,
}
impl Tracks {
    pub(super) fn snapshot(
        &self,
        rt: &JsRuntime,
        mirror_to_live: &HashMap<NodeId, NodeId>,
    ) -> Vec<PreservedTrack> {
        let mut out = Vec::with_capacity(self.tracked.len());
        for (key, track) in &self.tracked {
            let Some(&live_node) = mirror_to_live.get(&key.node) else {
                continue;
            };
            let Some(anim) = animation(rt, track.id) else {
                continue;
            };
            let transition_values = effect(rt, anim.effect).and_then(|e| e.transition.clone());
            out.push(PreservedTrack {
                live_node,
                pseudo: key.pseudo,
                name: key.name.clone(),
                index: key.index,
                transition: key.transition,
                source: track.source.clone(),
                spec: track.spec.clone(),
                destination: track.destination.clone(),
                transition_values,
                iteration: track.iteration,
                ended: track.ended,
                status: anim.status,
                start: anim.start,
                anchor: anim.anchor,
                rate: anim.rate,
                in_active: rt.animations.active.contains(&track.id),
            });
        }
        out
    }

    pub(super) fn restore(
        &mut self,
        rt: &mut JsRuntime,
        preserved: Vec<PreservedTrack>,
        live_to_mirror: &HashMap<NodeId, NodeId>,
    ) {
        for item in preserved {
            if self.tracked.len() >= MAX_ANIMATIONS {
                break;
            }
            let Some(&mirror_node) = live_to_mirror.get(&item.live_node) else {
                continue;
            };
            let mut timing = item.spec.timing.clone();
            let ease = item
                .source
                .as_ref()
                .map(|_| std::mem::replace(&mut timing.easing, "linear".into()));
            let eff = Effect {
                target: Some(mirror_node),
                pseudo: item.pseudo,
                timing,
                owner: None,
                transition: item.transition_values,
                interval_easing: ease,
                frames: item.source.clone().unwrap_or_default(),
            };
            let e = attach_effect(rt, eff);
            let Ok(id) = make_animation(rt, e, "", false) else {
                continue;
            };
            let (interface, attribute) = if item.transition {
                ("CSSTransition", "transitionProperty")
            } else {
                ("CSSAnimation", "animationName")
            };
            rt.heap[id.0].proto = Some(rt.dom_interfaces[interface]);
            rt.set_prop_raw(id, attribute, JsVal::str(&item.name));
            if let ObjectKind::Animation(a) = &mut rt.heap[id.0].kind {
                a.status = item.status;
                a.start = item.start;
                a.anchor = item.anchor;
                a.rate = item.rate;
            }
            if item.in_active && rt.animations.active.len() < MAX_ANIMATIONS {
                rt.animations.active.push(id);
                if item.status == Status::Playing {
                    rt.animations.running = true;
                }
            }
            let key = Key {
                node: mirror_node,
                pseudo: item.pseudo,
                name: item.name,
                index: item.index,
                transition: item.transition,
            };
            self.tracked.insert(
                key,
                Track {
                    id,
                    spec: item.spec,
                    source: item.source,
                    destination: item.destination,
                    iteration: item.iteration,
                    ended: item.ended,
                },
            );
        }
    }
    pub(super) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.tracked.values().map(|e| e.id)
    }
    pub(super) fn busy(&self) -> bool {
        !self.notices.is_empty()
    }
    fn notify(&mut self, key: &Key, ty: &'static str, time: f64) {
        if self.notices.len() < 8192 {
            self.notices.push_back(Notice {
                node: key.node,
                pseudo: key.pseudo,
                kind: ty,
                name: key.name.clone(),
                seconds: time.max(0.) / 1000.,
            });
        }
    }
    fn stop(&mut self, rt: &mut JsRuntime, key: &Key, track: Track) {
        if !track.ended
            && let Some(a) = animation(rt, track.id)
        {
            let elapsed =
                (a.time(rt.now_ms()) - track.spec.timing.delay).min(track.spec.timing.active());
            self.notify(
                key,
                if key.transition {
                    "transitioncancel"
                } else {
                    "animationcancel"
                },
                elapsed,
            );
            let _ = control(rt, JsVal::Object(track.id), "cancel");
        }
        rt.animations.active.retain(|&id| id != track.id);
    }
    fn add(
        &mut self,
        rt: &mut JsRuntime,
        key: Key,
        spec: Spec,
        source: Option<Arc<[Frame]>>,
        values: Option<(Value, Value)>,
    ) {
        if self.tracked.len() >= MAX_ANIMATIONS || rt.animations.active.len() >= MAX_ANIMATIONS {
            return;
        }
        let destination=values.as_ref().map(|(_,end)|end.clone());
        let transition = values.map(|(a, b)| (key.name.clone(), a, b));
        let mut timing = spec.timing.clone();
        // CSS animation-timing-function is per interval between keyframes.
        let ease = source
            .as_ref()
            .map(|_| std::mem::replace(&mut timing.easing, "linear".into()));
        let effect = Effect {
            target: Some(key.node),
            pseudo: key.pseudo,
            timing,
            owner: None,
            transition,
            interval_easing: ease,
            frames: source.clone().unwrap_or_default(),
        };
        let e = attach_effect(rt, effect);
        let Ok(id) = make_animation(rt, e, "", true) else {
            return;
        };
        let (interface, attribute) = if key.transition {
            ("CSSTransition", "transitionProperty")
        } else {
            ("CSSAnimation", "animationName")
        };
        rt.heap[id.0].proto = Some(rt.dom_interfaces[interface]);
        rt.set_prop_raw(id, attribute, JsVal::str(&key.name));
        if spec.paused
            && let ObjectKind::Animation(a) = &mut rt.heap[id.0].kind
        {
            a.status = Status::Paused;
        }
        if key.transition {
            self.notify(
                &key,
                "transitionrun",
                (-spec.timing.delay).min(spec.timing.active()),
            );
        }
        self.tracked.insert(
            key,
            Track {
                id,
                spec,
                source,
                destination,
                iteration: None,
                ended: false,
            },
        );
    }
}

const COMMON: &[&str] = &[
    "opacity",
    "transform",
    "translate",
    "rotate",
    "scale",
    "color",
    "background-color",
    "background-position-x",
    "background-position-y",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-bottom-right-radius",
    "border-bottom-left-radius",
    "box-shadow",
    "filter",
    "clip-path",
    "visibility",
    "width",
    "height",
    "min-width",
    "max-width",
    "min-height",
    "max-height",
    "left",
    "top",
    "bottom",
    "right",
    "font-size",
    "margin-left",
    "margin-right",
    "margin-top",
    "margin-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "padding-bottom",
    "fill",
    "stroke",
    "fill-opacity",
    "stroke-opacity",
    "stroke-width",
    "stroke-dashoffset",
];

fn expand_transition_property(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "all" => COMMON,
        "none" => &[],
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "margin-inline" => &["margin-left", "margin-right"],
        "margin-block" => &["margin-top", "margin-bottom"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "padding-inline" => &["padding-left", "padding-right"],
        "padding-block" => &["padding-top", "padding-bottom"],
        "border-color" => &[
            "border-top-color",
            "border-right-color",
            "border-bottom-color",
            "border-left-color",
        ],
        "border-radius" => &[
            "border-top-left-radius",
            "border-top-right-radius",
            "border-bottom-right-radius",
            "border-bottom-left-radius",
        ],
        "background-position" => &["background-position-x", "background-position-y"],
        "background" => &["background-color", "background-position-x", "background-position-y"],
        "inset" => &["top", "right", "bottom", "left"],
        _ => return None,
    })
}

fn transitions(
    rt: &mut JsRuntime,
    tracks: &mut Tracks,
    prev: &mut HashMap<Key, Track>,
    n: NodeId,
    pseudo: PseudoTarget,
    s: &ComputedStyle,
    list: Vec<Spec>,
) {
    if list.is_empty()
        || rt
            .view
            .styles
            .get(&n)
            .and_then(|base| pseudo.style(base))
            .is_none()
    {
        return;
    }
    let mut seen = std::collections::HashSet::new();
    for spec in list.into_iter().rev() {
        let named_low = spec.name.to_ascii_lowercase();
        let named = named_low.strip_prefix("-webkit-").unwrap_or(&named_low);
        let names: &[&str] = if let Some(expanded) = expand_transition_property(named) {
            expanded
        } else {
            std::slice::from_ref(&named)
        };
        for &name in names {
            if !seen.insert(name.to_owned()) || spec.timing.duration + spec.timing.delay <= 0. {
                continue;
            }
            let Some(to) = Value::read(name, s) else {
                continue;
            };
            let key = Key {
                node: n,
                pseudo,
                name: name.into(),
                index: 0,
                transition: true,
            };
            if let Some(old) = prev.remove(&key) {
                if old.destination.as_ref() == Some(&to) {
                    if !old.ended {
                        tracks.tracked.insert(key, old);
                    }
                    continue;
                }
                tracks.stop(rt, &key, old);
            }
            let Some(before) = rt.view.styles.get(&n).and_then(|base| pseudo.style(base)) else {
                continue;
            };
            if before.display == Display::None {
                continue;
            }
            let Some(from) = Value::read(name, before) else {
                continue;
            };
            if from == to
                || matches!(
                    from,
                    Value::Length(ferrum_css::LengthVal::Auto | ferrum_css::LengthVal::None)
                )
                || matches!(
                    to,
                    Value::Length(ferrum_css::LengthVal::Auto | ferrum_css::LengthVal::None)
                )
            {
                continue;
            }
            tracks.add(rt, key, spec.clone(), None, Some((from, to)));
        }
    }
}
// CSS Animations §2: display:none ends CSS animations on the entire
// subtree. The cascade also contains styles for descendants without boxes.
// Follow the flattened tree so slots and shadow hosts obey the same rule.
fn displayed(
    doc: &ferrum_html::Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    mut node: NodeId,
) -> bool {
    for _ in 0..doc.nodes.len() {
        if styles.get(&node).is_some_and(|style| style.display == Display::None) {
            return false;
        }
        let Some(parent) = doc.assigned_slot(node)
            .or(doc.nodes[node.0].parent)
            .or_else(|| doc.shadow(node).map(|root| root.host))
        else {
            return node == doc.root();
        };
        node = parent;
    }
    false
}

pub(super) fn sync(
    rt: &mut JsRuntime,
    styles: &HashMap<NodeId, ComputedStyle>,
    sheets: &[Rc<Stylesheet>],
) {
    let mut tracks = std::mem::take(&mut rt.animations.css);
    let mut prev = std::mem::take(&mut tracks.tracked);
    let dirty = rt.animations.dirty;
    let mut nodes = Vec::new();
    for (&node, s) in styles {
        let self_m = s.motion.as_deref();
        let before_m = s
            .before_block
            .as_deref()
            .filter(|b| b.display != Display::None)
            .and_then(|b| b.motion.as_deref().map(|m| (b, m)));
        let after_m = s
            .after_block
            .as_deref()
            .filter(|a| a.display != Display::None)
            .and_then(|a| a.motion.as_deref().map(|m| (a, m)));
        if self_m.is_none() && before_m.is_none() && after_m.is_none() {
            continue;
        }
        if !displayed(&rt.doc, styles, node) {
            continue;
        }
        if let Some(m) = self_m {
            nodes.push((node, PseudoTarget::None, s, m));
        }
        if let Some((b, m)) = before_m {
            nodes.push((node, PseudoTarget::Before, b, m));
        }
        if let Some((a, m)) = after_m {
            nodes.push((node, PseudoTarget::After, a, m));
        }
    }
    if !nodes.is_empty() {
        let vp = MediaViewport {
            width: rt.viewport_size.0,
            height: rt.viewport_size.1,
            dark_mode: rt.dark_mode,
            reduced_motion: rt.reduced_motion,
        };
        let mut definitions = HashMap::new();
        for sheet in sheets {
            for rule in &sheet.keyframes {
                if rule
                    .media
                    .as_ref()
                    .is_none_or(|q| ferrum_css::parser::matches_media_query(q, vp))
                {
                    definitions.insert(rule.name.as_str(), rule.frames.clone());
                }
            }
        }
        nodes.sort_unstable_by_key(|e| (e.0.0, e.1));
        for (n, pseudo, s, motion) in nodes {
            for (index, spec) in motion.animations().into_iter().enumerate() {
                if spec.name == "none" {
                    continue;
                }
                let Some(frames) = definitions.get(spec.name.as_str()) else {
                    continue;
                };
                let key = Key {
                    node: n,
                    pseudo,
                    name: spec.name.clone(),
                    index,
                    transition: false,
                };
                if let Some(mut old) = prev.remove(&key) {
                    if old
                        .source
                        .as_ref()
                        .is_some_and(|f| Arc::ptr_eq(f, frames) || f == frames)
                        && old.spec.timing == spec.timing
                    {
                        if old.spec.paused != spec.paused {
                            old.spec.paused = spec.paused;
                            let _ = control(
                                rt,
                                JsVal::Object(old.id),
                                if spec.paused { "pause" } else { "play" },
                            );
                        }
                        tracks.tracked.insert(key, old);
                        continue;
                    }
                    tracks.stop(rt, &key, old);
                }
                tracks.add(rt, key, spec, Some(frames.clone()), None);
            }
            transitions(rt, &mut tracks, &mut prev, n, pseudo, s, motion.transitions());
        }
    }
    for (key, entry) in prev {
        tracks.stop(rt, &key, entry);
    }
    rt.animations.css = tracks;
    rt.animations.dirty = dirty;
}

pub(super) fn tick(rt: &mut JsRuntime, now: f64) -> bool {
    let culled_has_listeners = if !rt.animations.culled.is_empty() && rt.scripting_enabled {
        (
            rt.has_animation_event_listener_kind("animationstart"),
            rt.has_animation_event_listener_kind("animationiteration"),
            rt.has_animation_event_listener_kind("animationend"),
            rt.has_animation_event_listener_kind("animationcancel"),
            rt.has_animation_event_listener_kind("transitionstart"),
            rt.has_animation_event_listener_kind("transitionend"),
            rt.has_animation_event_listener_kind("transitioncancel"),
        )
    } else {
        (false, false, false, false, false, false, false)
    };
    let should_notify = |culled: bool, scripting: bool, kind: &str| -> bool {
        if !culled || !scripting {
            return true;
        }
        match kind {
            "animationstart" => culled_has_listeners.0,
            "animationiteration" => culled_has_listeners.1,
            "animationend" => culled_has_listeners.2,
            "animationcancel" => culled_has_listeners.3,
            "transitionstart" => culled_has_listeners.4,
            "transitionend" => culled_has_listeners.5,
            "transitioncancel" => culled_has_listeners.6,
            _ => false,
        }
    };
    let mut tracks = std::mem::take(&mut rt.animations.css);
    let mut keys: Vec<_> = tracks.tracked.keys().cloned().collect();
    keys.sort_by_key(|k| (k.node.0, k.pseudo, k.transition, k.index, tracks.tracked[k].id.0));
    for key in keys {
        let Some(entry) = tracks.tracked.get_mut(&key) else {
            continue;
        };
        if entry.ended {
            continue;
        }
        let culled = rt.animations.culled.contains(&entry.id);
        let Some(a) = animation(rt, entry.id) else {
            continue;
        };
        let time = a.time(now);
        let t = &entry.spec.timing;
        let elapsed = (time - t.delay).clamp(0., t.active());
        if a.status == Status::Idle {
            entry.ended = true;
            let kind = if key.transition {
                "transitioncancel"
            } else {
                "animationcancel"
            };
            if should_notify(culled, rt.scripting_enabled, kind) {
                tracks.notify(&key, kind, elapsed);
            }
            continue;
        }
        if time < t.delay && a.status != Status::Finished {
            continue;
        }
        let iteration = if t.duration > 0. {
            (elapsed / t.duration) as u64
        } else {
            0
        };
        let previous = entry.iteration.replace(iteration);
        let end = a.status == Status::Finished;
        let duration = t.duration;
        let initial = (-t.delay).min(t.active());
        entry.ended = end;
        if previous.is_none() {
            let kind = if key.transition {
                "transitionstart"
            } else {
                "animationstart"
            };
            if should_notify(culled, rt.scripting_enabled, kind) {
                tracks.notify(&key, kind, initial);
            }
        } else if previous != Some(iteration)
            && !key.transition
            && !end
            && should_notify(culled, rt.scripting_enabled, "animationiteration")
        {
            tracks.notify(&key, "animationiteration", iteration as f64 * duration);
        }
        if end {
            let kind = if key.transition {
                "transitionend"
            } else {
                "animationend"
            };
            if should_notify(culled, rt.scripting_enabled, kind) {
                tracks.notify(&key, kind, elapsed);
            }
        }
    }
    let notices = std::mem::take(&mut tracks.notices);
    if !rt.scripting_enabled {
        for n in notices {
            if tracks.pending_mirror_notices.len() < 4096 {
                tracks.pending_mirror_notices.push(CssAnimationNotice {
                    node: n.node,
                    pseudo: n.pseudo.event_str(),
                    kind: n.kind,
                    name: n.name,
                    seconds: n.seconds,
                });
            }
        }
        rt.animations.css = tracks;
        return false;
    }
    rt.animations.css = tracks;
    if notices.is_empty() {
        return false;
    }
    // Guarantee bounded progress (at least one queued lifecycle event per
    // frame) even when scroll listeners already consumed >2ms of the frame's
    // 4ms scroll budget, while bounding additional dispatches to <= 1ms.
    let scroll_cap = rt
        .scroll_deadline
        .map(|d| (d - 2.0).max(rt.now_ms() + 0.5).min(rt.now_ms() + 1.0));
    let mut dispatched_any = false;
    let mut iter = notices.into_iter();
    while let Some(n) = iter.next() {
        if !rt.has_animation_event_listener_kind(n.kind) {
            continue;
        }
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (dispatched_any
                && (crate::interrupt::yield_requested()
                    || scroll_cap.is_some_and(|d| rt.now_ms() >= d)))
        {
            let tail = std::mem::take(&mut rt.animations.css.notices);
            rt.animations.css.notices.push_back(n);
            for rem in iter.chain(tail) {
                if rt.animations.css.notices.len() >= 1024 {
                    break;
                }
                rt.animations.css.notices.push_back(rem);
            }
            break;
        }
        let ev = events::create(rt, n.kind, true);
        let attr = if n.kind.starts_with("animation") {
            "animationName"
        } else {
            "propertyName"
        };
        rt.set_prop_raw(ev, attr, JsVal::str(n.name));
        rt.set_prop_raw(ev, "elapsedTime", JsVal::Number(n.seconds));
        rt.set_prop_raw(ev, "pseudoElement", JsVal::str(n.pseudo.event_str()));
        rt.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
        events::dispatch_dom(rt, Some(n.node), ev);
        rt.drain_microtasks();
        dispatched_any = true;
    }
    dispatched_any
}
pub(super) fn install(rt: &mut JsRuntime, base: ObjId) {
    for name in ["CSSAnimation", "CSSTransition"] {
        let p = crate::element_maps::interface(rt, name);
        rt.heap[p.0].proto = Some(base);
    }
}
