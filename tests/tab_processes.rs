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
    run!(home_motion_in_auto_reaches_the_desktop_renderer);
    run!(encoded_media_counters_follow_the_renderer_lifetime);
    run!(indexed_db_survives_renderer_replacement_and_worker_startup);
    run!(data_panel_keeps_another_site_and_active_session_intact);
    run!(windows_child_processes_are_distinct_and_reload_after_exit);
    run!(closing_tabs_during_startup_and_shutdown_releases_renderers);
    run!(worker_in_document_sandbox_and_isolation_headers_reset_on_navigation);
    run!(data_worker_module_keeps_opaque_origin_and_creator_profiling_policy);
    run!(form_redirect_and_history_use_separate_processes_and_preserve_document_state);
    run!(window_and_second_tab_progress_while_first_script_is_running);
    run!(css_loader_keeps_moving_during_a_blocking_page_callback);
    run!(new_wheel_and_fixed_loader_progress_together_while_a_callback_is_busy);
    run!(wheel_progresses_during_passive_script_and_returns_to_document);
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
    run!(oop_scroll_pacing_idle_wake_shm_shift_exactness_and_burst_fetch);
}

// Inspect the pixels presented by the AppContainer tab, not just inline styles.
#[cfg(windows)]
fn home_motion_in_auto_reaches_the_desktop_renderer() {
    use ferrum_browser::storage::ReducedMotionPreference;

    let mut d = Desktop::open("about:blank");
    d.app.set_reduced_motion(ReducedMotionPreference::Auto);
    let site_reduced = d.app.storage.settings.effective_reduced_motion();
    d.key(Key::Char(','), true);
    for _ in 0..5 {
        d.key(Key::Down, false);
    }
    for key in [Key::Right, Key::End, Key::Enter, Key::Escape] {
        d.key(key, false);
    }
    assert!(d.app.storage.settings.home_motion_override());
    assert_eq!(
        d.app.storage.settings.reduced_motion,
        ReducedMotionPreference::Auto
    );
    d.navigate("about:home");

    // The F stripe and the highlight occupy disjoint regions.
    fn red_center(
        app: &BrowserApp,
        columns: std::ops::Range<usize>,
        rows: std::ops::Range<usize>,
    ) -> Option<usize> {
        let top = app.chrome_layout.webpage_viewport.y as usize;
        let mut sum = 0;
        let mut count = 0;
        for y in rows {
            let row = (top + y) * app.painter.width as usize;
            for x in columns.clone() {
                let pixel = app.painter.pixels[row + x];
                if (pixel >> 16) & 255 > ((pixel >> 8) & 255) + 80 {
                    sum += x;
                    count += 1;
                }
            }
        }
        (count > 80).then(|| sum / count)
    }
    let mark = |a: &BrowserApp| red_center(a, 225..325, 68..170);
    let letters = |a: &BrowserApp| red_center(a, 325..590, 68..170);
    // Track the snowy summit on the left. Unlike the sun or moon, this
    // landmark is always present, regardless of the local time of day.
    let summit = |a: &BrowserApp| {
        let top = a.chrome_layout.webpage_viewport.y as usize;
        (260..360).find_map(|y| {
            let row = (top + y) * a.painter.width as usize;
            (12..96).find(|&x| (a.painter.pixels[row + x] & 255) > 85)
        })
    };
    let pointer = |x, y| WindowEvent::MouseMove {
        x,
        y,
        modifiers: Modifiers::default(),
    };
    d.until(|a| !a.cur_tab().is_loading() && mark(a).is_some() && summit(a).is_some());
    let logo = mark(&d.app);
    let y = d.app.chrome_layout.webpage_viewport.y + 119.;
    d.event(pointer(15., y));
    d.until(|a| summit(a).is_some_and(|x| x > 61));
    assert_eq!(mark(&d.app), logo);
    d.event(pointer(805., y));
    d.until(|a| summit(a).is_some_and(|x| x < 52));
    assert_eq!(mark(&d.app), logo);
    assert!(letters(&d.app).is_none());
    d.event(pointer(430., y));
    d.until(|a| letters(a).is_some_and(|x| x < 410));
    d.until(|a| letters(a).is_some_and(|x| x > 490));
    d.event(pointer(-1., -1.));
    d.until(|a| mark(a) == logo && letters(a).is_none());

    d.navigate(&data(
        "<script>document.title='site-'+matchMedia('(prefers-reduced-motion: reduce)').matches</script>",
    ));
    let expected = format!("site-{site_reduced}");
    d.until(|a| a.cur_tab().title == expected);
}

#[cfg(windows)]
fn wheel_progresses_during_passive_script_and_returns_to_document() {
    let (url, server) = common::server(1, |_| {
        let rows = "<div></div><section></section>".repeat(48);
        common::response("200 OK", "Content-Type: text/html\r\n", &format!(r#"<!doctype html>
          <title>scroll-ready</title><style>
          body {{margin:0}} div {{height:47px;background:#189}} section {{height:59px;background:#e81}}
          </style>{rows}<script>
          let calls=0;
          window.addEventListener("wheel", () => {{
              calls++;
              localStorage.running="yes";
              while (localStorage.gate !== "go") {{}}
              document.title="released-"+calls;
          }}, {{passive:true}});
          </script>"#))
    });
    let mut d = Desktop::open(&url);
    d.app.set_reduced_motion(ferrum_browser::storage::ReducedMotionPreference::Off);
    d.until(|a| a.cur_tab().title == "scroll-ready" && a.cur_tab().max_scroll_y() > 1000.);
    server.join().unwrap();
    d.event(WindowEvent::MouseWheel {
        delta_x: 0., delta_y: -2., x: 250., y: 310., modifiers: Modifiers::default(),
    });
    d.until(|a| a.storage.origin_storage.snapshot(&url).contains_key("running"));
    let start = Instant::now();
    let mut offsets = Vec::new();
    let mut pixels = std::collections::HashSet::new();
    while start.elapsed() < Duration::from_secs(10) && pixels.len() < 4 {
        d.pump();
        let app = &d.app;
        let vp = app.chrome_layout.webpage_viewport;
        let scroll = app.cur_tab().scroll_y;
        if scroll > 0. && offsets.last().copied() != Some(scroll) {
            let base = vp.y as usize * app.painter.width as usize + vp.x as usize + 120;
            let sig = (0..106).fold(0u64, |a, row| a.wrapping_mul(31).wrapping_add(
                app.painter.pixels[base + row * app.painter.width as usize] as u64));
            pixels.insert(sig);
            offsets.push(scroll);
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    d.app.storage.origin_storage.replace(&url, [("gate".into(), "go".into())].into());
    assert!(pixels.len() >= 3, "no independently presented scroll: {offsets:?}");
    assert!(offsets.windows(2).all(|pair| pair[1] > pair[0]));
    let reached = *offsets.last().unwrap();
    d.until(|a| a.cur_tab().title=="released-1");
    assert!(d.app.cur_tab().scroll_y >= reached, "document rewound the compositor");
}

#[cfg(windows)]
fn css_loader_keeps_moving_during_a_blocking_page_callback() {
    let (url, server) = common::server(1, |_| {
        common::response("200 OK", "Content-Type: text/html\r\n", r#"<!doctype html><title>ready</title>
        <style>
            body { margin:0; background:white }
            .spinner { position:absolute; left:50px; top:50px; width:36px; height:36px;
                border-radius:50%; border:5px solid transparent; border-top-color:#222;
                animation: spin 900ms linear infinite }
            @keyframes spin { from { transform:rotate(0deg) } to { transform:rotate(360deg) } }
        </style><div class="spinner" id="spinner"></div>
        <div class="spinner" style="left:640px;top:330px"></div>
        <button style="position:absolute;left:120px;top:100px;width:80px;height:40px">Run</button>
        <script>
            document.addEventListener('click', () => {
                localStorage.running = 'yes';
                while (localStorage.gate !== 'go') {}
                document.getElementById('spinner').remove();
                document.title = 'done';
            });
        </script>"#)
    });
    let mut d = Desktop::open(&url);
    let sample = |app: &BrowserApp| {
        let vp = app.chrome_layout.webpage_viewport;
        let mut ink = 0;
        for y in 43..103 {
            let offset = (vp.y as usize + y) * app.painter.width as usize + vp.x as usize;
            for x in 43..103 {
                let pixel = app.painter.pixels[offset + x];
                if pixel & 255 < 128 { ink += 1 + x + 100 * y; }
            }
        }
        ink
    };
    d.until(|a| a.cur_tab().title == "ready" && !a.cur_tab().is_loading() && sample(a) != 0);
    server.join().unwrap();
    d.click(135., 115.);
    d.until(|a| a.storage.origin_storage.snapshot(&url).contains_key("running"));
    let start = Instant::now();
    let mut pictures = std::collections::HashSet::new();
    while start.elapsed() < Duration::from_secs(10) && pictures.len() < 4 {
        d.pump();
        if d.app.cur_tab().title == "ready" {
            pictures.insert(sample(&d.app));
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    d.app.storage.origin_storage.replace(&url, [("gate".into(), "go".into())].into());
    assert_eq!(pictures.len(), 4, "the CSS timeline stopped with the JS thread");
    d.until(|a| a.cur_tab().title == "done" && sample(a) == 0);
}

#[cfg(windows)]
fn new_wheel_and_fixed_loader_progress_together_while_a_callback_is_busy() {
    let (url, server) = common::server(1, |_| {
        let rows = "<section></section><div></div>".repeat(48);
        common::response("200 OK", "Content-Type: text/html\r\n", &format!(r#"<!doctype html>
          <title>ready</title><style>
          body {{margin:0}} section {{height:47px;background:#eef}} div {{height:59px;background:#fea}}
          #spinner {{position:fixed;left:50px;top:50px;width:36px;height:36px;
             border-radius:50%;border:5px solid transparent;border-top-color:#222;
             animation:spin 900ms linear infinite}}
          @keyframes spin {{from{{transform:rotate(0deg)}}to{{transform:rotate(360deg)}}}}
          </style><main>{rows}</main><aside id="spinner"></aside>
          <script>
            addEventListener("click",()=>setTimeout(()=>{{
              localStorage.running="1";
              while(localStorage.gate!=="go"){{}}
              document.title="released";
            }},100));
          </script>"#))
    });
    let mut d=Desktop::open(&url);
    d.app.set_reduced_motion(ferrum_browser::storage::ReducedMotionPreference::Off);
    d.until(|a| a.cur_tab().title=="ready" && a.cur_tab().max_scroll_y()>1000.);
    server.join().unwrap();
    d.app.cur_tab_mut().scroll_by(0., 100000.);
    d.until(|a| a.cur_tab().scroll_y == a.cur_tab().max_scroll_y());
    d.click(250., 310.);
    d.until(|a| a.storage.origin_storage.snapshot(&url).contains_key("running"));
    let bottom=d.app.cur_tab().scroll_y;
    let start=Instant::now();
    for delta_y in [-1.,1.] {
        d.event(WindowEvent::MouseWheel {
            delta_x:0., delta_y, x:250., y:310., modifiers:Modifiers::default(),
        });
    }
    let mut pictures=std::collections::HashSet::new();
    let mut first=None;
    while start.elapsed()<Duration::from_secs(10) && pictures.len()<4 {
        d.pump();
        if d.app.cur_tab().scroll_y<bottom {
            first.get_or_insert_with(||start.elapsed());
            let vp=d.app.chrome_layout.webpage_viewport;
            let mut ink=0;
            for y in 43..103 {
                let row=(vp.y as usize+y)*d.app.painter.width as usize+vp.x as usize;
                for x in 43..103 {
                    if d.app.painter.pixels[row+x]&255<128 {ink+=1+x+100*y;}
                }
            }
            pictures.insert(ink);
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let shown=d.app.cur_tab().scroll_y;
    d.app.storage.origin_storage.replace(&url,[("gate".into(),"go".into())].into());
    assert!(first.is_some(), "wheel waited for the script at {bottom}");
    assert_eq!(pictures.len(),4,"fixed spinner did not advance at {shown}");
    d.until(|a| a.cur_tab().title=="released");
    assert_eq!(shown,d.app.cur_tab().scroll_y,"duplicate default action or rewind");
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
fn data_worker_module_keeps_opaque_origin_and_creator_profiling_policy() {
    let (base, srv) = common::server(3, |req| {
        if req.starts_with("GET /favicon.ico ") {
            return common::response("204 No Content", "Cache-Control: no-store\r\n", "");
        }
        if req.starts_with("GET /module.js ") {
            let headers = req.to_ascii_lowercase();
            assert!(headers.contains("\r\norigin: null\r\n"), "{req}");
            assert!(!headers.contains("\r\ncookie:"));
            return common::response(
                "200 OK",
                "Content-Type: text/javascript\r\nAccess-Control-Allow-Origin: *\r\nDocument-Policy: js-profiling=?0\r\n",
                "export function check(){const p=new Profiler({sampleInterval:1,maxBufferSize:1}); return p.stop().then(()=>origin+'-'+p.stopped)}",
            );
        }
        common::response(
            "200 OK",
            "Content-Type: text/html\r\nDocument-Policy: js-profiling\r\nSet-Cookie: parent=1\r\n",
            r#"<!doctype html><title>starting</title><script>
                const code = "import {check} from '" + location.origin + "/module.js'; postMessage(await check());";
                const w = new Worker('data:text/javascript,' + encodeURIComponent(code), {type:'module'});
                w.onmessage=e=>document.title=e.data;
                w.onerror=e=>document.title='error '+e.message;
            </script>"#,
        )
    });
    let mut d = Desktop::open(&format!("{base}/test"));
    d.until(|a| a.cur_tab().title == "null-true" && !a.cur_tab().is_loading());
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

#[cfg(windows)]
fn oop_scroll_pacing_idle_wake_shm_shift_exactness_and_burst_fetch() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let mut items = String::new();
    for i in 0..70 {
        items.push_str(&format!(
            "<div class='row'>Элемент #{i} — проверка OOP SHM сдвига и подавления 187 Гц</div>"
        ));
    }
    let page_html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Loading</title><style>
            * {{ box-sizing: border-box; }}
            body {{ margin: 0; background: #0f172a; color: #e2e8f0; font-family: "Segoe UI", sans-serif; }}
            .bar {{ position: fixed; top: 0; left: 0; right: 0; height: 48px; background: #1e293b;
                    border-bottom: 1px solid #334155; padding: 12px 18px; font-weight: 700; z-index: 10; }}
            .list {{ margin-top: 48px; padding: 14px; }}
            .row {{ height: 46px; margin-bottom: 8px; padding: 12px 16px; border-radius: 8px;
                    background: #1e293b; border: 1px solid #334155; }}
        </style></head><body>
            <div class="bar">Ferrum OOP Scroll &amp; Fetch Queue Test</div>
            <div class="list">{items}</div>
            <script>
                Promise.all(Array.from({{ length: 84 }}, (_, i) =>
                    fetch("http://127.0.0.1:{port}/item?i=" + i).then(r => {{
                        if (!r.ok) throw new Error("HTTP " + r.status);
                        return r.text();
                    }})
                )).then(list => {{
                    setInterval(() => {{ window.__ticks = (window.__ticks || 0) + 1; }}, 25);
                    document.title = "BurstReady:" + list.length;
                }}).catch(err => {{
                    document.title = "BurstFailed:" + err;
                }});
            </script>
        </body></html>"#
    );
    let page_html_ref = page_html.clone();

    let srv = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let html = page_html.clone();
            std::thread::spawn(move || {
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
                } else if req.starts_with("GET /item?") {
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                } else {
                    let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                }
            });
        }
    });

    let url = format!("http://127.0.0.1:{port}/");
    let mut d = Desktop::open(&url);
    d.until(|a| a.cur_tab().title.starts_with("BurstReady:") || a.cur_tab().title.starts_with("BurstFailed:"));
    assert_eq!(
        d.app.cur_tab().title,
        "BurstReady:84",
        "Host::fetch must queue >64 concurrent OOP requests without failing"
    );

    // Let initial commit settle and ensure the 25ms setInterval is active.
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(10));
        d.pump();
    }

    // 1. Dispatch wheel on settled OOP tab: `next_event_wait()` must drop immediately to <= 2 ms (never 75-100 ms!).
    let vp = d.app.chrome_layout.webpage_viewport;
    d.event(WindowEvent::MouseWheel {
        delta_x: 0.0,
        delta_y: -3.0,
        x: vp.x + 120.0,
        y: vp.y + 120.0,
        modifiers: Modifiers::default(),
    });
    let wait_after_wheel = d.app.next_event_wait();
    assert!(
        wait_after_wheel <= Duration::from_millis(2),
        "Wheel on settled OOP tab must schedule immediate tick (got {wait_after_wheel:?})"
    );

    // 2. Drive 260 ms of OOP smooth-wheel scrolling while 25ms setInterval is active:
    //    - Must NOT spin at 187 Hz!
    //    - Must emit `GpuScrollShift` across 3-slot SHM!
    let t0 = Instant::now();
    let mut commits = 0usize;
    let mut saw_gpu_shift = false;
    let mut last_sy = d.app.cur_tab().scroll_y;
    while t0.elapsed() < Duration::from_millis(260) {
        d.app.tick(&mut d.window);
        if d.app.needs_redraw {
            d.app.render_and_present(&mut d.window);
            if let PlatformWindow::Headless(hw) = &d.window
                && hw.last_scroll_shift.is_some()
            {
                saw_gpu_shift = true;
            }
            let sy = d.app.cur_tab().scroll_y;
            if (sy - last_sy).abs() > 0.01 {
                commits += 1;
                last_sy = sy;
            }
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    let max_expected_commits =
        ((ferrum_platform::display_refresh_hz() as usize) * 260 / 1000) + 8;
    assert!(
        commits >= 5 && commits <= max_expected_commits,
        "OOP smooth scroll with 25ms setInterval must follow display cadence without 187 Hz spin (got {commits} commits in 260ms, max={max_expected_commits})"
    );
    assert!(
        saw_gpu_shift,
        "OOP 3-slot SHM scroll must propagate GpuScrollShift to UI presenter"
    );

    // Settle smooth scroll completely and verify OOP incremental SHM framebuffer matches
    // a clean local full-frame render of the exact same HTML at the exact same `scroll_y`!
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(12));
        d.pump();
    }
    let settled_sy = d.app.cur_tab().scroll_y;
    assert!(settled_sy > 40.0 && settled_sy.fract() == 0.0);

    let mut local_win = PlatformWindow::new_headless(WindowConfig {
        width: 820,
        height: 620,
        ..Default::default()
    });
    let static_html = page_html_ref
        .split("<script>")
        .next()
        .unwrap()
        .to_owned()
        + "</body></html>";
    let mut local_app = BrowserApp::new_isolated(820, 620, Some(&data(&static_html)));
    for _ in 0..20 {
        local_app.tick(&mut local_win);
        if local_app.needs_redraw {
            local_app.render_and_present(&mut local_win);
        }
    }
    local_app.cur_tab_mut().scroll_by(0.0, settled_sy);
    local_app.tick(&mut local_win);
    local_app.render_and_present(&mut local_win);

    let (PlatformWindow::Headless(oop_hw), PlatformWindow::Headless(loc_hw)) =
        (&d.window, &local_win)
    else {
        unreachable!();
    };
    let vp_y0 = vp.y as usize;
    let vp_y1 = (vp.y + vp.height) as usize;
    let vp_w = vp.width as usize;
    for y in vp_y0..vp_y1 {
        let row_off = y * 820;
        assert_eq!(
            &oop_hw.framebuffer[row_off..row_off + vp_w],
            &loc_hw.framebuffer[row_off..row_off + vp_w],
            "OOP 3-slot SHM incremental scroll-shift viewport row {y} must match full-frame render 100%"
        );
    }

    // 3. OOP scrollbar thumb drag snaps to integer device pixels without stale-status snap-back!
    let track = d.app.chrome_layout.scrollbar_track;
    let thumb = d.app.chrome_layout.scrollbar_thumb;
    let dx = track.x + track.width * 0.5;
    let dy0 = thumb.y + thumb.height * 0.5;
    d.event(WindowEvent::MouseDown {
        button: MouseButton::Left,
        x: dx,
        y: dy0,
        modifiers: Modifiers::default(),
    });
    let mut prev_drag_sy = d.app.cur_tab().scroll_y;
    for step in 1..=6 {
        d.event(WindowEvent::MouseMove {
            x: dx,
            y: dy0 + step as f32 * 6.3,
            modifiers: Modifiers::default(),
        });
        d.pump();
        let cur_sy = d.app.cur_tab().scroll_y;
        assert_eq!(cur_sy.fract(), 0.0, "OOP thumb drag scroll_y must stay integer-snapped");
        assert!(
            cur_sy >= prev_drag_sy,
            "OOP thumb drag must never snap backwards on in-flight status ({cur_sy} < {prev_drag_sy})"
        );
        prev_drag_sy = cur_sy;
    }
    d.event(WindowEvent::MouseUp {
        button: MouseButton::Left,
        x: dx,
        y: dy0 + 37.8,
        modifiers: Modifiers::default(),
    });

    drop(d);
    stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = srv.join();
}
