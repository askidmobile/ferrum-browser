//! Sizing rules for definite containers and intrinsic media.
use super::*;
use ferrum_html::parse_html;
use ferrum_image::RgbaImage;

fn boxes(html: &str, css: &str, ids: &[&str]) -> Vec<Rect> {
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(css)],
        MediaViewport {
            width: 800.,
            height: 600.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let images = HashMap::from([(
        "banner.png".to_string(),
        ImageResource::from(RgbaImage::new(360, 40)),
    )]);
    let tree = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: 800.,
        viewport_h: 600.,
    });
    ids.iter()
        .map(|id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()])
        .collect()
}

#[test]
fn nowrap_flex_item_keeps_icon_and_wrapping_caption_in_the_dialog() {
    let markup = r#"<section><div id="row"><i id="icon"></i><span id="caption">После обновления страницы видео на ней не меняются</span></div></section>"#;
    let css = r#"body { margin:0; font:16px Arial }
        section { display:flex; align-items:center }
        #row { width:100%; padding:8px 24px; white-space:nowrap; line-height:0 }
        i { display:inline-block; width:20px; height:20px; vertical-align:middle }
        span { display:inline-block; position:relative; padding-left:16px;
               white-space:normal; line-height:20px; vertical-align:middle }"#;
    for width in [260., 325., 380.] {
        let rules = format!("{css} section {{width:{width}px}}");
        let b = boxes(markup, &rules, &["row", "icon", "caption"]);
        assert_eq!(b[0].width, width, "{b:?}");
        assert_eq!(b[1].width, 20.);
        assert_eq!(b[2].x, 44.);
        assert_eq!(b[2].width, width - 48.);
        assert!(b[2].right() <= width && b[2].height >= 40.);
        assert_eq!(b[0].height, b[2].height + 16.);
    }
}

#[test]
fn nowrap_min_content_adds_atomic_minima_but_preserves_unbreakable_runs() {
    let html = r#"<div id="min"><i></i><b>break here</b></div>
        <div id="max"><i></i><b>break here</b></div>
        <div id="ref"><i></i><b>break</b></div>
        <div id="solid"><i></i><b>break here</b></div>"#;
    let css = r#"div {white-space:nowrap; width:min-content}
        i {display:inline-block; width:20px}
        b {display:inline-block; padding-left:8px; white-space:normal}
        #max, #ref {width:max-content}
        #solid b {white-space:nowrap}"#;
    let b = boxes(html, css, &["min", "max", "ref", "solid"]);
    assert!((b[0].width - b[2].width).abs() < 0.1, "{b:?}");
    assert!(b[1].width > b[0].width);
    assert_eq!(b[3].width, b[1].width);
}

#[test]
fn definite_container_transfers_percentage_height_into_flex_base_width() {
    let b = boxes(
        r#"<section><div><header id=slot><img id=banner src=banner.png></header></div></section>"#,
        r#"body{margin:0}section{height:56px;position:relative}
            div{display:contents}
            header{display:flex;align-items:center;justify-content:center;aspect-ratio:9/1;height:100%;margin:auto;overflow:hidden}
            img{height:100%;object-fit:contain}"#,
        &["slot", "banner"],
    );
    for r in b {
        assert_eq!((r.x, r.width, r.height), (148., 504., 56.));
    }
}

#[test]
fn constrained_ratio_respects_box_model_and_min_overrides_max() {
    let b = boxes(
        r#"<div id=a></div><div id=b></div><div id=c></div>"#,
        r#"body{margin:0}div{aspect-ratio:2/1;height:70px;max-height:50px;border:3px solid;padding:7px}
            #b{box-sizing:border-box}
            #c{min-width:150px;max-width:120px}"#,
        &["a", "b", "c"],
    );
    assert_eq!((b[0].width, b[0].height), (120., 70.));
    assert_eq!((b[1].width, b[1].height), (100., 50.));
    assert_eq!((b[2].width, b[2].height), (170., 70.));
}

#[test]
fn auto_flex_item_image_can_shrink_to_the_transferred_size() {
    let b = boxes(
        "<div><img id=image src=banner.png><span id=text></span></div>",
        "body{margin:0}div{display:flex;height:20px;width:600px;}img{height:100%}span{flex:1}",
        &["image", "text"],
    );
    assert_eq!((b[0].width, b[0].height), (180., 20.));
    assert_eq!((b[1].x, b[1].width), (180., 420.));
}

#[test]
fn nowrap_line_clamps_to_min_and_max_before_alignment_and_reflow() {
    let b = boxes(
        r#"<section><div id=first></div><div id=auto></div><div id=stretch><article id=half></article></div></section><section id=small><div id=big></div></section>"#,
        r#"body{margin:0}section{display:flex;align-items:center;min-height:100px;padding:10px;border:2px solid;box-sizing:border-box}
        div{width:50px;height:20px}#auto{margin-top:auto}#stretch{height:auto;align-self:stretch;padding:3px}
        article{height:50%}#small{min-height:0;max-height:60px}#big{height:80px;padding:4px}"#,
        &["first", "auto", "stretch", "half", "small", "big"],
    );
    assert_eq!((b[0].y, b[1].y, b[2].y), (40., 68., 12.));
    assert_eq!((b[2].height, b[3].height), (76., 35.));
    assert_eq!(
        (b[4].y, b[4].height, b[5].y, b[5].height),
        (100., 60., 86., 88.)
    );
}

#[test]
fn wrapping_rows_distribute_cross_space_even_with_only_one_line() {
    let b = boxes(
        r#"<section><div id=a></div><div id=b></div><div id=c></div></section><section id=single><div id=d></div></section><section id=no><div id=e></div></section>"#,
        r#"body{margin:0}section{display:flex;flex-flow:wrap row-reverse;width:100px;height:90px;gap:10px;place-content:space-between flex-start;align-items:flex-start}
        div{width:42px;height:20px}#single,#no{align-content:center}#no{flex-wrap:nowrap}"#,
        &["a", "b", "c", "d", "e"],
    );
    assert_eq!((b[0].x, b[0].y, b[1].x, b[1].y), (58., 0., 6., 0.));
    assert_eq!((b[2].x, b[2].y), (58., 70.));
    assert_eq!((b[3].x, b[3].y, b[4].y), (58., 125., 180.));
}

#[test]
fn reverse_wrap_stretches_lines_and_keeps_auto_margins_physical() {
    let b = boxes(
        r#"<section><div id=a></div><div id=b></div><div id=c></div><div id=d></div></section>"#,
        r#"body{margin:0}section{display:flex;flex-flow:row wrap-reverse;width:110px;min-height:120px;gap:8px 10px}
        div{width:50px}#a,#d{height:20px}#d{margin-bottom:auto}"#,
        &["a", "b", "c", "d"],
    );
    assert_eq!((b[0].y, b[1].y, b[1].height), (100., 64., 56.));
    assert_eq!((b[2].y, b[2].height, b[3].y), (0., 56., 0.));
}

#[test]
fn reverse_columns_wrap_by_logical_order_and_align_auto_margins() {
    let b = boxes(
        r#"<section><div id=a></div><div id=b></div><div id=c></div><div id=d></div></section>"#,
        r#"body{margin:0}section{display:flex;flex-flow:column-reverse wrap-reverse;
            width:160px;height:110px;gap:10px;align-content:space-around}
        div{height:40px;width:16px}#a,#d{width:40px}#b{margin-right:auto}"#,
        &["a", "b", "c", "d"],
    );
    assert_eq!((b[0].x, b[0].y, b[1].x, b[1].y), (102.5, 70., 102.5, 20.));
    assert_eq!((b[2].x, b[2].y, b[3].x, b[3].y), (41.5, 70., 17.5, 20.));
}

#[test]
fn column_lines_stretch_before_resolving_descendant_widths() {
    let b = boxes(
        r#"<section><div id=a><main id=child></main></div><div id=b></div></section>"#,
        r#"body{margin:0}section{display:flex;flex-flow:wrap column;width:230px;max-height:80px;gap:10px}
        div{height:50px;min-width:30px}main{width:50%}"#,
        &["a", "b", "child"],
    );
    assert_eq!(
        (b[0].x, b[0].width, b[1].x, b[1].width, b[2].width),
        (0., 110., 120., 110., 55.)
    );
}

#[test]
fn width_max_content_exceeds_container_while_fit_content_clamps_and_min_content_shrinks() {
    let b = boxes(
        r#"
        <div id="wrap">
            <div id="track">
                <div class="item"></div>
                <div class="item"></div>
                <div class="item"></div>
                <div class="item"></div>
            </div>
            <div id="fit">
                <span class="chip"></span> <span class="chip"></span> <span class="chip"></span>
            </div>
            <div id="minc">
                <span class="chip"></span> <span class="chip"></span> <span class="chip"></span>
            </div>
        </div>
        <div id="narrow">
            <div id="fit_narrow">
                <span class="chip"></span> <span class="chip"></span>
            </div>
        </div>
        "#,
        r#"
        body { margin: 0; }
        #wrap { width: 300px; }
        #track { display: flex; gap: 20px; width: max-content; }
        .item { width: 280px; height: 20px; flex-shrink: 0; }
        #fit { width: fit-content; }
        #minc { width: min-content; }
        .chip { display: inline-block; width: 140px; height: 20px; }
        #narrow { width: 80px; }
        #fit_narrow { width: fit-content; }
        "#,
        &["track", "fit", "minc", "fit_narrow"],
    );
    // 4 * 280 + 3 * 20 = 1180px unclamped (exceeds 300px container).
    assert!(
        (b[0].width - 1180.0).abs() < 0.5,
        "width: max-content must not clamp to 300px container: {:?}",
        b[0]
    );
    // fit-content inside 300px container with three 140px inline-blocks clamps to 300px.
    assert!(
        (b[1].width - 300.0).abs() < 0.5,
        "width: fit-content must clamp to available 300px: {:?}",
        b[1]
    );
    // min-content shrinks to the widest unbreakable child (140px).
    assert!(
        (b[2].width - 140.0).abs() < 0.5,
        "width: min-content must shrink to 140px: {:?}",
        b[2]
    );
    // fit-content inside 80px container must not shrink below min-content (140px).
    assert!(
        (b[3].width - 140.0).abs() < 0.5,
        "width: fit-content must respect min-content floor 140px: {:?}",
        b[3]
    );
}

#[test]
fn min_width_and_max_width_intrinsic_keywords_constrain_boxes() {
    let b = boxes(
        r#"
        <div id="outer">
            <div id="min_max"><div class="child"></div><div class="child"></div></div>
            <div id="max_min"><span class="part"></span> <span class="part"></span></div>
        </div>
        "#,
        r#"
        body { margin: 0; }
        #outer { width: 200px; }
        #min_max { display: flex; width: 50px; min-width: max-content; }
        .child { width: 180px; height: 10px; }
        #max_min { width: 400px; max-width: min-content; }
        .part { display: inline-block; width: 90px; height: 10px; }
        "#,
        &["min_max", "max_min"],
    );
    assert!(
        (b[0].width - 360.0).abs() < 0.5,
        "min-width: max-content must expand 50px box to 360px: {:?}",
        b[0]
    );
    assert!(
        (b[1].width - 90.0).abs() < 0.5,
        "max-width: min-content must cap 400px box to 90px: {:?}",
        b[1]
    );

    // Intrinsic min-width must be measured independently of smaller max-width on auto-width boxes & flex items.
    let c = boxes(
        r#"
        <div id="blk"><div class="wide"></div></div>
        <div id="row"><div id="flex_item"><div class="wide"></div></div></div>
        "#,
        r#"
        body { margin: 0; }
        #blk { width: auto; min-width: max-content; max-width: 100px; }
        #row { display: flex; width: 500px; }
        #flex_item { width: auto; min-width: max-content; max-width: 100px; }
        .wide { width: 300px; height: 10px; }
        "#,
        &["blk", "flex_item"],
    );
    assert!(
        (c[0].width - 300.0).abs() < 0.5,
        "min-width: max-content must override smaller max-width on block: {:?}",
        c[0]
    );
    assert!(
        (c[1].width - 300.0).abs() < 0.5,
        "min-width: max-content must override smaller max-width on flex item: {:?}",
        c[1]
    );

    // Ancestor intrinsic sizing must include a child's intrinsic min-width override.
    let d = boxes(
        r#"
        <div id="p_max">
            <div id="c_max"><div class="wide"></div></div>
        </div>
        <div id="p_def">
            <div id="c_def"><div class="wide"></div></div>
        </div>
        <div id="p_min">
            <div id="c_min"><div class="wide"></div></div>
        </div>
        "#,
        r#"
        body { margin: 0; }
        #p_max, #p_def { width: max-content; }
        #p_min { width: min-content; }
        #c_max, #c_min { max-width: 50px; min-width: max-content; }
        #c_def { width: 50px; min-width: max-content; }
        .wide { width: 300px; height: 10px; }
        "#,
        &["p_max", "c_max", "p_def", "c_def", "p_min", "c_min"],
    );
    for (idx, name) in ["p_max", "c_max", "p_def", "c_def", "p_min", "c_min"]
        .iter()
        .enumerate()
    {
        assert!(
            (d[idx].width - 300.0).abs() < 0.5,
            "expected {name} width 300px, got {:?}",
            d[idx]
        );
    }

    // Replaced elements (e.g. inline SVG) must also honor intrinsic min-width and max-width constraints.
    let e = boxes(
        r#"
        <div id="sp_min"><svg id="svg_min" width="300" height="100"></svg></div>
        <div id="sp_max"><svg id="svg_max" width="300" height="100"></svg></div>
        "#,
        r#"
        body { margin: 0; }
        #sp_min, #sp_max { width: max-content; }
        #svg_min { display: block; width: 50px; min-width: max-content; }
        #svg_max { display: block; width: 500px; max-width: max-content; }
        "#,
        &["sp_min", "svg_min", "sp_max", "svg_max"],
    );
    for (idx, name) in ["sp_min", "svg_min", "sp_max", "svg_max"].iter().enumerate() {
        assert!(
            (e[idx].width - 300.0).abs() < 0.5,
            "expected {name} width 300px, got {:?}",
            e[idx]
        );
    }

    // `minmax(0px, 1fr)` grid tracks must keep their fixed 0px minimum during min-content measurement.
    let f = boxes(
        r#"
        <div id="frow">
            <div id="gitem"><div class="wide"></div></div>
        </div>
        "#,
        r#"
        body { margin: 0; }
        #frow { display: flex; width: 100px; }
        #gitem { display: grid; grid-template-columns: minmax(0px, 1fr); flex: 1; }
        .wide { width: 300px; height: 10px; }
        "#,
        &["gitem"],
    );
    assert!(
        (f[0].width - 100.0).abs() < 0.5,
        "grid flex item with minmax(0px, 1fr) must shrink to 100px flex row, got {:?}",
        f[0]
    );

    // Stretched column flex items must preserve intrinsic min-width and max-width constraints.
    let g = boxes(
        r#"
        <div id="col_min">
            <div id="col_item_min"><div class="wide"></div></div>
            <div id="col_item_bb"><div class="wide"></div></div>
            <svg id="col_svg_min" width="300" height="100"></svg>
        </div>
        <div id="col_max">
            <div id="col_item_max"><span class="part"></span> <span class="part"></span></div>
        </div>
        "#,
        r#"
        body { margin: 0; }
        #col_min { display: flex; flex-direction: column; width: 100px; }
        #col_item_min { min-width: max-content; }
        #col_item_bb { box-sizing: border-box; padding: 0 10px; min-width: max-content; }
        #col_svg_min { min-width: max-content; }
        #col_max { display: flex; flex-direction: column; width: 500px; }
        #col_item_max { max-width: min-content; }
        .wide { width: 300px; height: 10px; }
        .part { display: inline-block; width: 90px; height: 10px; }
        "#,
        &["col_item_min", "col_item_bb", "col_svg_min", "col_item_max"],
    );
    assert!(
        (g[0].width - 300.0).abs() < 0.5,
        "stretched column flex item with min-width: max-content must stay 300px, got {:?}",
        g[0]
    );
    assert!(
        (g[1].width - 320.0).abs() < 0.5,
        "border-box stretched column flex item with min-width: max-content + 20px padding must be 320px, got {:?}",
        g[1]
    );
    assert!(
        (g[2].width - 300.0).abs() < 0.5 && (g[2].height - 100.0).abs() < 0.5,
        "stretched column flex replaced SVG with min-width: max-content must stay 300x100, got {:?}",
        g[2]
    );
    assert!(
        (g[3].width - 90.0).abs() < 0.5,
        "stretched column flex item with max-width: min-content must cap at 90px, got {:?}",
        g[3]
    );
}
