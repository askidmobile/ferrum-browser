//! Pure-Rust PDF 1.4–1.7 document parser.
//!
//! Supports classic `xref` tables with `/Prev` chains, PDF 1.5+ cross-reference
//! streams (`/Type /XRef`) and object streams (`/Type /ObjStm`), `/FlateDecode`
//! (reusing `ferrum_net::deflate::decompress_zlib_limited`), PNG predictors,
//! `/ASCIIHexDecode`, `/ASCII85Decode`, recursive `/Pages` tree traversal with
//! inherited `/MediaBox`/`/CropBox`/`/Rotate`/`/Resources`, and basic `/Font`
//! metadata. Zero external crates.

use ferrum_net::deflate::decompress_zlib_limited;
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_OBJECTS: usize = 100_000;
const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_PREV_HOPS: usize = 32;
const MAX_PAGES: usize = 2_000;
const MAX_RESOLVE_DEPTH: usize = 16;
const MAX_PAGE_TREE_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub enum PdfObj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<PdfObj>),
    Dict(BTreeMap<String, PdfObj>),
    Stream {
        dict: BTreeMap<String, PdfObj>,
        data: Vec<u8>,
    },
    Ref(u32, u16),
}

impl PdfObj {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Real(v) if v.is_finite() => Some(*v as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Real(v) if v.is_finite() => Some(*v),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_str_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Str(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PdfObj]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<String, PdfObj>> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PdfXObject {
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Form {
        bbox: [f64; 4],
        matrix: [f64; 6],
        contents: Vec<u8>,
        fonts: HashMap<String, PdfFont>,
        xobjects: HashMap<String, PdfXObject>,
    },
}

#[derive(Debug, Clone)]
pub struct PdfFont {
    pub base_font: String,
    pub subtype: String,
    pub first_char: u32,
    pub widths: Option<Vec<f32>>,
    pub to_unicode: HashMap<u16, String>,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_mono: bool,
    pub is_serif: bool,
}

impl PdfFont {
    pub fn default_helvetica() -> Self {
        Self {
            base_font: String::from("Helvetica"),
            subtype: String::from("Type1"),
            first_char: 0,
            widths: None,
            to_unicode: HashMap::new(),
            is_bold: false,
            is_italic: false,
            is_mono: false,
            is_serif: false,
        }
    }

    pub fn decode_bytes(&self, bytes: &[u8]) -> Option<String> {
        if self.to_unicode.is_empty() {
            return None;
        }
        let mut out = String::new();
        let mut i = 0usize;
        let mut matched = false;
        while i < bytes.len() {
            if i + 1 < bytes.len() {
                let code2 = u16::from_be_bytes([bytes[i], bytes[i + 1]]);
                if let Some(s) = self.to_unicode.get(&code2) {
                    out.push_str(s);
                    i += 2;
                    matched = true;
                    continue;
                }
            }
            let code1 = bytes[i] as u16;
            if let Some(s) = self.to_unicode.get(&code1) {
                out.push_str(s);
                matched = true;
            } else {
                out.push(bytes[i] as char);
            }
            i += 1;
        }
        matched.then_some(out)
    }

    /// Approximate horizontal advance in em units for one byte/code point.
    pub fn glyph_width_em(&self, code: u32) -> f32 {
        if let Some(ws) = &self.widths
            && code >= self.first_char
        {
            let idx = (code - self.first_char) as usize;
            if let Some(&w) = ws.get(idx)
                && w > 0.0
                && w.is_finite()
            {
                return w / 1000.0;
            }
        }
        if self.is_mono {
            return 0.6;
        }
        match code {
            0x20 => 0.278,
            b'i' as u32 | b'l' as u32 | b'I' as u32 | b'.' as u32 | b',' as u32 | b':' as u32
            | b';' as u32 | b'!' as u32 | b'|' as u32 => 0.278,
            b'f' as u32 | b'j' as u32 | b'r' as u32 | b't' as u32 => 0.35,
            b'm' as u32 | b'w' as u32 | b'M' as u32 | b'W' as u32 => 0.833,
            b'A'..=b'Z' => 0.667,
            b'0'..=b'9' => 0.556,
            _ => 0.52,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PdfPage {
    pub media_box: [f64; 4],
    pub crop_box: [f64; 4],
    pub rotate: i32,
    pub fonts: HashMap<String, PdfFont>,
    pub xobjects: HashMap<String, PdfXObject>,
    pub contents: Vec<u8>,
}

impl PdfPage {
    pub fn width_pt(&self) -> f64 {
        let b = self.crop_box;
        let w = (b[2] - b[0]).abs();
        if self.rotate == 90 || self.rotate == 270 {
            (b[3] - b[1]).abs().max(1.0)
        } else {
            w.max(1.0)
        }
    }

    pub fn height_pt(&self) -> f64 {
        let b = self.crop_box;
        let h = (b[3] - b[1]).abs();
        if self.rotate == 90 || self.rotate == 270 {
            (b[2] - b[0]).abs().max(1.0)
        } else {
            h.max(1.0)
        }
    }
}

#[derive(Debug, Clone)]
pub struct PdfDocument {
    pub version: (u8, u8),
    pub title: Option<String>,
    pub author: Option<String>,
    pub pages: Vec<PdfPage>,
}

impl PdfDocument {
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let version = parse_header(bytes)?;
        let startxref = find_startxref(bytes)?;

        let mut xref: HashMap<u32, XrefEntry> = HashMap::new();
        let mut trailer: BTreeMap<String, PdfObj> = BTreeMap::new();
        let mut cur_off = startxref;
        let mut visited_xrefs = HashSet::new();

        for _ in 0..MAX_PREV_HOPS {
            if cur_off >= bytes.len() || !visited_xrefs.insert(cur_off) {
                break;
            }
            let (entries, tdict) = parse_xref_at(bytes, cur_off)?;
            for (obj_num, entry) in entries {
                if xref.len() >= MAX_OBJECTS && !xref.contains_key(&obj_num) {
                    return Err(String::from("PDF exceeds maximum object table limit"));
                }
                xref.entry(obj_num).or_insert(entry);
            }
            let prev = tdict.get("Prev").and_then(PdfObj::as_int);
            for (k, v) in tdict {
                trailer.entry(k).or_insert(v);
            }
            match prev {
                Some(p) if p >= 0 => cur_off = p as usize,
                _ => break,
            }
        }

        if trailer.is_empty() {
            return Err(String::from("PDF missing trailer dictionary"));
        }

        let mut loader = ObjLoader {
            bytes,
            xref,
            cache: HashMap::new(),
            obj_stm_cache: HashMap::new(),
        };

        let root_ref = trailer
            .get("Root")
            .cloned()
            .ok_or_else(|| String::from("PDF trailer missing /Root"))?;
        let root = loader.resolve_obj(&root_ref, 0)?;
        let root_dict = root
            .as_dict()
            .ok_or_else(|| String::from("PDF /Root catalog is not a dictionary"))?;

        let (title, author) = if let Some(info_ref) = trailer.get("Info").cloned() {
            if let Ok(info) = loader.resolve_obj(&info_ref, 0)
                && let Some(d) = info.as_dict()
            {
                let t = d
                    .get("Title")
                    .and_then(|o| loader.resolve_obj(o, 1).ok())
                    .and_then(|o| o.as_str_bytes().map(decode_pdf_text_string));
                let a = d
                    .get("Author")
                    .and_then(|o| loader.resolve_obj(o, 1).ok())
                    .and_then(|o| o.as_str_bytes().map(decode_pdf_text_string));
                (t, a)
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let pages_ref = root_dict
            .get("Pages")
            .cloned()
            .ok_or_else(|| String::from("PDF catalog missing /Pages"))?;
        let mut pages = Vec::new();
        let mut visited_nodes = HashSet::new();
        let default_mb = [0.0, 0.0, 612.0, 792.0];
        loader.collect_pages(
            &pages_ref,
            default_mb,
            0,
            &HashMap::new(),
            &HashMap::new(),
            &mut pages,
            &mut visited_nodes,
            0,
        )?;
        if pages.is_empty() {
            return Err(String::from("PDF contains no pages"));
        }

        Ok(Self {
            version,
            title,
            author,
            pages,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum XrefEntry {
    Free,
    InFile(usize),
    Compressed { stm_obj: u32, index: usize },
}

struct ObjLoader<'a> {
    bytes: &'a [u8],
    xref: HashMap<u32, XrefEntry>,
    cache: HashMap<u32, PdfObj>,
    obj_stm_cache: HashMap<u32, HashMap<u32, Vec<u8>>>,
}

impl<'a> ObjLoader<'a> {
    fn resolve_obj(&mut self, obj: &PdfObj, depth: usize) -> Result<PdfObj, String> {
        if depth > MAX_RESOLVE_DEPTH {
            return Err(String::from("PDF indirect reference nesting too deep"));
        }
        match obj {
            PdfObj::Ref(num, _gen) => self.get_indirect(*num, depth + 1),
            other => Ok(other.clone()),
        }
    }

    fn get_indirect(&mut self, obj_num: u32, depth: usize) -> Result<PdfObj, String> {
        if depth > MAX_RESOLVE_DEPTH {
            return Err(String::from("PDF indirect reference cycle or excessive depth"));
        }
        if let Some(cached) = self.cache.get(&obj_num) {
            return Ok(cached.clone());
        }
        let Some(&entry) = self.xref.get(&obj_num) else {
            return Ok(PdfObj::Null);
        };
        let parsed = match entry {
            XrefEntry::Free => PdfObj::Null,
            XrefEntry::InFile(off) => {
                if off >= self.bytes.len() {
                    return Err(format!("PDF object {obj_num} offset out of bounds"));
                }
                let mut cur = Cursor::new(self.bytes, off);
                let _num = cur.read_int()?;
                let _gen = cur.read_int()?;
                cur.expect_keyword(b"obj")?;
                let obj = cur.parse_object_with_len(self, depth + 1)?;
                obj
            }
            XrefEntry::Compressed { stm_obj, index: _ } => {
                if !self.obj_stm_cache.contains_key(&stm_obj) {
                    let stm = self.get_indirect(stm_obj, depth + 1)?;
                    let map = parse_obj_stm(&stm)?;
                    self.obj_stm_cache.insert(stm_obj, map);
                }
                let raw = self
                    .obj_stm_cache
                    .get(&stm_obj)
                    .and_then(|m| m.get(&obj_num))
                    .cloned();
                match raw {
                    Some(slice) => {
                        let mut cur = Cursor::new(&slice, 0);
                        cur.parse_object(0)?
                    }
                    None => PdfObj::Null,
                }
            }
        };
        if self.cache.len() < MAX_OBJECTS {
            self.cache.insert(obj_num, parsed.clone());
        }
        Ok(parsed)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pages(
        &mut self,
        node_ref: &PdfObj,
        inh_media_box: [f64; 4],
        inh_rotate: i32,
        inh_fonts: &HashMap<String, PdfFont>,
        inh_xobjects: &HashMap<String, PdfXObject>,
        out: &mut Vec<PdfPage>,
        visited: &mut HashSet<u32>,
        depth: usize,
    ) -> Result<(), String> {
        if depth > MAX_PAGE_TREE_DEPTH || out.len() >= MAX_PAGES {
            return Ok(());
        }
        if let PdfObj::Ref(n, _) = node_ref
            && !visited.insert(*n)
        {
            return Ok(());
        }
        let node = self.resolve_obj(node_ref, 0)?;
        let Some(dict) = node.as_dict().cloned() else {
            return Ok(());
        };

        let media_box = dict
            .get("MediaBox")
            .and_then(|o| self.resolve_box(o))
            .unwrap_or(inh_media_box);
        let crop_box = dict
            .get("CropBox")
            .and_then(|o| self.resolve_box(o))
            .unwrap_or(media_box);
        let rotate = dict
            .get("Rotate")
            .and_then(|o| self.resolve_obj(o, 1).ok())
            .and_then(|o| o.as_int())
            .map(|r| (r.rem_euclid(360)) as i32)
            .unwrap_or(inh_rotate);

        let mut fonts = inh_fonts.clone();
        let mut xobjects = inh_xobjects.clone();
        if let Some(res_obj) = dict.get("Resources").cloned()
            && let Ok(res) = self.resolve_obj(&res_obj, 1)
            && let Some(res_dict) = res.as_dict().cloned()
        {
            self.merge_resources(&res_dict, &mut fonts, &mut xobjects, 0);
        }

        let node_type = dict.get("Type").and_then(PdfObj::as_name).unwrap_or("");
        if node_type == "Pages" || dict.contains_key("Kids") {
            if let Some(kids_obj) = dict.get("Kids").cloned()
                && let Ok(kids_resolved) = self.resolve_obj(&kids_obj, 1)
                && let Some(kids) = kids_resolved.as_array()
            {
                for kid in kids {
                    if out.len() >= MAX_PAGES {
                        break;
                    }
                    self.collect_pages(
                        kid,
                        media_box,
                        rotate,
                        &fonts,
                        &xobjects,
                        out,
                        visited,
                        depth + 1,
                    )?;
                }
            }
            return Ok(());
        }

        if node_type == "Page" || dict.contains_key("Contents") || depth > 0 {
            let mut contents = Vec::new();
            if let Some(cobj) = dict.get("Contents").cloned() {
                let resolved = self.resolve_obj(&cobj, 1)?;
                match resolved {
                    PdfObj::Stream { dict: sd, data } => {
                        let decoded = decode_stream(&sd, &data)?;
                        if decoded.len() <= MAX_STREAM_BYTES {
                            contents = decoded;
                        }
                    }
                    PdfObj::Array(arr) => {
                        for item in arr {
                            let part = self.resolve_obj(&item, 2)?;
                            if let PdfObj::Stream { dict: sd, data } = part {
                                let decoded = decode_stream(&sd, &data)?;
                                if contents.len().saturating_add(decoded.len()) > MAX_STREAM_BYTES {
                                    return Err(String::from("PDF page contents exceed size cap"));
                                }
                                contents.extend_from_slice(&decoded);
                                contents.push(b'\n');
                            }
                        }
                    }
                    _ => {}
                }
            }
            out.push(PdfPage {
                media_box,
                crop_box,
                rotate,
                fonts,
                xobjects,
                contents,
            });
        }
        Ok(())
    }

    fn resolve_box(&mut self, obj: &PdfObj) -> Option<[f64; 4]> {
        let resolved = self.resolve_obj(obj, 1).ok()?;
        let arr = resolved.as_array()?;
        if arr.len() != 4 {
            return None;
        }
        let x0 = arr[0].as_f64()?;
        let y0 = arr[1].as_f64()?;
        let x1 = arr[2].as_f64()?;
        let y1 = arr[3].as_f64()?;
        Some([x0, y0, x1, y1])
    }

    fn parse_font_dict(&mut self, dict: &BTreeMap<String, PdfObj>) -> PdfFont {
        let base_font = dict
            .get("BaseFont")
            .and_then(|o| self.resolve_obj(o, 1).ok())
            .and_then(|o| o.as_name().map(str::to_owned))
            .unwrap_or_else(|| String::from("Helvetica"));
        let subtype = dict
            .get("Subtype")
            .and_then(|o| self.resolve_obj(o, 1).ok())
            .and_then(|o| o.as_name().map(str::to_owned))
            .unwrap_or_else(|| String::from("Type1"));
        let first_char = dict
            .get("FirstChar")
            .and_then(|o| self.resolve_obj(o, 1).ok())
            .and_then(|o| o.as_int())
            .filter(|&v| v >= 0)
            .unwrap_or(0) as u32;
        let widths = dict
            .get("Widths")
            .and_then(|o| self.resolve_obj(o, 1).ok())
            .and_then(|o| {
                o.as_array().map(|arr| {
                    arr.iter()
                        .take(512)
                        .map(|w| w.as_f64().unwrap_or(500.0) as f32)
                        .collect::<Vec<f32>>()
                })
            });
        let to_unicode = dict
            .get("ToUnicode")
            .cloned()
            .and_then(|o| self.resolve_obj(&o, 2).ok())
            .and_then(|o| match o {
                PdfObj::Stream { dict: sd, data } => decode_stream(&sd, &data).ok(),
                _ => None,
            })
            .map(|raw| parse_tounicode_cmap(&raw))
            .unwrap_or_default();
        let lower = base_font.to_ascii_lowercase();
        let is_bold = lower.contains("bold") || lower.contains("black") || lower.contains("heavy");
        let is_italic = lower.contains("italic") || lower.contains("oblique");
        let is_mono = lower.contains("courier") || lower.contains("mono");
        let is_serif = lower.contains("times") || lower.contains("serif") || lower.contains("georgia");
        PdfFont {
            base_font,
            subtype,
            first_char,
            widths,
            to_unicode,
            is_bold,
            is_italic,
            is_mono,
            is_serif,
        }
    }

    fn merge_resources(
        &mut self,
        res_dict: &BTreeMap<String, PdfObj>,
        fonts: &mut HashMap<String, PdfFont>,
        xobjects: &mut HashMap<String, PdfXObject>,
        depth: usize,
    ) {
        if depth > 6 {
            return;
        }
        if let Some(font_map_obj) = res_dict.get("Font").cloned()
            && let Ok(font_map) = self.resolve_obj(&font_map_obj, 2)
            && let Some(fd) = font_map.as_dict()
        {
            for (fname, fref) in fd {
                if let Ok(fobj) = self.resolve_obj(fref, 3)
                    && let Some(fdict) = fobj.as_dict()
                {
                    fonts.insert(fname.clone(), self.parse_font_dict(fdict));
                }
            }
        }
        if let Some(xo_map_obj) = res_dict.get("XObject").cloned()
            && let Ok(xo_map) = self.resolve_obj(&xo_map_obj, 2)
            && let Some(xd) = xo_map.as_dict()
        {
            for (name, xref) in xd.iter().take(64) {
                if let Ok(PdfObj::Stream { dict: sdict, data }) = self.resolve_obj(xref, 3)
                    && let Some(parsed) = self.parse_xobject(&sdict, &data, depth + 1)
                {
                    xobjects.insert(name.clone(), parsed);
                }
            }
        }
    }

    fn parse_xobject(
        &mut self,
        dict: &BTreeMap<String, PdfObj>,
        raw_data: &[u8],
        depth: usize,
    ) -> Option<PdfXObject> {
        let subtype = dict.get("Subtype").and_then(PdfObj::as_name)?;
        match subtype {
            "Image" => {
                let w = dict.get("Width").and_then(PdfObj::as_int)?.clamp(1, 4096) as u32;
                let h = dict.get("Height").and_then(PdfObj::as_int)?.clamp(1, 4096) as u32;
                let filter_name = match dict.get("Filter") {
                    Some(PdfObj::Name(n)) => Some(n.as_str()),
                    Some(PdfObj::Array(a)) if a.len() == 1 => a[0].as_name(),
                    _ => None,
                };
                if matches!(filter_name, Some("DCTDecode" | "DCT")) {
                    let img = ferrum_image::decode_image(raw_data).ok()?;
                    return Some(PdfXObject::Image {
                        width: img.width,
                        height: img.height,
                        rgba: img.data,
                    });
                }
                let decoded = decode_stream(dict, raw_data).ok()?;
                let cs = dict
                    .get("ColorSpace")
                    .and_then(|o| self.resolve_obj(o, 1).ok())
                    .and_then(|o| o.as_name().map(str::to_owned))
                    .unwrap_or_else(|| String::from("DeviceRGB"));
                let px_count = (w as usize).saturating_mul(h as usize);
                let mut rgba = Vec::with_capacity(px_count.saturating_mul(4));
                if cs.contains("Gray") {
                    if decoded.len() < px_count {
                        return None;
                    }
                    for &g in &decoded[..px_count] {
                        rgba.extend_from_slice(&[g, g, g, 255]);
                    }
                } else {
                    let need = px_count.saturating_mul(3);
                    if decoded.len() < need {
                        return None;
                    }
                    for rgb in decoded[..need].chunks_exact(3) {
                        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                    }
                }
                Some(PdfXObject::Image {
                    width: w,
                    height: h,
                    rgba,
                })
            }
            "Form" if depth <= 6 => {
                let bbox = dict
                    .get("BBox")
                    .and_then(|o| self.resolve_box(o))
                    .unwrap_or([0.0, 0.0, 100.0, 100.0]);
                let matrix = dict
                    .get("Matrix")
                    .and_then(|o| self.resolve_obj(o, 1).ok())
                    .and_then(|o| {
                        let a = o.as_array()?;
                        if a.len() != 6 {
                            return None;
                        }
                        Some([
                            a[0].as_f64()?,
                            a[1].as_f64()?,
                            a[2].as_f64()?,
                            a[3].as_f64()?,
                            a[4].as_f64()?,
                            a[5].as_f64()?,
                        ])
                    })
                    .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                let contents = decode_stream(dict, raw_data).ok()?;
                let mut f_fonts = HashMap::new();
                let mut f_xobjects = HashMap::new();
                if let Some(res_obj) = dict.get("Resources").cloned()
                    && let Ok(res) = self.resolve_obj(&res_obj, 1)
                    && let Some(rd) = res.as_dict().cloned()
                {
                    self.merge_resources(&rd, &mut f_fonts, &mut f_xobjects, depth + 1);
                }
                Some(PdfXObject::Form {
                    bbox,
                    matrix,
                    contents,
                    fonts: f_fonts,
                    xobjects: f_xobjects,
                })
            }
            _ => None,
        }
    }
}

/// Parses a PDF `/ToUnicode` CMap stream (`beginbfchar` / `beginbfrange`).
pub fn parse_tounicode_cmap(cmap: &[u8]) -> HashMap<u16, String> {
    let mut map = HashMap::new();
    let text = String::from_utf8_lossy(cmap);
    let mut mode = 0u8; // 0=none, 1=bfchar, 2=bfrange
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.ends_with("beginbfchar") {
            mode = 1;
            continue;
        }
        if line.ends_with("beginbfrange") {
            mode = 2;
            continue;
        }
        if line == "endbfchar" || line == "endbfrange" {
            mode = 0;
            continue;
        }
        if mode == 1 {
            let hexes = extract_angle_hex_tokens(line);
            if hexes.len() >= 2
                && let Some(src) = parse_u16_hex(&hexes[0])
            {
                map.insert(src, decode_utf16be_hex(&hexes[1]));
            }
        } else if mode == 2 {
            let hexes = extract_angle_hex_tokens(line);
            if hexes.len() >= 3
                && let (Some(lo), Some(hi), Some(dst_start)) = (
                    parse_u16_hex(&hexes[0]),
                    parse_u16_hex(&hexes[1]),
                    parse_u16_hex(&hexes[2]),
                )
            {
                let count = (hi.saturating_sub(lo)).min(512);
                for delta in 0..=count {
                    if let Some(ch) = char::from_u32(dst_start as u32 + delta as u32) {
                        map.insert(lo + delta, ch.to_string());
                    }
                }
            }
        }
    }
    map
}

fn extract_angle_hex_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(s) = rest.find('<') {
        let after = &rest[s + 1..];
        let Some(e) = after.find('>') else { break };
        out.push(after[..e].chars().filter(|c| !c.is_whitespace()).collect());
        rest = &after[e + 1..];
    }
    out
}

fn parse_u16_hex(hex: &str) -> Option<u16> {
    u16::from_str_radix(hex, 16).ok()
}

fn decode_utf16be_hex(hex: &str) -> String {
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let chars: Vec<char> = hex.chars().collect();
    for pair in chars.chunks_exact(2) {
        let s: String = pair.iter().collect();
        if let Ok(b) = u8::from_str_radix(&s, 16) {
            bytes.push(b);
        }
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn parse_header(bytes: &[u8]) -> Result<(u8, u8), String> {
    if bytes.len() < 8 {
        return Err(String::from("File is too short to be a valid PDF"));
    }
    let search_len = bytes.len().min(1024);
    let pos = bytes[..search_len]
        .windows(5)
        .position(|w| w == b"%PDF-")
        .ok_or_else(|| String::from("Missing %PDF- header"))?;
    let rest = &bytes[pos + 5..];
    if rest.len() < 3 || rest[1] != b'.' || !rest[0].is_ascii_digit() || !rest[2].is_ascii_digit() {
        return Err(String::from("Invalid PDF version header"));
    }
    let major = rest[0] - b'0';
    let minor = rest[2] - b'0';
    if major != 1 || minor > 7 {
        return Err(format!("Unsupported PDF version {major}.{minor}"));
    }
    Ok((major, minor))
}

fn find_startxref(bytes: &[u8]) -> Result<usize, String> {
    let tail_start = bytes.len().saturating_sub(4096);
    let tail = &bytes[tail_start..];
    let marker = b"startxref";
    let rel = tail
        .windows(marker.len())
        .rposition(|w| w == marker)
        .ok_or_else(|| String::from("PDF missing startxref offset"))?;
    let mut cur = Cursor::new(bytes, tail_start + rel + marker.len());
    let off = cur.read_int()?;
    if off < 0 || (off as usize) >= bytes.len() {
        return Err(String::from("PDF startxref offset out of bounds"));
    }
    Ok(off as usize)
}

fn parse_xref_at(
    bytes: &[u8],
    offset: usize,
) -> Result<(Vec<(u32, XrefEntry)>, BTreeMap<String, PdfObj>), String> {
    let mut cur = Cursor::new(bytes, offset);
    cur.skip_ws_and_comments();
    if cur.starts_with(b"xref")
        && bytes
            .get(cur.pos + 4)
            .is_none_or(|b| is_ws(*b))
    {
        cur.pos += 4;
        parse_classic_xref(&mut cur)
    } else {
        parse_xref_stream(&mut cur)
    }
}

fn parse_classic_xref(
    cur: &mut Cursor<'_>,
) -> Result<(Vec<(u32, XrefEntry)>, BTreeMap<String, PdfObj>), String> {
    let mut entries = Vec::new();
    loop {
        cur.skip_ws_and_comments();
        if cur.starts_with(b"trailer") {
            cur.pos += 7;
            break;
        }
        let first = cur.read_int()?;
        let count = cur.read_int()?;
        if first < 0 || count < 0 || (count as usize) > MAX_OBJECTS {
            return Err(String::from("Invalid classic xref subsection header"));
        }
        for i in 0..(count as u32) {
            let off = cur.read_int()?;
            let _gen = cur.read_int()?;
            cur.skip_ws_and_comments();
            let flag = cur.read_byte()?;
            let obj_num = first as u32 + i;
            if flag == b'n' && off >= 0 {
                entries.push((obj_num, XrefEntry::InFile(off as usize)));
            } else if flag == b'f' {
                entries.push((obj_num, XrefEntry::Free));
            } else {
                return Err(String::from("Invalid classic xref entry flag"));
            }
        }
    }
    let t_obj = cur.parse_object(0)?;
    let trailer = t_obj
        .as_dict()
        .cloned()
        .ok_or_else(|| String::from("PDF trailer is not a dictionary"))?;
    Ok((entries, trailer))
}

fn parse_xref_stream(
    cur: &mut Cursor<'_>,
) -> Result<(Vec<(u32, XrefEntry)>, BTreeMap<String, PdfObj>), String> {
    let _obj_num = cur.read_int()?;
    let _gen = cur.read_int()?;
    cur.expect_keyword(b"obj")?;
    let obj = cur.parse_object(0)?;
    let PdfObj::Stream { dict, data } = obj else {
        return Err(String::from("PDF cross-reference target is neither table nor stream"));
    };
    if dict.get("Type").and_then(PdfObj::as_name) != Some("XRef") {
        return Err(String::from("PDF cross-reference stream missing /Type /XRef"));
    }
    let decoded = decode_stream(&dict, &data)?;
    let w_arr = dict
        .get("W")
        .and_then(PdfObj::as_array)
        .ok_or_else(|| String::from("PDF XRef stream missing /W array"))?;
    if w_arr.len() != 3 {
        return Err(String::from("PDF XRef stream /W must have 3 elements"));
    }
    let w0 = w_arr[0].as_int().unwrap_or(0).clamp(0, 8) as usize;
    let w1 = w_arr[1].as_int().unwrap_or(0).clamp(0, 8) as usize;
    let w2 = w_arr[2].as_int().unwrap_or(0).clamp(0, 8) as usize;
    let entry_size = w0 + w1 + w2;
    if entry_size == 0 {
        return Err(String::from("PDF XRef stream /W sum is zero"));
    }
    let size = dict.get("Size").and_then(PdfObj::as_int).unwrap_or(0).max(0) as u32;
    let ranges: Vec<(u32, u32)> = if let Some(idx_arr) = dict.get("Index").and_then(PdfObj::as_array) {
        let mut out = Vec::new();
        for pair in idx_arr.chunks_exact(2) {
            let start = pair[0].as_int().unwrap_or(0).max(0) as u32;
            let count = pair[1].as_int().unwrap_or(0).max(0) as u32;
            out.push((start, count));
        }
        out
    } else {
        vec![(0, size)]
    };

    let mut entries = Vec::new();
    let mut pos = 0usize;
    for (start, count) in ranges {
        for i in 0..count {
            if pos + entry_size > decoded.len() || entries.len() >= MAX_OBJECTS {
                break;
            }
            let f0 = if w0 == 0 {
                1u64
            } else {
                read_be_uint(&decoded[pos..pos + w0])
            };
            let f1 = read_be_uint(&decoded[pos + w0..pos + w0 + w1]);
            let f2 = read_be_uint(&decoded[pos + w0 + w1..pos + entry_size]);
            pos += entry_size;
            let obj_num = start.saturating_add(i);
            let entry = match f0 {
                0 => XrefEntry::Free,
                1 => XrefEntry::InFile(f1 as usize),
                2 => XrefEntry::Compressed {
                    stm_obj: f1 as u32,
                    index: f2 as usize,
                },
                _ => continue,
            };
            entries.push((obj_num, entry));
        }
    }
    Ok((entries, dict))
}

fn parse_obj_stm(stm: &PdfObj) -> Result<HashMap<u32, Vec<u8>>, String> {
    let PdfObj::Stream { dict, data } = stm else {
        return Err(String::from("PDF /ObjStm reference is not a stream"));
    };
    let n = dict.get("N").and_then(PdfObj::as_int).unwrap_or(0).clamp(0, MAX_OBJECTS as i64) as usize;
    let first = dict.get("First").and_then(PdfObj::as_int).unwrap_or(0).max(0) as usize;
    let decoded = decode_stream(dict, data)?;
    if first > decoded.len() {
        return Err(String::from("PDF /ObjStm /First out of bounds"));
    }
    let mut cur = Cursor::new(&decoded[..first], 0);
    let mut pairs = Vec::with_capacity(n);
    for _ in 0..n {
        let obj_num = cur.read_int()?.max(0) as u32;
        let rel_off = cur.read_int()?.max(0) as usize;
        pairs.push((obj_num, rel_off));
    }
    let mut map = HashMap::with_capacity(pairs.len());
    for (idx, &(obj_num, rel_off)) in pairs.iter().enumerate() {
        let start = first.saturating_add(rel_off);
        let end = pairs
            .get(idx + 1)
            .map(|&(_, next)| first.saturating_add(next))
            .unwrap_or(decoded.len())
            .min(decoded.len());
        if start <= end {
            map.insert(obj_num, decoded[start..end].to_vec());
        }
    }
    Ok(map)
}

pub(crate) fn decode_stream(dict: &BTreeMap<String, PdfObj>, data: &[u8]) -> Result<Vec<u8>, String> {
    let filters: Vec<&str> = match dict.get("Filter") {
        None => return Ok(data.to_vec()),
        Some(PdfObj::Name(n)) => vec![n.as_str()],
        Some(PdfObj::Array(arr)) => arr.iter().filter_map(PdfObj::as_name).collect(),
        Some(_) => return Err(String::from("Invalid PDF stream /Filter")),
    };
    let parms_list: Vec<Option<&BTreeMap<String, PdfObj>>> = match dict.get("DecodeParms") {
        Some(PdfObj::Dict(d)) => vec![Some(d)],
        Some(PdfObj::Array(arr)) => arr.iter().map(PdfObj::as_dict).collect(),
        _ => Vec::new(),
    };

    let mut cur = data.to_vec();
    for (i, filter) in filters.iter().enumerate() {
        let parms = parms_list.get(i).copied().flatten();
        cur = match *filter {
            "FlateDecode" | "Fl" => {
                let raw = decompress_zlib_limited(&cur, MAX_STREAM_BYTES)
                    .map_err(|e| format!("PDF FlateDecode error: {e}"))?;
                if let Some(p) = parms {
                    apply_predictor(raw, p)?
                } else {
                    raw
                }
            }
            "ASCIIHexDecode" | "AHx" => decode_ascii_hex(&cur)?,
            "ASCII85Decode" | "A85" => decode_ascii85(&cur)?,
            other => return Err(format!("Unsupported PDF stream filter: /{other}")),
        };
    }
    Ok(cur)
}

fn apply_predictor(data: Vec<u8>, parms: &BTreeMap<String, PdfObj>) -> Result<Vec<u8>, String> {
    let predictor = parms.get("Predictor").and_then(PdfObj::as_int).unwrap_or(1);
    if predictor <= 1 {
        return Ok(data);
    }
    if !(10..=15).contains(&predictor) {
        return Err(format!("Unsupported PDF predictor {predictor}"));
    }
    let cols = parms.get("Columns").and_then(PdfObj::as_int).unwrap_or(1).max(1) as usize;
    let colors = parms.get("Colors").and_then(PdfObj::as_int).unwrap_or(1).max(1) as usize;
    let bpc = parms.get("BitsPerComponent").and_then(PdfObj::as_int).unwrap_or(8).max(1) as usize;
    let bpp = (colors.saturating_mul(bpc) + 7) / 8;
    let row_bytes = (cols.saturating_mul(colors).saturating_mul(bpc) + 7) / 8;
    let stride = row_bytes.saturating_add(1);
    if row_bytes == 0 {
        return Ok(data);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row_bytes];
    for row in data.chunks(stride) {
        if row.is_empty() {
            break;
        }
        let filter = row[0];
        let src = &row[1..];
        let mut decoded = vec![0u8; row_bytes];
        let n = src.len().min(row_bytes);
        for i in 0..n {
            let left = if i >= bpp { decoded[i - bpp] } else { 0 };
            let up = prev[i];
            let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
            decoded[i] = match filter {
                0 => src[i],
                1 => src[i].wrapping_add(left),
                2 => src[i].wrapping_add(up),
                3 => src[i].wrapping_add((((left as u16) + (up as u16)) / 2) as u8),
                4 => src[i].wrapping_add(paeth(left, up, up_left)),
                _ => return Err(format!("Invalid PNG row predictor byte {filter}")),
            };
        }
        out.extend_from_slice(&decoded[..n]);
        prev = decoded;
    }
    Ok(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let ai = a as i32;
    let bi = b as i32;
    let ci = c as i32;
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn decode_ascii_hex(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pending: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if is_ws(b) {
            continue;
        }
        let nib = hex_val(b).ok_or_else(|| String::from("Invalid ASCIIHexDecode digit"))?;
        if let Some(hi) = pending.take() {
            out.push((hi << 4) | nib);
        } else {
            pending = Some(nib);
        }
    }
    if let Some(hi) = pending {
        out.push(hi << 4);
    }
    Ok(out)
}

fn decode_ascii85(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut group = [0u32; 5];
    let mut count = 0usize;
    let mut i = 0usize;
    while i < input.len() {
        let b = input[i];
        i += 1;
        if is_ws(b) {
            continue;
        }
        if b == b'~' {
            break;
        }
        if b == b'z' && count == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(String::from("Invalid ASCII85Decode character"));
        }
        group[count] = (b - b'!') as u32;
        count += 1;
        if count == 5 {
            let val = group
                .iter()
                .try_fold(0u64, |acc, &d| Some(acc * 85 + d as u64))
                .filter(|&v| v <= u32::MAX as u64)
                .ok_or_else(|| String::from("ASCII85Decode overflow"))? as u32;
            out.extend_from_slice(&val.to_be_bytes());
            count = 0;
        }
    }
    if count >= 2 {
        for slot in &mut group[count..] {
            *slot = 84;
        }
        let val = group
            .iter()
            .fold(0u64, |acc, &d| acc * 85 + d as u64)
            .min(u32::MAX as u64) as u32;
        let bytes = val.to_be_bytes();
        out.extend_from_slice(&bytes[..count - 1]);
    }
    Ok(out)
}

fn read_be_uint(slice: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in slice {
        v = (v << 8) | (b as u64);
    }
    v
}

pub(crate) fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for pair in bytes[2..].chunks_exact(2) {
            units.push(u16::from_be_bytes([pair[0], pair[1]]));
        }
        return String::from_utf16_lossy(&units);
    }
    bytes.iter().map(|&b| b as char).collect()
}

pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    pub(crate) fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    pub(crate) fn starts_with(&self, pat: &[u8]) -> bool {
        self.bytes.get(self.pos..self.pos + pat.len()) == Some(pat)
    }

    pub(crate) fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if is_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                while self.pos < self.bytes.len()
                    && !matches!(self.bytes[self.pos], b'\n' | b'\r')
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    pub(crate) fn read_byte(&mut self) -> Result<u8, String> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| String::from("Unexpected EOF in PDF"))?;
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn expect_keyword(&mut self, kw: &[u8]) -> Result<(), String> {
        self.skip_ws_and_comments();
        if !self.starts_with(kw) {
            return Err(format!(
                "Expected PDF keyword '{}'",
                String::from_utf8_lossy(kw)
            ));
        }
        self.pos += kw.len();
        Ok(())
    }

    pub(crate) fn read_int(&mut self) -> Result<i64, String> {
        self.skip_ws_and_comments();
        let start = self.pos;
        if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| String::from("Invalid integer encoding in PDF"))?;
        s.parse::<i64>()
            .map_err(|_| format!("Invalid PDF integer '{s}'"))
    }

    pub(crate) fn parse_object(&mut self, depth: usize) -> Result<PdfObj, String> {
        if depth > 64 {
            return Err(String::from("PDF object nesting too deep"));
        }
        self.skip_ws_and_comments();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err(String::from("Unexpected EOF while parsing PDF object"));
        };
        match b {
            b'/' => Ok(PdfObj::Name(self.read_name()?)),
            b'(' => Ok(PdfObj::Str(self.read_literal_string()?)),
            b'<' => {
                if self.starts_with(b"<<") {
                    let dict = self.read_dict(depth + 1)?;
                    let saved = self.pos;
                    self.skip_ws_and_comments();
                    if self.starts_with(b"stream")
                        && matches!(self.bytes.get(self.pos + 6), Some(b'\r' | b'\n'))
                    {
                        let len = dict.get("Length").and_then(PdfObj::as_int);
                        let data = self.read_stream_data(len)?;
                        Ok(PdfObj::Stream { dict, data })
                    } else {
                        self.pos = saved;
                        Ok(PdfObj::Dict(dict))
                    }
                } else {
                    Ok(PdfObj::Str(self.read_hex_string()?))
                }
            }
            b'[' => self.read_array(depth + 1),
            b't' if self.starts_with(b"true") => {
                self.pos += 4;
                Ok(PdfObj::Bool(true))
            }
            b'f' if self.starts_with(b"false") => {
                self.pos += 5;
                Ok(PdfObj::Bool(false))
            }
            b'n' if self.starts_with(b"null") => {
                self.pos += 4;
                Ok(PdfObj::Null)
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let saved = self.pos;
                let first = self.read_number()?;
                if let PdfObj::Int(num) = first
                    && num >= 0
                {
                    let after_first = self.pos;
                    self.skip_ws_and_comments();
                    if self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                        if let Ok(PdfObj::Int(generation)) = self.read_number()
                            && generation >= 0
                            && generation <= u16::MAX as i64
                        {
                            self.skip_ws_and_comments();
                            if self.bytes.get(self.pos) == Some(&b'R')
                                && self
                                    .bytes
                                    .get(self.pos + 1)
                                    .is_none_or(|&c| is_ws(c) || is_delim(c))
                            {
                                self.pos += 1;
                                return Ok(PdfObj::Ref(num as u32, generation as u16));
                            }
                        }
                    }
                    self.pos = after_first;
                }
                let _ = saved;
                Ok(first)
            }
            _ => Err(format!("Unexpected byte 0x{b:02X} in PDF object")),
        }
    }

    fn parse_object_with_len(
        &mut self,
        loader: &mut ObjLoader<'a>,
        depth: usize,
    ) -> Result<PdfObj, String> {
        self.skip_ws_and_comments();
        if self.starts_with(b"<<") {
            let dict = self.read_dict(depth + 1)?;
            let saved = self.pos;
            self.skip_ws_and_comments();
            if self.starts_with(b"stream")
                && matches!(self.bytes.get(self.pos + 6), Some(b'\r' | b'\n'))
            {
                let len = match dict.get("Length").cloned() {
                    Some(PdfObj::Int(n)) => Some(n),
                    Some(PdfObj::Ref(n, g)) => loader
                        .resolve_obj(&PdfObj::Ref(n, g), depth + 1)
                        .ok()
                        .and_then(|o| o.as_int()),
                    _ => None,
                };
                let data = self.read_stream_data(len)?;
                Ok(PdfObj::Stream { dict, data })
            } else {
                self.pos = saved;
                Ok(PdfObj::Dict(dict))
            }
        } else {
            self.parse_object(depth)
        }
    }

    fn read_stream_data(&mut self, declared_len: Option<i64>) -> Result<Vec<u8>, String> {
        self.pos += 6; // "stream"
        if self.bytes.get(self.pos) == Some(&b'\r') {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
        }
        let start = self.pos;
        if let Some(len) = declared_len
            && len >= 0
            && (len as usize) <= MAX_STREAM_BYTES
        {
            let end = start.saturating_add(len as usize);
            if end <= self.bytes.len() {
                let mut check = end;
                while matches!(self.bytes.get(check), Some(b'\r' | b'\n' | b' ')) {
                    check += 1;
                }
                if self.bytes.get(check..check + 9) == Some(b"endstream") {
                    self.pos = check + 9;
                    return Ok(self.bytes[start..end].to_vec());
                }
            }
        }
        let rel = self.bytes[start..]
            .windows(9)
            .position(|w| w == b"endstream")
            .ok_or_else(|| String::from("PDF stream missing endstream"))?;
        let mut end = start + rel;
        if end > start && self.bytes[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && self.bytes[end - 1] == b'\r' {
            end -= 1;
        }
        if end - start > MAX_STREAM_BYTES {
            return Err(String::from("PDF raw stream exceeds safety cap"));
        }
        self.pos = start + rel + 9;
        Ok(self.bytes[start..end].to_vec())
    }

    fn read_dict(&mut self, depth: usize) -> Result<BTreeMap<String, PdfObj>, String> {
        self.pos += 2; // "<<"
        let mut dict = BTreeMap::new();
        loop {
            self.skip_ws_and_comments();
            if self.starts_with(b">>") {
                self.pos += 2;
                return Ok(dict);
            }
            if self.eof() {
                return Err(String::from("Unterminated PDF dictionary"));
            }
            let key = self.read_name()?;
            let val = self.parse_object(depth + 1)?;
            dict.insert(key, val);
        }
    }

    fn read_array(&mut self, depth: usize) -> Result<PdfObj, String> {
        self.pos += 1; // "["
        let mut arr = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.bytes.get(self.pos) == Some(&b']') {
                self.pos += 1;
                return Ok(PdfObj::Array(arr));
            }
            if self.eof() {
                return Err(String::from("Unterminated PDF array"));
            }
            arr.push(self.parse_object(depth + 1)?);
        }
    }

    pub(crate) fn read_name(&mut self) -> Result<String, String> {
        self.skip_ws_and_comments();
        if self.read_byte()? != b'/' {
            return Err(String::from("Expected PDF name starting with '/'"));
        }
        let mut out = Vec::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_ws(b) || is_delim(b) {
                break;
            }
            self.pos += 1;
            if b == b'#'
                && let (Some(&h1), Some(&h2)) = (self.bytes.get(self.pos), self.bytes.get(self.pos + 1))
                && let (Some(v1), Some(v2)) = (hex_val(h1), hex_val(h2))
            {
                self.pos += 2;
                out.push((v1 << 4) | v2);
            } else {
                out.push(b);
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    pub(crate) fn read_literal_string(&mut self) -> Result<Vec<u8>, String> {
        if self.read_byte()? != b'(' {
            return Err(String::from("Expected '(' for PDF string"));
        }
        let mut out = Vec::new();
        let mut depth = 1usize;
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(out);
                    }
                    out.push(b')');
                }
                b'\\' => {
                    let esc = self.read_byte()?;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.bytes.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = (esc - b'0') as u32;
                            for _ in 0..2 {
                                if let Some(&d) = self.bytes.get(self.pos)
                                    && (b'0'..=b'7').contains(&d)
                                {
                                    self.pos += 1;
                                    val = val * 8 + (d - b'0') as u32;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    if self.bytes.get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        Err(String::from("Unterminated PDF literal string"))
    }

    pub(crate) fn read_hex_string(&mut self) -> Result<Vec<u8>, String> {
        if self.read_byte()? != b'<' {
            return Err(String::from("Expected '<' for PDF hex string"));
        }
        let mut out = Vec::new();
        let mut pending: Option<u8> = None;
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            if b == b'>' {
                if let Some(hi) = pending {
                    out.push(hi << 4);
                }
                return Ok(out);
            }
            if is_ws(b) {
                continue;
            }
            let nib = hex_val(b).ok_or_else(|| String::from("Invalid hex digit in PDF string"))?;
            if let Some(hi) = pending.take() {
                out.push((hi << 4) | nib);
            } else {
                pending = Some(nib);
            }
        }
        Err(String::from("Unterminated PDF hex string"))
    }

    pub(crate) fn read_number(&mut self) -> Result<PdfObj, String> {
        self.skip_ws_and_comments();
        let start = self.pos;
        let mut has_dot = false;
        if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else if b == b'.' && !has_dot {
                has_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| String::from("Invalid PDF number"))?;
        if has_dot {
            let v = s.parse::<f64>().map_err(|_| format!("Invalid PDF real '{s}'"))?;
            Ok(PdfObj::Real(v))
        } else {
            let v = s.parse::<i64>().map_err(|_| format!("Invalid PDF int '{s}'"))?;
            Ok(PdfObj::Int(v))
        }
    }

    pub(crate) fn read_word(&mut self) -> String {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_ws(b) || is_delim(b) {
                break;
            }
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()
    }
}

#[inline]
pub(crate) fn is_ws(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

#[inline]
pub(crate) fn is_delim(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
