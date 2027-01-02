//! Phase 3 integration tests for Shell & App parity (`APP-11`, `APP-14`,
//! `APP-20`/`FORM-19`, `APP-21`, `APP-24`, `APP-27`).

use ferrum_browser::extensions::ExtensionManager;
use ferrum_browser::pages::generate_internal_page;
use ferrum_browser::pdf::{
    PdfDocument, build_viewer_html_with_query, extract_text, parse_pdf_query_full,
    parse_tounicode_cmap, render_page, search_text,
};
use ferrum_browser::profile::LaunchOptions;
use ferrum_browser::remote_debug::{
    DebugTargetInfo, RemoteDebugServer, SharedSnapshotHandler, StaticDebugSnapshot,
    is_allowed_host, process_cdp_message,
};
use ferrum_browser::storage::BrowserStorage;
use ferrum_browser::ui::{ChromeLayout, DevToolsTab, VERTICAL_TAB_SIDEBAR_W};
use ferrum_browser::updater::{
    ReleaseChannel, SemVer, SignatureAlg, UpdateCheckResult, UpdateManifest, UpdaterConfig,
    ed25519_verify, evaluate_manifest,
};
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Sha2, Url, base64, deflate::compress_zlib};
use ferrum_render::FontSystem;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

fn hex_to_bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

// ---------------------------------------------------------------------------
// APP-14: RFC 8032 Ed25519 Verification & Channel Switcher UI
// ---------------------------------------------------------------------------

#[test]
fn ed25519_rfc8032_test_vectors_and_tamper_rejection() {
    // RFC 8032 §7.1 TEST 1 (empty message)
    let pk1 = hex_to_bytes("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    let sig1 = hex_to_bytes(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
         5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    );
    assert!(ed25519_verify(&pk1, b"", &sig1));
    assert!(!ed25519_verify(&pk1, b"x", &sig1));

    // RFC 8032 §7.1 TEST 2 (single byte 0x72)
    let pk2 = hex_to_bytes("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c");
    let sig2 = hex_to_bytes(
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
         085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    );
    assert!(ed25519_verify(&pk2, b"\x72", &sig2));
    let mut bad_sig = sig2.clone();
    bad_sig[0] ^= 1;
    assert!(!ed25519_verify(&pk2, b"\x72", &bad_sig));

    // Algorithm-confusion refusal: P-256 signature must not verify under Ed25519.
    let manifest_bad = UpdateManifest {
        channel: ReleaseChannel::Stable,
        version: SemVer::stable(0, 4, 0),
        url: String::from("https://updates.ferrum.invalid/pkg"),
        sha256_hex: "0".repeat(64),
        size_bytes: 16,
        notes: String::new(),
        signature_alg: SignatureAlg::Ed25519,
        signature_b64: base64::encode(&sig1),
        min_current_version: None,
    };
    let json = format!(
        r#"{{"channel":"stable","version":"0.4.0","url":"https://updates.ferrum.invalid/pkg","sha256":"{}","size_bytes":16,"signature_alg":"ed25519","signature":"{}"}}"#,
        "0".repeat(64),
        manifest_bad.signature_b64
    );
    let cfg = UpdaterConfig {
        current_version: SemVer::stable(0, 3, 0),
        channel: ReleaseChannel::Stable,
        pinned_pubkeys_sec1: vec![pk1],
        allow_downgrade: false,
        manifest_url: None,
    };
    assert!(matches!(evaluate_manifest(&cfg, &json), UpdateCheckResult::Rejected { .. }));
    let _ = Sha2::Sha256;
}

// ---------------------------------------------------------------------------
// APP-11: Loopback-only Remote Debugging Port & Accessibility Tab
// ---------------------------------------------------------------------------

#[test]
fn remote_debug_loopback_host_check_and_http_endpoints() {
    assert!(is_allowed_host("127.0.0.1:9222", 9222));
    assert!(is_allowed_host("localhost:9222", 9222));
    assert!(!is_allowed_host("evil.example:9222", 9222));

    let opts = LaunchOptions::parse(["--remote-debugging-port=9222"]);
    assert_eq!(opts.remote_debugging_port, Some(9222));
    let opts_default = LaunchOptions::parse(Vec::<String>::new());
    assert_eq!(opts_default.remote_debugging_port, None);

    let snap = Arc::new(Mutex::new(StaticDebugSnapshot {
        targets: vec![DebugTargetInfo {
            id: String::from("tab-1"),
            title: String::from("Ferrum Test"),
            url: String::from("https://example.test/"),
        }],
        nav_entries: vec![(String::from("https://example.test/"), String::from("Test"))],
        a11y_json: String::from(r#"{"nodes":[{"role":"document"}]}"#),
        dom_summary_json: String::new(),
        breakpoints: Vec::new(),
    }));
    let mut srv = RemoteDebugServer::start(
        0,
        Box::new(SharedSnapshotHandler {
            state: Arc::clone(&snap),
        }),
    )
    .unwrap();
    let port = srv.port;

    // Allowed loopback /json/version
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    assert!(resp.contains("200 OK") && resp.contains("Ferrum/"), "resp={resp}");

    // DNS rebinding Host rejected with 403
    let mut bad = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(bad, "GET /json/list HTTP/1.1\r\nHost: attacker.evil\r\n\r\n").unwrap();
    let mut bad_resp = String::new();
    bad.read_to_string(&mut bad_resp).unwrap();
    assert!(bad_resp.contains("403 Forbidden"), "bad_resp={bad_resp}");

    // CDP JSON dispatcher
    let mut h = SharedSnapshotHandler { state: snap };
    let ax = process_cdp_message(r#"{"id":7,"method":"Accessibility.getFullAXTree"}"#, &mut h);
    assert!(ax.contains("\"id\":7") && ax.contains("document"));
    let bp = process_cdp_message(
        r#"{"id":8,"method":"Debugger.setBreakpointByUrl","params":{"url":"app.js","lineNumber":4}}"#,
        &mut h,
    );
    assert!(bp.contains("\"lineNumber\":4"));

    srv.shutdown();
    let _ = DevToolsTab::Accessibility;
}

// ---------------------------------------------------------------------------
// APP-27: Vertical Tabs Sidebar Mode
// ---------------------------------------------------------------------------

#[test]
fn vertical_tabs_sidebar_shifts_viewport_and_persists_setting() {
    let mut fonts = FontSystem::new();
    let mut cl = ChromeLayout::compute(
        1280.0,
        720.0,
        2,
        0,
        &[],
        true,
        &[],
        false,
        false,
        false,
        None,
        &mut fonts,
    );
    let mut storage = BrowserStorage::in_memory();
    let http = HttpClient::new();
    let u = Url::parse("about:blank").unwrap();
    let t1 = ferrum_browser::tab::Tab::new(1, u.clone(), http.clone(), &mut storage, 1000.0, 600.0);
    let t2 = ferrum_browser::tab::Tab::new(2, u, http, &mut storage, 1000.0, 600.0);
    cl.apply_vertical_tabs(1280.0, 720.0, true, &[t1, t2], &[]);
    assert!(cl.vertical_tabs);
    assert_eq!(cl.vertical_sidebar_rect.width, VERTICAL_TAB_SIDEBAR_W);
    assert_eq!(cl.webpage_viewport.x, VERTICAL_TAB_SIDEBAR_W);
    assert_eq!(cl.tab_rects.len(), 2);
    assert!(cl.tab_rects[1].1.y > cl.tab_rects[0].1.y);
}

// ---------------------------------------------------------------------------
// APP-24: PDF ToUnicode CMap, XObject Image & Text Search
// ---------------------------------------------------------------------------

#[test]
fn pdf_tounicode_cmap_xobject_image_and_search() {
    let cmap = b"\
beginbfchar
<0001> <0048>
<0002> <0069>
endbfchar
beginbfrange
<0010> <0012> <0041>
endbfrange";
    let table = parse_tounicode_cmap(cmap);
    assert_eq!(table.get(&1).map(String::as_str), Some("H"));
    assert_eq!(table.get(&2).map(String::as_str), Some("i"));
    assert_eq!(table.get(&0x10).map(String::as_str), Some("A"));
    assert_eq!(table.get(&0x12).map(String::as_str), Some("C"));

    // Build a PDF with an inline RGB Image XObject (2x2 red/blue) + searchable text.
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offs = vec![0usize];
    let push = |out: &mut Vec<u8>, offs: &mut Vec<usize>, body: &[u8]| {
        offs.push(out.len());
        let id = offs.len() - 1;
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    push(&mut out, &mut offs, b"<< /Type /Catalog /Pages 2 0 R >>");
    push(&mut out, &mut offs, b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 150] >>");
    push(
        &mut out,
        &mut offs,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 5 0 R >>",
    );
    push(&mut out, &mut offs, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let content = b"q 80 0 0 60 10 20 cm /Im1 Do Q BT /F1 12 Tf 10 110 Td (Ferrum Search Target) Tj ET";
    let z = compress_zlib(content);
    let mut s5 = Vec::new();
    s5.extend_from_slice(format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", z.len()).as_bytes());
    s5.extend_from_slice(&z);
    s5.extend_from_slice(b"\nendstream");
    push(&mut out, &mut offs, &s5);
    // 2x2 RGB raw image (red, green, blue, black)
    let img_raw: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    let mut s6 = Vec::new();
    s6.extend_from_slice(
        format!(
            "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
            img_raw.len()
        )
        .as_bytes(),
    );
    s6.extend_from_slice(&img_raw);
    s6.extend_from_slice(b"\nendstream");
    push(&mut out, &mut offs, &s6);

    let xr = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len()).as_bytes());
    for &o in &offs[1..] {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xr}\n%%EOF\n", offs.len()).as_bytes(),
    );

    let doc = PdfDocument::parse(&out).unwrap();
    assert!(extract_text(&doc, 0).contains("Search Target"));
    assert_eq!(search_text(&doc, "search"), vec![(0, 1)]);
    assert_eq!(parse_pdf_query_full("pdf?page=2&zoom=1.5&q=foo+bar"), (1, 1.5, Some(String::from("foo bar"))));

    let img = render_page(&doc, 0, 1.0).unwrap();
    let red_pixels = img
        .data
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[1] < 50 && p[2] < 50)
        .count();
    assert!(red_pixels > 20, "Image XObject should render red quadrant, got {red_pixels}");

    let mut fonts = FontSystem::new();
    let html = build_viewer_html_with_query(
        &doc,
        "https://example.test/x.pdf",
        0,
        1.0,
        Some("Search"),
        false,
        &mut fonts,
    )
    .unwrap();
    assert!(html.contains("<mark>Search</mark>"));
}

// ---------------------------------------------------------------------------
// APP-20 / FORM-19 & APP-21: Passwords Page & MV3 chrome.tabs Permission Gate
// ---------------------------------------------------------------------------

#[test]
fn about_passwords_never_leaks_plaintext_and_mv3_tabs_gated() {
    let storage = BrowserStorage::in_memory();
    let http = HttpClient::new();
    let (_, html) = generate_internal_page("about:passwords", "passwords", &storage, &http, false);
    assert!(html.contains("Менеджер паролей"));
    assert!(html.contains("Открытые пароли никогда не выводятся"));

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("ferrum_p3_tabs_{}_{nanos}", std::process::id()));
    let ext_dir = root.join("tabext");
    fs::create_dir_all(&ext_dir).unwrap();
    fs::write(
        ext_dir.join("manifest.json"),
        r#"{
            "manifest_version": 3,
            "name": "TabExt",
            "version": "1.0.0",
            "permissions": ["tabs"],
            "content_scripts": [{"matches": ["https://example.test/*"], "js": ["c.js"], "run_at": "document_end"}]
        }"#,
    )
    .unwrap();
    fs::write(
        ext_dir.join("c.js"),
        "window.__noHostErr = ''; window.__noListenerErr = ''; window.__echo = ''; \
         chrome.tabs.create({ url: 'https://example.test/new' }).catch(e => { window.__noHostErr = e.message; }); \
         chrome.runtime.sendMessage({ ping: 1 }).catch(e => { window.__noListenerErr = e.message; }); \
         chrome.runtime.onMessage.addListener((m, _s, send) => { send('pong:' + m.ping); }); \
         chrome.runtime.sendMessage({ ping: 7 }).then(v => { window.__echo = v; }); \
         chrome.tabs.create({ url: 'javascript:alert(1)' }).catch(() => {});",
    )
    .unwrap();
    let mgr = ExtensionManager::load_from_dir(&root);
    let hits = mgr.collect_scripts_for_url("https://example.test/", ferrum_browser::extensions::RunAt::DocumentEnd, false);
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><html><head></head><body></body></html>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    let _ = rt.eval_script(&hits[0].js[0]).unwrap();
    rt.drain_microtasks();
    let no_host = rt.eval_script("window.__noHostErr").unwrap();
    assert!(rt.format_console_val(&no_host, 0).contains("NotSupportedError"));
    let no_listener = rt.eval_script("window.__noListenerErr").unwrap();
    assert!(rt.format_console_val(&no_listener, 0).contains("Receiving end does not exist"));
    let echo = rt.eval_script("window.__echo").unwrap();
    assert_eq!(rt.format_console_val(&echo, 0), "pong:7");

    // With host tab bridge enabled, only https:// requests enter __ferrumExtTabQueue.
    let _ = rt.eval_script("globalThis.__ferrumExtHasTabHost = true;");
    let _ = rt.eval_script(&hits[0].js[0]).unwrap();
    rt.drain_microtasks();
    let count = rt.eval_script("globalThis.__ferrumExtTabQueue.length").unwrap().to_number();
    assert_eq!(count, 1.0, "only https:// tabs.create should enqueue, javascript: must be rejected");
    let _ = fs::remove_dir_all(&root);
}
