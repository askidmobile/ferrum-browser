//! Direct3D 11 / DXVA2 hardware video decode context for Media Foundation MFTs.
//!
//! Dynamically loads `d3d11.dll` and `mfplat.dll` from `System32` only (zero external
//! crates, zero hard DLL import dependencies). If hardware D3D11 device creation or
//! DXVA readback is unavailable (e.g. headless VM, software adapter, or driver reset),
//! callers fall back cleanly to synchronous software Media Foundation decoding.
use super::{Format, com::*};
use std::{ptr, sync::OnceLock};

// Public Windows SDK GUIDs (d3d10.h, d3d11.h, mfobjects.h, mftransform.h).
pub(super) const MF_SA_D3D11_AWARE: Guid = guid(0x206b4fc8_fcf9_4c51_afe3_9764369e33a0);
const IID_ID3D10_MULTITHREAD: Guid = guid(0x9b7e4e00_342c_4106_a19f_4f2704f689f0);
const IID_ID3D11_TEXTURE2D: Guid = guid(0x6f15aaf2_d208_4e89_9ab4_489535d34f9c);
const IID_IMF_DXGI_BUFFER: Guid = guid(0xe7174cfa_1c9e_48b1_8866_626226bfc258);

const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_CREATE_DEVICE_VIDEO_SUPPORT: u32 = 0x800;
const D3D11_SDK_VERSION: u32 = 7;
const D3D_FEATURE_LEVEL_11_1: u32 = 0xb100;
const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;
const D3D_FEATURE_LEVEL_10_1: u32 = 0xa100;
const D3D_FEATURE_LEVEL_10_0: u32 = 0xa000;
const DXGI_FORMAT_NV12: u32 = 103;
const D3D11_USAGE_STAGING: u32 = 3;
const D3D11_CPU_ACCESS_READ: u32 = 0x0002_0000;
const D3D11_MAP_READ: u32 = 1;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: Raw, flags: u32) -> Raw;
    #[link_name = "GetProcAddress"]
    fn get_function(module: Raw, name: *const u8) -> Raw;
}

type D3D11CreateDeviceFn = unsafe extern "system" fn(
    Raw,
    u32,
    Raw,
    u32,
    *const u32,
    u32,
    u32,
    *mut Raw,
    *mut u32,
    *mut Raw,
) -> i32;

type MFCreateDXGIDeviceManagerFn = unsafe extern "system" fn(*mut u32, *mut Raw) -> i32;

struct DxvaApi {
    create_device: D3D11CreateDeviceFn,
    create_manager: MFCreateDXGIDeviceManagerFn,
}

impl DxvaApi {
    fn load() -> Option<Self> {
        let d3d_name: Vec<u16> = "d3d11.dll\0".encode_utf16().collect();
        let mf_name: Vec<u16> = "mfplat.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated DLL names restricted to System32 (`0x800`).
        // Modules remain loaded for the process lifetime.
        unsafe {
            let d3d = LoadLibraryExW(d3d_name.as_ptr(), ptr::null_mut(), 0x800);
            let mf = LoadLibraryExW(mf_name.as_ptr(), ptr::null_mut(), 0x800);
            if d3d.is_null() || mf.is_null() {
                return None;
            }
            let f_dev = get_function(d3d, b"D3D11CreateDevice\0".as_ptr());
            let f_mgr = get_function(mf, b"MFCreateDXGIDeviceManager\0".as_ptr());
            if f_dev.is_null() || f_mgr.is_null() {
                return None;
            }
            Some(Self {
                create_device: std::mem::transmute::<Raw, D3D11CreateDeviceFn>(f_dev),
                create_manager: std::mem::transmute::<Raw, MFCreateDXGIDeviceManagerFn>(f_mgr),
            })
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
struct MappedSubresource {
    data: *const u8,
    row_pitch: u32,
    depth_pitch: u32,
}

struct StagingTexture {
    tex: Com,
    width: u32,
    height: u32,
    format: u32,
}

struct MultithreadGuard<'a>(&'a Com);
impl<'a> MultithreadGuard<'a> {
    fn enter(mt: &'a Com) -> Self {
        // SAFETY: ID3D10Multithread::Enter is vtable slot 3 (void return).
        unsafe {
            let enter: unsafe extern "system" fn(Raw) = std::mem::transmute(mt.slot(3));
            enter(mt.raw());
        }
        Self(mt)
    }
}
impl Drop for MultithreadGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: ID3D10Multithread::Leave is vtable slot 4 (void return).
        unsafe {
            let leave: unsafe extern "system" fn(Raw) = std::mem::transmute(self.0.slot(4));
            leave(self.0.raw());
        }
    }
}

struct MapGuard<'a> {
    context: &'a Com,
    resource: &'a Com,
}
impl Drop for MapGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: ID3D11DeviceContext::Unmap is vtable slot 15 (void return).
        unsafe {
            let unmap: unsafe extern "system" fn(Raw, Raw, u32) =
                std::mem::transmute(self.context.slot(15));
            unmap(self.context.raw(), self.resource.raw(), 0);
        }
    }
}

/// Owns a hardware D3D11 video device, its immediate context, multithread lock,
/// an `IMFDXGIDeviceManager` bound to that device, and a reusable staging texture
/// for reading decoded NV12 surfaces into tightly-packed CPU/SHM buffers.
pub(super) struct DxvaContext {
    // Drop order: staging -> multithread -> context -> manager -> device.
    staging: Option<StagingTexture>,
    multithread: Com,
    context: Com,
    manager: Com,
    device: Com,
}

impl DxvaContext {
    pub(super) fn create() -> Res<Self> {
        static API: OnceLock<Option<DxvaApi>> = OnceLock::new();
        let api = API
            .get_or_init(DxvaApi::load)
            .as_ref()
            .ok_or("D3D11/MF DXVA API unavailable")?;

        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let levels_11_1 = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let levels_11_0 = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];

        let mut dev_raw = ptr::null_mut();
        let mut ctx_raw = ptr::null_mut();
        let mut chosen = 0u32;

        // SAFETY: Standard D3D11CreateDevice call on default hardware adapter.
        let mut hr = unsafe {
            (api.create_device)(
                ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                ptr::null_mut(),
                flags,
                levels_11_1.as_ptr(),
                levels_11_1.len() as u32,
                D3D11_SDK_VERSION,
                &mut dev_raw,
                &mut chosen,
                &mut ctx_raw,
            )
        };
        if hr < 0 {
            dev_raw = ptr::null_mut();
            ctx_raw = ptr::null_mut();
            hr = unsafe {
                (api.create_device)(
                    ptr::null_mut(),
                    D3D_DRIVER_TYPE_HARDWARE,
                    ptr::null_mut(),
                    flags,
                    levels_11_0.as_ptr(),
                    levels_11_0.len() as u32,
                    D3D11_SDK_VERSION,
                    &mut dev_raw,
                    &mut chosen,
                    &mut ctx_raw,
                )
            };
        }
        check(hr, "D3D11CreateDevice(VIDEO_SUPPORT)")?;
        let device = unsafe { Com::take(dev_raw)? };
        let context = unsafe { Com::take(ctx_raw)? };

        let multithread = device.query(&IID_ID3D10_MULTITHREAD)?;
        // SAFETY: ID3D10Multithread::SetMultithreadProtected is vtable slot 5 (BOOL -> BOOL).
        unsafe {
            let set_mt: unsafe extern "system" fn(Raw, i32) -> i32 =
                std::mem::transmute(multithread.slot(5));
            let _ = set_mt(multithread.raw(), 1);
        }

        let mut reset_token = 0u32;
        let mut mgr_raw = ptr::null_mut();
        // SAFETY: MFCreateDXGIDeviceManager writes an owned IMFDXGIDeviceManager.
        check(
            unsafe { (api.create_manager)(&mut reset_token, &mut mgr_raw) },
            "MFCreateDXGIDeviceManager",
        )?;
        let manager = unsafe { Com::take(mgr_raw)? };

        // SAFETY: IMFDXGIDeviceManager::ResetDevice is vtable slot 7.
        check(
            unsafe { invoke!(manager, 7, Raw => device.raw(), u32 => reset_token) },
            "IMFDXGIDeviceManager::ResetDevice",
        )?;

        Ok(Self {
            staging: None,
            multithread,
            context,
            manager,
            device,
        })
    }

    pub(super) fn manager_raw(&self) -> Raw {
        self.manager.raw()
    }

    fn ensure_staging(
        device: &Com,
        staging: &mut Option<StagingTexture>,
        width: u32,
        height: u32,
        format: u32,
    ) -> Res<()> {
        let reuse_ok = staging
            .as_ref()
            .is_some_and(|s| s.width == width && s.height == height && s.format == format);
        if !reuse_ok {
            let desc = Texture2dDesc {
                width,
                height,
                mip_levels: 1,
                array_size: 1,
                format,
                sample_count: 1,
                sample_quality: 0,
                usage: D3D11_USAGE_STAGING,
                bind_flags: 0,
                cpu_access_flags: D3D11_CPU_ACCESS_READ,
                misc_flags: 0,
            };
            let mut raw = ptr::null_mut();
            // SAFETY: ID3D11Device::CreateTexture2D is vtable slot 5.
            check(
                unsafe {
                    invoke!(
                        device,
                        5,
                        *const Texture2dDesc => &desc,
                        Raw => ptr::null_mut(),
                        *mut Raw => &mut raw
                    )
                },
                "CreateTexture2D(staging)",
            )?;
            let tex = unsafe { Com::take(raw)? };
            *staging = Some(StagingTexture {
                tex,
                width,
                height,
                format,
            });
        }
        Ok(())
    }

    /// If `sample` is backed by an `IMFDXGIBuffer` wrapping an NV12 `ID3D11Texture2D`,
    /// copies the decoded GPU surface via a reusable staging texture into `reuse`
    /// (tightly 16-byte row-aligned), updates `format` to match the packed NV12 layout,
    /// and returns `Ok(true)`. Returns `Ok(false)` if the sample is not a DXGI buffer.
    pub(super) fn read_nv12_sample(
        &mut self,
        sample: &Com,
        format: &mut Format,
        reuse: &mut Vec<u8>,
    ) -> Res<bool> {
        let Format::Nv12 {
            width,
            height,
            bt709,
            full,
            ..
        } = *format
        else {
            return Ok(false);
        };

        let mut buf_raw = ptr::null_mut();
        // SAFETY: IMFSample::GetBufferByIndex is vtable slot 40.
        if unsafe { invoke!(*sample, 40, u32 => 0, *mut Raw => &mut buf_raw) } < 0 {
            return Ok(false);
        }
        let buffer = unsafe { Com::take(buf_raw)? };
        let Ok(dxgi_buf) = buffer.query(&IID_IMF_DXGI_BUFFER) else {
            return Ok(false);
        };

        let mut tex_raw = ptr::null_mut();
        // SAFETY: IMFDXGIBuffer::GetResource is vtable slot 3.
        check(
            unsafe {
                invoke!(
                    dxgi_buf,
                    3,
                    *const Guid => &IID_ID3D11_TEXTURE2D,
                    *mut Raw => &mut tex_raw
                )
            },
            "IMFDXGIBuffer::GetResource",
        )?;
        let gpu_tex = unsafe { Com::take(tex_raw)? };

        let mut subresource = 0u32;
        // SAFETY: IMFDXGIBuffer::GetSubresourceIndex is vtable slot 4.
        check(
            unsafe { invoke!(dxgi_buf, 4, *mut u32 => &mut subresource) },
            "IMFDXGIBuffer::GetSubresourceIndex",
        )?;

        let mut desc = Texture2dDesc::default();
        // SAFETY: ID3D11Texture2D::GetDesc is vtable slot 10 (void return).
        unsafe {
            let get_desc: unsafe extern "system" fn(Raw, *mut Texture2dDesc) =
                std::mem::transmute(gpu_tex.slot(10));
            get_desc(gpu_tex.raw(), &mut desc);
        }

        if desc.format != DXGI_FORMAT_NV12
            || desc.width == 0
            || desc.height == 0
            || desc.width > 4096
            || desc.height > 4096
            || !desc.height.is_multiple_of(2)
        {
            return Err("Unsupported DXVA texture format or dimensions".into());
        }

        let vis_w = width.min(desc.width).max(1);
        let vis_h = height.min(desc.height).max(1);
        let out_pitch = vis_w.next_multiple_of(16);
        let out_rows = vis_h.next_multiple_of(2);
        let y_bytes = (out_pitch as usize)
            .checked_mul(out_rows as usize)
            .ok_or("NV12 plane overflow")?;
        let total_bytes = y_bytes
            .checked_add(y_bytes / 2)
            .ok_or("NV12 plane overflow")?;

        let _mt_guard = MultithreadGuard::enter(&self.multithread);
        Self::ensure_staging(
            &self.device,
            &mut self.staging,
            desc.width,
            desc.height,
            desc.format,
        )?;
        let staging = &self.staging.as_ref().unwrap().tex;

        // SAFETY: ID3D11DeviceContext::CopySubresourceRegion is vtable slot 46 (void return).
        unsafe {
            let copy_region: unsafe extern "system" fn(
                Raw,
                Raw,
                u32,
                u32,
                u32,
                u32,
                Raw,
                u32,
                Raw,
            ) = std::mem::transmute(self.context.slot(46));
            copy_region(
                self.context.raw(),
                staging.raw(),
                0,
                0,
                0,
                0,
                gpu_tex.raw(),
                subresource,
                ptr::null_mut(),
            );
        }

        let mut mapped = MappedSubresource {
            data: ptr::null(),
            row_pitch: 0,
            depth_pitch: 0,
        };
        // SAFETY: ID3D11DeviceContext::Map is vtable slot 14.
        check(
            unsafe {
                invoke!(
                    self.context,
                    14,
                    Raw => staging.raw(),
                    u32 => 0,
                    u32 => D3D11_MAP_READ,
                    u32 => 0,
                    *mut MappedSubresource => &mut mapped
                )
            },
            "ID3D11DeviceContext::Map",
        )?;
        let _map_guard = MapGuard {
            context: &self.context,
            resource: staging,
        };

        let row_pitch = mapped.row_pitch as usize;
        let uv_copy_w = (vis_w as usize).next_multiple_of(2);
        if mapped.data.is_null() || row_pitch < uv_copy_w || row_pitch > 32768 {
            return Err("Invalid mapped DXVA NV12 stride".into());
        }

        if reuse.len() != total_bytes {
            reuse.resize(total_bytes, 0);
        }
        let out_stride = out_pitch as usize;
        let vis_w_usize = vis_w as usize;
        let vis_h_usize = vis_h as usize;
        let out_rows_usize = out_rows as usize;
        let tex_h = desc.height as usize;

        // SAFETY: `mapped.data` points to an NV12 staging texture with `tex_h` luma rows
        // and `tex_h / 2` chroma rows, each of stride `row_pitch` bytes.
        unsafe {
            for y in 0..vis_h_usize {
                let src_row = std::slice::from_raw_parts(mapped.data.add(y * row_pitch), vis_w_usize);
                let dst_off = y * out_stride;
                reuse[dst_off..dst_off + vis_w_usize].copy_from_slice(src_row);
            }
            if out_rows_usize > vis_h_usize {
                let last_off = (vis_h_usize - 1) * out_stride;
                let pad_off = vis_h_usize * out_stride;
                reuse.copy_within(last_off..last_off + vis_w_usize, pad_off);
            }
            let src_uv_base = mapped.data.add(tex_h * row_pitch);
            let dst_uv_base = y_bytes;
            let uv_rows = out_rows_usize / 2;
            for y in 0..uv_rows {
                let src_row =
                    std::slice::from_raw_parts(src_uv_base.add(y * row_pitch), uv_copy_w);
                let dst_off = dst_uv_base + y * out_stride;
                reuse[dst_off..dst_off + uv_copy_w].copy_from_slice(src_row);
            }
        }

        *format = Format::Nv12 {
            width: vis_w,
            height: vis_h,
            pitch: out_pitch,
            rows: out_rows,
            bt709,
            full,
        };
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d3d11_abi_struct_sizes_match_windows_sdk_x64() {
        assert_eq!(std::mem::size_of::<Texture2dDesc>(), 44);
        assert_eq!(std::mem::size_of::<MappedSubresource>(), 16);
    }
}
