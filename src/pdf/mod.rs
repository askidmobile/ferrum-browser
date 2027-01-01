//! Built-in pure-Rust PDF 1.4–1.7 parser, software renderer, and `about:pdf`
//! viewer page builder. Zero external crates.

mod parser;
mod render;

pub use parser::{PdfDocument, PdfFont, PdfObj, PdfPage};
pub use render::{encode_bmp, extract_text, render_page, render_page_with_fonts};

use crate::pages::escape_html;
use ferrum_net::base64;
use ferrum_render::FontSystem;

/// Parse `about:pdf?page=2&zoom=1.25` query parameters into `(page_index_0based, zoom)`.
pub fn parse_pdf_query(opaque: &str) -> (usize, f32) {
    let query = opaque.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut page_1 = 1usize;
    let mut zoom = 1.0f32;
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
            _ => {}
        }
    }
    (page_1 - 1, zoom)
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

    Ok(format!(
        r#"<!doctype html><html lang="ru"><head><meta charset="utf-8"><title>{title_esc}</title>
<style>
body {{ margin:0; background:{bg}; color:{fg}; font:14px/1.45 system-ui,sans-serif; }}
.bar {{ position:sticky; top:0; z-index:2; display:flex; align-items:center; gap:10px;
  padding:8px 14px; background:{bar_bg}; border-bottom:1px solid {border}; }}
.title {{ font-weight:600; flex:1; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }}
.meta {{ color:{muted}; font-variant-numeric:tabular-nums; }}
a.btn {{ color:{fg}; text-decoration:none; border:1px solid {border}; border-radius:6px;
  padding:3px 10px; font-size:13px; }}
.stage {{ display:flex; flex-direction:column; align-items:center; padding:18px; gap:16px; }}
img.page {{ background:#fff; box-shadow:0 4px 18px rgba(0,0,0,.22); max-width:100%; height:auto; }}
details {{ width:min(900px,96%); background:{bar_bg}; border:1px solid {border}; border-radius:8px; padding:8px 12px; }}
pre {{ white-space:pre-wrap; word-break:break-word; color:{muted}; font-size:12px; margin:8px 0 0; }}
</style></head><body>
<div class="bar">
  <span class="title">{title_esc}</span>
  <span class="meta">PDF {major}.{minor}</span>
  <a class="btn" href="about:pdf?page={prev_page}&zoom={safe_zoom:.2}">&larr;</a>
  <span class="meta">{cur_page} / {total}</span>
  <a class="btn" href="about:pdf?page={next_page}&zoom={safe_zoom:.2}">&rarr;</a>
  <a class="btn" href="about:pdf?page={cur_page}&zoom={zoom_out:.2}">&minus;</a>
  <span class="meta">{zoom_pct}%</span>
  <a class="btn" href="about:pdf?page={cur_page}&zoom={zoom_in:.2}">+</a>
</div>
<div class="stage">
  <img class="page" src="{data_url}" width="{w}" height="{h}" alt="PDF page {cur_page}">
  <details><summary>Текст страницы ({text_len} симв.)</summary><pre>{text_esc}</pre></details>
</div></body></html>"#,
        title_esc = escape_html(title),
        major = doc.version.0,
        minor = doc.version.1,
        cur_page = idx + 1,
        w = img.width,
        h = img.height,
        text_len = text.chars().count(),
        text_esc = escape_html(&text),
    ))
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
