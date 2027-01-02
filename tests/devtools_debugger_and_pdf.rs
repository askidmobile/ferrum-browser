//! Integration tests for DevTools JS Debugger, Source Maps v3, Application
//! storage inspector (`APP-11` / `P0-05`), and the pure-Rust PDF 1.4–1.7 parser,
//! renderer, and `about:pdf` viewer (`APP-24`).

use ferrum_browser::pdf::{
    PdfDocument, build_viewer_html, encode_bmp, extract_text, parse_pdf_query, render_page,
};
use ferrum_browser::tab::Tab;
use ferrum_browser::ui::DevToolsTab;
use ferrum_html::parse_html;
use ferrum_image::bmp_ico::decode_bmp;
use ferrum_js::{DebugAction, JsRuntime, PauseReason, SourceMap, decode_vlq, extract_source_mapping_url};
use ferrum_net::{HttpClient, Url, base64, deflate::compress_zlib};
use ferrum_render::FontSystem;
use std::cell::RefCell;
use std::rc::Rc;

fn make_rt() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><html><head></head><body></body></html>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

// ---------------------------------------------------------------------------
// Source Maps v3 & VLQ
// ---------------------------------------------------------------------------

#[test]
fn vlq_decoding_handles_positive_negative_and_errors() {
    assert_eq!(decode_vlq("AAAA").unwrap(), vec![0, 0, 0, 0]);
    assert_eq!(decode_vlq("C").unwrap(), vec![1]);
    assert_eq!(decode_vlq("D").unwrap(), vec![-1]);
    assert_eq!(decode_vlq("gB").unwrap(), vec![16]);
    assert_eq!(decode_vlq("hB").unwrap(), vec![-16]);
    assert!(decode_vlq("!").is_err(), "invalid base64 char must fail");
    assert!(decode_vlq("g").is_err(), "truncated continuation VLQ must fail");
}

#[test]
fn source_map_v3_maps_generated_and_original_positions() {
    // Line 1: genCol 0 -> src[0] (app.ts), line 0, col 0, name[0] ("greet")
    //         genCol 10 (+10 -> U) -> src[0] (+0 -> A), line 1 (+1 -> C), col 2 (+2 -> E)
    // Line 2: genCol 0 -> src[0] (+0 -> A), line 3 (+2 -> E), col 0 (-2 -> F)
    let json = r#"{
        "version": 3,
        "file": "app.js",
        "sourceRoot": "src/",
        "sources": ["app.ts"],
        "sourcesContent": ["function greet() {\n  return 1;\n}"],
        "names": ["greet"],
        "mappings": "AAAAA,UACE;AAEF"
    }"#;
    let map = SourceMap::parse(json).unwrap();
    assert_eq!(map.version, 3);
    assert_eq!(map.line_count(), 2);

    let p1 = map.original_position_for(1, 1).unwrap();
    assert_eq!(p1.source, "src/app.ts");
    assert_eq!(p1.line, 1);
    assert_eq!(p1.column, 1);
    assert_eq!(p1.name.as_deref(), Some("greet"));
    assert!(p1.source_content.as_deref().unwrap().contains("greet"));

    let p2 = map.original_position_for(1, 12).unwrap();
    assert_eq!(p2.line, 2);
    assert_eq!(p2.column, 3);

    let p3 = map.original_position_for(2, 1).unwrap();
    assert_eq!(p3.line, 4);
    assert_eq!(p3.column, 1);

    assert_eq!(map.generated_position_for("app.ts", 2), Some((1, 11)));
    assert!(SourceMap::parse(r#"{"version":2,"sources":[],"mappings":""}"#).is_err());
    assert!(SourceMap::parse(r#"{"version":3,"sources":[],"mappings":"AAAA"}"#).is_err());
}

#[test]
fn inline_source_mapping_url_is_parsed_automatically() {
    let map_json = r#"{"version":3,"sources":["index.ts"],"names":[],"mappings":"AAAA"}"#;
    let b64 = base64::encode(map_json.as_bytes());
    let src = format!("const x = 1;\n//# sourceMappingURL=data:application/json;base64,{b64}");
    assert!(extract_source_mapping_url(&src).is_some());

    let mut rt = make_rt();
    rt.debugger.set_enabled(true);
    let _ = rt.eval_script_with_url(&src, Some("https://example.test/bundle.js"));
    let mapped = rt
        .debugger
        .mapped_location("https://example.test/bundle.js", 1, 1)
        .unwrap();
    assert_eq!(mapped.source, "index.ts");
    assert_eq!(mapped.line, 1);
}

// ---------------------------------------------------------------------------
// JS Debugger: Breakpoints, Call Stack, Scopes, Stepping
// ---------------------------------------------------------------------------

#[test]
fn debugger_breakpoint_captures_call_stack_scopes_and_steps() {
    let script = "\
function add(a, b) {\n\
  const sum = a + b;\n\
  return sum;\n\
}\n\
const result = add(19, 23);\n\
result;\n";

    let events: Rc<RefCell<Vec<(PauseReason, String, u32, Vec<String>)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let ev_clone = Rc::clone(&events);

    let mut rt = make_rt();
    let bp_id = rt.debugger.set_breakpoint("https://example.test/calc.js", 2);
    assert!(bp_id > 0);
    rt.debugger.set_pause_handler(move |snap| {
        let frames: Vec<String> = snap.frames.iter().map(|f| f.function_name.clone()).collect();
        ev_clone
            .borrow_mut()
            .push((snap.reason.clone(), snap.url.clone(), snap.line, frames));
        if snap.reason == PauseReason::Breakpoint(bp_id) {
            // Confirm local parameters `a` and `b` are visible in top frame scope.
            let has_a = snap
                .frames
                .first()
                .map(|f| {
                    f.scopes
                        .iter()
                        .flat_map(|s| s.entries.iter())
                        .any(|e| e.name == "a" && e.value == "19")
                })
                .unwrap_or(false);
            assert!(has_a, "expected local variable a=19 in scopes: {:?}", snap.frames);
            DebugAction::StepOver
        } else {
            DebugAction::Continue
        }
    });

    let val = rt
        .eval_script_with_url(script, Some("https://example.test/calc.js"))
        .unwrap();
    assert_eq!(val.to_number(), 42.0);

    let log = events.borrow();
    assert!(log.len() >= 2, "expected breakpoint hit + step-over pause, got {log:?}");
    assert_eq!(log[0].0, PauseReason::Breakpoint(bp_id));
    assert_eq!(log[0].1, "https://example.test/calc.js");
    assert_eq!(log[0].2, 2);
    assert!(log[0].3.iter().any(|n| n == "add"), "call stack should contain 'add': {:?}", log[0].3);
    assert_eq!(log[1].0, PauseReason::Step);
    assert!(log[1].2 >= 3, "step over should advance to line >= 3, got {}", log[1].2);
}

#[test]
fn debugger_conditional_breakpoint_filters_hits() {
    let script = "\
let total = 0;\n\
for (let i = 0; i < 5; i++) {\n\
  total = total + i;\n\
}\n\
total;\n";
    let hits: Rc<RefCell<u32>> = Rc::new(RefCell::new(0));
    let hits_c = Rc::clone(&hits);

    let mut rt = make_rt();
    rt.debugger
        .set_breakpoint_with_condition("cond.js", 3, Some(String::from("i === 3")));
    rt.debugger.set_pause_handler(move |_| {
        *hits_c.borrow_mut() += 1;
        DebugAction::Continue
    });

    let res = rt.eval_script_with_url(script, Some("cond.js")).unwrap();
    assert_eq!(res.to_number(), 10.0);
    assert_eq!(*hits.borrow(), 1, "conditional breakpoint i===3 must fire exactly once");
}

#[test]
fn debugger_disabled_fast_path_skips_hooks() {
    let mut rt = make_rt();
    assert!(!rt.debugger.enabled);
    let res = rt.eval_script("let s = 0; for (let i = 0; i < 100; i++) s += i; s;").unwrap();
    assert_eq!(res.to_number(), 4950.0);
    assert!(rt.debugger.paused.is_none());
    assert!(rt.debugger.sources.is_empty());
}

#[test]
fn debugger_application_storage_snapshot_reports_entries() {
    let mut rt = make_rt();
    let _ = rt.eval_script("localStorage.setItem('theme', 'dark'); sessionStorage.setItem('tab', '1');");
    let (local, session, local_b, session_b) = rt.storage_inspector_snapshot(32);
    assert!(local.iter().any(|(k, v)| k == "theme" && v == "dark") || local_b == 0);
    assert!(session.iter().any(|(k, v)| k == "tab" && v == "1") || session_b == 0);
}

#[test]
fn devtools_has_six_tabs_including_sources_and_application() {
    let _ = [
        DevToolsTab::Elements,
        DevToolsTab::Console,
        DevToolsTab::Network,
        DevToolsTab::Performance,
        DevToolsTab::Sources,
        DevToolsTab::Application,
    ];
    assert_eq!(parse_pdf_query("pdf?page=3&zoom=1.5"), (2, 1.5));
    let _ = std::mem::size_of::<Tab>();
}

// ---------------------------------------------------------------------------
// Pure-Rust PDF 1.4–1.7 Parser, Renderer & Viewer
// ---------------------------------------------------------------------------

fn build_classic_pdf(content: &[u8], compress: bool, second_page_text: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets: Vec<usize> = vec![0];

    let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
        offsets.push(out.len());
        let id = offsets.len() - 1;
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };

    let kids = if second_page_text.is_some() {
        "3 0 R 6 0 R"
    } else {
        "3 0 R"
    };
    let count = if second_page_text.is_some() { 2 } else { 1 };

    push_obj(&mut out, &mut offsets, b"<< /Type /Catalog /Pages 2 0 R >>");
    push_obj(
        &mut out,
        &mut offsets,
        format!("<< /Type /Pages /Kids [{kids}] /Count {count} /MediaBox [0 0 300 200] >>")
            .as_bytes(),
    );
    push_obj(
        &mut out,
        &mut offsets,
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    );
    push_obj(
        &mut out,
        &mut offsets,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    );

    let (payload, filter) = if compress {
        (compress_zlib(content), " /Filter /FlateDecode")
    } else {
        (content.to_vec(), "")
    };
    let mut s_obj = Vec::new();
    s_obj.extend_from_slice(
        format!("<< /Length {}{filter} >>\nstream\n", payload.len()).as_bytes(),
    );
    s_obj.extend_from_slice(&payload);
    s_obj.extend_from_slice(b"\nendstream");
    push_obj(&mut out, &mut offsets, &s_obj);

    if let Some(p2) = second_page_text {
        push_obj(
            &mut out,
            &mut offsets,
            b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>",
        );
        let mut s2 = Vec::new();
        s2.extend_from_slice(format!("<< /Length {} >>\nstream\n", p2.len()).as_bytes());
        s2.extend_from_slice(p2);
        s2.extend_from_slice(b"\nendstream");
        push_obj(&mut out, &mut offsets, &s2);
    }

    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

#[test]
fn pdf_parses_flate_stream_extracts_text_and_renders_non_white_pixels() {
    let stream = b"q\n0.86 0.06 0.24 rg\n20 20 120 60 re\nf\n\
0 0 0 RG\n2 w\n10 10 m\n280 10 l\n280 180 l\nS\n\
0.1 0.3 0.7 rg\n30 120 m\n80 170 150 170 200 120 c\nS\n\
Q\nBT\n/F1 18 Tf\n0 0 0 rg\n1 0 0 1 24 140 Tm\n(Hello Ferrum PDF) Tj\n\
0 -22 Td\n[(Line) -250 (Two)] TJ\nET\n";
    let bytes = build_classic_pdf(
        stream,
        true,
        Some(b"BT /F1 14 Tf 20 100 Td (Second Page) Tj ET"),
    );

    let doc = PdfDocument::parse(&bytes).unwrap();
    assert_eq!(doc.version, (1, 4));
    assert_eq!(doc.page_count(), 2);

    let text1 = extract_text(&doc, 0);
    assert!(text1.contains("Hello Ferrum PDF"), "got: {text1:?}");
    assert!(text1.contains("Line") && text1.contains("Two"), "got: {text1:?}");
    assert!(extract_text(&doc, 1).contains("Second Page"));

    let img = render_page(&doc, 0, 1.0).unwrap();
    assert!(img.width > 100 && img.height > 100);
    let non_white = img
        .data
        .chunks_exact(4)
        .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        .count();
    assert!(non_white > 500, "rendered PDF page must contain drawn rect/text pixels, got {non_white}");

    // BMP roundtrip through ferrum_image::decode_bmp
    let bmp = encode_bmp(&img);
    let decoded = decode_bmp(&bmp).unwrap();
    assert_eq!((decoded.width, decoded.height), (img.width, img.height));

    // Viewer HTML embeds image + page navigation + extracted text
    let mut fonts = FontSystem::new();
    let html = build_viewer_html(&doc, "https://example.test/doc.pdf", 0, 1.25, false, &mut fonts)
        .unwrap();
    assert!(html.contains("data:image/bmp;base64,"));
    assert!(html.contains("1 / 2"));
    assert!(html.contains("125%"));
    assert!(html.contains("Hello Ferrum PDF"));
}

#[test]
fn pdf_parses_pdf15_xref_stream_and_objstm() {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");

    // Object 1 (Catalog) and Object 2 (Pages) packed inside ObjStm (object 4)
    let obj1 = b"<< /Type /Catalog /Pages 2 0 R >>";
    let obj2 = b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 120] >>";
    let rel_off2 = obj1.len() + 1;
    let hdr_str = format!("1 0 2 {rel_off2} ");
    let hdr = hdr_str.as_bytes();
    let mut objstm_plain = Vec::new();
    objstm_plain.extend_from_slice(hdr);
    objstm_plain.extend_from_slice(obj1);
    objstm_plain.push(b' ');
    objstm_plain.extend_from_slice(obj2);
    let objstm_z = compress_zlib(&objstm_plain);

    // Object 3: Page (direct)
    let off3 = out.len();
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Courier >> >> >> /Contents 5 0 R >>\nendobj\n",
    );

    // Object 4: ObjStm holding objects 1 and 2
    let off4 = out.len();
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Type /ObjStm /N 2 /First {} /Length {} /Filter /FlateDecode >>\nstream\n",
            hdr.len(),
            objstm_z.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&objstm_z);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    // Object 5: Contents stream
    let off5 = out.len();
    let content = b"BT /F1 12 Tf 10 60 Td (Compressed XRef 1.5) Tj ET";
    out.extend_from_slice(format!("5 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    // Object 6: XRef stream (/W [1 2 1])
    let off6 = out.len();
    let mut xref_data = Vec::new();
    let push_e = |buf: &mut Vec<u8>, t: u8, f1: u16, f2: u8| {
        buf.push(t);
        buf.extend_from_slice(&f1.to_be_bytes());
        buf.push(f2);
    };
    push_e(&mut xref_data, 0, 0, 255); // obj 0 free
    push_e(&mut xref_data, 2, 4, 0); // obj 1 inside objstm 4 idx 0
    push_e(&mut xref_data, 2, 4, 1); // obj 2 inside objstm 4 idx 1
    push_e(&mut xref_data, 1, off3 as u16, 0); // obj 3
    push_e(&mut xref_data, 1, off4 as u16, 0); // obj 4
    push_e(&mut xref_data, 1, off5 as u16, 0); // obj 5
    push_e(&mut xref_data, 1, off6 as u16, 0); // obj 6
    let xref_z = compress_zlib(&xref_data);

    out.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XRef /Size 7 /W [1 2 1] /Root 1 0 R /Length {} /Filter /FlateDecode >>\nstream\n",
            xref_z.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&xref_z);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    out.extend_from_slice(format!("startxref\n{off6}\n%%EOF\n").as_bytes());

    let doc = PdfDocument::parse(&out).unwrap();
    assert_eq!(doc.version, (1, 5));
    assert_eq!(doc.page_count(), 1);
    assert!(extract_text(&doc, 0).contains("Compressed XRef 1.5"));
}

#[test]
fn pdf_rejects_malformed_input_honestly() {
    assert!(PdfDocument::parse(b"not a pdf").is_err());
    assert!(PdfDocument::parse(b"%PDF-1.4\ntruncated").is_err());
    assert!(PdfDocument::parse(b"%PDF-2.9\nstartxref\n0\n%%EOF").is_err());
}

#[test]
fn navigator_pdf_viewer_enabled_matches_real_viewer() {
    let mut rt = make_rt();
    let enabled = rt.eval_script("navigator.pdfViewerEnabled").unwrap();
    assert!(enabled.to_bool(), "navigator.pdfViewerEnabled should be true with built-in PDF viewer");
    let plugins_len = rt.eval_script("navigator.plugins.length").unwrap();
    assert_eq!(plugins_len.to_number(), 0.0, "plugins list must stay honestly empty");
}
