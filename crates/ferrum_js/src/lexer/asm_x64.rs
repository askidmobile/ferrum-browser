//! Hand-written x86-64 AVX2 `core::arch::asm!` fast lexical scanners for
//! multi-megabyte JavaScript bundles (100% ACG-safe in-binary static code,
//! zero RWX allocations, zero external crates).
//!
//! ABI & Register Safety (Windows x64 / System V):
//! - All GP (`reg`) and vector (`ymm_reg`) operands go through Rust's inline
//!   assembly register allocator; LLVM automatically preserves any callee-saved
//!   registers (`rbx, rbp, rdi, rsi, r12..r15, xmm6..xmm15`) and emits
//!   `vzeroupper` at function exit.
//! - Every loop-scratch output uses `out(...)` (early-clobber) so it can never
//!   alias any loop-invariant `in(...)` constant or end pointer.
//! - Every `asm!` block uses `options(nostack, readonly)`.
//! - Every AVX2 kernel is bit-for-bit equivalent to its portable scalar fallback.

#[cfg(target_arch = "x86_64")]
use core::arch::{asm, x86_64::*};
use std::sync::atomic::{AtomicU8, Ordering};

/// Cached AVX2 support probe: 0 = uninitialized, 1 = no AVX2, 2 = AVX2 available.
static AVX2_STATE: AtomicU8 = AtomicU8::new(0);

#[inline]
pub(crate) fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        match AVX2_STATE.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => {
                let avail = std::arch::is_x86_feature_detected!("avx2");
                AVX2_STATE.store(if avail { 2 } else { 1 }, Ordering::Relaxed);
                avail
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Scalar fallback: skips ASCII whitespace (`\t`, `\n`, `\x0B`, `\x0C`, `\r`, `' '`)
/// and returns `(bytes_skipped, saw_lf_or_cr)`.
#[inline]
pub(crate) fn scan_whitespace_scalar(bytes: &[u8]) -> (usize, bool) {
    let mut i = 0;
    let mut saw_nl = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b' ' || b == b'\t' || b == 0x0b || b == 0x0c {
            i += 1;
        } else if b == b'\n' || b == b'\r' {
            saw_nl = true;
            i += 1;
        } else {
            break;
        }
    }
    (i, saw_nl)
}

/// Scalar fallback: length of contiguous ASCII identifier continuation run `[A-Za-z0-9_$]`.
#[inline]
pub(crate) fn scan_ascii_ident_scalar(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Scalar fallback: length of contiguous string-literal bytes before `quote`, `\`, `\n`, or `\r`.
#[inline]
pub(crate) fn scan_string_run_scalar(bytes: &[u8], quote: u8) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote || b == b'\\' || b == b'\n' || b == b'\r' {
            break;
        }
        i += 1;
    }
    i
}

/// Scalar fallback: length of single-line comment bytes before `\n`, `\r`, or `0xE2` (U+2028/U+2029 lead).
#[inline]
pub(crate) fn scan_line_comment_scalar(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' || b == 0xe2 {
            break;
        }
        i += 1;
    }
    i
}

/// Scalar fallback: length of template literal text bytes before `` ` ``, `\`, `$`, or `\r`.
#[inline]
pub(crate) fn scan_template_run_scalar(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'`' || b == b'\\' || b == b'$' || b == b'\r' {
            break;
        }
        i += 1;
    }
    i
}

/// Fast dispatcher: skips ASCII whitespace and tracks `\n`/`\r`.
#[inline]
pub(crate) fn scan_whitespace(bytes: &[u8]) -> (usize, bool) {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: AVX2 verified by `has_avx2()`, `bytes.len() >= 32`.
            let (n, nl) = unsafe { scan_whitespace_avx2_asm(bytes) };
            let (tail, tail_nl) = scan_whitespace_scalar(&bytes[n..]);
            return (n + tail, nl | tail_nl);
        }
    }
    scan_whitespace_scalar(bytes)
}

/// Fast dispatcher: scans contiguous `[A-Za-z0-9_$]` bytes.
#[inline]
pub(crate) fn scan_ascii_ident(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: AVX2 verified by `has_avx2()`, `bytes.len() >= 32`.
            let n = unsafe { scan_ascii_ident_avx2_asm(bytes) };
            return n + scan_ascii_ident_scalar(&bytes[n..]);
        }
    }
    scan_ascii_ident_scalar(bytes)
}

/// Fast dispatcher: scans contiguous string-literal bytes stopping at `quote`, `\`, `\n`, `\r`.
#[inline]
pub(crate) fn scan_string_run(bytes: &[u8], quote: u8) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: AVX2 verified by `has_avx2()`, `bytes.len() >= 32`.
            let n = unsafe { scan_string_run_avx2_asm(bytes, quote) };
            return n + scan_string_run_scalar(&bytes[n..], quote);
        }
    }
    scan_string_run_scalar(bytes, quote)
}

/// Fast dispatcher: scans single-line comment bytes stopping at `\n`, `\r`, or `0xE2`.
#[inline]
pub(crate) fn scan_line_comment(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: AVX2 verified by `has_avx2()`, `bytes.len() >= 32`.
            let n = unsafe { scan_line_comment_avx2_asm(bytes) };
            return n + scan_line_comment_scalar(&bytes[n..]);
        }
    }
    scan_line_comment_scalar(bytes)
}

/// Fast dispatcher: scans template-literal bytes stopping at `` ` ``, `\`, `$`, `\r`.
#[inline]
pub(crate) fn scan_template_run(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: AVX2 verified by `has_avx2()`, `bytes.len() >= 32`.
            let n = unsafe { scan_template_run_avx2_asm(bytes) };
            return n + scan_template_run_scalar(&bytes[n..]);
        }
    }
    scan_template_run_scalar(bytes)
}

/// 32-byte/iter AVX2 `asm!` scanner for ASCII whitespace (`0x09..=0x0D` or `0x20`)
/// while tracking whether any `\n` (`0x0A`) or `\r` (`0x0D`) occurred before the
/// first non-whitespace byte.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn scan_whitespace_avx2_asm(bytes: &[u8]) -> (usize, bool) {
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

/// 32-byte/iter AVX2 `asm!` scanner for ASCII identifier continuation characters
/// `[A-Za-z0-9_$]`.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn scan_ascii_ident_avx2_asm(bytes: &[u8]) -> usize {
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

/// 32-byte/iter AVX2 `asm!` scanner for JS string literals: stops at the first
/// occurrence of `quote`, `'\\'`, `'\n'`, or `'\r'`.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn scan_string_run_avx2_asm(bytes: &[u8], quote: u8) -> usize {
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

/// 32-byte/iter AVX2 `asm!` scanner for single-line comments: stops at `\n`, `\r`,
/// or `0xE2` (the UTF-8 lead byte of U+2028 / U+2029 line separators).
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn scan_line_comment_avx2_asm(bytes: &[u8]) -> usize {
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

/// 32-byte/iter AVX2 `asm!` scanner for JS template literals: stops at `` ` ``,
/// `'\\'`, `'$'`, or `'\r'`.
///
/// # Safety
/// - Caller must verify AVX2 CPU support.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn scan_template_run_avx2_asm(bytes: &[u8]) -> usize {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avx2_scanners_match_scalar_exhaustively() {
        // Test every byte value 0..=255 at every position 0..=64 inside a 96-byte buffer.
        for pos in 0..=64usize {
            // 1. ASCII identifier scanner
            let mut buf = vec![b'a'; 96];
            for b in 0u8..=255 {
                buf[pos] = b;
                let expected = scan_ascii_ident_scalar(&buf);
                let actual = scan_ascii_ident(&buf);
                assert_eq!(actual, expected, "ident mismatch at pos={pos}, byte={b:#x}");
                buf[pos] = b'Z';
            }

            // 2. String scanner (single and double quotes)
            let mut sbuf = vec![b'x'; 96];
            for quote in [b'\'', b'"'] {
                for b in 0u8..=255 {
                    sbuf[pos] = b;
                    let expected = scan_string_run_scalar(&sbuf, quote);
                    let actual = scan_string_run(&sbuf, quote);
                    assert_eq!(actual, expected, "string mismatch quote={quote} pos={pos} b={b:#x}");
                    sbuf[pos] = b'x';
                }
            }

            // 3. Whitespace + newline scanner
            let mut wbuf = vec![b' '; 96];
            if pos > 0 {
                wbuf[pos - 1] = b'\n';
            }
            wbuf[pos] = b'X';
            assert_eq!(scan_whitespace(&wbuf), scan_whitespace_scalar(&wbuf));
            if pos > 0 {
                wbuf[pos - 1] = b'\t';
            }
            wbuf[pos] = b'X';
            if pos + 1 < 96 {
                wbuf[pos + 1] = b'\n';
            }
            assert_eq!(
                scan_whitespace(&wbuf),
                scan_whitespace_scalar(&wbuf),
                "newline after stop byte must not leak at pos={pos}"
            );

            // 4. Line comment & template scanners
            let mut cbuf = vec![b'c'; 96];
            for stop in [b'\n', b'\r', 0xe2, b'a'] {
                cbuf[pos] = stop;
                assert_eq!(scan_line_comment(&cbuf), scan_line_comment_scalar(&cbuf));
            }
            let mut tbuf = vec![b't'; 96];
            for stop in [b'`', b'\\', b'$', b'\r', b'\n'] {
                tbuf[pos] = stop;
                assert_eq!(scan_template_run(&tbuf), scan_template_run_scalar(&tbuf));
            }
        }
    }
}
