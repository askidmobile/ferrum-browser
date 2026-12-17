//! Baseline AArch64 NEON (ARMv8.0-A AdvSIMD) 16-byte/iter byte scanners for
//! JavaScript lexing and JSON scanning (100% ACG-safe in-binary static code,
//! zero RWX allocations, zero external crates).
//!
//! Target & Safety guarantees:
//! - Uses ONLY baseline AArch64 `neon` intrinsics (`core::arch::aarch64::*`),
//!   guaranteed available on Windows ARM64, Linux ARM64, and macOS Apple Silicon
//!   without optional extensions (`dotprod`, `sha3`, SVE, etc.).
//! - Gated on `target_endian = "little"` so the 4-bit-per-lane narrowing mask
//!   `vshrn_n_u16(vreinterpretq_u16_u8(mask), 4)` maps lane `k` (`0..16`)
//!   strictly to bits `4*k..4*k+4` of the resulting `u64`.
//! - All loads use unaligned `vld1q_u8` strictly within `bytes[..bytes.len() & !15]`
//!   (or `bytes[i..i+16]` with `bytes.len() - i >= 16` for `scan_json_string_neon`);
//!   never forms aligned pointer/reference casts from `&[u8]`, never over-reads
//!   past the slice end.

use core::arch::aarch64::{
    uint8x16_t, vceqq_u8, vcleq_u8, vcltq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8,
    vmvnq_u8, vorrq_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16, vsubq_u8,
};

use super::{first_lane_from_neon_nibble_mask, nibble_mask_before_lane};

/// Collapses a 16-lane NEON comparison mask (`0x00` or `0xFF` per byte) into a
/// little-endian 64-bit nibble mask where lane `k` (`0..16`) occupies bits
/// `4*k .. 4*k + 4` (`0xF` for match, `0x0` for no match).
#[inline(always)]
fn neon_nibble_mask(mask: uint8x16_t) -> u64 {
    // SAFETY: Baseline AArch64 NEON intrinsics operate purely on vector values.
    unsafe {
        let narrowed = vshrn_n_u16(vreinterpretq_u16_u8(mask), 4);
        vget_lane_u64(vreinterpret_u64_u8(narrowed), 0)
    }
}

/// 16-byte/iter baseline NEON prefix scanner for JS ASCII whitespace
/// (`0x09..=0x0D` or `0x20`), tracking whether `\n` (`0x0A`) or `\r` (`0x0D`)
/// occurred strictly before the first non-whitespace byte.
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback
/// and OR the newline flag.
#[inline(never)]
pub(super) fn scan_ws_neon(bytes: &[u8]) -> (usize, bool) {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON vector loads stay strictly inside `bytes[..end16]`
    // where `offset + 16 <= end16 <= bytes.len()`.
    unsafe {
        let c9 = vdupq_n_u8(9);
        let c4 = vdupq_n_u8(4);
        let c_sp = vdupq_n_u8(b' ');
        let c_lf = vdupq_n_u8(b'\n');
        let c_cr = vdupq_n_u8(b'\r');
        let mut saw_nl_vec = vdupq_n_u8(0);

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            // Unsigned range check: `b in 0x09..=0x0D` iff `b.wrapping_sub(9) <= 4`.
            let in_ctrl_ws = vcleq_u8(vsubq_u8(v, c9), c4);
            let is_ws = vorrq_u8(in_ctrl_ws, vceqq_u8(v, c_sp));
            let non_ws_bits = neon_nibble_mask(vmvnq_u8(is_ws));
            let nl = vorrq_u8(vceqq_u8(v, c_lf), vceqq_u8(v, c_cr));

            if let Some(lane) = first_lane_from_neon_nibble_mask(non_ws_bits) {
                let nl_before = (neon_nibble_mask(nl) & nibble_mask_before_lane(lane)) != 0;
                return (offset + lane, vmaxvq_u8(saw_nl_vec) != 0 || nl_before);
            }

            saw_nl_vec = vorrq_u8(saw_nl_vec, nl);
            offset += 16;
        }

        (offset, vmaxvq_u8(saw_nl_vec) != 0)
    }
}

/// 16-byte/iter baseline NEON prefix scanner for ASCII identifier continuation
/// characters `[A-Za-z0-9_$]`.
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback.
#[inline(never)]
pub(super) fn scan_ident_neon(bytes: &[u8]) -> usize {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON loads stay strictly inside `bytes[..end16]`.
    unsafe {
        let bit20 = vdupq_n_u8(0x20);
        let c_a = vdupq_n_u8(b'a');
        let c_25 = vdupq_n_u8(25);
        let c_0 = vdupq_n_u8(b'0');
        let c_9 = vdupq_n_u8(9);
        let c_under = vdupq_n_u8(b'_');
        let c_dollar = vdupq_n_u8(b'$');

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            let lower = vorrq_u8(v, bit20);
            let is_alpha = vcleq_u8(vsubq_u8(lower, c_a), c_25);
            let is_digit = vcleq_u8(vsubq_u8(v, c_0), c_9);
            let is_sym = vorrq_u8(vceqq_u8(v, c_under), vceqq_u8(v, c_dollar));
            let is_ident = vorrq_u8(vorrq_u8(is_alpha, is_digit), is_sym);
            let non_ident_bits = neon_nibble_mask(vmvnq_u8(is_ident));
            if let Some(lane) = first_lane_from_neon_nibble_mask(non_ident_bits) {
                return offset + lane;
            }
            offset += 16;
        }
    }

    offset
}

/// 16-byte/iter baseline NEON prefix scanner for JS string literals: stops at
/// the first occurrence of `quote`, `'\\'`, `'\n'`, or `'\r'`.
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback.
#[inline(never)]
pub(super) fn scan_string_neon(bytes: &[u8], quote: u8) -> usize {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON loads stay strictly inside `bytes[..end16]`.
    unsafe {
        let c_quote = vdupq_n_u8(quote);
        let c_bs = vdupq_n_u8(b'\\');
        let c_lf = vdupq_n_u8(b'\n');
        let c_cr = vdupq_n_u8(b'\r');

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            let m0 = vorrq_u8(vceqq_u8(v, c_quote), vceqq_u8(v, c_bs));
            let m1 = vorrq_u8(vceqq_u8(v, c_lf), vceqq_u8(v, c_cr));
            let bits = neon_nibble_mask(vorrq_u8(m0, m1));
            if let Some(lane) = first_lane_from_neon_nibble_mask(bits) {
                return offset + lane;
            }
            offset += 16;
        }
    }

    offset
}

/// 16-byte/iter baseline NEON prefix scanner for single-line JS comments: stops
/// at `\n`, `\r`, or `0xE2` (UTF-8 lead byte of U+2028 / U+2029 separators).
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback.
#[inline(never)]
pub(super) fn scan_line_comment_neon(bytes: &[u8]) -> usize {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON loads stay strictly inside `bytes[..end16]`.
    unsafe {
        let c_lf = vdupq_n_u8(b'\n');
        let c_cr = vdupq_n_u8(b'\r');
        let c_e2 = vdupq_n_u8(0xe2);

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            let m = vorrq_u8(vorrq_u8(vceqq_u8(v, c_lf), vceqq_u8(v, c_cr)), vceqq_u8(v, c_e2));
            let bits = neon_nibble_mask(m);
            if let Some(lane) = first_lane_from_neon_nibble_mask(bits) {
                return offset + lane;
            }
            offset += 16;
        }
    }

    offset
}

/// 16-byte/iter baseline NEON prefix scanner for JS template literals: stops at
/// `` ` ``, `'\\'`, `'$'`, or `'\r'`.
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback.
#[inline(never)]
pub(super) fn scan_template_neon(bytes: &[u8]) -> usize {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON loads stay strictly inside `bytes[..end16]`.
    unsafe {
        let c_bt = vdupq_n_u8(b'`');
        let c_bs = vdupq_n_u8(b'\\');
        let c_dl = vdupq_n_u8(b'$');
        let c_cr = vdupq_n_u8(b'\r');

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            let m0 = vorrq_u8(vceqq_u8(v, c_bt), vceqq_u8(v, c_bs));
            let m1 = vorrq_u8(vceqq_u8(v, c_dl), vceqq_u8(v, c_cr));
            let bits = neon_nibble_mask(vorrq_u8(m0, m1));
            if let Some(lane) = first_lane_from_neon_nibble_mask(bits) {
                return offset + lane;
            }
            offset += 16;
        }
    }

    offset
}

/// 16-byte/iter baseline NEON prefix scanner for JS block comments (`/* ... */`):
/// stops at `'*'`, `'\n'`, `'\r'`, or `0xE2` (UTF-8 lead byte of U+2028/U+2029).
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback
/// and verify `*/` / U+2028 / U+2029 across block boundaries.
#[inline(never)]
pub(super) fn scan_block_comment_neon(bytes: &[u8]) -> usize {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON loads stay strictly inside `bytes[..end16]`.
    unsafe {
        let c_star = vdupq_n_u8(b'*');
        let c_lf = vdupq_n_u8(b'\n');
        let c_cr = vdupq_n_u8(b'\r');
        let c_e2 = vdupq_n_u8(0xe2);

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            let m0 = vorrq_u8(vceqq_u8(v, c_star), vceqq_u8(v, c_lf));
            let m1 = vorrq_u8(vceqq_u8(v, c_cr), vceqq_u8(v, c_e2));
            let bits = neon_nibble_mask(vorrq_u8(m0, m1));
            if let Some(lane) = first_lane_from_neon_nibble_mask(bits) {
                return offset + lane;
            }
            offset += 16;
        }
    }

    offset
}

/// 16-byte/iter baseline NEON prefix scanner for strict JSON whitespace:
/// skips ONLY `0x20` (`' '`), `0x09` (`'\t'`), `0x0A` (`'\n'`), and `0x0D` (`'\r'`).
/// Never treats JS VT (`0x0B`), FF (`0x0C`), or any other byte as whitespace.
///
/// Prefix contract: processes whole 16-byte blocks in `bytes[..bytes.len() & !15]`.
/// The caller must finish `&bytes[consumed..]` with a portable scalar fallback.
#[inline(never)]
pub(super) fn scan_json_ws_neon(bytes: &[u8]) -> usize {
    let ptr = bytes.as_ptr();
    let end16 = bytes.len() & !15;
    let mut offset = 0usize;

    // SAFETY: Baseline AArch64 NEON loads stay strictly inside `bytes[..end16]`.
    unsafe {
        let c_sp = vdupq_n_u8(b' ');
        let c_tab = vdupq_n_u8(b'\t');
        let c_lf = vdupq_n_u8(b'\n');
        let c_cr = vdupq_n_u8(b'\r');

        while offset < end16 {
            let v = vld1q_u8(ptr.add(offset));
            let m0 = vorrq_u8(vceqq_u8(v, c_sp), vceqq_u8(v, c_tab));
            let m1 = vorrq_u8(vceqq_u8(v, c_lf), vceqq_u8(v, c_cr));
            let non_ws_bits = neon_nibble_mask(vmvnq_u8(vorrq_u8(m0, m1)));
            if let Some(lane) = first_lane_from_neon_nibble_mask(non_ws_bits) {
                return offset + lane;
            }
            offset += 16;
        }
    }

    offset
}

/// 16-byte/iter baseline NEON full scanner for JSON strings: scans `bytes[start..]`
/// until the first `"`, `\`, or unsigned ASCII control byte (`< 0x20`), including
/// any trailing `< 16`-byte scalar tail.
///
/// Full-result contract: returns the final absolute byte index in `bytes`
/// (`start..=bytes.len()`, or `start` if `start > bytes.len()`).
#[inline(never)]
pub(super) fn scan_json_string_neon(bytes: &[u8], start: usize) -> usize {
    let ptr = bytes.as_ptr();
    let mut i = start;

    // SAFETY: Every `vld1q_u8(ptr.add(i))` is guarded by `bytes.len().saturating_sub(i) >= 16`,
    // which guarantees `[ptr.add(i)..ptr.add(i + 16)]` lies strictly within `bytes`.
    unsafe {
        let c_quote = vdupq_n_u8(b'"');
        let c_bs = vdupq_n_u8(b'\\');
        let c_32 = vdupq_n_u8(0x20);

        while bytes.len().saturating_sub(i) >= 16 {
            let v = vld1q_u8(ptr.add(i));
            let m0 = vorrq_u8(vceqq_u8(v, c_quote), vceqq_u8(v, c_bs));
            let m = vorrq_u8(m0, vcltq_u8(v, c_32));
            let bits = neon_nibble_mask(m);
            if let Some(lane) = first_lane_from_neon_nibble_mask(bits) {
                return i + lane;
            }
            i += 16;
        }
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
