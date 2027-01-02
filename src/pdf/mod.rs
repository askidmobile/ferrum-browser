//! Built-in pure-Rust PDF 1.4–1.7 parser, software renderer, and `about:pdf`
//! viewer page builder. Zero external crates.

mod parser;
mod render;

pub use parser::{PdfDocument, PdfFont, PdfObj, PdfPage, PdfXObject, parse_tounicode_cmap};
pub use render::{encode_bmp, extract_text, render_page, render_page_with_fonts, search_text};

use crate::pages::escape_html;
use ferrum_net::base64;
use ferrum_render::FontSystem;

/// Parse `about:pdf?page=2&zoom=1.25&q=term` into `(page_index_0based, zoom, optional_query)`.
pub fn parse_pdf_query_full(opaque: &str) -> (usize, f32, Option<String>) {
    let query = opaque.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut page_1 = 1usize;
    let mut zoom = 1.0f32;
    let mut search = None;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "page" => {
                if let Ok(p) = v.parse::<usize>() {
                    page_1 = p.max(1);
                }
            }
            "zoom" => {
                if let Ok(z) = v.parse::<f32>()
                    && z.is_finite()
                {
                    zoom = z.clamp(0.25, 3.0);
                }
            }
            "q" => {
                let decoded = percent_decode_query(v);
                if !decoded.trim().is_empty() {
                    search = Some(decoded);
                }
            }
            _ => {}
        }
    }
    (page_1 - 1, zoom, search)
}

/// Parse `about:pdf?page=2&zoom=1.25` query parameters into `(page_index_0based, zoom)`.
pub fn parse_pdf_query(opaque: &str) -> (usize, f32) {
    let (p, z, _) = parse_pdf_query_full(opaque);
    (p, z)
}

/// Generates an interactive self-contained HTML viewer page for the rendered PDF page.
pub fn build_viewer_html(
    doc: &PdfDocument,
    source_url: &str,
    page_index: usize,
    zoom: f32,
    dark_mode: bool,
    fonts: &mut FontSystem,
) -> Result<String, String> {
    build_viewer_html_with_query(doc, source_url, page_index, zoom, None, dark_mode, fonts)
}

pub fn build_viewer_html_with_query(
    doc: &PdfDocument,
    source_url: &str,
    page_index: usize,
    zoom: f32,
    query: Option<&str>,
    dark_mode: bool,
    fonts: &mut FontSystem,
) -> Result<String, String> {
    let total = doc.page_count().max(1);
    let idx = page_index.min(total - 1);
    let safe_zoom = if zoom.is_finite() {
        zoom.clamp(0.25, 3.0)
    } else {
        1.0
    };
    let img = render_page_with_fonts(doc, idx, safe_zoom, fonts)?;
    let bmp = encode_bmp(&img);
    let data_url = format!("data:image/bmp;base64,{}", base64::encode(&bmp));
    let text = extract_text(doc, idx);

    let bg = if dark_mode { "#16181d" } else { "#e5e7eb" };
    let bar_bg = if dark_mode { "#20232a" } else { "#f9fafb" };
    let fg = if dark_mode { "#f3f4f6" } else { "#111827" };
    let muted = if dark_mode { "#9ca3af" } else { "#4b5563" };
    let border = if dark_mode { "#343946" } else { "#d1d5db" };

    let title = doc
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| source_url.rsplit('/').next().filter(|s| !s.is_empty()))
        .unwrap_or("PDF");
    let prev_page = idx.max(1);
    let next_page = (idx + 2).min(total);
    let zoom_out = (safe_zoom - 0.25).max(0.25);
    let zoom_in = (safe_zoom + 0.25).min(3.0);
    let zoom_pct = (safe_zoom * 100.0).round() as u32;
    let q_clean = query.map(str::trim).filter(|q| !q.is_empty());
    let search_summary = if let Some(q) = q_clean {
        let hits = search_text(doc, q);
        if hits.is_empty() {
            format!("<span class=\"meta\">0 совпадений</span>")
        } else {
            let links: Vec<String> = hits
                .iter()
                .take(8)
                .map(|(p, c)| {
                    format!(
                        "<a class=\"btn\" href=\"about:pdf?page={}&zoom={safe_zoom:.2}&q={}\">с.{} ({c})</a>",
                        p + 1,
                        escape_html(&percent_encode_query(q)),
                        p + 1
                    )
                })
                .collect();
            links.join(" ")
        }
    } else {
        String::new()
    };
    let text_esc = match q_clean {
        Some(q) => highlight_query_html(&text, q),
        None => escape_html(&text),
    };
    let q_attr = q_clean.map(escape_html).unwrap_or_default();

    Ok(format!(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8"><title>{title_esc}</title>
<style>
body {{ margin:0; background:{bg}; color:{fg}; font:14px/1.45 system-ui,sans-serif; }}
.bar {{ position:sticky; top:0; z-index:2; display:flex; align-items:center; gap:10px;
  padding:8px 14px; background:{bar_bg}; border-bottom:1px solid {border}; flex-wrap:wrap; }}
.title {{ font-weight:600; flex:1; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }}
.meta {{ color:{muted}; font-variant-numeric:tabular-nums; }}
a.btn {{ color:{fg}; text-decoration:none; border:1px solid {border}; border-radius:6px;
  padding:3px 10px; font-size:13px; }}
input.q {{ padding:3px 8px; border:1px solid {border}; border-radius:6px; background:{bg}; color:{fg}; width:120px; }}
mark {{ background:#facc15; color:#111; border-radius:2px; padding:0 1px; }}
.stage {{ display:flex; flex-direction:column; align-items:center; padding:18px; gap:16px; }}
img.page {{ background:#fff; box-shadow:0 4px 18px rgba(0,0,0,.22); max-width:100%; height:auto; }}
details {{ width:min(900px,96%); background:{bar_bg}; border:1px solid {border}; border-radius:8px; padding:8px 12px; }}
pre {{ white-space:pre-wrap; word-break:break-word; color:{muted}; font-size:12px; margin:8px 0 0; }}
</style></head><body>
<div class="bar">
  <span class="title">{title_esc}</span>
  <span class="meta">PDF {major}.{minor}</span>
  <form action="about:pdf" method="get" style="display:flex;gap:4px;">
    <input type="hidden" name="page" value="{cur_page}">
    <input type="hidden" name="zoom" value="{safe_zoom:.2}">
    <input class="q" type="text" name="q" value="{q_attr}" placeholder="Поиск…">
  </form>
  {search_summary}
  <a class="btn" href="about:pdf?page={prev_page}&zoom={safe_zoom:.2}">&larr;</a>
  <span class="meta">{cur_page} / {total}</span>
  <a class="btn" href="about:pdf?page={next_page}&zoom={safe_zoom:.2}">&rarr;</a>
  <a class="btn" href="about:pdf?page={cur_page}&zoom={zoom_out:.2}">&minus;</a>
  <span class="meta">{zoom_pct}%</span>
  <a class="btn" href="about:pdf?page={cur_page}&zoom={zoom_in:.2}">+</a>
</div>
<div class="stage">
  <img class="page" src="{data_url}" width="{w}" height="{h}" alt="PDF page {cur_page}">
  <details {open_attr}><summary>Текст страницы ({text_len} симв.)</summary><pre>{text_esc}</pre></details>
</div></body></html>"#,
        title_esc = escape_html(title),
        major = doc.version.0,
        minor = doc.version.1,
        cur_page = idx + 1,
        w = img.width,
        h = img.height,
        text_len = text.chars().count(),
        open_attr = if q_clean.is_some() { "open" } else { "" },
    ))
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_query(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Ok(hex_s), Some(v)) = (
                    std::str::from_utf8(&bytes[i + 1..i + 3]),
                    std::str::from_utf8(&bytes[i + 1..i + 3])
                        .ok()
                        .and_then(|h| u8::from_str_radix(h, 16).ok()),
                ) {
                    let _ = hex_s;
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn highlight_query_html(text: &str, query: &str) -> String {
    let q_low = query.to_lowercase();
    if q_low.is_empty() {
        return escape_html(text);
    }
    let t_low = text.to_lowercase();
    if t_low.len() != text.len() {
        // Fallback safely when lowercase changes UTF-8 byte lengths.
        return escape_html(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while let Some(rel) = t_low[pos..].find(&q_low) {
        let m_start = pos + rel;
        let m_end = m_start + q_low.len();
        out.push_str(&escape_html(&text[pos..m_start]));
        out.push_str("<mark>");
        out.push_str(&escape_html(&text[m_start..m_end]));
        out.push_str("</mark>");
        pos = m_end;
    }
    out.push_str(&escape_html(&text[pos..]));
    out
}

pub fn build_error_html(source_url: &str, reason: &str, dark_mode: bool) -> String {
    let bg = if dark_mode { "#16181d" } else { "#f3f4f6" };
    let fg = if dark_mode { "#f3f4f6" } else { "#111827" };
    let muted = if dark_mode { "#9ca3af" } else { "#4b5563" };
    format!(
        r#"<!doctype html><html lang="ru"><meta charset="utf-8"><title>Ошибка PDF</title>
<style>body{{margin:10% auto;max-width:600px;padding:24px;background:{bg};color:{fg};font:15px/1.6 system-ui,sans-serif;}}
p{{color:{muted};}}code{{word-break:break-all;}}</style>
<h1>Не удалось открыть PDF-документ</h1>
<p><code>{url}</code></p>
<p>{err}</p>
<a href="about:home">На главную</a></html>"#,
        url = escape_html(source_url),
        err = escape_html(reason),
    )
}

pub fn build_welcome_html(dark_mode: bool) -> (String, String) {
    let bg = if dark_mode { "#16181d" } else { "#f3f4f6" };
    let fg = if dark_mode { "#f3f4f6" } else { "#111827" };
    let muted = if dark_mode { "#9ca3af" } else { "#4b5563" };
    (
        String::from("PDF — Ferrum"),
        format!(
            r#"<!doctype html><html lang="ru"><meta charset="utf-8"><title>PDF — Ferrum</title>
<style>body{{margin:10% auto;max-width:600px;padding:24px;background:{bg};color:{fg};font:15px/1.6 system-ui,sans-serif;}}
p{{color:{muted};}}</style>
<h1>Встроенный просмотрщик PDF</h1>
<p>Откройте файл <code>application/pdf</code> по прямой ссылке или локальному пути <code>file://</code>.</p>
<a href="about:home">На главную</a></html>"#
        ),
    )
}
