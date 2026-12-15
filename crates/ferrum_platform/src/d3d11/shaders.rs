//! Embedded HLSL shaders with **precompiled DXBC** (zero cold-start `D3DCompile`).
//!
//! - `vs_main`: Vertex-ID driven quad (0..3 `TRIANGLESTRIP`) with constant-buffer NDC & UV bounds.
//! - `ps_ui`: 1:1 BGRA UI/webpage sampler (composited with premultiplied `ONE / INV_SRC_ALPHA`
//!   when a GPU NV12 video layer is active beneath punched transparent `<video>` holes).
//! - `ps_nv12`: Hardware bilinear NV12 (`R8_UNORM` Y + `R8G8_UNORM` interleaved UV) -> BGRA
//!   color-space conversion supporting ITU-R BT.709 & BT.601, limited & full range.
//!
//! Startup cost: Wave 2 loaded the 4 MB `d3dcompiler_47.dll` and ran three
//! synchronous `D3DCompile` calls on the UI thread before the first frame
//! (`about:blank` 91 ms -> 527 ms). The DXBC containers are now produced
//! offline by `fxc.exe` from `shaders.hlsl` and embedded with `include_bytes!`:
//!
//! ```text
//! fxc /nologo /T vs_4_0 /E vs_main /O3 /Fo vs_main.dxbc shaders.hlsl
//! fxc /nologo /T ps_4_0 /E ps_ui   /O3 /Fo ps_ui.dxbc   shaders.hlsl
//! fxc /nologo /T ps_4_0 /E ps_nv12 /O3 /Fo ps_nv12.dxbc shaders.hlsl
//! ```
//!
//! A compile-time FNV-1a hash of `shaders.hlsl` (CR bytes ignored) guards
//! against stale blobs: if someone edits the HLSL without regenerating the
//! DXBC, the presenter transparently falls back to runtime `D3DCompile`
//! (and `embedded_dxbc_matches_hlsl_source` fails in CI as a reminder).

use super::ffi::{Res, d3d_compile};
use std::sync::OnceLock;

pub(super) const SHADER_SOURCE: &str = include_str!("shaders.hlsl");

const EMBEDDED_VS: &[u8] = include_bytes!("vs_main.dxbc");
const EMBEDDED_PS_UI: &[u8] = include_bytes!("ps_ui.dxbc");
const EMBEDDED_PS_NV12: &[u8] = include_bytes!("ps_nv12.dxbc");

/// FNV-1a 64 of `shaders.hlsl` (CR bytes skipped) at the time the DXBC blobs were generated.
const EMBEDDED_SOURCE_HASH: u64 = 0xe424_2a9d_2485_fce1;

const fn source_hash(src: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < src.len() {
        let b = src[i];
        if b != b'\r' {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        i += 1;
    }
    h
}

const fn is_dxbc(blob: &[u8]) -> bool {
    blob.len() > 64 && blob[0] == b'D' && blob[1] == b'X' && blob[2] == b'B' && blob[3] == b'C'
}

/// True when the embedded DXBC blobs were generated from the current `shaders.hlsl`.
pub(super) const EMBEDDED_VALID: bool = source_hash(SHADER_SOURCE.as_bytes()) == EMBEDDED_SOURCE_HASH
    && is_dxbc(EMBEDDED_VS)
    && is_dxbc(EMBEDDED_PS_UI)
    && is_dxbc(EMBEDDED_PS_NV12);

/// Bytecode of one shader stage: either the embedded `'static` DXBC or a runtime compile.
pub(super) type Bytecode = &'static [u8];

fn runtime_compile(slot: &'static OnceLock<Res<Vec<u8>>>, entry: &[u8], target: &[u8]) -> Res<Bytecode> {
    slot.get_or_init(|| d3d_compile(SHADER_SOURCE, entry, target))
        .as_ref()
        .map(|v| v.as_slice())
        .map_err(Clone::clone)
}

/// Vertex shader bytecode (fullscreen / video quad).
pub(super) fn vs_bytecode() -> Res<Bytecode> {
    static RT: OnceLock<Res<Vec<u8>>> = OnceLock::new();
    if EMBEDDED_VALID {
        return Ok(EMBEDDED_VS);
    }
    runtime_compile(&RT, b"vs_main\0", b"vs_4_0\0")
}

/// UI blit pixel shader bytecode.
pub(super) fn ps_ui_bytecode() -> Res<Bytecode> {
    static RT: OnceLock<Res<Vec<u8>>> = OnceLock::new();
    if EMBEDDED_VALID {
        return Ok(EMBEDDED_PS_UI);
    }
    runtime_compile(&RT, b"ps_ui\0", b"ps_4_0\0")
}

/// NV12 -> BGRA pixel shader bytecode (requested lazily on the first video frame only).
pub(super) fn ps_nv12_bytecode() -> Res<Bytecode> {
    static RT: OnceLock<Res<Vec<u8>>> = OnceLock::new();
    if EMBEDDED_VALID {
        return Ok(EMBEDDED_PS_NV12);
    }
    runtime_compile(&RT, b"ps_nv12\0", b"ps_4_0\0")
}

/// Forces a runtime `D3DCompile` of a stage regardless of the embedded blobs (tests / recovery).
pub(super) fn compile_from_source(entry: &[u8], target: &[u8]) -> Res<Vec<u8>> {
    d3d_compile(SHADER_SOURCE, entry, target)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct QuadConstants {
    pub rect_ndc: [f32; 4],
    pub uv_bounds: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct YuvConstants {
    pub y_params: [f32; 4],
    pub coeffs: [f32; 4],
}

impl YuvConstants {
    pub(super) fn for_video(bt709: bool, full_range: bool, src_w: u32, src_h: u32) -> Self {
        // Matches ITU-R BT.709 / BT.601 studio & full range matrices used in media/color.rs.
        let (y_scale, y_bias) = if full_range {
            (1.0f32, 0.0f32)
        } else {
            (255.0f32 / 219.0f32, -16.0f32 / 255.0f32)
        };
        let (rv, gu, gv, bu) = match (bt709, full_range) {
            (false, false) => (1.596_027, -0.391_762, -0.812_968, 2.017_232),
            (false, true) => (1.402_000, -0.344_136, -0.714_136, 1.772_000),
            (true, false) => (1.792_741, -0.213_249, -0.532_909, 2.112_402),
            (true, true) => (1.574_800, -0.187_324, -0.468_124, 1.855_600),
        };
        // Handle odd coded dimensions accurately against `div_ceil(2)` chroma textures.
        let uv_w = src_w.div_ceil(2).max(1) * 2;
        let uv_h = src_h.div_ceil(2).max(1) * 2;
        let uv_scale_u = (src_w as f32) / (uv_w as f32);
        let uv_scale_v = (src_h as f32) / (uv_h as f32);
        Self {
            y_params: [y_scale, y_bias, uv_scale_u, uv_scale_v],
            coeffs: [rv, gu, gv, bu],
        }
    }
}

const _: () = assert!(size_of::<QuadConstants>() == 32 && size_of::<YuvConstants>() == 32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_dxbc_matches_hlsl_source() {
        assert_eq!(
            source_hash(SHADER_SOURCE.as_bytes()),
            EMBEDDED_SOURCE_HASH,
            "shaders.hlsl changed: regenerate *.dxbc with fxc (see module docs) and update EMBEDDED_SOURCE_HASH"
        );
        assert!(EMBEDDED_VALID);
    }
}
