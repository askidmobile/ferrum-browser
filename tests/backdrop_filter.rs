//! Pixel tests for CSS `backdrop-filter` (CSS-24): sampling the painted
//! backdrop, filter chains, border-radius/ancestor clipping, paint order and
//! recording/replay parity.

use ferrum_css::{compute_styles, parse_stylesheet, ComputedStyle, InteractionState, MediaViewport};
use ferrum_html::{parse_html, Document, NodeId};
use ferrum_layout::{
    build_layout_tree, paint_webpage, LayoutContext, PaintWebpageParams, Rect,
};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;

struct Rendered {
    doc: Document,
    styles: HashMap<NodeId, ComputedStyle>,
    painter: Painter,
}

fn render_at(html: &str, width: f32, height: f32) -> Rendered {
    let doc = parse_html(html);
    let mut sheets = Vec::new();
    for nid in doc.descendants(doc.root()) {
        if let Some(el) = doc.as_element(nid)
            && el.tag_name == "style"
        {
            sheets.push(parse_stylesheet(&doc.text_content(nid)));
        }
    }
    let styles = compute_styles(
        &doc,
        &sheets,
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
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: width,
        viewport_h: height,
    });
    let mut painter = Painter::new(width as u32, height as u32);
    let mut svg_cache = HashMap::new();
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            svg_cache: &mut svg_cache,
            frame_surfaces: None,
            viewport_rect: Rect {
                x: 0.,
                y: 0.,
                width,
                height,
            },
            scroll_x: 0.,
            scroll_y: 0.,
            zoom: 1.,
            animation_time_ms: 0.0,
            focused_node: None,
            caret_visible: false,
            caret_rect: None,
            search_matches: &[],
            active_match_idx: None,
            selection_rects: &[],
            inspected_node: None,
            elem_scroll_y: None,
        },
    );
    Rendered {
        doc,
        styles,
        painter,
    }
}

fn render(html: &str) -> Rendered {
    render_at(html, 120., 80.)
}

fn rgb(p: &Painter, x: i32, y: i32) -> [u8; 3] {
    let [_, r, g, b] = p.pixels[y as usize * p.width as usize + x as usize].to_be_bytes();
    [r, g, b]
}

/// Two solid blocks (red left, blue right) meeting at x = 50.
const SPLIT_BACKDROP: &str = r#"<!doctype html><html><body style="margin:0">
  <div style="position:absolute;left:0;top:0;width:50px;height:80px;background:rgb(255,0,0)"></div>
  <div style="position:absolute;left:50px;top:0;width:50px;height:80px;background:rgb(0,0,255)"></div>"#;

#[test]
fn backdrop_blur_mixes_painted_backdrop_and_leaves_outside_sharp() {
    let page = render(&format!(
        "{}
<div id=\"glass\" style=\"position:absolute;left:30px;top:10px;width:40px;height:40px;backdrop-filter:blur(4px)\"></div>
</body></html>",
        SPLIT_BACKDROP
    ));
    let glass = page.doc.get_element_by_id("glass").unwrap();
    assert!(page.styles[&glass].backdrop_filters.is_some());
    assert!(page.styles[&glass].has_backdrop_filter);
    let outside_left = rgb(&page.painter, 10, 30);
    let outside_right = rgb(&page.painter, 90, 30);
    assert_eq!(outside_left, [255, 0, 0]);
    assert_eq!(outside_right, [0, 0, 255]);
    let boundary = rgb(&page.painter, 50, 30);
    assert!(
        boundary[0] > 60 && boundary[2] > 60,
        "blurred boundary must mix red and blue, got {boundary:?}"
    );
    assert!(
        (boundary[0] as i32 - boundary[2] as i32).abs() < 60,
        "blur should average both sides symmetrically, got {boundary:?}"
    );
}

#[test]
fn backdrop_brightness_and_filter_chain_apply_in_order() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div style="position:absolute;left:0;top:0;width:120px;height:80px;background:rgb(100,50,25)"></div>
        <div id="bright" style="position:absolute;left:10px;top:10px;width:30px;height:30px;backdrop-filter:brightness(2)"></div>
        <div id="chain" style="position:absolute;left:60px;top:10px;width:30px;height:30px;-webkit-backdrop-filter:brightness(2) grayscale(1)"></div>
        </body></html>"#,
    );
    assert_eq!(rgb(&page.painter, 20, 20), [200, 100, 50]);
    assert_eq!(rgb(&page.painter, 110, 70), [100, 50, 25]);
    let chain = rgb(&page.painter, 70, 20);
    assert_eq!(chain[0], chain[1]);
    assert_eq!(chain[1], chain[2]);
    assert!(
        (chain[0] as i32 - 118).abs() <= 2,
        "brightness(2) then grayscale(1) expected ~118, got {chain:?}"
    );
}

#[test]
fn backdrop_is_clipped_to_border_radius_and_ancestor_overflow() {
    let page = render(&format!(
        "{}
<div id=\"round\" style=\"position:absolute;left:30px;top:10px;width:40px;height:40px;border-radius:20px;backdrop-filter:invert(100%)\"></div>         <div id=\"clip\" style=\"position:relative;left:10px;top:52px;width:30px;height:24px;overflow:hidden\">         <div style=\"position:absolute;left:-10px;top:0;width:60px;height:24px;backdrop-filter:invert(100%)\"></div></div>         </body></html>",
        SPLIT_BACKDROP
    ));
    // Rounded corner stays unfiltered; centre is inverted.
    assert_eq!(rgb(&page.painter, 31, 11), [255, 0, 0]);
    let centre = rgb(&page.painter, 45, 30);
    assert_eq!(centre, [0, 255, 255]);
    // Ancestor overflow clip limits the filtered area.
    let inside_clip = rgb(&page.painter, 20, 64);
    assert_eq!(inside_clip[0], 0);
    assert!(inside_clip[1] > 200);
    // Outside the clip (left of x=10) the red backdrop is untouched.
    assert_eq!(rgb(&page.painter, 4, 64), [255, 0, 0]);
}

#[test]
fn backdrop_filter_paints_before_element_background_and_content() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div style="position:absolute;left:0;top:0;width:120px;height:80px;background:rgb(100,50,25)"></div>
        <div id="card" style="position:absolute;left:10px;top:10px;width:40px;height:40px;
             background:rgba(255,255,255,0.5);backdrop-filter:brightness(2)"></div>
        </body></html>"#,
    );
    let p = rgb(&page.painter, 20, 20);
    let expect = [228u8, 178, 153];
    for (i, (&got, &want)) in p.iter().zip(expect.iter()).enumerate() {
        assert!(
            (got as i32 - want as i32).abs() <= 2,
            "channel {i}: expected ~{want}, got {got} ({p:?})"
        );
    }
}

#[test]
fn transparent_or_none_backdrop_does_not_filter_the_page() {
    let page = render(&format!(
        "{}
<div style=\"position:absolute;left:30px;top:10px;width:40px;height:40px;background:rgba(255,255,255,0.5);backdrop-filter:blur(8px);backdrop-filter:none\"></div>         <div style=\"position:absolute;left:30px;top:10px;width:40px;height:40px;background:transparent\"></div>         </body></html>",
        SPLIT_BACKDROP
    ));
    let left = rgb(&page.painter, 49, 30);
    let right = rgb(&page.painter, 50, 30);
    assert!(left[0] > 200 && left[2] < 180, "left should stay red-tinted: {left:?}");
    assert!(right[2] > 200 && right[0] < 180, "right should stay blue-tinted: {right:?}");
}

#[test]
fn backdrop_filter_replays_identically_through_a_recorded_display_list() {
    let html = format!(
        "{}
<div style=\"position:absolute;left:30px;top:10px;width:40px;height:40px;border-radius:12px;backdrop-filter:blur(3px) brightness(0.8)\"></div>
</body></html>",
        SPLIT_BACKDROP
    );
    let direct = render(&html).painter;
    let doc = parse_html(&html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 120.,
            height: 80.,
            dark_mode: false,
            reduced_motion: false,
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let images = HashMap::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: 120.,
        viewport_h: 80.,
    });
    let mut svg_cache = HashMap::new();
    let list = Painter::record_display_list(120, 80, |painter| {
        paint_webpage(
            painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                layout: &layout,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                frame_surfaces: None,
                viewport_rect: Rect {
                    x: 0.,
                    y: 0.,
                    width: 120.,
                    height: 80.,
                },
                scroll_x: 0.,
                scroll_y: 0.,
                zoom: 1.,
                animation_time_ms: 0.0,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );
    })
    .expect("display list");
    let mut replayed = vec![0u32; 120 * 80];
    list.replay_band(0, &mut replayed, 120, false);
    for (x, y) in [(35, 15), (50, 30), (65, 45)] {
        let idx = y * 120 + x;
        assert_eq!(
            replayed[idx], direct.pixels[idx],
            "display-list replay must match direct paint at ({x},{y})"
        );
    }
}

#[test]
fn backdrop_filter_banded_replay_has_no_horizontal_seam() {
    let html = r#"<!doctype html><html><body style="margin:0">
        <div style="position:absolute;left:0;top:0;width:120px;height:30px;background:rgb(255,0,0)"></div>
        <div style="position:absolute;left:0;top:30px;width:120px;height:50px;background:rgb(0,0,255)"></div>
        <div style="position:absolute;left:20px;top:10px;width:80px;height:50px;backdrop-filter:blur(4px)"></div>
    </body></html>"#;
    let direct = render(html).painter;
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 120.,
            height: 80.,
            dark_mode: false,
            reduced_motion: false,
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let images = HashMap::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: 120.,
        viewport_h: 80.,
    });
    let mut svg_cache = HashMap::new();
    let list = Painter::record_display_list(120, 80, |painter| {
        paint_webpage(
            painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                layout: &layout,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                frame_surfaces: None,
                viewport_rect: Rect {
                    x: 0.,
                    y: 0.,
                    width: 120.,
                    height: 80.,
                },
                scroll_x: 0.,
                scroll_y: 0.,
                zoom: 1.,
                animation_time_ms: 0.0,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );
    })
    .expect("display list");
    assert!(list.has_custom_halo());
    let mut replayed = vec![0u32; 120 * 80];
    let split = 30 * 120;
    list.replay_band(0, &mut replayed[..split], 120, false);
    list.replay_band(30, &mut replayed[split..], 120, false);
    for y in [26usize, 29, 30, 33] {
        let idx = y * 120 + 60;
        assert_eq!(
            replayed[idx], direct.pixels[idx],
            "banded replay must match direct backdrop blur at row {y}"
        );
    }
}

#[test]
fn backdrop_filter_respects_group_opacity() {
    let html = r#"<!doctype html><html><body style="margin:0;background:rgb(255,255,255)">
        <div style="position:absolute;left:20px;top:10px;width:60px;height:40px;opacity:0.5;backdrop-filter:brightness(0)"></div>
    </body></html>"#;
    let direct = render(html).painter;
    let inside = rgb(&direct, 50, 30);
    for (ch, v) in inside.iter().enumerate() {
        assert!(
            (*v as i32 - 127).abs() <= 4,
            "channel {ch}: brightness(0) + opacity:0.5 over white must be gray (~127), got {inside:?}"
        );
    }
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[],
        MediaViewport {
            width: 120.,
            height: 80.,
            dark_mode: false,
            reduced_motion: false,
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let images = HashMap::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: 120.,
        viewport_h: 80.,
    });
    let mut svg_cache = HashMap::new();
    let list = Painter::record_display_list(120, 80, |painter| {
        paint_webpage(
            painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                layout: &layout,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                frame_surfaces: None,
                viewport_rect: Rect {
                    x: 0.,
                    y: 0.,
                    width: 120.,
                    height: 80.,
                },
                scroll_x: 0.,
                scroll_y: 0.,
                zoom: 1.,
                animation_time_ms: 0.0,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );
    })
    .expect("display list");
    let mut replayed = vec![0u32; 120 * 80];
    let split = 30 * 120;
    list.replay_band(0, &mut replayed[..split], 120, false);
    list.replay_band(30, &mut replayed[split..], 120, false);
    let idx = 30 * 120 + 50;
    assert_eq!(replayed[idx], direct.pixels[idx], "banded replay must match opacity+backdrop");
}

#[test]
fn transformed_backdrop_filter_clips_to_rotated_box() {
    for extra in ["", ";filter:brightness(1)"] {
        let html = format!(
            r#"<!doctype html><html><body style="margin:0">
            <div style="position:absolute;left:0;top:0;width:120px;height:80px;background:rgb(255,0,0)"></div>
            <div style="position:absolute;left:40px;top:20px;width:40px;height:40px;transform:rotate(45deg);backdrop-filter:invert(1){extra}"></div>
            </body></html>"#
        );
        let direct = render(&html).painter;
        assert_eq!(
            rgb(&direct, 60, 40),
            [0, 255, 255],
            "center of rotated box must be inverted (extra='{extra}')"
        );
        for (x, y) in [(35, 15), (85, 15), (35, 65), (85, 65)] {
            assert_eq!(
                rgb(&direct, x, y),
                [255, 0, 0],
                "AABB corner ({x},{y}) outside rotated box must stay uninverted (extra='{extra}')"
            );
        }
        let doc = parse_html(&html);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 120.,
                height: 80.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let layout = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 120.,
            viewport_h: 80.,
        });
        let mut svg_cache = HashMap::new();
        let list = Painter::record_display_list(120, 80, |painter| {
            paint_webpage(
                painter,
                &mut fonts,
                PaintWebpageParams {
                    doc: &doc,
                    layout: &layout,
                    styles: &styles,
                    images: &images,
                    svg_cache: &mut svg_cache,
                    frame_surfaces: None,
                    viewport_rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 120.,
                        height: 80.,
                    },
                    scroll_x: 0.,
                    scroll_y: 0.,
                    zoom: 1.,
                    animation_time_ms: 0.0,
                    focused_node: None,
                    caret_visible: false,
                    caret_rect: None,
                    search_matches: &[],
                    active_match_idx: None,
                    selection_rects: &[],
                    inspected_node: None,
                    elem_scroll_y: None,
                },
            );
        })
        .expect("display list");
        let mut replayed = vec![0u32; 120 * 80];
        let split = 40 * 120;
        list.replay_band(0, &mut replayed[..split], 120, false);
        list.replay_band(40, &mut replayed[split..], 120, false);
        for (x, y) in [(60, 40), (35, 15), (85, 15), (35, 65), (85, 65)] {
            let idx = y * 120 + x;
            assert_eq!(
                replayed[idx], direct.pixels[idx],
                "banded replay mismatch at ({x},{y}) (extra='{extra}')"
            );
        }
    }
}

#[test]
fn backdrop_filter_participates_in_element_filter_and_opacity_layer() {
    let cases = [
        (
            "backdrop-filter:brightness(0);filter:brightness(1);opacity:0.5",
            [128u8, 128, 128],
        ),
        (
            "backdrop-filter:brightness(0);filter:invert(1)",
            [255u8, 255, 255],
        ),
        (
            "transform:rotate(45deg);backdrop-filter:brightness(0);filter:invert(1)",
            [255u8, 255, 255],
        ),
    ];
    for (style, want) in cases {
        let html = format!(
            r#"<!doctype html><html><body style="margin:0;background:rgb(255,255,255)">
            <div style="position:absolute;left:40px;top:20px;width:40px;height:40px;{style}"></div>
            </body></html>"#
        );
        let direct = render(&html).painter;
        let got = rgb(&direct, 60, 40);
        for i in 0..3 {
            assert!(
                (got[i] as i32 - want[i] as i32).abs() <= 2,
                "style='{style}': expected ~{want:?}, got {got:?}"
            );
        }
        let doc = parse_html(&html);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 120.,
                height: 80.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let layout = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 120.,
            viewport_h: 80.,
        });
        let mut svg_cache = HashMap::new();
        let list = Painter::record_display_list(120, 80, |painter| {
            paint_webpage(
                painter,
                &mut fonts,
                PaintWebpageParams {
                    doc: &doc,
                    layout: &layout,
                    styles: &styles,
                    images: &images,
                    svg_cache: &mut svg_cache,
                    frame_surfaces: None,
                    viewport_rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 120.,
                        height: 80.,
                    },
                    scroll_x: 0.,
                    scroll_y: 0.,
                    zoom: 1.,
                    animation_time_ms: 0.0,
                    focused_node: None,
                    caret_visible: false,
                    caret_rect: None,
                    search_matches: &[],
                    active_match_idx: None,
                    selection_rects: &[],
                    inspected_node: None,
                    elem_scroll_y: None,
                },
            );
        })
        .expect("display list");
        let mut replayed = vec![0u32; 120 * 80];
        let split = 40 * 120;
        list.replay_band(0, &mut replayed[..split], 120, false);
        list.replay_band(40, &mut replayed[split..], 120, false);
        let idx = 40 * 120 + 60;
        assert_eq!(replayed[idx], direct.pixels[idx], "banded replay mismatch for '{style}'");
    }
}
