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
//! - Multi-frame animated WebP (`ANIM` background color & loop count + all `ANMF`
//!   chunks with offset, duration, alpha-blending vs overwrite, and background disposal)
//! - Skips metadata chunks (`ICCP`, `EXIF`, `XMP `, etc.)

use crate::anim::{clamp_frame_delay_ms, composite_subrect, fill_rect};
use crate::{
    AnimationFrame, ImageResource, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES, RgbaImage,
};

mod vp8;
mod vp8_tables;
mod vp8l;
#[cfg(test)]
mod tests;

pub(crate) const MAX_WEBP_DIM: u32 = 16384;
pub(crate) const MAX_WEBP_PIXELS: u64 = 64 * 1024 * 1024;

/// Decodes a RIFF `WEBP` byte buffer into an unpremultiplied 8-bit `RgbaImage`
/// (first frame for animated WebP).
pub fn decode_webp(bytes: &[u8]) -> Result<RgbaImage, String> {
    match decode_webp_internal(bytes, 1, MAX_ANIMATION_TOTAL_BYTES)? {
        DecodedWebp::Static(img) => Ok(img),
        DecodedWebp::Animated { mut frames, .. } => Ok(frames.remove(0).image),
    }
}

/// Decodes a RIFF `WEBP` byte buffer into an `ImageResource`, preserving all
/// animation frames (`ANIM` + `ANMF`) with bounded memory limits.
pub fn decode_webp_resource(bytes: &[u8]) -> Result<ImageResource, String> {
    decode_webp_resource_with_limits(bytes, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES)
}

pub(crate) fn decode_webp_resource_with_limits(
    bytes: &[u8],
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<ImageResource, String> {
    match decode_webp_internal(bytes, max_frames, max_total_bytes)? {
        DecodedWebp::Static(img) => Ok(ImageResource::from(img)),
        DecodedWebp::Animated { frames, loop_count } => {
            ImageResource::from_frames_with_limits(frames, loop_count, max_frames, max_total_bytes)
        }
    }
}

enum DecodedWebp {
    Static(RgbaImage),
    Animated {
        frames: Vec<AnimationFrame>,
        loop_count: u32,
    },
}

fn decode_webp_internal(
    bytes: &[u8],
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<DecodedWebp, String> {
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
        b"VP8L" => vp8l::decode_vp8l(payload).map(DecodedWebp::Static),
        b"VP8 " => vp8::decode_vp8(payload).map(DecodedWebp::Static),
        b"VP8X" => decode_vp8x(payload, &payload_area[pos..], max_frames, max_total_bytes),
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

fn decode_vp8x(
    vp8x: &[u8],
    rest: &[u8],
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<DecodedWebp, String> {
    if vp8x.len() < 10 {
        return Err(String::from("WebP: truncated VP8X header"));
    }
    let canvas_w = read_u24_le(&vp8x[4..7]) + 1;
    let canvas_h = read_u24_le(&vp8x[7..10]) + 1;
    validate_dims(canvas_w, canvas_h)?;

    let canvas_bytes = (canvas_w as usize)
        .checked_mul(canvas_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| String::from("WebP: canvas byte size overflow"))?;

    let mut pos = 0usize;
    let mut alph_chunk: Option<&[u8]> = None;
    let mut anim_bg: [u8; 4] = [0, 0, 0, 0];
    let mut loop_count: u32 = 0;
    let mut canvas: Option<RgbaImage> = None;
    let mut frames: Vec<AnimationFrame> = Vec::new();
    let mut total_bytes = 0usize;

    while let Some((fourcc, payload)) = next_chunk(rest, &mut pos)? {
        match &fourcc {
            b"ICCP" | b"EXIF" | b"XMP " => {}
            b"ANIM" => {
                if payload.len() >= 6 {
                    // RFC 9649 §2.7.1: Background Color is stored in [B, G, R, A] byte order.
                    anim_bg = [payload[2], payload[1], payload[0], payload[3]];
                    loop_count = u16::from_le_bytes([payload[4], payload[5]]) as u32;
                }
            }
            b"ALPH" => {
                alph_chunk = Some(payload);
            }
            b"VP8 " if frames.is_empty() => {
                let mut img = vp8::decode_vp8(payload)?;
                if let Some(alph) = alph_chunk {
                    apply_alpha_chunk(&mut img, alph)?;
                }
                return Ok(DecodedWebp::Static(img));
            }
            b"VP8L" if frames.is_empty() => {
                return vp8l::decode_vp8l(payload).map(DecodedWebp::Static);
            }
            b"ANMF" => {
                if !frames.is_empty()
                    && (frames.len() >= max_frames
                        || total_bytes
                            .checked_add(canvas_bytes)
                            .is_none_or(|n| n > max_total_bytes))
                {
                    break;
                }

                let parsed = match decode_anmf_chunk(payload) {
                    Ok(frame) => frame,
                    Err(e) if frames.is_empty() => return Err(e),
                    Err(_) => break,
                };

                // Zero-copy fast path for single-frame extraction when full-canvas opaque/overwrite.
                if max_frames == 1
                    && parsed.frame_x == 0
                    && parsed.frame_y == 0
                    && parsed.image.width == canvas_w
                    && parsed.image.height == canvas_h
                    && (!parsed.alpha_blend || anim_bg == [0, 0, 0, 0])
                {
                    return Ok(DecodedWebp::Static(parsed.image));
                }

                let canvas_img = match canvas.as_mut() {
                    Some(c) => c,
                    None => {
                        let mut c = RgbaImage::try_new(canvas_w, canvas_h)?;
                        if anim_bg != [0, 0, 0, 0] {
                            fill_rect(&mut c, 0, 0, canvas_w, canvas_h, anim_bg);
                        }
                        canvas.insert(c)
                    }
                };

                composite_subrect(
                    canvas_img,
                    &parsed.image,
                    parsed.frame_x,
                    parsed.frame_y,
                    parsed.frame_w,
                    parsed.frame_h,
                    parsed.alpha_blend,
                );

                if max_frames == 1 {
                    return Ok(DecodedWebp::Static(canvas.take().unwrap()));
                }

                let snapshot = canvas_img.try_clone()?;
                frames.push(AnimationFrame {
                    image: snapshot,
                    delay_ms: parsed.delay_ms,
                });
                total_bytes = total_bytes.saturating_add(canvas_bytes);

                if parsed.dispose_to_bg {
                    fill_rect(
                        canvas_img,
                        parsed.frame_x,
                        parsed.frame_y,
                        parsed.frame_w,
                        parsed.frame_h,
                        anim_bg,
                    );
                }

                if frames.len() >= max_frames {
                    break;
                }
            }
            _ => {}
        }
    }

    if frames.is_empty() {
        return Err(String::from("WebP: VP8X container contains no image frame"));
    }
    if frames.len() == 1 {
        return Ok(DecodedWebp::Static(frames.into_iter().next().unwrap().image));
    }
    Ok(DecodedWebp::Animated { frames, loop_count })
}

struct AnmfFrame {
    image: RgbaImage,
    frame_x: u32,
    frame_y: u32,
    frame_w: u32,
    frame_h: u32,
    delay_ms: u32,
    alpha_blend: bool,
    dispose_to_bg: bool,
}

fn decode_anmf_chunk(anmf: &[u8]) -> Result<AnmfFrame, String> {
    if anmf.len() < 16 {
        return Err(String::from("WebP: truncated ANMF chunk"));
    }
    let frame_x = read_u24_le(&anmf[0..3]).saturating_mul(2);
    let frame_y = read_u24_le(&anmf[3..6]).saturating_mul(2);
    let frame_w = read_u24_le(&anmf[6..9]) + 1;
    let frame_h = read_u24_le(&anmf[9..12]) + 1;
    let duration = read_u24_le(&anmf[12..15]);
    let flags = anmf[15];
    let dispose_to_bg = (flags & 0x01) != 0;
    // RFC 9649 §2.7.1: Blending method bit (0x02): 0 = alpha-blend, 1 = do not blend (overwrite).
    let alpha_blend = (flags & 0x02) == 0;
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

    let image = frame_img.ok_or_else(|| String::from("WebP: ANMF frame missing VP8/VP8L data"))?;
    Ok(AnmfFrame {
        image,
        frame_x,
        frame_y,
        frame_w,
        frame_h,
        delay_ms: clamp_frame_delay_ms(duration),
        alpha_blend,
        dispose_to_bg,
    })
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
