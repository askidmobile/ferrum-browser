//! Resolve normal leading only after @font-face selection. A percentage or
//! a number has already been resolved by the cascade and is left intact.
//! Cache by family and face for this pass only. A late web font must be
//! able to replace the previously used fallback on the next layout.
use ferrum_css::ComputedStyle;
use ferrum_html::NodeId;
use ferrum_render::FontSystem;
use std::collections::HashMap;

type Faces = HashMap<(u32, u16, bool), f32>;
pub fn resolve_line_heights(styles: &mut HashMap<NodeId, ComputedStyle>, fonts: &mut FontSystem) {
    let mut families = HashMap::<String, Faces>::new();
    for st in styles.values_mut() {
        if st.has_normal_line_height() {
            let family = &st.font_family;
            let faces = if let Some(faces) = families.get_mut(family) {
                faces
            } else {
                families.entry(family.clone()).or_default()
            };
            let height = *faces
                .entry((st.font_size.to_bits(), st.font_weight, st.italic))
                .or_insert_with(|| {
                    fonts.normal_line_height(family, st.font_size, st.font_weight, st.italic)
                });
            if height != st.line_height {
                st.line_height = height;
            }
        }
        // Generated inline boxes have their own font shorthand and size.
        for after in [false, true] {
            let part = if after {
                &st.after_block
            } else {
                &st.before_block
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
                let part = if after {
                    &mut st.after_block
                } else {
                    &mut st.before_block
                };
                part.as_mut().unwrap().line_height = height;
            }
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
}
