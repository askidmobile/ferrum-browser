use ferrum_render::{Canvas2dContext, FontSystem, PaintStyle};
use std::f32::consts::{FRAC_PI_2, TAU};

fn alpha(c: &Canvas2dContext, x: u32, y: u32) -> u8 {
    c.surface.get_pixel(x, y)[3]
}

#[test]
fn chart_axis_labels_rotate_the_glyphs_and_the_alignment_anchor_together() {
    let mut fonts = FontSystem::new();
    for stroke in [false, true] {
        let mut horizontal = Canvas2dContext::new(180, 52);
        let mut vertical = Canvas2dContext::new(52, 180);
        vertical.set_transform(0., -1., 1., 0., 0., 180.);
        for context in [&mut horizontal, &mut vertical] {
            context.set_font("18px Arial");
            context.state.text_align = "end".into();
            if stroke {
                context.stroke_text(&mut fonts, "Ferrum axes", 165., 28., None);
            } else {
                context.fill_text(&mut fonts, "Ferrum axes", 165., 28.);
            }
        }
        let mut painted = 0;
        let mut mismatched = 0;
        for y in 0..52 {
            for x in 0..180 {
                let expected = alpha(&horizontal, x, y);
                painted += usize::from(expected != 0);
                mismatched += usize::from(expected != alpha(&vertical, y, 179 - x));
            }
        }
        assert!(painted > 50);
        assert_eq!(mismatched, 0, "stroke={stroke}");
    }
}

fn dashed_row(dash: &[f64], offset: f64) -> Vec<u8> {
    let mut c = Canvas2dContext::new(12, 3);
    c.set_line_dash(dash);
    c.set_line_dash_offset(offset);
    c.move_to(0., 1.5);
    c.line_to(12., 1.5);
    c.stroke();
    (0..12).map(|x| alpha(&c, x, 1)).collect()
}

#[test]
fn dash_phase_wraps_with_fractional_positive_and_negative_offsets() {
    assert_eq!(
        dashed_row(&[3., 2.], 0.),
        [255, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255, 255]
    );
    assert_eq!(
        dashed_row(&[3., 2.], 1.),
        [255, 255, 0, 0, 255, 255, 255, 0, 0, 255, 255, 255]
    );
    assert_eq!(
        dashed_row(&[3., 2.], -1.),
        [0, 255, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255]
    );
    assert_eq!(dashed_row(&[2.], 0.), dashed_row(&[2., 2.], 400.));
    assert!(
        dashed_row(&[0.5, 0.5], 0.25)
            .iter()
            .all(|&a| a.abs_diff(128) <= 1)
    );
    assert!(
        dashed_row(&[1e-100, 1e-100], -10.)
            .iter()
            .all(|&a| a.abs_diff(128) <= 1)
    );
    assert_eq!(dashed_row(&[], 0.), [255; 12]);
    assert_eq!(dashed_row(&[0., 0.], 1.), [255; 12]);
    assert_eq!(dashed_row(&[3., 0.], 1.), [255; 12]);
    assert_eq!(dashed_row(&[0., 3.], 1.), [0; 12]);
    assert_eq!(dashed_row(&[1e100, 1e100], 1e60), [255; 12]);
}

#[test]
fn rotated_clear_respects_the_visible_quadrilateral_and_saved_clip() {
    let mut c = Canvas2dContext::new(10, 9);
    c.fill_rect(0., 0., 10., 9.);
    c.rect(0., 0., 6., 9.);
    c.clip(false);
    c.set_transform(1., 1., -1., 1., 5., 0.);
    c.clear_rect(0., 0., 4., 4.);
    assert_eq!(alpha(&c, 5, 4), 0);
    assert_eq!(alpha(&c, 2, 4), 0);
    assert_eq!(alpha(&c, 2, 1), 255);
    assert_eq!(alpha(&c, 6, 4), 255);
}

#[test]
fn line_dash_is_normalized_validated_saved_restored_and_reset_on_resize() {
    let mut c = Canvas2dContext::new(10, 10);
    c.set_line_dash(&[3., 1., 2.]);
    c.set_line_dash_offset(-1.25);
    c.save();
    c.set_line_dash(&[]);
    c.set_line_dash_offset(3.);
    c.restore();
    for bad in [f64::INFINITY, -1., f64::NAN] {
        c.set_line_dash(&[1., bad]);
    }
    c.set_line_dash_offset(f64::NAN);
    c.set_line_dash_offset(f64::INFINITY);
    assert_eq!(c.get_line_dash(), [3., 1., 2., 3., 1., 2.]);
    assert_eq!(c.state.line_dash_offset, -1.25);
    c.resize(10, 10);
    assert!(c.get_line_dash().is_empty());
    assert_eq!(c.state.line_dash_offset, 0.);
}

#[test]
fn dash_distance_crosses_corners_and_zero_length_edges_but_restarts_on_move_to() {
    let mut c = Canvas2dContext::new(16, 16);
    c.set_line_dash(&[3., 3.]);
    c.move_to(1.5, 1.5);
    c.line_to(5.5, 1.5);
    c.line_to(5.5, 1.5);
    c.line_to(5.5, 13.5);
    c.move_to(12.5, 1.5);
    c.line_to(12.5, 13.5);
    c.stroke();
    assert_eq!(alpha(&c, 5, 2), 0);
    assert_eq!(alpha(&c, 5, 4), 255);
    assert_eq!(alpha(&c, 5, 7), 0);
    assert_eq!(alpha(&c, 12, 2), 255);
    c.clear_rect(0., 0., 16., 16.);
    c.set_line_dash(&[2., 6.]);
    c.stroke_rect(1.5, 1.5, 4., 4.);
    assert_eq!(alpha(&c, 2, 1), 255);
    assert_eq!(alpha(&c, 1, 4), 0);
}

#[test]
fn dash_lengths_follow_the_affine_transform_and_include_offscreen_distance() {
    let mut c = Canvas2dContext::new(16, 16);
    c.scale(2., 3.);
    c.set_line_dash(&[1., 1.]);
    c.move_to(-1., 0.5);
    c.line_to(5., 0.5);
    c.move_to(6.25, 0.);
    c.line_to(6.25, 5.);
    c.stroke();
    let horizontal: Vec<_> = (0..8).map(|x| alpha(&c, x, 1)).collect();
    let vertical: Vec<_> = (0..12).map(|y| alpha(&c, 12, y)).collect();
    assert_eq!(horizontal, [0, 0, 255, 255, 0, 0, 255, 255]);
    assert_eq!(vertical, [255, 255, 255, 0, 0, 0, 255, 255, 255, 0, 0, 0]);
}

#[test]
fn clip_intersects_in_device_coordinates_and_restore_recovers_prior_region() {
    let mut c = Canvas2dContext::new(10, 8);
    c.save();
    c.scale(2., 1.);
    c.rect(1., 1., 3., 5.);
    c.clip(false);
    c.reset_transform();
    c.fill_rect(0., 0., 10., 8.);
    c.save();
    c.begin_path();
    c.rect(4., 2., 5., 2.);
    c.clip(false);
    c.clear_rect(0., 0., 10., 8.);
    assert_eq!(alpha(&c, 1, 1), 0);
    assert_eq!(alpha(&c, 3, 2), 255);
    assert_eq!(alpha(&c, 5, 2), 0);
    assert_eq!(alpha(&c, 5, 4), 255);
    assert_eq!(alpha(&c, 8, 2), 0);
    c.restore();
    c.draw_image(&[255, 0, 0, 255], 1, 1, [0., 0., 1., 1.], [0., 0., 10., 8.]);
    assert_eq!(c.surface.get_pixel(5, 2), [255, 0, 0, 255]);
    assert_eq!(alpha(&c, 9, 1), 0);
    c.restore();
    c.fill_rect(0., 0., 10., 8.);
    assert_eq!(alpha(&c, 9, 1), 255);
}

#[test]
fn clip_and_fill_share_the_even_odd_rule_and_clipping_does_not_consume_the_path() {
    for even_odd in [false, true] {
        let mut c = Canvas2dContext::new(12, 12);
        c.rect(1., 1., 10., 10.);
        c.rect(3., 3., 6., 6.);
        c.fill_with_rule(even_odd);
        let painted = c.surface.data.clone();
        c.clear_rect(0., 0., 12., 12.);
        c.clip(even_odd);
        c.fill();
        assert_eq!(c.surface.data, painted);
        assert_eq!(alpha(&c, 1, 1), 255);
        assert_eq!(alpha(&c, 5, 5), if even_odd { 0 } else { 255 });
        c.begin_path();
        c.move_to(0., 5.5);
        c.line_to(12., 5.5);
        c.state.stroke_style = PaintStyle::Solid([255, 0, 0, 255]);
        c.stroke();
        assert_eq!(alpha(&c, 0, 5), 0);
        assert_eq!(c.surface.get_pixel(5, 5)[0], if even_odd { 0 } else { 255 });
    }
}

#[test]
fn rotated_ellipse_clips_opaque_images_and_clear_rect_without_clipping_put_image_data() {
    let mut c = Canvas2dContext::new(20, 20);
    c.ellipse((10., 10.), (7., 3.), FRAC_PI_2, 0., TAU, false);
    c.clip(false);
    c.draw_image(
        &[10, 20, 30, 255],
        1,
        1,
        [0., 0., 1., 1.],
        [0., 0., 20., 20.],
    );
    assert_eq!(alpha(&c, 10, 4), 255);
    assert_eq!(alpha(&c, 10, 10), 255);
    assert_eq!(alpha(&c, 15, 10), 0);
    assert_eq!(alpha(&c, 10, 2), 0);
    c.save();
    c.begin_path();
    c.rect(8., 8., 4., 4.);
    c.clip(false);
    c.clear_rect(0., 0., 20., 20.);
    assert_eq!(alpha(&c, 10, 10), 0);
    assert_eq!(alpha(&c, 10, 4), 255);
    c.restore();
    c.begin_path();
    c.clip(false);
    c.fill_rect(0., 0., 20., 20.);
    assert_eq!(alpha(&c, 0, 0), 0);
    c.put_image_data(&[0, 255, 0, 255], 1, 1, 0, 0);
    assert_eq!(c.surface.get_pixel(0, 0), [0, 255, 0, 255]);
    c.resize(20, 20);
    c.fill_rect(0., 0., 20., 20.);
    assert_eq!(alpha(&c, 0, 0), 255);
}
