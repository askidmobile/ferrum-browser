//! CSS Cascade 5 §6.4. Layer order belongs to a tree, not a single sheet.
use super::{HashMap, MatchedDecl, MediaViewport, Stylesheet, matches_media_query};

type Level = (u8, u32);

/// CSS Cascade 5 §7.3.5. An important revert-layer also discards the
/// layer's normal declarations and everything between the two levels.
/// Capture just the requested normal boundaries while traversing the
/// cascade. A layer with no normal declaration still has a boundary.
pub(super) struct Rollback<'a, T> {
    requested: &'a [Level],
    saved: Vec<T>,
    current: Option<(Level, T)>,
}

impl<'a, T: Clone> Rollback<'a, T> {
    pub(super) fn new(requested: &'a [Level]) -> Self {
        Self {
            requested,
            saved: Vec::new(),
            current: None,
        }
    }

    pub(super) fn enter(&mut self, decl: &MatchedDecl<'_>, snapshot: impl FnOnce() -> T) {
        let level = (decl.key.0, decl.key.3);
        if self
            .current
            .as_ref()
            .is_some_and(|(previous, _)| *previous == level)
        {
            return;
        }
        let before = snapshot();
        while self
            .requested
            .get(self.saved.len())
            .is_some_and(|&target| target <= level)
        {
            self.saved.push(before.clone());
        }
        self.current = Some((level, before));
    }

    pub(super) fn before(&self, decl: &MatchedDecl<'_>) -> Option<&T> {
        if decl.decl.important && decl.key.2 == 0 {
            let index = self.requested.binary_search(&decl.normal_layer).ok()?;
            return self.saved.get(index);
        }
        // Important element-attached styles keep intervening important
        // author rules, unlike an important declaration in a sheet.
        self.current.as_ref().map(|(_, style)| style)
    }
}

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
    fn important_rollback_excludes_normal_and_intervening_layers_in_both_passes() {
        assert_eq!(
            width(&["div { width:20px; width:revert-layer!important }"]),
            -1.
        );
        assert_eq!(
            width(&[
                "@layer low, middle, high; @layer low{div{width:17px}}",
                "@layer middle{div{width:revert-layer!important}}",
                "@layer high{div{width:35px!important}}",
            ]),
            17.
        );
        let doc = parse_html(
            "<body><div id=item></div><div id=inline style='width:20px;width:revert-layer!important;
             height:36px;height:revert-layer!important'></div>",
        );
        let sheet = parse_stylesheet(
            "
            @layer low, middle, high;
            @layer low { div { width:17px; font-size:12px } }
            @layer middle {
                #item { width:20px; font-size:22px; width:revert-layer!important;
                        font-size:revert-layer!important }
            }
            @layer high { div { width:75px!important; font-size:30px!important } }
            #item { height:2em }
            #inline { height:15px }
        ",
        );
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport::default(),
            &InteractionState::default(),
        );
        let item = &styles[&doc.get_element_by_id("item").unwrap()];
        assert_eq!(item.width.resolve_or(300., -1.), 17.);
        assert_eq!(item.font_size, 12.);
        assert_eq!(item.height.resolve_or(300., -1.), 24.);
        assert_eq!(
            styles[&doc.get_element_by_id("inline").unwrap()]
                .height
                .resolve_or(300., -1.),
            15.
        );
        assert_eq!(
            styles[&doc.get_element_by_id("inline").unwrap()]
                .width
                .resolve_or(300., -1.),
            75.
        );
    }

    #[test]
    fn important_inline_revert_layer_resets_only_the_covered_components() {
        let doc = parse_html(r#"<body>
            <div id="partial" style="margin:20px;margin-left:revert-layer!important"></div>
            <div id="whole" style="margin-left:20px;margin:revert-layer!important"></div>
            <div id="sheet" style="margin:20px;margin-left:revert-layer!important"></div>
            <div id="var" style="--m:10px 11px 12px 13px;margin:var(--m);margin-left:revert-layer!important"></div>
            <div id="rtl" style="margin:20px;margin-inline-start:revert-layer!important;direction:rtl"></div>
            <div id="font" style="font:20px serif;font-size:revert-layer!important;width:2em"></div>
            <div id="border" style="border:4px solid red;border-left-color:revert-layer!important"></div>
        </body>"#);
        let sheet = parse_stylesheet(r#"
            div { margin:1px 2px 3px 7px; font-size:12px; border-left-color:blue }
            #sheet { margin-left:9px !important }
        "#);
        let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
        let style = |id| &styles[&doc.get_element_by_id(id).unwrap()];
        for (id, expected) in [
            ("partial", [20., 20., 20., 7.]),
            ("whole", [1., 2., 3., 7.]),
            ("sheet", [20., 20., 20., 9.]),
            ("var", [10., 11., 12., 7.]),
            ("rtl", [20., 2., 20., 20.]),
        ] {
            let s = style(id);
            let sides = [&s.margin_top, &s.margin_right, &s.margin_bottom, &s.margin_left];
            assert_eq!(sides.map(|v| v.resolve_or(300., -1.)), expected, "{id}");
        }
        assert_eq!(style("font").font_size, 12.);
        assert_eq!(style("font").width.resolve_or(300., -1.), 24.);
        assert_eq!(style("border").border_left_color, crate::CssColor::rgb(0, 0, 255));
        assert_eq!(style("border").border_top_color, crate::CssColor::rgb(255, 0, 0));
        assert_eq!(style("border").border_left_width, 4.);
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
