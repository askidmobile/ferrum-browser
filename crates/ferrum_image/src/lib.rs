//! Scratch-built pure-Rust image decoding & resampling crate for Ferrum Browser.
//! Supports PNG (decode & encode), JPEG (Baseline & Progressive DCT), GIF (LZW), BMP, ICO, WebP, and SVG.

mod anim;
pub mod bmp_ico;
pub mod gif;
pub mod jpeg;
pub mod png;
mod resource;
pub use resource::{
    AnimationFrame, ImageResource, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES,
};
pub mod svg;
pub mod webp;
#[cfg(windows)]
pub mod wic;

#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// Unpremultiplied 8-bit `[R, G, B, A]` pixels (`width * height * 4` bytes).
    pub data: Vec<u8>,
}

impl RgbaImage {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            data: vec![0; len],
        }
    }

    /// Fallibly allocates a zero-initialized `RgbaImage` using `try_reserve_exact`
    /// so hostile oversized dimensions cannot trigger an OOM abort.
    pub fn try_new(width: u32, height: u32) -> Result<Self, String> {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| format!("Image dimensions {width}x{height} overflow byte size"))?;
        let mut data = Vec::new();
        data.try_reserve_exact(len)
            .map_err(|_| format!("Image allocation failed for {width}x{height} ({len} bytes)"))?;
        data.resize(len, 0);
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Fallibly clones pixel data using `try_reserve_exact`.
    pub fn try_clone(&self) -> Result<Self, String> {
        let mut data = Vec::new();
        data.try_reserve_exact(self.data.len())
            .map_err(|_| format!("Image clone allocation failed ({} bytes)", self.data.len()))?;
        data.extend_from_slice(&self.data);
        Ok(Self {
            width: self.width,
            height: self.height,
            data,
        })
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let x = x.min(self.width.saturating_sub(1));
        let y = y.min(self.height.saturating_sub(1));
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = (y as usize * self.width as usize + x as usize) * 4;
            self.data[i..i + 4].copy_from_slice(&rgba);
        }
    }

    /// Bilinear texture sampler (`u`, `v` in `[0.0, 1.0]`).
    pub fn sample_bilinear(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [0, 0, 0, 0];
        }
        let fx = (u.clamp(0.0, 1.0) * (self.width as f32) - 0.5).clamp(0.0, (self.width - 1) as f32);
        let fy = (v.clamp(0.0, 1.0) * (self.height as f32) - 0.5).clamp(0.0, (self.height - 1) as f32);

        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let c00 = self.get_pixel(x0, y0);
        let c10 = self.get_pixel(x1, y0);
        let c01 = self.get_pixel(x0, y1);
        let c11 = self.get_pixel(x1, y1);

        let mut out = [0u8; 4];
        for i in 0..4 {
            let top = c00[i] as f32 * (1.0 - tx) + c10[i] as f32 * tx;
            let bot = c01[i] as f32 * (1.0 - tx) + c11[i] as f32 * tx;
            out[i] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    pub fn encode_png(&self) -> Vec<u8> {
        png::encode_png(self)
    }
}

/// Automatically detects image format by magic bytes / content and decodes into an
/// `ImageResource`, preserving all animation frames for GIF, WebP, and APNG while keeping
/// the zero-overhead static representation for single-frame images.
pub fn decode_image_resource(bytes: &[u8]) -> Result<ImageResource, String> {
    if bytes.len() < 4 {
        return Err(String::from("Image data too short"));
    }
    let wic_fallback = |err: String| -> Result<ImageResource, String> {
        #[cfg(windows)]
        if let Ok(img) = wic::decode_via_wic(bytes) {
            return Ok(ImageResource::from(img));
        }
        Err(err)
    };
    if bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return png::decode_png_resource(bytes).or_else(wic_fallback);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return jpeg::decode_jpeg(bytes)
            .map(ImageResource::from)
            .or_else(wic_fallback);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return gif::decode_gif_resource(bytes).or_else(wic_fallback);
    }
    if bytes.starts_with(b"BM") {
        return bmp_ico::decode_bmp(bytes)
            .map(ImageResource::from)
            .or_else(wic_fallback);
    }
    if bytes.len() >= 6 && bytes[0..2] == [0, 0] && (bytes[2..4] == [1, 0] || bytes[2..4] == [2, 0]) {
        return bmp_ico::decode_ico(bytes)
            .map(ImageResource::from)
            .or_else(wic_fallback);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return webp::decode_webp_resource(bytes).or_else(wic_fallback);
    }

    if looks_like_svg(bytes) {
        return svg::decode_svg(bytes).map(ImageResource::from);
    }

    #[cfg(windows)]
    {
        let is_isobmff = bytes.len() >= 12 && &bytes[4..8] == b"ftyp";
        let is_tiff = bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*");
        let is_jxl = bytes.starts_with(&[0xFF, 0x0A])
            || (bytes.len() >= 12 && &bytes[0..12] == b"\x00\x00\x00\x0CJXL \r\n\x87\n");
        if is_isobmff || is_tiff || is_jxl {
            if let Ok(img) = wic::decode_via_wic(bytes) {
                return Ok(ImageResource::from(img));
            }
        }
    }

    Err(String::from("Unrecognized or unsupported image format"))
}

/// Automatically detects image format by magic bytes / content and decodes into `RgbaImage`.
pub fn decode_image(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 4 {
        return Err(String::from("Image data too short"));
    }
    let wic_fallback = |err: String| -> Result<RgbaImage, String> {
        #[cfg(windows)]
        if let Ok(img) = wic::decode_via_wic(bytes) {
            return Ok(img);
        }
        Err(err)
    };
    if bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return png::decode_png(bytes).or_else(wic_fallback);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return jpeg::decode_jpeg(bytes).or_else(wic_fallback);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return gif::decode_gif(bytes).or_else(wic_fallback);
    }
    if bytes.starts_with(b"BM") {
        return bmp_ico::decode_bmp(bytes).or_else(wic_fallback);
    }
    if bytes.len() >= 6 && bytes[0..2] == [0, 0] && (bytes[2..4] == [1, 0] || bytes[2..4] == [2, 0]) {
        return bmp_ico::decode_ico(bytes).or_else(wic_fallback);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return webp::decode_webp(bytes).or_else(wic_fallback);
    }

    // Check for XML / SVG (handles leading UTF-8 BOM, XML declarations, comments, and DOCTYPE).
    if looks_like_svg(bytes) {
        return svg::decode_svg(bytes);
    }

    // Native Windows WIC fallback for additional OS-supported formats (AVIF, JPEG XL, HEIF, TIFF)
    #[cfg(windows)]
    {
        let is_isobmff = bytes.len() >= 12 && &bytes[4..8] == b"ftyp";
        let is_tiff = bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*");
        let is_jxl = bytes.starts_with(&[0xFF, 0x0A])
            || (bytes.len() >= 12 && &bytes[0..12] == b"\x00\x00\x00\x0CJXL \r\n\x87\n");
        if is_isobmff || is_tiff || is_jxl {
            if let Ok(img) = wic::decode_via_wic(bytes) {
                return Ok(img);
            }
        }
    }

    Err(String::from("Unrecognized or unsupported image format"))
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let raw = &bytes[..bytes.len().min(4096)];
    let prefix = match std::str::from_utf8(raw) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => match std::str::from_utf8(&raw[..e.valid_up_to()]) {
            Ok(valid) => valid,
            Err(_) => return false,
        },
        Err(_) => return false,
    };

    let mut rest = prefix.trim_start_matches('\u{FEFF}').trim_start();
    let mut saw_xml_or_svg_doctype = false;

    loop {
        if rest.starts_with("<?") {
            if rest
                .get(..5)
                .is_some_and(|h| h.eq_ignore_ascii_case("<?xml"))
            {
                saw_xml_or_svg_doctype = true;
            }
            let Some((_, tail)) = rest.split_once("?>") else {
                break;
            };
            rest = tail.trim_start();
        } else if rest.starts_with("<!--") {
            let Some((_, tail)) = rest.split_once("-->") else {
                break;
            };
            rest = tail.trim_start();
        } else if rest
            .get(..9)
            .is_some_and(|h| h.eq_ignore_ascii_case("<!doctype"))
        {
            let after_kw = rest[9..].trim_start();
            if after_kw
                .get(..4)
                .is_some_and(|h| h.eq_ignore_ascii_case("html"))
                && after_kw
                    .as_bytes()
                    .get(4)
                    .is_none_or(|b| b.is_ascii_whitespace() || *b == b'>')
            {
                return false;
            }
            if after_kw
                .get(..3)
                .is_some_and(|h| h.eq_ignore_ascii_case("svg"))
                && after_kw
                    .as_bytes()
                    .get(3)
                    .is_none_or(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'[')
            {
                saw_xml_or_svg_doctype = true;
            }
            let Some(close) = find_doctype_end(rest) else {
                break;
            };
            rest = rest[close + 1..].trim_start();
        } else {
            break;
        }
    }

    if starts_with_svg_tag(rest) {
        return true;
    }

    // Fallback when a very long prolog/comment pushes `<svg` past 4096 bytes after `<?xml`/`<!DOCTYPE svg`.
    if saw_xml_or_svg_doctype && bytes.len() > 4096 {
        let extended = &bytes[..bytes.len().min(32768)];
        let ext_str = match std::str::from_utf8(extended) {
            Ok(s) => s,
            Err(e) if e.error_len().is_none() => {
                std::str::from_utf8(&extended[..e.valid_up_to()]).unwrap_or("")
            }
            Err(_) => return false,
        };
        if let Some(idx) = ext_str.find("<svg") {
            return starts_with_svg_tag(&ext_str[idx..]);
        }
    }

    false
}

fn find_doctype_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut bracket_depth = 0usize;
    for (i, b) in s.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'[' {
            bracket_depth += 1;
        } else if b == b']' {
            bracket_depth = bracket_depth.saturating_sub(1);
        } else if b == b'>' && bracket_depth == 0 {
            return Some(i);
        }
    }
    None
}

fn starts_with_svg_tag(s: &str) -> bool {
    s.get(..4).is_some_and(|h| h.eq_ignore_ascii_case("<svg"))
        && s.as_bytes()
            .get(4)
            .is_some_and(|b| b.is_ascii_whitespace() || matches!(*b, b'>' | b'/' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_png_encode_and_decode_roundtrip() {
        let mut img = RgbaImage::new(4, 4);
        img.set_pixel(0, 0, [255, 0, 0, 255]);
        img.set_pixel(3, 3, [0, 128, 255, 200]);
        let encoded = img.encode_png();
        let decoded = decode_image(&encoded).expect("Should decode PNG");
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 4);
        assert_eq!(decoded.get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(3, 3), [0, 128, 255, 200]);
    }

    #[test]
    fn test_svg_vector_decode() {
        let svg_src = br##"<svg viewBox="0 0 32 32" width="32" height="32">
            <rect x="2" y="2" width="28" height="28" fill="#3b82f6" />
            <circle cx="16" cy="16" r="8" fill="#ffffff" />
            <path d="M 8 16 L 24 16" stroke="#ef4444" stroke-width="2" />
        </svg>"##;
        let img = decode_image(svg_src).expect("Should rasterize SVG");
        assert_eq!(img.width, 32);
        assert_eq!(img.height, 32);
        // Center pixel sits on the red path stroke
        let center = img.get_pixel(16, 16);
        assert!(center[0] > 200 && center[3] == 255);
    }

    #[test]
    fn test_gif_1x1_decode() {
        // Standard 1x1 red GIF89a
        let gif_bytes: &[u8] = &[
            b'G', b'I', b'F', b'8', b'9', b'a', 1, 0, 1, 0, 0x80, 0, 0, 255, 0, 0, 0, 0, 0, 0x2C,
            0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0, 0x3B,
        ];
        let img = decode_image(gif_bytes).expect("Should decode GIF89a");
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 1);
        assert_eq!(img.get_pixel(0, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn test_webp_1x1_pure_rust_decode() {
        // Minimal valid 1x1 lossless WebP (RIFF....WEBPVP8L)
        let webp_bytes: &[u8] = &[
            0x52, 0x49, 0x46, 0x46, 0x1A, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50,
            0x38, 0x4C, 0x0D, 0x00, 0x00, 0x00, 0x2F, 0x00, 0x00, 0x00, 0x10, 0x07, 0x10, 0x11,
            0x11, 0x88, 0x88, 0xFE, 0x07, 0x00,
        ];
        let img = decode_image(webp_bytes).expect("Pure-Rust WebP decoder should decode lossless WebP");
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 1);
        assert_eq!(img.get_pixel(0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn test_svg_detection_bom_comments_doctype_and_utf8_boundary() {
        // 1. UTF-8 BOM + XML comment + DOCTYPE svg
        let mut bom_svg = Vec::from("\u{FEFF}".as_bytes());
        bom_svg.extend_from_slice(
            r##"<!-- Leading comment (проверка UTF-8) -->
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##
                .as_bytes(),
        );
        let img = decode_image(&bom_svg).expect("Should detect BOM + comment + DOCTYPE SVG");
        assert_eq!((img.width, img.height), (8, 8));
        assert_eq!(img.get_pixel(4, 4), [0, 255, 0, 255]);

        // 2. Multi-byte UTF-8 character straddling byte 512 and byte 4096 inside XML comment
        let mut long_comment = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><!-- ");
        while long_comment.len() < 4095 {
            long_comment.push('a');
        }
        // 'Я' is 2 bytes in UTF-8 (bytes 4095..4097), straddling the 4096-byte prefix slice!
        long_comment.push('Я');
        long_comment.push_str(" --><svg width=\"6\" height=\"6\"><rect width=\"6\" height=\"6\" fill=\"#ff0000\"/></svg>");
        let img2 = decode_image(long_comment.as_bytes())
            .expect("Should safely detect SVG even when UTF-8 char straddles prefix cutoff");
        assert_eq!((img2.width, img2.height), (6, 6));
        assert_eq!(img2.get_pixel(3, 3), [255, 0, 0, 255]);

        // 3. HTML documents containing inline <svg> must NOT be misdetected as standalone SVG images
        let html = b"<!DOCTYPE html><html><body><svg width=\"4\" height=\"4\"></svg></body></html>";
        assert!(decode_image(html).is_err());
    }
}
