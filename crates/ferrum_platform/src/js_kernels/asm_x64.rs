//! Hand-written x86-64 AVX2 `core::arch::asm!` and SIMD scanners for
//! JavaScript lexing and JSON string scanning (100% ACG-safe in-binary static
//! code, zero RWX allocations, zero external crates).
//!
//! ABI & Register Safety (Windows x64 / System V):
//! - All GP (`reg`) and vector (`ymm_reg`) operands go through Rust's inline
//!   assembly register allocator; LLVM automatically preserves any callee-saved
//!   registers (`rbx, rbp, rdi, rsi, r12..r15, xmm6..xmm15`) and emits
//!   `vzeroupper` at function exit.
//! - Every loop-scratch output uses `out(...)` (early-clobber) so it can never
//!   alias any loop-invariant `in(...)` constant or end pointer.
//! - Every `asm!` block uses `options(nostack, readonly)`.
//! - Every vector load stays strictly inside `[ptr..ptr + 32]` within the input slice.

use core::arch::{asm, x86_64::*};

/// # Safety
/// The caller has checked AVX2 support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn sum_bytes(bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(32);
    let zero = _mm256_setzero_si256();
    let mut acc = zero;
    for chunk in &mut chunks {
        // SAFETY: Every complete chunk provides 32 readable bytes. The
        // unaligned load also supports views with a nonzero byte offset.
        let v = unsafe { _mm256_loadu_si256(chunk.as_ptr().cast()) };
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(v, zero));
    }
    let mut lanes = [0u64; 4];
    // SAFETY: Four u64 lanes provide exactly 32 writable bytes.
    unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), acc) };
    let total = lanes.into_iter().fold(0u64, u64::wrapping_add);
    chunks.remainder().iter().fold(total, |sum, &b| sum.wrapping_add(u64::from(b)))
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for ASCII whitespace
/// (`0x09..=0x0D` or `0x20`) while tracking whether any `\n` (`0x0A`) or `\r`
/// (`0x0D`) occurred strictly before the first non-whitespace byte.
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// Stops either at the first non-whitespace byte inside a full 32-byte block or
/// at `bytes.len() & !31`. The caller must finish `&bytes[consumed..]` with a
/// scalar fallback and OR the newline flag.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_whitespace_avx2_asm(bytes: &[u8]) -> (usize, bool) {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);
    let mut saw_nl: u32 = 0;

    let c8 = _mm256_set1_epi8(8);
    let c14 = _mm256_set1_epi8(14);
    let c_sp = _mm256_set1_epi8(b' ' as i8);
    let c_lf = _mm256_set1_epi8(b'\n' as i8);
    let c_cr = _mm256_set1_epi8(b'\r' as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpcmpgtb {t0}, {v}, {c8}",
            "vpcmpgtb {t1}, {c14}, {v}",
            "vpand {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_sp}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb ecx, {t0}",
            "not ecx",
            "test ecx, ecx",
            "jnz 3f",
            "vpcmpeqb {t0}, {v}, {c_lf}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {nl:e}, {t0}",
            "or {saw_nl:e}, {nl:e}",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf ecx, ecx",
            "vpcmpeqb {t0}, {v}, {c_lf}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {nl:e}, {t0}",
            "mov {tmp:e}, 1",
            "shl {tmp:e}, cl",
            "dec {tmp:e}",
            "and {nl:e}, {tmp:e}",
            "or {saw_nl:e}, {nl:e}",
            "add {ptr}, rcx",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            saw_nl = inout(reg) saw_nl,
            nl = out(reg) _,
            tmp = out(reg) _,
            out("rcx") _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            c8 = in(ymm_reg) c8,
            c14 = in(ymm_reg) c14,
            c_sp = in(ymm_reg) c_sp,
            c_lf = in(ymm_reg) c_lf,
            c_cr = in(ymm_reg) c_cr,
            options(nostack, readonly)
        );
    }
    (ptr as usize - base as usize, saw_nl != 0)
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for ASCII identifier continuation
/// characters `[A-Za-z0-9_$]`.
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// The caller must finish `&bytes[consumed..]` with a scalar fallback.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_ascii_ident_avx2_asm(bytes: &[u8]) -> usize {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);

    let bit20 = _mm256_set1_epi8(0x20);
    let c96 = _mm256_set1_epi8(96);
    let c123 = _mm256_set1_epi8(123);
    let c47 = _mm256_set1_epi8(47);
    let c58 = _mm256_set1_epi8(58);
    let c_under = _mm256_set1_epi8(b'_' as i8);
    let c_dollar = _mm256_set1_epi8(b'$' as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpor {t0}, {v}, {bit20}",
            "vpcmpgtb {t1}, {t0}, {c96}",
            "vpcmpgtb {t0}, {c123}, {t0}",
            "vpand {acc}, {t1}, {t0}",
            "vpcmpgtb {t0}, {v}, {c47}",
            "vpcmpgtb {t1}, {c58}, {v}",
            "vpand {t0}, {t0}, {t1}",
            "vpor {acc}, {acc}, {t0}",
            "vpcmpeqb {t0}, {v}, {c_under}",
            "vpor {acc}, {acc}, {t0}",
            "vpcmpeqb {t0}, {v}, {c_dollar}",
            "vpor {acc}, {acc}, {t0}",
            "vpmovmskb {mask:e}, {acc}",
            "not {mask:e}",
            "test {mask:e}, {mask:e}",
            "jnz 3f",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf {mask:e}, {mask:e}",
            "add {ptr}, {mask}",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            mask = out(reg) _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            acc = out(ymm_reg) _,
            bit20 = in(ymm_reg) bit20,
            c96 = in(ymm_reg) c96,
            c123 = in(ymm_reg) c123,
            c47 = in(ymm_reg) c47,
            c58 = in(ymm_reg) c58,
            c_under = in(ymm_reg) c_under,
            c_dollar = in(ymm_reg) c_dollar,
            options(nostack, readonly)
        );
    }
    ptr as usize - base as usize
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for JS string literals: stops at the
/// first occurrence of `quote`, `'\\'`, `'\n'`, or `'\r'`.
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// The caller must finish `&bytes[consumed..]` with a scalar fallback.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_string_run_avx2_asm(bytes: &[u8], quote: u8) -> usize {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);

    let c_quote = _mm256_set1_epi8(quote as i8);
    let c_bs = _mm256_set1_epi8(b'\\' as i8);
    let c_lf = _mm256_set1_epi8(b'\n' as i8);
    let c_cr = _mm256_set1_epi8(b'\r' as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpcmpeqb {t0}, {v}, {c_quote}",
            "vpcmpeqb {t1}, {v}, {c_bs}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_lf}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {mask:e}, {t0}",
            "test {mask:e}, {mask:e}",
            "jnz 3f",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf {mask:e}, {mask:e}",
            "add {ptr}, {mask}",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            mask = out(reg) _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            c_quote = in(ymm_reg) c_quote,
            c_bs = in(ymm_reg) c_bs,
            c_lf = in(ymm_reg) c_lf,
            c_cr = in(ymm_reg) c_cr,
            options(nostack, readonly)
        );
    }
    ptr as usize - base as usize
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for single-line comments: stops at
/// `\n`, `\r`, or `0xE2` (the UTF-8 lead byte of U+2028 / U+2029 separators).
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// The caller must finish `&bytes[consumed..]` with a scalar fallback.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_line_comment_avx2_asm(bytes: &[u8]) -> usize {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);

    let c_lf = _mm256_set1_epi8(b'\n' as i8);
    let c_cr = _mm256_set1_epi8(b'\r' as i8);
    let c_e2 = _mm256_set1_epi8(0xe2u8 as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpcmpeqb {t0}, {v}, {c_lf}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_e2}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {mask:e}, {t0}",
            "test {mask:e}, {mask:e}",
            "jnz 3f",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf {mask:e}, {mask:e}",
            "add {ptr}, {mask}",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            mask = out(reg) _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            c_lf = in(ymm_reg) c_lf,
            c_cr = in(ymm_reg) c_cr,
            c_e2 = in(ymm_reg) c_e2,
            options(nostack, readonly)
        );
    }
    ptr as usize - base as usize
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for JS template literals: stops at
/// `` ` ``, `'\\'`, `'$'`, or `'\r'`.
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// The caller must finish `&bytes[consumed..]` with a scalar fallback.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_template_run_avx2_asm(bytes: &[u8]) -> usize {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);

    let c_bt = _mm256_set1_epi8(b'`' as i8);
    let c_bs = _mm256_set1_epi8(b'\\' as i8);
    let c_dl = _mm256_set1_epi8(b'$' as i8);
    let c_cr = _mm256_set1_epi8(b'\r' as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpcmpeqb {t0}, {v}, {c_bt}",
            "vpcmpeqb {t1}, {v}, {c_bs}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_dl}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {mask:e}, {t0}",
            "test {mask:e}, {mask:e}",
            "jnz 3f",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf {mask:e}, {mask:e}",
            "add {ptr}, {mask}",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            mask = out(reg) _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            c_bt = in(ymm_reg) c_bt,
            c_bs = in(ymm_reg) c_bs,
            c_dl = in(ymm_reg) c_dl,
            c_cr = in(ymm_reg) c_cr,
            options(nostack, readonly)
        );
    }
    ptr as usize - base as usize
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for JS block comments (`/* ... */`):
/// stops at the first occurrence of `'*'`, `'\n'`, `'\r'`, or `0xE2` (UTF-8 lead
/// byte of U+2028 / U+2029 line separators).
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// The caller must finish `&bytes[consumed..]` with a scalar fallback, verify `*/`
/// closing and full U+2028/U+2029 sequences across block boundaries, and advance
/// past unproductive `*` or non-separator `0xE2` bytes.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_block_comment_avx2_asm(bytes: &[u8]) -> usize {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);

    let c_star = _mm256_set1_epi8(b'*' as i8);
    let c_lf = _mm256_set1_epi8(b'\n' as i8);
    let c_cr = _mm256_set1_epi8(b'\r' as i8);
    let c_e2 = _mm256_set1_epi8(0xe2u8 as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpcmpeqb {t0}, {v}, {c_star}",
            "vpcmpeqb {t1}, {v}, {c_lf}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_e2}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {mask:e}, {t0}",
            "test {mask:e}, {mask:e}",
            "jnz 3f",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf {mask:e}, {mask:e}",
            "add {ptr}, {mask}",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            mask = out(reg) _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            c_star = in(ymm_reg) c_star,
            c_lf = in(ymm_reg) c_lf,
            c_cr = in(ymm_reg) c_cr,
            c_e2 = in(ymm_reg) c_e2,
            options(nostack, readonly)
        );
    }
    ptr as usize - base as usize
}

/// 32-byte/iter AVX2 `asm!` prefix scanner for strict JSON whitespace:
/// skips ONLY `0x20` (`' '`), `0x09` (`'\t'`), `0x0A` (`'\n'`), and `0x0D` (`'\r'`).
/// Never treats JS VT (`0x0B`), FF (`0x0C`), or any other byte as whitespace.
///
/// Prefix contract: processes whole 32-byte blocks in `bytes[..bytes.len() & !31]`.
/// The caller must finish `&bytes[consumed..]` with a scalar fallback.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_json_ws_avx2_asm(bytes: &[u8]) -> usize {
    let base = bytes.as_ptr();
    let mut ptr = base;
    let end32 = base.wrapping_add(bytes.len() & !31);

    let c_sp = _mm256_set1_epi8(b' ' as i8);
    let c_tab = _mm256_set1_epi8(b'\t' as i8);
    let c_lf = _mm256_set1_epi8(b'\n' as i8);
    let c_cr = _mm256_set1_epi8(b'\r' as i8);

    // SAFETY: AVX2 verified by caller; every load at `[ptr..ptr+32]` stays strictly
    // inside `bytes[..bytes.len() & !31]`.
    unsafe {
        asm!(
            "cmp {ptr}, {end32}",
            "jae 4f",
            "2:",
            "vmovdqu {v}, ymmword ptr [{ptr}]",
            "vpcmpeqb {t0}, {v}, {c_sp}",
            "vpcmpeqb {t1}, {v}, {c_tab}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_lf}",
            "vpor {t0}, {t0}, {t1}",
            "vpcmpeqb {t1}, {v}, {c_cr}",
            "vpor {t0}, {t0}, {t1}",
            "vpmovmskb {mask:e}, {t0}",
            "not {mask:e}",
            "test {mask:e}, {mask:e}",
            "jnz 3f",
            "add {ptr}, 32",
            "cmp {ptr}, {end32}",
            "jb 2b",
            "jmp 4f",
            "3:",
            "bsf {mask:e}, {mask:e}",
            "add {ptr}, {mask}",
            "4:",
            ptr = inout(reg) ptr,
            end32 = in(reg) end32,
            mask = out(reg) _,
            v = out(ymm_reg) _,
            t0 = out(ymm_reg) _,
            t1 = out(ymm_reg) _,
            c_sp = in(ymm_reg) c_sp,
            c_tab = in(ymm_reg) c_tab,
            c_lf = in(ymm_reg) c_lf,
            c_cr = in(ymm_reg) c_cr,
            options(nostack, readonly)
        );
    }
    ptr as usize - base as usize
}

/// 32-byte/iter AVX2 full scanner for JSON strings: scans `bytes[start..]`
/// until the first `"`, `\`, or ASCII control byte (`< 0x20`), including any
/// trailing `< 32`-byte scalar tail.
///
/// Full-result contract: returns the final absolute byte index in `bytes`
/// (`start..=bytes.len()`, or `start` if `start > bytes.len()`).
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn scan_json_string_avx2(bytes: &[u8], start: usize) -> usize {
    let ptr = bytes.as_ptr();
    let quote = _mm256_set1_epi8(b'"' as i8);
    let slash = _mm256_set1_epi8(b'\\' as i8);
    let max_ctrl = _mm256_set1_epi8(31);
    let zero = _mm256_setzero_si256();
    let mut i = start;
    while bytes.len().saturating_sub(i) >= 32 {
        // SAFETY: `bytes.len() - i >= 32` guarantees `[ptr.add(i)..ptr.add(i + 32)]`
        // is strictly within `bytes`; `_mm256_loadu_si256` handles arbitrary alignment.
        let v = unsafe { _mm256_loadu_si256(ptr.add(i) as *const __m256i) };
        let q = _mm256_cmpeq_epi8(v, quote);
        let s = _mm256_cmpeq_epi8(v, slash);
        // Unsigned saturating subtraction: `b <= 31` iff `b.saturating_sub(31) == 0`.
        let c = _mm256_cmpeq_epi8(_mm256_subs_epu8(v, max_ctrl), zero);
        let mask = _mm256_movemask_epi8(_mm256_or_si256(_mm256_or_si256(q, s), c)) as u32;
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 32;
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\\' || b < 32 {
            break;
        }
        i += 1;
    }
    i
}
