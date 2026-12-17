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
struct Notice {
    node: NodeId,
    pseudo: PseudoTarget,
    kind: &'static str,
    name: String,
    seconds: f64,
}
#[derive(Default)]
pub(super) struct Tracks {
    tracked: HashMap<Key, Track>,
    notices: VecDeque<Notice>,
}
impl Tracks {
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

pub(super) fn tick(rt: &mut JsRuntime, now: f64) {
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
        let Some(a) = animation(rt, entry.id) else {
            continue;
        };
        let time = a.time(now);
        let t = &entry.spec.timing;
        let elapsed = (time - t.delay).clamp(0., t.active());
        if a.status == Status::Idle {
            entry.ended = true;
            tracks.notify(
                &key,
                if key.transition {
                    "transitioncancel"
                } else {
                    "animationcancel"
                },
                elapsed,
            );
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
            tracks.notify(
                &key,
                if key.transition {
                    "transitionstart"
                } else {
                    "animationstart"
                },
                initial,
            );
        } else if previous != Some(iteration) && !key.transition && !end {
            tracks.notify(&key, "animationiteration", iteration as f64 * duration);
        }
        if end {
            tracks.notify(
                &key,
                if key.transition {
                    "transitionend"
                } else {
                    "animationend"
                },
                elapsed,
            );
        }
    }
    let notices = std::mem::take(&mut tracks.notices);
    rt.animations.css = tracks;
    for n in notices {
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
    }
}
pub(super) fn install(rt: &mut JsRuntime, base: ObjId) {
    for name in ["CSSAnimation", "CSSTransition"] {
        let p = crate::element_maps::interface(rt, name);
        rt.heap[p.0].proto = Some(base);
    }
}
