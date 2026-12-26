//! Reuse line breaking and glyph placement for unchanged text blocks.
//! The containing flow still places each block, so following siblings,
//! scroll bounds, sticky constraints and hit testing see current geometry.
use super::*;
use std::collections::HashSet;

/// A feed-style document carries tens of thousands of text blocks; the cache
/// must cover them all or every pass re-shapes the uncached tail. Worst-case
/// memory is bounded by `MAX_BLOCKS * MAX_TEXT` characters plus runs, and the
/// post-pass retain drops everything the document stopped using.
const MAX_BLOCKS: usize = 32768;
const MAX_RUNS: usize = 131072;
const MAX_TEXT: usize = 2048;

struct Lines {
    owner: NodeId,
    text: String,
    style: ComputedStyle,
    origin: (f32, f32),
    width: f32,
    height: f32,
    baseline: Option<f32>,
    runs: Vec<TextRun>,
    used: bool,
}

#[derive(Default)]
pub struct TextLayoutCache {
    entries: HashMap<NodeId, Lines>,
    run_count: usize,
    font_epoch: u64,
    hits: usize,
}

impl TextLayoutCache {
    /// Reuse is document-local and expires after one unreferenced layout.
    pub fn build(&mut self, ctx: LayoutContext<'_>) -> LayoutTree {
        let tree = self.build_raw_with_roots(ctx, None, HashSet::new(), true, true);
        self.finish_retain(false);
        tree
    }

    /// Pass core without the retain-on-use sweep. Incremental updates call
    /// this and finish with [`TextLayoutCache::finish_retain`]: unchanged
    /// subtrees skip their inline batches, so a plain retain would drop
    /// their still-valid entries.
    pub(crate) fn build_raw_with_roots(
        &mut self,
        ctx: LayoutContext<'_>,
        update: Option<&mut LayoutTree>,
        style_dirty_roots: HashSet<NodeId>,
        style_dirty_all: bool,
        resolve_ch: bool,
    ) -> LayoutTree {
        let epoch = ctx.fonts.metrics_epoch();
        if self.font_epoch != epoch {
            self.entries.clear();
            self.run_count = 0;
            self.font_epoch = epoch;
        }
        self.hits = 0;
        build_with_cache(
            ctx,
            Some(self),
            update,
            style_dirty_roots,
            style_dirty_all,
            resolve_ch,
        )
    }

    /// Removes entries for DOM nodes dropped this pass. Incremental passes
    /// keep live entries (their boxes may not have re-run their batches),
    /// but removed nodes' text and runs must not accumulate toward the
    /// cache limits.
    pub fn remove_entries(&mut self, ids: &[NodeId]) {
        for id in ids {
            if let Some(lines) = self.entries.remove(id) {
                self.run_count -= lines.runs.len();
            }
        }
    }

    /// Drops entries no box referenced this pass. Incremental passes keep
    /// everything (their next full layout prunes naturally).
    pub(crate) fn finish_retain(&mut self, keep_all: bool) {
        if keep_all {
            for lines in self.entries.values_mut() {
                lines.used = false;
            }
            return;
        }
        self.entries.retain(|_, lines| {
            if std::mem::take(&mut lines.used) {
                true
            } else {
                self.run_count -= lines.runs.len();
                false
            }
        });
    }

    /// Number of inline formatting operations skipped in the last pass.
    pub fn reused_blocks(&self) -> usize {
        self.hits
    }
}

// Only one direct text node with no generated content, floats, inline
// wrappers, column fragmentation or inherited typographic overrides. These
// restrictions also rule out side effects in the positioned-fragment tables.
// Outer floats shorten line boxes inside the reflowed block without changing
// the key below, so float-aware line breaking must not reuse cached lines.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout_batch(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[FlowItem],
    x: f32,
    y: f32,
    width: f32,
    cb: Rect,
    before: bool,
    after: bool,
    typo: Option<&TypoPropagation>,
) -> f32 {
    let key = match (parent.dom_node, items) {
        (Some(owner), [FlowItem::Node(id)])
            if ctx.text_cache.is_some()
                && !before
                && !after
                && typo.is_none()
                && ctx.outer_floats.is_empty()
                && parent.children.is_empty()
                && parent.text_runs.is_empty()
                && parent.last_baseline.is_none()
                && (parent.dims.content.x, parent.dims.content.y) == (x, y)
                && ctx.doc.nodes[id.0].parent == Some(owner)
                && ctx.doc.shadow_root(owner).is_none()
                && multicol::Columns::new(parent, width, cb.height).is_none()
                && matches!(&ctx.doc.nodes[id.0].kind, NodeKind::Text(t) if t.len() <= MAX_TEXT) =>
        {
            Some((owner, *id))
        }
        _ => None,
    };
    if let Some((owner, id)) = key
        && let Some(cache) = ctx.text_cache.as_deref_mut()
        && let Some(lines) = cache.entries.get_mut(&id)
        && lines.owner == owner
        && lines.origin == (x, y)
        && lines.width == width
        && matches!(&ctx.ctx.doc.nodes[id.0].kind, NodeKind::Text(t) if *t == lines.text)
        && is_paint_only_change(&lines.style, &parent.style)
    {
        lines.used = true;
        cache.hits += 1;
        parent.last_baseline = lines.baseline;
        parent.text_runs.clone_from(&lines.runs);
        for run in &mut parent.text_runs {
            let rtl = run.style.direction_rtl;
            run.style = parent.style.clone();
            if rtl != run.style.direction_rtl {
                run.style.direction_rtl = rtl;
            }
        }
        ctx.consumed_first_line = true;
        return lines.height;
    }
    let height =
        layout_inline_flow_items_ex(ctx, parent, items, x, y, width, cb, before, after, typo);
    if let Some((owner, id)) = key
        && let Some(cache) = ctx.text_cache.as_deref_mut()
        && ctx.consumed_first_line
        && parent.children.is_empty()
        && !parent.text_runs.is_empty()
        && parent.text_runs.len() <= 64
        && parent.text_runs.iter().all(|run| {
            run.text_node == id
                && run.style_node == owner
                && !run.has_typographic_pseudo
                && run.inline_bg.is_none()
        })
        && let NodeKind::Text(text) = &ctx.ctx.doc.nodes[id.0].kind
    {
        if let Some(old) = cache.entries.remove(&id) {
            cache.run_count -= old.runs.len();
        }
        if cache.entries.len() < MAX_BLOCKS && cache.run_count + parent.text_runs.len() <= MAX_RUNS
        {
            cache.run_count += parent.text_runs.len();
            cache.entries.insert(
                id,
                Lines {
                    owner,
                    text: text.clone(),
                    style: parent.style.clone(),
                    origin: (x, y),
                    width,
                    height,
                    baseline: parent.last_baseline,
                    runs: parent.text_runs.clone(),
                    used: true,
                },
            );
        }
    }
    height
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;

    fn check(
        doc: &Document,
        fonts: &mut FontSystem,
        cache: &mut TextLayoutCache,
        width: f32,
    ) -> usize {
        let vp = MediaViewport {
            width,
            height: 480.,
            ..Default::default()
        };
        let sheet = parse_stylesheet(
            "body{margin:0} p{margin:0} body.alt{color:red} h2::first-letter{font-size:40px}",
        );
        let mut styles = compute_styles(doc, &[sheet], vp, &InteractionState::default());
        crate::resolve_line_heights(&mut styles, fonts);
        let images = HashMap::new();
        let actual = cache.build(LayoutContext {
            doc,
            styles: &styles,
            images: &images,
            fonts,
            viewport_w: width,
            viewport_h: 480.,
        });
        let full = build_layout_tree(LayoutContext {
            doc,
            styles: &styles,
            images: &images,
            fonts,
            viewport_w: width,
            viewport_h: 480.,
        });
        assert_eq!(actual.node_bounds, full.node_bounds);
        assert_eq!(actual.content_height, full.content_height);
        fn verify(a: &LayoutNode, b: &LayoutNode) {
            assert_eq!(a.last_baseline, b.last_baseline);
            assert_eq!(a.children.len(), b.children.len());
            assert_eq!(a.text_runs.len(), b.text_runs.len());
            for (r, s) in a.text_runs.iter().zip(&b.text_runs) {
                assert_eq!(
                    (
                        r.text_node,
                        r.style_node,
                        r.rect,
                        r.baseline_y,
                        &r.text,
                        r.space_before
                    ),
                    (
                        s.text_node,
                        s.style_node,
                        s.rect,
                        s.baseline_y,
                        &s.text,
                        s.space_before
                    )
                );
                assert_eq!(r.style, s.style);
            }
            for (x, y) in a.children.iter().zip(&b.children) {
                verify(x, y);
            }
        }
        verify(&actual.root, &full.root);
        cache.reused_blocks()
    }

    #[test]
    fn append_reuses_previous_lines_and_drops_stale_metrics() {
        let mut doc = parse_html(
            "<!doctype html><body><p>A paragraph with several words to wrap here</p><p id=b>Second אבג</p><h2>Title</h2>",
        );
        let mut fonts = FontSystem::new();
        let mut cache = TextLayoutCache::default();
        assert_eq!(check(&doc, &mut fonts, &mut cache, 180.), 0);
        let body = doc.body().unwrap();
        let last = doc.create_element("p", ferrum_html::Namespace::Html, vec![]);
        doc.set_text_content(last, "Added after scroll");
        doc.append_child(body, last);
        assert_eq!(check(&doc, &mut fonts, &mut cache, 180.), 2);
        doc.set_attribute(body, "class", "alt");
        assert_eq!(check(&doc, &mut fonts, &mut cache, 180.), 3);
        let second = doc.get_element_by_id("b").unwrap();
        doc.set_text_content(second, "Different text with a very long line");
        assert!(check(&doc, &mut fonts, &mut cache, 180.) < 3);
        doc.set_attribute(second, "style", "font-size:21px;direction:rtl");
        assert!(check(&doc, &mut fonts, &mut cache, 180.) < 3);
        assert_eq!(check(&doc, &mut fonts, &mut cache, 300.), 0);
        assert_eq!(check(&doc, &mut FontSystem::new(), &mut cache, 300.), 0);
    }

    #[test]
    fn outer_float_change_reflows_batched_text_instead_of_reusing_lines() {
        // Keep the run count under the cache limit (64) while still wrapping
        // onto more lines beside a 90px float than without it.
        let text = "wrapping text around a floated block with plenty of words to fill several lines and change breaks";
        let mut doc = parse_html(&format!(
            "<!doctype html><body><div id=wrap style='width:220px'>\
             <div id=fl style='float:left;width:90px;height:10px'></div>\
             <p id=t style='font-size:16px;line-height:16px'>{text}</p></div>"
        ));
        let fl = doc.get_element_by_id("fl").unwrap();
        let text_id = doc.get_element_by_id("t").unwrap();
        let mut fonts = FontSystem::new();
        let mut cache = TextLayoutCache::default();
        let full_height = |doc: &Document, fonts: &mut FontSystem| -> f32 {
            let vp = MediaViewport {
                width: 220.,
                height: 480.,
                ..Default::default()
            };
            let sheet = parse_stylesheet("body{margin:0} p{margin:0}");
            let mut styles = compute_styles(doc, &[sheet], vp, &InteractionState::default());
            crate::resolve_line_heights(&mut styles, fonts);
            let images = HashMap::new();
            let tree = build_layout_tree(LayoutContext {
                doc,
                styles: &styles,
                images: &images,
                fonts,
                viewport_w: 220.,
                viewport_h: 480.,
            });
            tree.node_bounds[&text_id].height
        };
        let short_height = full_height(&doc, &mut fonts);
        assert_eq!(check(&doc, &mut fonts, &mut cache, 220.), 0);
        doc.set_attribute(fl, "style", "float:left;width:90px;height:140px");
        let tall_height = full_height(&doc, &mut fonts);
        assert!(
            tall_height > short_height + 0.5,
            "the tall float must really reflow the paragraph onto more lines ({short_height} -> {tall_height})"
        );
        // Outer floats shorten line boxes but are not part of the batch key:
        // the changed float must force fresh line breaking instead of a hit.
        assert_eq!(check(&doc, &mut fonts, &mut cache, 220.), 0);
    }

    #[test]
    #[ignore = "manual comparison of append layout in release mode"]
    fn bench_append_layout() {
        let mut doc = parse_html(&format!(
            "<!doctype html><body>{}",
            "<p>Comment with a few words of text that wraps onto another line.</p>".repeat(900)
        ));
        let mut fonts = FontSystem::new();
        let mut cache = TextLayoutCache::default();
        let mut times = [Vec::new(), Vec::new()];
        let images = HashMap::new();
        for round in 0..18 {
            let block = doc.create_element("p", ferrum_html::Namespace::Html, vec![]);
            doc.set_text_content(block, "Another comment");
            doc.append_child(doc.body().unwrap(), block);
            let mut styles = compute_styles(
                &doc,
                &[],
                MediaViewport::default(),
                &InteractionState::default(),
            );
            crate::resolve_line_heights(&mut styles, &mut fonts);
            let mut first = None;
            for i in [round % 2, 1 - round % 2] {
                let ctx = LayoutContext {
                    doc: &doc,
                    styles: &styles,
                    images: &images,
                    fonts: &mut fonts,
                    viewport_w: 360.,
                    viewport_h: 720.,
                };
                let t = std::time::Instant::now();
                let tree = if i == 0 {
                    build_layout_tree(ctx)
                } else {
                    cache.build(ctx)
                };
                let elapsed = t.elapsed().as_micros();
                if round >= 3 {
                    times[i].push(elapsed);
                }
                if let Some(prev) = first.take() {
                    assert_eq!(tree.node_bounds, prev)
                } else {
                    first = Some(tree.node_bounds)
                }
            }
        }
        assert!(cache.reused_blocks() >= 900);
        for (i, mut v) in times.into_iter().enumerate() {
            v.sort_unstable();
            eprintln!("incremental={} median={} us p90={} us", i == 1, v[7], v[13]);
        }
    }
}
