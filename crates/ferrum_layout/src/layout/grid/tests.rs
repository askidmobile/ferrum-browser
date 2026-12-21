use super::*;
use ferrum_html::parse_html;
/// Geometry from the same local documents rendered at a CSS pixel ratio
/// of 1. Compare rectangles, so differing font rasterizers don't matter.
fn layout(markup: &str) -> (Document, LayoutTree) {
    let markup = markup.replace("<main ", "<main id=main ");
    let doc = parse_html(&format!("<body style='margin:0;width:900px'>{markup}"));
    let css = parse_stylesheet("main{display:grid;width:900px}");
    let styles = compute_styles(
        &doc,
        &[css],
        MediaViewport {
            width: 1200.,
            height: 1000.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 1200.,
        viewport_h: 1000.,
    });
    (doc, tree)
}

fn check(markup: &str, expected: &[(&str, i32, i32, i32, i32)]) {
    let (doc, tree) = layout(markup);
    for &(id, x, y, w, h) in expected {
        let r = tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        for (actual, expected) in [(r.x, x), (r.y, y), (r.width, w), (r.height, h)] {
            assert!(
                (actual - expected as f32).abs() < 0.1,
                "{id} {r:?} != ({x}, {y}, {w}, {h})"
            );
        }
    }
}

#[test]
fn subgrid_shares_parent_columns_and_matches_an_explicit_control() {
    check(r#"<main style="width:300px;grid-template-columns:80px 220px">
        <div style="display:grid;grid-column:1 / 3;grid-template-columns:subgrid">
            <i id=a style="height:20px"></i><i id=b style="height:20px"></i>
        </div>
        <div style="display:grid;grid-column:1 / 3;grid-template-columns:80px 220px">
            <i id=c style="height:20px"></i><i id=d style="height:20px"></i>
        </div></main>"#,
        &[("a", 0, 0, 80, 20), ("b", 80, 0, 220, 20),
          ("c", 0, 20, 80, 20), ("d", 80, 20, 220, 20)]);
}

#[test]
fn subgrid_uses_only_its_span_and_preserves_gutters_and_insets() {
    check(r#"<main style="width:360px;grid-template-columns:40px 80px 1fr;column-gap:10px;
                           grid-template-rows:24px 56px;row-gap:6px">
        <div style="display:grid;grid-column:2 / 4;grid-row:1 / 3;padding:2px;
                    grid-template-columns:subgrid;grid-template-rows:subgrid">
            <div id=a></div><div id=b></div><div id=c></div><div id=d></div>
        </div></main>"#,
        &[("a", 52, 2, 78, 22), ("b", 140, 2, 218, 22),
          ("c", 52, 30, 78, 54), ("d", 140, 30, 218, 54)]);
}

#[test]
fn subgrid_clamps_outside_spans_to_the_shared_column_and_row() {
    check(r#"<main style="grid-template-columns:80px 220px;grid-template-rows:24px 56px">
        <div style="display:grid;grid-column:2;grid-row:2;grid-template-columns:subgrid;
                    grid-template-rows:subgrid;grid-auto-columns:40px;grid-auto-rows:12px">
          <div id=a style="grid-column:2 / span 3;grid-row:2 / span 3"></div>
          <div id=b style="grid-column:-5 / -3;grid-row:-5 / -3"></div>
          <div id=c></div>
        </div></main>"#,
        &[("a", 80, 24, 220, 56), ("b", 80, 24, 220, 56), ("c", 80, 24, 220, 56)]);
}

#[test]
fn subgrid_clamps_auto_placement_without_limiting_the_other_axis() {
    check(r#"<main style="grid-template-columns:80px 220px">
        <div style="display:grid;grid-column:1 / 3;grid-template-columns:subgrid;
                    grid-auto-columns:40px;grid-auto-rows:12px">
          <div id=a style="grid-row:1"></div><div id=b style="grid-row:1"></div>
          <div id=c style="grid-row:1"></div>
          <div id=d style="grid-row:2;grid-column:2 / span 3"></div>
          <div id=e style="grid-row:3;grid-column:-5 / 2"></div>
        </div></main>"#,
        &[("a", 0, 0, 80, 12), ("b", 80, 0, 220, 12), ("c", 80, 0, 220, 12),
          ("d", 80, 12, 220, 12), ("e", 0, 24, 80, 12)]);
    check(r#"<main style="grid-template-columns:120px;grid-template-rows:24px 56px">
        <div style="display:grid;grid-row:1 / 3;grid-template-rows:subgrid;
                    grid-auto-flow:column;grid-auto-columns:40px;grid-auto-rows:12px">
          <div id=a style="grid-column:1"></div><div id=b style="grid-column:1"></div>
          <div id=c style="grid-column:1"></div>
          <div id=d style="grid-column:2;grid-row:2 / span 3"></div>
        </div></main>"#,
        &[("a", 0, 0, 40, 24), ("b", 0, 24, 40, 56), ("c", 0, 24, 40, 56),
          ("d", 40, 24, 40, 56)]);
}

#[test]
fn subgrid_fixed_name_repeats_work_and_unsupported_patterns_keep_the_fallback() {
    check(r#"<main style="width:300px;grid-template-columns:80px 220px">
        <div style="display:grid;grid-column:1 / 3;grid-template-columns:subgrid repeat(2,[line]) [tail]">
          <div id=a style="grid-column:2 line / tail;height:20px"></div>
        </div>
        <div style="display:grid;grid-column:1 / 3;grid-template-columns:100px 200px;
                    grid-template-columns:subgrid repeat(auto-fill,[line])">
          <div id=b style="height:20px"></div><div id=c style="height:20px"></div>
        </div></main>"#,
        &[("a", 80, 0, 220, 20), ("b", 0, 20, 100, 20), ("c", 100, 20, 200, 20)]);
}

#[test]
fn subgrid_line_aliases_resolve_locally_and_standalone_axes_fall_back_to_auto() {
    check(r#"<main style="width:300px;grid-template-columns:80px 220px">
        <div style="display:grid;grid-column:1 / 3;grid-template-columns:subgrid [left] [right] [end]">
            <div id=b style="grid-column:right / end;height:24px"></div>
        </div></main><aside style="display:grid;grid-template-columns:subgrid;width:120px">
          <div id=c style="height:10px"></div>
        </aside>"#,
        &[("b", 80, 0, 220, 24), ("c", 0, 24, 120, 10)]);
}

#[test]
fn spanning_intrinsic_width_subtracts_fixed_tracks_and_internal_gutters() {
    for (tracks, span) in [
        ("1fr 30px", "1 / span 2"),
        ("30px 1fr", "-1 / -3"),
        ("auto 30px", "1 / -1"),
        ("[start] 30px 1fr [end]", "start / end"),
        ("minmax(10px, 1fr) 30px", "span 2 / -1"),
    ] {
        let markup = format!(r#"<main style="width:min-content;grid-template-columns:{tracks};
            column-gap:10px;border:10px solid">
            <div id=item style="grid-column:{span}"><div style="width:300px;height:50px"></div></div>
        </main>"#);
        check(&markup, &[("main", 0, 0, 320, 70), ("item", 10, 10, 300, 50)]);
    }
}

#[test]
fn a_shrinking_flex_item_keeps_its_spanning_grid_minimum() {
    check(r#"<div style="display:flex;width:100px">
        <main style="width:auto;grid-template-columns:1fr 30px;gap:10px">
            <div id=item style="grid-column:1/-1"><div style="width:300px;height:20px"></div></div>
        </main></div>"#,
        &[("main", 0, 0, 300, 20), ("item", 0, 0, 300, 20)]);
}

#[test]
fn sized_implicit_tracks_and_caps_reserve_only_their_occupied_space() {
    for tracks in [
        "grid-auto-columns:30px 1fr",
        "grid-template-columns:fit-content(60px) auto",
        "grid-template-columns:minmax(40px,80px) 1fr",
    ] {
        let markup = format!(r#"<main style="width:max-content;{tracks};gap:10px">
            <div id=item style="grid-column:1 / span 2"><div style="width:300px;height:10px"></div></div>
        </main>"#);
        check(&markup, &[("main", 0, 0, 300, 10), ("item", 0, 0, 300, 10)]);
    }
}

#[test]
fn an_intrinsic_fraction_is_shared_by_columns_outside_the_span() {
    let markup = r#"<main style="width:max-content;grid-template-columns:1fr 30px 2fr;column-gap:5px">
        <div id=item style="grid-column:1 / span 2;grid-row:1"><div style="width:135px;height:10px"></div></div>
        <div id=last style="grid-column:3;grid-row:1"></div>
    </main>"#;
    check(markup, &[
        ("main", 0, 0, 340, 10),
        ("item", 0, 0, 135, 10),
        ("last", 140, 0, 200, 10),
    ]);
}

#[test]
fn flex_spans_do_not_inflate_the_auto_track_or_depend_on_item_order() {
    let items = [
        r#"<div id=first style="width:60px;grid-area:1/1"></div>"#,
        r#"<div id=all style="grid-column:1/-1;grid-row:2"><div style="width:320px;height:10px"></div></div>"#,
        r#"<div id=last style="grid-area:1/3"></div>"#,
    ];
    for order in [items.join(""), items.into_iter().rev().collect()] {
        let markup = format!(r#"<main style="width:max-content;grid-template-columns:auto 1fr 2fr;
            grid-template-rows:10px 10px;column-gap:10px">{order}</main>"#);
        check(&markup, &[
            ("main", 0, 0, 320, 20),
            ("first", 0, 0, 60, 10),
            ("last", 160, 0, 160, 10),
            ("all", 0, 10, 320, 10),
        ]);
    }
}

#[test]
fn empty_grid_tracks_expand_scrollable_overflow_and_survive_translation() {
    for items in ["", "<div></div>", "<div style='position:absolute;inset:0'></div>"] {
        let markup = format!(r#"<main style="position:relative;width:100px;height:100px;overflow:scroll;
            padding:10px;grid-template-columns:120px 15px;grid-template-rows:110px 5px;gap:5px">{items}</main>"#);
        let (doc, tree) = layout(&markup);
        let id = doc.get_element_by_id("main").unwrap();
        let mut queue = vec![&tree.root];
        let node = loop {
            let node = queue.pop().expect("grid node");
            if node.dom_node == Some(id) {
                break node;
            }
            queue.extend(node.children.iter());
        };
        let client = node.dims.padding_box();
        assert_eq!((client.width, client.height), (120., 120.));
        let end = (client.x + 160., client.y + 140.);
        assert_eq!(node.grid_overflow_end(), Some(end));
        let mut moved = node.clone();
        moved.translate_subtree(45., 30.);
        assert_eq!(moved.grid_overflow_end(), Some((end.0 + 45., end.1 + 30.)));
        let vp = Rect { x: 0., y: 0., width: 900., height: 600. };
        let hit = crate::find_scrollable_container_at(&tree, vp, 30., 30., 0., 0., 1., None);
        assert_eq!(hit, Some((id, 20.)));
    }
}

#[test]
fn explicit_rows_and_gaps_size_an_empty_grid() {
    check(r#"<main style="grid-template-rows:60px 20px;row-gap:8px"></main>"#,
        &[("main", 0, 0, 900, 88)]);
}

#[test]
fn inner_scroll_range_excludes_the_scroller_border_but_includes_child_borders() {
    for (border, child, expected) in [(4, 116, 20), (12, 100, 4), (15, 90, 0)] {
        let markup = format!(r#"<div id=box style="width:100px;height:100px;overflow:auto;
            border:solid;border-width:1px 2px {border}px 6px">
            <div style="height:{child}px;border-bottom:4px solid"></div></div>"#);
        let (doc, tree) = layout(&markup);
        let id = doc.get_element_by_id("box").unwrap();
        let vp = Rect { x: 0., y: 0., width: 900., height: 600. };
        let hit = crate::find_scrollable_container_at(&tree, vp, 30., 30., 0., 0., 1., None);
        assert_eq!(hit, (expected > 0).then_some((id, expected as f32)), "border={border}");
    }
}

#[test]
fn flexible_scroll_row_preserves_header_footer_and_inner_scroll_extent() {
    for behavior in ["overflow-y:auto", "overflow:hidden", "min-height:0"] {
        let markup = format!(r#"<main style="height:320px;grid-template-rows:auto 1fr auto;gap:10px">
          <header id=head style="height:40px"></header>
          <section id=scroll style="{behavior};padding:10px 0;border:2px solid">
            <div id=content style="height:700px"></div>
          </section>
          <footer id=foot style="height:50px"></footer></main>"#);
        check(&markup, &[
            ("head", 0, 0, 900, 40),
            ("scroll", 0, 50, 900, 210),
            ("content", 2, 62, 896, 700),
            ("foot", 0, 270, 900, 50),
        ]);
    }
}

#[test]
fn visible_overflow_keeps_the_content_minimum_of_a_flexible_row() {
    check(r#"<main style="height:140px;grid-template-rows:auto 1fr auto">
        <div style="height:20px"></div><div id=body><div style="height:180px"></div></div>
        <div id=foot style="height:20px"></div></main>"#,
        &[("body", 0, 20, 900, 180), ("foot", 0, 200, 900, 20)]);
}

#[test]
fn spanning_photo_does_not_repeat_the_first_row() {
    let doc = r#"<main style="grid-template-columns:216px 1fr 200px;grid-template-rows:min-content minmax(auto,100%);grid-column-gap:24px;grid-row-gap:8px">
<div id=photo style="grid-column:1;grid-row:1/-1;height:303px"></div>
<div id=title style="grid-column:2;grid-row:-3/-1;height:36px"></div>
<div id=price style="grid-area:1 / 3;height:84px"></div>
<div id=details style="grid-column:3;grid-row:2;height:14px"></div>
</main><section id=next style="height:30px"></section>"#;
    let expected = &[
        ("main", 0, 0, 900, 303),
        ("photo", 0, 0, 216, 303),
        ("title", 240, 0, 436, 36),
        ("price", 700, 0, 200, 84),
        ("details", 700, 92, 200, 14),
        ("next", 0, 303, 900, 30),
    ];
    check(doc, expected);
    let mut lines = doc.lines().collect::<Vec<_>>();
    lines[1..5].reverse();
    check(&lines.join("\n"), expected);
}

#[test]
fn negative_lines_ignore_implicit_rows_and_reverse_ranges() {
    let doc = r#"<main style="grid-template-columns:repeat(4,100px);grid-template-rows:20px 30px;grid-auto-rows:40px;gap:6px">
<div id=right style="grid-column:-1/-3;grid-row:1"></div>
<div id=all style="grid-row:1/-1;grid-column-start:1;grid-column-end:span 2"></div>
<div id=last style="grid-row-end:-1;grid-column-end:-1"></div>
<div id=low style="grid-area:3 / 1 / span 2 / -1"></div>
</main>"#;
    let expected = &[
        ("main", 0, 0, 900, 148),
        ("right", 212, 0, 206, 20),
        ("all", 0, 0, 206, 56),
        ("last", 318, 26, 100, 30),
        ("low", 0, 62, 418, 86),
    ];
    check(doc, expected);
}

#[test]
fn dense_packing_obeys_order_and_fills_holes() {
    let doc = r#"<main style="grid-auto-flow:dense;grid-template-columns:repeat(3,80px);grid-auto-rows:30px;gap:5px">
<div id=a style="grid-column:span 2"></div>
<div id=b style="grid-column:span 2"></div>
<div id=c></div><div id=d style="order:-2;grid-column:span 3"></div>
</main>"#;
    let expected = &[
        ("main", 0, 0, 900, 100),
        ("a", 0, 35, 165, 30),
        ("b", 0, 70, 165, 30),
        ("c", 170, 35, 80, 30),
        ("d", 0, 0, 250, 30),
    ];
    check(doc, expected);
}

#[test]
fn column_flow_transposes_spans_and_cycles_auto_tracks() {
    let doc = r#"<main style="grid-auto-flow:column;grid-template-rows:60px 40px;grid-auto-columns:75px 125px;gap:10px">
<div id=a></div><div id=b></div><div id=c style="grid-row:span 2"></div><div id=d></div>
</main>"#;
    let expected = &[
        ("main", 0, 0, 900, 110),
        ("a", 0, 0, 75, 60),
        ("b", 0, 70, 75, 40),
        ("c", 85, 0, 125, 110),
        ("d", 220, 0, 75, 60),
    ];
    check(doc, expected);
}

#[test]
fn repeat_preserves_named_lines_and_occurrence_counts() {
    let doc = r#"<main style="grid-template-columns:[left] repeat(3,[Col] 40px [Stop]) [right];grid-template-rows:50px 50px;gap:8px">
<div id=a style="grid-column:Col 2 / right;grid-row:1"></div>
<div id=b style="grid-column:left / span Stop 2;grid-row:2"></div>
<div id=c style="grid-column:Col -1 / -1;grid-row:2"></div>
</main>"#;
    let expected = &[
        ("main", 0, 0, 900, 108),
        ("a", 48, 0, 88, 50),
        ("b", 0, 58, 88, 50),
        ("c", 96, 58, 40, 50),
    ];
    check(doc, expected);
}

#[test]
fn implicit_tracks_repeat_backwards_before_the_explicit_grid() {
    let doc = r#"<main style="grid-template-columns:60px 80px;grid-auto-columns:20px 25px;grid-template-rows:30px;grid-auto-rows:14px 19px;gap:4px">
<div id=a style="grid-area:-3 / -5 / 1 / 1"></div>
<div id=b style="grid-area:1 / 1 / -1 / -1"></div>
<div id=c style="grid-column:3/5;grid-row:2/4"></div>
</main>"#;
    let expected = &[
        ("main", 0, 0, 900, 94),
        ("a", 0, 0, 49, 19),
        ("b", 53, 23, 144, 30),
        ("c", 201, 57, 49, 37),
    ];
    check(doc, expected);
}

#[test]
fn a_cyclic_percentage_uses_the_intrinsic_grid_height_only_once() {
    let pattern = r#"<main style="grid-template-columns:100px 1fr;grid-template-rows:ROWS;gap:8px"><div id=a style="grid-area:1/1/-1/2;height:303px"></div><div id=b style="grid-area:1/2;height:84px"></div><div id=c style="grid-area:2/2;height:14px"></div></main>"#;
    for (rows, h, top) in [
        ("min-content minmax(auto,100%)", 303, 92),
        ("min-content minmax(0,100%)", 317, 303),
        ("min-content 100%", 303, 92),
        ("min-content minmax(auto,160px)", 303, 143),
        ("min-content 1fr", 303, 92),
        ("min-content 30px", 303, 273),
        ("30px 20px", 58, 38),
    ] {
        check(
            &pattern.replace("ROWS", rows),
            &[("main", 0, 0, 900, h), ("c", 108, top, 792, 14)],
        );
    }
}

#[test]
fn explicit_track_limits_also_apply_to_implicit_positions() {
    let markup = r#"<main style="grid-template-columns:4px;grid-template-rows:2px;grid-auto-columns:1px;grid-auto-rows:1px">
    <div id=a style="grid-column:-2147483648;grid-row:2147483647"></div>
    <div id=b style="grid-column:span 2147483647;grid-row:span 2147483647"></div>
    <div id=c style="grid-column:2147483647 / -2147483648;grid-row:-2147483648/2147483647"></div>
    </main>"#;
    check(
        markup,
        // Each axis has one explicit track and 1023 implicit 1px tracks.
        &[
            ("main", 0, 0, 900, 1023 + 2),
            ("b", 0, 0, 1023 + 4, 1023 + 2),
        ],
    );
}

#[test]
fn bounded_tracks_redistribute_remaining_fraction_space() {
    for (tracks, widths) in [
        ("minmax(120px,1fr) 1fr", &[120, 80][..]),
        ("minmax(20px,60px) 1fr 1fr", &[60, 70, 70]),
        ("minmax(20px,60px) minmax(30px,70px) 1fr", &[60, 70, 70]),
        ("minmax(100px,1fr) minmax(80px,2fr) 3fr", &[100, 80, 20]),
        ("minmax(40px,0.25fr) .5fr", &[50, 100]),
        ("minmax(90px,0.25fr) .5fr", &[90, 55]),
        ("minmax(20px,60px) auto 1fr", &[60, 0, 140]),
    ] {
        let mut doc = format!(
            "<main style='width:200px;grid-template-columns:{tracks};grid-template-rows:10px'>"
        );
        let mut expected = vec![("main", 0, 0, 200, 10)];
        let mut x = 0;
        for (id, &width) in ["a", "b", "c"].into_iter().zip(widths) {
            doc.push_str(&format!("<div id={id}></div>"));
            expected.push((id, x, 0, width, 10));
            x += width;
        }
        doc.push_str("</main>");
        check(&doc, &expected);
    }
}

#[test]
fn overlapping_1_to_neg1_img_and_3x3_button_cells_stretch_and_keep_intrinsic_width() {
    let html = r#"
    <div id="g" class="grid">
      <img id="bg" class="bg" width="258" height="258">
      <button id="c1" class="cell" style="grid-row:1;grid-column:1">1</button>
      <button id="c5" class="cell" style="grid-row:2;grid-column:2">5</button>
      <button id="c9" class="cell" style="grid-row:3;grid-column:3">9</button>
    </div>
    "#;
    let css = r#"
      * { box-sizing: border-box; }
      body { margin: 0; }
      .grid {
        display: inline-grid;
        grid-template-columns: repeat(3, 86px);
        grid-template-rows: repeat(3, 86px);
      }
      .bg { grid-column: 1 / -1; grid-row: 1 / -1; width: 100%; height: 100%; display: block; }
      .cell { display: flex; align-items: flex-start; justify-content: flex-end; padding: 4px; border: 1px solid #fff; margin: 0; }
    "#;
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(css)],
        MediaViewport {
            width: 900.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let images = HashMap::new();
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: 900.,
        viewport_h: 600.,
    });
    let g = tree.node_bounds[&doc.get_element_by_id("g").unwrap()];
    let bg = tree.node_bounds[&doc.get_element_by_id("bg").unwrap()];
    let c1 = tree.node_bounds[&doc.get_element_by_id("c1").unwrap()];
    let c5 = tree.node_bounds[&doc.get_element_by_id("c5").unwrap()];
    let c9 = tree.node_bounds[&doc.get_element_by_id("c9").unwrap()];
    assert!((g.width - 258.0).abs() <= 1.0, "inline-grid width={}", g.width);
    assert!((bg.width - 258.0).abs() <= 1.0 && (bg.height - 258.0).abs() <= 1.0);
    assert!((c1.x - 0.0).abs() <= 1.0 && (c1.width - 86.0).abs() <= 1.0 && (c1.height - 86.0).abs() <= 1.0);
    assert!((c5.x - 86.0).abs() <= 1.0 && (c5.y - 86.0).abs() <= 1.0 && (c5.width - 86.0).abs() <= 1.0 && (c5.height - 86.0).abs() <= 1.0);
    assert!((c9.x - 172.0).abs() <= 1.0 && (c9.y - 172.0).abs() <= 1.0 && (c9.width - 86.0).abs() <= 1.0 && (c9.height - 86.0).abs() <= 1.0);

    // Hit test center of cell #5 (86 + 43 = 129, 86 + 43 = 129) must hit button #c5!
    let hit = crate::hit_test_webpage(
        &doc,
        &tree,
        Rect { x: 0.0, y: 0.0, width: 900.0, height: 600.0 },
        129.0,
        129.0,
        0.0,
        0.0,
        1.0,
    )
    .expect("center of cell #5 should hit");
    assert_eq!(hit.node, doc.get_element_by_id("c5").unwrap());
}

#[test]
fn anonymous_grid_text_items_wrap_non_whitespace_and_ignore_inter_element_whitespace() {
    let html = r#"
    <body style="margin:0">
      <div id="text_grid" style="display:grid;width:200px;font-size:20px;line-height:24px">
        Hello Grid
      </div>
      <div id="ws_grid" style="display:grid;grid-template-columns:50px 50px;width:100px">
        <div id="a" style="height:30px"></div>
        <div id="b" style="height:30px"></div>
      </div>
    </body>
    "#;
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let tg = tree.node_bounds[&doc.get_element_by_id("text_grid").unwrap()];
    assert!(
        tg.height >= 20.0,
        "raw text inside display:grid must wrap into an anonymous grid item with non-zero height, got {}",
        tg.height
    );
    let a = tree.node_bounds[&doc.get_element_by_id("a").unwrap()];
    let b = tree.node_bounds[&doc.get_element_by_id("b").unwrap()];
    assert!((a.x - 0.0).abs() < 0.1 && (a.width - 50.0).abs() < 0.1);
    assert!((b.x - 50.0).abs() < 0.1 && (b.width - 50.0).abs() < 0.1);
}

#[test]
fn fit_content_track_enforces_min_content_floor() {
    let html = r#"
    <body style="margin:0">
      <div id="g" style="display:inline-grid;grid-template-columns:fit-content(40px)">
        <div id="item" style="box-sizing:border-box;padding-left:30px;padding-right:30px">
          <div style="width:60px;height:20px"></div>
        </div>
      </div>
    </body>
    "#;
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let g = tree.node_bounds[&doc.get_element_by_id("g").unwrap()];
    let item = tree.node_bounds[&doc.get_element_by_id("item").unwrap()];
    assert!((g.width - 120.0).abs() < 0.5, "expected 120px min-content floor, got {}", g.width);
    assert!((item.width - 120.0).abs() < 0.5);
}

#[test]
fn column_flex_wrap_reverse_baseline_and_viewbox_only_svg_clamping() {
    let html = r#"
    <body style="margin:0">
      <div id="flex" style="display:flex;flex-flow:column wrap-reverse;width:200px;height:200px;align-items:baseline">
        <div id="b1" style="width:80px;height:60px;font-size:16px">A</div>
        <div id="b2" style="width:40px;height:60px;font-size:16px">B</div>
      </div>
      <div id="svg_flex" style="display:flex;flex-direction:column;align-items:flex-start;width:100px">
        <img id="vimg" src="vb.svg" style="max-width:100%">
      </div>
    </body>
    "#;
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut images = HashMap::new();
    let svg_res = ferrum_image::decode_image_resource(
        b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1 1'><rect width='1' height='1' fill='green'/></svg>",
    )
    .expect("viewBox-only SVG should decode");
    assert_eq!(svg_res.has_intrinsic_size(), (false, false));
    images.insert("vb.svg".to_owned(), svg_res);

    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &images,
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let b1 = tree.node_bounds[&doc.get_element_by_id("b1").unwrap()];
    let b2 = tree.node_bounds[&doc.get_element_by_id("b2").unwrap()];
    // Under `column wrap-reverse` in a 200px single-line container, the baseline group (max width 80px)
    // is flush with the cross-start (right) edge: x = 200 - 80 = 120px for left-aligned vertical baselines.
    assert!((b1.x - 120.0).abs() < 0.5, "b1.x={}", b1.x);
    assert!((b2.x - 120.0).abs() < 0.5, "b2.x={}", b2.x);

    let vimg = tree.node_bounds[&doc.get_element_by_id("vimg").unwrap()];
    assert!((vimg.width - 100.0).abs() < 0.5, "vimg.width={}", vimg.width);
    assert!((vimg.height - 100.0).abs() < 0.5, "vimg.height={}", vimg.height);

    // Zero or negative viewBox dimensions must not mark SVG as aspect-only or produce NaN/0 division.
    let zero_vb = ferrum_image::decode_image_resource(
        b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 0 0'><rect width='1' height='1'/></svg>",
    )
    .expect("zero viewBox SVG decodes to default size");
    assert_eq!(zero_vb.has_intrinsic_size(), (true, true));

    // External SVG with root CSS width/height (inline `style` or `<style>`) supplies definite intrinsic dimensions.
    let css_styled_svg = ferrum_image::decode_image_resource(
        b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' style='width:24px;height:24px'><rect width='24' height='24'/></svg>",
    )
    .expect("CSS-sized SVG decodes");
    assert_eq!(css_styled_svg.has_intrinsic_size(), (true, true));

    // `is_paint_only_change` must detect changes in `sizing_fns` arguments (`fit-content(50px)` -> `fit-content(200px)`).
    let d_hover = parse_html("<div id='h'>text</div>");
    let s1 = compute_styles(
        &d_hover,
        &[parse_stylesheet("#h { width: fit-content(50px); }")],
        MediaViewport { width: 800., height: 600., ..Default::default() },
        &InteractionState::default(),
    );
    let s2 = compute_styles(
        &d_hover,
        &[parse_stylesheet("#h { width: fit-content(200px); }")],
        MediaViewport { width: 800., height: 600., ..Default::default() },
        &InteractionState::default(),
    );
    let hid = d_hover.get_element_by_id("h").unwrap();
    assert!(!crate::is_paint_only_change(&s1[&hid], &s2[&hid]));
}

#[test]
fn bidi_override_renders_visual_order_without_double_reordering_punctuation_or_rtl() {
    let html = r#"
    <body style="margin:0">
      <bdo id="r" dir="rtl">(abc!)</bdo>
      <bdo id="l" dir="ltr">אבג</bdo>
      <bdo id="ar_rtl" dir="rtl">سلام</bdo>
      <bdo id="ar_ltr" dir="ltr">سلام</bdo>
    </body>
    "#;
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let mut runs = Vec::new();
    fn collect_runs<'a>(n: &'a LayoutNode, out: &mut Vec<(&'a str, &'a ComputedStyle)>) {
        for r in &n.text_runs {
            out.push((r.text.as_str(), &r.style));
        }
        for c in &n.children {
            collect_runs(c, out);
        }
    }
    collect_runs(&tree.root, &mut runs);
    assert!(runs.iter().any(|(t, s)| *t == "(!cba)" && s.unicode_bidi.is_override()));
    assert!(runs.iter().any(|(t, s)| *t == "אבג" && s.unicode_bidi.is_override()));
    // RTL override on Arabic `"سلام"` must preserve contextual joining + Lam-Alef (`\u{FEFC}`) in visual order.
    assert!(
        runs.iter().any(|(t, s)| t.contains('\u{FEFC}') && s.direction_rtl && s.unicode_bidi.is_override()),
        "expected joined Lam-Alef in RTL bidi-override Arabic run: {:?}",
        runs.iter().map(|(t, _)| *t).collect::<Vec<_>>()
    );
    // Verify `styled_positions` walks left-to-right monotonically on `unicode-bidi: bidi-override`
    // (including LTR override on logical Arabic `"سلام"`).
    for (t, s) in runs {
        let pos = fonts.styled_positions(t, s, 1.0);
        for pair in pos.windows(2) {
            assert!(pair[1] >= pair[0], "non-monotonic override glyph stops for {t}: {pos:?}");
        }
    }
}

#[test]
fn grid_pseudo_element_percentage_width_and_padding_resolve_against_grid_area() {
    let html = r#"
    <body style="margin:0">
      <div id="g"></div>
    </body>
    "#;
    let css = parse_stylesheet(
        r#"
        #g {
            display: grid;
            width: 400px;
            grid-template-columns: 150px 200px;
        }
        #g::before {
            content: "";
            grid-column: 2;
            width: 50%;
            padding-left: 10%;
            height: 12px;
        }
        "#,
    );
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[css],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let gid = doc.get_element_by_id("g").unwrap();
    fn find_node(n: &LayoutNode, target: NodeId) -> Option<&LayoutNode> {
        if n.dom_node == Some(target) {
            return Some(n);
        }
        n.children.iter().find_map(|c| find_node(c, target))
    }
    let g_node = find_node(&tree.root, gid).expect("grid node");
    assert_eq!(g_node.children.len(), 1);
    let before = &g_node.children[0];
    // Grid area in column 2 is 200px wide: `width: 50%` -> 100px content, `padding-left: 10%` -> 20px,
    // total border-box width = 120px at x = 150px (NOT 200px + 40px = 240px against the 400px container).
    assert!(
        (before.dims.content.width - 100.0).abs() < 0.1
            && (before.dims.padding.left - 20.0).abs() < 0.1
            && (before.dims.border_box().x - 150.0).abs() < 0.1
            && (before.dims.border_box().width - 120.0).abs() < 0.1,
        "unexpected ::before dims in grid area: {:?}",
        before.dims
    );
}

#[test]
fn inline_grid_pseudo_definite_width_and_rtl_override_find_in_page() {
    let html = r#"
    <body style="margin:0">
      <div id="ig"><div id="cell"></div></div>
      <div><bdo id="b" dir="rtl">hello</bdo></div>
    </body>
    "#;
    let css = parse_stylesheet(
        r#"
        #ig {
            display: inline-grid;
            grid-template-columns: auto auto;
        }
        #ig::before {
            content: "";
            width: 100px;
            height: 20px;
        }
        #cell {
            width: 50px;
            height: 20px;
        }
        "#,
    );
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[css],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let ig_rect = tree.node_bounds[&doc.get_element_by_id("ig").unwrap()];
    let cell_rect = tree.node_bounds[&doc.get_element_by_id("cell").unwrap()];
    assert!(
        (ig_rect.width - 150.0).abs() < 0.1
            && (cell_rect.x - 100.0).abs() < 0.1
            && (cell_rect.width - 50.0).abs() < 0.1,
        "expected inline-grid 150px wide with #cell at x=100, got ig={ig_rect:?}, cell={cell_rect:?}"
    );

    // Find-in-page must search logical text `"hello"` even when `<bdo dir="rtl">` paints `"olleh"`.
    let logical_hits = tree.find_text_matches("hello");
    let reversed_hits = tree.find_text_matches("olleh");
    assert_eq!(logical_hits.len(), 1, "expected 1 find-in-page match for logical 'hello'");
    assert!(reversed_hits.is_empty(), "visual reversal 'olleh' must not match find-in-page");
}

#[test]
fn intrinsic_flex_basis_grid_pseudo_constraints_pct_height_and_inline_replaced_pct_max() {
    let html = r#"
    <body style="margin:0">
      <div style="display:flex;width:400px">
        <div id="fb_row" style="width:200px;flex:0 0 content"><div style="width:60px;height:10px"></div></div>
      </div>
      <div style="display:flex;flex-direction:column;height:400px">
        <div id="fb_col" style="height:200px;flex:0 0 content"><div style="width:20px;height:60px"></div></div>
      </div>
      <div id="g_min"></div>
      <div id="g_max"></div>
      <div id="g_pct"><div style="grid-area:1/1;width:80px;height:100px"></div></div>
      <div style="width:400px"><canvas id="cv" width="100" height="100" style="max-width:50%"></canvas></div>
    </body>
    "#;
    let css = parse_stylesheet(
        r#"
        #g_min { display: grid; grid-template-columns: 100px; }
        #g_min::before { content: ""; min-width: 200px; height: 10px; }
        #g_max { display: grid; grid-template-columns: 100px; }
        #g_max::before { content: ""; max-width: 40px; height: 10px; }
        #g_pct { display: grid; }
        #g_pct::before { content: ""; grid-area: 1 / 1; height: 50%; align-self: start; }
        "#,
    );
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[css],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    assert!(
        (tree.node_bounds[&doc.get_element_by_id("fb_row").unwrap()].width - 60.0).abs() < 0.1,
        "expected flex:0 0 content row item width 60, got {:?}",
        tree.node_bounds[&doc.get_element_by_id("fb_row").unwrap()]
    );
    assert!(
        (tree.node_bounds[&doc.get_element_by_id("fb_col").unwrap()].height - 60.0).abs() < 0.1,
        "expected flex:0 0 content column item height 60, got {:?}",
        tree.node_bounds[&doc.get_element_by_id("fb_col").unwrap()]
    );
    fn find_node(n: &LayoutNode, target: NodeId) -> Option<&LayoutNode> {
        if n.dom_node == Some(target) {
            return Some(n);
        }
        n.children.iter().find_map(|c| find_node(c, target))
    }
    let gmin_before = &find_node(&tree.root, doc.get_element_by_id("g_min").unwrap()).unwrap().children[0];
    let gmax_before = &find_node(&tree.root, doc.get_element_by_id("g_max").unwrap()).unwrap().children[0];
    let gpct_before = &find_node(&tree.root, doc.get_element_by_id("g_pct").unwrap()).unwrap().children[0];
    assert!((gmin_before.dims.border_box().width - 200.0).abs() < 0.1);
    assert!((gmax_before.dims.border_box().width - 40.0).abs() < 0.1);
    assert!(
        (gpct_before.dims.border_box().height - 50.0).abs() < 0.1,
        "expected ::before height:50% of 100px row == 50, got {:?}",
        gpct_before.dims
    );
    let cv = tree.node_bounds[&doc.get_element_by_id("cv").unwrap()];
    assert!(
        (cv.width - 100.0).abs() < 0.1 && (cv.height - 100.0).abs() < 0.1,
        "expected inline 100x100 canvas with max-width:50% in 400px block to stay 100x100, got {cv:?}"
    );
}

#[test]
fn fit_content_pct_basis_grid_pseudo_auto_margins_and_bdo_atomic_inline_isolation() {
    let html = r#"
    <body style="margin:0">
      <div style="width:400px">
        <div id="fc_pct" style="width:fit-content(50%);padding:20px"><span style="display:inline-block;width:120px;height:10px"></span> <span style="display:inline-block;width:120px;height:10px"></span></div>
      </div>
      <div id="g_auto_ml"></div>
      <div id="g_auto_mx"></div>
      <div><bdo dir="rtl">xy<span id="ib" style="display:inline-block">abc</span></bdo></div>
    </body>
    "#;
    let css = parse_stylesheet(
        r#"
        #g_auto_ml { display: grid; width: 100px; grid-template-columns: 100px; }
        #g_auto_ml::before { content: ""; width: 20px; height: 10px; margin-left: auto; }
        #g_auto_mx { display: grid; width: 100px; grid-template-columns: 100px; }
        #g_auto_mx::before { content: ""; width: 20px; height: 10px; margin: 0 auto; }
        "#,
    );
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[css],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let fc_rect = tree.node_bounds[&doc.get_element_by_id("fc_pct").unwrap()];
    assert!(
        (fc_rect.width - 240.0).abs() < 0.1,
        "expected fit-content(50%) of 400px + 2*20px padding == 240px border-box, got {fc_rect:?}"
    );
    fn find_node(n: &LayoutNode, target: NodeId) -> Option<&LayoutNode> {
        if n.dom_node == Some(target) {
            return Some(n);
        }
        n.children.iter().find_map(|c| find_node(c, target))
    }
    let ml_before = &find_node(&tree.root, doc.get_element_by_id("g_auto_ml").unwrap()).unwrap().children[0];
    let mx_before = &find_node(&tree.root, doc.get_element_by_id("g_auto_mx").unwrap()).unwrap().children[0];
    assert!(
        (ml_before.dims.border_box().x - 80.0).abs() < 0.1
            && (ml_before.dims.border_box().width - 20.0).abs() < 0.1,
        "expected ::before margin-left:auto at x=80, got {:?}",
        ml_before.dims
    );
    assert!(
        (mx_before.dims.border_box().x - 40.0).abs() < 0.1
            && (mx_before.dims.border_box().width - 20.0).abs() < 0.1,
        "expected ::before margin:0 auto at x=40, got {:?}",
        mx_before.dims
    );
    let ib_node = find_node(&tree.root, doc.get_element_by_id("ib").unwrap()).unwrap();
    assert_eq!(
        ib_node.text_runs.len(),
        1,
        "expected 1 text run inside atomic inline-block"
    );
    assert_eq!(
        ib_node.text_runs[0].text, "abc",
        "outer <bdo dir='rtl'> must not reverse text inside atomic inline-block"
    );
}

#[test]
fn grid_pseudo_intrinsic_fit_content_width_and_aspect_ratio_height() {
    let html = r#"
    <body style="margin:0">
      <div id="g_fc"></div>
      <div id="g_ar"></div>
    </body>
    "#;
    let css = parse_stylesheet(
        r#"
        #g_fc { display: grid; width: 300px; grid-template-columns: 300px; font-size: 16px; }
        #g_fc::before {
            content: "aa bb cc dd ee ff gg hh ii jj kk ll mm nn";
            width: fit-content(100px);
        }
        #g_ar { display: grid; width: 200px; grid-template-columns: 200px; }
        #g_ar::before {
            content: "";
            width: 100px;
            aspect-ratio: 1;
            align-self: start;
        }
        "#,
    );
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[css],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    fn find_node(n: &LayoutNode, target: NodeId) -> Option<&LayoutNode> {
        if n.dom_node == Some(target) {
            return Some(n);
        }
        n.children.iter().find_map(|c| find_node(c, target))
    }
    let fc_before = &find_node(&tree.root, doc.get_element_by_id("g_fc").unwrap()).unwrap().children[0];
    let ar_before = &find_node(&tree.root, doc.get_element_by_id("g_ar").unwrap()).unwrap().children[0];
    assert!(
        (fc_before.dims.border_box().width - 100.0).abs() < 0.1,
        "expected ::before width:fit-content(100px) == 100px, got {:?}",
        fc_before.dims
    );
    assert!(
        (ar_before.dims.border_box().width - 100.0).abs() < 0.1
            && (ar_before.dims.border_box().height - 100.0).abs() < 0.1,
        "expected ::before width:100px; aspect-ratio:1 == 100x100, got {:?}",
        ar_before.dims
    );

    // Normal inline and `display: contents` descendants with `direction: ltr` inside `<bdo dir="rtl">`
    // must still follow the outer RTL override (`"cba"` and `"fed"`).
    let bdo_doc = parse_html(
        r#"<body style="margin:0">
          <div id="wrap"><bdo dir="rtl"><span style="direction:ltr">abc</span><span style="display:contents;direction:ltr">def</span></bdo></div>
        </body>"#,
    );
    let bdo_styles = compute_styles(
        &bdo_doc,
        &[],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let bdo_tree = build_layout_tree(LayoutContext {
        doc: &bdo_doc,
        styles: &bdo_styles,
        fonts: &mut FontSystem::new(),
        images: &HashMap::new(),
        viewport_w: 800.,
        viewport_h: 600.,
    });
    let wrap_node = find_node(&bdo_tree.root, bdo_doc.get_element_by_id("wrap").unwrap()).unwrap();
    let texts: Vec<&str> = wrap_node.text_runs.iter().map(|r| r.text.as_str()).collect();
    assert!(
        texts.contains(&"cba") && texts.contains(&"fed"),
        "expected both normal inline and display:contents spans with direction:ltr inside <bdo dir='rtl'> to reverse: {texts:?}"
    );
}
