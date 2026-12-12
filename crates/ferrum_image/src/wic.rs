//! Native Windows Imaging Component (WIC) in-memory image decoder (`ole32.dll` + `windowscodecs.dll`).
//! Zero external crates — decodes WebP (`VP8`/`VP8L`/`VP8X`), AVIF, JPEG XL, TIFF, and other
//! OS-supported formats directly into unpremultiplied 8-bit `[R, G, B, A]` pixels.

#![cfg(windows)]

use crate::RgbaImage;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

type HRESULT = i32;
type ULONG = u32;
type DWORD = u32;

const S_OK: HRESULT = 0;
const S_FALSE: HRESULT = 1;
const RPC_E_CHANGED_MODE: HRESULT = -2147417850i32; // 0x80010106
const COINIT_APARTMENTTHREADED: DWORD = 0x2;
const CLSCTX_INPROC_SERVER: DWORD = 0x1;
const WIC_DECODE_METADATA_CACHE_ON_DEMAND: DWORD = 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct GUID {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// {CACAF262-9370-4615-A13B-9F5539DA4C0A}
const CLSID_WIC_IMAGING_FACTORY: GUID = GUID {
    data1: 0xCACAF262,
    data2: 0x9370,
    data3: 0x4615,
    data4: [0xA1, 0x3B, 0x9F, 0x55, 0x39, 0xDA, 0x4C, 0x0A],
};

// {EC5EC8A9-C395-4314-9C77-54D7A935FF70}
const IID_IWIC_IMAGING_FACTORY: GUID = GUID {
    data1: 0xEC5EC8A9,
    data2: 0xC395,
    data3: 0x4314,
    data4: [0x9C, 0x77, 0x54, 0xD7, 0xA9, 0x35, 0xFF, 0x70],
};

// {F5C7AD2D-6A8D-43DD-A7A8-A29935261AE9} — GUID_WICPixelFormat32bppRGBA
const GUID_WIC_PIXEL_FORMAT_32BPP_RGBA: GUID = GUID {
    data1: 0xF5C7AD2D,
    data2: 0x6A8D,
    data3: 0x43DD,
    data4: [0xA7, 0xA8, 0xA2, 0x99, 0x35, 0x26, 0x1A, 0xE9],
};

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(pvReserved: *mut c_void, dwCoInit: DWORD) -> HRESULT;
    fn CoCreateInstance(
        rclsid: *const GUID,
        pUnkOuter: *mut c_void,
        dwClsContext: DWORD,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

#[link(name = "windowscodecs")]
unsafe extern "system" {
    fn WICConvertBitmapSource(
        dstFormat: *const GUID,
        pISrc: *mut c_void,
        ppIDst: *mut *mut c_void,
    ) -> HRESULT;
}

/// RAII wrapper that guarantees COM `IUnknown::Release()` on scope exit.
struct ComPtr(*mut c_void);

impl ComPtr {
    #[inline]
    unsafe fn vtable_entry(&self, index: usize) -> *const c_void {
        unsafe {
            let vtbl = *(self.0 as *const *const *const c_void);
            *vtbl.add(index)
        }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> ULONG =
                    std::mem::transmute(self.vtable_entry(2));
                release(self.0);
            }
            self.0 = null_mut();
        }
    }
}

/// Decodes WebP / AVIF / JXL / HEIF / TIFF bytes in memory via Windows Imaging Component (WIC).
pub fn decode_via_wic(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
        return Err(String::from("WIC: invalid buffer length"));
    }

    unsafe {
        let hr_init = CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED);
        if hr_init != S_OK && hr_init != S_FALSE && hr_init != RPC_E_CHANGED_MODE {
            return Err(format!("WIC: CoInitializeEx failed (0x{:08X})", hr_init as u32));
        }

        // 1. Create IWICImagingFactory
        let mut factory_raw: *mut c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_WIC_IMAGING_FACTORY,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IWIC_IMAGING_FACTORY,
            &mut factory_raw,
        );
        if hr < 0 || factory_raw.is_null() {
            return Err(format!("WIC: CoCreateInstance failed (0x{:08X})", hr as u32));
        }
        let factory = ComPtr(factory_raw);

        // 2. IWICImagingFactory::CreateStream (vtable index 14)
        let create_stream: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(factory.vtable_entry(14));
        let mut stream_raw: *mut c_void = null_mut();
        let hr = create_stream(factory.0, &mut stream_raw);
        if hr < 0 || stream_raw.is_null() {
            return Err(format!("WIC: CreateStream failed (0x{:08X})", hr as u32));
        }
        let stream = ComPtr(stream_raw);

        // 3. IWICStream::InitializeFromMemory (vtable index 16)
        let init_mem: unsafe extern "system" fn(*mut c_void, *const u8, DWORD) -> HRESULT =
            std::mem::transmute(stream.vtable_entry(16));
        let hr = init_mem(stream.0, bytes.as_ptr(), bytes.len() as DWORD);
        if hr < 0 {
            return Err(format!("WIC: InitializeFromMemory failed (0x{:08X})", hr as u32));
        }

        // 4. IWICImagingFactory::CreateDecoderFromStream (vtable index 4)
        let create_dec: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const GUID,
            DWORD,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(factory.vtable_entry(4));
        let mut decoder_raw: *mut c_void = null_mut();
        let hr = create_dec(
            factory.0,
            stream.0,
            null(),
            WIC_DECODE_METADATA_CACHE_ON_DEMAND,
            &mut decoder_raw,
        );
        if hr < 0 || decoder_raw.is_null() {
            return Err(format!("WIC: CreateDecoderFromStream failed (0x{:08X})", hr as u32));
        }
        let decoder = ComPtr(decoder_raw);

        // 5. IWICBitmapDecoder::GetFrame(0) (vtable index 13)
        let get_frame: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(decoder.vtable_entry(13));
        let mut frame_raw: *mut c_void = null_mut();
        let hr = get_frame(decoder.0, 0, &mut frame_raw);
        if hr < 0 || frame_raw.is_null() {
            return Err(format!("WIC: GetFrame failed (0x{:08X})", hr as u32));
        }
        let frame = ComPtr(frame_raw);

        // 6. Convert frame to unpremultiplied 32bpp RGBA
        let mut rgba_src_raw: *mut c_void = null_mut();
        let hr = WICConvertBitmapSource(&GUID_WIC_PIXEL_FORMAT_32BPP_RGBA, frame.0, &mut rgba_src_raw);
        if hr < 0 || rgba_src_raw.is_null() {
            return Err(format!("WIC: WICConvertBitmapSource failed (0x{:08X})", hr as u32));
        }
        let rgba_src = ComPtr(rgba_src_raw);

        // 7. IWICBitmapSource::GetSize (vtable index 3)
        let get_size: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> HRESULT =
            std::mem::transmute(rgba_src.vtable_entry(3));
        let mut width: u32 = 0;
        let mut height: u32 = 0;
        let hr = get_size(rgba_src.0, &mut width, &mut height);
        if hr < 0 || width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(format!("WIC: invalid image dimensions {width}x{height}"));
        }

        let stride = width
            .checked_mul(4)
            .ok_or_else(|| String::from("WIC: stride overflow"))?;
        let buf_len = (stride as usize)
            .checked_mul(height as usize)
            .filter(|&n| n <= 128 * 1024 * 1024)
            .ok_or_else(|| String::from("WIC: image exceeds 128 MB safety limit"))?;
        let mut data = vec![0u8; buf_len];

        // 8. IWICBitmapSource::CopyPixels (vtable index 7)
        let copy_pixels: unsafe extern "system" fn(
            *mut c_void,
            *const c_void,
            u32,
            u32,
            *mut u8,
        ) -> HRESULT = std::mem::transmute(rgba_src.vtable_entry(7));
        let hr = copy_pixels(rgba_src.0, null(), stride, buf_len as u32, data.as_mut_ptr());
        if hr < 0 {
            return Err(format!("WIC: CopyPixels failed (0x{:08X})", hr as u32));
        }

        Ok(RgbaImage {
            width,
            height,
            data,
        })
    }
}
