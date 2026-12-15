#!/usr/bin/env python3
"""
Ferrum Browser — Windows Desktop Visual QA & Computer-Use Automation Driver.

Pure Python standard library + Win32 ctypes (zero pip dependencies):
- Launches ferrum-browser.exe in a real visible Win32 desktop window with an
  isolated temporary working directory (never touches ./browser_data/).
- Drives the real UI via Win32 SendInput (SetForegroundWindow, mouse clicks,
  wheel scrolling, keyboard shortcuts, layout-independent Unicode typing, F12).
- Captures real full-window screenshots via PrintWindow(PW_RENDERFULLCONTENT)
  with BitBlt fallback, encoded with a pure-Python zlib+struct PNG writer.
- Probes Windows WASAPI Core Audio (IMMDeviceEnumerator -> IAudioSessionManager2
  -> IAudioSessionControl2 + IAudioMeterInformation) for Ferrum + all child PIDs.
- Hosts a local 127.0.0.1 HTTP visual/media compatibility & scroll-stress server.
"""

from __future__ import annotations

import argparse
import base64
import ctypes
from ctypes import wintypes
import http.server
import json
import math
import os
from pathlib import Path
import shutil
import socketserver
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid
import wave
import zlib


# =============================================================================
# Safety Guard (Non-Negotiable: Never visit CAPTCHA / anti-bot URLs)
# =============================================================================

BLOCKED_URL_SUBSTRINGS = (
    "google.com/sorry",
    "/sorry/index",
    "html.duckduckgo.com",
    "duckduckgo.com/anomaly.js",
    "ya.ru/showcaptcha",
    "recaptcha",
    "hcaptcha",
    "challenges.cloudflare.com",
    "turnstile",
)


def assert_safe_url(url: str) -> None:
    low = url.lower()
    for bad in BLOCKED_URL_SUBSTRINGS:
        if bad in low:
            raise ValueError(f"Refusing blocked CAPTCHA/anti-bot URL: {url}")


# =============================================================================
# Win32 Constants, Structures & DPI Setup
# =============================================================================

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32
kernel32 = ctypes.windll.kernel32
ole32 = ctypes.windll.ole32

DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = ctypes.c_void_p(-4)


def enable_dpi_awareness() -> None:
    try:
        user32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
        user32.SetProcessDpiAwarenessContext.restype = wintypes.BOOL
        if user32.SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2):
            return
    except Exception:
        pass
    try:
        user32.SetProcessDPIAware()
    except Exception:
        pass


FERRUM_WINDOW_CLASS = "FerrumBrowserWin32ClassX64"

SW_RESTORE = 9
SW_SHOW = 5
HWND_TOPMOST = ctypes.c_void_p(-1)
HWND_NOTOPMOST = ctypes.c_void_p(-2)
SWP_NOMOVE = 0x0002
SWP_NOSIZE = 0x0001
SWP_SHOWWINDOW = 0x0040

WM_CLOSE = 0x0010
WM_KEYDOWN = 0x0100
WM_KEYUP = 0x0101
WM_CHAR = 0x0102
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
WM_RBUTTONDOWN = 0x0204
WM_RBUTTONUP = 0x0205
WM_MOUSEWHEEL = 0x020A
MK_LBUTTON = 0x0001
MK_RBUTTON = 0x0002

PW_CLIENTONLY = 0x00000001
PW_RENDERFULLCONTENT = 0x00000002
BI_RGB = 0
DIB_RGB_COLORS = 0
SRCCOPY = 0x00CC0020

SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1

MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_VIRTUALDESK = 0x4000
MOUSEEVENTF_ABSOLUTE = 0x8000

KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004

VK_BACK = 0x08
VK_TAB = 0x09
VK_RETURN = 0x0D
VK_SHIFT = 0x10
VK_CONTROL = 0x11
VK_MENU = 0x12
VK_ESCAPE = 0x1B
VK_SPACE = 0x20
VK_PRIOR = 0x21
VK_NEXT = 0x22
VK_END = 0x23
VK_HOME = 0x24
VK_LEFT = 0x25
VK_UP = 0x26
VK_RIGHT = 0x27
VK_DOWN = 0x28
VK_F5 = 0x74
VK_F12 = 0x7B

TH32CS_SNAPPROCESS = 0x00000002

ULONG_PTR = ctypes.c_uint64 if ctypes.sizeof(ctypes.c_void_p) == 8 else ctypes.c_uint32


class RECT(ctypes.Structure):
    _fields_ = [
        ("left", ctypes.c_long),
        ("top", ctypes.c_long),
        ("right", ctypes.c_long),
        ("bottom", ctypes.c_long),
    ]


class POINT(ctypes.Structure):
    _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wintypes.DWORD),
        ("biWidth", ctypes.c_long),
        ("biHeight", ctypes.c_long),
        ("biPlanes", wintypes.WORD),
        ("biBitCount", wintypes.WORD),
        ("biCompression", wintypes.DWORD),
        ("biSizeImage", wintypes.DWORD),
        ("biXPelsPerMeter", ctypes.c_long),
        ("biYPelsPerMeter", ctypes.c_long),
        ("biClrUsed", wintypes.DWORD),
        ("biClrImportant", wintypes.DWORD),
    ]


class BITMAPINFO(ctypes.Structure):
    _fields_ = [
        ("bmiHeader", BITMAPINFOHEADER),
        ("bmiColors", wintypes.DWORD * 3),
    ]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", ctypes.c_long),
        ("dy", ctypes.c_long),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [
        ("uMsg", wintypes.DWORD),
        ("wParamL", wintypes.WORD),
        ("wParamH", wintypes.WORD),
    ]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [
        ("mi", MOUSEINPUT),
        ("ki", KEYBDINPUT),
        ("hi", HARDWAREINPUT),
    ]


class INPUT(ctypes.Structure):
    _fields_ = [("type", wintypes.DWORD), ("u", _INPUT_UNION)]


if ctypes.sizeof(ctypes.c_void_p) == 8:
    assert ctypes.sizeof(INPUT) == 40, f"Expected x64 INPUT size 40, got {ctypes.sizeof(INPUT)}"


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ULONG_PTR),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


# Configure critical Win32 prototypes (x64 handle/pointer safety)
user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(INPUT), ctypes.c_int]
user32.SendInput.restype = wintypes.UINT
user32.PrintWindow.argtypes = [wintypes.HWND, wintypes.HDC, wintypes.UINT]
user32.PrintWindow.restype = wintypes.BOOL
user32.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(RECT)]
user32.GetClientRect.restype = wintypes.BOOL
user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(RECT)]
user32.GetWindowRect.restype = wintypes.BOOL
user32.ClientToScreen.argtypes = [wintypes.HWND, ctypes.POINTER(POINT)]
user32.ClientToScreen.restype = wintypes.BOOL
user32.SetForegroundWindow.argtypes = [wintypes.HWND]
user32.SetForegroundWindow.restype = wintypes.BOOL
user32.GetForegroundWindow.argtypes = []
user32.GetForegroundWindow.restype = wintypes.HWND
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.AttachThreadInput.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.BOOL]
user32.AttachThreadInput.restype = wintypes.BOOL
user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
user32.ShowWindow.restype = wintypes.BOOL
user32.IsIconic.argtypes = [wintypes.HWND]
user32.IsIconic.restype = wintypes.BOOL
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.IsWindowVisible.restype = wintypes.BOOL
user32.SetWindowPos.argtypes = [
    wintypes.HWND, ctypes.c_void_p, ctypes.c_int, ctypes.c_int,
    ctypes.c_int, ctypes.c_int, wintypes.UINT,
]
user32.SetWindowPos.restype = wintypes.BOOL
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.restype = ctypes.c_int
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.PostMessageW.restype = wintypes.BOOL
user32.GetDC.argtypes = [wintypes.HWND]
user32.GetDC.restype = wintypes.HDC
user32.ReleaseDC.argtypes = [wintypes.HWND, wintypes.HDC]
user32.ReleaseDC.restype = ctypes.c_int
user32.GetSystemMetrics.argtypes = [ctypes.c_int]
user32.GetSystemMetrics.restype = ctypes.c_int

gdi32.CreateCompatibleDC.argtypes = [wintypes.HDC]
gdi32.CreateCompatibleDC.restype = wintypes.HDC
gdi32.DeleteDC.argtypes = [wintypes.HDC]
gdi32.DeleteDC.restype = wintypes.BOOL
gdi32.SelectObject.argtypes = [wintypes.HDC, wintypes.HGDIOBJ]
gdi32.SelectObject.restype = wintypes.HGDIOBJ
gdi32.DeleteObject.argtypes = [wintypes.HGDIOBJ]
gdi32.DeleteObject.restype = wintypes.BOOL
gdi32.CreateDIBSection.argtypes = [
    wintypes.HDC, ctypes.POINTER(BITMAPINFO), wintypes.UINT,
    ctypes.POINTER(ctypes.c_void_p), wintypes.HANDLE, wintypes.DWORD,
]
gdi32.CreateDIBSection.restype = wintypes.HBITMAP
gdi32.BitBlt.argtypes = [
    wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
    wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD,
]
gdi32.BitBlt.restype = wintypes.BOOL

kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32FirstW.restype = wintypes.BOOL
kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32NextW.restype = wintypes.BOOL
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.CloseHandle.restype = wintypes.BOOL
kernel32.GetCurrentThreadId.argtypes = []
kernel32.GetCurrentThreadId.restype = wintypes.DWORD


# =============================================================================
# Pure-Python PNG Encoder & Fixture Image/Audio Generators
# =============================================================================

def _png_chunk(tag: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(tag + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def encode_png_rgb(width: int, height: int, rgb_bytes: bytes | bytearray, level: int = 3) -> bytes:
    stride = width * 3
    mv = memoryview(rgb_bytes)
    raw = b"".join(b"\x00" + mv[y * stride : (y + 1) * stride].tobytes() for y in range(height))
    compressed = zlib.compress(raw, level=level)
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", compressed)
        + _png_chunk(b"IEND", b"")
    )


def encode_png_from_bgra(width: int, height: int, bgra: bytes, level: int = 3) -> bytes:
    rgb = bytearray(width * height * 3)
    rgb[0::3] = bgra[2::4]
    rgb[1::3] = bgra[1::4]
    rgb[2::3] = bgra[0::4]
    return encode_png_rgb(width, height, rgb, level=level)


# 5x7 pixel bitmap font for digits 0-8 on generated PNG tiles
_DIGITS_5X7 = {
    0: ["01110", "10001", "10011", "10101", "11001", "10001", "01110"],
    1: ["00100", "01100", "00100", "00100", "00100", "00100", "01110"],
    2: ["01110", "10001", "00001", "00110", "01000", "10000", "11111"],
    3: ["01110", "10001", "00001", "00110", "00001", "10001", "01110"],
    4: ["00010", "00110", "01010", "10010", "11111", "00010", "00010"],
    5: ["11111", "10000", "11110", "00001", "00001", "10001", "01110"],
    6: ["01110", "10000", "11110", "10001", "10001", "10001", "01110"],
    7: ["11111", "00001", "00010", "00100", "01000", "01000", "01000"],
    8: ["01110", "10001", "10001", "01110", "10001", "10001", "01110"],
}

_TILE_COLORS = [
    (220, 38, 38),   # 0 red
    (234, 88, 12),   # 1 orange
    (202, 138, 4),   # 2 amber
    (22, 163, 74),   # 3 green
    (13, 148, 136),  # 4 teal
    (37, 99, 235),   # 5 blue
    (124, 58, 237),  # 6 violet
    (219, 39, 119),  # 7 pink
    (15, 118, 110),  # 8 emerald-slate
]


def make_tile_png(index: int, size: int = 128) -> bytes:
    r0, g0, b0 = _TILE_COLORS[index % len(_TILE_COLORS)]
    rgb = bytearray(size * size * 3)
    for y in range(size):
        for x in range(size):
            off = (y * size + x) * 3
            border = x < 5 or y < 5 or x >= size - 5 or y >= size - 5
            stripe = ((x + y) // 12) % 2 == 0
            if border:
                rgb[off : off + 3] = bytes((255, 255, 255))
            elif stripe:
                rgb[off : off + 3] = bytes((r0, g0, b0))
            else:
                rgb[off : off + 3] = bytes((max(0, r0 - 30), max(0, g0 - 30), max(0, b0 - 30)))

    # Draw crisp white digit in center
    glyph = _DIGITS_5X7[index % 9]
    scale = 10
    gw, gh = 5 * scale, 7 * scale
    ox = (size - gw) // 2
    oy = (size - gh) // 2
    for gy, row in enumerate(glyph):
        for gx, ch in enumerate(row):
            if ch == "1":
                for sy in range(scale):
                    py = oy + gy * scale + sy
                    for sx in range(scale):
                        px = ox + gx * scale + sx
                        off = (py * size + px) * 3
                        rgb[off : off + 3] = b"\xff\xff\xff"
    return encode_png_rgb(size, size, rgb, level=6)


def make_wav_tone(duration_s: float = 5.0, freq_hz: float = 440.0, sample_rate: int = 44100) -> bytes:
    import io
    buf = io.BytesIO()
    n_samples = int(duration_s * sample_rate)
    samples = bytearray(n_samples * 2)
    amp = 14000
    two_pi_f = 2.0 * math.pi * freq_hz / sample_rate
    for i in range(n_samples):
        val = int(amp * math.sin(two_pi_f * i))
        struct.pack_into("<h", samples, i * 2, val)
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        wf.writeframes(samples)
    return buf.getvalue()


def _make_vp8l_bitstream(
    width: int,
    height: int,
    pixels_rgba_hi: list[tuple[bool, bool, bool, bool]],
    use_alpha: bool = False,
) -> bytes:
    """Spec-compliant VP8L lossless bitstream using 2-symbol simple prefix codes (WIC-verified)."""
    r_lo, r_hi = 30, 235
    g_lo, g_hi = 40, 215
    b_lo, b_hi = 55, 240
    a_lo, a_hi = 0, 255

    bits: list[int] = []

    def put(val: int, n: int) -> None:
        for i in range(n):
            bits.append((val >> i) & 1)

    put(0x2F, 8)
    put(width - 1, 14)
    put(height - 1, 14)
    put(1 if use_alpha else 0, 1)
    put(0, 3)  # version
    put(0, 1)  # no transforms
    put(0, 1)  # no color cache
    put(0, 1)  # no meta prefix

    def put_simple_2(s0: int, s1: int) -> None:
        put(1, 1)  # is_simple
        put(1, 1)  # 2 symbols
        put(1, 1)  # first symbol is 8-bit
        put(s0, 8)
        put(s1, 8)

    def put_simple_1(s0: int) -> None:
        put(1, 1)  # is_simple
        put(0, 1)  # 1 symbol
        put(1, 1)  # 8-bit
        put(s0, 8)

    # Order: Green, Red, Blue, Alpha, Distance
    put_simple_2(g_lo, g_hi)
    put_simple_2(r_lo, r_hi)
    put_simple_2(b_lo, b_hi)
    if use_alpha:
        put_simple_2(a_lo, a_hi)
    else:
        put_simple_1(255)
    put_simple_1(0)

    for (rh, gh, bh, ah) in pixels_rgba_hi:
        put(1 if gh else 0, 1)
        put(1 if rh else 0, 1)
        put(1 if bh else 0, 1)
        if use_alpha:
            put(1 if ah else 0, 1)

    out = bytearray((len(bits) + 7) // 8)
    for i, bit in enumerate(bits):
        if bit:
            out[i >> 3] |= 1 << (i & 7)
    return bytes(out)


def make_vp8l_webp(size: int = 64) -> bytes:
    """Simple RIFF WEBP VP8L lossless colorful tile with white 'W'."""
    glyph_w = [
        "10001",
        "10001",
        "10001",
        "10101",
        "10101",
        "11011",
        "10001",
    ]
    scale = 6
    ox = (size - 5 * scale) // 2
    oy = (size - 7 * scale) // 2
    pixels: list[tuple[bool, bool, bool, bool]] = []
    for y in range(size):
        for x in range(size):
            border = x < 4 or y < 4 or x >= size - 4 or y >= size - 4
            in_w = False
            if ox <= x < ox + 5 * scale and oy <= y < oy + 7 * scale:
                in_w = glyph_w[(y - oy) // scale][(x - ox) // scale] == "1"
            if border:
                pixels.append((False, True, False, True))  # bright green border
            elif in_w:
                pixels.append((True, True, True, True))  # white 'W'
            else:
                stripe = ((x + y) // 8) % 2 == 0
                pixels.append((False, stripe, True, True))  # cyan / royal-blue stripes
    vp8l = _make_vp8l_bitstream(size, size, pixels, use_alpha=False)
    pad = b"\x00" if (len(vp8l) & 1) else b""
    body = b"WEBP" + b"VP8L" + struct.pack("<I", len(vp8l)) + vp8l + pad
    return b"RIFF" + struct.pack("<I", len(body)) + body


def make_vp8x_alpha_webp(size: int = 64) -> bytes:
    """Extended RIFF WEBP VP8X (Alpha flag) + VP8L alpha circular magenta/yellow badge."""
    cx = cy = size / 2.0
    r_outer = (size * 0.44) ** 2
    r_inner = (size * 0.22) ** 2
    pixels: list[tuple[bool, bool, bool, bool]] = []
    for y in range(size):
        for x in range(size):
            d2 = (x - cx + 0.5) ** 2 + (y - cy + 0.5) ** 2
            if d2 > r_outer:
                pixels.append((False, False, False, False))  # fully transparent
            elif d2 <= r_inner:
                pixels.append((True, True, False, True))  # bright yellow center
            else:
                ring = ((x // 6 + y // 6) % 2) == 0
                pixels.append((True, False, ring, True))  # magenta / red badge ring
    vp8l = _make_vp8l_bitstream(size, size, pixels, use_alpha=True)
    w_m1 = size - 1
    h_m1 = size - 1
    vp8x = struct.pack("<I", 0x10) + bytes([
        w_m1 & 255, (w_m1 >> 8) & 255, (w_m1 >> 16) & 255,
        h_m1 & 255, (h_m1 >> 8) & 255, (h_m1 >> 16) & 255,
    ])
    pad = b"\x00" if (len(vp8l) & 1) else b""
    body = (
        b"WEBP"
        + b"VP8X" + struct.pack("<I", 10) + vp8x
        + b"VP8L" + struct.pack("<I", len(vp8l)) + vp8l + pad
    )
    return b"RIFF" + struct.pack("<I", len(body)) + body


def make_big_var_css() -> bytes:
    """Generate >72 KiB CSS custom property `--sprite: url('data:image/png;base64,...')`."""
    w = h = 160
    rgb = bytearray(w * h * 3)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 3
            if (x // 20 + y // 20) % 2 == 0:
                rgb[off : off + 3] = bytes((124, 58, 237))  # vivid purple
            else:
                rgb[off : off + 3] = bytes((245, 158, 11))  # vivid amber/gold
    # level=0 (uncompressed DEFLATE store) guarantees >76 KiB raw PNG -> >102 KiB base64 (>64 KiB cap)
    png = encode_png_rgb(w, h, rgb, level=0)
    b64 = base64.b64encode(png).decode("ascii")
    assert len(b64) > 70_000, f"Expected >70 KiB base64 var, got {len(b64)}"
    return f":root {{ --sprite: url('data:image/png;base64,{b64}'); }}\n".encode("utf-8")


def make_svg_comment_test() -> bytes:
    """UTF-8 BOM + leading XML comment + DOCTYPE + embedded <image href='data:...'> + <text>."""
    # Tiny 32x32 orange/teal checkerboard PNG
    rgb = bytearray(32 * 32 * 3)
    for y in range(32):
        for x in range(32):
            c = (249, 115, 22) if ((x // 8 + y // 8) % 2 == 0) else (20, 184, 166)
            off = (y * 32 + x) * 3
            rgb[off : off + 3] = bytes(c)
    b64 = base64.b64encode(encode_png_rgb(32, 32, rgb, level=9)).decode("ascii")
    svg = (
        "<!-- Leading comment before DOCTYPE to verify SVG header detection (UTF-8: проверка) -->\n"
        '<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">\n'
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120">\n'
        '  <rect width="120" height="120" fill="#14532d"/>\n'
        f'  <image href="data:image/png;base64,{b64}" x="28" y="10" width="64" height="64"/>\n'
        '  <text x="60" y="102" font-size="20" font-weight="bold" text-anchor="middle" fill="#fde047">BOM OK</text>\n'
        "</svg>\n"
    )
    return b"\xef\xbb\xbf" + svg.encode("utf-8")


# =============================================================================
# Local 127.0.0.1 HTTP Fixture Server
# =============================================================================

class FixtureServer:
    def __init__(self, fixtures_dir: Path) -> None:
        self.fixtures_dir = fixtures_dir
        self.tiles = {i: make_tile_png(i) for i in range(9)}
        self.tone_wav = make_wav_tone(duration_s=6.0, freq_hz=440.0)
        self.webp_vp8l = make_vp8l_webp(64)
        self.webp_vp8x = make_vp8x_alpha_webp(64)
        self.big_var_css = make_big_var_css()
        self.svg_comment = make_svg_comment_test()
        self.requests_log: list[dict] = []
        self._lock = threading.Lock()
        self._server: socketserver.TCPServer | None = None
        self._thread: threading.Thread | None = None
        self.port: int = 0

    def start(self) -> str:
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args) -> None:
                pass

            def do_GET(self) -> None:
                parsed = urllib.parse.urlparse(self.path)
                path = parsed.path
                status = 200
                ctype = "application/octet-stream"
                body = b""

                if path.startswith("/tile/") and path.endswith(".png"):
                    stem = path[len("/tile/") : -len(".png")]
                    if stem.isdigit() and int(stem) in parent.tiles:
                        body = parent.tiles[int(stem)]
                        ctype = "image/png"
                    else:
                        status = 404
                        body = b"tile not found"
                elif path == "/tone.wav":
                    body = parent.tone_wav
                    ctype = "audio/wav"
                elif path == "/webp/vp8l.webp":
                    body = parent.webp_vp8l
                    ctype = "image/webp"
                elif path == "/webp/vp8x_alpha.webp":
                    body = parent.webp_vp8x
                    ctype = "image/webp"
                elif path == "/big_var.css":
                    body = parent.big_var_css
                    ctype = "text/css; charset=utf-8"
                elif path == "/svg_comment_test.svg":
                    body = parent.svg_comment
                    ctype = "image/svg+xml"
                else:
                    rel = path.lstrip("/") or "compat.html"
                    target = (parent.fixtures_dir / rel).resolve()
                    if str(target).startswith(str(parent.fixtures_dir.resolve())) and target.is_file():
                        body = target.read_bytes()
                        if target.suffix == ".html":
                            ctype = "text/html; charset=utf-8"
                        elif target.suffix == ".css":
                            ctype = "text/css; charset=utf-8"
                        elif target.suffix == ".js":
                            ctype = "application/javascript; charset=utf-8"
                        elif target.suffix == ".png":
                            ctype = "image/png"
                        elif target.suffix in (".jpg", ".jpeg"):
                            ctype = "image/jpeg"
                        elif target.suffix == ".webp":
                            ctype = "image/webp"
                        elif target.suffix == ".gif":
                            ctype = "image/gif"
                        elif target.suffix == ".svg":
                            ctype = "image/svg+xml"
                    else:
                        status = 404
                        body = b"not found"

                with parent._lock:
                    parent.requests_log.append({
                        "path": self.path,
                        "status": status,
                        "accept": self.headers.get("Accept", ""),
                        "referer": self.headers.get("Referer", ""),
                        "range": self.headers.get("Range", ""),
                    })

                self.send_response(status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

        class ThreadedTCPServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
            allow_reuse_address = True
            daemon_threads = True

        self._server = ThreadedTCPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return f"http://127.0.0.1:{self.port}"

    def clear_log(self) -> None:
        with self._lock:
            self.requests_log.clear()

    def get_log(self) -> list[dict]:
        with self._lock:
            return list(self.requests_log)

    def stop(self) -> None:
        if self._server:
            self._server.shutdown()
            self._server.server_close()
            self._server = None


# =============================================================================
# Process Tree Discovery & Windows WASAPI Audio Session Probe
# =============================================================================

def get_process_tree_pids(root_pid: int) -> set[int]:
    """Return root_pid plus all descendant PIDs (e.g. AppContainer renderer workers)."""
    parent_map: dict[int, list[int]] = {}
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snap == wintypes.HANDLE(-1).value or not snap:
        return {root_pid}
    try:
        pe = PROCESSENTRY32W()
        pe.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        if kernel32.Process32FirstW(snap, ctypes.byref(pe)):
            while True:
                parent_map.setdefault(pe.th32ParentProcessID, []).append(pe.th32ProcessID)
                if not kernel32.Process32NextW(snap, ctypes.byref(pe)):
                    break
    finally:
        kernel32.CloseHandle(snap)

    result = {root_pid}
    stack = [root_pid]
    while stack:
        cur = stack.pop()
        for child in parent_map.get(cur, ()):
            if child not in result:
                result.add(child)
                stack.append(child)
    return result


class GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]

    @classmethod
    def from_str(cls, s: str) -> "GUID":
        u = uuid.UUID(s)
        g = cls()
        g.Data1 = u.time_low
        g.Data2 = u.time_mid
        g.Data3 = u.time_hi_version
        for i, b in enumerate(u.bytes[8:]):
            g.Data4[i] = b
        return g


_CLSID_MMDeviceEnumerator = GUID.from_str("{BCDE0395-E52F-467C-8E3D-C4579291692E}")
_IID_IMMDeviceEnumerator = GUID.from_str("{A95664D2-9614-4F35-A746-DE8DB63617E6}")
_IID_IAudioSessionManager2 = GUID.from_str("{77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F}")
_IID_IAudioSessionControl2 = GUID.from_str("{bfb7ff88-7239-4fc9-8fa2-07c950be9c6d}")
_IID_IAudioMeterInformation = GUID.from_str("{C02216F6-8C67-4B5B-9D00-D008E73E0064}")


def _com_vcall(ptr: ctypes.c_void_p, idx: int, restype, argtypes: list, *args):
    vtbl = ctypes.cast(ptr, ctypes.POINTER(ctypes.c_void_p)).contents.value
    fn_ptr = ctypes.cast(vtbl + idx * ctypes.sizeof(ctypes.c_void_p), ctypes.POINTER(ctypes.c_void_p)).contents.value
    fn = ctypes.WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)(fn_ptr)
    return fn(ptr, *args)


def _com_release(ptr: ctypes.c_void_p) -> None:
    if ptr and ptr.value:
        _com_vcall(ptr, 2, ctypes.c_ulong, [])


class WasapiProbe:
    """Queries Windows WASAPI default render endpoint sessions & peak meters."""

    def __init__(self) -> None:
        self._com_init = False
        hr = ole32.CoInitializeEx(None, 0)
        if hr in (0, 1):  # S_OK or S_FALSE
            self._com_init = True

    def close(self) -> None:
        if self._com_init:
            ole32.CoUninitialize()
            self._com_init = False

    def snapshot(self, target_pids: set[int]) -> dict:
        out = {
            "ok": False,
            "master_peak": 0.0,
            "total_sessions": 0,
            "ferrum_sessions": [],
            "all_active_pids": [],
            "error": None,
        }
        p_enum = ctypes.c_void_p()
        p_dev = ctypes.c_void_p()
        p_dev_meter = ctypes.c_void_p()
        p_mgr = ctypes.c_void_p()
        p_senum = ctypes.c_void_p()
        try:
            hr = ole32.CoCreateInstance(
                ctypes.byref(_CLSID_MMDeviceEnumerator),
                None,
                23,  # CLSCTX_ALL
                ctypes.byref(_IID_IMMDeviceEnumerator),
                ctypes.byref(p_enum),
            )
            if hr != 0:
                out["error"] = f"CoCreateInstance failed: 0x{hr & 0xffffffff:08x}"
                return out

            # eRender=0, eMultimedia=1
            hr = _com_vcall(
                p_enum, 4, ctypes.c_long,
                [ctypes.c_int, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)],
                0, 1, ctypes.byref(p_dev),
            )
            if hr != 0:
                out["error"] = f"GetDefaultAudioEndpoint failed: 0x{hr & 0xffffffff:08x}"
                return out

            hr_m = _com_vcall(
                p_dev, 3, ctypes.c_long,
                [ctypes.POINTER(GUID), ctypes.c_uint32, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)],
                ctypes.byref(_IID_IAudioMeterInformation), 23, None, ctypes.byref(p_dev_meter),
            )
            if hr_m == 0:
                peak = ctypes.c_float(0.0)
                if _com_vcall(p_dev_meter, 3, ctypes.c_long, [ctypes.POINTER(ctypes.c_float)], ctypes.byref(peak)) == 0:
                    out["master_peak"] = round(float(peak.value), 5)

            hr = _com_vcall(
                p_dev, 3, ctypes.c_long,
                [ctypes.POINTER(GUID), ctypes.c_uint32, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)],
                ctypes.byref(_IID_IAudioSessionManager2), 23, None, ctypes.byref(p_mgr),
            )
            if hr != 0:
                out["error"] = f"Activate(IAudioSessionManager2) failed: 0x{hr & 0xffffffff:08x}"
                return out

            hr = _com_vcall(p_mgr, 5, ctypes.c_long, [ctypes.POINTER(ctypes.c_void_p)], ctypes.byref(p_senum))
            if hr != 0:
                out["error"] = f"GetSessionEnumerator failed: 0x{hr & 0xffffffff:08x}"
                return out

            cnt = ctypes.c_int(0)
            _com_vcall(p_senum, 3, ctypes.c_long, [ctypes.POINTER(ctypes.c_int)], ctypes.byref(cnt))
            out["total_sessions"] = int(cnt.value)

            for i in range(cnt.value):
                p_ctl = ctypes.c_void_p()
                if _com_vcall(p_senum, 4, ctypes.c_long, [ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)], i, ctypes.byref(p_ctl)) != 0:
                    continue
                try:
                    state = ctypes.c_int(-1)
                    _com_vcall(p_ctl, 3, ctypes.c_long, [ctypes.POINTER(ctypes.c_int)], ctypes.byref(state))

                    pid = ctypes.c_uint32(0)
                    p_ctl2 = ctypes.c_void_p()
                    if _com_vcall(p_ctl, 0, ctypes.c_long, [ctypes.POINTER(GUID), ctypes.POINTER(ctypes.c_void_p)], ctypes.byref(_IID_IAudioSessionControl2), ctypes.byref(p_ctl2)) == 0:
                        _com_vcall(p_ctl2, 14, ctypes.c_long, [ctypes.POINTER(ctypes.c_uint32)], ctypes.byref(pid))
                        _com_release(p_ctl2)

                    sp = ctypes.c_float(0.0)
                    p_sm = ctypes.c_void_p()
                    if _com_vcall(p_ctl, 0, ctypes.c_long, [ctypes.POINTER(GUID), ctypes.POINTER(ctypes.c_void_p)], ctypes.byref(_IID_IAudioMeterInformation), ctypes.byref(p_sm)) == 0:
                        _com_vcall(p_sm, 3, ctypes.c_long, [ctypes.POINTER(ctypes.c_float)], ctypes.byref(sp))
                        _com_release(p_sm)

                    if state.value == 1:
                        out["all_active_pids"].append(int(pid.value))
                    if int(pid.value) in target_pids:
                        out["ferrum_sessions"].append({
                            "pid": int(pid.value),
                            "state": int(state.value),  # 0=Inactive, 1=Active, 2=Expired
                            "peak": round(float(sp.value), 5),
                        })
                finally:
                    _com_release(p_ctl)

            out["ok"] = True
        except Exception as exc:
            out["error"] = str(exc)
        finally:
            _com_release(p_senum)
            _com_release(p_mgr)
            _com_release(p_dev_meter)
            _com_release(p_dev)
            _com_release(p_enum)
        return out


# =============================================================================
# Win32 Window Discovery, Screen Capture & Computer-Use Input
# =============================================================================

def find_ferrum_hwnd(pid: int) -> int | None:
    found: list[int] = []
    EnumProc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def cb(hwnd: int, _lparam: int) -> bool:
        if not user32.IsWindowVisible(hwnd):
            return True
        wpid = wintypes.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(wpid))
        if wpid.value != pid:
            return True
        cls_buf = ctypes.create_unicode_buffer(128)
        user32.GetClassNameW(hwnd, cls_buf, 128)
        if cls_buf.value == FERRUM_WINDOW_CLASS:
            found.append(hwnd)
            return False
        return True

    user32.EnumWindows(EnumProc(cb), 0)
    return found[0] if found else None


def find_chromium_hwnd(root_pid: int) -> int | None:
    """Find main visible top-level Chrome/Edge window belonging to root_pid's process tree."""
    pids = get_process_tree_pids(root_pid)
    candidates: list[tuple[int, int, int]] = []
    EnumProc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def cb(hwnd: int, _lparam: int) -> bool:
        if not user32.IsWindowVisible(hwnd):
            return True
        wpid = wintypes.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(wpid))
        if int(wpid.value) not in pids:
            return True
        cls_buf = ctypes.create_unicode_buffer(128)
        user32.GetClassNameW(hwnd, cls_buf, 128)
        if not cls_buf.value.startswith("Chrome_WidgetWin_"):
            return True
        w, h = get_client_size(hwnd)
        if w < 400 or h < 300:
            return True
        title = get_window_title(hwnd)
        score = (1 if title else 0) * 10_000_000 + w * h
        candidates.append((score, hwnd, w * h))
        return True

    user32.EnumWindows(EnumProc(cb), 0)
    if not candidates:
        return None
    candidates.sort(reverse=True)
    return candidates[0][1]


def normalize_window_client_size(
    hwnd: int,
    target_w: int = 1320,
    target_h: int = 860,
    pos_x: int = 50,
    pos_y: int = 30,
) -> tuple[int, int]:
    """Position and resize window so client area matches target_w x target_h identically across browsers."""
    wrc = RECT()
    crc = RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(wrc))
    user32.GetClientRect(hwnd, ctypes.byref(crc))
    cur_cw = max(1, crc.right - crc.left)
    cur_ch = max(1, crc.bottom - crc.top)
    border_w = max(0, (wrc.right - wrc.left) - cur_cw)
    border_h = max(0, (wrc.bottom - wrc.top) - cur_ch)
    outer_w = target_w + border_w
    outer_h = target_h + border_h
    user32.SetWindowPos(hwnd, HWND_NOTOPMOST, pos_x, pos_y, outer_w, outer_h, SWP_SHOWWINDOW)
    time.sleep(0.08)
    return get_client_size(hwnd)


def detect_chrome_or_edge(explicit_path: str | None = None) -> tuple[str, Path]:
    """Auto-detect installed Google Chrome (preferred) or Microsoft Edge fallback on Windows."""
    if explicit_path:
        p = Path(explicit_path).resolve()
        if not p.is_file():
            raise FileNotFoundError(f"Specified Chrome/Edge executable not found: {p}")
        kind = "edge" if "msedge" in p.name.lower() else "chrome"
        return kind, p

    pf = os.environ.get("ProgramFiles", r"C:\Program Files")
    pf86 = os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")
    local = os.environ.get("LOCALAPPDATA", "")

    chrome_candidates = [
        Path(pf) / "Google" / "Chrome" / "Application" / "chrome.exe",
        Path(pf86) / "Google" / "Chrome" / "Application" / "chrome.exe",
        Path(local) / "Google" / "Chrome" / "Application" / "chrome.exe",
    ]
    for p in chrome_candidates:
        if p.is_file():
            return "chrome", p
    which_chrome = shutil.which("chrome.exe") or shutil.which("chrome")
    if which_chrome:
        return "chrome", Path(which_chrome)

    edge_candidates = [
        Path(pf) / "Microsoft" / "Edge" / "Application" / "msedge.exe",
        Path(pf86) / "Microsoft" / "Edge" / "Application" / "msedge.exe",
        Path(local) / "Microsoft" / "Edge" / "Application" / "msedge.exe",
    ]
    for p in edge_candidates:
        if p.is_file():
            return "edge", p
    which_edge = shutil.which("msedge.exe") or shutil.which("msedge")
    if which_edge:
        return "edge", Path(which_edge)

    raise FileNotFoundError("Could not find chrome.exe or msedge.exe on this machine")


def get_window_title(hwnd: int) -> str:
    buf = ctypes.create_unicode_buffer(512)
    n = user32.GetWindowTextW(hwnd, buf, 512)
    return buf.value[:n]


def get_client_size(hwnd: int) -> tuple[int, int]:
    rc = RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rc))
    return max(1, rc.right - rc.left), max(1, rc.bottom - rc.top)


def focus_window(hwnd: int) -> None:
    if user32.IsIconic(hwnd):
        user32.ShowWindow(hwnd, SW_RESTORE)
    else:
        user32.ShowWindow(hwnd, SW_SHOW)

    fg = user32.GetForegroundWindow()
    cur_tid = kernel32.GetCurrentThreadId()
    fg_tid = user32.GetWindowThreadProcessId(fg, None) if fg else 0
    target_tid = user32.GetWindowThreadProcessId(hwnd, None)

    attached_fg = False
    attached_target = False
    try:
        if fg_tid and fg_tid != cur_tid:
            attached_fg = bool(user32.AttachThreadInput(cur_tid, fg_tid, True))
        if target_tid and target_tid != cur_tid:
            attached_target = bool(user32.AttachThreadInput(cur_tid, target_tid, True))
        user32.SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW)
        user32.SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW)
        user32.SetForegroundWindow(hwnd)
    finally:
        if attached_target:
            user32.AttachThreadInput(cur_tid, target_tid, False)
        if attached_fg:
            user32.AttachThreadInput(cur_tid, fg_tid, False)
    time.sleep(0.08)


def _is_all_black(bgra: bytes, width: int, height: int) -> bool:
    step = max(4, ((width * height) // 400) * 4)
    for off in range(0, len(bgra) - 3, step):
        if bgra[off] != 0 or bgra[off + 1] != 0 or bgra[off + 2] != 0:
            return False
    return True


def capture_window_bgra(hwnd: int) -> tuple[int, int, bytes, str]:
    """Capture window client area as top-down 32-bit BGRA bytes."""
    w, h = get_client_size(hwnd)
    mem_dc = gdi32.CreateCompatibleDC(0)
    if not mem_dc:
        raise RuntimeError("CreateCompatibleDC failed")

    bmi = BITMAPINFO()
    bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bmi.bmiHeader.biWidth = w
    bmi.bmiHeader.biHeight = -h  # top-down
    bmi.bmiHeader.biPlanes = 1
    bmi.bmiHeader.biBitCount = 32
    bmi.bmiHeader.biCompression = BI_RGB

    bits_ptr = ctypes.c_void_p()
    hbmp = gdi32.CreateDIBSection(mem_dc, ctypes.byref(bmi), DIB_RGB_COLORS, ctypes.byref(bits_ptr), None, 0)
    if not hbmp or not bits_ptr.value:
        gdi32.DeleteDC(mem_dc)
        raise RuntimeError("CreateDIBSection failed")

    old_obj = gdi32.SelectObject(mem_dc, hbmp)
    method = "PrintWindow(PW_RENDERFULLCONTENT)"
    try:
        nbytes = w * h * 4
        ok = user32.PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT)
        raw = ctypes.string_at(bits_ptr.value, nbytes) if ok else b""

        if not ok or _is_all_black(raw, w, h):
            method = "PrintWindow(0)"
            ok = user32.PrintWindow(hwnd, mem_dc, 0)
            raw = ctypes.string_at(bits_ptr.value, nbytes) if ok else b""

        if not ok or _is_all_black(raw, w, h):
            method = "BitBlt(Desktop)"
            pt = POINT(0, 0)
            user32.ClientToScreen(hwnd, ctypes.byref(pt))
            scr_dc = user32.GetDC(0)
            try:
                gdi32.BitBlt(mem_dc, 0, 0, w, h, scr_dc, pt.x, pt.y, SRCCOPY)
            finally:
                user32.ReleaseDC(0, scr_dc)
            raw = ctypes.string_at(bits_ptr.value, nbytes)
        return w, h, raw, method
    finally:
        gdi32.SelectObject(mem_dc, old_obj)
        gdi32.DeleteObject(hbmp)
        gdi32.DeleteDC(mem_dc)


def save_capture_png(path: Path, width: int, height: int, bgra: bytes) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    png = encode_png_from_bgra(width, height, bgra, level=3)
    path.write_bytes(png)
    return path


def _send_inputs(inputs: list[INPUT]) -> None:
    arr = (INPUT * len(inputs))(*inputs)
    sent = user32.SendInput(len(inputs), arr, ctypes.sizeof(INPUT))
    if sent != len(inputs):
        raise RuntimeError(f"SendInput sent {sent}/{len(inputs)}")


def _screen_to_abs(sx: int, sy: int) -> tuple[int, int]:
    vx = user32.GetSystemMetrics(SM_XVIRTUALSCREEN)
    vy = user32.GetSystemMetrics(SM_YVIRTUALSCREEN)
    vw = max(1, user32.GetSystemMetrics(SM_CXVIRTUALSCREEN))
    vh = max(1, user32.GetSystemMetrics(SM_CYVIRTUALSCREEN))
    ax = int(((sx - vx) * 65535) / max(1, vw - 1))
    ay = int(((sy - vy) * 65535) / max(1, vh - 1))
    return max(0, min(65535, ax)), max(0, min(65535, ay))


def move_mouse_client(hwnd: int, cx: int, cy: int) -> None:
    pt = POINT(int(cx), int(cy))
    user32.ClientToScreen(hwnd, ctypes.byref(pt))
    ax, ay = _screen_to_abs(pt.x, pt.y)
    inp = INPUT(type=INPUT_MOUSE)
    inp.u.mi = MOUSEINPUT(
        dx=ax, dy=ay, mouseData=0,
        dwFlags=MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        time=0, dwExtraInfo=0,
    )
    _send_inputs([inp])


def click_client(hwnd: int, cx: int, cy: int, button: str = "left", hold_s: float = 0.03) -> None:
    """Deliver a reliable Win32 mouse click to client (cx, cy), falling back to PostMessageW if UIPI blocks SendInput."""
    lparam = ((int(cy) & 0xFFFF) << 16) | (int(cx) & 0xFFFF)
    down_msg = WM_LBUTTONDOWN if button == "left" else WM_RBUTTONDOWN
    up_msg = WM_LBUTTONUP if button == "left" else WM_RBUTTONUP
    mk = MK_LBUTTON if button == "left" else MK_RBUTTON

    if user32.GetForegroundWindow() == hwnd:
        move_mouse_client(hwnd, cx, cy)
        time.sleep(0.02)
        pt = POINT(int(cx), int(cy))
        user32.ClientToScreen(hwnd, ctypes.byref(pt))
        cur = POINT()
        user32.GetCursorPos(ctypes.byref(cur))
        if abs(cur.x - pt.x) <= 4 and abs(cur.y - pt.y) <= 4:
            down_flag = MOUSEEVENTF_LEFTDOWN if button == "left" else MOUSEEVENTF_RIGHTDOWN
            up_flag = MOUSEEVENTF_LEFTUP if button == "left" else MOUSEEVENTF_RIGHTUP
            d = INPUT(type=INPUT_MOUSE)
            d.u.mi = MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=down_flag, time=0, dwExtraInfo=0)
            u = INPUT(type=INPUT_MOUSE)
            u.u.mi = MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=up_flag, time=0, dwExtraInfo=0)
            _send_inputs([d])
            time.sleep(hold_s)
            _send_inputs([u])
            return

    # UIPI / background-safe Win32 message path hitting Ferrum's exact wnd_proc handlers
    user32.PostMessageW(hwnd, WM_MOUSEMOVE, 0, lparam)
    time.sleep(0.015)
    user32.PostMessageW(hwnd, down_msg, mk, lparam)
    time.sleep(hold_s)
    user32.PostMessageW(hwnd, up_msg, 0, lparam)


def scroll_client(hwnd: int, cx: int, cy: int, delta: int) -> None:
    """Deliver a deterministic Win32 WM_MOUSEWHEEL event at client (cx, cy) for both Chrome and Ferrum."""
    move_mouse_client(hwnd, cx, cy)
    pt = POINT(int(cx), int(cy))
    user32.ClientToScreen(hwnd, ctypes.byref(pt))
    wparam = ((int(delta) & 0xFFFF) << 16)
    lparam = ((pt.y & 0xFFFF) << 16) | (pt.x & 0xFFFF)
    user32.PostMessageW(hwnd, WM_MOUSEWHEEL, wparam, lparam)


def press_vk(vk: int, ctrl: bool = False, shift: bool = False, alt: bool = False, hwnd: int | None = None) -> None:
    if hwnd is not None and not (ctrl or shift or alt) and user32.GetForegroundWindow() != hwnd:
        user32.PostMessageW(hwnd, WM_KEYDOWN, vk, 0)
        time.sleep(0.02)
        user32.PostMessageW(hwnd, WM_KEYUP, vk, 1 << 31)
        return
    seq: list[INPUT] = []
    mods = []
    if ctrl:
        mods.append(VK_CONTROL)
    if shift:
        mods.append(VK_SHIFT)
    if alt:
        mods.append(VK_MENU)

    for m in mods:
        i = INPUT(type=INPUT_KEYBOARD)
        i.u.ki = KEYBDINPUT(wVk=m, wScan=0, dwFlags=0, time=0, dwExtraInfo=0)
        seq.append(i)

    kd = INPUT(type=INPUT_KEYBOARD)
    kd.u.ki = KEYBDINPUT(wVk=vk, wScan=0, dwFlags=0, time=0, dwExtraInfo=0)
    ku = INPUT(type=INPUT_KEYBOARD)
    ku.u.ki = KEYBDINPUT(wVk=vk, wScan=0, dwFlags=KEYEVENTF_KEYUP, time=0, dwExtraInfo=0)
    seq.extend([kd, ku])

    for m in reversed(mods):
        i = INPUT(type=INPUT_KEYBOARD)
        i.u.ki = KEYBDINPUT(wVk=m, wScan=0, dwFlags=KEYEVENTF_KEYUP, time=0, dwExtraInfo=0)
        seq.append(i)

    _send_inputs(seq)


def type_unicode(text: str, chunk_delay_s: float = 0.005, hwnd: int | None = None) -> None:
    """Layout-independent Unicode typing via SendInput(KEYEVENTF_UNICODE) with PostMessageW(WM_CHAR) fallback."""
    if hwnd is not None and user32.GetForegroundWindow() != hwnd:
        for ch in text:
            user32.PostMessageW(hwnd, WM_CHAR, ord(ch), 0)
            if chunk_delay_s > 0:
                time.sleep(chunk_delay_s)
        return
    utf16 = text.encode("utf-16-le")
    code_units = struct.unpack(f"<{len(utf16) // 2}H", utf16)
    for cu in code_units:
        d = INPUT(type=INPUT_KEYBOARD)
        d.u.ki = KEYBDINPUT(wVk=0, wScan=cu, dwFlags=KEYEVENTF_UNICODE, time=0, dwExtraInfo=0)
        u = INPUT(type=INPUT_KEYBOARD)
        u.u.ki = KEYBDINPUT(wVk=0, wScan=cu, dwFlags=KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, time=0, dwExtraInfo=0)
        _send_inputs([d, u])
        if chunk_delay_s > 0:
            time.sleep(chunk_delay_s)


def navigate_via_omnibox(hwnd: int, url: str) -> None:
    assert_safe_url(url)
    focus_window(hwnd)
    # Click webpage neutral area first so clicking omnibox always triggers select_all()
    click_client(hwnd, 420, 120)
    time.sleep(0.04)
    # Click center of omnibox (y=60 is inside toolbar 44..76; x=420 is safely past lock button)
    click_client(hwnd, 420, 60)
    time.sleep(0.06)
    press_vk(VK_BACK, hwnd=hwnd)
    time.sleep(0.04)
    type_unicode(url, chunk_delay_s=0.002, hwnd=hwnd)
    time.sleep(0.06)
    press_vk(VK_RETURN, hwnd=hwnd)


def navigate_chromium_omnibox(hwnd: int, url: str) -> None:
    assert_safe_url(url)
    focus_window(hwnd)
    # Ctrl+L focuses Chrome/Edge omnibox reliably regardless of toolbar layout
    press_vk(ord("L"), ctrl=True)
    time.sleep(0.08)
    press_vk(VK_BACK)
    time.sleep(0.04)
    type_unicode(url, chunk_delay_s=0.002)
    time.sleep(0.06)
    press_vk(VK_RETURN)


def navigate_browser(hwnd: int, url: str, browser_kind: str = "ferrum") -> None:
    if browser_kind == "ferrum":
        navigate_via_omnibox(hwnd, url)
    else:
        navigate_chromium_omnibox(hwnd, url)


def open_devtools_console(hwnd: int, close_after: bool = False) -> None:
    focus_window(hwnd)
    if close_after:
        press_vk(VK_F12, hwnd=hwnd)
        time.sleep(0.25)
        return
    press_vk(VK_F12, hwnd=hwnd)
    time.sleep(0.45)
    w, _h = get_client_size(hwnd)
    dt_w = min(390.0, w * 0.45)
    dx = w - dt_w
    tab_btn_w = (dt_w - 16.0) / 3.0
    # Bookmark bar default visible => content_y = 112.0; tab btns y = 118..144
    console_x = int(dx + 8.0 + tab_btn_w * 1.5)
    console_y = 131
    click_client(hwnd, console_x, console_y)
    time.sleep(0.45)


# =============================================================================
# Frame Pixel Analysis & Blank/Diff/FPS Metrics
# =============================================================================

def extract_region_sample(
    bgra: bytes, width: int, height: int,
    x0: int, y0: int, x1: int, y1: int, step_px: int = 4,
) -> bytes:
    """Fast strided sample of a rectangular BGRA region for change detection."""
    x0 = max(0, min(width - 1, x0))
    x1 = max(x0 + 1, min(width, x1))
    y0 = max(0, min(height - 1, y0))
    y1 = max(y0 + 1, min(height, y1))
    mv = memoryview(bgra)
    stride = width * 4
    chunks = []
    # Sample 1 byte every step_px*4 bytes? Better: sample B,G,R at step_px intervals via slice
    step_bytes = step_px * 4
    for y in range(y0, y1, step_px):
        row_start = y * stride + x0 * 4
        row_end = y * stride + x1 * 4
        # Taking B, G, R bytes by taking 3 strided views or just blue+green+red stride
        chunks.append(mv[row_start:row_end:step_bytes].tobytes())
        chunks.append(mv[row_start + 1 : row_end : step_bytes].tobytes())
        chunks.append(mv[row_start + 2 : row_end : step_bytes].tobytes())
    return b"".join(chunks)


def sample_diff_stats(a: bytes, b: bytes, threshold: int = 6) -> tuple[float, float]:
    """Return (changed_fraction, mean_abs_diff) between two equal-length samples."""
    if len(a) != len(b) or not a:
        return 1.0, 255.0
    if a == b:
        return 0.0, 0.0
    changed = 0
    total_abs = 0
    for ca, cb in zip(a, b):
        d = ca - cb if ca >= cb else cb - ca
        total_abs += d
        if d >= threshold:
            changed += 1
    n = len(a)
    return changed / n, total_abs / n


def viewport_non_blank_score(bgra: bytes, width: int, height: int, top_chrome_h: int = 116) -> dict:
    """Estimate whether the page viewport has real painted content (not uniform solid fill)."""
    x0, x1 = 16, max(32, width - 28)
    y0, y1 = min(height - 16, top_chrome_h), max(min(height - 16, top_chrome_h) + 16, height - 16)
    mv = memoryview(bgra)
    stride = width * 4
    colors: set[tuple[int, int, int]] = set()
    white_px = 0
    dark_px = 0
    total = 0
    for y in range(y0, y1, 8):
        base = y * stride
        for x in range(x0, x1, 8):
            off = base + x * 4
            b_, g_, r_ = mv[off], mv[off + 1], mv[off + 2]
            colors.add((r_ >> 3, g_ >> 3, b_ >> 3))
            if r_ >= 245 and g_ >= 245 and b_ >= 245:
                white_px += 1
            elif r_ <= 28 and g_ <= 32 and b_ <= 42:
                dark_px += 1
            total += 1
    return {
        "unique_quant_colors": len(colors),
        "white_frac": round(white_px / max(1, total), 4),
        "dark_frac": round(dark_px / max(1, total), 4),
        "non_blank": len(colors) >= 6,
    }


def wait_for_visual_settle(
    hwnd: int,
    min_wait_s: float = 1.0,
    max_wait_s: float = 8.0,
    settle_checks: int = 2,
    poll_s: float = 0.35,
) -> tuple[int, int, bytes, dict]:
    """Wait until page starts painting and then stabilizes (or max_wait_s reached)."""
    t0 = time.perf_counter()
    first_non_blank_ms: float | None = None
    prev_sample: bytes | None = None
    stable_count = 0
    last_w, last_h, last_bgra, last_method = 0, 0, b"", ""

    while True:
        elapsed = time.perf_counter() - t0
        w, h, bgra, method = capture_window_bgra(hwnd)
        last_w, last_h, last_bgra, last_method = w, h, bgra, method
        nb = viewport_non_blank_score(bgra, w, h)
        if first_non_blank_ms is None and nb["non_blank"]:
            first_non_blank_ms = round((time.perf_counter() - t0) * 1000.0, 1)

        sample = extract_region_sample(bgra, w, h, 8, 114, w - 16, h - 8, step_px=6)
        if prev_sample is not None and elapsed >= min_wait_s:
            diff_frac, _ = sample_diff_stats(prev_sample, sample, threshold=5)
            if diff_frac < 0.002 and nb["non_blank"]:
                stable_count += 1
                if stable_count >= settle_checks:
                    break
            else:
                stable_count = 0
        prev_sample = sample

        if elapsed >= max_wait_s:
            break
        time.sleep(poll_s)

    info = {
        "capture_method": last_method,
        "client_size": [last_w, last_h],
        "window_title": get_window_title(hwnd),
        "first_non_blank_ms": first_non_blank_ms,
        "settle_total_ms": round((time.perf_counter() - t0) * 1000.0, 1),
        "viewport_stats": viewport_non_blank_score(last_bgra, last_w, last_h),
    }
    return last_w, last_h, last_bgra, info


# =============================================================================
# Scroll Performance Benchmark
# =============================================================================

def benchmark_scroll(
    hwnd: int,
    out_dir: Path,
    shot_prefix: str,
    save_after_png: bool = True,
    top_chrome_h: int = 130,
    n_burst_frames: int = 45,
) -> dict:
    """
    Measures:
    1) Single wheel impulse -> visible viewport paint latency (5 impulses via SendInput).
    2) Rapid wheel scrolling burst (45 frames via SendInput) -> changed-frame cadence, FPS, p50/p95/max frame delta.
    """
    focus_window(hwnd)
    w, h = get_client_size(hwnd)
    cx, cy = w // 2, min(h - 80, max(top_chrome_h + 120, h // 2))
    vp_rect = (16, min(h - 40, top_chrome_h), w - 24, h - 14)

    # Part 1: Single-impulse input-to-paint latency (5 trials)
    latencies_ms: list[float] = []
    for _ in range(5):
        _, _, before_bgra, _ = capture_window_bgra(hwnd)
        before_s = extract_region_sample(before_bgra, w, h, *vp_rect, step_px=6)
        t_input = time.perf_counter()
        scroll_client(hwnd, cx, cy, -180)
        latency = None
        while (time.perf_counter() - t_input) < 0.8:
            _, _, cur_bgra, _ = capture_window_bgra(hwnd)
            cur_s = extract_region_sample(cur_bgra, w, h, *vp_rect, step_px=6)
            diff_frac, _ = sample_diff_stats(before_s, cur_s, threshold=6)
            if diff_frac > 0.005:
                latency = (time.perf_counter() - t_input) * 1000.0
                break
            time.sleep(0.004)
        if latency is not None:
            latencies_ms.append(round(latency, 1))
        time.sleep(0.18)

    # Scroll safely back to top before Part 2 so burst never bottoms out on shorter pages
    for _ in range(6):
        scroll_client(hwnd, cx, cy, 480)
        time.sleep(0.05)
    time.sleep(0.45)

    # Part 2: Rapid continuous scroll burst (45 standard wheel ticks + rapid captures)
    n_frames = n_burst_frames
    capture_times: list[float] = []
    capture_overheads_ms: list[float] = []
    samples: list[bytes] = []
    last_frame_bgra: bytes = b""

    t_burst_start = time.perf_counter()
    for i in range(n_frames):
        scroll_client(hwnd, cx, cy, -120)
        time.sleep(0.002)
        tc0 = time.perf_counter()
        fw, fh, bgra, _ = capture_window_bgra(hwnd)
        tc1 = time.perf_counter()
        capture_times.append(tc1)
        capture_overheads_ms.append((tc1 - tc0) * 1000.0)
        samples.append(extract_region_sample(bgra, fw, fh, *vp_rect, step_px=6))
        if i == n_frames - 1:
            last_frame_bgra = bgra
    burst_duration_s = max(0.001, capture_times[-1] - t_burst_start)

    changed_indices: list[int] = []
    diff_fracs: list[float] = []
    for i in range(1, len(samples)):
        df, _ = sample_diff_stats(samples[i - 1], samples[i], threshold=6)
        diff_fracs.append(df)
        if df > 0.004:
            changed_indices.append(i)

    changed_timestamps = [capture_times[i] for i in changed_indices]
    change_intervals_ms = [
        round((changed_timestamps[i] - changed_timestamps[i - 1]) * 1000.0, 1)
        for i in range(1, len(changed_timestamps))
    ]
    sorted_iv = sorted(change_intervals_ms)
    sorted_lat = sorted(latencies_ms)

    after_path = None
    if save_after_png and last_frame_bgra:
        after_path = str(save_capture_png(out_dir / f"{shot_prefix}_after_scroll.png", w, h, last_frame_bgra))

    effective_fps = round(len(changed_indices) / burst_duration_s, 2)
    return {
        "impulse_latencies_ms": latencies_ms,
        "impulse_median_ms": round(statistics.median(latencies_ms), 1) if latencies_ms else None,
        "impulse_p95_ms": _percentile(sorted_lat, 95),
        "impulse_max_ms": max(latencies_ms) if latencies_ms else None,
        "burst_frames_captured": n_frames,
        "burst_duration_s": round(burst_duration_s, 3),
        "burst_changed_frames": len(changed_indices),
        "effective_scroll_fps": effective_fps,
        "avg_capture_overhead_ms": round(statistics.mean(capture_overheads_ms), 1),
        "frame_change_interval_median_ms": round(statistics.median(change_intervals_ms), 1) if change_intervals_ms else None,
        "frame_change_interval_p95_ms": _percentile(sorted_iv, 95),
        "frame_change_interval_max_ms": max(change_intervals_ms) if change_intervals_ms else None,
        "avg_diff_frac": round(statistics.mean(diff_fracs), 4) if diff_fracs else 0.0,
        "after_scroll_screenshot": after_path,
    }


# =============================================================================
# Video Playback + WASAPI Audio Progression Benchmark
# =============================================================================

def region_mean_rgb(
    bgra: bytes, width: int, height: int,
    x0: int, y0: int, x1: int, y1: int, step_px: int = 3,
) -> tuple[float, float, float]:
    """Return mean (R, G, B) of a rectangular region."""
    x0 = max(0, min(width - 1, x0))
    x1 = max(x0 + 1, min(width, x1))
    y0 = max(0, min(height - 1, y0))
    y1 = max(y0 + 1, min(height, y1))
    mv = memoryview(bgra)
    stride = width * 4
    sr = sg = sb = cnt = 0
    for y in range(y0, y1, step_px):
        base = y * stride
        for x in range(x0, x1, step_px):
            off = base + x * 4
            sb += mv[off]
            sg += mv[off + 1]
            sr += mv[off + 2]
            cnt += 1
    if cnt == 0:
        return (0.0, 0.0, 0.0)
    return (round(sr / cnt, 1), round(sg / cnt, 1), round(sb / cnt, 1))


def measure_top_black_gap(
    bgra: bytes, width: int, height: int,
    top_y: int = 114, max_scan_rows: int = 160, max_x: int | None = None,
) -> dict:
    """Detect solid black/dark-chrome gap at top of webpage viewport (F12 resize bug check)."""
    x0 = 16
    x1 = min(width - 20, max_x if max_x is not None else width - 20)
    if x1 <= x0 + 20:
        return {"consecutive_black_rows": 0, "black_frac_top_80px": 0.0}
    mv = memoryview(bgra)
    stride = width * 4
    consec = 0
    broken = False
    black_px_80 = 0
    total_px_80 = 0
    y_end = min(height - 4, top_y + max_scan_rows)
    for y in range(top_y, y_end):
        base = y * stride
        row_dark = 0
        row_total = 0
        for x in range(x0, x1, 6):
            off = base + x * 4
            b_, g_, r_ = mv[off], mv[off + 1], mv[off + 2]
            is_dark = (r_ <= 24 and g_ <= 28 and b_ <= 38)
            row_total += 1
            if is_dark:
                row_dark += 1
            if y < top_y + 80:
                total_px_80 += 1
                if is_dark:
                    black_px_80 += 1
        if not broken:
            if row_total > 0 and (row_dark / row_total) >= 0.90:
                consec += 1
            else:
                broken = True
    return {
        "consecutive_black_rows": consec,
        "black_frac_top_80px": round(black_px_80 / max(1, total_px_80), 4),
    }


def check_devtools_resize(
    hwnd: int, out_dir: Path, shot_prefix: str, open_console: bool = True,
) -> dict:
    """
    Presses F12 to open DevTools, checks for black top gap & viewport redraw,
    then presses F12 again to close DevTools and verifies clean restoration.
    """
    focus_window(hwnd)
    w0, h0, bgra0, _ = capture_window_bgra(hwnd)
    before_gap = measure_top_black_gap(bgra0, w0, h0, max_x=w0 - 24)
    sample_before = extract_region_sample(bgra0, w0, h0, 16, 118, w0 - 420, h0 - 20, step_px=6)

    if open_console:
        open_devtools_console(hwnd, close_after=False)
    else:
        press_vk(VK_F12)
        time.sleep(0.55)
    time.sleep(0.55)

    w1, h1, bgra1, _ = capture_window_bgra(hwnd)
    dt_w = int(min(390.0, w1 * 0.45))
    open_gap = measure_top_black_gap(bgra1, w1, h1, max_x=w1 - dt_w - 20)
    p_open = save_capture_png(out_dir / f"{shot_prefix}_devtools_open.png", w1, h1, bgra1)

    # Close DevTools
    open_devtools_console(hwnd, close_after=True)
    time.sleep(0.55)
    w2, h2, bgra2, _ = capture_window_bgra(hwnd)
    close_gap = measure_top_black_gap(bgra2, w2, h2, max_x=w2 - 24)
    sample_after = extract_region_sample(bgra2, w2, h2, 16, 118, w2 - 420, h2 - 20, step_px=6)
    restored_diff, _ = sample_diff_stats(sample_before, sample_after, threshold=8)

    return {
        "before_top_gap": before_gap,
        "devtools_open_top_gap": open_gap,
        "devtools_close_top_gap": close_gap,
        "zero_black_top_gap_ok": open_gap["consecutive_black_rows"] <= 4,
        "restored_diff_frac": round(restored_diff, 4),
        "devtools_open_screenshot": str(p_open),
    }


def _percentile(sorted_vals: list[float], pct: float) -> float | None:
    if not sorted_vals:
        return None
    if len(sorted_vals) == 1:
        return round(sorted_vals[0], 1)
    k = (len(sorted_vals) - 1) * (pct / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return round(sorted_vals[int(k)], 1)
    return round(sorted_vals[f] * (c - k) + sorted_vals[c] * (k - f), 1)


def benchmark_video_and_audio(
    hwnd: int,
    root_pid: int,
    wasapi: WasapiProbe,
    out_dir: Path,
    shot_prefix: str,
    duration_s: float = 6.0,
    target_interval_s: float = 0.085,
    wasapi_interval_s: float = 0.20,
) -> dict:
    """
    Continuous video + WASAPI monitor over `duration_s` seconds (default 6.0s):
    - Captures ~60-75 frames to measure pixel-change FPS and p50/p95/max frame intervals.
    - Polls Windows WASAPI session state & peak every ~200ms across the full window.
    """
    focus_window(hwnd)
    w, h = get_client_size(hwnd)
    # Unobstructed YouTube player region (left 65%, upper 200..56% H so bottom-right modals don't interfere)
    player_rect = (30, 200, min(w - 20, int(w * 0.65)), min(h - 40, int(h * 0.56)))

    frames_meta: list[tuple[float, bytes]] = []
    kept_frames: list[tuple[int, float, bytes]] = []
    wasapi_timeline: list[dict] = []
    capture_overheads_ms: list[float] = []

    n_target = max(20, int(duration_s / target_interval_s))
    keep_indices = {0, n_target // 3, (2 * n_target) // 3, n_target - 1}

    t_start = time.perf_counter()
    next_wasapi_t = t_start
    idx = 0
    while (time.perf_counter() - t_start) < duration_s or idx < 15:
        t_loop = time.perf_counter()
        fw, fh, bgra, _ = capture_window_bgra(hwnd)
        t_cap = time.perf_counter()
        capture_overheads_ms.append((t_cap - t_loop) * 1000.0)

        sample = extract_region_sample(bgra, fw, fh, *player_rect, step_px=5)
        frames_meta.append((t_cap, sample))
        if idx in keep_indices:
            kept_frames.append((idx, t_cap - t_start, bgra))

        if t_cap >= next_wasapi_t:
            pids = get_process_tree_pids(root_pid)
            snap = wasapi.snapshot(pids)
            ferrum_s = snap["ferrum_sessions"]
            active = any(fs["state"] == 1 for fs in ferrum_s)
            peak = max((fs["peak"] for fs in ferrum_s), default=0.0)
            wasapi_timeline.append({
                "t_s": round(t_cap - t_start, 2),
                "ok": snap["ok"],
                "session_count": len(ferrum_s),
                "active": active,
                "peak": round(peak, 5),
                "master_peak": snap["master_peak"],
                "sessions": ferrum_s,
            })
            next_wasapi_t = t_cap + wasapi_interval_s

        idx += 1
        sleep_rem = target_interval_s - (time.perf_counter() - t_loop)
        if sleep_rem > 0.002:
            time.sleep(sleep_rem)

    # Ensure last frame is saved if loop ended slightly before n_target - 1
    if not kept_frames or kept_frames[-1][0] != idx - 1:
        fw, fh, bgra_last, _ = capture_window_bgra(hwnd)
        kept_frames.append((idx - 1, time.perf_counter() - t_start, bgra_last))

    total_dur = max(0.001, frames_meta[-1][0] - frames_meta[0][0])
    changed_ts: list[float] = []
    frame_diffs: list[float] = []
    for i in range(1, len(frames_meta)):
        df, mad = sample_diff_stats(frames_meta[i - 1][1], frames_meta[i][1], threshold=6)
        frame_diffs.append(round(df, 4))
        if df > 0.003 or mad > 0.8:
            changed_ts.append(frames_meta[i][0])

    intervals_ms = [
        round((changed_ts[i] - changed_ts[i - 1]) * 1000.0, 1)
        for i in range(1, len(changed_ts))
    ]
    sorted_iv = sorted(intervals_ms)
    jitter_ms = round(statistics.pstdev(intervals_ms), 1) if len(intervals_ms) >= 2 else None

    saved_paths: list[str] = []
    for rank, (_fidx, rel_t, bgra_img) in enumerate(kept_frames[:4]):
        p = out_dir / f"{shot_prefix}_frame{rank}_t{int(rel_t * 1000)}ms.png"
        save_capture_png(p, w, h, bgra_img)
        saved_paths.append(str(p))

    # Aggregate WASAPI continuity across the 6s window
    active_samples = sum(1 for s in wasapi_timeline if s["active"])
    nonzero_peak_samples = sum(1 for s in wasapi_timeline if s["peak"] > 0.0005)
    dropouts = 0
    for i in range(1, len(wasapi_timeline)):
        if wasapi_timeline[i - 1]["active"] and not wasapi_timeline[i]["active"]:
            dropouts += 1
    peaks = [s["peak"] for s in wasapi_timeline]
    active_peaks = [s["peak"] for s in wasapi_timeline if s["active"]]
    ferrum_session_seen = any(s["session_count"] > 0 for s in wasapi_timeline)

    return {
        "frames_captured": len(frames_meta),
        "duration_s": round(total_dur, 3),
        "avg_capture_overhead_ms": round(statistics.mean(capture_overheads_ms), 1),
        "changed_frames": len(changed_ts),
        "effective_video_fps": round(len(changed_ts) / total_dur, 2),
        "interval_p50_ms": _percentile(sorted_iv, 50),
        "interval_p95_ms": _percentile(sorted_iv, 95),
        "interval_max_ms": max(intervals_ms) if intervals_ms else None,
        "interval_jitter_stdev_ms": jitter_ms,
        "frame_intervals_ms": intervals_ms,
        "saved_frames": saved_paths,
        "wasapi": {
            "probe_ok": all(s["ok"] for s in wasapi_timeline),
            "ferrum_process_tree_pids": sorted(get_process_tree_pids(root_pid)),
            "samples_count": len(wasapi_timeline),
            "ferrum_audio_session_found": ferrum_session_seen,
            "active_samples_count": active_samples,
            "active_ratio": round(active_samples / max(1, len(wasapi_timeline)), 3),
            "nonzero_peak_samples": nonzero_peak_samples,
            "dropout_transitions": dropouts,
            "ferrum_peak_min": round(min(peaks), 5) if peaks else 0.0,
            "ferrum_peak_median": round(statistics.median(active_peaks), 5) if active_peaks else 0.0,
            "ferrum_peak_max": round(max(peaks), 5) if peaks else 0.0,
            "master_endpoint_max_peak": round(max((s["master_peak"] for s in wasapi_timeline), default=0.0), 5),
            "last_ferrum_sessions": wasapi_timeline[-1]["sessions"] if wasapi_timeline else [],
            "timeline_compact": [[s["t_s"], 1 if s["active"] else 0, s["peak"]] for s in wasapi_timeline],
        },
    }


# =============================================================================
# Browser Runner & Scenarios
# =============================================================================

class FerrumSession:
    browser_kind = "ferrum"

    def __init__(self, exe_path: Path, initial_url: str) -> None:
        assert_safe_url(initial_url)
        self.exe_path = exe_path
        self.initial_url = initial_url
        self.temp_dir = Path(tempfile.mkdtemp(prefix="ferrum_visual_qa_"))
        self.proc: subprocess.Popen | None = None
        self.hwnd: int | None = None
        self.startup_to_window_ms: float | None = None
        self.first_frame_ms: float | None = None
        self.first_paint_ms: float | None = None

    def launch(self, timeout_s: float = 15.0, wait_non_blank: bool = True, normalize_size: bool = False) -> int:
        t0 = time.perf_counter()
        self.proc = subprocess.Popen(
            [str(self.exe_path), self.initial_url],
            cwd=str(self.temp_dir),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        while (time.perf_counter() - t0) < timeout_s:
            if self.proc.poll() is not None:
                raise RuntimeError(f"ferrum-browser.exe exited early with code {self.proc.returncode}")
            hwnd = find_ferrum_hwnd(self.proc.pid)
            if hwnd:
                self.hwnd = hwnd
                self.startup_to_window_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                break
            time.sleep(0.01)
        if not self.hwnd:
            raise TimeoutError("Timed out waiting for FerrumBrowserWin32ClassX64 window")

        # Measure first non-black frame and first non-blank viewport paint WITHOUT sleeping 80ms first
        while (time.perf_counter() - t0) < timeout_s:
            w, h, bgra, _ = capture_window_bgra(self.hwnd)
            if self.first_frame_ms is None and bgra and not _is_all_black(bgra, w, h):
                self.first_frame_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                if not wait_non_blank:
                    break
            if wait_non_blank and viewport_non_blank_score(bgra, w, h, top_chrome_h=130)["non_blank"]:
                self.first_paint_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                break
            time.sleep(0.015)

        if normalize_size:
            normalize_window_client_size(self.hwnd, 1320, 860, 50, 30)
        focus_window(self.hwnd)
        return self.hwnd

    def close(self) -> None:
        if self.hwnd:
            try:
                user32.PostMessageW(self.hwnd, WM_CLOSE, 0, 0)
            except Exception:
                pass
        if self.proc:
            try:
                self.proc.wait(timeout=3.5)
            except subprocess.TimeoutExpired:
                try:
                    subprocess.run(
                        ["taskkill", "/PID", str(self.proc.pid), "/T", "/F"],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=5.0,
                    )
                except Exception:
                    try:
                        self.proc.kill()
                    except Exception:
                        pass
        shutil.rmtree(self.temp_dir, ignore_errors=True)


class ChromeSession:
    """Isolated Google Chrome / Microsoft Edge desktop session for head-to-head visual benchmarks."""

    def __init__(self, exe_path: Path, browser_kind: str, initial_url: str) -> None:
        assert_safe_url(initial_url)
        self.exe_path = exe_path
        self.browser_kind = browser_kind
        self.initial_url = initial_url
        self.temp_dir = Path(tempfile.mkdtemp(prefix=f"{browser_kind}_visual_qa_"))
        self.proc: subprocess.Popen | None = None
        self.hwnd: int | None = None
        self.startup_to_window_ms: float | None = None
        self.first_frame_ms: float | None = None
        self.first_paint_ms: float | None = None

    def launch(self, timeout_s: float = 15.0, wait_non_blank: bool = True, normalize_size: bool = True) -> int:
        t0 = time.perf_counter()
        cmd = [
            str(self.exe_path),
            f"--user-data-dir={self.temp_dir}",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-default-apps",
            "--disable-sync",
            "--disable-fre",
            "--autoplay-policy=no-user-gesture-required",
            "--new-window",
            "--window-position=50,30",
            "--window-size=1336,899",
            self.initial_url,
        ]
        self.proc = subprocess.Popen(
            cmd,
            cwd=str(self.temp_dir),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        while (time.perf_counter() - t0) < timeout_s:
            if self.proc.poll() is not None:
                raise RuntimeError(f"{self.exe_path.name} exited early with code {self.proc.returncode}")
            hwnd = find_chromium_hwnd(self.proc.pid)
            if hwnd:
                self.hwnd = hwnd
                self.startup_to_window_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                break
            time.sleep(0.01)
        if not self.hwnd:
            raise TimeoutError(f"Timed out waiting for {self.browser_kind} window")

        while (time.perf_counter() - t0) < timeout_s:
            w, h, bgra, _ = capture_window_bgra(self.hwnd)
            if self.first_frame_ms is None and bgra and not _is_all_black(bgra, w, h):
                self.first_frame_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                if not wait_non_blank:
                    break
            if wait_non_blank and viewport_non_blank_score(bgra, w, h, top_chrome_h=130)["non_blank"]:
                self.first_paint_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                break
            time.sleep(0.015)

        if normalize_size:
            normalize_window_client_size(self.hwnd, 1320, 860, 50, 30)
        focus_window(self.hwnd)
        return self.hwnd

    def close(self) -> None:
        if self.hwnd:
            try:
                user32.PostMessageW(self.hwnd, WM_CLOSE, 0, 0)
            except Exception:
                pass
        if self.proc:
            try:
                self.proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                pass
            # Ensure all Chromium renderer/GPU/audio child processes terminate cleanly
            try:
                subprocess.run(
                    ["taskkill", "/PID", str(self.proc.pid), "/T", "/F"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=5.0,
                )
            except Exception:
                pass
            try:
                self.proc.wait(timeout=2.0)
            except Exception:
                pass
        time.sleep(0.15)
        shutil.rmtree(self.temp_dir, ignore_errors=True)


def _make_session(browser_kind: str, exe_path: Path, initial_url: str):
    if browser_kind == "ferrum":
        return FerrumSession(exe_path, initial_url)
    return ChromeSession(exe_path, browser_kind, initial_url)


def measure_browser_startup(
    browser_kind: str,
    exe_path: Path,
    url: str,
    wait_non_blank: bool,
    out_dir: Path | None = None,
    shot_name: str | None = None,
) -> dict:
    """Measure clean isolated cold window startup + first paint for a single URL."""
    sess = _make_session(browser_kind, exe_path, url)
    try:
        hwnd = sess.launch(timeout_s=15.0, wait_non_blank=wait_non_blank, normalize_size=True)
        shot_path = None
        if out_dir is not None and shot_name:
            time.sleep(0.35)
            w, h, bgra, _ = capture_window_bgra(hwnd)
            shot_path = str(save_capture_png(out_dir / shot_name, w, h, bgra))
        return {
            "url": url,
            "startup_to_window_ms": sess.startup_to_window_ms,
            "startup_to_first_frame_ms": sess.first_frame_ms,
            "startup_to_first_non_blank_paint_ms": sess.first_paint_ms,
            "client_size": list(get_client_size(hwnd)),
            "screenshot": shot_path,
        }
    finally:
        sess.close()


def run_layers_compat_scenario(
    hwnd: int,
    browser_kind: str,
    base_url: str,
    fixture_server: FixtureServer,
    out_dir: Path,
    shot_prefix: str,
) -> dict:
    """Load layers_compat.html, capture before/after click screenshots, and log HTTP asset status."""
    fixture_server.clear_log()
    navigate_browser(hwnd, f"{base_url}/layers_compat.html", browser_kind=browser_kind)
    w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.8, max_wait_s=6.5)
    p_before = save_capture_png(out_dir / f"{shot_prefix}_layers_compat.png", w, h, bgra)
    info["screenshot"] = str(p_before)

    # Interactive click check on Card 2 tile (0,0) and Card 4 tile (0,0)
    chrome_offset = 112 if browser_kind == "ferrum" else 88
    click_client(hwnd, 490, chrome_offset + 125)
    time.sleep(0.25)
    click_client(hwnd, 62, chrome_offset + 470)
    time.sleep(0.35)
    w2, h2, bgra2, _ = capture_window_bgra(hwnd)
    p_after = save_capture_png(out_dir / f"{shot_prefix}_layers_compat_after_click.png", w2, h2, bgra2)
    info["after_click_screenshot"] = str(p_after)
    info["http_requests"] = fixture_server.get_log()
    return info


def run_wave3_compat_scenario(
    hwnd: int,
    browser_kind: str,
    base_url: str,
    fixture_server: FixtureServer,
    out_dir: Path,
    shot_prefix: str,
) -> dict:
    """Load wave3_compat.html, test Grid overlap & pointer-events clicks, and capture DevTools Console."""
    fixture_server.clear_log()
    navigate_browser(hwnd, f"{base_url}/wave3_compat.html", browser_kind=browser_kind)
    w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.8, max_wait_s=6.5)
    p_before = save_capture_png(out_dir / f"{shot_prefix}_wave3_compat.png", w, h, bgra)
    info["screenshot"] = str(p_before)

    # Interactive click check on Card 2 overlapping 3x3 cell #5 (center) and pointer-events:none click-through button
    chrome_offset = 112 if browser_kind == "ferrum" else 88
    # Card 2 starts at x=662, y=50; .overlap-grid starts at x=674, y=90 (258x258) -> center cell #5 at (803, 219)
    click_client(hwnd, 803, chrome_offset + 219)
    time.sleep(0.25)
    # .pe-box sits at x=674+258+14+150+10 = 1106, y=90 (170x132) -> center at (1191, 156)
    click_client(hwnd, 1191, chrome_offset + 156)
    time.sleep(0.35)
    w2, h2, bgra2, _ = capture_window_bgra(hwnd)
    p_after = save_capture_png(out_dir / f"{shot_prefix}_wave3_compat_after_click.png", w2, h2, bgra2)
    info["after_click_screenshot"] = str(p_after)

    # Capture DevTools Console to verify 0 JS/CSS errors, then close DevTools cleanly
    if browser_kind == "ferrum":
        open_devtools_console(hwnd)
        time.sleep(1.0)
        w3, h3, bgra3, _ = capture_window_bgra(hwnd)
        info["devtools_screenshot"] = str(
            save_capture_png(out_dir / f"{shot_prefix}_wave3_compat_devtools.png", w3, h3, bgra3)
        )
        open_devtools_console(hwnd, close_after=True)
    else:
        focus_window(hwnd)
        press_vk(ord("J"), ctrl=True, shift=True)
        time.sleep(2.2)
        w3, h3, bgra3, _ = capture_window_bgra(hwnd)
        info["devtools_screenshot"] = str(
            save_capture_png(out_dir / f"{shot_prefix}_wave3_compat_devtools.png", w3, h3, bgra3)
        )
        press_vk(ord("J"), ctrl=True, shift=True)
        time.sleep(0.4)

    info["http_requests"] = fixture_server.get_log()
    return info


def run_compare_browser_suite(
    browser_kind: str,
    exe_path: Path,
    base_url: str,
    fixture_server: FixtureServer,
    wasapi: WasapiProbe,
    out_dir: Path,
    prefix: str,
    scenarios: list[str],
    youtube_url: str,
    youtube_duration: float,
) -> dict:
    """Run the exact same head-to-head benchmark suite on one browser (Chrome/Edge or Ferrum)."""
    tag = f"{prefix}_{browser_kind}"
    res: dict = {
        "browser_kind": browser_kind,
        "exe": str(exe_path),
        "exe_mtime": time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(exe_path.stat().st_mtime)),
        "scenarios": {},
    }

    # 1. Isolated startup benchmarks (about:blank + local scroll_stress.html)
    if "startup_blank" in scenarios:
        res["scenarios"]["startup_blank"] = measure_browser_startup(
            browser_kind, exe_path, "about:blank", wait_non_blank=False,
            out_dir=out_dir, shot_name=f"{tag}_startup_blank.png",
        )
    if "startup_scroll_stress" in scenarios:
        res["scenarios"]["startup_scroll_stress"] = measure_browser_startup(
            browser_kind, exe_path, f"{base_url}/scroll_stress.html", wait_non_blank=True,
            out_dir=out_dir, shot_name=f"{tag}_startup_scroll_stress.png",
        )

    # 2. Interactive session for layers_compat, wave3_compat, scroll_stress, wikipedia, youtube
    needs_session = any(s in scenarios for s in ("layers_compat", "wave3_compat", "scroll_stress", "wikipedia", "youtube"))
    if not needs_session:
        return res

    session = _make_session(browser_kind, exe_path, "about:blank")
    try:
        hwnd = session.launch(timeout_s=15.0, wait_non_blank=False, normalize_size=True)
        res["browser_pid"] = session.proc.pid if session.proc else None
        res["client_size"] = list(get_client_size(hwnd))

        if "layers_compat" in scenarios:
            res["scenarios"]["layers_compat"] = run_layers_compat_scenario(
                hwnd, browser_kind, base_url, fixture_server, out_dir, tag,
            )

        if "wave3_compat" in scenarios:
            res["scenarios"]["wave3_compat"] = run_wave3_compat_scenario(
                hwnd, browser_kind, base_url, fixture_server, out_dir, tag,
            )

        if "scroll_stress" in scenarios:
            fixture_server.clear_log()
            navigate_browser(hwnd, f"{base_url}/scroll_stress.html", browser_kind=browser_kind)
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.4, max_wait_s=6.0)
            p = save_capture_png(out_dir / f"{tag}_scroll_stress_top.png", w, h, bgra)
            info["screenshot_top"] = str(p)
            info["scroll_bench"] = benchmark_scroll(hwnd, out_dir, f"{tag}_scroll_stress", top_chrome_h=130)
            res["scenarios"]["scroll_stress"] = info

        if "wikipedia" in scenarios:
            navigate_browser(hwnd, "https://en.wikipedia.org/wiki/Rust_(programming_language)", browser_kind=browser_kind)
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=2.5, max_wait_s=12.0)
            p = save_capture_png(out_dir / f"{tag}_wikipedia_top.png", w, h, bgra)
            info["screenshot_top"] = str(p)
            info["scroll_bench"] = benchmark_scroll(hwnd, out_dir, f"{tag}_wikipedia", top_chrome_h=130)
            res["scenarios"]["wikipedia"] = info

        if "youtube" in scenarios:
            # First visit youtube.com homepage to dismiss EU/GDPR cookie consent banner once per isolated session
            navigate_browser(hwnd, "https://www.youtube.com", browser_kind=browser_kind)
            w, h, _, _ = wait_for_visual_settle(hwnd, min_wait_s=5.5, max_wait_s=10.0)
            for _ in range(6):
                scroll_client(hwnd, w // 2, h // 2, -1200)
                time.sleep(0.08)
            time.sleep(0.35)
            # Click "Reject all" / "Отклонить все" pill at bottom-left of centered GDPR consent dialog
            click_client(hwnd, int(w * 0.458), int(h * 0.892))
            time.sleep(2.0)

            navigate_browser(hwnd, youtube_url, browser_kind=browser_kind)
            w, h, bgra, yt_info = wait_for_visual_settle(hwnd, min_wait_s=4.5, max_wait_s=13.0)
            p_init = save_capture_png(out_dir / f"{tag}_youtube_initial.png", w, h, bgra)
            yt_info["screenshot_initial"] = str(p_init)

            player_rect = (32, 195, min(w - 20, int(w * 0.65)), min(h - 40, int(h * 0.65)))
            s_a = extract_region_sample(bgra, w, h, *player_rect, step_px=6)
            time.sleep(1.2)
            _, _, bgra_b, _ = capture_window_bgra(hwnd)
            s_b = extract_region_sample(bgra_b, w, h, *player_rect, step_px=6)
            pre_diff, _ = sample_diff_stats(s_a, s_b, threshold=6)
            pids_pre = get_process_tree_pids(session.proc.pid)
            wasapi_pre = wasapi.snapshot(pids_pre)
            audio_already_active = any(fs["state"] == 1 for fs in wasapi_pre["ferrum_sessions"])

            clicked_to_play = False
            video_started_ms = None
            if pre_diff < 0.01 and not audio_already_active:
                t_click = time.perf_counter()
                click_client(hwnd, int(w * 0.34), int(h * 0.45))
                clicked_to_play = True
                while (time.perf_counter() - t_click) < 9.0:
                    time.sleep(0.35)
                    _, _, bgra_c, _ = capture_window_bgra(hwnd)
                    s_c = extract_region_sample(bgra_c, w, h, *player_rect, step_px=6)
                    df, _ = sample_diff_stats(s_b, s_c, threshold=8)
                    if df > 0.03:
                        video_started_ms = round((time.perf_counter() - t_click) * 1000.0, 1)
                        break
                time.sleep(2.0)
            else:
                time.sleep(1.5)

            yt_info["pre_click_motion_diff"] = round(pre_diff, 4)
            yt_info["pre_click_audio_active"] = audio_already_active
            yt_info["clicked_player_to_play"] = clicked_to_play
            yt_info["click_to_first_video_frame_ms"] = video_started_ms
            yt_info["playback_bench"] = benchmark_video_and_audio(
                hwnd, session.proc.pid, wasapi, out_dir, f"{tag}_youtube_play",
                duration_s=youtube_duration, target_interval_s=0.016, wasapi_interval_s=0.20,
            )
            # Second 6s steady-state capture (post-hydration) to measure true steady GPU/video FPS + WASAPI
            time.sleep(4.0)
            yt_info["playback_bench_steady"] = benchmark_video_and_audio(
                hwnd, session.proc.pid, wasapi, out_dir, f"{tag}_youtube_steady",
                duration_s=youtube_duration, target_interval_s=0.016, wasapi_interval_s=0.20,
            )
            if browser_kind == "ferrum":
                yt_info["devtools_resize_check"] = check_devtools_resize(
                    hwnd, out_dir, f"{tag}_youtube", open_console=True,
                )
            res["scenarios"]["youtube"] = yt_info
    finally:
        session.close()
    return res


def format_compare_table(compare_report: dict) -> str:
    """Build a concise head-to-head Markdown table comparing Chrome/Edge vs Ferrum."""
    ref_kind = compare_report["reference_browser"]
    ref = compare_report["browsers"][ref_kind]["scenarios"]
    fer = compare_report["browsers"]["ferrum"]["scenarios"]

    def _g(d: dict, *keys, suffix: str = "") -> str:
        cur = d
        for k in keys:
            if not isinstance(cur, dict) or k not in cur:
                return "—"
            cur = cur[k]
        if cur is None:
            return "—"
        return f"{cur}{suffix}"

    ref_title = ref_kind.capitalize()
    rows = [
        f"| Benchmark / Metric | {ref_title} | Ferrum |",
        "|---|---:|---:|",
        f"| Startup `about:blank` -> Window | {_g(ref, 'startup_blank', 'startup_to_window_ms', suffix=' ms')} | {_g(fer, 'startup_blank', 'startup_to_window_ms', suffix=' ms')} |",
        f"| Startup `about:blank` -> First Frame | {_g(ref, 'startup_blank', 'startup_to_first_frame_ms', suffix=' ms')} | {_g(fer, 'startup_blank', 'startup_to_first_frame_ms', suffix=' ms')} |",
        f"| Startup `scroll_stress.html` -> First Non-Blank Paint | {_g(ref, 'startup_scroll_stress', 'startup_to_first_non_blank_paint_ms', suffix=' ms')} | {_g(fer, 'startup_scroll_stress', 'startup_to_first_non_blank_paint_ms', suffix=' ms')} |",
        f"| `scroll_stress.html` Scroll FPS | {_g(ref, 'scroll_stress', 'scroll_bench', 'effective_scroll_fps', suffix=' FPS')} | {_g(fer, 'scroll_stress', 'scroll_bench', 'effective_scroll_fps', suffix=' FPS')} |",
        f"| `scroll_stress.html` Frame Delta p50 / p95 / max | {_g(ref, 'scroll_stress', 'scroll_bench', 'frame_change_interval_median_ms')} / {_g(ref, 'scroll_stress', 'scroll_bench', 'frame_change_interval_p95_ms')} / {_g(ref, 'scroll_stress', 'scroll_bench', 'frame_change_interval_max_ms', suffix=' ms')} | {_g(fer, 'scroll_stress', 'scroll_bench', 'frame_change_interval_median_ms')} / {_g(fer, 'scroll_stress', 'scroll_bench', 'frame_change_interval_p95_ms')} / {_g(fer, 'scroll_stress', 'scroll_bench', 'frame_change_interval_max_ms', suffix=' ms')} |",
        f"| `scroll_stress.html` Wheel Impulse Latency (median / max) | {_g(ref, 'scroll_stress', 'scroll_bench', 'impulse_median_ms')} / {_g(ref, 'scroll_stress', 'scroll_bench', 'impulse_max_ms', suffix=' ms')} | {_g(fer, 'scroll_stress', 'scroll_bench', 'impulse_median_ms')} / {_g(fer, 'scroll_stress', 'scroll_bench', 'impulse_max_ms', suffix=' ms')} |",
        f"| Wikipedia Scroll FPS | {_g(ref, 'wikipedia', 'scroll_bench', 'effective_scroll_fps', suffix=' FPS')} | {_g(fer, 'wikipedia', 'scroll_bench', 'effective_scroll_fps', suffix=' FPS')} |",
        f"| Wikipedia Frame Delta p50 / p95 / max | {_g(ref, 'wikipedia', 'scroll_bench', 'frame_change_interval_median_ms')} / {_g(ref, 'wikipedia', 'scroll_bench', 'frame_change_interval_p95_ms')} / {_g(ref, 'wikipedia', 'scroll_bench', 'frame_change_interval_max_ms', suffix=' ms')} | {_g(fer, 'wikipedia', 'scroll_bench', 'frame_change_interval_median_ms')} / {_g(fer, 'wikipedia', 'scroll_bench', 'frame_change_interval_p95_ms')} / {_g(fer, 'wikipedia', 'scroll_bench', 'frame_change_interval_max_ms', suffix=' ms')} |",
        f"| Wikipedia Wheel Impulse Latency (median / max) | {_g(ref, 'wikipedia', 'scroll_bench', 'impulse_median_ms')} / {_g(ref, 'wikipedia', 'scroll_bench', 'impulse_max_ms', suffix=' ms')} | {_g(fer, 'wikipedia', 'scroll_bench', 'impulse_median_ms')} / {_g(fer, 'wikipedia', 'scroll_bench', 'impulse_max_ms', suffix=' ms')} |",
        f"| YouTube 6s Visual Video FPS (initial) | {_g(ref, 'youtube', 'playback_bench', 'effective_video_fps', suffix=' FPS')} | {_g(fer, 'youtube', 'playback_bench', 'effective_video_fps', suffix=' FPS')} |",
        f"| YouTube Frame Interval p50 / p95 / max (initial) | {_g(ref, 'youtube', 'playback_bench', 'interval_p50_ms')} / {_g(ref, 'youtube', 'playback_bench', 'interval_p95_ms')} / {_g(ref, 'youtube', 'playback_bench', 'interval_max_ms', suffix=' ms')} | {_g(fer, 'youtube', 'playback_bench', 'interval_p50_ms')} / {_g(fer, 'youtube', 'playback_bench', 'interval_p95_ms')} / {_g(fer, 'youtube', 'playback_bench', 'interval_max_ms', suffix=' ms')} |",
        f"| YouTube Video Jitter stdev (initial) | {_g(ref, 'youtube', 'playback_bench', 'interval_jitter_stdev_ms', suffix=' ms')} | {_g(fer, 'youtube', 'playback_bench', 'interval_jitter_stdev_ms', suffix=' ms')} |",
        f"| YouTube WASAPI Audio Active Ratio (initial) | {_g(ref, 'youtube', 'playback_bench', 'wasapi', 'active_ratio')} ({_g(ref, 'youtube', 'playback_bench', 'wasapi', 'active_samples_count')}/{_g(ref, 'youtube', 'playback_bench', 'wasapi', 'samples_count')}) | {_g(fer, 'youtube', 'playback_bench', 'wasapi', 'active_ratio')} ({_g(fer, 'youtube', 'playback_bench', 'wasapi', 'active_samples_count')}/{_g(fer, 'youtube', 'playback_bench', 'wasapi', 'samples_count')}) |",
        f"| YouTube 6s Visual Video FPS (steady) | {_g(ref, 'youtube', 'playback_bench_steady', 'effective_video_fps', suffix=' FPS')} | {_g(fer, 'youtube', 'playback_bench_steady', 'effective_video_fps', suffix=' FPS')} |",
        f"| YouTube Frame Interval p50 / p95 / max (steady) | {_g(ref, 'youtube', 'playback_bench_steady', 'interval_p50_ms')} / {_g(ref, 'youtube', 'playback_bench_steady', 'interval_p95_ms')} / {_g(ref, 'youtube', 'playback_bench_steady', 'interval_max_ms', suffix=' ms')} | {_g(fer, 'youtube', 'playback_bench_steady', 'interval_p50_ms')} / {_g(fer, 'youtube', 'playback_bench_steady', 'interval_p95_ms')} / {_g(fer, 'youtube', 'playback_bench_steady', 'interval_max_ms', suffix=' ms')} |",
        f"| YouTube Video Jitter stdev (steady) | {_g(ref, 'youtube', 'playback_bench_steady', 'interval_jitter_stdev_ms', suffix=' ms')} | {_g(fer, 'youtube', 'playback_bench_steady', 'interval_jitter_stdev_ms', suffix=' ms')} |",
        f"| YouTube WASAPI Audio Active Ratio (steady) | {_g(ref, 'youtube', 'playback_bench_steady', 'wasapi', 'active_ratio')} ({_g(ref, 'youtube', 'playback_bench_steady', 'wasapi', 'active_samples_count')}/{_g(ref, 'youtube', 'playback_bench_steady', 'wasapi', 'samples_count')}) | {_g(fer, 'youtube', 'playback_bench_steady', 'wasapi', 'active_ratio')} ({_g(fer, 'youtube', 'playback_bench_steady', 'wasapi', 'active_samples_count')}/{_g(fer, 'youtube', 'playback_bench_steady', 'wasapi', 'samples_count')}) |",
    ]
    return "\n".join(rows)


def run_compare_chrome(args: argparse.Namespace) -> dict:
    """Head-to-head Chrome/Edge vs Ferrum desktop visual benchmark."""
    enable_dpi_awareness()

    ferrum_exe = Path(args.exe).resolve()
    if not ferrum_exe.is_file():
        raise FileNotFoundError(f"Ferrum executable not found: {ferrum_exe}")

    ref_kind, ref_exe = detect_chrome_or_edge(args.chrome_exe)
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    fixtures_dir = Path(args.fixtures_dir).resolve()

    compare_scenarios = [s.strip().lower() for s in args.compare_scenarios.split(",") if s.strip()]
    prefix = args.prefix

    fixture_server = FixtureServer(fixtures_dir)
    base_url = fixture_server.start()
    wasapi = WasapiProbe()

    report: dict = {
        "mode": "compare_chrome",
        "reference_browser": ref_kind,
        "reference_exe": str(ref_exe),
        "ferrum_exe": str(ferrum_exe),
        "out_dir": str(out_dir),
        "prefix": prefix,
        "scenarios_requested": compare_scenarios,
        "browsers": {},
    }

    try:
        report["browsers"][ref_kind] = run_compare_browser_suite(
            ref_kind, ref_exe, base_url, fixture_server, wasapi,
            out_dir, prefix, compare_scenarios, args.youtube_url, args.youtube_duration,
        )
        time.sleep(0.6)
        report["browsers"]["ferrum"] = run_compare_browser_suite(
            "ferrum", ferrum_exe, base_url, fixture_server, wasapi,
            out_dir, prefix, compare_scenarios, args.youtube_url, args.youtube_duration,
        )
    finally:
        wasapi.close()
        fixture_server.stop()

    report["comparison_markdown"] = format_compare_table(report)
    metrics_path = out_dir / f"{prefix}_compare_chrome.json"
    metrics_path.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    report["metrics_json"] = str(metrics_path)
    return report


def run_suite(args: argparse.Namespace) -> dict:
    enable_dpi_awareness()

    exe_path = Path(args.exe).resolve()
    if not exe_path.is_file():
        raise FileNotFoundError(f"Browser executable not found: {exe_path}")

    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    fixtures_dir = Path(args.fixtures_dir).resolve()

    scenarios = [s.strip().lower() for s in args.scenarios.split(",") if s.strip()]
    prefix = args.prefix

    fixture_server = FixtureServer(fixtures_dir)
    base_url = fixture_server.start()
    wasapi = WasapiProbe()

    report: dict = {
        "exe": str(exe_path),
        "exe_mtime": time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(exe_path.stat().st_mtime)),
        "out_dir": str(out_dir),
        "prefix": prefix,
        "fixture_server_url": base_url,
        "scenarios": {},
    }

    session = FerrumSession(exe_path, "about:home")
    try:
        hwnd = session.launch()
        report["startup_to_window_ms"] = session.startup_to_window_ms
        report["startup_to_first_non_blank_paint_ms"] = session.first_paint_ms
        report["browser_pid"] = session.proc.pid if session.proc else None

        # -----------------------------------------------------------------
        # 1. about:home
        # -----------------------------------------------------------------
        if "home" in scenarios:
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=0.8, max_wait_s=4.0)
            p = save_capture_png(out_dir / f"{prefix}_about_home.png", w, h, bgra)
            info["screenshot"] = str(p)
            report["scenarios"]["about_home"] = info

        # -----------------------------------------------------------------
        # 2. Local Compatibility Fixture (Grid, Checkbox+Label, Iframe, Data/Blob, Canvas, SVG, Shadow DOM)
        # -----------------------------------------------------------------
        if "compat" in scenarios:
            fixture_server.clear_log()
            navigate_via_omnibox(hwnd, f"{base_url}/compat.html")
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.4, max_wait_s=6.0)
            p = save_capture_png(out_dir / f"{prefix}_compat_fixture.png", w, h, bgra)
            info["screenshot"] = str(p)

            # Click tile #0 in Panel 1 to verify interactive hit-testing + click event
            # Panel 1 starts at x~28, y~112+16+36+54 = ~240 => click tile #0 around (80, 265)
            click_client(hwnd, 80, 265)
            time.sleep(0.35)
            # Click first checkbox label in Panel 2 (~490, 265)
            click_client(hwnd, 490, 265)
            time.sleep(0.35)
            w2, h2, bgra2, _ = capture_window_bgra(hwnd)
            p_click = save_capture_png(out_dir / f"{prefix}_compat_after_click.png", w2, h2, bgra2)
            info["after_click_screenshot"] = str(p_click)
            info["http_requests"] = fixture_server.get_log()
            report["scenarios"]["compat_fixture"] = info

        # -----------------------------------------------------------------
        # 2b. Tier-1 Compatibility Suite (WebP VP8L/VP8X, Async+Click Canvas 0-DOM,
        #     Sandbox & about:blank Iframe, input[type=image], appearance:none,
        #     Multi-layer BG, >64KiB var(), CSS Nesting, repeat(auto-fit, 80px),
        #     Centered auto-width Grid, SVG <text>+<image href>+BOM/comment) + F12 Resize
        # -----------------------------------------------------------------
        if "compat_tier1" in scenarios:
            fixture_server.clear_log()
            navigate_via_omnibox(hwnd, f"{base_url}/compat_tier1.html")
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=2.0, max_wait_s=6.0)
            p_before = save_capture_png(out_dir / f"{prefix}_compat_tier1_before.png", w, h, bgra)
            info["screenshot_before"] = str(p_before)

            # Card 2 bottom canvas (#cv-click) sits at col 2 (~x=350..610, y=300..390)
            cv_box = (365, 315, 595, 385)
            rgb_before = region_mean_rgb(bgra, w, h, *cv_box)
            click_client(hwnd, 475, 350)
            time.sleep(0.55)
            w2, h2, bgra2, _ = capture_window_bgra(hwnd)
            rgb_after = region_mean_rgb(bgra2, w2, h2, *cv_box)
            p_after = save_capture_png(out_dir / f"{prefix}_compat_tier1_after_click.png", w2, h2, bgra2)
            info["screenshot_after_click"] = str(p_after)
            info["click_canvas_rgb_before"] = list(rgb_before)
            info["click_canvas_rgb_after"] = list(rgb_after)
            info["click_canvas_turned_green"] = bool(
                rgb_before[0] > rgb_before[1] + 40 and rgb_after[1] > rgb_after[0] + 40
            )
            info["devtools_resize_check"] = check_devtools_resize(hwnd, out_dir, f"{prefix}_compat_tier1")
            info["http_requests"] = fixture_server.get_log()
            report["scenarios"]["compat_tier1"] = info

        # -----------------------------------------------------------------
        # 2c. CSS Stacking Contexts, Layering & Image-Overlay Compatibility Suite
        # -----------------------------------------------------------------
        if "layers_compat" in scenarios:
            report["scenarios"]["layers_compat"] = run_layers_compat_scenario(
                hwnd, "ferrum", base_url, fixture_server, out_dir, prefix,
            )

        if "wave3_compat" in scenarios:
            report["scenarios"]["wave3_compat"] = run_wave3_compat_scenario(
                hwnd, "ferrum", base_url, fixture_server, out_dir, prefix,
            )

        # -----------------------------------------------------------------
        # 3. Local Heavy DOM / Box-Shadow Scroll Stress Test
        # -----------------------------------------------------------------
        if "scroll_stress" in scenarios:
            fixture_server.clear_log()
            navigate_via_omnibox(hwnd, f"{base_url}/scroll_stress.html")
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.4, max_wait_s=6.0)
            p = save_capture_png(out_dir / f"{prefix}_scroll_stress_top.png", w, h, bgra)
            info["screenshot_top"] = str(p)
            info["scroll_bench"] = benchmark_scroll(hwnd, out_dir, f"{prefix}_scroll_stress")
            report["scenarios"]["scroll_stress"] = info

        # -----------------------------------------------------------------
        # 4. Local HTML5 Audio + WebAudio Test (WASAPI verification)
        # -----------------------------------------------------------------
        if "media" in scenarios:
            fixture_server.clear_log()
            navigate_via_omnibox(hwnd, f"{base_url}/media_test.html")
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.2, max_wait_s=5.0)
            # Click "Play <audio>" button (approx x=115, y=300) and sample WASAPI
            click_client(hwnd, 115, 305)
            time.sleep(0.6)
            pids = get_process_tree_pids(session.proc.pid)
            audio_snaps = []
            for _ in range(8):
                audio_snaps.append(wasapi.snapshot(pids))
                time.sleep(0.18)
            w2, h2, bgra2, _ = capture_window_bgra(hwnd)
            p = save_capture_png(out_dir / f"{prefix}_local_media.png", w2, h2, bgra2)
            info["screenshot"] = str(p)
            info["http_requests"] = fixture_server.get_log()
            info["wasapi_ferrum_session_found"] = any(len(s["ferrum_sessions"]) > 0 for s in audio_snaps)
            info["wasapi_ferrum_max_peak"] = max(
                (fs["peak"] for s in audio_snaps for fs in s["ferrum_sessions"]),
                default=0.0,
            )
            info["wasapi_master_max_peak"] = max((s["master_peak"] for s in audio_snaps), default=0.0)
            info["wasapi_last_sessions"] = audio_snaps[-1]["ferrum_sessions"]
            report["scenarios"]["local_media"] = info

        # -----------------------------------------------------------------
        # 5. Wikipedia (Real Web + Scroll Perf Benchmark)
        # -----------------------------------------------------------------
        if "wikipedia" in scenarios:
            navigate_via_omnibox(hwnd, "https://en.wikipedia.org/wiki/Rust_(programming_language)")
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=2.5, max_wait_s=10.0)
            p = save_capture_png(out_dir / f"{prefix}_wikipedia_top.png", w, h, bgra)
            info["screenshot_top"] = str(p)
            info["scroll_bench"] = benchmark_scroll(hwnd, out_dir, f"{prefix}_wikipedia")
            report["scenarios"]["wikipedia"] = info

        # -----------------------------------------------------------------
        # 6. Hacker News (Real Web)
        # -----------------------------------------------------------------
        if "hn" in scenarios:
            navigate_via_omnibox(hwnd, "https://news.ycombinator.com")
            w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=1.8, max_wait_s=8.0)
            p = save_capture_png(out_dir / f"{prefix}_hacker_news.png", w, h, bgra)
            info["screenshot"] = str(p)
            report["scenarios"]["hacker_news"] = info

        # -----------------------------------------------------------------
        # 7. YouTube Home + Real Public Video Playback + WASAPI Audio + DevTools Console (F12)
        # -----------------------------------------------------------------
        if "youtube" in scenarios:
            yt_report: dict = {}

            # 7a. YouTube homepage
            navigate_via_omnibox(hwnd, "https://www.youtube.com")
            w, h, bgra, yt_home_info = wait_for_visual_settle(hwnd, min_wait_s=5.0, max_wait_s=12.0)
            p_home = save_capture_png(out_dir / f"{prefix}_youtube_home.png", w, h, bgra)
            yt_home_info["screenshot"] = str(p_home)
            yt_report["home"] = yt_home_info

            # 7b. Public YouTube video: Big Buck Bunny 60fps 4K (Blender Open Movie)
            video_url = args.youtube_url
            navigate_via_omnibox(hwnd, video_url)
            w, h, bgra, yt_vid_info = wait_for_visual_settle(hwnd, min_wait_s=4.5, max_wait_s=12.0)
            p_init = save_capture_png(out_dir / f"{prefix}_youtube_video_initial.png", w, h, bgra)
            yt_vid_info["screenshot_initial"] = str(p_init)

            # Click play button center (around 34% W, 50% H = 448, 430 on 1320x860) if static
            player_rect = (32, 195, min(w - 20, int(w * 0.66)), min(h - 40, int(h * 0.77)))
            s_a = extract_region_sample(bgra, w, h, *player_rect, step_px=6)
            time.sleep(0.8)
            _, _, bgra_b, _ = capture_window_bgra(hwnd)
            s_b = extract_region_sample(bgra_b, w, h, *player_rect, step_px=6)
            pre_diff, _ = sample_diff_stats(s_a, s_b, threshold=6)
            clicked_to_play = False
            video_started_ms = None
            if pre_diff < 0.01:
                t_click = time.perf_counter()
                click_client(hwnd, int(w * 0.34), int(h * 0.50))
                clicked_to_play = True
                # Wait up to 9s for video poster to transition to actual playing video frames
                while (time.perf_counter() - t_click) < 9.0:
                    time.sleep(0.35)
                    _, _, bgra_c, _ = capture_window_bgra(hwnd)
                    s_c = extract_region_sample(bgra_c, w, h, *player_rect, step_px=6)
                    df, _ = sample_diff_stats(s_b, s_c, threshold=8)
                    if df > 0.03:
                        video_started_ms = round((time.perf_counter() - t_click) * 1000.0, 1)
                        break
                # Let playback run 2s past intro fade so motion + audio are steady
                time.sleep(2.0)
            yt_vid_info["pre_click_motion_diff"] = round(pre_diff, 4)
            yt_vid_info["clicked_player_to_play"] = clicked_to_play
            yt_vid_info["click_to_first_video_frame_ms"] = video_started_ms

            # Measure continuous 6s video progression (~33 Hz capture ceiling) + WASAPI every 200ms
            yt_vid_info["playback_bench"] = benchmark_video_and_audio(
                hwnd, session.proc.pid, wasapi, out_dir, f"{prefix}_youtube_play",
                duration_s=args.youtube_duration, target_interval_s=0.030, wasapi_interval_s=0.20,
            )

            # F12 DevTools open/close resize check (verifies zero black top gap + console logs)
            yt_vid_info["devtools_resize_check"] = check_devtools_resize(
                hwnd, out_dir, f"{prefix}_youtube", open_console=True,
            )
            yt_vid_info["devtools_console_screenshot"] = yt_vid_info["devtools_resize_check"]["devtools_open_screenshot"]
            yt_report["video"] = yt_vid_info
            report["scenarios"]["youtube"] = yt_report

    finally:
        session.close()
        wasapi.close()
        fixture_server.stop()

    metrics_path = out_dir / f"{prefix}_metrics.json"
    metrics_path.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    report["metrics_json"] = str(metrics_path)
    return report


ANTI_BOT_TITLE_MARKERS = (
    "/sorry/",
    "sorry/index",
    "unusual traffic",
    "необычный трафик",
    "showcaptcha",
    "captcha",
    "just a moment",
    "attention required",
)


def _title_looks_anti_bot(title: str) -> bool:
    low = (title or "").lower()
    return any(m in low for m in ANTI_BOT_TITLE_MARKERS)


def run_live_page_browser(
    browser_kind: str,
    exe_path: Path,
    url: str,
    out_dir: Path,
    tag: str,
    settle_min_s: float,
    settle_max_s: float,
    devtools: bool,
) -> dict:
    """Open one normal (non-CAPTCHA) page, screenshot it, then F12 -> Console screenshot.

    Safety: if the window title indicates a redirect to an anti-bot / CAPTCHA
    interstitial (e.g. google.com/sorry), the session is closed immediately
    WITHOUT any further input, screenshot, or interaction.
    """
    assert_safe_url(url)
    res: dict = {"browser_kind": browser_kind, "exe": str(exe_path), "url": url}
    session = _make_session(browser_kind, exe_path, "about:blank")
    try:
        hwnd = session.launch(timeout_s=15.0, wait_non_blank=False, normalize_size=True)
        res["client_size"] = list(get_client_size(hwnd))
        navigate_browser(hwnd, url, browser_kind=browser_kind)
        w, h, bgra, info = wait_for_visual_settle(hwnd, min_wait_s=settle_min_s, max_wait_s=settle_max_s)
        title = get_window_title(hwnd)
        res["window_title"] = title
        if _title_looks_anti_bot(title):
            res["aborted_anti_bot"] = True
            return res
        res.update(info)
        res["screenshot"] = str(save_capture_png(out_dir / f"{tag}_page.png", w, h, bgra))
        if devtools:
            if browser_kind == "ferrum":
                open_devtools_console(hwnd)
                time.sleep(1.5)
            else:
                # Ctrl+Shift+J opens Chrome DevTools directly on the Console panel (docked)
                focus_window(hwnd)
                press_vk(ord("J"), ctrl=True, shift=True)
                time.sleep(3.0)
            dhwnd = hwnd
            w2, h2, bgra2, _ = capture_window_bgra(dhwnd)
            res["devtools_screenshot"] = str(save_capture_png(out_dir / f"{tag}_devtools.png", w2, h2, bgra2))
            res["window_title_after_devtools"] = get_window_title(hwnd)
    finally:
        session.close()
    return res


def run_live_page(args: argparse.Namespace) -> dict:
    """Live single-URL visual diagnostic on Chrome and/or Ferrum (normal pages only)."""
    enable_dpi_awareness()
    url = args.live_url
    assert_safe_url(url)
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    browsers = [b.strip().lower() for b in args.live_browsers.split(",") if b.strip()]
    fixture_server = None
    if url.startswith("fixture:"):
        fixture_server = FixtureServer(Path(args.fixtures_dir).resolve())
        url = f"{fixture_server.start()}/{url[len('fixture:'):].lstrip('/')}"
    report: dict = {"mode": "live_page", "url": url, "browsers": {}}
    try:
        for b in browsers:
            if b == "ferrum":
                exe = Path(args.exe).resolve()
                kind = "ferrum"
            else:
                kind, exe = detect_chrome_or_edge(args.chrome_exe)
            tag = f"{args.prefix}_{kind}"
            r = run_live_page_browser(
                kind, exe, url, out_dir, tag,
                args.live_settle_min, args.live_settle_max, not args.live_no_devtools,
            )
            if fixture_server is not None:
                r["http_requests"] = fixture_server.get_log()
                fixture_server.clear_log()
            report["browsers"][kind] = r
            if r.get("aborted_anti_bot"):
                break
            time.sleep(0.6)
    finally:
        if fixture_server is not None:
            fixture_server.stop()
    metrics_path = out_dir / f"{args.prefix}_live_page.json"
    metrics_path.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    report["metrics_json"] = str(metrics_path)
    return report


def main() -> int:
    default_out = Path(r"C:\Users\Askid\.gemini\antigravity\brain\9e941df3-ad13-43a2-9f6b-67c690464502")
    default_exe = Path(r"X:\BrowserRust\target\release\ferrum-browser.exe")
    default_fixtures = Path(r"X:\BrowserRust\tools\visual_fixtures")

    parser = argparse.ArgumentParser(description="Ferrum Browser Windows Desktop Visual QA Automation")
    parser.add_argument("--exe", default=str(default_exe), help="Path to ferrum-browser.exe")
    parser.add_argument("--out-dir", default=str(default_out), help="Directory for PNG screenshots & JSON report")
    parser.add_argument("--fixtures-dir", default=str(default_fixtures), help="Path to visual_fixtures directory")
    parser.add_argument("--prefix", default="baseline", help="Filename prefix for screenshots and metrics")
    parser.add_argument(
        "--scenarios",
        default="home,compat,compat_tier1,layers_compat,scroll_stress,media,wikipedia,hn,youtube",
        help="Comma-separated scenarios: home,compat,compat_tier1,layers_compat,scroll_stress,media,wikipedia,hn,youtube",
    )
    parser.add_argument(
        "--compare-chrome",
        action="store_true",
        help="Run identical head-to-head desktop benchmarks on Chrome/Edge vs Ferrum",
    )
    parser.add_argument(
        "--chrome-exe",
        default=None,
        help="Optional explicit path to chrome.exe or msedge.exe (auto-detected if omitted)",
    )
    parser.add_argument(
        "--compare-scenarios",
        default="startup_blank,startup_scroll_stress,layers_compat,scroll_stress,wikipedia,youtube",
        help="Comma-separated head-to-head scenarios for --compare-chrome",
    )
    parser.add_argument(
        "--youtube-url",
        default="https://www.youtube.com/watch?v=aqz-KE-bpKQ&t=15s",
        help="Public non-CAPTCHA YouTube video URL to test",
    )
    parser.add_argument(
        "--youtube-duration",
        type=float,
        default=6.0,
        help="Continuous YouTube video+WASAPI monitoring duration in seconds (default 6.0)",
    )
    parser.add_argument(
        "--live-url",
        default=None,
        help="Live single-page diagnostic URL (normal pages only), or fixture:<file.html> for a local fixture",
    )
    parser.add_argument("--live-browsers", default="chrome,ferrum", help="Browsers for --live-url")
    parser.add_argument("--live-settle-min", type=float, default=3.0)
    parser.add_argument("--live-settle-max", type=float, default=10.0)
    parser.add_argument("--live-no-devtools", action="store_true", help="Skip F12 console capture")
    args = parser.parse_args()

    if args.live_url:
        report = run_live_page(args)
        print(json.dumps(report, indent=2, ensure_ascii=False))
        return 0

    if args.compare_chrome:
        report = run_compare_chrome(args)
        print(report["comparison_markdown"])
        print()
        print(json.dumps(report, indent=2, ensure_ascii=False))
        return 0

    report = run_suite(args)
    print(json.dumps(report, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
