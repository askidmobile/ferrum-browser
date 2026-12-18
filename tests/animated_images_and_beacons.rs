mod common;

use ferrum_browser::storage::BrowserStorage;
use ferrum_browser::tab::Tab;
use ferrum_js::LogLevel;
use ferrum_layout::Rect;
use ferrum_net::{HttpClient, Url};
use ferrum_render::{FontSystem, Painter};
use std::thread;
use std::time::{Duration, Instant};

fn encode_gif_lzw_literals(indices: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u32 << min_code_size;
    let eoi = clear + 1;
    let code_bits = (min_code_size + 1) as u32;
    let mut bytes = Vec::new();
    let mut bit_buf = 0u64;
    let mut bits = 0u32;
    let mut push_code = |code: u32| {
        bit_buf |= (code as u64) << bits;
        bits += code_bits;
        while bits >= 8 {
            bytes.push((bit_buf & 0xFF) as u8);
            bit_buf >>= 8;
            bits -= 8;
        }
    };
    push_code(clear);
    for (i, &idx) in indices.iter().enumerate() {
        if i > 0 && i % ((1usize << min_code_size) - 2).max(1) == 0 {
            push_code(clear);
        }
        push_code(idx as u32);
    }
    push_code(eoi);
    if bits > 0 {
        bytes.push((bit_buf & 0xFF) as u8);
    }
    let mut out = vec![min_code_size];
    for chunk in bytes.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0);
    out
}

/// Builds a 2-frame 2x2 GIF89a: Frame 0 = solid Red (50ms), Frame 1 = solid Green (50ms),
/// with no NETSCAPE2.0 block so it plays once (`loop_count = 1`) and stops on Green.
fn build_two_frame_gif_once() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.push(0x81); // 4-color GCT
    out.push(0);
    out.push(0);
    // Palette: 0=Red, 1=Green, 2=Blue, 3=White
    out.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    for &(color_idx, delay_cs) in &[(0u8, 5u16), (1u8, 5u16)] {
        out.extend_from_slice(&[0x21, 0xF9, 4, 0x04]); // disposal=1 (None)
        out.extend_from_slice(&delay_cs.to_le_bytes());
        out.push(0);
        out.push(0);
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.push(0);
        out.extend_from_slice(&encode_gif_lzw_literals(&[color_idx; 4], 2));
    }
    out.push(0x3B);
    out
}

#[test]
fn http_animated_gif_advances_frames_repaints_and_stops_after_loop_count() {
    let gif_bytes = build_two_frame_gif_once();
    let html = "<!doctype html><head><link rel='icon' href='data:,'></head><body style='margin:0'><img src='/anim.gif' width='32' height='32'></body>";
    let (base, server) = common::server_bytes(2, move |head, _| {
        if head.starts_with("GET /anim.gif ") {
            let mut resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/gif\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                gif_bytes.len()
            )
            .into_bytes();
            resp.extend_from_slice(&gif_bytes);
            resp
        } else {
            common::response("200 OK", "Content-Type: text/html\r\n", html).into_bytes()
        }
    });

    let mut storage = BrowserStorage::in_memory();
    let url = Url::parse(&format!("{base}/")).unwrap();
    let mut tab = Tab::new(1, url, HttpClient::new(), &mut storage, 128., 128.);

    // Wait for HTML + animated GIF to finish loading.
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && !tab.images.contains_key("/anim.gif") {
        tab.tick(&mut storage);
        thread::sleep(Duration::from_millis(5));
    }
    server.join().unwrap();

    let img = tab.images.get("/anim.gif").expect("animated GIF loaded");
    assert!(img.is_animated());
    assert_eq!(img.frame_count(), 2);
    assert_eq!(img.loop_count(), 1);

    // Paint initial frame (Frame 0 = Red).
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(64, 64);
    let vp = Rect {
        x: 0.,
        y: 0.,
        width: 64.,
        height: 64.,
    };
    tab.paint(&mut painter, &mut fonts, vp, false);
    tab.needs_repaint = false;
    assert_eq!(painter.pixels[8 * 64 + 8], 0xFFFF_0000);
    assert!(tab.has_active_image_animations());

    // Wait past the 50ms frame 0 delay and tick until frame 1 activates.
    let anim_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < anim_deadline && tab.images["/anim.gif"].frame_index() == 0 {
        thread::sleep(Duration::from_millis(10));
        tab.tick(&mut storage);
    }

    assert_eq!(tab.images["/anim.gif"].frame_index(), 1);
    assert!(tab.needs_repaint, "frame transition must mark tab repaint dirty");
    assert!(
        !tab.has_active_image_animations(),
        "loop_count=1 animation must stop cleanly after entering final frame"
    );

    // Painting now outputs Frame 1 = Green.
    tab.paint(&mut painter, &mut fonts, vp, false);
    assert_eq!(painter.pixels[8 * 64 + 8], 0xFF00_FF00);
}

#[test]
fn tracking_pixel_http_200_js_and_detached_probes_fire_onerror_and_log_network_without_console_warn() {
    let html = r#"<!doctype html>
<html>
<head><link rel="icon" href="data:,"></head>
<body>
<img id="attached" src="/clck/attached">
<script>
window.__results = { attached: 0, detached: 0, probe404: 0, dataProbe: 0 };
document.getElementById('attached').addEventListener('error', () => {
    window.__results.attached++;
    updateTitle();
});
const detached = document.createElement('img');
detached.onerror = () => {
    window.__results.detached++;
    updateTitle();
};
detached.src = '/clck/detached';

const probe404 = new Image();
probe404.onerror = () => {
    window.__results.probe404++;
    updateTitle();
};
probe404.src = '/clck/missing';

const dataProbe = new Image();
dataProbe.onerror = () => {
    window.__results.dataProbe++;
    updateTitle();
};
dataProbe.src = 'data:image/avif;base64,bm90LWFuLWltYWdl';

function updateTitle() {
    document.title = JSON.stringify(window.__results);
}
</script>
</body>
</html>"#;

    let (base, server) = common::server(4, move |req| {
        if req.starts_with("GET /clck/attached ") || req.starts_with("GET /clck/detached ") {
            common::response(
                "200 OK",
                "Content-Type: text/javascript\r\n",
                "/* counted */",
            )
        } else if req.starts_with("GET /clck/missing ") {
            common::response("404 Not Found", "Content-Type: text/plain\r\n", "missing")
        } else {
            common::response("200 OK", "Content-Type: text/html\r\n", html)
        }
    });

    let mut storage = BrowserStorage::in_memory();
    let url = Url::parse(&format!("{base}/")).unwrap();
    let mut tab = Tab::new(1, url, HttpClient::new(), &mut storage, 320., 240.);
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(320, 240);
    let vp = Rect {
        x: 0.,
        y: 0.,
        width: 320.,
        height: 240.,
    };

    let deadline = Instant::now() + Duration::from_secs(4);
    let expected = r#"{"attached":1,"detached":1,"probe404":1,"dataProbe":1}"#;
    while Instant::now() < deadline && tab.title != expected {
        tab.tick(&mut storage);
        // Painting triggers `ensure_layout` -> `select_images` for dynamically created `new Image()` nodes.
        if tab.needs_style_and_layout {
            tab.paint(&mut painter, &mut fonts, vp, false);
        }
        thread::sleep(Duration::from_millis(5));
    }
    server.join().unwrap();

    // 1. DOM `error` event fired for all tracking pixels and probes.
    assert_eq!(tab.title, expected);

    // 2. DevTools Network log still records full HTTP status, MIME type, and byte length.
    let attached_net = tab
        .net_logs
        .iter()
        .find(|e| e.url.ends_with("/clck/attached"))
        .expect("attached tracking pixel recorded in DevTools Network");
    assert_eq!(attached_net.status, 200);
    assert_eq!(attached_net.content_type, "text/javascript");
    assert_eq!(attached_net.size_bytes, 13);

    let detached_net = tab
        .net_logs
        .iter()
        .find(|e| e.url.ends_with("/clck/detached"))
        .expect("detached tracking pixel recorded in DevTools Network");
    assert_eq!(detached_net.status, 200);
    assert_eq!(detached_net.content_type, "text/javascript");
    assert_eq!(detached_net.size_bytes, 13);

    let missing_net = tab
        .net_logs
        .iter()
        .find(|e| e.url.ends_with("/clck/missing"))
        .expect("detached 404 probe recorded in DevTools Network");
    assert_eq!(missing_net.status, 404);

    // 3. DevTools Console has ZERO spurious warnings!
    let warnings: Vec<_> = tab
        .js
        .as_ref()
        .unwrap()
        .console
        .iter()
        .filter(|e| e.level == LogLevel::Warn)
        .map(|e| e.text.as_str())
        .collect();
    assert!(
        warnings.is_empty(),
        "Tracking beacons and detached probes must not emit console warnings, got: {warnings:?}"
    );
}
