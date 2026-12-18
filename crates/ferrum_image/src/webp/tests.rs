use super::*;
use super::vp8_tables::*;

// --- Minimal RIFF / VP8L / VP8 test encoders (test-only helpers) ---

fn make_riff_webp(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WEBP");
    for (fourcc, data) in chunks {
        body.extend_from_slice(*fourcc);
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(data);
        if (data.len() & 1) == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

struct BitWriter {
    bytes: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            buf: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, val: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.buf |= ((val as u64) & ((1u64 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xFF) as u8);
        }
        self.bytes
    }

    fn write_simple_huffman_1(&mut self, sym: u16) {
        self.write_bits(1, 1); // is_simple = 1
        self.write_bits(0, 1); // num_symbols - 1 = 0 (1 symbol)
        if sym <= 1 {
            self.write_bits(0, 1); // 1-bit symbol
            self.write_bits(sym as u32, 1);
        } else {
            self.write_bits(1, 1); // 8-bit symbol
            self.write_bits(sym as u32, 8);
        }
    }

    fn write_simple_huffman_2(&mut self, sym0: u16, sym1: u16) {
        self.write_bits(1, 1); // is_simple = 1
        self.write_bits(1, 1); // num_symbols - 1 = 1 (2 symbols)
        if sym0 <= 1 {
            self.write_bits(0, 1);
            self.write_bits(sym0 as u32, 1);
        } else {
            self.write_bits(1, 1);
            self.write_bits(sym0 as u32, 8);
        }
        self.write_bits(sym1 as u32, 8);
    }

    /// Writes a normal canonical Huffman tree where `symbols` (2, 4, or 8 distinct symbols)
    /// all share a uniform code length `bits` (`1`, `2`, or `3`), using code-length repeat codes.
    fn write_normal_uniform_huffman(&mut self, symbols: &[(u16, u8)]) {
        // Assign uniform length `len` to every listed symbol (sorted by symbol index).
        let mut sorted = symbols.to_vec();
        sorted.sort_by_key(|&(s, _)| s);
        let max_sym = sorted.last().map_or(0, |&(s, _)| s as usize);
        let len = sorted[0].1;

        self.write_bits(0, 1); // is_simple = 0 (normal)
        // Use 3 code-length symbols: 17 (repeat 0, 3..10), 18 (repeat 0, 11..138), 0 (zero len),
        // and `len` itself. Order prefix: [17, 18, 0, 1, 2, 3, 4, 5, 16, ...]
        let cl_count = (len as usize + 3).max(4);
        self.write_bits((cl_count - 4) as u32, 4);
        // Assign 2-bit uniform codes to the 4 cl symbols: 17->00, 18->01, 0->10, len->11.
        let mut cl_lens = [0u8; 19];
        cl_lens[17] = 2;
        cl_lens[18] = 2;
        cl_lens[0] = 2;
        cl_lens[len as usize] = 2;
        let order = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        for &idx in &order[..cl_count] {
            self.write_bits(cl_lens[idx] as u32, 3);
        }
        // Canonical order among {0, len, 17, 18} (all length 2):
        // sym 0 -> code 00 (rev 00), sym len -> code 01 (rev 10), sym 17 -> code 10 (rev 01), sym 18 -> code 11 (rev 11).
        let cl_code_0 = 0b00u32;
        let cl_code_len = 0b10u32;
        let cl_code_17 = 0b01u32;
        let cl_code_18 = 0b11u32;

        // Build command sequence up to max_sym + 1, then stop via use_max_symbol = 1.
        let mut cmds: Vec<(u32, u32, u32)> = Vec::new(); // (cl_rev_code, extra_bits, extra_val)
        let mut cur = 0usize;
        for &(sym, _) in &sorted {
            let mut gap = (sym as usize) - cur;
            while gap >= 11 {
                let take = gap.min(138);
                cmds.push((cl_code_18, 7, (take - 11) as u32));
                gap -= take;
            }
            while gap >= 3 {
                let take = gap.min(10);
                cmds.push((cl_code_17, 3, (take - 3) as u32));
                gap -= take;
            }
            while gap > 0 {
                cmds.push((cl_code_0, 0, 0));
                gap -= 1;
            }
            cmds.push((cl_code_len, 0, 0));
            cur = sym as usize + 1;
        }
        let max_cmd = cmds.len().max(2);
        self.write_bits(1, 1); // use_max_symbol = 1
        self.write_bits(3, 3); // length_nbits = 2 + 2*3 = 8 bits
        self.write_bits((max_cmd - 2) as u32, 8);
        for (code, ebits, eval) in cmds {
            self.write_bits(code, 2);
            if ebits > 0 {
                self.write_bits(eval, ebits);
            }
        }
        let _ = max_sym;
    }

    fn write_vp8l_header(&mut self, w: u32, h: u32, alpha: bool) {
        self.write_bits(0x2F, 8);
        self.write_bits(w - 1, 14);
        self.write_bits(h - 1, 14);
        self.write_bits(alpha as u32, 1);
        self.write_bits(0, 3); // version 0
    }
}

/// RFC 6386 Section 7.2 boolean arithmetic encoder (for generating valid VP8 keyframes in tests).
struct BoolEncoder {
    out: Vec<u8>,
    low: u32,
    range: u32,
    count: i32,
}

impl BoolEncoder {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            low: 0,
            range: 255,
            count: -24,
        }
    }

    fn write_bool(&mut self, prob: u8, bit: bool) {
        let split = 1 + (((self.range - 1) * (prob as u32)) >> 8);
        if bit {
            self.low += split;
            self.range -= split;
        } else {
            self.range = split;
        }
        let mut shift = 0i32;
        while self.range < 128 {
            self.range <<= 1;
            shift += 1;
        }
        self.count += shift;
        if self.count >= 0 {
            let offset = shift - self.count;
            if ((self.low << (offset - 1)) & 0x8000_0000) != 0 {
                let mut i = self.out.len();
                while i > 0 {
                    i -= 1;
                    if self.out[i] == 0xFF {
                        self.out[i] = 0;
                    } else {
                        self.out[i] += 1;
                        break;
                    }
                }
            }
            self.out.push(((self.low << offset) >> 24) as u8);
            self.low = (self.low << offset) & 0x00FF_FFFF;
            shift = self.count;
            self.count -= 8;
        }
        self.low <<= shift;
    }

    fn write_literal(&mut self, val: u32, bits: u8) {
        for i in (0..bits).rev() {
            self.write_bool(128, ((val >> i) & 1) != 0);
        }
    }

    fn write_tree(&mut self, tree: &[i8], probs: &[u8], target: i8) {
        fn find_path(tree: &[i8], node: i8, target: i8, path: &mut Vec<(usize, bool)>) -> bool {
            for bit in 0..2usize {
                let next = tree[node as usize + bit];
                path.push(((node as usize) >> 1, bit != 0));
                if next <= 0 {
                    if -next == target {
                        return true;
                    }
                } else if find_path(tree, next, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        let mut path = Vec::new();
        assert!(find_path(tree, 0, target, &mut path));
        for (prob_idx, bit) in path {
            self.write_bool(probs[prob_idx], bit);
        }
    }

    fn write_dc_only_block(&mut self, plane: usize, ctx: usize, dc_val: i32) {
        let p0 = &DEFAULT_COEFF_PROBS[plane][0][ctx];
        if dc_val == 0 {
            self.write_bool(p0[0], false); // EOB immediately
            return;
        }
        self.write_bool(p0[0], true); // not EOB
        self.write_bool(p0[1], true); // not 0
        let abs = dc_val.unsigned_abs() as i32;
        let next_ctx;
        if abs == 1 {
            self.write_bool(p0[2], false);
            next_ctx = 1;
        } else {
            self.write_bool(p0[2], true);
            next_ctx = 2;
            if abs <= 4 {
                self.write_bool(p0[3], false);
                if abs == 2 {
                    self.write_bool(p0[4], false);
                } else if abs == 3 {
                    self.write_bool(p0[4], true);
                    self.write_bool(p0[5], false);
                } else {
                    self.write_bool(p0[4], true);
                    self.write_bool(p0[5], true);
                }
            } else {
                // Encode via CAT1..CAT6
                self.write_bool(p0[3], true);
                let cat = if abs < 7 {
                    0
                } else if abs < 11 {
                    1
                } else if abs < 19 {
                    2
                } else if abs < 35 {
                    3
                } else if abs < 67 {
                    4
                } else {
                    5
                };
                match cat {
                    0 => {
                        self.write_bool(p0[6], false);
                        self.write_bool(p0[7], false);
                    }
                    1 => {
                        self.write_bool(p0[6], false);
                        self.write_bool(p0[7], true);
                    }
                    2 => {
                        self.write_bool(p0[6], true);
                        self.write_bool(p0[8], false);
                        self.write_bool(p0[9], false);
                    }
                    3 => {
                        self.write_bool(p0[6], true);
                        self.write_bool(p0[8], false);
                        self.write_bool(p0[9], true);
                    }
                    4 => {
                        self.write_bool(p0[6], true);
                        self.write_bool(p0[8], true);
                        self.write_bool(p0[10], false);
                    }
                    _ => {
                        self.write_bool(p0[6], true);
                        self.write_bool(p0[8], true);
                        self.write_bool(p0[10], true);
                    }
                }
                let extra = abs - DCT_CAT_BASE[cat];
                let num_bits = PROB_DCT_CAT[cat].iter().take_while(|&&p| p != 0).count();
                for i in 0..num_bits {
                    let bit = ((extra >> (num_bits - 1 - i)) & 1) != 0;
                    self.write_bool(PROB_DCT_CAT[cat][i], bit);
                }
            }
        }
        self.write_bool(128, dc_val < 0); // sign
        // EOB at coeff 1 (band 1, next_ctx).
        self.write_bool(DEFAULT_COEFF_PROBS[plane][1][next_ctx][0], false);
    }

    fn finish(mut self) -> Vec<u8> {
        for _ in 0..32 {
            self.write_bool(128, false);
        }
        self.out
    }
}

fn build_solid_vp8_keyframe(width: u16, height: u16, y2_dc: i32, u_dc: i32, v_dc: i32) -> Vec<u8> {
    let mb_w = (width as usize).div_ceil(16);
    let mb_h = (height as usize).div_ceil(16);

    let mut p0 = BoolEncoder::new();
    p0.write_bool(128, false); // color_space
    p0.write_bool(128, false); // clamping_type
    p0.write_bool(128, false); // segmentation_enabled = 0
    p0.write_bool(128, false); // simple_filter = 0
    p0.write_literal(0, 6); // loop_filter_level = 0
    p0.write_literal(0, 3); // sharpness = 0
    p0.write_bool(128, false); // lf_delta_enabled = 0
    p0.write_literal(0, 2); // log2_partitions = 0 (1 partition)
    p0.write_literal(0, 7); // y_ac_qi = 0 (DC_QLOOKUP[0] = 4, y2_dc_q = 8)
    for _ in 0..5 {
        p0.write_bool(128, false); // no quantizer deltas
    }
    p0.write_bool(128, false); // refresh_entropy_probs
    for t in 0..4 {
        for b in 0..8 {
            for c in 0..3 {
                for k in 0..11 {
                    p0.write_bool(COEFF_UPDATE_PROBS[t][b][c][k], false);
                }
            }
        }
    }
    p0.write_bool(128, false); // mb_no_skip_coeff = 0
    for _ in 0..(mb_w * mb_h) {
        p0.write_tree(&KF_YMODE_TREE, &KF_YMODE_PROBS, DC_PRED);
        p0.write_tree(&KF_UV_MODE_TREE, &KF_UV_MODE_PROBS, DC_PRED);
    }
    let part0 = p0.finish();

    let mut p1 = BoolEncoder::new();
    let mut above_y2 = vec![0usize; mb_w];
    let mut above_u = vec![0usize; mb_w * 2];
    let mut above_v = vec![0usize; mb_w * 2];
    for _mb_y in 0..mb_h {
        let mut left_y2 = 0usize;
        let mut left_u = [0usize; 2];
        let mut left_v = [0usize; 2];
        for mb_x in 0..mb_w {
            // Only first MB gets DC residual; subsequent MBs inherit via DC_PRED.
            let (dy, du, dv) = if mb_x == 0 && _mb_y == 0 {
                (y2_dc, u_dc, v_dc)
            } else {
                (0, 0, 0)
            };
            p1.write_dc_only_block(1, above_y2[mb_x] + left_y2, dy);
            let y2_nz = usize::from(dy != 0);
            above_y2[mb_x] = y2_nz;
            left_y2 = y2_nz;
            // 16 Y AC blocks (plane 0, coeff 1 -> immediate EOB at band 1, ctx 0)
            for _ in 0..16 {
                p1.write_bool(DEFAULT_COEFF_PROBS[0][1][0][0], false);
            }
            for sb_y in 0..2 {
                for sb_x in 0..2 {
                    let ctx = above_u[mb_x * 2 + sb_x] + left_u[sb_y];
                    p1.write_dc_only_block(2, ctx, du);
                    let nz = usize::from(du != 0);
                    above_u[mb_x * 2 + sb_x] = nz;
                    left_u[sb_y] = nz;
                }
            }
            for sb_y in 0..2 {
                for sb_x in 0..2 {
                    let ctx = above_v[mb_x * 2 + sb_x] + left_v[sb_y];
                    p1.write_dc_only_block(2, ctx, dv);
                    let nz = usize::from(dv != 0);
                    above_v[mb_x * 2 + sb_x] = nz;
                    left_v[sb_y] = nz;
                }
            }
        }
    }
    let part1 = p1.finish();

    let mut vp8 = Vec::with_capacity(10 + part0.len() + part1.len());
    let tag: u32 = ((part0.len() as u32) << 5) | (1 << 4); // keyframe, v0, show=1
    vp8.push((tag & 0xFF) as u8);
    vp8.push(((tag >> 8) & 0xFF) as u8);
    vp8.push(((tag >> 16) & 0xFF) as u8);
    vp8.extend_from_slice(&[0x9D, 0x01, 0x2A]);
    vp8.extend_from_slice(&width.to_le_bytes());
    vp8.extend_from_slice(&height.to_le_bytes());
    vp8.extend_from_slice(&part0);
    vp8.extend_from_slice(&part1);
    vp8
}

#[test]
fn test_vp8l_real_1x1_transparent_webp() {
    let webp_bytes: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x1A, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50,
        0x38, 0x4C, 0x0D, 0x00, 0x00, 0x00, 0x2F, 0x00, 0x00, 0x00, 0x10, 0x07, 0x10, 0x11,
        0x11, 0x88, 0x88, 0xFE, 0x07, 0x00,
    ];
    let img = decode_webp(webp_bytes).expect("Pure-Rust VP8L should decode 1x1 WebP");
    assert_eq!((img.width, img.height), (1, 1));
    assert_eq!(img.get_pixel(0, 0), [0, 0, 0, 0]);
}

#[test]
fn test_vp8l_lz77_2d_distance_color_cache_and_normal_huffman() {
    // 4x2 image:
    // Row 0: [P0 (lit), P1 (lit), P0 (color cache), P0 (LZ77 dist=(1,0) len=1)]
    // Row 1: [P0, P1, P0, P0] copied in one LZ77 op with dist=(0,1) (code 1), len=4!
    let p0: [u8; 4] = [200, 10, 20, 255];
    let p1: [u8; 4] = [10, 200, 30, 255];
    let argb0 = ((p0[3] as u32) << 24) | ((p0[0] as u32) << 16) | ((p0[1] as u32) << 8) | p0[2] as u32;
    let argb1 = ((p1[3] as u32) << 24) | ((p1[0] as u32) << 16) | ((p1[1] as u32) << 8) | p1[2] as u32;
    let slot0 = (argb0.wrapping_mul(0x1e35_a7bd) >> 30) as u16;
    let slot1 = (argb1.wrapping_mul(0x1e35_a7bd) >> 30) as u16;
    assert_ne!(slot0, slot1, "test colors should hash to distinct 2-bit cache slots");

    // Green alphabet symbols (4 distinct symbols -> 2-bit uniform normal canonical tree):
    // 10 (lit G0), 200 (lit G1), 256 (LZ77 len=1), 259 (LZ77 len=4), wait: 5 symbols -> use 4 symbols
    // if we do len=1 twice? Better: len=4 (sym 259), cache(slot0) (280+slot0), lit 10, lit 200 -> 4 symbols!
    // Row 0: lit P0, lit P1, cache(slot0), cache(slot0)
    // Row 1: LZ77 len=4 (sym 259), dist_code=1 ((0,1) = directly above!) -> copies entire Row 0!
    let cache_sym = 280 + slot0;
    let mut bw = BitWriter::new();
    bw.write_vp8l_header(4, 2, false);
    bw.write_bits(0, 1); // no transforms
    bw.write_bits(1, 1); // use_color_cache = 1
    bw.write_bits(2, 4); // color_cache_bits = 2
    bw.write_bits(0, 1); // no meta-prefix

    // Green tree (normal canonical, 4 symbols of length 2):
    // Sorted order: 10 (00 -> rev 00), 200 (01 -> rev 10), 259 (10 -> rev 01), cache_sym (11 -> rev 11)
    bw.write_normal_uniform_huffman(&[(10, 2), (200, 2), (259, 2), (cache_sym, 2)]);
    bw.write_simple_huffman_2(200, 10); // Red: bit 0 -> 200, bit 1 -> 10
    bw.write_simple_huffman_2(20, 30); // Blue: bit 0 -> 20, bit 1 -> 30
    bw.write_simple_huffman_1(255); // Alpha: 255
    bw.write_simple_huffman_1(0); // Distance prefix 0 -> dist_code = 1 -> 2D (0, 1) = width = 4!

    // Pixel (0, 0): lit P0 (G=10 -> 0b00, R=200 -> 0, B=20 -> 0, A=255 -> 0 bits)
    bw.write_bits(0b00, 2);
    bw.write_bits(0, 1);
    bw.write_bits(0, 1);
    // Pixel (1, 0): lit P1 (G=200 -> 0b10, R=10 -> 1, B=30 -> 1)
    bw.write_bits(0b10, 2);
    bw.write_bits(1, 1);
    bw.write_bits(1, 1);
    // Pixel (2, 0): cache(slot0) -> 0b11
    bw.write_bits(0b11, 2);
    // Pixel (3, 0): cache(slot0) -> 0b11
    bw.write_bits(0b11, 2);
    // Row 1 (pixels 4..8): LZ77 len=4 (sym 259 -> 0b01), dist=0 (0 bits -> 2D (0,1) = row above!)
    bw.write_bits(0b01, 2);

    let vp8l_payload = bw.finish();
    let webp = make_riff_webp(&[(b"VP8L", &vp8l_payload)]);
    let img = decode_webp(&webp).expect("VP8L LZ77 + cache + normal Huffman should decode");
    assert_eq!((img.width, img.height), (4, 2));
    for y in 0..2 {
        assert_eq!(img.get_pixel(0, y), p0);
        assert_eq!(img.get_pixel(1, y), p1);
        assert_eq!(img.get_pixel(2, y), p0);
        assert_eq!(img.get_pixel(3, y), p0);
    }
}

#[test]
fn test_vp8l_color_indexing_2bit_bundling_and_subtract_green_predictor_color() {
    // Part A: ColorIndexingTransform with 4-color delta-coded palette (2-bit pixel bundling, 4x2 -> 1x2).
    let pal: [[u8; 4]; 4] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 128],
    ];
    let mut bw = BitWriter::new();
    bw.write_vp8l_header(4, 2, true);
    bw.write_bits(1, 1); // transform present
    bw.write_bits(3, 2); // ColorIndexingTransform
    bw.write_bits(3, 8); // table_size - 1 = 3 (4 colors)
    // Palette sub-image (4x1): delta-coded ARGB entries!
    // p0 = (255,255,0,0), d1 = (0,1,255,0), d2 = (0,0,1,255), d3 = (129,255,255,0)
    bw.write_bits(0, 1); // sub-image: no color cache
    // Green deltas: 0, 255, 1, 255 -> normal tree with {0, 1, 255, 2} (4 uniform 2-bit symbols)
    bw.write_normal_uniform_huffman(&[(0, 2), (1, 2), (2, 2), (255, 2)]);
    // Red deltas: 255, 1, 0, 255 -> normal tree with {0, 1, 2, 255}
    bw.write_normal_uniform_huffman(&[(0, 2), (1, 2), (2, 2), (255, 2)]);
    // Blue deltas: 0, 0, 255, 0 -> simple 2 symbols (0, 255)
    bw.write_simple_huffman_2(0, 255);
    // Alpha deltas: 255, 0, 0, 129 -> normal tree with {0, 1, 129, 255}
    bw.write_normal_uniform_huffman(&[(0, 2), (1, 2), (129, 2), (255, 2)]);
    bw.write_simple_huffman_1(0); // dist
    // Canonical 2-bit rev codes for {0, 1, 2, 255}: 0->00, 1->10, 2->01, 255->11.
    // Canonical 2-bit rev codes for {0, 1, 129, 255}: 0->00, 1->10, 129->01, 255->11.
    // Entry 0: G=0 (00), R=255 (11), B=0 (0), A=255 (11)
    bw.write_bits(0b00, 2); bw.write_bits(0b11, 2); bw.write_bits(0, 1); bw.write_bits(0b11, 2);
    // Entry 1: G=255 (11), R=1 (10), B=0 (0), A=0 (00)
    bw.write_bits(0b11, 2); bw.write_bits(0b10, 2); bw.write_bits(0, 1); bw.write_bits(0b00, 2);
    // Entry 2: G=1 (10), R=0 (00), B=255 (1), A=0 (00)
    bw.write_bits(0b10, 2); bw.write_bits(0b00, 2); bw.write_bits(1, 1); bw.write_bits(0b00, 2);
    // Entry 3: G=255 (11), R=255 (11), B=0 (0), A=129 (01)
    bw.write_bits(0b11, 2); bw.write_bits(0b11, 2); bw.write_bits(0, 1); bw.write_bits(0b01, 2);

    bw.write_bits(0, 1); // no more transforms
    bw.write_bits(0, 1); // no color cache
    bw.write_bits(0, 1); // no meta-prefix
    // Bundled image is 1x2: row0 = 0xE4 ([0,1,2,3]), row1 = 0x1B ([3,2,1,0])
    bw.write_simple_huffman_2(0xE4, 0x1B); // Green = packed indices
    bw.write_simple_huffman_1(0); // Red
    bw.write_simple_huffman_1(0); // Blue
    bw.write_simple_huffman_1(255); // Alpha
    bw.write_simple_huffman_1(0); // Dist
    bw.write_bits(0, 1); // row 0 -> 0xE4
    bw.write_bits(1, 1); // row 1 -> 0x1B

    let webp_idx = make_riff_webp(&[(b"VP8L", &bw.finish())]);
    let img = decode_webp(&webp_idx).expect("VP8L 2-bit ColorIndexing should decode");
    assert_eq!((img.width, img.height), (4, 2));
    assert_eq!(img.get_pixel(0, 0), pal[0]);
    assert_eq!(img.get_pixel(1, 0), pal[1]);
    assert_eq!(img.get_pixel(2, 0), pal[2]);
    assert_eq!(img.get_pixel(3, 0), pal[3]);
    assert_eq!(img.get_pixel(0, 1), pal[3]);
    assert_eq!(img.get_pixel(1, 1), pal[2]);
    assert_eq!(img.get_pixel(2, 1), pal[1]);
    assert_eq!(img.get_pixel(3, 1), pal[0]);

    // Part B: SubtractGreen + ColorTransform + PredictorTransform (mode 12 = ClampAddSubtractFull) on 2x2.
    // All residuals zero -> decoded pixel after inverse predictor is constant [R, G, B, A] = [0, 0, 0, 255]
    // if residuals are [0,0,0,0]. Let's encode residual (A=0, R=10, G=20, B=30) at (0,0) and 0 elsewhere,
    // with SubtractGreen + ColorTransform(g2r=32, g2b=-32, r2b=0) + Predictor(mode=12):
    // Step 1 (inverse Predictor, mode 12, on 2x2 with (0,0) residual=(0,10,20,30) and others=(0,0,0,0)):
    //   (0,0) = (0,10,20,30) + (255,0,0,0) = (255,10,20,30)
    //   (1,0) = (0,0,0,0) + Left = (255,10,20,30)
    //   (0,1) = (0,0,0,0) + Top  = (255,10,20,30)
    //   (1,1) = (0,0,0,0) + clamp(L+T-TL) = (255,10,20,30)
    // Step 2 (inverse ColorTransform: g2r=32, g2b=-32, r2b=0):
    //   delta_r = (32 * 20) >> 5 = +20 => r = 10 + 20 = 30
    //   delta_b = (-32 * 20) >> 5 = -20 => b = 30 - 20 = 10
    //   pixel = (255, 30, 20, 10)
    // Step 3 (inverse SubtractGreen):
    //   r = 30 + 20 = 50, b = 10 + 20 = 30 => final RGBA = [50, 20, 30, 255]!
    let mut bw2 = BitWriter::new();
    bw2.write_vp8l_header(2, 2, false);
    // Transform 1: SubtractGreen (applied last on decode)
    bw2.write_bits(1, 1);
    bw2.write_bits(2, 2);
    // Transform 2: ColorTransform (applied second-to-last on decode)
    bw2.write_bits(1, 1);
    bw2.write_bits(1, 2);
    bw2.write_bits(0, 3); // size_bits = 2 (1x1 block)
    bw2.write_bits(0, 1); // no color cache
    // cte: blue=g2r=32, green=g2b=(-32i8 as u8 = 224), red=r2b=0, alpha=255
    bw2.write_simple_huffman_1(224); // green = g2b = -32
    bw2.write_simple_huffman_1(0); // red = r2b = 0
    bw2.write_simple_huffman_1(32); // blue = g2r = 32
    bw2.write_simple_huffman_1(255); // alpha
    bw2.write_simple_huffman_1(0); // dist
    // Transform 3: PredictorTransform (applied first on decode), mode = 12
    bw2.write_bits(1, 1);
    bw2.write_bits(0, 2);
    bw2.write_bits(0, 3); // size_bits = 2 (1x1 block)
    bw2.write_bits(0, 1); // no color cache
    bw2.write_simple_huffman_1(12); // green = predictor mode 12
    bw2.write_simple_huffman_1(0);
    bw2.write_simple_huffman_1(0);
    bw2.write_simple_huffman_1(255);
    bw2.write_simple_huffman_1(0);

    bw2.write_bits(0, 1); // end transforms
    bw2.write_bits(0, 1); // no color cache
    bw2.write_bits(0, 1); // no meta-prefix
    // 2x2 residuals: (0,0) = (A=0, R=10, G=20, B=30), others = (0,0,0,0)
    bw2.write_simple_huffman_2(20, 0); // G: 0->20, 1->0
    bw2.write_simple_huffman_2(10, 0); // R: 0->10, 1->0
    bw2.write_simple_huffman_2(30, 0); // B: 0->30, 1->0
    bw2.write_simple_huffman_1(0); // A: always 0
    bw2.write_simple_huffman_1(0); // Dist
    // Pixel (0,0): G=20(0), R=10(0), B=30(0)
    bw2.write_bits(0, 1); bw2.write_bits(0, 1); bw2.write_bits(0, 1);
    // Pixels (1,0), (0,1), (1,1): G=0(1), R=0(1), B=0(1)
    for _ in 0..3 {
        bw2.write_bits(1, 1); bw2.write_bits(1, 1); bw2.write_bits(1, 1);
    }

    let webp_tr = make_riff_webp(&[(b"VP8L", &bw2.finish())]);
    let img2 = decode_webp(&webp_tr).expect("VP8L Predictor+Color+SubtractGreen should decode");
    assert_eq!((img2.width, img2.height), (2, 2));
    for y in 0..2 {
        for x in 0..2 {
            assert_eq!(img2.get_pixel(x, y), [50, 20, 30, 255], "pixel ({x},{y})");
        }
    }
}

#[test]
fn test_vp8l_meta_prefix_image() {
    // 8x4 image with meta-prefix tile size 4x4 (prefix_bits = 2 -> 2x1 meta image).
    // Tile 0 (x in 0..4) uses prefix group 0 -> solid Red [255, 0, 0, 255].
    // Tile 1 (x in 4..8) uses prefix group 1 -> solid Blue [0, 0, 255, 255].
    let mut bw = BitWriter::new();
    bw.write_vp8l_header(8, 4, false);
    bw.write_bits(0, 1); // no transforms
    bw.write_bits(0, 1); // no color cache
    bw.write_bits(1, 1); // use_meta_prefix = 1
    bw.write_bits(0, 3); // prefix_bits = 2 (tile = 4x4 -> 2x1 meta image)
    // Entropy sub-image (2x1): pixel 0 has green=0, pixel 1 has green=1.
    bw.write_bits(0, 1); // no color cache
    bw.write_simple_huffman_2(0, 1); // G: 0->0, 1->1
    bw.write_simple_huffman_1(0); // R
    bw.write_simple_huffman_1(0); // B
    bw.write_simple_huffman_1(255); // A
    bw.write_simple_huffman_1(0); // Dist
    bw.write_bits(0, 1); // tile (0,0) -> group 0
    bw.write_bits(1, 1); // tile (1,0) -> group 1

    // Group 0: solid Red [255, 0, 0, 255] (all 1-symbol trees -> 0 bits per pixel!)
    bw.write_simple_huffman_1(0); // G=0
    bw.write_simple_huffman_1(255); // R=255
    bw.write_simple_huffman_1(0); // B=0
    bw.write_simple_huffman_1(255); // A=255
    bw.write_simple_huffman_1(0); // Dist
    // Group 1: solid Blue [0, 0, 255, 255]
    bw.write_simple_huffman_1(0); // G=0
    bw.write_simple_huffman_1(0); // R=0
    bw.write_simple_huffman_1(255); // B=255
    bw.write_simple_huffman_1(255); // A=255
    bw.write_simple_huffman_1(0); // Dist

    let webp = make_riff_webp(&[(b"VP8L", &bw.finish())]);
    let img = decode_webp(&webp).expect("VP8L meta-prefix image should decode");
    assert_eq!((img.width, img.height), (8, 4));
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(img.get_pixel(x, y), [255, 0, 0, 255]);
        }
        for x in 4..8 {
            assert_eq!(img.get_pixel(x, y), [0, 0, 255, 255]);
        }
    }
}

#[test]
fn test_vp8_lossy_keyframe_decode() {
    // 16x16 lossy VP8 keyframe:
    // DC_PRED starts at Y=128, U=128, V=128.
    // y2_dc = 40 -> dequant = 40 * 8 = 320 -> iwht = (320+3)>>3 = 40 -> add_dc = (40+4)>>3 = +5 => Y = 133.
    // u_dc = -50 -> dequant = -50 * 4 = -200 -> idct = (-200+4)>>3 = -25 => U = 103.
    // v_dc = +80 -> dequant = 80 * 4 = 320 -> idct = (320+4)>>3 = +40 => V = 168.
    // BT.601: c=117, d=-25, e=40 => R=200, G=113, B=86 (warm orange-red, opaque).
    let vp8_payload = build_solid_vp8_keyframe(16, 16, 40, -50, 80);
    let webp = make_riff_webp(&[(b"VP8 ", &vp8_payload)]);
    let img = decode_webp(&webp).expect("VP8 lossy keyframe should decode");
    assert_eq!((img.width, img.height), (16, 16));
    let px = img.get_pixel(8, 8);
    assert_eq!(px, [200, 113, 86, 255]);
    assert_eq!(img.get_pixel(0, 0), px);
    assert_eq!(img.get_pixel(15, 15), px);
}

#[test]
fn test_vp8_bpred_multipartition_skip_and_loop_filter() {
    // 32x16 VP8 keyframe with 2 token partitions, loop_filter_level=20, mb_no_skip_coeff=1,
    // MB 0 = B_PRED (mixed 4x4 intra modes + DC residual), MB 1 = V_PRED with skip_coeff=true.
    let mut p0 = BoolEncoder::new();
    p0.write_bool(128, false); // color_space
    p0.write_bool(128, false); // clamping
    p0.write_bool(128, false); // segmentation = 0
    p0.write_bool(128, false); // normal loop filter
    p0.write_literal(20, 6); // loop_filter_level = 20
    p0.write_literal(2, 3); // sharpness = 2
    p0.write_bool(128, false); // lf_delta = 0
    p0.write_literal(1, 2); // log2_partitions = 1 (2 partitions)
    p0.write_literal(10, 7); // y_ac_qi = 10
    for _ in 0..5 {
        p0.write_bool(128, false);
    }
    p0.write_bool(128, false); // refresh_entropy_probs
    for t in 0..4 {
        for b in 0..8 {
            for c in 0..3 {
                for k in 0..11 {
                    p0.write_bool(COEFF_UPDATE_PROBS[t][b][c][k], false);
                }
            }
        }
    }
    p0.write_bool(128, true); // mb_no_skip_coeff = 1
    p0.write_literal(128, 8); // prob_skip_false = 128

    // MB (0, 0): skip = false, y_mode = B_PRED, 16 subblocks cycling intra modes, uv_mode = DC_PRED
    p0.write_bool(128, false); // skip_coeff = false
    p0.write_tree(&KF_YMODE_TREE, &KF_YMODE_PROBS, B_PRED);
    let mut above_bm = [B_DC_PRED as usize; 4];
    let mut left_bm = [B_DC_PRED as usize; 4];
    let modes = [B_DC_PRED, B_TM_PRED, B_VE_PRED, B_HE_PRED];
    for sb_y in 0..4 {
        for sb_x in 0..4 {
            let m = modes[(sb_x + sb_y) & 3];
            p0.write_tree(&KF_BMODE_TREE, &KF_BMODE_PROBS[above_bm[sb_x]][left_bm[sb_y]], m);
            above_bm[sb_x] = m as usize;
            left_bm[sb_y] = m as usize;
        }
    }
    p0.write_tree(&KF_UV_MODE_TREE, &KF_UV_MODE_PROBS, DC_PRED);

    // MB (1, 0): skip = true, y_mode = V_PRED, uv_mode = H_PRED
    p0.write_bool(128, true); // skip_coeff = true
    p0.write_tree(&KF_YMODE_TREE, &KF_YMODE_PROBS, V_PRED);
    p0.write_tree(&KF_UV_MODE_TREE, &KF_UV_MODE_PROBS, H_PRED);
    let part0 = p0.finish();

    // Partition 0 (row 0): 16 Y blocks (plane 3) + 4 U + 4 V for MB 0 (MB 1 is skipped).
    let mut tok0 = BoolEncoder::new();
    for i in 0..16 {
        let dc = if i == 0 { 10 } else { 0 };
        let ctx = usize::from(i == 1 || i == 4);
        tok0.write_dc_only_block(3, ctx, dc);
    }
    for _ in 0..8 {
        tok0.write_dc_only_block(2, 0, 0);
    }
    let tp0 = tok0.finish();
    let tp1 = vec![0u8; 2]; // unused second partition (height = 16 -> only row 0)

    let mut vp8 = Vec::new();
    let tag: u32 = ((part0.len() as u32) << 5) | (1 << 4);
    vp8.push((tag & 0xFF) as u8);
    vp8.push(((tag >> 8) & 0xFF) as u8);
    vp8.push(((tag >> 16) & 0xFF) as u8);
    vp8.extend_from_slice(&[0x9D, 0x01, 0x2A]);
    vp8.extend_from_slice(&32u16.to_le_bytes());
    vp8.extend_from_slice(&16u16.to_le_bytes());
    vp8.extend_from_slice(&part0);
    // 24-bit size of partition 0 (for 2 partitions)
    vp8.push((tp0.len() & 0xFF) as u8);
    vp8.push(((tp0.len() >> 8) & 0xFF) as u8);
    vp8.push(((tp0.len() >> 16) & 0xFF) as u8);
    vp8.extend_from_slice(&tp0);
    vp8.extend_from_slice(&tp1);

    let webp = make_riff_webp(&[(b"VP8 ", &vp8)]);
    let img = decode_webp(&webp).expect("VP8 B_PRED + multi-partition + loop filter should decode");
    assert_eq!((img.width, img.height), (32, 16));
    assert_eq!(img.get_pixel(0, 0)[3], 255);
    assert_eq!(img.get_pixel(31, 15)[3], 255);
    // Top-left 4x4 block received positive DC residual so it should be brighter than neutral gray.
    assert!(img.get_pixel(1, 1)[0] > img.get_pixel(24, 8)[0]);
}

#[test]
fn test_vp8x_alph_uncompressed_gradient_and_lossless_horizontal() {
    let vp8_payload = build_solid_vp8_keyframe(4, 4, 40, -50, 80);

    // 1. VP8X + ICCP (skipped) + ALPH (uncompressed, gradient filter=3) + VP8.
    let mut vp8x = [0u8; 10];
    vp8x[0] = 0x30; // ICCP (0x20) + Alpha (0x10)
    vp8x[4] = 3; // width - 1 = 3 -> 4
    vp8x[7] = 3; // height - 1 = 3 -> 4

    // Desired 4x4 alpha plane: alpha[y][x] = 20 + x*10 + y*15 (linear ramp!).
    // Under gradient filter, row 0 deltas = [20, 10, 10, 10], col 0 deltas = [20, 15, 15, 15],
    // and ALL interior residuals (x>0, y>0) are EXACTLY 0!
    let mut alph_raw = vec![0u8; 1 + 16];
    alph_raw[0] = 3 << 2; // compression=0 (raw), filter=3 (gradient)
    alph_raw[1 + 0] = 20;
    alph_raw[1 + 1] = 10;
    alph_raw[1 + 2] = 10;
    alph_raw[1 + 3] = 10;
    alph_raw[1 + 4] = 15;
    alph_raw[1 + 8] = 15;
    alph_raw[1 + 12] = 15;

    let webp_grad = make_riff_webp(&[
        (b"VP8X", &vp8x),
        (b"ICCP", b"dummy-icc-profile"),
        (b"ALPH", &alph_raw),
        (b"VP8 ", &vp8_payload),
    ]);
    let img = decode_webp(&webp_grad).expect("VP8X + gradient ALPH + VP8 should decode");
    assert_eq!((img.width, img.height), (4, 4));
    for y in 0..4u32 {
        for x in 0..4u32 {
            let expected_a = (20 + x * 10 + y * 15) as u8;
            let px = img.get_pixel(x, y);
            assert_eq!(px[0], 200);
            assert_eq!(px[3], expected_a, "alpha mismatch at ({x},{y})");
        }
    }

    // 2. VP8X + ALPH (lossless VP8L compressed, horizontal filter=1) + VP8.
    // Encode constant delta green = 30 for all 16 pixels in a raw VP8L stream (no 5-byte header).
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // no transforms
    bw.write_bits(0, 1); // no color cache
    bw.write_bits(0, 1); // no meta-prefix
    bw.write_simple_huffman_1(30); // green = 30 (alpha residual)
    bw.write_simple_huffman_1(0);
    bw.write_simple_huffman_1(0);
    bw.write_simple_huffman_1(255);
    bw.write_simple_huffman_1(0);
    let mut alph_vp8l = vec![(1 << 2) | 1]; // compression=1 (VP8L), filter=1 (horizontal)
    alph_vp8l.extend_from_slice(&bw.finish());

    let webp_lossless_a = make_riff_webp(&[
        (b"VP8X", &vp8x),
        (b"EXIF", b"exif"),
        (b"ALPH", &alph_vp8l),
        (b"VP8 ", &vp8_payload),
    ]);
    let img2 = decode_webp(&webp_lossless_a).expect("VP8X + lossless VP8L ALPH should decode");
    // Horizontal unfilter with constant residual 30:
    // Row 0: [30, 60, 90, 120]
    // Row 1: [60, 90, 120, 150]
    assert_eq!(img2.get_pixel(0, 0)[3], 30);
    assert_eq!(img2.get_pixel(3, 0)[3], 120);
    assert_eq!(img2.get_pixel(0, 1)[3], 60);
    assert_eq!(img2.get_pixel(3, 1)[3], 150);
}

#[test]
fn test_vp8x_anmf_first_frame_placement() {
    // 12x10 canvas with first ANMF frame (4x4 solid green VP8L) placed at (4, 2).
    let mut vp8x = [0u8; 10];
    vp8x[0] = 0x12; // animation (0x02) + alpha (0x10)
    vp8x[4] = 11; // canvas_w = 12
    vp8x[7] = 9; // canvas_h = 10

    let anim = [0u8, 0, 0, 0, 0, 0];

    let mut bw = BitWriter::new();
    bw.write_vp8l_header(4, 4, false);
    bw.write_bits(0, 1); // no transforms
    bw.write_bits(0, 1); // no color cache
    bw.write_bits(0, 1); // no meta-prefix
    bw.write_simple_huffman_1(220); // G=220
    bw.write_simple_huffman_1(10); // R=10
    bw.write_simple_huffman_1(20); // B=20
    bw.write_simple_huffman_1(255); // A=255
    bw.write_simple_huffman_1(0); // Dist
    let vp8l_bytes = bw.finish();

    let mut anmf = Vec::new();
    // frame_x / 2 = 2 -> x = 4
    anmf.extend_from_slice(&[2, 0, 0]);
    // frame_y / 2 = 1 -> y = 2
    anmf.extend_from_slice(&[1, 0, 0]);
    // frame_w - 1 = 3 -> w = 4
    anmf.extend_from_slice(&[3, 0, 0]);
    // frame_h - 1 = 3 -> h = 4
    anmf.extend_from_slice(&[3, 0, 0]);
    // duration + flags
    anmf.extend_from_slice(&[100, 0, 0, 0]);
    // Sub-chunk VP8L
    anmf.extend_from_slice(b"VP8L");
    anmf.extend_from_slice(&(vp8l_bytes.len() as u32).to_le_bytes());
    anmf.extend_from_slice(&vp8l_bytes);
    if (vp8l_bytes.len() & 1) == 1 {
        anmf.push(0);
    }

    let webp = make_riff_webp(&[(b"VP8X", &vp8x), (b"ANIM", &anim), (b"ANMF", &anmf)]);
    let img = decode_webp(&webp).expect("VP8X + ANMF first frame should decode");
    assert_eq!((img.width, img.height), (12, 10));
    assert_eq!(img.get_pixel(0, 0), [0, 0, 0, 0]);
    assert_eq!(img.get_pixel(3, 2), [0, 0, 0, 0]);
    assert_eq!(img.get_pixel(4, 2), [10, 220, 20, 255]);
    assert_eq!(img.get_pixel(7, 5), [10, 220, 20, 255]);
    assert_eq!(img.get_pixel(8, 5), [0, 0, 0, 0]);
}

#[test]
fn test_webp_malformed_inputs_reject_cleanly() {
    assert!(decode_webp(b"").is_err());
    assert!(decode_webp(b"RIFF\x04\x00\x00\x00WEBP").is_err());
    assert!(decode_webp(b"NOT_RIFF_WEBP_HEADER").is_err());
    // Oversized VP8X canvas (width = 16385 > 16384)
    let mut bad_vp8x = [0u8; 10];
    bad_vp8x[4] = 0x00;
    bad_vp8x[5] = 0x40; // 16384 -> width = 16385
    let oversized = make_riff_webp(&[(b"VP8X", &bad_vp8x)]);
    assert!(decode_webp(&oversized).is_err());
    // Bad VP8 start code
    let bad_vp8 = make_riff_webp(&[(b"VP8 ", &[0, 0, 0, 0x00, 0x00, 0x00, 1, 0, 1, 0])]);
    assert!(decode_webp(&bad_vp8).is_err());
    // Bad VP8L signature
    let bad_vp8l = make_riff_webp(&[(b"VP8L", &[0x00, 0, 0, 0, 0])]);
    assert!(decode_webp(&bad_vp8l).is_err());
}

fn make_solid_vp8l(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_vp8l_header(w, h, rgba[3] < 255);
    bw.write_bits(0, 1); // no transforms
    bw.write_bits(0, 1); // no color cache
    bw.write_bits(0, 1); // no meta-prefix
    bw.write_simple_huffman_1(rgba[1] as u16); // G
    bw.write_simple_huffman_1(rgba[0] as u16); // R
    bw.write_simple_huffman_1(rgba[2] as u16); // B
    bw.write_simple_huffman_1(rgba[3] as u16); // A
    bw.write_simple_huffman_1(0); // Dist
    bw.finish()
}

fn make_anmf_vp8l(
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    duration_ms: u32,
    alpha_blend: bool,
    dispose_to_bg: bool,
    rgba: [u8; 4],
) -> Vec<u8> {
    let vp8l = make_solid_vp8l(w, h, rgba);
    let mut anmf = Vec::new();
    let x2 = x / 2;
    let y2 = y / 2;
    let wm1 = w - 1;
    let hm1 = h - 1;
    anmf.extend_from_slice(&[(x2 & 0xFF) as u8, ((x2 >> 8) & 0xFF) as u8, ((x2 >> 16) & 0xFF) as u8]);
    anmf.extend_from_slice(&[(y2 & 0xFF) as u8, ((y2 >> 8) & 0xFF) as u8, ((y2 >> 16) & 0xFF) as u8]);
    anmf.extend_from_slice(&[(wm1 & 0xFF) as u8, ((wm1 >> 8) & 0xFF) as u8, ((wm1 >> 16) & 0xFF) as u8]);
    anmf.extend_from_slice(&[(hm1 & 0xFF) as u8, ((hm1 >> 8) & 0xFF) as u8, ((hm1 >> 16) & 0xFF) as u8]);
    anmf.extend_from_slice(&[
        (duration_ms & 0xFF) as u8,
        ((duration_ms >> 8) & 0xFF) as u8,
        ((duration_ms >> 16) & 0xFF) as u8,
    ]);
    let flags = u8::from(dispose_to_bg) | (u8::from(!alpha_blend) << 1);
    anmf.push(flags);
    anmf.extend_from_slice(b"VP8L");
    anmf.extend_from_slice(&(vp8l.len() as u32).to_le_bytes());
    anmf.extend_from_slice(&vp8l);
    if (vp8l.len() & 1) == 1 {
        anmf.push(0);
    }
    anmf
}

#[test]
fn test_vp8x_anim_multiframe_blend_dispose_bg_and_loop_count() {
    let mut vp8x = [0u8; 10];
    vp8x[0] = 0x12; // Animation + Alpha
    vp8x[4] = 3; // canvas_w = 4
    vp8x[7] = 3; // canvas_h = 4

    // ANIM: BGRA = [40, 20, 10, 255] => RGBA [10, 20, 40, 255], loop_count = 4.
    let anim = [40u8, 20, 10, 255, 4, 0];

    // Frame 0: 2x2 at (0,0) opaque [200, 0, 0, 255], duration=0 (clamped to 100ms), overwrite, keep
    let f0 = make_anmf_vp8l(0, 0, 2, 2, 0, false, false, [200, 0, 0, 255]);
    // Frame 1: 2x2 at (0,0) semi-transparent [0, 0, 200, 128], duration=150ms, alpha-blend, dispose to BG
    let f1 = make_anmf_vp8l(0, 0, 2, 2, 150, true, true, [0, 0, 200, 128]);
    // Frame 2: 2x2 at (2,2) semi-transparent [0, 255, 0, 64], duration=80ms, overwrite (NO blend), keep
    let f2 = make_anmf_vp8l(2, 2, 2, 2, 80, false, false, [0, 255, 0, 64]);

    let webp = make_riff_webp(&[
        (b"VP8X", &vp8x),
        (b"ANIM", &anim),
        (b"ANMF", &f0),
        (b"ANMF", &f1),
        (b"ANMF", &f2),
    ]);

    let res = crate::decode_image_resource(&webp).expect("Should decode multi-frame WebP");
    assert!(res.is_animated());
    assert_eq!(res.frame_count(), 3);
    assert_eq!(res.loop_count(), 4);
    assert_eq!(res.frame_delay_ms(0), Some(100));
    assert_eq!(res.frame_delay_ms(1), Some(150));
    assert_eq!(res.frame_delay_ms(2), Some(80));

    // Frame 0: (0,0) Red, untouched (2,2) has ANIM background color [10, 20, 40, 255]
    let img0 = res.frame_image(0).unwrap();
    assert_eq!(img0.get_pixel(0, 0), [200, 0, 0, 255]);
    assert_eq!(img0.get_pixel(2, 2), [10, 20, 40, 255]);

    // Frame 1: [0, 0, 200, 128] blended over [200, 0, 0, 255] => [100, 0, 100, 255]
    let img1 = res.frame_image(1).unwrap();
    assert_eq!(img1.get_pixel(0, 0), [100, 0, 100, 255]);
    assert_eq!(img1.get_pixel(2, 2), [10, 20, 40, 255]);

    // Frame 2: disposal from Frame 1 restored (0,0) to ANIM bg [10, 20, 40, 255];
    // (2,2) overwritten directly with [0, 255, 0, 64] (no alpha blending)
    let img2 = res.frame_image(2).unwrap();
    assert_eq!(img2.get_pixel(0, 0), [10, 20, 40, 255]);
    assert_eq!(img2.get_pixel(2, 2), [0, 255, 0, 64]);
}

#[test]
fn test_vp8x_anim_enforces_frame_and_byte_oom_limits() {
    let mut vp8x = [0u8; 10];
    vp8x[0] = 0x02;
    vp8x[4] = 3; // 4x4 => 64 bytes/frame
    vp8x[7] = 3;
    let anim = [0u8; 6];
    let frame = make_anmf_vp8l(0, 0, 4, 4, 50, false, false, [10, 20, 30, 255]);
    let webp = make_riff_webp(&[
        (b"VP8X", &vp8x),
        (b"ANIM", &anim),
        (b"ANMF", &frame),
        (b"ANMF", &frame),
        (b"ANMF", &frame),
        (b"ANMF", &frame),
        (b"ANMF", &frame),
    ]);

    let capped_frames = decode_webp_resource_with_limits(&webp, 2, 4096).unwrap();
    assert_eq!(capped_frames.frame_count(), 2);

    let capped_bytes = decode_webp_resource_with_limits(&webp, 100, 192).unwrap();
    assert_eq!(capped_bytes.frame_count(), 3);
    assert!(capped_bytes.decoded_byte_len() <= 192);
}
