//! Integration tests for CSS Text wrapping (CSS-17) and writing modes (CSS-19):
//! parsing/computed/inheritance, min-content sizing, line breaking, logical
//! property mapping, vertical block flow and vertical text columns.

use ferrum_css::{
    compute_styles, parse_stylesheet, InteractionState, LineBreak, MediaViewport,
    OverflowWrap, TextOrientation, WordBreak, WritingMode,
};
use ferrum_html::{parse_html, Document, NodeId};
use ferrum_js::JsRuntime;
use ferrum_layout::box_model::{LayoutNode, LayoutTree};
use ferrum_layout::{build_layout_tree, LayoutContext};
use ferrum_net::{HttpClient, Url};
use ferrum_render::FontSystem;
use std::collections::HashMap;

fn layout(html: &str, css: &str, width: f32, height: f32) -> (Document, LayoutTree) {
    let doc = parse_html(&format!(
        "<!doctype html><html><head><style>{css}</style></head><body>{html}</body></html>"
    ));
    let sheet = parse_stylesheet(css);
    let styles = compute_styles(
        &doc,
        &[sheet],
        MediaViewport {
            width,
            height,
            dark_mode: false,
            reduced_motion: false,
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
        viewport_w: width,
        viewport_h: height,
    });
    (doc, tree)
}

fn find_node<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
    if node.dom_node == Some(id) {
        return Some(node);
    }
    node.children().iter().find_map(|child| find_node(child, id))
}

fn node_of<'a>(tree: &'a LayoutTree, doc: &Document, id: &str) -> &'a LayoutNode {
    let nid = doc.get_element_by_id(id).unwrap_or_else(|| panic!("missing #{id}"));
    find_node(tree.root(), nid).unwrap_or_else(|| panic!("no layout node for #{id}"))
}

fn line_count(node: &LayoutNode) -> usize {
    let mut ys: Vec<i32> = node
        .text_runs
        .iter()
        .map(|run| (run.rect.y * 10.0).round() as i32)
        .collect();
    ys.sort_unstable();
    ys.dedup();
    ys.len()
}

fn make_rt(html: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

fn eval_str(rt: &mut JsRuntime, script: &str) -> String {
    let v = rt
        .eval_script(script)
        .unwrap_or_else(|e| panic!("JS error: {e}"));
    rt.val_to_string(&v)
}

#[test]
fn text_wrapping_and_writing_mode_properties_reflect_in_cssom() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          #a {
            word-break: break-all;
            overflow-wrap: anywhere;
            hyphens: auto;
            line-break: strict;
            writing-mode: vertical-rl;
            text-orientation: upright;
          }
          #b { word-wrap: break-word; word-break: bogus; overflow-wrap: nonsense; }
          #c { scroll-snap-type: y proximity; scroll-snap-align: start end; overscroll-behavior: contain none; }
        </style></head><body>
          <div id="a"><span id="child">x</span></div>
          <div id="b"></div>
          <div id="c"></div>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const cs = id => getComputedStyle(document.getElementById(id));
        const out = [];
        out.push(
          cs('a').wordBreak, cs('a').overflowWrap, cs('a').wordWrap,
          cs('a').hyphens, cs('a').lineBreak, cs('a').writingMode,
          cs('a').textOrientation
        );
        out.push(
          cs('child').wordBreak, cs('child').overflowWrap, cs('child').hyphens,
          cs('child').lineBreak, cs('child').writingMode, cs('child').textOrientation
        );
        out.push(cs('b').wordBreak, cs('b').wordWrap, cs('b').overflowWrap);
        out.push(
          cs('c').scrollSnapType, cs('c').scrollSnapAlign,
          cs('c').overscrollBehavior, cs('c').overscrollBehaviorX,
          cs('c').overscrollBehaviorY
        );
        out.push(
          CSS.supports('word-break', 'keep-all'),
          CSS.supports('overflow-wrap', 'anywhere'),
          CSS.supports('hyphens', 'manual'),
          CSS.supports('line-break', 'anywhere'),
          CSS.supports('writing-mode', 'vertical-rl'),
          CSS.supports('text-orientation', 'upright'),
          CSS.supports('word-break', 'bogus'),
          CSS.supports('writing-mode', 'bogus'),
          CSS.supports('scroll-snap-type', 'y mandatory'),
          CSS.supports('scroll-snap-type', 'none mandatory'),
          CSS.supports('overscroll-behavior', 'contain none'),
          CSS.supports('scrll-margin-top', '10px')
        );
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "break-all|anywhere|anywhere|auto|strict|vertical-rl|upright|\
break-all|anywhere|auto|strict|vertical-rl|upright|\
normal|break-word|break-word|\
y|start end|contain none|contain|none|\
true|true|true|true|true|true|false|false|true|false|true|false"
    );
}

#[test]
fn word_break_overflow_wrap_hyphens_and_line_break_affect_line_breaking() {
    let html = r#"
        <div id="normal">abcdefghij</div>
        <div id="breakall">abcdefghij</div>
        <div id="anywhere">abcdefghij</div>
        <div id="breakword">abcdefghij</div>
        <div id="wbreakword">abcdefghij</div>
        <div id="cjknormal">中文字符测试</div>
        <div id="cjkkeep">中文字符测试</div>
        <div id="lbanywhere">abcdefghij</div>
        <div id="shyman">foo&#xAD;bar</div>
        <div id="shynone">foo&#xAD;bar</div>
        <div id="hyphen">foo-bar-baz</div>
        <div id="lbjap">「あ」</div>
        <div id="lbjapa">「あ」</div>
    "#;
    let css = r#"
        body { margin: 0; font: 16px/20px monospace; }
        div { width: 40px; }
        #breakall { word-break: break-all; }
        #anywhere { overflow-wrap: anywhere; }
        #breakword { overflow-wrap: break-word; }
        #wbreakword { word-break: break-word; }
        #cjkkeep { word-break: keep-all; }
        #lbanywhere { line-break: anywhere; }
        #shyman { hyphens: manual; }
        #shynone { hyphens: none; }
        #lbjap { width: 24px; line-break: strict; }
        #lbjapa { width: 24px; line-break: anywhere; }
    "#;
    let (doc, tree) = layout(html, css, 400.0, 600.0);
    let node = |id: &str| node_of(&tree, &doc, id);
    let normal = node("normal");
    assert_eq!(line_count(normal), 1, "overflow-wrap: normal must let a long word overflow");
    assert_eq!(normal.text_runs.len(), 1);
    assert_eq!(normal.text_runs[0].text, "abcdefghij");

    for id in ["breakall", "anywhere", "breakword", "wbreakword"] {
        let n = node(id);
        assert!(line_count(n) >= 2, "{id} must wrap a 10-char Latin token in 40px");
        assert!(n.dims.content.height > normal.dims.content.height, "{id} must be taller than normal");
    }
    assert!(
        node("breakall").text_runs.iter().any(|r| r.text == "a"),
        "word-break: break-all splits between Latin graphemes"
    );

    let cjk_normal = node("cjknormal");
    let cjk_keep = node("cjkkeep");
    assert!(line_count(cjk_normal) >= 2, "normal CJK wraps per ideograph");
    assert_eq!(line_count(cjk_keep), 1, "word-break: keep-all keeps CJK together");
    assert!(cjk_keep.text_runs.iter().map(|r| r.rect.width).sum::<f32>() > 40.0);

    assert!(line_count(node("lbanywhere")) >= 2, "line-break: anywhere breaks Latin");
    assert!(node("lbanywhere").dims.content.height > normal.dims.content.height);

    let shy_manual = node("shyman");
    let shy_none = node("shynone");
    assert_eq!(line_count(shy_none), 1, "hyphens: none ignores the soft hyphen opportunity");
    assert!(line_count(shy_manual) >= 2, "hyphens: manual breaks at the soft hyphen");
    assert!(
        shy_manual.text_runs.iter().all(|r| !r.text.contains('\u{00AD}')),
        "the soft hyphen itself stays invisible"
    );
    assert!(shy_manual.text_runs.iter().any(|r| r.text == "foo"));
    assert!(shy_manual.text_runs.iter().any(|r| r.text == "bar"));

    let hyphen = node("hyphen");
    assert!(line_count(hyphen) >= 2, "hyphen-minus provides break opportunities");
    assert!(hyphen.text_runs.iter().any(|r| r.text == "foo-"));

    let strict_jap = node("lbjap");
    let anywhere_jap = node("lbjapa");
    assert_eq!(line_count(strict_jap), 1, "strict line-break keeps 「 and あ together");
    assert!(line_count(anywhere_jap) >= 2, "line-break: anywhere allows breaking after 「");
}

#[test]
fn overflow_wrap_and_word_break_change_min_content_width() {
    let html = r#"
        <div id="normal">abcdefghij</div>
        <div id="anywhere">abcdefghij</div>
        <div id="breakword">abcdefghij</div>
        <div id="breakall">abcdefghij</div>
        <div id="cjkkeep">中文字符</div>
        <div id="cjkkeepany">中文字符</div>
    "#;
    let css = r#"
        body { margin: 0; font: 16px/20px monospace; }
        div { width: min-content; }
        #anywhere { overflow-wrap: anywhere; }
        #breakword { overflow-wrap: break-word; }
        #breakall { word-break: break-all; }
        #cjkkeep { word-break: keep-all; }
        #cjkkeepany { word-break: keep-all; overflow-wrap: anywhere; }
    "#;
    let (doc, tree) = layout(html, css, 400.0, 600.0);
    let width = |id: &str| node_of(&tree, &doc, id).dims.content.width;
    assert!(width("normal") > width("anywhere"));
    assert!(width("normal") > width("breakall"));
    assert!(
        (width("breakword") - width("normal")).abs() < 0.5,
        "overflow-wrap: break-word must not change min-content: {} vs {}",
        width("breakword"),
        width("normal")
    );
    assert!(width("cjkkeep") > width("cjkkeepany"));
    assert!(width("cjkkeepany") > 0.0);
}

#[test]
fn writing_mode_vertical_blocks_stack_along_block_axis() {
    let html = r#"
        <div id="v"><div id="c1"></div><div id="c2"></div></div>
        <div id="vl"><div id="d1"></div></div>
    "#;
    let css = r#"
        body { margin: 0; }
        #v { writing-mode: vertical-rl; width: 120px; height: 200px; }
        #c1 { width: 40px; height: 30px; }
        #c2 { width: 50px; height: 20px; }
        #vl { writing-mode: vertical-lr; width: 120px; height: 200px; }
        #d1 { width: 40px; height: 30px; }
    "#;
    let (doc, tree) = layout(html, css, 400.0, 600.0);
    let rect = |id: &str| node_of(&tree, &doc, id).dims.content;
    let v = rect("v");
    let c1 = rect("c1");
    let c2 = rect("c2");
    assert!((c1.x - (v.right() - 40.0)).abs() < 0.5, "first vertical-rl block at right edge: {c1:?}");
    assert!((c2.x - (c1.x - 50.0)).abs() < 0.5, "second vertical-rl block to the left: {c2:?}");
    assert!((c1.y - v.y).abs() < 0.5 && (c2.y - v.y).abs() < 0.5);
    let d1 = rect("d1");
    let vl = rect("vl");
    assert!((d1.x - vl.x).abs() < 0.5, "vertical-lr stacks left-to-right: {d1:?} vs {vl:?}");
    assert!((d1.y - vl.y).abs() < 0.5);
}

#[test]
fn writing_mode_text_orientation_columns_and_css_logical_mapping() {
    let html = r#"
        <div id="vt">ab cd</div>
        <div id="vu">ab cd</div>
        <div id="vs">ab cd</div>
        <div id="cjk">中文字</div>
        <div id="wrap">abcdefghij</div>
    "#;
    let css = r#"
        body { margin: 0; }
        div { font: 16px/20px sans-serif; width: 80px; height: 160px; }
        #vt { writing-mode: vertical-rl; }
        #vu { writing-mode: vertical-rl; text-orientation: upright; }
        #vs { writing-mode: vertical-rl; text-orientation: sideways; }
        #cjk { writing-mode: vertical-rl; text-orientation: mixed; }
        #wrap { writing-mode: vertical-rl; height: 30px; word-break: break-all; width: 120px; }
    "#;
    let (doc, tree) = layout(html, css, 400.0, 800.0);
    let node = |id: &str| node_of(&tree, &doc, id);
    let vt = node("vt");
    assert!(vt.text_runs.iter().all(|r| r.vertical), "vertical writing-mode runs");
    assert!(
        vt.text_runs.iter().all(|r| r.vertical_rotated),
        "mixed text-orientation rotates Latin runs"
    );
    assert!(
        vt.text_runs.iter().all(|r| (r.rect.width - 20.0).abs() < 0.5),
        "column thickness uses the 20px line-height: {:?}",
        vt.text_runs.iter().map(|r| r.rect.width).collect::<Vec<_>>()
    );
    let right_edge = vt.dims.content.right();
    assert!(
        vt.text_runs.iter().all(|r| (r.rect.x - (right_edge - 20.0)).abs() < 0.5),
        "vertical-rl single column sits at the right edge"
    );
    let mixed_span = vt
        .text_runs
        .iter()
        .map(|r| r.rect.y + r.rect.height)
        .fold(0.0f32, f32::max)
        - vt.dims.content.y;

    let vu = node("vu");
    assert!(vu.text_runs.iter().all(|r| !r.vertical_rotated));
    let upright_span = vu
        .text_runs
        .iter()
        .map(|r| r.rect.y + r.rect.height)
        .fold(0.0f32, f32::max)
        - vu.dims.content.y;
    assert!(
        upright_span > mixed_span + 10.0,
        "upright stacks four clusters at 1em: upright={upright_span} mixed={mixed_span}"
    );

    let vs = node("vs");
    assert!(vs.text_runs.iter().all(|r| r.vertical_rotated));

    let cjk = node("cjk");
    assert!(
        cjk.text_runs.iter().all(|r| !r.vertical_rotated),
        "mixed CJK clusters stay upright"
    );

    let wrap = node("wrap");
    let xs: Vec<f32> = {
        let mut xs: Vec<f32> = wrap.text_runs.iter().map(|r| r.rect.x).collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        xs.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        xs
    };
    assert!(xs.len() >= 2, "limited height wraps vertical text into multiple columns: {xs:?}");
    assert!(
        xs.windows(2).all(|w| w[0] < w[1]),
        "columns are sorted ascending by x: {xs:?}"
    );
    let first_column_x = wrap.text_runs[0].rect.x;
    let last_column_x = wrap
        .text_runs
        .iter()
        .map(|r| r.rect.x)
        .fold(first_column_x, f32::min);
    assert!(
        first_column_x > last_column_x,
        "vertical-rl columns advance right-to-left: first={first_column_x} last={last_column_x}"
    );
}

#[test]
fn writing_mode_logical_properties_map_through_computed_style() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          body { margin: 0; }
          #v {
            writing-mode: vertical-rl;
            width: 120px;
            height: 40px;
            inline-size: 60px;
            block-size: 70px;
            margin-inline-start: 9px;
            margin-block-start: 7px;
            padding-inline-start: 5px;
          }
          #lr { writing-mode: vertical-lr; margin-block-start: 4px; }
          #rtl { writing-mode: vertical-rl; direction: rtl; margin-inline-start: 11px; }
        </style></head><body>
          <div id="v"></div><div id="lr"></div><div id="rtl"></div>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const cs = id => getComputedStyle(document.getElementById(id));
        const out = [];
        out.push(
          cs('v').width, cs('v').height, cs('v').inlineSize, cs('v').blockSize,
          cs('v').marginTop, cs('v').marginRight, cs('v').marginInlineStart,
          cs('v').paddingTop, cs('v').writingMode
        );
        out.push(cs('lr').marginLeft, cs('lr').marginBlockStart);
        out.push(cs('rtl').marginBottom, cs('rtl').marginInlineStart);
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "70px|60px|60px|70px|9px|7px|9px|5px|vertical-rl|4px|4px|11px|11px"
    );
}

#[test]
fn parsing_helpers_keep_new_enums_consistent() {
    assert_eq!(WordBreak::parse("keep-all"), Some(WordBreak::KeepAll));
    assert_eq!(OverflowWrap::parse("anywhere"), Some(OverflowWrap::Anywhere));
    assert_eq!(LineBreak::parse("strict"), Some(LineBreak::Strict));
    assert_eq!(WritingMode::parse("tb-rl"), Some(WritingMode::VerticalRl));
    assert_eq!(WritingMode::parse("lr-tb"), Some(WritingMode::HorizontalTb));
    assert_eq!(TextOrientation::parse("sideways"), Some(TextOrientation::Sideways));
    assert_eq!(WordBreak::parse("bogus"), None);
    assert_eq!(WritingMode::parse("bogus"), None);
}

#[test]
fn overflow_wrap_preserves_word_boundaries_before_emergency_break() {
    let (doc, tree) = layout(
        r#"<div id="ow">aaaaaa bbbbbb</div>"#,
        "#ow { width: 10ch; font: 16px/1 monospace; overflow-wrap: anywhere; }",
        300.0,
        200.0,
    );
    let node = node_of(&tree, &doc, "ow");
    let mut lines: Vec<(i32, String)> = Vec::new();
    for run in &node.text_runs {
        let y = run.rect.y.round() as i32;
        if let Some((_, text)) = lines.iter_mut().find(|(ly, _)| (*ly - y).abs() <= 2) {
            text.push_str(&run.text);
        } else {
            lines.push((y, run.text.clone()));
        }
    }
    assert_eq!(lines.len(), 2, "expected 2 intact lines, got {lines:?}");
    assert_eq!(lines[0].1.trim(), "aaaaaa");
    assert_eq!(lines[1].1.trim(), "bbbbbb");
}

#[test]
fn vertical_grid_applies_align_self_and_justify_self() {
    let (doc, tree) = layout(
        r#"<div id="g"><div id="c"></div></div>"#,
        "body { margin: 0; } \
         #g { display: grid; writing-mode: vertical-rl; \
              grid-template-columns: 100px; grid-template-rows: 100px; \
              align-items: center; justify-items: center; \
              width: 100px; height: 100px; } \
         #c { width: 20px; height: 20px; }",
        300.0,
        200.0,
    );
    let g = node_of(&tree, &doc, "g").dims.content;
    let c = node_of(&tree, &doc, "c").dims.content;
    assert!(
        ((c.x - g.x) - 40.0).abs() < 0.5 && ((c.y - g.y) - 40.0).abs() < 0.5,
        "expected centered (40,40) in vertical grid, got dx={} dy={}",
        c.x - g.x,
        c.y - g.y
    );
}

#[test]
fn vertical_rtl_grid_mirrors_column_tracks() {
    let (doc, tree) = layout(
        r#"<div id="g"><div id="c"></div></div>"#,
        "body { margin: 0; } \
         #g { display: grid; writing-mode: vertical-rl; direction: rtl; \
              grid-template-columns: 50px 50px; grid-template-rows: 50px; \
              width: 50px; height: 100px; } \
         #c { width: 20px; height: 20px; }",
        300.0,
        200.0,
    );
    let g = node_of(&tree, &doc, "g").dims.content;
    let c = node_of(&tree, &doc, "c").dims.content;
    assert!(
        ((c.y - g.y) - 80.0).abs() < 0.5,
        "vertical-rl + direction:rtl first track item must sit at top=80, got dy={}",
        c.y - g.y
    );
}

#[test]
fn vertical_inline_rtl_grid_scrolls_negative_scroll_top() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          body { margin: 0; }
          #g {
            width: 100px; height: 100px; overflow: scroll;
            display: grid; writing-mode: vertical-lr; direction: rtl;
            grid-template-columns: 120px 20px; grid-template-rows: 110px 10px;
            padding: 10px;
          }
          #g > div { width: 110px; height: 120px; }
        </style></head><body><div id="g"><div></div></div></body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const g = document.getElementById('g');
        const before = g.scrollTop;
        g.scrollBy(0, -100);
        const after = g.scrollTop;
        [before, after, g.scrollHeight].join('|')
        "#,
    );
    assert_eq!(result, "0|-40|160");
}

#[test]
fn vertical_text_align_center_and_inline_batch_after_block() {
    let (doc, tree) = layout(
        r#"<div id="centered">AB</div>
           <div id="mixed"><div id="blk"></div>AB</div>"#,
        "body { margin: 0; font: 16px/20px monospace; } \
         #centered { writing-mode: vertical-rl; height: 200px; width: 60px; text-align: center; } \
         #mixed { writing-mode: vertical-rl; height: 200px; width: 200px; } \
         #blk { width: 50px; height: 50px; }",
        400.0,
        400.0,
    );
    let centered = node_of(&tree, &doc, "centered");
    let min_y = centered.text_runs.iter().map(|r| r.rect.y).fold(f32::INFINITY, f32::min);
    let max_y = centered.text_runs.iter().map(|r| r.rect.bottom()).fold(f32::NEG_INFINITY, f32::max);
    let mid_y = (min_y + max_y) * 0.5;
    assert!(
        (mid_y - 100.0).abs() < 4.0,
        "200px vertical-rl text-align:center should center around y=100, got [{min_y}, {max_y}]"
    );
    let mixed = node_of(&tree, &doc, "mixed");
    let blk = node_of(&tree, &doc, "blk").dims.border_box();
    let gx = mixed.dims.content.x;
    assert!(
        ((blk.x - gx) - 150.0).abs() < 0.5 && ((blk.right() - gx) - 200.0).abs() < 0.5,
        "50px block in 200px vertical-rl should sit at x=150..200, got {}..{}",
        blk.x - gx,
        blk.right() - gx
    );
    assert!(!mixed.text_runs.is_empty(), "inline batch AB must lay out text runs");
    for run in &mixed.text_runs {
        assert!(
            run.rect.right() - gx <= 150.5,
            "inline batch AB must follow block to its left (<=150), got {}..{}",
            run.rect.x - gx,
            run.rect.right() - gx
        );
    }
}

#[test]
fn sideways_lr_rotates_glyphs_counterclockwise() {
    use ferrum_render::Painter;
    let (doc, tree) = layout(
        r#"<div id="slr">L</div><div id="srl">L</div><div id="vrl">L</div>"#,
        "body { margin: 0; font: 32px/40px sans-serif; } \
         #slr { writing-mode: sideways-lr; } \
         #srl { writing-mode: sideways-rl; } \
         #vrl { writing-mode: vertical-rl; }",
        200.0,
        200.0,
    );
    let slr = node_of(&tree, &doc, "slr");
    let srl = node_of(&tree, &doc, "srl");
    let vrl = node_of(&tree, &doc, "vrl");
    assert!(slr.text_runs.iter().any(|r| r.vertical_rotated && r.vertical_ccw));
    assert!(srl.text_runs.iter().any(|r| r.vertical_rotated && !r.vertical_ccw));
    assert!(vrl.text_runs.iter().any(|r| r.vertical_rotated && !r.vertical_ccw));

    let mut style = ferrum_css::ComputedStyle::default();
    style.font_size = 32.0;
    let mut fonts = FontSystem::new();
    let measure = |painter: &Painter| -> (f32, f32, usize) {
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut n = 0usize;
        for py in 0..painter.height as usize {
            for px in 0..painter.width as usize {
                let p = painter.pixels[py * painter.width as usize + px];
                let darkness = 255 - (p & 0xFF);
                if darkness > 40 {
                    let fx = px as f32;
                    let fy = py as f32;
                    sx += fx;
                    sy += fy;
                    min_x = min_x.min(fx);
                    max_x = max_x.max(fx);
                    min_y = min_y.min(fy);
                    max_y = max_y.max(fy);
                    n += 1;
                }
            }
        }
        let inv = 1.0 / n.max(1) as f32;
        let rx = (sx * inv - min_x) / (max_x - min_x).max(1.0);
        let ry = (sy * inv - min_y) / (max_y - min_y).max(1.0);
        (rx, ry, n)
    };
    let mut cw = Painter::new(80, 80);
    cw.clear([255, 255, 255, 255]);
    cw.draw_vertical_styled_text(&mut fonts, 10.0, 10.0, 48.0, "L", &style, 1.0, [0, 0, 0, 255], true, false);
    let mut ccw = Painter::new(80, 80);
    ccw.clear([255, 255, 255, 255]);
    ccw.draw_vertical_styled_text(&mut fonts, 10.0, 10.0, 48.0, "L", &style, 1.0, [0, 0, 0, 255], true, true);
    let (cw_x, cw_y, cw_n) = measure(&cw);
    let (ccw_x, ccw_y, ccw_n) = measure(&ccw);
    assert!(cw_n > 20 && ccw_n > 20, "glyph 'L' must rasterize ink pixels");
    assert!(
        ccw_x > cw_x + 0.1 && ccw_y > cw_y + 0.1,
        "CCW 'L' foot faces right/stem bottom vs CW left/top: ccw=({ccw_x},{ccw_y}) cw=({cw_x},{cw_y})"
    );
    let mut rec = Painter::new(80, 80);
    rec.begin_recording();
    rec.clear([255, 255, 255, 255]);
    rec.draw_vertical_styled_text(&mut fonts, 10.0, 10.0, 48.0, "L", &style, 1.0, [0, 0, 0, 255], true, true);
    let list = rec.finish_recording().expect("display list");
    let mut replay = vec![0xFFFFFFFFu32; 80 * 80];
    list.replay_band(0, &mut replay, 80, false);
    assert_eq!(replay, ccw.pixels, "recorded CCW glyph replay must match direct rasterization");
}

#[test]
fn vertical_line_box_expands_for_wide_inline_blocks() {
    let (doc, tree) = layout(
        r#"<div id="wrap"><span id="a"></span><span id="b"></span></div>"#,
        "body { margin: 0; } \
         #wrap { writing-mode: vertical-rl; width: 240px; height: 40px; line-height: 20px; font-size: 16px; } \
         #a, #b { display: inline-block; width: 80px; height: 30px; }",
        300.0,
        200.0,
    );
    let a = node_of(&tree, &doc, "a").dims.border_box();
    let b = node_of(&tree, &doc, "b").dims.border_box();
    let overlap_x = a.right().min(b.right()) - a.x.max(b.x);
    assert!(
        overlap_x <= 0.5,
        "80px-wide inline-blocks wrapping across vertical-rl lines must not overlap: a={}..{}, b={}..{}",
        a.x,
        a.right(),
        b.x,
        b.right()
    );
}

#[test]
fn vertical_grid_distributes_spanning_intrinsic_tracks() {
    let (doc, tree) = layout(
        r#"<div id="g"><div id="span"></div><div id="r1"></div><div id="r2"></div></div>
           <div id="g2"><div id="span2"></div><div id="f2"></div></div>"#,
        "body { margin: 0; } \
         #g, #g2 { display: grid; writing-mode: vertical-rl; width: 300px; height: 100px; \
                   align-content: start; grid-template-columns: 100px; } \
         #g { grid-template-rows: auto auto; } \
         #g2 { grid-template-rows: auto 30px; } \
         #span, #span2 { grid-row: 1 / 3; width: 80px; height: 20px; } \
         #r1 { grid-row: 1; width: 10px; height: 20px; } \
         #r2 { grid-row: 2; width: 10px; height: 20px; } \
         #f2 { grid-row: 2; width: 30px; height: 20px; }",
        400.0,
        300.0,
    );
    let r1 = node_of(&tree, &doc, "r1").dims.border_box();
    let r2 = node_of(&tree, &doc, "r2").dims.border_box();
    let span = node_of(&tree, &doc, "span").dims.border_box();
    assert!(
        (span.width - 80.0).abs() < 0.5 && (r1.right() - r2.right() - 40.0).abs() < 0.5,
        "auto auto grid with 80px span must allocate 40px+40px: r1={}..{}, r2={}..{}, span={}..{}",
        r1.x, r1.right(), r2.x, r2.right(), span.x, span.right()
    );
    let g2 = node_of(&tree, &doc, "g2").dims.content;
    let f2 = node_of(&tree, &doc, "f2").dims.border_box();
    assert!(
        (g2.right() - f2.right() - 50.0).abs() < 0.5,
        "auto 30px grid with 80px span must allocate 50px+30px: g2.right={}, f2={}..{}",
        g2.right(), f2.x, f2.right()
    );
}

#[test]
fn inline_rtl_vertical_modes_place_items_bottom_to_top() {
    let (doc, tree) = layout(
        r#"<div id="slr"><span id="sb1"></span><span id="sb2"></span></div>
           <div id="vrl"><span id="vb1"></span><span id="vb2"></span></div>
           <div id="slr_text">one two</div>
           <div id="vrl_ltr_text">XX YYYYY</div>"#,
        "body { margin: 0; } \
         #slr { writing-mode: sideways-lr; direction: ltr; width: 100px; height: 200px; font-size: 16px; } \
         #vrl { writing-mode: vertical-rl; direction: rtl; width: 100px; height: 200px; font-size: 16px; } \
         #sb1, #sb2, #vb1, #vb2 { display: inline-block; width: 20px; height: 30px; } \
         #slr_text { writing-mode: sideways-lr; direction: ltr; width: 100px; height: 200px; font-size: 16px; } \
         #vrl_ltr_text { writing-mode: vertical-rl; direction: rtl; width: 100px; height: 200px; font-size: 16px; }",
        300.0,
        240.0,
    );
    let sb1 = node_of(&tree, &doc, "sb1").dims.border_box();
    let sb2 = node_of(&tree, &doc, "sb2").dims.border_box();
    assert!(
        sb1.y > sb2.y + 20.0,
        "sideways-lr must place first inline-block below second: sb1.y={}, sb2.y={}",
        sb1.y,
        sb2.y
    );
    let vb1 = node_of(&tree, &doc, "vb1").dims.border_box();
    let vb2 = node_of(&tree, &doc, "vb2").dims.border_box();
    assert!(
        vb1.y > vb2.y + 20.0,
        "vertical-rl direction:rtl must place first inline-block below second: vb1.y={}, vb2.y={}",
        vb1.y,
        vb2.y
    );
    let slr_text = node_of(&tree, &doc, "slr_text");
    let one = slr_text.text_runs.iter().find(|r| r.text == "one").expect("run 'one'");
    let two = slr_text.text_runs.iter().find(|r| r.text == "two").expect("run 'two'");
    assert!(
        one.rect.y > two.rect.y,
        "sideways-lr must place word 'one' below word 'two': one.y={}, two.y={}",
        one.rect.y,
        two.rect.y
    );
    let vrl_ltr = node_of(&tree, &doc, "vrl_ltr_text");
    let xx = vrl_ltr.text_runs.iter().find(|r| r.text == "XX").expect("run 'XX'");
    let yy = vrl_ltr.text_runs.iter().find(|r| r.text == "YYYYY").expect("run 'YYYYY'");
    assert!(
        xx.rect.y < yy.rect.y,
        "vertical-rl direction:rtl must keep strong-LTR run top-to-bottom: xx.y={}, yy.y={}",
        xx.rect.y,
        yy.rect.y
    );
}

#[test]
fn vertical_grid_measures_intrinsic_inline_size_and_preserves_box_sizing() {
    let (doc, tree) = layout(
        r#"<div id="g"><div id="a">AAAA</div><div id="b">BBBB</div></div>
           <div id="s"><div id="item"></div></div>"#,
        "body { margin: 0; } \
         #g { display: grid; writing-mode: vertical-rl; width: 120px; height: 240px; \
              grid-template-columns: auto auto; justify-content: start; justify-items: start; font-size: 16px; } \
         #s { display: grid; writing-mode: vertical-rl; width: 120px; height: 120px; \
              grid-template-columns: 120px; grid-template-rows: 120px; } \
         #item { box-sizing: content-box; width: 40px; padding: 10px; height: auto; }",
        300.0,
        300.0,
    );
    let a = node_of(&tree, &doc, "a").dims.border_box();
    let b = node_of(&tree, &doc, "b").dims.border_box();
    assert!(
        a.height > 20.0 && b.height > 20.0 && b.y >= a.bottom() - 0.5,
        "vertical auto grid columns must measure text height without overlap: a={a:?}, b={b:?}"
    );
    let item = node_of(&tree, &doc, "item").dims.border_box();
    assert!(
        (item.width - 60.0).abs() < 0.5 && (item.height - 120.0).abs() < 0.5,
        "vertical grid stretch must preserve content-box on unstretched axis (expect 60x120), got {}x{}",
        item.width,
        item.height
    );
}

#[test]
fn vertical_content_editable_offset_and_caret_follow_inline_axis() {
    let (doc, tree) = layout(
        r#"<div id="ed" contenteditable="true">ABCDE</div>"#,
        "body { margin: 0; } #ed { writing-mode: vertical-rl; width: 60px; height: 200px; font-size: 20px; }",
        200.0,
        240.0,
    );
    let ed = doc.get_element_by_id("ed").unwrap();
    let text_node = doc.nodes[ed.0].first_child.expect("text child");
    let run = &node_of(&tree, &doc, "ed").text_runs[0];
    let mut fonts = FontSystem::new();
    let mid_x = run.rect.x + run.rect.width * 0.5;
    let (_, off_top) = ferrum_layout::content_editable_offset(
        &tree,
        &mut fonts,
        &doc,
        ed,
        (mid_x, run.rect.y + 1.0),
        1.0,
    )
    .expect("top hit");
    let (_, off_bot) = ferrum_layout::content_editable_offset(
        &tree,
        &mut fonts,
        &doc,
        ed,
        (mid_x, run.rect.y + run.rect.height - 1.0),
        1.0,
    )
    .expect("bottom hit");
    assert!(
        off_top < off_bot,
        "vertical top vs bottom click at same X must advance offset: top={off_top}, bot={off_bot}"
    );
    let start_caret = ferrum_layout::content_editable_caret_rect(
        &tree, &mut fonts, &doc, text_node, 0, 1.0,
    )
    .expect("start caret");
    let end_caret = ferrum_layout::content_editable_caret_rect(
        &tree, &mut fonts, &doc, text_node, 5, 1.0,
    )
    .expect("end caret");
    assert!(
        end_caret.y > start_caret.y + 20.0 && end_caret.width > end_caret.height,
        "vertical end caret must sit below start as a horizontal bar: start={start_caret:?}, end={end_caret:?}"
    );
}

#[test]
fn vertical_block_children_size_along_logical_block_axis() {
    let (doc, tree) = layout(
        r#"<div id="vp"><div id="va">a</div><div id="vb">b</div><div id="vc">c</div></div>
           <div id="vplr"><div id="vd">d</div><div id="ve">e</div></div>"#,
        "body { margin: 0; } \
         #vp { writing-mode: vertical-rl; width: 200px; height: 100px; line-height: 20px; font-size: 16px; } \
         #vplr { writing-mode: vertical-lr; width: 200px; height: 100px; line-height: 20px; font-size: 16px; } \
         #va, #vb, #vc, #vd, #ve { height: 100px; } \
         #vc { width: 50px; }",
        300.0,
        240.0,
    );
    let va = node_of(&tree, &doc, "va").dims.border_box();
    let vb = node_of(&tree, &doc, "vb").dims.border_box();
    let vc = node_of(&tree, &doc, "vc").dims.border_box();
    assert!(
        (va.width - 20.0).abs() < 0.5
            && (va.x - 180.0).abs() < 0.5
            && (vb.width - 20.0).abs() < 0.5
            && (vb.x - 160.0).abs() < 0.5
            && (vc.width - 50.0).abs() < 0.5
            && (vc.x - 110.0).abs() < 0.5,
        "vertical-rl auto-width children must shrink to line thickness: va={va:?}, vb={vb:?}, vc={vc:?}"
    );
    let vd = node_of(&tree, &doc, "vd").dims.border_box();
    let ve = node_of(&tree, &doc, "ve").dims.border_box();
    assert!(
        (vd.width - 20.0).abs() < 0.5
            && vd.x.abs() < 0.5
            && (ve.width - 20.0).abs() < 0.5
            && (ve.x - 20.0).abs() < 0.5,
        "vertical-lr auto-width children must shrink to line thickness: vd={vd:?}, ve={ve:?}"
    );
}
