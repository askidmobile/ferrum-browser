//! Pure-Rust PDF content-stream interpreter, vector path rasterizer, text
//! extractor, and uncompressed 24-bit BMP encoder.

use super::parser::{Cursor, PdfDocument, PdfFont, PdfObj, PdfPage, PdfXObject, is_delim, is_ws};
use ferrum_image::RgbaImage;
use ferrum_render::{FontSystem, Painter};

const MAX_RENDER_DIM: u32 = 4096;
const MAX_RENDER_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_GSTATE_DEPTH: usize = 64;
const MAX_OPS: usize = 250_000;
const PDF_PT_TO_CSS_PX: f64 = 96.0 / 72.0;

#[derive(Debug, Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Returns `self * other` (row-vector convention used by PDF: `[x y 1] * M`).
    fn mul(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.e * other.a + self.f * other.c + other.e,
            f: self.e * other.b + self.f * other.d + other.f,
        }
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }

    fn scale_factor(self) -> f64 {
        let sx = (self.a * self.a + self.b * self.b).sqrt();
        let sy = (self.c * self.c + self.d * self.d).sqrt();
        ((sx + sy) * 0.5).max(0.01)
    }
}

#[derive(Debug, Clone)]
struct GState {
    ctm: Matrix,
    fill_rgb: [u8; 4],
    stroke_rgb: [u8; 4],
    line_width: f64,
    font_name: String,
    font_size: f64,
    char_space: f64,
    word_space: f64,
    horiz_scale: f64,
    leading: f64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            fill_rgb: [0, 0, 0, 255],
            stroke_rgb: [0, 0, 0, 255],
            line_width: 1.0,
            font_name: String::from("F1"),
            font_size: 12.0,
            char_space: 0.0,
            word_space: 0.0,
            horiz_scale: 100.0,
            leading: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
struct Subpath {
    points: Vec<(f32, f32)>,
    closed: bool,
}

#[derive(Debug, Clone)]
enum Token {
    Obj(PdfObj),
    Op(String),
}

fn tokenize_content(bytes: &[u8]) -> Vec<Token> {
    let mut cur = Cursor::new(bytes, 0);
    let mut tokens = Vec::new();
    while tokens.len() < MAX_OPS {
        cur.skip_ws_and_comments();
        if cur.eof() {
            break;
        }
        let Some(&b) = bytes.get(cur.pos) else {
            break;
        };
        match b {
            b'/' | b'(' | b'<' | b'[' => {
                if let Ok(obj) = cur.parse_object(0) {
                    tokens.push(Token::Obj(obj));
                } else {
                    cur.pos += 1;
                }
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if let Ok(num) = cur.read_number() {
                    tokens.push(Token::Obj(num));
                } else {
                    cur.pos += 1;
                }
            }
            b']' | b')' | b'>' | b'{' | b'}' => {
                cur.pos += 1;
            }
            _ => {
                let word = cur.read_word();
                if word.is_empty() {
                    cur.pos += 1;
                } else if word == "true" {
                    tokens.push(Token::Obj(PdfObj::Bool(true)));
                } else if word == "false" {
                    tokens.push(Token::Obj(PdfObj::Bool(false)));
                } else if word == "null" {
                    tokens.push(Token::Obj(PdfObj::Null));
                } else {
                    // Handle inline images (`BI ... ID ... EI`) safely by skipping payload.
                    if word == "ID" && is_ws(*bytes.get(cur.pos).unwrap_or(&b' ')) {
                        if let Some(rel) = bytes[cur.pos..].windows(4).position(|w| {
                            is_ws(w[0]) && w[1] == b'E' && w[2] == b'I' && (is_ws(w[3]) || is_delim(w[3]))
                        }) {
                            cur.pos += rel + 3;
                        } else {
                            break;
                        }
                    } else {
                        tokens.push(Token::Op(word));
                    }
                }
            }
        }
    }
    tokens
}

pub fn render_page(doc: &PdfDocument, page_index: usize, zoom: f32) -> Result<RgbaImage, String> {
    let mut fonts = FontSystem::new();
    render_page_with_fonts(doc, page_index, zoom, &mut fonts)
}

pub fn render_page_with_fonts(
    doc: &PdfDocument,
    page_index: usize,
    zoom: f32,
    fonts: &mut FontSystem,
) -> Result<RgbaImage, String> {
    let page = doc
        .pages
        .get(page_index)
        .ok_or_else(|| format!("PDF page index {page_index} out of bounds"))?;
    let safe_zoom = if zoom.is_finite() {
        zoom.clamp(0.1, 4.0) as f64
    } else {
        1.0
    };
    let scale = safe_zoom * PDF_PT_TO_CSS_PX;
    let w_f = (page.width_pt() * scale).round().max(1.0);
    let h_f = (page.height_pt() * scale).round().max(1.0);
    let mut width = (w_f as u32).min(MAX_RENDER_DIM);
    let mut height = (h_f as u32).min(MAX_RENDER_DIM);
    let mut eff_scale = scale;
    if (width as u64) * (height as u64) > MAX_RENDER_PIXELS {
        let ratio = ((MAX_RENDER_PIXELS as f64) / ((width as f64) * (height as f64))).sqrt();
        width = ((width as f64) * ratio).floor().max(1.0) as u32;
        height = ((height as f64) * ratio).floor().max(1.0) as u32;
        eff_scale *= ratio;
    }

    let mut painter = Painter::new(width, height);
    painter.clear([255, 255, 255, 255]);

    let base_ctm = build_page_transform(page, eff_scale);
    let mut ctx = Interpreter {
        page,
        painter: Some(&mut painter),
        fonts: Some(fonts),
        gstate: GState {
            ctm: base_ctm,
            ..GState::default()
        },
        gstack: Vec::new(),
        tm: Matrix::IDENTITY,
        tlm: Matrix::IDENTITY,
        in_text: false,
        subpaths: Vec::new(),
        cur_pt: None,
        extracted: None,
        last_text_y: None,
        xobject_depth: 0,
        active_fonts: &page.fonts,
        active_xobjects: &page.xobjects,
    };
    ctx.run(&page.contents);

    Ok(painter_to_rgba(&painter))
}

pub fn extract_text(doc: &PdfDocument, page_index: usize) -> String {
    let Some(page) = doc.pages.get(page_index) else {
        return String::new();
    };
    let mut out = String::new();
    let mut ctx = Interpreter {
        page,
        painter: None,
        fonts: None,
        gstate: GState::default(),
        gstack: Vec::new(),
        tm: Matrix::IDENTITY,
        tlm: Matrix::IDENTITY,
        in_text: false,
        subpaths: Vec::new(),
        cur_pt: None,
        extracted: Some(&mut out),
        last_text_y: None,
        xobject_depth: 0,
        active_fonts: &page.fonts,
        active_xobjects: &page.xobjects,
    };
    ctx.run(&page.contents);
    out
}

/// Case-insensitive text search across all PDF pages; returns `(page_index_0based, hit_count)`.
pub fn search_text(doc: &PdfDocument, query: &str) -> Vec<(usize, usize)> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for idx in 0..doc.page_count() {
        let hay = extract_text(doc, idx).to_lowercase();
        let count = hay.matches(&needle).count();
        if count > 0 {
            hits.push((idx, count));
        }
    }
    hits
}

fn build_page_transform(page: &PdfPage, scale: f64) -> Matrix {
    let [x0, y0, x1, y1] = page.crop_box;
    let w_pt = (x1 - x0).abs().max(1.0);
    let h_pt = (y1 - y0).abs().max(1.0);
    let translate = Matrix {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: -x0.min(x1),
        f: -y0.min(y1),
    };
    let rot = match page.rotate {
        90 => Matrix {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            e: h_pt,
            f: 0.0,
        },
        180 => Matrix {
            a: -1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            e: w_pt,
            f: h_pt,
        },
        270 => Matrix {
            a: 0.0,
            b: -1.0,
            c: 1.0,
            d: 0.0,
            e: 0.0,
            f: w_pt,
        },
        _ => Matrix::IDENTITY,
    };
    let eff_h = if page.rotate == 90 || page.rotate == 270 {
        w_pt
    } else {
        h_pt
    };
    // Flip PDF bottom-up Y axis into top-down raster pixel coordinates.
    let to_screen = Matrix {
        a: scale,
        b: 0.0,
        c: 0.0,
        d: -scale,
        e: 0.0,
        f: eff_h * scale,
    };
    translate.mul(rot).mul(to_screen)
}

struct Interpreter<'a, 'b> {
    page: &'a PdfPage,
    painter: Option<&'a mut Painter>,
    fonts: Option<&'a mut FontSystem>,
    gstate: GState,
    gstack: Vec<GState>,
    tm: Matrix,
    tlm: Matrix,
    in_text: bool,
    subpaths: Vec<Subpath>,
    cur_pt: Option<(f64, f64)>,
    extracted: Option<&'a mut String>,
    last_text_y: Option<f64>,
    xobject_depth: usize,
    active_fonts: &'b std::collections::HashMap<String, PdfFont>,
    active_xobjects: &'b std::collections::HashMap<String, PdfXObject>,
}

impl<'a, 'b> Interpreter<'a, 'b> {
    fn run(&mut self, contents: &[u8]) {
        let tokens = tokenize_content(contents);
        let mut operands: Vec<PdfObj> = Vec::new();
        for tok in tokens {
            match tok {
                Token::Obj(o) => {
                    if operands.len() < 128 {
                        operands.push(o);
                    }
                }
                Token::Op(op) => {
                    self.exec_op(&op, &operands);
                    operands.clear();
                }
            }
        }
    }

    fn exec_op(&mut self, op: &str, args: &[PdfObj]) {
        match op {
            // Graphics state
            "q" => {
                if self.gstack.len() < MAX_GSTATE_DEPTH {
                    self.gstack.push(self.gstate.clone());
                }
            }
            "Q" => {
                if let Some(prev) = self.gstack.pop() {
                    self.gstate = prev;
                }
            }
            "cm" if args.len() >= 6 => {
                let m = read_matrix(&args[args.len() - 6..]);
                self.gstate.ctm = m.mul(self.gstate.ctm);
            }
            "w" if !args.is_empty() => {
                if let Some(w) = args.last().and_then(PdfObj::as_f64) {
                    self.gstate.line_width = w.max(0.0);
                }
            }

            // Colors
            "rg" if args.len() >= 3 => {
                self.gstate.fill_rgb = rgb_from_args(&args[args.len() - 3..]);
            }
            "RG" if args.len() >= 3 => {
                self.gstate.stroke_rgb = rgb_from_args(&args[args.len() - 3..]);
            }
            "g" if !args.is_empty() => {
                let v = args.last().and_then(PdfObj::as_f64).unwrap_or(0.0);
                let c = f64_to_u8(v);
                self.gstate.fill_rgb = [c, c, c, 255];
            }
            "G" if !args.is_empty() => {
                let v = args.last().and_then(PdfObj::as_f64).unwrap_or(0.0);
                let c = f64_to_u8(v);
                self.gstate.stroke_rgb = [c, c, c, 255];
            }
            "k" if args.len() >= 4 => {
                self.gstate.fill_rgb = cmyk_to_rgba(&args[args.len() - 4..]);
            }
            "K" if args.len() >= 4 => {
                self.gstate.stroke_rgb = cmyk_to_rgba(&args[args.len() - 4..]);
            }

            // Path construction
            "m" if args.len() >= 2 => {
                let x = args[args.len() - 2].as_f64().unwrap_or(0.0);
                let y = args[args.len() - 1].as_f64().unwrap_or(0.0);
                let (sx, sy) = self.gstate.ctm.apply(x, y);
                self.subpaths.push(Subpath {
                    points: vec![(sx as f32, sy as f32)],
                    closed: false,
                });
                self.cur_pt = Some((x, y));
            }
            "l" if args.len() >= 2 => {
                let x = args[args.len() - 2].as_f64().unwrap_or(0.0);
                let y = args[args.len() - 1].as_f64().unwrap_or(0.0);
                self.push_line_to(x, y);
            }
            "c" if args.len() >= 6 => {
                let a = &args[args.len() - 6..];
                let (x1, y1) = (a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0));
                let (x2, y2) = (a[2].as_f64().unwrap_or(0.0), a[3].as_f64().unwrap_or(0.0));
                let (x3, y3) = (a[4].as_f64().unwrap_or(0.0), a[5].as_f64().unwrap_or(0.0));
                self.push_cubic(x1, y1, x2, y2, x3, y3);
            }
            "v" if args.len() >= 4 => {
                let (x0, y0) = self.cur_pt.unwrap_or((0.0, 0.0));
                let a = &args[args.len() - 4..];
                let (x2, y2) = (a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0));
                let (x3, y3) = (a[2].as_f64().unwrap_or(0.0), a[3].as_f64().unwrap_or(0.0));
                self.push_cubic(x0, y0, x2, y2, x3, y3);
            }
            "y" if args.len() >= 4 => {
                let a = &args[args.len() - 4..];
                let (x1, y1) = (a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0));
                let (x3, y3) = (a[2].as_f64().unwrap_or(0.0), a[3].as_f64().unwrap_or(0.0));
                self.push_cubic(x1, y1, x3, y3, x3, y3);
            }
            "h" => {
                if let Some(sp) = self.subpaths.last_mut() {
                    sp.closed = true;
                }
            }
            "re" if args.len() >= 4 => {
                let a = &args[args.len() - 4..];
                let x = a[0].as_f64().unwrap_or(0.0);
                let y = a[1].as_f64().unwrap_or(0.0);
                let w = a[2].as_f64().unwrap_or(0.0);
                let h = a[3].as_f64().unwrap_or(0.0);
                let p0 = self.gstate.ctm.apply(x, y);
                let p1 = self.gstate.ctm.apply(x + w, y);
                let p2 = self.gstate.ctm.apply(x + w, y + h);
                let p3 = self.gstate.ctm.apply(x, y + h);
                self.subpaths.push(Subpath {
                    points: vec![
                        (p0.0 as f32, p0.1 as f32),
                        (p1.0 as f32, p1.1 as f32),
                        (p2.0 as f32, p2.1 as f32),
                        (p3.0 as f32, p3.1 as f32),
                    ],
                    closed: true,
                });
                self.cur_pt = Some((x, y));
            }

            // Path painting
            "S" => {
                self.stroke_path();
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "s" => {
                self.close_last_subpath();
                self.stroke_path();
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "f" | "F" => {
                self.fill_path(false);
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "f*" => {
                self.fill_path(true);
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "B" => {
                self.fill_path(false);
                self.stroke_path();
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "B*" => {
                self.fill_path(true);
                self.stroke_path();
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "b" => {
                self.close_last_subpath();
                self.fill_path(false);
                self.stroke_path();
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "b*" => {
                self.close_last_subpath();
                self.fill_path(true);
                self.stroke_path();
                self.subpaths.clear();
                self.cur_pt = None;
            }
            "n" => {
                self.subpaths.clear();
                self.cur_pt = None;
            }

            // Text state & positioning
            "BT" => {
                self.in_text = true;
                self.tm = Matrix::IDENTITY;
                self.tlm = Matrix::IDENTITY;
            }
            "ET" => {
                self.in_text = false;
            }
            "Tf" if args.len() >= 2 => {
                if let Some(name) = args[args.len() - 2].as_name() {
                    self.gstate.font_name = name.to_owned();
                }
                if let Some(size) = args[args.len() - 1].as_f64() {
                    self.gstate.font_size = size;
                }
            }
            "TL" if !args.is_empty() => {
                self.gstate.leading = args.last().and_then(PdfObj::as_f64).unwrap_or(0.0);
            }
            "Tc" if !args.is_empty() => {
                self.gstate.char_space = args.last().and_then(PdfObj::as_f64).unwrap_or(0.0);
            }
            "Tw" if !args.is_empty() => {
                self.gstate.word_space = args.last().and_then(PdfObj::as_f64).unwrap_or(0.0);
            }
            "Tz" if !args.is_empty() => {
                self.gstate.horiz_scale = args.last().and_then(PdfObj::as_f64).unwrap_or(100.0);
            }
            "Td" if args.len() >= 2 => {
                let tx = args[args.len() - 2].as_f64().unwrap_or(0.0);
                let ty = args[args.len() - 1].as_f64().unwrap_or(0.0);
                let trans = Matrix {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: tx,
                    f: ty,
                };
                self.tlm = trans.mul(self.tlm);
                self.tm = self.tlm;
            }
            "TD" if args.len() >= 2 => {
                let tx = args[args.len() - 2].as_f64().unwrap_or(0.0);
                let ty = args[args.len() - 1].as_f64().unwrap_or(0.0);
                self.gstate.leading = -ty;
                let trans = Matrix {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: tx,
                    f: ty,
                };
                self.tlm = trans.mul(self.tlm);
                self.tm = self.tlm;
            }
            "Tm" if args.len() >= 6 => {
                let m = read_matrix(&args[args.len() - 6..]);
                self.tm = m;
                self.tlm = m;
            }
            "T*" => {
                let trans = Matrix {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: 0.0,
                    f: -self.gstate.leading,
                };
                self.tlm = trans.mul(self.tlm);
                self.tm = self.tlm;
            }
            "Tj" if !args.is_empty() && self.in_text => {
                if let Some(bytes) = args.last().and_then(PdfObj::as_str_bytes) {
                    self.show_text_bytes(bytes);
                }
            }
            "'" if !args.is_empty() && self.in_text => {
                self.exec_op("T*", &[]);
                if let Some(bytes) = args.last().and_then(PdfObj::as_str_bytes) {
                    self.show_text_bytes(bytes);
                }
            }
            "\"" if args.len() >= 3 && self.in_text => {
                let a = &args[args.len() - 3..];
                self.gstate.word_space = a[0].as_f64().unwrap_or(0.0);
                self.gstate.char_space = a[1].as_f64().unwrap_or(0.0);
                self.exec_op("T*", &[]);
                if let Some(bytes) = a[2].as_str_bytes() {
                    self.show_text_bytes(bytes);
                }
            }
            "TJ" if !args.is_empty() && self.in_text => {
                if let Some(arr) = args.last().and_then(PdfObj::as_array) {
                    let font = self.active_font();
                    let tz = self.gstate.horiz_scale / 100.0;
                    for item in arr {
                        match item {
                            PdfObj::Str(bytes) => self.show_text_bytes(bytes),
                            PdfObj::Int(_) | PdfObj::Real(_) => {
                                let adj = item.as_f64().unwrap_or(0.0);
                                let tx = (-adj / 1000.0) * self.gstate.font_size * tz;
                                self.tm = Matrix {
                                    a: 1.0,
                                    b: 0.0,
                                    c: 0.0,
                                    d: 1.0,
                                    e: tx,
                                    f: 0.0,
                                }
                                .mul(self.tm);
                                if adj < -180.0
                                    && let Some(out) = self.extracted.as_deref_mut()
                                    && !out.ends_with(' ')
                                    && !out.ends_with('\n')
                                    && !out.is_empty()
                                {
                                    out.push(' ');
                                }
                            }
                            _ => {}
                        }
                    }
                    let _ = font;
                }
            }
            "Do" if !args.is_empty() && self.xobject_depth < 6 => {
                if let Some(name) = args.last().and_then(PdfObj::as_name)
                    && let Some(xo) = self.active_xobjects.get(name).cloned()
                {
                    match xo {
                        PdfXObject::Image { width, height, rgba } => {
                            self.draw_xobject_image(width, height, &rgba);
                        }
                        PdfXObject::Form {
                            bbox: _,
                            matrix,
                            contents,
                            fonts: form_fonts,
                            xobjects: form_xobjects,
                        } => {
                            let saved_state = self.gstate.clone();
                            let saved_tm = self.tm;
                            let saved_tlm = self.tlm;
                            let saved_fonts = self.active_fonts;
                            let saved_xobjects = self.active_xobjects;
                            let m = Matrix {
                                a: matrix[0],
                                b: matrix[1],
                                c: matrix[2],
                                d: matrix[3],
                                e: matrix[4],
                                f: matrix[5],
                            };
                            self.gstate.ctm = m.mul(self.gstate.ctm);
                            self.xobject_depth += 1;
                            let mut merged_fonts = self.active_fonts.clone();
                            for (k, v) in form_fonts {
                                merged_fonts.insert(k, v);
                            }
                            let mut merged_xo = self.active_xobjects.clone();
                            for (k, v) in form_xobjects {
                                merged_xo.insert(k, v);
                            }
                            let mut child = Interpreter {
                                page: self.page,
                                painter: self.painter.take(),
                                fonts: self.fonts.take(),
                                gstate: self.gstate.clone(),
                                gstack: Vec::new(),
                                tm: self.tm,
                                tlm: self.tlm,
                                in_text: false,
                                subpaths: Vec::new(),
                                cur_pt: None,
                                extracted: self.extracted.take(),
                                last_text_y: self.last_text_y,
                                xobject_depth: self.xobject_depth,
                                active_fonts: &merged_fonts,
                                active_xobjects: &merged_xo,
                            };
                            child.run(&contents);
                            self.painter = child.painter;
                            self.fonts = child.fonts;
                            self.extracted = child.extracted;
                            self.last_text_y = child.last_text_y;
                            self.xobject_depth -= 1;
                            self.gstate = saved_state;
                            self.tm = saved_tm;
                            self.tlm = saved_tlm;
                            self.active_fonts = saved_fonts;
                            self.active_xobjects = saved_xobjects;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn draw_xobject_image(&mut self, img_w: u32, img_h: u32, rgba: &[u8]) {
        let Some(painter) = self.painter.as_deref_mut() else {
            return;
        };
        if img_w == 0 || img_h == 0 || rgba.len() < (img_w as usize) * (img_h as usize) * 4 {
            return;
        }
        let p0 = self.gstate.ctm.apply(0.0, 0.0);
        let p1 = self.gstate.ctm.apply(1.0, 0.0);
        let p2 = self.gstate.ctm.apply(1.0, 1.0);
        let p3 = self.gstate.ctm.apply(0.0, 1.0);
        let min_x = p0.0.min(p1.0).min(p2.0).min(p3.0).floor().max(0.0) as i32;
        let max_x = p0.0.max(p1.0).max(p2.0).max(p3.0).ceil().min(painter.width as f64 - 1.0) as i32;
        let min_y = p0.1.min(p1.1).min(p2.1).min(p3.1).floor().max(0.0) as i32;
        let max_y = p0.1.max(p1.1).max(p2.1).max(p3.1).ceil().min(painter.height as f64 - 1.0) as i32;
        let span_x = (max_x - min_x + 1).max(1) as f64;
        let span_y = (max_y - min_y + 1).max(1) as f64;
        for py in min_y..=max_y {
            let v = 1.0 - (((py - min_y) as f64 + 0.5) / span_y).clamp(0.0, 1.0);
            let sy = ((v * (img_h - 1) as f64).round() as usize).min(img_h as usize - 1);
            for px in min_x..=max_x {
                let u = (((px - min_x) as f64 + 0.5) / span_x).clamp(0.0, 1.0);
                let sx = ((u * (img_w - 1) as f64).round() as usize).min(img_w as usize - 1);
                let si = (sy * (img_w as usize) + sx) * 4;
                painter.blend_px(px, py, rgba[si], rgba[si + 1], rgba[si + 2], rgba[si + 3]);
            }
        }
    }

    fn active_font(&self) -> PdfFont {
        self.active_fonts
            .get(&self.gstate.font_name)
            .cloned()
            .unwrap_or_else(PdfFont::default_helvetica)
    }

    fn show_text_bytes(&mut self, bytes: &[u8]) {
        let font = self.active_font();
        let text = font
            .decode_bytes(bytes)
            .unwrap_or_else(|| decode_pdf_string_bytes(bytes));
        if text.is_empty() {
            return;
        }
        let trm = self.tm.mul(self.gstate.ctm);
        let tz = self.gstate.horiz_scale / 100.0;
        let font_px = (self.gstate.font_size.abs() * trm.scale_factor()).clamp(1.0, 256.0) as f32;

        if let Some(out) = self.extracted.as_deref_mut() {
            let cur_y = self.tm.f;
            if let Some(prev_y) = self.last_text_y {
                if (cur_y - prev_y).abs() > self.gstate.font_size.abs() * 0.4 {
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                }
            }
            out.push_str(&text);
            self.last_text_y = Some(cur_y);
        }

        if let (Some(painter), Some(fonts)) = (self.painter.as_deref_mut(), self.fonts.as_deref_mut()) {
            let (sx, sy) = trm.apply(0.0, 0.0);
            let family = if font.is_mono {
                "monospace"
            } else if font.is_serif {
                "serif"
            } else {
                "sans-serif"
            };
            let weight = if font.is_bold { 700 } else { 400 };
            painter.draw_text(
                fonts,
                sx as f32,
                sy as f32,
                &text,
                family,
                font_px,
                weight,
                font.is_italic,
                (self.gstate.char_space as f32) * (trm.scale_factor() as f32),
                self.gstate.fill_rgb,
            );
        }

        let mut advance = 0.0f64;
        for &b in bytes {
            let w_em = font.glyph_width_em(b as u32) as f64;
            let mut dx = w_em * self.gstate.font_size + self.gstate.char_space;
            if b == b' ' {
                dx += self.gstate.word_space;
            }
            advance += dx * tz;
        }
        self.tm = Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: advance,
            f: 0.0,
        }
        .mul(self.tm);
    }

    fn push_line_to(&mut self, x: f64, y: f64) {
        let (sx, sy) = self.gstate.ctm.apply(x, y);
        if let Some(sp) = self.subpaths.last_mut() {
            sp.points.push((sx as f32, sy as f32));
        } else {
            self.subpaths.push(Subpath {
                points: vec![(sx as f32, sy as f32)],
                closed: false,
            });
        }
        self.cur_pt = Some((x, y));
    }

    fn push_cubic(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) {
        let (x0, y0) = self.cur_pt.unwrap_or((x1, y1));
        let steps = 12usize;
        for i in 1..=steps {
            let t = (i as f64) / (steps as f64);
            let mt = 1.0 - t;
            let bx = mt * mt * mt * x0
                + 3.0 * mt * mt * t * x1
                + 3.0 * mt * t * t * x2
                + t * t * t * x3;
            let by = mt * mt * mt * y0
                + 3.0 * mt * mt * t * y1
                + 3.0 * mt * t * t * y2
                + t * t * t * y3;
            self.push_line_to(bx, by);
        }
    }

    fn close_last_subpath(&mut self) {
        if let Some(sp) = self.subpaths.last_mut() {
            sp.closed = true;
        }
    }

    fn stroke_path(&mut self) {
        let Some(painter) = self.painter.as_deref_mut() else {
            return;
        };
        let thickness = (self.gstate.line_width * self.gstate.ctm.scale_factor()).max(1.0) as f32;
        let color = self.gstate.stroke_rgb;
        for sp in &self.subpaths {
            if sp.points.len() < 2 {
                continue;
            }
            for w in sp.points.windows(2) {
                painter.draw_line(w[0].0, w[0].1, w[1].0, w[1].1, thickness, color);
            }
            if sp.closed && sp.points.len() >= 3 {
                let first = sp.points[0];
                let last = *sp.points.last().unwrap();
                painter.draw_line(last.0, last.1, first.0, first.1, thickness, color);
            }
        }
    }

    fn fill_path(&mut self, even_odd: bool) {
        let Some(painter) = self.painter.as_deref_mut() else {
            return;
        };
        let color = self.gstate.fill_rgb;
        if color[3] == 0 {
            return;
        }
        let mut edges: Vec<((f32, f32), (f32, f32))> = Vec::new();
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for sp in &self.subpaths {
            let n = sp.points.len();
            if n < 3 {
                continue;
            }
            for i in 0..n {
                let a = sp.points[i];
                let b = sp.points[(i + 1) % n];
                min_y = min_y.min(a.1).min(b.1);
                max_y = max_y.max(a.1).max(b.1);
                if (a.1 - b.1).abs() > 1e-5 {
                    edges.push((a, b));
                }
            }
        }
        if edges.is_empty() {
            return;
        }
        let y0 = (min_y.floor() as i32).max(0);
        let y1 = (max_y.ceil() as i32).min(painter.height as i32 - 1);
        let pw = painter.width as i32;
        let mut crossings: Vec<(f32, i32)> = Vec::new();
        for py in y0..=y1 {
            let sy = (py as f32) + 0.5;
            crossings.clear();
            for &(a, b) in &edges {
                let upward = b.1 > a.1;
                let (lo, hi) = if upward { (a.1, b.1) } else { (b.1, a.1) };
                if sy >= lo && sy < hi {
                    let t = (sy - a.1) / (b.1 - a.1);
                    let ix = a.0 + t * (b.0 - a.0);
                    crossings.push((ix, if upward { 1 } else { -1 }));
                }
            }
            crossings.sort_by(|x, y| x.0.total_cmp(&y.0));
            if even_odd {
                for pair in crossings.chunks_exact(2) {
                    let x0 = (pair[0].0.ceil() as i32).max(0);
                    let x1 = (pair[1].0.floor() as i32).min(pw - 1);
                    for px in x0..=x1 {
                        painter.blend_px(px, py, color[0], color[1], color[2], color[3]);
                    }
                }
            } else {
                let mut winding = 0i32;
                for w in crossings.windows(2) {
                    winding += w[0].1;
                    if winding != 0 {
                        let x0 = (w[0].0.ceil() as i32).max(0);
                        let x1 = (w[1].0.floor() as i32).min(pw - 1);
                        for px in x0..=x1 {
                            painter.blend_px(px, py, color[0], color[1], color[2], color[3]);
                        }
                    }
                }
            }
        }
    }
}

fn read_matrix(args: &[PdfObj]) -> Matrix {
    Matrix {
        a: args[0].as_f64().unwrap_or(1.0),
        b: args[1].as_f64().unwrap_or(0.0),
        c: args[2].as_f64().unwrap_or(0.0),
        d: args[3].as_f64().unwrap_or(1.0),
        e: args[4].as_f64().unwrap_or(0.0),
        f: args[5].as_f64().unwrap_or(0.0),
    }
}

fn f64_to_u8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgb_from_args(args: &[PdfObj]) -> [u8; 4] {
    [
        f64_to_u8(args[0].as_f64().unwrap_or(0.0)),
        f64_to_u8(args[1].as_f64().unwrap_or(0.0)),
        f64_to_u8(args[2].as_f64().unwrap_or(0.0)),
        255,
    ]
}

fn cmyk_to_rgba(args: &[PdfObj]) -> [u8; 4] {
    let c = args[0].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
    let m = args[1].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
    let y = args[2].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
    let k = args[3].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
    let r = (1.0 - c) * (1.0 - k);
    let g = (1.0 - m) * (1.0 - k);
    let b = (1.0 - y) * (1.0 - k);
    [f64_to_u8(r), f64_to_u8(g), f64_to_u8(b), 255]
}

fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|p| u16::from_be_bytes([p[0], p[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes.iter().map(|&b| winansi_char(b)).collect()
}

fn winansi_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x99 => '\u{2122}',
        other => other as char,
    }
}

fn painter_to_rgba(painter: &Painter) -> RgbaImage {
    let mut data = Vec::with_capacity(painter.pixels.len() * 4);
    for &px in &painter.pixels {
        let a = ((px >> 24) & 0xFF) as u8;
        let r = ((px >> 16) & 0xFF) as u8;
        let g = ((px >> 8) & 0xFF) as u8;
        let b = (px & 0xFF) as u8;
        data.extend_from_slice(&[r, g, b, a]);
    }
    RgbaImage {
        width: painter.width,
        height: painter.height,
        data,
    }
}

/// Encodes an [`RgbaImage`] as an uncompressed 24-bit bottom-up BMP byte stream
/// (supported by `ferrum_image::decode_bmp` and every standard viewer).
pub fn encode_bmp(img: &RgbaImage) -> Vec<u8> {
    let w = img.width as usize;
    let h = img.height as usize;
    let row_bytes = w.saturating_mul(3);
    let stride = (row_bytes + 3) & !3;
    let pixel_bytes = stride.saturating_mul(h);
    let file_size = 54usize.saturating_add(pixel_bytes);
    let mut out = vec![0u8; file_size];

    // BITMAPFILEHEADER (14 bytes)
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());

    // BITMAPINFOHEADER (40 bytes)
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(img.width as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(img.height as i32).to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes()); // planes
    out[28..30].copy_from_slice(&24u16.to_le_bytes()); // bpp
    out[34..38].copy_from_slice(&(pixel_bytes as u32).to_le_bytes());

    // Bottom-up BGR rows
    for y in 0..h {
        let src_y = h - 1 - y;
        let dst_row = 54 + y * stride;
        let src_row = src_y * w * 4;
        for x in 0..w {
            let si = src_row + x * 4;
            let di = dst_row + x * 3;
            let r = img.data[si];
            let g = img.data[si + 1];
            let b = img.data[si + 2];
            out[di] = b;
            out[di + 1] = g;
            out[di + 2] = r;
        }
    }
    out
}
