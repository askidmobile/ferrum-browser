//! T030-0: measurements for the inter-process processed-resource cache (T-030).
//!
//! Measures the artifact codecs used by the T-017 processed-resource cache
//! (JS parse/cold_clone, CSS parse, image decode/prewarm, WOFF decode, SHA-256),
//! the renderer pipe throughput and the IPC codec on an 8 MiB blob so the
//! transport decision can be based on numbers instead of guesses.
//!
//! Run with:
//!   cargo build --release --locked --example resource_cache_probe
//!   target/release/examples/resource_cache_probe.exe [--js PATH] [--css PATH]
//!       [--img-dir DIR] [--font FILE] [--rounds N] [--target-mb N]
//!
//! The example only prints markdown to stdout; it changes no browser
//! behaviour and writes no files.

use ferrum_image::RgbaImage;
use ferrum_platform::ipc::{Decoder, Encoder, MAX_PACKET};
use ferrum_render::TrueTypeFont;
use std::hint::black_box;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const DEFAULT_ROUNDS: usize = 5;
const DEFAULT_TARGET_MB: usize = 4;
const SHA_BYTES: usize = 16 * 1024 * 1024;
const IPC_BLOB_BYTES: usize = 8 * 1024 * 1024;
const PIPE_BLOB_MIB: [usize; 3] = [1, 8, 32];
const PIPE_CHUNK_BYTES: usize = 64 * 1024;

struct Options {
    rounds: usize,
    target_mb: usize,
}

#[derive(Default)]
struct Inputs {
    js: Option<PathBuf>,
    css: Option<PathBuf>,
    img_dir: Option<PathBuf>,
    font: Option<PathBuf>,
}

fn usage() -> &'static str {
    "resource_cache_probe [--js PATH] [--css PATH] [--img-dir DIR] [--font FILE] [--rounds N] [--target-mb N]"
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

fn parse_args() -> (Options, Inputs) {
    let mut rounds = DEFAULT_ROUNDS;
    let mut target_mb = DEFAULT_TARGET_MB;
    let mut inputs = Inputs::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let Some(value) = args.next() else {
            fail(&format!("missing value for {arg} ({})", usage()));
        };
        match arg.as_str() {
            "--js" => inputs.js = Some(PathBuf::from(value)),
            "--css" => inputs.css = Some(PathBuf::from(value)),
            "--img-dir" => inputs.img_dir = Some(PathBuf::from(value)),
            "--font" => inputs.font = Some(PathBuf::from(value)),
            "--rounds" => {
                rounds = value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=99).contains(n))
                    .unwrap_or_else(|| fail("invalid --rounds value"));
            }
            "--target-mb" => {
                target_mb = value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=256).contains(n))
                    .unwrap_or_else(|| fail("invalid --target-mb value"));
            }
            _ => fail(&format!("unknown argument: {arg} ({})", usage())),
        }
    }
    (Options { rounds, target_mb }, inputs)
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    values[values.len() / 2]
}

/// Runs `work` once for warmup and then `rounds` times, returning the median
/// wall time in milliseconds and the last result. Results pass through
/// `black_box` so the compiler cannot elide the measured work. The previous
/// round's value is dropped after the clock stops so destruction of a large
/// artifact never lands inside another round's sample.
fn measure<T>(rounds: usize, mut work: impl FnMut() -> T) -> (f64, T) {
    let mut kept: Option<T> = Some(black_box(work()));
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let start = Instant::now();
        let value = black_box(work());
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        drop(kept.take());
        kept = Some(value);
        samples.push(elapsed);
    }
    (median(samples), kept.expect("warmup result must exist"))
}

/// Truncates at a UTF-8 char boundary so corpus files with non-ASCII text do
/// not panic on a byte slice.
fn truncate_to(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn read_text(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => fail(&format!("cannot read {}: {error}", path.display())),
    }
}

fn collect_files(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, extension, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        {
            out.push(path);
        }
    }
}

/// Reads a file or recursively concatenates matching files up to
/// `target_bytes`. A directory stops before the next file that would exceed
/// the target so concatenated JS is never cut in the middle of a statement;
/// a `--js` file is truncated at the target.
fn load_corpus(root: &Path, extension: &str, target_bytes: usize, separator: &str) -> String {
    if root.is_file() {
        let text = read_text(root);
        return truncate_to(&text, target_bytes).to_string();
    }
    let mut files = Vec::new();
    collect_files(root, extension, &mut files);
    files.sort();
    let mut out = String::new();
    for path in files {
        if out.len() >= target_bytes {
            break;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !out.is_empty() && out.len() + text.len() > target_bytes {
            break;
        }
        out.push_str(&text);
        out.push_str(separator);
    }
    out
}

/// Synthetic JS bundle: repeated functions, classes, strings and numeric
/// literals with varied shapes, at roughly the density of a real bundle.
/// Stops at a complete unit boundary so the generated script always parses.
fn synthetic_js(target_bytes: usize) -> String {
    let mut out = String::with_capacity(target_bytes + 1024);
    let mut n = 0usize;
    while out.len() < target_bytes {
        let unit = format!(
            "function helper{n}(a, b) {{ let total = a + b * {n}; \
             if (total > 1000) {{ total = total % 977; }} \
             return total + 'row-{n}'.length; }}\n\
             class Widget{n} {{ constructor(value) {{ this.value = value ?? {n}; this.items = []; }} \
             push(x) {{ this.items.push(x * {n}); return this.items.length; }} \
             render(scale) {{ const label = 'widget-{n}-' + this.value; \
             return label.slice(0, 8) + (this.value * scale).toFixed(2); }} }}\n\
             const table{n} = {{ id: {n}, name: 'entry-{n}', flags: {n} | 1, \
             ratio: 0.{n:03}, values: [{n}, {n} + 1, {n} * 2, {n} - 3] }};\n\
             function dispatch{n}(op, left, right) {{ switch (op) {{ \
             case 'add': return left + right; case 'sub': return left - right; \
             case 'mul': return left * right; default: return (left ?? 0) + {n}; }} }}\n\
             let acc{n} = 0; for (let i = 0; i < 4; i++) {{ acc{n} += (i * {n}) & 255; }}\n"
        );
        if !out.is_empty() && out.len() + unit.len() > target_bytes {
            break;
        }
        out.push_str(&unit);
        n += 1;
    }
    out
}

/// Synthetic CSS: thousands of rules with varying selector and declaration
/// complexity. Stops at a complete rule boundary.
fn synthetic_css(target_bytes: usize) -> String {
    let mut out = String::with_capacity(target_bytes + 1024);
    let mut n = 0usize;
    while out.len() < target_bytes {
        let unit = format!(
            ".card-{n}, .card-{n} > .body, #panel-{n} .item:hover {{ \
             display: flex; flex-direction: column; gap: {gap}px; \
             margin: {m}px auto {m2}px; padding: 8px 12px 8px 12px; \
             border: 1px solid rgba({r}, {g}, {b}, 0.5); \
             background: linear-gradient(180deg, #fafafa, #e0e0e0); \
             color: #1a1a1a; font-size: {fs}px; line-height: 1.4; \
             transition: transform 120ms ease-in-out, opacity 80ms linear; }}\n\
             @media (max-width: {mq}px) {{ .card-{n} {{ padding: 4px; }} }}\n",
            gap = (n % 17) + 2,
            m = (n % 13) + 1,
            m2 = (n % 7) + 1,
            r = (n * 37) % 256,
            g = (n * 53) % 256,
            b = (n * 71) % 256,
            fs = (n % 11) + 11,
            mq = 600 + (n % 5) * 100,
        );
        if !out.is_empty() && out.len() + unit.len() > target_bytes {
            break;
        }
        out.push_str(&unit);
        n += 1;
    }
    out
}

/// Minimal valid WOFF2 (same fixture as tests/web_fonts.rs) for when no
/// `--font` file is supplied.
fn triangle_woff2() -> Vec<u8> {
    fn words(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|n| n.to_be_bytes()).collect()
    }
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

/// Synthetic 256x256 RGBA image with a smooth gradient for when no image
/// fixtures are available. Encoding happens once, outside the timed window.
fn synthetic_png() -> Vec<u8> {
    let mut img = RgbaImage::new(256, 256);
    for y in 0..256u32 {
        for x in 0..256u32 {
            let i = ((y * 256 + x) * 4) as usize;
            img.data[i] = x.wrapping_mul(3) as u8;
            img.data[i + 1] = y.wrapping_mul(5) as u8;
            img.data[i + 2] = ((x + y) & 255) as u8;
            img.data[i + 3] = 255;
        }
    }
    img.encode_png()
}

fn measure_js(
    text: &str,
    rounds: usize,
    out: &mut String,
    summary: &mut Vec<(String, f64)>,
) {
    if text.is_empty() {
        out.push_str("## 1. JS\n\nПропущено: корпус пуст.\n\n");
        return;
    }
    // Validate before timing so an invalid corpus produces a clean message.
    if let Err(error) = ferrum_js::pre_parse_script(black_box(text)) {
        fail(&format!("JS corpus does not parse: {error}"));
    }
    let mib = text.len() as f64 / 1_048_576.0;
    let (parse_ms, parsed) = measure(rounds, || {
        ferrum_js::pre_parse_script(black_box(text)).expect("JS corpus must parse")
    });
    let ast_bytes = parsed.ast_bytes();
    let (clone_ms, _cloned) = measure(rounds, || parsed.cold_clone());
    out.push_str(&format!(
        "## 1. JS\n\n| Показатель | Значение |\n| --- | ---: |\n\
         | Размер исходника, МиБ | {mib:.2} |\n\
         | Парсинг, мс | {parse_ms:.1} |\n\
         | Парсинг, мс/МиБ | {:.1} |\n\
         | `PreParsedScript::ast_bytes()`, Б | {ast_bytes} |\n\
         | ast_bytes / исходник | {:.2}× |\n\
         | `cold_clone()`, мс | {clone_ms:.1} |\n\
         | cold_clone / parse | {:.2}× |\n\n",
        parse_ms / mib,
        ast_bytes as f64 / text.len() as f64,
        if parse_ms > 0.0 { clone_ms / parse_ms } else { 0.0 },
    ));
    let artifact_mb = ast_bytes as f64 / 1_048_576.0;
    summary.push((
        "JS (parse + cold_clone)".into(),
        (parse_ms + clone_ms) / artifact_mb,
    ));
}

fn measure_css(
    text: &str,
    rounds: usize,
    out: &mut String,
    summary: &mut Vec<(String, f64)>,
) {
    if text.is_empty() {
        out.push_str("## 2. CSS\n\nПропущено: корпус пуст.\n\n");
        return;
    }
    let mib = text.len() as f64 / 1_048_576.0;
    let (parse_ms, sheet) = measure(rounds, || {
        ferrum_css::parse_stylesheet(black_box(text))
    });
    let bytes = sheet.estimated_bytes();
    out.push_str(&format!(
        "## 2. CSS\n\n| Показатель | Значение |\n| --- | ---: |\n\
         | Размер исходника, МиБ | {mib:.2} |\n\
         | Парсинг, мс | {parse_ms:.1} |\n\
         | Парсинг, мс/МиБ | {:.1} |\n\
         | `Stylesheet::estimated_bytes()`, Б | {bytes} |\n\
         | estimated_bytes / исходник | {:.2}× |\n\n",
        parse_ms / mib,
        bytes as f64 / text.len() as f64,
    ));
    summary.push((
        "CSS (parse)".into(),
        parse_ms / (bytes as f64 / 1_048_576.0),
    ));
}

fn collect_images(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_images(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
        {
            out.push(path);
        }
    }
}

fn image_rows(
    files: Vec<(String, String, Vec<u8>)>,
    rounds: usize,
    out: &mut String,
    summary: &mut Vec<(String, f64)>,
) {
    out.push_str(
        "## 3. Изображения\n\n\
         | Файл | Формат | Размер, МиБ | Мп | Декод, мс | мс/Мп | retained_bytes, Б | retained после prewarm, Б | prewarm, мс |\n\
         | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for (display, format, bytes) in files {
        // Validate the fixture before timing; an undecodable file is reported
        // as skipped instead of aborting the whole probe.
        if let Err(error) = ferrum_image::decode_image_resource(&bytes) {
            out.push_str(&format!(
                "| {display} | {format} | пропущено ({error}) | — | — | — | — | — | — |\n"
            ));
            continue;
        }
        let (decode_ms, decoded) = measure(rounds, || {
            ferrum_image::decode_image_resource(black_box(&bytes))
                .expect("image fixture must decode")
        });
        let mp = (decoded.width as f64 * decoded.height as f64) / 1_000_000.0;
        let retained = decoded.retained_bytes();
        // Prewarm runs on a fresh decode each time so lazy mip levels are cold.
        let mut prewarm_samples = Vec::with_capacity(rounds);
        let mut warmed_retained = retained;
        for round in 0..=rounds {
            let img = ferrum_image::decode_image_resource(&bytes).expect("image fixture must decode");
            let start = Instant::now();
            img.prewarm_mip_pyramid();
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            let warmed = img.retained_bytes();
            black_box(&img);
            if round == 0 {
                warmed_retained = warmed;
            } else {
                prewarm_samples.push(elapsed);
            }
        }
        let prewarm_ms = median(prewarm_samples);
        out.push_str(&format!(
            "| {display} | {format} | {:.2} | {mp:.2} | {decode_ms:.1} | {:.1} | {retained} | {warmed_retained} | {prewarm_ms:.1} |\n",
            bytes.len() as f64 / 1_048_576.0,
            if mp > 0.0 { decode_ms / mp } else { 0.0 },
        ));
        let artifact_mib = warmed_retained as f64 / 1_048_576.0;
        summary.push((
            format!("Изображения {format} (decode)"),
            if artifact_mib > 0.0 {
                decode_ms / artifact_mib
            } else {
                0.0
            },
        ));
    }
    out.push('\n');
}

fn measure_images(
    dir: Option<&Path>,
    rounds: usize,
    out: &mut String,
    summary: &mut Vec<(String, f64)>,
) {
    let mut files = Vec::new();
    match dir {
        Some(dir) => {
            let mut paths = Vec::new();
            if dir.is_file() {
                paths.push(dir.to_path_buf());
            } else {
                collect_images(dir, &mut paths);
            }
            for path in paths {
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let format = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("?")
                    .to_ascii_uppercase();
                files.push((path.display().to_string(), format, bytes));
            }
        }
        None => {
            for fixture in [
                "assets/art/summits-dark.png",
                "tools/perf_fixtures/google/logo272x92.png",
                "tools/visual_fixtures/assets/base_sof0.jpg",
            ] {
                let path = PathBuf::from(fixture);
                if !path.is_file() {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let format = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("?")
                    .to_ascii_uppercase();
                files.push((fixture.to_string(), format, bytes));
            }
        }
    }
    if files.is_empty() {
        if dir.is_some() {
            out.push_str(
                "## 3. Изображения\n\nПропущено: в --img-dir нет файлов PNG/JPEG.\n\n",
            );
            return;
        }
        let bytes = synthetic_png();
        files.push(("synthetic 256×256".to_string(), "PNG".to_string(), bytes));
    }
    image_rows(files, rounds, out, summary);
}

fn measure_font(
    path: Option<&Path>,
    rounds: usize,
    out: &mut String,
    summary: &mut Vec<(String, f64)>,
) {
    let (bytes, label, format) = match path {
        Some(path) => (
            match std::fs::read(path) {
                Ok(bytes) => bytes,
                Err(error) => fail(&format!("cannot read {}: {error}", path.display())),
            },
            path.display().to_string(),
            path.extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("font")
                .to_ascii_uppercase(),
        ),
        None => (triangle_woff2(), "synthetic triangle".to_string(), "WOFF2".to_string()),
    };
    if bytes.is_empty() {
        out.push_str(&format!(
            "## 4. Шрифт ({format}: {label})\n\nПропущено: пустой файл.\n\n"
        ));
        return;
    }
    // Validate first so a non-font file reports skipped instead of aborting.
    if let Err(error) = TrueTypeFont::from_bytes(bytes.clone()) {
        out.push_str(&format!(
            "## 4. Шрифт ({format}: {label})\n\nПропущено: {error}\n\n"
        ));
        return;
    }
    let (unpack_ms, _font, storage) = {
        // Clone the input before the clock starts so the timer measures only
        // container unpacking and sfnt parsing, not the copy of the input.
        let mut kept: Option<TrueTypeFont> = None;
        let mut samples = Vec::with_capacity(rounds);
        let mut storage = 0usize;
        for round in 0..=rounds {
            let input = bytes.clone();
            let start = Instant::now();
            let font = TrueTypeFont::from_bytes(black_box(input))
                .expect("font fixture must decode");
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            storage = font.storage_bytes();
            kept = Some(font);
            if round > 0 {
                samples.push(elapsed);
            }
        }
        (median(samples), kept.expect("warmup font must exist"), storage)
    };
    let input_mib = bytes.len() as f64 / 1_048_576.0;
    out.push_str(&format!(
        "## 4. Шрифт ({format}: {label})\n\n| Показатель | Значение |\n| --- | ---: |\n\
         | Размер входа, Б | {} |\n\
         | Размер входа, МиБ | {:.2} |\n\
         | `TrueTypeFont::from_bytes` (распаковка + разбор), мс | {unpack_ms:.1} |\n\
         | мс/МиБ | {:.1} |\n\
         | `TrueTypeFont::storage_bytes()`, Б | {storage} |\n\n",
        bytes.len(),
        input_mib,
        unpack_ms / input_mib,
    ));
    summary.push((
        format!("Шрифт {format} (from_bytes)"),
        if storage > 0 {
            unpack_ms / (storage as f64 / 1_048_576.0)
        } else {
            0.0
        },
    ));
}

fn measure_sha(rounds: usize, out: &mut String) {
    let data: Vec<u8> = (0..SHA_BYTES)
        .map(|i| (i.wrapping_mul(31) >> 7) as u8)
        .collect();
    let (ms, digest) = measure(rounds, || ferrum_net::Sha2::Sha256.hash(black_box(&data)));
    let mib = SHA_BYTES as f64 / 1_048_576.0;
    let buffer_bytes = SHA_BYTES;
    out.push_str(&format!(
        "## 5. SHA-256 (буфер {buffer_bytes} Б)\n\n\
         | Буфер, МиБ | Время, мс | МиБ/с | Дайджест, Б |\n\
         | ---: | ---: | ---: | ---: |\n\
         | {mib:.1} | {ms:.1} | {:.1} | {} |\n\n",
        mib / (ms / 1000.0),
        digest.len(),
    ));
}

/// Measures the renderer pipe pair (4 MiB kernel buffer) for writer->reader
/// transfer of 1, 8 and 32 MiB blobs. Writer and reader run on two threads.
fn measure_pipe(rounds: usize, out: &mut String) -> f64 {
    out.push_str(
        "## 6. Труба renderer (4 МиБ буфер, writer→reader)\n\n\
         | Блоб, МиБ | Время, мс | МиБ/с | мс/МиБ |\n\
         | ---: | ---: | ---: | ---: |\n",
    );
    let mut one_mib_speed = 0.0;
    for &mib in &PIPE_BLOB_MIB {
        let blob = Arc::new(vec![0xA5u8; mib * 1024 * 1024]);
        let (ms, total) = measure(rounds, || {
            pipe_transfer(&blob).expect("anonymous pipe transfer")
        });
        let moved_mib = total.1 as f64 / 1_048_576.0;
        let speed = moved_mib / (ms / 1000.0);
        if mib == 1 {
            one_mib_speed = speed;
        }
        out.push_str(&format!(
            "| {mib} | {ms:.1} | {speed:.1} | {:.1} |\n",
            ms / moved_mib,
        ));
    }
    out.push('\n');
    one_mib_speed
}

/// One blob transfer over a fresh anonymous pipe pair; returns elapsed
/// milliseconds and bytes moved.
fn pipe_transfer(blob: &Arc<Vec<u8>>) -> std::io::Result<(f64, usize)> {
    let (mut reader, mut writer) = create_pipe_pair()?;
    let payload = Arc::clone(blob);
    let expected = payload.len();
    let start = Instant::now();
    let producer = std::thread::spawn(move || -> std::io::Result<()> {
        for chunk in payload.chunks(PIPE_CHUNK_BYTES) {
            writer.write_all(chunk)?;
        }
        writer.flush()
    });
    let mut sink = vec![0u8; PIPE_CHUNK_BYTES];
    let mut total = 0usize;
    loop {
        let read = reader.read(&mut sink)?;
        if read == 0 {
            break;
        }
        total += read;
    }
    producer
        .join()
        .map_err(|_| std::io::Error::other("pipe writer panicked"))??;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(total, expected);
    Ok((ms, total))
}

#[cfg(windows)]
fn create_pipe_pair() -> std::io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    // Same pipe geometry as the renderer transport: 4 MiB kernel buffer.
    let (read, write) = ferrum_platform::sandbox::pipe()?;
    let reader: Box<dyn Read + Send> = Box::new(std::fs::File::from(read));
    let writer: Box<dyn Write + Send> = Box::new(std::fs::File::from(write));
    Ok((reader, writer))
}

#[cfg(not(windows))]
fn create_pipe_pair() -> std::io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    let (read, write) = std::io::pipe()?;
    let reader: Box<dyn Read + Send> = Box::new(read);
    let writer: Box<dyn Write + Send> = Box::new(write);
    Ok((reader, writer))
}

fn measure_ipc(rounds: usize, out: &mut String, summary: &mut Vec<(String, f64)>) {
    let blob = vec![0x5Au8; IPC_BLOB_BYTES];
    let (encode_ms, encoded) = measure(rounds, || {
        let mut encoder = Encoder::default();
        encoder
            .blob(black_box(blob.as_slice()))
            .expect("blob fits MAX_PACKET");
        encoder.finish()
    });
    let (decode_ms, decoded_len) = measure(rounds, || {
        let mut decoder = Decoder::new(black_box(encoded.as_slice())).expect("packet fits MAX_PACKET");
        let borrowed = decoder.blob(MAX_PACKET).expect("blob decodes");
        decoder.end().expect("no trailing bytes");
        borrowed.len()
    });
    let packet_mib = encoded.len() as f64 / 1_048_576.0;
    out.push_str(&format!(
        "## 7. IPC-кодек (блоб 8 МиБ, MAX_PACKET = 72 МиБ)\n\n\
         | Показатель | Значение |\n| --- | ---: |\n\
         | Блоб, МиБ | {:.2} |\n\
         | Пакет `Encoder::blob`, Б | {} |\n\
         | `Encoder`, мс | {encode_ms:.2} |\n\
         | `Decoder`, мс | {decode_ms:.2} |\n\
         | Encode, МиБ/с | {:.1} |\n\
         | Decode, МиБ/с | {:.1} |\n\
         | Decoded, Б | {decoded_len} |\n\n",
        IPC_BLOB_BYTES as f64 / 1_048_576.0,
        encoded.len(),
        packet_mib / (encode_ms / 1000.0),
        packet_mib / (decode_ms / 1000.0),
    ));
    summary.push((
        "IPC (encode + decode)".into(),
        (encode_ms + decode_ms) / packet_mib,
    ));
}

fn main() {
    let (options, inputs) = parse_args();
    let rounds = options.rounds;
    let target_bytes = options.target_mb * 1024 * 1024;
    let mut report = String::new();
    let mut summary = Vec::new();

    let js = match &inputs.js {
        Some(root) => {
            let corpus = load_corpus(root, "js", target_bytes, "\n;\n");
            if corpus.is_empty() {
                synthetic_js(target_bytes)
            } else {
                corpus
            }
        }
        None => synthetic_js(target_bytes),
    };
    measure_js(&js, rounds, &mut report, &mut summary);

    let css = match &inputs.css {
        Some(root) => {
            let corpus = load_corpus(root, "css", target_bytes, "\n");
            if corpus.is_empty() {
                synthetic_css(target_bytes)
            } else {
                corpus
            }
        }
        None => synthetic_css(target_bytes),
    };
    measure_css(&css, rounds, &mut report, &mut summary);
    measure_images(inputs.img_dir.as_deref(), rounds, &mut report, &mut summary);
    measure_font(inputs.font.as_deref(), rounds, &mut report, &mut summary);
    measure_sha(rounds, &mut report);
    let pipe_speed = measure_pipe(rounds, &mut report);
    measure_ipc(rounds, &mut report, &mut summary);

    println!("# T030-0: кэш обработанных ресурсов и транспорт");
    println!("Окружение: release, {rounds} повторов, медиана; --target-mb {}.", options.target_mb);
    println!("Ресурсы: JS {:.2} МиБ, CSS {:.2} МиБ.\n", js.len() as f64 / 1_048_576.0, css.len() as f64 / 1_048_576.0);
    print!("{report}");
    println!("## Сводка: мс повторной обработки на 1 МБ переданных байт артефакта\n");
    println!("| Артефакт | мс/МБ артефакта |");
    println!("| --- | ---: |");
    for (label, ms_per_mb) in &summary {
        println!("| {label} | {ms_per_mb:.2} |");
    }
    println!("\nПропускная способность трубы (1 МиБ блоб): {pipe_speed:.1} МиБ/с.");
    println!("MAX_PACKET: {} Б.", MAX_PACKET);
}
