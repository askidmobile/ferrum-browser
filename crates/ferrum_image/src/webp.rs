//! Pure-Rust WebP image decoder (RFC 9649 / RFC 6386).
//!
//! Decodes WebP images completely in-process with zero external crates and zero OS
//! codec dependencies, so WebP renders reliably inside zero-capability AppContainer
//! sandboxes where Windows Store WIC codecs can fail.
//!
//! Supported container & codec features:
//! - Simple lossless (`VP8L`) and simple lossy (`VP8 `)
//! - Extended format (`VP8X`) with optional `ALPH` (uncompressed & lossless VP8L,
//!   None / Horizontal / Vertical / Gradient unfiltering)
//! - First-frame extraction for animated WebP (`ANMF` + `ANIM`)
//! - Skips metadata chunks (`ICCP`, `EXIF`, `XMP `, etc.)

use crate::RgbaImage;

mod vp8;
mod vp8_tables;
mod vp8l;
#[cfg(test)]
mod tests;

pub(crate) const MAX_WEBP_DIM: u32 = 16384;
pub(crate) const MAX_WEBP_PIXELS: u64 = 64 * 1024 * 1024;

/// Decodes a RIFF `WEBP` byte buffer into an unpremultiplied 8-bit `RgbaImage`.
pub fn decode_webp(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(String::from("WebP: invalid RIFF/WEBP header"));
    }

    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if riff_size < 4 {
        return Err(String::from("WebP: invalid RIFF chunk size"));
    }
    let end = bytes.len().min(8usize.saturating_add(riff_size));
    let payload_area = &bytes[12..end];
    let mut pos = 0usize;

    let Some((fourcc, payload)) = next_chunk(payload_area, &mut pos)? else {
        return Err(String::from("WebP: missing image chunk"));
    };

    match &fourcc {
        b"VP8L" => vp8l::decode_vp8l(payload),
        b"VP8 " => vp8::decode_vp8(payload),
        b"VP8X" => decode_vp8x(payload, &payload_area[pos..]),
        _ => Err(format!(
            "WebP: unsupported primary chunk {:?}",
            std::str::from_utf8(&fourcc).unwrap_or("????")
        )),
    }
}

fn next_chunk<'a>(data: &'a [u8], pos: &mut usize) -> Result<Option<([u8; 4], &'a [u8])>, String> {
    if *pos + 8 > data.len() {
        return Ok(None);
    }
    let fourcc = [data[*pos], data[*pos + 1], data[*pos + 2], data[*pos + 3]];
    let size = u32::from_le_bytes([
        data[*pos + 4],
        data[*pos + 5],
        data[*pos + 6],
        data[*pos + 7],
    ]) as usize;
    let start = *pos + 8;
    let end = start
        .checked_add(size)
        .ok_or_else(|| String::from("WebP: chunk size overflow"))?;
    if end > data.len() {
        return Err(String::from("WebP: truncated chunk payload"));
    }
    // RIFF chunks are padded to an even byte boundary.
    *pos = end.saturating_add(size & 1).min(data.len());
    Ok(Some((fourcc, &data[start..end])))
}

#[inline]
fn read_u24_le(b: &[u8]) -> u32 {
    (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16)
}

fn validate_dims(width: u32, height: u32) -> Result<(), String> {
    if width == 0
        || height == 0
        || width > MAX_WEBP_DIM
        || height > MAX_WEBP_DIM
        || (width as u64).saturating_mul(height as u64) > MAX_WEBP_PIXELS
    {
        return Err(format!("WebP: dimensions {width}x{height} exceed safe limits"));
    }
    Ok(())
}

fn decode_vp8x(vp8x: &[u8], rest: &[u8]) -> Result<RgbaImage, String> {
    if vp8x.len() < 10 {
        return Err(String::from("WebP: truncated VP8X header"));
    }
    let canvas_w = read_u24_le(&vp8x[4..7]) + 1;
    let canvas_h = read_u24_le(&vp8x[7..10]) + 1;
    validate_dims(canvas_w, canvas_h)?;

    let mut pos = 0usize;
    let mut alph_chunk: Option<&[u8]> = None;

    while let Some((fourcc, payload)) = next_chunk(rest, &mut pos)? {
        match &fourcc {
            b"ICCP" | b"EXIF" | b"XMP " | b"ANIM" => {}
            b"ALPH" => {
                alph_chunk = Some(payload);
            }
            b"VP8 " => {
                let mut img = vp8::decode_vp8(payload)?;
                if let Some(alph) = alph_chunk {
                    apply_alpha_chunk(&mut img, alph)?;
                }
                return Ok(img);
            }
            b"VP8L" => {
                return vp8l::decode_vp8l(payload);
            }
            b"ANMF" => {
                return decode_anmf_first_frame(payload, canvas_w, canvas_h);
            }
            _ => {}
        }
    }

    Err(String::from("WebP: VP8X container contains no image frame"))
}

fn decode_anmf_first_frame(
    anmf: &[u8],
    canvas_w: u32,
    canvas_h: u32,
) -> Result<RgbaImage, String> {
    if anmf.len() < 16 {
        return Err(String::from("WebP: truncated ANMF chunk"));
    }
    let frame_x = read_u24_le(&anmf[0..3]).saturating_mul(2);
    let frame_y = read_u24_le(&anmf[3..6]).saturating_mul(2);
    let frame_w = read_u24_le(&anmf[6..9]) + 1;
    let frame_h = read_u24_le(&anmf[9..12]) + 1;
    validate_dims(frame_w, frame_h)?;

    let mut pos = 0usize;
    let sub = &anmf[16..];
    let mut alph_chunk: Option<&[u8]> = None;
    let mut frame_img: Option<RgbaImage> = None;

    while let Some((fourcc, payload)) = next_chunk(sub, &mut pos)? {
        match &fourcc {
            b"ALPH" => alph_chunk = Some(payload),
            b"VP8 " => {
                let mut img = vp8::decode_vp8(payload)?;
                if let Some(alph) = alph_chunk {
                    apply_alpha_chunk(&mut img, alph)?;
                }
                frame_img = Some(img);
                break;
            }
            b"VP8L" => {
                frame_img = Some(vp8l::decode_vp8l(payload)?);
                break;
            }
            _ => {}
        }
    }

    let frame = frame_img.ok_or_else(|| String::from("WebP: ANMF frame missing VP8/VP8L data"))?;
    if frame_x == 0 && frame_y == 0 && frame.width == canvas_w && frame.height == canvas_h {
        return Ok(frame);
    }

    // Place first frame onto transparent canvas, safely clipped to canvas bounds.
    let mut canvas = RgbaImage::new(canvas_w, canvas_h);
    let copy_w = frame.width.min(frame_w);
    let copy_h = frame.height.min(frame_h);
    for y in 0..copy_h {
        let dy = frame_y.saturating_add(y);
        if dy >= canvas_h {
            break;
        }
        let src_row = (y as usize) * (frame.width as usize) * 4;
        let dst_row = (dy as usize) * (canvas_w as usize) * 4;
        for x in 0..copy_w {
            let dx = frame_x.saturating_add(x);
            if dx >= canvas_w {
                break;
            }
            let si = src_row + (x as usize) * 4;
            let di = dst_row + (dx as usize) * 4;
            canvas.data[di..di + 4].copy_from_slice(&frame.data[si..si + 4]);
        }
    }
    Ok(canvas)
}

fn apply_alpha_chunk(img: &mut RgbaImage, alph: &[u8]) -> Result<(), String> {
    if alph.is_empty() {
        return Err(String::from("WebP ALPH: empty chunk"));
    }
    let header = alph[0];
    let compression = header & 0x03;
    let filter = (header >> 2) & 0x03;
    let _preprocessing = (header >> 4) & 0x03;

    let w = img.width as usize;
    let h = img.height as usize;
    let total = w
        .checked_mul(h)
        .filter(|&n| n as u64 <= MAX_WEBP_PIXELS)
        .ok_or_else(|| String::from("WebP ALPH: pixel count overflow"))?;

    let mut alpha = match compression {
        0 => {
            if alph.len() - 1 < total {
                return Err(String::from("WebP ALPH: truncated uncompressed alpha data"));
            }
            alph[1..1 + total].to_vec()
        }
        1 => {
            let argb = vp8l::decode_vp8l_raw_stream(&alph[1..], img.width, img.height)?;
            if argb.len() != total {
                return Err(String::from("WebP ALPH: lossless alpha size mismatch"));
            }
            argb.into_iter().map(|px| ((px >> 8) & 0xFF) as u8).collect()
        }
        _ => {
            return Err(format!(
                "WebP ALPH: unsupported compression method {compression}"
            ));
        }
    };

    unfilter_alpha(&mut alpha, w, h, filter);

    for (dst, &a) in img.data.chunks_exact_mut(4).zip(alpha.iter()) {
        dst[3] = a;
    }
    Ok(())
}

fn unfilter_alpha(alpha: &mut [u8], w: usize, h: usize, filter: u8) {
    if w == 0 || h == 0 || filter == 0 {
        return;
    }
    match filter {
        1 => {
            // Horizontal filter: row 0 predicts left (0 for x=0); rows > 0 predict top at x=0, left for x>0.
            for x in 1..w {
                alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
            }
            for y in 1..h {
                let row = y * w;
                let prev_row = (y - 1) * w;
                alpha[row] = alpha[row].wrapping_add(alpha[prev_row]);
                for x in 1..w {
                    alpha[row + x] = alpha[row + x].wrapping_add(alpha[row + x - 1]);
                }
            }
        }
        2 => {
            // Vertical filter: row 0 predicts left; rows > 0 predict top.
            for x in 1..w {
                alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
            }
            for y in 1..h {
                let row = y * w;
                let prev_row = (y - 1) * w;
                for x in 0..w {
                    alpha[row + x] = alpha[row + x].wrapping_add(alpha[prev_row + x]);
                }
            }
        }
        3 => {
            // Gradient filter: row 0 predicts left; col 0 predicts top; interior predicts clamp(L + T - TL).
            for x in 1..w {
                alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
            }
            for y in 1..h {
                let row = y * w;
                let prev_row = (y - 1) * w;
                alpha[row] = alpha[row].wrapping_add(alpha[prev_row]);
                for x in 1..w {
                    let left = alpha[row + x - 1] as i32;
                    let top = alpha[prev_row + x] as i32;
                    let tl = alpha[prev_row + x - 1] as i32;
                    let pred = (left + top - tl).clamp(0, 255) as u8;
                    alpha[row + x] = alpha[row + x].wrapping_add(pred);
                }
            }
        }
        _ => {}
    }
}
