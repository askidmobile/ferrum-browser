//! Scratch-built GIF87a / GIF89a variable-width LZW image decoder with full
//! multi-frame animation support (GCE disposal 0–3, transparency, delay clamping,
//! NETSCAPE2.0 / ANIMEXTS1.0 loop count, and OOM-safe bounded frame storage).

use crate::anim::{clamp_frame_delay_ms, fill_rect, restore_subrect, save_subrect};
use crate::{
    AnimationFrame, ImageResource, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES, RgbaImage,
};

const MAX_GIF_DIM: u32 = 8192;
const MAX_GIF_PIXELS: u64 = 32_000_000;

/// Decodes the first frame of a GIF87a/GIF89a byte stream into an `RgbaImage`.
pub fn decode_gif(bytes: &[u8]) -> Result<RgbaImage, String> {
    let (mut frames, _) = decode_gif_frames(bytes, 1, MAX_ANIMATION_TOTAL_BYTES)?;
    Ok(frames.remove(0).image)
}

/// Decodes all frames of a GIF87a/GIF89a byte stream into an `ImageResource`.
/// Single-frame GIFs automatically use the zero-overhead static fast path.
pub fn decode_gif_resource(bytes: &[u8]) -> Result<ImageResource, String> {
    decode_gif_resource_with_limits(bytes, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES)
}

pub(crate) fn decode_gif_resource_with_limits(
    bytes: &[u8],
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<ImageResource, String> {
    let (frames, loop_count) = decode_gif_frames(bytes, max_frames, max_total_bytes)?;
    if frames.len() == 1 {
        return Ok(ImageResource::from(frames.into_iter().next().unwrap().image));
    }
    ImageResource::from_frames_with_limits(frames, loop_count, max_frames, max_total_bytes)
}

fn decode_gif_frames(
    bytes: &[u8],
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<(Vec<AnimationFrame>, u32), String> {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return Err(String::from("Invalid GIF signature"));
    }

    let screen_w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let screen_h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    if screen_w == 0
        || screen_h == 0
        || screen_w > MAX_GIF_DIM
        || screen_h > MAX_GIF_DIM
        || (screen_w as u64).saturating_mul(screen_h as u64) > MAX_GIF_PIXELS
    {
        return Err(String::from("Invalid GIF logical screen size"));
    }

    let packed = bytes[10];
    let has_gct = (packed & 0x80) != 0;
    let gct_size = 1usize << ((packed & 0x07) + 1);
    let mut pos = 13usize;

    let mut global_palette = Vec::new();
    if has_gct {
        if pos + gct_size * 3 > bytes.len() {
            return Err(String::from("Truncated GIF Global Color Table"));
        }
        for rgb in bytes[pos..pos + gct_size * 3].chunks_exact(3) {
            global_palette.push([rgb[0], rgb[1], rgb[2]]);
        }
        pos += gct_size * 3;
    }

    let frame_byte_len = (screen_w as usize)
        .checked_mul(screen_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| String::from("GIF canvas byte size overflow"))?;

    let mut canvas = RgbaImage::try_new(screen_w, screen_h)?;
    let mut frames: Vec<AnimationFrame> = Vec::new();
    let mut total_bytes = 0usize;

    // Per GIF89a + browser convention: no NETSCAPE2.0/ANIMEXTS1.0 block plays once (1).
    // NETSCAPE2.0 value 0 = infinite (0); value N > 0 = N additional repeats => N + 1 total plays.
    let mut loop_count: u32 = 1;

    // Per-frame Graphic Control Extension state (reset after each Image Descriptor).
    let mut transparent_idx: Option<u8> = None;
    let mut disposal: u8 = 0;
    let mut delay_ms: u32 = 100;

    while pos < bytes.len() {
        let introducer = bytes[pos];
        pos += 1;
        match introducer {
            0x3B => break, // Trailer
            0x21 => {
                // Extension
                if pos >= bytes.len() {
                    break;
                }
                let label = bytes[pos];
                pos += 1;
                match label {
                    0xF9 => {
                        // Graphic Control Extension
                        let mut gce = Vec::new();
                        while pos < bytes.len() {
                            let sub_len = bytes[pos] as usize;
                            pos += 1;
                            if sub_len == 0 {
                                break;
                            }
                            let end = (pos + sub_len).min(bytes.len());
                            if gce.len() < 16 {
                                gce.extend_from_slice(&bytes[pos..end]);
                            }
                            pos = end;
                        }
                        if gce.len() >= 4 {
                            let gce_packed = gce[0];
                            disposal = (gce_packed >> 2) & 0x07;
                            let delay_cs = u16::from_le_bytes([gce[1], gce[2]]) as u32;
                            delay_ms = clamp_frame_delay_ms(delay_cs.saturating_mul(10));
                            transparent_idx = if (gce_packed & 0x01) != 0 {
                                Some(gce[3])
                            } else {
                                None
                            };
                        }
                    }
                    0xFF => {
                        // Application Extension (NETSCAPE2.0 / ANIMEXTS1.0 loop count)
                        let mut is_netscape = false;
                        if pos < bytes.len() {
                            let app_len = bytes[pos] as usize;
                            pos += 1;
                            if app_len > 0 {
                                let end = (pos + app_len).min(bytes.len());
                                let app_id = &bytes[pos..end];
                                is_netscape =
                                    app_id == b"NETSCAPE2.0" || app_id == b"ANIMEXTS1.0";
                                pos = end;
                            }
                        }
                        while pos < bytes.len() {
                            let sub_len = bytes[pos] as usize;
                            pos += 1;
                            if sub_len == 0 {
                                break;
                            }
                            let end = (pos + sub_len).min(bytes.len());
                            let sub = &bytes[pos..end];
                            if is_netscape && sub.len() >= 3 && sub[0] == 0x01 {
                                let repeats = u16::from_le_bytes([sub[1], sub[2]]) as u32;
                                loop_count = if repeats == 0 {
                                    0
                                } else {
                                    repeats.saturating_add(1)
                                };
                                is_netscape = false;
                            }
                            pos = end;
                        }
                    }
                    _ => {
                        while pos < bytes.len() {
                            let sub_len = bytes[pos] as usize;
                            pos += 1;
                            if sub_len == 0 {
                                break;
                            }
                            pos = (pos + sub_len).min(bytes.len());
                        }
                    }
                }
            }
            0x2C => {
                // Enforce safe frame and total decoded byte limits before allocating additional frames.
                if !frames.is_empty()
                    && (frames.len() >= max_frames
                        || total_bytes
                            .checked_add(frame_byte_len)
                            .is_none_or(|n| n > max_total_bytes))
                {
                    break;
                }

                if pos + 9 > bytes.len() {
                    if frames.is_empty() {
                        return Err(String::from("Truncated GIF Image Descriptor"));
                    }
                    break;
                }
                let left = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                let top = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
                let fw = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
                let fh = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]) as usize;
                let ipacked = bytes[pos + 8];
                pos += 9;

                let Some(pixel_count) = fw.checked_mul(fh) else {
                    if frames.is_empty() {
                        return Err(String::from("Invalid GIF frame dimensions"));
                    }
                    break;
                };
                if fw == 0
                    || fh == 0
                    || fw > MAX_GIF_DIM as usize
                    || fh > MAX_GIF_DIM as usize
                    || pixel_count as u64 > MAX_GIF_PIXELS
                {
                    if frames.is_empty() {
                        return Err(String::from("Invalid GIF frame dimensions"));
                    }
                    break;
                }

                let has_lct = (ipacked & 0x80) != 0;
                let interlaced = (ipacked & 0x40) != 0;
                let lct_size = 1usize << ((ipacked & 0x07) + 1);

                let mut local_palette = Vec::new();
                if has_lct {
                    if pos + lct_size * 3 > bytes.len() {
                        if frames.is_empty() {
                            return Err(String::from("Truncated GIF Local Color Table"));
                        }
                        break;
                    }
                    for rgb in bytes[pos..pos + lct_size * 3].chunks_exact(3) {
                        local_palette.push([rgb[0], rgb[1], rgb[2]]);
                    }
                    pos += lct_size * 3;
                }
                let palette = if has_lct {
                    &local_palette
                } else {
                    &global_palette
                };

                if pos >= bytes.len() {
                    if frames.is_empty() {
                        return Err(String::from("Missing GIF LZW min code size"));
                    }
                    break;
                }
                let min_code_size = bytes[pos];
                pos += 1;

                let mut lzw_stream = Vec::new();
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    let end = (pos + sub_len).min(bytes.len());
                    lzw_stream.extend_from_slice(&bytes[pos..end]);
                    pos = end;
                }

                let indices = match lzw_decompress(&lzw_stream, min_code_size, pixel_count) {
                    Ok(v) => v,
                    Err(e) if frames.is_empty() => return Err(e),
                    Err(_) => break,
                };

                // Save sub-rectangle before drawing when disposal method is 3 (Restore to previous).
                let saved_prev = if disposal == 3 && max_frames > 1 {
                    save_subrect(&canvas, left as u32, top as u32, fw as u32, fh as u32)?
                } else {
                    None
                };

                let mut row_map = Vec::with_capacity(fh);
                if interlaced {
                    for &(start, step) in &[(0, 8), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < fh {
                            row_map.push(y);
                            y += step;
                        }
                    }
                } else {
                    row_map.extend(0..fh);
                }

                for (src_y, &dst_rel_y) in row_map.iter().enumerate() {
                    let Some(dst_y) = top.checked_add(dst_rel_y) else {
                        continue;
                    };
                    if dst_y >= screen_h as usize {
                        continue;
                    }
                    for x in 0..fw {
                        let Some(dst_x) = left.checked_add(x) else {
                            continue;
                        };
                        if dst_x >= screen_w as usize {
                            continue;
                        }
                        let Some(&cidx) = indices.get(src_y * fw + x) else {
                            continue;
                        };
                        if Some(cidx) == transparent_idx {
                            continue;
                        }
                        let rgb = palette.get(cidx as usize).copied().unwrap_or([0, 0, 0]);
                        let o = (dst_y * (screen_w as usize) + dst_x) * 4;
                        canvas.data[o..o + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                    }
                }

                if max_frames == 1 {
                    frames.push(AnimationFrame {
                        image: canvas,
                        delay_ms,
                    });
                    return Ok((frames, loop_count));
                }

                let snapshot = canvas.try_clone()?;
                frames.push(AnimationFrame {
                    image: snapshot,
                    delay_ms,
                });
                total_bytes = total_bytes.saturating_add(frame_byte_len);

                // Apply disposal method to prepare `canvas` for the next frame.
                match disposal {
                    2 => fill_rect(
                        &mut canvas,
                        left as u32,
                        top as u32,
                        fw as u32,
                        fh as u32,
                        [0, 0, 0, 0],
                    ),
                    3 => {
                        if let Some(saved) = saved_prev.as_ref() {
                            restore_subrect(&mut canvas, saved);
                        }
                    }
                    _ => {} // 0 (Unspecified) and 1 (Do not dispose) leave canvas untouched.
                }

                // Reset Graphic Control Extension state after consuming the frame.
                transparent_idx = None;
                disposal = 0;
                delay_ms = 100;
            }
            _ => break,
        }
    }

    if frames.is_empty() {
        return Err(String::from("GIF contains no image frames"));
    }

    Ok((frames, loop_count))
}

fn lzw_decompress(data: &[u8], min_code_size: u8, expected_len: usize) -> Result<Vec<u8>, String> {
    if !(2..=11).contains(&min_code_size) {
        return Err(format!("Invalid GIF LZW min_code_size {min_code_size}"));
    }
    let clear_code = 1usize << min_code_size;
    let eoi_code = clear_code + 1;

    let mut code_size = (min_code_size + 1) as usize;
    let mut dict: Vec<Vec<u8>> = Vec::with_capacity(4096);
    let reset_dict = |d: &mut Vec<Vec<u8>>| {
        d.clear();
        for i in 0..clear_code {
            d.push(vec![i as u8]);
        }
        d.push(Vec::new()); // clear
        d.push(Vec::new()); // eoi
    };
    reset_dict(&mut dict);

    let mut out = Vec::new();
    out.try_reserve_exact(expected_len)
        .map_err(|_| String::from("GIF LZW output allocation failed"))?;
    let mut bit_pos = 0usize;
    let total_bits = data.len().saturating_mul(8);
    let mut prev_seq: Option<Vec<u8>> = None;

    while bit_pos + code_size <= total_bits && out.len() < expected_len {
        let mut code = 0usize;
        for b in 0..code_size {
            let abs_bit = bit_pos + b;
            let bit = (data[abs_bit >> 3] >> (abs_bit & 7)) & 1;
            code |= (bit as usize) << b;
        }
        bit_pos += code_size;

        if code == clear_code {
            reset_dict(&mut dict);
            code_size = (min_code_size + 1) as usize;
            prev_seq = None;
            continue;
        }
        if code == eoi_code {
            break;
        }

        let entry = if code < dict.len() {
            dict[code].clone()
        } else if code == dict.len() {
            if let Some(prev) = &prev_seq {
                let mut e = prev.clone();
                e.push(prev[0]);
                e
            } else {
                break;
            }
        } else {
            break;
        };
        if entry.is_empty() {
            break;
        }

        let remaining = expected_len.saturating_sub(out.len());
        out.extend_from_slice(&entry[..entry.len().min(remaining)]);

        if let Some(prev) = &prev_seq {
            if dict.len() < 4096 {
                let mut new_entry = prev.clone();
                new_entry.push(entry[0]);
                dict.push(new_entry);
                if dict.len() == (1usize << code_size) && code_size < 12 {
                    code_size += 1;
                }
            }
        }
        prev_seq = Some(entry);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_image_resource;

    /// Encodes palette indices into valid GIF LZW sub-blocks by emitting clear + literal codes + EOI.
    fn encode_gif_lzw_literals(indices: &[u8], min_code_size: u8) -> Vec<u8> {
        let clear = 1u32 << min_code_size;
        let eoi = clear + 1;
        let code_bits = (min_code_size + 1) as u32;
        let mut bytes = Vec::new();
        let mut bit_buf = 0u64;
        let mut bits = 0u32;

        let mut push_code = |code: u32| {
            bit_buf |= (code as u64) << bits;
            bits += code_bits;
            while bits >= 8 {
                bytes.push((bit_buf & 0xFF) as u8);
                bit_buf >>= 8;
                bits -= 8;
            }
        };

        push_code(clear);
        for (i, &idx) in indices.iter().enumerate() {
            // Re-emit clear periodically so code_size never has to grow past min_code_size + 1.
            if i > 0 && i % ((1usize << min_code_size) - 2).max(1) == 0 {
                push_code(clear);
            }
            push_code(idx as u32);
        }
        push_code(eoi);
        if bits > 0 {
            bytes.push((bit_buf & 0xFF) as u8);
        }

        let mut out = Vec::new();
        out.push(min_code_size);
        for chunk in bytes.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0); // block terminator
        out
    }

    struct GifFrameSpec<'a> {
        left: u16,
        top: u16,
        w: u16,
        h: u16,
        disposal: u8,
        delay_cs: u16,
        transparent: Option<u8>,
        pixels: &'a [u8],
    }

    fn build_gif(
        w: u16,
        h: u16,
        palette: &[[u8; 3]; 4],
        app_loop: Option<(&[u8; 11], u16)>,
        frames: &[GifFrameSpec<'_>],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.push(0x81); // GCT present, size = 2^(1+1) = 4
        out.push(0); // bg color index
        out.push(0); // aspect ratio
        for rgb in palette {
            out.extend_from_slice(rgb);
        }
        if let Some((app_id, repeats)) = app_loop {
            out.extend_from_slice(&[0x21, 0xFF, 11]);
            out.extend_from_slice(app_id);
            out.push(3);
            out.push(0x01);
            out.extend_from_slice(&repeats.to_le_bytes());
            out.push(0);
        }
        for f in frames {
            // Graphic Control Extension
            let packed = ((f.disposal & 0x07) << 2) | u8::from(f.transparent.is_some());
            out.extend_from_slice(&[0x21, 0xF9, 4, packed]);
            out.extend_from_slice(&f.delay_cs.to_le_bytes());
            out.push(f.transparent.unwrap_or(0));
            out.push(0);
            // Image Descriptor
            out.push(0x2C);
            out.extend_from_slice(&f.left.to_le_bytes());
            out.extend_from_slice(&f.top.to_le_bytes());
            out.extend_from_slice(&f.w.to_le_bytes());
            out.extend_from_slice(&f.h.to_le_bytes());
            out.push(0); // no LCT, not interlaced
            out.extend_from_slice(&encode_gif_lzw_literals(f.pixels, 2));
        }
        out.push(0x3B);
        out
    }

    #[test]
    fn gif_multiframe_disposal_delays_transparency_and_loop_count() {
        let palette = [
            [255, 0, 0],   // 0: Red
            [0, 255, 0],   // 1: Green
            [0, 0, 255],   // 2: Blue
            [255, 255, 0], // 3: Yellow
        ];
        let gif = build_gif(
            4,
            2,
            &palette,
            Some((b"NETSCAPE2.0", 2)), // 2 repeats => 3 total plays
            &[
                // Frame 0: full 4x2 Red, delay=0cs (clamped to 100ms), disposal=1 (None)
                GifFrameSpec {
                    left: 0,
                    top: 0,
                    w: 4,
                    h: 2,
                    disposal: 1,
                    delay_cs: 0,
                    transparent: None,
                    pixels: &[0; 8],
                },
                // Frame 1: 2x2 at (1,0) Green with (2,0) transparent, delay=1cs (10ms -> 100ms), disposal=2 (Background)
                GifFrameSpec {
                    left: 1,
                    top: 0,
                    w: 2,
                    h: 2,
                    disposal: 2,
                    delay_cs: 1,
                    transparent: Some(3),
                    pixels: &[1, 3, 1, 1],
                },
                // Frame 2: 1x1 at (3,0) Blue, delay=25cs (250ms), disposal=3 (Previous)
                GifFrameSpec {
                    left: 3,
                    top: 0,
                    w: 1,
                    h: 1,
                    disposal: 3,
                    delay_cs: 25,
                    transparent: None,
                    pixels: &[2],
                },
                // Frame 3: 1x1 at (0,1) Yellow, delay=5cs (50ms), disposal=0
                GifFrameSpec {
                    left: 0,
                    top: 1,
                    w: 1,
                    h: 1,
                    disposal: 0,
                    delay_cs: 5,
                    transparent: None,
                    pixels: &[3],
                },
            ],
        );

        let res = decode_image_resource(&gif).expect("Should decode multi-frame GIF");
        assert!(res.is_animated());
        assert_eq!(res.frame_count(), 4);
        assert_eq!(res.loop_count(), 3);
        assert_eq!(res.frame_delay_ms(0), Some(100));
        assert_eq!(res.frame_delay_ms(1), Some(100));
        assert_eq!(res.frame_delay_ms(2), Some(250));
        assert_eq!(res.frame_delay_ms(3), Some(50));

        // Frame 0: solid Red
        let f0 = res.frame_image(0).unwrap();
        assert_eq!(f0.get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(f0.get_pixel(2, 0), [255, 0, 0, 255]);

        // Frame 1: (1,0) Green, (2,0) transparent -> kept Red from Frame 0, (1,1) & (2,1) Green
        let f1 = res.frame_image(1).unwrap();
        assert_eq!(f1.get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(f1.get_pixel(1, 0), [0, 255, 0, 255]);
        assert_eq!(f1.get_pixel(2, 0), [255, 0, 0, 255]);
        assert_eq!(f1.get_pixel(2, 1), [0, 255, 0, 255]);

        // Frame 2: disposal=2 cleared [1..3, 0..2] to transparent; (3,0) drawn Blue
        let f2 = res.frame_image(2).unwrap();
        assert_eq!(f2.get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(f2.get_pixel(1, 0), [0, 0, 0, 0]);
        assert_eq!(f2.get_pixel(2, 1), [0, 0, 0, 0]);
        assert_eq!(f2.get_pixel(3, 0), [0, 0, 255, 255]);

        // Frame 3: disposal=3 restored (3,0) back to Red; [1..3, 0..2] stayed transparent; (0,1) Yellow
        let f3 = res.frame_image(3).unwrap();
        assert_eq!(f3.get_pixel(3, 0), [255, 0, 0, 255]);
        assert_eq!(f3.get_pixel(1, 0), [0, 0, 0, 0]);
        assert_eq!(f3.get_pixel(0, 1), [255, 255, 0, 255]);

        // ANIMEXTS1.0 with repeats=0 => infinite loop_count=0
        let inf = build_gif(
            1,
            1,
            &palette,
            Some((b"ANIMEXTS1.0", 0)),
            &[
                GifFrameSpec { left: 0, top: 0, w: 1, h: 1, disposal: 0, delay_cs: 10, transparent: None, pixels: &[0] },
                GifFrameSpec { left: 0, top: 0, w: 1, h: 1, disposal: 0, delay_cs: 10, transparent: None, pixels: &[1] },
            ],
        );
        assert_eq!(decode_gif_resource(&inf).unwrap().loop_count(), 0);

        // No NETSCAPE2.0/ANIMEXTS1.0 => plays once (loop_count=1)
        let once = build_gif(
            1,
            1,
            &palette,
            None,
            &[
                GifFrameSpec { left: 0, top: 0, w: 1, h: 1, disposal: 0, delay_cs: 10, transparent: None, pixels: &[0] },
                GifFrameSpec { left: 0, top: 0, w: 1, h: 1, disposal: 0, delay_cs: 10, transparent: None, pixels: &[1] },
            ],
        );
        assert_eq!(decode_gif_resource(&once).unwrap().loop_count(), 1);
    }

    #[test]
    fn gif_enforces_frame_and_byte_oom_limits() {
        let palette = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
        let px = [0u8; 16]; // 4x4 => 64 bytes per RGBA frame
        let specs: Vec<_> = (0..6)
            .map(|_| GifFrameSpec {
                left: 0,
                top: 0,
                w: 4,
                h: 4,
                disposal: 0,
                delay_cs: 5,
                transparent: None,
                pixels: &px,
            })
            .collect();
        let gif = build_gif(4, 4, &palette, Some((b"NETSCAPE2.0", 0)), &specs);

        let capped_frames = decode_gif_resource_with_limits(&gif, 3, 4096).unwrap();
        assert_eq!(capped_frames.frame_count(), 3);

        let capped_bytes = decode_gif_resource_with_limits(&gif, 100, 128).unwrap();
        assert_eq!(capped_bytes.frame_count(), 2);
        assert!(capped_bytes.decoded_byte_len() <= 128);

        let single_fallback = decode_gif_resource_with_limits(&gif, 100, 32).unwrap();
        assert!(!single_fallback.is_animated());
        assert_eq!(single_fallback.frame_count(), 1);
    }
}
