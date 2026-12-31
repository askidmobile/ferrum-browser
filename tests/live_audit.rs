//! Live Web Compatibility, Heavy-Site Performance, HTTP Cache/Cookie & BadSSL TLS Security Audit.
//!
//! Run with:
//!   cargo test --release --test live_audit -- --ignored --nocapture

use ferrum_css::{compute_styles, parse_stylesheet, InteractionState, MediaViewport};
use ferrum_html::parse_html;
use ferrum_layout::{build_layout_tree, paint_webpage, LayoutContext, PaintWebpageParams, Rect};
use ferrum_net::{HttpClient, Url};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;
use std::time::Instant;

#[test]
#[ignore]
fn probe_live_sites_and_badssl() {
    let client = HttpClient::new();

    println!("=== 1. BadSSL TLS Vulnerability Verification (MUST REJECT ALL) ===");
    let must_reject = [
        "https://expired.badssl.com/",
        "https://wrong.host.badssl.com/",
        "https://self-signed.badssl.com/",
        "https://untrusted-root.badssl.com/",
        "https://revoked.badssl.com/",
        "https://tls-v1-0.badssl.com:1010/",
        "https://tls-v1-1.badssl.com:1011/",
        "https://rc4.badssl.com/",
        "https://dh480.badssl.com/",
    ];
    for bad in must_reject {
        let u = Url::parse(bad).unwrap();
        let res = client.fetch_url(&u);
        println!("  [REJECT CHECK] {bad} -> {:?}", res.as_ref().map(|r| r.status));
        assert!(
            res.is_err(),
            "SECURITY FAILURE: BadSSL endpoint {bad} MUST be rejected, got {:?}",
            res.map(|r| r.status)
        );
    }

    println!("\n=== 2. Valid Modern TLS Verification (MUST SUCCEED) ===");
    for good in [
        "https://sha256.badssl.com/",
        "https://tls-v1-2.badssl.com:1012/",
    ] {
        let u = Url::parse(good).unwrap();
        let res = client.fetch_url(&u);
        println!(
            "  [VALID TLS] {good} -> {:?}",
            res.as_ref().map(|r| (r.status, r.tls_info.as_deref()))
        );
        assert!(
            res.as_ref().is_ok_and(|r| r.status == 200),
            "Valid modern TLS endpoint {good} should succeed"
        );
    }

    println!("\n=== 3. Real-World & Heavy Website Render Benchmark ===");
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(1280, 820);

    for site in [
        "https://example.com/",
        "https://news.ycombinator.com/",
        "https://html.duckduckgo.com/html/?q=rust+browser",
        "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        "https://github.com/rust-lang/rust",
    ] {
        let u = Url::parse(site).unwrap();
        let t0 = Instant::now();
        match client.fetch_url(&u) {
            Ok(resp) => {
                let net_ms = t0.elapsed().as_millis();
                let html = resp.text();
                let t_parse = Instant::now();
                let doc = parse_html(&html);
                let parse_ms = t_parse.elapsed().as_millis();

                let mut sheets = Vec::new();
                for nid in doc.descendants(doc.root()) {
                    if let Some(el) = doc.as_element(nid)
                        && el.tag_name == "style"
                    {
                        sheets.push(parse_stylesheet(&doc.text_content(nid)));
                    }
                }
                let rule_count: usize = sheets.iter().map(|s| s.rules.len()).sum();

                let t_css = Instant::now();
                let styles = compute_styles(
                    &doc,
                    &sheets,
                    MediaViewport {
                        width: 1280.0,
                        height: 820.0,
                        dark_mode: false,
                        reduced_motion: false,
                    },
                    &InteractionState::default(),
                );
                let css_ms = t_css.elapsed().as_millis();

                let t_lay = Instant::now();
                let imgs = HashMap::new();
                let tree = build_layout_tree(LayoutContext {
                    doc: &doc,
                    styles: &styles,
                    fonts: &mut fonts,
                    images: &imgs,
                    viewport_w: 1280.0,
                    viewport_h: 820.0,
                });
                let lay_ms = t_lay.elapsed().as_millis();

                let t_paint = Instant::now();
                let mut svg_cache = HashMap::new();
                paint_webpage(
                    &mut painter,
                    &mut fonts,
                    PaintWebpageParams {
                        frame_surfaces: None,
                        doc: &doc,
                        layout: &tree,
                        styles: &styles,
                        images: &imgs,
                        svg_cache: &mut svg_cache,
                        viewport_rect: Rect {
                            x: 0.0,
                            y: 0.0,
                            width: 1280.0,
                            height: 820.0,
                        },
                        scroll_x: 0.0,
                        scroll_y: 0.0,
                        zoom: 1.0,
                        animation_time_ms: 0.0,
                        focused_node: None,
                        caret_visible: true,
                        caret_rect: None,
                        search_matches: &[],
                        active_match_idx: None,
                        selection_rects: &[],
                        inspected_node: None,
                        elem_scroll_y: None,
                    },
                );
                let paint_ms = t_paint.elapsed().as_millis();

                println!(
                    "  [OK {}] {} | bytes={} | nodes={} | rules={} | height={:.0}px | csp={} | tls={} | net={}ms parse={}ms css={}ms layout={}ms paint={}ms",
                    resp.status,
                    site,
                    resp.body.len(),
                    doc.nodes.len(),
                    rule_count,
                    tree.content_height,
                    resp.csp.is_some(),
                    resp.tls_info.as_deref().unwrap_or("-"),
                    net_ms,
                    parse_ms,
                    css_ms,
                    lay_ms,
                    paint_ms
                );
                assert!(resp.status < 400, "Unexpected status on {site}");
                assert!(doc.nodes.len() > 10, "Document too small on {site}");
            }
            Err(e) => {
                println!("  [ERR] {site} -> {e}");
                panic!("Failed fetching live site {site}: {e}");
            }
        }
    }

    println!("\n=== 4. Live HTTP Cache Re-Fetch Verification ===");
    let u = Url::parse("https://example.com/").unwrap();
    let t_cached = Instant::now();
    let r2 = client.fetch_url(&u).expect("second fetch of example.com");
    let cached_ms = t_cached.elapsed().as_millis();
    let stats = client.cache.stats();
    println!(
        "  Second fetch example.com -> status={} from_cache={} elapsed={}ms | cache stats={:?} | cookies={}",
        r2.status,
        r2.from_cache,
        cached_ms,
        stats,
        client.cookies.total_count()
    );
    assert_eq!(r2.status, 200);
    assert!(
        r2.from_cache || stats.hits > 0 || stats.revalidations > 0,
        "Expected second fetch of example.com to hit HTTP cache or revalidate via 304 (stats={stats:?})"
    );
}

#[test]
#[ignore]
fn audit_real_site_js_execution() {
    use ferrum_js::parser::parse_script;
    use ferrum_js::JsRuntime;
    let client = HttpClient::new();

    for (name, url_str) in [
        ("google", "https://www.google.com/"),
        ("alice", "https://alice.yandex.ru/"),
    ] {
        println!("\n============================================================");
        println!("=== JS ENGINE HONEST AUDIT: {name} ({url_str}) ===");
        let url = Url::parse(url_str).unwrap();
        let resp = client.fetch_url(&url).expect("fetch");
        let html = resp.text();
        let doc = parse_html(&html);
        let base = doc
            .base_href()
            .and_then(|b| resp.final_url.join(&b).ok())
            .unwrap_or_else(|| resp.final_url.clone());

        let mut rt = JsRuntime::new(doc.clone(), resp.final_url.clone(), client.clone());
        if name == "google" {
            let _ = rt.eval_script("this._hd = {_DumpException: function(e){ console.error('CAUGHT_HD:', e); }}; this.gbar_ = {_DumpException: function(e){ console.error('CAUGHT_GBAR:', e); }};");
        }
        let mut inline_total = 0usize;
        let mut inline_parse_ok = 0usize;
        let mut inline_run_ok = 0usize;
        let mut ext_total = 0usize;
        let mut ext_parse_ok = 0usize;
        let mut ext_run_ok = 0usize;

        for nid in doc.descendants(doc.root()) {
            let Some(el) = doc.as_element(nid) else {
                continue;
            };
            if el.tag_name != "script" {
                continue;
            }
            let stype = el.get_attr("type").unwrap_or("").to_ascii_lowercase();
            let is_js = stype.is_empty()
                || stype.contains("javascript")
                || stype.contains("ecmascript")
                || stype == "module";
            if !is_js {
                continue;
            }
            if let Some(src) = el.get_attr("src").filter(|s| !s.trim().is_empty()) {
                if name == "google" {
                    let _ = rt.eval_script("this.gbar_ = this.gbar_ || {}; this.gbar_._DumpException = function(e){ console.error('CAUGHT_GBAR:', e); };");
                }
                ext_total += 1;
                if let Ok(u) = base.join(src) {
                    match client.fetch_url(&u) {
                        Ok(r) if r.status < 400 => {
                            let code = r.text();
                            match parse_script(&code) {
                                Ok(_) => {
                                    ext_parse_ok += 1;
                                    match rt.eval_script(&code) {
                                        Ok(_) => ext_run_ok += 1,
                                        Err(e) => println!("  [EXT RUN ERR] {} ({}B): {e}", &src[..src.len().min(70)], code.len()),
                                    }
                                }
                                Err(e) => println!("  [EXT PARSE ERR] {} ({}B): {e}", &src[..src.len().min(70)], code.len()),
                            }
                        }
                        Ok(r) => println!("  [EXT HTTP {}] {}", r.status, &src[..src.len().min(70)]),
                        Err(e) => println!("  [EXT NET ERR] {}: {e}", &src[..src.len().min(70)]),
                    }
                }
            } else {
                let code = doc.text_content(nid);
                if code.trim().is_empty() {
                    continue;
                }
                inline_total += 1;
                match parse_script(&code) {
                    Ok(_) => {
                        inline_parse_ok += 1;
                        match rt.eval_script(&code) {
                            Ok(_) => inline_run_ok += 1,
                            Err(e) => println!("  [INLINE #{inline_total} RUN ERR] ({}B): {e}", code.len()),
                        }
                    }
                    Err(e) => println!("  [INLINE #{inline_total} PARSE ERR] ({}B): {e}", code.len()),
                }
            }
        }
        println!(
            "SUMMARY {name}: inline={inline_run_ok}/{inline_parse_ok}/{inline_total} (run/parse/total), ext={ext_run_ok}/{ext_parse_ok}/{ext_total}, listeners: node={} doc={} win={}",
            rt.node_listeners.len(),
            rt.doc_listeners.len(),
            rt.win_listeners.len(),
        );
        for c in &rt.console {
            if c.level == ferrum_js::LogLevel::Error {
                println!("  [CONSOLE ERR] {}", c.text);
            }
        }
    }
}
