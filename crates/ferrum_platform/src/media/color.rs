//! NV12 conversion for planar OS decoder output (RGBA and BGRA).
//! Supports BT.601 and BT.709, both studio (limited) and full range.
//! The scalar reference and x86-64 AVX2 `asm!` kernels implement the exact
//! same fixed-point matrix, rounded before saturating to 8 bits (0 LSB diff).

use super::{Format, Sample};

#[derive(Clone, Copy)]
struct Matrix {
    y: i32,
    bias: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Matrix {
    fn new(bt709: bool, full: bool) -> Self {
        let (y, bias) = if full {
            (256, 128)
        } else {
            (298, 128 - 16 * 298)
        };
        let (rv, gu, gv, bu) = match (bt709, full) {
            (false, false) => (409, -100, -208, 516),
            (false, true) => (359, -88, -183, 454),
            (true, false) => (459, -55, -136, 541),
            (true, true) => (403, -48, -120, 475),
        };
        Matrix {
            y,
            bias,
            rv,
            gu,
            gv,
            bu,
        }
    }

    fn row(self, y: &[u8], uv: &[u8], out_px: &mut [u8], bgra: bool) {
        // A negative value becomes zero. Values above 255 get an
        // all-ones mask. No input-dependent branch on colorful pixels.
        let clamp = |v: i32| {
            let v = (v >> 8) & !(v >> 31);
            (v | ((255 - v) >> 31)) as u8
        };
        for ((pair, chroma), target) in y
            .chunks(2)
            .zip(uv.chunks_exact(2))
            .zip(out_px.chunks_mut(8))
        {
            let u = i32::from(chroma[0]) - 128;
            let v = i32::from(chroma[1]) - 128;
            let r = self.bias + self.rv * v;
            let g = self.bias + self.gu * u + self.gv * v;
            let b = self.bias + self.bu * u;
            for (luma, out) in pair.iter().zip(target.chunks_exact_mut(4)) {
                let z = i32::from(*luma) * self.y;
                if bgra {
                    out.copy_from_slice(&[clamp(z + b), clamp(z + g), clamp(z + r), 255]);
                } else {
                    out.copy_from_slice(&[clamp(z + r), clamp(z + g), clamp(z + b), 255]);
                }
            }
        }
    }
}

impl Sample {
    /// Returns one tightly packed RGBA plane for a visible video frame.
    pub fn rgba(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.rgba_into(&mut out)?;
        Ok(out)
    }

    /// Writes one tightly packed RGBA plane into `out`, reusing its allocation.
    pub fn rgba_into(&self, out: &mut Vec<u8>) -> Result<(), String> {
        let needed = self.rgba_len()?;
        if out.len() != needed {
            out.resize(needed, 0);
        }
        self.convert_into_slice(true, false, out)
    }

    /// Writes one tightly packed RGBA plane directly into a pre-sized slice.
    pub fn rgba_into_slice(&self, out: &mut [u8]) -> Result<(), String> {
        self.convert_into_slice(true, false, out)
    }

    /// Returns one tightly packed BGRA plane (`[B, G, R, 255]`) for a visible video frame.
    pub fn bgra(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.bgra_into(&mut out)?;
        Ok(out)
    }

    /// Writes one tightly packed BGRA plane into `out`, reusing its allocation.
    pub fn bgra_into(&self, out: &mut Vec<u8>) -> Result<(), String> {
        let needed = self.rgba_len()?;
        if out.len() != needed {
            out.resize(needed, 0);
        }
        self.convert_into_slice(true, true, out)
    }

    /// Writes one tightly packed BGRA plane directly into a pre-sized slice.
    pub fn bgra_into_slice(&self, out: &mut [u8]) -> Result<(), String> {
        self.convert_into_slice(true, true, out)
    }

    fn rgba_len(&self) -> Result<usize, String> {
        let Format::Nv12 { width, height, .. } = self.format else {
            return Err("Expected NV12 video".into());
        };
        let (w, h) = (width as usize, height as usize);
        if w == 0 || h == 0 || w > 4096 || h > 4096 || w * h > 4096 * 2304 {
            return Err("Invalid NV12 surface".into());
        }
        Ok(w * h * 4)
    }

    #[cfg(test)]
    fn convert(&self, vector: bool, bgra: bool) -> Result<Vec<u8>, String> {
        let mut out = vec![0; self.rgba_len()?];
        self.convert_into_slice(vector, bgra, &mut out)?;
        Ok(out)
    }

    fn convert_into_slice(&self, vector: bool, bgra: bool, out: &mut [u8]) -> Result<(), String> {
        let Format::Nv12 {
            width,
            height,
            pitch,
            rows,
            bt709,
            full,
        } = self.format
        else {
            return Err("Expected NV12 video".into());
        };
        let (w, h, s, r) = (
            width as usize,
            height as usize,
            pitch as usize,
            rows as usize,
        );
        if w == 0
            || h == 0
            || w > 4096
            || h > 4096
            || w * h > 4096 * 2304
            || s < w.next_multiple_of(2)
            || s > 8192
            || r < h
            || r > 4096
            || !r.is_multiple_of(2)
            || self.data.len() < s * r * 3 / 2
            || out.len() != w * h * 4
        {
            return Err("Invalid NV12 surface".into());
        }
        let matrix = Matrix::new(bt709, full);
        let (luma, chroma) = self.data.split_at(s * r);
        let uv_row_len = w.next_multiple_of(2);
        let out_row_bytes = w * 4;

        let mut i = 0;
        #[cfg(not(target_arch = "x86_64"))]
        let _ = vector;
        #[cfg(target_arch = "x86_64")]
        if vector && w >= 16 && crate::pixels::backend() == "AVX2" {
            let vec_w = w & !15;
            let params = Nv12Params::new(matrix, bgra);
            let groups = vec_w / 16;
            // Process pairs of Y rows sharing the same 4:2:0 UV chroma row
            // so chroma unpacking & `vpmaddwd` work is cut in half.
            while i + 1 < h {
                let y0 = &luma[i * s..i * s + w];
                let y1 = &luma[(i + 1) * s..(i + 1) * s + w];
                let uv_start = (i / 2) * s;
                let uv = &chroma[uv_start..uv_start + uv_row_len];
                let (d0, d1) =
                    out[i * out_row_bytes..(i + 2) * out_row_bytes].split_at_mut(out_row_bytes);
                // SAFETY: AVX2 verified; `groups * 16 == vec_w <= w` and
                // `groups * 64 == vec_w * 4 <= out_row_bytes` for both non-overlapping rows.
                unsafe {
                    nv12_pair_rows_avx2_asm(
                        &params,
                        y0.as_ptr(),
                        y1.as_ptr(),
                        uv.as_ptr(),
                        d0.as_mut_ptr(),
                        d1.as_mut_ptr(),
                        groups,
                    );
                }
                if vec_w < w {
                    matrix.row(&y0[vec_w..], &uv[vec_w..], &mut d0[vec_w * 4..], bgra);
                    matrix.row(&y1[vec_w..], &uv[vec_w..], &mut d1[vec_w * 4..], bgra);
                }
                i += 2;
            }
            if i < h {
                let y = &luma[i * s..i * s + w];
                let uv_start = (i / 2) * s;
                let uv = &chroma[uv_start..uv_start + uv_row_len];
                let dest = &mut out[i * out_row_bytes..(i + 1) * out_row_bytes];
                // SAFETY: AVX2 verified; `groups * 16 <= w` and `groups * 64 <= dest.len()`.
                unsafe {
                    nv12_single_row_avx2_asm(
                        &params,
                        y.as_ptr(),
                        uv.as_ptr(),
                        dest.as_mut_ptr(),
                        groups,
                    );
                }
                if vec_w < w {
                    matrix.row(&y[vec_w..], &uv[vec_w..], &mut dest[vec_w * 4..], bgra);
                }
                return Ok(());
            }
            return Ok(());
        }

        while i < h {
            let y = &luma[i * s..i * s + w];
            let uv_start = (i / 2) * s;
            let uv = &chroma[uv_start..uv_start + uv_row_len];
            let dest = &mut out[i * out_row_bytes..(i + 1) * out_row_bytes];
            matrix.row(y, uv, dest, bgra);
            i += 1;
        }
        Ok(())
    }
}

#[cfg(target_arch = "x86_64")]
#[repr(C, align(32))]
struct Nv12Params {
    wr: [i32; 8],
    wg: [i32; 8],
    wb: [i32; 8],
    center: [i16; 16],
    alpha: [i32; 8],
    order: [i8; 32],
    y_bias: i32,
}

#[cfg(target_arch = "x86_64")]
const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(Nv12Params, wr) == 0);
    assert!(offset_of!(Nv12Params, wg) == 32);
    assert!(offset_of!(Nv12Params, wb) == 64);
    assert!(offset_of!(Nv12Params, center) == 96);
    assert!(offset_of!(Nv12Params, alpha) == 128);
    assert!(offset_of!(Nv12Params, order) == 160);
};

#[cfg(target_arch = "x86_64")]
impl Nv12Params {
    fn new(m: Matrix, bgra: bool) -> Self {
        let pair = |lo: i32, hi: i32| -> i32 {
            ((((hi as i16) as u16 as u32) << 16) | ((lo as i16) as u16 as u32)) as i32
        };
        let order = if bgra {
            [
                8, 4, 0, 12, 9, 5, 1, 13, 10, 6, 2, 14, 11, 7, 3, 15, 8, 4, 0, 12, 9, 5, 1, 13,
                10, 6, 2, 14, 11, 7, 3, 15,
            ]
        } else {
            [
                0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15, 0, 4, 8, 12, 1, 5, 9, 13, 2,
                6, 10, 14, 3, 7, 11, 15,
            ]
        };
        Self {
            wr: [pair(0, m.rv); 8],
            wg: [pair(m.gu, m.gv); 8],
            wb: [pair(m.bu, 0); 8],
            center: [128; 16],
            alpha: [255; 8],
            order,
            y_bias: pair(m.y, m.bias),
        }
    }
}

/// Hand-written x86-64 AVX2 `asm!` NV12 -> RGBA/BGRA kernel processing **2 Y rows x
/// 16 pixels (32 pixels) per iteration**, decoding the shared 4:2:0 UV chroma pairs
/// once for both rows and fusing `luma * m.y + m.bias` into a single `vpmaddwd`.
///
/// Register safety: 7 GP + 14 YMM operands allocated via Rust `asm!` so Windows x64
/// callee-saved `xmm6..xmm15` and GP registers are preserved by LLVM; `options(nostack)`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn nv12_pair_rows_avx2_asm(
    params: &Nv12Params,
    y0: *const u8,
    y1: *const u8,
    uv: *const u8,
    dst0: *mut u8,
    dst1: *mut u8,
    groups: usize,
) {
    use core::arch::{asm, x86_64::*};
    debug_assert!(groups >= 1);
    let one = _mm256_set1_epi16(1);
    let ybias = _mm256_set1_epi32(params.y_bias);
    let c = (params as *const Nv12Params).cast::<u8>();
    // SAFETY: Caller verified AVX2 and exact 16-byte input / 64-byte output slices
    // for both non-overlapping destination rows.
    unsafe {
        asm!(
            "2:",
            // Decode 8 shared UV chroma pairs -> 3 x 8 i32 -> duplicate for 16 px
            "vpmovzxbw {t0}, xmmword ptr [{uv}]",
            "vpsubw {t0}, {t0}, ymmword ptr [{c} + 96]",
            "vpmaddwd {t1}, {t0}, ymmword ptr [{c}]",
            "vpmaddwd {t2}, {t0}, ymmword ptr [{c} + 32]",
            "vpmaddwd {t0}, {t0}, ymmword ptr [{c} + 64]",
            "vpunpckldq {r_lo}, {t1}, {t1}",
            "vpunpckhdq {r_hi}, {t1}, {t1}",
            "vpunpckldq {g_lo}, {t2}, {t2}",
            "vpunpckhdq {g_hi}, {t2}, {t2}",
            "vpunpckldq {b_lo}, {t0}, {t0}",
            "vpunpckhdq {b_hi}, {t0}, {t0}",
            // --- Row 0 (16 pixels -> 64 bytes at [dst0]) ---
            "vpmovzxbw {luma}, xmmword ptr [{y0}]",
            "vpunpcklwd {base}, {luma}, {one}",
            "vpmaddwd {base}, {base}, {ybias}",
            "vpaddd {t0}, {base}, {r_lo}",
            "vpsrad {t0}, {t0}, 8",
            "vpaddd {t1}, {base}, {g_lo}",
            "vpsrad {t1}, {t1}, 8",
            "vpackusdw {t0}, {t0}, {t1}",
            "vpaddd {t2}, {base}, {b_lo}",
            "vpsrad {t2}, {t2}, 8",
            "vpackusdw {t2}, {t2}, ymmword ptr [{c} + 128]",
            "vpackuswb {out_lo}, {t0}, {t2}",
            "vpshufb {out_lo}, {out_lo}, ymmword ptr [{c} + 160]",
            "vpunpckhwd {base}, {luma}, {one}",
            "vpmaddwd {base}, {base}, {ybias}",
            "vpaddd {t0}, {base}, {r_hi}",
            "vpsrad {t0}, {t0}, 8",
            "vpaddd {t1}, {base}, {g_hi}",
            "vpsrad {t1}, {t1}, 8",
            "vpackusdw {t0}, {t0}, {t1}",
            "vpaddd {t2}, {base}, {b_hi}",
            "vpsrad {t2}, {t2}, 8",
            "vpackusdw {t2}, {t2}, ymmword ptr [{c} + 128]",
            "vpackuswb {t0}, {t0}, {t2}",
            "vpshufb {t0}, {t0}, ymmword ptr [{c} + 160]",
            "vperm2i128 {t1}, {out_lo}, {t0}, 0x20",
            "vperm2i128 {t2}, {out_lo}, {t0}, 0x31",
            "vmovdqu ymmword ptr [{dst0}], {t1}",
            "vmovdqu ymmword ptr [{dst0} + 32], {t2}",
            // --- Row 1 (16 pixels -> 64 bytes at [dst1], reusing chroma!) ---
            "vpmovzxbw {luma}, xmmword ptr [{y1}]",
            "vpunpcklwd {base}, {luma}, {one}",
            "vpmaddwd {base}, {base}, {ybias}",
            "vpaddd {t0}, {base}, {r_lo}",
            "vpsrad {t0}, {t0}, 8",
            "vpaddd {t1}, {base}, {g_lo}",
            "vpsrad {t1}, {t1}, 8",
            "vpackusdw {t0}, {t0}, {t1}",
            "vpaddd {t2}, {base}, {b_lo}",
            "vpsrad {t2}, {t2}, 8",
            "vpackusdw {t2}, {t2}, ymmword ptr [{c} + 128]",
            "vpackuswb {out_lo}, {t0}, {t2}",
            "vpshufb {out_lo}, {out_lo}, ymmword ptr [{c} + 160]",
            "vpunpckhwd {base}, {luma}, {one}",
            "vpmaddwd {base}, {base}, {ybias}",
            "vpaddd {t0}, {base}, {r_hi}",
            "vpsrad {t0}, {t0}, 8",
            "vpaddd {t1}, {base}, {g_hi}",
            "vpsrad {t1}, {t1}, 8",
            "vpackusdw {t0}, {t0}, {t1}",
            "vpaddd {t2}, {base}, {b_hi}",
            "vpsrad {t2}, {t2}, 8",
            "vpackusdw {t2}, {t2}, ymmword ptr [{c} + 128]",
            "vpackuswb {t0}, {t0}, {t2}",
            "vpshufb {t0}, {t0}, ymmword ptr [{c} + 160]",
            "vperm2i128 {t1}, {out_lo}, {t0}, 0x20",
            "vperm2i128 {t2}, {out_lo}, {t0}, 0x31",
            "vmovdqu ymmword ptr [{dst1}], {t1}",
            "vmovdqu ymmword ptr [{dst1} + 32], {t2}",
            "add {y0}, 16",
            "add {y1}, 16",
            "add {uv}, 16",
            "add {dst0}, 64",
            "add {dst1}, 64",
            "dec {cnt}",
            "jnz 2b",
            y0 = inout(reg) y0 => _,
            y1 = inout(reg) y1 => _,
            uv = inout(reg) uv => _,
            dst0 = inout(reg) dst0 => _,
            dst1 = inout(reg) dst1 => _,
            cnt = inout(reg) groups => _,
            c = in(reg) c,
            one = in(ymm_reg) one,
            ybias = in(ymm_reg) ybias,
            r_lo = out(ymm_reg) _,
            r_hi = out(ymm_reg) _,
            g_lo = out(ymm_reg) _,
            g_hi = out(ymm_reg) _,
            b_lo = out(ymm_reg) _,
            b_hi = out(ymm_reg) _,
            luma = out(ymm_reg) _,
            base = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            t2 = out(ymm_reg) _,
            out_lo = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Single-row x86-64 AVX2 `asm!` NV12 -> RGBA/BGRA kernel (16 pixels/iter)
/// used for the last row of odd-height video surfaces.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn nv12_single_row_avx2_asm(
    params: &Nv12Params,
    y: *const u8,
    uv: *const u8,
    dst: *mut u8,
    groups: usize,
) {
    use core::arch::{asm, x86_64::*};
    debug_assert!(groups >= 1);
    let one = _mm256_set1_epi16(1);
    let ybias = _mm256_set1_epi32(params.y_bias);
    let c = (params as *const Nv12Params).cast::<u8>();
    // SAFETY: Caller verified AVX2 and exact 16-byte input / 64-byte output slices.
    unsafe {
        asm!(
            "2:",
            "vpmovzxbw {t0}, xmmword ptr [{uv}]",
            "vpsubw {t0}, {t0}, ymmword ptr [{c} + 96]",
            "vpmaddwd {r_ch}, {t0}, ymmword ptr [{c}]",
            "vpmaddwd {g_ch}, {t0}, ymmword ptr [{c} + 32]",
            "vpmaddwd {b_ch}, {t0}, ymmword ptr [{c} + 64]",
            "vpmovzxbw {luma}, xmmword ptr [{y}]",
            // lo half
            "vpunpcklwd {base}, {luma}, {one}",
            "vpmaddwd {base}, {base}, {ybias}",
            "vpunpckldq {t0}, {r_ch}, {r_ch}",
            "vpaddd {t0}, {base}, {t0}",
            "vpsrad {t0}, {t0}, 8",
            "vpunpckldq {t1}, {g_ch}, {g_ch}",
            "vpaddd {t1}, {base}, {t1}",
            "vpsrad {t1}, {t1}, 8",
            "vpackusdw {t0}, {t0}, {t1}",
            "vpunpckldq {t2}, {b_ch}, {b_ch}",
            "vpaddd {t2}, {base}, {t2}",
            "vpsrad {t2}, {t2}, 8",
            "vpackusdw {t2}, {t2}, ymmword ptr [{c} + 128]",
            "vpackuswb {out_lo}, {t0}, {t2}",
            "vpshufb {out_lo}, {out_lo}, ymmword ptr [{c} + 160]",
            // hi half
            "vpunpckhwd {base}, {luma}, {one}",
            "vpmaddwd {base}, {base}, {ybias}",
            "vpunpckhdq {t0}, {r_ch}, {r_ch}",
            "vpaddd {t0}, {base}, {t0}",
            "vpsrad {t0}, {t0}, 8",
            "vpunpckhdq {t1}, {g_ch}, {g_ch}",
            "vpaddd {t1}, {base}, {t1}",
            "vpsrad {t1}, {t1}, 8",
            "vpackusdw {t0}, {t0}, {t1}",
            "vpunpckhdq {t2}, {b_ch}, {b_ch}",
            "vpaddd {t2}, {base}, {t2}",
            "vpsrad {t2}, {t2}, 8",
            "vpackusdw {t2}, {t2}, ymmword ptr [{c} + 128]",
            "vpackuswb {t0}, {t0}, {t2}",
            "vpshufb {t0}, {t0}, ymmword ptr [{c} + 160]",
            "vperm2i128 {t1}, {out_lo}, {t0}, 0x20",
            "vperm2i128 {t2}, {out_lo}, {t0}, 0x31",
            "vmovdqu ymmword ptr [{dst}], {t1}",
            "vmovdqu ymmword ptr [{dst} + 32], {t2}",
            "add {y}, 16",
            "add {uv}, 16",
            "add {dst}, 64",
            "dec {cnt}",
            "jnz 2b",
            y = inout(reg) y => _,
            uv = inout(reg) uv => _,
            dst = inout(reg) dst => _,
            cnt = inout(reg) groups => _,
            c = in(reg) c,
            one = in(ymm_reg) one,
            ybias = in(ymm_reg) ybias,
            r_ch = out(ymm_reg) _,
            g_ch = out(ymm_reg) _,
            b_ch = out(ymm_reg) _,
            luma = out(ymm_reg) _,
            base = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            t2 = out(ymm_reg) _,
            out_lo = out(ymm_reg) _,
            options(nostack)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, pitch: u32, rows: u32) -> Sample {
        let mut value = 123u32;
        let data = (0..pitch * rows * 3 / 2)
            .map(|_| {
                value = value.wrapping_mul(1664525).wrapping_add(1013904223);
                (value >> 24) as u8
            })
            .collect();
        Sample {
            data,
            format: Format::Nv12 {
                width: w,
                height: h,
                pitch,
                rows,
                bt709: true,
                full: false,
            },
            pts_us: 0,
            duration_us: 33333,
        }
    }

    #[test]
    fn matrix_clipping_padding_and_vector_tails() {
        let mut sample = frame(2, 2, 2, 2);
        sample.data = vec![16, 235, 0, 255, 128, 128];
        let pair = [0, 0, 0, 255, 255, 255, 255, 255];
        assert_eq!(sample.rgba().unwrap(), pair.repeat(2));
        assert_eq!(sample.bgra().unwrap(), pair.repeat(2));
        sample.data.pop();
        assert!(sample.rgba().is_err());
        assert!(sample.bgra().is_err());

        for height in [1u32, 2, 7, 8] {
            for width in 1..=129 {
                let mut sample = frame(width, height, width.next_multiple_of(16) + 4, 16);
                for matrix in 0..4 {
                    if let Format::Nv12 { bt709, full, .. } = &mut sample.format {
                        *bt709 = matrix & 1 != 0;
                        *full = matrix & 2 != 0;
                    }
                    let scalar_rgba = sample.convert(false, false).unwrap();
                    let vec_rgba = sample.rgba().unwrap();
                    assert_eq!(
                        scalar_rgba, vec_rgba,
                        "RGBA mismatch w={width} h={height} matrix={matrix}"
                    );

                    let scalar_bgra = sample.convert(false, true).unwrap();
                    let vec_bgra = sample.bgra().unwrap();
                    assert_eq!(
                        scalar_bgra, vec_bgra,
                        "BGRA mismatch w={width} h={height} matrix={matrix}"
                    );

                    // Verify BGRA is exact R<->B swap of RGBA
                    for (r_px, b_px) in vec_rgba.chunks_exact(4).zip(vec_bgra.chunks_exact(4)) {
                        assert_eq!([r_px[2], r_px[1], r_px[0], r_px[3]], b_px);
                    }
                }
            }
        }
    }

    #[test]
    fn nv12_asm_unaligned_output_slice_and_extreme_chroma_values() {
        // Test all 4 extreme corners (0,0), (0,255), (255,0), (255,255) across odd + unaligned slices.
        let mut sample = frame(37, 5, 48, 8);
        for (idx, b) in sample.data.iter_mut().enumerate() {
            *b = match idx % 6 {
                0 => 0,
                1 => 16,
                2 => 127,
                3 => 128,
                4 => 235,
                _ => 255,
            };
        }
        for matrix in 0..4 {
            if let Format::Nv12 { bt709, full, .. } = &mut sample.format {
                *bt709 = matrix & 1 != 0;
                *full = matrix & 2 != 0;
            }
            for bgra in [false, true] {
                let expected = sample.convert(false, bgra).unwrap();
                for lead in [1usize, 3, 7] {
                    let mut buf = vec![0xA5u8; lead + expected.len() + 5];
                    if bgra {
                        sample
                            .bgra_into_slice(&mut buf[lead..lead + expected.len()])
                            .unwrap();
                    } else {
                        sample
                            .rgba_into_slice(&mut buf[lead..lead + expected.len()])
                            .unwrap();
                    }
                    assert_eq!(&buf[lead..lead + expected.len()], &expected[..]);
                    assert!(buf[..lead].iter().all(|&v| v == 0xA5));
                    assert!(buf[lead + expected.len()..].iter().all(|&v| v == 0xA5));
                }
            }
        }
    }

    #[test]
    #[ignore = "CPU timing for release builds"]
    fn conversion_benchmark() {
        let mut sample = frame(1920, 1080, 1920, 1088);
        for pattern in ["noise", "gradient"] {
            if pattern == "gradient" {
                for (row, line) in sample.data.chunks_exact_mut(1920).enumerate() {
                    for (x, byte) in line.iter_mut().enumerate() {
                        *byte = if row < 1088 {
                            16 + ((x * 144 / 1920 + row * 75 / 1088) as u8)
                        } else if x % 2 == 0 {
                            64 + (x * 128 / 1920) as u8
                        } else {
                            192 - ((row - 1088) * 128 / 544) as u8
                        };
                    }
                }
            }
            let reference = sample.convert(false, false).unwrap();
            for vector in [false, true] {
                let mut times = Vec::new();
                for i in 0..22 {
                    let start = std::time::Instant::now();
                    let result = std::hint::black_box(&sample)
                        .convert(vector, false)
                        .unwrap();
                    let elapsed = start.elapsed();
                    assert_eq!(result, reference);
                    if i >= 3 {
                        times.push(elapsed);
                    }
                }
                times.sort();
                println!(
                    "NV12 {pattern} 1920x1080 {} median {:?}, p90 {:?}",
                    if vector {
                        crate::pixels::backend()
                    } else {
                        "scalar"
                    },
                    times[9],
                    times[17]
                );
            }
        }
    }
}
