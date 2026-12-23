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
import glob
import json
import os
import shutil
import subprocess
import sys
import time
import traceback

DIR = os.environ["PPTEST_DIR"]
ROLE = sys.argv[1]
HERE = os.path.abspath(__file__)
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


def interpreter():
    """pythonw beside python: no console window of its own on screen."""
    w = os.path.join(os.path.dirname(sys.executable), "pythonw.exe")
    return w if os.path.exists(w) else sys.executable


class GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]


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


WNDPROC = ctypes.WINFUNCTYPE(
    ctypes.c_ssize_t,
    ctypes.c_void_p,
    ctypes.c_uint32,
    ctypes.c_size_t,
    ctypes.c_ssize_t,
)


class WNDCLASSEXW(ctypes.Structure):
    _fields_ = [
        ("cbSize", ctypes.c_uint32),
        ("style", ctypes.c_uint32),
        ("lpfnWndProc", WNDPROC),
        ("cbClsExtra", ctypes.c_int),
        ("cbWndExtra", ctypes.c_int),
        ("hInstance", ctypes.c_void_p),
        ("hIcon", ctypes.c_void_p),
        ("hCursor", ctypes.c_void_p),
        ("hbrBackground", ctypes.c_void_p),
        ("lpszMenuName", ctypes.c_wchar_p),
        ("lpszClassName", ctypes.c_wchar_p),
        ("hIconSm", ctypes.c_void_p),
    ]


class POINT(ctypes.Structure):
    _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]


class MSG(ctypes.Structure):
    _fields_ = [
        ("hwnd", ctypes.c_void_p),
        ("message", ctypes.c_uint32),
        ("wParam", ctypes.c_size_t),
        ("lParam", ctypes.c_ssize_t),
        ("time", ctypes.c_uint32),
        ("pt", POINT),
    ]


def com_method(ptr, slot, restype, *argtypes):
    vtbl = ctypes.cast(ctypes.c_void_p(ptr), ctypes.POINTER(ctypes.c_void_p))[0]
    fn_ptr = ctypes.cast(ctypes.c_void_p(vtbl), ctypes.POINTER(ctypes.c_void_p))[slot]
    return ctypes.WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)(fn_ptr)


def com_release(ptr):
    if ptr:
        com_method(ptr, 2, ctypes.c_uint32)(ctypes.c_void_p(ptr))


def read_own_log(log_dir):
    out = []
    for path in glob.glob(os.path.join(log_dir, f"*-{os.getpid()}.log")):
        try:
            with open(path, encoding="utf-8", errors="replace") as fh:
                out.append(fh.read())
        except OSError:
            pass
    return "".join(out)


def pump_messages(user32):
    msg = MSG()
    while user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 1):
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))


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

    deadline = time.time() + 15.0
    hooks_ready = False
    while time.time() < deadline:
        text = read_own_log(log_dir)
        text_lower = text.lower()
        if "video: frames for the session's window on (shared textures)" in text and (
            "video: d3d11.dll loaded in a split-screen copy" in text_lower
            or "DXGI fullscreen calls hooked" in text
        ):
            hooks_ready = True
            break
        time.sleep(0.05)
    report["hooks_ready"] = hooks_ready

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.GetModuleHandleW.restype = ctypes.c_void_p
    kernel32.GetModuleHandleW.argtypes = [ctypes.c_wchar_p]

    user32.DefWindowProcW.restype = ctypes.c_ssize_t
    user32.DefWindowProcW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_size_t,
        ctypes.c_ssize_t,
    ]
    user32.RegisterClassExW.restype = ctypes.c_uint16
    user32.RegisterClassExW.argtypes = [ctypes.POINTER(WNDCLASSEXW)]
    user32.CreateWindowExW.restype = ctypes.c_void_p
    user32.CreateWindowExW.argtypes = [
        ctypes.c_uint32,
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ]
    user32.DestroyWindow.restype = ctypes.c_int
    user32.DestroyWindow.argtypes = [ctypes.c_void_p]
    user32.PeekMessageW.restype = ctypes.c_int
    user32.PeekMessageW.argtypes = [
        ctypes.POINTER(MSG),
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_uint32,
    ]
    user32.TranslateMessage.argtypes = [ctypes.POINTER(MSG)]
    user32.DispatchMessageW.argtypes = [ctypes.POINTER(MSG)]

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
            present_fn = com_method(
                swap.value, 8, ctypes.c_long, ctypes.c_uint32, ctypes.c_uint32
            )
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
    report_path = os.path.join(phase_dir, f"warp-{slot}.json")
    tmp_path = report_path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as fh:
        json.dump(res, fh)
    os.replace(tmp_path, report_path)
    # Stay alive briefly so the driver can verify Close all tears down both games cleanly.
    time.sleep(60)
    sys.exit(0)


# ---- Role A: driver ----

RESULTS = []


def log(*a):
    with open(os.path.join(DIR, f"{ROLE}.log"), "a", encoding="utf-8") as fh:
        fh.write(" ".join(str(x) for x in a) + "\n")


def _crash(kind, value, tb):
    log("FAIL exception", "".join(traceback.format_exception(kind, value, tb)))
    with open(os.path.join(DIR, f"{ROLE}.result"), "w", encoding="utf-8") as fh:
        fh.write("failed")
    os._exit(1)


sys.excepthook = _crash


def check(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    log("PASS" if ok else "FAIL", name, detail)


def finish():
    bad = [n for n, ok in RESULTS if not ok]
    log("RESULT", "ok" if not bad else "failed: " + ", ".join(bad))
    with open(os.path.join(DIR, f"{ROLE}.result"), "w", encoding="utf-8") as fh:
        fh.write("ok" if not bad else "failed: " + ", ".join(bad))
    sys.exit(0 if not bad else 1)


k32 = ctypes.WinDLL("kernel32", use_last_error=True)
k32.OpenProcess.restype = ctypes.c_void_p
k32.OpenEventW.restype = ctypes.c_void_p


def alive(pid):
    h = k32.OpenProcess(0x1000, False, pid)
    if not h:
        return False
    code = ctypes.c_ulong()
    ok = k32.GetExitCodeProcess(ctypes.c_void_p(h), ctypes.byref(code))
    k32.CloseHandle(ctypes.c_void_p(h))
    return bool(ok) and code.value == 259


def wait_for(pred, until):
    while time.time() < until:
        if pred():
            return True
        time.sleep(0.15)
    return pred()


pp = os.environ.get("PPTEST_PEERPARTY")
if not pp or not os.path.exists(pp):
    log("SKIP no peerparty.exe to test (PPTEST_PEERPARTY)")
    finish()

# Copy the script into the work folder so player 2's save redirection never hides it.
GAME = os.path.join(DIR, "warp_capture_game.py")
shutil.copyfile(HERE, GAME)

ACTIVE_SESSIONS = []


def cleanup_sessions():
    for proc in ACTIVE_SESSIONS:
        if proc.poll() is None:
            proc.kill()


atexit.register(cleanup_sessions)


def run_capture_phase(label, virtual_swapchain):
    before_failures = sum(1 for _, ok in RESULTS if not ok)
    phase_dir = os.path.join(DIR, f"phase-{label}")
    logs = os.path.join(phase_dir, "logs")
    data = os.path.join(phase_dir, "data")
    os.makedirs(logs, exist_ok=True)
    os.makedirs(data, exist_ok=True)

    env = dict(os.environ)
    env["PEERPARTY_SESSION_HIDDEN"] = "1"
    env["PEERPARTY_DATA_DIR"] = data
    env["PEERPARTY_GAME_ROOT"] = os.path.dirname(interpreter())
    env["PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN"] = "1" if virtual_swapchain else "0"
    env["PPTEST_PHASE_DIR"] = phase_dir
    env["PPTEST_LOG_DIR"] = logs

    args = [
        pp,
        "--split-screen",
        "--instances",
        "2",
        "--set",
        "overlay=off",
        "--set",
        "toasts=off",
        "--set",
        "voice=off",
        "--log-dir",
        logs,
        interpreter(),
        GAME,
        "G",
    ]
    err_path = os.path.join(phase_dir, "peerparty.err")
    err_fh = open(err_path, "w", encoding="utf-8")
    session = subprocess.Popen(
        args,
        env=env,
        stderr=err_fh,
        stdout=subprocess.DEVNULL,
        creationflags=NO_WINDOW,
        cwd=phase_dir,
    )
    ACTIVE_SESSIONS.append(session)
    log(f"{label}: session pid {session.pid}")

    done = wait_for(
        lambda: all(os.path.exists(os.path.join(phase_dir, f"warp-{s}.json")) for s in (0, 1)),
        time.time() + 45.0,
    )
    check(f"{label}: both players completed WARP D3D11/DXGI cycle", done, sorted(os.listdir(phase_dir)))

    reports = {}
    for s in (0, 1):
        p = os.path.join(phase_dir, f"warp-{s}.json")
        if os.path.exists(p):
            try:
                with open(p, encoding="utf-8") as fh:
                    reports[s] = json.load(fh)
            except (OSError, ValueError) as exc:
                reports[s] = {"error": repr(exc)}

    # D3D11 virtual swapchains allocate 8-bit UNORM backbuffers as _TYPELESS when
    # d3d11_views hooks are armed (matching real DXGI sRGB-view semantics).
    expected_formats = (
        (DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM)
        if virtual_swapchain
        else (DXGI_FORMAT_B8G8R8A8_UNORM,)
    )
    for s in (0, 1):
        r = reports.get(s, {})
        check(f"{label}: player {s + 1} hooks armed before swapchain", r.get("hooks_ready") is True, r)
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

    # Trigger Close all and verify clean session + child teardown.
    ev = k32.OpenEventW(0x0002, False, f"Local\\peerparty-close-{session.pid}")
    check(f"{label}: session listens for Close all", bool(ev))
    asked = time.time()
    if ev:
        k32.SetEvent(ctypes.c_void_p(ev))
        k32.CloseHandle(ctypes.c_void_p(ev))
    try:
        try:
            rc = session.wait(timeout=25)
        except subprocess.TimeoutExpired:
            rc = None
            session.kill()
            try:
                session.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
    finally:
        err_fh.close()
    took = time.time() - asked
    check(f"{label}: session exited cleanly after Close all", rc is not None and took < 20, f"rc={rc} {took:.1f}s")

    pids = [reports[s]["pid"] for s in (0, 1) if "pid" in reports.get(s, {})]
    check(f"{label}: both games ended after Close all", len(pids) == 2 and not any(alive(p) for p in pids), pids)

    session_err = open(err_path, encoding="utf-8", errors="replace").read()
    check(
        f"{label}: compositor accepted shared textures without fallback",
        "couldn't be shared with the window" not in session_err,
        session_err[-400:] if "couldn't be shared with the window" in session_err else "",
    )

    # Virtual DXGI swapchain reports typed B8G8R8A8_UNORM (87); D3d11Capture copy-capture
    # allocates typeless B8G8R8A8_TYPELESS (90) so the compositor can bind UNORM or sRGB views.
    expected_ring_fmt = DXGI_FORMAT_B8G8R8A8_UNORM if virtual_swapchain else 90
    for s in (0, 1):
        pid = reports.get(s, {}).get("pid")
        own = "".join(
            open(f, encoding="utf-8", errors="replace").read()
            for f in glob.glob(os.path.join(logs, f"*-{pid}.log"))
        )
        if virtual_swapchain:
            check(
                f"{label}: player {s + 1} created zero-copy virtual DXGI swapchain",
                "video: created zero-copy virtual DXGI swapchain (d3d11)" in own,
                f"pid={pid}",
            )
        else:
            check(
                f"{label}: player {s + 1} used real DXGI swapchain (virtual disabled)",
                "video: created zero-copy virtual DXGI swapchain" not in own,
                f"pid={pid}",
            )
            check(
                f"{label}: player {s + 1} hooked ResizeBuffers to {RESIZE_W}x{RESIZE_H}",
                f"video: the game resizes its swap chain's buffers to {RESIZE_W}x{RESIZE_H}" in own,
                f"pid={pid}",
            )
            check(
                f"{label}: player {s + 1} released swapchain state on window destroy",
                "destroyed: released" in own and "swap chain state(s)" in own,
                f"pid={pid}",
            )
        check(
            f"{label}: player {s + 1} reported {INIT_W}x{INIT_H} shared capture ring",
            f"video: frames for the session's window in {INIT_W}x{INIT_H} textures (format {expected_ring_fmt}," in own,
            f"pid={pid}",
        )
        check(
            f"{label}: player {s + 1} reported {RESIZE_W}x{RESIZE_H} shared capture ring after resize",
            f"video: frames for the session's window in {RESIZE_W}x{RESIZE_H} textures (format {expected_ring_fmt}," in own,
            f"pid={pid}",
        )
        check(
            f"{label}: compositor drew player {s + 1}'s {INIT_W}x{INIT_H} and {RESIZE_W}x{RESIZE_H} shared textures",
            f"session: player {s + 1}'s frames come as {INIT_W}x{INIT_H} shared textures" in own
            and f"session: player {s + 1}'s frames come as {RESIZE_W}x{RESIZE_H} shared textures" in own,
            f"pid={pid}",
        )

    after_failures = sum(1 for _, ok in RESULTS if not ok)
    if after_failures > before_failures:
        log(f"--- {label} peerparty.err tail ---")
        log(session_err[-1200:])
        for f in sorted(glob.glob(os.path.join(logs, "*.log"))):
            log(f"--- {label} {os.path.basename(f)} ---")
            text = open(f, encoding="utf-8", errors="replace").read()
            video_lines = [ln for ln in text.splitlines() if "video:" in ln or "session:" in ln]
            log("\n".join(video_lines[-40:]))


run_capture_phase("virtual", virtual_swapchain=True)
run_capture_phase("copy", virtual_swapchain=False)
finish()
