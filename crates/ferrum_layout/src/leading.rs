//! Resolve normal leading only after @font-face selection. A percentage or
//! a number has already been resolved by the cascade and is left intact.
//! Cache by family and face for this pass only. A late web font must be
//! able to replace the previously used fallback on the next layout.
use ferrum_css::ComputedStyle;
use ferrum_html::NodeId;
use ferrum_render::FontSystem;
use std::collections::HashMap;

type Faces = HashMap<(u32, u16, bool), f32>;

/// Single-entry memo for the common case where a whole run of elements shares
/// one font family/size/weight/italic tuple (e.g. a list of uniform items).
struct LastFace {
    family: String,
    size_bits: u32,
    weight: u16,
    italic: bool,
    height: f32,
}

fn resolve_style(
    st: &mut ComputedStyle,
    fonts: &mut FontSystem,
    families: &mut HashMap<String, Faces>,
    last: &mut Option<LastFace>,
) {
    if st.has_normal_line_height() {
        let size_bits = st.font_size.to_bits();
        let cached = last.as_ref().and_then(|l| {
            (l.size_bits == size_bits
                && l.weight == st.font_weight
                && l.italic == st.italic
                && l.family == st.font_family)
                .then_some(l.height)
        });
        let height = match cached {
            Some(height) => height,
            None => {
                let family = &st.font_family;
                let faces = if let Some(faces) = families.get_mut(family) {
                    faces
                } else {
                    families.entry(family.clone()).or_default()
                };
                let height = *faces
                    .entry((size_bits, st.font_weight, st.italic))
                    .or_insert_with(|| {
                        fonts.normal_line_height(family, st.font_size, st.font_weight, st.italic)
                    });
                if let Some(face) = last.as_mut() {
                    face.family.clear();
                    face.family.push_str(&st.font_family);
                    face.size_bits = size_bits;
                    face.weight = st.font_weight;
                    face.italic = st.italic;
                    face.height = height;
                } else {
                    *last = Some(LastFace {
                        family: st.font_family.clone(),
                        size_bits,
                        weight: st.font_weight,
                        italic: st.italic,
                        height,
                    });
                }
                height
            }
        };
        if height != st.line_height {
            st.line_height = height;
        }
    }
    // Generated and typographic pseudo-elements have their own font shorthand and size.
    for kind in 0..4u8 {
        let part = match kind {
            0 => &st.before_block,
            1 => &st.after_block,
            2 => &st.first_letter,
            _ => &st.first_line,
        };
        let Some(pseudo) = part.as_ref().filter(|p| p.has_normal_line_height()) else {
            continue;
        };
        let height = fonts.normal_line_height(
            &pseudo.font_family,
            pseudo.font_size,
            pseudo.font_weight,
            pseudo.italic,
        );
        if height != pseudo.line_height {
            let part = match kind {
                0 => &mut st.before_block,
                1 => &mut st.after_block,
                2 => &mut st.first_letter,
                _ => &mut st.first_line,
            };
            part.as_mut().unwrap().line_height = height;
        }
    }
}

pub fn resolve_line_heights(styles: &mut HashMap<NodeId, ComputedStyle>, fonts: &mut FontSystem) {
    let mut families = HashMap::<String, Faces>::new();
    let mut last = None;
    for st in styles.values_mut() {
        resolve_style(st, fonts, &mut families, &mut last);
    }
}

/// Resolve only the given nodes (freshly recomputed by a localized cascade
/// delta). Line heights already resolved for unchanged nodes stay cached.
pub fn resolve_line_heights_for(
    styles: &mut HashMap<NodeId, ComputedStyle>,
    fonts: &mut FontSystem,
    ids: &[NodeId],
) {
    let mut families = HashMap::<String, Faces>::new();
    let mut last = None;
    for id in ids {
        if let Some(st) = styles.get_mut(id) {
            resolve_style(st, fonts, &mut families, &mut last);
        }
    }
}

/// Cached variant: skips nodes whose resolved line height is already in the
/// persistent cascade snapshot for the current font epoch. On a font change
/// every style is resolved once and written back to the cache.
pub fn resolve_line_heights_cached(
    cache: &mut ferrum_css::style::StyleCache,
    styles: &mut HashMap<NodeId, ComputedStyle>,
    fonts: &mut FontSystem,
) {
    let epoch = fonts.metrics_epoch();
    if cache.line_height_epoch() != Some(epoch) {
        resolve_line_heights(styles, fonts);
        cache.adopt_resolved_line_heights(styles, epoch, true);
    } else {
        if !cache.fresh_nodes().is_empty() {
            resolve_line_heights_for(styles, fonts, cache.fresh_nodes());
            cache.adopt_resolved_line_heights(styles, epoch, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_css::{InteractionState, MediaViewport, compute_styles, parse_stylesheet};
    use ferrum_html::parse_html;

    #[test]
    fn a_number_inherits_as_a_factor_and_a_percentage_as_a_length() {
        let html = "<div><i id=n></i></div><div class=p><i id=p></i></div><div class=l><i id=l></i></div><div class=a><i id=a></i></div>";
        let doc = parse_html(html);
        let css = r#"div{font-size:16px;line-height:1.5}
            div.p{line-height:150%}div.l{line-height:12px}div.a{line-height:normal}
            i{font-size:24px}#n{line-height:inherit}#p{line-height:unset}"#;
        let mut styles = compute_styles(
            &doc,
            &[parse_stylesheet(css)],
            MediaViewport {
                width: 640.,
                height: 480.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        resolve_line_heights(&mut styles, &mut fonts);
        let get = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(get("n").line_height, 36.);
        assert_eq!(get("p").line_height, 24.);
        assert_eq!(get("l").line_height, 12.);
        let auto = get("a");
        assert!(auto.has_normal_line_height());
        assert_eq!(
            auto.line_height,
            fonts.normal_line_height(&auto.font_family, 24., auto.font_weight, auto.italic)
        );
    }

    #[test]
    fn resolves_normal_line_height_for_first_letter_and_first_line() {
        let doc = parse_html("<p id='p'>Hello</p>");
        let css = "#p { font-size: 16px; } #p::first-letter { float: left; font-size: 32px; } #p::first-line { font-size: 20px; }";
        let mut styles = compute_styles(
            &doc,
            &[parse_stylesheet(css)],
            MediaViewport {
                width: 640.,
                height: 480.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        resolve_line_heights(&mut styles, &mut fonts);
        let p = &styles[&doc.get_element_by_id("p").unwrap()];
        let fl = p.first_letter.as_deref().expect("first-letter style");
        let fline = p.first_line.as_deref().expect("first-line style");
        assert_eq!(
            fl.line_height,
            fonts.normal_line_height(&fl.font_family, 32., fl.font_weight, fl.italic)
        );
        assert_eq!(
            fline.line_height,
            fonts.normal_line_height(&fline.font_family, 20., fline.font_weight, fline.italic)
        );
    }

    #[test]
    fn last_face_memo_matches_family_weight_italic_and_size() {
        let doc = parse_html(
            "<div id=a style='font-size:16px'>a</div>\
             <div id=b style='font-size:18px'>b</div>\
             <div id=c style='font-size:16px;font-weight:700'>c</div>\
             <div id=d style='font-size:16px;font-style:italic'>d</div>\
             <div id=e style='font-size:16px;font-family:serif'>e</div>",
        );
        let vp = MediaViewport {
            width: 640.,
            height: 480.,
            ..Default::default()
        };
        let mut styles = compute_styles(&doc, &[], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        // Expected heights come from a fresh memo for every node: a stale
        // single-entry memo (wrong family/size/weight/italic) would differ.
        let expected: HashMap<ferrum_html::NodeId, f32> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .map(|id| {
                let nid = doc.get_element_by_id(id).unwrap();
                let st = &styles[&nid];
                (
                    nid,
                    fonts.normal_line_height(
                        &st.font_family,
                        st.font_size,
                        st.font_weight,
                        st.italic,
                    ),
                )
            })
            .collect();
        resolve_line_heights(&mut styles, &mut fonts);
        for (nid, height) in expected {
            assert_eq!(
                styles[&nid].line_height, height,
                "memo reused a face across a different font tuple for {nid:?}"
            );
        }
    }

    #[test]
    fn cached_resolution_keeps_fresh_node_list_and_updates_cached_styles() {
        let doc = parse_html("<div id=a>a</div><div id=b>b</div><div id=c>c</div>");
        let vp = MediaViewport {
            width: 640.,
            height: 480.,
            ..Default::default()
        };
        let mut cache = ferrum_css::style::StyleCache::default();
        let mut styles = cache.compute(&doc, &[], vp, &InteractionState::default());
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let c = doc.get_element_by_id("c").unwrap();
        for id in [a, b, c] {
            assert!(
                styles[&id].has_normal_line_height(),
                "fixture node must use normal line-height"
            );
        }
        let mut fonts = FontSystem::new();
        resolve_line_heights_cached(&mut cache, &mut styles, &mut fonts);
        // The adopted snapshot must expose the exact fresh-node list on the
        // incremental path (a Vec clone/move must not empty it).
        let fresh = cache.fresh_nodes().to_vec();
        assert!(fresh.contains(&a) && fresh.contains(&b) && fresh.contains(&c));
        let height_a = styles[&a].line_height;
        let height_b = styles[&b].line_height;
        assert!(height_a > 0.0 && height_b > 0.0);
        // Re-resolve only the fresh nodes against a changed style map (as the
        // incremental cascade does) and adopt it again: the cache must keep
        // the fresh list and write the new heights back.
        let mut next = styles.clone();
        next.get_mut(&a).unwrap().font_size = 40.0;
        next.get_mut(&a).unwrap().line_height = 0.0;
        resolve_line_heights_for(&mut next, &mut fonts, cache.fresh_nodes());
        assert!(next[&a].line_height > height_a);
        assert_eq!(next[&b].line_height, height_b);
        let epoch = fonts.metrics_epoch();
        cache.adopt_resolved_line_heights(&next, epoch, false);
        assert_eq!(cache.fresh_nodes(), fresh.as_slice());
        assert_eq!(cache.line_height_epoch(), Some(epoch));
        // A different font metrics epoch must re-resolve every node and adopt
        // the whole map, while keeping the cached fresh list intact.
        let mut fonts2 = FontSystem::new();
        assert_ne!(fonts2.metrics_epoch(), epoch);
        let mut all = next.clone();
        for id in [a, b, c] {
            all.get_mut(&id).unwrap().line_height = 0.0;
        }
        resolve_line_heights(&mut all, &mut fonts2);
        let epoch2 = fonts2.metrics_epoch();
        cache.adopt_resolved_line_heights(&all, epoch2, true);
        assert_eq!(cache.line_height_epoch(), Some(epoch2));
        assert_eq!(cache.fresh_nodes(), fresh.as_slice());
        // The next cached resolution with a newer metrics epoch must resolve
        // every node again and adopt the whole map (not only fresh nodes).
        let mut fonts3 = FontSystem::new();
        let epoch3 = fonts3.metrics_epoch();
        assert_ne!(epoch3, epoch2);
        resolve_line_heights_cached(&mut cache, &mut all, &mut fonts3);
        assert_eq!(cache.line_height_epoch(), Some(epoch3));
        assert_eq!(cache.fresh_nodes(), fresh.as_slice());
        for nid in [a, b, c] {
            let st = &all[&nid];
            let expected = fonts3.normal_line_height(
                &st.font_family,
                st.font_size,
                st.font_weight,
                st.italic,
            );
            assert_eq!(
                st.line_height, expected,
                "new metrics epoch must re-resolve the node's normal line height"
            );
        }
        assert!(
            all.values().all(|st| st.line_height > 0.0),
            "every adopted node keeps a resolved positive height"
        );
    }
}
