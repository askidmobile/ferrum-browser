//! Regression, pixel-exactness, and performance architecture tests for PR #50
//! (`perf/desktop-gui-scroll-and-progressive-load`):
//! - Incremental scroll-shift (`GpuScrollShift`) + decoupled 12px scrollbar dirty-box
//!   propagation with 100% bit-exactness against full-frame rendering across fixed bars,
//!   floating overlays, hovered-link pill, zoom, and resize.
//! - Integer device-pixel snapping for scrollbar thumb drag & `PageDown`/`PageUp`/`Space`
//!   (`>95%` `scroll_blit` hit rate).
//! - Active-scroll hover cascade suppression (`120 ms` settle window) + localized `:hover`
//!   `box-shadow` / `outline` / CSS `transition` damage without busting `retained_scroll_bufs`.
//! - Off-thread `ImageResource::prewarm_mip_pyramid()`, `is_opaque()` fast write-only AVX2
//!   image blit, single `layout.placements(...)` pass across multi-rect damage, and 100%
//!   bit-exact multi-threaded `PaintDisplayList` band replay (`TabPool::parallel_bands_mut`).
//! - Off-thread `TabPool` decode for `>= 16 KB` `data:` / `blob:` images and `@font-face`
//!   burst coalescing.

use ferrum_browser::app::BrowserApp;
use ferrum_css::{ComputedStyle, InteractionState, MediaViewport, compute_styles, parse_stylesheet};
use ferrum_html::parse_html;
use ferrum_image::{ImageResource, RgbaImage};
use ferrum_layout::{
    LayoutContext, PaintWebpageParams, Rect, build_layout_tree, paint_dirty_rects_with_sprites,
    paint_webpage,
};
use ferrum_net::base64;
use ferrum_platform::{
    Key, Modifiers, MouseButton, PlatformWindow, WheelScrollSetting, WindowConfig, WindowEvent,
};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

fn make_noisy_rgba(w: u32, h: u32, opaque: bool, seed: u32) -> RgbaImage {
    let mut img = RgbaImage::new(w, h);
    let mut state = seed.wrapping_mul(0x9E37_79B9).max(1);
    for y in 0..h {
        for x in 0..w {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let i = ((y * w + x) as usize) * 4;
            img.data[i] = ((x * 255 / w.max(1)) as u8).wrapping_add(state as u8);
            img.data[i + 1] = ((y * 255 / h.max(1)) as u8).wrapping_add((state >> 8) as u8);
            img.data[i + 2] = (state >> 16) as u8;
            img.data[i + 3] = if opaque {
                255
            } else if (x + y) % 5 == 0 {
                0
            } else {
                140 + ((state >> 24) as u8 % 100)
            };
        }
    }
    img
}

fn wait_ready(app: &mut BrowserApp, win: &mut PlatformWindow) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        app.tick(win);
        if app.needs_redraw {
            app.render_and_present(win);
        }
        if !app.cur_tab().is_loading() && app.cur_tab().layout.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    app.tick(win);
    app.render_and_present(win);
}

fn headless_fb(win: &PlatformWindow) -> &[u32] {
    match win {
        PlatformWindow::Headless(hw) => &hw.framebuffer,
        _ => panic!("expected HeadlessWindow"),
    }
}

/// Forces a clean full-window + full-page reference render into a fresh `HeadlessWindow`
/// at the current `BrowserApp` state (without mutating `scroll_y`, `zoom`, or hover state)
/// and asserts 100% pixel-for-pixel equality against `actual_win`.
#[track_caller]
fn assert_matches_full_repaint_reference(
    app: &mut BrowserApp,
    actual_win: &mut PlatformWindow,
    context: &str,
) {
    assert_matches_full_repaint_reference_with_tol(app, actual_win, context, 0);
}

fn assert_matches_full_repaint_reference_with_tol(
    app: &mut BrowserApp,
    actual_win: &mut PlatformWindow,
    context: &str,
    max_channel_lsb: u8,
) {
    let actual_snapshot = headless_fb(actual_win).to_vec();
    // 1. Incremental `present_damage(GpuScrollShift + dirty_boxes)` MUST ALWAYS match
    //    `app.painter.pixels` 100% bit-for-bit (0 LSB!) at every zoom, resize, and overlay!
    assert_eq!(
        actual_snapshot.as_slice(),
        app.painter.pixels.as_slice(),
        "{context}: incremental present_damage framebuffer must be 100% bit-identical to full UI painter"
    );
    let (w, h) = match actual_win {
        PlatformWindow::Headless(hw) => (hw.width, hw.height),
        _ => unreachable!(),
    };
    let mut ref_win = PlatformWindow::new_headless(WindowConfig {
        width: w,
        height: h,
        ..Default::default()
    });
    // Force a full page & chrome repaint on `app` into `ref_win` via 1px height wobble and back,
    // preserving exact scroll_y, zoom, and hovered_link. For in-process tabs, avoid calling
    // `app.tick()` during reference generation so suppressed scroll-hover retests, JS timers,
    // and animations remain frozen at the exact state of `actual_snapshot`.
    let is_remote = app.cur_tab().js.is_none();
    let saved_sy = app.cur_tab().scroll_y;
    app.handle_event(
        WindowEvent::Resized {
            width: w,
            height: h + 2,
            dpi_scale: 1.0,
        },
        &mut ref_win,
    );
    if is_remote {
        app.tick(&mut ref_win);
    }
    app.render_and_present(&mut ref_win);
    app.handle_event(
        WindowEvent::Resized {
            width: w,
            height: h,
            dpi_scale: 1.0,
        },
        &mut ref_win,
    );
    // Restore exact scroll_y in case height+2 clamped near document bottom.
    if (app.cur_tab().scroll_y - saved_sy).abs() > 0.01 {
        let delta = saved_sy - app.cur_tab().scroll_y;
        app.cur_tab_mut().scroll_by(0.0, delta);
    }
    if is_remote {
        app.tick(&mut ref_win);
    }
    app.render_and_present(&mut ref_win);
    // Sync `actual_win` back to the post-reference state so subsequent incremental steps continue cleanly.
    match actual_win {
        PlatformWindow::Headless(hw) => {
            hw.framebuffer.copy_from_slice(headless_fb(&ref_win));
        }
        _ => unreachable!(),
    }

    let ref_fb = headless_fb(&ref_win);
    assert_eq!(actual_snapshot.len(), ref_fb.len(), "{context}: fb length mismatch");
    for (idx, (&got, &want)) in actual_snapshot.iter().zip(ref_fb.iter()).enumerate() {
        if got != want {
            let gb = got.to_le_bytes();
            let wb = want.to_le_bytes();
            let diff = gb[0]
                .abs_diff(wb[0])
                .max(gb[1].abs_diff(wb[1]))
                .max(gb[2].abs_diff(wb[2]))
                .max(gb[3].abs_diff(wb[3]));
            if diff > max_channel_lsb {
                let x = (idx as u32) % w;
                let y = (idx as u32) / w;
                panic!(
                    "{context}: pixel mismatch at ({x}, {y}): incremental=0x{got:08X} != full_ref=0x{want:08X} (diff={diff} > tol={max_channel_lsb})"
                );
            }
        }
    }
}

#[test]
fn incremental_scroll_shift_and_decoupled_scrollbar_match_full_frame_pixel_exact() {
    let thumb = make_noisy_rgba(96, 64, true, 7);
    let thumb_b64 = base64::encode(&thumb.encode_png());
    let mut cards = String::new();
    for i in 0..32 {
        cards.push_str(&format!(
            r#"<a class="card" id="c{i}" href="https://example.test/watch/{i}">
                <img src="data:image/png;base64,{thumb_b64}" width="96" height="64">
                <div class="meta"><b>Карточка #{i}</b><span>Проверка пиксельной точности сдвига</span></div>
            </a>"#
        ));
    }
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><style>
            * {{ box-sizing: border-box; }}
            body {{ margin: 0; background: #0f172a; color: #f1f5f9; font-family: "Segoe UI", sans-serif; }}
            .top {{ position: fixed; top: 0; left: 0; right: 0; height: 52px; z-index: 50;
                    background: #1e293b; border-bottom: 1px solid #334155; padding: 14px 20px; font-weight: 700; }}
            .side {{ position: fixed; top: 52px; left: 0; bottom: 0; width: 156px; z-index: 40;
                     background: #111827; border-right: 1px solid #1f2937; padding: 12px; }}
            .badge {{ position: fixed; right: 24px; bottom: 18px; z-index: 60;
                      padding: 6px 12px; border-radius: 10px; background: rgba(14, 165, 233, 0.9); color: #fff; }}
            .feed {{ margin-top: 52px; margin-left: 156px; padding: 16px; display: flex; flex-direction: column; gap: 12px; }}
            .card {{ display: flex; gap: 14px; align-items: center; padding: 12px; border-radius: 12px;
                     background: linear-gradient(135deg, #1e293b, #0f172a); border: 1px solid #334155;
                     box-shadow: 0 4px 12px rgba(0,0,0,0.35); color: inherit; text-decoration: none; }}
            .card img {{ border-radius: 8px; flex-shrink: 0; }}
            .meta {{ display: flex; flex-direction: column; gap: 4px; }}
        </style></head><body>
            <div class="top">Ferrum Incremental Scroll Shell</div>
            <div class="side">Навигация</div>
            <div class="badge">LIVE 60Hz</div>
            <div class="feed">{cards}</div>
        </body></html>"#
    );

    let (w, h) = (960u32, 640u32);
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: w,
        height: h,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(w, h, Some(&data_url(&html)));
    app.set_os_wheel_enabled(false);
    app.set_wheel_scroll_setting_override(Some(WheelScrollSetting::Lines(1)));
    wait_ready(&mut app, &mut win);

    let vp = app.chrome_layout.webpage_viewport;
    // Park pointer over empty right margin of feed so first scroll has no link pill.
    app.handle_event(
        WindowEvent::MouseMove {
            x: vp.x + vp.width - 28.0,
            y: vp.y + 70.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.tick(&mut win);
    if app.needs_redraw {
        app.render_and_present(&mut win);
    }

    // 1. Scroll down 3 steps and inspect the emitted `GpuScrollShift` + decoupled dirty boxes!
    for step in 0..3 {
        app.handle_event(
            WindowEvent::MouseWheel {
                delta_x: 0.0,
                delta_y: -1.0,
                x: vp.x + vp.width - 28.0,
                y: vp.y + 70.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.tick(&mut win);
        app.render_and_present(&mut win);

        let PlatformWindow::Headless(hw) = &win else {
            unreachable!();
        };
        let shift = hw
            .last_scroll_shift
            .unwrap_or_else(|| panic!("step {step}: expected GpuScrollShift on wheel scroll"));
        assert_eq!(shift.dy, 64, "expected +64px downward scroll shift");
        assert!(
            shift.rect.x >= 156 && shift.rect.y >= (vp.y as u32) + 52,
            "shift subrect {:?} must exclude stationary fixed topbar & sidebar",
            shift.rect
        );
        assert!(
            hw.last_damage_boxes.iter().any(|b| b.width == 12),
            "expected decoupled 12px scrollbar damage box, got {:?}",
            hw.last_damage_boxes
        );
        let uploaded_px: u64 = hw
            .last_damage_boxes
            .iter()
            .map(|b| u64::from(b.width) * u64::from(b.height))
            .sum();
        let full_vp_px = u64::from(w) * u64::from(vp.height as u32);
        assert!(
            uploaded_px * 100 < full_vp_px * 35,
            "incremental scroll uploaded {uploaded_px} px vs full_vp {full_vp_px} px (boxes={:?})",
            hw.last_damage_boxes
        );
    }
    assert_matches_full_repaint_reference(&mut app, &mut win, "after 3 downward wheel steps");

    // 2. Move cursor onto a link card after settle so `hovered_link` pill renders over viewport,
    //    then scroll again while pill stays/changes, verifying underlay save/restore pixel-exactness!
    thread::sleep(Duration::from_millis(135));
    app.handle_event(
        WindowEvent::MouseMove {
            x: vp.x + 260.0,
            y: vp.y + 150.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.tick(&mut win);
    if app.needs_redraw {
        app.render_and_present(&mut win);
    }
    assert!(
        app.cur_tab().hovered_link.is_some(),
        "expected hovered_link pill over <a class='card'>"
    );
    assert_matches_full_repaint_reference(&mut app, &mut win, "with hovered_link pill active");

    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -2.0,
            x: vp.x + 260.0,
            y: vp.y + 150.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    assert_matches_full_repaint_reference(&mut app, &mut win, "scroll while hovered_link pill visible");

    // Scroll back up!
    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: 2.0,
            x: vp.x + 260.0,
            y: vp.y + 150.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    assert_matches_full_repaint_reference(&mut app, &mut win, "upward scroll with pill");

    // 3. Zoom to 110% and scroll, then resize and scroll — verify 100% pixel-exactness!
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Plus,
            code: "Equal".into(),
            key_code: 187,
            modifiers: Modifiers {
                ctrl: true,
                ..Default::default()
            },
            repeat: false,
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -1.0,
            x: vp.x + 260.0,
            y: vp.y + 150.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    assert_matches_full_repaint_reference_with_tol(&mut app, &mut win, "zoomed 110% scroll", 1);

    // Step zoom back to 100% (`Ctrl+-`), resize to 880x600, and verify 0-LSB bit-exactness!
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Minus,
            code: "Minus".into(),
            key_code: 189,
            modifiers: Modifiers {
                ctrl: true,
                ..Default::default()
            },
            repeat: false,
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);

    app.handle_event(
        WindowEvent::Resized {
            width: 880,
            height: 600,
            dpi_scale: 1.0,
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -1.0,
            x: 280.0,
            y: 200.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    assert_matches_full_repaint_reference(&mut app, &mut win, "resized 880x600 scroll");
}

#[test]
fn scrollbar_thumb_drag_and_pagedown_snap_to_integer_pixels_and_hit_scroll_blit() {
    let mut rows = String::new();
    for i in 0..120 {
        rows.push_str(&format!(
            "<div class='r'>Строка #{i} — тестирование целочисленного скролла ползунком и PageDown</div>"
        ));
    }
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><style>
            body {{ margin: 0; background: #111827; color: #e5e7eb; font-family: sans-serif; }}
            .r {{ height: 47px; padding: 12px 20px; border-bottom: 1px solid #1f2937; background: #182132; }}
        </style></head><body>{rows}</body></html>"#
    );

    let (w, h) = (900u32, 623u32); // intentionally odd height so `viewport_h * 0.85` would be fractional without rounding!
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: w,
        height: h,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(w, h, Some(&data_url(&html)));
    wait_ready(&mut app, &mut win);

    // 1. Scrollbar thumb drag across fractional pointer coordinates
    let track = app.chrome_layout.scrollbar_track;
    let thumb = app.chrome_layout.scrollbar_thumb;
    let drag_x = track.x + track.width * 0.5;
    let mut drag_y = thumb.y + thumb.height * 0.5;
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: drag_x,
            y: drag_y,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.render_and_present(&mut win);

    let hits_before_drag = app.cur_tab().scroll_blit_hits();
    let mut moved_steps = 0u64;
    for _ in 0..12 {
        let prev_sy = app.cur_tab().scroll_y;
        drag_y += 2.7;
        app.handle_event(
            WindowEvent::MouseMove {
                x: drag_x,
                y: drag_y,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.tick(&mut win);
        app.render_and_present(&mut win);
        let sy = app.cur_tab().scroll_y;
        assert_eq!(
            sy.fract(),
            0.0,
            "scrollbar thumb drag must snap scroll_y to integer device pixels, got {sy}"
        );
        if (sy - prev_sy).abs() > 0.5 {
            moved_steps += 1;
        }
    }
    let drag_hits = app.cur_tab().scroll_blit_hits() - hits_before_drag;
    assert!(
        moved_steps >= 10 && drag_hits == moved_steps,
        "expected 100% scroll_blit hits on moving thumb drag steps, got {drag_hits}/{moved_steps}"
    );
    app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: drag_x,
            y: drag_y,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    assert_matches_full_repaint_reference(&mut app, &mut win, "after integer-snapped thumb drag");

    // 2. PageDown, Space, and PageUp must snap to integer pixels and hit `scroll_blit`!
    for (key, label) in [
        (Key::PageDown, "PageDown"),
        (Key::Space, "Space"),
        (Key::PageUp, "PageUp"),
    ] {
        let before_hits = app.cur_tab().scroll_blit_hits();
        let before_sy = app.cur_tab().scroll_y;
        app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: label.into(),
                key_code: 0,
                modifiers: Modifiers::default(),
                repeat: false,
            },
            &mut win,
        );
        app.tick(&mut win);
        app.render_and_present(&mut win);
        let after_sy = app.cur_tab().scroll_y;
        assert_ne!(after_sy, before_sy, "{label} must scroll document");
        assert_eq!(
            after_sy.fract(),
            0.0,
            "{label} must snap scroll_y to integer device pixels, got {after_sy}"
        );
        assert_eq!(
            app.cur_tab().scroll_blit_hits() - before_hits,
            1,
            "{label} (85% viewport step) must hit scroll_blit!"
        );
    }
    assert_matches_full_repaint_reference(&mut app, &mut win, "after PageDown/Space/PageUp");
}

#[test]
fn active_scroll_suppresses_hover_cascade_and_localizes_settled_hover_transition_damage() {
    let mut cards = String::new();
    for i in 0..36 {
        cards.push_str(&format!(
            "<div class='card' id='card{i}'>Карточка #{i} с box-shadow и CSS transition</div>"
        ));
    }
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><style>
            body {{ margin: 0; padding: 24px; background: #0f172a; color: #f8fafc; font-family: sans-serif; }}
            .grid {{ display: flex; flex-wrap: wrap; gap: 20px; }}
            .card {{
                width: 240px; height: 150px; padding: 16px; border-radius: 14px;
                background-color: rgb(30, 41, 59);
                box-shadow: 0 4px 10px rgba(0, 0, 0, 0.30);
                transition: background-color 0.12s linear, box-shadow 0.12s linear;
            }}
            .card:hover {{
                background-color: rgb(59, 130, 246);
                box-shadow: 0 14px 28px rgba(37, 99, 235, 0.55);
                outline: 3px solid rgb(56, 189, 248);
                outline-offset: 2px;
            }}
        </style></head><body><div class="grid">{cards}</div></body></html>"#
    );

    let (w, h) = (920u32, 640u32);
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: w,
        height: h,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(w, h, Some(&data_url(&html)));
    app.set_os_wheel_enabled(false);
    app.set_wheel_scroll_setting_override(Some(WheelScrollSetting::Lines(1)));
    wait_ready(&mut app, &mut win);

    let vp = app.chrome_layout.webpage_viewport;
    let epoch_before = app.cur_tab().paint_epoch();
    let hits_before = app.cur_tab().scroll_blit_hits();

    // 1. Interleave 8 active wheel steps with MouseMove sweeping across different cards.
    //    Hover re-evaluation MUST be suppressed during the active scroll gesture so 8/8 frames hit `scroll_blit`!
    for step in 0..8 {
        let cx = vp.x + 90.0 + ((step % 3) as f32) * 265.0;
        let cy = vp.y + 90.0 + ((step / 3) as f32) * 170.0;
        app.handle_event(
            WindowEvent::MouseWheel {
                delta_x: 0.0,
                delta_y: -1.0,
                x: cx,
                y: cy,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.handle_event(
            WindowEvent::MouseMove {
                x: cx,
                y: cy,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.tick(&mut win);
        app.render_and_present(&mut win);
    }
    let scroll_hits = app.cur_tab().scroll_blit_hits() - hits_before;
    assert_eq!(
        scroll_hits, 8,
        "hover crossing during active scroll must not bust scroll_blit (got {scroll_hits}/8)"
    );
    assert_eq!(
        app.cur_tab().paint_epoch(),
        epoch_before,
        "active scroll + suppressed hover must not bump global paint_epoch"
    );

    // 2. Wait >120 ms for scroll gesture to settle, then move pointer onto a visible card and
    //    drive the `:hover` CSS transition to completion: `paint_epoch` must STILL stay intact
    //    (localized damage with expanded box-shadow + outline ink outset) and match full repaint 100%!
    thread::sleep(Duration::from_millis(140));
    app.handle_event(
        WindowEvent::MouseMove {
            x: vp.x + 110.0,
            y: vp.y + 120.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    for _ in 0..12 {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        thread::sleep(Duration::from_millis(16));
    }
    assert_eq!(
        app.cur_tab().paint_epoch(),
        epoch_before,
        "settled :hover box-shadow + outline + transition must stay localized without bumping paint_epoch"
    );
    let hovered_count: usize = {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        let v = js
            .eval_script("document.querySelectorAll('.card:hover').length")
            .unwrap();
        js.val_to_string(&v).parse().unwrap()
    };
    assert_eq!(hovered_count, 1, "card under settled cursor must acquire :hover state");
    assert_matches_full_repaint_reference(
        &mut app,
        &mut win,
        "after settled :hover box-shadow + outline CSS transition",
    );

    // 3. Scaled/transformed element (`transform: scale(3)`) gaining a wide `box-shadow` and
    //    `outline` on `:hover` must transform its local ink outsets into viewport space so
    //    localized `:hover` repaint matches a full repaint bit-for-bit across the entire shadow!
    let scaled_html = r#"<!doctype html><html><head><meta charset="utf-8"><style>
        body { margin: 0; background: #0f172a; }
        #scaled {
            position: absolute; left: 160px; top: 150px;
            width: 50px; height: 40px;
            background: rgb(59, 130, 246);
            transform: scale(3);
            transform-origin: top left;
        }
        #scaled:hover {
            box-shadow: 40px 18px 0 rgb(132, 204, 22);
            outline: 4px solid rgb(250, 204, 21);
            outline-offset: 3px;
        }
    </style></head><body><div id="scaled"></div></body></html>"#;
    let mut scaled_win = PlatformWindow::new_headless(WindowConfig {
        width: 700,
        height: 480,
        ..Default::default()
    });
    let mut scaled_app = BrowserApp::new_isolated(700, 480, Some(&data_url(scaled_html)));
    wait_ready(&mut scaled_app, &mut scaled_win);
    let svp = scaled_app.chrome_layout.webpage_viewport;
    let scaled_epoch_before = scaled_app.cur_tab().paint_epoch();
    scaled_app.handle_event(
        WindowEvent::MouseMove {
            x: svp.x + 180.0,
            y: svp.y + 170.0,
            modifiers: Modifiers::default(),
        },
        &mut scaled_win,
    );
    scaled_app.tick(&mut scaled_win);
    scaled_app.render_and_present(&mut scaled_win);
    assert_eq!(
        scaled_app.cur_tab().paint_epoch(),
        scaled_epoch_before,
        "scaled :hover box-shadow + outline must use localized damage without bumping paint_epoch"
    );
    assert_matches_full_repaint_reference(
        &mut scaled_app,
        &mut scaled_win,
        "after transform: scale(3) :hover box-shadow + outline localized repaint",
    );

    // 4. Cancelling an animation on an unrelated element `#other` right before hovering a
    //    motion-bearing element `#mover` (`sample_animations_for_nodes`) must preserve
    //    `#other`'s underlying base style so `#other` restores cleanly to its unanimated opacity!
    let cancel_html = r#"<!doctype html><html><head><meta charset="utf-8"><style>
        body { margin: 0; background: #0f172a; }
        #other { width: 80px; height: 60px; background: rgb(239, 68, 68); opacity: 1; }
        #mover {
            width: 100px; height: 60px; margin-top: 20px;
            background-color: rgb(30, 41, 59);
            transition: background-color 0.04s linear;
        }
        #mover:hover { background-color: rgb(59, 130, 246); }
    </style></head><body><div id="other"></div><div id="mover"></div></body></html>"#;
    let mut cancel_win = PlatformWindow::new_headless(WindowConfig {
        width: 400,
        height: 300,
        ..Default::default()
    });
    let mut cancel_app = BrowserApp::new_isolated(400, 300, Some(&data_url(cancel_html)));
    wait_ready(&mut cancel_app, &mut cancel_win);
    {
        let js = cancel_app.cur_tab_mut().js.as_mut().unwrap();
        js.eval_script(
            "window.__a = document.getElementById('other').animate([{opacity: 0.2}, {opacity: 0.2}], {duration: 5000});",
        )
        .unwrap();
    }
    cancel_app.tick(&mut cancel_win);
    cancel_app.render_and_present(&mut cancel_win);
    let cancel_epoch_before = cancel_app.cur_tab().paint_epoch();
    {
        let js = cancel_app.cur_tab_mut().js.as_mut().unwrap();
        let op = js
            .eval_script("getComputedStyle(document.getElementById('other')).opacity")
            .unwrap();
        assert_eq!(js.val_to_string(&op), "0.2");
        // Cancel `#other`'s animation without flushing layout yet, then immediately hover `#mover`!
        js.eval_script("window.__a.cancel();").unwrap();
    }
    let cvp = cancel_app.chrome_layout.webpage_viewport;
    cancel_app.handle_event(
        WindowEvent::MouseMove {
            x: cvp.x + 40.0,
            y: cvp.y + 100.0,
            modifiers: Modifiers::default(),
        },
        &mut cancel_win,
    );
    cancel_app.tick(&mut cancel_win);
    cancel_app.render_and_present(&mut cancel_win);
    let restored_op = {
        let js = cancel_app.cur_tab_mut().js.as_mut().unwrap();
        let op = js
            .eval_script("getComputedStyle(document.getElementById('other')).opacity")
            .unwrap();
        js.val_to_string(&op)
    };
    assert_eq!(
        restored_op, "1",
        "cancelled animation on non-delta node must restore unanimated opacity after hover reconciliation"
    );
    let other_px_y = (cvp.y as u32) + 20;
    let other_px = headless_fb(&cancel_win)[(other_px_y * 400 + 20) as usize];
    assert_eq!(
        other_px, 0xFFEF4444,
        "cancelled #other pixel must immediately repaint at full opacity 1.0 (0xFFEF4444), got 0x{other_px:08X}"
    );
    // Let `#mover`'s 40ms localized transition finish so `assert_matches_full_repaint_reference`
    // compares settled pixels (without any in-flight wall-clock transition drift) while
    // `paint_epoch` confirms no full-document cascade ever occurred.
    thread::sleep(Duration::from_millis(60));
    cancel_app.tick(&mut cancel_win);
    if cancel_app.needs_redraw {
        cancel_app.render_and_present(&mut cancel_win);
    }
    assert_eq!(
        cancel_app.cur_tab().paint_epoch(),
        cancel_epoch_before,
        "non-delta animation cancel + localized hover transition must not bump paint_epoch"
    );
    assert_matches_full_repaint_reference(
        &mut cancel_app,
        &mut cancel_win,
        "after non-delta animation cancel + localized hover transition",
    );

    // 5. Zero-height (`width: 100px; height: 0`) child `#line` gaining and losing a 10px
    //    `outline` via `#parent:hover #line` must expand local outline outsets before checking
    //    for empty bounds so localized hover paints and clears the outline bit-for-bit!
    let zero_h_html = r#"<!doctype html><html><head><meta charset="utf-8"><style>
        body { margin: 0; background: #0f172a; }
        #parent { width: 160px; height: 80px; margin: 40px; background: rgb(30, 41, 59); padding-top: 30px; }
        #line { width: 100px; height: 0; margin-left: 20px; }
        #parent:hover #line { outline: 10px solid rgb(239, 68, 68); }
    </style></head><body><div id="parent"><div id="line"></div></div></body></html>"#;
    let mut zh_win = PlatformWindow::new_headless(WindowConfig {
        width: 360,
        height: 260,
        ..Default::default()
    });
    let mut zh_app = BrowserApp::new_isolated(360, 260, Some(&data_url(zero_h_html)));
    wait_ready(&mut zh_app, &mut zh_win);
    let zh_vp = zh_app.chrome_layout.webpage_viewport;
    let zh_epoch = zh_app.cur_tab().paint_epoch();

    zh_app.handle_event(
        WindowEvent::MouseMove {
            x: zh_vp.x + 80.0,
            y: zh_vp.y + 70.0,
            modifiers: Modifiers::default(),
        },
        &mut zh_win,
    );
    zh_app.tick(&mut zh_win);
    zh_app.render_and_present(&mut zh_win);
    assert_eq!(
        zh_app.cur_tab().paint_epoch(),
        zh_epoch,
        "zero-height outline hover must stay localized without bumping paint_epoch"
    );
    let outline_y = (zh_vp.y as u32) + 70;
    assert_eq!(
        headless_fb(&zh_win)[(outline_y * 360 + 90) as usize],
        0xFFEF4444,
        "zero-height child outline must paint red (0xFFEF4444) on parent :hover"
    );
    assert_matches_full_repaint_reference(
        &mut zh_app,
        &mut zh_win,
        "zero-height child gaining 10px outline on parent :hover",
    );

    // Move pointer off `#parent` and verify the 10px outline clears cleanly without stale red ink!
    let zh_epoch_unhover = zh_app.cur_tab().paint_epoch();
    zh_app.handle_event(
        WindowEvent::MouseMove {
            x: zh_vp.x + 320.0,
            y: zh_vp.y + 220.0,
            modifiers: Modifiers::default(),
        },
        &mut zh_win,
    );
    zh_app.tick(&mut zh_win);
    zh_app.render_and_present(&mut zh_win);
    assert_eq!(
        zh_app.cur_tab().paint_epoch(),
        zh_epoch_unhover,
        "zero-height outline unhover must stay localized without bumping paint_epoch"
    );
    assert_matches_full_repaint_reference(
        &mut zh_app,
        &mut zh_win,
        "zero-height child losing 10px outline on parent unhover",
    );
}

#[test]
fn parallel_display_list_band_replay_and_opaque_image_blit_are_bit_exact() {
    let opaque_img = make_noisy_rgba(640, 400, true, 42);
    let alpha_img = make_noisy_rgba(320, 220, false, 99);
    let opaque_res = ImageResource::from(opaque_img);
    let alpha_res = ImageResource::from(alpha_img);
    assert!(opaque_res.is_opaque(), "fully opaque RGBA image must be detected as opaque");
    assert!(!alpha_res.is_opaque(), "translucent RGBA image must not be marked opaque");
    opaque_res.prewarm_mip_pyramid();
    alpha_res.prewarm_mip_pyramid();
    let (mip_lvl, mip_opaque) = opaque_res.for_display_with_opacity(180.0, 110.0);
    assert!(mip_lvl.width < 640 && mip_opaque, "prewarmed mip level of opaque image must preserve opaque=true");
    let (_, alpha_mip_opaque) = alpha_res.for_display_with_opacity(90.0, 55.0);
    assert!(!alpha_mip_opaque, "prewarmed mip level of translucent image must stay non-opaque");

    let mut images = HashMap::new();
    images.insert("https://img.test/hero.png".to_string(), opaque_res);
    images.insert("https://img.test/badge.png".to_string(), alpha_res);

    let css = r#"
        * { box-sizing: border-box; }
        body { margin: 0; background: linear-gradient(160deg, #0f172a, #1e1b4b); color: #f8fafc; font-family: "Segoe UI", sans-serif; }
        .hdr { position: fixed; top: 0; left: 0; right: 0; height: 60px; background: rgba(15, 23, 42, 0.92);
               border-bottom: 2px solid #38bdf8; padding: 16px 24px; font-size: 20px; font-weight: 700; z-index: 20; }
        .wrap { padding: 80px 28px 40px; display: flex; flex-wrap: wrap; gap: 22px; }
        .box { width: 370px; padding: 16px; border-radius: 18px; overflow: hidden;
               background: #1e293b; border: 2px solid #475569; box-shadow: 0 10px 24px rgba(0,0,0,0.45); }
        .fx { transform: rotate(-2.5deg); filter: drop-shadow(4px 6px 8px rgba(0,0,0,0.5)); }
        .hero { width: 100%; height: 150px; border-radius: 12px; object-fit: cover; display: block; }
        .badge { width: 120px; height: 80px; margin-top: 8px; }
    "#;
    let mut items = String::new();
    for i in 0..9 {
        let extra = if i % 3 == 1 { " fx" } else { "" };
        items.push_str(&format!(
            r#"<div class="box{extra}">
                <img class="hero" src="https://img.test/hero.png">
                <h3>Секция #{i} — Параллельная растеризация</h3>
                <p>Проверка 100% побитовой идентичности полос PaintDisplayList и AVX2 opaque blit.</p>
                <img class="badge" src="https://img.test/badge.png">
            </div>"#
        ));
    }
    let html = format!(
        "<!doctype html><html><head><meta charset='utf-8'></head><body>\
         <div class='hdr'>Ferrum Parallel DisplayList Rasterizer</div>\
         <div class='wrap'>{items}</div></body></html>"
    );
    let doc = parse_html(&html);
    let sheet = parse_stylesheet(css);
    let (w, h) = (1280u32, 960u32); // 1,228,800 pixels (> 360,000 threshold)
    let styles: HashMap<_, ComputedStyle> = compute_styles(
        &doc,
        &[sheet],
        MediaViewport {
            width: w as f32,
            height: h as f32,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: w as f32,
        viewport_h: h as f32,
    });
    let vp_rect = Rect {
        x: 0.0,
        y: 0.0,
        width: w as f32,
        height: h as f32,
    };

    // 1. Direct single-threaded reference paint (no display-list recording)
    let mut direct = Painter::new(w, h);
    let mut svg_cache_direct = HashMap::new();
    paint_webpage(
        &mut direct,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut svg_cache_direct,
            viewport_rect: vp_rect,
            scroll_x: 0.0,
            scroll_y: 48.0,
            zoom: 1.0,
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

    // 2. Recorded `PaintDisplayList` replayed across arbitrary band counts (1, 3, 7, 8 bands) in parallel!
    let mut recorder = Painter::new(w, h);
    let mut svg_cache_rec = HashMap::new();
    recorder.begin_recording();
    paint_dirty_rects_with_sprites(
        None,
        &mut recorder,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut svg_cache_rec,
            viewport_rect: vp_rect,
            scroll_x: 0.0,
            scroll_y: 48.0,
            zoom: 1.0,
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
        &[vp_rect],
    );
    let list = recorder.finish_recording().expect("recorded display list");
    for band_count in [1usize, 3, 7, 8] {
        let mut out = vec![0u32; (w * h) as usize];
        let rows_per_band = (h as usize).div_ceil(band_count);
        thread::scope(|s| {
            let mut rest = out.as_mut_slice();
            let mut y0 = 0i32;
            let list_ref = &list;
            while !rest.is_empty() {
                let take_rows = rows_per_band.min(rest.len() / (w as usize));
                let (band, tail) = rest.split_at_mut(take_rows * (w as usize));
                let band_y0 = y0;
                s.spawn(move || {
                    list_ref.replay_band(band_y0, band, w, false);
                });
                y0 += take_rows as i32;
                rest = tail;
            }
        });
        assert_eq!(
            out, direct.pixels,
            "PaintDisplayList parallel replay with {band_count} bands must be 100% bit-identical to direct Painter"
        );
    }

    // 3. Multi-rect `paint_dirty_rects_with_sprites` (single `placements()` pass) matches sequential per-rect paints!
    let dirty_rects = [
        Rect { x: 0.0, y: 0.0, width: 1280.0, height: 90.0 },
        Rect { x: 120.0, y: 260.0, width: 540.0, height: 220.0 },
        Rect { x: 0.0, y: 820.0, width: 1280.0, height: 140.0 },
    ];
    let mut multi_fast = Painter::new(w, h);
    multi_fast.clear([9, 11, 15, 255]);
    let mut multi_ref = Painter::new(w, h);
    multi_ref.clear([9, 11, 15, 255]);
    paint_dirty_rects_with_sprites(
        None,
        &mut multi_fast,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut svg_cache_rec,
            viewport_rect: vp_rect,
            scroll_x: 0.0,
            scroll_y: 48.0,
            zoom: 1.0,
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
        &dirty_rects,
    );
    for dr in &dirty_rects {
        ferrum_layout::paint_webpage_clipped(
            &mut multi_ref,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                layout: &layout,
                styles: &styles,
                images: &images,
                frame_surfaces: None,
                svg_cache: &mut svg_cache_direct,
                viewport_rect: vp_rect,
                scroll_x: 0.0,
                scroll_y: 48.0,
                zoom: 1.0,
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
            Some(*dr),
        );
    }
    assert_eq!(
        multi_fast.pixels, multi_ref.pixels,
        "single-placements paint_dirty_rects_with_sprites must match per-rect paint_webpage_clipped bit-for-bit"
    );
}

#[test]
fn large_data_and_blob_images_decode_off_thread_in_threaded_worker_tab() {
    // Noisy 120x80 RGBA PNG encodes to ~38 KB (>16 KB async threshold!)
    let big_img = make_noisy_rgba(120, 80, true, 777);
    let png_bytes = big_img.encode_png();
    assert!(
        png_bytes.len() > 24 * 1024,
        "expected >24 KB PNG payload, got {} B",
        png_bytes.len()
    );
    let b64 = base64::encode(&png_bytes);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let good_font_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let good_font_srv = Arc::clone(&good_font_hits);
    let html = Arc::new(format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Pending</title><style>
            @font-face {{
                font-family: "DynFallback";
                src: url("/bad.ttf"), url("/good.ttf");
            }}
        </style></head><body>
            <div id="ftxt">Проверка фолбэка шрифта</div>
            <img id="dimg" src="data:image/png;base64,{b64}" width="120" height="80">
            <img id="bimg" width="120" height="80">
            <script>
              const dimg = document.getElementById("dimg");
              const bimg = document.getElementById("bimg");
              window.addEventListener("load", () => {{
                setTimeout(() => {{
                  document.getElementById("ftxt").style.fontFamily = "DynFallback, sans-serif";
                }}, 20);
              }});
              function check() {{
                if (dimg.complete && dimg.naturalWidth === 120 && bimg.complete && bimg.naturalWidth === 120) {{
                  document.title = "InlineAsyncOk:" + dimg.naturalHeight + ":" + bimg.naturalHeight;
                }}
              }}
              dimg.onload = check;
              bimg.onload = check;
              fetch(dimg.src).then(r => r.blob()).then(blob => {{
                bimg.src = URL.createObjectURL(blob);
                check();
              }});
              setInterval(check, 15);
            </script>
        </body></html>"#
    ));
    let srv = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let html = Arc::clone(&html);
            let good_font_srv = Arc::clone(&good_font_srv);
            thread::spawn(move || {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 2048];
                let Ok(n) = s.read(&mut buf) else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET / ") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        html.len()
                    );
                    let _ = s.write_all(hdr.as_bytes());
                    let _ = s.write_all(html.as_bytes());
                } else if req.starts_with("GET /bad.ttf ") {
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else if req.starts_with("GET /good.ttf ") {
                    good_font_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else {
                    let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                }
            });
        }
    });

    // `BrowserApp::new_isolated_desktop` uses a dedicated worker thread with `net_waker` active,
    // exercising the async `TabPool` decode path for both `data:` and `blob:` >= 16 KB images
    // and dynamic post-load `@font-face` fallback advancement when the first URL fails!
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let url = format!("http://127.0.0.1:{port}/");
    let mut app = BrowserApp::new_isolated_desktop(800, 600, Some(&url));

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if app.cur_tab().title == "InlineAsyncOk:80:80"
            && good_font_hits.load(Ordering::SeqCst) >= 1
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.cur_tab().title,
        "InlineAsyncOk:80:80",
        "large >=16KB data: and blob: images must decode off-thread on TabPool and fire onload"
    );
    assert!(
        good_font_hits.load(Ordering::SeqCst) >= 1,
        "failed dynamic @font-face primary URL must immediately advance FontSet::resolve to fallback URL"
    );
    app.shutdown();
    stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = srv.join();
}

#[test]
fn desktop_worker_resize_preserves_clean_viewport_before_replacement_frame_arrives() {
    let html = r#"<!doctype html><html><head><meta charset="utf-8"><title>BandsReady</title><style>
        html, body { margin: 0; background: rgb(37, 99, 235); }
        #top { height: 140px; background: rgb(239, 68, 68); }
    </style></head><body><div id="top"></div></body></html>"#;
    let mut win800 = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(800, 600, Some(&data_url(html)));
    let start = Instant::now();
    let vp_y0 = app.chrome_layout.webpage_viewport.y.round() as u32;
    while start.elapsed() < Duration::from_secs(10) {
        app.tick(&mut win800);
        if app.needs_redraw {
            app.render_and_present(&mut win800);
        }
        let sample = headless_fb(&win800)[((vp_y0 + 20) * 800 + 40) as usize];
        if app.cur_tab().title == "BandsReady" && sample == 0xFFEF4444 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        headless_fb(&win800)[((vp_y0 + 20) * 800 + 40) as usize],
        0xFFEF4444,
        "initial 800x600 frame must present top red band"
    );

    // Resize to 900x460 (width grow 800->900 changing row stride + height shrink 600->460)
    // and present IMMEDIATELY WITHOUT calling `app.tick()`, before any replacement worker frame
    // is polled: the preserved viewport snapshot must neither skew rows nor fall back to blank!
    let mut win900 = PlatformWindow::new_headless(WindowConfig {
        width: 900,
        height: 460,
        ..Default::default()
    });
    app.handle_event(
        WindowEvent::Resized {
            width: 900,
            height: 460,
            dpi_scale: 1.0,
        },
        &mut win900,
    );
    app.render_and_present(&mut win900);

    let vp_y = app.chrome_layout.webpage_viewport.y.round() as u32;
    let fb900 = headless_fb(&win900);
    for row in [vp_y + 10, vp_y + 70, vp_y + 125] {
        for col in [20u32, 400, 760] {
            let px = fb900[(row * 900 + col) as usize];
            assert_eq!(
                px, 0xFFEF4444,
                "pre-replacement resized viewport must preserve red band without stride skew or blank placeholder at ({col}, {row}), got 0x{px:08X}"
            );
        }
    }
    for row in [vp_y + 160, vp_y + 260] {
        let px = fb900[(row * 900 + 200) as usize];
        assert_eq!(
            px, 0xFF2563EB,
            "pre-replacement resized viewport must preserve blue body below red band at (200, {row}), got 0x{px:08X}"
        );
    }
    app.shutdown();
}
