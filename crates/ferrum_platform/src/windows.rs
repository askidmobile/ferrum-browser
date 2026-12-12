//! Native Windows x64 (`x86_64-pc-windows-msvc`) platform implementation:
#![allow(non_snake_case, non_camel_case_types)]
//! - Win32 Window creation, event loop, Per-Monitor High-DPI v2, DWM Dark Titlebar
//! - Double-buffered 32-bit BGRA `StretchDIBits` presentation
//! - Full UTF-16 Unicode keyboard, mouse, wheel, and shortcut handling
//! - Win32 Unicode Clipboard (`CF_UNICODETEXT`)
//! - In-memory TrueType (`.ttf`) table extraction via `GetFontData` (zero disk path access)

use crate::{CursorIcon, Key, Modifiers, MouseButton, WindowConfig, WindowEvent};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Once;

type HWND = *mut c_void;
type HDC = *mut c_void;
type HINSTANCE = *mut c_void;
type HICON = *mut c_void;
type HCURSOR = *mut c_void;
type HBRUSH = *mut c_void;
type HMODULE = *mut c_void;
type HGLOBAL = *mut c_void;
type HGDIOBJ = *mut c_void;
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

const PM_REMOVE: UINT = 0x0001;
const QS_ALLINPUT: DWORD = 0x04FF;

const WM_DESTROY: UINT = 0x0002;
const WM_SIZE: UINT = 0x0005;
const WM_SETFOCUS: UINT = 0x0007;
const WM_KILLFOCUS: UINT = 0x0008;
const WM_PAINT: UINT = 0x000F;
const WM_CLOSE: UINT = 0x0010;
const WM_ERASEBKGND: UINT = 0x0014;
const WM_SETCURSOR: UINT = 0x0020;
const WM_GETMINMAXINFO: UINT = 0x0024;
const WM_NCCALCSIZE: UINT = 0x0083;
const WM_NCHITTEST: UINT = 0x0084;
const WM_NCMOUSEMOVE: UINT = 0x00A0;
const WM_KEYDOWN: UINT = 0x0100;
const WM_KEYUP: UINT = 0x0101;
const WM_CHAR: UINT = 0x0102;
const WM_SYSKEYDOWN: UINT = 0x0104;
const WM_SYSKEYUP: UINT = 0x0105;
const WM_MOUSEMOVE: UINT = 0x0200;
const WM_LBUTTONDOWN: UINT = 0x0201;
const WM_LBUTTONUP: UINT = 0x0202;
const WM_RBUTTONDOWN: UINT = 0x0204;
const WM_RBUTTONUP: UINT = 0x0205;
const WM_MBUTTONDOWN: UINT = 0x0207;
const WM_MBUTTONUP: UINT = 0x0208;
const WM_MOUSEWHEEL: UINT = 0x020A;
const WM_MOUSEHWHEEL: UINT = 0x020E;
const WM_DPICHANGED: UINT = 0x02E0;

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

#[link(name = "kernel32")]
unsafe extern "system" {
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
    fn BeginPaint(hWnd: HWND, lpPaint: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hWnd: HWND, lpPaint: *const PAINTSTRUCT) -> BOOL;
    fn GetDC(hWnd: HWND) -> HDC;
    fn ReleaseDC(hWnd: HWND, hDC: HDC) -> i32;
    fn GetClientRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    fn GetWindowRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    fn IsZoomed(hWnd: HWND) -> BOOL;
    fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> BOOL;
    fn MonitorFromWindow(hWnd: HWND, dwFlags: DWORD) -> *mut c_void;
    fn GetMonitorInfoW(hMonitor: *mut c_void, lpmi: *mut MONITORINFO) -> BOOL;
    fn SetWindowTextW(hWnd: HWND, lpString: *const u16) -> BOOL;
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
    fn SetCapture(hWnd: HWND) -> HWND;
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

struct Win32State {
    width: u32,
    height: u32,
    dpi_scale: f32,
    cursor: CursorIcon,
    events: Vec<WindowEvent>,
    backbuffer: Vec<u32>,
    buf_width: u32,
    buf_height: u32,
    high_surrogate: Option<u16>,
    mouse_buttons_down: u8,
    /// Draggable custom titlebar strip `(x0, x1, height)` in client pixels (empty space in tab bar).
    caption_drag: (f32, f32, f32),
}

pub struct Win32Window {
    hwnd: HWND,
    state: Box<Win32State>,
}

impl Win32Window {
    pub fn new(config: WindowConfig) -> Result<Self, String> {
        enable_high_dpi();

        static REGISTER_CLASS: Once = Once::new();
        let class_name = to_wide_null("FerrumBrowserWin32ClassX64");

        unsafe {
            let hinstance = GetModuleHandleW(null());
            REGISTER_CLASS.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
                    style: CS_HREDRAW | CS_VREDRAW | CS_OWNDC,
                    lpfnWndProc: wnd_proc,
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: null_mut(),
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: null_mut(),
                };
                let _ = RegisterClassExW(&wc);
            });

            let init_w = config.width.max(480) as i32;
            let init_h = config.height.max(360) as i32;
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

            let mut state = Box::new(Win32State {
                width,
                height,
                dpi_scale,
                cursor: CursorIcon::Default,
                events: Vec::with_capacity(64),
                backbuffer: Vec::new(),
                buf_width: 0,
                buf_height: 0,
                high_surrogate: None,
                mouse_buttons_down: 0,
                caption_drag: (0.0, (width as f32 - 140.0).max(0.0), 38.0),
            });

            let state_ptr: *mut Win32State = &mut *state;
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

            Ok(Self { hwnd, state })
        }
    }

    pub fn poll_events(&mut self) -> Vec<WindowEvent> {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        std::mem::take(&mut self.state.events)
    }

    pub fn wait_events_timeout(&mut self, timeout_ms: u32) -> Vec<WindowEvent> {
        if self.state.events.is_empty() && timeout_ms > 0 {
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                if PeekMessageW(&mut msg, null_mut(), 0, 0, 0) == 0 {
                    let _ = MsgWaitForMultipleObjects(0, null(), 0, timeout_ms, QS_ALLINPUT);
                }
            }
        }
        self.poll_events()
    }

    pub fn present(&mut self, pixels_bgra: &[u32], width: u32, height: u32) {
        if width == 0 || height == 0 || pixels_bgra.len() < (width as usize * height as usize) {
            return;
        }
        self.state.buf_width = width;
        self.state.buf_height = height;
        let count = (width as usize) * (height as usize);
        self.state.backbuffer.clear();
        self.state.backbuffer.extend_from_slice(&pixels_bgra[..count]);

        unsafe {
            let hdc = GetDC(self.hwnd);
            if !hdc.is_null() {
                blit_buffer(hdc, &self.state.backbuffer, width, height);
                let _ = ReleaseDC(self.hwnd, hdc);
            }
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
            apply_cursor(cursor);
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
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = null_mut();
        }
    }
}

unsafe fn blit_buffer(hdc: HDC, pixels: &[u32], width: u32, height: u32) {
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
        mmi.ptMinTrackSize.x = 480;
        mmi.ptMinTrackSize.y = 360;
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
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let w = ((lparam & 0xFFFF) as u32).max(1);
            let h = (((lparam >> 16) & 0xFFFF) as u32).max(1);
            if w != state.width || h != state.height {
                state.width = w;
                state.height = h;
                state.events.push(WindowEvent::Resized {
                    width: w,
                    height: h,
                    dpi_scale: state.dpi_scale,
                });
            }
            0
        }
        WM_DPICHANGED => {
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
            unsafe {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_null() && !state.backbuffer.is_empty() {
                    blit_buffer(hdc, &state.backbuffer, state.buf_width, state.buf_height);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            state.events.push(WindowEvent::RedrawRequested);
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
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_coords(lparam);
            state.events.push(WindowEvent::MouseMove {
                x,
                y,
                modifiers: current_modifiers(),
            });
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

/// Extracts TrueType outline & metric tables directly from Win32 GDI memory
/// via `GetFontData` and packs them into a standalone `.ttf` byte vector.
/// Never accesses any filesystem paths.
pub fn load_system_font_ttf(family: &str, bold: bool, italic: bool) -> Option<Vec<u8>> {
    // Sorted by 4-byte ASCII tag per OpenType specification
    const REQUIRED_TAGS: [&[u8; 4]; 7] = [
        b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp",
    ];
    const OPTIONAL_TAGS: [&[u8; 4]; 2] = [b"OS/2", b"kern"];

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

        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(9);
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
}
