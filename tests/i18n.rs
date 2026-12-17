//! End-to-end multilingual UI, RTL, HTTP Accept-Language, navigator.languages,
//! and scrollable 36-language picker integration tests.

use ferrum_browser::{
    app::BrowserApp,
    i18n::Language,
    pages::{generate_error_page, generate_view_source_page},
    ui::{BrowserCommand, ContextMenuAction, MenuPage},
};
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

struct Harness {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Harness {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        let mut h = Self { app, window };
        h.settle();
        h
    }

    fn settle(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "navigation did not settle (url={} loading={})",
                self.app.cur_tab().url,
                self.app.cur_tab().is_loading()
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

    fn eval(&mut self, script: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().expect("js runtime");
        let val = js.eval_script(script).expect("eval");
        let out = js.val_to_string(&val);
        self.app.tick(&mut self.window);
        out
    }

    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers) {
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
        if self.app.needs_redraw {
            self.app.render_and_present(&mut self.window);
        }
    }
}

#[test]
fn live_language_switch_updates_settings_start_rtl_http_and_navigator() {
    let mut h = Harness::open("about:settings");
    assert_eq!(h.app.storage.settings.language, Language::En);
    assert_eq!(h.app.cur_tab().title, Language::En.strings().settings);
    assert_eq!(
        h.app.window_title(),
        format!("{} — Ferrum Browser", Language::En.strings().settings)
    );
    assert_eq!(
        h.app.http.accept_language(),
        Language::En.accept_language_header()
    );
    {
        let doc = h.app.cur_tab().doc().unwrap();
        let html = doc.get_elements_by_tag_name(doc.root(), "html")[0];
        assert_eq!(doc.get_attribute(html, "lang").as_deref(), Some("en"));
        assert_eq!(doc.get_attribute(html, "dir").as_deref(), Some("ltr"));
    }

    // Switch live to Russian: about:settings reloads in Russian, Accept-Language updates.
    h.app.set_language(Language::Ru, &mut h.window);
    h.settle();
    assert_eq!(h.app.storage.settings.language, Language::Ru);
    assert_eq!(h.app.cur_tab().title, Language::Ru.strings().settings);
    assert_eq!(
        h.app.http.accept_language(),
        Language::Ru.accept_language_header()
    );
    {
        let doc = h.app.cur_tab().doc().unwrap();
        let html = doc.get_elements_by_tag_name(doc.root(), "html")[0];
        assert_eq!(doc.get_attribute(html, "lang").as_deref(), Some("ru"));
        assert_eq!(doc.get_attribute(html, "dir").as_deref(), Some("ltr"));
    }

    // Switch live to Arabic: about:settings switches to RTL (dir="rtl", lang="ar").
    h.app.set_language(Language::Ar, &mut h.window);
    h.settle();
    assert_eq!(
        h.app.http.accept_language(),
        Language::Ar.accept_language_header()
    );
    {
        let doc = h.app.cur_tab().doc().unwrap();
        let html = doc.get_elements_by_tag_name(doc.root(), "html")[0];
        assert_eq!(doc.get_attribute(html, "lang").as_deref(), Some("ar"));
        assert_eq!(doc.get_attribute(html, "dir").as_deref(), Some("rtl"));
    }

    // Open about:home and verify Yandex search placeholder adapts cleanly between En and Ru.
    h.app.set_language(Language::En, &mut h.window);
    h.settle();
    h.app.open_new_tab(
        ferrum_net::Url::parse("about:home").unwrap(),
        true,
    );
    h.settle();
    let placeholder = |h: &Harness| {
        let doc = h.app.cur_tab().doc().unwrap();
        let input = doc.get_element_by_id("term").unwrap();
        doc.get_attribute(input, "placeholder").unwrap()
    };
    assert_eq!(placeholder(&h), "Search DuckDuckGo");

    h.app.set_language(Language::Ru, &mut h.window);
    h.settle();
    assert_eq!(placeholder(&h), "Поиск в DuckDuckGo");

    // Verify Yandex localized brand + idiomatic Russian placeholder ("Поиск в Яндексе").
    h.app.storage.settings.search_template = "https://yandex.ru/search/?text={query}".to_owned();
    h.app.set_language(Language::En, &mut h.window);
    h.settle();
    assert_eq!(placeholder(&h), "Search Yandex");

    h.app.set_language(Language::Ru, &mut h.window);
    h.settle();
    assert_eq!(placeholder(&h), "Поиск в Яндексе");

    // Open a JS-enabled page and verify live navigator.language, navigator.languages, and Intl default.
    let encoded = ferrum_net::url::percent_encode_query(
        "<!doctype html><title>js-lang</title><body>ok</body>",
    )
    .replace('+', "%20");
    let data_url = format!("data:text/html;charset=utf-8,{encoded}");
    h.app
        .open_new_tab(ferrum_net::Url::parse(&data_url).unwrap(), true);
    h.settle();
    assert_eq!(h.eval("navigator.language"), "ru-RU");
    assert_eq!(h.eval("navigator.languages.join(',')"), "ru-RU,ru,en-US,en");
    assert!(
        h.eval("new Intl.DateTimeFormat().resolvedOptions().locale")
            .starts_with("ru"),
        "Intl default locale should track live Russian language"
    );

    h.app.set_language(Language::RoMd, &mut h.window);
    h.settle();
    assert_eq!(h.eval("navigator.language"), "ro-MD");
    assert_eq!(
        h.eval("navigator.languages.join(',')"),
        "ro-MD,ro,en-US,en"
    );
    assert_eq!(
        h.app.http.accept_language(),
        "ro-MD,ro;q=0.9,en-US;q=0.8,en;q=0.7"
    );
}

#[test]
fn language_menu_lists_all_36_languages_and_scrolls_with_keyboard_and_wheel() {
    let mut h = Harness::open("about:home");
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let none = Modifiers::default();

    // Open Preferences menu (Ctrl+,)
    h.key(Key::Char(','), 188, ctrl);
    assert_eq!(
        h.app.context_menu.as_ref().unwrap().page,
        Some(MenuPage::Preferences)
    );

    // Language entry lives at row index 5 (0=Main header, 1=Search, 2=Theme, 3=BookmarkBar, 4=JS).
    // Ctrl+, selects row 1, so 4 Down presses reach row 5.
    assert_eq!(h.app.context_menu.as_ref().unwrap().selected, Some(1));
    for _ in 0..4 {
        h.key(Key::Down, 40, none);
    }
    assert_eq!(h.app.context_menu.as_ref().unwrap().selected, Some(5));
    h.key(Key::Right, 39, none);

    let menu = h.app.context_menu.as_ref().unwrap();
    assert_eq!(menu.page, Some(MenuPage::Language));
    // Sticky header (1 item) + all 36 languages = 37 items.
    assert_eq!(menu.items.len(), 1 + Language::ALL.len());
    assert!(
        h.app.chrome_layout.context_menu_rows.len() < menu.items.len(),
        "36-language menu should scroll instead of overflowing the viewport"
    );
    assert_eq!(
        h.app.chrome_layout.context_menu_rows[0].1,
        ContextMenuAction::Browser(BrowserCommand::Show(MenuPage::Preferences))
    );
    let initial_first_lang = h.app.chrome_layout.context_menu_rows[1].1.clone();
    assert_eq!(
        initial_first_lang,
        ContextMenuAction::Browser(BrowserCommand::Language(Language::ALL[0]))
    );

    // Jump to bottom with End — scroll must advance so the last language is visible.
    h.key(Key::End, 35, none);
    let menu = h.app.context_menu.as_ref().unwrap();
    let last_idx = menu.items.len() - 1;
    assert_eq!(menu.selected, Some(last_idx));
    let expected_last_lang = match &menu.items[last_idx].1 {
        ContextMenuAction::Browser(BrowserCommand::Language(lang)) => *lang,
        other => panic!("expected Language action, got {other:?}"),
    };
    assert_eq!(expected_last_lang, *Language::ALL.last().unwrap());
    assert_eq!(
        h.app.chrome_layout.context_menu_rows[0].1,
        ContextMenuAction::Browser(BrowserCommand::Show(MenuPage::Preferences)),
        "header row must remain sticky when scrolled"
    );
    assert_ne!(
        h.app.chrome_layout.context_menu_rows[1].1,
        initial_first_lang,
        "End key must scroll 36-language menu"
    );
    assert_eq!(
        h.app.chrome_layout.context_menu_rows.last().unwrap().1,
        ContextMenuAction::Browser(BrowserCommand::Language(expected_last_lang))
    );

    // Wheel scroll up clears keyboard selection and stale hit-test rows before repaint,
    // so a click arriving before the next frame cannot activate a pre-scroll language.
    let (stale_rect, before_last_visible) = h
        .app
        .chrome_layout
        .context_menu_rows
        .last()
        .unwrap()
        .clone();
    let menu_x = menu.x + 20.0;
    let menu_y = menu.y + 40.0;
    h.app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: 120.0,
            x: menu_x,
            y: menu_y,
            modifiers: none,
        },
        &mut h.window,
    );
    assert!(
        h.app.context_menu.as_ref().unwrap().selected.is_none(),
        "wheel scroll must clear keyboard selection so mouse hover highlight works"
    );
    assert!(
        h.app.chrome_layout.context_menu_rows.is_empty(),
        "wheel scroll must invalidate stale pre-scroll menu hit targets before repaint"
    );
    // Clicking the stale pre-scroll row rect before repaint must NOT activate the old language.
    h.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: stale_rect.x + 8.0,
            y: stale_rect.y + 8.0,
            modifiers: none,
        },
        &mut h.window,
    );
    assert_eq!(
        h.app.storage.settings.language,
        Language::En,
        "stale pre-scroll click must not switch to the old bottom language"
    );
    assert!(h.app.context_menu.is_none());

    // Reopen Language menu, jump to End, verify keyboard scroll clears stale rows before repaint,
    // and verify wheel scroll + repaint moves visible rows upward.
    h.key(Key::Char(','), 188, ctrl);
    for _ in 0..4 {
        h.key(Key::Down, 40, none);
    }
    h.key(Key::Right, 39, none);
    assert!(!h.app.chrome_layout.context_menu_rows.is_empty());
    // Send PageDown via raw KeyDown (without render_and_present) to confirm stale rows are cleared.
    h.app.handle_event(
        WindowEvent::KeyDown {
            key: Key::End,
            code: "End".into(),
            key_code: 35,
            modifiers: none,
            repeat: false,
        },
        &mut h.window,
    );
    assert!(
        h.app.chrome_layout.context_menu_rows.is_empty(),
        "keyboard scroll must clear stale menu hit targets before repaint"
    );
    h.app.render_and_present(&mut h.window);
    assert_eq!(
        h.app.chrome_layout.context_menu_rows.last().unwrap().1,
        before_last_visible
    );

    h.app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: 120.0,
            x: menu_x,
            y: menu_y,
            modifiers: none,
        },
        &mut h.window,
    );
    h.app.render_and_present(&mut h.window);
    let after_last_visible = h.app.chrome_layout.context_menu_rows.last().unwrap().1.clone();
    assert_ne!(
        after_last_visible, before_last_visible,
        "wheel up must scroll menu up"
    );

    // Jump back to End and press Enter to switch to the last language;
    // selecting a language returns to Preferences with the Language row (5) selected.
    h.key(Key::End, 35, none);
    h.key(Key::Enter, 13, none);
    h.settle();
    assert_eq!(h.app.storage.settings.language, expected_last_lang);
    let menu = h.app.context_menu.as_ref().unwrap();
    assert_eq!(menu.page, Some(MenuPage::Preferences));
    assert_eq!(menu.selected, Some(5));

    // Re-entering Language auto-scrolls to keep the active (last) language visible,
    // and Left returns cleanly to Preferences row 5.
    h.key(Key::Right, 39, none);
    assert_eq!(
        h.app.context_menu.as_ref().unwrap().page,
        Some(MenuPage::Language)
    );
    assert!(
        h.app
            .chrome_layout
            .context_menu_rows
            .iter()
            .any(|(_, act)| *act
                == ContextMenuAction::Browser(BrowserCommand::Language(expected_last_lang))),
        "reopening Language menu must scroll to keep the active language visible"
    );
    h.key(Key::Left, 37, none);
    let menu = h.app.context_menu.as_ref().unwrap();
    assert_eq!(menu.page, Some(MenuPage::Preferences));
    assert_eq!(menu.selected, Some(5));
}

#[test]
fn error_and_view_source_pages_respect_language_and_rtl() {
    let ar_err = generate_error_page("https://example.com/", "timeout", true, Language::Ar);
    assert!(ar_err.contains(r#"<html lang="ar" dir="rtl">"#));
    assert!(ar_err.contains(Language::Ar.strings().error_page_retry));

    let ru_src = generate_view_source_page(
        "https://example.com/",
        "<h1>Hi</h1>",
        true,
        Language::Ru,
    );
    assert!(ru_src.contains(r#"<html lang="ru" dir="ltr">"#));
    assert!(ru_src.contains(Language::Ru.strings().view_source_label));
}

#[test]
fn rtl_text_input_maps_right_edge_click_to_logical_start_and_left_edge_to_end() {
    use ferrum_browser::ui::TextInput;
    use ferrum_render::FontSystem;

    let mut fonts = FontSystem::new();
    let mut input = TextInput::default();
    input.set_text("مرحبا");
    let width = fonts.measure_text(&input.text, "Segoe UI", 16.0, 400, false, 0.0);
    assert!(width > 10.0);

    // Clicking the right visual edge of an Arabic string puts the cursor at logical index 0.
    input.set_cursor_from_x(width, &mut fonts, "Segoe UI", 16.0, false);
    assert_eq!(input.cursor, 0, "right edge of RTL text must map to logical start 0");

    // Clicking the left visual edge puts the cursor at the logical end (5).
    input.set_cursor_from_x(0.0, &mut fonts, "Segoe UI", 16.0, false);
    assert_eq!(input.cursor, 5, "left edge of RTL text must map to logical end 5");

    // Also verify HTML <input dir="rtl"> text-control click hit-testing.
    let html = r#"<!doctype html><body style="margin:0"><input id="ar" dir="rtl" value="مرحبا" style="width:200px;height:32px;padding:0;border:0;font:16px Segoe UI"></body>"#;
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    let mut h = Harness::open(&format!("data:text/html;charset=utf-8,{encoded}"));
    let vp = h.app.chrome_layout.webpage_viewport;
    let click = |h: &mut Harness, local_x: f32| {
        let (x, y) = (vp.x + local_x, vp.y + 16.0);
        let modifiers = Modifiers::default();
        h.app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                modifiers,
            },
            &mut h.window,
        );
        h.app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                modifiers,
            },
            &mut h.window,
        );
        h.app.tick(&mut h.window);
    };
    // Right edge of dir="rtl" input -> logical offset 0; left edge -> logical offset 5.
    click(&mut h, 198.0);
    assert_eq!(
        h.eval("document.getElementById('ar').selectionStart"),
        "0",
        "right edge click on RTL <input> must place caret at logical start 0"
    );
    click(&mut h, 2.0);
    assert_eq!(
        h.eval("document.getElementById('ar').selectionStart"),
        "5",
        "left edge click on RTL <input> must place caret at logical end 5"
    );
}

#[test]
fn live_language_switch_propagates_to_existing_and_nested_workers() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");

    let server = std::thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (ctype, body) = match path {
                "/nested.js" => (
                    "application/javascript; charset=utf-8",
                    r#"
                    self.onmessage = () => {
                        self.postMessage([
                            navigator.language,
                            navigator.languages.join(','),
                            new Intl.DateTimeFormat().resolvedOptions().locale,
                            'i'.toLocaleUpperCase()
                        ].join('|'));
                    };
                    self.postMessage('nested-ready');
                    "#,
                ),
                "/worker.js" => (
                    "application/javascript; charset=utf-8",
                    r#"
                    const child = new Worker('/nested.js');
                    let pending = false;
                    child.onmessage = (e) => {
                        if (e.data === 'nested-ready') {
                            self.postMessage('ready');
                            return;
                        }
                        if (pending) {
                            pending = false;
                            const parentReport = [
                                navigator.language,
                                navigator.languages.join(','),
                                new Intl.DateTimeFormat().resolvedOptions().locale,
                                'i'.toLocaleUpperCase()
                            ].join('|');
                            self.postMessage(parentReport + '||' + e.data);
                        }
                    };
                    self.onmessage = () => {
                        pending = true;
                        child.postMessage('query');
                    };
                    "#,
                ),
                "/" => (
                    "text/html; charset=utf-8",
                    r#"<!doctype html><title>workers</title><script>
                    window.state = 'boot';
                    window.report = '';
                    window.w = new Worker('/worker.js');
                    window.w.onmessage = (e) => {
                        if (e.data === 'ready') { window.state = 'ready'; }
                        else { window.report = e.data; window.state = 'done'; }
                    };
                    </script>"#,
                ),
                _ => ("text/plain", ""),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let mut h = Harness::open(&format!("{origin}/"));

    // Wait until both the dedicated worker and its nested child worker are running (still in English).
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(6), "workers did not start");
        h.app.tick(&mut h.window);
        if h.eval("window.state") == "ready" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    // Switch live from English to Turkish AFTER both workers are already running.
    h.app.set_language(Language::Tr, &mut h.window);
    h.eval("window.state = 'querying'; window.w.postMessage('check');");

    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(6), "worker reply timed out");
        h.app.tick(&mut h.window);
        if h.eval("window.state") == "done" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let report = h.eval("window.report");
    let parts: Vec<&str> = report.split("||").collect();
    assert_eq!(parts.len(), 2, "unexpected worker report: {report}");
    for (label, entry) in [("parent worker", parts[0]), ("nested worker", parts[1])] {
        let fields: Vec<&str> = entry.split('|').collect();
        assert_eq!(fields[0], "tr-TR", "{label} navigator.language: {entry}");
        assert_eq!(
            fields[1], "tr-TR,tr,en-US,en",
            "{label} navigator.languages: {entry}"
        );
        assert!(
            fields[2].starts_with("tr"),
            "{label} Intl default locale must update to Turkish: {entry}"
        );
        assert_eq!(
            fields[3], "İ",
            "{label} toLocaleUpperCase() must use Turkish dotted İ: {entry}"
        );
    }

    h.app.shutdown();
    let _ = server.join();
}
