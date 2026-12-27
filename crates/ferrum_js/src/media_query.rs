//! Live matchMedia results use the same CSS evaluator as style resolution.
use crate::{JsRuntime, JsVal, ObjId, channels, events, value::{ObjectKind, PromiseState}};
use ferrum_css::{MediaViewport, parser::matches_media_query};
use std::collections::HashMap;

struct Query {
    realm: u16,
    id: ObjId,
    text: String,
    last: bool,
}
#[derive(Default)]
pub(crate) struct Queries {
    changes: Vec<Query>,
    viewports: HashMap<u16, (f32, f32, bool, bool)>,
    last_preferences_check: Option<std::time::Instant>,
    /// The realm's single `ScreenOrientation` instance (`screen.orientation`).
    /// `screen` is `[Replaceable]`, so it is rooted here rather than relying
    /// on reachability through the global object.
    orientation: Option<ObjId>,
    /// Last orientation reported to script (`true` = landscape), used to fire
    /// `change` only when the viewport aspect actually flips.
    landscape: Option<bool>,
}
impl Queries {
    pub(crate) fn swap_realm_handles(
        &mut self,
        orientation: &mut Option<ObjId>,
        landscape: &mut Option<bool>,
    ) {
        std::mem::swap(&mut self.orientation, orientation);
        std::mem::swap(&mut self.landscape, landscape);
    }
    pub(crate) fn discard_realm(&mut self, realm: u16) {
        if realm == 0 {
            return;
        }
        self.changes.retain(|q| q.realm != realm);
        self.viewports.remove(&realm);
    }
    pub fn roots(&self, rt: &JsRuntime) -> impl Iterator<Item = ObjId> + '_ {
        let observed = self
            .changes
            .iter()
            .filter(|q| {
                (q.realm == 0 || rt.realms.is_active(q.realm))
                    && (rt.events.observes_any(q.id)
                        || matches!(
                            rt.heap[q.id.0].props.get("onchange").map(|s| &s.value),
                            Some(JsVal::Object(_))
                        ))
            })
            .map(|q| q.id)
            .chain(self.orientation)
            .collect::<Vec<_>>();
        observed.into_iter()
    }
    pub fn sweep(&mut self, marked: &[bool]) {
        self.changes.retain(|q| marked.get(q.id.0) == Some(&true));
    }
    /// Clears throttling state after a parked interval so the first restored
    /// tick re-evaluates live `matchMedia` queries against the host viewport.
    pub(crate) fn resume_after_pause(&mut self) {
        self.last_preferences_check = None;
    }
    pub fn pending(&self, rt: &JsRuntime) -> bool {
        if self.orientation_flip_pending(rt) {
            return true;
        }
        for r in rt.realms.active_child_realms() {
            if let Some((orient, last)) = rt.realms.queries_orientation_for(r)
                && orient.is_some_and(|o| orientation_observed(rt, o))
                && last.is_some_and(|l| l != is_landscape_for(rt, r))
            {
                return true;
            }
        }
        if self.changes.is_empty() {
            return false;
        }
        for q in &self.changes {
            if q.realm != 0 && !rt.realms.is_active(q.realm) {
                continue;
            }
            let vp = viewport_for_realm(rt, q.realm);
            let key = (vp.width, vp.height, vp.dark_mode, vp.reduced_motion);
            if self.viewports.get(&q.realm).copied() != Some(key)
                || matches_media_query(&q.text, vp) != q.last
            {
                return true;
            }
        }
        false
    }
}
impl Queries {
    fn orientation_flip_pending(&self, rt: &JsRuntime) -> bool {
        self.orientation.is_some_and(|o| orientation_observed(rt, o))
            && self.landscape.is_some_and(|l| l != is_landscape(rt))
    }
}

fn orientation_observed(rt: &JsRuntime, id: ObjId) -> bool {
    rt.events.observes_any(id)
        || matches!(
            rt.heap[id.0].props.get("onchange").map(|s| &s.value),
            Some(JsVal::Object(_))
        )
}

/// Ferrum reports the orientation of the browsing viewport, consistent with
/// the CSS `orientation` media feature (a square viewport is landscape).
fn is_landscape(rt: &JsRuntime) -> bool {
    rt.viewport_size.0 >= rt.viewport_size.1
}

fn is_landscape_for(rt: &JsRuntime, realm: u16) -> bool {
    let vp = rt.realms.viewport_size_resolved(realm, rt.viewport_size);
    vp.0 >= vp.1
}

fn orientation_type(rt: &JsRuntime) -> &'static str {
    if is_landscape(rt) {
        "landscape-primary"
    } else {
        "portrait-primary"
    }
}

/// Screen Orientation API: fires `change` at `screen.orientation` when the
/// viewport flips between portrait and landscape. Returns whether it fired.
fn tick_orientation(rt: &mut JsRuntime) -> bool {
    let Some(id) = rt.queries.orientation else {
        return false;
    };
    let now = is_landscape(rt);
    let previous = rt.queries.landscape.replace(now);
    if previous.is_none_or(|p| p == now) {
        return false;
    }
    let ev = events::create_as(rt, "Event", "change", true);
    events::dispatch(rt, id, ev);
    rt.drain_microtasks();
    true
}

fn orientation_receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    match this {
        JsVal::Object(id) if rt.queries.orientation == Some(*id) => Ok(*id),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

/// Installs `Screen` (inheriting `Object`) and `ScreenOrientation` (inheriting
/// `EventTarget`) and reparents the existing `window.screen` object. Must run
/// after `EventTarget.prototype` exists.
pub(crate) fn install_screen(rt: &mut JsRuntime) {
    let illegal: crate::value::NativeFn =
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor"));
    let (_, screen_proto) = channels::interface(rt, "Screen", illegal, false);
    let (orient_ctor, proto) = channels::interface(rt, "ScreenOrientation", illegal, true);
    if let Some(&et_proto) = rt.dom_interfaces.get("EventTarget")
        && let Some(JsVal::Object(et_ctor)) =
            rt.heap[et_proto.0].props.get("constructor").map(|s| s.value.clone())
    {
        rt.heap[orient_ctor.0].set_proto(Some(et_ctor));
    }
    rt.set_hidden(proto, "onchange", JsVal::Null);
    let ty = rt.alloc_native_fn("get type", |rt, this, _| {
        orientation_receiver(rt, &this)?;
        Ok(JsVal::str(orientation_type(rt)))
    });
    rt.heap[proto.0].accessor("type", ty, true, true);
    let angle = rt.alloc_native_fn("get angle", |rt, this, _| {
        orientation_receiver(rt, &this)?;
        Ok(JsVal::Number(0.0))
    });
    rt.heap[proto.0].accessor("angle", angle, true, true);
    rt.set_native_method(proto, "lock", |rt, this, _| {
        // Promise-returning operations reject instead of throwing.
        let reason = match orientation_receiver(rt, &this) {
            Ok(_) => crate::errors::dom(
                rt,
                "NotSupportedError",
                "screen.orientation.lock() is not available on this device.",
                Some(9),
            ),
            Err(e) => e,
        };
        let promise = rt.create_promise(PromiseState::Rejected(reason));
        Ok(JsVal::Object(promise))
    });
    rt.set_native_method(proto, "unlock", |rt, this, _| {
        orientation_receiver(rt, &this)?;
        Ok(JsVal::Undefined)
    });
    let orientation = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.queries.orientation = Some(orientation);
    rt.queries.landscape = Some(is_landscape(rt));
    let global = JsVal::Object(rt.global_obj);
    if let Ok(JsVal::Object(screen)) = rt.get_prop(&global, "screen") {
        rt.heap[screen.0].set_proto(Some(screen_proto));
        rt.heap[screen.0].props.remove("orientation");
    }
    let get = rt.alloc_native_fn("get orientation", |rt, this, _| {
        let global = JsVal::Object(rt.global_obj);
        let is_screen = matches!(
            (&this, rt.get_prop(&global, "screen")),
            (JsVal::Object(recv), Ok(JsVal::Object(scr))) if *recv == scr
        ) || matches!(
            (&this, rt.dom_interfaces.get("Screen")),
            (JsVal::Object(recv), Some(&sp)) if rt.heap[recv.0].proto() == Some(sp)
        );
        if !is_screen {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(rt.queries.orientation.map_or(JsVal::Null, JsVal::Object))
    });
    rt.heap[screen_proto.0].accessor("orientation", get, true, true);
}

fn viewport(rt: &JsRuntime) -> MediaViewport {
    MediaViewport {
        width: rt.viewport_size.0,
        height: rt.viewport_size.1,
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    }
}
fn viewport_for_realm(rt: &JsRuntime, realm: u16) -> MediaViewport {
    let vp = rt.realms.viewport_size_resolved(realm, rt.viewport_size);
    MediaViewport {
        width: vp.0,
        height: vp.1,
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    }
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if !rt.reduced_motion_managed
        && rt
            .queries
            .last_preferences_check
            .is_none_or(|t| t.elapsed().as_secs() >= 1)
    {
        rt.queries.last_preferences_check = Some(std::time::Instant::now());
        if let Some(reduce) = ferrum_platform::reduced_motion()
            && reduce != rt.reduced_motion
        {
            rt.reduced_motion = reduce;
            rt.view.invalidate();
            rt.dom_mutated = true;
        }
    }
    let mut rotated = rt.with_realm(0, tick_orientation);
    for child_realm in rt.realms.active_child_realms() {
        if rt.realms.is_active(child_realm) {
            rotated |= rt.with_realm(child_realm, tick_orientation);
        }
    }
    let mut changed = Vec::new();
    let mut active_keys: HashMap<u16, (MediaViewport, (f32, f32, bool, bool))> = HashMap::new();
    let main_vp = viewport_for_realm(rt, 0);
    active_keys.insert(
        0,
        (
            main_vp,
            (
                main_vp.width,
                main_vp.height,
                main_vp.dark_mode,
                main_vp.reduced_motion,
            ),
        ),
    );
    for r in rt.realms.active_child_realms() {
        let vp = viewport_for_realm(rt, r);
        active_keys.insert(r, (vp, (vp.width, vp.height, vp.dark_mode, vp.reduced_motion)));
    }
    let mut dirty_realms = Vec::new();
    for (&r, &(_, key)) in &active_keys {
        if rt.queries.viewports.get(&r).copied() != Some(key) {
            rt.queries.viewports.insert(r, key);
            dirty_realms.push(r);
        }
    }
    if dirty_realms.is_empty() {
        return rotated;
    }
    for q in &mut rt.queries.changes {
        if !dirty_realms.contains(&q.realm) {
            continue;
        }
        let Some(&(vp, _)) = active_keys.get(&q.realm) else {
            continue;
        };
        let matches = matches_media_query(&q.text, vp);
        if q.last != matches {
            changed.push((q.realm, q.id, q.text.clone(), matches));
            q.last = matches;
        }
    }
    let fired = rotated || !changed.is_empty();
    for (realm, id, text, matches) in changed {
        if realm != 0 && !rt.realms.is_active(realm) {
            continue;
        }
        rt.with_realm(realm, |rt| {
            let ev = events::create_as(rt, "MediaQueryListEvent", "change", true);
            rt.set_prop_raw(ev, "matches", JsVal::Bool(matches));
            rt.set_prop_raw(ev, "media", JsVal::str(text));
            events::dispatch(rt, id, ev);
            rt.drain_microtasks();
        });
    }
    fired
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let (_, proto) = channels::interface(
        rt,
        "MediaQueryList",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        true,
    );
    rt.set_hidden(proto, "onchange", JsVal::Null);
    let matches = rt.alloc_native_fn("get matches", |rt, this, _| {
        if let JsVal::Object(id) = this
            && let Some((realm, text)) = rt
                .queries
                .changes
                .iter()
                .find(|q| q.id == id)
                .map(|q| (q.realm, q.text.clone()))
        {
            if realm != 0 {
                rt.ensure_realm_viewport_fresh(realm);
            }
            let vp = viewport_for_realm(rt, realm);
            return Ok(JsVal::Bool(matches_media_query(&text, vp)));
        }
        Err(rt.throw_str("TypeError: expected MediaQueryList"))
    });
    rt.heap[proto.0].accessor("matches", matches, true, true);
    let media = rt.alloc_native_fn("get media", |rt, this, _| {
        if let JsVal::Object(id) = this
            && let Some(q) = rt.queries.changes.iter().find(|q| q.id == id)
        {
            return Ok(JsVal::str(q.text.as_str()));
        }
        Err(rt.throw_str("TypeError: expected MediaQueryList"))
    });
    rt.heap[proto.0].accessor("media", media, true, true);
    rt.set_native_method(proto, "addListener", |rt, t, args| {
        events::add(
            rt,
            t,
            &[
                JsVal::str("change"),
                args.first().cloned().unwrap_or(JsVal::Null),
            ],
        )
    });
    rt.set_native_method(proto, "removeListener", |rt, t, args| {
        events::remove(
            rt,
            t,
            &[
                JsVal::str("change"),
                args.first().cloned().unwrap_or(JsVal::Null),
            ],
        )
    });
    rt.set_global_fn("matchMedia", |rt, _, args| {
        let text = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        if rt.realms.current != 0 {
            rt.ensure_realm_viewport_fresh(rt.realms.current);
        }
        let last = matches_media_query(&text, viewport(rt));
        let id = rt.alloc_obj(
            Some(rt.dom_interfaces["MediaQueryList"]),
            ObjectKind::Ordinary,
        );
        rt.queries.changes.push(Query {
            realm: rt.realms.current,
            id,
            text,
            last,
        });
        Ok(JsVal::Object(id))
    });
}

#[cfg(test)]
mod preference_tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    #[test]
    fn live_motion_query_and_styles_observe_the_same_value() {
        let mut rt = JsRuntime::new(
            parse_html(
                "<style>@media (prefers-reduced-motion){ div {width:58px} }</style><div id=box></div>",
            ),
            Url::parse("https://site.test/").unwrap(),
            HttpClient::new(),
        );
        rt.reduced_motion = false;
        rt.queries.last_preferences_check = Some(std::time::Instant::now());
        tick(&mut rt);
        rt.eval_script(
            r#"
            const events=[], mq=matchMedia('(prefers-reduced-motion: reduce)');
            const query=matchMedia('(prefers-reduced-motion)');
            const other=matchMedia('(prefers-reduced-motion: no-preference)');
            mq.addEventListener('change',ev=>events.push(ev.matches));
            events.push(mq.matches,query.matches,other.matches)
        "#,
        )
        .unwrap();
        rt.reduced_motion = true;
        rt.queries.last_preferences_check = Some(std::time::Instant::now());
        assert!(tick(&mut rt));
        let v = rt
            .eval_script(
                r#"
            events.push(mq.matches,query.matches,other.matches,
                document.getElementById('box').offsetWidth);events.join('|')
        "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&v),
            "false|false|true|true|true|true|false|58"
        );
    }

    #[test]
    fn managed_reduced_motion_is_not_overwritten_by_os_poll() {
        let mut rt = JsRuntime::new(
            parse_html(
                "<style>@media (prefers-reduced-motion: reduce){ div {width:72px} }</style><div id=box></div>",
            ),
            Url::parse("https://site.test/").unwrap(),
            HttpClient::new(),
        );
        // Explicitly manage reduced_motion to `true` and clear the poll timestamp so
        // an unmanaged VM would poll ferrum_platform::reduced_motion() immediately.
        rt.initialize_reduced_motion(true);
        rt.queries.last_preferences_check = None;
        tick(&mut rt);
        assert!(rt.reduced_motion);

        rt.eval_script(
            r#"
            window.__log = [];
            const mq = matchMedia('(prefers-reduced-motion: reduce)');
            window.__log.push(mq.matches);
            mq.addEventListener('change', ev => window.__log.push('change:' + ev.matches));
            "#,
        )
        .unwrap();

        // Force another OS-poll window to be elapsed; managed value must NOT change.
        rt.queries.last_preferences_check = None;
        assert!(!tick(&mut rt));
        assert!(rt.reduced_motion);

        // Host switches preference to false -> triggers change event and restyle.
        assert!(rt.set_reduced_motion(false));
        assert!(rt.queries.pending(&rt));
        assert!(tick(&mut rt));
        assert!(!rt.reduced_motion);

        // Host switches back to true -> triggers change event and restyle.
        assert!(rt.set_reduced_motion(true));
        assert!(tick(&mut rt));
        assert!(rt.reduced_motion);
        let out = rt
            .eval_script("window.__log.concat(document.getElementById('box').offsetWidth).join('|')")
            .unwrap();
        assert_eq!(
            rt.val_to_string(&out),
            "true|change:false|change:true|72"
        );
    }

    #[test]
    fn universal_reduced_motion_is_inert_but_preserves_computed_values_and_real_effects() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<!doctype html><style>
                @keyframes pulse { from { opacity: 0; } to { opacity: 1; } }
                @media (prefers-reduced-motion: reduce) {
                    *, ::before, ::after {
                        animation-delay: -0.01ms !important;
                        animation-duration: 0.01ms !important;
                        animation-iteration-count: 1 !important;
                        transition-duration: 0ms !important;
                    }
                }
                #dot::before { content: ''; animation: pulse 3s infinite; }
                #real { animation: pulse 3s infinite; }
                #plain { transition: color 1s; color: red; }
                #plain.go { color: blue; }
                </style><div id=dot></div><div id=real></div><div id=plain>x</div>"#,
            ),
            Url::parse("https://site.test/").unwrap(),
            HttpClient::new(),
        );
        rt.initialize_reduced_motion(true);
        let out = rt
            .eval_script(
                r#"
                const plain = document.getElementById('plain');
                const cs = getComputedStyle(plain);
                const before = getComputedStyle(document.getElementById('dot'), '::before');
                plain.className = 'go';
                const after = getComputedStyle(plain);
                [
                    matchMedia('(prefers-reduced-motion: reduce)').matches,
                    cs.animationName, cs.animationDuration, cs.animationDelay,
                    cs.animationIterationCount, cs.transitionDuration,
                    before.animationName, before.animationDuration, before.animationDelay,
                    after.color,
                    plain.getAnimations().length,
                    document.getElementById('real').getAnimations().length,
                    document.getElementById('dot').getAnimations().length
                ].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&out),
            "true|none|0.00001s|-0.00001s|1|0s|pulse|0.00001s|-0.00001s|\
             rgb(0, 0, 255)|0|1|1"
        );
    }
}
