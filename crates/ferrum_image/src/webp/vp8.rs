//! Pure-Rust VP8 lossy keyframe decoder (RFC 6386).
//!
//! Implements the boolean arithmetic decoder, keyframe header parser (segmentation,
//! loop filter parameters, multi-partition token streams, quantizer base + deltas,
//! coefficient probability updates, skip probability), 16x16 / 4x4 (all 10 B_PRED modes) /
//! 8x8 intra prediction, Y2 inverse WHT + 4x4 inverse DCT, simple & normal loop filters,
//! and BT.601 YUV420-to-RGBA conversion.

use crate::RgbaImage;
use super::vp8_tables::*;
use super::{MAX_WEBP_DIM, MAX_WEBP_PIXELS};

/// RFC 6386 Section 7.3 boolean arithmetic entropy decoder.
struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    range: u32,
    value: u32,
    bit_count: u32,
}

impl<'a> BoolDecoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        let b0 = data.first().copied().unwrap_or(0) as u32;
        let b1 = data.get(1).copied().unwrap_or(0) as u32;
        Self {
            data,
            pos: data.len().min(2),
            range: 255,
            value: (b0 << 8) | b1,
            bit_count: 0,
        }
    }

    #[inline]
    fn read_bool(&mut self, prob: u8) -> bool {
        let split = 1 + (((self.range - 1) * (prob as u32)) >> 8);
        let big_split = split << 8;
        let bit;
        if self.value >= big_split {
            self.range -= split;
            self.value -= big_split;
            bit = true;
        } else {
            self.range = split;
            bit = false;
        }
        while self.range < 128 {
            self.range <<= 1;
            self.value <<= 1;
            self.bit_count += 1;
            if self.bit_count == 8 {
                self.bit_count = 0;
                if self.pos < self.data.len() {
                    self.value |= self.data[self.pos] as u32;
                    self.pos += 1;
                }
            }
        }
        bit
    }

    #[inline]
    fn read_literal(&mut self, bits: u8) -> u32 {
        let mut v = 0u32;
        for _ in 0..bits {
            v = (v << 1) | (self.read_bool(128) as u32);
        }
        v
    }

    #[inline]
    fn read_signed(&mut self, bits: u8) -> i32 {
        let mag = self.read_literal(bits) as i32;
        if self.read_bool(128) { -mag } else { mag }
    }

    #[inline]
    fn read_tree(&mut self, tree: &[i8], probs: &[u8]) -> i8 {
        let mut idx = 0i8;
        loop {
            let p = probs[(idx as usize) >> 1];
            let bit = self.read_bool(p) as usize;
            idx = tree[idx as usize + bit];
            if idx <= 0 {
                return -idx;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Dequant {
    y1_dc: i16,
    y1_ac: i16,
    y2_dc: i16,
    y2_ac: i16,
    uv_dc: i16,
    uv_ac: i16,
}

#[derive(Clone, Copy, Default)]
struct MbFilterInfo {
    level: i32,
    skip_inner: bool,
}

/// Decodes a VP8 lossy keyframe chunk (`VP8 ` payload) into an opaque `RgbaImage`.
pub(super) fn decode_vp8(data: &[u8]) -> Result<RgbaImage, String> {
    if data.len() < 10 {
        return Err(String::from("VP8: frame data too short"));
    }

    // 3-byte uncompressed frame tag (RFC 6386 Section 9.1).
    let tag = (data[0] as u32) | ((data[1] as u32) << 8) | ((data[2] as u32) << 16);
    let is_interframe = (tag & 1) != 0;
    if is_interframe {
        return Err(String::from("VP8: expected keyframe (frame_type == 0)"));
    }
    let version = (tag >> 1) & 7;
    if version > 3 {
        return Err(format!("VP8: unsupported bitstream version {version}"));
    }
    let first_part_size = (tag >> 5) as usize;

    // 3-byte keyframe start code.
    if data[3] != 0x9D || data[4] != 0x01 || data[5] != 0x2A {
        return Err(String::from("VP8: invalid keyframe start code"));
    }

    let raw_w = u16::from_le_bytes([data[6], data[7]]);
    let raw_h = u16::from_le_bytes([data[8], data[9]]);
    let width = (raw_w & 0x3FFF) as u32;
    let height = (raw_h & 0x3FFF) as u32;
    if width == 0
        || height == 0
        || width > MAX_WEBP_DIM
        || height > MAX_WEBP_DIM
        || (width as u64).saturating_mul(height as u64) > MAX_WEBP_PIXELS
    {
        return Err(format!("VP8: invalid dimensions {width}x{height}"));
    }

    let part0_end = 10usize
        .checked_add(first_part_size)
        .filter(|&end| end <= data.len())
        .ok_or_else(|| String::from("VP8: first partition exceeds chunk length"))?;
    if first_part_size == 0 {
        return Err(String::from("VP8: empty first partition"));
    }

    let mut bd = BoolDecoder::new(&data[10..part0_end]);

    // Color space and clamping type (RFC 6386 Section 9.2).
    let _color_space = bd.read_bool(128);
    let _clamping_type = bd.read_bool(128);

    // Segmentation header (RFC 6386 Section 9.3).
    let segmentation_enabled = bd.read_bool(128);
    let mut update_mb_seg_map = false;
    let mut segment_abs_mode = false;
    let mut seg_quant = [0i32; 4];
    let mut seg_lf = [0i32; 4];
    let mut seg_probs = [255u8; 3];
    if segmentation_enabled {
        update_mb_seg_map = bd.read_bool(128);
        let update_feature_data = bd.read_bool(128);
        if update_feature_data {
            segment_abs_mode = bd.read_bool(128);
            for q in &mut seg_quant {
                if bd.read_bool(128) {
                    *q = bd.read_signed(7);
                }
            }
            for lf in &mut seg_lf {
                if bd.read_bool(128) {
                    *lf = bd.read_signed(6);
                }
            }
        }
        if update_mb_seg_map {
            for p in &mut seg_probs {
                if bd.read_bool(128) {
                    *p = bd.read_literal(8) as u8;
                }
            }
        }
    }

    // Loop filter parameters (RFC 6386 Section 9.4).
    let simple_filter = bd.read_bool(128);
    let loop_filter_level = bd.read_literal(6) as i32;
    let sharpness_level = bd.read_literal(3) as u8;
    let lf_delta_enabled = bd.read_bool(128);
    let mut ref_lf_deltas = [0i32; 4];
    let mut mode_lf_deltas = [0i32; 4];
    if lf_delta_enabled && bd.read_bool(128) {
        for d in &mut ref_lf_deltas {
            if bd.read_bool(128) {
                *d = bd.read_signed(6);
            }
        }
        for d in &mut mode_lf_deltas {
            if bd.read_bool(128) {
                *d = bd.read_signed(6);
            }
        }
    }

    // Token partitions (RFC 6386 Section 9.5).
    let log2_partitions = bd.read_literal(2);
    let num_partitions = 1usize << log2_partitions;
    let token_data = &data[part0_end..];
    let mut token_decoders = parse_token_partitions(token_data, num_partitions)?;

    // Quantization indices (RFC 6386 Section 9.6).
    let y_ac_qi = bd.read_literal(7) as i32;
    let y_dc_delta = if bd.read_bool(128) { bd.read_signed(4) } else { 0 };
    let y2_dc_delta = if bd.read_bool(128) { bd.read_signed(4) } else { 0 };
    let y2_ac_delta = if bd.read_bool(128) { bd.read_signed(4) } else { 0 };
    let uv_dc_delta = if bd.read_bool(128) { bd.read_signed(4) } else { 0 };
    let uv_ac_delta = if bd.read_bool(128) { bd.read_signed(4) } else { 0 };

    let mut dequants = [Dequant::default(); 4];
    for seg in 0..4 {
        let base_q = if segmentation_enabled {
            if segment_abs_mode {
                seg_quant[seg]
            } else {
                y_ac_qi + seg_quant[seg]
            }
        } else {
            y_ac_qi
        };
        let q_ac = base_q.clamp(0, 127) as usize;
        let q_y1_dc = (base_q + y_dc_delta).clamp(0, 127) as usize;
        let q_y2_dc = (base_q + y2_dc_delta).clamp(0, 127) as usize;
        let q_y2_ac = (base_q + y2_ac_delta).clamp(0, 127) as usize;
        let q_uv_dc = (base_q + uv_dc_delta).clamp(0, 127) as usize;
        let q_uv_ac = (base_q + uv_ac_delta).clamp(0, 127) as usize;

        dequants[seg] = Dequant {
            y1_dc: DC_QLOOKUP[q_y1_dc],
            y1_ac: AC_QLOOKUP[q_ac],
            y2_dc: DC_QLOOKUP[q_y2_dc] * 2,
            y2_ac: (((AC_QLOOKUP[q_y2_ac] as i32) * 155) / 100).max(8) as i16,
            uv_dc: DC_QLOOKUP[q_uv_dc].min(132),
            uv_ac: AC_QLOOKUP[q_uv_ac],
        };
    }

    // Refresh entropy probs (RFC 6386 Section 9.7).
    let _refresh_entropy_probs = bd.read_bool(128);

    // Coefficient probability updates (RFC 6386 Section 9.9).
    let mut coeff_probs = DEFAULT_COEFF_PROBS;
    for t in 0..4 {
        for b in 0..8 {
            for c in 0..3 {
                for k in 0..11 {
                    if bd.read_bool(COEFF_UPDATE_PROBS[t][b][c][k]) {
                        coeff_probs[t][b][c][k] = bd.read_literal(8) as u8;
                    }
                }
            }
        }
    }

    // Macroblock skip probability (RFC 6386 Section 9.10).
    let mb_no_skip_coeff = bd.read_bool(128);
    let prob_skip_false = if mb_no_skip_coeff {
        bd.read_literal(8) as u8
    } else {
        0
    };

    // Allocate padded Y, U, V planes:
    // Row 0 is the invisible top border (y = -1), filled with 127.
    // Column 0 (rows 1..) is the invisible left border (x = -1), filled with 129.
    let mb_w = width.div_ceil(16) as usize;
    let mb_h = height.div_ceil(16) as usize;
    let y_stride = mb_w * 16 + 1;
    let y_rows = mb_h * 16 + 1;
    let uv_stride = mb_w * 8 + 1;
    let uv_rows = mb_h * 8 + 1;

    let mut y_plane = alloc_padded_plane(y_stride, y_rows);
    let mut u_plane = alloc_padded_plane(uv_stride, uv_rows);
    let mut v_plane = alloc_padded_plane(uv_stride, uv_rows);

    // Mode and token nonzero context tables.
    let mut above_bmodes = vec![B_DC_PRED as u8; mb_w * 4];
    let mut above_y2 = vec![0u8; mb_w];
    let mut above_y = vec![0u8; mb_w * 4];
    let mut above_u = vec![0u8; mb_w * 2];
    let mut above_v = vec![0u8; mb_w * 2];

    let mut mb_filter_info = vec![MbFilterInfo::default(); mb_w * mb_h];

    for mb_y in 0..mb_h {
        let mut left_bmodes = [B_DC_PRED as u8; 4];
        let mut left_y2 = 0u8;
        let mut left_y = [0u8; 4];
        let mut left_u = [0u8; 2];
        let mut left_v = [0u8; 2];

        let tok_bd = &mut token_decoders[mb_y & (num_partitions - 1)];

        for mb_x in 0..mb_w {
            // 1. Macroblock header (Partition 0).
            let seg_id = if segmentation_enabled && update_mb_seg_map {
                bd.read_tree(&SEGMENT_ID_TREE, &seg_probs) as usize
            } else {
                0
            };
            let skip_coeff = if mb_no_skip_coeff {
                bd.read_bool(prob_skip_false)
            } else {
                false
            };

            let y_mode = bd.read_tree(&KF_YMODE_TREE, &KF_YMODE_PROBS);
            let mut b_modes = [B_DC_PRED as u8; 16];
            if y_mode == B_PRED {
                for sb_y in 0..4 {
                    for sb_x in 0..4 {
                        let above = above_bmodes[mb_x * 4 + sb_x] as usize;
                        let left = left_bmodes[sb_y] as usize;
                        let m = bd.read_tree(&KF_BMODE_TREE, &KF_BMODE_PROBS[above][left]) as u8;
                        above_bmodes[mb_x * 4 + sb_x] = m;
                        left_bmodes[sb_y] = m;
                        b_modes[sb_y * 4 + sb_x] = m;
                    }
                }
            } else {
                let mapped = match y_mode {
                    DC_PRED => B_DC_PRED as u8,
                    V_PRED => B_VE_PRED as u8,
                    H_PRED => B_HE_PRED as u8,
                    TM_PRED => B_TM_PRED as u8,
                    _ => B_DC_PRED as u8,
                };
                for i in 0..4 {
                    above_bmodes[mb_x * 4 + i] = mapped;
                    left_bmodes[i] = mapped;
                }
            }

            let uv_mode = bd.read_tree(&KF_UV_MODE_TREE, &KF_UV_MODE_PROBS);
            let dq = dequants[seg_id];

            // 2. Compute per-macroblock loop filter level.
            let lf_level = if loop_filter_level == 0 {
                0
            } else {
                let mut lvl = if segmentation_enabled {
                    if segment_abs_mode {
                        seg_lf[seg_id]
                    } else {
                        loop_filter_level + seg_lf[seg_id]
                    }
                } else {
                    loop_filter_level
                };
                lvl = lvl.clamp(0, 63);
                if lf_delta_enabled {
                    lvl += ref_lf_deltas[0]; // INTRA_FRAME
                    if y_mode == B_PRED {
                        lvl += mode_lf_deltas[0]; // B_PRED
                    }
                    lvl = lvl.clamp(0, 63);
                }
                lvl
            };

            // 3. Reconstruct Luma (Y) plane.
            let mut mb_nonzero = false;
            if y_mode == B_PRED {
                // 4x4 subblock prediction + residual reconstruction in raster order.
                for sb_y in 0..4 {
                    for sb_x in 0..4 {
                        let px = mb_x * 16 + sb_x * 4;
                        let py = mb_y * 16 + sb_y * 4;
                        predict_4x4(
                            &mut y_plane,
                            y_stride,
                            mb_x,
                            mb_y,
                            mb_w,
                            sb_x,
                            sb_y,
                            b_modes[sb_y * 4 + sb_x] as i8,
                        );
                        if !skip_coeff {
                            let ctx = (above_y[mb_x * 4 + sb_x] + left_y[sb_y]) as usize;
                            let (coeffs, nz) = decode_block(
                                tok_bd,
                                3,
                                0,
                                ctx,
                                dq.y1_dc,
                                dq.y1_ac,
                                &coeff_probs,
                            );
                            above_y[mb_x * 4 + sb_x] = nz as u8;
                            left_y[sb_y] = nz as u8;
                            if nz {
                                mb_nonzero = true;
                                add_idct_4x4(&mut y_plane, y_stride, px, py, &coeffs);
                            }
                        } else {
                            above_y[mb_x * 4 + sb_x] = 0;
                            left_y[sb_y] = 0;
                        }
                    }
                }
            } else {
                // 16x16 luma prediction.
                predict_16x16(&mut y_plane, y_stride, mb_x, mb_y, y_mode);
                if !skip_coeff {
                    // Decode Y2 block (plane 1) and run inverse WHT.
                    let y2_ctx = (above_y2[mb_x] + left_y2) as usize;
                    let (y2_coeffs, y2_nz) =
                        decode_block(tok_bd, 1, 0, y2_ctx, dq.y2_dc, dq.y2_ac, &coeff_probs);
                    above_y2[mb_x] = y2_nz as u8;
                    left_y2 = y2_nz as u8;
                    let y2_dc = if y2_nz {
                        mb_nonzero = true;
                        iwht4x4(&y2_coeffs)
                    } else {
                        [0i32; 16]
                    };

                    // Decode 16 Y AC blocks (plane 0, starting at coeff 1).
                    for sb_y in 0..4 {
                        for sb_x in 0..4 {
                            let ctx = (above_y[mb_x * 4 + sb_x] + left_y[sb_y]) as usize;
                            let (mut coeffs, nz) = decode_block(
                                tok_bd,
                                0,
                                1,
                                ctx,
                                dq.y1_dc,
                                dq.y1_ac,
                                &coeff_probs,
                            );
                            above_y[mb_x * 4 + sb_x] = nz as u8;
                            left_y[sb_y] = nz as u8;
                            let dc = y2_dc[sb_y * 4 + sb_x];
                            coeffs[0] = dc;
                            if nz {
                                mb_nonzero = true;
                                add_idct_4x4(
                                    &mut y_plane,
                                    y_stride,
                                    mb_x * 16 + sb_x * 4,
                                    mb_y * 16 + sb_y * 4,
                                    &coeffs,
                                );
                            } else if dc != 0 {
                                add_dc_4x4(
                                    &mut y_plane,
                                    y_stride,
                                    mb_x * 16 + sb_x * 4,
                                    mb_y * 16 + sb_y * 4,
                                    dc,
                                );
                            }
                        }
                    }
                } else {
                    above_y2[mb_x] = 0;
                    left_y2 = 0;
                    for i in 0..4 {
                        above_y[mb_x * 4 + i] = 0;
                        left_y[i] = 0;
                    }
                }
            }

            // 4. Reconstruct Chroma (U and V) planes (8x8 each).
            predict_8x8(&mut u_plane, uv_stride, mb_x, mb_y, uv_mode);
            predict_8x8(&mut v_plane, uv_stride, mb_x, mb_y, uv_mode);

            if !skip_coeff {
                for sb_y in 0..2 {
                    for sb_x in 0..2 {
                        let ctx = (above_u[mb_x * 2 + sb_x] + left_u[sb_y]) as usize;
                        let (coeffs, nz) =
                            decode_block(tok_bd, 2, 0, ctx, dq.uv_dc, dq.uv_ac, &coeff_probs);
                        above_u[mb_x * 2 + sb_x] = nz as u8;
                        left_u[sb_y] = nz as u8;
                        if nz {
                            mb_nonzero = true;
                            add_idct_4x4(
                                &mut u_plane,
                                uv_stride,
                                mb_x * 8 + sb_x * 4,
                                mb_y * 8 + sb_y * 4,
                                &coeffs,
                            );
                        }
                    }
                }
                for sb_y in 0..2 {
                    for sb_x in 0..2 {
                        let ctx = (above_v[mb_x * 2 + sb_x] + left_v[sb_y]) as usize;
                        let (coeffs, nz) =
                            decode_block(tok_bd, 2, 0, ctx, dq.uv_dc, dq.uv_ac, &coeff_probs);
                        above_v[mb_x * 2 + sb_x] = nz as u8;
                        left_v[sb_y] = nz as u8;
                        if nz {
                            mb_nonzero = true;
                            add_idct_4x4(
                                &mut v_plane,
                                uv_stride,
                                mb_x * 8 + sb_x * 4,
                                mb_y * 8 + sb_y * 4,
                                &coeffs,
                            );
                        }
                    }
                }
            } else {
                for i in 0..2 {
                    above_u[mb_x * 2 + i] = 0;
                    left_u[i] = 0;
                    above_v[mb_x * 2 + i] = 0;
                    left_v[i] = 0;
                }
            }

            mb_filter_info[mb_y * mb_w + mb_x] = MbFilterInfo {
                level: lf_level,
                skip_inner: y_mode != B_PRED && !mb_nonzero,
            };
        }
    }

    // 5. In-loop deblocking filter (RFC 6386 Section 15).
    if loop_filter_level > 0 {
        apply_loop_filter(
            &mut y_plane,
            &mut u_plane,
            &mut v_plane,
            y_stride,
            uv_stride,
            mb_w,
            mb_h,
            simple_filter,
            sharpness_level,
            &mb_filter_info,
        );
    }

    // 6. BT.601 YUV420 -> RGBA conversion.
    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let y_row = (y + 1) * y_stride + 1;
        let uv_row = ((y >> 1) + 1) * uv_stride + 1;
        let out_row = y * w * 4;
        for x in 0..w {
            let yv = y_plane[y_row + x] as i32;
            let uv_x = x >> 1;
            let uv = u_plane[uv_row + uv_x] as i32;
            let vv = v_plane[uv_row + uv_x] as i32;

            let c = yv - 16;
            let d = uv - 128;
            let e = vv - 128;

            let dst = out_row + x * 4;
            rgba[dst] = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
            rgba[dst + 1] = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
            rgba[dst + 2] = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
            rgba[dst + 3] = 255;
        }
    }

    Ok(RgbaImage {
        width,
        height,
        data: rgba,
    })
}

fn parse_token_partitions<'a>(
    token_data: &'a [u8],
    num_partitions: usize,
) -> Result<Vec<BoolDecoder<'a>>, String> {
    if num_partitions == 1 {
        return Ok(vec![BoolDecoder::new(token_data)]);
    }
    let sizes_bytes = (num_partitions - 1) * 3;
    if token_data.len() < sizes_bytes {
        return Err(String::from("VP8: truncated token partition size table"));
    }
    let mut decoders = Vec::with_capacity(num_partitions);
    let mut offset = sizes_bytes;
    for i in 0..(num_partitions - 1) {
        let b = &token_data[i * 3..i * 3 + 3];
        let len = (b[0] as usize) | ((b[1] as usize) << 8) | ((b[2] as usize) << 16);
        let end = offset
            .checked_add(len)
            .filter(|&e| e <= token_data.len())
            .ok_or_else(|| String::from("VP8: token partition exceeds chunk bounds"))?;
        decoders.push(BoolDecoder::new(&token_data[offset..end]));
        offset = end;
    }
    decoders.push(BoolDecoder::new(&token_data[offset..]));
    Ok(decoders)
}

fn alloc_padded_plane(stride: usize, rows: usize) -> Vec<u8> {
    let mut buf = vec![0u8; stride * rows];
    // Top border (row 0, including (-1, -1)) = 127.
    buf[..stride].fill(127);
    // Left border (col 0, rows 1..) = 129.
    for r in 1..rows {
        buf[r * stride] = 129;
    }
    buf
}

fn decode_block(
    bd: &mut BoolDecoder<'_>,
    plane_type: usize,
    first_coeff: usize,
    init_ctx: usize,
    dq_dc: i16,
    dq_ac: i16,
    coeff_probs: &CoeffProbTable,
) -> ([i32; 16], bool) {
    let mut coeffs = [0i32; 16];
    let mut n = first_coeff;
    let mut ctx = init_ctx;
    let mut skip_eob = false;
    let mut has_nonzero = false;

    while n < 16 {
        let band = COEFF_BANDS[n];
        let probs = &coeff_probs[plane_type][band][ctx];

        if !skip_eob && !bd.read_bool(probs[0]) {
            break; // DCT_EOB
        }

        if !bd.read_bool(probs[1]) {
            // DCT_0: next token cannot be EOB.
            ctx = 0;
            skip_eob = true;
            n += 1;
            continue;
        }

        skip_eob = false;
        has_nonzero = true;

        let mut val = if !bd.read_bool(probs[2]) {
            ctx = 1;
            1i32
        } else {
            ctx = 2;
            if !bd.read_bool(probs[3]) {
                if !bd.read_bool(probs[4]) {
                    2
                } else if !bd.read_bool(probs[5]) {
                    3
                } else {
                    4
                }
            } else {
                let cat = if !bd.read_bool(probs[6]) {
                    if !bd.read_bool(probs[7]) { 0 } else { 1 }
                } else if !bd.read_bool(probs[8]) {
                    if !bd.read_bool(probs[9]) { 2 } else { 3 }
                } else if !bd.read_bool(probs[10]) {
                    4
                } else {
                    5
                };
                let mut extra = 0i32;
                for &p in &PROB_DCT_CAT[cat] {
                    if p == 0 {
                        break;
                    }
                    extra = (extra << 1) | (bd.read_bool(p) as i32);
                }
                DCT_CAT_BASE[cat] + extra
            }
        };

        if bd.read_bool(128) {
            val = -val;
        }

        let dq = if n == 0 { dq_dc } else { dq_ac } as i32;
        coeffs[ZIGZAG[n]] = val.saturating_mul(dq);
        n += 1;
    }

    (coeffs, has_nonzero)
}

/// Inverse 4x4 Walsh-Hadamard Transform for Y2 DC block (RFC 6386 Section 14.3).
fn iwht4x4(input: &[i32; 16]) -> [i32; 16] {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a1 = input[i] + input[12 + i];
        let b1 = input[4 + i] + input[8 + i];
        let c1 = input[4 + i] - input[8 + i];
        let d1 = input[i] - input[12 + i];
        tmp[i] = a1 + b1;
        tmp[4 + i] = c1 + d1;
        tmp[8 + i] = a1 - b1;
        tmp[12 + i] = d1 - c1;
    }
    let mut out = [0i32; 16];
    for i in 0..4 {
        let r = i * 4;
        let a1 = tmp[r] + tmp[r + 3];
        let b1 = tmp[r + 1] + tmp[r + 2];
        let c1 = tmp[r + 1] - tmp[r + 2];
        let d1 = tmp[r] - tmp[r + 3];
        out[r] = (a1 + b1 + 3) >> 3;
        out[r + 1] = (c1 + d1 + 3) >> 3;
        out[r + 2] = (a1 - b1 + 3) >> 3;
        out[r + 3] = (d1 - c1 + 3) >> 3;
    }
    out
}

#[inline]
fn mul_c1(x: i32) -> i32 {
    const C1: i64 = 20091;
    x + (((x as i64) * C1) >> 16) as i32
}

#[inline]
fn mul_c2(x: i32) -> i32 {
    const C2: i64 = 35468;
    (((x as i64) * C2) >> 16) as i32
}

/// Inverse 4x4 DCT added directly into a padded plane at 0-based `(px, py)` (RFC 6386 Section 14.3).
fn add_idct_4x4(plane: &mut [u8], stride: usize, px: usize, py: usize, input: &[i32; 16]) {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let x0 = input[i];
        let x1 = input[4 + i];
        let x2 = input[8 + i];
        let x3 = input[12 + i];
        let a1 = x0 + x2;
        let b1 = x0 - x2;
        let temp1 = mul_c2(x1) - mul_c1(x3);
        let temp2 = mul_c1(x1) + mul_c2(x3);
        tmp[i] = a1 + temp2;
        tmp[4 + i] = b1 + temp1;
        tmp[8 + i] = b1 - temp1;
        tmp[12 + i] = a1 - temp2;
    }

    for r in 0..4 {
        let off = r * 4;
        let x0 = tmp[off];
        let x1 = tmp[off + 1];
        let x2 = tmp[off + 2];
        let x3 = tmp[off + 3];
        let a1 = x0 + x2;
        let b1 = x0 - x2;
        let temp1 = mul_c2(x1) - mul_c1(x3);
        let temp2 = mul_c1(x1) + mul_c2(x3);

        let dst = (py + 1 + r) * stride + (px + 1);
        plane[dst] = (plane[dst] as i32 + ((a1 + temp2 + 4) >> 3)).clamp(0, 255) as u8;
        plane[dst + 1] = (plane[dst + 1] as i32 + ((b1 + temp1 + 4) >> 3)).clamp(0, 255) as u8;
        plane[dst + 2] = (plane[dst + 2] as i32 + ((b1 - temp1 + 4) >> 3)).clamp(0, 255) as u8;
        plane[dst + 3] = (plane[dst + 3] as i32 + ((a1 - temp2 + 4) >> 3)).clamp(0, 255) as u8;
    }
}

/// Fast DC-only inverse 4x4 DCT addition.
#[inline]
fn add_dc_4x4(plane: &mut [u8], stride: usize, px: usize, py: usize, dc: i32) {
    let delta = (dc + 4) >> 3;
    for r in 0..4 {
        let dst = (py + 1 + r) * stride + (px + 1);
        for c in 0..4 {
            plane[dst + c] = (plane[dst + c] as i32 + delta).clamp(0, 255) as u8;
        }
    }
}

fn predict_16x16(plane: &mut [u8], stride: usize, mb_x: usize, mb_y: usize, mode: i8) {
    let x0 = mb_x * 16 + 1;
    let y0 = mb_y * 16 + 1;
    let above_row = (y0 - 1) * stride + x0;

    match mode {
        DC_PRED => {
            let dc = match (mb_y > 0, mb_x > 0) {
                (true, true) => {
                    let mut sum = 0u32;
                    for i in 0..16 {
                        sum += plane[above_row + i] as u32;
                        sum += plane[(y0 + i) * stride + (x0 - 1)] as u32;
                    }
                    ((sum + 16) >> 5) as u8
                }
                (true, false) => {
                    let mut sum = 0u32;
                    for i in 0..16 {
                        sum += plane[above_row + i] as u32;
                    }
                    ((sum + 8) >> 4) as u8
                }
                (false, true) => {
                    let mut sum = 0u32;
                    for i in 0..16 {
                        sum += plane[(y0 + i) * stride + (x0 - 1)] as u32;
                    }
                    ((sum + 8) >> 4) as u8
                }
                (false, false) => 128u8,
            };
            for r in 0..16 {
                let row = (y0 + r) * stride + x0;
                plane[row..row + 16].fill(dc);
            }
        }
        V_PRED => {
            let mut above = [0u8; 16];
            above.copy_from_slice(&plane[above_row..above_row + 16]);
            for r in 0..16 {
                let row = (y0 + r) * stride + x0;
                plane[row..row + 16].copy_from_slice(&above);
            }
        }
        H_PRED => {
            for r in 0..16 {
                let left = plane[(y0 + r) * stride + (x0 - 1)];
                let row = (y0 + r) * stride + x0;
                plane[row..row + 16].fill(left);
            }
        }
        TM_PRED => {
            let tl = plane[(y0 - 1) * stride + (x0 - 1)] as i32;
            let mut above = [0u8; 16];
            above.copy_from_slice(&plane[above_row..above_row + 16]);
            for r in 0..16 {
                let left = plane[(y0 + r) * stride + (x0 - 1)] as i32;
                let row = (y0 + r) * stride + x0;
                for c in 0..16 {
                    plane[row + c] = (left + above[c] as i32 - tl).clamp(0, 255) as u8;
                }
            }
        }
        _ => {}
    }
}

fn predict_8x8(plane: &mut [u8], stride: usize, mb_x: usize, mb_y: usize, mode: i8) {
    let x0 = mb_x * 8 + 1;
    let y0 = mb_y * 8 + 1;
    let above_row = (y0 - 1) * stride + x0;

    match mode {
        DC_PRED => {
            let dc = match (mb_y > 0, mb_x > 0) {
                (true, true) => {
                    let mut sum = 0u32;
                    for i in 0..8 {
                        sum += plane[above_row + i] as u32;
                        sum += plane[(y0 + i) * stride + (x0 - 1)] as u32;
                    }
                    ((sum + 8) >> 4) as u8
                }
                (true, false) => {
                    let mut sum = 0u32;
                    for i in 0..8 {
                        sum += plane[above_row + i] as u32;
                    }
                    ((sum + 4) >> 3) as u8
                }
                (false, true) => {
                    let mut sum = 0u32;
                    for i in 0..8 {
                        sum += plane[(y0 + i) * stride + (x0 - 1)] as u32;
                    }
                    ((sum + 4) >> 3) as u8
                }
                (false, false) => 128u8,
            };
            for r in 0..8 {
                let row = (y0 + r) * stride + x0;
                plane[row..row + 8].fill(dc);
            }
        }
        V_PRED => {
            let mut above = [0u8; 8];
            above.copy_from_slice(&plane[above_row..above_row + 8]);
            for r in 0..8 {
                let row = (y0 + r) * stride + x0;
                plane[row..row + 8].copy_from_slice(&above);
            }
        }
        H_PRED => {
            for r in 0..8 {
                let left = plane[(y0 + r) * stride + (x0 - 1)];
                let row = (y0 + r) * stride + x0;
                plane[row..row + 8].fill(left);
            }
        }
        TM_PRED => {
            let tl = plane[(y0 - 1) * stride + (x0 - 1)] as i32;
            let mut above = [0u8; 8];
            above.copy_from_slice(&plane[above_row..above_row + 8]);
            for r in 0..8 {
                let left = plane[(y0 + r) * stride + (x0 - 1)] as i32;
                let row = (y0 + r) * stride + x0;
                for c in 0..8 {
                    plane[row + c] = (left + above[c] as i32 - tl).clamp(0, 255) as u8;
                }
            }
        }
        _ => {}
    }
}

#[inline]
fn avg2(a: u8, b: u8) -> u8 {
    ((a as u32 + b as u32 + 1) >> 1) as u8
}

#[inline]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((a as u32 + 2 * (b as u32) + c as u32 + 2) >> 2) as u8
}

/// All 10 4x4 luma intra prediction modes (RFC 6386 Section 12.3).
#[allow(clippy::too_many_arguments)]
fn predict_4x4(
    plane: &mut [u8],
    stride: usize,
    mb_x: usize,
    mb_y: usize,
    mb_w: usize,
    sb_x: usize,
    sb_y: usize,
    mode: i8,
) {
    let x0 = mb_x * 16 + sb_x * 4 + 1;
    let y0 = mb_y * 16 + sb_y * 4 + 1;
    let above_row = (y0 - 1) * stride;

    let p = plane[above_row + (x0 - 1)];
    let l = [
        plane[y0 * stride + (x0 - 1)],
        plane[(y0 + 1) * stride + (x0 - 1)],
        plane[(y0 + 2) * stride + (x0 - 1)],
        plane[(y0 + 3) * stride + (x0 - 1)],
    ];

    let mut a = [0u8; 8];
    a[0..4].copy_from_slice(&plane[above_row + x0..above_row + x0 + 4]);
    if sb_x < 3 {
        a[4..8].copy_from_slice(&plane[above_row + x0 + 4..above_row + x0 + 8]);
    } else {
        // Rightmost column of macroblock: A[4..8] always comes from the row above the MB.
        let mb_top_row = (mb_y * 16) * stride;
        if mb_x + 1 < mb_w {
            let next_mb_x = (mb_x + 1) * 16 + 1;
            a[4..8].copy_from_slice(&plane[mb_top_row + next_mb_x..mb_top_row + next_mb_x + 4]);
        } else {
            let edge = plane[mb_top_row + mb_w * 16];
            a[4..8].fill(edge);
        }
    }

    let mut dst = [[0u8; 4]; 4];
    match mode {
        B_DC_PRED => {
            let sum = a[0] as u32
                + a[1] as u32
                + a[2] as u32
                + a[3] as u32
                + l[0] as u32
                + l[1] as u32
                + l[2] as u32
                + l[3] as u32;
            let dc = ((sum + 4) >> 3) as u8;
            dst = [[dc; 4]; 4];
        }
        B_TM_PRED => {
            for r in 0..4 {
                for c in 0..4 {
                    dst[r][c] = (l[r] as i32 + a[c] as i32 - p as i32).clamp(0, 255) as u8;
                }
            }
        }
        B_VE_PRED => {
            let row = [
                avg3(p, a[0], a[1]),
                avg3(a[0], a[1], a[2]),
                avg3(a[1], a[2], a[3]),
                avg3(a[2], a[3], a[4]),
            ];
            dst = [row; 4];
        }
        B_HE_PRED => {
            dst[0] = [avg3(p, l[0], l[1]); 4];
            dst[1] = [avg3(l[0], l[1], l[2]); 4];
            dst[2] = [avg3(l[1], l[2], l[3]); 4];
            dst[3] = [avg3(l[2], l[3], l[3]); 4];
        }
        B_LD_PRED => {
            let d = [
                avg3(a[0], a[1], a[2]),
                avg3(a[1], a[2], a[3]),
                avg3(a[2], a[3], a[4]),
                avg3(a[3], a[4], a[5]),
                avg3(a[4], a[5], a[6]),
                avg3(a[5], a[6], a[7]),
                avg3(a[6], a[7], a[7]),
            ];
            for r in 0..4 {
                for c in 0..4 {
                    dst[r][c] = d[r + c];
                }
            }
        }
        B_RD_PRED => {
            let d = [
                avg3(l[3], l[2], l[1]),
                avg3(l[2], l[1], l[0]),
                avg3(l[1], l[0], p),
                avg3(l[0], p, a[0]),
                avg3(p, a[0], a[1]),
                avg3(a[0], a[1], a[2]),
                avg3(a[1], a[2], a[3]),
            ];
            for r in 0..4 {
                for c in 0..4 {
                    dst[r][c] = d[3 + c - r];
                }
            }
        }
        B_VR_PRED => {
            dst[0][0] = avg2(p, a[0]);
            dst[0][1] = avg2(a[0], a[1]);
            dst[0][2] = avg2(a[1], a[2]);
            dst[0][3] = avg2(a[2], a[3]);
            dst[1][0] = avg3(l[0], p, a[0]);
            dst[1][1] = avg3(p, a[0], a[1]);
            dst[1][2] = avg3(a[0], a[1], a[2]);
            dst[1][3] = avg3(a[1], a[2], a[3]);
            dst[2][0] = avg3(l[1], l[0], p);
            dst[2][1] = dst[0][0];
            dst[2][2] = dst[0][1];
            dst[2][3] = dst[0][2];
            dst[3][0] = avg3(l[2], l[1], l[0]);
            dst[3][1] = dst[1][0];
            dst[3][2] = dst[1][1];
            dst[3][3] = dst[1][2];
        }
        B_VL_PRED => {
            dst[0][0] = avg2(a[0], a[1]);
            dst[0][1] = avg2(a[1], a[2]);
            dst[0][2] = avg2(a[2], a[3]);
            dst[0][3] = avg2(a[3], a[4]);
            dst[1][0] = avg3(a[0], a[1], a[2]);
            dst[1][1] = avg3(a[1], a[2], a[3]);
            dst[1][2] = avg3(a[2], a[3], a[4]);
            dst[1][3] = avg3(a[3], a[4], a[5]);
            dst[2][0] = dst[0][1];
            dst[2][1] = dst[0][2];
            dst[2][2] = dst[0][3];
            dst[2][3] = avg3(a[4], a[5], a[6]);
            dst[3][0] = dst[1][1];
            dst[3][1] = dst[1][2];
            dst[3][2] = dst[1][3];
            dst[3][3] = avg3(a[5], a[6], a[7]);
        }
        B_HD_PRED => {
            dst[0][0] = avg2(l[0], p);
            dst[0][1] = avg3(l[0], p, a[0]);
            dst[0][2] = avg3(p, a[0], a[1]);
            dst[0][3] = avg3(a[0], a[1], a[2]);
            dst[1][0] = avg2(l[1], l[0]);
            dst[1][1] = avg3(l[1], l[0], p);
            dst[1][2] = dst[0][0];
            dst[1][3] = dst[0][1];
            dst[2][0] = avg2(l[2], l[1]);
            dst[2][1] = avg3(l[2], l[1], l[0]);
            dst[2][2] = dst[1][0];
            dst[2][3] = dst[1][1];
            dst[3][0] = avg2(l[3], l[2]);
            dst[3][1] = avg3(l[3], l[2], l[1]);
            dst[3][2] = dst[2][0];
            dst[3][3] = dst[2][1];
        }
        B_HU_PRED => {
            dst[0][0] = avg2(l[0], l[1]);
            dst[0][1] = avg3(l[0], l[1], l[2]);
            dst[0][2] = avg2(l[1], l[2]);
            dst[0][3] = avg3(l[1], l[2], l[3]);
            dst[1][0] = dst[0][2];
            dst[1][1] = dst[0][3];
            dst[1][2] = avg2(l[2], l[3]);
            dst[1][3] = avg3(l[2], l[3], l[3]);
            dst[2][0] = dst[1][2];
            dst[2][1] = dst[1][3];
            dst[2][2] = l[3];
            dst[2][3] = l[3];
            dst[3] = [l[3]; 4];
        }
        _ => {}
    }

    for r in 0..4 {
        let row = (y0 + r) * stride + x0;
        plane[row..row + 4].copy_from_slice(&dst[r]);
    }
}

#[inline]
fn sclamp(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline]
fn uclamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn simple_segment(plane: &mut [u8], base: usize, step: usize, limit: i32) {
    let p1 = plane[base - 2 * step] as i32;
    let p0 = plane[base - step] as i32;
    let q0 = plane[base] as i32;
    let q1 = plane[base + step] as i32;
    if (p0 - q0).abs() * 2 + ((p1 - q1).abs() >> 1) <= limit {
        let a = sclamp(3 * (q0 - p0) + sclamp(p1 - q1));
        let a1 = sclamp(a + 4) >> 3;
        let a2 = sclamp(a + 3) >> 3;
        plane[base - step] = uclamp(p0 + a2);
        plane[base] = uclamp(q0 - a1);
    }
}

#[inline]
fn normal_subblock_segment(
    plane: &mut [u8],
    base: usize,
    step: usize,
    blimit: i32,
    limit: i32,
    thresh: i32,
) {
    let p3 = plane[base - 4 * step] as i32;
    let p2 = plane[base - 3 * step] as i32;
    let p1 = plane[base - 2 * step] as i32;
    let p0 = plane[base - step] as i32;
    let q0 = plane[base] as i32;
    let q1 = plane[base + step] as i32;
    let q2 = plane[base + 2 * step] as i32;
    let q3 = plane[base + 3 * step] as i32;

    if (p0 - q0).abs() * 2 + ((p1 - q1).abs() >> 1) > blimit
        || (p3 - p2).abs() > limit
        || (p2 - p1).abs() > limit
        || (p1 - p0).abs() > limit
        || (q1 - q0).abs() > limit
        || (q2 - q1).abs() > limit
        || (q3 - q2).abs() > limit
    {
        return;
    }

    let hev = (p1 - p0).abs() > thresh || (q1 - q0).abs() > thresh;
    let a = sclamp(3 * (q0 - p0) + if hev { sclamp(p1 - q1) } else { 0 });
    let a1 = sclamp(a + 4) >> 3;
    let a2 = sclamp(a + 3) >> 3;
    plane[base - step] = uclamp(p0 + a2);
    plane[base] = uclamp(q0 - a1);
    if !hev {
        let a3 = (a1 + 1) >> 1;
        plane[base - 2 * step] = uclamp(p1 + a3);
        plane[base + step] = uclamp(q1 - a3);
    }
}

#[inline]
fn normal_mb_segment(
    plane: &mut [u8],
    base: usize,
    step: usize,
    mblimit: i32,
    limit: i32,
    thresh: i32,
) {
    let p3 = plane[base - 4 * step] as i32;
    let p2 = plane[base - 3 * step] as i32;
    let p1 = plane[base - 2 * step] as i32;
    let p0 = plane[base - step] as i32;
    let q0 = plane[base] as i32;
    let q1 = plane[base + step] as i32;
    let q2 = plane[base + 2 * step] as i32;
    let q3 = plane[base + 3 * step] as i32;

    if (p0 - q0).abs() * 2 + ((p1 - q1).abs() >> 1) > mblimit
        || (p3 - p2).abs() > limit
        || (p2 - p1).abs() > limit
        || (p1 - p0).abs() > limit
        || (q1 - q0).abs() > limit
        || (q2 - q1).abs() > limit
        || (q3 - q2).abs() > limit
    {
        return;
    }

    let hev = (p1 - p0).abs() > thresh || (q1 - q0).abs() > thresh;
    if hev {
        let a = sclamp(3 * (q0 - p0) + sclamp(p1 - q1));
        let a1 = sclamp(a + 4) >> 3;
        let a2 = sclamp(a + 3) >> 3;
        plane[base - step] = uclamp(p0 + a2);
        plane[base] = uclamp(q0 - a1);
    } else {
        let w = sclamp(sclamp(p1 - q1) + 3 * (q0 - p0));
        let a0 = (27 * w + 63) >> 7;
        let a1 = (18 * w + 63) >> 7;
        let a2 = (9 * w + 63) >> 7;
        plane[base - step] = uclamp(p0 + a0);
        plane[base] = uclamp(q0 - a0);
        plane[base - 2 * step] = uclamp(p1 + a1);
        plane[base + step] = uclamp(q1 - a1);
        plane[base - 3 * step] = uclamp(p2 + a2);
        plane[base + 2 * step] = uclamp(q2 - a2);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_loop_filter(
    y_plane: &mut [u8],
    u_plane: &mut [u8],
    v_plane: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mb_w: usize,
    mb_h: usize,
    simple: bool,
    sharpness: u8,
    info: &[MbFilterInfo],
) {
    for mb_y in 0..mb_h {
        for mb_x in 0..mb_w {
            let mb = info[mb_y * mb_w + mb_x];
            let lvl = mb.level;
            if lvl <= 0 {
                continue;
            }

            let mut interior = lvl;
            if sharpness > 0 {
                interior >>= if sharpness > 4 { 2 } else { 1 };
                interior = interior.min(9 - sharpness as i32);
            }
            interior = interior.max(1);

            let mblimit = 2 * (lvl + 2) + interior;
            let blimit = 2 * lvl + interior;
            let thresh = if lvl >= 40 {
                2
            } else if lvl >= 15 {
                1
            } else {
                0
            };

            let yx0 = mb_x * 16 + 1;
            let yy0 = mb_y * 16 + 1;

            if simple {
                // Simple filter applies only to Luma (Y).
                if mb_x > 0 {
                    for r in 0..16 {
                        simple_segment(y_plane, (yy0 + r) * y_stride + yx0, 1, mblimit);
                    }
                }
                if !mb.skip_inner {
                    for edge in [4, 8, 12] {
                        for r in 0..16 {
                            simple_segment(y_plane, (yy0 + r) * y_stride + yx0 + edge, 1, blimit);
                        }
                    }
                }
                if mb_y > 0 {
                    for c in 0..16 {
                        simple_segment(y_plane, yy0 * y_stride + yx0 + c, y_stride, mblimit);
                    }
                }
                if !mb.skip_inner {
                    for edge in [4, 8, 12] {
                        for c in 0..16 {
                            simple_segment(
                                y_plane,
                                (yy0 + edge) * y_stride + yx0 + c,
                                y_stride,
                                blimit,
                            );
                        }
                    }
                }
            } else {
                let ux0 = mb_x * 8 + 1;
                let uy0 = mb_y * 8 + 1;

                // Vertical macroblock edge (left).
                if mb_x > 0 {
                    for r in 0..16 {
                        normal_mb_segment(
                            y_plane,
                            (yy0 + r) * y_stride + yx0,
                            1,
                            mblimit,
                            interior,
                            thresh,
                        );
                    }
                    for r in 0..8 {
                        normal_mb_segment(
                            u_plane,
                            (uy0 + r) * uv_stride + ux0,
                            1,
                            mblimit,
                            interior,
                            thresh,
                        );
                        normal_mb_segment(
                            v_plane,
                            (uy0 + r) * uv_stride + ux0,
                            1,
                            mblimit,
                            interior,
                            thresh,
                        );
                    }
                }
                // Internal vertical subblock edges.
                if !mb.skip_inner {
                    for edge in [4, 8, 12] {
                        for r in 0..16 {
                            normal_subblock_segment(
                                y_plane,
                                (yy0 + r) * y_stride + yx0 + edge,
                                1,
                                blimit,
                                interior,
                                thresh,
                            );
                        }
                    }
                    for r in 0..8 {
                        normal_subblock_segment(
                            u_plane,
                            (uy0 + r) * uv_stride + ux0 + 4,
                            1,
                            blimit,
                            interior,
                            thresh,
                        );
                        normal_subblock_segment(
                            v_plane,
                            (uy0 + r) * uv_stride + ux0 + 4,
                            1,
                            blimit,
                            interior,
                            thresh,
                        );
                    }
                }
                // Horizontal macroblock edge (top).
                if mb_y > 0 {
                    for c in 0..16 {
                        normal_mb_segment(
                            y_plane,
                            yy0 * y_stride + yx0 + c,
                            y_stride,
                            mblimit,
                            interior,
                            thresh,
                        );
                    }
                    for c in 0..8 {
                        normal_mb_segment(
                            u_plane,
                            uy0 * uv_stride + ux0 + c,
                            uv_stride,
                            mblimit,
                            interior,
                            thresh,
                        );
                        normal_mb_segment(
                            v_plane,
                            uy0 * uv_stride + ux0 + c,
                            uv_stride,
                            mblimit,
                            interior,
                            thresh,
                        );
                    }
                }
                // Internal horizontal subblock edges.
                if !mb.skip_inner {
                    for edge in [4, 8, 12] {
                        for c in 0..16 {
                            normal_subblock_segment(
                                y_plane,
                                (yy0 + edge) * y_stride + yx0 + c,
                                y_stride,
                                blimit,
                                interior,
                                thresh,
                            );
                        }
                    }
                    for c in 0..8 {
                        normal_subblock_segment(
                            u_plane,
                            (uy0 + 4) * uv_stride + ux0 + c,
                            uv_stride,
                            blimit,
                            interior,
                            thresh,
                        );
                        normal_subblock_segment(
                            v_plane,
                            (uy0 + 4) * uv_stride + ux0 + c,
                            uv_stride,
                            blimit,
                            interior,
                            thresh,
                        );
                    }
                }
            }
        }
    }
}
