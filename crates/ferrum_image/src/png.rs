//! Pure-Rust PNG decoder (all color types, bit depths, Adam7 & Paeth unfiltering)
//! and PNG encoder (used by `canvas.toDataURL("image/png")`).

use crate::RgbaImage;
use ferrum_net::deflate::{compress_zlib, decompress_zlib};

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage, String> {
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
    let mut idat = Vec::new();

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
            b"IDAT" => {
                idat.extend_from_slice(chunk_data);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as u64).saturating_mul(height as u64) > 32_000_000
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
    let raw = decompress_zlib(&idat)?;

    let mut img = RgbaImage::new(width, height);

    if interlace == 0 {
        let row_bytes = (width as usize * bits_per_pixel + 7) / 8;
        let expected = (row_bytes + 1) * (height as usize);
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
                &palette,
                &trns,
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
                    &palette,
                    &trns,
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
}
