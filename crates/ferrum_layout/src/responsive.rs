//! Selection of the resource shared by layout, the compositor and HTMLImageElement.
use ferrum_css::{MediaViewport, UnitContext, parser::matches_media_query, values::parse_px};
use ferrum_html::{Document, NodeId};

fn source_size(list: &str, viewport: MediaViewport) -> f32 {
    let ctx = UnitContext {
        viewport_w: viewport.width,
        viewport_h: viewport.height,
        ..UnitContext::default()
    };
    for entry in list.split(',').take(64) {
        let entry = entry.trim();
        let mut depth = 0;
        let mut start = 0;
        for (i, c) in entry.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                c if c.is_ascii_whitespace() && depth == 0 => start = i + 1,
                _ => {}
            }
        }
        let (query, length) = entry.split_at(start);
        if length.len() <= 512
            && let Some(px) = parse_px(length, ctx)
            && px.is_finite()
            && px > 0.
            && (query.is_empty() || matches_media_query(query.trim(), viewport))
        {
            return px;
        }
    }
    viewport.width.max(1.)
}

fn candidate<'a>(
    list: &'a str,
    fallback: Option<&'a str>,
    sizes: &str,
    viewport: MediaViewport,
    target: f32,
) -> Option<(&'a str, f32)> {
    let mut rest = list;
    let mut selected = None;
    let mut widths = false;
    let mut unit = false;
    let mut size = None;
    let consider = |best: &mut Option<(&'a str, f32)>, src: &'a str, density: f32| {
        if density.is_finite()
            && density > 0.
            && best.is_none_or(|(_, b)| {
                if b < target {
                    density > b
                } else {
                    density >= target && density < b
                }
            })
        {
            *best = Some((src, density));
        }
    };
    for _ in 0..512 {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        // Commas in a data URL belong to the URL. A trailing comma ends
        // a descriptor-less candidate.
        let end = rest
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let (token, tail) = rest.split_at(end);
        let src = token.trim_end_matches(',');
        let desc;
        if src.len() != token.len() {
            desc = "";
            rest = tail;
        } else {
            let (fields, next) = tail.split_once(',').unwrap_or((tail, ""));
            desc = fields.trim();
            rest = next;
        }
        if src.is_empty() || desc.len() > 64 {
            continue;
        }
        let d = if let Some(width) = desc.strip_suffix('w') {
            let Ok(w) = width.parse::<u32>() else {
                continue;
            };
            if w == 0 {
                continue;
            }
            widths = true;
            w as f32 / *size.get_or_insert_with(|| source_size(sizes, viewport))
        } else if let Some(scale) = desc.strip_suffix('x') {
            let Ok(d) = scale.parse::<f32>() else {
                continue;
            };
            d
        } else if desc.is_empty() {
            1.
        } else {
            continue;
        };
        unit |= d == 1.;
        consider(&mut selected, src, d);
    }
    if !widths
        && !unit
        && let Some(fallback) = fallback
    {
        consider(&mut selected, fallback, 1.);
    }
    selected
}

fn supported(mime: &str) -> bool {
    matches!(
        mime.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "" | "image/png"
            | "image/apng"
            | "image/jpeg"
            | "image/gif"
            | "image/svg+xml"
            | "image/x-icon"
            | "image/bmp"
            | "image/webp"
    )
}

pub fn select_image_source(
    doc: &Document,
    id: NodeId,
    vp: MediaViewport,
    scale: f32,
) -> Option<(&str, f32)> {
    let img = doc.as_element(id)?;
    if img.tag_name != "img" {
        return None;
    }
    let sizes = img.get_attr("sizes").unwrap_or("");
    if let Some(parent) = doc.nodes[id.0].parent
        && doc
            .as_element(parent)
            .is_some_and(|el| el.tag_name == "picture")
    {
        for sid in doc.element_children(parent) {
            if sid == id {
                break;
            }
            let Some(source) = doc.as_element(sid) else {
                continue;
            };
            if source.tag_name != "source" || !supported(source.get_attr("type").unwrap_or("")) {
                continue;
            }
            let media = source.get_attr("media").unwrap_or("").trim();
            if !media.is_empty() && !matches_media_query(media, vp) {
                continue;
            }
            if let Some(list) = source.get_attr("srcset")
                && let Some(sel) = candidate(
                    list,
                    None,
                    source.get_attr("sizes").unwrap_or(sizes),
                    vp,
                    scale,
                )
            {
                return Some(sel);
            }
        }
    }
    let fallback = img.get_attr("src").map(str::trim).filter(|s| !s.is_empty());
    candidate(
        img.get_attr("srcset").unwrap_or_default(),
        fallback,
        sizes,
        vp,
        scale,
    )
}

pub(crate) fn current_image(doc: &Document, id: NodeId) -> Option<(&str, f32)> {
    if let Some(selected) = doc.image_sources.get(&id) {
        return Some((selected.key(), selected.density));
    }
    let el = doc.as_element(id)?;
    let src = el
        .get_attr("src")
        .filter(|s| !s.is_empty())
        .or_else(|| el.get_attr("srcset").and_then(crate::first_srcset_url))?;
    Some((src, 1.))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn viewport(width: f32) -> MediaViewport {
        MediaViewport {
            width,
            height: 700.,
            dark_mode: false,
            reduced_motion: false,
        }
    }
    #[test]
    fn picture_media_and_density() {
        let doc = ferrum_html::parse_html(
            r#"<picture><source type="image/unsupported" srcset="no.gif"><source media="(min-width: 800px)" sizes="(min-width:1100px) 600px, 50vw" srcset="a.png 500w, b.png 800w"><img id=i src="c.png" srcset="data:image/png;base64,QUJD 2x"></picture>"#,
        );
        let id = doc.get_element_by_id("i").unwrap();
        assert_eq!(
            select_image_source(&doc, id, viewport(1000.), 1.),
            Some(("a.png", 1.))
        );
        assert_eq!(
            select_image_source(&doc, id, viewport(1150.), 1.),
            Some(("b.png", 800. / 600.))
        );
        assert_eq!(
            select_image_source(&doc, id, viewport(520.), 1.),
            Some(("c.png", 1.))
        );
        assert_eq!(
            select_image_source(&doc, id, viewport(520.), 1.5),
            Some(("data:image/png;base64,QUJD", 2.))
        );
    }

    #[test]
    fn picture_skips_avif_for_webp_fallback() {
        let doc = ferrum_html::parse_html(
            r#"<picture><source type="image/avif" srcset="bad.avif"><source type="image/webp" srcset="good.webp"><img id="i" src="fallback.png"></picture>"#,
        );
        let id = doc.get_element_by_id("i").unwrap();
        assert_eq!(
            select_image_source(&doc, id, viewport(1000.), 1.),
            Some(("good.webp", 1.))
        );
    }
}
