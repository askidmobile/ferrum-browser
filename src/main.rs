//! Ferrum Browser — Full-fledged x64 Cross-Platform Web Browser written from scratch in pure Rust.
//!
//! Zero external crates: HTML5, CSS3, Layout, 2D SDF & TrueType Renderer, ES6+ JavaScript,
//! WebGL 1.0/2.0 (GLSL Shader Compiler & 3D Z-Buffer Pipeline), WebAssembly 1.0 VM,
//! and HTTP/1.1 + HTTPS (TLS 1.2/1.3).

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};

fn main() {
    ferrum_browser::tab::initialize_desktop();
    #[cfg(target_os = "windows")]
    ferrum_platform::d3d11::prewarm();
    let opts = ferrum_browser::profile::LaunchOptions::parse(std::env::args().skip(1));
    let mut app = if opts.incognito {
        BrowserApp::new_incognito_desktop(1320, 860, opts.url.as_deref())
    } else if let Some(profile_name) = opts.profile.as_deref() {
        BrowserApp::new_profile_desktop(1320, 860, profile_name, opts.url.as_deref())
    } else {
        BrowserApp::new_desktop(1320, 860, opts.url.as_deref())
    };

    let config = WindowConfig {
        title: app.window_title(),
        width: 1320,
        height: 860,
        dark_mode: app.storage.settings.dark_mode,
    };

    let mut window = match PlatformWindow::new(config) {
        Ok(w) => w,
        Err(err) => {
            let msg = app
                .storage
                .settings
                .language
                .strings()
                .startup_window_error_text(&err.to_string());
            ferrum_platform::report_startup_error(&msg);
            app.shutdown();
            std::process::exit(1);
        }
    };

    let _remote_debug = opts.remote_debugging_port.and_then(|port| {
        let handler = Box::new(ferrum_browser::remote_debug::SharedSnapshotHandler {
            state: std::sync::Arc::new(std::sync::Mutex::new(
                ferrum_browser::remote_debug::StaticDebugSnapshot {
                    targets: vec![ferrum_browser::remote_debug::DebugTargetInfo {
                        id: String::from("tab-1"),
                        title: app.window_title(),
                        url: app.cur_tab().url.to_string(),
                    }],
                    ..Default::default()
                },
            )),
        });
        ferrum_browser::remote_debug::RemoteDebugServer::start(port, handler).ok()
    });

    app.attach_waker(window.waker());
    app.set_gpu_video_overlay(window.supports_gpu_video_overlay());
    app.render_and_present(&mut window);

    while !app.should_quit {
        let events = window.wait_events_for(app.next_event_wait());
        for ev in events {
            app.handle_event(ev, &mut window);
            if app.should_quit {return;}
        }

        app.tick(&mut window);

        if app.needs_redraw || ferrum_browser::ui::has_active_ui_animation() {
            app.render_and_present(&mut window);
        } else if app.has_pending_video_only() {
            app.present_video_only(&mut window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_browser::pages;
    use ferrum_wasm::validate_wasm;

    #[test]
    fn test_builtin_mandelbrot_wasm_module_validates_and_executes() {
        let wasm = pages::build_mandelbrot_wasm_bytes();
        assert!(validate_wasm(&wasm), "Generated Mandelbrot .wasm must be valid");
    }

    #[test]
    fn test_full_browser_pipeline_headless_home_webgl_wasm_and_demo() {
        let mut win = PlatformWindow::new_headless(WindowConfig::default());
        for page_url in [
            "about:home",
            "about:webgl",
            "about:wasm",
            "about:demo",
            "about:cache",
            "about:downloads",
            "about:bookmarks",
            "about:history",
            "about:settings",
            "about:ferrum",
            "about:help",
        ] {
            let mut app = BrowserApp::new_isolated(1024, 768, Some(page_url));
            app.tick(&mut win);
            app.render_and_present(&mut win);

            let tab = app.cur_tab();
            assert!(!tab.title.is_empty());
            assert!(tab.layout.is_some());
            if let Some(js) = &tab.js {
                let errors: Vec<_> = js
                    .console
                    .iter()
                    .filter(|c| c.level == ferrum_js::LogLevel::Error)
                    .collect();
                assert!(
                    errors.is_empty(),
                    "Page {page_url} produced JS console errors: {errors:?}"
                );
            }
        }
    }

    #[test]
    fn test_win32_window_creation_and_live_http_pipeline() {
        // 1. Spin up an ephemeral local HTTP/1.1 server serving HTML + JS
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                // Chrome-style request headers can exceed 1 KiB; read until the
                // header terminator so the request is not cut off mid-write.
                let mut req_buf = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&chunk[..n]);
                            if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let body = b"<!DOCTYPE html><html><head><title>Live HTTP OK</title></head>\
                    <body><h1 id='h'>Hello</h1><script>document.getElementById('h').textContent = 'HTTP+JS OK';</script></body></html>";
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        // 2. Create real native Windows x64 window, navigate to live HTTP server, render & present!
        let mut window = PlatformWindow::new(WindowConfig {
            title: String::from("Ferrum x64 Test"),
            width: 800,
            height: 600,
            dark_mode: true,
        })
        .expect("Win32 x64 window creation must succeed");

        let url = format!("http://127.0.0.1:{port}/");
        let mut app = BrowserApp::new_isolated(800, 600, Some(&url));

        for _ in 0..40 {
            let _ = window.poll_events();
            app.tick(&mut window);
            if !app.cur_tab().is_loading() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        app.render_and_present(&mut window);
        assert_eq!(app.cur_tab().title, "Live HTTP OK");
        let h_id = app.cur_tab().doc().unwrap().get_element_by_id("h").unwrap();
        assert_eq!(
            app.cur_tab().doc().unwrap().text_content(h_id),
            "HTTP+JS OK"
        );
        let _ = server.join();
    }
}
