//! CSS Cascade 5 §6.4. Layer order belongs to a tree, not a single sheet.
use super::{HashMap, MediaViewport, Stylesheet, matches_media_query};

/// Convert the sheet-local declaration IDs to cascade ranks. The empty name
/// represents an anonymous block and never enters the name table.
pub(super) fn ranks(sheets: &[&Stylesheet], viewport: MediaViewport) -> Vec<Vec<u32>> {
    if sheets.iter().all(|sheet| sheet.layers.is_empty()) {
        return Vec::new();
    }
    let mut by_name = HashMap::new();
    let mut media = HashMap::new();
    let mut children: Vec<Vec<usize>> = vec![Vec::new()];
    let mut indices = Vec::with_capacity(sheets.len());
    for (s, sheet) in sheets.iter().enumerate() {
        let mut ids = Vec::with_capacity(sheet.layers.len());
        for layer in &sheet.layers {
            if let Some(query) = &layer.media
                && !*media
                    .entry(query)
                    .or_insert_with(|| matches_media_query(query, viewport))
            {
                ids.push(0);
                continue;
            }
            let mut parent = layer.parent.map_or(0, |id| ids[id]);
            for name in &layer.names {
                let key = (s == 0, sheet.scope, parent, name.as_str());
                if let Some(&node) = by_name.get(&key) {
                    parent = node;
                    continue;
                }
                let node = children.len();
                children.push(Vec::new());
                children[parent].push(node);
                if !name.is_empty() {
                    by_name.insert(key, node);
                }
                parent = node;
            }
            ids.push(parent);
        }
        indices.push(ids);
    }
    // In postorder, each layer's direct declarations follow all its nested
    // layers. Use an explicit stack even for long dotted layer names.
    let mut rank = vec![u32::MAX; children.len()];
    let mut next = 0;
    let mut stack = vec![(0, false)];
    while let Some((node, visited)) = stack.pop() {
        if visited {
            rank[node] = next;
            next += 1;
        } else {
            stack.push((node, true));
            stack.extend(children[node].iter().rev().map(|&child| (child, false)));
        }
    }
    indices
        .into_iter()
        .map(|ids| ids.into_iter().map(|id| rank[id]).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::{InteractionState, MediaViewport, compute_styles, parse_stylesheet};
    use ferrum_html::parse_html;

    fn width(css: &[&str]) -> f32 {
        let doc = parse_html("<body><div id=item class=card></div>");
        let sheets: Vec<_> = css.iter().map(|s| parse_stylesheet(s)).collect();
        let styles = compute_styles(
            &doc,
            &sheets,
            MediaViewport::default(),
            &InteractionState::default(),
        );
        styles[&doc.get_element_by_id("item").unwrap()]
            .width
            .resolve_or(300., -1.)
    }

    #[test]
    fn layer_order_precedes_specificity_and_reverses_for_important() {
        assert_eq!(
            width(&["div{width:40px}@layer lib{#item{width:90px}}"]),
            40.
        );
        assert_eq!(
            width(&[
                "@layer base, app;",
                "@layer app{div{width:120px}}@layer base{#item{width:50px}}",
            ]),
            120.
        );
        assert_eq!(
            width(&[
                "@layer base, app;@layer base{div{width:50px!important}}",
                "@layer app{#item{width:120px!important}}#item{width:90px!important}",
            ]),
            50.
        );
    }

    #[test]
    fn nested_anonymous_reopened_and_conditional_layers() {
        assert_eq!(
            width(&[
                "@layer a.child, b; @layer b{div{width:50px}}",
                "@layer a{ @layer child{#item{width:100px}} }",
            ]),
            50.
        );
        assert_eq!(
            width(&[
                "@layer a.x,a.y;@layer a{ @layer y{div{width:70px}} }",
                "@layer a.x{#item{width:100px}}",
            ]),
            70.
        );
        assert_eq!(
            width(&["@layer a{div{width:20px}@layer child{#item{width:60px}}}"]),
            20.
        );
        assert_eq!(
            width(&["@layer{#item{width:40px}}@layer{div{width:60px}}"]),
            60.
        );
        assert_eq!(
            width(&[
                "@media (max-width:1px){ @layer last; } @layer first{#item{width:10px}}",
                "@layer last{div{width:30px}}"
            ]),
            30.
        );
        assert_eq!(
            width(&[
                "@layer first,second; @layer second{div{width:120px}}",
                "@layer first{div{width:75px}} @layer second{.card{width:revert-layer}}"
            ]),
            75.
        );
    }
}
