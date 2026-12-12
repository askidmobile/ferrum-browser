//! Scratch-built pure-Rust image decoding & resampling crate for Ferrum Browser.
//! Supports PNG (decode & encode), JPEG (Baseline & Progressive DCT), GIF (LZW), BMP, ICO, and SVG.

pub mod bmp_ico;
pub mod gif;
pub mod jpeg;
pub mod png;
pub mod svg;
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

/// Automatically detects image format by magic bytes / content and decodes into `RgbaImage`.
pub fn decode_image(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 4 {
        return Err(String::from("Image data too short"));
    }
    if bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return png::decode_png(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return jpeg::decode_jpeg(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return gif::decode_gif(bytes);
    }
    if bytes.starts_with(b"BM") {
        return bmp_ico::decode_bmp(bytes);
    }
    if bytes.len() >= 6 && bytes[0..2] == [0, 0] && (bytes[2..4] == [1, 0] || bytes[2..4] == [2, 0]) {
        return bmp_ico::decode_ico(bytes);
    }

    // Check for XML / SVG
    let prefix = &bytes[..bytes.len().min(512)];
    if let Ok(s) = std::str::from_utf8(prefix) {
        let trimmed = s.trim_start_matches('\u{FEFF}').trim_start();
        if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && s.contains("<svg")) {
            return svg::decode_svg(bytes);
        }
    }

    // Native Windows WIC fallback for modern formats (WebP `RIFF....WEBP`, AVIF, JPEG XL, HEIF, TIFF)
    #[cfg(windows)]
    {
        let is_webp = bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
        let is_isobmff = bytes.len() >= 12 && &bytes[4..8] == b"ftyp";
        let is_tiff = bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*");
        let is_jxl = bytes.starts_with(&[0xFF, 0x0A])
            || (bytes.len() >= 12 && &bytes[0..12] == b"\x00\x00\x00\x0CJXL \r\n\x87\n");
        if is_webp || is_isobmff || is_tiff || is_jxl {
            if let Ok(img) = wic::decode_via_wic(bytes) {
                return Ok(img);
            }
        }
    }

    Err(String::from("Unrecognized or unsupported image format"))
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

    #[cfg(windows)]
    #[test]
    fn test_webp_1x1_wic_decode() {
        // Minimal valid 1x1 lossless WebP (RIFF....WEBPVP8L)
        let webp_bytes: &[u8] = &[
            0x52, 0x49, 0x46, 0x46, 0x1A, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50,
            0x38, 0x4C, 0x0D, 0x00, 0x00, 0x00, 0x2F, 0x00, 0x00, 0x00, 0x10, 0x07, 0x10, 0x11,
            0x11, 0x88, 0x88, 0xFE, 0x07, 0x00,
        ];
        let img = decode_image(webp_bytes).expect("Windows WIC should decode lossless WebP");
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 1);
    }
}
