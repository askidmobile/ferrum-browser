// Shared scenarios for thread and process renderers. No real profile.
use ferrum_browser::{app::BrowserApp, ui::ActiveFocus};
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

struct Desktop {
    app: BrowserApp,
    window: PlatformWindow,
}
fn data(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}
impl Desktop {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 820,
            height: 620,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated_desktop(820, 620, Some(url));
        let mut desktop = Self { app, window };
        desktop.app.render_and_present(&mut desktop.window);
        desktop
    }
    fn pump(&mut self) {
        self.app.tick(&mut self.window);
        if self.app.needs_redraw {
            self.app.render_and_present(&mut self.window);
        }
    }
    #[track_caller]
    fn until(&mut self, ready: impl Fn(&BrowserApp) -> bool) {
        let start = Instant::now();
        loop {
            self.pump();
            if ready(&self.app) {
                return;
            }
            let t = self.app.cur_tab();
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timeout title {} loading {} generation {} active {} fullscreen {}",
                t.title,
                t.is_loading(),
                t.nav_generation,
                self.app.active_tab,
                self.app.is_fullscreen()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn event(&mut self, event: WindowEvent) {
        self.app.handle_event(event, &mut self.window)
    }
    fn key(&mut self, key: Key, ctrl: bool) {
        let modifiers = Modifiers {
            ctrl,
            ..Default::default()
        };
        let code = match key {
            Key::Char(c) => format!("Key{}", c.to_ascii_uppercase()),
            _ => format!("{key:?}"),
        };
        let key_code = match key {
            Key::Char(c) => c.to_ascii_uppercase() as u32,
            Key::Enter => 13,
            Key::Tab => 9,
            Key::Escape => 27,
            _ => 0,
        };
        self.event(WindowEvent::KeyDown {
            key,
            code: code.clone(),
            key_code,
            modifiers,
            repeat: false,
        });
        if !ctrl && let Key::Char(ch) = key {
            self.event(WindowEvent::CharInput(ch));
        }
        self.event(WindowEvent::KeyUp {
            key,
            code,
            key_code,
            modifiers,
        });
    }
    fn navigate(&mut self, url: &str) {
        self.key(Key::Char('l'), true);
        self.app.omnibox.set_text(url);
        self.key(Key::Enter, false);
    }
    fn click(&mut self, x: f32, y: f32) {
        let modifiers = Modifiers::default();
        let button = MouseButton::Left;
        let vp = self.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + x, vp.y + y);
        self.event(WindowEvent::MouseMove { x, y, modifiers });
        self.event(WindowEvent::MouseDown {
            button,
            x,
            y,
            modifiers,
        });
        self.event(WindowEvent::MouseUp {
            button,
            x,
            y,
            modifiers,
        });
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn internal_settings_button_opens_only_the_native_menu() {
    let mut d = Desktop::open("about:settings");
    let menu_open = |app: &BrowserApp| {
        app.context_menu.as_ref().and_then(|menu| menu.page)
            == Some(ferrum_browser::ui::MenuPage::Preferences)
    };
    d.until(|a| a.cur_tab().title == "Настройки" && !a.cur_tab().is_loading());
    assert!(d.app.context_menu.is_none());
    let generation = d.app.cur_tab().nav_generation;
    let dark = d.app.storage.settings.dark_mode;
    d.click(80., 222.);
    d.until(menu_open);
    assert_eq!(d.app.cur_tab().nav_generation, generation);
    assert_eq!(d.app.storage.settings.dark_mode, dark);
    d.key(Key::Escape, false);
    d.until(|a| a.context_menu.is_none());
    d.key(Key::Enter, false);
    d.until(menu_open);
    d.key(Key::Escape, false);

    d.navigate(&data(r#"<title>other</title><body style="margin:0">
        <button id="edit-preferences" style="width:200px;height:100px"
        onclick="document.title='clicked'">open</button>"#));
    d.until(|a| a.cur_tab().title == "other" && !a.cur_tab().is_loading());
    d.click(60., 35.);
    d.until(|a| a.cur_tab().title == "clicked");
    assert!(d.app.context_menu.is_none());
}

fn page_context_menu_is_cancelable_and_bound_to_one_gesture() {
    use ferrum_browser::ui::ContextMenuAction;
    let mut d = Desktop::open(&data(r#"<!doctype html><title>loading</title><body style="margin:0">
      <div id="pad" style="position:absolute;left:40px;top:50px;width:180px;height:100px;background:red"></div>
      <a id="link" href="https://example.test/target"
         style="position:absolute;left:260px;top:50px;width:150px;height:100px;display:block">link</a>
      <script>
        var events=[], menus=0;
        for (const type of ['pointerdown','mousedown','pointerup','mouseup']) {
          document.addEventListener(type, e => events.push(e.type+':'+e.button+':'+e.buttons));
        }
        document.addEventListener('contextmenu', e => {
          if (!e.isTrusted) { document.title='synthetic'; return; }
          if (e.target.id==='pad') {
            e.preventDefault();
            document.title=[events.join('/'),e.clientX,e.clientY,e.offsetX,e.offsetY,
              e.button,e.buttons,e.ctrlKey,e.shiftKey,e.altKey,e.pointerType,
              e.cancelable,e.defaultPrevented,navigator.userActivation.isActive].join(',');
          } else {
            document.title='native'+(++menus);
          }
          events.length=0;
        });
        document.addEventListener('click', e => {document.title='left:'+events.join('/');events.length=0});
        document.getElementById('pad').dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}));
      </script>"#));
    d.until(|a| !a.cur_tab().is_loading() && a.cur_tab().title == "synthetic");
    assert!(d.app.context_menu.is_none());
    let vp = d.app.chrome_layout.webpage_viewport;
    let right = |d: &mut Desktop, local_x: f32| {
        let (x, y) = (vp.x + local_x, vp.y + 75.);
        let button = MouseButton::Right;
        let modifiers = Modifiers { shift: true, ctrl: true, alt: true, ..Default::default() };
        d.event(WindowEvent::MouseDown { button, x: x - 2., y, modifiers });
        assert!(d.app.context_menu.is_none());
        d.event(WindowEvent::MouseUp { button, x, y, modifiers });
        // The UI never blocks waiting for script execution or a frame.
        assert!(d.app.context_menu.is_none());
    };
    right(&mut d, 80.);
    d.until(|a| a.cur_tab().title != "synthetic");
    assert_eq!(
        d.app.cur_tab().title,
        "pointerdown:2:2/mousedown:2:2/pointerup:2:0/mouseup:2:0,80,75,40,25,2,0,true,true,true,mouse,true,true,false"
    );
    assert!(d.app.context_menu.is_none());

    // No preceding MouseMove. The release hit must supply the right link.
    right(&mut d, 285.);
    d.until(|a| a.context_menu.is_some() && a.cur_tab().title == "native1");
    let menu = d.app.context_menu.as_ref().unwrap();
    assert_eq!((menu.x, menu.y), (vp.x + 285., vp.y + 75.));
    assert!(menu.items.iter().any(|(_, act)| {
        matches!(act, ContextMenuAction::OpenLinkNewTab(link) if link == "https://example.test/target")
    }));
    assert!(menu.items.iter().any(|(_, act)| matches!(act, ContextMenuAction::InspectElement(Some(_)))));

    // Dismissing a native menu consumes both halves of the click.
    d.click(80., 75.);
    assert!(d.app.context_menu.is_none());
    d.click(80., 75.);
    d.until(|a| a.cur_tab().title.starts_with("left:"));
    assert_eq!(d.app.cur_tab().title, "left:pointerdown:0:1/mousedown:0:1/pointerup:0:0/mouseup:0:0");

    // Cancel while the renderer's decision is still outstanding.
    right(&mut d, 285.);
    d.key(Key::Escape, false);
    d.until(|a| a.cur_tab().title == "native2");
    assert!(d.app.context_menu.is_none());
    right(&mut d, 285.);
    d.event(WindowEvent::MouseMove { x: vp.x+300., y: vp.y+75., modifiers: Modifiers::default() });
    d.until(|a| a.cur_tab().title == "native3");
    assert!(d.app.context_menu.is_none());
    right(&mut d, 285.);
    d.until(|a| a.context_menu.is_some() && a.cur_tab().title == "native4");
    let row = d.app.chrome_layout.context_menu_rows.iter().find_map(|(rect, action)| {
        matches!(action, ContextMenuAction::InspectElement(_)).then_some(*rect)
    }).unwrap();
    d.click(row.x - vp.x + 8., row.y - vp.y + 8.);
    assert!(d.app.show_devtools && d.app.context_menu.is_none());
    d.click(80., 75.);
    d.until(|a| a.cur_tab().title.starts_with("left:"));
    assert_eq!(d.app.cur_tab().title, "left:pointerdown:0:1/mousedown:0:1/pointerup:0:0/mouseup:0:0");

    right(&mut d, 285.);
    d.app.open_new_tab(ferrum_net::Url::parse("about:blank").unwrap(), true);
    d.until(|a| a.active_tab == 1 && !a.cur_tab().is_loading());
    assert!(d.app.context_menu.is_none());
    d.key(Key::Tab, true);
    d.until(|a| a.active_tab == 0 && a.cur_tab().title == "native5");
    assert!(d.app.context_menu.is_none());
    right(&mut d, 285.);
    d.navigate(&data("<title>replacement</title>"));
    d.until(|a| a.cur_tab().title == "replacement" && !a.cur_tab().is_loading());
    assert!(d.app.context_menu.is_none());
}

fn slow_page() -> String {
    let (url, _server) = common::server(2, |request| {
        if request.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "", "");
        }
        common::response(
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"
        <!doctype html><title>gated</title><body><script>
        localStorage.running='yes';
        while (localStorage.gate!=='go') {}
        localStorage.done='yes';
        document.title='released';
        </script>"#,
        )
    });
    url
}

fn window_and_second_tab_progress_while_first_script_is_running() {
    let url = slow_page();
    let mut d = Desktop::open(&url);
    d.until(|app| {
        app.storage
            .origin_storage
            .snapshot(&url)
            .contains_key("running")
    });
    let start = Instant::now();
    d.key(Key::Char('t'), true);
    assert_eq!(d.app.active_tab, 1);
    assert_eq!(d.app.focus, ActiveFocus::Omnibox);
    eprintln!("Ctrl+T to new omnibox {:?}", start.elapsed());
    d.until(|app| !app.cur_tab().is_loading() && app.cur_tab().nav_generation > 0);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "window waited for the first thread"
    );
    assert!(
        !d.app
            .storage
            .origin_storage
            .snapshot(&url)
            .contains_key("done")
    );
    d.app
        .storage
        .origin_storage
        .replace(&url, [("gate".into(), "go".into())].into());
    d.until(|app| app.tabs[0].title == "released");
    d.key(Key::Tab, true);
    assert_eq!(d.app.active_tab, 0);
    d.until(|app| app.cur_tab().title == "released" && !app.cur_tab().is_loading());
    assert_eq!(d.app.storage.origin_storage.snapshot(&url)["done"], "yes");
}

fn navigation_interrupts_a_script_and_prevents_old_status_or_pixels() {
    let url = slow_page();
    let mut d = Desktop::open(&url);
    d.until(|app| {
        app.storage
            .origin_storage
            .snapshot(&url)
            .contains_key("running")
    });
    let start = Instant::now();
    d.navigate(&data(
        "<title>next</title><body style='background:#127b41'>ok",
    ));
    d.until(|a| a.cur_tab().title == "next" && a.painter.pixels[400 * 820 + 400] == 0xff127b41);
    eprintln!("Navigation interrupt to new frame {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(d.app.cur_tab().url.scheme, "data");
    assert!(!d.app.cur_tab().has_verified_connection());
    assert!(
        !d.app
            .storage
            .origin_storage
            .snapshot(&url)
            .contains_key("done")
    );
    for _ in 0..5 {
        d.pump();
    }
    assert_eq!(d.app.cur_tab().title, "next");
}

fn frames_pixels_input_scrolling_and_navigation_are_in_order() {
    let mut d = Desktop::open(&data(
        r#"<title>form</title>
        <body style="margin:0;background:#2f6061;height:2200px">
        <input style="width:200px;height:50px" oninput="document.title='query-'+this.value">"#,
    ));
    d.until(|a| a.cur_tab().title == "form" && a.painter.pixels[420 * 820 + 400] == 0xff2f6061);
    d.click(48., 20.);
    d.until(|app| app.cur_tab().interaction.focused.is_some());
    for ch in "rust".chars() {
        d.key(Key::Char(ch), false);
    }
    d.until(|a| a.cur_tab().title == "query-rust");
    d.event(WindowEvent::MouseWheel {
        delta_x: 0.,
        delta_y: -2.,
        x: 250.,
        y: 310.,
        modifiers: Modifiers::default(),
    });
    d.until(|a| a.cur_tab().scroll_y > 0.);
    d.navigate("about:settings");
    d.until(|a| a.cur_tab().can_go_back() && !a.cur_tab().is_loading());
    d.app.tabs[0].go_back(&mut d.app.storage);
    d.until(|a| {
        a.cur_tab().can_go_forward()
            && a.cur_tab().url.scheme == "data"
            && !a.cur_tab().is_loading()
    });
}

fn trusted_fullscreen_ui_exits_and_cannot_reenter_from_a_stale_frame() {
    let mut d = Desktop::open(&data(
        r#"<title>stage</title><body style="margin:0">
        <button style="width:300px;height:100px" onclick="this.requestFullscreen()">show</button>"#,
    ));
    d.until(|a| a.cur_tab().title == "stage" && !a.cur_tab().is_loading());
    d.click(60., 45.);
    d.until(|a| a.is_fullscreen());
    d.key(Key::Escape, false);
    assert!(!d.app.is_fullscreen());
    for _ in 0..20 {
        d.pump();
        std::thread::sleep(Duration::from_millis(2));
        assert!(!d.app.is_fullscreen());
    }
}

fn tab_frame_matches_the_local_renderer_and_cannot_cover_window_chrome() {
    let url = data(
        r#"<!doctype html><title>paint</title><style>
    html,body{margin:0;background:#fdf8f2}
    div{height:170px;background:linear-gradient(110deg,#00442e,#58caca);border-radius:27px;color:white;font-size:28px;padding:22px}
    b{display:block;width:100px;border-radius:14px;background:#e23945;border:3px solid #662299}
    </style><div>Проверка Ferrum<b>42</b></div>"#,
    );
    let mut d = Desktop::open(&url);
    d.until(|a| a.cur_tab().title == "paint" && !a.cur_tab().is_loading());
    let mut local = BrowserApp::new_isolated(820, 620, Some(&url));
    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 820,
        height: 620,
        ..Default::default()
    });
    let start = Instant::now();
    while local.cur_tab().is_loading() {
        assert!(start.elapsed() < Duration::from_secs(5));
        local.tick(&mut window);
        std::thread::yield_now();
    }
    local.render_and_present(&mut window);
    let vp = d.app.chrome_layout.webpage_viewport;
    assert_eq!(vp, local.chrome_layout.webpage_viewport);
    let mut different = 0;
    for y in vp.y as usize..(vp.y + vp.height) as usize {
        let range = 820 * y + vp.x as usize..820 * y + (vp.x + vp.width) as usize;
        different += local.painter.pixels[range.clone()]
            .iter()
            .zip(&d.app.painter.pixels[range])
            .filter(|(a, b)| a != b)
            .count();
    }
    assert_eq!(
        different, 0,
        "page surface changed when transferred to window"
    );
}

fn a_newer_navigation_wins_over_queued_frames_and_slow_scripts() {
    let mut d = Desktop::open("about:home");
    for i in 1..=12 {
        let url = data(&format!(
            "<title>stage-{i}</title><body style='background:#244561'>stage {i}"
        ));
        d.navigate(&url);
        if i % 2 == 0 {
            d.pump();
        }
    }
    d.navigate(&data(
        "<title>final</title><body style='background:#409631'>finished",
    ));
    d.until(|a| a.cur_tab().title == "final" && a.painter.pixels[340 * 820 + 230] == 0xff409631);
    for _ in 0..10 {
        d.pump();
        assert_eq!(d.app.cur_tab().title, "final");
        assert_eq!(d.app.painter.pixels[340 * 820 + 230], 0xff409631);
    }
}

fn closing_the_console_returns_keyboard_focus_to_the_page() {
    let mut d = Desktop::open(&data(
        "<title>input</title><input autofocus oninput='document.title=this.value'>",
    ));
    d.until(|app| app.cur_tab().interaction.focused.is_some());
    d.key(Key::F12, false);
    d.pump();
    let panel = d.app.chrome_layout.devtools_tab_btns[1];
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    let (x, y) = (panel.x + 10., panel.y + 10.);
    d.event(WindowEvent::MouseDown {
        button,
        x,
        y,
        modifiers,
    });
    d.event(WindowEvent::MouseUp {
        button,
        x,
        y,
        modifiers,
    });
    assert_eq!(d.app.focus, ActiveFocus::ConsoleRepl);
    d.key(Key::F12, false);
    assert_eq!(d.app.focus, ActiveFocus::Page);
    d.key(Key::Char('f'), false);
    d.until(|app| app.cur_tab().title == "f");
    assert!(d.app.repl_input.text.is_empty());
}

fn hidden_tabs_suspend_animation_frames_and_restore_focus_in_order() {
    let url = data(
        r#"
        <title>start</title>
        <script>
        let seen=[];
        function report(s){seen.push(s);document.title=seen.join(',');}
        report(document.visibilityState);
        document.addEventListener('visibilitychange',e=>{
            report([document.hidden,document.hasFocus(),e.target===document,e.bubbles,e.isTrusted].join('/'));
            if(document.hidden) requestAnimationFrame(()=>report("frame"));
        });
        window.addEventListener('blur',()=>report('blur'));
        window.addEventListener('focus',()=>report('focus'));
        </script>
    "#,
    );
    let mut d = Desktop::open(&url);
    d.until(|app| app.cur_tab().title == "visible");
    d.key(Key::Char('t'), true);
    d.until(|app| app.tabs[0].title.ends_with("blur"));
    for _ in 0..10 {
        d.pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    let hidden = "visible,true/false/true/true/true,blur";
    assert_eq!(d.app.tabs[0].title, hidden);
    d.key(Key::Tab, true);
    d.until(|app| app.cur_tab().title.ends_with("frame"));
    assert_eq!(
        d.app.cur_tab().title,
        format!("{hidden},false/true/true/true/true,focus,frame")
    );
    d.event(WindowEvent::FocusChanged(false));
    d.until(|app| app.cur_tab().title.ends_with("frame,blur"));
    d.event(WindowEvent::FocusChanged(true));
    d.until(|app| app.cur_tab().title.ends_with("frame,blur,focus"));
    d.event(WindowEvent::VisibilityChanged(false));
    d.until(|app| {
        app.cur_tab()
            .title
            .ends_with("true/false/true/true/true,blur")
    });
    d.event(WindowEvent::VisibilityChanged(true));
    d.until(|app| {
        app.cur_tab()
            .title
            .ends_with("false/true/true/true/true,focus,frame")
    });
}
