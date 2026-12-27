//! All font fixtures are constructed here. No installed typeface, network
//! access or downloaded assets are needed to decode the test letter.
mod common;

use ferrum_browser::app::BrowserApp;
use ferrum_net::{CspPolicy, HttpClient, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
use ferrum_render::{FontSystem, TrueTypeFont, text::WebFace};
use std::time::{Duration, Instant};

fn words(values: &[u16]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_be_bytes()).collect()
}

fn triangle() -> Vec<u8> {
    // A single triangular "A" with 500 units advance at 400 weight.
    // The variation expands the base and advance by 100 units at 800.
    let mut head = vec![0; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[4..8].copy_from_slice(&words(&[800, (-200i16) as u16]));
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
    let maxp = words(&[1, 0, 2]);
    let cmap = words(&[
        0, 1, 3, 10, 0, 12, 12, 0, 0, 28, 0, 0, 0, 1, 0, 65, 0, 65, 0, 1,
    ]);
    let hmtx = vec![3, 1, 244, 1, 244];
    let mut glyf = words(&[0, 0, 2, 0]);
    for len in [4u32, 1, 3, 5, 0, 4, 0] {
        glyf.extend(len.to_be_bytes());
    }
    glyf.extend(words(&[0, 1]));
    glyf.extend([3, 0, 13, 94, 0, 144, 199, 187, 0, 0, 0, 0, 0]);
    let mut fvar = words(&[1, 0, 16, 2, 1, 20, 0, 8]);
    fvar.extend(b"wght");
    fvar.extend(words(&[400, 0, 400, 0, 800, 0, 0, 256]));
    let mut gvar = words(&[1, 0, 1, 0, 0, 26, 2, 0, 0, 26, 0, 0, 10]);
    gvar.extend(words(&[1, 10, 9, 0x8000, 0x4000]));
    gvar.extend([6, 0, 100, 50, 0, 100, 0, 0, 0x86, 0]);

    let mut bytes = vec![0; 48];
    bytes[..4].copy_from_slice(b"wOF2");
    bytes[4..8].copy_from_slice(&65536u32.to_be_bytes());
    bytes[12..14].copy_from_slice(&9u16.to_be_bytes());
    let mut raw = Vec::new();
    let mut total = 12 + 16 * 9;
    for (code, table, transformed) in [
        (0, cmap, None),
        (1, head, None),
        (2, hhea, None),
        (67, hmtx, Some(8)),
        (4, maxp, None),
        (10, glyf, Some(22)),
        (11, vec![], Some(6)),
        (47, fvar, None),
        (48, gvar, None),
    ] {
        let len = transformed.unwrap_or(table.len());
        total += len.next_multiple_of(4);
        bytes.extend([code, len as u8]);
        if transformed.is_some() {
            bytes.push(table.len() as u8);
        }
        raw.extend(table);
    }
    // One uncompressed RFC 7932 meta-block with a final empty block.
    let block = (((raw.len() as u32 - 1) << 4) | (1 << 20)).to_le_bytes();
    bytes[16..20].copy_from_slice(&(total as u32).to_be_bytes());
    bytes[20..24].copy_from_slice(&(raw.len() as u32 + 4).to_be_bytes());
    bytes.extend_from_slice(&block[..3]);
    bytes.extend(raw);
    bytes.push(3);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let size = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&size.to_be_bytes());
    bytes
}

#[test]
fn variable_woff2_reconstructs_glyphs_metrics_and_cached_instances() {
    let bytes = triangle();
    let font = TrueTypeFont::from_bytes(bytes.clone()).unwrap();
    assert_eq!(font.glyph_index('A'), 1);
    assert_eq!(font.glyph_index('B'), 0);
    // The unpacked sfnt buffer is exposed and reparses identically without
    // going through WOFF2 decompression again (T030-2 artifact format).
    let sfnt: std::sync::Arc<[u8]> = std::sync::Arc::from(font.sfnt_data());
    let reparsed = TrueTypeFont::from_sfnt_data(sfnt.clone()).unwrap();
    assert_eq!(reparsed.glyph_index('A'), 1);
    assert_eq!(reparsed.glyph_index('B'), 0);
    assert_eq!(reparsed.sfnt_data(), font.sfnt_data());
    assert_eq!(reparsed.units_per_em, font.units_per_em);
    assert_eq!(reparsed.glyph_h_metrics(1), font.glyph_h_metrics(1));
    // A WOFF2 container is not accepted by the sfnt-only constructor.
    let woff2: std::sync::Arc<[u8]> = bytes.clone().into();
    assert!(TrueTypeFont::from_sfnt_data(woff2).is_err());
    let mut system = FontSystem::new();
    assert!(system.register_web_font("Test", bytes));
    let mut ink = 0;
    for (weight, advance) in [(400, 10.), (600, 11.), (800, 12.)] {
        let g = system.get_glyph('A', "Test", 20., weight, false);
        assert!((g.advance_width - advance).abs() < 0.01);
        assert_eq!((g.width, g.height), (advance as u32 - 2, 14));
        let area = g.bitmap.iter().map(|&a| u32::from(a)).sum::<u32>();
        assert!(area > ink);
        assert!((area as f32 / 255. - 0.5 * g.width as f32 * g.height as f32).abs() < 0.5);
        ink = area;
    }
    assert_eq!(system.measure_text("AAA", "Test", 20., 400, false, 0.), 30.);
    assert!(
        WebFace::score(400, false, (500, 500), false)
            < WebFace::score(400, false, (300, 300), false)
    );
    assert!(
        WebFace::score(600, false, (700, 700), false)
            < WebFace::score(600, false, (500, 500), false)
    );
}

#[test]
fn width_axis_affects_layout_and_paint_without_poisoning_other_runs() {
    let mut bytes = triangle();
    let at = bytes.windows(4).position(|b| b == b"wght").unwrap();
    bytes[at..at + 4].copy_from_slice(b"wdth");
    bytes[at + 4..at + 16].copy_from_slice(&words(&[100, 0, 100, 0, 200, 0]));
    let mut system = FontSystem::new();
    assert!(system.register_web_font("Test", bytes));
    let doc = ferrum_html::parse_html(
        "<div id=normal></div><div id=wide><span id=child></span><span id=reset></span></div>",
    );
    let sheet = ferrum_css::parse_stylesheet(
        r#"div { font: 20px Test }
        #wide { font-variation-settings: "ROND" 0, "wdth" 120, "wdth" 200 }
        #reset { font-variation-settings: normal }"#,
    );
    let styles =
        ferrum_css::compute_styles(&doc, &[sheet], Default::default(), &Default::default());
    let mut ink = Vec::new();
    for (id, w) in [
        ("normal", 30.),
        ("wide", 36.),
        ("reset", 30.),
        ("child", 36.),
        ("normal", 30.),
    ] {
        let style = &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(system.measure_style("AAA", style), w);
        let mut painter = ferrum_render::Painter::new(60, 32);
        assert_eq!(
            painter.draw_styled_text(&mut system, 1., 22., "AAA", style, 1., [0, 0, 0, 255]),
            w
        );
        ink.push(painter.pixels);
    }
    assert_ne!(ink[0], ink[1]);
    assert_eq!(ink[0], ink[2]);
    assert_eq!(ink[1], ink[3]);
    assert_eq!(ink[0], ink[4]);
}

#[test]
fn computed_ch_constraints_match_layout_but_inline_css_retains_units() {
    let mut rt = ferrum_js::JsRuntime::new(
        ferrum_html::parse_html("<!doctype html><body><div id='target' style='font:20px monospace;max-width:12ch;min-height:3ch;letter-spacing:2px'>text</div></body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    let value = rt.eval_script(r#"
        const box = document.getElementById("target");
        const st = getComputedStyle(box);
        st.maxWidth.endsWith("px") && st.minHeight.endsWith("px") &&
            Math.abs(parseFloat(st.maxWidth) - 4 * parseFloat(st.minHeight)) < 0.01 &&
            parseFloat(st.maxWidth) > 50 && box.style.maxWidth === "12ch"
    "#).unwrap();
    assert_eq!(rt.val_to_string(&value), "true");
}

#[test]
fn rejects_truncated_streams_and_invalid_table_lengths() {
    let original = triangle();
    for length in 0..original.len() - 3 {
        let mut b = original[..length].to_vec();
        if b.len() >= 12 {
            b[8..12].copy_from_slice(&(length as u32).to_be_bytes());
        }
        assert!(TrueTypeFont::from_bytes(b).is_err());
    }
    for (index, b) in [(49, 128), (50, 0), (59, 255), (62, 2)] {
        let mut bytes = original.clone();
        bytes[index] = b;
        assert!(TrueTypeFont::from_bytes(bytes).is_err(), "byte {index}");
    }
}

#[test]
fn font_cors_and_csp_are_enforced_at_every_origin() {
    let (base, server) = common::server(2, |req| {
        assert!(req.contains("Origin: http://example.test\r\n"));
        assert!(!req.contains("Cookie:"));
        let headers = if req.starts_with("GET /ok ") {
            "Access-Control-Allow-Origin: *\r\n"
        } else {
            ""
        };
        common::response("200 OK", headers, "font")
    });
    let origin = Url::parse("http://example.test/").unwrap();
    let http = HttpClient::new();
    let url = Url::parse(&format!("{base}/ok")).unwrap();
    let policy = CspPolicy::parse("font-src 'none'; connect-src *");
    assert!(
        http.fetch_font(url.clone(), &origin, Some(&policy))
            .is_err()
    );
    let _ = http.cookies.store_from_header(&url, "test=private; Path=/");
    assert!(http.fetch_font(url, &origin, None).is_ok());
    assert!(
        http.fetch_font(Url::parse(&base).unwrap(), &origin, None)
            .is_err()
    );
    server.join().unwrap();
}

// Serve the font once, across an origin boundary. The stylesheet uses
// different paths from the page and exposes two names for the same file.
#[test]
fn document_fonts_use_css_base_and_do_not_override_browser_ui() {
    let (assets, css) = common::server_bytes(2, |req, _| {
        if req.starts_with("GET /styles/site.css ") {
            common::response("200 OK","Content-Type: text/css\r\n",r#"
            @font-face {font-family: "Segoe UI";font-weight:400 800;src:url(letter.woff2)}
            @font-face {font-family: "Second";font-weight:400 800;src:url(letter.woff2)}
            @font-face {font-family: "Second";font-weight:400 800;unicode-range:U+500;src:url(unused.woff2)}
            span,p {font:400 20px "Segoe UI"}
            #test {font:800 20px Second}
            "#).into_bytes()
        } else {
            assert!(req.starts_with("GET /styles/letter.woff2 "), "{req}");
            assert!(req.contains("Origin: http://127.0.0.1:"));
            let bytes = triangle();
            let mut resp=format!("HTTP/1.1 200 OK\r\nContent-Type: font/woff2\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).into_bytes();
            resp.extend(bytes);
            resp
        }
    });
    let (site, server) = common::server(1, move |_| {
        common::response(
            "200 OK",
            "Content-Type: text/html\r\n",
            &format!(
                r#"<!doctype html><link rel="stylesheet" href="{assets}/styles/site.css"><p>AAA<span id="test">AA</span></p>"#
            ),
        )
    });
    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(800, 600, Some(&site));
    let ui_width = app
        .fonts
        .measure_text("AAA", "Segoe UI", 20., 400, false, 0.);
    let start = Instant::now();
    loop {
        app.tick(&mut window);
        if app.needs_redraw {
            app.render_and_present(&mut window);
        }
        if !app.cur_tab().is_loading() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(6));
        std::thread::sleep(Duration::from_millis(1));
    }
    server.join().unwrap();
    css.join().unwrap();
    let js = app.cur_tab_mut().js.as_mut().unwrap();
    assert_eq!(
        js.fonts
            .measure_text("AAA", "Segoe UI", 20., 400, false, 0.),
        30.
    );
    assert_eq!(
        js.fonts.measure_text("AA", "Second", 20., 800, false, 0.),
        24.
    );
    assert_eq!(
        app.fonts
            .measure_text("AAA", "Segoe UI", 20., 400, false, 0.),
        ui_width
    );
    assert_eq!(
        app.cur_tab()
            .net_logs
            .iter()
            .filter(|r| r.url.ends_with(".woff2"))
            .count(),
        1
    );
}
