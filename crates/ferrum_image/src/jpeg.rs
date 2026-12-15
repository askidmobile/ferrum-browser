//! Scratch-built pure-Rust JPEG Baseline (`SOF0`/`SOF1`) & Progressive (`SOF2`) DCT Decoder.

use crate::RgbaImage;
use std::f32::consts::PI;
use std::sync::OnceLock;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
    20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58,
    59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct HuffTable {
    built: bool,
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
            built: true,
            min_code,
            max_code,
            val_ptr,
            values,
        }
    }
}

/// ITU-T T.81 Annex K standard Huffman tables used by DHT-less JPEGs (e.g. MJPEG).
fn default_dc_table(idx: usize) -> HuffTable {
    if idx == 0 {
        HuffTable::build(
            &[0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
            vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        )
    } else {
        HuffTable::build(
            &[0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
            vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        )
    }
}

fn default_ac_table(idx: usize) -> HuffTable {
    if idx == 0 {
        HuffTable::build(
            &[0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d],
            vec![
                0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51,
                0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1,
                0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18,
                0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39,
                0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57,
                0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
                0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92,
                0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
                0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
                0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8,
                0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2,
                0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
            ],
        )
    } else {
        HuffTable::build(
            &[0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77],
            vec![
                0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07,
                0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09,
                0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25,
                0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38,
                0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
                0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74,
                0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
                0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
                0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba,
                0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6,
                0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2,
                0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
            ],
        )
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
            }
            return;
        }
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let mut p = self.pos + 1;
                while p < self.data.len() && self.data[p] == 0xFF {
                    p += 1;
                }
                if p >= self.data.len() {
                    self.pos = self.data.len();
                    break;
                }
                let m = self.data[p];
                if m == 0x00 {
                    // Stuffed 0xFF data byte in entropy stream; keep scanning for RSTn.
                    self.pos = p + 1;
                    continue;
                }
                self.pos = p + 1;
                if (0xD0..=0xD7).contains(&m) {
                    break;
                }
                // Non-RST marker (EOI, next SOS, DHT, etc.): preserve for the main loop.
                self.marker_hit = Some(m);
                break;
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
    let mut adobe_transform: Option<u8> = None;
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
        // Skip byte-stuffed 0xFF 0x00 left at the tail of an entropy scan, as well
        // as standalone SOI / RSTn / TEM markers.
        if marker == 0x00 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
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
            0xEE => {
                // Adobe APP14 color transform marker ("Adobe", 12 bytes)
                if seg.len() >= 12 && &seg[0..5] == b"Adobe" {
                    adobe_transform = Some(seg[11]);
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
                let precision = seg[0];
                if precision != 8 {
                    return Err(format!("Unsupported JPEG sample precision {precision}"));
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
                    || !matches!(ncomp, 1 | 3 | 4)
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

                for &ci in &scan_comps {
                    let td = components[ci].dc_table;
                    let ta = components[ci].ac_table;
                    if !dc_tables[td].built {
                        dc_tables[td] = default_dc_table(td);
                    }
                    if !ac_tables[ta].built {
                        ac_tables[ta] = default_ac_table(ta);
                    }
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
                    dequant[k] = (coeffs[k] as i64 * qtable[k] as i64) as f32;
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
    } else if components.len() == 3 {
        let is_rgb = adobe_transform == Some(0)
            || (adobe_transform.is_none()
                && components[0].id == b'R'
                && components[1].id == b'G'
                && components[2].id == b'B');
        let p0_pw = components[0].blocks_x * 8;
        let p1_pw = components[1].blocks_x * 8;
        let p2_pw = components[2].blocks_x * 8;

        for y in 0..height {
            let y0 = (y * components[0].v_samp) / max_v;
            let y1 = (y * components[1].v_samp) / max_v;
            let y2 = (y * components[2].v_samp) / max_v;
            for x in 0..width {
                let x0 = (x * components[0].h_samp) / max_h;
                let x1 = (x * components[1].h_samp) / max_h;
                let x2 = (x * components[2].h_samp) / max_h;

                let (r, g, b) = if is_rgb {
                    (
                        pixel_planes[0][y0 * p0_pw + x0],
                        pixel_planes[1][y1 * p1_pw + x1],
                        pixel_planes[2][y2 * p2_pw + x2],
                    )
                } else {
                    let yy = pixel_planes[0][y0 * p0_pw + x0] as f32;
                    let cb = pixel_planes[1][y1 * p1_pw + x1] as f32 - 128.0;
                    let cr = pixel_planes[2][y2 * p2_pw + x2] as f32 - 128.0;

                    (
                        (yy + 1.402 * cr).round().clamp(0.0, 255.0) as u8,
                        (yy - 0.344136 * cb - 0.714136 * cr).round().clamp(0.0, 255.0) as u8,
                        (yy + 1.772 * cb).round().clamp(0.0, 255.0) as u8,
                    )
                };

                let idx = (y * width + x) * 4;
                out.data[idx..idx + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    } else {
        // 4-component CMYK (Adobe transform=0 or absent) or YCCK (Adobe transform=2)
        let is_ycck = adobe_transform == Some(2);
        let p0_pw = components[0].blocks_x * 8;
        let p1_pw = components[1].blocks_x * 8;
        let p2_pw = components[2].blocks_x * 8;
        let p3_pw = components[3].blocks_x * 8;

        for y in 0..height {
            let y0 = (y * components[0].v_samp) / max_v;
            let y1 = (y * components[1].v_samp) / max_v;
            let y2 = (y * components[2].v_samp) / max_v;
            let y3 = (y * components[3].v_samp) / max_v;
            for x in 0..width {
                let x0 = (x * components[0].h_samp) / max_h;
                let x1 = (x * components[1].h_samp) / max_h;
                let x2 = (x * components[2].h_samp) / max_h;
                let x3 = (x * components[3].h_samp) / max_h;

                let (c_inv, m_inv, y_inv) = if is_ycck {
                    let yy = pixel_planes[0][y0 * p0_pw + x0] as f32;
                    let cb = pixel_planes[1][y1 * p1_pw + x1] as f32 - 128.0;
                    let cr = pixel_planes[2][y2 * p2_pw + x2] as f32 - 128.0;
                    (
                        (yy + 1.402 * cr).clamp(0.0, 255.0),
                        (yy - 0.344136 * cb - 0.714136 * cr).clamp(0.0, 255.0),
                        (yy + 1.772 * cb).clamp(0.0, 255.0),
                    )
                } else {
                    (
                        pixel_planes[0][y0 * p0_pw + x0] as f32,
                        pixel_planes[1][y1 * p1_pw + x1] as f32,
                        pixel_planes[2][y2 * p2_pw + x2] as f32,
                    )
                };
                let k_inv = pixel_planes[3][y3 * p3_pw + x3] as f32 / 255.0;
                let r = (c_inv * k_inv).round().clamp(0.0, 255.0) as u8;
                let g = (m_inv * k_inv).round().clamp(0.0, 255.0) as u8;
                let b = (y_inv * k_inv).round().clamp(0.0, 255.0) as u8;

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

    // Per ITU-T T.81 §A.2.2–§A.2.3: scans with `Ns > 1` are interleaved (MCUs of
    // Hi×Vi blocks per component); scans with `Ns == 1` are non-interleaved (1 block
    // per MCU in raster order), for BOTH baseline/sequential and progressive JPEGs.
    if scan_comps.len() > 1 {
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
                                        let v = bs.receive_extend(s_ac)?;
                                        if k < 64 {
                                            block[ZIGZAG[k]] = v;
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
        // Non-interleaved single-component scan (baseline/sequential or progressive)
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
                            let v = bs.receive_extend(s_ac)?;
                            if k < 64 {
                                block[ZIGZAG[k]] = v;
                            }
                            k += 1;
                        }
                    }
                } else if ss == 0 {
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
                            let v = bs.receive_extend(s_ac)?;
                            if k <= se && k < 64 {
                                block[ZIGZAG[k]] = v << al;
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

fn idct_cos_table() -> &'static [[f32; 8]; 8] {
    static TABLE: OnceLock<[[f32; 8]; 8]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut cos_tab = [[0.0f32; 8]; 8];
        for (x, row) in cos_tab.iter_mut().enumerate() {
            for (u, cell) in row.iter_mut().enumerate() {
                let cu = if u == 0 { 1.0 / 2.0f32.sqrt() } else { 1.0 };
                *cell = cu * (((2 * x + 1) * u) as f32 * PI / 16.0).cos();
            }
        }
        cos_tab
    })
}

fn idct_8x8(coeffs: &[f32; 64]) -> [u8; 64] {
    let mut tmp = [0.0f32; 64];
    let cos_tab = idct_cos_table();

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

#[cfg(test)]
mod tests {
    use super::*;

    struct BitWriter {
        out: Vec<u8>,
        buf: u32,
        bits: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                buf: 0,
                bits: 0,
            }
        }

        fn write_bits(&mut self, val: u32, len: u8) {
            for i in (0..len).rev() {
                self.buf = (self.buf << 1) | ((val >> i) & 1);
                self.bits += 1;
                if self.bits == 8 {
                    let b = self.buf as u8;
                    self.out.push(b);
                    if b == 0xFF {
                        self.out.push(0x00);
                    }
                    self.buf = 0;
                    self.bits = 0;
                }
            }
        }

        fn write_huff(&mut self, table: &HuffTable, sym: u8) {
            for bits in 1..=16 {
                if table.max_code[bits] < table.min_code[bits] {
                    continue;
                }
                let count = (table.max_code[bits] - table.min_code[bits] + 1) as usize;
                let start = table.val_ptr[bits];
                for k in 0..count {
                    if table.values[start + k] == sym {
                        let code = (table.min_code[bits] + k as i32) as u32;
                        self.write_bits(code, bits as u8);
                        return;
                    }
                }
            }
            panic!("symbol {sym:#x} missing from Huffman table");
        }

        fn write_dc_diff(&mut self, table: &HuffTable, diff: i32) {
            if diff == 0 {
                self.write_huff(table, 0);
                return;
            }
            let mag = diff.unsigned_abs();
            let len = (32 - mag.leading_zeros()) as u8;
            self.write_huff(table, len);
            let bits = if diff > 0 {
                mag
            } else {
                ((1u32 << len) - 1) - mag
            };
            self.write_bits(bits, len);
        }

        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                let pad = 8 - self.bits;
                self.write_bits((1u32 << pad) - 1, pad);
            }
            self.out
        }
    }

    fn push_seg(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
        out.push(0xFF);
        out.push(marker);
        let len = (payload.len() + 2) as u16;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(payload);
    }

    fn push_dqt_q8(out: &mut Vec<u8>, id: u8) {
        // qtable[k] = 8 means DC coefficient maps 1:1 to spatial intensity offset from 128
        let mut payload = vec![id];
        payload.extend_from_slice(&[8u8; 64]);
        push_seg(out, 0xDB, &payload);
    }

    fn push_sof(out: &mut Vec<u8>, marker: u8, w: u16, h: u16, comps: &[(u8, u8, u8)]) {
        let mut payload = vec![8u8]; // 8-bit precision
        payload.extend_from_slice(&h.to_be_bytes());
        payload.extend_from_slice(&w.to_be_bytes());
        payload.push(comps.len() as u8);
        for &(id, hv, q) in comps {
            payload.extend_from_slice(&[id, hv, q]);
        }
        push_seg(out, marker, &payload);
    }

    fn push_sos(out: &mut Vec<u8>, comps: &[(u8, u8)], ss: u8, se: u8, ahal: u8) {
        let mut payload = vec![comps.len() as u8];
        for &(cid, tdta) in comps {
            payload.extend_from_slice(&[cid, tdta]);
        }
        payload.extend_from_slice(&[ss, se, ahal]);
        push_seg(out, 0xDA, &payload);
    }

    #[test]
    fn non_interleaved_baseline_and_dht_less_jpeg_decode_all_scans() {
        let dc0 = default_dc_table(0);
        let ac0 = default_ac_table(0);
        // 8x8 non-interleaved SOF0 (3 separate 1-component SOS scans, NO DHT -> tests Annex K fallback too!)
        // Y = 76 (diff = -52), Cb = 85 (diff = -43), Cr = 255 (diff = +127) => bright red!
        let mut jpg = vec![0xFF, 0xD8];
        push_dqt_q8(&mut jpg, 0);
        push_sof(&mut jpg, 0xC0, 8, 8, &[(1, 0x11, 0), (2, 0x11, 0), (3, 0x11, 0)]);
        for (cid, diff) in [(1u8, -52i32), (2, -43), (3, 127)] {
            push_sos(&mut jpg, &[(cid, 0x00)], 0, 63, 0x00);
            let mut bw = BitWriter::new();
            bw.write_dc_diff(&dc0, diff);
            bw.write_huff(&ac0, 0x00); // EOB
            jpg.extend_from_slice(&bw.finish());
        }
        jpg.extend_from_slice(&[0xFF, 0xD9]);

        let img = decode_jpeg(&jpg).expect("decode non-interleaved DHT-less baseline JPEG");
        assert_eq!((img.width, img.height), (8, 8));
        let px = img.get_pixel(4, 4);
        assert!(
            px[0] > 240 && px[1] < 20 && px[2] < 20 && px[3] == 255,
            "expected vivid red from all 3 non-interleaved scans, got {px:?}"
        );
    }

    #[test]
    fn progressive_jpeg_handles_trailing_stuffed_zero_marker_between_scans() {
        let dc0 = default_dc_table(0);
        let ac0 = default_ac_table(0);
        // 8x8 grayscale progressive JPEG (SOF2):
        // Target DC = +101 (=> pixel = 128 + 101 = 229).
        // Scan 1 (ah=0, al=1): sends DC >> 1 = 50 (=> block[0] = 100), followed by stuffed 0xFF 0x00!
        // Scan 2 (ah=1, al=0): refinement bit = 1 (=> block[0] = 101 -> pixel 229).
        // Scan 3 (ss=1, se=63): EOB.
        let mut jpg = vec![0xFF, 0xD8];
        push_dqt_q8(&mut jpg, 0);
        push_sof(&mut jpg, 0xC2, 8, 8, &[(1, 0x11, 0)]);

        push_sos(&mut jpg, &[(1, 0x00)], 0, 0, 0x01);
        let mut bw1 = BitWriter::new();
        bw1.write_dc_diff(&dc0, 50);
        jpg.extend_from_slice(&bw1.finish());
        // Trailing byte-stuffed 0xFF 0x00 right before the next SOS marker!
        jpg.extend_from_slice(&[0xFF, 0x00]);

        push_sos(&mut jpg, &[(1, 0x00)], 0, 0, 0x10);
        let mut bw2 = BitWriter::new();
        bw2.write_bits(1, 1);
        jpg.extend_from_slice(&bw2.finish());

        push_sos(&mut jpg, &[(1, 0x00)], 1, 63, 0x00);
        let mut bw3 = BitWriter::new();
        bw3.write_huff(&ac0, 0x00);
        jpg.extend_from_slice(&bw3.finish());

        jpg.extend_from_slice(&[0xFF, 0xD9]);

        let img = decode_jpeg(&jpg).expect("decode progressive JPEG with stuffed 0xFF 0x00");
        assert_eq!(img.get_pixel(3, 3), [229, 229, 229, 255]);
    }

    #[test]
    fn cmyk_rgb_app14_and_restart_markers_decode_cleanly() {
        let dc0 = default_dc_table(0);
        let ac0 = default_ac_table(0);

        // 1. 4-component Adobe CMYK (APP14 transform=0): C_inv=255, M_inv=0, Y_inv=0, K_inv=255 => pure Red
        let mut cmyk = vec![0xFF, 0xD8];
        push_seg(
            &mut cmyk,
            0xEE,
            &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 0],
        );
        push_dqt_q8(&mut cmyk, 0);
        push_sof(
            &mut cmyk,
            0xC0,
            8,
            8,
            &[(1, 0x11, 0), (2, 0x11, 0), (3, 0x11, 0), (4, 0x11, 0)],
        );
        push_sos(
            &mut cmyk,
            &[(1, 0x00), (2, 0x00), (3, 0x00), (4, 0x00)],
            0,
            63,
            0x00,
        );
        let mut bw = BitWriter::new();
        for diff in [127i32, -128, -128, 127] {
            bw.write_dc_diff(&dc0, diff);
            bw.write_huff(&ac0, 0x00);
        }
        cmyk.extend_from_slice(&bw.finish());
        cmyk.extend_from_slice(&[0xFF, 0xD9]);
        let img = decode_jpeg(&cmyk).expect("decode Adobe CMYK JPEG");
        assert_eq!(img.get_pixel(2, 2), [255, 0, 0, 255]);

        // 2. 16x8 grayscale with DRI=1 and RST0 between MCU 0 (dark=28) and MCU 1 (bright=228)
        let mut dri = vec![0xFF, 0xD8];
        push_dqt_q8(&mut dri, 0);
        push_seg(&mut dri, 0xDD, &1u16.to_be_bytes());
        push_sof(&mut dri, 0xC0, 16, 8, &[(1, 0x11, 0)]);
        push_sos(&mut dri, &[(1, 0x00)], 0, 63, 0x00);
        let mut mcu0 = BitWriter::new();
        mcu0.write_dc_diff(&dc0, -100); // 128 - 100 = 28
        mcu0.write_huff(&ac0, 0x00);
        dri.extend_from_slice(&mcu0.finish());
        dri.extend_from_slice(&[0xFF, 0xD0]); // RST0 resets prev_dc to 0!
        let mut mcu1 = BitWriter::new();
        mcu1.write_dc_diff(&dc0, 100); // 128 + 100 = 228
        mcu1.write_huff(&ac0, 0x00);
        dri.extend_from_slice(&mcu1.finish());
        dri.extend_from_slice(&[0xFF, 0xD9]);

        let img2 = decode_jpeg(&dri).expect("decode DRI/RST0 JPEG");
        assert_eq!(img2.get_pixel(2, 2), [28, 28, 28, 255]);
        assert_eq!(img2.get_pixel(12, 2), [228, 228, 228, 255]);
    }
}
