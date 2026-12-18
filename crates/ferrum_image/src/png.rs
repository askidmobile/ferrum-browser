//! Pure-Rust PNG & APNG decoder (all color types, bit depths, Adam7 & Paeth unfiltering,
//! plus `acTL`/`fcTL`/`fdAT` multi-frame animation composition) and PNG encoder
//! (used by `canvas.toDataURL("image/png")`).

use crate::anim::{clamp_frame_delay_ms, composite_subrect, fill_rect, restore_subrect, save_subrect};
use crate::{
    AnimationFrame, ImageResource, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES, RgbaImage,
};
use ferrum_net::deflate::{compress_zlib, decompress_zlib};

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_PNG_DIM: u32 = 8192;
const MAX_PNG_PIXELS: u64 = 32_000_000;

#[derive(Clone, Copy)]
struct ApngFrameControl {
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    delay_num: u16,
    delay_den: u16,
    dispose_op: u8,
    blend_op: u8,
}

impl ApngFrameControl {
    fn delay_ms(&self) -> u32 {
        let den = if self.delay_den == 0 {
            100u64
        } else {
            self.delay_den as u64
        };
        let raw_ms = (((self.delay_num as u64) * 1000 + den / 2) / den).min(u32::MAX as u64) as u32;
        clamp_frame_delay_ms(raw_ms)
    }
}

enum FrameBytes<'a> {
    Empty,
    Single(&'a [u8]),
    Multi(Vec<u8>),
}

impl<'a> FrameBytes<'a> {
    fn push(&mut self, slice: &'a [u8]) {
        if slice.is_empty() {
            return;
        }
        match self {
            FrameBytes::Empty => *self = FrameBytes::Single(slice),
            FrameBytes::Single(prev) => {
                let mut combined = Vec::with_capacity(prev.len().saturating_add(slice.len()));
                combined.extend_from_slice(prev);
                combined.extend_from_slice(slice);
                *self = FrameBytes::Multi(combined);
            }
            FrameBytes::Multi(buf) => buf.extend_from_slice(slice),
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            FrameBytes::Empty => &[],
            FrameBytes::Single(s) => s,
            FrameBytes::Multi(v) => v,
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, FrameBytes::Empty)
    }
}

/// Decodes a static PNG (or the default `IDAT` image of an APNG) into an `RgbaImage`.
pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage, String> {
    let parsed = parse_png_chunks(bytes, 0)?;
    decode_png_scanlines(
        parsed.idat.as_slice(),
        parsed.width,
        parsed.height,
        parsed.bit_depth,
        parsed.color_type,
        parsed.interlace,
        &parsed.palette,
        &parsed.trns,
    )
}

/// Decodes a PNG or APNG byte stream into an `ImageResource`.
/// Standard static PNGs take the zero-overhead static fast path; valid APNG streams
/// decode and composite all frames (`acTL` + `fcTL` + `IDAT`/`fdAT`) with OOM bounds.
pub fn decode_png_resource(bytes: &[u8]) -> Result<ImageResource, String> {
    decode_png_resource_with_limits(bytes, MAX_ANIMATION_FRAMES, MAX_ANIMATION_TOTAL_BYTES)
}

pub(crate) fn decode_png_resource_with_limits(
    bytes: &[u8],
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<ImageResource, String> {
    let parsed = parse_png_chunks(bytes, max_frames)?;

    if parsed.apng_valid
        && let Some((_declared_frames, num_plays)) = parsed.actl
    {
        let mut raw_sources: Vec<(ApngFrameControl, &[u8])> = Vec::new();
        if let Some(fctl) = parsed.idat_fctl {
            if !parsed.idat.is_empty() {
                raw_sources.push((fctl, parsed.idat.as_slice()));
            }
        }
        for (fctl, data) in &parsed.fdat_frames {
            if !data.is_empty() {
                raw_sources.push((*fctl, data.as_slice()));
            }
        }

        if !raw_sources.is_empty() {
            if let Ok(Some(resource)) = composite_apng_frames(
                &parsed,
                &raw_sources,
                num_plays,
                max_frames,
                max_total_bytes,
            ) {
                return Ok(resource);
            }
        }
    }

    // Standard static PNG fast path (or fallback to default `IDAT` if APNG chunks were malformed).
    let img = decode_png_scanlines(
        parsed.idat.as_slice(),
        parsed.width,
        parsed.height,
        parsed.bit_depth,
        parsed.color_type,
        parsed.interlace,
        &parsed.palette,
        &parsed.trns,
    )?;
    Ok(ImageResource::from(img))
}

struct ParsedPng<'a> {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
    palette: Vec<[u8; 3]>,
    trns: Vec<u8>,
    idat: FrameBytes<'a>,
    actl: Option<(u32, u32)>,
    apng_valid: bool,
    idat_fctl: Option<ApngFrameControl>,
    fdat_frames: Vec<(ApngFrameControl, FrameBytes<'a>)>,
}

fn parse_png_chunks<'a>(bytes: &'a [u8], max_apng_frames: usize) -> Result<ParsedPng<'a>, String> {
    if bytes.len() < 33 || bytes[..8] != PNG_SIG {
        return Err(String::from("Invalid PNG signature"));
    }

    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlace = 0u8;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat = FrameBytes::Empty;

    let mut saw_ihdr = false;
    let mut saw_idat = false;
    let mut saw_fdat = false;
    let mut actl: Option<(u32, u32)> = None;
    let mut apng_valid = max_apng_frames > 0;
    let mut expected_seq: u32 = 0;
    let mut idat_fctl: Option<ApngFrameControl> = None;
    let mut fdat_frames: Vec<(ApngFrameControl, FrameBytes<'a>)> = Vec::new();
    let mut current_fdat: Option<(ApngFrameControl, FrameBytes<'a>)> = None;
    let mut apng_frame_cap_hit = false;

    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        pos += 8;
        let Some(next_pos) = pos.checked_add(len).and_then(|e| e.checked_add(4)) else {
            break;
        };
        if next_pos > bytes.len() {
            break;
        }
        let chunk_data = &bytes[pos..pos + len];
        pos = next_pos; // skip CRC

        match chunk_type {
            b"IHDR" => {
                if chunk_data.len() < 13 {
                    return Err(String::from("Truncated PNG IHDR"));
                }
                width = u32::from_be_bytes([
                    chunk_data[0],
                    chunk_data[1],
                    chunk_data[2],
                    chunk_data[3],
                ]);
                height = u32::from_be_bytes([
                    chunk_data[4],
                    chunk_data[5],
                    chunk_data[6],
                    chunk_data[7],
                ]);
                bit_depth = chunk_data[8];
                color_type = chunk_data[9];
                interlace = chunk_data[12];
                saw_ihdr = true;
            }
            b"PLTE" => {
                palette.clear();
                for rgb in chunk_data.chunks_exact(3) {
                    palette.push([rgb[0], rgb[1], rgb[2]]);
                }
            }
            b"tRNS" => {
                trns.clear();
                trns.extend_from_slice(chunk_data);
            }
            b"acTL" if apng_valid => {
                if !saw_ihdr || saw_idat || actl.is_some() || chunk_data.len() != 8 {
                    apng_valid = false;
                } else {
                    let num_frames = u32::from_be_bytes([
                        chunk_data[0],
                        chunk_data[1],
                        chunk_data[2],
                        chunk_data[3],
                    ]);
                    let num_plays = u32::from_be_bytes([
                        chunk_data[4],
                        chunk_data[5],
                        chunk_data[6],
                        chunk_data[7],
                    ]);
                    if num_frames == 0 {
                        apng_valid = false;
                    } else {
                        actl = Some((num_frames, num_plays));
                    }
                }
            }
            b"fcTL" if apng_valid && actl.is_some() => {
                if chunk_data.len() != 26 {
                    apng_valid = false;
                    continue;
                }
                let seq = u32::from_be_bytes([
                    chunk_data[0],
                    chunk_data[1],
                    chunk_data[2],
                    chunk_data[3],
                ]);
                if seq != expected_seq {
                    apng_valid = false;
                    continue;
                }
                expected_seq = expected_seq.wrapping_add(1);

                let fw = u32::from_be_bytes([
                    chunk_data[4],
                    chunk_data[5],
                    chunk_data[6],
                    chunk_data[7],
                ]);
                let fh = u32::from_be_bytes([
                    chunk_data[8],
                    chunk_data[9],
                    chunk_data[10],
                    chunk_data[11],
                ]);
                let x_offset = u32::from_be_bytes([
                    chunk_data[12],
                    chunk_data[13],
                    chunk_data[14],
                    chunk_data[15],
                ]);
                let y_offset = u32::from_be_bytes([
                    chunk_data[16],
                    chunk_data[17],
                    chunk_data[18],
                    chunk_data[19],
                ]);
                let delay_num = u16::from_be_bytes([chunk_data[20], chunk_data[21]]);
                let delay_den = u16::from_be_bytes([chunk_data[22], chunk_data[23]]);
                let dispose_op = chunk_data[24];
                let blend_op = chunk_data[25];

                let bounds_ok = fw > 0
                    && fh > 0
                    && x_offset.checked_add(fw).is_some_and(|r| r <= width)
                    && y_offset.checked_add(fh).is_some_and(|b| b <= height)
                    && dispose_op <= 2
                    && blend_op <= 1;
                if !bounds_ok {
                    apng_valid = false;
                    continue;
                }

                let fctl = ApngFrameControl {
                    width: fw,
                    height: fh,
                    x_offset,
                    y_offset,
                    delay_num,
                    delay_den,
                    dispose_op,
                    blend_op,
                };

                if !saw_idat {
                    // `fcTL` preceding `IDAT`: `IDAT` is animation frame 0 and must match full IHDR size.
                    if idat_fctl.is_some()
                        || x_offset != 0
                        || y_offset != 0
                        || fw != width
                        || fh != height
                    {
                        apng_valid = false;
                        continue;
                    }
                    idat_fctl = Some(fctl);
                } else {
                    if let Some((prev_fctl, prev_data)) = current_fdat.take() {
                        if prev_data.is_empty() {
                            apng_valid = false;
                            continue;
                        }
                        fdat_frames.push((prev_fctl, prev_data));
                    }
                    let buffered_total = fdat_frames.len() + usize::from(idat_fctl.is_some());
                    if buffered_total >= max_apng_frames {
                        apng_frame_cap_hit = true;
                        current_fdat = None;
                    } else {
                        current_fdat = Some((fctl, FrameBytes::Empty));
                    }
                }
            }
            b"IDAT" => {
                if saw_fdat {
                    apng_valid = false;
                }
                saw_idat = true;
                idat.push(chunk_data);
            }
            b"fdAT" if apng_valid && actl.is_some() => {
                if !saw_idat || chunk_data.len() < 4 {
                    apng_valid = false;
                    continue;
                }
                let seq = u32::from_be_bytes([
                    chunk_data[0],
                    chunk_data[1],
                    chunk_data[2],
                    chunk_data[3],
                ]);
                if seq != expected_seq {
                    apng_valid = false;
                    continue;
                }
                expected_seq = expected_seq.wrapping_add(1);
                saw_fdat = true;
                if apng_frame_cap_hit {
                    continue;
                }
                if let Some((_, ref mut buf)) = current_fdat {
                    buf.push(&chunk_data[4..]);
                } else {
                    apng_valid = false;
                }
            }
            b"IEND" => {
                if let Some((prev_fctl, prev_data)) = current_fdat.take() {
                    if !prev_data.is_empty() {
                        fdat_frames.push((prev_fctl, prev_data));
                    } else {
                        apng_valid = false;
                    }
                }
                break;
            }
            _ => {}
        }
    }

    if let Some((prev_fctl, prev_data)) = current_fdat.take() {
        if !prev_data.is_empty() {
            fdat_frames.push((prev_fctl, prev_data));
        }
    }

    if width == 0
        || height == 0
        || width > MAX_PNG_DIM
        || height > MAX_PNG_DIM
        || (width as u64).saturating_mul(height as u64) > MAX_PNG_PIXELS
    {
        return Err(format!("Invalid PNG dimensions {width}x{height}"));
    }

    let valid_depth = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !valid_depth {
        return Err(format!(
            "Invalid PNG color_type={color_type} bit_depth={bit_depth}"
        ));
    }

    Ok(ParsedPng {
        width,
        height,
        bit_depth,
        color_type,
        interlace,
        palette,
        trns,
        idat,
        actl,
        apng_valid,
        idat_fctl,
        fdat_frames,
    })
}

fn composite_apng_frames(
    parsed: &ParsedPng<'_>,
    sources: &[(ApngFrameControl, &[u8])],
    num_plays: u32,
    max_frames: usize,
    max_total_bytes: usize,
) -> Result<Option<ImageResource>, String> {
    let canvas_bytes = (parsed.width as usize)
        .checked_mul(parsed.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| String::from("APNG canvas byte size overflow"))?;

    let default_image = if parsed.idat_fctl.is_none() && !parsed.idat.is_empty() {
        match decode_png_scanlines(
            parsed.idat.as_slice(),
            parsed.width,
            parsed.height,
            parsed.bit_depth,
            parsed.color_type,
            parsed.interlace,
            &parsed.palette,
            &parsed.trns,
        ) {
            Ok(img)
                if img
                    .data
                    .len()
                    .checked_add(canvas_bytes)
                    .is_some_and(|n| n <= max_total_bytes) =>
            {
                Some(img)
            }
            Ok(img) => return Ok(Some(ImageResource::from(img))),
            Err(_) => return Ok(None),
        }
    } else {
        None
    };

    let mut canvas = RgbaImage::try_new(parsed.width, parsed.height)?;
    let mut frames: Vec<AnimationFrame> = Vec::new();
    let prealloc = sources.len().min(max_frames).min(64);
    frames
        .try_reserve(prealloc)
        .map_err(|_| String::from("APNG frame list allocation failed"))?;
    let mut total_bytes = default_image.as_ref().map_or(0, |img| img.data.len());

    for &(fctl, compressed) in sources {
        if !frames.is_empty()
            && (frames.len() >= max_frames
                || total_bytes
                    .checked_add(canvas_bytes)
                    .is_none_or(|n| n > max_total_bytes))
        {
            break;
        }

        let sub = match decode_png_scanlines(
            compressed,
            fctl.width,
            fctl.height,
            parsed.bit_depth,
            parsed.color_type,
            parsed.interlace,
            &parsed.palette,
            &parsed.trns,
        ) {
            Ok(img) => img,
            Err(_) if frames.is_empty() => return Ok(None),
            Err(_) => break,
        };

        let saved_prev = if fctl.dispose_op == 2 {
            save_subrect(&canvas, fctl.x_offset, fctl.y_offset, fctl.width, fctl.height)?
        } else {
            None
        };

        // APNG blend_op: 0 = SOURCE (overwrite), 1 = OVER (alpha blend).
        let alpha_blend = fctl.blend_op == 1;
        composite_subrect(
            &mut canvas,
            &sub,
            fctl.x_offset,
            fctl.y_offset,
            fctl.width,
            fctl.height,
            alpha_blend,
        );

        let snapshot = canvas.try_clone()?;
        frames.push(AnimationFrame {
            image: snapshot,
            delay_ms: fctl.delay_ms(),
        });
        total_bytes = total_bytes.saturating_add(canvas_bytes);

        // APNG dispose_op: 0 = NONE, 1 = BACKGROUND (transparent), 2 = PREVIOUS.
        match fctl.dispose_op {
            1 => fill_rect(
                &mut canvas,
                fctl.x_offset,
                fctl.y_offset,
                fctl.width,
                fctl.height,
                [0, 0, 0, 0],
            ),
            2 => {
                if let Some(saved) = saved_prev.as_ref() {
                    restore_subrect(&mut canvas, saved);
                }
            }
            _ => {}
        }
    }

    if frames.is_empty() {
        return Ok(None);
    }
    if frames.len() == 1 && default_image.is_none() {
        return Ok(Some(ImageResource::from(
            frames.into_iter().next().unwrap().image,
        )));
    }
    let res = ImageResource::from_frames_with_default_and_limits(
        frames,
        default_image,
        num_plays,
        max_frames,
        max_total_bytes,
    )?;
    Ok(Some(res))
}

#[allow(clippy::too_many_arguments)]
fn decode_png_scanlines(
    compressed: &[u8],
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
) -> Result<RgbaImage, String> {
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err(format!("Unsupported PNG color type {color_type}")),
    };

    let bits_per_pixel = (bit_depth as usize) * channels;
    let filter_bpp = ((bits_per_pixel + 7) / 8).max(1);
    let raw = decompress_zlib(compressed)?;

    let mut img = RgbaImage::try_new(width, height)?;

    if interlace == 0 {
        let row_bytes = (width as usize * bits_per_pixel + 7) / 8;
        let expected = (row_bytes + 1).saturating_mul(height as usize);
        if raw.len() < expected {
            return Err(String::from("Truncated decompressed PNG scanlines"));
        }
        let mut prev_row = vec![0u8; row_bytes];
        let mut cur_row = vec![0u8; row_bytes];

        for y in 0..(height as usize) {
            let src_off = y * (row_bytes + 1);
            let filter = raw[src_off];
            cur_row.copy_from_slice(&raw[src_off + 1..src_off + 1 + row_bytes]);
            unfilter_row(filter, &mut cur_row, &prev_row, filter_bpp)?;
            unpack_row_to_rgba(
                &cur_row,
                width as usize,
                bit_depth,
                color_type,
                palette,
                trns,
                &mut img.data[y * (width as usize) * 4..(y + 1) * (width as usize) * 4],
            );
            std::mem::swap(&mut prev_row, &mut cur_row);
        }
    } else if interlace == 1 {
        // Adam7 7-pass interlace
        const X_ORIG: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
        const Y_ORIG: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
        const X_STEP: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
        const Y_STEP: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];

        let mut offset = 0usize;
        for pass in 0..7 {
            if X_ORIG[pass] >= width as usize || Y_ORIG[pass] >= height as usize {
                continue;
            }
            let pw = (width as usize - X_ORIG[pass] + X_STEP[pass] - 1) / X_STEP[pass];
            let ph = (height as usize - Y_ORIG[pass] + Y_STEP[pass] - 1) / Y_STEP[pass];
            let row_bytes = (pw * bits_per_pixel + 7) / 8;
            let mut prev_row = vec![0u8; row_bytes];
            let mut cur_row = vec![0u8; row_bytes];
            let mut pass_rgba = vec![0u8; pw * 4];

            for py in 0..ph {
                if offset + 1 + row_bytes > raw.len() {
                    return Err(String::from("Truncated Adam7 PNG pass"));
                }
                let filter = raw[offset];
                cur_row.copy_from_slice(&raw[offset + 1..offset + 1 + row_bytes]);
                offset += 1 + row_bytes;
                unfilter_row(filter, &mut cur_row, &prev_row, filter_bpp)?;
                unpack_row_to_rgba(
                    &cur_row,
                    pw,
                    bit_depth,
                    color_type,
                    palette,
                    trns,
                    &mut pass_rgba,
                );
                let dst_y = Y_ORIG[pass] + py * Y_STEP[pass];
                for px in 0..pw {
                    let dst_x = X_ORIG[pass] + px * X_STEP[pass];
                    let dst_idx = (dst_y * (width as usize) + dst_x) * 4;
                    img.data[dst_idx..dst_idx + 4].copy_from_slice(&pass_rgba[px * 4..px * 4 + 4]);
                }
                std::mem::swap(&mut prev_row, &mut cur_row);
            }
        }
    } else {
        return Err(format!("Unsupported PNG interlace mode {interlace}"));
    }

    Ok(img)
}

fn unfilter_row(
    filter: u8,
    cur: &mut [u8],
    prev: &[u8],
    bpp: usize,
) -> Result<(), String> {
    match filter {
        0 => {}
        1 => {
            for i in bpp..cur.len() {
                cur[i] = cur[i].wrapping_add(cur[i - bpp]);
            }
        }
        2 => {
            for i in 0..cur.len() {
                cur[i] = cur[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                let b = prev[i] as u16;
                cur[i] = cur[i].wrapping_add(((a + b) / 2) as u8);
            }
        }
        4 => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] as i32 } else { 0 };
                let b = prev[i] as i32;
                let c = if i >= bpp { prev[i - bpp] as i32 } else { 0 };
                cur[i] = cur[i].wrapping_add(paeth_predictor(a, b, c));
            }
        }
        other => return Err(format!("Invalid PNG scanline filter {other}")),
    }
    Ok(())
}

#[inline]
fn paeth_predictor(a: i32, b: i32, c: i32) -> u8 {
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn read_subbyte_sample(row: &[u8], sample_idx: usize, bit_depth: u8) -> u8 {
    match bit_depth {
        1 => {
            let byte = row[sample_idx >> 3];
            let shift = 7 - (sample_idx & 7);
            (byte >> shift) & 1
        }
        2 => {
            let byte = row[sample_idx >> 2];
            let shift = (3 - (sample_idx & 3)) * 2;
            (byte >> shift) & 3
        }
        4 => {
            let byte = row[sample_idx >> 1];
            let shift = (1 - (sample_idx & 1)) * 4;
            (byte >> shift) & 0x0F
        }
        8 => row[sample_idx],
        16 => row[sample_idx * 2],
        _ => 0,
    }
}

fn scale_gray(val: u8, bit_depth: u8) -> u8 {
    match bit_depth {
        1 => val * 255,
        2 => val * 85,
        4 => val * 17,
        _ => val,
    }
}

fn unpack_row_to_rgba(
    row: &[u8],
    width: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
    dst_rgba: &mut [u8],
) {
    match color_type {
        0 => {
            if bit_depth == 16 {
                let trns_u16 = if trns.len() >= 2 {
                    Some(u16::from_be_bytes([trns[0], trns[1]]))
                } else {
                    None
                };
                for x in 0..width {
                    let raw16 = u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]);
                    let g = row[x * 2];
                    let a = if trns_u16 == Some(raw16) { 0 } else { 255 };
                    let o = x * 4;
                    dst_rgba[o..o + 4].copy_from_slice(&[g, g, g, a]);
                }
            } else {
                let trns_val = if trns.len() >= 2 {
                    Some(trns[1])
                } else {
                    None
                };
                for x in 0..width {
                    let raw_v = read_subbyte_sample(row, x, bit_depth);
                    let g = scale_gray(raw_v, bit_depth);
                    let a = if trns_val == Some(raw_v) { 0 } else { 255 };
                    let o = x * 4;
                    dst_rgba[o] = g;
                    dst_rgba[o + 1] = g;
                    dst_rgba[o + 2] = g;
                    dst_rgba[o + 3] = a;
                }
            }
        }
        2 => {
            if bit_depth == 16 {
                let trns_rgb16 = if trns.len() >= 6 {
                    Some([
                        u16::from_be_bytes([trns[0], trns[1]]),
                        u16::from_be_bytes([trns[2], trns[3]]),
                        u16::from_be_bytes([trns[4], trns[5]]),
                    ])
                } else {
                    None
                };
                for x in 0..width {
                    let r16 = u16::from_be_bytes([row[x * 6], row[x * 6 + 1]]);
                    let g16 = u16::from_be_bytes([row[x * 6 + 2], row[x * 6 + 3]]);
                    let b16 = u16::from_be_bytes([row[x * 6 + 4], row[x * 6 + 5]]);
                    let a = if trns_rgb16 == Some([r16, g16, b16]) {
                        0
                    } else {
                        255
                    };
                    let o = x * 4;
                    dst_rgba[o..o + 4].copy_from_slice(&[row[x * 6], row[x * 6 + 2], row[x * 6 + 4], a]);
                }
            } else {
                let trns_rgb = if trns.len() >= 6 {
                    Some([trns[1], trns[3], trns[5]])
                } else {
                    None
                };
                for x in 0..width {
                    let r = row[x * 3];
                    let g = row[x * 3 + 1];
                    let b = row[x * 3 + 2];
                    let a = if trns_rgb == Some([r, g, b]) { 0 } else { 255 };
                    let o = x * 4;
                    dst_rgba[o..o + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
        }
        3 => {
            for x in 0..width {
                let idx = read_subbyte_sample(row, x, bit_depth) as usize;
                let rgb = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                let a = trns.get(idx).copied().unwrap_or(255);
                let o = x * 4;
                dst_rgba[o..o + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], a]);
            }
        }
        4 => {
            if bit_depth == 16 {
                for x in 0..width {
                    let g = row[x * 4];
                    let a = row[x * 4 + 2];
                    let o = x * 4;
                    dst_rgba[o..o + 4].copy_from_slice(&[g, g, g, a]);
                }
            } else {
                for x in 0..width {
                    let g = row[x * 2];
                    let a = row[x * 2 + 1];
                    let o = x * 4;
                    dst_rgba[o..o + 4].copy_from_slice(&[g, g, g, a]);
                }
            }
        }
        6 => {
            if bit_depth == 16 {
                for x in 0..width {
                    let o = x * 4;
                    dst_rgba[o] = row[x * 8];
                    dst_rgba[o + 1] = row[x * 8 + 2];
                    dst_rgba[o + 2] = row[x * 8 + 4];
                    dst_rgba[o + 3] = row[x * 8 + 6];
                }
            } else {
                dst_rgba[..width * 4].copy_from_slice(&row[..width * 4]);
            }
        }
        _ => {}
    }
}

fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn write_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32_png(tag, data).to_be_bytes());
}

/// Encodes an `RgbaImage` into a valid PNG byte stream.
pub fn encode_png(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&PNG_SIG);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&img.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&img.height.to_be_bytes());
    ihdr[8] = 8; // bit depth 8
    ihdr[9] = 6; // RGBA
    write_chunk(&mut out, b"IHDR", &ihdr);

    let row_len = (img.width as usize) * 4;
    let mut raw = Vec::with_capacity((row_len + 1) * (img.height as usize));
    for y in 0..(img.height as usize) {
        raw.push(0); // filter None
        raw.extend_from_slice(&img.data[y * row_len..(y + 1) * row_len]);
    }
    let compressed = compress_zlib(&raw);
    write_chunk(&mut out, b"IDAT", &compressed);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_png(
        width: u32,
        height: u32,
        bit_depth: u8,
        color_type: u8,
        trns: Option<&[u8]>,
        scanlines: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&PNG_SIG);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&height.to_be_bytes());
        ihdr[8] = bit_depth;
        ihdr[9] = color_type;
        write_chunk(&mut out, b"IHDR", &ihdr);
        if let Some(t) = trns {
            write_chunk(&mut out, b"tRNS", t);
        }
        let compressed = compress_zlib(scanlines);
        write_chunk(&mut out, b"IDAT", &compressed);
        write_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn png_16bit_gray_and_rgb_trns_match_full_16bit_samples() {
        // 16-bit grayscale (color_type=0): pixel 0 = 0x8001 (transparent), pixel 1 = 0x8002 (opaque)
        let gray_scan = [0u8, 0x80, 0x01, 0x80, 0x02];
        let gray_png = build_png(2, 1, 16, 0, Some(&[0x80, 0x01]), &gray_scan);
        let img = decode_png(&gray_png).expect("decode 16-bit gray PNG");
        assert_eq!(img.get_pixel(0, 0), [0x80, 0x80, 0x80, 0]);
        assert_eq!(img.get_pixel(1, 0), [0x80, 0x80, 0x80, 255]);

        // 16-bit RGB (color_type=2): pixel 0 matches tRNS (0x1234, 0x5678, 0x9ABC), pixel 1 differs in low byte
        let rgb_scan = [
            0u8, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, // pixel 0 (transparent)
            0x12, 0x35, 0x56, 0x78, 0x9A, 0xBC, // pixel 1 (opaque)
        ];
        let rgb_png = build_png(
            2,
            1,
            16,
            2,
            Some(&[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC]),
            &rgb_scan,
        );
        let img2 = decode_png(&rgb_png).expect("decode 16-bit RGB PNG");
        assert_eq!(img2.get_pixel(0, 0), [0x12, 0x56, 0x9A, 0]);
        assert_eq!(img2.get_pixel(1, 0), [0x12, 0x56, 0x9A, 255]);
    }

    fn rgba_zlib_solid(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
        for _ in 0..h {
            raw.push(0); // filter None
            for _ in 0..w {
                raw.extend_from_slice(&rgba);
            }
        }
        compress_zlib(&raw)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_fctl(
        seq: u32,
        w: u32,
        h: u32,
        x: u32,
        y: u32,
        delay_num: u16,
        delay_den: u16,
        dispose_op: u8,
        blend_op: u8,
    ) -> [u8; 26] {
        let mut d = [0u8; 26];
        d[0..4].copy_from_slice(&seq.to_be_bytes());
        d[4..8].copy_from_slice(&w.to_be_bytes());
        d[8..12].copy_from_slice(&h.to_be_bytes());
        d[12..16].copy_from_slice(&x.to_be_bytes());
        d[16..20].copy_from_slice(&y.to_be_bytes());
        d[20..22].copy_from_slice(&delay_num.to_be_bytes());
        d[22..24].copy_from_slice(&delay_den.to_be_bytes());
        d[24] = dispose_op;
        d[25] = blend_op;
        d
    }

    fn make_fdat(seq: u32, zlib: &[u8]) -> Vec<u8> {
        let mut d = Vec::with_capacity(4 + zlib.len());
        d.extend_from_slice(&seq.to_be_bytes());
        d.extend_from_slice(zlib);
        d
    }

    #[test]
    fn apng_idat_included_blend_and_dispose_modes() {
        let mut out = Vec::new();
        out.extend_from_slice(&PNG_SIG);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&4u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&4u32.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 6; // RGBA
        write_chunk(&mut out, b"IHDR", &ihdr);

        // acTL: 4 frames, 2 plays
        let mut actl = [0u8; 8];
        actl[0..4].copy_from_slice(&4u32.to_be_bytes());
        actl[4..8].copy_from_slice(&2u32.to_be_bytes());
        write_chunk(&mut out, b"acTL", &actl);

        // Frame 0 (IDAT included because fcTL #0 precedes IDAT): 4x4 Blue, 1/20s = 50ms, NONE, SOURCE
        write_chunk(&mut out, b"fcTL", &make_fctl(0, 4, 4, 0, 0, 1, 20, 0, 0));
        write_chunk(&mut out, b"IDAT", &rgba_zlib_solid(4, 4, [0, 0, 255, 255]));

        // Frame 1: 2x2 at (1,1) Red alpha=128, 1/10s = 100ms, PREVIOUS (2), OVER (1)
        write_chunk(&mut out, b"fcTL", &make_fctl(1, 2, 2, 1, 1, 1, 10, 2, 1));
        write_chunk(&mut out, b"fdAT", &make_fdat(2, &rgba_zlib_solid(2, 2, [255, 0, 0, 128])));

        // Frame 2: 2x2 at (0,0) Green alpha=100, 0/100s (clamped to 100ms), BACKGROUND (1), SOURCE (0)
        write_chunk(&mut out, b"fcTL", &make_fctl(3, 2, 2, 0, 0, 0, 100, 1, 0));
        write_chunk(&mut out, b"fdAT", &make_fdat(4, &rgba_zlib_solid(2, 2, [0, 255, 0, 100])));

        // Frame 3: 1x1 at (3,3) Yellow, 30/0 (den=0 => 100 => 300ms), NONE, SOURCE
        write_chunk(&mut out, b"fcTL", &make_fctl(5, 1, 1, 3, 3, 30, 0, 0, 0));
        write_chunk(&mut out, b"fdAT", &make_fdat(6, &rgba_zlib_solid(1, 1, [255, 255, 0, 255])));
        write_chunk(&mut out, b"IEND", &[]);

        let res = crate::decode_image_resource(&out).expect("Should decode APNG");
        assert!(res.is_animated());
        assert_eq!(res.frame_count(), 4);
        assert_eq!(res.loop_count(), 2);
        assert_eq!(res.frame_delay_ms(0), Some(50));
        assert_eq!(res.frame_delay_ms(1), Some(100));
        assert_eq!(res.frame_delay_ms(2), Some(100));
        assert_eq!(res.frame_delay_ms(3), Some(300));

        // Frame 0: solid Blue
        assert_eq!(res.frame_image(0).unwrap().get_pixel(1, 1), [0, 0, 255, 255]);
        // Frame 1: [255,0,0,128] OVER [0,0,255,255] => [128, 0, 127, 255]
        let f1 = res.frame_image(1).unwrap();
        assert_eq!(f1.get_pixel(0, 0), [0, 0, 255, 255]);
        assert_eq!(f1.get_pixel(1, 1), [128, 0, 127, 255]);
        // Frame 2: PREVIOUS disposal restored (2,2) to Blue; SOURCE overwrote (0,0) and (1,1)
        let f2 = res.frame_image(2).unwrap();
        assert_eq!(f2.get_pixel(0, 0), [0, 255, 0, 100]);
        assert_eq!(f2.get_pixel(1, 1), [0, 255, 0, 100]);
        assert_eq!(f2.get_pixel(2, 2), [0, 0, 255, 255]);
        // Frame 3: BACKGROUND disposal cleared [0..2, 0..2] to transparent; (3,3) Yellow
        let f3 = res.frame_image(3).unwrap();
        assert_eq!(f3.get_pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(f3.get_pixel(1, 1), [0, 0, 0, 0]);
        assert_eq!(f3.get_pixel(2, 2), [0, 0, 255, 255]);
        assert_eq!(f3.get_pixel(3, 3), [255, 255, 0, 255]);
    }

    #[test]
    fn apng_skips_default_idat_when_no_fctl_precedes_idat() {
        let mut out = Vec::new();
        out.extend_from_slice(&PNG_SIG);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&2u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&2u32.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 6;
        write_chunk(&mut out, b"IHDR", &ihdr);

        let mut actl = [0u8; 8];
        actl[0..4].copy_from_slice(&2u32.to_be_bytes()); // 2 animated frames
        actl[4..8].copy_from_slice(&0u32.to_be_bytes()); // infinite plays
        write_chunk(&mut out, b"acTL", &actl);

        // Default IDAT (Red) has NO preceding fcTL => must be skipped in animation!
        write_chunk(&mut out, b"IDAT", &rgba_zlib_solid(2, 2, [255, 0, 0, 255]));
        // Animation frame 0 (Green)
        write_chunk(&mut out, b"fcTL", &make_fctl(0, 2, 2, 0, 0, 1, 10, 0, 0));
        write_chunk(&mut out, b"fdAT", &make_fdat(1, &rgba_zlib_solid(2, 2, [0, 255, 0, 255])));
        // Animation frame 1 (Blue)
        write_chunk(&mut out, b"fcTL", &make_fctl(2, 2, 2, 0, 0, 2, 10, 0, 0));
        write_chunk(&mut out, b"fdAT", &make_fdat(3, &rgba_zlib_solid(2, 2, [0, 0, 255, 255])));
        write_chunk(&mut out, b"IEND", &[]);

        // Static PNG decoder still gets the default IDAT fallback (Red).
        let static_img = decode_png(&out).unwrap();
        assert_eq!(static_img.get_pixel(0, 0), [255, 0, 0, 255]);

        // APNG resource decoder skips IDAT in playback ([Green, Blue]) while retaining
        // IDAT (Red) as `default_image()` for HTML canvas `drawImage` / `createPattern`.
        let mut res = decode_png_resource(&out).unwrap();
        assert!(res.is_animated());
        assert_eq!(res.frame_count(), 2);
        assert_eq!(res.loop_count(), 0);
        assert_eq!(res.frame_image(0).unwrap().get_pixel(0, 0), [0, 255, 0, 255]);
        assert_eq!(res.frame_image(1).unwrap().get_pixel(0, 0), [0, 0, 255, 255]);
        assert_eq!(res.default_image().get_pixel(0, 0), [255, 0, 0, 255]);
        assert!(res.set_frame_index(1));
        assert_eq!(res.get_pixel(0, 0), [0, 0, 255, 255]);
        assert_eq!(res.default_image().get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(res.frame_delay_ms(0), Some(100));
        assert_eq!(res.frame_delay_ms(1), Some(200));

        // When the byte budget cannot hold the distinct IDAT default bitmap alongside an
        // animation frame (2x2 RGBA = 16 bytes each; 16 + 16 = 32 > 24), fall back to the
        // static IDAT image rather than discarding it and replacing default_image() with frame 0.
        let fallback = decode_png_resource_with_limits(&out, 100, 24).unwrap();
        assert!(!fallback.is_animated());
        assert_eq!(fallback.frame_count(), 1);
        assert_eq!(fallback.get_pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(fallback.default_image().get_pixel(0, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn apng_enforces_frame_byte_and_hostile_actl_limits() {
        let mut out = Vec::new();
        out.extend_from_slice(&PNG_SIG);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&4u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&4u32.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 6;
        write_chunk(&mut out, b"IHDR", &ihdr);

        // Hostile acTL claiming u32::MAX frames (must never preallocate or OOM!).
        let mut actl = [0u8; 8];
        actl[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
        actl[4..8].copy_from_slice(&0u32.to_be_bytes());
        write_chunk(&mut out, b"acTL", &actl);

        let zlib = rgba_zlib_solid(4, 4, [10, 20, 30, 255]); // 64 bytes/frame
        write_chunk(&mut out, b"fcTL", &make_fctl(0, 4, 4, 0, 0, 1, 20, 0, 0));
        write_chunk(&mut out, b"IDAT", &zlib);
        let mut seq = 1u32;
        for _ in 0..4 {
            write_chunk(&mut out, b"fcTL", &make_fctl(seq, 4, 4, 0, 0, 1, 20, 0, 0));
            seq += 1;
            write_chunk(&mut out, b"fdAT", &make_fdat(seq, &zlib));
            seq += 1;
        }
        write_chunk(&mut out, b"IEND", &[]);

        let full = decode_png_resource(&out).unwrap();
        assert_eq!(full.frame_count(), 5);

        let capped_frames = decode_png_resource_with_limits(&out, 2, 4096).unwrap();
        assert_eq!(capped_frames.frame_count(), 2);

        let capped_bytes = decode_png_resource_with_limits(&out, 100, 128).unwrap();
        assert_eq!(capped_bytes.frame_count(), 2);
        assert!(capped_bytes.decoded_byte_len() <= 128);
    }
}
