use ferrum_css::{CssColor, InteractionState, MediaViewport, compute_styles, parse_stylesheet};
use ferrum_html::parse_html;
use ferrum_image::{ImageResource, RgbaImage};
use ferrum_layout::{LayoutContext, PaintWebpageParams, Rect, build_layout_tree, paint_webpage};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;

const RED: u32 = 0xffff0000;
const WHITE: u32 = 0xffffffff;

fn paint(declarations: &str) -> impl Fn(usize, usize) -> u32 + use<> {
    let doc = parse_html("<!doctype html><body><div></div>");
    let css = format!("body{{margin:0}} div{{{declarations}}}");
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(&css)],
        MediaViewport {
            width: 128.,
            height: 96.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut bitmap = RgbaImage::new(4, 2);
    for p in bitmap.data.chunks_exact_mut(4) {
        p.copy_from_slice(&[255, 0, 0, 255]);
    }
    let images = HashMap::from([("tile.png".into(), ImageResource::from(bitmap))]);
    let mut fonts = FontSystem::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        images: &images,
        fonts: &mut fonts,
        viewport_w: 128.,
        viewport_h: 96.,
    });
    let mut painter = Painter::new(128, 96);
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut HashMap::new(),
            viewport_rect: Rect {
                x: 0.,
                y: 0.,
                width: 128.,
                height: 96.,
            },
            scroll_x: 0.,
            scroll_y: 0.,
            zoom: 1.,
            focused_node: None,
            caret_visible: false,
            search_matches: &[],
            active_match_idx: None,
            selection_rects: &[],
            inspected_node: None,
            elem_scroll_y: None,
        },
    );
    move |x, y| painter.pixels[y * 128 + x]
}

#[test]
fn cover_can_extend_from_zero_height_content_into_padding() {
    let at = paint(
        "width:40px;height:0;padding:5px 10px 35px;
        background:url(tile.png) left top / cover no-repeat;
        background-origin:content-box",
    );
    assert_eq!(at(9, 5), WHITE);
    assert_eq!(at(10, 5), RED);
    assert_eq!(at(49, 24), RED);
    assert_eq!(at(50, 24), WHITE);
    assert_eq!(at(10, 25), WHITE);
    let empty = paint(
        "width:0;height:0;padding:12px;background:url(tile.png) no-repeat;
        background-origin:content-box;background-size:cover",
    );
    assert_eq!(empty(12, 12), WHITE);
}

#[test]
fn space_distributes_bitmap_and_gradient_or_keeps_one_positioned_copy() {
    for image in ["url(tile.png)", "linear-gradient(red, red)"] {
        for width in [42, 18] {
            let at = paint(&format!(
                "width:{width}px;height:20px;background-image:{image};
                background-size:12px 8px;background-position:right bottom;
                background-repeat:space no-repeat"
            ));
            for y in 0..20 {
                for x in 0..width {
                    let covered = y >= 12 && if width == 42 { x % 15 < 12 } else { x >= 6 };
                    assert_eq!(
                        at(x, y),
                        if covered { RED } else { WHITE },
                        "{image}, {width}, {x},{y}"
                    );
                }
            }
        }
    }
}

#[test]
fn shorthand_respects_each_layer_clip_and_round_preserves_auto_ratio() {
    let at = paint(
        "width:20px;height:10px;padding:4px;border:2px solid transparent;
      background:linear-gradient(red, red) left top / 3px 5px repeat-y content-box,
                 linear-gradient(blue, blue) left top / 7px 2px repeat-x padding-box border-box;
      background-color:lime",
    );
    assert_eq!(at(0, 0), 0xff00ff00);
    assert_eq!(at(0, 2), 0xff0000ff);
    assert_eq!(at(31, 3), 0xff0000ff);
    assert_eq!(at(6, 5), 0xff00ff00);
    assert_eq!(at(6, 15), RED);
    assert_eq!(at(9, 15), 0xff00ff00);
    assert_eq!(at(6, 16), 0xff00ff00);
    let rounded = paint(
        "width:26px;height:20px;background:url(tile.png) left bottom / 10px auto round no-repeat",
    );
    for x in 0..26 {
        assert_eq!(rounded(x, 15), WHITE);
        assert_eq!(rounded(x, 16), RED);
        assert_eq!(rounded(x, 19), RED);
    }
}

#[test]
fn inherited_shadows_keep_current_color_distinct_from_an_equal_literal() {
    let doc = parse_html("<div><p id='child' style='color:limegreen'>child</p></div>");
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(
            "
        div { color:red; box-shadow:2px 3px currentColor, 4px 5px, 6px 7px red }
        p { box-shadow:inherit; border:1px solid currentColor; border-left-color:red }",
        )],
        MediaViewport::default(),
        &InteractionState::default(),
    );
    let child = &styles[&doc.get_element_by_id("child").unwrap()];
    let green = CssColor::rgb(50, 205, 50);
    let red = CssColor::rgb(255, 0, 0);
    let colors: Vec<_> = child.box_shadows.iter().map(|s| s.color).collect();
    assert_eq!(colors, [green, green, red]);
    assert_eq!(child.border_top_color, green);
    assert_eq!(child.border_left_color, red);
}
