//! Live matchMedia results use the same CSS evaluator as style resolution.
use crate::{JsRuntime, JsVal, ObjId, channels, events, value::ObjectKind};
use ferrum_css::{MediaViewport, parser::matches_media_query};

struct Query {
    id: ObjId,
    text: String,
    last: bool,
}
#[derive(Default)]
pub(crate) struct Queries {
    changes: Vec<Query>,
    viewport: Option<(f32, f32, bool, bool)>,
    last_preferences_check: Option<std::time::Instant>,
}
impl Queries {
    pub fn roots(&self, rt: &JsRuntime) -> impl Iterator<Item = ObjId> + '_ {
        let observed = self
            .changes
            .iter()
            .filter(|q| {
                rt.events.observes_any(q.id)
                    || matches!(
                        rt.heap[q.id.0].props.get("onchange").map(|s| &s.value),
                        Some(JsVal::Object(_))
                    )
            })
            .map(|q| q.id)
            .collect::<Vec<_>>();
        observed.into_iter()
    }
    pub fn sweep(&mut self, marked: &[bool]) {
        self.changes.retain(|q| marked.get(q.id.0) == Some(&true));
    }
}
fn viewport(rt: &JsRuntime) -> MediaViewport {
    MediaViewport {
        width: rt.viewport_size.0,
        height: rt.viewport_size.1,
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    }
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if rt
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
    let vp = viewport(rt);
    let key = Some((vp.width, vp.height, vp.dark_mode, vp.reduced_motion));
    if rt.queries.viewport == key {
        return false;
    }
    rt.queries.viewport = key;
    let mut changed = vec![];
    for q in &mut rt.queries.changes {
        let matches = matches_media_query(&q.text, vp);
        if q.last != matches {
            changed.push((q.id, q.text.clone(), matches));
            q.last = matches;
        }
    }
    let fired = !changed.is_empty();
    for (id, text, matches) in changed {
        let ev = events::create_as(rt, "MediaQueryListEvent", "change", true);
        rt.set_prop_raw(ev, "matches", JsVal::Bool(matches));
        rt.set_prop_raw(ev, "media", JsVal::str(text));
        events::dispatch(rt, id, ev);
        rt.drain_microtasks();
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
            && let Some(q) = rt.queries.changes.iter().find(|q| q.id == id)
        {
            return Ok(JsVal::Bool(matches_media_query(&q.text, viewport(rt))));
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
        let last = matches_media_query(&text, viewport(rt));
        let id = rt.alloc_obj(
            Some(rt.dom_interfaces["MediaQueryList"]),
            ObjectKind::Ordinary,
        );
        rt.queries.changes.push(Query { id, text, last });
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
}
