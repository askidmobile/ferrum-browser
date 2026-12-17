use super::*;

fn icon(xml: &str) -> RgbaImage {
    decode_svg(xml.as_bytes()).unwrap()
}

#[test]
fn inline_chart_styles_override_attributes_and_reach_the_rasterizer() {
    let doc = ferrum_html::parse_html(
        r##"<svg id="chart" width="80" height="40">
            <g fill-opacity="1" class="bars" fill="#f00">
                <rect width="9" height="8"/>
                <rect x="10" width="9" height="8" style="fill-opacity:initial"/>
                <rect x="20" width="9" height="8" fill-opacity="0.9" class="custom"/>
            </g>
            <line x1="34" x2="64" y1="5" y2="5" stroke="blue" stroke-width="1"/>
            <text x="40" y="18" text-anchor="start" dominant-baseline="alphabetic">ABC</text>
        </svg>"##,
    );
    let sheet = ferrum_css::parse_stylesheet(
        ".bars{fill-opacity:25%}.custom{fill-opacity:.5}
         line{stroke-width:4;stroke-opacity:50%}
         text{font-size:12px;text-anchor:end;dominant-baseline:hanging}",
    );
    let styles = ferrum_css::compute_styles(&doc, &[sheet], Default::default(), &Default::default());
    let root = doc.get_element_by_id("chart").unwrap();
    let image = InlineSvg::new(&doc, &styles)
        .image(root, 80, 40, [0, 0, 0, 255])
        .unwrap();
    assert_eq!(image.get_pixel(5, 4), [255, 0, 0, 64]);
    assert_eq!(image.get_pixel(15, 4), [255, 0, 0, 255]);
    assert_eq!(image.get_pixel(25, 4), [255, 0, 0, 128]);
    assert_eq!(image.get_pixel(40, 3), [0, 0, 255, 128]);
    let pixels = |x, y| image.get_pixel(x, y)[3] > 0;
    assert!((18..30).any(|y| (16..40).any(|x| pixels(x, y))));
    assert!((9..18).all(|y| (0..80).all(|x| !pixels(x, y))));
    assert!((18..40).all(|y| (41..80).all(|x| !pixels(x, y))));
}

#[test]
fn use_resolves_forward_reference_symbol_viewbox_and_inheritance() {
    let img = icon(
        r##"<svg width="24" height="12" color="#ff8000">
    <use x="4" y="2" height="8" width="16" href="#symbol" fill="currentColor"/>
    <defs><symbol id="symbol" viewBox="2 4 4 4"><path d="M2 4h4v4H2Z"/></symbol></defs>
    </svg>"##,
    );
    for y in 0..12 {
        for x in 0..24 {
            let want = if (8..16).contains(&x) && (2..10).contains(&y) {
                [255, 128, 0, 255]
            } else {
                [0; 4]
            };
            assert_eq!(img.get_pixel(x, y), want, "{x} {y}");
        }
    }
}

#[test]
fn masked_group_blends_overlapping_children_once() {
    let img = icon(
        r##"<svg viewBox="0 0 10 10">
    <mask id="m"><rect width="70%" height="100%" fill="white"/><rect width="10%" height="100%" fill="black"/></mask>
    <g style="mask:url('#m');opacity:50%">
    <rect fill="lime" width="100%" height="100%"/><rect x="50%" fill="red" width="50%" height="100%"/>
    </g></svg>"##,
    );
    assert_eq!(img.get_pixel(0, 2), [0; 4]);
    assert_eq!(img.get_pixel(4, 8), [0, 255, 0, 128]);
    assert_eq!(img.get_pixel(6, 1), [255, 0, 0, 128]);
    assert_eq!(img.get_pixel(7, 5), [0; 4]);
}

#[test]
fn foreign_background_blur_clipped_by_a_path() {
    let img = icon(
        r##"<svg viewBox="0 0 16 16">
    <clipPath id="cut"><path clip-rule="evenodd" d="M2 2h12v12H2z M7 7h2v2H7z"/></clipPath>
    <filter id="soft"><feGaussianBlur stdDeviation="0.8"/></filter>
    <g style="clip-path:url(&quot;#cut&quot;)">
    <foreignObject width="18" height="18" transform="translate(-1,-1)" filter="url(#soft)">
    <div style="height:100%;width:100%;background:conic-gradient(red,red 180deg,blue 180deg,blue)"></div>
    </foreignObject></g></svg>"##,
    );
    assert_eq!(img.get_pixel(1, 2), [0; 4]);
    assert_eq!(img.get_pixel(8, 8), [0; 4]);
    assert_eq!(img.get_pixel(4, 4), [0, 0, 255, 255]);
    assert_eq!(img.get_pixel(12, 8), [255, 0, 0, 255]);
    let [r, _, b, a] = img.get_pixel(8, 5);
    assert!(r > 128 && b > 0 && a == 255, "{r} {b} {a}");
}

#[test]
fn gradient_coordinates_transform_stop_inheritance_and_spread() {
    let img = icon(
        r##"<svg width="16" height="10">
    <defs>
    <linearGradient id="paints">
        <stop style="stop-color:#000;stop-opacity:50%"/>
        <stop stop-color="white" offset="100%"/>
    </linearGradient>
    <linearGradient id="g" gradientUnits="userSpaceOnUse" xlink:href="#paints" x2="4" spreadMethod="reflect"/>
    <radialGradient id="rg" href="#paints"/>
    </defs>
    <g transform="translate(2,0)" fill="url(#g)" fill-opacity=".5">
      <rect width="12" height="2"/>
      <rect fill="url(#rg)" x="2" y="2" width="7" height="7"/>
    </g></svg>"##,
    );
    assert_eq!(img.get_pixel(0, 0), [0; 4]);
    assert_eq!(img.get_pixel(2, 0), [32, 32, 32, 72]);
    assert_eq!(img.get_pixel(5, 1), img.get_pixel(6, 1));
    assert_eq!(img.get_pixel(9, 1), img.get_pixel(10, 1));
    assert_eq!(img.get_pixel(7, 5), [0, 0, 0, 64]);
    assert_eq!(img.get_pixel(4, 2), [255, 255, 255, 128]);
}

#[test]
fn nested_viewports_bbox_clipping_and_alpha_masks() {
    let img = icon(
        r##"<svg viewBox="0 0 20 20">
    <clipPath id="half" clipPathUnits="objectBoundingBox">
        <rect width="50%" height="1"/>
    </clipPath>
    <mask id="black" mask-type="alpha">
        <rect x="2" y="2" width="100%" height="100%" fill="black"/>
    </mask>
    <svg x="4" y="5" width="8" height="6" viewBox="2 2 4 4" preserveAspectRatio="none">
      <rect x="2" y="2" width="4" height="4" rx=".5" clip-path="url(#half)" fill="red" mask="url(#black)"/>
    </svg></svg>"##,
    );
    assert_eq!(img.get_pixel(3, 6), [0; 4]);
    assert_eq!(img.get_pixel(4, 6), [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(7, 9), [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(8, 6), [0; 4]);
}

#[test]
fn recursive_references_external_links_and_invalid_path_terminate() {
    let img = icon(
        r##"<svg width="4" height="4">
    <use href="#loop"/><use id="loop" xlink:href="#loop"/>
    <use href="https://example.invalid/external.svg#s"/>
    <path d="M1 1L3 1Z42" fill="red"/>
    <rect width="2" height="2" fill="url(#missing) green"/>
    </svg>"##,
    );
    assert_eq!(img.get_pixel(1, 1), [0, 128, 0, 255]);
    assert_eq!(img.get_pixel(3, 1), [0; 4]);
    assert!(decode_svg(&[0xff]).is_err());
    assert!(decode_svg(format!("<svg>{}</svg>", "<g>".repeat(300)).as_bytes()).is_err());
}

#[test]
fn inline_sprite_links_keep_tree_scope_and_follow_dependencies() {
    let doc = ferrum_html::parse_html(
        r##"<!doctype html><body>
    <svg width="0" height="0">
      <defs><linearGradient id="warm"><stop stop-color="red"/></linearGradient>
        <symbol id="stamp" viewBox="0 0 4 4"><rect width="4" height="4" fill="url(#warm)"/></symbol>
      </defs>
    </svg>
    <svg viewBox="0 0 4 4" id="outer"><use href="#stamp"/></svg>
    <section id="host"><template shadowrootmode="open">
      <svg viewBox="0 0 4 4" id="hidden"><use href="#stamp"/></svg>
      <svg width="0" height="0"><defs><rect id="local" width="4" height="4" fill="lime"/></defs></svg>
      <svg viewBox="0 0 4 4" id="inside"><use xlink:href="#local"/></svg>
    </template></section>
    <svg viewBox="0 0 4 4" id="outside"><use href="#local"/></svg>
    </body>"##,
    );
    let styles = HashMap::new();
    let mut ctx = inline::InlineSvg::new(&doc, &styles);
    let sr = doc
        .shadow_root(doc.get_element_by_id("host").unwrap())
        .unwrap();
    for (scope, key, want) in [
        (doc.root(), "outer", [255, 0, 0, 255]),
        (sr, "hidden", [0; 4]),
        (sr, "inside", [0, 255, 0, 255]),
        (doc.root(), "outside", [0; 4]),
    ] {
        let id = doc
            .descendant_ids(scope)
            .find(|&id| doc.as_element(id).and_then(|e| e.id.as_deref()) == Some(key))
            .unwrap();
        let image = ctx.image(id, 8, 8, [0, 0, 0, 255]).unwrap();
        assert_eq!(image.get_pixel(4, 4), want, "{key}");
    }
}

#[test]
fn image_element_renders_base64_png_percent_svg_and_respects_aspect_and_opacity() {
    // 2x1 PNG: left pixel red, right pixel blue.
    let mut src = RgbaImage::new(2, 1);
    src.set_pixel(0, 0, [255, 0, 0, 255]);
    src.set_pixel(1, 0, [0, 0, 255, 255]);
    let png_b64 = ferrum_net::base64::encode(&src.encode_png());

    // 1. Base64 PNG with preserveAspectRatio="xMidYMid meet" inside an 8x8 box -> 8x4 centered vertically.
    let xml = format!(
        r##"<svg width="12" height="12">
            <image x="2" y="2" width="8" height="8" href="data:image/png;base64,{png_b64}" opacity="0.5"/>
        </svg>"##
    );
    let img = icon(&xml);
    // Letterboxed rows inside the 8x8 box (y=2,3 and y=8,9) stay transparent.
    assert_eq!(img.get_pixel(4, 2), [0; 4]);
    assert_eq!(img.get_pixel(4, 9), [0; 4]);
    // Centered image covers y in 4..8: left half red, right half blue, alpha ~128.
    let left = img.get_pixel(3, 5);
    assert!(left[0] > 240 && left[2] < 15 && (126..=130).contains(&left[3]), "{left:?}");
    let right = img.get_pixel(8, 5);
    assert!(right[2] > 240 && right[0] < 15 && (126..=130).contains(&right[3]), "{right:?}");

    // 2. xlink:href percent-encoded nested SVG + transform + external URL ignored.
    let nested_xml = r##"<svg width="10" height="10">
        <image xlink:href="https://example.invalid/blocked.png" width="10" height="10"/>
        <image xlink:href="data:image/svg+xml,%3Csvg%20width%3D%224%22%20height%3D%224%22%3E%3Crect%20width%3D%224%22%20height%3D%224%22%20fill%3D%22%2300ff00%22/%3E%3C/svg%3E"
               transform="translate(3,4)" width="4" height="4" preserveAspectRatio="none"/>
    </svg>"##;
    let img2 = icon(nested_xml);
    assert_eq!(img2.get_pixel(0, 0), [0; 4]);
    assert_eq!(img2.get_pixel(5, 6), [0, 255, 0, 255]);
    assert_eq!(img2.get_pixel(8, 6), [0; 4]);
}

#[test]
fn text_and_tspan_render_glyphs_with_anchor_baseline_transform_and_opacity() {
    // Basic <svg><text>SVG</text></svg>
    let img = icon(
        r##"<svg width="64" height="24">
            <text x="4" y="18" font-size="16" fill="#ff0000">SVG</text>
        </svg>"##,
    );
    let mut red_pixels = 0usize;
    let mut left_hits = 0usize;
    let mut right_hits = 0usize;
    for y in 0..24 {
        for x in 0..64 {
            let px = img.get_pixel(x, y);
            if px[0] > 200 && px[1] < 20 && px[2] < 20 && px[3] > 0 {
                red_pixels += 1;
                if x < 14 {
                    left_hits += 1;
                } else if x > 22 {
                    right_hits += 1;
                }
            }
        }
    }
    assert!(red_pixels >= 25, "expected visible red SVG glyphs, got {red_pixels}");
    assert!(left_hits > 0 && right_hits > 0, "expected glyphs across full 'SVG' span");
    assert_eq!(img.get_pixel(0, 0), [0; 4]);
    assert_eq!(img.get_pixel(60, 12), [0; 4]);

    // text-anchor="middle", dominant-baseline="middle", and <tspan> with distinct fill & opacity
    let img2 = icon(
        r##"<svg width="64" height="24">
            <text x="32" y="12" font-size="12" text-anchor="middle" dominant-baseline="middle" fill="#00ff00">A<tspan fill="#0000ff" opacity="0.5">B</tspan></text>
        </svg>"##,
    );
    let mut green_left = 0usize;
    let mut blue_right_semi = 0usize;
    for y in 4..20 {
        for x in 0..64 {
            let px = img2.get_pixel(x, y);
            if x < 32 && px[1] > 200 && px[3] > 200 {
                green_left += 1;
            }
            if x >= 32 && px[2] > 200 && px[3] > 0 && px[3] <= 140 {
                blue_right_semi += 1;
            }
        }
    }
    assert!(green_left > 5 && blue_right_semi > 5, "green={green_left} blue={blue_right_semi}");

    // Inline DOM <svg><text>SVG</text></svg> via InlineSvg
    let doc = ferrum_html::parse_html(
        r##"<!doctype html><body><svg id="t" width="48" height="20"><text x="4" y="16" font-size="14" fill="#ff0000">SVG</text></svg></body>"##,
    );
    let styles = HashMap::new();
    let mut ctx = inline::InlineSvg::new(&doc, &styles);
    let svg_id = doc.get_element_by_id("t").unwrap();
    let inline_img = ctx.image(svg_id, 48, 20, [0, 0, 0, 255]).unwrap();
    let painted = inline_img
        .data
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[3] > 0)
        .count();
    assert!(painted >= 20, "expected inline SVG <text> to paint, got {painted}");
}

#[test]
fn standalone_svg_style_wpt_logo_classes_render_exact_colors() {
    // Mirrors wpt.fyi `/static/logo.svg`: `<style>` rules assign `.st0`, `.st1`, `.st2` fills
    // so shapes must NOT fall back to black `#000000`.
    let img = icon(
        r##"<?xml version="1.0" encoding="utf-8"?>
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 30 10" width="30" height="10">
            <style type="text/css">
                /* WPT brand palette */
                .st0{fill:#003C57;}
                .st1{fill:#7ED2EE;}
                .st2{fill:#FFFFFF;}
            </style>
            <rect class="st0" x="0" y="0" width="10" height="10"/>
            <path class="st1" d="M10 0h10v10H10Z"/>
            <polygon class="st2" points="20,0 30,0 30,10 20,10"/>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0x00, 0x3C, 0x57, 255]);
    assert_eq!(img.get_pixel(15, 5), [0x7E, 0xD2, 0xEE, 255]);
    assert_eq!(img.get_pixel(25, 5), [0xFF, 0xFF, 0xFF, 255]);
}

#[test]
fn standalone_svg_style_cascade_specificity_combinators_cdata_and_important() {
    let img = icon(
        r##"<svg viewBox="0 0 80 10" width="80" height="10">
            <style><![CDATA[
                /* Universal & type selectors beat XML presentation attrs */
                * { fill: #111111; }
                rect { fill: #222222; }
                /* Comma-separated selector list + multi-class compound */
                .c1, .c2 { fill: #333333; }
                rect.c1.extra { fill: #444444; }
                /* Specificity: #id beats class & tag even if earlier in source */
                #hero, #inline-win { fill: #0000FF; }
                rect.c1 { fill: #00FF00; }
                /* Descendant and child combinators */
                g#layer path.st0 { fill: #AA5500; }
                g#outer > rect.child-only { fill: #00AA55; }
                /* !important rule overrides normal inline style */
                .imp { fill: #CC00CC !important; }
                /* Source order tie-break for equal specificity */
                .tie { fill: #120000; }
                .tie { fill: #009999; }
            ]]></style>
            <style type="text/plain">
                /* Non-CSS style block must be ignored */
                .st0, rect, #hero { fill: #FF00FF !important; }
            </style>
            <!-- 0..10: presentation attr fill=#ff0000 overridden by rect rule (#222222) -->
            <rect x="0" y="0" width="10" height="10" fill="#ff0000"/>
            <!-- 10..20: #hero (1,0,0) beats rect.c1 (0,1,1) -> #0000FF -->
            <rect id="hero" class="c1" x="10" y="0" width="10" height="10"/>
            <!-- 20..30: rect.c1.extra (0,2,1) beats rect.c1 (0,1,1) -> #444444 -->
            <rect class="c1 extra" x="20" y="0" width="10" height="10"/>
            <!-- 30..40: inline style beats #inline-win normal #id rule -> #FF8800 -->
            <rect id="inline-win" class="c2" x="30" y="0" width="10" height="10" style="fill:#FF8800"/>
            <!-- 40..50: !important in <style> beats normal inline style -> #CC00CC -->
            <rect class="imp" x="40" y="0" width="10" height="10" style="fill:#001122"/>
            <!-- 50..60: !important in inline style beats !important in <style> -> #77EE11 -->
            <rect class="imp" x="50" y="0" width="10" height="10" style="fill:#77EE11 !important"/>
            <!-- 60..70: descendant combinator g#layer path.st0 -> #AA5500 -->
            <g id="layer"><g><path class="st0" d="M60 0h10v10H60Z"/></g></g>
            <!-- 70..80: child combinator g#outer > rect.child-only -> #00AA55; nested non-child falls back to .tie (#009999) -->
            <g id="outer">
                <rect class="child-only" x="70" y="0" width="5" height="10"/>
                <g><rect class="child-only tie" x="75" y="0" width="5" height="10"/></g>
            </g>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0x22, 0x22, 0x22, 255]);
    assert_eq!(img.get_pixel(15, 5), [0x00, 0x00, 0xFF, 255]);
    assert_eq!(img.get_pixel(25, 5), [0x44, 0x44, 0x44, 255]);
    assert_eq!(img.get_pixel(35, 5), [0xFF, 0x88, 0x00, 255]);
    assert_eq!(img.get_pixel(45, 5), [0xCC, 0x00, 0xCC, 255]);
    assert_eq!(img.get_pixel(55, 5), [0x77, 0xEE, 0x11, 255]);
    assert_eq!(img.get_pixel(65, 5), [0xAA, 0x55, 0x00, 255]);
    assert_eq!(img.get_pixel(72, 5), [0x00, 0xAA, 0x55, 255]);
    assert_eq!(img.get_pixel(77, 5), [0x00, 0x99, 0x99, 255]);
}

#[test]
fn standalone_svg_style_preserves_group_use_inheritance_and_late_defs_style() {
    let img = icon(
        r##"<svg viewBox="0 0 40 10" width="40" height="10">
            <!-- 0..10: child inherits fill from styled <g> -->
            <g class="brand">
                <rect x="0" y="0" width="10" height="10"/>
            </g>
            <!-- 10..20: <use> inherits fill from styled <g> into unstyled target -->
            <g class="accent">
                <use href="#plain-box" x="10" y="0"/>
            </g>
            <!-- 20..30: <use> target's own <style> class beats inherited fill -->
            <g fill="#FF0000">
                <use href="#styled-box" x="20" y="0"/>
            </g>
            <!-- 30..40: XML entity &gt; in <style> + display override from none to inline -->
            <g class="reveal">
                <rect display="none" x="30" y="0" width="10" height="10"/>
            </g>
            <defs>
                <rect id="plain-box" width="10" height="10"/>
                <rect id="styled-box" class="brand" width="10" height="10"/>
                <style>
                    /* Late <style> inside <defs> still applies to earlier shapes */
                    .brand { fill: #003C57; }
                    .accent { fill: #7ED2EE; }
                    g.reveal &gt; rect { display: inline; fill: #22AA44; }
                </style>
            </defs>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0x00, 0x3C, 0x57, 255]);
    assert_eq!(img.get_pixel(15, 5), [0x7E, 0xD2, 0xEE, 255]);
    assert_eq!(img.get_pixel(25, 5), [0x00, 0x3C, 0x57, 255]);
    assert_eq!(img.get_pixel(35, 5), [0x22, 0xAA, 0x44, 255]);
}

#[test]
fn standalone_svg_style_selector_list_max_specificity_opacity_and_gradient_stop() {
    let img = icon(
        r##"<svg viewBox="0 0 30 10" width="30" height="10">
            <style>
                /* Selector list must take max matching specificity (#id-win = 1,0,0 > .cls = 0,1,0) */
                rect, #id-win { fill: #0044FF; }
                .cls { fill: #FF0000; }
                .semi { fill: #00FF00; fill-opacity: 0.5; }
                .grad-stop { stop-color: #FF00AA; }
                .grad-rect { fill: url(#styled-grad); }
            </style>
            <defs>
                <linearGradient id="styled-grad">
                    <stop class="grad-stop" offset="0%"/>
                    <stop class="grad-stop" offset="100%"/>
                </linearGradient>
            </defs>
            <rect id="id-win" class="cls" x="0" y="0" width="10" height="10"/>
            <rect class="semi" x="10" y="0" width="10" height="10"/>
            <rect class="grad-rect" x="20" y="0" width="10" height="10"/>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0x00, 0x44, 0xFF, 255]);
    assert_eq!(img.get_pixel(15, 5), [0x00, 0xFF, 0x00, 128]);
    assert_eq!(img.get_pixel(25, 5), [0xFF, 0x00, 0xAA, 255]);
}

#[test]
fn standalone_svg_style_hardening_nth_overflow_many_siblings_and_amplification() {
    // 1. Extreme :nth-child / :nth-of-type offsets must not overflow i32 or panic.
    let img = icon(
        r##"<svg viewBox="0 0 20 10" width="20" height="10">
            <style>
                rect:nth-child(-n-2147483646) { fill: #FF0000; }
                rect:nth-child(-1n-2147483648) { fill: #00FF00; }
                rect:nth-of-type(1n+2147483647) { fill: #0000FF; }
                rect:nth-of-type(1) { fill: #123456; }
                rect:nth-of-type(2) { fill: #654321; }
            </style>
            <rect x="0" y="0" width="10" height="10"/>
            <rect x="10" y="0" width="10" height="10"/>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0x12, 0x34, 0x56, 255]);
    assert_eq!(img.get_pixel(15, 5), [0x65, 0x43, 0x21, 255]);

    // 2. 32,000 sibling <rect/> elements with :nth-child(odd) stay linear (O(N)), not quadratic.
    let mut many = String::with_capacity(32_000 * 10 + 128);
    many.push_str(
        r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>rect:nth-child(odd){fill:#00FF00}</style>"##,
    );
    for _ in 0..32_000 {
        many.push_str("<rect/>");
    }
    many.push_str("</svg>");
    let start = std::time::Instant::now();
    assert!(decode_svg(many.as_bytes()).is_ok());
    assert!(
        start.elapsed().as_secs() < 5,
        "32,000 sibling :nth-child(odd) took too long: {:?}",
        start.elapsed()
    );

    // 3. Large stylesheet value matching many elements is bounded by MAX_CASCADED_BYTES.
    let mut amp = String::with_capacity(96 * 1024);
    amp.push_str(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>rect{font-family:""##);
    for _ in 0..(64 * 1024) {
        amp.push('a');
    }
    amp.push_str(r##"";fill:#112233}</style>"##);
    for _ in 0..2_000 {
        amp.push_str("<rect/>");
    }
    amp.push_str("</svg>");
    let err = decode_svg(amp.as_bytes()).expect_err("style amplification must hit byte budget");
    assert!(
        err.contains("SVG style byte limit exceeded"),
        "unexpected amplification error: {err}"
    );

    // 4. Repeated declarations in a single rule deduplicate & respect work budget (fast, linear).
    let mut dup_decls = String::with_capacity(260 * 1024);
    dup_decls.push_str(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>rect{"##);
    for _ in 0..20_000 {
        dup_decls.push_str("fill:red;");
    }
    dup_decls.push_str("}</style>");
    for _ in 0..4_000 {
        dup_decls.push_str("<rect/>");
    }
    dup_decls.push_str("</svg>");
    let start_dup = std::time::Instant::now();
    assert!(decode_svg(dup_decls.as_bytes()).is_ok());
    assert!(
        start_dup.elapsed().as_secs() < 5,
        "20k repeated declarations x 4k rects took too long: {:?}",
        start_dup.elapsed()
    );

    // 5. Malformed `</` runs inside <style> scan in strictly linear O(N) time.
    let mut bad_close = String::with_capacity(850 * 1024);
    bad_close.push_str(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>"##);
    for _ in 0..400_000 {
        bad_close.push_str("</");
    }
    bad_close.push_str("x></style><rect width=\"4\" height=\"4\" fill=\"#00AAFF\"/></svg>");
    let start_scan = std::time::Instant::now();
    let scanned = decode_svg(bad_close.as_bytes()).expect("malformed </ runs must decode linearly");
    assert!(
        start_scan.elapsed().as_secs() < 5,
        "400k malformed </ runs took too long: {:?}",
        start_scan.elapsed()
    );
    assert_eq!(scanned.get_pixel(2, 2), [0x00, 0xAA, 0xFF, 255]);

    // 6. Repeated compound class requirements on huge class attributes stay linear (O(1) set lookup).
    let mut big_class = String::with_capacity(260 * 1024);
    big_class.push_str(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>"##);
    for _ in 0..16_000 {
        big_class.push_str(".z");
    }
    big_class.push_str(r##"{fill:#22CC44}</style><rect width="4" height="4" class=""##);
    for _ in 0..100_000 {
        big_class.push_str("a ");
    }
    big_class.push_str(r##"z"/></svg>"##);
    let start_cls = std::time::Instant::now();
    let cls_img = decode_svg(big_class.as_bytes()).expect("huge class list must decode linearly");
    assert!(
        start_cls.elapsed().as_secs() < 5,
        "16k .z x 100k class tokens took too long: {:?}",
        start_cls.elapsed()
    );
    assert_eq!(cls_img.get_pixel(2, 2), [0x22, 0xCC, 0x44, 255]);

    // 7. Distinct compound class requirements and attr token scans charge the shared work budget.
    let mut distinct_cls = String::with_capacity(280 * 1024);
    distinct_cls.push_str(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>rect"##);
    for i in 0..2_000 {
        distinct_cls.push_str(&format!("[data-k~=\"v{i}\"]"));
    }
    distinct_cls.push_str(r##"{fill:#FF0000}</style><rect width="4" height="4" data-k=""##);
    for _ in 0..20_000 {
        distinct_cls.push_str("a ");
    }
    distinct_cls.push_str(r##"v0"/></svg>"##);
    let start_attr = std::time::Instant::now();
    assert!(decode_svg(distinct_cls.as_bytes()).is_ok());
    assert!(
        start_attr.elapsed().as_secs() < 5,
        "2k attr ~= checks x 20k tokens took too long: {:?}",
        start_attr.elapsed()
    );

    // 8. Case-insensitive `[attr*="..." i]` substring matching stays strictly linear (KMP).
    let mut ci_sub = String::with_capacity(800 * 1024);
    ci_sub.push_str(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>rect[data-x*=""##);
    for _ in 0..256_000 {
        ci_sub.push('a');
    }
    ci_sub.push_str(r##"b" i]{fill:#FF0000}</style><rect width="4" height="4" fill="#00AA00" data-x=""##);
    for _ in 0..512_000 {
        ci_sub.push('a');
    }
    ci_sub.push_str(r##""/></svg>"##);
    let start_kmp = std::time::Instant::now();
    let kmp_img = decode_svg(ci_sub.as_bytes()).expect("large case-insensitive *= must decode linearly");
    assert!(
        start_kmp.elapsed().as_secs() < 5,
        "case-insensitive *= KMP probe took too long: {:?}",
        start_kmp.elapsed()
    );
    assert_eq!(kmp_img.get_pixel(2, 2), [0x00, 0xAA, 0x00, 255]);
}

#[test]
fn standalone_svg_style_element_class_participates_in_combinators() {
    let img = icon(
        r##"<svg viewBox="0 0 10 10" width="10" height="10">
            <style class="marker">style.marker + rect { fill: #FF0000; }</style>
            <rect width="10" height="10" fill="#0000FF"/>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0xFF, 0x00, 0x00, 255]);
}

#[test]
fn standalone_svg_style_utf8_at_rules_and_font_src_never_panic() {
    let img = icon(
        r##"<svg viewBox="0 0 10 10" width="10" height="10">
            <style>
                @aaaaaé;
                @import aaaé;
                @font-face {
                    font-family: a;
                    src: é, aaaaaaaaaaaaaaaaaé, image-set(aaaé);
                }
                rect { fill: #12AB34; }
            </style>
            <rect width="10" height="10"/>
        </svg>"##,
    );
    assert_eq!(img.get_pixel(5, 5), [0x12, 0xAB, 0x34, 255]);
}

#[test]
fn standalone_svg_style_nested_selector_bomb_and_invalid_declaration_fallbacks() {
    // 1. Exponential CSS nesting (`&&{` x 30 levels) must be bounded before allocation.
    let mut bomb = String::from(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>.a{"##);
    for _ in 0..30 {
        bomb.push_str("&&{");
    }
    bomb.push_str("fill:#FF0000;");
    for _ in 0..31 {
        bomb.push('}');
    }
    bomb.push_str(r##"rect{fill:#00CC66}</style><rect class="a" width="4" height="4"/></svg>"##);
    let start = std::time::Instant::now();
    let bomb_img = decode_svg(bomb.as_bytes()).expect("nested selector bomb must stay bounded");
    assert!(
        start.elapsed().as_secs() < 5,
        "nested selector bomb took too long: {:?}",
        start.elapsed()
    );
    assert_eq!(bomb_img.get_pixel(2, 2), [0x00, 0xCC, 0x66, 255]);

    // 1b. Wide nested sibling fanout inside a large expanded selector must stay bounded.
    let mut fanout = String::from(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>.a{"##);
    for _ in 0..10 {
        fanout.push_str("&&{");
    }
    for _ in 0..5000 {
        fanout.push_str("&{}");
    }
    for _ in 0..11 {
        fanout.push('}');
    }
    fanout.push_str(r##"rect{fill:#112233}</style><rect class="a" width="4" height="4"/></svg>"##);
    let start = std::time::Instant::now();
    let fanout_img = decode_svg(fanout.as_bytes()).expect("nested fanout must stay bounded");
    assert!(
        start.elapsed().as_secs() < 5,
        "nested fanout took too long: {:?}",
        start.elapsed()
    );
    assert_eq!(fanout_img.get_pixel(2, 2), [0x11, 0x22, 0x33, 255]);

    // 1c. Repeated selector cloning via interleaved declarations and nested blocks must stay bounded.
    let mut clone_bomb_unknown = String::from(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>"##);
    for _ in 0..2000 {
        clone_bomb_unknown.push_str(".a");
    }
    clone_bomb_unknown.push('{');
    for _ in 0..2000 {
        clone_bomb_unknown.push_str("fill:#123456;@x{}");
    }
    clone_bomb_unknown.push_str(r##"}</style><rect class="a" width="4" height="4"/></svg>"##);
    let img_unknown = decode_svg(clone_bomb_unknown.as_bytes()).expect("unknown nested block clone bomb");
    assert_eq!(img_unknown.get_pixel(2, 2), [0x12, 0x34, 0x56, 255]);

    // Same pattern with non-empty real nested rules that DO trigger flush_decls must hit the budget cleanly.
    let mut clone_bomb_nested = String::from(r##"<svg viewBox="0 0 4 4" width="4" height="4"><style>"##);
    let mut css_probe = String::new();
    for _ in 0..2000 {
        css_probe.push_str(".a");
    }
    css_probe.push('{');
    for _ in 0..2000 {
        css_probe.push_str("fill:#AA0000;&{fill:#00AA00}");
    }
    css_probe.push('}');
    let mut budget = 4 * 1024 * 1024usize;
    let bounded_sheet = ferrum_css::parser::parse_stylesheet_with_limits(&css_probe, 16_384, &mut budget);
    assert!(
        bounded_sheet.rules.len() < 100,
        "expected selector-cloning bomb to hit materialized budget early, got {} rules",
        bounded_sheet.rules.len()
    );
    clone_bomb_nested.push_str(&css_probe);
    clone_bomb_nested.push_str(r##"</style><rect class="a" width="4" height="4"/></svg>"##);
    let _ = decode_svg(clone_bomb_nested.as_bytes()).expect("nested rule clone bomb must stay bounded");

    // 2. Invalid CSS declarations must NOT erase valid XML presentation attrs or earlier declarations.
    let fallback_img = icon(
        r##"<svg viewBox="0 0 30 10" width="30" height="10">
            <style>
                .bad-imp { stroke-width: bogus !important; fill: not-a-color !important; opacity: 10px !important; }
            </style>
            <!-- 0..10: invalid inline stroke-width must keep XML stroke-width="6" -->
            <rect x="0" y="0" width="10" height="10" fill="none" stroke="#FF0000" stroke-width="6" style="stroke-width:bogus"/>
            <!-- 10..20: invalid later inline declaration must keep earlier valid stroke-width:6 -->
            <rect x="10" y="0" width="10" height="10" fill="none" stroke="#00FF00" style="stroke-width:6;stroke-width:bogus"/>
            <!-- 20..30: invalid !important rule must keep valid XML fill, stroke-width, and opacity -->
            <rect class="bad-imp" x="20" y="0" width="10" height="10" fill="#0000FF" stroke="#FFFF00" stroke-width="6" opacity="0.5"/>
        </svg>"##,
    );
    // With stroke-width=6 centered on rect border (half-width=3), pixel (2, 5) is inside the stroke!
    // If stroke-width fell back to default 1px, pixel (2, 5) would be transparent.
    assert_eq!(fallback_img.get_pixel(2, 5), [0xFF, 0x00, 0x00, 255]);
    assert_eq!(fallback_img.get_pixel(12, 5), [0x00, 0xFF, 0x00, 255]);
    assert_eq!(fallback_img.get_pixel(25, 5), [0x00, 0x00, 0xFF, 128]);
    assert_eq!(fallback_img.get_pixel(28, 5), [0xFF, 0xFF, 0x00, 128]);
}

#[test]
fn standalone_svg_style_media_viewport_and_empty_char_data() {
    // 1. Both `@media` rules and `<style media="...">` use the requested decode viewport.
    let responsive = br##"<svg viewBox="0 0 10 10" width="10" height="10">
        <style>
            rect { fill: #FF0000; }
            @media (min-width: 50px) { rect.m { fill: #0000FF; } }
        </style>
        <style media="(min-width: 50px)">
            rect.tag { fill: #00CC00; }
        </style>
        <rect class="m" x="0" y="0" width="5" height="10"/>
        <rect class="tag" x="5" y="0" width="5" height="10"/>
    </svg>"##;
    let small = decode_svg(responsive).unwrap();
    assert_eq!(small.get_pixel(2, 5), [0xFF, 0x00, 0x00, 255]);
    assert_eq!(small.get_pixel(7, 5), [0xFF, 0x00, 0x00, 255]);

    let large = decode_svg_sized(responsive, Some(100), Some(100), [0, 0, 0, 255]).unwrap();
    assert_eq!(large.get_pixel(25, 50), [0x00, 0x00, 0xFF, 255]);
    assert_eq!(large.get_pixel(75, 50), [0x00, 0xCC, 0x00, 255]);

    // 2. Non-empty character data in <desc>/<title> prevents `:empty` matching, while XML comments do not.
    let empty_check = icon(
        r##"<svg viewBox="0 0 30 10" width="30" height="10">
            <style>
                rect { fill: #0000FF; }
                desc:empty + rect { fill: #FF0000; }
                title:empty + rect { fill: #00FF00; }
            </style>
            <desc>Not empty</desc>
            <rect x="0" y="0" width="10" height="10"/>
            <desc><!-- comment only --></desc>
            <rect x="10" y="0" width="10" height="10"/>
            <title><![CDATA[Also not empty]]></title>
            <rect x="20" y="0" width="10" height="10"/>
        </svg>"##,
    );
    assert_eq!(empty_check.get_pixel(5, 5), [0x00, 0x00, 0xFF, 255]);
    assert_eq!(empty_check.get_pixel(15, 5), [0xFF, 0x00, 0x00, 255]);
    assert_eq!(empty_check.get_pixel(25, 5), [0x00, 0x00, 0xFF, 255]);
}
