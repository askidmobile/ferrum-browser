//! Scratch-built GIF87a / GIF89a variable-width LZW image decoder.

use crate::RgbaImage;

pub fn decode_gif(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return Err(String::from("Invalid GIF signature"));
    }

    let screen_w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let screen_h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    if screen_w == 0
        || screen_h == 0
        || screen_w > 8192
        || screen_h > 8192
        || (screen_w as u64).saturating_mul(screen_h as u64) > 32_000_000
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

    let mut transparent_idx: Option<u8> = None;
    let mut img = RgbaImage::new(screen_w, screen_h);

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
                if label == 0xF9 && pos + 6 <= bytes.len() && bytes[pos] == 4 {
                    // Graphic Control Extension
                    let gce_packed = bytes[pos + 1];
                    let trans = bytes[pos + 4];
                    if (gce_packed & 0x01) != 0 {
                        transparent_idx = Some(trans);
                    }
                }
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = (pos + sub_len).min(bytes.len());
                }
            }
            0x2C => {
                // Image Descriptor (decode first frame)
                if pos + 9 > bytes.len() {
                    return Err(String::from("Truncated GIF Image Descriptor"));
                }
                let left = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                let top = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
                let fw = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
                let fh = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]) as usize;
                if fw == 0 || fh == 0 || fw > 8192 || fh > 8192 || fw.saturating_mul(fh) > 32_000_000 {
                    return Err(String::from("Invalid GIF frame dimensions"));
                }
                let ipacked = bytes[pos + 8];
                pos += 9;

                let has_lct = (ipacked & 0x80) != 0;
                let interlaced = (ipacked & 0x40) != 0;
                let lct_size = 1usize << ((ipacked & 0x07) + 1);

                let mut local_palette = Vec::new();
                if has_lct {
                    if pos + lct_size * 3 > bytes.len() {
                        return Err(String::from("Truncated GIF Local Color Table"));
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
                    return Err(String::from("Missing GIF LZW min code size"));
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

                let indices = lzw_decompress(&lzw_stream, min_code_size, fw * fh)?;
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
                    let dst_y = top + dst_rel_y;
                    if dst_y >= screen_h as usize {
                        continue;
                    }
                    for x in 0..fw {
                        let dst_x = left + x;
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
                        img.data[o..o + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                    }
                }
                break;
            }
            _ => break,
        }
    }

    Ok(img)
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

    let mut out = Vec::with_capacity(expected_len);
    let mut bit_pos = 0usize;
    let total_bits = data.len() * 8;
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

        out.extend_from_slice(&entry);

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
