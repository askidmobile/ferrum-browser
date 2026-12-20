//! Hand-written x86-64 AVX2 `core::arch::asm!` rasterization & blitting kernels.
//!
//! ABI & Register Safety (Windows x64 / System V):
//! - Every `asm!` block allocates ALL general-purpose (`reg`) and vector (`ymm_reg`)
//!   operands through Rust's inline-assembly register allocator.
//! - On Windows x64 (`xmm6..xmm15`, `rbx, rbp, rdi, rsi, r12..r15` callee-saved),
//!   LLVM automatically saves/restores every callee-saved register it assigns in
//!   the enclosing `#[target_feature(enable = "avx2")]` function prologue/epilogue
//!   and emits `vzeroupper` before returning to non-AVX2 callers.
//! - Every `asm!` block uses `options(nostack)` (never modifies `rsp`), keeps
//!   total GP operands `<= 7` and YMM operands `<= 12`, and never aliases `in`
//!   constants with mutated `out` scratch registers.
//! - Every kernel matches the portable scalar implementation bit-for-bit.

use core::arch::{asm, x86_64::*};
use core::mem::{offset_of, size_of};

use super::Sample;

const _: () = {
    assert!(size_of::<Sample>() == 24);
    assert!(offset_of!(Sample, left) == 0);
    assert!(offset_of!(Sample, right) == 8);
    assert!(offset_of!(Sample, mix) == 16);
};

/// Unrolled 128-byte/iter (`4 x vmovdqu`) solid `u32` fill + 32-byte tail.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `dst.len()` must be a non-zero multiple of 8 (`u32` pixels = 32 bytes).
#[target_feature(enable = "avx2")]
pub(super) unsafe fn fill_solid_u32_avx2_asm(dst: &mut [u32], pixel: u32) {
    debug_assert!(!dst.is_empty() && dst.len().is_multiple_of(8));
    let val = _mm256_set1_epi32(pixel as i32);
    let ptr = dst.as_mut_ptr();
    let end32 = ptr.wrapping_add(dst.len());
    let end128 = ptr.wrapping_add(dst.len() & !31);
    // SAFETY: AVX2 verified by caller; `ptr..end32` is an exclusive valid slice
    // of exact 32-byte chunks, and `end128 <= end32`.
    unsafe {
        asm!(
            "cmp {ptr}, {end128}",
            "jae 3f",
            "2:",
            "vmovdqu ymmword ptr [{ptr}], {val}",
            "vmovdqu ymmword ptr [{ptr} + 32], {val}",
            "vmovdqu ymmword ptr [{ptr} + 64], {val}",
            "vmovdqu ymmword ptr [{ptr} + 96], {val}",
            "add {ptr}, 128",
            "cmp {ptr}, {end128}",
            "jb 2b",
            "3:",
            "cmp {ptr}, {end32}",
            "jae 4f",
            "vmovdqu ymmword ptr [{ptr}], {val}",
            "add {ptr}, 32",
            "jmp 3b",
            "4:",
            ptr = inout(reg) ptr => _,
            end128 = in(reg) end128,
            end32 = in(reg) end32,
            val = in(ymm_reg) val,
            options(nostack)
        );
    }
}

/// 2x-unrolled (16 px/iter + 8-px tail) constant-color straight-alpha blend
/// over a premultiplied BGRA scanline.
///
/// Uses `vpmulhuw(x + 128, 257)` which is mathematically identical to both
/// `(x + 128 + ((x + 128) >> 8)) >> 8` and `(x + 127) / 255` for all `0..=65025`.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `row.len()` must be a non-zero multiple of 8.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn fill_alpha_span_avx2_asm(row: &mut [u32], [r, g, b, a]: [u8; 4]) {
    debug_assert!(!row.is_empty() && row.len().is_multiple_of(8));
    let term = |v: u8| (u16::from(v) * u16::from(a) + 128) as i16;
    let source = _mm256_setr_epi16(
        term(b),
        term(g),
        term(r),
        term(255),
        term(b),
        term(g),
        term(r),
        term(255),
        term(b),
        term(g),
        term(r),
        term(255),
        term(b),
        term(g),
        term(r),
        term(255),
    );
    let inverse = _mm256_set1_epi16(i16::from(255 - a));
    let zero = _mm256_setzero_si256();
    let divisor = _mm256_set1_epi16(257);
    let ptr = row.as_mut_ptr();
    let end8 = ptr.wrapping_add(row.len());
    let end16 = ptr.wrapping_add(row.len() & !15);
    // SAFETY: AVX2 verified; `ptr..end8` is an exclusive valid slice of 32-byte
    // pixel groups, and `end16 <= end8`.
    unsafe {
        asm!(
            "cmp {ptr}, {end16}",
            "jae 3f",
            "2:",
            "vmovdqu {p0}, ymmword ptr [{ptr}]",
            "vmovdqu {p1}, ymmword ptr [{ptr} + 32]",
            "vpunpcklbw {lo0}, {p0}, {zero}",
            "vpunpckhbw {hi0}, {p0}, {zero}",
            "vpunpcklbw {lo1}, {p1}, {zero}",
            "vpunpckhbw {hi1}, {p1}, {zero}",
            "vpmullw {lo0}, {lo0}, {inverse}",
            "vpmullw {hi0}, {hi0}, {inverse}",
            "vpmullw {lo1}, {lo1}, {inverse}",
            "vpmullw {hi1}, {hi1}, {inverse}",
            "vpaddw {lo0}, {lo0}, {source}",
            "vpaddw {hi0}, {hi0}, {source}",
            "vpaddw {lo1}, {lo1}, {source}",
            "vpaddw {hi1}, {hi1}, {source}",
            "vpmulhuw {lo0}, {lo0}, {divisor}",
            "vpmulhuw {hi0}, {hi0}, {divisor}",
            "vpmulhuw {lo1}, {lo1}, {divisor}",
            "vpmulhuw {hi1}, {hi1}, {divisor}",
            "vpackuswb {p0}, {lo0}, {hi0}",
            "vpackuswb {p1}, {lo1}, {hi1}",
            "vmovdqu ymmword ptr [{ptr}], {p0}",
            "vmovdqu ymmword ptr [{ptr} + 32], {p1}",
            "add {ptr}, 64",
            "cmp {ptr}, {end16}",
            "jb 2b",
            "3:",
            "cmp {ptr}, {end8}",
            "jae 4f",
            "vmovdqu {p0}, ymmword ptr [{ptr}]",
            "vpunpcklbw {lo0}, {p0}, {zero}",
            "vpunpckhbw {hi0}, {p0}, {zero}",
            "vpmullw {lo0}, {lo0}, {inverse}",
            "vpmullw {hi0}, {hi0}, {inverse}",
            "vpaddw {lo0}, {lo0}, {source}",
            "vpaddw {hi0}, {hi0}, {source}",
            "vpmulhuw {lo0}, {lo0}, {divisor}",
            "vpmulhuw {hi0}, {hi0}, {divisor}",
            "vpackuswb {p0}, {lo0}, {hi0}",
            "vmovdqu ymmword ptr [{ptr}], {p0}",
            "4:",
            ptr = inout(reg) ptr => _,
            end16 = in(reg) end16,
            end8 = in(reg) end8,
            zero = in(ymm_reg) zero,
            source = in(ymm_reg) source,
            inverse = in(ymm_reg) inverse,
            divisor = in(ymm_reg) divisor,
            p0 = out(ymm_reg) _,
            lo0 = out(ymm_reg) _,
            hi0 = out(ymm_reg) _,
            p1 = out(ymm_reg) _,
            lo1 = out(ymm_reg) _,
            hi1 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Straight RGBA `[r, g, b, a]` source-over compositing onto premultiplied BGRA
/// `u32` pixels (8 pixels/iter) with fast skip for transparent chunks and direct
/// swizzled store for opaque chunks.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `row.len()` must be a non-zero multiple of 8 and `rgba.len() == row.len() * 4`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn composite_rgba_avx2_asm(row: &mut [u32], rgba: &[u8]) {
    debug_assert!(!row.is_empty() && row.len().is_multiple_of(8) && rgba.len() == row.len() * 4);
    let zero = _mm256_setzero_si256();
    let opaque = _mm256_set1_epi32(-0x1000000);
    let swap = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11,
        14, 13, 12, 15,
    );
    let alpha = _mm256_setr_epi8(
        3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15, 3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11,
        11, 15, 15, 15, 15,
    );
    let c128 = _mm256_set1_epi16(128);
    let c257 = _mm256_set1_epi16(257);
    let region = row.as_mut_ptr_range();
    let dst = region.start;
    let end = region.end;
    let src = rgba.as_ptr();
    // SAFETY: AVX2 verified; non-aliasing `dst..end` and matching `src` slice
    // consist of complete 32-byte chunks.
    unsafe {
        asm!(
            "2:",
            "vmovdqu {t0}, ymmword ptr [{src}]",
            "vptest {t0}, {opaque}",
            "jz 4f",
            "vpshufb {t1}, {t0}, {swap}",
            "jc 3f",
            "vmovdqu {t2}, ymmword ptr [{dst}]",
            "vpshufb {t0}, {t0}, {alpha}",
            "vpor {t1}, {t1}, {opaque}",
            "vpunpcklbw {t3}, {t1}, {zero}",
            "vpunpcklbw {t4}, {t0}, {zero}",
            "vpmullw {t3}, {t3}, {t4}",
            "vpcmpeqd {t5}, {t5}, {t5}",
            "vpxor {t4}, {t0}, {t5}",
            "vpunpcklbw {t4}, {t4}, {zero}",
            "vpunpcklbw {t5}, {t2}, {zero}",
            "vpmullw {t4}, {t4}, {t5}",
            "vpaddw {t3}, {t3}, {t4}",
            "vpaddw {t3}, {t3}, {c128}",
            "vpmulhuw {t3}, {t3}, {c257}",
            "vpunpckhbw {t4}, {t1}, {zero}",
            "vpunpckhbw {t5}, {t0}, {zero}",
            "vpmullw {t4}, {t4}, {t5}",
            "vpcmpeqd {t5}, {t5}, {t5}",
            "vpxor {t0}, {t0}, {t5}",
            "vpunpckhbw {t0}, {t0}, {zero}",
            "vpunpckhbw {t2}, {t2}, {zero}",
            "vpmullw {t0}, {t0}, {t2}",
            "vpaddw {t4}, {t4}, {t0}",
            "vpaddw {t4}, {t4}, {c128}",
            "vpmulhuw {t4}, {t4}, {c257}",
            "vpackuswb {t3}, {t3}, {t4}",
            "vmovdqu ymmword ptr [{dst}], {t3}",
            "jmp 4f",
            "3:",
            "vmovdqu ymmword ptr [{dst}], {t1}",
            "4:",
            "add {src}, 32",
            "add {dst}, 32",
            "cmp {dst}, {end}",
            "jb 2b",
            dst = inout(reg) dst => _,
            src = inout(reg) src => _,
            end = in(reg) end,
            zero = in(ymm_reg) zero,
            opaque = in(ymm_reg) opaque,
            swap = in(ymm_reg) swap,
            alpha = in(ymm_reg) alpha,
            c128 = in(ymm_reg) c128,
            c257 = in(ymm_reg) c257,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            t2 = out(ymm_reg) _,
            t3 = out(ymm_reg) _,
            t4 = out(ymm_reg) _,
            t5 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Premultiplied BGRA source-over compositing (8 pixels/iter) with extra layer
/// opacity `alpha` (`1..=255`). Splits the `alpha == 255` fast path from the
/// scaled `alpha < 255` path to avoid per-iteration branches.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `dst.len()` must be a non-zero multiple of 8 and `dst.len() == src.len()`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn composite_premul_avx2_asm(dst: &mut [u32], src: &[u32], alpha: u8) {
    debug_assert!(!dst.is_empty() && dst.len().is_multiple_of(8) && dst.len() == src.len());
    let zero = _mm256_setzero_si256();
    let opaque = _mm256_set1_epi32(-0x0100_0000);
    let all_ones = _mm256_set1_epi32(-1);
    let c128 = _mm256_set1_epi16(128);
    let c257 = _mm256_set1_epi16(257);
    let alpha_shuf = _mm256_setr_epi8(
        3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15, 3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11,
        11, 15, 15, 15, 15,
    );
    let region = dst.as_mut_ptr_range();
    let dptr = region.start;
    let end = region.end;
    let sptr = src.as_ptr();

    if alpha == 255 {
        // SAFETY: AVX2 verified; non-aliasing slices of complete 32-byte chunks.
        unsafe {
            asm!(
                "2:",
                "vmovdqu {vfg}, ymmword ptr [{src}]",
                "vptest {vfg}, {opaque}",
                "jz 4f",
                "jc 3f",
                "vmovdqu {vdst}, ymmword ptr [{dst}]",
                "vpshufb {t2}, {vfg}, {alpha_shuf}",
                "vpcmpeqd {t0}, {t2}, {zero}",
                "vpandn {vfg}, {t0}, {vfg}",
                "vpxor {t2}, {t2}, {all_ones}",
                "vpunpcklbw {t0}, {vdst}, {zero}",
                "vpunpcklbw {t1}, {t2}, {zero}",
                "vpmullw {t0}, {t0}, {t1}",
                "vpaddw {t0}, {t0}, {c128}",
                "vpmulhuw {t0}, {t0}, {c257}",
                "vpunpckhbw {vdst}, {vdst}, {zero}",
                "vpunpckhbw {t2}, {t2}, {zero}",
                "vpmullw {vdst}, {vdst}, {t2}",
                "vpaddw {vdst}, {vdst}, {c128}",
                "vpmulhuw {vdst}, {vdst}, {c257}",
                "vpackuswb {t0}, {t0}, {vdst}",
                "vpaddusb {t0}, {vfg}, {t0}",
                "vmovdqu ymmword ptr [{dst}], {t0}",
                "jmp 4f",
                "3:",
                "vmovdqu ymmword ptr [{dst}], {vfg}",
                "4:",
                "add {src}, 32",
                "add {dst}, 32",
                "cmp {dst}, {end}",
                "jb 2b",
                dst = inout(reg) dptr => _,
                src = inout(reg) sptr => _,
                end = in(reg) end,
                zero = in(ymm_reg) zero,
                opaque = in(ymm_reg) opaque,
                all_ones = in(ymm_reg) all_ones,
                alpha_shuf = in(ymm_reg) alpha_shuf,
                c128 = in(ymm_reg) c128,
                c257 = in(ymm_reg) c257,
                vfg = out(ymm_reg) _,
                vdst = out(ymm_reg) _,
                t0 = out(ymm_reg) _,
                t1 = out(ymm_reg) _,
                t2 = out(ymm_reg) _,
                options(nostack)
            );
        }
        return;
    }

    let valpha = _mm256_set1_epi16(i16::from(alpha));
    // SAFETY: AVX2 verified; non-aliasing slices of complete 32-byte chunks.
    unsafe {
        asm!(
            "2:",
            "vmovdqu {vfg}, ymmword ptr [{src}]",
            "vptest {vfg}, {vfg}",
            "jz 4f",
            "vpunpcklbw {t0}, {vfg}, {zero}",
            "vpunpckhbw {t1}, {vfg}, {zero}",
            "vpmullw {t0}, {t0}, {valpha}",
            "vpmullw {t1}, {t1}, {valpha}",
            "vpaddw {t0}, {t0}, {c128}",
            "vpaddw {t1}, {t1}, {c128}",
            "vpmulhuw {t0}, {t0}, {c257}",
            "vpmulhuw {t1}, {t1}, {c257}",
            "vpackuswb {vfg}, {t0}, {t1}",
            "vptest {vfg}, {opaque}",
            "jz 4f",
            "vmovdqu {vdst}, ymmword ptr [{dst}]",
            "vpshufb {t2}, {vfg}, {alpha_shuf}",
            "vpcmpeqd {t0}, {t2}, {zero}",
            "vpandn {vfg}, {t0}, {vfg}",
            "vpxor {t2}, {t2}, {all_ones}",
            "vpunpcklbw {t0}, {vdst}, {zero}",
            "vpunpcklbw {t1}, {t2}, {zero}",
            "vpmullw {t0}, {t0}, {t1}",
            "vpaddw {t0}, {t0}, {c128}",
            "vpmulhuw {t0}, {t0}, {c257}",
            "vpunpckhbw {vdst}, {vdst}, {zero}",
            "vpunpckhbw {t2}, {t2}, {zero}",
            "vpmullw {vdst}, {vdst}, {t2}",
            "vpaddw {vdst}, {vdst}, {c128}",
            "vpmulhuw {vdst}, {vdst}, {c257}",
            "vpackuswb {t0}, {t0}, {vdst}",
            "vpaddusb {t0}, {vfg}, {t0}",
            "vmovdqu ymmword ptr [{dst}], {t0}",
            "4:",
            "add {src}, 32",
            "add {dst}, 32",
            "cmp {dst}, {end}",
            "jb 2b",
            dst = inout(reg) dptr => _,
            src = inout(reg) sptr => _,
            end = in(reg) end,
            zero = in(ymm_reg) zero,
            opaque = in(ymm_reg) opaque,
            all_ones = in(ymm_reg) all_ones,
            alpha_shuf = in(ymm_reg) alpha_shuf,
            c128 = in(ymm_reg) c128,
            c257 = in(ymm_reg) c257,
            valpha = in(ymm_reg) valpha,
            vfg = out(ymm_reg) _,
            vdst = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            t2 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// 2x-unrolled (16 px/iter + 8-px tail) in-place premultiplied BGRA alpha scale.
/// Used by CSS `filter: opacity(...)`.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `row.len()` must be a non-zero multiple of 8.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scale_premul_row_avx2_asm(row: &mut [u32], alpha: u8) {
    debug_assert!(!row.is_empty() && row.len().is_multiple_of(8));
    let zero = _mm256_setzero_si256();
    let valpha = _mm256_set1_epi16(i16::from(alpha));
    let c128 = _mm256_set1_epi16(128);
    let c257 = _mm256_set1_epi16(257);
    let ptr = row.as_mut_ptr();
    let end8 = ptr.wrapping_add(row.len());
    let end16 = ptr.wrapping_add(row.len() & !15);
    // SAFETY: AVX2 verified; `ptr..end8` is a valid slice of 32-byte chunks.
    unsafe {
        asm!(
            "cmp {ptr}, {end16}",
            "jae 3f",
            "2:",
            "vmovdqu {p0}, ymmword ptr [{ptr}]",
            "vmovdqu {p1}, ymmword ptr [{ptr} + 32]",
            "vpunpcklbw {lo0}, {p0}, {zero}",
            "vpunpckhbw {hi0}, {p0}, {zero}",
            "vpunpcklbw {lo1}, {p1}, {zero}",
            "vpunpckhbw {hi1}, {p1}, {zero}",
            "vpmullw {lo0}, {lo0}, {valpha}",
            "vpmullw {hi0}, {hi0}, {valpha}",
            "vpmullw {lo1}, {lo1}, {valpha}",
            "vpmullw {hi1}, {hi1}, {valpha}",
            "vpaddw {lo0}, {lo0}, {c128}",
            "vpaddw {hi0}, {hi0}, {c128}",
            "vpaddw {lo1}, {lo1}, {c128}",
            "vpaddw {hi1}, {hi1}, {c128}",
            "vpmulhuw {lo0}, {lo0}, {c257}",
            "vpmulhuw {hi0}, {hi0}, {c257}",
            "vpmulhuw {lo1}, {lo1}, {c257}",
            "vpmulhuw {hi1}, {hi1}, {c257}",
            "vpackuswb {p0}, {lo0}, {hi0}",
            "vpackuswb {p1}, {lo1}, {hi1}",
            "vmovdqu ymmword ptr [{ptr}], {p0}",
            "vmovdqu ymmword ptr [{ptr} + 32], {p1}",
            "add {ptr}, 64",
            "cmp {ptr}, {end16}",
            "jb 2b",
            "3:",
            "cmp {ptr}, {end8}",
            "jae 4f",
            "vmovdqu {p0}, ymmword ptr [{ptr}]",
            "vpunpcklbw {lo0}, {p0}, {zero}",
            "vpunpckhbw {hi0}, {p0}, {zero}",
            "vpmullw {lo0}, {lo0}, {valpha}",
            "vpmullw {hi0}, {hi0}, {valpha}",
            "vpaddw {lo0}, {lo0}, {c128}",
            "vpaddw {hi0}, {hi0}, {c128}",
            "vpmulhuw {lo0}, {lo0}, {c257}",
            "vpmulhuw {hi0}, {hi0}, {c257}",
            "vpackuswb {p0}, {lo0}, {hi0}",
            "vmovdqu ymmword ptr [{ptr}], {p0}",
            "4:",
            ptr = inout(reg) ptr => _,
            end16 = in(reg) end16,
            end8 = in(reg) end8,
            zero = in(ymm_reg) zero,
            valpha = in(ymm_reg) valpha,
            c128 = in(ymm_reg) c128,
            c257 = in(ymm_reg) c257,
            p0 = out(ymm_reg) _,
            lo0 = out(ymm_reg) _,
            hi0 = out(ymm_reg) _,
            p1 = out(ymm_reg) _,
            lo1 = out(ymm_reg) _,
            hi1 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

#[repr(C, align(32))]
struct GlyphParams {
    shuf_lo: [i8; 32],
    shuf_hi: [i8; 32],
    shuf_4: [i8; 32],
    valpha: [i16; 16],
    dst_stride_bytes: usize,
    mask_pitch_bytes: usize,
    w8: usize,
    w4: usize,
}

const _: () = {
    assert!(offset_of!(GlyphParams, shuf_lo) == 0);
    assert!(offset_of!(GlyphParams, shuf_hi) == 32);
    assert!(offset_of!(GlyphParams, shuf_4) == 64);
    assert!(offset_of!(GlyphParams, valpha) == 96);
    assert!(offset_of!(GlyphParams, dst_stride_bytes) == 128);
    assert!(offset_of!(GlyphParams, mask_pitch_bytes) == 136);
    assert!(offset_of!(GlyphParams, w8) == 144);
    assert!(offset_of!(GlyphParams, w4) == 152);
};

/// 2D 8-bit coverage mask blitter (8 pixels/iter main loop + 4-pixel SIMD tail)
/// across `height` rows in a single `asm!` invocation.
///
/// When `mask_pitch == 0`, the same single 1D mask row is blitted across all
/// `height` destination rows (used for vertical box-shadow side strips).
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `width >= 4`, `height >= 1`, and both rectangles must fit inside `dst` and
///   `mask` (`mask.len() >= width` when `pitch == 0`).
#[target_feature(enable = "avx2")]
pub(super) unsafe fn glyph_blend_avx2_asm(
    dst: &mut [u32],
    stride: usize,
    mask: &[u8],
    pitch: usize,
    width: usize,
    height: usize,
    [r, g, b, a]: [u8; 4],
) {
    debug_assert!(width >= 4 && height >= 1);
    let params = GlyphParams {
        shuf_lo: [
            0, -1, 0, -1, 0, -1, 0, -1, 1, -1, 1, -1, 1, -1, 1, -1, 4, -1, 4, -1, 4, -1, 4, -1, 5,
            -1, 5, -1, 5, -1, 5, -1,
        ],
        shuf_hi: [
            2, -1, 2, -1, 2, -1, 2, -1, 3, -1, 3, -1, 3, -1, 3, -1, 6, -1, 6, -1, 6, -1, 6, -1, 7,
            -1, 7, -1, 7, -1, 7, -1,
        ],
        shuf_4: [
            0, -1, 0, -1, 0, -1, 0, -1, 1, -1, 1, -1, 1, -1, 1, -1, 2, -1, 2, -1, 2, -1, 2, -1, 3,
            -1, 3, -1, 3, -1, 3, -1,
        ],
        valpha: [i16::from(a); 16],
        dst_stride_bytes: stride * 4,
        mask_pitch_bytes: pitch,
        w8: width & !7,
        w4: width & !3,
    };
    let ink = _mm256_cvtepu8_epi16(_mm_set1_epi32(i32::from_le_bytes([b, g, r, 255])));
    let zero = _mm256_setzero_si256();
    let c128 = _mm256_set1_epi16(128);
    let c257 = _mm256_set1_epi16(257);
    let c255 = _mm256_set1_epi16(255);
    let dst_row = dst.as_mut_ptr();
    let mask_row = mask.as_ptr();
    let p_ptr = (&raw const params).cast::<u8>();

    if a == 255 {
        // SAFETY: AVX2 verified and caller checked both 2D bounds for `w4 <= width`.
        unsafe {
            asm!(
                "2:",
                "xor {x}, {x}",
                "cmp {x}, qword ptr [{c} + 144]",
                "jae 5f",
                "3:",
                "cmp qword ptr [{mask_row} + {x}], 0",
                "je 4f",
                "vpbroadcastq {t0}, qword ptr [{mask_row} + {x}]",
                "vpshufb {op_lo}, {t0}, ymmword ptr [{c}]",
                "vpshufb {op_hi}, {t0}, ymmword ptr [{c} + 32]",
                "vmovdqu {packed}, ymmword ptr [{dst_row} + {x}*4]",
                "vpunpcklbw {lo}, {packed}, {zero}",
                "vpunpckhbw {hi}, {packed}, {zero}",
                "vpsubw {packed}, {c255}, {op_lo}",
                "vpsubw {t0}, {c255}, {op_hi}",
                "vpmullw {lo}, {lo}, {packed}",
                "vpmullw {hi}, {hi}, {t0}",
                "vpmullw {op_lo}, {op_lo}, {ink}",
                "vpmullw {op_hi}, {op_hi}, {ink}",
                "vpaddw {lo}, {lo}, {op_lo}",
                "vpaddw {hi}, {hi}, {op_hi}",
                "vpaddw {lo}, {lo}, {c128}",
                "vpaddw {hi}, {hi}, {c128}",
                "vpmulhuw {lo}, {lo}, {c257}",
                "vpmulhuw {hi}, {hi}, {c257}",
                "vpackuswb {packed}, {lo}, {hi}",
                "vmovdqu ymmword ptr [{dst_row} + {x}*4], {packed}",
                "4:",
                "add {x}, 8",
                "cmp {x}, qword ptr [{c} + 144]",
                "jb 3b",
                "5:",
                "cmp {x}, qword ptr [{c} + 152]",
                "jae 6f",
                "cmp dword ptr [{mask_row} + {x}], 0",
                "je 6f",
                "vpbroadcastd {t0}, dword ptr [{mask_row} + {x}]",
                "vpshufb {op_lo}, {t0}, ymmword ptr [{c} + 64]",
                "vpmovzxbw {lo}, xmmword ptr [{dst_row} + {x}*4]",
                "vpsubw {t0}, {c255}, {op_lo}",
                "vpmullw {lo}, {lo}, {t0}",
                "vpmullw {op_lo}, {op_lo}, {ink}",
                "vpaddw {lo}, {lo}, {op_lo}",
                "vpaddw {lo}, {lo}, {c128}",
                "vpmulhuw {lo}, {lo}, {c257}",
                "vextracti128 {t0:x}, {lo}, 1",
                "vpackuswb {lo:x}, {lo:x}, {t0:x}",
                "vmovdqu xmmword ptr [{dst_row} + {x}*4], {lo:x}",
                "6:",
                "add {dst_row}, qword ptr [{c} + 128]",
                "add {mask_row}, qword ptr [{c} + 136]",
                "dec {rows}",
                "jnz 2b",
                dst_row = inout(reg) dst_row => _,
                mask_row = inout(reg) mask_row => _,
                rows = inout(reg) height => _,
                x = out(reg) _,
                c = in(reg) p_ptr,
                zero = in(ymm_reg) zero,
                ink = in(ymm_reg) ink,
                c128 = in(ymm_reg) c128,
                c257 = in(ymm_reg) c257,
                c255 = in(ymm_reg) c255,
                t0 = out(ymm_reg) _,
                op_lo = out(ymm_reg) _,
                op_hi = out(ymm_reg) _,
                lo = out(ymm_reg) _,
                hi = out(ymm_reg) _,
                packed = out(ymm_reg) _,
                options(nostack)
            );
        }
        return;
    }

    // SAFETY: AVX2 verified and caller checked both 2D bounds for `w4 <= width`.
    unsafe {
        asm!(
            "2:",
            "xor {x}, {x}",
            "cmp {x}, qword ptr [{c} + 144]",
            "jae 5f",
            "3:",
            "cmp qword ptr [{mask_row} + {x}], 0",
            "je 4f",
            "vpbroadcastq {t0}, qword ptr [{mask_row} + {x}]",
            "vpshufb {op_lo}, {t0}, ymmword ptr [{c}]",
            "vpshufb {op_hi}, {t0}, ymmword ptr [{c} + 32]",
            "vpmullw {op_lo}, {op_lo}, ymmword ptr [{c} + 96]",
            "vpmullw {op_hi}, {op_hi}, ymmword ptr [{c} + 96]",
            "vpaddw {op_lo}, {op_lo}, {c128}",
            "vpaddw {op_hi}, {op_hi}, {c128}",
            "vpmulhuw {op_lo}, {op_lo}, {c257}",
            "vpmulhuw {op_hi}, {op_hi}, {c257}",
            "vmovdqu {packed}, ymmword ptr [{dst_row} + {x}*4]",
            "vpunpcklbw {lo}, {packed}, {zero}",
            "vpunpckhbw {hi}, {packed}, {zero}",
            "vpsubw {packed}, {c255}, {op_lo}",
            "vpsubw {t0}, {c255}, {op_hi}",
            "vpmullw {lo}, {lo}, {packed}",
            "vpmullw {hi}, {hi}, {t0}",
            "vpmullw {op_lo}, {op_lo}, {ink}",
            "vpmullw {op_hi}, {op_hi}, {ink}",
            "vpaddw {lo}, {lo}, {op_lo}",
            "vpaddw {hi}, {hi}, {op_hi}",
            "vpaddw {lo}, {lo}, {c128}",
            "vpaddw {hi}, {hi}, {c128}",
            "vpmulhuw {lo}, {lo}, {c257}",
            "vpmulhuw {hi}, {hi}, {c257}",
            "vpackuswb {packed}, {lo}, {hi}",
            "vmovdqu ymmword ptr [{dst_row} + {x}*4], {packed}",
            "4:",
            "add {x}, 8",
            "cmp {x}, qword ptr [{c} + 144]",
            "jb 3b",
            "5:",
            "cmp {x}, qword ptr [{c} + 152]",
            "jae 6f",
            "cmp dword ptr [{mask_row} + {x}], 0",
            "je 6f",
            "vpbroadcastd {t0}, dword ptr [{mask_row} + {x}]",
            "vpshufb {op_lo}, {t0}, ymmword ptr [{c} + 64]",
            "vpmullw {op_lo}, {op_lo}, ymmword ptr [{c} + 96]",
            "vpaddw {op_lo}, {op_lo}, {c128}",
            "vpmulhuw {op_lo}, {op_lo}, {c257}",
            "vpmovzxbw {lo}, xmmword ptr [{dst_row} + {x}*4]",
            "vpsubw {t0}, {c255}, {op_lo}",
            "vpmullw {lo}, {lo}, {t0}",
            "vpmullw {op_lo}, {op_lo}, {ink}",
            "vpaddw {lo}, {lo}, {op_lo}",
            "vpaddw {lo}, {lo}, {c128}",
            "vpmulhuw {lo}, {lo}, {c257}",
            "vextracti128 {t0:x}, {lo}, 1",
            "vpackuswb {lo:x}, {lo:x}, {t0:x}",
            "vmovdqu xmmword ptr [{dst_row} + {x}*4], {lo:x}",
            "6:",
            "add {dst_row}, qword ptr [{c} + 128]",
            "add {mask_row}, qword ptr [{c} + 136]",
            "dec {rows}",
            "jnz 2b",
            dst_row = inout(reg) dst_row => _,
            mask_row = inout(reg) mask_row => _,
            rows = inout(reg) height => _,
            x = out(reg) _,
            c = in(reg) p_ptr,
            zero = in(ymm_reg) zero,
            ink = in(ymm_reg) ink,
            c128 = in(ymm_reg) c128,
            c257 = in(ymm_reg) c257,
            c255 = in(ymm_reg) c255,
            t0 = out(ymm_reg) _,
            op_lo = out(ymm_reg) _,
            op_hi = out(ymm_reg) _,
            lo = out(ymm_reg) _,
            hi = out(ymm_reg) _,
            packed = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Bilinear 2-tap RGBA row resampler (2 RGBA pixels = 8 `f32` lanes per iter).
///
/// Uses exact IEEE-754 `mul + mul + add` and half-up rounding (`vcmpps _CMP_GE_OQ`)
/// with separate rounding points for RGBA and opacity to remain 100% bit-exact
/// with the scalar resampler across ties (`0.5`) and all `opacity` values.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `samples.len()` must be a non-zero even number and `out.len() == samples.len() * 4`.
/// - Every `s.left` and `s.right` in `samples` must satisfy `idx * 4 + 4 <= top.len().min(bottom.len())`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn resample_row_bilinear_avx2_asm(
    out: &mut [u8],
    top: &[u8],
    bottom: &[u8],
    samples: &[Sample],
    ty: f32,
    opacity: f32,
) {
    debug_assert!(!samples.is_empty() && samples.len().is_multiple_of(2));
    debug_assert_eq!(out.len(), samples.len() * 4);
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let vty = _mm256_set1_ps(ty);
    let vinv_y = _mm256_set1_ps(1.0 - ty);
    let out_ptr = out.as_mut_ptr();
    let out_end = out_ptr.wrapping_add(out.len());
    let samp_ptr = samples.as_ptr().cast::<u8>();
    let top_ptr = top.as_ptr();
    let bot_ptr = bottom.as_ptr();

    if opacity == 1.0 {
        // SAFETY: AVX2 verified; caller validated every `Sample.{left,right}` against
        // `top` and `bottom` lengths; `out_ptr..out_end` holds exact 8-byte pixel pairs.
        unsafe {
            asm!(
                "2:",
                "mov {i0}, qword ptr [{samp}]",
                "mov {i1}, qword ptr [{samp} + 24]",
                "vmovd {tl:x}, dword ptr [{top} + {i0}*4]",
                "vpinsrd {tl:x}, {tl:x}, dword ptr [{top} + {i1}*4], 1",
                "vpmovzxbd {tl}, {tl:x}",
                "vcvtdq2ps {tl}, {tl}",
                "vmovd {bl:x}, dword ptr [{bot} + {i0}*4]",
                "vpinsrd {bl:x}, {bl:x}, dword ptr [{bot} + {i1}*4], 1",
                "vpmovzxbd {bl}, {bl:x}",
                "vcvtdq2ps {bl}, {bl}",
                "mov {i0}, qword ptr [{samp} + 8]",
                "mov {i1}, qword ptr [{samp} + 32]",
                "vmovd {tr:x}, dword ptr [{top} + {i0}*4]",
                "vpinsrd {tr:x}, {tr:x}, dword ptr [{top} + {i1}*4], 1",
                "vpmovzxbd {tr}, {tr:x}",
                "vcvtdq2ps {tr}, {tr}",
                "vmovd {br:x}, dword ptr [{bot} + {i0}*4]",
                "vpinsrd {br:x}, {br:x}, dword ptr [{bot} + {i1}*4], 1",
                "vpmovzxbd {br}, {br:x}",
                "vcvtdq2ps {br}, {br}",
                "vbroadcastss {tx:x}, dword ptr [{samp} + 16]",
                "vbroadcastss {inv_x:x}, dword ptr [{samp} + 40]",
                "vinsertf128 {tx}, {tx}, {inv_x:x}, 1",
                "vsubps {inv_x}, {one}, {tx}",
                "vmulps {tl}, {tl}, {inv_x}",
                "vmulps {tr}, {tr}, {tx}",
                "vaddps {tl}, {tl}, {tr}",
                "vmulps {bl}, {bl}, {inv_x}",
                "vmulps {br}, {br}, {tx}",
                "vaddps {bl}, {bl}, {br}",
                "vmulps {tl}, {tl}, {inv_y}",
                "vmulps {bl}, {bl}, {ty}",
                "vaddps {tl}, {tl}, {bl}",
                "vcvttps2dq {bl}, {tl}",
                "vcvtdq2ps {tr}, {bl}",
                "vsubps {tr}, {tl}, {tr}",
                "vcmpps {tr}, {tr}, {half}, 13",
                "vpsubd {bl}, {bl}, {tr}",
                "vextracti128 {tr:x}, {bl}, 1",
                "vpackusdw {bl:x}, {bl:x}, {tr:x}",
                "vpackuswb {bl:x}, {bl:x}, {bl:x}",
                "vmovq qword ptr [{out}], {bl:x}",
                "add {samp}, 48",
                "add {out}, 8",
                "cmp {out}, {end}",
                "jb 2b",
                out = inout(reg) out_ptr => _,
                end = in(reg) out_end,
                samp = inout(reg) samp_ptr => _,
                top = in(reg) top_ptr,
                bot = in(reg) bot_ptr,
                i0 = out(reg) _,
                i1 = out(reg) _,
                one = in(ymm_reg) one,
                half = in(ymm_reg) half,
                ty = in(ymm_reg) vty,
                inv_y = in(ymm_reg) vinv_y,
                tl = out(ymm_reg) _,
                tr = out(ymm_reg) _,
                bl = out(ymm_reg) _,
                br = out(ymm_reg) _,
                tx = out(ymm_reg) _,
                inv_x = out(ymm_reg) _,
                options(nostack)
            );
        }
        return;
    }

    let cov = _mm256_setr_ps(1.0, 1.0, 1.0, opacity, 1.0, 1.0, 1.0, opacity);
    // SAFETY: AVX2 verified; caller validated every `Sample.{left,right}` against
    // `top` and `bottom` lengths; `out_ptr..out_end` holds exact 8-byte pixel pairs.
    unsafe {
        asm!(
            "2:",
            "mov {i0}, qword ptr [{samp}]",
            "mov {i1}, qword ptr [{samp} + 24]",
            "vmovd {tl:x}, dword ptr [{top} + {i0}*4]",
            "vpinsrd {tl:x}, {tl:x}, dword ptr [{top} + {i1}*4], 1",
            "vpmovzxbd {tl}, {tl:x}",
            "vcvtdq2ps {tl}, {tl}",
            "vmovd {bl:x}, dword ptr [{bot} + {i0}*4]",
            "vpinsrd {bl:x}, {bl:x}, dword ptr [{bot} + {i1}*4], 1",
            "vpmovzxbd {bl}, {bl:x}",
            "vcvtdq2ps {bl}, {bl}",
            "mov {i0}, qword ptr [{samp} + 8]",
            "mov {i1}, qword ptr [{samp} + 32]",
            "vmovd {tr:x}, dword ptr [{top} + {i0}*4]",
            "vpinsrd {tr:x}, {tr:x}, dword ptr [{top} + {i1}*4], 1",
            "vpmovzxbd {tr}, {tr:x}",
            "vcvtdq2ps {tr}, {tr}",
            "vmovd {br:x}, dword ptr [{bot} + {i0}*4]",
            "vpinsrd {br:x}, {br:x}, dword ptr [{bot} + {i1}*4], 1",
            "vpmovzxbd {br}, {br:x}",
            "vcvtdq2ps {br}, {br}",
            "vbroadcastss {tx:x}, dword ptr [{samp} + 16]",
            "vbroadcastss {inv_x:x}, dword ptr [{samp} + 40]",
            "vinsertf128 {tx}, {tx}, {inv_x:x}, 1",
            "vsubps {inv_x}, {one}, {tx}",
            "vmulps {tl}, {tl}, {inv_x}",
            "vmulps {tr}, {tr}, {tx}",
            "vaddps {tl}, {tl}, {tr}",
            "vmulps {bl}, {bl}, {inv_x}",
            "vmulps {br}, {br}, {tx}",
            "vaddps {bl}, {bl}, {br}",
            "vmulps {tl}, {tl}, {inv_y}",
            "vmulps {bl}, {bl}, {ty}",
            "vaddps {tl}, {tl}, {bl}",
            "vcvttps2dq {bl}, {tl}",
            "vcvtdq2ps {tr}, {bl}",
            "vsubps {tr}, {tl}, {tr}",
            "vcmpps {tr}, {tr}, {half}, 13",
            "vpsubd {bl}, {bl}, {tr}",
            "vcvtdq2ps {tl}, {bl}",
            "vmulps {tl}, {tl}, {cov}",
            "vcvttps2dq {bl}, {tl}",
            "vcvtdq2ps {tr}, {bl}",
            "vsubps {tr}, {tl}, {tr}",
            "vcmpps {tr}, {tr}, {half}, 13",
            "vpsubd {bl}, {bl}, {tr}",
            "vextracti128 {tr:x}, {bl}, 1",
            "vpackusdw {bl:x}, {bl:x}, {tr:x}",
            "vpackuswb {bl:x}, {bl:x}, {bl:x}",
            "vmovq qword ptr [{out}], {bl:x}",
            "add {samp}, 48",
            "add {out}, 8",
            "cmp {out}, {end}",
            "jb 2b",
            out = inout(reg) out_ptr => _,
            end = in(reg) out_end,
            samp = inout(reg) samp_ptr => _,
            top = in(reg) top_ptr,
            bot = in(reg) bot_ptr,
            i0 = out(reg) _,
            i1 = out(reg) _,
            one = in(ymm_reg) one,
            half = in(ymm_reg) half,
            ty = in(ymm_reg) vty,
            inv_y = in(ymm_reg) vinv_y,
            cov = in(ymm_reg) cov,
            tl = out(ymm_reg) _,
            tr = out(ymm_reg) _,
            bl = out(ymm_reg) _,
            br = out(ymm_reg) _,
            tx = out(ymm_reg) _,
            inv_x = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Overlap-safe forward `u32` copy (4x unrolled = 128 bytes/iter + 32-byte tail).
/// Safe whenever `dst <= src` or `[dst, dst+len)` does not overlap `[src, src+len)`.
/// All 4 vector loads complete before any store in each 128-byte step, so even a
/// 1-pixel overlap (`src == dst + 1`) is 100% lossless.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `len` must be a non-zero multiple of 8.
/// - Both `[src, src + len)` and `[dst, dst + len)` must be valid for reads/writes
///   within the same allocation (or disjoint), with `dst <= src` if overlapping.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn copy_u32_forward_avx2_asm(dst: *mut u32, src: *const u32, len: usize) {
    debug_assert!(len >= 8 && len.is_multiple_of(8));
    // SAFETY: Caller guarantees AVX2, valid ranges, and `dst <= src` when overlapping.
    unsafe {
        asm!(
            "cmp {len}, 32",
            "jb 3f",
            "2:",
            "vmovdqu {v0}, ymmword ptr [{src}]",
            "vmovdqu {v1}, ymmword ptr [{src} + 32]",
            "vmovdqu {v2}, ymmword ptr [{src} + 64]",
            "vmovdqu {v3}, ymmword ptr [{src} + 96]",
            "vmovdqu ymmword ptr [{dst}], {v0}",
            "vmovdqu ymmword ptr [{dst} + 32], {v1}",
            "vmovdqu ymmword ptr [{dst} + 64], {v2}",
            "vmovdqu ymmword ptr [{dst} + 96], {v3}",
            "add {src}, 128",
            "add {dst}, 128",
            "sub {len}, 32",
            "cmp {len}, 32",
            "jae 2b",
            "3:",
            "cmp {len}, 8",
            "jb 4f",
            "vmovdqu {v0}, ymmword ptr [{src}]",
            "vmovdqu ymmword ptr [{dst}], {v0}",
            "add {src}, 32",
            "add {dst}, 32",
            "sub {len}, 8",
            "jmp 3b",
            "4:",
            dst = inout(reg) dst => _,
            src = inout(reg) src => _,
            len = inout(reg) len => _,
            v0 = out(ymm_reg) _,
            v1 = out(ymm_reg) _,
            v2 = out(ymm_reg) _,
            v3 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Overlap-safe backward `u32` copy (4x unrolled = 128 bytes/iter + 32-byte tail).
/// Safe whenever `dst >= src` or ranges are disjoint. `dst_end` and `src_end` point
/// one element past the end of their respective `len`-element ranges.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `len` must be a non-zero multiple of 8.
/// - `[src_end - len, src_end)` and `[dst_end - len, dst_end)` must be valid, with
///   `dst_end >= src_end` if overlapping.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn copy_u32_backward_avx2_asm(
    dst_end: *mut u32,
    src_end: *const u32,
    len: usize,
) {
    debug_assert!(len >= 8 && len.is_multiple_of(8));
    // SAFETY: Caller guarantees AVX2, valid ranges, and `dst_end >= src_end` when overlapping.
    unsafe {
        asm!(
            "cmp {len}, 32",
            "jb 3f",
            "2:",
            "sub {src}, 128",
            "sub {dst}, 128",
            "vmovdqu {v0}, ymmword ptr [{src}]",
            "vmovdqu {v1}, ymmword ptr [{src} + 32]",
            "vmovdqu {v2}, ymmword ptr [{src} + 64]",
            "vmovdqu {v3}, ymmword ptr [{src} + 96]",
            "vmovdqu ymmword ptr [{dst}], {v0}",
            "vmovdqu ymmword ptr [{dst} + 32], {v1}",
            "vmovdqu ymmword ptr [{dst} + 64], {v2}",
            "vmovdqu ymmword ptr [{dst} + 96], {v3}",
            "sub {len}, 32",
            "cmp {len}, 32",
            "jae 2b",
            "3:",
            "cmp {len}, 8",
            "jb 4f",
            "sub {src}, 32",
            "sub {dst}, 32",
            "vmovdqu {v0}, ymmword ptr [{src}]",
            "vmovdqu ymmword ptr [{dst}], {v0}",
            "sub {len}, 8",
            "jmp 3b",
            "4:",
            dst = inout(reg) dst_end => _,
            src = inout(reg) src_end => _,
            len = inout(reg) len => _,
            v0 = out(ymm_reg) _,
            v1 = out(ymm_reg) _,
            v2 = out(ymm_reg) _,
            v3 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// High-throughput overlapping vertical scroll-blit of contiguous BGRA rows
/// (`delta_y > 0` moves rows UP; `delta_y < 0` moves rows DOWN).
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `pixels` must hold at least `(y0 + height) * stride` elements.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scroll_shift_rows_avx2_asm(
    pixels: &mut [u32],
    stride: usize,
    y0: usize,
    height: usize,
    delta_y: isize,
) {
    let shift = delta_y.unsigned_abs();
    if shift == 0 || shift >= height || stride == 0 {
        return;
    }
    let count = (height - shift) * stride;
    let base = pixels.as_mut_ptr();
    let vec_len = count & !7;
    let rem = count & 7;

    if delta_y > 0 {
        // Scrolled down: content shifts UP (`dst < src`), copy forward.
        // SAFETY: Both pointers stay within `pixels[y0*stride .. (y0+height)*stride]`.
        unsafe {
            let dst = base.add(y0 * stride);
            let src = base.add((y0 + shift) * stride);
            if vec_len > 0 {
                copy_u32_forward_avx2_asm(dst, src, vec_len);
            }
            for i in 0..rem {
                *dst.add(vec_len + i) = *src.add(vec_len + i);
            }
        }
    } else {
        // Scrolled up: content shifts DOWN (`dst > src`), copy backward.
        // SAFETY: Both pointers stay within `pixels[y0*stride .. (y0+height)*stride]`.
        unsafe {
            let dst = base.add((y0 + shift) * stride);
            let src = base.add(y0 * stride);
            if vec_len > 0 {
                copy_u32_backward_avx2_asm(dst.add(count), src.add(count), vec_len);
            }
            for i in (0..rem).rev() {
                *dst.add(i) = *src.add(i);
            }
        }
    }
}

#[repr(C, align(32))]
struct BlurVParams {
    src_stride_bytes: usize,
    dst_stride_bytes: usize,
    h: usize,
    r: usize,
    r_min_h: usize,
}

const _: () = {
    assert!(offset_of!(BlurVParams, src_stride_bytes) == 0);
    assert!(offset_of!(BlurVParams, dst_stride_bytes) == 8);
    assert!(offset_of!(BlurVParams, h) == 16);
    assert!(offset_of!(BlurVParams, r) == 24);
    assert!(offset_of!(BlurVParams, r_min_h) == 32);
};

/// Cache-friendly 8-column simultaneous vertical sliding box-blur pass in AVX2 `asm!`.
/// Matches `(((sum + r) as u64 * inv) >> 32) as u8` bit-for-bit across all 4 BGRA channels.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `src` and `dst` must hold at least `(h - 1) * stride + 8` elements from the
///   column start offset; `h >= 1`, `r >= 1`, `r <= 1024`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn box_blur_vertical_8cols_avx2_asm(
    src_col: *const u32,
    src_stride: usize,
    dst_col: *mut u32,
    dst_stride: usize,
    h: usize,
    r: usize,
) {
    debug_assert!(h >= 1 && r >= 1 && r <= 1024);
    let count = (r * 2 + 1) as u64;
    let inv = (((1u64 << 32) + count - 1) / count) as u32;
    let params = BlurVParams {
        src_stride_bytes: src_stride * 4,
        dst_stride_bytes: dst_stride * 4,
        h,
        r,
        r_min_h: r.min(h),
    };
    let mask_ff = _mm256_set1_epi32(0xFF);
    let vr = _mm256_set1_epi32(r as i32);
    let vinv = _mm256_set1_epi32(inv as i32);
    let rem_add = h.saturating_sub(r);
    let p_ptr = (&raw const params).cast::<u8>();

    // SAFETY: Caller checked AVX2 and vertical bounds for 8 contiguous columns.
    unsafe {
        asm!(
            "vpxor {sb}, {sb}, {sb}",
            "vpxor {sg}, {sg}, {sg}",
            "vpxor {sr}, {sr}, {sr}",
            "vpxor {sa}, {sa}, {sa}",
            // Pre-accumulate first min(r, h) rows
            "mov {y}, qword ptr [{c} + 32]",
            "test {y}, {y}",
            "jz 3f",
            "2:",
            "vmovdqu {p}, ymmword ptr [{add_ptr}]",
            "vpand {t0}, {p}, {mask_ff}",
            "vpaddd {sb}, {sb}, {t0}",
            "vpsrld {t0}, {p}, 8",
            "vpand {t0}, {t0}, {mask_ff}",
            "vpaddd {sg}, {sg}, {t0}",
            "vpsrld {t0}, {p}, 16",
            "vpand {t0}, {t0}, {mask_ff}",
            "vpaddd {sr}, {sr}, {t0}",
            "vpsrld {t0}, {p}, 24",
            "vpaddd {sa}, {sa}, {t0}",
            "add {add_ptr}, qword ptr [{c}]",
            "dec {y}",
            "jnz 2b",
            // Main sliding window loop y = 0..h
            "3:",
            "xor {y}, {y}",
            "4:",
            "test {rem_add}, {rem_add}",
            "jz 5f",
            "vmovdqu {p}, ymmword ptr [{add_ptr}]",
            "vpand {t0}, {p}, {mask_ff}",
            "vpaddd {sb}, {sb}, {t0}",
            "vpsrld {t0}, {p}, 8",
            "vpand {t0}, {t0}, {mask_ff}",
            "vpaddd {sg}, {sg}, {t0}",
            "vpsrld {t0}, {p}, 16",
            "vpand {t0}, {t0}, {mask_ff}",
            "vpaddd {sr}, {sr}, {t0}",
            "vpsrld {t0}, {p}, 24",
            "vpaddd {sa}, {sa}, {t0}",
            "add {add_ptr}, qword ptr [{c}]",
            "dec {rem_add}",
            "5:",
            // Exact reciprocal division for B, G, R, A -> pack BGRA
            "vpaddd {p}, {sb}, {vr}",
            "vpmuludq {t0}, {p}, {vinv}",
            "vpsrlq {t0}, {t0}, 32",
            "vpsrldq {t1}, {p}, 4",
            "vpmuludq {t1}, {t1}, {vinv}",
            "vpblendd {out_v}, {t0}, {t1}, 0xAA",
            "vpaddd {p}, {sg}, {vr}",
            "vpmuludq {t0}, {p}, {vinv}",
            "vpsrlq {t0}, {t0}, 32",
            "vpsrldq {t1}, {p}, 4",
            "vpmuludq {t1}, {t1}, {vinv}",
            "vpblendd {t0}, {t0}, {t1}, 0xAA",
            "vpslld {t0}, {t0}, 8",
            "vpor {out_v}, {out_v}, {t0}",
            "vpaddd {p}, {sr}, {vr}",
            "vpmuludq {t0}, {p}, {vinv}",
            "vpsrlq {t0}, {t0}, 32",
            "vpsrldq {t1}, {p}, 4",
            "vpmuludq {t1}, {t1}, {vinv}",
            "vpblendd {t0}, {t0}, {t1}, 0xAA",
            "vpslld {t0}, {t0}, 16",
            "vpor {out_v}, {out_v}, {t0}",
            "vpaddd {p}, {sa}, {vr}",
            "vpmuludq {t0}, {p}, {vinv}",
            "vpsrlq {t0}, {t0}, 32",
            "vpsrldq {t1}, {p}, 4",
            "vpmuludq {t1}, {t1}, {vinv}",
            "vpblendd {t0}, {t0}, {t1}, 0xAA",
            "vpslld {t0}, {t0}, 24",
            "vpor {out_v}, {out_v}, {t0}",
            "vmovdqu ymmword ptr [{dst_ptr}], {out_v}",
            "add {dst_ptr}, qword ptr [{c} + 8]",
            // Subtract trailing row if y >= r
            "cmp {y}, qword ptr [{c} + 24]",
            "jb 6f",
            "vmovdqu {p}, ymmword ptr [{sub_ptr}]",
            "vpand {t0}, {p}, {mask_ff}",
            "vpsubd {sb}, {sb}, {t0}",
            "vpsrld {t0}, {p}, 8",
            "vpand {t0}, {t0}, {mask_ff}",
            "vpsubd {sg}, {sg}, {t0}",
            "vpsrld {t0}, {p}, 16",
            "vpand {t0}, {t0}, {mask_ff}",
            "vpsubd {sr}, {sr}, {t0}",
            "vpsrld {t0}, {p}, 24",
            "vpsubd {sa}, {sa}, {t0}",
            "add {sub_ptr}, qword ptr [{c}]",
            "6:",
            "inc {y}",
            "cmp {y}, qword ptr [{c} + 16]",
            "jb 4b",
            add_ptr = inout(reg) src_col => _,
            sub_ptr = inout(reg) src_col => _,
            dst_ptr = inout(reg) dst_col => _,
            rem_add = inout(reg) rem_add => _,
            y = out(reg) _,
            c = in(reg) p_ptr,
            mask_ff = in(ymm_reg) mask_ff,
            vr = in(ymm_reg) vr,
            vinv = in(ymm_reg) vinv,
            sb = out(ymm_reg) _,
            sg = out(ymm_reg) _,
            sr = out(ymm_reg) _,
            sa = out(ymm_reg) _,
            p = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            out_v = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Direct opaque RGBA `[r, g, b, 255]` -> premultiplied BGRA `u32` swizzled store
/// (16 pixels/iter unrolled + 8-pixel tail) with zero destination memory reads.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `dst.len()` must be a non-zero multiple of 8 and `rgba.len() == dst.len() * 4`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn copy_opaque_rgba_to_bgra_avx2_asm(dst: &mut [u32], rgba: &[u8]) {
    debug_assert!(!dst.is_empty() && dst.len().is_multiple_of(8) && rgba.len() == dst.len() * 4);
    let opaque = _mm256_set1_epi32(-0x0100_0000);
    let swap = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11,
        14, 13, 12, 15,
    );
    let dptr = dst.as_mut_ptr();
    let end8 = dptr.wrapping_add(dst.len());
    let end16 = dptr.wrapping_add(dst.len() & !15);
    let sptr = rgba.as_ptr();
    // SAFETY: AVX2 verified; non-aliasing `dst` and `rgba` contain complete 32/64-byte chunks.
    unsafe {
        asm!(
            "cmp {dst}, {end16}",
            "jae 3f",
            "2:",
            "vmovdqu {t0}, ymmword ptr [{src}]",
            "vmovdqu {t1}, ymmword ptr [{src} + 32]",
            "vpshufb {t0}, {t0}, {swap}",
            "vpshufb {t1}, {t1}, {swap}",
            "vpor {t0}, {t0}, {opaque}",
            "vpor {t1}, {t1}, {opaque}",
            "vmovdqu ymmword ptr [{dst}], {t0}",
            "vmovdqu ymmword ptr [{dst} + 32], {t1}",
            "add {src}, 64",
            "add {dst}, 64",
            "cmp {dst}, {end16}",
            "jb 2b",
            "3:",
            "cmp {dst}, {end8}",
            "jae 4f",
            "vmovdqu {t0}, ymmword ptr [{src}]",
            "vpshufb {t0}, {t0}, {swap}",
            "vpor {t0}, {t0}, {opaque}",
            "vmovdqu ymmword ptr [{dst}], {t0}",
            "4:",
            dst = inout(reg) dptr => _,
            src = inout(reg) sptr => _,
            end16 = in(reg) end16,
            end8 = in(reg) end8,
            swap = in(ymm_reg) swap,
            opaque = in(ymm_reg) opaque,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            options(nostack)
        );
    }
}

/// Fused bilinear resampling + opaque RGBA->BGRA swizzled store directly into
/// `dst: &mut [u32]` (2 pixels/iter), skipping intermediate `row_buf` memory
/// round-trips, destination reads, and alpha-channel blending.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
/// - `dst.len()` must be a non-zero multiple of 2 (`samples.len() == dst.len()`),
///   and every `Sample.{left,right}` must be `< top.len().min(bottom.len()) / 4`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn resample_row_opaque_bgra_avx2_asm(
    dst: &mut [u32],
    top: &[u8],
    bottom: &[u8],
    samples: &[super::Sample],
    ty: f32,
) {
    debug_assert!(!dst.is_empty() && dst.len().is_multiple_of(2) && dst.len() == samples.len());
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let vty = _mm256_set1_ps(ty);
    let vinv_y = _mm256_set1_ps(1.0 - ty);
    let swap = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11,
        14, 13, 12, 15,
    );
    let opaque = _mm256_set1_epi32(-0x0100_0000);
    let out_ptr = dst.as_mut_ptr();
    let out_end = out_ptr.wrapping_add(dst.len());
    let samp_ptr = samples.as_ptr().cast::<u8>();
    let top_ptr = top.as_ptr();
    let bot_ptr = bottom.as_ptr();
    // SAFETY: AVX2 verified; caller validated all `Sample.{left,right}` bounds;
    // `out_ptr..out_end` holds exact 8-byte (2 u32) pixel pairs.
    unsafe {
        asm!(
            "2:",
            "mov {i0}, qword ptr [{samp}]",
            "mov {i1}, qword ptr [{samp} + 24]",
            "vmovd {tl:x}, dword ptr [{top} + {i0}*4]",
            "vpinsrd {tl:x}, {tl:x}, dword ptr [{top} + {i1}*4], 1",
            "vpmovzxbd {tl}, {tl:x}",
            "vcvtdq2ps {tl}, {tl}",
            "vmovd {bl:x}, dword ptr [{bot} + {i0}*4]",
            "vpinsrd {bl:x}, {bl:x}, dword ptr [{bot} + {i1}*4], 1",
            "vpmovzxbd {bl}, {bl:x}",
            "vcvtdq2ps {bl}, {bl}",
            "mov {i0}, qword ptr [{samp} + 8]",
            "mov {i1}, qword ptr [{samp} + 32]",
            "vmovd {tr:x}, dword ptr [{top} + {i0}*4]",
            "vpinsrd {tr:x}, {tr:x}, dword ptr [{top} + {i1}*4], 1",
            "vpmovzxbd {tr}, {tr:x}",
            "vcvtdq2ps {tr}, {tr}",
            "vmovd {br:x}, dword ptr [{bot} + {i0}*4]",
            "vpinsrd {br:x}, {br:x}, dword ptr [{bot} + {i1}*4], 1",
            "vpmovzxbd {br}, {br:x}",
            "vcvtdq2ps {br}, {br}",
            "vbroadcastss {tx:x}, dword ptr [{samp} + 16]",
            "vbroadcastss {inv_x:x}, dword ptr [{samp} + 40]",
            "vinsertf128 {tx}, {tx}, {inv_x:x}, 1",
            "vsubps {inv_x}, {one}, {tx}",
            "vmulps {tl}, {tl}, {inv_x}",
            "vmulps {tr}, {tr}, {tx}",
            "vaddps {tl}, {tl}, {tr}",
            "vmulps {bl}, {bl}, {inv_x}",
            "vmulps {br}, {br}, {tx}",
            "vaddps {bl}, {bl}, {br}",
            "vmulps {tl}, {tl}, {inv_y}",
            "vmulps {bl}, {bl}, {ty}",
            "vaddps {tl}, {tl}, {bl}",
            "vcvttps2dq {bl}, {tl}",
            "vcvtdq2ps {tr}, {bl}",
            "vsubps {tr}, {tl}, {tr}",
            "vcmpps {tr}, {tr}, {half}, 13",
            "vpsubd {bl}, {bl}, {tr}",
            "vextracti128 {tr:x}, {bl}, 1",
            "vpackusdw {bl:x}, {bl:x}, {tr:x}",
            "vpackuswb {bl:x}, {bl:x}, {bl:x}",
            "vpshufb {bl:x}, {bl:x}, {swap:x}",
            "vpor {bl:x}, {bl:x}, {opaque:x}",
            "vmovq qword ptr [{out}], {bl:x}",
            "add {samp}, 48",
            "add {out}, 8",
            "cmp {out}, {end}",
            "jb 2b",
            out = inout(reg) out_ptr => _,
            end = in(reg) out_end,
            samp = inout(reg) samp_ptr => _,
            top = in(reg) top_ptr,
            bot = in(reg) bot_ptr,
            i0 = out(reg) _,
            i1 = out(reg) _,
            one = in(ymm_reg) one,
            half = in(ymm_reg) half,
            ty = in(ymm_reg) vty,
            inv_y = in(ymm_reg) vinv_y,
            swap = in(ymm_reg) swap,
            opaque = in(ymm_reg) opaque,
            tl = out(ymm_reg) _,
            tr = out(ymm_reg) _,
            bl = out(ymm_reg) _,
            br = out(ymm_reg) _,
            tx = out(ymm_reg) _,
            inv_x = out(ymm_reg) _,
            options(nostack)
        );
    }
}
