//! Direct3D 11 + DXGI Flip-Model hardware presenter and GPU NV12 video compositor.
//!
//! Architecture:
//! - Hardware `ID3D11Device` first, automatic fallback to `D3D_DRIVER_TYPE_WARP`,
//!   and caller fallback to GDI `CreateDIBSection` if D3D11 is unavailable or lost.
//! - `DXGI_SWAP_EFFECT_FLIP_DISCARD` (`B8G8R8A8_UNORM`, 2 buffers) with runtime
//!   `IDXGIFactory5::CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING)` so
//!   UI presentation is non-blocking and DWM/`PrintWindow(PW_RENDERFULLCONTENT)`-compatible.
//! - Dirty-row `UpdateSubresource` uploads only `[y0, y1)` of the webpage/UI texture.
//! - Hardware NV12 video layer: uploads `R8_UNORM` Y and `R8G8_UNORM` UV planes
//!   directly to GPU textures (skipping re-upload when `serial` is unchanged), draws
//!   the YUV->BGRA video quad clipped by hardware `RSSetScissorRects` FIRST, then
//!   composites the premultiplied BGRA UI+webpage layer ON TOP with `ONE / INV_SRC_ALPHA`
//!   so YouTube HTML controls, captions, gradients, rounded corners, and browser popups
//!   blend cleanly over 60 FPS GPU-decoded video.

mod ffi;
mod shaders;

use crate::{GpuScrollShift, GpuVideoOverlay, PixelBox, VideoRect};
use ffi::*;
use shaders::{QuadConstants, YuvConstants, ps_nv12_bytecode, ps_ui_bytecode, vs_bytecode};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;

/// Process-local direct NV12 video sink invoked from the media decode thread so
/// GPU-promoted `<video>` frames reach the broker D3D11 compositor even while
/// the tab's JS/layout/paint main thread is busy hydrating a heavy SPA.
pub type DirectNv12Sink = Arc<dyn Fn(&crate::Nv12Frame) + Send + Sync>;

static DIRECT_NV12_SINK: RwLock<Option<DirectNv12Sink>> = RwLock::new(None);

/// Registers or clears the process-local direct NV12 video sink.
pub fn set_direct_nv12_sink(sink: Option<DirectNv12Sink>) {
    let mut guard = DIRECT_NV12_SINK.write().unwrap_or_else(|e| e.into_inner());
    *guard = sink;
}

/// Forwards a freshly decoded NV12 frame directly to the registered sink (if any).
#[inline]
pub fn dispatch_direct_nv12(frame: &crate::Nv12Frame) {
    let sink = DIRECT_NV12_SINK
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(cb) = sink {
        cb(frame);
    }
}

/// D3D11 device + immediate context created ahead of time on a background thread.
struct PrewarmedDevice {
    device: Com,
    context: Com,
    driver: DriverKind,
}

// SAFETY: the device/context are created on the prewarm thread and then handed over
// exactly once (via `JoinHandle::join`, which establishes happens-before) to the UI
// thread; they are never accessed concurrently, satisfying `SINGLETHREADED`.
unsafe impl Send for PrewarmedDevice {}

static PREWARM: Mutex<Option<JoinHandle<Option<PrewarmedDevice>>>> = Mutex::new(None);

/// Starts loading `d3d11.dll` and creating the hardware D3D11 device on a background
/// thread so it overlaps with profile loading / renderer process spawn / window
/// creation on the UI thread. Idempotent; the next [`D3d11Presenter::new`] adopts it.
pub fn prewarm() {
    let Ok(mut slot) = PREWARM.lock() else {
        return;
    };
    if slot.is_some() {
        return;
    }
    let handle = std::thread::Builder::new()
        .name("ferrum-d3d11-prewarm".into())
        .spawn(|| {
            if !preload_d3d11() {
                return None;
            }
            create_best_device()
                .ok()
                .map(|(device, context, driver)| PrewarmedDevice { device, context, driver })
        });
    if let Ok(h) = handle {
        *slot = Some(h);
    }
}

fn take_prewarmed() -> Option<PrewarmedDevice> {
    let handle = PREWARM.lock().ok()?.take()?;
    handle.join().ok().flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentStatus {
    Ok,
    DeviceLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverKind {
    Hardware,
    Warp,
}

struct Nv12GpuSurface {
    width: u32,
    height: u32,
    y_tex: Com,
    y_srv: Com,
    uv_tex: Com,
    uv_srv: Com,
    last_serial: u64,
}

pub struct D3d11Presenter {
    driver: DriverKind,
    device: Com,
    context: Com,
    swap_chain: Com,
    rtv: Option<Com>,
    swap_width: u32,
    swap_height: u32,
    swap_flags: UINT,

    vs: Com,
    ps_ui: Com,
    /// Created lazily on the first video frame (non-video pages never touch it).
    ps_nv12: Option<Com>,
    cb_quad: Com,
    cb_yuv: Com,
    blend_opaque: Com,
    blend_premul: Com,
    rasterizer: Com,
    sampler_point: Com,
    sampler_linear: Com,

    ui_tex: Option<Com>,
    ui_srv: Option<Com>,
    ui_scroll_tex: Option<Com>,
    ui_width: u32,
    ui_height: u32,
    has_ui_frame: bool,

    video: Option<Nv12GpuSurface>,
    submitted_video: Option<u64>,
    last_video_rect: Option<(VideoRect, VideoRect, YuvConstants)>,
}

impl D3d11Presenter {
    /// Creates a Direct3D 11 presenter bound to `hwnd` (trying Hardware GPU first,
    /// then WARP software D3D11). Returns `Err` if D3D11 or shader compilation is
    /// unavailable so `Win32Window` can seamlessly use its GDI `DibBackbuffer`.
    pub fn new(hwnd: *mut c_void, width: u32, height: u32) -> Result<Self, String> {
        if hwnd.is_null() {
            return Err("Null HWND".into());
        }
        let (device, context, driver) = match take_prewarmed() {
            Some(p) => (p.device, p.context, p.driver),
            None => create_best_device()?,
        };

        let dxgi_dev = device.query_interface(&IID_IDXGIDEVICE)?;
        let adapter = dxgi_device_get_adapter(&dxgi_dev)?;
        let factory2 = dxgi_object_get_parent(&adapter, &IID_IDXGIFACTORY2)?;
        let _ = dxgi_factory_make_window_association(&factory2, hwnd, DXGI_MWA_NO_ALT_ENTER);

        let tearing_supported = dxgi_factory5_supports_tearing(&factory2);
        let w = width.max(1);
        let h = height.max(1);

        let (swap_chain, swap_flags) =
            create_best_swap_chain(&factory2, &device, hwnd, w, h, tearing_supported)?;

        let backbuf = dxgi_swap_chain_get_buffer(&swap_chain, 0, &IID_ID3D11TEXTURE2D)?;
        let rtv = d3d11_create_rtv(&device, &backbuf)?;

        let vs = match d3d11_create_vertex_shader(&device, vs_bytecode()?) {
            Ok(vs) => vs,
            // Embedded DXBC rejected by this runtime: recompile from HLSL once.
            Err(_) => d3d11_create_vertex_shader(
                &device,
                &shaders::compile_from_source(b"vs_main\0", b"vs_4_0\0")?,
            )?,
        };
        let ps_ui = match d3d11_create_pixel_shader(&device, ps_ui_bytecode()?) {
            Ok(ps) => ps,
            Err(_) => d3d11_create_pixel_shader(
                &device,
                &shaders::compile_from_source(b"ps_ui\0", b"ps_4_0\0")?,
            )?,
        };

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<QuadConstants>() as UINT,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let cb_quad = d3d11_create_buffer(&device, &cb_desc, None)?;
        let cb_yuv = d3d11_create_buffer(&device, &cb_desc, None)?;

        let mut opaque_desc = D3D11_BLEND_DESC::default();
        opaque_desc.RenderTarget[0].BlendEnable = 0;
        opaque_desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
        let blend_opaque = d3d11_create_blend_state(&device, &opaque_desc)?;

        let mut premul_desc = D3D11_BLEND_DESC::default();
        premul_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: 1,
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL,
        };
        let blend_premul = d3d11_create_blend_state(&device, &premul_desc)?;

        let rs_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: 0,
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: 1,
            ScissorEnable: 1,
            MultisampleEnable: 0,
            AntialiasedLineEnable: 0,
        };
        let rasterizer = d3d11_create_rasterizer_state(&device, &rs_desc)?;

        let make_sampler = |filter: UINT| {
            d3d11_create_sampler_state(
                &device,
                &D3D11_SAMPLER_DESC {
                    Filter: filter,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MipLODBias: 0.0,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    BorderColor: [0.0; 4],
                    MinLOD: 0.0,
                    MaxLOD: f32::MAX,
                },
            )
        };
        let sampler_point = make_sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?;
        let sampler_linear = make_sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;

        Ok(Self {
            driver,
            device,
            context,
            swap_chain,
            rtv: Some(rtv),
            swap_width: w,
            swap_height: h,
            swap_flags,
            vs,
            ps_ui,
            ps_nv12: None,
            cb_quad,
            cb_yuv,
            blend_opaque,
            blend_premul,
            rasterizer,
            sampler_point,
            sampler_linear,
            ui_tex: None,
            ui_srv: None,
            ui_scroll_tex: None,
            ui_width: 0,
            ui_height: 0,
            has_ui_frame: false,
            video: None,
            submitted_video: None,
            last_video_rect: None,
        })
    }

    #[inline]
    pub fn driver_kind(&self) -> DriverKind {
        self.driver
    }

    #[inline]
    pub fn size(&self) -> (u32, u32) {
        (self.swap_width, self.swap_height)
    }

    #[inline]
    pub fn has_ui_frame(&self) -> bool {
        self.has_ui_frame
    }

    /// Only an actual video draw followed by a successful DXGI submission
    /// qualifies. A resident texture alone is not a presentation.
    pub(crate) fn submitted_video(&self) -> Option<u64> {
        self.submitted_video
    }

    /// Resizes the DXGI swap chain backbuffers cleanly when the window client area changes.
    pub fn resize(&mut self, width: u32, height: u32) -> PresentStatus {
        let w = width.max(1);
        let h = height.max(1);
        if w == self.swap_width && h == self.swap_height && self.rtv.is_some() {
            return PresentStatus::Ok;
        }
        // Release all references to backbuffer before calling ResizeBuffers.
        ctx_om_set_render_targets(&self.context, None);
        self.rtv = None;

        let hr = dxgi_swap_chain_resize_buffers(
            &self.swap_chain,
            0,
            w,
            h,
            DXGI_FORMAT_UNKNOWN,
            self.swap_flags,
        );
        if hr < 0 {
            return if is_device_lost(hr) {
                PresentStatus::DeviceLost
            } else {
                // Attempt to rebind the existing backbuffer on transient resize failure.
                if let Ok(bb) = dxgi_swap_chain_get_buffer(&self.swap_chain, 0, &IID_ID3D11TEXTURE2D)
                    && let Ok(rtv) = d3d11_create_rtv(&self.device, &bb)
                {
                    self.rtv = Some(rtv);
                }
                PresentStatus::Ok
            };
        }
        match dxgi_swap_chain_get_buffer(&self.swap_chain, 0, &IID_ID3D11TEXTURE2D)
            .and_then(|bb| d3d11_create_rtv(&self.device, &bb))
        {
            Ok(rtv) => {
                self.rtv = Some(rtv);
                self.swap_width = w;
                self.swap_height = h;
                PresentStatus::Ok
            }
            Err(_) => PresentStatus::DeviceLost,
        }
    }

    /// Uploads rows `[y0, y1)` of `pixels_bgra` (`width * height` premultiplied BGRA)
    /// and optionally composites an NV12 GPU video layer underneath transparent holes.
    pub fn present_with_video(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        y0: u32,
        y1: u32,
        video: Option<GpuVideoOverlay<'_>>,
    ) -> PresentStatus {
        let cy0 = y0.min(height);
        let cy1 = y1.min(height);
        let boxes = if cy1 > cy0 {
            [PixelBox {
                x: 0,
                y: cy0,
                width,
                height: cy1 - cy0,
            }]
        } else {
            [PixelBox::default()]
        };
        let slice = if cy1 > cy0 { &boxes[..] } else { &[] };
        self.present_damage(pixels_bgra, width, height, None, slice, video)
    }

    /// Shifts a cached GPU viewport sub-rectangle in VRAM (`CopySubresourceRegion`) when
    /// `shift` is `Some`, uploads only `dirty_boxes` over PCIe (`UpdateSubresource`), and
    /// composites optional NV12 video.
    pub fn present_damage(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        shift: Option<GpuScrollShift>,
        dirty_boxes: &[PixelBox],
        video: Option<GpuVideoOverlay<'_>>,
    ) -> PresentStatus {
        self.submitted_video = None;
        let Some(count) = (width as usize).checked_mul(height as usize) else {
            return PresentStatus::Ok;
        };
        if count == 0 || pixels_bgra.len() < count {
            return PresentStatus::Ok;
        }

        if self.swap_width != width || self.swap_height != height || self.rtv.is_none() {
            if self.resize(width, height) == PresentStatus::DeviceLost {
                return PresentStatus::DeviceLost;
            }
        }

        let recreated_ui =
            self.ui_tex.is_none() || self.ui_width != width || self.ui_height != height;
        if recreated_ui {
            if self.allocate_ui_texture(width, height).is_err() {
                return PresentStatus::DeviceLost;
            }
            self.has_ui_frame = false;
        }

        if recreated_ui || !self.has_ui_frame {
            if let Some(ui_tex) = &self.ui_tex {
                let dst_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: width,
                    bottom: height,
                    back: 1,
                };
                // SAFETY: `pixels_bgra.len() >= width * height`.
                unsafe {
                    ctx_update_subresource(
                        &self.context,
                        ui_tex,
                        0,
                        Some(&dst_box),
                        pixels_bgra.as_ptr().cast(),
                        width * 4,
                    );
                }
                self.has_ui_frame = true;
            }
        } else {
            let mut shift_fallback_box = None;
            if let Some(sh) = shift {
                let rx = sh.rect.x.min(width);
                let ry = sh.rect.y.min(height);
                let rw = sh.rect.width.min(width - rx);
                let rh = sh.rect.height.min(height - ry);
                let s = sh.dy.unsigned_abs();
                if rw > 0 && rh > 0 && sh.dy != 0 {
                    if s < rh && self.ensure_scroll_texture(width, height) {
                        if let (Some(ui_tex), Some(scr_tex)) = (&self.ui_tex, &self.ui_scroll_tex) {
                            if sh.dy > 0 {
                                let b1 = D3D11_BOX {
                                    left: rx,
                                    top: ry + s,
                                    front: 0,
                                    right: rx + rw,
                                    bottom: ry + rh,
                                    back: 1,
                                };
                                let b2 = D3D11_BOX {
                                    left: rx,
                                    top: ry,
                                    front: 0,
                                    right: rx + rw,
                                    bottom: ry + rh - s,
                                    back: 1,
                                };
                                // SAFETY: `ui_tex` and `scr_tex` are distinct `(width, height)` textures
                                // and both boxes lie strictly inside `[0..width) x [0..height)`.
                                unsafe {
                                    ctx_copy_subresource_region(
                                        &self.context,
                                        scr_tex,
                                        0,
                                        rx,
                                        ry,
                                        0,
                                        ui_tex,
                                        0,
                                        Some(&b1),
                                    );
                                    ctx_copy_subresource_region(
                                        &self.context,
                                        ui_tex,
                                        0,
                                        rx,
                                        ry,
                                        0,
                                        scr_tex,
                                        0,
                                        Some(&b2),
                                    );
                                }
                            } else {
                                let b1 = D3D11_BOX {
                                    left: rx,
                                    top: ry,
                                    front: 0,
                                    right: rx + rw,
                                    bottom: ry + rh - s,
                                    back: 1,
                                };
                                let b2 = D3D11_BOX {
                                    left: rx,
                                    top: ry + s,
                                    front: 0,
                                    right: rx + rw,
                                    bottom: ry + rh,
                                    back: 1,
                                };
                                // SAFETY: `ui_tex` and `scr_tex` are distinct `(width, height)` textures.
                                unsafe {
                                    ctx_copy_subresource_region(
                                        &self.context,
                                        scr_tex,
                                        0,
                                        rx,
                                        ry + s,
                                        0,
                                        ui_tex,
                                        0,
                                        Some(&b1),
                                    );
                                    ctx_copy_subresource_region(
                                        &self.context,
                                        ui_tex,
                                        0,
                                        rx,
                                        ry + s,
                                        0,
                                        scr_tex,
                                        0,
                                        Some(&b2),
                                    );
                                }
                            }
                        }
                    } else {
                        shift_fallback_box = Some(PixelBox {
                            x: rx,
                            y: ry,
                            width: rw,
                            height: rh,
                        });
                    }
                }
            }

            if let Some(ui_tex) = &self.ui_tex {
                for b in shift_fallback_box.iter().chain(dirty_boxes.iter()) {
                    let x0 = b.x.min(width);
                    let y0 = b.y.min(height);
                    let x1 = b.x.saturating_add(b.width).min(width);
                    let y1 = b.y.saturating_add(b.height).min(height);
                    if x1 <= x0 || y1 <= y0 {
                        continue;
                    }
                    // When `x0 > 0 && y1 == height`, upload `y0 .. y1 - 1` with `width * 4`
                    // pitch and the bottom-most row `y1 - 1 .. y1` with tight `(x1 - x0) * 4`
                    // pitch so even drivers that prefetch `SrcRowPitch` on the last row stay
                    // strictly inside `pixels_bgra[..count]`.
                    let split_last = x0 > 0 && y1 == height;
                    let main_y1 = if split_last { y1 - 1 } else { y1 };
                    if main_y1 > y0 {
                        let dst_box = D3D11_BOX {
                            left: x0,
                            top: y0,
                            front: 0,
                            right: x1,
                            bottom: main_y1,
                            back: 1,
                        };
                        let start_px = (y0 as usize) * (width as usize) + (x0 as usize);
                        unsafe {
                            ctx_update_subresource(
                                &self.context,
                                ui_tex,
                                0,
                                Some(&dst_box),
                                pixels_bgra.as_ptr().add(start_px).cast(),
                                width * 4,
                            );
                        }
                    }
                    if split_last {
                        let last_y = height - 1;
                        let dst_box = D3D11_BOX {
                            left: x0,
                            top: last_y,
                            front: 0,
                            right: x1,
                            bottom: height,
                            back: 1,
                        };
                        let start_px = (last_y as usize) * (width as usize) + (x0 as usize);
                        unsafe {
                            ctx_update_subresource(
                                &self.context,
                                ui_tex,
                                0,
                                Some(&dst_box),
                                pixels_bgra.as_ptr().add(start_px).cast(),
                                (x1 - x0) * 4,
                            );
                        }
                    }
                }
            }
        }

        if let Some(v) = video {
            if !self.upload_video(&v) {
                self.last_video_rect = None;
            }
        } else {
            self.last_video_rect = None;
        }

        self.draw_and_present()
    }

    /// Fast-path video-only presentation: uploads ONLY the new NV12 Y+UV planes
    /// (zero UI texture upload, zero chrome/webpage redraw) and presents immediately.
    /// Returns `Ok(true)` if presented, `Ok(false)` if no resident UI frame exists yet.
    pub fn present_video_only(&mut self, video: GpuVideoOverlay<'_>) -> Result<bool, PresentStatus> {
        self.submitted_video = None;
        if !self.has_ui_frame || self.ui_srv.is_none() || self.rtv.is_none() {
            return Ok(false);
        }
        if !self.upload_video(&video) {
            return Ok(false);
        }
        match self.draw_and_present() {
            PresentStatus::Ok => Ok(true),
            PresentStatus::DeviceLost => Err(PresentStatus::DeviceLost),
        }
    }

    /// Re-presents the already-uploaded GPU textures (used by `WM_PAINT` expose events).
    pub fn re_present(&mut self) -> PresentStatus {
        if !self.has_ui_frame || self.ui_srv.is_none() || self.rtv.is_none() {
            return PresentStatus::Ok;
        }
        self.draw_and_present()
    }

    fn allocate_ui_texture(&mut self, width: u32, height: u32) -> Res<()> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let tex = d3d11_create_texture2d(&self.device, &desc, None)?;
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            MostDetailedMip: 0,
            MipLevels: 1,
            _pad: [0; 2],
        };
        let srv = d3d11_create_srv(&self.device, &tex, &srv_desc)?;
        self.ui_tex = Some(tex);
        self.ui_srv = Some(srv);
        self.ui_scroll_tex = None;
        self.ui_width = width;
        self.ui_height = height;
        Ok(())
    }

    fn ensure_scroll_texture(&mut self, width: u32, height: u32) -> bool {
        if self.ui_scroll_tex.is_some() && self.ui_width == width && self.ui_height == height {
            return true;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        match d3d11_create_texture2d(&self.device, &desc, None) {
            Ok(tex) => {
                self.ui_scroll_tex = Some(tex);
                true
            }
            Err(_) => false,
        }
    }

    fn upload_video(&mut self, v: &GpuVideoOverlay<'_>) -> bool {
        if v.src_w == 0
            || v.src_h == 0
            || v.src_w > 8192
            || v.src_h > 8192
            || v.dst_rect.width <= 0.5
            || v.dst_rect.height <= 0.5
            || v.clip_rect.width <= 0.5
            || v.clip_rect.height <= 0.5
        {
            return false;
        }
        let uv_w = v.src_w.div_ceil(2);
        let uv_h = v.src_h.div_ceil(2);
        if v.stride_y < v.src_w || v.stride_uv < uv_w * 2 {
            return false;
        }
        if self.ps_nv12.is_none() {
            let created = ps_nv12_bytecode()
                .and_then(|bc| d3d11_create_pixel_shader(&self.device, bc))
                .or_else(|_| {
                    shaders::compile_from_source(b"ps_nv12\0", b"ps_4_0\0")
                        .and_then(|bc| d3d11_create_pixel_shader(&self.device, &bc))
                });
            match created {
                Ok(ps) => self.ps_nv12 = Some(ps),
                Err(_) => return false,
            }
        }
        let Some(y_needed) = (v.stride_y as usize).checked_mul(v.src_h as usize) else {
            return false;
        };
        let Some(uv_needed) = (v.stride_uv as usize).checked_mul(uv_h as usize) else {
            return false;
        };
        if v.y_plane.len() < y_needed || v.uv_plane.len() < uv_needed {
            return false;
        }

        let need_alloc = match &self.video {
            Some(surf) => surf.width != v.src_w || surf.height != v.src_h,
            None => true,
        };
        if need_alloc {
            let y_desc = D3D11_TEXTURE2D_DESC {
                Width: v.src_w,
                Height: v.src_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let uv_desc = D3D11_TEXTURE2D_DESC {
                Width: uv_w,
                Height: uv_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let y_srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                MostDetailedMip: 0,
                MipLevels: 1,
                _pad: [0; 2],
            };
            let uv_srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                MostDetailedMip: 0,
                MipLevels: 1,
                _pad: [0; 2],
            };
            let Ok(y_tex) = d3d11_create_texture2d(&self.device, &y_desc, None) else {
                self.video = None;
                return false;
            };
            let Ok(y_srv) = d3d11_create_srv(&self.device, &y_tex, &y_srv_desc) else {
                self.video = None;
                return false;
            };
            let Ok(uv_tex) = d3d11_create_texture2d(&self.device, &uv_desc, None) else {
                self.video = None;
                return false;
            };
            let Ok(uv_srv) = d3d11_create_srv(&self.device, &uv_tex, &uv_srv_desc) else {
                self.video = None;
                return false;
            };
            self.video = Some(Nv12GpuSurface {
                width: v.src_w,
                height: v.src_h,
                y_tex,
                y_srv,
                uv_tex,
                uv_srv,
                last_serial: u64::MAX,
            });
        }

        let surf = self.video.as_mut().unwrap();
        if surf.last_serial != v.serial {
            // SAFETY: lengths validated against `stride_y * src_h` and `stride_uv * uv_h` above.
            unsafe {
                ctx_update_subresource(
                    &self.context,
                    &surf.y_tex,
                    0,
                    None,
                    v.y_plane.as_ptr().cast(),
                    v.stride_y,
                );
                ctx_update_subresource(
                    &self.context,
                    &surf.uv_tex,
                    0,
                    None,
                    v.uv_plane.as_ptr().cast(),
                    v.stride_uv,
                );
            }
            surf.last_serial = v.serial;
        }

        let yuv = YuvConstants::for_video(v.bt709, v.full_range, v.src_w, v.src_h);
        self.last_video_rect = Some((v.dst_rect, v.clip_rect, yuv));
        true
    }

    fn draw_and_present(&mut self) -> PresentStatus {
        self.submitted_video = None;
        let mut drawn_video = None;
        let Some(rtv) = self.rtv.as_ref() else {
            return PresentStatus::Ok;
        };
        let Some(ui_srv) = self.ui_srv.as_ref() else {
            return PresentStatus::Ok;
        };

        let sw = self.swap_width as f32;
        let sh = self.swap_height as f32;

        ctx_om_set_render_targets(&self.context, Some(rtv));
        ctx_ia_set_input_layout_null(&self.context);
        ctx_ia_set_primitive_topology(&self.context, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        ctx_rs_set_state(&self.context, &self.rasterizer);
        ctx_rs_set_viewports(
            &self.context,
            &D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: sw,
                Height: sh,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            },
        );
        ctx_vs_set_shader(&self.context, &self.vs);
        ctx_vs_set_constant_buffers(&self.context, 0, &[self.cb_quad.raw()]);

        let full_scissor = D3D11_RECT {
            left: 0,
            top: 0,
            right: self.swap_width as i32,
            bottom: self.swap_height as i32,
        };

        let has_video =
            self.last_video_rect.is_some() && self.video.is_some() && self.ps_nv12.is_some();
        if has_video {
            let (dst, clip, yuv) = self.last_video_rect.unwrap();
            let surf = self.video.as_ref().unwrap();
            let ps_nv12 = self.ps_nv12.as_ref().unwrap();

            // Clear to opaque black under punched holes (handles letterbox edges cleanly).
            ctx_clear_rtv(&self.context, rtv, [0.031, 0.039, 0.055, 1.0]);

            // Pass 1: Hardware NV12 -> BGRA video quad clipped to CSS/viewport clip_rect.
            let sx0 = (clip.x.floor() as i32).clamp(0, self.swap_width as i32);
            let sy0 = (clip.y.floor() as i32).clamp(0, self.swap_height as i32);
            let sx1 = ((clip.x + clip.width).ceil() as i32).clamp(sx0, self.swap_width as i32);
            let sy1 = ((clip.y + clip.height).ceil() as i32).clamp(sy0, self.swap_height as i32);

            if sx1 > sx0 && sy1 > sy0 {
                let quad = QuadConstants {
                    rect_ndc: [
                        (dst.x / sw) * 2.0 - 1.0,
                        1.0 - (dst.y / sh) * 2.0,
                        ((dst.x + dst.width) / sw) * 2.0 - 1.0,
                        1.0 - ((dst.y + dst.height) / sh) * 2.0,
                    ],
                    uv_bounds: [0.0, 0.0, 1.0, 1.0],
                };
                // SAFETY: `quad` and `yuv` match constant buffer byte sizes (32 bytes each).
                unsafe {
                    ctx_update_subresource(
                        &self.context,
                        &self.cb_quad,
                        0,
                        None,
                        (&raw const quad).cast(),
                        0,
                    );
                    ctx_update_subresource(
                        &self.context,
                        &self.cb_yuv,
                        0,
                        None,
                        (&raw const yuv).cast(),
                        0,
                    );
                }
                ctx_rs_set_scissor_rects(
                    &self.context,
                    &D3D11_RECT {
                        left: sx0,
                        top: sy0,
                        right: sx1,
                        bottom: sy1,
                    },
                );
                ctx_om_set_blend_state(&self.context, Some(&self.blend_opaque));
                ctx_ps_set_shader(&self.context, ps_nv12);
                ctx_ps_set_constant_buffers(&self.context, 0, &[self.cb_yuv.raw()]);
                ctx_ps_set_samplers(&self.context, 0, &[self.sampler_linear.raw()]);
                ctx_ps_set_shader_resources(&self.context, 0, &[surf.y_srv.raw(), surf.uv_srv.raw()]);
                ctx_draw(&self.context, 4, 0);
                drawn_video = Some(surf.last_serial);
            }

            // Pass 2: Composite premultiplied BGRA UI + webpage texture ON TOP of video.
            let full_quad = QuadConstants {
                rect_ndc: [-1.0, 1.0, 1.0, -1.0],
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
            };
            unsafe {
                ctx_update_subresource(
                    &self.context,
                    &self.cb_quad,
                    0,
                    None,
                    (&raw const full_quad).cast(),
                    0,
                );
            }
            ctx_rs_set_scissor_rects(&self.context, &full_scissor);
            ctx_om_set_blend_state(&self.context, Some(&self.blend_premul));
            ctx_ps_set_shader(&self.context, &self.ps_ui);
            ctx_ps_set_samplers(&self.context, 0, &[self.sampler_point.raw()]);
            ctx_ps_set_shader_resources(&self.context, 0, &[ui_srv.raw(), null_mut()]);
            ctx_draw(&self.context, 4, 0);
        } else {
            // Single opaque fullscreen UI pass.
            let full_quad = QuadConstants {
                rect_ndc: [-1.0, 1.0, 1.0, -1.0],
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
            };
            unsafe {
                ctx_update_subresource(
                    &self.context,
                    &self.cb_quad,
                    0,
                    None,
                    (&raw const full_quad).cast(),
                    0,
                );
            }
            ctx_rs_set_scissor_rects(&self.context, &full_scissor);
            ctx_om_set_blend_state(&self.context, Some(&self.blend_opaque));
            ctx_ps_set_shader(&self.context, &self.ps_ui);
            ctx_ps_set_samplers(&self.context, 0, &[self.sampler_point.raw()]);
            ctx_ps_set_shader_resources(&self.context, 0, &[ui_srv.raw(), null_mut()]);
            ctx_draw(&self.context, 4, 0);
        }

        // Unbind SRVs before flip to avoid runtime hazards on subsequent updates.
        ctx_ps_set_shader_resources(&self.context, 0, &[null_mut(), null_mut()]);

        // Under Windows 10/11 DWM windowed composition, `Present(0, 0)` on a
        // 3-buffer `DXGI_SWAP_EFFECT_FLIP_DISCARD` swap chain is non-blocking on
        // the CPU UI thread while DWM latches the latest completed backbuffer on
        // VBlank cleanly without mid-scanout tearing (avoiding `ALLOW_TEARING`).
        let hr = dxgi_swap_chain_present(&self.swap_chain, 0, 0);
        if hr == 0 {
            self.submitted_video = drawn_video;
        }
        if hr < 0 && is_device_lost(hr) {
            return PresentStatus::DeviceLost;
        }
        PresentStatus::Ok
    }
}

fn create_best_device() -> Result<(Com, Com, DriverKind), String> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED;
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

    for (driver_type, kind) in [
        (D3D_DRIVER_TYPE_HARDWARE, DriverKind::Hardware),
        (D3D_DRIVER_TYPE_WARP, DriverKind::Warp),
    ] {
        match d3d11_create_device(driver_type, flags, &levels_11_1) {
            Ok((dev, ctx, _)) => return Ok((dev, ctx, kind)),
            Err(hr) if hr == E_INVALIDARG => {
                if let Ok((dev, ctx, _)) = d3d11_create_device(driver_type, flags, &levels_11_0) {
                    return Ok((dev, ctx, kind));
                }
            }
            Err(_) => {}
        }
    }
    Err("Failed to create Direct3D 11 device (hardware and WARP unavailable)".into())
}

fn create_best_swap_chain(
    factory2: &Com,
    device: &Com,
    hwnd: HWND,
    width: u32,
    height: u32,
    _tearing_supported: bool,
) -> Result<(Com, UINT), String> {
    let attempts = [
        (
            DXGI_SWAP_EFFECT_FLIP_DISCARD,
            3,
            DXGI_SCALING_NONE,
            DXGI_ALPHA_MODE_IGNORE,
            0,
        ),
        (
            DXGI_SWAP_EFFECT_FLIP_DISCARD,
            3,
            DXGI_SCALING_STRETCH,
            DXGI_ALPHA_MODE_IGNORE,
            0,
        ),
        (
            DXGI_SWAP_EFFECT_FLIP_DISCARD,
            2,
            DXGI_SCALING_STRETCH,
            DXGI_ALPHA_MODE_UNSPECIFIED,
            0,
        ),
        (
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            2,
            DXGI_SCALING_STRETCH,
            DXGI_ALPHA_MODE_UNSPECIFIED,
            0,
        ),
        (
            DXGI_SWAP_EFFECT_DISCARD,
            2,
            DXGI_SCALING_STRETCH,
            DXGI_ALPHA_MODE_UNSPECIFIED,
            0,
        ),
    ];

    let mut last_hr = E_INVALIDARG;
    for (swap_effect, buf_count, scaling, alpha_mode, flags) in attempts {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: 0,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: buf_count,
            Scaling: scaling,
            SwapEffect: swap_effect,
            AlphaMode: alpha_mode,
            Flags: flags,
        };
        match dxgi_factory2_create_swap_chain_for_hwnd(factory2, device, hwnd, &desc) {
            Ok(sc) => return Ok((sc, flags)),
            Err(hr) => last_hr = hr,
        }
    }
    Err(format!(
        "CreateSwapChainForHwnd failed across all flip/legacy modes: HRESULT {last_hr:#010x}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaders_compile_cleanly_via_d3dcompiler() {
        for (entry, target) in [
            (&b"vs_main\0"[..], &b"vs_4_0\0"[..]),
            (b"ps_ui\0", b"ps_4_0\0"),
            (b"ps_nv12\0", b"ps_4_0\0"),
        ] {
            let compiled = shaders::compile_from_source(entry, target)
                .expect("D3DCompile must compile embedded HLSL shaders");
            assert!(compiled.len() > 64);
            // DXBC container magic "DXBC"
            assert_eq!(&compiled[..4], b"DXBC");
        }
    }

    #[test]
    fn embedded_dxbc_is_used_without_runtime_compile() {
        assert!(shaders::EMBEDDED_VALID);
        for bc in [vs_bytecode().unwrap(), ps_ui_bytecode().unwrap(), ps_nv12_bytecode().unwrap()] {
            assert_eq!(&bc[..4], b"DXBC");
        }
    }

    #[test]
    fn embedded_dxbc_creates_shaders_on_warp_or_hardware() {
        let Ok((device, _ctx, _)) = create_best_device() else {
            return; // No D3D11 at all on this host (CI); GDI fallback covers it.
        };
        assert!(d3d11_create_vertex_shader(&device, vs_bytecode().unwrap()).is_ok());
        assert!(d3d11_create_pixel_shader(&device, ps_ui_bytecode().unwrap()).is_ok());
        assert!(d3d11_create_pixel_shader(&device, ps_nv12_bytecode().unwrap()).is_ok());
    }

    #[test]
    fn yuv_constants_match_bt709_and_odd_dimensions() {
        let c = YuvConstants::for_video(true, false, 853, 480);
        assert!((c.y_params[0] - 255.0 / 219.0).abs() < 1e-5);
        assert!((c.y_params[1] - (-16.0 / 255.0)).abs() < 1e-5);
        // 853 -> uv_w = 427 * 2 = 854 -> scale = 853/854
        assert!((c.y_params[2] - 853.0 / 854.0).abs() < 1e-5);
        assert!((c.y_params[3] - 1.0).abs() < 1e-5);
    }
}
