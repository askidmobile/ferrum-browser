use super::*;
use crate::parse_html;

#[test]
fn identical_initial_elements_keep_independent_control_and_attribute_state() {
    let mut doc = parse_html("<body><main></main>");
    let main = doc.children(doc.body().unwrap())[0];
    let markup = "<input type=checkbox class=row value=original>".repeat(80);
    doc.set_inner_html(main, &markup);
    let items = doc.children(main);
    let (a, b) = (items[70], items[71]);
    assert_ne!(a, b);
    assert!(Arc::ptr_eq(
        &doc.as_element(a).unwrap().0,
        &doc.as_element(b).unwrap().0
    ));
    {
        let input = doc.as_element_mut(a).unwrap();
        input.assign_value("edited".into());
        input.checked = true;
        input.dirty_checked = true;
        input.custom_validity = "invalid".into();
        input.selection = Some((1, 3));
    }
    doc.set_attribute(a, "class", "changed");
    let first = doc.as_element(a).unwrap();
    let other = doc.as_element(b).unwrap();
    assert!(!Arc::ptr_eq(&first.0, &other.0));
    assert_eq!(other.input_value, "original");
    assert!(!other.checked && !other.dirty_checked);
    assert_eq!(other.classes, ["row"]);

    let copy = doc.clone_node(a, false);
    let cloned = doc.as_element(copy).unwrap();
    assert_eq!(cloned.input_value, "edited");
    assert!(cloned.checked);
    assert_eq!(cloned.selection, None);
    assert!(cloned.custom_validity.is_empty());
    assert_eq!(cloned.attribute_generation, 0);
    let mut fork = doc.clone();
    fork.set_attribute(b, "class", "fork");
    assert_eq!(doc.as_element(b).unwrap().classes, ["row"]);

    doc.set_inner_html(main, &markup);
    let fresh = doc.children(main)[70];
    assert_ne!(fresh, a);
    assert_eq!(doc.nodes[a.0].parent, None);
    assert_eq!(doc.as_element(a).unwrap().input_value, "edited");
    assert_eq!(doc.as_element(fresh).unwrap().input_value, "original");
    assert!(!doc.as_element(fresh).unwrap().checked);
}

#[test]
fn repeated_fragments_preserve_namespace_template_and_canvas_identity() {
    let mut doc = parse_html("<body><main></main>");
    let main = doc.children(doc.body().unwrap())[0];
    doc.set_inner_html(main, &"<u></u>".repeat(35));
    let html = "<svg><g class=s></g></svg><template><b>inside</b></template>\
                <canvas width=7 height=9></canvas><canvas width=7 height=9></canvas>";
    doc.set_inner_html(main, html);
    let nodes = doc.children(main);
    assert_eq!(nodes.len(), 4);
    assert_eq!(
        doc.as_element(doc.children(nodes[0])[0]).unwrap().namespace,
        Namespace::Svg
    );
    let content = doc.template_contents(nodes[1]).unwrap();
    assert!(doc.children(nodes[1]).is_empty());
    assert_eq!(doc.text_content(content), "inside");
    assert!(doc.inert_owner(doc.nodes[content.0].owner_doc));
    assert_eq!(doc.canvas_surfaces[&nodes[2]].width, 7);
    doc.set_attribute(nodes[2], "width", "4");
    assert_eq!(doc.canvas_surfaces[&nodes[2]].width, 4);
    assert_eq!(doc.canvas_surfaces[&nodes[3]].width, 7);
    doc.set_inner_html(main, "<li>one<li>two");
    assert_eq!(doc.inner_html(main), "<li>one</li><li>two</li>");
}

#[test]
fn large_arenas_grow_gradually_and_parser_templates_are_bounded() {
    let mut doc = parse_html("<body>");
    let body = doc.body().unwrap();
    let markup = (0..12_000)
        .map(|i| format!("<i data-n='{i}'></i>"))
        .collect::<String>();
    doc.set_inner_html(body, &markup);
    assert_eq!(doc.child_ids(body).count(), 12_000);
    assert!(doc.nodes.capacity() <= doc.nodes.len() * 5 / 4);
    assert_eq!(doc.parsed_elements.slots.len(), ParsedElements::SLOTS);
    assert!(std::mem::size_of::<Node>() <= 192);
    for (i, node) in doc.child_ids(body).enumerate() {
        assert_eq!(doc.get_attribute(node, "data-n"), Some(i.to_string()));
    }
}

#[test]
fn slot_reuse_advances_generation_and_stale_ids_are_inert() {
    let mut doc = parse_html("<body></body>");
    let body = doc.body().unwrap();
    let old = doc.create_text("old");
    let (old_slot, old_generation) = (old.slot(), old.generation());
    assert_eq!(doc.free_subtree(old), vec![old]);
    assert!(!doc.contains(old));
    assert!(doc.get(old).is_none());
    assert!(doc.as_element(old).is_none());
    assert!(matches!(doc.nodes[old.0].kind, NodeKind::DocumentFragment));
    assert_eq!(doc.free_slot_count(), 1);

    let fresh = doc.create_text("fresh");
    assert_eq!(fresh.slot(), old_slot);
    assert_ne!(fresh, old);
    assert_eq!(fresh.generation(), old_generation.wrapping_add(1));
    assert!(doc.contains(fresh));
    assert!(doc.get(old).is_none());
    assert_eq!(doc.text_content(fresh), "fresh");
    assert_eq!(doc.free_slot_count(), 0);

    // Attached nodes are rejected by free_subtree even with a valid ID.
    doc.append_child(body, fresh);
    assert!(doc.free_subtree(fresh).is_empty());
    assert!(doc.contains(fresh));
}

#[test]
fn reclaim_unreachable_frees_only_unreferenced_detached_trees() {
    let mut doc = parse_html("<body><div id=keep></div></body>");
    let body = doc.body().unwrap();
    let keep = doc.get_element_by_id("keep").unwrap();
    let detached = doc.create_element("section", Namespace::Html, vec![]);
    let text = doc.create_text("gone");
    doc.append_child(detached, text);
    let live_detached = doc.create_element("section", Namespace::Html, vec![]);
    let live_text = doc.create_text("alive");
    doc.append_child(live_detached, live_text);

    let mut live = std::collections::HashSet::new();
    live.insert(keep);
    live.insert(live_detached);
    let freed = doc.reclaim_unreachable(&live);

    assert!(freed.contains(&detached));
    assert!(freed.contains(&text));
    assert!(!doc.contains(detached));
    assert!(!doc.contains(text));
    assert!(doc.contains(live_detached));
    assert!(doc.contains(live_text));
    assert!(doc.contains(body));
    assert!(doc.contains(keep));
    assert_eq!(doc.free_slot_count(), freed.len());
    assert!(doc.nodes.get(detached.0).is_none());
    assert!(doc.nodes.get(live_text.0).is_some());
}

#[test]
fn bogus_comments_preserve_exact_child_order_in_templates_inner_html_and_subdocuments() {
    let mut doc = parse_html(
        "<!doctype html><body><template id=t><!--?lit$1$--><?lit$2$><div id=a><?lit$3$></div></template><div id=host></div></body>",
    );
    let tpl = doc.get_element_by_id("t").unwrap();
    let content = doc.template_contents(tpl).unwrap();
    let kids = doc.children(content);
    assert_eq!(kids.len(), 3);
    assert!(matches!(&doc.nodes[kids[0].0].kind, NodeKind::Comment(s) if s == "?lit$1$"));
    assert!(matches!(&doc.nodes[kids[1].0].kind, NodeKind::Comment(s) if s == "?lit$2$"));
    assert_eq!(doc.as_element(kids[2]).unwrap().tag_name, "div");
    let inner = doc.children(kids[2]);
    assert_eq!(inner.len(), 1);
    assert!(matches!(&doc.nodes[inner[0].0].kind, NodeKind::Comment(s) if s == "?lit$3$"));

    // Fragment parsing via template.innerHTML and normal element.innerHTML.
    doc.set_inner_html(tpl, "<!--?lit$10$--><?lit$20$><span id=x></span><!foo bar>");
    let tpl_kids = doc.children(content);
    assert_eq!(tpl_kids.len(), 4);
    assert!(matches!(&doc.nodes[tpl_kids[0].0].kind, NodeKind::Comment(s) if s == "?lit$10$"));
    assert!(matches!(&doc.nodes[tpl_kids[1].0].kind, NodeKind::Comment(s) if s == "?lit$20$"));
    assert_eq!(doc.as_element(tpl_kids[2]).unwrap().tag_name, "span");
    assert!(matches!(&doc.nodes[tpl_kids[3].0].kind, NodeKind::Comment(s) if s == "foo bar"));

    let host = doc.get_element_by_id("host").unwrap();
    doc.set_inner_html(host, "<?lit$99$><b>ok</b>");
    let host_kids = doc.children(host);
    assert_eq!(host_kids.len(), 2);
    assert!(matches!(&doc.nodes[host_kids[0].0].kind, NodeKind::Comment(s) if s == "?lit$99$"));
    assert_eq!(doc.as_element(host_kids[1]).unwrap().tag_name, "b");

    // DOMParser inert subdocument path.
    let sub = crate::parser::parse_inert_subdocument(
        &mut doc,
        "<!doctype html><body><!--?lit$1$--><?lit$2$><div id=a></div><!bar></body>",
    );
    let sub_body = doc.get_elements_by_tag_name(sub, "body")[0];
    let sub_kids = doc.children(sub_body);
    assert_eq!(sub_kids.len(), 4);
    assert!(matches!(&doc.nodes[sub_kids[0].0].kind, NodeKind::Comment(s) if s == "?lit$1$"));
    assert!(matches!(&doc.nodes[sub_kids[1].0].kind, NodeKind::Comment(s) if s == "?lit$2$"));
    assert_eq!(doc.as_element(sub_kids[2]).unwrap().tag_name, "div");
    assert!(matches!(&doc.nodes[sub_kids[3].0].kind, NodeKind::Comment(s) if s == "bar"));
}

#[test]
fn image_queue_tracks_attachments_attributes_and_reused_slots() {
    let mut doc = parse_html("<body><picture id=p><source srcset=/a></picture></body>");
    let body = doc.body().unwrap();
    let _ = doc.take_pending_images();

    // A detached image is not queued on allocation or on attribute writes;
    // it is queued once when it connects.
    let img = doc.create_element("img", Namespace::Html, vec![]);
    let detached_img = doc.create_element("img", Namespace::Html, vec![]);
    doc.set_attribute(detached_img, "src", "/detached.png");
    let (pending, overflow) = doc.take_pending_images();
    assert!(pending.is_empty() && !overflow, "detached attr change must not queue");
    doc.append_child(body, img);
    doc.append_child(body, detached_img);
    let (pending, overflow) = doc.take_pending_images();
    assert_eq!(pending, vec![img, detached_img]);
    assert!(!overflow);

    // Attribute updates on a connected img queue the image once per tick.
    doc.set_attribute(img, "src", "/x.png");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![img]);
    doc.remove_attribute(img, "src");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![img]);
    doc.set_attribute(img, "loading", "lazy");
    doc.set_attribute(img, "crossorigin", "anonymous");
    doc.set_attribute(img, "sizes", "50vw");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![img], "duplicate writes collapse to one entry");

    // Inserting a subtree queues every image inside it, in document order.
    let wrapper = doc.create_element("div", Namespace::Html, vec![]);
    let nested = doc.create_element("img", Namespace::Html, vec![]);
    doc.append_child(wrapper, nested);
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "detached subtree must not queue on build-up");
    doc.append_child(body, wrapper);
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![nested]);

    // Source attribute changes queue only the picture images that follow the
    // source; inserting the image itself queues it once.
    let p = doc.get_element_by_id("p").unwrap();
    let src = doc.children(p)[0];
    doc.set_attribute(src, "srcset", "/b.png 2x");
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "picture has no img child yet");
    let child_img = doc.create_element("img", Namespace::Html, vec![]);
    doc.append_child(p, child_img);
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![child_img], "attached picture img queued once");
    doc.set_attribute(src, "media", "(min-width:1px)");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![child_img], "source change requeues following img once");

    // Appending a source after the img cannot affect its selection; removing
    // the leading source and reinserting it before the img does.
    let late = doc.create_element("source", Namespace::Html, vec![]);
    doc.append_child(p, late);
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "trailing source must not requeue img");
    doc.detach(src);
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![child_img]);
    doc.insert_before(p, src, Some(child_img));
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![child_img]);

    // Detached probes (new Image().src in a loop) never fill the queue.
    for _ in 0..(PENDING_IMAGE_CAP + 16) {
        let probe = doc.create_element("img", Namespace::Html, vec![]);
        doc.set_attribute(probe, "src", "/probe.png");
    }
    let (pending, overflow) = doc.take_pending_images();
    assert!(pending.is_empty() && !overflow);

    // Child-document images and their attribute changes stay out of this
    // document's queue until they are adopted into the main tree.
    let sub_doc = doc.alloc_node(NodeKind::Document);
    let sub_img = doc.create_element("img", Namespace::Html, vec![]);
    doc.append_child(sub_doc, sub_img);
    doc.set_attribute(sub_img, "src", "/child.png");
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "child document must not leak queued images");
    doc.append_child(body, sub_img);
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![sub_img]);

    // Slot reuse: freeing an old image and allocating a new one at the same
    // slot reports the new generation, never the stale id.
    let stale = doc.create_element("img", Namespace::Html, vec![]);
    let stale_slot = stale.slot();
    let _ = doc.take_pending_images();
    assert_eq!(doc.free_subtree(stale), vec![stale]);
    let fresh = doc.create_element("img", Namespace::Html, vec![]);
    assert_eq!(fresh.slot(), stale_slot);
    assert_ne!(fresh, stale);
    doc.append_child(body, fresh);
    let (pending, _) = doc.take_pending_images();
    assert!(pending.contains(&fresh));
    assert!(!pending.contains(&stale));
    assert!(doc.contains(fresh));
    assert!(!doc.contains(stale));

    // Overflow asks the host for one full arena pass.
    for _ in 0..=PENDING_IMAGE_CAP {
        let extra = doc.create_element("img", Namespace::Html, vec![]);
        doc.append_child(body, extra);
    }
    let (_, overflow) = doc.take_pending_images();
    assert!(overflow);
    let (_, overflow) = doc.take_pending_images();
    assert!(!overflow, "overflow flag resets after one drain");
}

#[test]
fn image_queue_covers_shadow_trees_and_ignores_template_inner_html_and_clones() {
    let mut doc = parse_html("<body><template id=t><img src=/t></template><div id=host></div><div id=sink></div></body>");
    let body = doc.body().unwrap();
    let _ = doc.take_pending_images();

    // Template contents are inert: parsing/materializing the template element
    // does not queue images from its content fragment.
    let tpl = doc.get_element_by_id("t").unwrap();
    let content = doc.template_contents(tpl).unwrap();
    let tpl_img = doc.children(content)[0];
    doc.set_attribute(tpl_img, "src", "/t2");
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "template content image must stay inert");

    // innerHTML inserts connected images in document order.
    let sink = doc.get_element_by_id("sink").unwrap();
    doc.set_inner_html(sink, "<img id=a><img id=b><span><img id=c></span>");
    let (pending, _) = doc.take_pending_images();
    let a = doc.get_element_by_id("a").unwrap();
    let b = doc.get_element_by_id("b").unwrap();
    let c = doc.get_element_by_id("c").unwrap();
    assert_eq!(pending, vec![a, b, c]);

    // Deep-cloning into a detached tree queues nothing; connecting it queues
    // the clones, not the originals.
    let clone = doc.clone_node(sink, true);
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "detached clone must not queue");
    doc.append_child(body, clone);
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending.len(), 3);
    assert!(pending.iter().all(|&id| id != a && id != b && id != c));

    // Shadow trees: connected host images queue when appended and attribute
    // updates inside the shadow tree reach the main document queue.
    let host = doc.get_element_by_id("host").unwrap();
    let sr = doc
        .attach_shadow(crate::ShadowRoot {
            host,
            closed: false,
            delegates_focus: false,
            manual: false,
            clonable: false,
            serializable: false,
            declarative: false,
        })
        .unwrap();
    let s_img = doc.create_element("img", Namespace::Html, vec![]);
    doc.append_child(sr, s_img);
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![s_img]);
    doc.set_attribute(s_img, "src", "/shadow.png");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![s_img]);
}

#[test]
fn namespace_attr_updates_requeue_image_selection() {
    let mut doc = parse_html("<body><img id=i></body>");
    let img = doc.get_element_by_id("i").unwrap();
    let _ = doc.take_pending_images();
    // `get_attr` used by source selection is namespace-agnostic: a namespaced
    // "src" override and its removal must both queue the image.
    let _ = doc.set_attribute_ns(img, Some("urn:x"), "src", "/ns.png");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![img]);
    let _ = doc.remove_attribute_ns(img, Some("urn:x"), "src");
    let (pending, _) = doc.take_pending_images();
    assert_eq!(pending, vec![img]);
}

#[test]
fn image_queue_marks_ancestor_chains_deeper_than_1024() {
    let mut doc = parse_html("<body></body>");
    let body = doc.body().unwrap();
    let _ = doc.take_pending_images();

    // Build a detached chain top-down well past the old 1024-ancestor cutoff.
    let mut root = doc.create_element("div", Namespace::Html, vec![]);
    let mut cur = root;
    for _ in 0..1200 {
        let child = doc.create_element("div", Namespace::Html, vec![]);
        doc.append_child(cur, child);
        cur = child;
    }
    let img = doc.create_element("img", Namespace::Html, vec![]);
    doc.append_child(cur, img);
    let (pending, _) = doc.take_pending_images();
    assert!(pending.is_empty(), "detached chain must not queue images");

    // The sticky flag must reach every ancestor, not stop at 1024 levels.
    assert!(
        doc.nodes[root.0].img_subtree,
        "top ancestor must know its subtree contains an <img>"
    );
    assert!(!doc.nodes[body.0].img_subtree);

    // Attaching the whole detached chain queues the image exactly once and
    // does not fall back to a full arena scan (no overflow).
    doc.append_child(body, root);
    let (pending, overflow) = doc.take_pending_images();
    assert!(
        !overflow,
        "deep chain must be found incrementally, not via overflow fallback"
    );
    assert_eq!(pending, vec![img]);

    // Attaching a deep chain that has no image stays O(1) rejected.
    let mut plain = doc.create_element("div", Namespace::Html, vec![]);
    let mut cur = plain;
    for _ in 0..1200 {
        let child = doc.create_element("div", Namespace::Html, vec![]);
        doc.append_child(cur, child);
        cur = child;
    }
    let _ = doc.take_pending_images();
    doc.append_child(body, plain);
    let (pending, overflow) = doc.take_pending_images();
    assert!(pending.is_empty() && !overflow);
    assert!(!doc.nodes[plain.0].img_subtree);
}

#[test]
fn stale_ids_are_rejected_by_structural_mutations_without_corruption() {
    let mut doc = parse_html("<body><div id=live><b></b></div></body>");
    let body = doc.body().unwrap();
    let live = doc.get_element_by_id("live").unwrap();
    let child = doc.children(live)[0];
    let stale = doc.create_text("gone");
    let stale_slot = stale.slot();
    assert_eq!(doc.free_subtree(stale), vec![stale]);

    // Good id + stale child must not link a tombstone into the child list.
    doc.append_child(live, stale);
    assert_eq!(doc.children(live), vec![child]);
    assert_eq!(doc.nodes[live.0].last_child, Some(child));
    assert_eq!(doc.nodes[live.0].first_child, Some(child));

    // insert_before with a stale reference is a no-op (not a fallback append).
    let fresh = doc.create_element("span", Namespace::Html, vec![]);
    assert_eq!(fresh.slot(), stale_slot);
    assert_ne!(fresh, stale);
    doc.insert_before(live, fresh, Some(stale));
    assert_eq!(doc.children(live), vec![child]);
    assert_eq!(doc.nodes[fresh.0].parent, None);
    assert_eq!(doc.nodes[live.0].last_child, Some(child));

    // Stale parent + live child must not point the live node at a dead slot.
    doc.detach(child);
    assert_eq!(doc.nodes[child.0].parent, None);
    doc.append_child(stale, child);
    assert_eq!(doc.nodes[child.0].parent, None);
    assert_eq!(doc.nodes[live.0].first_child, None);
    assert_eq!(doc.nodes[live.0].last_child, None);

    // Detaching / clearing through stale handles is inert and cannot hang.
    doc.detach(stale);
    doc.clear_children(stale);
    doc.append_child(live, child);
    // A dangling stale first_child link must not spin clear_children.
    doc.nodes[live.0].first_child = Some(stale);
    doc.nodes[live.0].last_child = Some(stale);
    doc.clear_children(live);
    assert!(doc.children(live).is_empty());
    assert!(doc.contains(child));
    let _ = doc.free_subtree(live);
    // Slot reuse after the stale handle remains distinguishable.
    let reused = doc.create_text("fresh");
    assert_ne!(reused, stale);
    assert!(doc.contains(reused));
    let _ = doc.free_subtree(reused);
}

#[test]
fn node_id_encoding_order_and_number_roundtrip_are_unchanged_by_hash_mixing() {
    let id = NodeId::from_slot(7, 3);
    assert_eq!(id.slot(), 7);
    assert_eq!(id.generation(), 3);
    assert_eq!(
        id.0,
        ((7usize & NODE_ID_MASK) << NODE_ID_HALF_BITS) | 3
    );
    // Ordering still follows the packed token (slot-major for equal generations).
    assert!(NodeId::from_slot(2, 1) > NodeId::from_slot(1, 1));
    assert_eq!(
        NodeId::from_slot(2, 1),
        NodeId((2usize << NODE_ID_HALF_BITS) | 1)
    );
    // JavaScript stores NodeId.0 as an exact f64; that round-trip is intact.
    let roundtrip = id.0 as f64 as usize;
    assert_eq!(NodeId(roundtrip), id);
}

#[test]
fn stale_id_writes_are_discarded_and_cannot_link_live_nodes() {
    let mut doc = parse_html("<body><div id=live></div></body>");
    let body = doc.body().unwrap();
    let live = doc.get_element_by_id("live").unwrap();
    let old = doc.create_text("old");
    let old_slot = old.slot();
    assert_eq!(doc.free_subtree(old), vec![old]);

    // Writes through a stale handle land in a throwaway tombstone sink; the
    // immutable dead view never sees them and live nodes stay untouched.
    doc.nodes[old.0].parent = Some(body);
    doc.nodes[old.0].next_sibling = Some(live);
    doc.nodes[old.0].first_child = Some(live);
    doc.nodes[old.0].owner_doc = live;
    assert_eq!(doc.nodes[old.0].parent, None);
    assert_eq!(doc.nodes[old.0].next_sibling, None);
    assert_eq!(doc.nodes[old.0].first_child, None);
    assert_eq!(doc.nodes[old.0].owner_doc, NodeId::ROOT);
    // An unrelated stale token must not observe those writes either.
    assert_eq!(doc.nodes[usize::MAX].parent, None);
    assert_eq!(doc.nodes[usize::MAX].first_child, None);
    assert_eq!(doc.nodes[usize::MAX].next_sibling, None);
    assert_eq!(doc.nodes[live.0].prev_sibling, None);
    assert_eq!(doc.nodes[live.0].next_sibling, None);
    assert_eq!(doc.nodes[body.0].first_child, Some(live));

    // Reusing the slot starts from a clean node; the stale id cannot touch it.
    let fresh = doc.create_text("fresh");
    assert_eq!(fresh.slot(), old_slot);
    assert_ne!(fresh, old);
    assert!(doc.get(old).is_none());
    assert_eq!(doc.nodes[fresh.0].parent, None);
    assert_eq!(doc.nodes[fresh.0].first_child, None);
    doc.nodes[old.0].first_child = Some(fresh);
    assert_eq!(doc.nodes[fresh.0].first_child, None);
    assert_eq!(doc.nodes[old.0].first_child, None);
}

#[test]
fn textarea_value_follows_its_text_children() {
    // Chrome 159 (textarea_value_159.py): the raw value is the data of the
    // text node children, live through every mutation path, until the API
    // value is set.
    let mut doc = Document::new();
    let textarea = doc.create_element("textarea", Namespace::Html, Vec::new());
    let a = doc.create_text("a");
    doc.append_child(textarea, a);
    let comment = doc.alloc_node(NodeKind::Comment("c".to_owned()));
    doc.append_child(textarea, comment);
    let element = doc.create_element("b", Namespace::Html, Vec::new());
    doc.append_child(textarea, element);
    assert_eq!(doc.as_element(textarea).unwrap().input_value, "a");
    let b = doc.create_text("b");
    doc.insert_before(textarea, b, Some(a));
    assert_eq!(doc.as_element(textarea).unwrap().input_value, "ba");
    doc.set_character_data(b, "x".to_owned());
    assert_eq!(doc.as_element(textarea).unwrap().input_value, "xa");
    doc.detach(a);
    assert_eq!(doc.as_element(textarea).unwrap().input_value, "x");
    doc.as_element_mut(textarea).unwrap().assign_value("edited".into());
    let c = doc.create_text("c");
    doc.append_child(textarea, c);
    assert_eq!(doc.as_element(textarea).unwrap().input_value, "edited");
}

#[test]
fn import_mirror_preserves_textarea_value_and_selection() {
    let mut src = Document::new();
    let ta = src.create_element("textarea", Namespace::Html, Vec::new());
    src.append_child(src.root(), ta);
    let first = src.create_text("ab");
    let second = src.create_text("cdef");
    src.append_child(ta, first);
    src.append_child(ta, second);
    src.as_element_mut(ta).unwrap().selection = Some((2, 5));
    let mut mirror = Document::new();
    let mut map = std::collections::HashMap::new();
    let copied = mirror.import_mirror_subtree(&src, ta, &mut map);
    let el = mirror.as_element(copied).unwrap();
    assert_eq!(el.input_value, "abcdef");
    assert_eq!(el.selection, Some((2, 5)));
}
