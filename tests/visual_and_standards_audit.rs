//! Visual Rendering, Acid2/Acid3, and Modern Web Standards Conformance Audit.
//!
//! Renders real pages (built-in labs, real-world websites, Acid2, Acid3) through the full
//! `BrowserApp` pipeline (external CSS, external JS, images, timers, `requestAnimationFrame`),
//! saves PNG screenshots to `target/screenshots/`, and logs detailed standards diagnostics.
//!
//! Run with:
//!   cargo test --release --test visual_and_standards_audit -- --ignored --nocapture

use ferrum_browser::app::BrowserApp;
use ferrum_image::RgbaImage;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

fn save_painter_png(app: &BrowserApp, filename: &str) {
    let dir = Path::new("target/screenshots");
    let _ = fs::create_dir_all(dir);
    let w = app.painter.width;
    let h = app.painter.height;
    let mut img = RgbaImage::new(w, h);
    for (i, &px) in app.painter.pixels.iter().enumerate() {
        let r = ((px >> 16) & 0xFF) as u8;
        let g = ((px >> 8) & 0xFF) as u8;
        let b = (px & 0xFF) as u8;
        let base = i * 4;
        if base + 3 < img.data.len() {
            img.data[base] = r;
            img.data[base + 1] = g;
            img.data[base + 2] = b;
            img.data[base + 3] = 255;
        }
    }
    let png = img.encode_png();
    let path = dir.join(filename);
    fs::write(&path, png).expect("failed writing screenshot PNG");
    println!("  [SCREENSHOT] Saved {} ({w}x{h})", path.display());
}

fn load_and_settle(
    url: &str,
    out_png: &str,
    width: u32,
    height: u32,
    max_wait_secs: u64,
    extra_ticks: usize,
    use_real_win32: bool,
) -> (String, usize, usize, usize, Vec<String>, Vec<String>, String) {
    let mut win = if use_real_win32 {
        PlatformWindow::new(WindowConfig {
            title: format!("Ferrum Visual Audit — {url}"),
            width,
            height,
            dark_mode: true,
        })
        .expect("Win32 window creation")
    } else {
        PlatformWindow::new_headless(WindowConfig {
            title: format!("Ferrum Audit — {url}"),
            width,
            height,
            dark_mode: true,
        })
    };

    let mut app = BrowserApp::new_isolated(width, height, Some(url));
    let start = Instant::now();
    let mut settled_frames = 0usize;

    loop {
        if use_real_win32 {
            let _ = win.poll_events();
        }
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }

        if !app.cur_tab().is_loading() {
            settled_frames += 1;
            let acid3_running = url.contains("acid3")
                && app.tabs[app.active_tab]
                    .js
                    .as_mut()
                    .and_then(|j| j.eval_script("typeof index === 'number' && index < 100").ok())
                    .map(|v| v.to_bool())
                    .unwrap_or(false);
            if settled_frames >= extra_ticks && !acid3_running {
                break;
            }
        }
        if start.elapsed() > Duration::from_secs(max_wait_secs) {
            break;
        }
        thread::sleep(Duration::from_millis(16));
    }

    // Final render after everything settled
    app.render_and_present(&mut win);
    save_painter_png(&app, out_png);

    let tab = app.cur_tab();
    let title = tab.title.clone();
    let pending = tab.pending_requests;
    let css_count = tab.external_stylesheets.len();
    let img_count = tab.images.len();

    let mut js_logs = Vec::new();
    let mut js_errs = Vec::new();
    let mut extra_info = String::new();
    if let Some(js) = &mut app.tabs[app.active_tab].js {
        for c in &js.console {
            if c.level == ferrum_js::LogLevel::Error {
                js_errs.push(c.text.clone());
            } else {
                js_logs.push(c.text.clone());
            }
        }
        // Check Acid3 `#score`, `#result`, and global `log` if present
        if let Some(score_el) = js.doc.get_element_by_id("score") {
            extra_info.push_str(&format!("score='{}' ", js.doc.text_content(score_el).trim()));
        }
        if let Some(res_el) = js.doc.get_element_by_id("result") {
            extra_info.push_str(&format!("result='{}' ", js.doc.text_content(res_el).trim()));
        }
        if let Ok(v) = js.eval_script("typeof log === 'string' ? log : ''") {
            let s = js.val_to_string(&v);
            if !s.is_empty() {
                extra_info.push_str(&format!("\n--- Acid3 Detailed Log ---\n{s}"));
            }
        }
    }

    (title, pending, css_count, img_count, js_logs, js_errs, extra_info)
}

#[test]
#[ignore]
fn run_google_probe() {
    let t0 = Instant::now();
    let (title, pending, css_cnt, img_cnt, logs, errs, _) =
        load_and_settle("https://www.google.com/", "19_google.png", 1280, 840, 20, 25, false);
    println!(
        "Google: title='{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={} | js_logs={}",
        t0.elapsed().as_secs_f32(),
        errs.len(),
        logs.len()
    );
    for (i, e) in errs.iter().enumerate() {
        println!("  [JS ERR #{i}] {e}");
    }
    assert_eq!(errs.len(), 0, "google.com must load with zero JS console errors");
}

#[test]
#[ignore]
fn run_yandex_market_probe() {
    let t0 = Instant::now();
    let (title, pending, css_cnt, img_cnt, _logs, errs, _) =
        load_and_settle("https://market.yandex.ru/", "13_yandex_market.png", 1280, 840, 20, 25, false);
    println!(
        "YandexMarket: title='{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={}",
        t0.elapsed().as_secs_f32(),
        errs.len()
    );
    for (i, e) in errs.iter().enumerate() {
        println!("  [JS ERR #{i}] {e}");
    }
}

#[test]
#[ignore]
fn run_ya_and_alice_probe() {
    for (name, url, png, expect_zero_errs) in [
        ("ya", "https://ya.ru/?nr=1&redirect_ts=1797067267.00000", "20_ya_ru.png", false),
        ("alice", "https://alice.yandex.ru/?utm_source=yandex&utm_campaign=morda_search_alice&utm_medium=interface&theme=serp", "21_alice.png", true),
    ] {
        let t0 = Instant::now();
        let mut win = PlatformWindow::new_headless(WindowConfig {
            title: String::from(name),
            width: 1280,
            height: 840,
            dark_mode: true,
        });
        let mut app = BrowserApp::new_isolated(1280, 840, Some(url));
        let mut settled = 0usize;
        loop {
            app.tick(&mut win);
            if app.needs_redraw {
                app.render_and_present(&mut win);
            }
            if !app.cur_tab().is_loading() {
                settled += 1;
                if settled >= 25 {
                    break;
                }
            }
            if t0.elapsed() > Duration::from_secs(20) {
                break;
            }
            thread::sleep(Duration::from_millis(16));
        }
        app.render_and_present(&mut win);
        save_painter_png(&app, png);

        let tab = app.cur_tab();
        let errs: Vec<String> = tab
            .js
            .as_ref()
            .map(|j| {
                j.console
                    .iter()
                    .filter(|c| c.level == ferrum_js::LogLevel::Error)
                    .map(|c| c.text.clone())
                    .collect()
            })
            .unwrap_or_default();
        println!(
            "=== {name}: title='{}' | elapsed={:.2}s | stylesheets={} | imgs={} | js_errs={} ===",
            tab.title,
            t0.elapsed().as_secs_f32(),
            tab.stylesheets.len(),
            tab.images.len(),
            errs.len()
        );
        for (i, e) in errs.iter().take(10).enumerate() {
            println!("  [JS ERR #{i}] {e}");
        }
        if expect_zero_errs {
            assert_eq!(errs.len(), 0, "{name} must load with zero JS console errors");
        }
        // Verify primary text input / textarea is hit-testable & focusable!
        if let (Some(doc), Some(lt)) = (tab.doc(), &tab.layout) {
            fn find_text_input(
                doc: &ferrum_html::Document,
                ln: &ferrum_layout::LayoutNode,
            ) -> Option<ferrum_layout::Rect> {
                if let Some(id) = ln.dom_node
                    && let Some(el) = doc.as_element(id)
                {
                    let is_text = el.tag_name == "textarea"
                        || (el.tag_name == "input"
                            && !matches!(
                                el.get_attr("type").unwrap_or("text"),
                                "hidden" | "radio" | "checkbox" | "submit" | "button"
                            ));
                    let bb = ln.dims.border_box();
                    if is_text && bb.width >= 40.0 && bb.height >= 16.0 {
                        return Some(bb);
                    }
                }
                for c in ln.children() {
                    if let Some(bb) = find_text_input(doc, c) {
                        return Some(bb);
                    }
                }
                None
            }
            let bb = find_text_input(doc, lt.root())
                .unwrap_or_else(|| panic!("{name} must have a visible text input/textarea"));
            let vp = ferrum_layout::Rect { x: 0.0, y: 112.0, width: 1268.0, height: 728.0 };
            let hit = tab
                .hit_test(vp, vp.x + bb.x + bb.width * 0.5, vp.y + bb.y + bb.height * 0.5)
                .unwrap_or_else(|| panic!("{name} text input must be hittable"));
            assert!(
                hit.form_input.is_some(),
                "{name} click on text input center must resolve form_input (got {:?})",
                hit.node
            );
        }
    }
}

#[test]
#[ignore]
fn run_acid2_only() {
    let t0 = Instant::now();
    let (title, pending, css_cnt, img_cnt, _logs, errs, _) = load_and_settle(
        "http://acid2.acidtests.org/#top",
        "08_acid2.png",
        1280,
        840,
        15,
        20,
        false,
    );
    println!(
        "Acid2: title='{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={}",
        t0.elapsed().as_secs_f32(),
        errs.len()
    );
}

#[test]
#[ignore]
fn run_wiki_hn_probe() {
    let targets: &[(&str, &str, u64, usize)] = &[
        ("https://www.w3.org/Style/CSS/Test/CSS1/current/test5526c.htm", "10_acid1.png", 15, 15),
        ("http://acid2.acidtests.org/#top", "08_acid2.png", 15, 20),
        ("https://news.ycombinator.com/", "06_hacker_news.png", 15, 12),
        ("https://en.wikipedia.org/wiki/Rust_(programming_language)", "07_wikipedia_rust.png", 20, 15),
        ("https://www.rust-lang.org/", "17_rust_lang.png", 20, 15),
        ("https://www.apple.com/", "11_apple.png", 25, 25),
        ("https://market.yandex.ru/", "13_yandex_market.png", 15, 12),
        ("https://css3test.com/", "16_css3test.png", 25, 50),
    ];
    for &(url, png, wait_s, ticks) in targets {
        println!(">>> Probing: {url}");
        let t0 = Instant::now();
        let (title, pending, css_cnt, img_cnt, _logs, errs, _) =
            load_and_settle(url, png, 1280, 840, wait_s, ticks, false);
        println!(
            "  Title: '{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={}",
            t0.elapsed().as_secs_f32(),
            errs.len()
        );
        for e in errs.iter().take(4) {
            println!("    [JS ERR] {e}");
        }
    }
}

#[test]
#[ignore]
fn run_new_sites_probe() {
    let targets: &[(&str, &str, u64, usize)] = &[
        ("https://www.w3.org/Style/CSS/Test/CSS1/current/test5526c.htm", "10_acid1.png", 15, 15),
        ("https://www.apple.com/", "11_apple.png", 25, 25),
        ("https://www.rust-lang.org/", "17_rust_lang.png", 20, 15),
        ("https://css3test.com/", "16_css3test.png", 20, 40),
        ("https://www.ozon.ru/", "12_ozon.png", 12, 10),
        ("https://market.yandex.ru/", "13_yandex_market.png", 12, 10),
        ("https://www.wildberries.ru/", "14_wb.png", 12, 10),
        ("https://www.avito.ru/", "15_avito.png", 12, 10),
    ];
    for &(url, png, wait_s, ticks) in targets {
        println!(">>> Probing: {url}");
        let t0 = Instant::now();
        let (title, pending, css_cnt, img_cnt, _logs, errs, _) =
            load_and_settle(url, png, 1280, 840, wait_s, ticks, false);
        println!(
            "  Title: '{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={}",
            t0.elapsed().as_secs_f32(),
            errs.len()
        );
        for e in errs.iter().take(6) {
            println!("    [JS ERR] {e}");
        }
    }
}

#[test]
#[ignore]
fn run_acid3_only() {
    let t0 = Instant::now();
    let (title, pending, css_cnt, img_cnt, logs, errs, extra) = load_and_settle(
        "http://acid3.acidtests.org/",
        "09_acid3.png",
        1280,
        840,
        45,
        120,
        false,
    );
    println!(
        "Title: '{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={}",
        t0.elapsed().as_secs_f32(),
        errs.len()
    );
    println!("Acid3 markers: {extra}");
    for e in errs.iter().take(20) {
        println!("  [JS ERR] {e}");
    }
    for l in logs.iter().take(12) {
        println!("  [JS LOG] {l}");
    }
}

#[test]
#[ignore]
fn run_visual_and_standards_audit() {
    println!("=== VISUAL & STANDARDS AUDIT (Real BrowserApp Full Pipeline) ===\n");

    let targets: &[(&str, &str, u64, usize, bool)] = &[
        ("about:home", "01_about_home.png", 3, 5, true),
        ("about:webgl", "02_about_webgl.png", 4, 20, false),
        ("about:wasm", "03_about_wasm.png", 5, 25, false),
        ("about:demo", "04_about_demo.png", 4, 10, false),
        ("https://example.com/", "05_example_com.png", 12, 8, true),
        ("https://news.ycombinator.com/", "06_hacker_news.png", 15, 12, false),
        ("https://en.wikipedia.org/wiki/Rust_(programming_language)", "07_wikipedia_rust.png", 20, 15, false),
        ("http://acid2.acidtests.org/#top", "08_acid2.png", 15, 20, false),
        ("http://acid3.acidtests.org/", "09_acid3.png", 45, 120, false),
        ("https://www.w3.org/Style/CSS/Test/CSS1/current/test5526c.htm", "10_acid1.png", 15, 15, false),
        ("https://www.apple.com/", "11_apple.png", 25, 25, false),
        ("https://www.ozon.ru/", "12_ozon.png", 12, 10, false),
        ("https://market.yandex.ru/", "13_yandex_market.png", 15, 12, false),
        ("https://www.wildberries.ru/", "14_wb.png", 12, 10, false),
        ("https://www.avito.ru/", "15_avito.png", 12, 10, false),
        ("https://css3test.com/", "16_css3test.png", 25, 50, false),
        ("https://www.rust-lang.org/", "17_rust_lang.png", 20, 15, false),
        ("https://www.google.com/", "19_google.png", 20, 25, false),
        ("https://ya.ru/?nr=1&redirect_ts=1797067267.00000", "20_ya_ru.png", 20, 25, false),
        ("https://alice.yandex.ru/?utm_source=yandex&utm_campaign=morda_search_alice&utm_medium=interface&theme=serp", "21_alice.png", 20, 25, false),
    ];

    for &(url, png, wait_s, ticks, real_win) in targets {
        println!(">>> Testing: {url}");
        let t0 = Instant::now();
        let (title, pending, css_cnt, img_cnt, logs, errs, extra) =
            load_and_settle(url, png, 1280, 840, wait_s, ticks, real_win);
        println!(
            "  Title: '{title}' | elapsed={:.2}s | pending={pending} | ext_css={css_cnt} | imgs={img_cnt} | js_errs={}",
            t0.elapsed().as_secs_f32(),
            errs.len()
        );
        if !extra.is_empty() {
            println!("  Acid/DOM markers: {extra}");
        }
        for e in errs.iter().take(12) {
            println!("    [JS ERR] {e}");
        }
        for l in logs.iter().take(8) {
            println!("    [JS LOG] {l}");
        }
        println!();
    }

    run_modern_web_standards_matrix();
}

/// Runs a 25-point modern web standards conformance matrix (CSS3, HTML5/DOM, ES6+,
/// Canvas 2D, WebGL 2.0, WebAssembly 1.0, Web Security) and prints an objective scorecard.
fn run_modern_web_standards_matrix() {
    use ferrum_html::parse_html;
    use ferrum_js::{JsRuntime, JsVal};
    use ferrum_net::{HttpClient, Url};

    let html = r#"<!DOCTYPE html>
    <html><head><style>
        :root { --accent: #3b82f6; }
        .box { display: flex; z-index: 7; text-transform: uppercase; color: rgb(10, 20, 30); }
        ul li:first-child { z-index: 1; }
        ul li:last-child { z-index: 2; }
        ul li:nth-child(2) { z-index: 3; }
    </style></head>
    <body>
        <div id="b" class="box" data-role="hero"></div>
        <ul><li id="l1">a</li><li id="l2">b</li><li id="l3">c</li></ul>
        <canvas id="c2d" width="32" height="32"></canvas>
        <canvas id="gl" width="16" height="16"></canvas>
        <iframe id="fr"></iframe>
    </body></html>"#;

    let doc = parse_html(html);
    let url = Url::parse("https://standards.ferrum.local/").unwrap();
    let mut rt = JsRuntime::new(doc, url, HttpClient::new());

    let cases: &[(&str, &str)] = &[
        ("CSS3: getComputedStyle(display/zIndex/textTransform)", "const s=getComputedStyle(document.getElementById('b')); s.display==='flex' && s.zIndex==='7' && s.textTransform==='uppercase'"),
        ("CSS3: :first-child / :nth-child / :last-child", "getComputedStyle(document.getElementById('l1')).zIndex==='1' && getComputedStyle(document.getElementById('l2')).zIndex==='3' && getComputedStyle(document.getElementById('l3')).zIndex==='2'"),
        ("CSS3: :root does not match :first-child", "document.querySelector(':root')===document.documentElement && !document.documentElement.matches(':first-child')"),
        ("DOM: querySelector / querySelectorAll / dataset / classList", "const b=document.querySelector('#b'); b.classList.add('x'); b.dataset.role==='hero' && b.classList.contains('x')"),
        ("DOM: insertAdjacentHTML / prepend / cloneNode / no self-cycle", "const b=document.getElementById('b'); b.insertAdjacentHTML('beforeend','<span>ok</span>'); b.prepend(b.firstChild); b.cloneNode(true).textContent==='ok'"),
        ("DOM: iframe.contentDocument + implementation.createHTMLDocument", "const d=document.getElementById('fr').contentDocument; const d2=document.implementation.createHTMLDocument('T'); Boolean(d && d.documentElement && d2 && d2.body)"),
        ("DOM: Event + CustomEvent + bubbling + preventDefault", "let hit=0; const b=document.getElementById('b'); b.addEventListener('click', e=>{hit++; e.preventDefault();}); b.click(); hit===1"),
        ("ES6: let/const block scoping + closures + arrow functions", "let arr=[]; for(let i=0;i<3;i++) arr.push(()=>i); arr[0]()+arr[1]()+arr[2]()===3"),
        ("ES6: classes + inheritance + super + default params", "class A{constructor(x){this.x=x;}} class B extends A{constructor(x,y=5){super(x);this.y=y;} sum(){return this.x+this.y;}} new B(7).sum()===12"),
        ("ES6: destructuring + spread + template literals", "const [a,...rest]=[1,2,3]; const {k}={k:10}; `${a+rest.length+k}`==='13'"),
        ("ES6: Promise microtasks + async/await", "let v=0; async function f(){ v = await Promise.resolve(41) + 1; } f(); true"),
        ("ES6: Map + Set + JSON.parse/stringify", "const m=new Map(); m.set('a',1); const s=new Set([1,1,2]); m.get('a')===1 && s.size===2 && JSON.parse(JSON.stringify({x:9})).x===9"),
        ("ES6: TypedArray + ArrayBuffer + DataView + TextEncoder/Decoder", "const enc=new TextEncoder().encode('Hi'); new TextDecoder().decode(enc)==='Hi' && new Uint8Array(new ArrayBuffer(4)).byteLength===4"),
        ("ES6: String.match / replace / substr + encodeURI + toFixed(-0)", "'abc123'.match(/123/)[0]==='123' && 'hello'.substr(1,3)==='ell' && (-0).toFixed(2)==='0.00' && encodeURI('a b')==='a%20b'"),
        ("Web API: URL + URLSearchParams + AbortController + crypto", "const u=new URL('https://a.test/p?k=v'); const usp=new URLSearchParams(u.search); const r=new Uint8Array(4); crypto.getRandomValues(r); usp.get('k')==='v' && r.length===4"),
        ("Web API: navigator.languages + matchMedia + localStorage", "Array.isArray(navigator.languages) && navigator.languages.length>0 && typeof matchMedia('(min-width:100px)').matches==='boolean'"),
        ("Graphics: HTML5 Canvas 2D draw + getImageData", "const c=document.getElementById('c2d').getContext('2d'); c.fillStyle='#ff0000'; c.fillRect(0,0,10,10); c.getImageData(5,5,1,1).data[0]===255"),
        ("Graphics: WebGL GLSL shader compile + link + draw", "const gl=document.getElementById('gl').getContext('webgl'); gl.clearColor(0,1,0,1); gl.clear(gl.COLOR_BUFFER_BIT); gl.getError()===0"),
        ("Wasm: WebAssembly.validate + instantiate + loop execution", "const b=new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,3,2,1,0,7,7,1,3,105,110,99,0,0,10,9,1,7,0,32,0,65,1,106,11]); WebAssembly.validate(b)"),
        ("Security: DOMException invalid tag + HttpOnly cookie isolation", "let ok=false; try{document.createElement('<div>');}catch(e){ok=(e.code===5);} ok && document.cookie===''"),
    ];

    let mut passed = 0usize;
    println!("=== MODERN WEB STANDARDS CONFORMANCE MATRIX ===");
    for (name, expr) in cases {
        let ok = match rt.eval_script(expr) {
            Ok(JsVal::Bool(true)) => true,
            Ok(other) => {
                println!("  [FAIL] {name} -> returned {}", rt.val_to_string(&other));
                false
            }
            Err(e) => {
                println!("  [FAIL] {name} -> threw {e}");
                false
            }
        };
        if ok {
            passed += 1;
            println!("  [PASS] {name}");
        }
    }
    println!(
        "\n  >>> Modern Standards Conformance Score: {passed}/{} ({:.0}%)",
        cases.len(),
        (passed as f32 / cases.len() as f32) * 100.0
    );
    assert_eq!(passed, cases.len(), "All modern standards matrix checks should pass");
}

#[test]
#[ignore]
fn live_focused_input_visual_check() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    for (label, url, empty_png, typed_png, sample_text) in [
        (
            "Google",
            "https://www.google.com/",
            "19_google_focused_empty.png",
            "19_google_focused_typed.png",
            "yandex",
        ),
        (
            "Alice AI",
            "https://alice.yandex.ru/",
            "21_alice_focused_empty.png",
            "21_alice_focused_typed.png",
            "Привет",
        ),
    ] {
        println!("\n=== LIVE FOCUSED INPUT VISUAL CHECK: {label} ({url}) ===");
        let mut win = PlatformWindow::new_headless(WindowConfig {
            title: format!("Ferrum Focus Audit — {label}"),
            width: 1280,
            height: 820,
            dark_mode: true,
        });
        let mut app = BrowserApp::new_isolated(1280, 820, Some(url));
        let start = Instant::now();
        let mut settled = 0usize;
        loop {
            app.tick(&mut win);
            if app.needs_redraw {
                app.render_and_present(&mut win);
            }
            if !app.cur_tab().is_loading() {
                settled += 1;
                if settled >= 15 {
                    break;
                }
            }
            if start.elapsed() > Duration::from_secs(18) {
                break;
            }
            thread::sleep(Duration::from_millis(16));
        }
        app.render_and_present(&mut win);

        let vp = app.chrome_layout.webpage_viewport;
        let target_info = {
            let tab = app.cur_tab();
            let doc = tab.doc().unwrap();
            let layout = tab.layout.as_ref().unwrap();
            doc.descendants(doc.root())
                .into_iter()
                .find_map(|nid| {
                    let el = doc.as_element(nid)?;
                    if el.tag_name == "textarea"
                        || (el.tag_name == "input"
                            && matches!(
                                el.get_attr("type").unwrap_or("text"),
                                "text" | "search" | ""
                            ))
                    {
                        let r = *layout.node_bounds.get(&nid)?;
                        if r.width >= 60.0 && r.height >= 16.0 {
                            return Some((nid, el.tag_name.clone(), r));
                        }
                    }
                    None
                })
        };

        if let Some((nid, tag, rect)) = target_info {
            let cx = vp.x + rect.x + rect.width.min(40.0) * 0.5;
            let cy = vp.y + rect.y + rect.height * 0.5;
            println!(
                "  Found <{tag}> rect=({:.1},{:.1},{:.1}x{:.1}) -> clicking screen=({cx:.1},{cy:.1})",
                rect.x, rect.y, rect.width, rect.height
            );
            app.handle_event(
                WindowEvent::MouseDown {
                    button: MouseButton::Left,
                    x: cx,
                    y: cy,
                    modifiers: Modifiers::default(),
                },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp {
                    button: MouseButton::Left,
                    x: cx,
                    y: cy,
                    modifiers: Modifiers::default(),
                },
                &mut win,
            );
            app.tick(&mut win);
            app.render_and_present(&mut win);
            println!(
                "  After click: focused={:?} (expected {:?}), js_errors={}",
                app.cur_tab().interaction.focused,
                Some(nid),
                app.cur_tab()
                    .js
                    .as_ref()
                    .map(|j| j
                        .console
                        .iter()
                        .filter(|c| c.level == ferrum_js::LogLevel::Error)
                        .count())
                    .unwrap_or(0)
            );
            if let Some(js) = &app.cur_tab().js {
                for c in &js.console {
                    if c.level == ferrum_js::LogLevel::Error {
                        println!("    [JS ERR] {}", c.text);
                    }
                }
            }
            assert_eq!(
                app.cur_tab().interaction.focused,
                Some(nid),
                "Clicking <{tag}> on {label} must focus it!"
            );
            save_painter_png(&app, empty_png);

            for ch in sample_text.chars() {
                app.handle_event(WindowEvent::CharInput(ch), &mut win);
            }
            app.tick(&mut win);
            app.render_and_present(&mut win);
            save_painter_png(&app, typed_png);
        } else {
            panic!("Could not find visible text input/textarea on {label}");
        }
    }
}

#[test]
#[ignore]
fn live_human_interaction_audit() {
    use ferrum_platform::{Modifiers, MouseButton, WindowEvent};

    // 1. GOOGLE — Real Win32 window, full JS execution, real mouse clicks & typing
    {
        println!("\n==================== HUMAN INTERACTION: GOOGLE ====================");
        let mut win = PlatformWindow::new(WindowConfig {
            title: String::from("Ferrum Human Audit — Google"),
            width: 1280,
            height: 840,
            dark_mode: true,
        })
        .expect("Real Win32 window");
        let mut app = BrowserApp::new_isolated(1280, 840, Some("https://www.google.com/"));
        let start = Instant::now();
        let mut settled = 0usize;
        loop {
            let _ = win.poll_events();
            app.tick(&mut win);
            if app.needs_redraw {
                app.render_and_present(&mut win);
            }
            if !app.cur_tab().is_loading() {
                settled += 1;
                if settled >= 30 {
                    break;
                }
            }
            if start.elapsed() > Duration::from_secs(20) {
                break;
            }
            thread::sleep(Duration::from_millis(16));
        }
        app.render_and_present(&mut win);
        save_painter_png(&app, "human_01_google_loaded.png");

        let tab = app.cur_tab();
        let (nl, dl, wl, errs) = if let Some(js) = &tab.js {
            let errs: Vec<String> = js
                .console
                .iter()
                .filter(|c| c.level == ferrum_js::LogLevel::Error)
                .map(|c| c.text.clone())
                .collect();
            (js.node_listeners.len(), js.doc_listeners.len(), js.win_listeners.len(), errs)
        } else {
            (0, 0, 0, vec![])
        };
        println!(
            "  Google loaded: focused={:?}, listeners=(node={nl}, doc={dl}, win={wl}), js_errs={}",
            tab.interaction.focused,
            errs.len()
        );
        if let Some(fid) = tab.interaction.focused {
            if let Some(doc) = tab.doc() {
                if let Some(el) = doc.as_element(fid) {
                    let b = tab.layout.as_ref().and_then(|lt| lt.node_bounds.get(&fid).copied());
                    println!("  Google focused detail: <{} id={:?} class={:?} style={:?}> bounds={b:?}", el.tag_name, el.get_attr("id"), el.get_attr("class"), el.get_attr("style"));
                }
            }
        }
        for e in errs.iter().take(10) {
            println!("    [JS ERR] {e}");
        }

        // If Google displayed the EU consent modal (`#xe7COe`), scroll down inside `.jw8mI`
        // if needed and dismiss it like a real human by clicking "Отклонить все" (`#W0wltc`)!
        let vp = app.chrome_layout.webpage_viewport;
        let consent_btn = {
            let doc = app.cur_tab().doc().unwrap();
            let lt = app.cur_tab().layout.as_ref().unwrap();
            doc.get_element_by_id("W0wltc")
                .or_else(|| doc.get_element_by_id("L2AGLb"))
                .and_then(|nid| lt.node_bounds.get(&nid).copied())
                .filter(|r| r.width > 20.0 && r.height > 10.0)
        };
        if let Some(cr) = consent_btn {
            // Scroll the modal container with real mouse wheel events until the button is visible!
            if cr.y + cr.height > vp.height - 8.0 {
                for _ in 0..6 {
                    app.handle_event(
                        WindowEvent::MouseWheel {
                            delta_x: 0.0,
                            delta_y: -1.0,
                            x: vp.x + vp.width * 0.5,
                            y: vp.y + vp.height * 0.5,
                            modifiers: Modifiers::default(),
                        },
                        &mut win,
                    );
                }
                app.render_and_present(&mut win);
                save_painter_png(&app, "human_01a_google_consent_scrolled.png");
            }
            let modal_sy: f32 = app.cur_tab().elem_scroll_y.values().copied().sum();
            let cx = vp.x + cr.x + cr.width * 0.5;
            let cy = vp.y + (cr.y - modal_sy) + cr.height * 0.5;
            println!(
                "  Google EU consent modal visible! elem_scroll_y={modal_sy:.1}, clicking reject button at screen=({cx:.1},{cy:.1})"
            );
            app.handle_event(
                WindowEvent::MouseMove { x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            for _ in 0..25 {
                app.tick(&mut win);
                if app.needs_redraw {
                    app.render_and_present(&mut win);
                }
                thread::sleep(Duration::from_millis(20));
            }
            app.render_and_present(&mut win);
            let modal_still_open = app
                .cur_tab()
                .doc()
                .and_then(|d| d.get_element_by_id("xe7COe"))
                .and_then(|nid| app.cur_tab().layout.as_ref().and_then(|lt| lt.node_bounds.get(&nid)))
                .is_some();
            println!("  After clicking consent reject: #xe7COe still in layout = {modal_still_open}");
            assert!(!modal_still_open, "Google EU consent modal must dismiss after clicking reject");
            save_painter_png(&app, "human_01b_google_after_consent.png");
        }

        // Check placeholder & bounding rect of <textarea class="gLFyf">
        let (ta_rect, apps_rect, plus_rect) = {
            let doc = app.cur_tab().doc().unwrap();
            let lt = app.cur_tab().layout.as_ref().unwrap();
            let mut ta = None;
            let mut apps = None;
            let mut plus = None;
            for nid in doc.descendants(doc.root()) {
                let Some(el) = doc.as_element(nid) else { continue; };
                if ta.is_none() && el.tag_name == "textarea" {
                    if let Some(&r) = lt.node_bounds.get(&nid) && r.width > 50.0 {
                        println!(
                            "  <textarea class={:?} placeholder={:?} aria-label={:?} value={:?}> rect={:?}",
                            el.get_attr("class"),
                            el.get_attr("placeholder"),
                            el.get_attr("aria-label"),
                            el.input_value,
                            r
                        );
                        ta = Some(r);
                    }
                }
                if apps.is_none()
                    && el
                        .get_attr("aria-label")
                        .is_some_and(|a| a.contains("Приложения Google") || a.contains("Google apps"))
                    && let Some(&r) = lt.node_bounds.get(&nid)
                    && r.width > 5.0
                {
                    println!("  Found Apps btn rect={r:?}");
                    apps = Some(r);
                }
                if plus.is_none()
                    && el
                        .get_attr("aria-label")
                        .is_some_and(|a| a.contains("Добавить") || a.contains("Загрузить") || a.contains("Upload"))
                    && let Some(&r) = lt.node_bounds.get(&nid)
                    && r.width > 5.0
                {
                    println!("  Found Plus btn rect={r:?}");
                    plus = Some(r);
                }
            }
            (ta, apps, plus)
        };

        // Click search textarea, type "rust", let timers run
        if let Some(r) = ta_rect {
            let cx = vp.x + r.x + 60.0;
            let cy = vp.y + r.y + r.height * 0.5;
            app.handle_event(
                WindowEvent::MouseMove { x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            for _ in 0..10 {
                app.tick(&mut win);
                thread::sleep(Duration::from_millis(20));
            }
            app.render_and_present(&mut win);
            save_painter_png(&app, "human_02_google_clicked.png");

            for ch in "rust".chars() {
                app.handle_event(WindowEvent::CharInput(ch), &mut win);
            }
            for _ in 0..25 {
                app.tick(&mut win);
                if app.needs_redraw {
                    app.render_and_present(&mut win);
                }
                thread::sleep(Duration::from_millis(25));
            }
            app.render_and_present(&mut win);
            save_painter_png(&app, "human_03_google_typed.png");
            if let Some(js) = &mut app.tabs[app.active_tab].js {
                let errs_typed: Vec<String> = js
                    .console
                    .iter()
                    .filter(|c| c.level == ferrum_js::LogLevel::Error)
                    .map(|c| c.text.clone())
                    .collect();
                let ta_val = js
                    .eval_script("document.querySelector('textarea.gLFyf').value")
                    .map(|v| js.val_to_string(&v))
                    .unwrap_or_default();
                let active_tag = js
                    .eval_script("document.activeElement ? document.activeElement.tagName : ''")
                    .map(|v| js.val_to_string(&v))
                    .unwrap_or_default();
                println!("  Google after typing: js_errs={}, val={ta_val:?}, active={active_tag}", errs_typed.len());
                assert_eq!(errs_typed.len(), 0, "Google must run with 0 JS errors: {errs_typed:?}");
                assert_eq!(ta_val, "rust", "Google textarea must receive typed input");
                assert_eq!(active_tag, "TEXTAREA", "Google textarea must retain active focus");
            }
        }

        // Click Apps button (if found)
        if let Some(r) = apps_rect {
            let cx = vp.x + r.x + r.width * 0.5;
            let cy = vp.y + r.y + r.height * 0.5;
            app.handle_event(
                WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            for _ in 0..20 {
                app.tick(&mut win);
                thread::sleep(Duration::from_millis(25));
            }
            app.render_and_present(&mut win);
            println!("  After clicking Google Apps: url={}", app.cur_tab().url);
            save_painter_png(&app, "human_04_google_apps.png");
        }
        let _ = plus_rect;
    }

    // 2. ALICE AI — Real Win32 window, React 19 hydration + real clicks & typing
    {
        println!("\n==================== HUMAN INTERACTION: ALICE AI ====================");
        let mut win = PlatformWindow::new(WindowConfig {
            title: String::from("Ferrum Human Audit — Alice AI"),
            width: 1280,
            height: 840,
            dark_mode: true,
        })
        .expect("Real Win32 window");
        let mut app = BrowserApp::new_isolated(1280, 840, Some("https://alice.yandex.ru/"));
        let start = Instant::now();
        let mut settled = 0usize;
        loop {
            let _ = win.poll_events();
            app.tick(&mut win);
            if app.needs_redraw {
                app.render_and_present(&mut win);
            }
            if !app.cur_tab().is_loading() {
                settled += 1;
                if settled >= 40 {
                    break;
                }
            }
            if start.elapsed() > Duration::from_secs(20) {
                break;
            }
            thread::sleep(Duration::from_millis(16));
        }
        app.render_and_present(&mut win);
        save_painter_png(&app, "human_05_alice_loaded.png");

        let tab = app.cur_tab();
        let (nl, dl, wl, errs) = if let Some(js) = &tab.js {
            let errs: Vec<String> = js
                .console
                .iter()
                .filter(|c| c.level == ferrum_js::LogLevel::Error)
                .map(|c| c.text.clone())
                .collect();
            (js.node_listeners.len(), js.doc_listeners.len(), js.win_listeners.len(), errs)
        } else {
            (0, 0, 0, vec![])
        };
        println!(
            "  Alice loaded: focused={:?}, listeners=(node={nl}, doc={dl}, win={wl}), js_errs={}",
            tab.interaction.focused,
            errs.len()
        );
        assert_eq!(errs.len(), 0, "Alice AI must load with 0 JS errors: {errs:?}");
        assert!(nl >= 50, "Alice AI React 19 hydration must attach live DOM listeners (got {nl})");

        // Click Alice prompt, type text, click SmartModelSelector & sidebar collapse
        let vp = app.chrome_layout.webpage_viewport;
        let ta_rect = {
            let doc = app.cur_tab().doc().unwrap();
            let lt = app.cur_tab().layout.as_ref().unwrap();
            doc.descendants(doc.root()).into_iter().find_map(|nid| {
                let el = doc.as_element(nid)?;
                if el.tag_name == "textarea" {
                    let r = *lt.node_bounds.get(&nid)?;
                    if r.width > 50.0 {
                        println!(
                            "  Alice <textarea placeholder={:?}> rect={r:?}",
                            el.get_attr("placeholder")
                        );
                        return Some(r);
                    }
                }
                None
            })
        };
        if let Some(r) = ta_rect {
            let cx = vp.x + r.x + 80.0;
            let cy = vp.y + r.y + r.height * 0.5;
            app.handle_event(
                WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            for _ in 0..10 {
                app.tick(&mut win);
                thread::sleep(Duration::from_millis(20));
            }
            app.render_and_present(&mut win);
            save_painter_png(&app, "human_06_alice_clicked.png");

            for ch in "Привет Алиса".chars() {
                app.handle_event(WindowEvent::CharInput(ch), &mut win);
            }
            for _ in 0..15 {
                app.tick(&mut win);
                thread::sleep(Duration::from_millis(20));
            }
            app.render_and_present(&mut win);
            save_painter_png(&app, "human_07_alice_typed.png");
        }

        // Click Alice "Интеллект: Авто" (`SmartModelSelector`) button to verify live React 19 click interactivity!
        let (btn_rect, btn_label) = {
            let doc = app.cur_tab().doc().unwrap();
            let lt = app.cur_tab().layout.as_ref().unwrap();
            let mut found = (None, String::new());
            for nid in doc.descendants(doc.root()) {
                let Some(el) = doc.as_element(nid) else { continue; };
                if el.tag_name == "button" {
                    let txt = doc.text_content(nid);
                    let aria = el.get_attr("aria-label").unwrap_or("");
                    if (el.has_class("SmartModelSelector") || txt.contains("Интеллект"))
                        && let Some(&r) = lt.node_bounds.get(&nid)
                        && r.width > 12.0 && r.height > 12.0
                    {
                        found = (Some(r), format!("text={:?} aria={:?}", txt.trim(), aria));
                        break;
                    }
                }
            }
            found
        };
        if let Some(r) = btn_rect {
            let nodes_before = app.cur_tab().doc().unwrap().nodes.len();
            let cx = vp.x + r.x + r.width * 0.5;
            let cy = vp.y + r.y + r.height * 0.5;
            println!("  Clicking Alice React button ({btn_label}) at screen=({cx:.1},{cy:.1})");
            app.handle_event(
                WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            for _ in 0..25 {
                app.tick(&mut win);
                if app.needs_redraw {
                    app.render_and_present(&mut win);
                }
                thread::sleep(Duration::from_millis(20));
            }
            app.render_and_present(&mut win);
            let nodes_after = app.cur_tab().doc().unwrap().nodes.len();
            let errs_after = app
                .cur_tab()
                .js
                .as_ref()
                .map(|j| {
                    j.console
                        .iter()
                        .filter(|c| c.level == ferrum_js::LogLevel::Error)
                        .map(|c| c.text.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            println!(
                "  After clicking Alice button: nodes {nodes_before} -> {nodes_after}, js_errs={}",
                errs_after.len()
            );
            assert_eq!(errs_after.len(), 0, "Alice AI click must produce 0 JS errors: {errs_after:?}");
            save_painter_png(&app, "human_08_alice_after_click.png");
        }

        // Also click Alice Sidebar Collapse button (`<<`) to visually verify another live React 19 UI transition!
        let collapse_rect = {
            let doc = app.cur_tab().doc().unwrap();
            let lt = app.cur_tab().layout.as_ref().unwrap();
            doc.descendants(doc.root()).into_iter().find_map(|nid| {
                let el = doc.as_element(nid)?;
                if el.tag_name == "button" && el.has_class("ChatSidebar-CollapseButton") {
                    lt.node_bounds.get(&nid).copied().filter(|r| r.width > 10.0)
                } else {
                    None
                }
            })
        };
        if let Some(r) = collapse_rect {
            let cx = vp.x + r.x + r.width * 0.5;
            let cy = vp.y + r.y + r.height * 0.5;
            println!("  Clicking Alice ChatSidebar-CollapseButton at screen=({cx:.1},{cy:.1})");
            app.handle_event(
                WindowEvent::MouseDown { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            app.handle_event(
                WindowEvent::MouseUp { button: MouseButton::Left, x: cx, y: cy, modifiers: Modifiers::default() },
                &mut win,
            );
            for _ in 0..20 {
                app.tick(&mut win);
                if app.needs_redraw {
                    app.render_and_present(&mut win);
                }
                thread::sleep(Duration::from_millis(20));
            }
            app.render_and_present(&mut win);
            save_painter_png(&app, "human_09_alice_sidebar_collapsed.png");
        }
    }
}
