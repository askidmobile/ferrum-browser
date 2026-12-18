//! Integration tests for interactive controls, pointer capture, `:active` & click LCA,
//! SVG child hit-testing, and `<select>` dropdown popup menus.
mod common;
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn new(html: &str) -> Self {
        Self::new_sized(html, 1000, 760)
    }

    fn new_sized(html: &str, width: u32, height: u32) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        let window = PlatformWindow::new_headless(WindowConfig {
            width,
            height,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(width, height, Some(&url));
        let mut page = Self { app, window };
        page.load();
        page
    }

    fn load(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "navigation did not settle"
            );
            self.app.tick(&mut self.window);
            if self.app.needs_redraw {
                self.app.render_and_present(&mut self.window);
            }
            if !self.app.cur_tab().is_loading() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.app.render_and_present(&mut self.window);
    }

    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        let result = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        result
    }

    fn vp(&self) -> ferrum_layout::Rect {
        self.app.chrome_layout.webpage_viewport
    }

    fn elem_rect(&self, id: &str) -> ferrum_layout::Rect {
        let tab = self.app.cur_tab();
        let nid = tab.doc().unwrap().get_element_by_id(id).unwrap();
        tab.layout.as_ref().unwrap().node_bounds[&nid]
    }

    fn mouse_down(&mut self, x: f32, y: f32) {
        self.app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                modifiers: Modifiers::default(),
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        self.app.handle_event(
            WindowEvent::MouseMove {
                x,
                y,
                modifiers: Modifiers::default(),
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }

    fn mouse_up(&mut self, x: f32, y: f32) {
        self.app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                modifiers: Modifiers::default(),
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }

    fn key(&mut self, key: Key, key_code: u32) {
        let code = format!("{key:?}");
        let modifiers = Modifiers::default();
        self.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: code.clone(),
                key_code,
                modifiers,
                repeat: false,
            },
            &mut self.window,
        );
        self.app.handle_event(
            WindowEvent::KeyUp {
                key,
                code,
                key_code,
                modifiers,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
    }

    fn pixel_rgb(&self, screen_x: f32, screen_y: f32) -> (u8, u8, u8) {
        let pw = self.app.painter.width as usize;
        let px = screen_x.round() as usize;
        let py = screen_y.round() as usize;
        let v = self.app.painter.pixels[py * pw + px];
        (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
    }
}

#[test]
fn input_range_renders_drags_steps_and_fires_input_and_change() {
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0;background:#ffffff">
        <input id="def" type="range">
        <input id="sl" type="range" min="0" max="100" step="10" value="50"
               style="position:absolute;left:40px;top:40px;width:200px;height:24px;accent-color:#10b981">
        <input id="frac" type="range" min="0" max="1" step="0.25" value="0.5"
               style="position:absolute;left:40px;top:100px;width:200px;height:20px">
        <input id="dis" type="range" min="0" max="100" value="20" disabled
               style="position:absolute;left:40px;top:140px;width:200px;height:20px">
        <script>
            window.log = [];
            const sl = document.getElementById('sl');
            sl.addEventListener('input', () => log.push('input:' + sl.value));
            sl.addEventListener('change', () => log.push('change:' + sl.value));
            const frac = document.getElementById('frac');
            frac.addEventListener('input', () => log.push('finput:' + frac.value));
            frac.addEventListener('change', () => log.push('fchange:' + frac.value));
        </script></body>"##,
    );

    // Default range has midpoint value 50 and numeric valueAsNumber.
    assert_eq!(p.eval("document.getElementById('def').value"), "50");
    assert_eq!(p.eval("String(document.getElementById('def').valueAsNumber)"), "50");
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");

    // Verify rendered track + filled accent portion + thumb pixels at value=50.
    let vp = p.vp();
    let rect = p.elem_rect("sl");
    let mid_y = vp.y + rect.y + rect.height * 0.5;
    let filled_rgb = p.pixel_rgb(vp.x + rect.x + 30.0, mid_y);
    let empty_rgb = p.pixel_rgb(vp.x + rect.x + 170.0, mid_y);
    // Accent #10b981 has strong green channel; empty track is slate grey (#cbd5e1).
    assert!(
        filled_rgb.1 > filled_rgb.0 + 40,
        "expected green accent fill on left side of range track, got {filled_rgb:?}"
    );
    assert!(
        (empty_rgb.0 as i32 - empty_rgb.1 as i32).abs() < 30 && empty_rgb.0 > 150,
        "expected neutral grey unfilled track on right side, got {empty_rgb:?}"
    );

    // Mousedown at ~20%, drag to ~80%, drag past right edge (clamps to 100), then mouseup.
    let x_start = vp.x + rect.x + 44.0;
    let x_mid = vp.x + rect.x + 158.0;
    let x_beyond = vp.x + rect.x + 280.0;
    p.mouse_down(x_start, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "20");
    p.mouse_move(x_mid, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "80");
    p.mouse_move(x_beyond, mid_y - 40.0);
    assert_eq!(p.eval("document.getElementById('sl').value"), "100");
    // No change event yet while dragging.
    assert_eq!(p.eval("log.join(',')"), "input:20,input:80,input:100");
    p.mouse_up(x_beyond, mid_y - 40.0);
    assert_eq!(
        p.eval("log.join(',')"),
        "input:20,input:80,input:100,change:100"
    );

    // Repaint and confirm right side of track is now filled with accent color.
    p.app.render_and_present(&mut p.window);
    let filled_right = p.pixel_rgb(vp.x + rect.x + 165.0, mid_y);
    assert!(
        filled_right.1 > filled_right.0 + 40,
        "expected filled accent track at value=100, got {filled_right:?}"
    );

    // Keyboard stepping: ArrowLeft, ArrowDown, Home, PageUp, End, ArrowRight.
    p.eval("log.length = 0");
    p.key(Key::Left, 37);
    assert_eq!(p.eval("document.getElementById('sl').value"), "90");
    p.key(Key::Home, 36);
    assert_eq!(p.eval("document.getElementById('sl').value"), "0");
    p.key(Key::PageUp, 33);
    assert_eq!(p.eval("document.getElementById('sl').value"), "10");
    p.key(Key::End, 35);
    assert_eq!(p.eval("document.getElementById('sl').value"), "100");
    assert_eq!(
        p.eval("log.join(',')"),
        "input:90,change:90,input:0,change:0,input:10,change:10,input:100,change:100"
    );

    // Fractional step keyboard test & disabled slider ignoring clicks.
    p.eval("log.length = 0; document.getElementById('frac').focus()");
    p.key(Key::Right, 39);
    assert_eq!(p.eval("document.getElementById('frac').value"), "0.75");
    p.key(Key::Down, 40);
    assert_eq!(p.eval("document.getElementById('frac').value"), "0.5");

    let dis_rect = p.elem_rect("dis");
    let dis_y = vp.y + dis_rect.y + dis_rect.height * 0.5;
    p.mouse_down(vp.x + dis_rect.x + 180.0, dis_y);
    p.mouse_up(vp.x + dis_rect.x + 180.0, dis_y);
    assert_eq!(p.eval("document.getElementById('dis').value"), "20");
}

#[test]
fn pointer_capture_routes_events_outside_bounds_and_auto_releases() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="drag" style="position:absolute;left:20px;top:20px;width:100px;height:100px;background:#3b82f6"></div>
        <div id="other" style="position:absolute;left:200px;top:20px;width:100px;height:100px;background:#ef4444"></div>
        <script>
            window.events = [];
            const drag = document.getElementById('drag');
            const other = document.getElementById('other');
            drag.addEventListener('pointerdown', e => {
                drag.setPointerCapture(e.pointerId);
                events.push('down:has=' + drag.hasPointerCapture(e.pointerId) + ':pid=' + e.pointerId);
            });
            drag.addEventListener('gotpointercapture', e => {
                events.push('got:' + (e instanceof PointerEvent) + ':' + e.pointerId);
            });
            drag.addEventListener('pointermove', e => {
                events.push('dragmove:' + Math.round(e.clientX) + ',' + Math.round(e.clientY));
            });
            drag.addEventListener('pointerup', e => {
                events.push('dragup:' + Math.round(e.clientX));
            });
            drag.addEventListener('lostpointercapture', e => {
                events.push('lost:' + (e instanceof PointerEvent) + ':' + drag.hasPointerCapture(e.pointerId));
            });
            other.addEventListener('pointermove', () => events.push('othermove'));
            other.addEventListener('pointerup', () => events.push('otherup'));
        </script></body>"#,
    );

    let vp = p.vp();
    // Press inside #drag, then move onto #other (outside #drag), then release on #other.
    p.mouse_down(vp.x + 60.0, vp.y + 60.0);
    p.mouse_move(vp.x + 250.0, vp.y + 60.0);
    p.mouse_up(vp.x + 250.0, vp.y + 60.0);

    assert_eq!(
        p.eval("events.join('|')"),
        "down:has=true:pid=1|got:true:1|dragmove:250,60|dragup:250|lost:true:false"
    );
    assert_eq!(p.eval("String(document.getElementById('drag').hasPointerCapture(1))"), "false");

    // After auto-release, moving over #other hits #other normally.
    p.eval("events.length = 0");
    p.mouse_move(vp.x + 255.0, vp.y + 65.0);
    assert_eq!(p.eval("events.join('|')"), "othermove");

    // Explicit releasePointerCapture stops capture before pointerup.
    p.eval("events.length = 0");
    p.mouse_down(vp.x + 60.0, vp.y + 60.0);
    p.mouse_move(vp.x + 240.0, vp.y + 60.0);
    assert_eq!(
        p.eval("(() => { const d = document.getElementById('drag'); d.releasePointerCapture(1); return String(d.hasPointerCapture(1)); })()"),
        "false"
    );
    p.mouse_move(vp.x + 250.0, vp.y + 60.0);
    p.mouse_up(vp.x + 250.0, vp.y + 60.0);
    assert_eq!(
        p.eval("events.join('|')"),
        "down:has=true:pid=1|got:true:1|dragmove:240,60|lost:true:false|othermove|otherup"
    );

    // Disconnect auto-releases capture and fires lostpointercapture on document.
    p.eval(
        r#"
        events.length = 0;
        document.addEventListener('lostpointercapture', e => {
            if (e.target === document) events.push('doclost:' + e.pointerId);
        });
        "#,
    );
    p.mouse_down(vp.x + 60.0, vp.y + 60.0);
    p.mouse_move(vp.x + 70.0, vp.y + 60.0);
    assert_eq!(
        p.eval("(() => { const d = document.getElementById('drag'); d.remove(); return String(d.hasPointerCapture(1)); })()"),
        "false"
    );
    p.mouse_move(vp.x + 250.0, vp.y + 60.0);
    p.mouse_up(vp.x + 250.0, vp.y + 60.0);
    assert_eq!(
        p.eval("events.join('|')"),
        "down:has=true:pid=1|got:true:1|dragmove:70,60|doclost:1|othermove|otherup"
    );
}

#[test]
fn active_pseudo_class_propagates_to_ancestors_repaints_and_click_uses_lca() {
    let mut p = Page::new(
        r#"<!doctype html><head><style>
            body { margin: 0; }
            #btn {
                position: absolute; left: 20px; top: 20px;
                width: 200px; height: 60px; padding: 10px;
                background: rgb(200, 200, 200); border: none;
            }
            #btn:active {
                background: rgb(255, 0, 0);
            }
            #s1, #s2 { display: inline-block; width: 60px; height: 30px; }
        </style></head><body>
        <button id="btn"><span id="s1">One</span><span id="s2">Two</span></button>
        <script>
            window.clicks = [];
            document.getElementById('btn').addEventListener('click', e => {
                clicks.push(e.target.id);
            });
        </script></body>"#,
    );

    let vp = p.vp();
    let btn_rect = p.elem_rect("btn");
    let s1_rect = p.elem_rect("s1");
    let s2_rect = p.elem_rect("s2");

    // Sample pixel on button's own background area (right edge away from spans).
    let sample_x = vp.x + btn_rect.x + btn_rect.width - 10.0;
    let sample_y = vp.y + btn_rect.y + 10.0;
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('btn')).backgroundColor"),
        "rgb(200, 200, 200)"
    );
    assert_eq!(p.pixel_rgb(sample_x, sample_y), (200, 200, 200));

    // Press on inner #s1: ancestor #btn must match :active AND repaint red!
    let s1_x = vp.x + s1_rect.x + s1_rect.width * 0.5;
    let s1_y = vp.y + s1_rect.y + s1_rect.height * 0.5;
    p.mouse_down(s1_x, s1_y);
    p.app.render_and_present(&mut p.window);
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('btn')).backgroundColor"),
        "rgb(255, 0, 0)"
    );
    assert_eq!(p.pixel_rgb(sample_x, sample_y), (255, 0, 0));

    // Release on #btn itself (different from mousedown target #s1):
    // :active must clear + repaint grey AND click must fire with target = #btn (LCA)!
    p.mouse_up(sample_x, sample_y);
    p.app.render_and_present(&mut p.window);
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('btn')).backgroundColor"),
        "rgb(200, 200, 200)"
    );
    assert_eq!(p.pixel_rgb(sample_x, sample_y), (200, 200, 200));
    assert_eq!(p.eval("clicks.join(',')"), "btn");

    // Press on #s1, release on sibling #s2: click must also fire on common ancestor #btn!
    let s2_x = vp.x + s2_rect.x + s2_rect.width * 0.5;
    let s2_y = vp.y + s2_rect.y + s2_rect.height * 0.5;
    p.mouse_down(s1_x, s1_y);
    p.mouse_up(s2_x, s2_y);
    assert_eq!(p.eval("clicks.join(',')"), "btn,btn");

    // Mouse leave while active must clear :active and trigger repaint,
    // while returning and releasing over the button still dispatches click.
    p.eval("clicks.length = 0");
    p.mouse_down(s1_x, s1_y);
    p.app.render_and_present(&mut p.window);
    assert_eq!(p.pixel_rgb(sample_x, sample_y), (255, 0, 0));
    p.mouse_move(vp.x - 10.0, vp.y - 10.0);
    p.app.render_and_present(&mut p.window);
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('btn')).backgroundColor"),
        "rgb(200, 200, 200)"
    );
    assert_eq!(p.pixel_rgb(sample_x, sample_y), (200, 200, 200));
    // Return over #btn while holding mouse button and release -> click still fires on #btn!
    p.mouse_move(sample_x, sample_y);
    p.mouse_up(sample_x, sample_y);
    assert_eq!(p.eval("clicks.join(',')"), "btn");
}

#[test]
fn svg_child_hit_testing_targets_exact_shapes_with_viewbox_transform_and_pointer_events() {
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <svg id="chart" viewBox="0 0 200 100" style="position:absolute;left:20px;top:20px;width:400px;height:200px">
            <rect id="bg" x="0" y="0" width="200" height="100" fill="#f8fafc"/>
            <g id="node-a" class="pareto-node" transform="translate(50, 50)">
                <circle id="circle-a" cx="0" cy="0" r="15" fill="#3b82f6"/>
            </g>
            <circle id="ghost" cx="50" cy="50" r="20" fill="#ef4444" pointer-events="none"/>
            <path id="tri" d="M 120 20 L 160 80 L 100 80 Z" fill="#10b981"/>
            <rect id="box-back" x="165" y="10" width="25" height="25" fill="#94a3b8"/>
            <rect id="box-front" x="170" y="15" width="25" height="25" fill="#f59e0b"/>
            <text id="lbl" x="10" y="90" font-size="14" fill="#111827">LABEL</text>
        </svg>
        <script>
            window.hits = [];
            document.getElementById('chart').addEventListener('click', e => {
                const node = e.target.closest ? e.target.closest('.pareto-node') : null;
                hits.push(e.target.id + (node ? '@' + node.id : ''));
            });
        </script></body>"##,
    );

    let vp = p.vp();
    // Scale is 2x from viewBox (200x100) to CSS (400x200), offset (20, 20).
    let click_vb = |p: &mut Page, vx: f32, vy: f32| {
        let sx = vp.x + 20.0 + vx * 2.0;
        let sy = vp.y + 20.0 + vy * 2.0;
        p.mouse_down(sx, sy);
        p.mouse_up(sx, sy);
    };

    // (50, 50) lies under #ghost (pointer-events="none"), so must hit #circle-a inside .pareto-node#node-a!
    click_vb(&mut p, 50.0, 50.0);
    // (125, 65) lies inside triangle #tri.
    click_vb(&mut p, 125.0, 65.0);
    // (105, 25) lies inside #tri's bounding box, but outside the triangle -> hits #bg.
    click_vb(&mut p, 105.0, 25.0);
    // (180, 25) lies in overlap of #box-back and #box-front -> reverse paint order hits #box-front!
    click_vb(&mut p, 180.0, 25.0);
    // (20, 84) lies on #lbl text.
    click_vb(&mut p, 20.0, 84.0);

    assert_eq!(
        p.eval("hits.join('|')"),
        "circle-a@node-a|tri|bg|box-front|lbl"
    );

    // document.elementFromPoint also resolves exact SVG child.
    assert_eq!(
        p.eval("document.elementFromPoint(20 + 50 * 2, 20 + 50 * 2).id"),
        "circle-a"
    );
}

#[test]
fn select_dropdown_popup_opens_highlights_selects_and_dismisses() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#ffffff">
        <select id="sel" style="position:absolute;left:40px;top:30px;width:180px;height:32px;font-size:14px">
            <option value="a">Alpha</option>
            <optgroup label="Group One">
                <option value="b">Beta</option>
                <option value="d" disabled>Disabled Opt</option>
            </optgroup>
            <option value="c">Gamma</option>
        </select>
        <div id="under" style="position:absolute;left:40px;top:70px;width:200px;height:180px;background:#ffffff"></div>
        <script>
            window.log = [];
            const sel = document.getElementById('sel');
            sel.addEventListener('input', () => log.push('input:' + sel.value + ':' + sel.selectedIndex));
            sel.addEventListener('change', () => log.push('change:' + sel.value + ':' + sel.selectedIndex));
            document.getElementById('under').addEventListener('click', () => log.push('under-clicked'));
        </script></body>"#,
    );

    let vp = p.vp();
    let sel_rect = p.elem_rect("sel");
    let sel_cx = vp.x + sel_rect.x + sel_rect.width * 0.5;
    let sel_cy = vp.y + sel_rect.y + sel_rect.height * 0.5;

    assert!(p.app.cur_tab().select_popup.is_none());

    // Click <select> to open popup menu.
    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    assert!(
        p.app.cur_tab().select_popup.is_some(),
        "clicking <select> should open dropdown popup"
    );
    p.app.render_and_present(&mut p.window);

    // Compute exact popup geometry to hover and click "Beta" (item index 2: Alpha=0, Group One=1, Beta=2).
    let geom = {
        let tab = p.app.cur_tab_mut();
        let popup = tab.select_popup.clone().unwrap();
        let layout = tab.layout.clone().unwrap();
        let offsets = ferrum_layout::ScrollAxes {
            x: &tab.elem_scroll_x,
            y: &tab.elem_scroll_y,
        };
        let js = tab.js.as_mut().unwrap();
        ferrum_layout::select_popup_geometry(
            &layout,
            &mut js.fonts,
            &popup,
            vp,
            tab.scroll_x,
            tab.scroll_y,
            tab.zoom,
            Some(&offsets),
        )
        .unwrap()
    };

    // Hover over "Beta" (row 2) and verify highlight moves there.
    let beta_x = geom.popup_rect.x + geom.popup_rect.width * 0.5;
    let beta_y = geom.popup_rect.y + geom.pad_y + 2.5 * geom.row_height;
    p.mouse_move(beta_x, beta_y);
    assert_eq!(p.app.cur_tab().select_popup.as_ref().unwrap().highlighted, Some(2));

    // Click "Beta": must select "b" (selectedIndex 1), fire input & change, close popup,
    // and NOT click through to #under!
    p.mouse_down(beta_x, beta_y);
    p.mouse_up(beta_x, beta_y);
    assert!(p.app.cur_tab().select_popup.is_none());
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");
    assert_eq!(p.eval("String(document.getElementById('sel').selectedIndex)"), "1");
    assert_eq!(p.eval("log.join('|')"), "input:b:1|change:b:1");

    // Reopen, click disabled option (row 3) -> stays open and unchanged.
    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    assert!(p.app.cur_tab().select_popup.is_some());
    let dis_y = geom.popup_rect.y + geom.pad_y + 3.5 * geom.row_height;
    p.mouse_down(beta_x, dis_y);
    p.mouse_up(beta_x, dis_y);
    assert!(p.app.cur_tab().select_popup.is_some());
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");

    // Press Escape -> dismisses popup without changing selection.
    p.key(Key::Escape, 27);
    assert!(p.app.cur_tab().select_popup.is_none());
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");

    // Reopen, navigate with keyboard Down (skips disabled option!) + Enter -> selects "Gamma" (value "c", index 3).
    p.eval("log.length = 0");
    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    assert!(p.app.cur_tab().select_popup.is_some());
    p.key(Key::Down, 40);
    p.key(Key::Enter, 13);
    assert!(p.app.cur_tab().select_popup.is_none());
    assert_eq!(p.eval("document.getElementById('sel').value"), "c");
    assert_eq!(p.eval("String(document.getElementById('sel').selectedIndex)"), "3");
    assert_eq!(p.eval("log.join('|')"), "input:c:3|change:c:3");

    // Reopen and click outside -> dismisses popup.
    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    assert!(p.app.cur_tab().select_popup.is_some());
    p.mouse_down(vp.x + 500.0, vp.y + 400.0);
    p.mouse_up(vp.x + 500.0, vp.y + 400.0);
    assert!(p.app.cur_tab().select_popup.is_none());
}

#[test]
fn pointer_capture_validates_errors_and_tracks_outside_viewport() {
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <div id="box" style="position:absolute;left:10px;top:10px;width:80px;height:80px;background:#2563eb"></div>
        <script>
            window.out = [];
            const box = document.getElementById('box');
            const detached = document.createElement('div');
            try { box.setPointerCapture(999); } catch (e) { out.push('badpid:' + e.name); }
            box.addEventListener('pointerdown', e => {
                try { detached.setPointerCapture(e.pointerId); } catch (err) { out.push('detached:' + err.name); }
                box.setPointerCapture(e.pointerId);
            });
            box.addEventListener('pointermove', e => out.push('mv:' + Math.round(e.clientX)));
            box.addEventListener('pointerup', e => out.push('up:' + Math.round(e.clientX)));
            box.addEventListener('lostpointercapture', () => out.push('lost'));
        </script></body>"##,
    );
    let vp = p.vp();
    p.mouse_down(vp.x + 40.0, vp.y + 40.0);
    // Move outside the left edge of the viewport while captured!
    p.mouse_move(vp.x - 30.0, vp.y + 40.0);
    p.mouse_up(vp.x - 30.0, vp.y + 40.0);
    assert_eq!(
        p.eval("out.join('|')"),
        "badpid:NotFoundError|detached:InvalidStateError|mv:-30|up:-30|lost"
    );
}

#[test]
fn range_step_base_without_min_preserves_validity() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <form id="f"><input id="r" type="range" step="2" value="1"></form>
        </body>"#,
    );
    assert_eq!(p.eval("document.getElementById('r').value"), "1");
    assert_eq!(
        p.eval("String(document.getElementById('r').validity.stepMismatch)"),
        "false"
    );
    assert_eq!(
        p.eval("String(document.getElementById('f').checkValidity())"),
        "true"
    );
    p.eval("document.getElementById('r').focus()");
    p.key(Key::Right, 39);
    assert_eq!(p.eval("document.getElementById('r').value"), "3");
    assert_eq!(
        p.eval("String(document.getElementById('r').validity.stepMismatch)"),
        "false"
    );
    p.key(Key::End, 35);
    assert_eq!(p.eval("document.getElementById('r').value"), "99");
    assert_eq!(
        p.eval("String(document.getElementById('f').checkValidity())"),
        "true"
    );
}

#[test]
fn pointer_capture_click_targets_capturing_element_directly() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="a" style="position:absolute;left:20px;top:20px;width:80px;height:80px;background:#3b82f6"></div>
        <div id="b" style="position:absolute;left:140px;top:20px;width:80px;height:80px;background:#10b981"></div>
        <script>
            window.clicked = [];
            const a = document.getElementById('a');
            const b = document.getElementById('b');
            a.addEventListener('pointerdown', e => b.setPointerCapture(e.pointerId));
            document.addEventListener('click', e => clicked.push(e.target.id || e.target.tagName));
        </script></body>"#,
    );
    let vp = p.vp();
    p.mouse_down(vp.x + 50.0, vp.y + 50.0);
    p.mouse_up(vp.x + 50.0, vp.y + 50.0);
    assert_eq!(p.eval("clicked.join(',')"), "b");
}

#[test]
fn pointer_capture_routes_through_iframe_outside_bounds() {
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <iframe id="f" style="position:absolute;left:120px;top:80px;width:160px;height:120px;border:0"
                srcdoc="<!doctype html><body style='margin:0'><div id='drag' style='width:160px;height:120px;background:#3b82f6'></div><script>const push=s=>parent.postMessage(s,'*');const d=document.getElementById('drag');d.addEventListener('pointerdown',e=>{d.setPointerCapture(e.pointerId);push('down');});d.addEventListener('gotpointercapture',()=>push('got'));d.addEventListener('pointermove',e=>push('mv:'+Math.round(e.clientX)));d.addEventListener('pointerup',e=>push('up:'+Math.round(e.clientX)));d.addEventListener('pointercancel',()=>push('cancel'));d.addEventListener('lostpointercapture',()=>push('lost'));</script></body>"></iframe>
        <script>
            window.childLog = [];
            window.outerLog = [];
            window.addEventListener('message', e => childLog.push(e.data));
            document.addEventListener('pointermove', () => outerLog.push('omv'));
            document.addEventListener('pointerup', () => outerLog.push('oup'));
        </script></body>"##,
    );
    // Let the srcdoc iframe settle and render its surface.
    for _ in 0..8 {
        p.app.tick(&mut p.window);
        p.app.render_and_present(&mut p.window);
    }
    let vp = p.vp();
    // Press inside iframe (left=120, top=80 -> local x=40, y=40).
    p.mouse_down(vp.x + 160.0, vp.y + 120.0);
    assert!(p.app.cur_tab().is_capturing_pointer());
    // Move outside iframe to the left over outer document (local x=-20), then outside outer viewport (local x=-140).
    p.mouse_move(vp.x + 100.0, vp.y + 120.0);
    p.mouse_move(vp.x - 20.0, vp.y + 120.0);
    p.mouse_up(vp.x - 20.0, vp.y + 120.0);
    assert!(!p.app.cur_tab().is_capturing_pointer());
    for _ in 0..4 {
        p.app.tick(&mut p.window);
    }

    assert_eq!(
        p.eval("childLog.join('|')"),
        "down|got|mv:-20|mv:-140|up:-140|lost"
    );
    assert_eq!(p.eval("outerLog.join('|')"), "");
}

#[test]
fn select_popup_short_viewport_scrolls_keyboard_and_refreshes_stale_dom() {
    let mut opts = String::new();
    for i in 0..15 {
        opts.push_str(&format!(r#"<option id="opt{i}" value="o{i}">Option {i}</option>"#));
    }
    let html = format!(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <select id="sel" style="position:absolute;left:20px;top:10px;width:160px;height:28px;font-size:14px">{opts}</select>
        </body>"#
    );
    // Total window height 240 gives a short webpage viewport (~156px) fitting < 10 rows.
    let mut p = Page::new_sized(&html, 600, 240);
    let vp = p.vp();
    let sel_rect = p.elem_rect("sel");
    let sel_cx = vp.x + sel_rect.x + sel_rect.width * 0.5;
    let sel_cy = vp.y + sel_rect.y + sel_rect.height * 0.5;

    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    assert!(p.app.cur_tab().select_popup.is_some());

    // Measure real visible row capacity in the short viewport.
    let visible_count = {
        let tab = p.app.cur_tab_mut();
        let popup = tab.select_popup.clone().unwrap();
        let layout = tab.layout.clone().unwrap();
        let offsets = ferrum_layout::ScrollAxes {
            x: &tab.elem_scroll_x,
            y: &tab.elem_scroll_y,
        };
        let js = tab.js.as_mut().unwrap();
        ferrum_layout::select_popup_geometry(
            &layout,
            &mut js.fonts,
            &popup,
            vp,
            tab.scroll_x,
            tab.scroll_y,
            tab.zoom,
            Some(&offsets),
        )
        .unwrap()
        .visible_count
    };
    assert!(
        visible_count < 10,
        "expected short viewport to show fewer than 10 rows, got {visible_count}"
    );

    // Pressing End must scroll the popup so item 14 is inside [scroll_offset, scroll_offset + visible_count).
    p.key(Key::End, 35);
    {
        let popup = p.app.cur_tab().select_popup.as_ref().unwrap();
        assert_eq!(popup.highlighted, Some(14));
        assert!(
            14 >= popup.scroll_offset && 14 < popup.scroll_offset + visible_count,
            "highlighted row 14 must be visible within scroll_offset={}..{}",
            popup.scroll_offset,
            popup.scroll_offset + visible_count
        );
    }
    p.key(Key::Enter, 13);
    assert_eq!(p.eval("document.getElementById('sel').value"), "o14");

    // Reopen popup, jump Home (opt0), then remove opt1 from DOM while popup stays open.
    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    p.key(Key::Home, 36);
    p.eval("document.getElementById('opt1').remove()");
    // Down from opt0 must land on live opt2 (never removed opt1 or empty selection)!
    p.key(Key::Down, 40);
    p.key(Key::Enter, 13);
    assert_eq!(p.eval("document.getElementById('sel').value"), "o2");

    // Reopen popup and disable the <select> from script: popup must auto-dismiss on sync.
    p.mouse_down(sel_cx, sel_cy);
    p.mouse_up(sel_cx, sel_cy);
    assert!(p.app.cur_tab().select_popup.is_some());
    p.eval("document.getElementById('sel').disabled = true");
    assert!(p.app.cur_tab().select_popup.is_none());
}

#[test]
fn pointer_capture_cannot_be_reacquired_inside_lostpointercapture_on_release() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="a" style="position:absolute;left:20px;top:20px;width:80px;height:80px;background:#3b82f6"></div>
        <div id="b" style="position:absolute;left:140px;top:20px;width:80px;height:80px;background:#ef4444"></div>
        <script>
            window.log = [];
            const a = document.getElementById('a');
            const b = document.getElementById('b');
            a.addEventListener('pointerdown', e => a.setPointerCapture(e.pointerId));
            a.addEventListener('lostpointercapture', e => {
                a.setPointerCapture(e.pointerId);
                log.push('lost:has=' + a.hasPointerCapture(e.pointerId));
            });
            a.addEventListener('pointermove', () => log.push('amv'));
            b.addEventListener('pointermove', () => log.push('bmv'));
        </script></body>"#,
    );
    let vp = p.vp();
    p.mouse_down(vp.x + 50.0, vp.y + 50.0);
    p.mouse_up(vp.x + 50.0, vp.y + 50.0);
    assert!(!p.app.cur_tab().is_capturing_pointer());
    // Subsequent buttonless hover over #b must hit #b, never #a.
    p.mouse_move(vp.x + 170.0, vp.y + 50.0);
    assert_eq!(p.eval("log.join('|')"), "lost:has=false|bmv");
}

#[test]
fn captured_anchor_activates_link_when_released_over_sibling() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <a id="lnk" href="javascript:window.activated = (window.activated || 0) + 1"
           style="position:absolute;left:20px;top:20px;width:100px;height:40px;display:block;background:#3b82f6">Go</a>
        <div id="sib" style="position:absolute;left:160px;top:20px;width:100px;height:40px;background:#e2e8f0"></div>
        <script>
            window.activated = 0;
            const lnk = document.getElementById('lnk');
            lnk.addEventListener('pointerdown', e => lnk.setPointerCapture(e.pointerId));
        </script></body>"#,
    );
    let vp = p.vp();
    p.mouse_down(vp.x + 50.0, vp.y + 35.0);
    p.mouse_move(vp.x + 200.0, vp.y + 35.0);
    p.mouse_up(vp.x + 200.0, vp.y + 35.0);
    assert_eq!(p.eval("String(window.activated)"), "1");
}

#[test]
fn select_popup_dismisses_when_focus_moves_to_another_control() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <select id="sel" style="position:absolute;left:20px;top:20px;width:140px;height:30px">
            <option value="a">A</option>
            <option value="b">B</option>
        </select>
        <input id="txt" type="text" style="position:absolute;left:20px;top:120px;width:140px;height:28px">
        </body>"#,
    );
    let vp = p.vp();
    let sel_rect = p.elem_rect("sel");
    p.mouse_down(vp.x + sel_rect.x + 20.0, vp.y + sel_rect.y + 15.0);
    p.mouse_up(vp.x + sel_rect.x + 20.0, vp.y + sel_rect.y + 15.0);
    assert!(p.app.cur_tab().select_popup.is_some());

    // Script moves focus to text input while dropdown is open -> popup must dismiss and not consume keys.
    p.eval("document.getElementById('txt').focus()");
    assert!(p.app.cur_tab().select_popup.is_none());
    p.key(Key::Down, 40);
    p.key(Key::Enter, 13);
    assert_eq!(p.eval("document.getElementById('sel').value"), "a");
    assert_eq!(p.eval("document.activeElement.id"), "txt");
}

#[test]
fn range_step_any_rejects_scripted_step_up_and_step_down_with_invalid_state() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <input id="r" type="range" min="0" max="100" step="any" value="50">
        <input id="neg" type="range" step="2" value="5">
        </body>"#,
    );
    assert_eq!(
        p.eval("(() => { const r = document.getElementById('r'); let out = []; for (const m of ['stepUp', 'stepDown']) { try { r[m](); out.push('ok'); } catch (e) { out.push(e.name); } } return out.join(',') + ':' + r.value; })()"),
        "InvalidStateError,InvalidStateError:50"
    );
    assert_eq!(
        p.eval("(() => { const r = document.getElementById('neg'); r.value = '2'; return r.value; })()"),
        "3"
    );
}

#[test]
fn range_persists_sanitized_value_across_constraint_changes() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <input id="r" type="range" value="80">
        </body>"#,
    );
    assert_eq!(
        p.eval("(() => { const r = document.getElementById('r'); r.max = '40'; const a = r.value; r.max = '100'; const b = r.value; return a + ',' + b; })()"),
        "40,40"
    );
}

#[test]
fn elements_from_point_returns_all_overlapping_svg_shapes_and_visible_nested_overflow() {
    let mut p = Page::new(
        r##"<!doctype html><body style="margin:0">
        <svg id="svg" viewBox="0 0 100 100" style="position:absolute;left:0;top:0;width:100px;height:100px">
            <rect id="back" x="0" y="0" width="50" height="50" fill="#94a3b8"/>
            <rect id="front" x="0" y="0" width="50" height="50" fill="#3b82f6"/>
            <svg id="nested" x="20" y="20" width="20" height="20" overflow="visible">
                <circle id="overflow-circle" cx="40" cy="10" r="8" fill="#ef4444"/>
            </svg>
        </svg>
        </body>"##,
    );
    assert_eq!(
        p.eval("document.elementsFromPoint(10, 10).map(e => e.id || e.tagName).join(',')"),
        "front,back,svg,HTML"
    );
    assert_eq!(
        p.eval("document.elementFromPoint(60, 30).id"),
        "overflow-circle"
    );
}

#[test]
fn select_popup_commits_option_on_press_drag_release_gesture() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <select id="sel" style="position:absolute;left:40px;top:30px;width:160px;height:30px;font-size:14px">
            <option value="a">A</option>
            <option value="b">B</option>
            <option value="c">C</option>
        </select>
        <script>
            window.log = [];
            const sel = document.getElementById('sel');
            sel.addEventListener('input', () => log.push('input:' + sel.value));
            sel.addEventListener('change', () => log.push('change:' + sel.value));
        </script></body>"#,
    );
    let vp = p.vp();
    let sel_rect = p.elem_rect("sel");
    let sel_cx = vp.x + sel_rect.x + sel_rect.width * 0.5;
    let sel_cy = vp.y + sel_rect.y + sel_rect.height * 0.5;

    // Single press-drag-release gesture: press closed select, drag down to option B, release!
    p.mouse_down(sel_cx, sel_cy);
    assert!(p.app.cur_tab().select_popup.is_some());
    let geom = {
        let tab = p.app.cur_tab_mut();
        let popup = tab.select_popup.clone().unwrap();
        let layout = tab.layout.clone().unwrap();
        let offsets = ferrum_layout::ScrollAxes {
            x: &tab.elem_scroll_x,
            y: &tab.elem_scroll_y,
        };
        let js = tab.js.as_mut().unwrap();
        ferrum_layout::select_popup_geometry(
            &layout,
            &mut js.fonts,
            &popup,
            vp,
            tab.scroll_x,
            tab.scroll_y,
            tab.zoom,
            Some(&offsets),
        )
        .unwrap()
    };
    let opt_b_x = geom.popup_rect.x + geom.popup_rect.width * 0.5;
    let opt_b_y = geom.popup_rect.y + geom.pad_y + 1.5 * geom.row_height;
    p.mouse_move(opt_b_x, opt_b_y);
    p.mouse_up(opt_b_x, opt_b_y);
    assert!(p.app.cur_tab().select_popup.is_none());
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");
    assert_eq!(p.eval("log.join('|')"), "input:b|change:b");
}

#[test]
fn window_focus_loss_cancels_range_drag_and_pointer_capture() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <input id="sl" type="range" min="0" max="100" value="50"
               style="position:absolute;left:20px;top:20px;width:200px;height:24px">
        </body>"#,
    );
    let vp = p.vp();
    let rect = p.elem_rect("sl");
    let mid_y = vp.y + rect.y + rect.height * 0.5;
    // Start dragging slider at midpoint, then lose & regain OS window focus without mouseup.
    p.mouse_down(vp.x + rect.x + rect.width * 0.5, mid_y);
    assert!(p.app.cur_tab().is_capturing_pointer());
    p.app.handle_event(WindowEvent::FocusChanged(false), &mut p.window);
    assert!(!p.app.cur_tab().is_capturing_pointer());
    p.app.handle_event(WindowEvent::FocusChanged(true), &mut p.window);
    // Subsequent buttonless mouse movement across the right end must NOT move the slider!
    p.mouse_move(vp.x + rect.x + rect.width - 2.0, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");
}

#[test]
fn select_popup_excludes_hidden_options_and_textarea_keeps_text_on_remove_value_attr() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <select id="sel" style="position:absolute;left:20px;top:20px;width:160px;height:30px">
            <option value="a">A</option>
            <option hidden value="secret">Secret</option>
            <option style="display:none" value="css-hidden">CssHidden</option>
            <optgroup hidden label="HiddenGroup"><option value="gh">GH</option></optgroup>
            <option value="b">B</option>
        </select>
        <textarea id="ta" value="ignored">Keep this text</textarea>
        </body>"#,
    );
    // Removing ignored `value` attribute on <textarea> must preserve its live text content.
    assert_eq!(
        p.eval("(() => { const ta = document.getElementById('ta'); ta.removeAttribute('value'); return ta.value; })()"),
        "Keep this text"
    );

    let vp = p.vp();
    let sel_rect = p.elem_rect("sel");
    p.mouse_down(vp.x + sel_rect.x + 20.0, vp.y + sel_rect.y + 15.0);
    p.mouse_up(vp.x + sel_rect.x + 20.0, vp.y + sel_rect.y + 15.0);
    assert_eq!(p.app.cur_tab().select_popup.as_ref().unwrap().items.len(), 2);
    // Down from A must skip hidden options/optgroup and land on B!
    p.key(Key::Down, 40);
    p.key(Key::Enter, 13);
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");
}

#[test]
fn select_popup_drag_release_clears_pointer_capture_and_captured_button_does_not_activate_video_controls() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <select id="sel" style="position:absolute;left:20px;top:20px;width:160px;height:30px;font-size:14px">
            <option value="a">A</option>
            <option value="b">B</option>
        </select>
        <button id="btn" style="position:absolute;left:220px;top:20px;width:80px;height:40px">Hold</button>
        <video id="vid" controls style="position:absolute;left:220px;top:100px;width:300px;height:180px"></video>
        <script>
            window.log = [];
            const sel = document.getElementById('sel');
            sel.addEventListener('pointerdown', e => sel.setPointerCapture(e.pointerId));
            sel.addEventListener('lostpointercapture', () => log.push('sel-lost'));
            const btn = document.getElementById('btn');
            btn.addEventListener('pointerdown', e => btn.setPointerCapture(e.pointerId));
            btn.addEventListener('click', () => log.push('btn-click'));
        </script></body>"#,
    );
    let vp = p.vp();
    let sel_rect = p.elem_rect("sel");
    let sel_cx = vp.x + sel_rect.x + sel_rect.width * 0.5;
    let sel_cy = vp.y + sel_rect.y + sel_rect.height * 0.5;

    // Press <select> (which calls setPointerCapture), drag onto option B, release:
    // option B commits AND pointer capture is released cleanly!
    p.mouse_down(sel_cx, sel_cy);
    assert!(p.app.cur_tab().is_capturing_pointer());
    let geom = {
        let tab = p.app.cur_tab_mut();
        let popup = tab.select_popup.clone().unwrap();
        let layout = tab.layout.clone().unwrap();
        let offsets = ferrum_layout::ScrollAxes {
            x: &tab.elem_scroll_x,
            y: &tab.elem_scroll_y,
        };
        let js = tab.js.as_mut().unwrap();
        ferrum_layout::select_popup_geometry(
            &layout,
            &mut js.fonts,
            &popup,
            vp,
            tab.scroll_x,
            tab.scroll_y,
            tab.zoom,
            Some(&offsets),
        )
        .unwrap()
    };
    let opt_b_x = geom.popup_rect.x + geom.popup_rect.width * 0.5;
    let opt_b_y = geom.popup_rect.y + geom.pad_y + 1.5 * geom.row_height;
    p.mouse_move(opt_b_x, opt_b_y);
    p.mouse_up(opt_b_x, opt_b_y);
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");
    assert!(!p.app.cur_tab().is_capturing_pointer());
    assert_eq!(
        p.eval("String(document.getElementById('sel').hasPointerCapture(1))"),
        "false"
    );

    // Press #btn (captures pointer), drag over #vid's mute button (bottom-right of control bar), release:
    // #btn receives click while #vid.muted stays false!
    let btn_rect = p.elem_rect("btn");
    let vid_rect = p.elem_rect("vid");
    p.mouse_down(vp.x + btn_rect.x + 20.0, vp.y + btn_rect.y + 20.0);
    // Video controls mute button sits near the right side of the bottom control bar (y ~ bottom - 18).
    let mute_x = vp.x + vid_rect.x + vid_rect.width - 20.0;
    let mute_y = vp.y + vid_rect.y + vid_rect.height - 18.0;
    p.mouse_move(mute_x, mute_y);
    p.mouse_up(mute_x, mute_y);
    assert_eq!(p.eval("String(document.getElementById('vid').muted)"), "false");
    assert_eq!(p.eval("log.join('|')"), "sel-lost|btn-click");
}

#[test]
fn cssom_elements_from_point_resolves_external_svg_sprite_use() {
    let (base, server_handle) = common::server(3, |req| {
        if req.starts_with("GET /sprite.svg ") {
            common::response(
                "200 OK",
                "Content-Type: image/svg+xml\r\n",
                r##"<svg xmlns="http://www.w3.org/2000/svg"><symbol id="icon" viewBox="0 0 20 20"><circle cx="10" cy="10" r="8" fill="#2563eb"/></symbol></svg>"##,
            )
        } else if req.starts_with("GET /favicon.ico ") {
            common::response("404 Not Found", "", "")
        } else {
            assert!(req.starts_with("GET / "), "unexpected request: {req}");
            common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r##"<!doctype html><body style="margin:0">
                <svg id="s" viewBox="0 0 100 100" style="position:absolute;left:0;top:0;width:100px;height:100px">
                    <rect id="bg" x="0" y="0" width="100" height="100" fill="#f8fafc"/>
                    <use id="u" href="sprite.svg#icon" x="20" y="20" width="40" height="40"/>
                </svg>
                </body>"##,
            )
        }
    });
    let url = format!("{base}/");
    let window = PlatformWindow::new_headless(WindowConfig {
        width: 400,
        height: 300,
        ..Default::default()
    });
    let app = BrowserApp::new_isolated(400, 300, Some(&url));
    let mut p = Page { app, window };
    p.load();
    // Wait briefly for the async same-origin SVG sprite to arrive and register.
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        p.app.tick(&mut p.window);
        p.app.render_and_present(&mut p.window);
        if p.eval("document.elementFromPoint(40, 40).id") == "u" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(p.eval("document.elementFromPoint(40, 40).id"), "u");
    assert_eq!(
        p.eval("document.elementsFromPoint(40, 40).map(e => e.id || e.tagName).join(',')"),
        "u,bg,s,HTML"
    );
    server_handle.join().unwrap();
}

#[test]
fn range_distant_step_base_preserves_odd_values_and_validity() {
    let mut p = Page::new(
        r##"<!doctype html><body>
        <input id="r1" type="range" value="10000000000000000" step="1">
        <input id="r3" type="range" value="10000000000000000" step="3">
        </body>"##,
    );
    assert_eq!(
        p.eval(
            r#"(() => {
                const r = document.getElementById('r1');
                const out = [r.value];
                r.value = '1'; out.push(r.value, String(r.validity.stepMismatch));
                r.value = '3'; out.push(r.value, String(r.validity.stepMismatch));
                r.value = '0'; r.stepUp(); out.push(r.value, String(r.validity.stepMismatch));
                const r3 = document.getElementById('r3');
                r3.value = '0'; out.push(r3.value, String(r3.validity.stepMismatch));
                r3.stepUp(); out.push(r3.value, String(r3.validity.stepMismatch));
                return out.join('|');
            })()"#
        ),
        "100|1|false|3|false|1|false|1|false|4|false"
    );
}

#[test]
fn pointer_capture_in_reflected_iframe_preserves_inverse_transform_coordinates() {
    let mut p = Page::new_sized(
        r##"<!doctype html><body style="margin:0">
        <iframe id="f" style="position:absolute;left:0;top:0;width:160px;height:100px;border:0;transform:scaleX(-1)"
            srcdoc="<!doctype html><body style='margin:0'><div id='box' style='width:160px;height:100px;background:#3b82f6'></div>
            <script>
            const box = document.getElementById('box');
            box.addEventListener('pointerdown', e => {
                box.setPointerCapture(e.pointerId);
                parent.postMessage('down:' + Math.round(e.clientX), '*');
            });
            box.addEventListener('pointermove', e => {
                parent.postMessage('move:' + Math.round(e.clientX), '*');
            });
            box.addEventListener('pointerup', e => {
                parent.postMessage('up:' + Math.round(e.clientX), '*');
            });
            </script></body>"></iframe>
        <script>
        window.__events = [];
        window.addEventListener('message', e => window.__events.push(String(e.data)));
        </script>
        </body>"##,
        400,
        300,
    );
    let vp = p.vp();
    // Wait for srcdoc child frame to commit and paint its surface.
    for _ in 0..20 {
        p.app.tick(&mut p.window);
        p.app.render_and_present(&mut p.window);
        std::thread::sleep(Duration::from_millis(5));
    }
    // 160px iframe reflected via scaleX(-1): screen x=40 -> child x=120, screen x=50 -> child x=110,
    // screen x=180 (outside iframe) -> child x=-20.
    p.mouse_down(vp.x + 40.0, vp.y + 50.0);
    p.mouse_move(vp.x + 50.0, vp.y + 50.0);
    p.mouse_move(vp.x + 180.0, vp.y + 50.0);
    p.mouse_up(vp.x + 50.0, vp.y + 50.0);
    for _ in 0..5 {
        p.app.tick(&mut p.window);
    }
    assert_eq!(
        p.eval("window.__events.join('|')"),
        "down:120|move:110|move:-20|up:110"
    );
}

#[test]
fn outer_pointer_capture_keeps_chorded_press_over_iframe_and_releases_cleanly() {
    let mut p = Page::new_sized(
        r##"<!doctype html><body style="margin:0">
        <button id="cap" style="position:absolute;left:10px;top:10px;width:80px;height:40px">Drag</button>
        <iframe id="f" style="position:absolute;left:120px;top:10px;width:160px;height:100px;border:0"
            srcdoc="<!doctype html><body style='margin:0'><div id='inner' style='width:160px;height:100px;background:#e2e8f0'></div>
            <script>
            document.getElementById('inner').addEventListener('pointerdown', () => parent.postMessage('iframe-down', '*'));
            document.getElementById('inner').addEventListener('mousedown', () => parent.postMessage('iframe-mousedown', '*'));
            </script></body>"></iframe>
        <script>
        window.__log = [];
        window.addEventListener('message', e => window.__log.push(String(e.data)));
        const cap = document.getElementById('cap');
        cap.addEventListener('pointerdown', e => {
            cap.setPointerCapture(e.pointerId);
            window.__log.push('down:' + e.button + ':' + e.buttons);
        });
        cap.addEventListener('pointermove', e => {
            if (e.buttons === 5 || e.buttons === 4) {
                window.__log.push('chord:' + e.button + ':' + e.buttons);
            }
        });
        cap.addEventListener('pointerup', e => {
            window.__log.push('up:' + e.button + ':' + e.buttons);
        });
        cap.addEventListener('lostpointercapture', () => {
            window.__log.push('lost:' + cap.hasPointerCapture(1));
        });
        </script>
        </body>"##,
        400,
        300,
    );
    let vp = p.vp();
    for _ in 0..20 {
        p.app.tick(&mut p.window);
        p.app.render_and_present(&mut p.window);
        std::thread::sleep(Duration::from_millis(5));
    }
    // 1. Press Left on #cap (acquires pointer capture).
    p.mouse_down(vp.x + 40.0, vp.y + 30.0);
    // 2. Move over iframe.
    p.mouse_move(vp.x + 180.0, vp.y + 50.0);
    // 3. Press Middle button over iframe (chorded press must stay on #cap, not enter iframe).
    p.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Middle,
            x: vp.x + 180.0,
            y: vp.y + 50.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.app.tick(&mut p.window);
    // 4. Release Left, then release Middle over iframe.
    p.mouse_up(vp.x + 180.0, vp.y + 50.0);
    p.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Middle,
            x: vp.x + 180.0,
            y: vp.y + 50.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    for _ in 0..5 {
        p.app.tick(&mut p.window);
    }
    assert_eq!(
        p.eval("window.__log.join('|')"),
        "down:0:1|chord:1:5|chord:0:4|up:1:0|lost:false"
    );
    assert_eq!(
        p.eval("String(document.getElementById('cap').hasPointerCapture(1))"),
        "false"
    );
    assert!(!p.app.cur_tab().is_capturing_pointer());
}

#[test]
fn range_thumb_grab_preserves_offset_value_as_number_rejects_infinity_and_tab_switch_cancels_drag() {
    let mut p = Page::new_sized(
        r##"<!doctype html><body style="margin:0">
        <input id="sl" type="range" min="0" max="100" step="1" value="50"
               style="position:absolute;left:40px;top:40px;width:200px;height:24px">
        <input id="num" type="range" min="0" max="100" value="20">
        <script>
        window.__events = [];
        const sl = document.getElementById('sl');
        sl.addEventListener('input', () => window.__events.push('in:' + sl.value));
        sl.addEventListener('change', () => window.__events.push('ch:' + sl.value));
        </script>
        </body>"##,
        500,
        300,
    );
    // 1. valueAsNumber = Infinity / -Infinity must throw TypeError without changing value, while NaN resets to 50.
    assert_eq!(
        p.eval(
            r#"(() => {
                const n = document.getElementById('num');
                const out = [];
                for (const bad of [Infinity, -Infinity]) {
                    try { n.valueAsNumber = bad; out.push('no-throw'); }
                    catch (e) { out.push(e.name + ':' + n.value); }
                }
                n.valueAsNumber = NaN;
                out.push('nan:' + n.value);
                return out.join('|');
            })()"#
        ),
        "TypeError:20|TypeError:20|nan:50"
    );

    // 2. Pressing inside the thumb 5px right of center at value=50 must NOT jump value before moving.
    let vp = p.vp();
    let rect = p.elem_rect("sl");
    let mid_x = vp.x + rect.x + rect.width * 0.5;
    let mid_y = vp.y + rect.y + rect.height * 0.5;
    p.mouse_down(mid_x + 5.0, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");
    assert_eq!(p.eval("window.__events.join(',')"), "");
    // Releasing without movement keeps 50 and fires neither input nor change.
    p.mouse_up(mid_x + 5.0, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");
    assert_eq!(p.eval("window.__events.join(',')"), "");

    // Grab off-center (+5px), drag right by 18.4px (~10% of 184px travel -> value ~60), then past right edge (100).
    p.mouse_down(mid_x + 5.0, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");
    p.mouse_move(mid_x + 5.0 + 18.4, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "60");
    p.mouse_move(vp.x + rect.x + rect.width + 60.0, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "100");
    p.mouse_up(vp.x + rect.x + rect.width + 60.0, mid_y);
    assert_eq!(p.eval("window.__events.join(',')"), "in:60,in:100,ch:100");

    // 3. Switching tabs with Ctrl+Tab while dragging cancels the outgoing tab's drag cleanly.
    p.eval("document.getElementById('sl').value = '50'; window.__events.length = 0");
    p.app.render_and_present(&mut p.window);
    p.app.open_new_tab(
        ferrum_net::Url::parse("data:text/html,<p>tab2</p>").unwrap(),
        false,
    );
    p.mouse_down(mid_x, mid_y);
    assert!(p.app.cur_tab().is_capturing_pointer());
    // Ctrl+Tab to tab 2, release button there, then Ctrl+Tab back to tab 1.
    let ctrl = Modifiers { ctrl: true, ..Default::default() };
    p.app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Tab,
            code: "Tab".into(),
            key_code: 9,
            modifiers: ctrl,
            repeat: false,
        },
        &mut p.window,
    );
    p.mouse_up(vp.x + 10.0, vp.y + 10.0);
    p.app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Tab,
            code: "Tab".into(),
            key_code: 9,
            modifiers: ctrl,
            repeat: false,
        },
        &mut p.window,
    );
    assert!(!p.app.cur_tab().is_capturing_pointer());
    // Buttonless mouse movement over the right edge of the slider must NOT alter value.
    p.mouse_move(vp.x + rect.x + rect.width + 40.0, mid_y);
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");
}

#[test]
fn middle_button_capture_release_refreshes_hover_and_pointer_boundaries() {
    let mut p = Page::new_sized(
        r##"<!doctype html><style>
        body { margin: 0; }
        #cap { position:absolute; left:10px; top:10px; width:80px; height:40px; background:rgb(200,200,200); }
        #cap:hover { background:rgb(255,0,0); }
        #sib { position:absolute; left:120px; top:10px; width:80px; height:40px; background:rgb(200,200,200); }
        #sib:hover { background:rgb(0,0,255); }
        </style><body>
        <div id="cap">Cap</div>
        <div id="sib">Sib</div>
        <script>
        window.__log = [];
        const cap = document.getElementById('cap');
        const sib = document.getElementById('sib');
        cap.addEventListener('pointerdown', e => {
            cap.setPointerCapture(e.pointerId);
            window.__log.push('down:' + e.button);
        });
        cap.addEventListener('lostpointercapture', () => window.__log.push('lost'));
        cap.addEventListener('pointerout', () => window.__log.push('cap-out'));
        sib.addEventListener('pointerover', () => window.__log.push('sib-over'));
        </script></body>"##,
        400,
        300,
    );
    let vp = p.vp();
    // Middle-press on #cap (acquires pointer capture), move over #sib, release middle button.
    p.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Middle,
            x: vp.x + 40.0,
            y: vp.y + 25.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.mouse_move(vp.x + 150.0, vp.y + 25.0);
    assert_eq!(
        p.eval("[document.getElementById('cap').matches(':hover'), document.getElementById('sib').matches(':hover')].join(',')"),
        "true,false"
    );
    p.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Middle,
            x: vp.x + 150.0,
            y: vp.y + 25.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.app.tick(&mut p.window);
    assert_eq!(
        p.eval("[document.getElementById('cap').hasPointerCapture(1), document.getElementById('cap').matches(':hover'), document.getElementById('sib').matches(':hover')].join(',')"),
        "false,false,true"
    );
    assert_eq!(
        p.eval("window.__log.join('|')"),
        "down:1|lost|cap-out|sib-over"
    );
}

#[test]
fn pointer_capture_gates_middle_link_activation_and_chorded_control_defaults() {
    let mut p = Page::new_sized(
        r##"<!doctype html><body style="margin:0">
        <button id="cap" style="position:absolute;left:10px;top:10px;width:80px;height:40px">Cap</button>
        <a id="lnk" href="https://example.test/target" style="position:absolute;left:120px;top:10px;width:100px;height:40px;display:block">Link</a>
        <a id="caplink" href="https://example.test/captured" style="position:absolute;left:10px;top:70px;width:80px;height:40px;display:block">CapLink</a>
        <div id="plain" style="position:absolute;left:120px;top:70px;width:100px;height:40px">Plain</div>
        <input id="sl" type="range" min="0" max="100" value="50"
               style="position:absolute;left:10px;top:130px;width:200px;height:24px">
        <select id="sel" style="position:absolute;left:10px;top:170px;width:120px;height:26px">
            <option hidden selected value="ph">Choose...</option>
            <option value="a">A</option>
            <option value="b">B</option>
        </select>
        <select id="sel1" style="position:absolute;left:150px;top:170px;width:120px;height:26px">
            <option hidden selected value="ph">Choose...</option>
            <option value="only">Only</option>
        </select>
        <script>
        window.__sliderInputs = 0;
        document.getElementById('sl').addEventListener('input', () => window.__sliderInputs++);
        for (const id of ['cap', 'caplink']) {
            const el = document.getElementById(id);
            el.addEventListener('pointerdown', e => el.setPointerCapture(e.pointerId));
        }
        </script></body>"##,
        500,
        300,
    );
    let vp = p.vp();
    let initial_tabs = p.app.tabs.len();

    // 1. Middle-button capture on #cap released over unrelated #lnk must NOT open a new tab.
    p.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Middle,
            x: vp.x + 40.0,
            y: vp.y + 30.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.mouse_move(vp.x + 160.0, vp.y + 30.0);
    // Chorded Left press over #sl while #cap holds middle-button capture must NOT drag #sl!
    p.mouse_down(vp.x + 190.0, vp.y + 142.0);
    p.mouse_up(vp.x + 190.0, vp.y + 142.0);
    assert_eq!(p.eval("document.getElementById('sl').value"), "50");
    assert_eq!(p.eval("String(window.__sliderInputs)"), "0");
    // Release Middle over #lnk: #cap is not a link, so no new tab opens.
    p.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Middle,
            x: vp.x + 160.0,
            y: vp.y + 30.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    assert_eq!(p.app.tabs.len(), initial_tabs);

    // 2. Middle-button capture on #caplink released over non-link #plain MUST open #caplink's href.
    p.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Middle,
            x: vp.x + 40.0,
            y: vp.y + 90.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.mouse_move(vp.x + 160.0, vp.y + 90.0);
    p.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Middle,
            x: vp.x + 160.0,
            y: vp.y + 90.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    assert_eq!(p.app.tabs.len(), initial_tabs + 1);
    assert_eq!(p.app.cur_tab().url.to_string(), "https://example.test/captured");

    // Switch back to tab 0 and test closed <select> keyboard nav from a selected hidden placeholder.
    p.app.active_tab = 0;
    p.eval("document.getElementById('sel').focus()");
    p.key(Key::Down, 40);
    assert_eq!(p.eval("document.getElementById('sel').value"), "a");
    p.key(Key::Down, 40);
    assert_eq!(p.eval("document.getElementById('sel').value"), "b");

    // With only one visible option after a hidden selected placeholder, Down selects it.
    p.eval("document.getElementById('sel1').focus()");
    p.key(Key::Down, 40);
    assert_eq!(p.eval("document.getElementById('sel1').value"), "only");
}

#[test]
fn worker_mode_batched_out_of_viewport_release_delivers_pointerup_and_range_change() {
    let html = r##"<!doctype html><title>ready</title><body style="margin:0">
        <button id="cap" style="position:absolute;left:10px;top:10px;width:80px;height:40px">Cap</button>
        <input id="sl" type="range" min="0" max="100" value="50"
               style="position:absolute;left:10px;top:70px;width:200px;height:24px">
        <script>
        const log = [];
        const cap = document.getElementById('cap');
        cap.addEventListener('pointerdown', e => {
            cap.setPointerCapture(e.pointerId);
            log.push('down');
        });
        cap.addEventListener('pointerup', () => { log.push('up'); document.title = log.join(','); });
        cap.addEventListener('pointercancel', () => { log.push('cancel'); document.title = log.join(','); });
        const sl = document.getElementById('sl');
        sl.addEventListener('change', () => { log.push('ch:' + sl.value); document.title = log.join(','); });
        </script></body>"##;
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    let url = format!("data:text/html;charset=utf-8,{encoded}");
    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 500,
        height: 300,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(500, 300, Some(&url));
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        app.tick(&mut window);
        if app.needs_redraw {
            app.render_and_present(&mut window);
        }
        if app.cur_tab().title == "ready" && !app.cur_tab().is_loading() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.cur_tab().title, "ready");
    let vp = app.chrome_layout.webpage_viewport;

    // Batch MouseDown on #cap + MouseMove outside viewport + MouseUp outside viewport BEFORE any app.tick()!
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: vp.x + 40.0,
            y: vp.y + 30.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    app.handle_event(
        WindowEvent::MouseMove {
            x: vp.x + 40.0,
            y: 2.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: vp.x + 40.0,
            y: 2.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    let wait_cap = Instant::now() + Duration::from_secs(4);
    while Instant::now() < wait_cap && app.cur_tab().title == "ready" {
        app.tick(&mut window);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.cur_tab().title, "down,up");

    // Same batched sequence on range slider: press track right, drag outside viewport, release before tick().
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: vp.x + 170.0,
            y: vp.y + 82.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    app.handle_event(
        WindowEvent::MouseMove {
            x: vp.x + 260.0,
            y: 2.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: vp.x + 260.0,
            y: 2.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    let wait_sl = Instant::now() + Duration::from_secs(4);
    while Instant::now() < wait_sl && !app.cur_tab().title.contains("ch:") {
        app.tick(&mut window);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.cur_tab().title, "down,up,ch:100");
}

#[test]
fn captured_transformed_offsets_chorded_press_target_and_hidden_svg_pointer_events_all() {
    let mut p = Page::new_sized(
        r##"<!doctype html><body style="margin:0">
        <canvas id="cv" width="100" height="100"
                style="position:absolute;left:0;top:0;width:100px;height:100px;transform-origin:0 0;transform:scale(2)"></canvas>
        <button id="cap" style="position:absolute;left:220px;top:10px;width:70px;height:30px">Cap</button>
        <a id="lnk" href="#bad" style="position:absolute;left:310px;top:10px;width:70px;height:30px;display:block">Link</a>
        <div id="under" style="position:absolute;left:220px;top:70px;width:100px;height:100px"></div>
        <svg id="hidsvg" viewBox="0 0 100 100"
             style="position:absolute;left:220px;top:70px;width:100px;height:100px;visibility:hidden">
            <rect id="hitrect" x="0" y="0" width="50" height="100" fill="red" pointer-events="all"/>
            <rect id="missrect" x="50" y="0" width="50" height="100" fill="blue"/>
        </svg>
        <script>
        window.__cv = [];
        const cv = document.getElementById('cv');
        cv.addEventListener('pointerdown', e => {
            cv.setPointerCapture(e.pointerId);
            window.__cv.push('d:' + Math.round(e.offsetX));
        });
        cv.addEventListener('pointermove', e => window.__cv.push('m:' + Math.round(e.offsetX)));
        cv.addEventListener('pointerup', e => window.__cv.push('u:' + Math.round(e.offsetX)));

        window.__chord = [];
        const cap = document.getElementById('cap');
        const lnk = document.getElementById('lnk');
        cap.addEventListener('pointerdown', e => {
            if (e.button === 1) cap.setPointerCapture(e.pointerId);
        });
        cap.addEventListener('mousedown', e => {
            if (e.button === 0) {
                window.__chord.push('cap-down');
                cap.releasePointerCapture(1);
            }
        });
        lnk.addEventListener('click', e => {
            e.preventDefault();
            window.__chord.push('lnk-click');
        });
        document.getElementById('hitrect').addEventListener('click', () => window.__chord.push('hitrect-click'));
        </script></body>"##,
        450,
        240,
    );
    let vp = p.vp();

    // 1. Canvas scaled 2x at origin (0,0): screen x=40 -> offsetX=20; moving 10px right -> x=50 -> offsetX=25!
    p.mouse_down(vp.x + 40.0, vp.y + 40.0);
    p.mouse_move(vp.x + 50.0, vp.y + 40.0);
    p.mouse_up(vp.x + 50.0, vp.y + 40.0);
    assert_eq!(p.eval("window.__cv.join('|')"), "d:20|m:25|u:25");

    // 2. Middle-press on #cap (captures), chorded Left press over #lnk releases capture in cap's mousedown,
    // then Left release over #lnk must NOT click #lnk (effective press target was #cap, LCA is body!).
    p.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Middle,
            x: vp.x + 250.0,
            y: vp.y + 25.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    p.mouse_move(vp.x + 340.0, vp.y + 25.0);
    p.mouse_down(vp.x + 340.0, vp.y + 25.0);
    p.mouse_up(vp.x + 340.0, vp.y + 25.0);
    p.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Middle,
            x: vp.x + 340.0,
            y: vp.y + 25.0,
            modifiers: Modifiers::default(),
        },
        &mut p.window,
    );
    assert_eq!(p.eval("window.__chord.join('|')"), "cap-down");

    // 3. visibility:hidden <svg> with child pointer-events="all" (#hitrect) must hit #hitrect in BOTH
    // elementFromPoint and native click, while default visibility-dependent #missrect falls through to #under.
    assert_eq!(p.eval("document.elementFromPoint(240, 110).id"), "hitrect");
    assert_eq!(p.eval("document.elementFromPoint(290, 110).id"), "under");
    p.mouse_down(vp.x + 240.0, vp.y + 110.0);
    p.mouse_up(vp.x + 240.0, vp.y + 110.0);
    assert_eq!(p.eval("window.__chord.join('|')"), "cap-down|hitrect-click");
}
