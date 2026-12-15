//! Audio and video are replaced elements. The native control bar uses
//! one geometry calculation for paint and pointer input.
use crate::{PaintWebpageParams, Rect};
use ferrum_css::ComputedStyle;
use ferrum_html::NodeId;
use ferrum_render::{FontSystem, Painter};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaAction {
    PlayPause,
    Mute,
    Seek(f64),
}

struct Bar {
    top: f32,
    cy: f32,
    play: f32,
    left: f32,
    right: f32,
    speaker: f32,
    times: bool,
}
impl Bar {
    fn new(w: f32, h: f32) -> Self {
        let top = (h - 46.).max(0.);
        let times = w >= 294.;
        Self {
            top,
            cy: (h + top) * 0.5,
            play: 24f32.min(w / 2.),
            left: if times { 143. } else { 48. },
            right: w - 51.,
            speaker: w - 25.,
            times,
        }
    }
}
pub fn hit(w: f32, h: f32, x: f32, y: f32) -> MediaAction {
    let b = Bar::new(w, h);
    if y >= b.top {
        if w > 85. && x >= w - 45. {
            return MediaAction::Mute;
        }
        if b.right > b.left + 18. && x >= b.left - 4. && x <= b.right + 4. {
            return MediaAction::Seek(((x - b.left) / (b.right - b.left)).clamp(0., 1.) as f64);
        }
    }
    MediaAction::PlayPause
}
fn timestamp(time: f64) -> String {
    let n = time as u64;
    if n >= 3600 {
        format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
    } else {
        format!("{}:{:02}", n / 60, n % 60)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(
    p: &mut Painter,
    fonts: &mut FontSystem,
    params: &PaintWebpageParams<'_>,
    id: NodeId,
    style: &ComputedStyle,
    rect: Rect,
    radii: [f32; 4],
    opacity: f32,
) {
    let Some(el) = params.doc.as_element(id) else {
        return;
    };
    let controls = el.get_attr("controls").is_some();
    let audio = el.tag_name == "audio";
    let Rect {
        x,
        y,
        width: w,
        height: h,
    } = rect;
    let z = params.zoom.max(0.1);
    if w < 1. || h < 1. || opacity <= 0. || audio && !controls {
        return;
    }
    let empty = Default::default();
    let s = params.doc.media_surfaces.get(&id).unwrap_or(&empty);
    let tint = |r, g, b, a: u8| [r, g, b, (opacity * a as f32).round() as u8];
    let clip = if audio { [27. * z; 4] } else { radii };
    p.push_rounded_clip(x, y, w, h, clip);
    if audio {
        p.fill_rect(x, y, w, h, tint(30, 35, 46, 250));
    } else {
        let poster = el.get_attr("poster").and_then(|key| params.images.get(key));
        let has_video_frame = s.rgba.is_some() || s.gpu_overlay;
        let use_poster = poster.is_some() && (!has_video_frame || (!s.playing && s.time == 0.));
        let punch_gpu_hole = s.gpu_overlay && !use_poster && !controls && s.width > 0 && s.height > 0;
        let (iw, ih) = if let Some(img) = poster.filter(|_| use_poster) {
            (img.width, img.height)
        } else {
            (s.width, s.height)
        };
        if punch_gpu_hole {
            let dst = crate::replaced::fit(style, rect, (iw, ih), z, 1.);
            let dark = tint(8, 10, 14, 255);
            // Paint letterbox/pillarbox bars strictly outside `dst` so corner pixels
            // inside `dst` only apply the rounded-clip coverage mask once (fringe-free AA).
            let top_h = (dst.y - y).max(0.);
            if top_h > 0. {
                p.fill_rect(x, y, w, top_h, dark);
            }
            let bot_y = dst.bottom().max(y);
            let bot_h = (y + h - bot_y).max(0.);
            if bot_h > 0. {
                p.fill_rect(x, bot_y, w, bot_h, dark);
            }
            let mid_y0 = dst.y.max(y);
            let mid_y1 = dst.bottom().min(y + h);
            let mid_h = (mid_y1 - mid_y0).max(0.);
            if mid_h > 0. {
                let left_w = (dst.x - x).max(0.);
                if left_w > 0. {
                    p.fill_rect(x, mid_y0, left_w, mid_h, dark);
                }
                let right_x = dst.right().max(x);
                let right_w = (x + w - right_x).max(0.);
                if right_w > 0. {
                    p.fill_rect(right_x, mid_y0, right_w, mid_h, dark);
                }
            }
            p.punch_transparent_rect(dst.x, dst.y, dst.width, dst.height);
        } else {
            if has_video_frame || use_poster || controls {
                p.fill_rect(x, y, w, h, tint(8, 10, 14, 255));
            }
            if iw > 0 && ih > 0 {
                let Rect {
                    x: dx,
                    y: dy,
                    width: dw,
                    height: dh,
                } = crate::replaced::fit(style, rect, (iw, ih), z, 1.);
                if let Some(img) = poster.filter(|_| use_poster) {
                    p.draw_image(dx, dy, dw, dh, [0.; 4], img.for_display(dw, dh), opacity);
                } else if let Some(pixels) = &s.rgba {
                    p.draw_rgba_buffer(dx, dy, dw, dh, [0.; 4], pixels, s.width, s.height, opacity);
                }
            }
        }
    }
    if controls {
        let bar = Bar::new(w / z, h / z);
        let top = y + bar.top * z;
        let cy = y + bar.cy * z;
        let white = tint(247, 250, 255, 255);
        let accent = tint(114, 184, 255, 255);
        let quiet = tint(211, 219, 232, 240);
        if !audio {
            p.fill_rect(x, top, w, h - bar.top * z, tint(11, 14, 20, 214));
            if s.failed && w > 190. * z && h > 88. * z {
                let msg = "Видео недоступно";
                p.draw_text(
                    fonts,
                    x + w / 2. - 67. * z,
                    y + (h - 46. * z) / 2. + 5. * z,
                    msg,
                    "Segoe UI",
                    15. * z,
                    500,
                    false,
                    0.,
                    quiet,
                );
            }
        }
        let px = x + bar.play * z;
        if s.playing {
            for dx in [-5., 2.] {
                p.fill_rounded_rect(px + dx * z, cy - 7. * z, 3.5 * z, 14. * z, [z; 4], white);
            }
        } else {
            for i in 0..12 {
                let dy = (7. - 0.55 * i as f32) * z;
                p.fill_rect(px + (i as f32 - 4.) * z, cy - dy, z.max(1.), 2. * dy, white);
            }
        }
        if bar.times {
            let label = if s.failed {
                "Ошибка".to_owned()
            } else if s.duration >= 3600. {
                timestamp(s.time)
            } else {
                format!("{} / {}", timestamp(s.time), timestamp(s.duration))
            };
            p.draw_text(
                fonts,
                x + 44. * z,
                cy + 4.5 * z,
                &label,
                "Segoe UI",
                12.5 * z,
                500,
                false,
                0.,
                quiet,
            );
        }
        if bar.right > bar.left + 18. {
            let left = x + bar.left * z;
            let len = (bar.right - bar.left) * z;
            let frac = |n: f64| {
                if s.duration > 0. {
                    (n / s.duration).clamp(0., 1.) as f32
                } else {
                    0.
                }
            };
            for (fraction, color) in [
                (1., tint(98, 108, 122, 230)),
                (frac(s.buffered), tint(175, 183, 196, 215)),
                (frac(s.time), accent),
            ] {
                if fraction > 0. {
                    p.fill_rounded_rect(
                        left,
                        cy - 2. * z,
                        len * fraction,
                        4. * z,
                        [2. * z; 4],
                        color,
                    );
                }
            }
            if s.duration > 0. {
                p.fill_rounded_rect(
                    left + len * frac(s.time) - 5. * z,
                    cy - 5. * z,
                    10. * z,
                    10. * z,
                    [5. * z; 4],
                    white,
                );
            }
        }
        if w > 85. * z {
            let px = x + bar.speaker * z;
            p.fill_rect(px - 8. * z, cy - 3. * z, 4. * z, 6. * z, white);
            for i in 0..5 {
                let dy = (3. + i as f32) * z;
                p.fill_rect(px + (i as f32 - 4.) * z, cy - dy, z.max(1.), 2. * dy, white);
            }
            let mut line = |a: f32, b: f32, c: f32, d: f32| {
                p.draw_line(
                    px + a * z,
                    cy + b * z,
                    px + c * z,
                    cy + d * z,
                    1.6 * z,
                    white,
                )
            };
            if s.muted {
                line(4., -3., 10., 3.);
                line(4., 3., 10., -3.);
            } else {
                line(4., -3., 5., 0.);
                line(5., 0., 4., 3.);
                line(7., -6., 9., -3.);
                line(9., -3., 9., 3.);
                line(9., 3., 7., 6.);
            }
        }
    }
    p.pop_clip();
}
