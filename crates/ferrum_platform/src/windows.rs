//! Native Windows x64 (`x86_64-pc-windows-msvc`) platform implementation:
#![allow(non_snake_case, non_camel_case_types)]
//! - Win32 Window creation, event loop, Per-Monitor High-DPI v2, DWM Dark Titlebar
//! - Persistent top-down 32-bit BGRA `CreateDIBSection` + `BitBlt` presentation
//! - Coalesced thread-safe `WindowWaker` (`PostMessageW(WM_APP_WAKE)`)
//! - Full UTF-16 Unicode keyboard, mouse, wheel, and shortcut handling
//! - Win32 Unicode Clipboard (`CF_UNICODETEXT`)
//! - In-memory TrueType (`.ttf`) table extraction via `GetFontData` (zero disk path access)

use crate::d3d11::{D3d11Presenter, PresentStatus};
use crate::{
    CursorIcon, GpuScrollShift, GpuVideoOverlay, Key, Modifiers, MouseButton, PixelBox,
    WindowConfig, WindowEvent,
};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Once};

mod frame_trace;

type HWND = *mut c_void;
type HDC = *mut c_void;
type HINSTANCE = *mut c_void;
type HICON = *mut c_void;
type HCURSOR = *mut c_void;
type HBRUSH = *mut c_void;
type HMODULE = *mut c_void;
type HGLOBAL = *mut c_void;
type HGDIOBJ = *mut c_void;
type HBITMAP = *mut c_void;
type HFONT = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;
type BOOL = i32;
type UINT = u32;
type DWORD = u32;
type WORD = u16;
type ATOM = u16;
type WNDPROC = unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT;

const CS_HREDRAW: UINT = 0x0002;
const CS_VREDRAW: UINT = 0x0001;
const CS_OWNDC: UINT = 0x0020;

const WS_OVERLAPPEDWINDOW: DWORD = 0x00CF_0000;
const WS_VISIBLE: DWORD = 0x1000_0000;
const WS_CLIPCHILDREN: DWORD = 0x0200_0000;
const CW_USEDEFAULT: i32 = -2147483648i32;

const GWLP_USERDATA: i32 = -21;
const GWL_STYLE: i32 = -16;
const WS_POPUP: DWORD = 0x8000_0000;
const WS_MAXIMIZE: DWORD = 0x0100_0000;

const PM_REMOVE: UINT = 0x0001;
const QS_ALLINPUT: DWORD = 0x04FF;

const WM_DESTROY: UINT = 0x0002;
const WM_MOVE: UINT = 0x0003;
const WM_SIZE: UINT = 0x0005;
const WM_SETFOCUS: UINT = 0x0007;
const WM_KILLFOCUS: UINT = 0x0008;
const WM_PAINT: UINT = 0x000F;
const WM_CLOSE: UINT = 0x0010;
const WM_ERASEBKGND: UINT = 0x0014;
const WM_DISPLAYCHANGE: UINT = 0x007E;
const WM_SETCURSOR: UINT = 0x0020;
const WM_GETMINMAXINFO: UINT = 0x0024;
const WM_NCCALCSIZE: UINT = 0x0083;
const WM_NCHITTEST: UINT = 0x0084;
const WM_SETICON: UINT = 0x0080;
const ICON_SMALL: WPARAM = 0;
const ICON_BIG: WPARAM = 1;
const APP_ICON_VERSION: DWORD = 0x0003_0000;
/// Фирменная иконка Ferrum Browser, вшитая в exe (10 кадров PNG в ICO).
const APP_ICON_ICO: &[u8] = include_bytes!("../../../assets/brand/ferrum.ico");
const WM_NCMOUSEMOVE: UINT = 0x00A0;
const WM_NCLBUTTONDOWN: UINT = 0x00A1;
const WM_CANCELMODE: UINT = 0x001F;
const WM_CAPTURECHANGED: UINT = 0x0215;
const MIN_CLIENT_W: i32 = 480;
const MIN_CLIENT_H: i32 = 360;
const WM_KEYDOWN: UINT = 0x0100;
const WM_KEYUP: UINT = 0x0101;
const WM_CHAR: UINT = 0x0102;
const WM_SYSKEYDOWN: UINT = 0x0104;
const WM_SYSKEYUP: UINT = 0x0105;
const WM_MOUSEMOVE: UINT = 0x0200;
const WM_MOUSELEAVE: UINT = 0x02A3;
const TME_LEAVE: DWORD = 0x00000002;

#[repr(C)]
struct TrackMouse {
    size: DWORD,
    flags: DWORD,
    window: HWND,
    hover_time: DWORD,
}
const WM_LBUTTONDOWN: UINT = 0x0201;
const WM_LBUTTONUP: UINT = 0x0202;
const WM_RBUTTONDOWN: UINT = 0x0204;
const WM_RBUTTONUP: UINT = 0x0205;
const WM_MBUTTONDOWN: UINT = 0x0207;
const WM_MBUTTONUP: UINT = 0x0208;
const WM_MOUSEWHEEL: UINT = 0x020A;
const WM_MOUSEHWHEEL: UINT = 0x020E;
const WM_DPICHANGED: UINT = 0x02E0;
/// Application-private wake message (`WM_APP + 1`) used by [`WindowWaker`].
const WM_APP_WAKE: UINT = 0x8001;

const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;
const HTLEFT: isize = 10;
const HTRIGHT: isize = 11;
const HTTOP: isize = 12;
const HTTOPLEFT: isize = 13;
const HTTOPRIGHT: isize = 14;
const HTBOTTOM: isize = 15;
const HTBOTTOMLEFT: isize = 16;
const HTBOTTOMRIGHT: isize = 17;

const SW_MAXIMIZE: i32 = 3;
const SW_MINIMIZE: i32 = 6;
const SW_RESTORE: i32 = 9;
const MONITOR_DEFAULTTONEAREST: DWORD = 2;

const IDC_ARROW: usize = 32512;
const IDC_IBEAM: usize = 32513;
const IDC_WAIT: usize = 32514;
const IDC_CROSS: usize = 32515;
const IDC_SIZEWE: usize = 32644;
const IDC_SIZENS: usize = 32645;
const IDC_HAND: usize = 32649;

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_INSERT: u32 = 0x2D;
const VK_DELETE: u32 = 0x2E;
const VK_F1: u32 = 0x70;
const VK_F12: u32 = 0x7B;
const VK_OEM_COMMA: u32 = 0xBC;
const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_MINUS: u32 = 0xBD;
const VK_ADD: u32 = 0x6B;
const VK_SUBTRACT: u32 = 0x6D;

const BI_RGB: DWORD = 0;
const DIB_RGB_COLORS: UINT = 0;
const SRCCOPY: DWORD = 0x00CC_0020;

const CF_UNICODETEXT: UINT = 13;
const GMEM_MOVEABLE: UINT = 0x0002;

const SWP_NOSIZE: UINT = 0x0001;
const SWP_NOMOVE: UINT = 0x0002;
const SWP_NOZORDER: UINT = 0x0004;
const SWP_NOACTIVATE: UINT = 0x0010;
const SWP_FRAMECHANGED: UINT = 0x0020;

const FW_NORMAL: i32 = 400;
const FW_BOLD: i32 = 700;
const DEFAULT_CHARSET: DWORD = 1;
const OUT_TT_ONLY_PRECIS: DWORD = 7;
const CLIP_DEFAULT_PRECIS: DWORD = 0;
const DEFAULT_QUALITY: DWORD = 0;
const DEFAULT_PITCH: DWORD = 0;
const GDI_ERROR: DWORD = 0xFFFF_FFFF;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MARGINS {
    cxLeftWidth: i32,
    cxRightWidth: i32,
    cyTopHeight: i32,
    cyBottomHeight: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MONITORINFO {
    cbSize: DWORD,
    rcMonitor: RECT,
    rcWork: RECT,
    dwFlags: DWORD,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MONITORINFOEXW {
    info: MONITORINFO,
    szDevice: [u16; 32],
}

static ACTIVE_REFRESH_HZ: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct NCCALCSIZE_PARAMS {
    rgrc: [RECT; 3],
    lppos: *mut c_void,
}

#[repr(C)]
struct MINMAXINFO {
    ptReserved: POINT,
    ptMaxSize: POINT,
    ptMaxPosition: POINT,
    ptMinTrackSize: POINT,
    ptMaxTrackSize: POINT,
}

#[repr(C)]
pub struct WNDCLASSEXW {
    pub cbSize: UINT,
    pub style: UINT,
    pub lpfnWndProc: WNDPROC,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: HINSTANCE,
    pub hIcon: HICON,
    pub hCursor: HCURSOR,
    pub hbrBackground: HBRUSH,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
    pub hIconSm: HICON,
}

#[repr(C)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: UINT,
    pub wParam: WPARAM,
    pub lParam: LPARAM,
    pub time: DWORD,
    pub pt: POINT,
}

#[repr(C)]
pub struct PAINTSTRUCT {
    pub hdc: HDC,
    pub fErase: BOOL,
    pub rcPaint: RECT,
    pub fRestore: BOOL,
    pub fIncUpdate: BOOL,
    pub rgbReserved: [u8; 32],
}

#[repr(C)]
pub struct BITMAPINFOHEADER {
    pub biSize: DWORD,
    pub biWidth: i32,
    pub biHeight: i32,
    pub biPlanes: WORD,
    pub biBitCount: WORD,
    pub biCompression: DWORD,
    pub biSizeImage: DWORD,
    pub biXPelsPerMeter: i32,
    pub biYPelsPerMeter: i32,
    pub biClrUsed: DWORD,
    pub biClrImportant: DWORD,
}

#[repr(C)]
pub struct BITMAPINFO {
    pub bmiHeader: BITMAPINFOHEADER,
    pub bmiColors: [u32; 1],
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, len: u32, flags: u32) -> i32;
}

pub(super) fn secure_random(bytes: &mut [u8]) -> std::io::Result<()> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    for chunk in bytes.chunks_mut(u32::MAX as usize) {
        // SAFETY: the exclusive slice is live for this synchronous call.
        // The system-preferred RNG flag requires a null provider handle.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(std::io::Error::other(format!("BCryptGenRandom: {status:#x}")));
        }
    }
    Ok(())
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    fn GetModuleHandleW(lpModuleName: *const u16) -> HMODULE;
    fn LoadLibraryW(lpLibFileName: *const u16) -> HMODULE;
    fn GetProcAddress(hModule: HMODULE, lpProcName: *const u8) -> *mut c_void;
    fn GlobalAlloc(uFlags: UINT, dwBytes: usize) -> HGLOBAL;
    fn GlobalLock(hMem: HGLOBAL) -> *mut c_void;
    fn GlobalUnlock(hMem: HGLOBAL) -> BOOL;
    fn GlobalFree(hMem: HGLOBAL) -> HGLOBAL;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(hwnd: HWND, text: *const u16, caption: *const u16, flags: UINT) -> i32;
    fn GetSystemMetrics(nIndex: i32) -> i32;
    fn SystemParametersInfoW(action: UINT, param: UINT, value: *mut c_void, flags: UINT) -> BOOL;
    fn SetProcessDPIAware() -> BOOL;
    fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> ATOM;
    fn CreateWindowExW(
        dwExStyle: DWORD,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: DWORD,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: HWND,
        hMenu: *mut c_void,
        hInstance: HINSTANCE,
        lpParam: *mut c_void,
    ) -> HWND;
    fn DestroyWindow(hWnd: HWND) -> BOOL;
    fn DefWindowProcW(hWnd: HWND, Msg: UINT, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    fn PeekMessageW(
        lpMsg: *mut MSG,
        hWnd: HWND,
        wMsgFilterMin: UINT,
        wMsgFilterMax: UINT,
        wRemoveMsg: UINT,
    ) -> BOOL;
    fn TranslateMessage(lpMsg: *const MSG) -> BOOL;
    fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;
    fn MsgWaitForMultipleObjects(
        nCount: DWORD,
        pHandles: *const *mut c_void,
        fWaitAll: BOOL,
        dwMilliseconds: DWORD,
        dwWakeMask: DWORD,
    ) -> DWORD;
    fn PostMessageW(hWnd: HWND, Msg: UINT, wParam: WPARAM, lParam: LPARAM) -> BOOL;
    fn BeginPaint(hWnd: HWND, lpPaint: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hWnd: HWND, lpPaint: *const PAINTSTRUCT) -> BOOL;
    fn GetDC(hWnd: HWND) -> HDC;
    fn ReleaseDC(hWnd: HWND, hDC: HDC) -> i32;
    fn GetClientRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    fn GetWindowRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    fn GetWindowPlacement(hWnd: HWND, placement: *mut WindowPlacement) -> BOOL;
    fn SetWindowPlacement(hWnd: HWND, placement: *const WindowPlacement) -> BOOL;
    fn IsZoomed(hWnd: HWND) -> BOOL;
    fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> BOOL;
    fn MonitorFromWindow(hWnd: HWND, dwFlags: DWORD) -> *mut c_void;
    fn GetMonitorInfoW(hMonitor: *mut c_void, lpmi: *mut MONITORINFO) -> BOOL;
    fn SetWindowTextW(hWnd: HWND, lpString: *const u16) -> BOOL;
    fn SendMessageW(hWnd: HWND, Msg: UINT, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    fn CreateIconFromResourceEx(
        presbits: *const u8,
        dwResSize: DWORD,
        fIcon: BOOL,
        dwVer: DWORD,
        cxDesired: i32,
        cyDesired: i32,
        flags: UINT,
    ) -> HICON;
    fn SetWindowPos(
        hWnd: HWND,
        hWndInsertAfter: HWND,
        X: i32,
        Y: i32,
        cx: i32,
        cy: i32,
        uFlags: UINT,
    ) -> BOOL;
    fn LoadCursorW(hInstance: HINSTANCE, lpCursorName: *const u16) -> HCURSOR;
    fn SetCursor(hCursor: HCURSOR) -> HCURSOR;
    fn TrackMouseEvent(tracking: *mut TrackMouse) -> BOOL;
    fn SetCapture(hWnd: HWND) -> HWND;
    fn GetCapture() -> HWND;
    fn ClientToScreen(hWnd: HWND, lpPoint: *mut POINT) -> BOOL;
    fn ReleaseCapture() -> BOOL;
    fn GetKeyState(nVirtKey: i32) -> i16;
    fn SetWindowLongPtrW(hWnd: HWND, nIndex: i32, dwNewLong: isize) -> isize;
    fn GetWindowLongPtrW(hWnd: HWND, nIndex: i32) -> isize;
    fn OpenClipboard(hWndNewOwner: HWND) -> BOOL;
    fn CloseClipboard() -> BOOL;
    fn EmptyClipboard() -> BOOL;
    fn SetClipboardData(uFormat: UINT, hMem: HGLOBAL) -> HGLOBAL;
    fn GetClipboardData(uFormat: UINT) -> HGLOBAL;
    fn ScreenToClient(hWnd: HWND, lpPoint: *mut POINT) -> BOOL;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn StretchDIBits(
        hdc: HDC,
        xDest: i32,
        yDest: i32,
        DestWidth: i32,
        DestHeight: i32,
        xSrc: i32,
        ySrc: i32,
        SrcWidth: i32,
        SrcHeight: i32,
        lpBits: *const c_void,
        lpbmi: *const BITMAPINFO,
        iUsage: UINT,
        rop: DWORD,
    ) -> i32;
    fn CreateDIBSection(
        hdc: HDC,
        pbmi: *const BITMAPINFO,
        usage: UINT,
        ppvBits: *mut *mut c_void,
        hSection: *mut c_void,
        offset: DWORD,
    ) -> HBITMAP;
    fn BitBlt(
        hdc: HDC,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdcSrc: HDC,
        x1: i32,
        y1: i32,
        rop: DWORD,
    ) -> BOOL;
    fn GdiFlush() -> BOOL;
    fn CreateCompatibleDC(hdc: HDC) -> HDC;
    fn DeleteDC(hdc: HDC) -> BOOL;
    fn CreateFontW(
        cHeight: i32,
        cWidth: i32,
        cEscapement: i32,
        cOrientation: i32,
        cWeight: i32,
        bItalic: DWORD,
        bUnderline: DWORD,
        bStrikeOut: DWORD,
        iCharSet: DWORD,
        iOutPrecision: DWORD,
        iClipPrecision: DWORD,
        iQuality: DWORD,
        iPitchAndFamily: DWORD,
        pszFaceName: *const u16,
    ) -> HFONT;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteObject(ho: HGDIOBJ) -> BOOL;
    fn GetFontData(
        hdc: HDC,
        dwTable: DWORD,
        dwOffset: DWORD,
        pvBuffer: *mut c_void,
        cjBuffer: DWORD,
    ) -> DWORD;
    fn GetTextFaceW(hdc: HDC, c: i32, lpName: *mut u16) -> i32;
    fn GetDeviceCaps(hdc: HDC, index: i32) -> i32;
    fn CreateDCW(
        pwszDriver: *const u16,
        pwszDevice: *const u16,
        pszPort: *const u16,
        pdm: *const c_void,
    ) -> HDC;
}

const VREFRESH: i32 = 116;

fn sanitize_refresh_hz(raw: i32) -> u32 {
    if (50..=360).contains(&raw) {
        raw as u32
    } else {
        60
    }
}

fn refresh_monitor_hz_for_hwnd(hwnd: HWND) -> u32 {
    unsafe {
        if !hwnd.is_null() {
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !mon.is_null() {
                let mut mex = MONITORINFOEXW {
                    info: MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFOEXW>() as DWORD,
                        ..Default::default()
                    },
                    szDevice: [0; 32],
                };
                if GetMonitorInfoW(mon, (&raw mut mex).cast()) != 0 && mex.szDevice[0] != 0 {
                    let dc = CreateDCW(null(), mex.szDevice.as_ptr(), null(), null());
                    if !dc.is_null() {
                        let hz = sanitize_refresh_hz(GetDeviceCaps(dc, VREFRESH));
                        let _ = DeleteDC(dc);
                        ACTIVE_REFRESH_HZ.store(hz, Ordering::Relaxed);
                        return hz;
                    }
                }
            }
        }
        let hdc = GetDC(null_mut());
        let hz = if !hdc.is_null() {
            let v = sanitize_refresh_hz(GetDeviceCaps(hdc, VREFRESH));
            let _ = ReleaseDC(null_mut(), hdc);
            v
        } else {
            60
        };
        ACTIVE_REFRESH_HZ.store(hz, Ordering::Relaxed);
        hz
    }
}

#[inline]
pub(super) fn display_refresh_hz() -> u32 {
    let cached = ACTIVE_REFRESH_HZ.load(Ordering::Relaxed);
    if cached >= 50 {
        cached
    } else {
        refresh_monitor_hz_for_hwnd(null_mut())
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn enable_high_dpi() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        let user32_name = to_wide_null("user32.dll");
        let user32 = GetModuleHandleW(user32_name.as_ptr());
        if !user32.is_null() {
            let proc = GetProcAddress(user32, b"SetProcessDpiAwarenessContext\0".as_ptr());
            if !proc.is_null() {
                let func: unsafe extern "system" fn(*mut c_void) -> BOOL =
                    std::mem::transmute(proc);
                // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
                if func((-4isize) as *mut c_void) != 0 {
                    return;
                }
            }
        }
        let _ = SetProcessDPIAware();
    });
}

fn query_window_dpi(hwnd: HWND) -> f32 {
    unsafe {
        let user32_name = to_wide_null("user32.dll");
        let user32 = GetModuleHandleW(user32_name.as_ptr());
        if !user32.is_null() {
            let proc = GetProcAddress(user32, b"GetDpiForWindow\0".as_ptr());
            if !proc.is_null() {
                let func: unsafe extern "system" fn(HWND) -> UINT = std::mem::transmute(proc);
                let dpi = func(hwnd);
                if dpi >= 72 {
                    return (dpi as f32) / 96.0;
                }
            }
        }
    }
    1.0
}

/// Выбирает кадр ICO, ближайший к желаемому размеру (предпочитая не меньший).
fn app_icon_frame(want: u32) -> Option<(usize, usize, u32, u32)> {
    let ico = APP_ICON_ICO;
    if ico.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut best: Option<(usize, usize, u32, u32)> = None;
    let mut best_score = u64::MAX;
    for i in 0..count {
        let base = 6 + i * 16;
        if base + 16 > ico.len() {
            break;
        }
        let w = if ico[base] == 0 { 256u32 } else { ico[base] as u32 };
        let h = if ico[base + 1] == 0 { 256u32 } else { ico[base + 1] as u32 };
        let size = u32::from_le_bytes([ico[base + 8], ico[base + 9], ico[base + 10], ico[base + 11]]) as usize;
        let offset = u32::from_le_bytes([ico[base + 12], ico[base + 13], ico[base + 14], ico[base + 15]]) as usize;
        if offset.checked_add(size).is_none_or(|end| end > ico.len()) || size == 0 {
            continue;
        }
        let score = w.abs_diff(want) as u64 + h.abs_diff(want) as u64 + if w < want { 1000 } else { 0 };
        if score < best_score {
            best_score = score;
            best = Some((offset, size, w, h));
        }
    }
    best
}

fn create_app_icon(want: u32) -> HICON {
    let Some((offset, size, w, h)) = app_icon_frame(want) else {
        return null_mut();
    };
    // SAFETY: offset/size проверены в app_icon_frame; буфер статический.
    unsafe {
        CreateIconFromResourceEx(
            APP_ICON_ICO.as_ptr().add(offset),
            size as DWORD,
            1,
            APP_ICON_VERSION,
            w as i32,
            h as i32,
            0,
        )
    }
}

fn apply_dwm_dark_mode(hwnd: HWND, dark: bool) {
    unsafe {
        let dwm_name = to_wide_null("dwmapi.dll");
        let dwm = LoadLibraryW(dwm_name.as_ptr());
        if !dwm.is_null() {
            let proc = GetProcAddress(dwm, b"DwmSetWindowAttribute\0".as_ptr());
            if !proc.is_null() {
                let func: unsafe extern "system" fn(HWND, DWORD, *const c_void, DWORD) -> i32 =
                    std::mem::transmute(proc);
                let val: BOOL = if dark { 1 } else { 0 };
                // DWMWA_USE_IMMERSIVE_DARK_MODE = 20 (fallback 19 on early Win10 builds)
                let hr = func(hwnd, 20, (&val as *const BOOL).cast(), 4);
                if hr != 0 {
                    let _ = func(hwnd, 19, (&val as *const BOOL).cast(), 4);
                }
                // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2 (Windows 11 rounded corners)
                let corner_pref: DWORD = 2;
                let _ = func(hwnd, 33, (&corner_pref as *const DWORD).cast(), 4);
            }
            // Extend 1px top DWM glass margin so borderless custom titlebar keeps native DWM drop shadow
            let ext_proc = GetProcAddress(dwm, b"DwmExtendFrameIntoClientArea\0".as_ptr());
            if !ext_proc.is_null() {
                let ext_fn: unsafe extern "system" fn(HWND, *const MARGINS) -> i32 =
                    std::mem::transmute(ext_proc);
                let margins = MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 1,
                    cyBottomHeight: 0,
                };
                let _ = ext_fn(hwnd, &margins);
            }
        }
    }
}

pub(super) fn report_startup_error(message: &str) {
    let message: Vec<_> = message.encode_utf16().chain([0]).collect();
    let title: Vec<_> = "Ferrum Browser".encode_utf16().chain([0]).collect();
    // SAFETY: both UTF-16 buffers remain valid throughout this synchronous call.
    unsafe { MessageBoxW(null_mut(), message.as_ptr(), title.as_ptr(), 0x10) };
}

#[inline]
pub(super) fn stack_remaining() -> usize {
    use std::cell::Cell;
    thread_local! {
        // Stack bounds are fixed for a thread's lifetime; querying kernel32
        // on every VM instruction dominated interpreter overhead.
        static LIMITS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    }
    LIMITS.with(|cell| {
        let (low, high) = match cell.get() {
            Some(limits) => limits,
            None => {
                let (mut low, mut high) = (0usize, 0usize);
                // SAFETY: kernel32 writes the two stack bounds to these local variables.
                unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
                cell.set(Some((low, high)));
                (low, high)
            }
        };
        let marker = 0usize;
        let here = std::ptr::addr_of!(marker) as usize;
        if here > high { 0 } else { here.saturating_sub(low) }
    })
}

fn current_modifiers() -> Modifiers {
    unsafe {
        Modifiers {
            ctrl: (GetKeyState(VK_CONTROL) as u16 & 0x8000) != 0,
            shift: (GetKeyState(VK_SHIFT) as u16 & 0x8000) != 0,
            alt: (GetKeyState(VK_MENU) as u16 & 0x8000) != 0,
        }
    }
}

fn vk_to_key_and_code(vk: u32) -> (Key, String) {
    match vk {
        VK_BACK => (Key::Backspace, String::from("Backspace")),
        VK_TAB => (Key::Tab, String::from("Tab")),
        VK_RETURN => (Key::Enter, String::from("Enter")),
        VK_ESCAPE => (Key::Escape, String::from("Escape")),
        VK_SPACE => (Key::Space, String::from("Space")),
        VK_PRIOR => (Key::PageUp, String::from("PageUp")),
        VK_NEXT => (Key::PageDown, String::from("PageDown")),
        VK_END => (Key::End, String::from("End")),
        VK_HOME => (Key::Home, String::from("Home")),
        VK_LEFT => (Key::Left, String::from("ArrowLeft")),
        VK_UP => (Key::Up, String::from("ArrowUp")),
        VK_RIGHT => (Key::Right, String::from("ArrowRight")),
        VK_DOWN => (Key::Down, String::from("ArrowDown")),
        VK_INSERT => (Key::Insert, String::from("Insert")),
        VK_DELETE => (Key::Delete, String::from("Delete")),
        VK_OEM_COMMA => (Key::Char(','), String::from("Comma")),
        VK_OEM_PLUS | VK_ADD => (Key::Plus, String::from("Equal")),
        VK_OEM_MINUS | VK_SUBTRACT => (Key::Minus, String::from("Minus")),
        v if (VK_F1..=VK_F12).contains(&v) => {
            let idx = v - VK_F1 + 1;
            let key = match idx {
                1 => Key::F1,
                2 => Key::F2,
                3 => Key::F3,
                4 => Key::F4,
                5 => Key::F5,
                6 => Key::F6,
                7 => Key::F7,
                8 => Key::F8,
                9 => Key::F9,
                10 => Key::F10,
                11 => Key::F11,
                _ => Key::F12,
            };
            (key, format!("F{idx}"))
        }
        v if (b'A' as u32..=b'Z' as u32).contains(&v) => {
            let ch = (v as u8 as char).to_ascii_lowercase();
            let upper = v as u8 as char;
            (Key::Char(ch), format!("Key{upper}"))
        }
        v if (b'0' as u32..=b'9' as u32).contains(&v) => {
            let ch = v as u8 as char;
            (Key::Char(ch), format!("Digit{ch}"))
        }
        v => (Key::Unknown(v), format!("Unidentified({v})")),
    }
}

struct WakeInner {
    hwnd: AtomicUsize,
    pending: AtomicBool,
}

/// Thread-safe, coalescing handle that wakes [`Win32Window::wait_events_timeout`]
/// immediately from any worker/broker thread without polling delay.
#[derive(Clone)]
pub struct WindowWaker {
    inner: Arc<WakeInner>,
}

impl WindowWaker {
    /// Signals the UI thread event loop. Burst calls coalesce into a single
    /// pending `WM_APP_WAKE` message, and calls after window destruction are
    /// safe no-ops.
    pub fn wake(&self) {
        if self.inner.hwnd.load(Ordering::Acquire) == 0 {
            return;
        }
        if !self.inner.pending.swap(true, Ordering::AcqRel) {
            let hwnd = self.inner.hwnd.load(Ordering::Acquire);
            if hwnd == 0 {
                self.inner.pending.store(false, Ordering::Release);
                return;
            }
            // SAFETY: `PostMessageW` is thread-safe; Windows validates the HWND in
            // kernel mode if destruction races concurrently.
            let ok = unsafe { PostMessageW(hwnd as HWND, WM_APP_WAKE, 0, 0) };
            if ok == 0 {
                self.inner.pending.store(false, Ordering::Release);
            }
        }
    }
}

/// Persistent top-down 32-bit BGRA GDI DIBSection + memory DC for single-copy `BitBlt`.
struct DibBackbuffer {
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    width: u32,
    height: u32,
}

impl DibBackbuffer {
    unsafe fn new(window_hdc: HDC, width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
            return None;
        }
        let pixel_count = (width as usize).checked_mul(height as usize)?;
        let _byte_len = pixel_count.checked_mul(4)?;

        let mem_dc = unsafe { CreateCompatibleDC(window_hdc) };
        if mem_dc.is_null() {
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as DWORD,
                biWidth: width as i32,
                // Negative biHeight selects top-down DIB (origin top-left).
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [0],
        };

        let mut bits: *mut c_void = null_mut();
        let hbmp = unsafe {
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0)
        };
        if hbmp.is_null() || bits.is_null() {
            unsafe {
                if !hbmp.is_null() {
                    let _ = DeleteObject(hbmp);
                }
                let _ = DeleteDC(mem_dc);
            }
            return None;
        }

        let old_bmp = unsafe { SelectObject(mem_dc, hbmp) };
        if old_bmp.is_null() {
            unsafe {
                let _ = DeleteObject(hbmp);
                let _ = DeleteDC(mem_dc);
            }
            return None;
        }

        Some(Self {
            mem_dc,
            hbmp,
            old_bmp,
            bits: bits.cast::<u32>(),
            width,
            height,
        })
    }

    #[inline]
    unsafe fn blit_rows(&self, dst_hdc: HDC, y0: u32, y1: u32) {
        let y0 = y0.min(self.height);
        let y1 = y1.min(self.height);
        if y1 <= y0 || self.width == 0 {
            return;
        }
        unsafe {
            let _ = BitBlt(
                dst_hdc,
                0,
                y0 as i32,
                self.width as i32,
                (y1 - y0) as i32,
                self.mem_dc,
                0,
                y0 as i32,
                SRCCOPY,
            );
        }
    }

    #[inline]
    unsafe fn blit_paint(&self, dst_hdc: HDC, rc: RECT) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let w = self.width as i32;
        let h = self.height as i32;
        let (x, y, cx, cy) = if rc.right > rc.left && rc.bottom > rc.top {
            let x0 = rc.left.clamp(0, w);
            let y0 = rc.top.clamp(0, h);
            let x1 = rc.right.clamp(x0, w);
            let y1 = rc.bottom.clamp(y0, h);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            (x0, y0, x1 - x0, y1 - y0)
        } else {
            (0, 0, w, h)
        };
        unsafe {
            let _ = BitBlt(dst_hdc, x, y, cx, cy, self.mem_dc, x, y, SRCCOPY);
        }
    }
}

impl Drop for DibBackbuffer {
    fn drop(&mut self) {
        // SAFETY: GDI handles are exclusively owned by this backbuffer on the UI thread.
        unsafe {
            if !self.mem_dc.is_null() {
                if !self.old_bmp.is_null() {
                    let _ = SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.hbmp.is_null() {
                    let _ = DeleteObject(self.hbmp);
                }
                let _ = DeleteDC(self.mem_dc);
            } else if !self.hbmp.is_null() {
                let _ = DeleteObject(self.hbmp);
            }
        }
    }
}

// DefWindowProc runs a nested sizing loop on a border press. While it owns
// the thread the browser cannot consume WM_SIZE or present newly laid out
// frames. Capture only pointer drags on the custom frame's eight handles.
#[derive(Clone, Copy)]
struct ResizeDrag {
    edge: isize,
    origin: POINT,
    initial: RECT,
}

impl ResizeDrag {
    fn bounds(self, screen: POINT) -> RECT {
        let mut rect = self.initial;
        let dx = screen.x - self.origin.x;
        let dy = screen.y - self.origin.y;
        match self.edge {
            HTLEFT | HTTOPLEFT | HTBOTTOMLEFT => {
                rect.left = (rect.left + dx).min(rect.right - MIN_CLIENT_W);
            }
            HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT => {
                rect.right = (rect.right + dx).max(rect.left + MIN_CLIENT_W);
            }
            _ => {}
        }
        match self.edge {
            HTTOP | HTTOPLEFT | HTTOPRIGHT => {
                rect.top = (rect.top + dy).min(rect.bottom - MIN_CLIENT_H);
            }
            HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT => {
                rect.bottom = (rect.bottom + dy).max(rect.top + MIN_CLIENT_H);
            }
            _ => {}
        }
        rect
    }
}

struct Win32State {
    width: u32,
    height: u32,
    dpi_scale: f32,
    cursor: CursorIcon,
    events: Vec<WindowEvent>,
    d3d11: Option<D3d11Presenter>,
    trace: Option<frame_trace::FrameTrace>,
    dib: Option<DibBackbuffer>,
    wake: Arc<WakeInner>,
    high_surrogate: Option<u16>,
    mouse_buttons_down: u8,
    tracking_leave: bool,
    resize_drag: Option<ResizeDrag>,
    pending_bounds: Option<RECT>,
    /// Draggable custom titlebar strip `(x0, x1, height)` in client pixels (empty space in tab bar).
    caption_drag: (f32, f32, f32),
    uia_tree: Option<Arc<crate::uia::UiaSnapshot>>,
    fullscreen: bool,
    minimized: bool,
}

// Desktop version of WINDOWPLACEMENT. WinUser.h includes rcDevice only
// under _MAC. The saved normal rect uses workspace coordinates.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WindowPlacement {
    length: UINT,
    flags: UINT,
    command: UINT,
    min: POINT,
    max: POINT,
    normal: RECT,
}

pub struct Win32Window {
    restore: Option<(isize, WindowPlacement)>,
    hwnd: HWND,
    state: Box<Win32State>,
    frame_timer: Option<crate::deadline::Timer>,
}

impl Win32Window {
    pub fn new(config: WindowConfig) -> Result<Self, String> {
        enable_high_dpi();

        static REGISTER_CLASS: Once = Once::new();
        let class_name = to_wide_null("FerrumBrowserWin32ClassX64");

        unsafe {
            let hinstance = GetModuleHandleW(null());
            let hicon_big = create_app_icon(128);
            let hicon_small = create_app_icon(32);
            REGISTER_CLASS.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
                    style: CS_HREDRAW | CS_VREDRAW | CS_OWNDC,
                    lpfnWndProc: wnd_proc,
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: hicon_big,
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: hicon_small,
                };
                let _ = RegisterClassExW(&wc);
            });

            let init_w = config.width.max(MIN_CLIENT_W as u32) as i32;
            let init_h = config.height.max(MIN_CLIENT_H as u32) as i32;
            let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;

            let title_w = to_wide_null(&config.title);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title_w.as_ptr(),
                style | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                init_w,
                init_h,
                null_mut(),
                null_mut(),
                hinstance,
                null_mut(),
            );

            if hwnd.is_null() {
                return Err(String::from("CreateWindowExW failed to create x64 window"));
            }

            if !hicon_big.is_null() {
                let _ = SendMessageW(hwnd, WM_SETICON, ICON_BIG, hicon_big as isize);
            }
            if !hicon_small.is_null() {
                let _ = SendMessageW(hwnd, WM_SETICON, ICON_SMALL, hicon_small as isize);
            }

            apply_dwm_dark_mode(hwnd, config.dark_mode);
            // Trigger `WM_NCCALCSIZE` so the custom frameless client area & DWM shadow take effect immediately
            let _ = SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );

            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let width = (client.right - client.left).max(1) as u32;
            let height = (client.bottom - client.top).max(1) as u32;
            let dpi_scale = query_window_dpi(hwnd);
            let _ = refresh_monitor_hz_for_hwnd(hwnd);

            let wake = Arc::new(WakeInner {
                hwnd: AtomicUsize::new(hwnd as usize),
                pending: AtomicBool::new(false),
            });

            let d3d11 = D3d11Presenter::new(hwnd, width, height).ok();

            let mut state = Box::new(Win32State {
                width,
                height,
                dpi_scale,
                cursor: CursorIcon::Default,
                events: Vec::with_capacity(64),
                d3d11,
                trace: frame_trace::FrameTrace::open(),
                dib: None,
                wake,
                high_surrogate: None,
                mouse_buttons_down: 0,
                tracking_leave: false,
                resize_drag: None,
                pending_bounds: None,
                fullscreen: false,
                minimized: false,
                uia_tree: None,
                caption_drag: (0.0, (width as f32 - 140.0).max(0.0), 38.0),
            });

            let state_ptr: *mut Win32State = &mut *state;
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

            Ok(Self { hwnd, state, restore: None, frame_timer: crate::deadline::Timer::new() })
        }
    }

    pub fn poll_events(&mut self) -> Vec<WindowEvent> {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
            // One resize per pump, using the latest screen position. Apply
            // outside wnd_proc: SetWindowPos synchronously sends WM_SIZE.
            if let Some(r) = self.state.pending_bounds.take()
                && !self.state.fullscreen && !self.state.minimized && IsZoomed(self.hwnd) == 0
            {
                let _ = SetWindowPos(
                    self.hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        std::mem::take(&mut self.state.events)
    }

    pub fn wait_events_timeout(&mut self, timeout_ms: u32) -> Vec<WindowEvent> {
        self.wait_events_for(std::time::Duration::from_millis(timeout_ms.into()))
    }

    pub fn wait_events_for(&mut self, duration: std::time::Duration) -> Vec<WindowEvent> {
        if self.state.events.is_empty() && !duration.is_zero() {
            let timeout_ms = duration.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128) as u32;
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                if PeekMessageW(&mut msg, null_mut(), 0, 0, 0) == 0 {
                    // The normal message timeout can round to a whole system
                    // tick. Wait on the frame deadline and input together.
                    if timeout_ms <= 20
                        && let Some(timer) = &self.frame_timer
                        && let Some(handle) = timer.arm(duration)
                    {
                        if MsgWaitForMultipleObjects(1, &handle, 0, timeout_ms + 16, QS_ALLINPUT) != 0 {
                            timer.cancel();
                        }
                    } else {
                        let _ = MsgWaitForMultipleObjects(0, null(), 0, timeout_ms, QS_ALLINPUT);
                    }
                }
            }
        }
        self.poll_events()
    }

    pub fn waker(&self) -> WindowWaker {
        WindowWaker {
            inner: Arc::clone(&self.state.wake),
        }
    }

    pub fn supports_gpu_video_overlay(&self) -> bool {
        self.state.d3d11.is_some()
    }

    pub fn submitted_video(&self) -> Option<u64> {
        self.state.d3d11.as_ref()?.submitted_video()
    }

    pub fn present(&mut self, pixels_bgra: &[u32], width: u32, height: u32) {
        self.present_with_video(pixels_bgra, width, height, 0, height, None);
    }

    /// Presents only the dirty row range `y0..y1`; falls back to full present on size changes.
    pub fn present_rows(&mut self, pixels_bgra: &[u32], width: u32, height: u32, y0: u32, y1: u32) {
        self.present_with_video(pixels_bgra, width, height, y0, y1, None);
    }

    /// Presents localized GPU scroll-shifts and dirty boxes via Direct3D 11 Flip-Model
    /// (with optional hardware NV12 video layer compositing), automatically recovering
    /// from `DXGI_ERROR_DEVICE_REMOVED` or falling back to GDI `BitBlt`.
    pub fn present_damage(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        shift: Option<GpuScrollShift>,
        dirty_boxes: &[PixelBox],
        video: Option<GpuVideoOverlay<'_>>,
    ) {
        let Some(count) = (width as usize).checked_mul(height as usize) else {
            return;
        };
        if count == 0 || pixels_bgra.len() < count {
            return;
        }

        if self.state.d3d11.is_some() {
            let status = self
                .state
                .d3d11
                .as_mut()
                .unwrap()
                .present_damage(pixels_bgra, width, height, shift, dirty_boxes, video);
            if status == PresentStatus::Ok {
                if let Some(trace) = &mut self.state.trace {
                    trace.present("ui", video);
                }
                return;
            }
            // Device removed/reset: drop old D3D11 resources and attempt one clean recreate.
            self.state.d3d11 = None;
            if let Ok(mut fresh) = D3d11Presenter::new(self.hwnd, width, height)
                && fresh.present_with_video(pixels_bgra, width, height, 0, height, video)
                    == PresentStatus::Ok
            {
                self.state.d3d11 = Some(fresh);
                if let Some(trace) = &mut self.state.trace {
                    trace.present("ui", video);
                }
                return;
            }
        }

        let mut min_y = height;
        let mut max_y = 0u32;
        if let Some(sh) = shift
            && sh.rect.width > 0
            && sh.rect.height > 0
            && sh.dy != 0
        {
            min_y = min_y.min(sh.rect.y.min(height));
            max_y = max_y.max(sh.rect.y.saturating_add(sh.rect.height).min(height));
        }
        for b in dirty_boxes {
            if b.width > 0 && b.height > 0 {
                min_y = min_y.min(b.y.min(height));
                max_y = max_y.max(b.y.saturating_add(b.height).min(height));
            }
        }
        if max_y > min_y {
            self.present_gdi_rows(pixels_bgra, width, height, min_y, max_y);
        }
        if let Some(trace) = &mut self.state.trace {
            trace.present("gdi", None);
        }
    }

    /// Presents dirty rows `y0..y1` of `pixels_bgra` via Direct3D 11 Flip-Model
    /// (with optional hardware NV12 video layer compositing), automatically
    /// recovering from `DXGI_ERROR_DEVICE_REMOVED` or falling back to GDI `BitBlt`.
    pub fn present_with_video(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        y0: u32,
        y1: u32,
        video: Option<GpuVideoOverlay<'_>>,
    ) {
        let cy0 = y0.min(height);
        let cy1 = y1.min(height);
        let boxes = [PixelBox {
            x: 0,
            y: cy0,
            width,
            height: cy1.saturating_sub(cy0),
        }];
        let slice = if cy1 > cy0 { &boxes[..] } else { &[] };
        self.present_damage(pixels_bgra, width, height, None, slice, video);
    }

    /// Fast-path video-only presentation updating ONLY the D3D11 NV12 textures.
    pub fn present_video_only(&mut self, video: GpuVideoOverlay<'_>) -> bool {
        let Some(gpu) = self.state.d3d11.as_mut() else {
            return false;
        };
        match gpu.present_video_only(video) {
            Ok(presented) => {
                if presented && let Some(trace) = &mut self.state.trace {
                    trace.present("video", Some(video));
                }
                presented
            }
            Err(PresentStatus::DeviceLost) => {
                self.state.d3d11 = None;
                let (w, h) = (self.state.width.max(1), self.state.height.max(1));
                self.state.d3d11 = D3d11Presenter::new(self.hwnd, w, h).ok();
                false
            }
            Err(PresentStatus::Ok) => false,
        }
    }

    fn present_gdi_rows(&mut self, pixels_bgra: &[u32], width: u32, height: u32, y0: u32, y1: u32) {
        let Some(count) = (width as usize).checked_mul(height as usize) else {
            return;
        };
        if count == 0 || pixels_bgra.len() < count {
            return;
        }
        let matches = matches!(
            self.state.dib.as_ref(),
            Some(dib) if dib.width == width && dib.height == height
        );
        if !matches {
            // SAFETY: `self.hwnd` is live for the duration of `Win32Window`; `GetDC` is paired with `ReleaseDC`.
            unsafe {
                let hdc = GetDC(self.hwnd);
                if hdc.is_null() {
                    return;
                }
                self.state.dib = DibBackbuffer::new(hdc, width, height);
                if let Some(dib) = self.state.dib.as_ref() {
                    std::ptr::copy_nonoverlapping(pixels_bgra.as_ptr(), dib.bits, count);
                    dib.blit_rows(hdc, 0, height);
                } else {
                    blit_buffer_fallback(hdc, &pixels_bgra[..count], width, height);
                }
                let _ = ReleaseDC(self.hwnd, hdc);
            }
            return;
        }
        let y0 = y0.min(height);
        let y1 = y1.min(height);
        if y1 <= y0 {
            return;
        }
        let start = (y0 as usize) * (width as usize);
        let len = ((y1 - y0) as usize) * (width as usize);
        // SAFETY: `matches` verified `dib` has `width * height` pixels and `start + len <= count`.
        unsafe {
            let hdc = GetDC(self.hwnd);
            if hdc.is_null() {
                return;
            }
            if let Some(dib) = self.state.dib.as_ref() {
                let _ = GdiFlush();
                std::ptr::copy_nonoverlapping(
                    pixels_bgra.as_ptr().add(start),
                    dib.bits.add(start),
                    len,
                );
                dib.blit_rows(hdc, y0, y1);
            }
            let _ = ReleaseDC(self.hwnd, hdc);
        }
    }

    pub fn set_title(&mut self, title: &str) {
        let wide = to_wide_null(title);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, wide.as_ptr());
        }
    }

    pub fn set_cursor(&mut self, cursor: CursorIcon) {
        if self.state.cursor != cursor {
            self.state.cursor = cursor;
            if self.state.resize_drag.is_none() {
                apply_cursor(cursor);
            }
        }
    }

    pub fn set_dark_mode(&mut self, dark: bool) {
        apply_dwm_dark_mode(self.hwnd, dark);
    }

    pub fn size(&self) -> (u32, u32) {
        (self.state.width, self.state.height)
    }

    pub fn dpi_scale(&self) -> f32 {
        self.state.dpi_scale
    }

    pub fn set_caption_drag_region(&mut self, x0: f32, x1: f32, height: f32) {
        self.state.caption_drag = (x0, x1, height);
    }

    pub fn minimize(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
        }
    }

    pub fn set_fullscreen(&mut self, enter: bool) -> bool {
        if enter == self.state.fullscreen {
            return true;
        }
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        // SAFETY: the HWND is owned by this thread, the placement and the
        // monitor structure have their native sizes. No borrow of Win32State
        // is held while user32 dispatches synchronous window messages.
        unsafe {
            if enter {
                let mut placement = WindowPlacement {
                    length: std::mem::size_of::<WindowPlacement>() as UINT,
                    ..Default::default()
                };
                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
                    ..Default::default()
                };
                if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0
                    || GetWindowPlacement(self.hwnd, &mut placement) == 0
                {
                    return false;
                }
                let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                if style == 0 {return false;}
                self.restore = Some((style, placement));
                self.state.fullscreen = true;
                let r = info.rcMonitor;
                let popup = (style as DWORD & !(WS_OVERLAPPEDWINDOW | WS_MAXIMIZE)) | WS_POPUP;
                if SetWindowLongPtrW(self.hwnd, GWL_STYLE, popup as isize) != 0
                    && SetWindowPos(self.hwnd, null_mut(), r.left, r.top,
                        r.right - r.left, r.bottom - r.top, flags) != 0
                {
                    return true;
                }
            }
            self.state.fullscreen = false;
            if let Some((style, placement)) = self.restore.take() {
                let _ = SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
                let _ = SetWindowPlacement(self.hwnd, &placement);
                let _ = SetWindowPos(self.hwnd, null_mut(), 0, 0, 0, 0,
                    flags | SWP_NOMOVE | SWP_NOSIZE);
            }
            !enter
        }
    }

    pub fn toggle_maximize(&mut self) {
        unsafe {
            if IsZoomed(self.hwnd) != 0 {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_MAXIMIZE);
            }
        }
    }

    pub fn is_maximized(&self) -> bool {
        unsafe { IsZoomed(self.hwnd) != 0 }
    }

    pub fn set_accessibility_tree(&mut self, snapshot: crate::uia::UiaSnapshot) {
        self.state.uia_tree = Some(Arc::new(snapshot));
    }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        // Disarm cross-thread wakers and release DXGI/GDI resources before destroying
        // the HWND so the swap chain never outlives its window handle.
        self.state.wake.hwnd.store(0, Ordering::Release);
        self.state.d3d11 = None;
        self.state.dib = None;
        if !self.hwnd.is_null() {
            unsafe {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = null_mut();
        }
    }
}

unsafe fn blit_buffer_fallback(hdc: HDC, pixels: &[u32], width: u32, height: u32) {
    if pixels.is_empty() || width == 0 || height == 0 {
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as DWORD,
            biWidth: width as i32,
            // Negative biHeight indicates top-down DIB (origin top-left)
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: (width * height * 4) as DWORD,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [0],
    };
    unsafe {
        let _ = StretchDIBits(
            hdc,
            0,
            0,
            width as i32,
            height as i32,
            0,
            0,
            width as i32,
            height as i32,
            pixels.as_ptr().cast(),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn apply_cursor(cursor: CursorIcon) {
    let id = match cursor {
        CursorIcon::Default => IDC_ARROW,
        CursorIcon::Pointer => IDC_HAND,
        CursorIcon::Text => IDC_IBEAM,
        CursorIcon::Crosshair => IDC_CROSS,
        CursorIcon::ResizeNS => IDC_SIZENS,
        CursorIcon::ResizeEW => IDC_SIZEWE,
        CursorIcon::Wait => IDC_WAIT,
    };
    unsafe {
        let hcur = LoadCursorW(null_mut(), id as *const u16);
        let _ = SetCursor(hcur);
    }
}

fn lparam_coords(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam & 0xFFFF) as i16 as f32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Handle `WM_NCCALCSIZE` before `GWLP_USERDATA` is attached so the OS titlebar never flashes on startup!
    if msg == WM_NCCALCSIZE {
        if unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as DWORD & WS_POPUP != 0 {
            return 0;
        }
        if wparam != 0 && lparam != 0 {
            let params = unsafe { &mut *(lparam as *mut NCCALCSIZE_PARAMS) };
            let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
                ..Default::default()
            };
            let has_mi = !mon.is_null() && unsafe { GetMonitorInfoW(mon, &mut mi) } != 0;
            let r = params.rgrc[0];
            // Detect both `IsZoomed` AND the initial maximize transition where Windows overhangs
            // the monitor edges by the invisible 8px resize frame (`SM_CXSIZEFRAME + SM_CXPADDEDBORDER`).
            let overhangs_monitor = has_mi
                && r.left < mi.rcWork.left
                && r.top < mi.rcWork.top
                && r.right > mi.rcWork.right;
            if has_mi && (unsafe { IsZoomed(hwnd) } != 0 || overhangs_monitor) {
                params.rgrc[0] = mi.rcWork;
            }
            // Return 0 so client area fills the entire window (tabs sit right at y=0, no OS titlebar!)
            return 0;
        }
        return 0;
    }

    if msg == WM_GETMINMAXINFO && lparam != 0 {
        let mmi = unsafe { &mut *(lparam as *mut MINMAXINFO) };
        mmi.ptMinTrackSize.x = MIN_CLIENT_W;
        mmi.ptMinTrackSize.y = MIN_CLIENT_H;
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if !mon.is_null() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                // Ensure maximized window maps directly onto the monitor work area without an 8px top clip!
                mmi.ptMaxPosition.x = mi.rcWork.left - mi.rcMonitor.left;
                mmi.ptMaxPosition.y = mi.rcWork.top - mi.rcMonitor.top;
                mmi.ptMaxSize.x = mi.rcWork.right - mi.rcWork.left;
                mmi.ptMaxSize.y = mi.rcWork.bottom - mi.rcWork.top;
            }
        }
        return 0;
    }

    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Win32State };
    if state_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *state_ptr };

    match msg {
        WM_NCLBUTTONDOWN
            if (HTLEFT..=HTBOTTOMRIGHT).contains(&(wparam as isize))
                && !state.fullscreen && !state.minimized && state.mouse_buttons_down == 0
                && unsafe { IsZoomed(hwnd) } == 0 =>
        {
            let mut initial = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut initial) } == 0 {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let (x, y) = lparam_coords(lparam);
            state.resize_drag = Some(ResizeDrag {
                edge: wparam as isize,
                origin: POINT { x: x as i32, y: y as i32 },
                initial,
            });
            unsafe { SetCapture(hwnd) };
            if unsafe { GetCapture() } != hwnd {
                unsafe { (*state_ptr).resize_drag = None };
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            0
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if state.resize_drag.is_some() => {
            let drag = state.resize_drag.unwrap();
            let (x, y) = lparam_coords(lparam);
            let mut pt = POINT { x: x as i32, y: y as i32 };
            if unsafe { ClientToScreen(hwnd, &mut pt) } != 0 {
                state.pending_bounds = Some(drag.bounds(pt));
            }
            if msg == WM_LBUTTONUP {
                state.resize_drag = None;
                unsafe { ReleaseCapture() };
            }
            0
        }
        WM_CAPTURECHANGED if state.resize_drag.is_some() => {
            state.resize_drag = None;
            state.pending_bounds = None;
            0
        }
        WM_KEYDOWN if wparam as u32 == VK_ESCAPE && state.resize_drag.is_some() => {
            state.pending_bounds = state.resize_drag.take().map(|drag| drag.initial);
            unsafe { ReleaseCapture() };
            0
        }
        WM_CANCELMODE if state.resize_drag.is_some() => {
            state.resize_drag = None;
            state.pending_bounds = None;
            unsafe { ReleaseCapture() };
            0
        }
        WM_SETCURSOR if state.resize_drag.is_some() => 1,
        WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP
            if state.resize_drag.is_some() => 0,
        WM_NCHITTEST if state.fullscreen => HTCLIENT,
        WM_NCHITTEST => {
            let sx = (lparam & 0xFFFF) as i16 as i32;
            let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let maximized = unsafe { IsZoomed(hwnd) } != 0;
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            // When maximized, client origin is `mi.rcWork.left/top` even if `GetWindowRect` overhangs by 8px
            let (origin_x, origin_y, w, h) = if maximized {
                let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
                    ..Default::default()
                };
                if !mon.is_null() && unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                    (
                        mi.rcWork.left,
                        mi.rcWork.top,
                        mi.rcWork.right - mi.rcWork.left,
                        mi.rcWork.bottom - mi.rcWork.top,
                    )
                } else {
                    (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top)
                }
            } else {
                (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top)
            };
            let lx = sx - origin_x;
            let ly = sy - origin_y;

            if !maximized {
                let border = (6.0 * state.dpi_scale).round().max(5.0) as i32;
                let top_border = if lx >= w - 140 { 4 } else { border };
                let on_left = lx < border;
                let on_right = lx >= w - border;
                let on_top = ly < top_border;
                let on_bottom = ly >= h - border;
                if on_top && on_left {
                    return HTTOPLEFT;
                }
                if on_top && on_right {
                    return HTTOPRIGHT;
                }
                if on_bottom && on_left {
                    return HTBOTTOMLEFT;
                }
                if on_bottom && on_right {
                    return HTBOTTOMRIGHT;
                }
                if on_top {
                    return HTTOP;
                }
                if on_bottom {
                    return HTBOTTOM;
                }
                if on_left {
                    return HTLEFT;
                }
                if on_right {
                    return HTRIGHT;
                }
            }

            let (dx0, dx1, dh) = state.caption_drag;
            let lxf = lx as f32;
            let lyf = ly as f32;
            if lyf >= 0.0 && lyf < dh && ((lxf >= dx0 && lxf < dx1) || lxf < 8.0) {
                return HTCAPTION;
            }
            HTCLIENT
        }
        WM_NCMOUSEMOVE => {
            state.events.push(WindowEvent::MouseMove {
                x: -1.0,
                y: -1.0,
                modifiers: current_modifiers(),
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            state.events.push(WindowEvent::CloseRequested);
            0
        }
        WM_DESTROY => 0,
        WM_MOVE | WM_DISPLAYCHANGE => {
            let _ = refresh_monitor_hz_for_hwnd(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ERASEBKGND => 1,
        crate::uia::win32::WM_GETOBJECT => {
            if let Some(lres) = crate::uia::win32::handle_wm_getobject(
                hwnd,
                wparam,
                lparam,
                state.uia_tree.as_ref().map(Arc::clone),
            ) {
                lres
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_APP_WAKE => {
            state.wake.pending.store(false, Ordering::Release);
            0
        }
        WM_SIZE => {
            const SIZE_MINIMIZED: usize = 1;
            let minimized = wparam == SIZE_MINIMIZED;
            if state.minimized != minimized {
                state.minimized = minimized;
                state.events.push(WindowEvent::VisibilityChanged(!minimized));
            }
            if minimized {return 0;}
            let w = ((lparam & 0xFFFF) as u32).max(1);
            let h = (((lparam >> 16) & 0xFFFF) as u32).max(1);
            if w != state.width || h != state.height {
                state.width = w;
                state.height = h;
                // A resize already implies a repaint. Do not let interleaved
                // WM_PAINT messages split a burst into obsolete viewports.
                if matches!(state.events.last(), Some(WindowEvent::RedrawRequested)) {
                    state.events.pop();
                }
                if let Some(WindowEvent::Resized {
                    width,
                    height,
                    dpi_scale,
                }) = state.events.last_mut()
                {
                    *width = w;
                    *height = h;
                    *dpi_scale = state.dpi_scale;
                } else {
                    state.events.push(WindowEvent::Resized {
                        width: w,
                        height: h,
                        dpi_scale: state.dpi_scale,
                    });
                }
            }
            0
        }
        WM_DPICHANGED => {
            let _ = refresh_monitor_hz_for_hwnd(hwnd);
            let dpi = (wparam & 0xFFFF) as f32;
            if dpi >= 72.0 {
                state.dpi_scale = dpi / 96.0;
            }
            if lparam != 0 {
                let suggested = unsafe { &*(lparam as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        null_mut(),
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            state.events.push(WindowEvent::Resized {
                width: state.width,
                height: state.height,
                dpi_scale: state.dpi_scale,
            });
            0
        }
        WM_PAINT => {
            let needs_redraw = unsafe {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut missing_or_stale = true;
                if let Some(gpu) = state.d3d11.as_mut() {
                    if gpu.has_ui_frame() {
                        if gpu.re_present() == PresentStatus::DeviceLost {
                            state.d3d11 = None;
                            missing_or_stale = true;
                        } else {
                            missing_or_stale = gpu.size() != (state.width, state.height);
                        }
                    }
                } else if !hdc.is_null() {
                    if let Some(dib) = state.dib.as_ref() {
                        dib.blit_paint(hdc, ps.rcPaint);
                        missing_or_stale = dib.width != state.width || dib.height != state.height;
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                missing_or_stale
            };
            // Only request a full app re-render before the first present or while
            // the backbuffer size trails the client rect; normal expose/PrintWindow
            // repaints are satisfied directly by D3D11/DIBSection above.
            if needs_redraw && !matches!(state.events.last(), Some(WindowEvent::RedrawRequested)) {
                state.events.push(WindowEvent::RedrawRequested);
            }
            0
        }
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) == HTCLIENT {
                apply_cursor(state.cursor);
                1
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_SETFOCUS => {
            state.events.push(WindowEvent::FocusChanged(true));
            0
        }
        WM_KILLFOCUS => {
            state.mouse_buttons_down = 0;
            state.events.push(WindowEvent::FocusChanged(false));
            if state.resize_drag.take().is_some() {
                state.pending_bounds = None;
                unsafe { ReleaseCapture() };
            }
            0
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            state.events.push(WindowEvent::MouseMove {
                x: -1.0, y: -1.0, modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave {
                let mut tracking = TrackMouse {
                    size: std::mem::size_of::<TrackMouse>() as DWORD,
                    flags: TME_LEAVE,
                    window: hwnd,
                    hover_time: 0,
                };
                state.tracking_leave = unsafe { TrackMouseEvent(&mut tracking) } != 0;
            }
            let (x, y) = lparam_coords(lparam);
            let modifiers = current_modifiers();
            // Coalesce burst hover moves when no mouse button is held down so
            // fast cursor sweeps don't replay stale hit-tests.
            if state.mouse_buttons_down == 0 {
                if let Some(WindowEvent::MouseMove {
                    x: px,
                    y: py,
                    modifiers: prev_mods,
                }) = state.events.last_mut()
                {
                    if *prev_mods == modifiers && *px >= 0.0 && *py >= 0.0 {
                        *px = x;
                        *py = y;
                        return 0;
                    }
                }
            }
            state.events.push(WindowEvent::MouseMove { x, y, modifiers });
            0
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (x, y) = lparam_coords(lparam);
            let (button, bit) = match msg {
                WM_LBUTTONDOWN => (MouseButton::Left, 1),
                WM_RBUTTONDOWN => (MouseButton::Right, 2),
                _ => (MouseButton::Middle, 4),
            };
            if state.mouse_buttons_down == 0 {
                unsafe {
                    let _ = SetCapture(hwnd);
                }
            }
            state.mouse_buttons_down |= bit;
            state.events.push(WindowEvent::MouseDown {
                button,
                x,
                y,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = lparam_coords(lparam);
            let (button, bit) = match msg {
                WM_LBUTTONUP => (MouseButton::Left, 1),
                WM_RBUTTONUP => (MouseButton::Right, 2),
                _ => (MouseButton::Middle, 4),
            };
            state.mouse_buttons_down &= !bit;
            if state.mouse_buttons_down == 0 {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            state.events.push(WindowEvent::MouseUp {
                button,
                x,
                y,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let (dx, dy) = if msg == WM_MOUSEWHEEL {
                (0.0, delta)
            } else {
                (delta, 0.0)
            };
            state.events.push(WindowEvent::MouseWheel {
                delta_x: dx,
                delta_y: dy,
                x: pt.x as f32,
                y: pt.y as f32,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = (wparam & 0xFFFF) as u32;
            let repeat = (lparam & (1 << 30)) != 0;
            let (key, code) = vk_to_key_and_code(vk);
            let modifiers = current_modifiers();
            state.events.push(WindowEvent::KeyDown {
                key,
                code,
                key_code: vk,
                modifiers,
                repeat,
            });
            if msg == WM_SYSKEYDOWN && vk == 0x73 /* Alt+F4 */ {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            } else {
                0
            }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = (wparam & 0xFFFF) as u32;
            let (key, code) = vk_to_key_and_code(vk);
            state.events.push(WindowEvent::KeyUp {
                key,
                code,
                key_code: vk,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_CHAR => {
            let unit = (wparam & 0xFFFF) as u16;
            if (0xD800..=0xDBFF).contains(&unit) {
                state.high_surrogate = Some(unit);
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                if let Some(high) = state.high_surrogate.take() {
                    let cp = 0x10000 + (((high as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                    if let Some(ch) = char::from_u32(cp) {
                        state.events.push(WindowEvent::CharInput(ch));
                    }
                }
            } else {
                state.high_surrogate = None;
                if unit >= 0x20 && unit != 0x7F {
                    if let Some(ch) = char::from_u32(unit as u32) {
                        let mods = current_modifiers();
                        if !(mods.ctrl && !mods.alt) {
                            state.events.push(WindowEvent::CharInput(ch));
                        }
                    }
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Reads UTF-16 Unicode text from the Windows system clipboard.
pub fn clipboard_get_text() -> Option<String> {
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice).replace("\r\n", "\n");
            let _ = GlobalUnlock(handle);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Copies UTF-16 Unicode text to the Windows system clipboard.
pub fn clipboard_set_text(text: &str) -> bool {
    let normalized = text.replace('\n', "\r\n");
    let utf16: Vec<u16> = normalized.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * 2;

    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return false;
        }
        if EmptyClipboard() == 0 {
            let _ = CloseClipboard();
            return false;
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
        let _ = GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

fn ttf_table_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(4);
    for c in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut last = [0u8; 4];
        last[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(last));
    }
    sum
}

fn font_face_matches(requested: &str, actual: &str) -> bool {
    let req = requested.trim();
    let act = actual.trim();
    if req.is_empty() || act.is_empty() {
        return false;
    }
    if act.eq_ignore_ascii_case(req) {
        return true;
    }
    // On localized East Asian Windows editions, GDI may report the localized
    // CJK face name in GetTextFaceW even when CreateFontW received the
    // canonical English family name.
    let aliases: &[&str] = match req.to_ascii_lowercase().as_str() {
        "microsoft yahei" => &["微软雅黑"],
        "microsoft yahei ui" => &["微软雅黑 ui"],
        "microsoft jhenghei" => &["微軟正黑體"],
        "microsoft jhenghei ui" => &["微軟正黑體 ui"],
        "simsun" => &["宋体", "中易宋体"],
        "yu gothic" => &["游ゴシック"],
        "yu gothic ui" => &["游ゴシック ui"],
        "meiryo" => &["メイリオ"],
        "ms gothic" => &["ｍｓ ゴシック", "ＭＳ ゴシック", "ms ゴシック"],
        "malgun gothic" => &["맑은 고딕"],
        _ => &[],
    };
    aliases.iter().any(|alias| act.eq_ignore_ascii_case(alias))
}

/// Extracts TrueType outline & metric tables directly from Win32 GDI memory
/// via `GetFontData` and packs them into a standalone `.ttf` byte vector.
/// Rejects silent GDI fallback substitution when the requested family is not
/// installed. Never accesses any filesystem paths.
pub fn load_system_font_ttf(family: &str, bold: bool, italic: bool) -> Option<Vec<u8>> {
    // Sorted by 4-byte ASCII tag per OpenType specification
    const REQUIRED_TAGS: [&[u8; 4]; 7] = [
        b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp",
    ];
    const OPTIONAL_TAGS: [&[u8; 4]; 5] = [b"GDEF", b"GPOS", b"GSUB", b"OS/2", b"kern"];

    if family.trim().is_empty() {
        return None;
    }

    unsafe {
        let hdc = CreateCompatibleDC(null_mut());
        if hdc.is_null() {
            return None;
        }
        let face = to_wide_null(family);
        let hfont = CreateFontW(
            -64,
            0,
            0,
            0,
            if bold { FW_BOLD } else { FW_NORMAL },
            if italic { 1 } else { 0 },
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_ONLY_PRECIS,
            CLIP_DEFAULT_PRECIS,
            DEFAULT_QUALITY,
            DEFAULT_PITCH,
            face.as_ptr(),
        );
        if hfont.is_null() {
            let _ = DeleteDC(hdc);
            return None;
        }
        let old_obj = SelectObject(hdc, hfont);

        // Verify GDI actually selected the requested family rather than
        // silently substituting Arial or MS Sans Serif for an uninstalled font.
        let mut actual_buf = [0u16; 128];
        let face_len = GetTextFaceW(hdc, actual_buf.len() as i32, actual_buf.as_mut_ptr());
        let actual_name = if face_len > 0 {
            let len = (face_len as usize).min(actual_buf.len());
            let end = actual_buf[..len]
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(len);
            String::from_utf16_lossy(&actual_buf[..end])
        } else {
            String::new()
        };
        if !font_face_matches(family, &actual_name) {
            let _ = SelectObject(hdc, old_obj);
            let _ = DeleteObject(hfont);
            let _ = DeleteDC(hdc);
            return None;
        }

        let fetch_table = |tag: &[u8; 4]| -> Option<Vec<u8>> {
            let dw_table = u32::from_le_bytes(*tag);
            let size = GetFontData(hdc, dw_table, 0, null_mut(), 0);
            if size == GDI_ERROR || size == 0 || size > 64 * 1024 * 1024 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            let read = GetFontData(hdc, dw_table, 0, buf.as_mut_ptr().cast(), size);
            if read != size {
                return None;
            }
            Some(buf)
        };

        let mut tables: Vec<([u8; 4], Vec<u8>)> =
            Vec::with_capacity(REQUIRED_TAGS.len() + OPTIONAL_TAGS.len());
        let mut all_required_found = true;
        for tag in REQUIRED_TAGS {
            if let Some(bytes) = fetch_table(tag) {
                tables.push((*tag, bytes));
            } else {
                all_required_found = false;
                break;
            }
        }
        if all_required_found {
            for tag in OPTIONAL_TAGS {
                if let Some(bytes) = fetch_table(tag) {
                    tables.push((*tag, bytes));
                }
            }
        }

        let _ = SelectObject(hdc, old_obj);
        let _ = DeleteObject(hfont);
        let _ = DeleteDC(hdc);

        if !all_required_found {
            return None;
        }

        tables.sort_by_key(|(tag, _)| *tag);
        let num_tables = tables.len() as u16;
        let entry_selector = (15 - num_tables.leading_zeros()) as u16;
        let search_range = (1u16 << entry_selector) * 16;
        let range_shift = num_tables * 16 - search_range;

        let dir_offset = 12usize;
        let data_start = dir_offset + (tables.len() * 16);
        let total_data: usize = tables.iter().map(|(_, b)| (b.len() + 3) & !3).sum();

        let mut out = Vec::with_capacity(data_start + total_data);
        // sfntVersion = 0x00010000 (TrueType outlines)
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&num_tables.to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());

        let mut current_offset = data_start as u32;
        for (tag, bytes) in &tables {
            let checksum = ttf_table_checksum(bytes);
            let len = bytes.len() as u32;
            out.extend_from_slice(tag);
            out.extend_from_slice(&checksum.to_be_bytes());
            out.extend_from_slice(&current_offset.to_be_bytes());
            out.extend_from_slice(&len.to_be_bytes());
            current_offset += (len + 3) & !3;
        }

        for (_, bytes) in &tables {
            out.extend_from_slice(bytes);
            let pad = (4 - (bytes.len() & 3)) & 3;
            for _ in 0..pad {
                out.push(0);
            }
        }

        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_keeps_the_opposite_edge_and_uses_absolute_screen_deltas() {
        let initial = RECT { left: -900, top: 40, right: -100, bottom: 640 };
        let origin = POINT { x: -899, y: 41 };
        for edge in HTLEFT..=HTBOTTOMRIGHT {
            let drag = ResizeDrag { edge, initial, origin };
            let r = drag.bounds(POINT { x: -844, y: 92 });
            assert_eq!(r.left, if matches!(edge, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) { -845 } else { -900 });
            assert_eq!(r.right, if matches!(edge, HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT) { -45 } else { -100 });
            assert_eq!(r.top, if matches!(edge, HTTOP | HTTOPRIGHT | HTTOPLEFT) { 91 } else { 40 });
            assert_eq!(r.bottom, if matches!(edge, HTBOTTOM | HTBOTTOMRIGHT | HTBOTTOMLEFT) { 691 } else { 640 });
            let tiny = drag.bounds(POINT { x: -2, y: 580 });
            assert!(tiny.right - tiny.left >= MIN_CLIENT_W && tiny.bottom - tiny.top >= MIN_CLIENT_H);
            let tiny = drag.bounds(POINT { x: -1900, y: -900 });
            assert!(tiny.right - tiny.left >= MIN_CLIENT_W && tiny.bottom - tiny.top >= MIN_CLIENT_H);
        }
    }

    #[test]
    fn border_drag_delivers_resize_before_release_and_escape_restores_bounds() {
        let mut win = Win32Window::new(WindowConfig {
            title: String::from("Ferrum resize test"),
            width: 820, height: 540, dark_mode: false,
        }).unwrap();
        win.poll_events();
        let (w, h) = win.size();
        let mut rect = RECT::default();
        let pack = |x: i32, y: i32| (x as u16 as isize) | ((y as u16 as isize) << 16);
        // Deliver the native messages to this test window only. No global
        // mouse movement or synthesized desktop input.
        unsafe {
            assert_ne!(GetWindowRect(win.hwnd, &mut rect), 0);
            SendMessageW(win.hwnd, WM_NCLBUTTONDOWN, HTBOTTOMRIGHT as usize,
                         pack(rect.right - 1, rect.bottom - 1));
            SendMessageW(win.hwnd, WM_MOUSEMOVE, 1, pack(w as i32 - 15, h as i32 - 11));
            SendMessageW(win.hwnd, WM_MOUSEMOVE, 1, pack(w as i32 - 35, h as i32 - 21));
        }
        let during = win.poll_events();
        assert!(win.state.resize_drag.is_some());
        assert!(during.iter().any(|e| matches!(
            e, WindowEvent::Resized { width, height, .. } if (*width, *height) == (w-34, h-20)
        )));
        unsafe { SendMessageW(win.hwnd, WM_KEYDOWN, VK_ESCAPE as usize, 0); }
        win.poll_events();
        assert_eq!(win.size(), (w, h));
        assert!(win.state.resize_drag.is_none());
    }

    #[test]
    fn embedded_brand_icon_creates_valid_hicons() {
        let small = create_app_icon(32);
        let big = create_app_icon(128);
        assert!(!small.is_null(), "CreateIconFromResourceEx(32) failed");
        assert!(!big.is_null(), "CreateIconFromResourceEx(128) failed");
    }

    #[test]
    fn verify_win32_x64_abi_struct_sizes() {
        assert_eq!(std::mem::size_of::< usize >(), 8, "Target must be 64-bit x86_64");
        assert_eq!(std::mem::size_of::<WNDCLASSEXW>(), 80);
        assert_eq!(std::mem::size_of::<MSG>(), 48);
        assert_eq!(std::mem::size_of::<PAINTSTRUCT>(), 72);
        assert_eq!(std::mem::size_of::<BITMAPINFOHEADER>(), 40);
        assert_eq!(std::mem::size_of::<MARGINS>(), 16);
        assert_eq!(std::mem::size_of::<MONITORINFO>(), 40);
        assert_eq!(std::mem::size_of::<NCCALCSIZE_PARAMS>(), 56);
        assert_eq!(std::mem::size_of::<MINMAXINFO>(), 40);
    }

    #[test]
    fn verify_in_memory_gdi_truetype_extraction() {
        let ttf = load_system_font_ttf("Segoe UI", false, false)
            .or_else(|| load_system_font_ttf("Arial", false, false));
        let bytes = ttf.expect("Should extract system TrueType tables via GetFontData in memory");
        assert!(bytes.len() > 10_000);
        assert_eq!(&bytes[0..4], &[0x00, 0x01, 0x00, 0x00]);
        // Optional OpenType layout tables should be preserved alongside core TrueType tables.
        assert!(bytes.windows(4).any(|w| w == b"GSUB"));
        assert!(bytes.windows(4).any(|w| w == b"GPOS"));
    }

    #[test]
    fn missing_system_font_does_not_silently_substitute_arial() {
        assert!(load_system_font_ttf("FerrumNonExistentFont12345", false, false).is_none());
        assert!(load_system_font_ttf("", false, false).is_none());
        assert!(font_face_matches("Microsoft YaHei", "Microsoft YaHei"));
        assert!(font_face_matches("Microsoft YaHei", "微软雅黑"));
        assert!(font_face_matches("Yu Gothic UI", "游ゴシック UI"));
        assert!(font_face_matches("Malgun Gothic", "맑은 고딕"));
        assert!(!font_face_matches("Meiryo", "Arial"));
    }

    #[test]
    fn verify_frameless_custom_titlebar_removes_os_caption() {
        let mut win = Win32Window::new(WindowConfig {
            title: String::from("Ferrum Frameless Verification"),
            width: 900,
            height: 600,
            dark_mode: true,
        })
        .expect("Win32Window should create cleanly");
        win.set_caption_drag_region(240.0, 760.0, 38.0);
        let _ = win.poll_events();

        let mut wr = RECT::default();
        let mut cr = RECT::default();
        unsafe {
            assert_ne!(GetWindowRect(win.hwnd, &mut wr), 0);
            assert_ne!(GetClientRect(win.hwnd, &mut cr), 0);
        }
        let win_w = (wr.right - wr.left).max(0);
        let win_h = (wr.bottom - wr.top).max(0);
        let cli_w = (cr.right - cr.left).max(0);
        let cli_h = (cr.bottom - cr.top).max(0);

        // With WM_NCCALCSIZE removing the standard OS titlebar & frame, client area == full window area!
        assert_eq!(
            cli_w, win_w,
            "Client width ({cli_w}) must equal window width ({win_w}) with no OS side frame"
        );
        assert_eq!(
            cli_h, win_h,
            "Client height ({cli_h}) must equal window height ({win_h}) with no OS titlebar"
        );
        assert!(!win.is_maximized());
    }

    #[test]
    fn verify_dib_section_present_and_partial_rows() {
        let mut win = Win32Window::new(WindowConfig {
            title: String::from("Ferrum DIBSection Verification"),
            width: 480,
            height: 360,
            dark_mode: true,
        })
        .expect("Win32Window should create cleanly");
        // Exercise the GDI DIBSection fallback path explicitly.
        win.state.d3d11 = None;
        let _ = win.poll_events();

        let (w, h) = (320u32, 200u32);
        let count = (w as usize) * (h as usize);
        let frame1 = vec![0xFF11_2233u32; count];
        win.present(&frame1, w, h);

        {
            let dib = win.state.dib.as_ref().expect("DIBSection should be allocated");
            assert_eq!((dib.width, dib.height), (w, h));
            let slice = unsafe { std::slice::from_raw_parts(dib.bits, count) };
            assert_eq!(slice[0], 0xFF11_2233);
            assert_eq!(slice[count - 1], 0xFF11_2233);
        }

        let frame2 = vec![0xFFAA_BBCCu32; count];
        win.present_rows(&frame2, w, h, 10, 20);
        {
            let dib = win.state.dib.as_ref().expect("DIBSection should be reused");
            let slice = unsafe { std::slice::from_raw_parts(dib.bits, count) };
            assert_eq!(slice[9 * w as usize], 0xFF11_2233);
            assert_eq!(slice[10 * w as usize], 0xFFAA_BBCC);
            assert_eq!(slice[19 * w as usize + (w as usize - 1)], 0xFFAA_BBCC);
            assert_eq!(slice[20 * w as usize], 0xFF11_2233);
        }

        let (w2, h2) = (400u32, 240u32);
        let frame3 = vec![0xFF44_5566u32; (w2 as usize) * (h2 as usize)];
        win.present(&frame3, w2, h2);
        let dib = win.state.dib.as_ref().expect("DIBSection should resize cleanly");
        assert_eq!((dib.width, dib.height), (w2, h2));
    }

    #[test]
    fn verify_d3d11_present_partial_rows_and_nv12_video_overlay() {
        let mut win = Win32Window::new(WindowConfig {
            title: String::from("Ferrum D3D11 Verification"),
            width: 480,
            height: 360,
            dark_mode: true,
        })
        .expect("Win32Window should create cleanly");
        let _ = win.poll_events();
        assert!(
            win.supports_gpu_video_overlay(),
            "D3D11 hardware/WARP presenter should initialize on Windows"
        );

        let (w, h) = win.size();
        let mut ui = vec![0xFF1A_1F2Bu32; (w as usize) * (h as usize)];
        // Punch transparent hole in the center for the NV12 video layer.
        for y in 40..200.min(h) {
            for x in 40..360.min(w) {
                ui[(y * w + x) as usize] = 0x0000_0000;
            }
        }
        let y_plane = vec![180u8; 320 * 160];
        let uv_plane = vec![128u8; 320 * 80];
        let overlay = GpuVideoOverlay {
            dst_rect: crate::VideoRect {
                x: 40.0,
                y: 40.0,
                width: 320.0,
                height: 160.0,
            },
            clip_rect: crate::VideoRect {
                x: 40.0,
                y: 40.0,
                width: 320.0,
                height: 160.0,
            },
            src_w: 320,
            src_h: 160,
            stride_y: 320,
            stride_uv: 320,
            bt709: true,
            full_range: false,
            serial: 1,
            y_plane: &y_plane,
            uv_plane: &uv_plane,
        };
        win.present_with_video(&ui, w, h, 0, h, Some(overlay));
        // Partial row upload + unchanged video serial (skips NV12 re-upload).
        win.present_with_video(&ui, w, h, 10, 30, Some(overlay));
        // Fast-path video-only update (new serial, zero UI upload).
        let mut overlay2 = overlay;
        overlay2.serial = 2;
        assert!(win.present_video_only(overlay2));
        // Resize cleanly.
        let (w2, h2) = (520u32, 380u32);
        let ui2 = vec![0xFF22_3344u32; (w2 as usize) * (h2 as usize)];
        win.present(&ui2, w2, h2);
        assert_eq!(win.state.d3d11.as_ref().unwrap().size(), (w2, h2));
    }

    #[test]
    fn verify_window_waker_wakes_wait_events_immediately() {
        let mut win = Win32Window::new(WindowConfig {
            title: String::from("Ferrum WindowWaker Verification"),
            width: 480,
            height: 360,
            dark_mode: true,
        })
        .expect("Win32Window should create cleanly");
        let (w, h) = win.size();
        let pixels = vec![0xFF10_2030u32; (w as usize) * (h as usize)];
        win.present(&pixels, w, h);
        let _ = win.poll_events();

        let waker = win.waker();
        let fired = Arc::new(AtomicBool::new(false));
        let fired_bg = Arc::clone(&fired);
        let bg = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(25));
            fired_bg.store(true, Ordering::Release);
            for _ in 0..8 {
                waker.wake();
            }
        });

        let start = std::time::Instant::now();
        loop {
            let _ = win.wait_events_timeout(2000);
            if fired.load(Ordering::Acquire) {
                break;
            }
            assert!(
                start.elapsed() < std::time::Duration::from_millis(1000),
                "wait_events_timeout timed out waiting for WindowWaker"
            );
        }
        assert!(
            start.elapsed() < std::time::Duration::from_millis(1000),
            "WindowWaker woke too slowly: {:?}",
            start.elapsed()
        );
        let _ = bg.join();
        let _ = win.poll_events();
        assert!(
            !win.state.wake.pending.load(Ordering::Acquire),
            "WM_APP_WAKE dispatch must reset pending flag"
        );

        let stale_waker = win.waker();
        drop(win);
        stale_waker.wake();
    }

    #[test]
    fn reduced_motion_follows_client_area_animation_in_rdp_and_local_sessions() {
        // Chrome derives prefers-reduced-motion from SPI_GETCLIENTAREAANIMATION
        // in both local and Remote Desktop sessions. Windows forces the SPI to
        // FALSE over RDP for bandwidth, and Chrome reports reduced motion there.
        for remote in [false, true] {
            assert_eq!(resolve_reduced_motion(remote, true, false), Some(true));
            assert_eq!(resolve_reduced_motion(remote, true, true), Some(false));
            assert_eq!(resolve_reduced_motion(remote, false, false), None);
            assert_eq!(resolve_reduced_motion(remote, false, true), None);
        }

        // Live query: reduced motion mirrors the current SPI value without
        // assuming the machine's setting (an RDP session normally forces the
        // SPI off, but the test must not hardcode the environment state).
        let enabled = client_area_animation_enabled();
        assert_eq!(reduced_motion(), enabled.map(|animations| !animations));
        if is_remote_session() && enabled == Some(false) {
            assert_eq!(reduced_motion(), Some(true));
        }
    }

    #[test]
    fn wheel_scroll_setting_resolves_lines_page_and_failure() {
        assert_eq!(
            resolve_wheel_scroll_setting(true, 3),
            crate::WheelScrollSetting::Lines(3)
        );
        assert_eq!(
            resolve_wheel_scroll_setting(true, 6),
            crate::WheelScrollSetting::Lines(6)
        );
        assert_eq!(
            resolve_wheel_scroll_setting(true, 0),
            crate::WheelScrollSetting::Lines(0)
        );
        assert_eq!(
            resolve_wheel_scroll_setting(true, 500),
            crate::WheelScrollSetting::Lines(100)
        );
        assert_eq!(
            resolve_wheel_scroll_setting(true, u32::MAX),
            crate::WheelScrollSetting::Page
        );
        assert_eq!(
            resolve_wheel_scroll_setting(false, 99),
            crate::WheelScrollSetting::Lines(3)
        );
        let live = wheel_scroll_setting();
        assert!(matches!(
            live,
            crate::WheelScrollSetting::Lines(_) | crate::WheelScrollSetting::Page
        ));
    }
}

fn is_remote_session() -> bool {
    const SM_REMOTESESSION: i32 = 0x1000;
    // SAFETY: GetSystemMetrics queries session metrics; no pointers are involved.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

fn resolve_reduced_motion(
    _remote_session: bool,
    spi_ok: bool,
    client_area_animation: bool,
) -> Option<bool> {
    // Match Chrome: mirror SPI_GETCLIENTAREAANIMATION in local and Remote
    // Desktop sessions alike. Windows forces the SPI to FALSE over RDP, and
    // Chrome reports prefers-reduced-motion: reduce there, so RDP must not be
    // special-cased as animated.
    spi_ok.then_some(!client_area_animation)
}

/// Read the current user's animation preference without modifying it.
/// Mirrors Chrome by following `SPI_GETCLIENTAREAANIMATION` in both local and
/// Remote Desktop sessions; over RDP Windows forces the SPI to `FALSE`, which
/// Chrome reports as `prefers-reduced-motion: reduce`. A failed query returns
/// `None` so callers keep the previously known preference.
pub(super) fn reduced_motion() -> Option<bool> {
    let enabled = client_area_animation_enabled();
    resolve_reduced_motion(is_remote_session(), enabled.is_some(), enabled.unwrap_or(true))
}

/// Reads `SPI_GETCLIENTAREAANIMATION` once; `None` when the query fails.
fn client_area_animation_enabled() -> Option<bool> {
    const SPI_GETCLIENTAREAANIMATION: UINT = 0x1042;
    let mut enabled: BOOL = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION expects a writable BOOL for the
    // duration of the synchronous query and retains no pointer.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0)
    };
    (ok != 0).then_some(enabled != 0)
}

fn resolve_wheel_scroll_setting(spi_ok: bool, raw_lines: u32) -> crate::WheelScrollSetting {
    const WHEEL_PAGESCROLL: u32 = u32::MAX;
    if !spi_ok {
        return crate::WheelScrollSetting::Lines(3);
    }
    if raw_lines == WHEEL_PAGESCROLL {
        crate::WheelScrollSetting::Page
    } else {
        crate::WheelScrollSetting::Lines(raw_lines.min(100))
    }
}

/// Queries Windows `SPI_GETWHEELSCROLLLINES` (default `3` lines/notch, or `WHEEL_PAGESCROLL`).
pub(super) fn wheel_scroll_setting() -> crate::WheelScrollSetting {
    const SPI_GETWHEELSCROLLLINES: UINT = 0x0068;
    let mut lines: u32 = 3;
    // SAFETY: SPI_GETWHEELSCROLLLINES expects a writable UINT (`u32`) for the
    // duration of the synchronous query and retains no pointer.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast(), 0)
    };
    resolve_wheel_scroll_setting(ok != 0, lines)
}

/// Physical screen size and work area in CSS pixels.
pub(super) fn screen_metrics() -> Option<(f64, f64, f64, f64)> {
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const SPI_GETWORKAREA: UINT = 0x0030;
    // SAFETY: GetSystemMetrics queries session metrics; no pointers are involved.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if w <= 0 || h <= 0 {
        return None;
    }
    let mut work = RECT::default();
    // SAFETY: SPI_GETWORKAREA writes a RECT for the duration of the synchronous call.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0) };
    let (aw, ah) = if ok != 0 && work.right > work.left && work.bottom > work.top {
        ((work.right - work.left) as f64, (work.bottom - work.top) as f64)
    } else {
        (w as f64, h as f64)
    };
    Some((w as f64, h as f64, aw, ah))
}
