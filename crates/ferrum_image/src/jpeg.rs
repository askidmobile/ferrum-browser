//! Scratch-built pure-Rust JPEG Baseline (`SOF0`/`SOF1`) & Progressive (`SOF2`) DCT Decoder.

use crate::RgbaImage;
use std::f32::consts::PI;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
    20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58,
    59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct HuffTable {
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    values: Vec<u8>,
}

impl HuffTable {
    fn build(counts: &[u8; 16], values: Vec<u8>) -> Self {
        let mut min_code = [0i32; 17];
        let mut max_code = [-1i32; 17];
        let mut val_ptr = [0usize; 17];
        let mut code = 0i32;
        let mut k = 0usize;

        for bits in 1..=16 {
            let count = counts[bits - 1] as usize;
            if count > 0 {
                val_ptr[bits] = k;
                min_code[bits] = code;
                code += count as i32;
                max_code[bits] = code - 1;
                k += count;
            }
            code <<= 1;
        }

        Self {
            min_code,
            max_code,
            val_ptr,
            values,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Component {
    id: u8,
    h_samp: usize,
    v_samp: usize,
    quant_id: usize,
    dc_table: usize,
    ac_table: usize,
    blocks_x: usize,
    blocks_y: usize,
}

struct JpegBitStream<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_count: u8,
    marker_hit: Option<u8>,
}

impl<'a> JpegBitStream<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            bit_buf: 0,
            bit_count: 0,
            marker_hit: None,
        }
    }

    fn next_entropy_byte(&mut self) -> Option<u8> {
        if self.marker_hit.is_some() || self.pos >= self.data.len() {
            return None;
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            while self.pos < self.data.len() && self.data[self.pos] == 0xFF {
                self.pos += 1;
            }
            if self.pos >= self.data.len() {
                return None;
            }
            let next = self.data[self.pos];
            self.pos += 1;
            if next == 0x00 {
                return Some(0xFF);
            }
            self.marker_hit = Some(next);
            return None;
        }
        Some(b)
    }

    fn read_bit(&mut self) -> Result<u32, String> {
        if self.bit_count == 0 {
            if let Some(b) = self.next_entropy_byte() {
                self.bit_buf = b as u32;
                self.bit_count = 8;
            } else {
                return Ok(0);
            }
        }
        self.bit_count -= 1;
        Ok((self.bit_buf >> self.bit_count) & 1)
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, String> {
        let mut val = 0u32;
        for _ in 0..count {
            val = (val << 1) | self.read_bit()?;
        }
        Ok(val)
    }

    fn receive_extend(&mut self, len: u8) -> Result<i32, String> {
        if len == 0 {
            return Ok(0);
        }
        let v = self.read_bits(len)? as i32;
        let vt = 1i32 << (len - 1);
        if v < vt {
            Ok(v + ((-1i32) << len) + 1)
        } else {
            Ok(v)
        }
    }

    fn decode_huff(&mut self, table: &HuffTable) -> Result<u8, String> {
        let mut code = 0i32;
        for bits in 1..=16 {
            code = (code << 1) | (self.read_bit()? as i32);
            if code <= table.max_code[bits] {
                let idx = table.val_ptr[bits] + (code - table.min_code[bits]) as usize;
                return table
                    .values
                    .get(idx)
                    .copied()
                    .ok_or_else(|| String::from("JPEG Huffman value index out of range"));
            }
        }
        Err(String::from("Invalid JPEG Huffman code"))
    }

    fn reset_for_restart(&mut self) {
        self.bit_buf = 0;
        self.bit_count = 0;
        if let Some(m) = self.marker_hit {
            if (0xD0..=0xD7).contains(&m) {
                self.marker_hit = None;
                return;
            }
        }
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                    break;
                }
            }
            self.pos += 1;
        }
    }
}

pub fn decode_jpeg(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(String::from("Invalid JPEG SOI marker"));
    }

    let mut pos = 2usize;
    let mut quant_tables = [[1i32; 64]; 4];
    let mut dc_tables: [HuffTable; 4] = Default::default();
    let mut ac_tables: [HuffTable; 4] = Default::default();
    let mut width = 0usize;
    let mut height = 0usize;
    let mut progressive = false;
    let mut components: Vec<Component> = Vec::new();
    let mut max_h = 1usize;
    let mut max_v = 1usize;
    let mut restart_interval = 0usize;
    let mut coeff_planes: Vec<Vec<[i32; 64]>> = Vec::new();

    while pos + 1 < bytes.len() {
        if bytes[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        if marker == 0xD9 {
            break; // EOI
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                // DQT
                let mut sp = 0;
                while sp < seg.len() {
                    let pq = seg[sp] >> 4;
                    let tq = (seg[sp] & 0x0F) as usize;
                    sp += 1;
                    if tq >= 4 {
                        return Err(String::from("Invalid JPEG quantization table id"));
                    }
                    if pq == 0 {
                        if sp + 64 > seg.len() {
                            break;
                        }
                        for i in 0..64 {
                            quant_tables[tq][ZIGZAG[i]] = seg[sp + i] as i32;
                        }
                        sp += 64;
                    } else {
                        if sp + 128 > seg.len() {
                            break;
                        }
                        for i in 0..64 {
                            quant_tables[tq][ZIGZAG[i]] =
                                u16::from_be_bytes([seg[sp + i * 2], seg[sp + i * 2 + 1]]) as i32;
                        }
                        sp += 128;
                    }
                }
            }
            0xC4 => {
                // DHT
                let mut sp = 0;
                while sp + 17 <= seg.len() {
                    let tc = seg[sp] >> 4;
                    let th = (seg[sp] & 0x0F) as usize;
                    sp += 1;
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[sp..sp + 16]);
                    sp += 16;
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    if sp + total > seg.len() || th >= 4 {
                        break;
                    }
                    let vals = seg[sp..sp + total].to_vec();
                    sp += total;
                    let table = HuffTable::build(&counts, vals);
                    if tc == 0 {
                        dc_tables[th] = table;
                    } else {
                        ac_tables[th] = table;
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xC0 | 0xC1 | 0xC2 => {
                if seg.len() < 6 {
                    return Err(String::from("Truncated JPEG SOF"));
                }
                progressive = marker == 0xC2;
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                let ncomp = seg[5] as usize;
                if width == 0
                    || height == 0
                    || width > 8192
                    || height > 8192
                    || (width as u64).saturating_mul(height as u64) > 32_000_000
                    || (ncomp != 1 && ncomp != 3)
                    || seg.len() < 6 + ncomp * 3
                {
                    return Err(format!("Unsupported JPEG frame {width}x{height} components={ncomp}"));
                }
                components.clear();
                max_h = 1;
                max_v = 1;
                for i in 0..ncomp {
                    let base = 6 + i * 3;
                    let id = seg[base];
                    let h = ((seg[base + 1] >> 4) as usize).clamp(1, 4);
                    let v = ((seg[base + 1] & 0x0F) as usize).clamp(1, 4);
                    let q = (seg[base + 2] & 0x0F) as usize;
                    max_h = max_h.max(h);
                    max_v = max_v.max(v);
                    components.push(Component {
                        id,
                        h_samp: h,
                        v_samp: v,
                        quant_id: q.min(3),
                        ..Default::default()
                    });
                }
                let mcu_w = max_h * 8;
                let mcu_h = max_v * 8;
                let mcus_x = (width + mcu_w - 1) / mcu_w;
                let mcus_y = (height + mcu_h - 1) / mcu_h;
                coeff_planes.clear();
                for c in &mut components {
                    c.blocks_x = mcus_x * c.h_samp;
                    c.blocks_y = mcus_y * c.v_samp;
                    coeff_planes.push(vec![[0i32; 64]; c.blocks_x * c.blocks_y]);
                }
            }
            0xDA => {
                // SOS
                if components.is_empty() || seg.is_empty() {
                    return Err(String::from("JPEG SOS before SOF"));
                }
                let ns = seg[0] as usize;
                if seg.len() < 1 + ns * 2 + 3 {
                    return Err(String::from("Truncated JPEG SOS"));
                }
                let mut scan_comps = Vec::with_capacity(ns);
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let td = (seg[2 + i * 2] >> 4) as usize;
                    let ta = (seg[2 + i * 2] & 0x0F) as usize;
                    if let Some(cidx) = components.iter().position(|c| c.id == cid) {
                        components[cidx].dc_table = td.min(3);
                        components[cidx].ac_table = ta.min(3);
                        scan_comps.push(cidx);
                    }
                }
                let meta_off = 1 + ns * 2;
                let ss = seg[meta_off] as usize;
                let se = seg[meta_off + 1] as usize;
                let ah = seg[meta_off + 2] >> 4;
                let al = seg[meta_off + 2] & 0x0F;
                if scan_comps.is_empty() || ss > se || se >= 64 || ah >= 16 || al >= 16 {
                    return Err(String::from("Invalid JPEG SOS spectral/approximation parameters"));
                }

                let mut bs = JpegBitStream::new(bytes, pos);
                decode_scan(
                    &mut bs,
                    &components,
                    &scan_comps,
                    &dc_tables,
                    &ac_tables,
                    &mut coeff_planes,
                    width,
                    height,
                    max_h,
                    max_v,
                    restart_interval,
                    progressive,
                    ss,
                    se,
                    ah,
                    al,
                )?;
                pos = bs.pos.saturating_sub(if bs.marker_hit.is_some() { 2 } else { 0 });
                if !progressive {
                    break;
                }
            }
            _ => {}
        }
    }

    if width == 0 || height == 0 || components.is_empty() {
        return Err(String::from("JPEG contained no image frame"));
    }

    // Perform dequantization + 2D IDCT for each component plane
    let mut pixel_planes: Vec<Vec<u8>> = Vec::with_capacity(components.len());
    for (ci, comp) in components.iter().enumerate() {
        let pw = comp.blocks_x * 8;
        let ph = comp.blocks_y * 8;
        let mut plane = vec![0u8; pw * ph];
        let qtable = &quant_tables[comp.quant_id];
        for by in 0..comp.blocks_y {
            for bx in 0..comp.blocks_x {
                let coeffs = &coeff_planes[ci][by * comp.blocks_x + bx];
                let mut dequant = [0.0f32; 64];
                for k in 0..64 {
                    dequant[k] = (coeffs[k] * qtable[k]) as f32;
                }
                let spatial = idct_8x8(&dequant);
                for y in 0..8 {
                    let row_off = (by * 8 + y) * pw + bx * 8;
                    for x in 0..8 {
                        plane[row_off + x] = spatial[y * 8 + x];
                    }
                }
            }
        }
        pixel_planes.push(plane);
    }

    let mut out = RgbaImage::new(width as u32, height as u32);
    if components.len() == 1 {
        let pw = components[0].blocks_x * 8;
        for y in 0..height {
            for x in 0..width {
                let g = pixel_planes[0][y * pw + x];
                let idx = (y * width + x) * 4;
                out.data[idx..idx + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
    } else {
        let y_pw = components[0].blocks_x * 8;
        let cb_pw = components[1].blocks_x * 8;
        let cr_pw = components[2].blocks_x * 8;

        for y in 0..height {
            let y0 = (y * components[0].v_samp) / max_v;
            let y1 = (y * components[1].v_samp) / max_v;
            let y2 = (y * components[2].v_samp) / max_v;
            for x in 0..width {
                let x0 = (x * components[0].h_samp) / max_h;
                let x1 = (x * components[1].h_samp) / max_h;
                let x2 = (x * components[2].h_samp) / max_h;

                let yy = pixel_planes[0][y0 * y_pw + x0] as f32;
                let cb = pixel_planes[1][y1 * cb_pw + x1] as f32 - 128.0;
                let cr = pixel_planes[2][y2 * cr_pw + x2] as f32 - 128.0;

                let r = (yy + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
                let g = (yy - 0.344136 * cb - 0.714136 * cr).round().clamp(0.0, 255.0) as u8;
                let b = (yy + 1.772 * cb).round().clamp(0.0, 255.0) as u8;

                let idx = (y * width + x) * 4;
                out.data[idx..idx + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn decode_scan(
    bs: &mut JpegBitStream<'_>,
    components: &[Component],
    scan_comps: &[usize],
    dc_tables: &[HuffTable; 4],
    ac_tables: &[HuffTable; 4],
    coeff_planes: &mut [Vec<[i32; 64]>],
    width: usize,
    height: usize,
    max_h: usize,
    max_v: usize,
    restart_interval: usize,
    progressive: bool,
    ss: usize,
    se: usize,
    ah: u8,
    al: u8,
) -> Result<(), String> {
    let mut prev_dc = [0i32; 4];
    let mut eob_run = 0usize;
    let mut mcu_counter = 0usize;

    if !progressive || (ss == 0 && se == 0 && scan_comps.len() > 1) {
        let mcu_w = max_h * 8;
        let mcu_h = max_v * 8;
        let mcus_x = (width + mcu_w - 1) / mcu_w;
        let mcus_y = (height + mcu_h - 1) / mcu_h;

        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                if restart_interval > 0 && mcu_counter > 0 && mcu_counter % restart_interval == 0 {
                    bs.reset_for_restart();
                    prev_dc = [0; 4];
                }
                mcu_counter += 1;

                for &ci in scan_comps {
                    let comp = &components[ci];
                    for vy in 0..comp.v_samp {
                        for hx in 0..comp.h_samp {
                            let bx = mx * comp.h_samp + hx;
                            let by = my * comp.v_samp + vy;
                            let block = &mut coeff_planes[ci][by * comp.blocks_x + bx];

                            if !progressive {
                                let s = bs.decode_huff(&dc_tables[comp.dc_table])?;
                                let diff = bs.receive_extend(s)?;
                                prev_dc[ci] += diff;
                                block[0] = prev_dc[ci];

                                let mut k = 1usize;
                                while k < 64 {
                                    let rs = bs.decode_huff(&ac_tables[comp.ac_table])?;
                                    let r = (rs >> 4) as usize;
                                    let s_ac = rs & 0x0F;
                                    if s_ac == 0 {
                                        if r == 15 {
                                            k += 16;
                                        } else {
                                            break;
                                        }
                                    } else {
                                        k += r;
                                        if k < 64 {
                                            block[ZIGZAG[k]] = bs.receive_extend(s_ac)?;
                                        }
                                        k += 1;
                                    }
                                }
                            } else if ah == 0 {
                                let s = bs.decode_huff(&dc_tables[comp.dc_table])?;
                                let diff = bs.receive_extend(s)?;
                                prev_dc[ci] += diff;
                                block[0] = prev_dc[ci] << al;
                            } else if bs.read_bit()? != 0 {
                                block[0] |= 1 << al;
                            }
                        }
                    }
                }
            }
        }
    } else {
        // Non-interleaved single-component progressive DC or AC scan
        let ci = scan_comps[0];
        let comp = &components[ci];
        let blocks_w = (width * comp.h_samp + max_h * 8 - 1) / (max_h * 8);
        let blocks_h = (height * comp.v_samp + max_v * 8 - 1) / (max_v * 8);

        for by in 0..blocks_h {
            for bx in 0..blocks_w {
                if restart_interval > 0 && mcu_counter > 0 && mcu_counter % restart_interval == 0 {
                    bs.reset_for_restart();
                    prev_dc = [0; 4];
                    eob_run = 0;
                }
                mcu_counter += 1;
                let block = &mut coeff_planes[ci][by * comp.blocks_x + bx];

                if ss == 0 {
                    if ah == 0 {
                        let s = bs.decode_huff(&dc_tables[comp.dc_table])?;
                        let diff = bs.receive_extend(s)?;
                        prev_dc[ci] += diff;
                        block[0] = prev_dc[ci] << al;
                    } else if bs.read_bit()? != 0 {
                        block[0] |= 1 << al;
                    }
                } else if ah == 0 {
                    if eob_run > 0 {
                        eob_run -= 1;
                        continue;
                    }
                    let mut k = ss;
                    while k <= se && k < 64 {
                        let rs = bs.decode_huff(&ac_tables[comp.ac_table])?;
                        let r = (rs >> 4) as usize;
                        let s_ac = rs & 0x0F;
                        if s_ac == 0 {
                            if r == 15 {
                                k += 16;
                            } else {
                                eob_run = (1usize << r) + (bs.read_bits(r as u8)? as usize) - 1;
                                break;
                            }
                        } else {
                            k += r;
                            if k <= se && k < 64 {
                                block[ZIGZAG[k]] = bs.receive_extend(s_ac)? << al;
                            }
                            k += 1;
                        }
                    }
                } else {
                    // Progressive AC successive approximation refinement
                    let p1 = 1i32 << al;
                    let m1 = (-1i32) << al;
                    let mut k = ss;
                    if eob_run == 0 {
                        while k <= se && k < 64 {
                            let rs = bs.decode_huff(&ac_tables[comp.ac_table])?;
                            let mut r = (rs >> 4) as i32;
                            let s_ac = rs & 0x0F;
                            let mut new_coeff = 0i32;
                            if s_ac != 0 {
                                new_coeff = if bs.read_bit()? != 0 { p1 } else { m1 };
                            } else if r != 15 {
                                eob_run = (1usize << r) + (bs.read_bits(r as u8)? as usize);
                                break;
                            }
                            while k <= se && k < 64 {
                                let z = ZIGZAG[k];
                                if block[z] != 0 {
                                    if bs.read_bit()? != 0 {
                                        block[z] += if block[z] > 0 { p1 } else { m1 };
                                    }
                                } else {
                                    if r == 0 {
                                        break;
                                    }
                                    r -= 1;
                                }
                                k += 1;
                            }
                            if new_coeff != 0 && k <= se && k < 64 {
                                block[ZIGZAG[k]] = new_coeff;
                            }
                            k += 1;
                        }
                    }
                    if eob_run > 0 {
                        while k <= se && k < 64 {
                            let z = ZIGZAG[k];
                            if block[z] != 0 && bs.read_bit()? != 0 {
                                block[z] += if block[z] > 0 { p1 } else { m1 };
                            }
                            k += 1;
                        }
                        eob_run -= 1;
                    }
                }
            }
        }
    }

    Ok(())
}

fn idct_8x8(coeffs: &[f32; 64]) -> [u8; 64] {
    let mut tmp = [0.0f32; 64];
    let mut cos_tab = [[0.0f32; 8]; 8];
    for x in 0..8 {
        for u in 0..8 {
            let cu = if u == 0 { 1.0 / 2.0f32.sqrt() } else { 1.0 };
            cos_tab[x][u] = cu * (((2 * x + 1) * u) as f32 * PI / 16.0).cos();
        }
    }

    // 1D IDCT along rows
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for u in 0..8 {
                sum += coeffs[y * 8 + u] * cos_tab[x][u];
            }
            tmp[y * 8 + x] = sum * 0.5;
        }
    }

    // 1D IDCT along columns + level shift (+128)
    let mut out = [0u8; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for v in 0..8 {
                sum += tmp[v * 8 + x] * cos_tab[y][v];
            }
            let val = (sum * 0.5 + 128.0).round().clamp(0.0, 255.0) as u8;
            out[y * 8 + x] = val;
        }
    }
    out
}
