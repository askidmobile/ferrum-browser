use super::*;
use ferrum_html::parse_html;
/// Geometry from the same local documents rendered at a CSS pixel ratio
/// of 1. Compare rectangles, so differing font rasterizers don't matter.
fn check(markup: &str, expected: &[(&str, i32, i32, i32, i32)]) {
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
