//! Parallelize independent branches only after their parent has been styled.
//! All threads see the same immutable DOM and selector index. The caller is
//! the only writer to the style cache and publishes the completed map.
use super::*;
use crate::container::Context;
use std::sync::Mutex;
use std::thread;

const MIN_DIRTY: usize = 1024;
const MAX_WORKERS: usize = 4;
const MAX_ARENA: usize = 262_144;

pub(super) struct Pass<'a> {
    pub doc: &'a Document,
    pub sheets: &'a [&'a Stylesheet],
    pub index: &'a RuleIndex,
    pub viewport: MediaViewport,
    pub interaction: &'a InteractionState,
    pub sizes: &'a crate::container::Sizes,
}

#[derive(Clone, Copy, Default)]
struct Parent {
    depth: usize,
    item: bool,
    inlinify: bool,
    filter: Filter,
}

struct Branch<'a> {
    roots: Vec<NodeId>,
    parent: Parent,
    containers: Context<'a>,
    root_font_size: f32,
}

struct Row {
    node: NodeId,
    style: ComputedStyle,
    fresh: bool,
    svg: Option<bool>,
}

struct Partition<'a> {
    weights: Vec<usize>,
    grain: usize,
    jobs: Vec<Branch<'a>>,
}

impl<'a> Partition<'a> {
    fn plan(
        doc: &Document,
        root: NodeId,
        cache: Option<&reuse::Elements>,
        lanes: usize,
    ) -> Option<Self> {
        if lanes < 2
            || doc.nodes.len() < MIN_DIRTY
            || doc.nodes.len() > MAX_ARENA
            || cache.is_some_and(|c| c.invalid_count < MIN_DIRTY)
        {
            return None;
        }
        // Estimate work using the light DOM in reverse tree order. Arena
        // order changes with insertBefore and adoption. Avoid resolving
        // slots twice (or in hidden branches). The actual work always
        // follows flat_elements, including shadow trees and assigned nodes.
        let order: Vec<_> = doc
            .descendant_ids(root)
            .filter(|&id| doc.as_element(id).is_some())
            .collect();
        if order.len() < MIN_DIRTY {
            return None;
        }
        let mut weights = vec![0usize; doc.nodes.slot_len()];
        for &node in order.iter().rev() {
            let parent = doc.nodes[node.0].parent?;
            weights[node.slot()] += usize::from(cache.and_then(|c| c.get(node)).is_none());
            weights[parent.slot()] += weights[node.slot()];
        }
        let dirty = weights[root.slot()];
        (dirty >= MIN_DIRTY).then(|| Self {
            weights,
            grain: dirty.div_ceil(lanes * 6).max(48),
            jobs: Vec::new(),
        })
    }

    fn split(
        &mut self,
        children: &mut Vec<NodeId>,
        parent: Parent,
        containers: &Context<'a>,
        root_font_size: f32,
    ) {
        if children.len() < 2 {
            return;
        }
        let grain = self.grain;
        // Walk large branches further on the caller to expose more work.
        // Avoid copying a long container chain for a handful of leaves.
        let weight = |id: &NodeId| self.weights[id.slot()];
        let small: usize = children.iter().map(weight).filter(|&w| w <= grain).sum();
        if small < grain.div_ceil(2) {
            return;
        }
        let mut batch = Vec::new();
        let mut total = 0;
        let mut submit = |roots| {
            self.jobs.push(Branch {
                roots,
                parent,
                containers: containers.clone(),
                root_font_size,
            })
        };
        children.retain(|id| {
            let w = weight(id);
            if w == 0 || w > grain {
                return true;
            }
            batch.push(*id);
            total += w;
            if total >= grain {
                submit(std::mem::take(&mut batch));
                total = 0;
            }
            false
        });
        if !batch.is_empty() {
            submit(batch);
        }
    }
}

impl<'a> Pass<'a> {
    pub(super) fn run(
        &self,
        doc_root: NodeId,
        mut cache: Option<&mut reuse::Elements>,
        lanes: usize,
    ) -> HashMap<NodeId, ComputedStyle> {
        let compat_mode = self
            .doc
            .compat_mode(doc_root, self.doc.doc_content_type(doc_root));
        let children = self.doc.element_children(doc_root);
        let Some(html) = children
            .iter()
            .copied()
            .find(|&id| {
                self.doc
                    .as_element(id)
                    .is_some_and(|el| el.tag_name == "html")
            })
            .or_else(|| children.first().copied())
        else {
            return HashMap::new();
        };

        let snapshot = cache.as_deref();
        let mut plan = if doc_root == self.doc.root() {
            Partition::plan(self.doc, html, snapshot, lanes)
        } else {
            None
        };
        let filter_tree = doc_root == self.doc.root() && !self.doc.has_shadow_trees();
        let mut rows = Vec::with_capacity(self.doc.nodes.len().min(16384));
        self.walk(
            Branch {
                roots: vec![html],
                parent: Parent::default(),
                containers: Context::new(self.sizes, self.viewport),
                root_font_size: 16.,
            },
            snapshot,
            filter_tree,
            plan.as_mut(),
            &mut rows,
            compat_mode,
        );

        if let Some(plan) = plan
            && !plan.jobs.is_empty()
        {
            let count = lanes.min(plan.jobs.len());
            let jobs = Mutex::new(plan.jobs);
            let drain = |out: &mut Vec<Row>, compat_mode: ferrum_html::CompatMode| {
                loop {
                    let job = jobs.lock().unwrap().pop();
                    let Some(job) = job else { break };
                    self.walk(job, snapshot, filter_tree, None, out, compat_mode);
                }
            };
            thread::scope(|scope| {
                let mut helpers = Vec::new();
                for _ in 1..count {
                    // Failure to create a helper leaves its work on the queue.
                    let worker = thread::Builder::new()
                        .name("ferrum-style".into())
                        .stack_size(8 * 1024 * 1024);
                    let Ok(handle) = worker.spawn_scoped(scope, || {
                        let mut local = Vec::new();
                        drain(&mut local, compat_mode);
                        local
                    }) else {
                        break;
                    };
                    helpers.push(handle);
                }
                drain(&mut rows, compat_mode);
                for helper in helpers {
                    rows.append(&mut helper.join().unwrap());
                }
            });
        }
        let mut styles = HashMap::with_capacity(rows.len());
        for Row {
            node,
            style,
            fresh,
            svg,
        } in rows
        {
            if let Some(entries) = cache.as_deref_mut() {
                if fresh {
                    entries.store(node, &style);
                }
                if let Some(found) = svg {
                    entries.set_has_svg(node, found);
                }
            }
            styles.insert(node, style);
        }
        styles
    }

    fn walk(
        &self,
        branch: Branch<'a>,
        cache: Option<&reuse::Elements>,
        filter_tree: bool,
        mut partition: Option<&mut Partition<'a>>,
        rows: &mut Vec<Row>,
        compat_mode: ferrum_html::CompatMode,
    ) {
        let doc = self.doc;
        let mut root_font_size = branch.root_font_size;
        let root_default = ComputedStyle::default();
        let mut containers = branch.containers;
        let mut candidates = Vec::with_capacity(64);
        let mut svg_paths = HashSet::new();
        let mut pending: Vec<_> = branch
            .roots
            .into_iter()
            .rev()
            .map(|id| (id, branch.parent, false))
            .collect();
        while let Some((node, parent, hidden)) = pending.pop() {
            let root = parent.depth == 0;
            let filter = if filter_tree && let Some(el) = doc.as_element(node) {
                Filter::element(parent.filter, el)
            } else {
                Filter::unrestricted()
            };
            containers.truncate(parent.depth);
            let inherited = containers.parent_style().unwrap_or(&root_default);
            let reused = cache.and_then(|entries| entries.get(node));
            let style = if let Some(existing) = reused {
                if root {
                    root_font_size = existing.font_size.max(1.0);
                }
                existing.clone()
            } else {
                let mut style = compute_node(
                    doc,
                    node,
                    inherited,
                    &mut root_font_size,
                    root,
                    self.index,
                    self.viewport,
                    self.interaction,
                    filter,
                    &mut candidates,
                    self.sheets,
                    &containers,
                    compat_mode,
                );
                adjust_box(
                    doc,
                    node,
                    root,
                    parent.item,
                    parent.inlinify,
                    self.viewport,
                    &mut style,
                );
                style
            };
            let next = Parent {
                depth: parent.depth + 1,
                item: matches!(
                    style.display,
                    Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
                ) || parent.item && style.display == Display::Contents,
                inlinify: style.display.is_ruby_container()
                    || parent.inlinify
                        && matches!(style.display, Display::Contents | Display::Inline),
                filter,
            };
            let hides = style.display == Display::None;
            containers.enter(node, &style);
            let mut svg = None;
            if parent.depth < 512 {
                // Hidden SVG resources may be referenced by visible siblings.
                // Keep their path set local to the branch that discovered it.
                if hides && !hidden && !cache.is_some_and(|c| c.known_no_svg(node)) {
                    svg = Some(mark_svg_paths(doc, node, &mut svg_paths));
                }
                if !hidden && !hides {
                    let mut children = doc.flat_elements(node);
                    if let Some(plan) = partition.as_deref_mut() {
                        plan.split(&mut children, next, &containers, root_font_size);
                    }
                    pending.extend(children.into_iter().rev().map(|id| (id, next, false)));
                } else if svg == Some(true) || hidden && !svg_paths.is_empty() {
                    pending.extend(
                        doc.flat_elements(node)
                            .into_iter()
                            .rev()
                            .filter(|child| svg_paths.contains(child))
                            .map(|id| (id, next, true)),
                    );
                }
            }
            rows.push(Row {
                node,
                style,
                fresh: reused.is_none(),
                svg,
            });
        }
    }
}

pub(super) fn available_lanes(doc: &Document, busy: Option<fn() -> bool>) -> usize {
    if !(MIN_DIRTY..=MAX_ARENA).contains(&doc.nodes.len()) || busy.is_some_and(|probe| probe()) {
        return 1;
    }
    lanes()
}

pub(super) fn lanes() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_WORKERS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_stylesheet;
    use ferrum_html::parse_html;
    use std::rc::Rc;

    fn catalog(n: usize) -> (Document, Rc<Stylesheet>) {
        let mut html = String::from("<!doctype html><body><main id=feed><div class=cards>");
        for i in 0..n {
            html.push_str(&format!(
                "<article><section><a id=p{i} href='/{i}'>item</a><span>price</span>\
                 <aside><b></b><svg><defs><rect></rect></defs></svg></aside></section></article>"
            ));
        }
        html.push_str("</div></main></body>");
        let css = parse_stylesheet(
            r#"
            html { font-size: 20px }
            #feed { display:grid; container: feed / inline-size; --ink:#123 }
            #feed.alt { --ink:#524; font-size: 13px }
            .cards { display:contents }
            article { display:inline; color:var(--ink); padding:0.5rem }
            article:nth-child(odd):has(a) a { font-weight:bold }
            article + article span { background:orange }
            article ~ article a:hover { color:blue }
            a::after { content:"!"; margin:1em }
            aside { display:none }
            @container feed (min-width:400px) { span { width:50cqw } }
            "#,
        );
        (parse_html(&html), Rc::new(css))
    }

    fn compare(
        doc: &Document,
        sheet: &Rc<Stylesheet>,
        state: &InteractionState,
        cache: &mut StyleCache,
    ) {
        let vp = MediaViewport::default();
        let sheets = [ua_stylesheet(), sheet.as_ref()];
        let index = RuleIndex::build(&sheets, vp);
        let pass = Pass {
            doc,
            sheets: &sheets,
            index: &index,
            viewport: vp,
            interaction: state,
            sizes: cache.sizes(),
        };
        let serial = pass.run(doc.root(), None, 1);
        for lanes in [2, 4] {
            let other = pass.run(doc.root(), None, lanes);
            assert_eq!(other.len(), serial.len());
            for (id, style) in &serial {
                assert_eq!(
                    &other[id], style,
                    "different style for {id:?} on {lanes} lanes"
                );
            }
        }
        let cached = cache.compute(doc, std::slice::from_ref(sheet), vp, state);
        assert_eq!(cached.len(), serial.len());
        for (id, style) in &serial {
            assert_eq!(&cached[id], style, "cache mismatch for {id:?}");
        }
    }

    #[test]
    fn split_branches_keep_inheritance_svg_siblings_and_containers() {
        let (mut doc, sheet) = catalog(192);
        let mut state = InteractionState::default();
        let mut cache = StyleCache::default();
        let feed = doc.get_element_by_id("feed").unwrap();
        cache.update_sizes([(feed, (620., 440.))].into_iter().collect());
        let root = doc.document_element().unwrap();
        assert!(Partition::plan(&doc, root, None, 4).is_some());
        compare(&doc, &sheet, &state, &mut cache);
        state.hovered.insert(doc.get_element_by_id("p112").unwrap());
        doc.set_attribute(feed, "class", "alt");
        compare(&doc, &sheet, &state, &mut cache);
        let list = doc.element_children(feed)[0];
        let cards = doc.element_children(list);
        doc.insert_before(list, cards[185], Some(cards[0]));
        cache.update_sizes([(feed, (310., 440.))].into_iter().collect());
        compare(&doc, &sheet, &state, &mut cache);
        compare(&doc, &sheet, &state, &mut cache);
    }

    #[test]
    fn small_or_single_lane_passes_stay_serial() {
        let (doc, _) = catalog(10);
        assert_eq!(available_lanes(&doc, Some(|| panic!("small document"))), 1);
        assert!(Partition::plan(&doc, doc.document_element().unwrap(), None, 4).is_none());
        let (doc, _) = catalog(160);
        assert_eq!(available_lanes(&doc, Some(|| true)), 1);
        assert_eq!(available_lanes(&doc, Some(|| false)), lanes());
        assert!(Partition::plan(&doc, doc.document_element().unwrap(), None, 1).is_none());
    }

    #[test]
    fn switching_parallelism_keeps_the_cached_cascade_valid() {
        let (mut doc, sheet) = catalog(160);
        let feed = doc.get_element_by_id("feed").unwrap();
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        cache.set_cpu_pressure_probe(|| true);
        compare(&doc, &sheet, &state, &mut cache);
        doc.set_attribute(feed, "class", "alt");
        cache.set_cpu_pressure_probe(|| false);
        compare(&doc, &sheet, &state, &mut cache);
        doc.set_attribute(feed, "class", "");
        cache.set_cpu_pressure_probe(|| true);
        compare(&doc, &sheet, &state, &mut cache);
    }

    #[test]
    fn distributed_cards_inherit_from_the_slot_and_skip_fallback_content() {
        let (mut doc, sheet) = catalog(160);
        let host = doc.get_element_by_id("feed").unwrap();
        let list = doc.element_children(host)[0];
        let shadow = doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .unwrap();
        let slot = doc.create_element("slot", ferrum_html::Namespace::Html, vec![]);
        doc.set_attribute(slot, "style", "font-size:27px");
        let fallback = doc.create_element("p", ferrum_html::Namespace::Html, vec![]);
        doc.append_child(shadow, slot);
        doc.append_child(slot, fallback);
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let root = doc.document_element().unwrap();
        assert!(Partition::plan(&doc, root, None, 4).is_some());
        compare(&doc, &sheet, &state, &mut cache);
        let styles = cache.compute(
            &doc,
            std::slice::from_ref(&sheet),
            MediaViewport::default(),
            &state,
        );
        assert_eq!(styles[&list].font_size, 27.);
        assert!(!styles.contains_key(&fallback));
        doc.set_attribute(list, "slot", "other");
        compare(&doc, &sheet, &state, &mut cache);
    }

    #[test]
    #[ignore = "manual performance comparison, run in release mode"]
    fn bench_cascade_lanes() {
        let (doc, sheet) = catalog(1024);
        let vp = MediaViewport::default();
        let sheets = [ua_stylesheet(), sheet.as_ref()];
        let index = RuleIndex::build(&sheets, vp);
        let pass = Pass {
            doc: &doc,
            sheets: &sheets,
            index: &index,
            viewport: vp,
            interaction: &InteractionState::default(),
            sizes: &Default::default(),
        };
        let reference = pass.run(doc.root(), None, 1);
        let mut timings = [Vec::new(), Vec::new(), Vec::new()];
        for round in 0..17 {
            for step in 0..3 {
                let idx = (step + round) % 3;
                let start = std::time::Instant::now();
                let result = std::hint::black_box(pass.run(doc.root(), None, 1 << idx));
                let elapsed = start.elapsed().as_micros();
                if round == 0 {
                    assert_eq!(result, reference);
                }
                if round >= 2 {
                    timings[idx].push(elapsed);
                }
            }
        }
        for (idx, mut series) in timings.into_iter().enumerate() {
            series.sort_unstable();
            eprintln!(
                "lanes={} nodes={} median={} us p90={} us",
                1 << idx,
                reference.len(),
                series[7],
                series[13]
            );
        }
    }
}
