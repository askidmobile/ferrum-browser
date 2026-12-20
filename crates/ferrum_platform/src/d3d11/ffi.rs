//! Raw x86_64 Windows Direct3D 11, DXGI 1.2/1.5, and D3DCompiler COM FFI.
//!
//! Zero external crates: dynamically loads `d3d11.dll` and `d3dcompiler_47.dll`
//! so builds need no extra linker import libraries and gracefully fall back to
//! GDI if a minimal Windows environment lacks Direct3D 11.
#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::OnceLock;

pub(super) type Raw = *mut c_void;
pub(super) type HWND = *mut c_void;
pub(super) type HMODULE = *mut c_void;
pub(super) type HRESULT = i32;
pub(super) type UINT = u32;
pub(super) type BOOL = i32;
pub(super) type Res<T> = Result<T, String>;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Guid(u32, u16, u16, [u8; 8]);

pub(super) const fn guid(n: u128) -> Guid {
    Guid(
        (n >> 96) as u32,
        (n >> 80) as u16,
        (n >> 64) as u16,
        (n as u64).to_be_bytes(),
    )
}

pub(super) const IID_IDXGIDEVICE: Guid = guid(0x54ec77fa_1377_44e6_8c32_88fd5f44c84c);
pub(super) const IID_IDXGIADAPTER: Guid = guid(0x2411e7e1_12ac_4ccf_bd14_9798e8534dc0);
pub(super) const IID_IDXGIFACTORY2: Guid = guid(0x50c83a1c_e072_4c48_87b0_3630fa36a6d0);
pub(super) const IID_IDXGIFACTORY5: Guid = guid(0x7632e1f5_ee65_4dca_87fd_84cd75f8838d);
pub(super) const IID_ID3D11TEXTURE2D: Guid = guid(0x6f15aaf2_d208_4e89_9ab4_489535d34f9c);

// D3D11 / DXGI constants
pub(super) const D3D11_SDK_VERSION: UINT = 7;
pub(super) const D3D_DRIVER_TYPE_HARDWARE: UINT = 1;
pub(super) const D3D_DRIVER_TYPE_WARP: UINT = 5;

pub(super) const D3D_FEATURE_LEVEL_11_1: UINT = 0xb100;
pub(super) const D3D_FEATURE_LEVEL_11_0: UINT = 0xb000;
pub(super) const D3D_FEATURE_LEVEL_10_1: UINT = 0xa100;
pub(super) const D3D_FEATURE_LEVEL_10_0: UINT = 0xa000;

pub(super) const D3D11_CREATE_DEVICE_SINGLETHREADED: UINT = 0x01;
pub(super) const D3D11_CREATE_DEVICE_BGRA_SUPPORT: UINT = 0x20;

pub(super) const DXGI_FORMAT_UNKNOWN: UINT = 0;
pub(super) const DXGI_FORMAT_R8G8_UNORM: UINT = 49;
pub(super) const DXGI_FORMAT_R8_UNORM: UINT = 61;
pub(super) const DXGI_FORMAT_B8G8R8A8_UNORM: UINT = 87;

pub(super) const DXGI_USAGE_RENDER_TARGET_OUTPUT: UINT = 1 << (1 + 4);
pub(super) const DXGI_SCALING_STRETCH: UINT = 0;
pub(super) const DXGI_SCALING_NONE: UINT = 1;
pub(super) const DXGI_SWAP_EFFECT_DISCARD: UINT = 0;
pub(super) const DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL: UINT = 3;
pub(super) const DXGI_SWAP_EFFECT_FLIP_DISCARD: UINT = 4;
pub(super) const DXGI_ALPHA_MODE_UNSPECIFIED: UINT = 0;
pub(super) const DXGI_ALPHA_MODE_IGNORE: UINT = 3;
pub(super) const DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: UINT = 0x0800;
pub(super) const DXGI_PRESENT_ALLOW_TEARING: UINT = 0x0200;
pub(super) const DXGI_MWA_NO_ALT_ENTER: UINT = 1 << 1;
pub(super) const DXGI_FEATURE_PRESENT_ALLOW_TEARING: UINT = 0;

pub(super) const DXGI_ERROR_DEVICE_REMOVED: HRESULT = 0x887A_0005u32 as HRESULT;
pub(super) const DXGI_ERROR_DEVICE_HUNG: HRESULT = 0x887A_0006u32 as HRESULT;
pub(super) const DXGI_ERROR_DEVICE_RESET: HRESULT = 0x887A_0007u32 as HRESULT;
pub(super) const E_INVALIDARG: HRESULT = 0x8007_0057u32 as HRESULT;

pub(super) const D3D11_USAGE_DEFAULT: UINT = 0;
pub(super) const D3D11_BIND_CONSTANT_BUFFER: UINT = 0x04;
pub(super) const D3D11_BIND_SHADER_RESOURCE: UINT = 0x08;
pub(super) const D3D11_SRV_DIMENSION_TEXTURE2D: UINT = 4;

pub(super) const D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP: UINT = 5;

pub(super) const D3D11_BLEND_ONE: UINT = 2;
pub(super) const D3D11_BLEND_INV_SRC_ALPHA: UINT = 6;
pub(super) const D3D11_BLEND_OP_ADD: UINT = 1;
pub(super) const D3D11_COLOR_WRITE_ENABLE_ALL: u8 = 0x0F;

pub(super) const D3D11_FILL_SOLID: UINT = 3;
pub(super) const D3D11_CULL_NONE: UINT = 1;

pub(super) const D3D11_FILTER_MIN_MAG_MIP_POINT: UINT = 0x00;
pub(super) const D3D11_FILTER_MIN_MAG_MIP_LINEAR: UINT = 0x15;
pub(super) const D3D11_TEXTURE_ADDRESS_CLAMP: UINT = 3;
pub(super) const D3D11_COMPARISON_NEVER: UINT = 1;

pub(super) const D3DCOMPILE_OPTIMIZATION_LEVEL3: UINT = 1 << 15;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DXGI_SAMPLE_DESC {
    pub Count: UINT,
    pub Quality: UINT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DXGI_SWAP_CHAIN_DESC1 {
    pub Width: UINT,
    pub Height: UINT,
    pub Format: UINT,
    pub Stereo: BOOL,
    pub SampleDesc: DXGI_SAMPLE_DESC,
    pub BufferUsage: UINT,
    pub BufferCount: UINT,
    pub Scaling: UINT,
    pub SwapEffect: UINT,
    pub AlphaMode: UINT,
    pub Flags: UINT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_TEXTURE2D_DESC {
    pub Width: UINT,
    pub Height: UINT,
    pub MipLevels: UINT,
    pub ArraySize: UINT,
    pub Format: UINT,
    pub SampleDesc: DXGI_SAMPLE_DESC,
    pub Usage: UINT,
    pub BindFlags: UINT,
    pub CPUAccessFlags: UINT,
    pub MiscFlags: UINT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_SHADER_RESOURCE_VIEW_DESC {
    pub Format: UINT,
    pub ViewDimension: UINT,
    pub MostDetailedMip: UINT,
    pub MipLevels: UINT,
    pub _pad: [UINT; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_BUFFER_DESC {
    pub ByteWidth: UINT,
    pub Usage: UINT,
    pub BindFlags: UINT,
    pub CPUAccessFlags: UINT,
    pub MiscFlags: UINT,
    pub StructureByteStride: UINT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct D3D11_SUBRESOURCE_DATA {
    pub pSysMem: *const c_void,
    pub SysMemPitch: UINT,
    pub SysMemSlicePitch: UINT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_BOX {
    pub left: UINT,
    pub top: UINT,
    pub front: UINT,
    pub right: UINT,
    pub bottom: UINT,
    pub back: UINT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_VIEWPORT {
    pub TopLeftX: f32,
    pub TopLeftY: f32,
    pub Width: f32,
    pub Height: f32,
    pub MinDepth: f32,
    pub MaxDepth: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_RENDER_TARGET_BLEND_DESC {
    pub BlendEnable: BOOL,
    pub SrcBlend: UINT,
    pub DestBlend: UINT,
    pub BlendOp: UINT,
    pub SrcBlendAlpha: UINT,
    pub DestBlendAlpha: UINT,
    pub BlendOpAlpha: UINT,
    pub RenderTargetWriteMask: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_BLEND_DESC {
    pub AlphaToCoverageEnable: BOOL,
    pub IndependentBlendEnable: BOOL,
    pub RenderTarget: [D3D11_RENDER_TARGET_BLEND_DESC; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_RASTERIZER_DESC {
    pub FillMode: UINT,
    pub CullMode: UINT,
    pub FrontCounterClockwise: BOOL,
    pub DepthBias: i32,
    pub DepthBiasClamp: f32,
    pub SlopeScaledDepthBias: f32,
    pub DepthClipEnable: BOOL,
    pub ScissorEnable: BOOL,
    pub MultisampleEnable: BOOL,
    pub AntialiasedLineEnable: BOOL,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct D3D11_SAMPLER_DESC {
    pub Filter: UINT,
    pub AddressU: UINT,
    pub AddressV: UINT,
    pub AddressW: UINT,
    pub MipLODBias: f32,
    pub MaxAnisotropy: UINT,
    pub ComparisonFunc: UINT,
    pub BorderColor: [f32; 4],
    pub MinLOD: f32,
    pub MaxLOD: f32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<Guid>() == 16
        && size_of::<DXGI_SWAP_CHAIN_DESC1>() == 48
        && size_of::<D3D11_TEXTURE2D_DESC>() == 44
        && size_of::<D3D11_SHADER_RESOURCE_VIEW_DESC>() == 24
        && size_of::<D3D11_BUFFER_DESC>() == 24
        && size_of::<D3D11_SUBRESOURCE_DATA>() == 16
        && size_of::<D3D11_BOX>() == 24
        && size_of::<D3D11_VIEWPORT>() == 24
        && size_of::<D3D11_RECT>() == 16
        && size_of::<D3D11_RENDER_TARGET_BLEND_DESC>() == 32
        && size_of::<D3D11_BLEND_DESC>() == 264
        && size_of::<D3D11_RASTERIZER_DESC>() == 40
        && size_of::<D3D11_SAMPLER_DESC>() == 52
);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> HMODULE;
    fn GetProcAddress(module: HMODULE, proc_name: *const u8) -> Raw;
}

type FnD3D11CreateDevice = unsafe extern "system" fn(
    pAdapter: Raw,
    DriverType: UINT,
    Software: HMODULE,
    Flags: UINT,
    pFeatureLevels: *const UINT,
    FeatureLevels: UINT,
    SDKVersion: UINT,
    ppDevice: *mut Raw,
    pFeatureLevel: *mut UINT,
    ppImmediateContext: *mut Raw,
) -> HRESULT;

type FnD3DCompile = unsafe extern "system" fn(
    pSrcData: *const c_void,
    SrcDataSize: usize,
    pSourceName: *const u8,
    pDefines: *const c_void,
    pInclude: *const c_void,
    pEntrypoint: *const u8,
    pTarget: *const u8,
    Flags1: UINT,
    Flags2: UINT,
    ppCode: *mut Raw,
    ppErrorMsgs: *mut Raw,
) -> HRESULT;

struct D3dProcs {
    create_device: FnD3D11CreateDevice,
}

struct CompilerProcs {
    compile: FnD3DCompile,
}

fn load_wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

fn load_procs() -> Result<&'static D3dProcs, String> {
    static PROCS: OnceLock<Result<D3dProcs, String>> = OnceLock::new();
    PROCS
        .get_or_init(|| unsafe {
            let d3d11_w = load_wide("d3d11.dll");
            let d3d11 = LoadLibraryW(d3d11_w.as_ptr());
            if d3d11.is_null() {
                return Err("d3d11.dll unavailable".into());
            }
            let create_ptr = GetProcAddress(d3d11, b"D3D11CreateDevice\0".as_ptr());
            if create_ptr.is_null() {
                return Err("D3D11CreateDevice export missing".into());
            }
            Ok(D3dProcs {
                create_device: std::mem::transmute::<Raw, FnD3D11CreateDevice>(create_ptr),
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Lazily loads `d3dcompiler_47.dll` ONLY when embedded DXBC is stale/unusable
/// (normal startup never maps the 4 MB compiler DLL).
fn load_compiler() -> Result<&'static CompilerProcs, String> {
    static PROCS: OnceLock<Result<CompilerProcs, String>> = OnceLock::new();
    PROCS
        .get_or_init(|| unsafe {
            let mut comp_ptr = null_mut();
            for dll in ["d3dcompiler_47.dll", "d3dcompiler_46.dll", "d3dcompiler_43.dll"] {
                let w = load_wide(dll);
                let h = LoadLibraryW(w.as_ptr());
                if !h.is_null() {
                    let p = GetProcAddress(h, b"D3DCompile\0".as_ptr());
                    if !p.is_null() {
                        comp_ptr = p;
                        break;
                    }
                }
            }
            if comp_ptr.is_null() {
                return Err("d3dcompiler_47.dll D3DCompile unavailable".into());
            }
            Ok(CompilerProcs {
                compile: std::mem::transmute::<Raw, FnD3DCompile>(comp_ptr),
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(super) fn check(hr: HRESULT, op: &str) -> Res<()> {
    if hr < 0 {
        Err(format!("{op}: HRESULT {hr:#010x}"))
    } else {
        Ok(())
    }
}

pub(super) fn is_device_lost(hr: HRESULT) -> bool {
    hr == DXGI_ERROR_DEVICE_REMOVED
        || hr == DXGI_ERROR_DEVICE_RESET
        || hr == DXGI_ERROR_DEVICE_HUNG
}

/// Owned COM interface reference (`IUnknown::Release` on drop).
pub(super) struct Com(NonNull<c_void>);

impl Com {
    /// SAFETY: `ptr` must be a freshly owned COM reference to the expected interface.
    pub(super) unsafe fn take(ptr: Raw) -> Res<Self> {
        NonNull::new(ptr)
            .map(Self)
            .ok_or_else(|| String::from("Null COM interface pointer"))
    }

    #[inline]
    pub(super) fn raw(&self) -> Raw {
        self.0.as_ptr()
    }

    /// SAFETY: `index` must be in-bounds for this COM interface's vtable.
    #[inline]
    pub(super) unsafe fn slot(&self, index: usize) -> Raw {
        unsafe { *(*self.raw().cast::<*const Raw>()).add(index) }
    }

    pub(super) fn query_interface(&self, iid: &Guid) -> Res<Com> {
        let mut out = null_mut();
        // SAFETY: slot 0 of every COM interface is IUnknown::QueryInterface.
        let hr = unsafe {
            let f: unsafe extern "system" fn(Raw, *const Guid, *mut Raw) -> HRESULT =
                std::mem::transmute(self.slot(0));
            f(self.raw(), iid, &mut out)
        };
        check(hr, "QueryInterface")?;
        // SAFETY: QueryInterface returns a new owned reference on S_OK.
        unsafe { Self::take(out) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: slot 2 of every COM interface is IUnknown::Release.
        unsafe {
            let release: unsafe extern "system" fn(Raw) -> u32 = std::mem::transmute(self.slot(2));
            release(self.raw());
        }
    }
}

pub(super) fn d3d11_create_device(
    driver_type: UINT,
    flags: UINT,
    feature_levels: &[UINT],
) -> Result<(Com, Com, UINT), HRESULT> {
    let procs = load_procs().map_err(|_| E_INVALIDARG)?;
    let mut device = null_mut();
    let mut context = null_mut();
    let mut level = 0u32;
    // SAFETY: all pointers and counts match D3D11CreateDevice's ABI.
    let hr = unsafe {
        (procs.create_device)(
            null_mut(),
            driver_type,
            null_mut(),
            flags,
            feature_levels.as_ptr(),
            feature_levels.len() as UINT,
            D3D11_SDK_VERSION,
            &mut device,
            &mut level,
            &mut context,
        )
    };
    if hr < 0 {
        return Err(hr);
    }
    // SAFETY: D3D11CreateDevice returned S_OK with owned device and immediate context.
    let dev = unsafe { Com::take(device) }.map_err(|_| E_INVALIDARG)?;
    let ctx = unsafe { Com::take(context) }.map_err(|_| E_INVALIDARG)?;
    Ok((dev, ctx, level))
}

/// Loads `d3d11.dll` + resolves `D3D11CreateDevice` (safe to call from any thread to prewarm).
pub(super) fn preload_d3d11() -> bool {
    load_procs().is_ok()
}

pub(super) fn d3d_compile(source: &str, entry_cstr: &[u8], target_cstr: &[u8]) -> Res<Vec<u8>> {
    let procs = load_compiler()?;
    let mut code = null_mut();
    let mut errs = null_mut();
    // SAFETY: `source` bytes and NUL-terminated ASCII entry/target strings remain live.
    let hr = unsafe {
        (procs.compile)(
            source.as_ptr().cast(),
            source.len(),
            b"ferrum_d3d11.hlsl\0".as_ptr(),
            null(),
            null(),
            entry_cstr.as_ptr(),
            target_cstr.as_ptr(),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            &mut errs,
        )
    };
    let err_blob = if !errs.is_null() {
        // SAFETY: D3DCompile returns an owned ID3DBlob on errors.
        unsafe { Com::take(errs).ok() }
    } else {
        None
    };
    if hr < 0 {
        let detail = err_blob
            .as_ref()
            .map(|b| String::from_utf8_lossy(blob_bytes(b)).into_owned())
            .unwrap_or_default();
        return Err(format!("D3DCompile HRESULT {hr:#010x}: {detail}"));
    }
    // SAFETY: D3DCompile succeeded and populated `code` with an owned ID3DBlob.
    let blob = unsafe { Com::take(code)? };
    Ok(blob_bytes(&blob).to_vec())
}

fn blob_bytes(blob: &Com) -> &[u8] {
    // SAFETY: ID3DBlob slot 3 = GetBufferPointer, slot 4 = GetBufferSize.
    unsafe {
        let get_ptr: unsafe extern "system" fn(Raw) -> *const u8 =
            std::mem::transmute(blob.slot(3));
        let get_len: unsafe extern "system" fn(Raw) -> usize = std::mem::transmute(blob.slot(4));
        let ptr = get_ptr(blob.raw());
        let len = get_len(blob.raw());
        if ptr.is_null() || len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(ptr, len)
        }
    }
}

// --- DXGI typed calls ---

pub(super) fn dxgi_device_get_adapter(dxgi_dev: &Com) -> Res<Com> {
    let mut adapter = null_mut();
    // SAFETY: IDXGIDevice slot 7 = GetAdapter.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *mut Raw) -> HRESULT =
            std::mem::transmute(dxgi_dev.slot(7));
        f(dxgi_dev.raw(), &mut adapter)
    };
    check(hr, "IDXGIDevice::GetAdapter")?;
    unsafe { Com::take(adapter) }
}

pub(super) fn dxgi_object_get_parent(obj: &Com, iid: &Guid) -> Res<Com> {
    let mut parent = null_mut();
    // SAFETY: IDXGIObject slot 6 = GetParent.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *const Guid, *mut Raw) -> HRESULT =
            std::mem::transmute(obj.slot(6));
        f(obj.raw(), iid, &mut parent)
    };
    check(hr, "IDXGIObject::GetParent")?;
    unsafe { Com::take(parent) }
}

pub(super) fn dxgi_factory_make_window_association(
    factory: &Com,
    hwnd: HWND,
    flags: UINT,
) -> Res<()> {
    // SAFETY: IDXGIFactory slot 8 = MakeWindowAssociation.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, HWND, UINT) -> HRESULT =
            std::mem::transmute(factory.slot(8));
        f(factory.raw(), hwnd, flags)
    };
    check(hr, "IDXGIFactory::MakeWindowAssociation")
}

pub(super) fn dxgi_factory2_create_swap_chain_for_hwnd(
    factory2: &Com,
    device: &Com,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Result<Com, HRESULT> {
    let mut sc = null_mut();
    // SAFETY: IDXGIFactory2 slot 15 = CreateSwapChainForHwnd.
    let hr = unsafe {
        let f: unsafe extern "system" fn(
            Raw,
            Raw,
            HWND,
            *const DXGI_SWAP_CHAIN_DESC1,
            *const c_void,
            Raw,
            *mut Raw,
        ) -> HRESULT = std::mem::transmute(factory2.slot(15));
        f(
            factory2.raw(),
            device.raw(),
            hwnd,
            desc,
            null(),
            null_mut(),
            &mut sc,
        )
    };
    if hr < 0 {
        return Err(hr);
    }
    unsafe { Com::take(sc) }.map_err(|_| E_INVALIDARG)
}

pub(super) fn dxgi_factory5_supports_tearing(factory2: &Com) -> bool {
    let Ok(factory5) = factory2.query_interface(&IID_IDXGIFACTORY5) else {
        return false;
    };
    let mut allow: BOOL = 0;
    // SAFETY: IDXGIFactory5 slot 28 = CheckFeatureSupport.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, *mut c_void, UINT) -> HRESULT =
            std::mem::transmute(factory5.slot(28));
        f(
            factory5.raw(),
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&raw mut allow).cast(),
            size_of::<BOOL>() as UINT,
        )
    };
    hr >= 0 && allow != 0
}

pub(super) fn dxgi_swap_chain_present(sc: &Com, sync_interval: UINT, flags: UINT) -> HRESULT {
    // SAFETY: IDXGISwapChain slot 8 = Present.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT) -> HRESULT =
            std::mem::transmute(sc.slot(8));
        f(sc.raw(), sync_interval, flags)
    }
}

pub(super) fn dxgi_swap_chain_get_buffer(sc: &Com, index: UINT, iid: &Guid) -> Res<Com> {
    let mut surface = null_mut();
    // SAFETY: IDXGISwapChain slot 9 = GetBuffer.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, *const Guid, *mut Raw) -> HRESULT =
            std::mem::transmute(sc.slot(9));
        f(sc.raw(), index, iid, &mut surface)
    };
    check(hr, "IDXGISwapChain::GetBuffer")?;
    unsafe { Com::take(surface) }
}

pub(super) fn dxgi_swap_chain_resize_buffers(
    sc: &Com,
    buffer_count: UINT,
    width: UINT,
    height: UINT,
    new_format: UINT,
    flags: UINT,
) -> HRESULT {
    // SAFETY: IDXGISwapChain slot 13 = ResizeBuffers.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT, UINT, UINT, UINT) -> HRESULT =
            std::mem::transmute(sc.slot(13));
        f(sc.raw(), buffer_count, width, height, new_format, flags)
    }
}

// --- ID3D11Device typed calls ---

pub(super) fn d3d11_create_buffer(
    dev: &Com,
    desc: &D3D11_BUFFER_DESC,
    init: Option<&D3D11_SUBRESOURCE_DATA>,
) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 3 = CreateBuffer.
    let hr = unsafe {
        let f: unsafe extern "system" fn(
            Raw,
            *const D3D11_BUFFER_DESC,
            *const D3D11_SUBRESOURCE_DATA,
            *mut Raw,
        ) -> HRESULT = std::mem::transmute(dev.slot(3));
        f(
            dev.raw(),
            desc,
            init.map_or(null(), |d| d as *const _),
            &mut out,
        )
    };
    check(hr, "ID3D11Device::CreateBuffer")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_texture2d(
    dev: &Com,
    desc: &D3D11_TEXTURE2D_DESC,
    init: Option<&D3D11_SUBRESOURCE_DATA>,
) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 5 = CreateTexture2D.
    let hr = unsafe {
        let f: unsafe extern "system" fn(
            Raw,
            *const D3D11_TEXTURE2D_DESC,
            *const D3D11_SUBRESOURCE_DATA,
            *mut Raw,
        ) -> HRESULT = std::mem::transmute(dev.slot(5));
        f(
            dev.raw(),
            desc,
            init.map_or(null(), |d| d as *const _),
            &mut out,
        )
    };
    check(hr, "ID3D11Device::CreateTexture2D")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_srv(
    dev: &Com,
    resource: &Com,
    desc: &D3D11_SHADER_RESOURCE_VIEW_DESC,
) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 7 = CreateShaderResourceView.
    let hr = unsafe {
        let f: unsafe extern "system" fn(
            Raw,
            Raw,
            *const D3D11_SHADER_RESOURCE_VIEW_DESC,
            *mut Raw,
        ) -> HRESULT = std::mem::transmute(dev.slot(7));
        f(dev.raw(), resource.raw(), desc, &mut out)
    };
    check(hr, "ID3D11Device::CreateShaderResourceView")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_rtv(dev: &Com, resource: &Com) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 9 = CreateRenderTargetView (null desc uses texture format).
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, Raw, *const c_void, *mut Raw) -> HRESULT =
            std::mem::transmute(dev.slot(9));
        f(dev.raw(), resource.raw(), null(), &mut out)
    };
    check(hr, "ID3D11Device::CreateRenderTargetView")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_vertex_shader(dev: &Com, bytecode: &[u8]) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 12 = CreateVertexShader.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *const c_void, usize, Raw, *mut Raw) -> HRESULT =
            std::mem::transmute(dev.slot(12));
        f(
            dev.raw(),
            bytecode.as_ptr().cast(),
            bytecode.len(),
            null_mut(),
            &mut out,
        )
    };
    check(hr, "ID3D11Device::CreateVertexShader")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_pixel_shader(dev: &Com, bytecode: &[u8]) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 15 = CreatePixelShader.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *const c_void, usize, Raw, *mut Raw) -> HRESULT =
            std::mem::transmute(dev.slot(15));
        f(
            dev.raw(),
            bytecode.as_ptr().cast(),
            bytecode.len(),
            null_mut(),
            &mut out,
        )
    };
    check(hr, "ID3D11Device::CreatePixelShader")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_blend_state(dev: &Com, desc: &D3D11_BLEND_DESC) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 20 = CreateBlendState.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *const D3D11_BLEND_DESC, *mut Raw) -> HRESULT =
            std::mem::transmute(dev.slot(20));
        f(dev.raw(), desc, &mut out)
    };
    check(hr, "ID3D11Device::CreateBlendState")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_rasterizer_state(dev: &Com, desc: &D3D11_RASTERIZER_DESC) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 22 = CreateRasterizerState.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *const D3D11_RASTERIZER_DESC, *mut Raw) -> HRESULT =
            std::mem::transmute(dev.slot(22));
        f(dev.raw(), desc, &mut out)
    };
    check(hr, "ID3D11Device::CreateRasterizerState")?;
    unsafe { Com::take(out) }
}

pub(super) fn d3d11_create_sampler_state(dev: &Com, desc: &D3D11_SAMPLER_DESC) -> Res<Com> {
    let mut out = null_mut();
    // SAFETY: ID3D11Device slot 23 = CreateSamplerState.
    let hr = unsafe {
        let f: unsafe extern "system" fn(Raw, *const D3D11_SAMPLER_DESC, *mut Raw) -> HRESULT =
            std::mem::transmute(dev.slot(23));
        f(dev.raw(), desc, &mut out)
    };
    check(hr, "ID3D11Device::CreateSamplerState")?;
    unsafe { Com::take(out) }
}

// --- ID3D11DeviceContext typed calls ---

pub(super) fn ctx_vs_set_constant_buffers(ctx: &Com, start: UINT, bufs: &[Raw]) {
    // SAFETY: ID3D11DeviceContext slot 7 = VSSetConstantBuffers.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT, *const Raw) =
            std::mem::transmute(ctx.slot(7));
        f(ctx.raw(), start, bufs.len() as UINT, bufs.as_ptr());
    }
}

pub(super) fn ctx_ps_set_shader_resources(ctx: &Com, start: UINT, srvs: &[Raw]) {
    // SAFETY: ID3D11DeviceContext slot 8 = PSSetShaderResources.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT, *const Raw) =
            std::mem::transmute(ctx.slot(8));
        f(ctx.raw(), start, srvs.len() as UINT, srvs.as_ptr());
    }
}

pub(super) fn ctx_ps_set_shader(ctx: &Com, ps: &Com) {
    // SAFETY: ID3D11DeviceContext slot 9 = PSSetShader.
    unsafe {
        let f: unsafe extern "system" fn(Raw, Raw, *const Raw, UINT) =
            std::mem::transmute(ctx.slot(9));
        f(ctx.raw(), ps.raw(), null(), 0);
    }
}

pub(super) fn ctx_ps_set_samplers(ctx: &Com, start: UINT, samplers: &[Raw]) {
    // SAFETY: ID3D11DeviceContext slot 10 = PSSetSamplers.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT, *const Raw) =
            std::mem::transmute(ctx.slot(10));
        f(ctx.raw(), start, samplers.len() as UINT, samplers.as_ptr());
    }
}

pub(super) fn ctx_vs_set_shader(ctx: &Com, vs: &Com) {
    // SAFETY: ID3D11DeviceContext slot 11 = VSSetShader.
    unsafe {
        let f: unsafe extern "system" fn(Raw, Raw, *const Raw, UINT) =
            std::mem::transmute(ctx.slot(11));
        f(ctx.raw(), vs.raw(), null(), 0);
    }
}

pub(super) fn ctx_draw(ctx: &Com, vertex_count: UINT, start_vertex: UINT) {
    // SAFETY: ID3D11DeviceContext slot 13 = Draw.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT) = std::mem::transmute(ctx.slot(13));
        f(ctx.raw(), vertex_count, start_vertex);
    }
}

pub(super) fn ctx_ps_set_constant_buffers(ctx: &Com, start: UINT, bufs: &[Raw]) {
    // SAFETY: ID3D11DeviceContext slot 16 = PSSetConstantBuffers.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, UINT, *const Raw) =
            std::mem::transmute(ctx.slot(16));
        f(ctx.raw(), start, bufs.len() as UINT, bufs.as_ptr());
    }
}

pub(super) fn ctx_ia_set_input_layout_null(ctx: &Com) {
    // SAFETY: ID3D11DeviceContext slot 17 = IASetInputLayout.
    unsafe {
        let f: unsafe extern "system" fn(Raw, Raw) = std::mem::transmute(ctx.slot(17));
        f(ctx.raw(), null_mut());
    }
}

pub(super) fn ctx_ia_set_primitive_topology(ctx: &Com, topology: UINT) {
    // SAFETY: ID3D11DeviceContext slot 24 = IASetPrimitiveTopology.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT) = std::mem::transmute(ctx.slot(24));
        f(ctx.raw(), topology);
    }
}

pub(super) fn ctx_om_set_render_targets(ctx: &Com, rtv: Option<&Com>) {
    let raw = rtv.map_or(null_mut(), Com::raw);
    let count = u32::from(rtv.is_some());
    // SAFETY: ID3D11DeviceContext slot 33 = OMSetRenderTargets.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, *const Raw, Raw) =
            std::mem::transmute(ctx.slot(33));
        f(ctx.raw(), count, if count == 0 { null() } else { &raw }, null_mut());
    }
}

pub(super) fn ctx_om_set_blend_state(ctx: &Com, blend: Option<&Com>) {
    let factor = [0.0f32; 4];
    // SAFETY: ID3D11DeviceContext slot 35 = OMSetBlendState.
    unsafe {
        let f: unsafe extern "system" fn(Raw, Raw, *const [f32; 4], UINT) =
            std::mem::transmute(ctx.slot(35));
        f(
            ctx.raw(),
            blend.map_or(null_mut(), Com::raw),
            &factor,
            0xFFFF_FFFF,
        );
    }
}

pub(super) fn ctx_rs_set_state(ctx: &Com, rs: &Com) {
    // SAFETY: ID3D11DeviceContext slot 43 = RSSetState.
    unsafe {
        let f: unsafe extern "system" fn(Raw, Raw) = std::mem::transmute(ctx.slot(43));
        f(ctx.raw(), rs.raw());
    }
}

pub(super) fn ctx_rs_set_viewports(ctx: &Com, vp: &D3D11_VIEWPORT) {
    // SAFETY: ID3D11DeviceContext slot 44 = RSSetViewports.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, *const D3D11_VIEWPORT) =
            std::mem::transmute(ctx.slot(44));
        f(ctx.raw(), 1, vp);
    }
}

pub(super) fn ctx_rs_set_scissor_rects(ctx: &Com, rect: &D3D11_RECT) {
    // SAFETY: ID3D11DeviceContext slot 45 = RSSetScissorRects.
    unsafe {
        let f: unsafe extern "system" fn(Raw, UINT, *const D3D11_RECT) =
            std::mem::transmute(ctx.slot(45));
        f(ctx.raw(), 1, rect);
    }
}

/// SAFETY: `dst` and `src` must be distinct compatible D3D11 resources and `src_box`
/// (plus `(dst_x, dst_y, dst_z)`) must fit within both subresources.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn ctx_copy_subresource_region(
    ctx: &Com,
    dst: &Com,
    dst_subresource: UINT,
    dst_x: UINT,
    dst_y: UINT,
    dst_z: UINT,
    src: &Com,
    src_subresource: UINT,
    src_box: Option<&D3D11_BOX>,
) {
    // SAFETY: ID3D11DeviceContext slot 46 = CopySubresourceRegion.
    unsafe {
        let f: unsafe extern "system" fn(
            Raw,
            Raw,
            UINT,
            UINT,
            UINT,
            UINT,
            Raw,
            UINT,
            *const D3D11_BOX,
        ) = std::mem::transmute(ctx.slot(46));
        f(
            ctx.raw(),
            dst.raw(),
            dst_subresource,
            dst_x,
            dst_y,
            dst_z,
            src.raw(),
            src_subresource,
            src_box.map_or(null(), |b| b as *const _),
        );
    }
}

/// SAFETY: `src` must point to readable bytes covering the destination box/resource
/// with row stride `row_pitch`.
pub(super) unsafe fn ctx_update_subresource(
    ctx: &Com,
    dst: &Com,
    subresource: UINT,
    dst_box: Option<&D3D11_BOX>,
    src: *const c_void,
    row_pitch: UINT,
) {
    // SAFETY: ID3D11DeviceContext slot 48 = UpdateSubresource.
    unsafe {
        let f: unsafe extern "system" fn(
            Raw,
            Raw,
            UINT,
            *const D3D11_BOX,
            *const c_void,
            UINT,
            UINT,
        ) = std::mem::transmute(ctx.slot(48));
        f(
            ctx.raw(),
            dst.raw(),
            subresource,
            dst_box.map_or(null(), |b| b as *const _),
            src,
            row_pitch,
            0,
        );
    }
}

pub(super) fn ctx_clear_rtv(ctx: &Com, rtv: &Com, rgba: [f32; 4]) {
    // SAFETY: ID3D11DeviceContext slot 50 = ClearRenderTargetView.
    unsafe {
        let f: unsafe extern "system" fn(Raw, Raw, *const [f32; 4]) =
            std::mem::transmute(ctx.slot(50));
        f(ctx.raw(), rtv.raw(), &rgba);
    }
}
