//! Runs with the same early child dispatch and GUI subsystem as the
//! Windows binary. Each worker is an actual AppContainer process.
#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
mod common;
#[cfg(windows)]
include!("common/desktop.rs");

#[cfg(not(windows))]
fn main() {}
#[cfg(windows)]
fn main() {
    ferrum_browser::tab::initialize_desktop();
    assert!(ferrum_platform::sandbox::verify_worker().is_err());
    macro_rules! run {
        ($name:ident) => {{
            let started = Instant::now();
            eprint!("test {} ... ", stringify!($name));
            $name();
            eprintln!("ok in {:?}", started.elapsed());
        }};
    }
    run!(fetch_headers_and_body_cross_the_renderer_boundary_in_order);
    run!(page_context_menu_is_cancelable_and_bound_to_one_gesture);
    run!(internal_settings_button_opens_only_the_native_menu);
    run!(encoded_media_counters_follow_the_renderer_lifetime);
    run!(indexed_db_survives_renderer_replacement_and_worker_startup);
    run!(data_panel_keeps_another_site_and_active_session_intact);
    run!(windows_child_processes_are_distinct_and_reload_after_exit);
    run!(closing_tabs_during_startup_and_shutdown_releases_renderers);
    run!(worker_in_document_sandbox_and_isolation_headers_reset_on_navigation);
    run!(form_redirect_and_history_use_separate_processes_and_preserve_document_state);
    run!(window_and_second_tab_progress_while_first_script_is_running);
    run!(navigation_interrupts_a_script_and_prevents_old_status_or_pixels);
    run!(frames_pixels_input_scrolling_and_navigation_are_in_order);
    run!(trusted_fullscreen_ui_exits_and_cannot_reenter_from_a_stale_frame);
    run!(tab_frame_matches_the_local_renderer_and_cannot_cover_window_chrome);
    run!(a_newer_navigation_wins_over_queued_frames_and_slow_scripts);
    run!(closing_the_console_returns_keyboard_focus_to_the_page);
    run!(hidden_tabs_suspend_animation_frames_and_restore_focus_in_order);
    run!(gui_controls_and_same_document_actions_do_not_interrupt_running_modules);
    run!(stop_loading_aborts_running_module_and_clears_loading_state_cleanly);
    run!(reduced_motion_ipc_and_scroll_animations_work_across_renderer);
}

#[cfg(windows)]
fn windows_child_processes_are_distinct_and_reload_after_exit() {
    let mut d = Desktop::open(&data("<title>first</title>"));
    d.until(|a| a.cur_tab().title == "first");
    let pid = d.app.cur_tab().renderer_pid().unwrap();
    assert_ne!(pid, std::process::id());
    d.key(Key::Char('t'), true);
    d.until(|a| a.cur_tab().nav_generation > 0 && !a.cur_tab().is_loading());
    let other = d.app.cur_tab().renderer_pid().unwrap();
    assert_ne!(pid, other);
    assert!(d.app.tabs[0].terminate_renderer());
    d.until(|a| a.tabs[0].title.contains("stopped"));
    assert_eq!(d.app.cur_tab().renderer_pid(), Some(other));
    d.key(Key::Tab, true);
    let view = d.app.chrome_layout.webpage_viewport;
    d.click((view.width - 430.) * 0.5 + 63., view.height * 0.5 + 35.);
    d.until(|a| a.cur_tab().title == "first");
    assert_ne!(d.app.cur_tab().renderer_pid().unwrap(), pid);
}

#[cfg(windows)]
fn closing_tabs_during_startup_and_shutdown_releases_renderers() {
    let mut d = Desktop::open(&data("<title>open</title>"));
    d.until(|a| a.cur_tab().title == "open");
    let pid = d.app.cur_tab().renderer_pid().unwrap();
    let url = ferrum_net::Url::parse(&data("<title>close</title>")).unwrap();
    for _ in 0..6 {
        d.app.open_new_tab(url.clone(), false);
    }
    d.until(|a| a.tabs.iter().skip(1).any(|t| t.renderer_pid().is_some()));
    for i in (1..d.app.tabs.len()).rev() {
        d.app.close_tab(i);
    }
    assert_eq!(d.app.cur_tab().renderer_pid(), Some(pid));
    d.app.shutdown();
    assert!(d.app.cur_tab().renderer_pid().is_none());
    assert!(d.app.should_quit);
}

#[cfg(windows)]
fn form_redirect_and_history_use_separate_processes_and_preserve_document_state() {
    const PAGE: &str = "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n";
    let (second, forms) = common::server(3, |request| {
        if request.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        if request.starts_with("POST /form ") {
            assert!(request.ends_with("q=rust+browser"), "{request:?}");
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("content-type: application/x-www-form-urlencoded")
            );
            return common::response(
                "303 See Other",
                "Location: /landing\r\nSet-Cookie: proof=server; Path=/; HttpOnly\r\n",
                "",
            );
        }
        assert!(request.starts_with("GET /landing "));
        assert!(request.contains("proof=server"));
        common::response(
            "200 OK",
            PAGE,
            r#"<title>landing</title><script>
            if (!history.state && !localStorage.secret && !sessionStorage.secret && !document.cookie.includes('proof')) {
                localStorage.secret='second';
                sessionStorage.secret='second';
                document.title = 'separate';
            }
        </script>"#,
        )
    });
    let target = second.clone();
    let (first, pages) = common::server(4, move |request| {
        if request.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        assert!(request.starts_with("GET / "));
        common::response("200 OK", PAGE, &r#"<!doctype html><title>page</title><body style="margin:0">
            <form method="post" action="{endpoint}/form">
                <input type="hidden" name="q" value="rust browser">
                <button type="submit" style="width:240px;height:72px">Send</button>
            </form>
            <script>
                if (!location.hash) {
                    history.replaceState({n:1},'',location.href);
                    history.pushState({n:2},'','#state');
                    localStorage.secret = 'local';
                    sessionStorage.secret = 'session';
                    document.title = 'first';
                } else {
                    document.title = [history.state.n,localStorage.secret,sessionStorage.secret,history.length].join('/');
                }
                addEventListener('popstate',e=>document.title='pop'+e.state.n);
            </script>"#.replace("{endpoint}",&target))
    });
    let mut d = Desktop::open(&first);
    d.until(|a| {
        a.cur_tab().title == "first" && a.cur_tab().can_go_back() && !a.cur_tab().is_loading()
    });
    let pid = d.app.cur_tab().renderer_pid().unwrap();
    d.click(80., 32.);
    d.until(|a| a.cur_tab().title == "separate" && !a.cur_tab().is_loading());
    let next = d.app.cur_tab().renderer_pid().unwrap();
    assert_ne!(pid, next);
    assert_eq!(d.app.cur_tab().url.to_string(), format!("{second}/landing"));
    d.app.tabs[0].go_back(&mut d.app.storage);
    d.until(|a| a.cur_tab().title == "2/local/session/3" && !a.cur_tab().is_loading());
    let restored = d.app.cur_tab().renderer_pid().unwrap();
    assert_ne!(restored, pid);
    assert_ne!(restored, next);
    assert!(d.app.cur_tab().can_go_forward());
    d.app.tabs[0].go_back(&mut d.app.storage);
    d.until(|a| a.cur_tab().title == "pop1" && !a.cur_tab().can_go_back());
    assert_eq!(d.app.cur_tab().renderer_pid(), Some(restored));
    d.app.tabs[0].go_forward(&mut d.app.storage);
    d.until(|a| a.cur_tab().title == "pop2");
    assert_eq!(d.app.cur_tab().renderer_pid(), Some(restored));
    pages.join().unwrap();
    forms.join().unwrap();
}

#[cfg(windows)]
fn worker_in_document_sandbox_and_isolation_headers_reset_on_navigation() {
    let (base, srv) = common::server(7, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        if req.starts_with("GET /pool.js ") {
            return common::response(
                "200 OK",
                "Content-Type: text/javascript\r\nCross-Origin-Embedder-Policy: require-corp\r\n",
                "onmessage=e=>{let v=new Int32Array(e.data);Atomics.add(v,0,1);postMessage([crossOriginIsolated,typeof document].join('-'));close()}",
            );
        }
        let html = "<!doctype html><title>checking</title><script>
            if (crossOriginIsolated) {
                let buf=new SharedArrayBuffer(4), a=new Int32Array(buf);
                let w=new Worker('/pool.js');
                w.onerror=e=>document.title='worker error '+e.message;
                w.onmessage=e=>document.title=e.data+'-'+Atomics.load(a,0);
                w.postMessage(buf);
            } else document.title=location.pathname+'-'+typeof SharedArrayBuffer;
            </script>";
        let headers = if req.starts_with("GET /test ") {
            "Cross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\n"
        } else if req.starts_with("GET /denied ") {
            "Cross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nPermissions-Policy: cross-origin-isolated=()\r\n"
        } else {
            "Cross-Origin-Opener-Policy-Report-Only: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\n"
        };
        common::response(
            "200 OK",
            &format!("{headers}Content-Type: text/html\r\nCache-Control: no-store\r\n"),
            html,
        )
    });
    let mut d = Desktop::open(&format!("{base}/test"));
    d.until(|a| a.cur_tab().title == "true-undefined-1" && !a.cur_tab().is_loading());
    for path in ["denied", "report"] {
        d.navigate(&format!("{base}/{path}"));
        d.until(|a| a.cur_tab().title == format!("/{path}-undefined") && !a.cur_tab().is_loading());
    }
    srv.join().unwrap();
}

#[cfg(windows)]
fn indexed_db_survives_renderer_replacement_and_worker_startup() {
    let (base, srv) = common::server(5, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        if req.starts_with("GET /job.js ") {
            return common::response(
                "200 OK",
                "Content-Type: text/javascript\r\n",
                r#"
                const op=indexedDB.open('db');
                op.onupgradeneeded=()=>postMessage('missing');
                op.onerror=()=>postMessage('failure');
                op.onsuccess=()=>{
                    const get=op.result.transaction('items').objectStore('items').get('sku');
                    get.onsuccess=()=>{postMessage('got-'+get.result.info[2]);op.result.close();close()};
                };
            "#,
            );
        }
        let html = if req.starts_with("GET /create ") {
            r#"<title>writing</title><script>
                const r=indexedDB.open('db',2);
                r.onupgradeneeded=()=>r.result.createObjectStore('items').put({info:new Uint8Array([2,4,6])},'sku');
                r.onsuccess=()=>document.title='written';
                r.onerror=()=>document.title=r.error.name;
            </script>"#
        } else {
            r#"<title>reading</title><script>
                const w=new Worker('/job.js');
                w.onmessage=e=>document.title=e.data;
                w.onerror=e=>document.title='failed '+e.message;
            </script>"#
        };
        common::response(
            "200 OK",
            "Content-Type: text/html\r\nCache-Control: no-store\r\n",
            html,
        )
    });
    let mut d = Desktop::open(&format!("{base}/create"));
    d.until(|a| a.cur_tab().title == "written" && !a.cur_tab().is_loading());
    let pid = d.app.cur_tab().renderer_pid().unwrap();
    let scope = ferrum_net::SiteDataScope::site(&d.app.cur_tab().url).unwrap();
    assert!(d.app.storage.origin_storage.indexed_bytes(&scope) > 0);
    d.navigate(&format!("{base}/read"));
    d.until(|a| a.cur_tab().title == "got-6" && !a.cur_tab().is_loading());
    assert_ne!(d.app.cur_tab().renderer_pid(), Some(pid));
    srv.join().unwrap();
}

#[cfg(windows)]
fn data_panel_keeps_another_site_and_active_session_intact() {
    let (site, server) = common::server(2, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        common::response(
            "200 OK",
            "Content-Type: text/html\r\nCache-Control: max-age=600\r\n",
            r#"<title>initial</title><script>
                sessionStorage.keep="tab";
                localStorage.saved="profile";
                document.cookie="cart=one; Path=/";
                const db=indexedDB.open("cart");
db.onupgradeneeded=()=>db.result.createObjectStore("items").add({name:"tea"},1);
db.onsuccess=()=>document.title="ready";
                let timer=setInterval(()=>{
                    if(localStorage.saved===undefined && document.cookie===""){
                        clearInterval(timer);
                        indexedDB.databases().then(list=>document.title=(list.length?"stale-":"cleared-")+sessionStorage.keep);
                    }
                },40);
            </script>"#,
        )
    });
    let mut d = Desktop::open(&site);
    d.until(|a| a.cur_tab().title == "ready" && !a.cur_tab().is_loading());
    server.join().unwrap();
    let other = ferrum_net::Url::parse("https://different.test/").unwrap();
    let scope = ferrum_net::SiteDataScope::site(&d.app.cur_tab().url).unwrap();
    d.app
        .storage
        .origin_storage
        .replace(&other.origin(), [("k".into(), "ok".into())].into());
    assert!(d.app.http.cookies.store_from_header(&other, "cart=other"));
    assert_eq!(d.app.http.cookies.count_scope(&scope), 1);
    assert!(d.app.http.cache.scope_bytes(&scope).0 > 0);
    fn press(
        d: &mut Desktop,
        button: fn(&ferrum_browser::ui::ChromeLayout) -> ferrum_layout::Rect,
    ) {
        let r = button(&d.app.chrome_layout);
        assert!(r.width > 0.);
        let vp = d.app.chrome_layout.webpage_viewport;
        d.click(r.x + r.width * 0.5 - vp.x, r.y + r.height * 0.5 - vp.y);
    }
    let lock = |l: &ferrum_browser::ui::ChromeLayout| l.lock_btn;
    let data = |l: &ferrum_browser::ui::ChromeLayout| l.site_info_clear_btn;
    let yes = |l: &ferrum_browser::ui::ChromeLayout| l.site_info_confirm;
    press(&mut d, lock);
    d.pump();
    assert!(d.app.show_site_info);
    press(&mut d, data);
    // An input queued before the warning is shown cannot confirm.
    press(&mut d, yes);
    d.pump();
    press(&mut d, data);
    d.pump();
    press(&mut d, |l| l.site_info_cancel);
    d.pump();
    assert!(d.app.storage.origin_storage.scope_bytes(&scope) > 0);
    assert!(d.app.storage.origin_storage.indexed_bytes(&scope) > 0);
    assert_eq!(d.app.http.cookies.count_scope(&scope), 1);
    press(&mut d, data);
    d.pump();
    d.key(Key::Char('t'), true);
    d.pump();
    assert!(!d.app.show_site_info);
    d.key(Key::Tab, true);
    d.pump();
    assert_eq!(d.app.http.cookies.count_scope(&scope), 1);
    press(&mut d, lock);
    d.pump();
    press(&mut d, |l| l.site_info_cache);
    d.pump();
    press(&mut d, yes);
    d.until(|a| a.http.cache.scope_bytes(&scope) == (0, 0));
    for _ in 0..4 {
        d.pump();
    }
    assert_eq!(d.app.http.cookies.count_scope(&scope), 1);
    assert!(d.app.storage.origin_storage.scope_bytes(&scope) > 0);
    assert!(d.app.storage.origin_storage.indexed_bytes(&scope) > 0);
    press(&mut d, data);
    d.pump();
    press(&mut d, yes);
    d.until(|a| a.cur_tab().title == "cleared-tab");
    assert_eq!(d.app.storage.origin_storage.scope_bytes(&scope), 0);
    assert_eq!(d.app.storage.origin_storage.indexed_bytes(&scope), 0);
    assert_eq!(d.app.http.cookies.count_scope(&scope), 0);
    assert_eq!(
        d.app.storage.origin_storage.snapshot(&other.origin())["k"],
        "ok"
    );
    assert_eq!(
        d.app.http.cookies.cookie_header_for(&other).as_deref(),
        Some("cart=other")
    );
    d.key(Key::Escape, false);
    assert!(!d.app.show_site_info);
}

#[cfg(windows)]
fn encoded_media_counters_follow_the_renderer_lifetime() {
    // A partial MP4 box must be retained until the rest arrives. No codec
    // or network access is needed to test storage across this IPC boundary.
    let url = data(
        r#"<video id="p" muted></video><script>
        const ms = new MediaSource();
        ms.onsourceopen = () => {
            const sb = ms.addSourceBuffer('video/mp4;codecs="avc1.42E01E"');
            sb.onupdateend = ()=>{ document.title = 'buffering' };
            sb.appendBuffer(new Uint8Array([0,0,0,40,102,116,121]));
        };
        document.querySelector('video').src=URL.createObjectURL(ms);
    </script>"#,
    );
    let mut d = Desktop::open(&url);
    d.until(|a| a.cur_tab().title == "buffering" && a.http.cache.stats().mse_retained == 7);
    assert_eq!(d.app.http.cache.stats().mse_appended, 7);
    d.app
        .open_new_tab(ferrum_net::Url::parse(&url).unwrap(), true);
    d.until(|a| a.cur_tab().title == "buffering" && a.http.cache.stats().mse_retained == 14);
    assert_eq!(d.app.http.cache.stats().mse_appended, 14);
    d.app.http.cache.clear();
    for _ in 0..6 {
        d.pump();
    }
    assert_eq!(d.app.http.cache.stats().mse_retained, 14);
    assert_eq!(d.app.http.cache.stats().mse_appended, 0);
    assert!(d.app.tabs[0].terminate_renderer());
    d.until(|a| a.http.cache.stats().mse_retained == 7);
    d.navigate("about:blank");
    d.until(|a| a.http.cache.stats().mse_retained == 0);
    assert_eq!(d.app.http.cache.stats().mse_appended, 0);
}

#[cfg(windows)]
#[path = "common/phased.rs"]
mod phased;

#[cfg(windows)]
fn fetch_headers_and_body_cross_the_renderer_boundary_in_order() {
    let api = phased::origin(
        "Access-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: X-Public\r\nX-Public: yes\r\nX-Blocked: hidden\r\nSet-Cookie: secret=value; HttpOnly\r\nContent-Length: 6\r\n",
        &["abc", "def"],
    );
    let base = api.base.clone();
    let (site, server) = common::server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        common::response("200 OK", "Content-Type: text/html\r\n", &r#"
        <!doctype html><title>waiting</title><script>
        fetch("BASE/data").then(async response => {
            const h = response.headers;
            document.title = [response.status,h.get("x-public"),h.has("x-blocked"),h.has("set-cookie")].join();
            let result = "", reader = response.body.getReader();
            for (;;) {
                const next = await reader.read();
                if (next.done) break;
                result += new TextDecoder().decode(next.value);
                document.title = result;
            }
            document.title = "done-" + result;
        }).catch(e=>document.title=e.name);
        </script>"#.replace("BASE",&base))
    });
    let mut desktop = Desktop::open(&site);
    desktop.until(|a| a.cur_tab().title == "200,yes,false,false");
    api.permit.send(()).unwrap();
    desktop.until(|a| a.cur_tab().title == "abc");
    api.permit.send(()).unwrap();
    desktop.until(|a| a.cur_tab().title == "done-abcdef");
    api.server.join().unwrap();
    server.join().unwrap();
}
