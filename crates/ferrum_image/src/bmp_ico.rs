//! Scratch-built BMP and ICO (favicon) image decoders.

use crate::png::decode_png;
use crate::RgbaImage;

pub fn decode_bmp(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err(String::from("Invalid BMP header"));
    }
    let pixel_offset =
        u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
    decode_dib(&bytes[14..], Some((bytes, pixel_offset)), false)
}

pub fn decode_ico(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 6 || bytes[0..2] != [0, 0] || (bytes[2..4] != [1, 0] && bytes[2..4] != [2, 0])
    {
        return Err(String::from("Invalid ICO directory header"));
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if count == 0 || bytes.len() < 6 + count * 16 {
        return Err(String::from("Empty or truncated ICO directory"));
    }

    // Select largest resolution entry
    let mut best_idx = 0usize;
    let mut best_score = 0u32;
    for i in 0..count {
        let base = 6 + i * 16;
        let w = if bytes[base] == 0 { 256u32 } else { bytes[base] as u32 };
        let h = if bytes[base + 1] == 0 { 256u32 } else { bytes[base + 1] as u32 };
        let bpp = u16::from_le_bytes([bytes[base + 6], bytes[base + 7]]) as u32;
        let score = w * h * (bpp.max(8));
        if score >= best_score {
            best_score = score;
            best_idx = i;
        }
    }

    let base = 6 + best_idx * 16;
    let size = u32::from_le_bytes([
        bytes[base + 8],
        bytes[base + 9],
        bytes[base + 10],
        bytes[base + 11],
    ]) as usize;
    let offset = u32::from_le_bytes([
        bytes[base + 12],
        bytes[base + 13],
        bytes[base + 14],
        bytes[base + 15],
    ]) as usize;

    if offset + size > bytes.len() || size < 16 {
        return Err(String::from("Truncated ICO image entry"));
    }
    let entry = &bytes[offset..offset + size];
    if entry.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        decode_png(entry)
    } else {
        decode_dib(entry, None, true)
    }
}

fn decode_dib(
    dib: &[u8],
    bmp_full: Option<(&[u8], usize)>,
    is_ico: bool,
) -> Result<RgbaImage, String> {
    if dib.len() < 40 {
        return Err(String::from("Truncated DIB BITMAPINFOHEADER"));
    }
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    let width = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
    let raw_height = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    let bpp = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;

    if width <= 0
        || width > 8192
        || raw_height == 0
        || raw_height == i32::MIN
        || header_size < 40
        || header_size > dib.len()
        || (compression != 0 && compression != 3)
        || !matches!(bpp, 1 | 4 | 8 | 24 | 32)
    {
        return Err(String::from("Unsupported BMP/DIB dimensions, header, or bpp"));
    }
    let top_down = raw_height < 0;
    let abs_h = raw_height.unsigned_abs() as usize;
    let height = if is_ico { abs_h / 2 } else { abs_h };
    let w = width as usize;
    if height == 0 || height > 8192 || (w as u64).saturating_mul(height as u64) > 32_000_000 {
        return Err(String::from("BMP/DIB dimensions exceed safety cap"));
    }

    let palette_entries = if bpp <= 8 {
        let max_p = 1usize << bpp;
        if clr_used > 0 {
            clr_used.min(max_p)
        } else {
            max_p
        }
    } else {
        0
    };

    let mut palette = Vec::with_capacity(palette_entries);
    let pal_off = header_size;
    for i in 0..palette_entries {
        let p = pal_off.saturating_add(i * 4);
        if p + 4 <= dib.len() {
            palette.push([dib[p + 2], dib[p + 1], dib[p]]);
        }
    }

    let (pixel_src, pix_start) = if let Some((full, off)) = bmp_full {
        (full, off)
    } else {
        (dib, pal_off.saturating_add(palette_entries * 4))
    };

    let row_stride = ((w * (bpp as usize) + 31) / 32) * 4;
    let needed_bytes = row_stride
        .checked_mul(height)
        .and_then(|n| pix_start.checked_add(n))
        .ok_or_else(|| String::from("BMP/DIB buffer size overflow"))?;
    if needed_bytes > pixel_src.len() {
        return Err(String::from("Truncated DIB pixel buffer"));
    }

    let mut img = RgbaImage::new(w as u32, height as u32);
    for row in 0..height {
        let dst_y = if top_down { row } else { height - 1 - row };
        let src = &pixel_src[pix_start + row * row_stride..pix_start + (row + 1) * row_stride];
        for x in 0..w {
            let (r, g, b, a) = match bpp {
                32 => (src[x * 4 + 2], src[x * 4 + 1], src[x * 4], src[x * 4 + 3]),
                24 => (src[x * 3 + 2], src[x * 3 + 1], src[x * 3], 255),
                8 => {
                    let c = palette.get(src[x] as usize).copied().unwrap_or([0, 0, 0]);
                    (c[0], c[1], c[2], 255)
                }
                4 => {
                    let idx = if (x & 1) == 0 { src[x / 2] >> 4 } else { src[x / 2] & 0x0F };
                    let c = palette.get(idx as usize).copied().unwrap_or([0, 0, 0]);
                    (c[0], c[1], c[2], 255)
                }
                1 => {
                    let idx = (src[x / 8] >> (7 - (x & 7))) & 1;
                    let c = palette.get(idx as usize).copied().unwrap_or([0, 0, 0]);
                    (c[0], c[1], c[2], 255)
                }
                _ => return Err(format!("Unsupported BMP bit depth {bpp}")),
            };
            let o = (dst_y * w + x) * 4;
            img.data[o..o + 4].copy_from_slice(&[r, g, b, if bpp == 32 && a == 0 && !is_ico { 255 } else { a }]);
        }
    }

    // Apply ICO 1-bit AND transparency mask when bpp < 32
    if is_ico && bpp < 32 {
        let mask_start = pix_start + row_stride * height;
        let mask_stride = ((w + 31) / 32) * 4;
        if mask_start + mask_stride * height <= pixel_src.len() {
            for row in 0..height {
                let dst_y = if top_down { row } else { height - 1 - row };
                let mrow = &pixel_src[mask_start + row * mask_stride..];
                for x in 0..w {
                    if ((mrow[x / 8] >> (7 - (x & 7))) & 1) != 0 {
                        img.data[(dst_y * w + x) * 4 + 3] = 0;
                    }
                }
            }
        }
    }

    Ok(img)
}
