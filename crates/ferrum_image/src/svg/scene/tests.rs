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
