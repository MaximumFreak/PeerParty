"""Headless Windows WARP D3D11/DXGI GPU capture probe for CI and local testing:
run as `run_pair.ps1 warp_capture_test.py -Roles A -Direct` (PPTEST_PEERPARTY = the
peerparty.exe to test). Needs no hardware GPU and no SDK DLLs.

Role A is the driver, run without PeerParty: it runs two short two-player split-screen
sessions with `PEERPARTY_SESSION_HIDDEN=1` (so nothing covers the screen):
  1. Default mode (zero-copy virtual DXGI swapchain): verifies hook injection,
     `D3D11CreateDeviceAndSwapChain` on `D3D_DRIVER_TYPE_WARP`, virtual DXGI swapchain
     creation, 320x240 frame presentation, `ResizeBuffers` to 480x360, post-resize
     presentation, shared-ring surface reporting to the session compositor, and clean
     window/COM/session teardown.
  2. Real DXGI swapchain copy-capture mode (`PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN=0`):
     verifies hooked `IDXGISwapChain::Present` and `ResizeBuffers`, `D3d11Capture`
     shared-ring texture creation and reporting at 320x240 and 480x360, and clean
     teardown.
"""

import atexit
import ctypes
import json
import os
import sys
import time
import traceback

DIR = os.environ["PPTEST_DIR"]
ROLE = sys.argv[1]
HERE = os.path.abspath(__file__)
sys.path.insert(0, os.path.dirname(HERE))
from _win32_capture import (  # noqa: E402
    GUID,
    WNDCLASSEXW,
    WNDPROC,
    bind_probe_window_api,
    com_method,
    com_release,
    copy_probe_scripts,
    open_k32_session_api,
    pump_messages,
    read_own_log,
    run_warp_capture_phase,
    wait_for_hooks_ready,
    write_json_atomic,
)

NO_WINDOW = 0x08000000

D3D_DRIVER_TYPE_WARP = 5
D3D11_CREATE_DEVICE_BGRA_SUPPORT = 0x20
D3D11_SDK_VERSION = 7
DXGI_FORMAT_B8G8R8A8_UNORM = 87
DXGI_FORMAT_B8G8R8A8_TYPELESS = 90
DXGI_USAGE_RENDER_TARGET_OUTPUT = 0x20
DXGI_SWAP_EFFECT_DISCARD = 0

INIT_W, INIT_H = 320, 240
RESIZE_W, RESIZE_H = 480, 360
FRAMES_PER_PHASE = 15


IID_ID3D11TEXTURE2D = GUID(
    0x6F15AAF2,
    0xD208,
    0x4E89,
    (ctypes.c_ubyte * 8)(0x9A, 0xB4, 0x48, 0x95, 0x35, 0xD3, 0x4F, 0x9C),
)


class DXGI_SWAP_CHAIN_DESC(ctypes.Structure):
    _fields_ = [
        ("Width", ctypes.c_uint32),
        ("Height", ctypes.c_uint32),
        ("RefreshNum", ctypes.c_uint32),
        ("RefreshDen", ctypes.c_uint32),
        ("Format", ctypes.c_uint32),
        ("ScanlineOrdering", ctypes.c_uint32),
        ("Scaling", ctypes.c_uint32),
        ("SampleCount", ctypes.c_uint32),
        ("SampleQuality", ctypes.c_uint32),
        ("BufferUsage", ctypes.c_uint32),
        ("BufferCount", ctypes.c_uint32),
        ("OutputWindow", ctypes.c_void_p),
        ("Windowed", ctypes.c_int),
        ("SwapEffect", ctypes.c_uint32),
        ("Flags", ctypes.c_uint32),
    ]


class D3D11_TEXTURE2D_DESC(ctypes.Structure):
    _fields_ = [
        ("Width", ctypes.c_uint32),
        ("Height", ctypes.c_uint32),
        ("MipLevels", ctypes.c_uint32),
        ("ArraySize", ctypes.c_uint32),
        ("Format", ctypes.c_uint32),
        ("SampleCount", ctypes.c_uint32),
        ("SampleQuality", ctypes.c_uint32),
        ("Usage", ctypes.c_uint32),
        ("BindFlags", ctypes.c_uint32),
        ("CPUAccessFlags", ctypes.c_uint32),
        ("MiscFlags", ctypes.c_uint32),
    ]


def run_warp_game():
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    log_dir = os.environ["PPTEST_LOG_DIR"]
    report = {"slot": slot, "pid": os.getpid()}

    # Load DXGI and D3D11 so the hook's module watcher installs the early DXGI/D3D11
    # entry-point redirects, then wait until both the capture IPC link and early redirects
    # are armed before creating the swapchain.
    ctypes.WinDLL("dxgi")
    d3d11 = ctypes.WinDLL("d3d11")

    hooks_ready = wait_for_hooks_ready(
        log_dir,
        lambda text: (
            "video: frames for the session's window on (shared textures)" in text
            and (
                "video: d3d11.dll loaded in a split-screen copy" in text.lower()
                or "DXGI fullscreen calls hooked" in text
            )
        ),
    )
    report["hooks_ready"] = hooks_ready

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    bind_probe_window_api(user32, kernel32)

    @WNDPROC
    def wndproc(hwnd, msg, wparam, lparam):
        return user32.DefWindowProcW(hwnd, msg, wparam, lparam)

    hinst = kernel32.GetModuleHandleW(None)
    cls_name = f"PeerPartyWarpProbe_{os.getpid()}_{slot}"
    wc = WNDCLASSEXW()
    wc.cbSize = ctypes.sizeof(WNDCLASSEXW)
    wc.lpfnWndProc = wndproc
    wc.hInstance = hinst
    wc.lpszClassName = cls_name
    atom = user32.RegisterClassExW(ctypes.byref(wc))
    report["register_class"] = bool(atom)

    # WS_OVERLAPPEDWINDOW without WS_VISIBLE keeps the test headless on desktop runs.
    hwnd = user32.CreateWindowExW(
        0,
        cls_name,
        f"PeerParty WARP Probe {slot + 1}",
        0x00CF0000,
        0,
        0,
        INIT_W,
        INIT_H,
        None,
        None,
        hinst,
        None,
    )
    report["hwnd"] = int(hwnd or 0)
    if not hwnd:
        report["error"] = f"CreateWindowExW failed: {ctypes.get_last_error()}"
        return report

    d3d11.D3D11CreateDeviceAndSwapChain.restype = ctypes.c_long
    d3d11.D3D11CreateDeviceAndSwapChain.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.POINTER(DXGI_SWAP_CHAIN_DESC),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_uint32),
        ctypes.POINTER(ctypes.c_void_p),
    ]

    desc = DXGI_SWAP_CHAIN_DESC()
    desc.Width = INIT_W
    desc.Height = INIT_H
    desc.RefreshNum = 60
    desc.RefreshDen = 1
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM
    desc.SampleCount = 1
    desc.SampleQuality = 0
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT
    desc.BufferCount = 2
    desc.OutputWindow = hwnd
    desc.Windowed = 1
    desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD
    desc.Flags = 0

    swap = ctypes.c_void_p()
    dev = ctypes.c_void_p()
    ctx = ctypes.c_void_p()
    feat = ctypes.c_uint32()

    rtv = ctypes.c_void_p()
    backbuf = ctypes.c_void_p()
    try:
        hr = d3d11.D3D11CreateDeviceAndSwapChain(
            None,
            D3D_DRIVER_TYPE_WARP,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            0,
            D3D11_SDK_VERSION,
            ctypes.byref(desc),
            ctypes.byref(swap),
            ctypes.byref(dev),
            ctypes.byref(feat),
            ctypes.byref(ctx),
        )
        report["create_hr"] = int(hr)
        if hr < 0 or not swap.value or not dev.value or not ctx.value:
            return report

        def acquire_rtv():
            bb = ctypes.c_void_p()
            hr_gb = com_method(
                swap.value,
                9,
                ctypes.c_long,
                ctypes.c_uint32,
                ctypes.POINTER(GUID),
                ctypes.POINTER(ctypes.c_void_p),
            )(ctypes.c_void_p(swap.value), 0, ctypes.byref(IID_ID3D11TEXTURE2D), ctypes.byref(bb))
            if hr_gb < 0 or not bb.value:
                return hr_gb, ctypes.c_void_p(), ctypes.c_void_p(), None
            td = D3D11_TEXTURE2D_DESC()
            com_method(bb.value, 10, None, ctypes.POINTER(D3D11_TEXTURE2D_DESC))(
                ctypes.c_void_p(bb.value), ctypes.byref(td)
            )
            rt = ctypes.c_void_p()
            hr_rt = com_method(
                dev.value,
                9,
                ctypes.c_long,
                ctypes.c_void_p,
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_void_p),
            )(ctypes.c_void_p(dev.value), bb, None, ctypes.byref(rt))
            return hr_rt, bb, rt, (td.Width, td.Height, td.Format)

        def present_frames(rt_ptr, color, count):
            clear_fn = com_method(
                ctx.value, 50, None, ctypes.c_void_p, ctypes.POINTER(ctypes.c_float)
            )
            present_fn = com_method(swap.value, 8, ctypes.c_long, ctypes.c_uint32, ctypes.c_uint32)
            rgba = (ctypes.c_float * 4)(*color)
            ok = 0
            last_hr = 0
            for _ in range(count):
                pump_messages(user32)
                clear_fn(ctypes.c_void_p(ctx.value), rt_ptr, rgba)
                last_hr = int(present_fn(ctypes.c_void_p(swap.value), 0, 0))
                if last_hr >= 0:
                    ok += 1
                time.sleep(0.016)
            return ok, last_hr

        def wait_for_compositor_surface(width, height, timeout=10.0):
            needle = f"session: player {slot + 1}'s frames come as {width}x{height} shared textures"
            end = time.time() + timeout
            while time.time() < end:
                pump_messages(user32)
                if needle in read_own_log(log_dir):
                    return True
                time.sleep(0.05)
            return needle in read_own_log(log_dir)

        hr_rt, backbuf, rtv, init_info = acquire_rtv()
        report["init_rtv_hr"] = int(hr_rt)
        report["init_tex"] = list(init_info) if init_info else None
        if hr_rt < 0 or not rtv.value:
            return report

        color = (1.0, 0.0, 1.0, 1.0) if slot == 0 else (0.0, 1.0, 1.0, 1.0)
        ok_init, last_hr_init = present_frames(rtv, color, FRAMES_PER_PHASE)
        report["init_presents_ok"] = ok_init
        report["init_last_present_hr"] = last_hr_init
        # Wait for the compositor to open the initial shared ring before ResizeBuffers replaces it.
        report["init_compositor_ack"] = wait_for_compositor_surface(INIT_W, INIT_H)

        # Release back buffer references before ResizeBuffers (required by DXGI).
        com_release(rtv.value)
        rtv = ctypes.c_void_p()
        com_release(backbuf.value)
        backbuf = ctypes.c_void_p()
        com_method(ctx.value, 111, None)(ctypes.c_void_p(ctx.value))  # Flush

        hr_resize = com_method(
            swap.value,
            13,
            ctypes.c_long,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
        )(ctypes.c_void_p(swap.value), 2, RESIZE_W, RESIZE_H, DXGI_FORMAT_B8G8R8A8_UNORM, 0)
        report["resize_hr"] = int(hr_resize)
        if hr_resize < 0:
            return report

        hr_rt2, backbuf, rtv, resized_info = acquire_rtv()
        report["resized_rtv_hr"] = int(hr_rt2)
        report["resized_tex"] = list(resized_info) if resized_info else None
        if hr_rt2 < 0 or not rtv.value:
            return report

        color2 = (0.0, 1.0, 0.0, 1.0) if slot == 0 else (1.0, 1.0, 0.0, 1.0)
        ok_res, last_hr_res = present_frames(rtv, color2, FRAMES_PER_PHASE)
        report["resized_presents_ok"] = ok_res
        report["resized_last_present_hr"] = last_hr_res
        # Wait for the compositor to open the resized shared ring before DestroyWindow drops handles.
        report["resized_compositor_ack"] = wait_for_compositor_surface(RESIZE_W, RESIZE_H)
    finally:
        com_release(rtv.value)
        com_release(backbuf.value)
        com_release(swap.value)
        com_release(ctx.value)
        com_release(dev.value)
        report["destroyed"] = bool(user32.DestroyWindow(hwnd))
        pump_messages(user32)

    return report


if ROLE == "G":
    phase_dir = os.environ["PPTEST_PHASE_DIR"]
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    try:
        res = run_warp_game()
    except Exception:
        res = {"slot": slot, "pid": os.getpid(), "error": traceback.format_exc()}
    write_json_atomic(os.path.join(phase_dir, f"warp-{slot}.json"), res)
    # Stay alive briefly so the driver can verify Close all tears down both games cleanly.
    time.sleep(60)
    sys.exit(0)


# ---- Role A: driver ----

from _common import Harness  # noqa: E402

_H = Harness(DIR, ROLE)
_H.install_excepthook()
log, check, finish, skip = _H.log, _H.check, _H.finish, _H.skip

k32 = open_k32_session_api()

pp = os.environ.get("PPTEST_PEERPARTY")
if not pp or not os.path.exists(pp):
    skip("no peerparty.exe to test (PPTEST_PEERPARTY)")

# Copy the script into the work folder so player 2's save redirection never hides it.
GAME = copy_probe_scripts(HERE, DIR, "warp_capture_game.py")

ACTIVE_SESSIONS = []


def cleanup_sessions():
    for proc in ACTIVE_SESSIONS:
        if proc.poll() is None:
            proc.kill()


atexit.register(cleanup_sessions)


def check_d3d11_reports(label, reports, virtual_swapchain):
    # D3D11 virtual swapchains allocate 8-bit UNORM backbuffers as _TYPELESS when
    # d3d11_views hooks are armed (matching real DXGI sRGB-view semantics).
    expected_formats = (
        (DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM)
        if virtual_swapchain
        else (DXGI_FORMAT_B8G8R8A8_UNORM,)
    )
    for s in (0, 1):
        r = reports.get(s, {})
        check(
            f"{label}: player {s + 1} hooks armed before swapchain", r.get("hooks_ready") is True, r
        )
        check(
            f"{label}: player {s + 1} WARP D3D11CreateDeviceAndSwapChain succeeded",
            r.get("create_hr", -1) >= 0 and r.get("init_rtv_hr", -1) >= 0,
            r,
        )
        check(
            f"{label}: player {s + 1} presented {FRAMES_PER_PHASE} frames at {INIT_W}x{INIT_H}",
            r.get("init_tex") in ([INIT_W, INIT_H, f] for f in expected_formats)
            and r.get("init_presents_ok") == FRAMES_PER_PHASE,
            r,
        )
        check(
            f"{label}: player {s + 1} ResizeBuffers to {RESIZE_W}x{RESIZE_H} succeeded",
            r.get("resize_hr", -1) >= 0
            and r.get("resized_tex") in ([RESIZE_W, RESIZE_H, f] for f in expected_formats),
            r,
        )
        check(
            f"{label}: player {s + 1} presented {FRAMES_PER_PHASE} frames at {RESIZE_W}x{RESIZE_H}",
            r.get("resized_presents_ok") == FRAMES_PER_PHASE,
            r,
        )
        check(f"{label}: player {s + 1} destroyed window cleanly", r.get("destroyed") is True, r)


def run_capture_phase(label, virtual_swapchain):
    # Virtual DXGI swapchain reports typed B8G8R8A8_UNORM (87); D3d11Capture copy-capture
    # allocates typeless B8G8R8A8_TYPELESS (90) so the compositor can bind UNORM or sRGB views.
    expected_ring_fmt = (
        DXGI_FORMAT_B8G8R8A8_UNORM if virtual_swapchain else DXGI_FORMAT_B8G8R8A8_TYPELESS
    )
    run_warp_capture_phase(
        _H,
        k32,
        pp,
        GAME,
        DIR,
        ACTIVE_SESSIONS,
        label=label,
        api_label="WARP D3D11/DXGI",
        report_prefix="warp",
        virtual_swapchain=virtual_swapchain,
        init_w=INIT_W,
        init_h=INIT_H,
        resize_w=RESIZE_W,
        resize_h=RESIZE_H,
        frames_per_phase=FRAMES_PER_PHASE,
        expected_ring_fmt=expected_ring_fmt,
        virtual_log_needle="video: created zero-copy virtual DXGI swapchain (d3d11)",
        check_reports=check_d3d11_reports,
    )


run_capture_phase("virtual", virtual_swapchain=True)
run_capture_phase("copy", virtual_swapchain=False)
finish(before_exit=cleanup_sessions)
