//! Фокус внутри shadow-дерева: клавиатурные события, отрисовка, `:focus`/`:focus-within`/
//! `:host(:focus)`, drag-выделение и scroll-into-view при Tab.
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}
impl Page {
    fn new(html: &str) -> Self {
        let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
        let url = format!("data:text/html;charset=utf-8,{encoded}");
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(&url));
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
    }
    fn eval(&mut self, expression: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let value = js.eval_script(expression).unwrap();
        let result = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        result
    }
    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers, ch: Option<char>) {
        let code = match key {
            Key::Char(c) => format!("Key{}", c.to_ascii_uppercase()),
            _ => format!("{key:?}"),
        };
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
        if let Some(c) = ch {
            self.app
                .handle_event(WindowEvent::CharInput(c), &mut self.window);
        }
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
    fn vp(&self) -> ferrum_layout::Rect {
        self.app.chrome_layout.webpage_viewport
    }
}

/// 1. keydown на `<input>` внутри shadow root: слушатель на input получает
///    `event.target === input`, слушатель на host — `target === host` (ретаргетинг
///    на каждый listener как в Chrome), а `preventDefault` отменяет скролл страницы.
#[test]
fn keydown_on_shadow_input_retargets_per_listener_and_cancels_scroll() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="host" style="display:block;height:40px"><span>light</span></div>
        <div style="height:2400px"></div>
        <script>
            window.log = [];
            const host = document.getElementById('host');
            const root = host.attachShadow({mode:'open'});
            root.innerHTML = '<input id="in" style="width:200px;height:30px">';
            const input = root.getElementById('in');
            input.addEventListener('keydown', e => {
                log.push('input:' + e.target.id + ':' + e.key);
                if (e.key === 'ArrowDown') e.preventDefault();
            });
            host.addEventListener('keydown', e => {
                log.push('host:' + e.target.id + ':' + e.key);
                if (e.key === 'ArrowDown') e.preventDefault();
            });
        </script></body>"#,
    );
    p.eval("document.getElementById('host').shadowRoot.getElementById('in').focus()");
    assert_eq!(p.eval("document.activeElement.id"), "host");
    assert_eq!(p.eval("document.getElementById('host').shadowRoot.getElementById('in').matches(':focus')"), "true");
    assert_eq!(p.eval("document.getElementById('host').matches(':focus')"), "false");
    p.key(Key::Down, 40, Modifiers::default(), None);
    assert_eq!(p.app.cur_tab().scroll_y, 0., "preventDefault must cancel page scroll");
    assert_eq!(
        p.eval("log.join('|')"),
        "input:in:ArrowDown|host:host:ArrowDown"
    );
    // Без preventDefault (keyup) ретаргетинг тот же.
    p.eval("log.length = 0");
    p.key(Key::Char('x'), 88, Modifiers::default(), Some('x'));
    let log = p.eval("log.join('|')");
    assert!(log.contains("input:in:x"), "listener on input must see target === input: {log}");
    assert!(log.contains("host:host:x"), "listener on host must see target === host: {log}");
    assert_eq!(p.eval("document.getElementById('host').shadowRoot.getElementById('in').value"), "x");
}

/// 2. Отрисовка: выделение и каретка внутри shadow-input рисуются в границах input
///    и не рисуют focus-ring вокруг host.
#[test]
fn shadow_input_paints_selection_inside_input_and_no_host_ring() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0;background:#fff">
        <div id="host" style="display:block;width:240px;height:40px;margin:20px"><span>light</span></div>
        <script>
            const host = document.getElementById('host');
            const root = host.attachShadow({mode:'open'});
            root.innerHTML = '<style>input{display:block;width:200px;height:28px;font-size:18px}</style><input id="in" value="abcdef">';
        </script></body>"#,
    );
    let vp = p.vp();
    let num = |p: &mut Page, expr: &str| -> f32 {
        p.eval(expr).parse().unwrap()
    };
    let input_expr = "document.getElementById('host').shadowRoot.getElementById('in')";
    let left = num(&mut p, &format!("{input_expr}.getBoundingClientRect().left"));
    let top = num(&mut p, &format!("{input_expr}.getBoundingClientRect().top"));
    let width = num(&mut p, &format!("{input_expr}.getBoundingClientRect().width"));
    let height = num(&mut p, &format!("{input_expr}.getBoundingClientRect().height"));
    let input_box = (vp.x + left, vp.y + top, width, height);

    // Фокус на input и выделение 0..6, кадр с фокусом.
    p.eval(&format!(
        "{input_expr}.focus(); {input_expr}.setSelectionRange(0, 6)"
    ));
    assert_eq!(p.eval(&format!("{input_expr}.selectionEnd")), "6");
    let w = p.app.painter.width.max(1);
    let h = p.app.painter.height.max(1);
    let active = p.app.active_tab;
    let mut focused_frame = ferrum_render::Painter::new(w, h);
    {
        let app = &mut p.app;
        let vp_rect = app.chrome_layout.webpage_viewport;
        let (tabs, fonts) = (&mut app.tabs, &mut app.fonts);
        tabs[active].paint(&mut focused_frame, &mut *fonts, vp_rect, true);
    }
    // Кадр без фокуса.
    p.eval(&format!("{input_expr}.blur()"));
    let mut unfocused_frame = ferrum_render::Painter::new(w, h);
    {
        let app = &mut p.app;
        let vp_rect = app.chrome_layout.webpage_viewport;
        let (tabs, fonts) = (&mut app.tabs, &mut app.fonts);
        tabs[active].paint(&mut unfocused_frame, &mut *fonts, vp_rect, true);
    }

    let inside_input = |x: f32, y: f32| {
        x >= input_box.0 && x <= input_box.0 + input_box.2
            && y >= input_box.1 && y <= input_box.1 + input_box.3
    };
    // Вокруг самого input UA focus-ring рисуется на 1px наружу; вокруг host
    // (старое поведение с ретаргетированным фокусом) он был бы у его границ.
    let focus_band = |x: f32, y: f32| {
        x >= input_box.0 - 4.0 && x <= input_box.0 + input_box.2 + 4.0
            && y >= input_box.1 - 4.0 && y <= input_box.1 + input_box.3 + 4.0
    };
    let mut changed_in_input = 0usize;
    let mut changed_outside_band = 0usize;
    for (i, (a, b)) in unfocused_frame.pixels.iter().zip(&focused_frame.pixels).enumerate() {
        if a == b {
            continue;
        }
        let x = (i % w as usize) as f32;
        let y = (i / w as usize) as f32;
        if inside_input(x, y) {
            changed_in_input += 1;
        } else if !focus_band(x, y) {
            changed_outside_band += 1;
        }
    }
    assert!(
        changed_in_input > 10,
        "selection/caret must paint inside the shadow input (changed={changed_in_input})"
    );
    assert_eq!(
        changed_outside_band, 0,
        "focus ring must not be painted around the host or anywhere outside the input"
    );
}

/// 3. `:focus` / `:focus-within` / `:host(:focus)` и `delegatesFocus`.
#[test]
fn shadow_focus_selectors_and_delegates_focus() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="wrap" class="wrap"><div id="host"></div></div>
        <script>
            window.result = [];
            const wrap = document.getElementById('wrap');
            const host = document.getElementById('host');
            const root = host.attachShadow({mode:'open'});
            root.innerHTML = '<style>.wrap{display:block}:host(:focus){background:rgb(1, 2, 3)}</style><div id="inner" class="wrap"><input id="in"></div>';
            const input = root.querySelector('#in');
            result.push('initial:' + [input.matches(':focus'), host.matches(':focus'), root.querySelector('.wrap').matches(':focus-within'), wrap.matches(':focus-within')].join(','));
            input.focus();
            result.push('focused:' + [input.matches(':focus'), host.matches(':focus'), root.querySelector('.wrap').matches(':focus-within'), wrap.matches(':focus-within')].join(','));
            result.push('host-focus-before:' + host.matches(':focus'));
            input.blur();
            result.push('blurred:' + [input.matches(':focus'), host.matches(':focus'), root.querySelector('.wrap').matches(':focus-within'), wrap.matches(':focus-within')].join(','));
            window.result.join('|');
        </script></body>"#,
    );
    assert_eq!(
        p.eval("window.result.join('|')"),
        "initial:false,false,false,false|focused:true,false,true,true|host-focus-before:false|blurred:false,false,false,false"
    );

    // `:host(:focus)` не применяется к host при фокусе внутри (без delegatesFocus).
    p.eval("document.getElementById('host').shadowRoot.getElementById('in').focus()");
    assert_eq!(
        p.eval("getComputedStyle(document.getElementById('host')).backgroundColor"),
        "rgba(0, 0, 0, 0)"
    );

    // delegatesFocus: host.matches(':focus') === true, когда фокус внутри его shadow root.
    let mut d = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="host"></div>
        <script>
            const host = document.getElementById('host');
            const root = host.attachShadow({mode:'open', delegatesFocus:true});
            root.innerHTML = '<style>:host(:focus){background:rgb(4, 5, 6)}</style><input id="in">';
            root.getElementById('in').focus();
            window.del = host.matches(':focus') + ',' + root.getElementById('in').matches(':focus');
        </script></body>"#,
    );
    assert_eq!(d.eval("window.del"), "true,true");
    assert_eq!(
        d.eval("getComputedStyle(document.getElementById('host')).backgroundColor"),
        "rgb(4, 5, 6)"
    );
}

/// 4. Drag-выделение мышью внутри shadow-input меняет выделение.
#[test]
fn mouse_drag_inside_shadow_input_changes_selection() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="host"></div>
        <script>
            const host = document.getElementById('host');
            const root = host.attachShadow({mode:'open'});
            root.innerHTML = '<input id="in" value="abcdefgh" style="display:block;width:300px;height:24px;font-size:20px">';
        </script></body>"#,
    );
    let vp = p.vp();
    let rect = |p: &mut Page, name: &str| -> f32 {
        p.eval(&format!("document.getElementById('host').shadowRoot.getElementById('in').getBoundingClientRect().{name}"))
            .parse()
            .unwrap()
    };
    let (left, top, height) = (rect(&mut p, "left"), rect(&mut p, "top"), rect(&mut p, "height"));
    let y = vp.y + top + height * 0.5;
    let x0 = vp.x + left + 2.0;
    let x1 = vp.x + left + 120.0;
    p.mouse_down(x0, y);
    p.mouse_move(x1, y);
    p.mouse_up(x1, y);
    let range = p.eval("(() => { const i = document.getElementById('host').shadowRoot.getElementById('in'); return i.selectionStart + ':' + i.selectionEnd; })()");
    let parts: Vec<&str> = range.split(':').collect();
    assert_eq!(parts.len(), 2, "selection must be reported: {range}");
    let start: usize = parts[0].parse().unwrap();
    let end: usize = parts[1].parse().unwrap();
    assert_eq!(start, 0, "drag from the left edge anchors at offset 0: {range}");
    assert!((1..=8).contains(&end), "drag must select a non-empty range: {range}");
}

/// 5. Tab на `<input>` в shadow внутри высокого host прокручивает так, чтобы input был виден.
///    Input стоит в середине высокого host, поэтому прокрутка по границам host
///    (старое ретаргетированное поведение) оставила бы его за пределами вьюпорта.
#[test]
fn tab_to_shadow_input_scrolls_it_into_view() {
    let mut p = Page::new(
        r#"<!doctype html><body style="margin:0">
        <div id="before" tabindex="0" style="display:block;width:100px;height:20px">before</div>
        <div id="host" style="display:block"></div>
        <script>
            const host = document.getElementById('host');
            const root = host.attachShadow({mode:'open'});
            root.innerHTML = '<div style="display:block;height:900px"></div><input id="in" style="display:block;width:200px;height:30px"><div style="display:block;height:900px"></div>';
        </script></body>"#,
    );
    p.eval("document.getElementById('before').focus()");
    assert_eq!(p.eval("document.activeElement.id"), "before");
    p.key(Key::Tab, 9, Modifiers::default(), None);
    assert_eq!(p.eval("document.activeElement.id"), "host");
    let vp = p.vp();
    let top = p
        .eval("document.getElementById('host').shadowRoot.getElementById('in').getBoundingClientRect().top")
        .parse::<f32>()
        .unwrap();
    let bottom = p
        .eval("document.getElementById('host').shadowRoot.getElementById('in').getBoundingClientRect().bottom")
        .parse::<f32>()
        .unwrap();
    assert!(
        top >= 0.0 && bottom <= vp.height,
        "shadow input must be scrolled into the viewport: top={top}, bottom={bottom}, vp_height={}, scroll_y={}",
        vp.height,
        p.app.cur_tab().scroll_y
    );
    assert!(p.app.cur_tab().scroll_y > 0.0, "page must scroll to reveal the shadow input");
}
