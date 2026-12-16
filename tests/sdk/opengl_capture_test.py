"""Headless Windows software GDI OpenGL capture probe for CI and local testing:
run as `run_pair.ps1 opengl_capture_test.py -Roles A -Direct` (PPTEST_PEERPARTY = the
peerparty.exe to test). Needs no hardware GPU and no SDK DLLs.

Role A is the driver, run without PeerParty: it runs a short two-player split-screen
session with `PEERPARTY_SESSION_HIDDEN=1` (so nothing covers the screen). Each injected
Win32 window process (role G) uses Windows' built-in software GDI `opengl32.dll`
(`ChoosePixelFormat`, `SetPixelFormat`, `wglCreateContext`, `wglMakeCurrent`,
`glClear`, `SwapBuffers`) to render frames at an initial window size and after resizing,
verifying that `hook_video`'s OpenGL capture path hooks `SwapBuffers`, captures real
rendered frames into the shared-memory frame ring, delivers them to the session
compositor across resize, and tears down cleanly on `Close all`.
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

CS_OWNDC = 0x0020
WS_OVERLAPPEDWINDOW = 0x00CF0000
SWP_NOMOVE = 0x0002
SWP_NOZORDER = 0x0004
SWP_NOACTIVATE = 0x0010

PFD_DOUBLEBUFFER = 0x00000001
PFD_DRAW_TO_WINDOW = 0x00000004
PFD_SUPPORT_OPENGL = 0x00000020
PFD_TYPE_RGBA = 0
PFD_MAIN_PLANE = 0

GL_COLOR_BUFFER_BIT = 0x00004000
DXGI_FORMAT_B8G8R8A8_TYPELESS = 90

INIT_W, INIT_H = 320, 240
RESIZE_W, RESIZE_H = 480, 360
FRAMES_PER_PHASE = 15


def interpreter():
    """pythonw beside python: no console window of its own on screen."""
    w = os.path.join(os.path.dirname(sys.executable), "pythonw.exe")
    return w if os.path.exists(w) else sys.executable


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


class RECT(ctypes.Structure):
    _fields_ = [
        ("left", ctypes.c_long),
        ("top", ctypes.c_long),
        ("right", ctypes.c_long),
        ("bottom", ctypes.c_long),
    ]


class MSG(ctypes.Structure):
    _fields_ = [
        ("hwnd", ctypes.c_void_p),
        ("message", ctypes.c_uint32),
        ("wParam", ctypes.c_size_t),
        ("lParam", ctypes.c_ssize_t),
        ("time", ctypes.c_uint32),
        ("pt", POINT),
    ]


class PIXELFORMATDESCRIPTOR(ctypes.Structure):
    _fields_ = [
        ("nSize", ctypes.c_uint16),
        ("nVersion", ctypes.c_uint16),
        ("dwFlags", ctypes.c_uint32),
        ("iPixelType", ctypes.c_uint8),
        ("cColorBits", ctypes.c_uint8),
        ("cRedBits", ctypes.c_uint8),
        ("cRedShift", ctypes.c_uint8),
        ("cGreenBits", ctypes.c_uint8),
        ("cGreenShift", ctypes.c_uint8),
        ("cBlueBits", ctypes.c_uint8),
        ("cBlueShift", ctypes.c_uint8),
        ("cAlphaBits", ctypes.c_uint8),
        ("cAlphaShift", ctypes.c_uint8),
        ("cAccumBits", ctypes.c_uint8),
        ("cAccumRedBits", ctypes.c_uint8),
        ("cAccumGreenBits", ctypes.c_uint8),
        ("cAccumBlueBits", ctypes.c_uint8),
        ("cAccumAlphaBits", ctypes.c_uint8),
        ("cDepthBits", ctypes.c_uint8),
        ("cStencilBits", ctypes.c_uint8),
        ("cAuxBuffers", ctypes.c_uint8),
        ("iLayerType", ctypes.c_uint8),
        ("bReserved", ctypes.c_uint8),
        ("dwLayerMask", ctypes.c_uint32),
        ("dwVisibleMask", ctypes.c_uint32),
        ("dwDamageMask", ctypes.c_uint32),
    ]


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


def window_size_for_client(user32, client_w, client_h):
    r = RECT(0, 0, client_w, client_h)
    user32.AdjustWindowRectEx(ctypes.byref(r), WS_OVERLAPPEDWINDOW, 0, 0)
    return int(r.right - r.left), int(r.bottom - r.top)


def client_dims(user32, hwnd):
    r = RECT()
    if not user32.GetClientRect(hwnd, ctypes.byref(r)):
        return 0, 0
    return int(r.right - r.left), int(r.bottom - r.top)


def run_opengl_game():
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    log_dir = os.environ["PPTEST_LOG_DIR"]
    report = {"slot": slot, "pid": os.getpid()}

    # Load opengl32.dll so the hook's module watcher installs the OpenGL swap detours,
    # then wait until both the capture IPC link and OpenGL swap hooks are armed.
    opengl32 = ctypes.WinDLL("opengl32", use_last_error=True)
    gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)

    deadline = time.time() + 15.0
    hooks_ready = False
    while time.time() < deadline:
        text = read_own_log(log_dir)
        if (
            "video: frames for the session's window on (" in text
            and "present: OpenGL's swaps hooked" in text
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
    user32.AdjustWindowRectEx.restype = ctypes.c_int
    user32.AdjustWindowRectEx.argtypes = [
        ctypes.POINTER(RECT),
        ctypes.c_uint32,
        ctypes.c_int,
        ctypes.c_uint32,
    ]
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
    user32.SetWindowPos.restype = ctypes.c_int
    user32.SetWindowPos.argtypes = [
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_uint32,
    ]
    user32.GetClientRect.restype = ctypes.c_int
    user32.GetClientRect.argtypes = [ctypes.c_void_p, ctypes.POINTER(RECT)]
    user32.GetDC.restype = ctypes.c_void_p
    user32.GetDC.argtypes = [ctypes.c_void_p]
    user32.ReleaseDC.restype = ctypes.c_int
    user32.ReleaseDC.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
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

    gdi32.ChoosePixelFormat.restype = ctypes.c_int
    gdi32.ChoosePixelFormat.argtypes = [ctypes.c_void_p, ctypes.POINTER(PIXELFORMATDESCRIPTOR)]
    gdi32.DescribePixelFormat.restype = ctypes.c_int
    gdi32.DescribePixelFormat.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_uint32,
        ctypes.POINTER(PIXELFORMATDESCRIPTOR),
    ]
    gdi32.SetPixelFormat.restype = ctypes.c_int
    gdi32.SetPixelFormat.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.POINTER(PIXELFORMATDESCRIPTOR),
    ]
    gdi32.SwapBuffers.restype = ctypes.c_int
    gdi32.SwapBuffers.argtypes = [ctypes.c_void_p]

    opengl32.wglCreateContext.restype = ctypes.c_void_p
    opengl32.wglCreateContext.argtypes = [ctypes.c_void_p]
    opengl32.wglMakeCurrent.restype = ctypes.c_int
    opengl32.wglMakeCurrent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    opengl32.wglDeleteContext.restype = ctypes.c_int
    opengl32.wglDeleteContext.argtypes = [ctypes.c_void_p]
    opengl32.glViewport.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int]
    opengl32.glClearColor.argtypes = [
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_float,
    ]
    opengl32.glClear.argtypes = [ctypes.c_uint32]
    opengl32.glFinish.argtypes = []

    @WNDPROC
    def wndproc(h, msg, wparam, lparam):
        return user32.DefWindowProcW(h, msg, wparam, lparam)

    hinst = kernel32.GetModuleHandleW(None)
    cls_name = f"PeerPartyOpenGLProbe_{os.getpid()}_{slot}"
    wc = WNDCLASSEXW()
    wc.cbSize = ctypes.sizeof(WNDCLASSEXW)
    wc.style = CS_OWNDC
    wc.lpfnWndProc = wndproc
    wc.hInstance = hinst
    wc.lpszClassName = cls_name
    atom = user32.RegisterClassExW(ctypes.byref(wc))
    report["register_class"] = bool(atom)

    win_w, win_h = window_size_for_client(user32, INIT_W, INIT_H)
    hwnd = user32.CreateWindowExW(
        0,
        cls_name,
        f"PeerParty OpenGL Probe {slot + 1}",
        WS_OVERLAPPEDWINDOW,
        0,
        0,
        win_w,
        win_h,
        None,
        None,
        hinst,
        None,
    )
    report["hwnd"] = int(hwnd or 0)
    if not hwnd:
        report["error"] = f"CreateWindowExW failed: {ctypes.get_last_error()}"
        return report

    dc = user32.GetDC(hwnd)
    hglrc = None
    try:
        if not dc:
            report["error"] = "GetDC failed"
            return report

        pfd = PIXELFORMATDESCRIPTOR()
        pfd.nSize = ctypes.sizeof(PIXELFORMATDESCRIPTOR)
        pfd.nVersion = 1
        pfd.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER
        pfd.iPixelType = PFD_TYPE_RGBA
        pfd.cColorBits = 32
        pfd.cDepthBits = 24
        pfd.iLayerType = PFD_MAIN_PLANE

        fmt = int(gdi32.ChoosePixelFormat(dc, ctypes.byref(pfd)))
        report["pixel_format"] = fmt
        if fmt <= 0:
            report["error"] = f"ChoosePixelFormat failed: {ctypes.get_last_error()}"
            return report
        gdi32.DescribePixelFormat(dc, fmt, ctypes.sizeof(PIXELFORMATDESCRIPTOR), ctypes.byref(pfd))
        set_ok = bool(gdi32.SetPixelFormat(dc, fmt, ctypes.byref(pfd)))
        report["set_pixel_format"] = set_ok
        if not set_ok:
            report["error"] = f"SetPixelFormat failed: {ctypes.get_last_error()}"
            return report

        hglrc = opengl32.wglCreateContext(dc)
        report["wgl_create_ctx"] = bool(hglrc)
        if not hglrc:
            report["error"] = f"wglCreateContext failed: {ctypes.get_last_error()}"
            return report

        mc_ok = bool(opengl32.wglMakeCurrent(dc, hglrc))
        report["wgl_make_current"] = mc_ok
        if not mc_ok:
            report["error"] = f"wglMakeCurrent failed: {ctypes.get_last_error()}"
            return report

        def render_frames(w, h, color, count):
            ok = 0
            for _ in range(count):
                pump_messages(user32)
                opengl32.glViewport(0, 0, w, h)
                opengl32.glClearColor(*color)
                opengl32.glClear(GL_COLOR_BUFFER_BIT)
                opengl32.glFinish()
                if gdi32.SwapBuffers(dc):
                    ok += 1
                time.sleep(0.016)
            return ok

        def wait_for_compositor_surface(width, height, timeout=10.0):
            needle = f"session: player {slot + 1}'s frames come as {width}x{height} shared textures"
            end = time.time() + timeout
            while time.time() < end:
                pump_messages(user32)
                if needle in read_own_log(log_dir):
                    return True
                time.sleep(0.05)
            return needle in read_own_log(log_dir)

        init_w, init_h = client_dims(user32, hwnd)
        report["init_size"] = [init_w, init_h]
        color1 = (1.0, 0.0, 1.0, 1.0) if slot == 0 else (0.0, 1.0, 1.0, 1.0)
        report["init_swaps_ok"] = render_frames(init_w, init_h, color1, FRAMES_PER_PHASE)
        report["init_compositor_ack"] = wait_for_compositor_surface(init_w, init_h)

        # Resize window and verify OpenGL capture adapts to the new client dimensions.
        rw, rh = window_size_for_client(user32, RESIZE_W, RESIZE_H)
        report["resize_ok"] = bool(
            user32.SetWindowPos(
                hwnd, None, 0, 0, rw, rh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE
            )
        )
        pump_messages(user32)
        res_w, res_h = client_dims(user32, hwnd)
        report["resized_size"] = [res_w, res_h]
        color2 = (0.0, 1.0, 0.0, 1.0) if slot == 0 else (1.0, 1.0, 0.0, 1.0)
        report["resized_swaps_ok"] = render_frames(res_w, res_h, color2, FRAMES_PER_PHASE)
        report["resized_compositor_ack"] = wait_for_compositor_surface(res_w, res_h)
    finally:
        if hglrc:
            opengl32.wglMakeCurrent(None, None)
            opengl32.wglDeleteContext(hglrc)
        if dc:
            user32.ReleaseDC(hwnd, dc)
        report["destroyed"] = bool(user32.DestroyWindow(hwnd))
        pump_messages(user32)

    return report


if ROLE == "G":
    phase_dir = os.environ["PPTEST_PHASE_DIR"]
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    try:
        res = run_opengl_game()
    except Exception:
        res = {"slot": slot, "pid": os.getpid(), "error": traceback.format_exc()}
    report_path = os.path.join(phase_dir, f"gl-{slot}.json")
    tmp_path = report_path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as fh:
        json.dump(res, fh)
    os.replace(tmp_path, report_path)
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

GAME = os.path.join(DIR, "opengl_capture_game.py")
shutil.copyfile(HERE, GAME)

ACTIVE_SESSIONS = []


def cleanup_sessions():
    for proc in ACTIVE_SESSIONS:
        if proc.poll() is None:
            proc.kill()


atexit.register(cleanup_sessions)

phase_dir = os.path.join(DIR, "phase-opengl")
logs = os.path.join(phase_dir, "logs")
data = os.path.join(phase_dir, "data")
os.makedirs(logs, exist_ok=True)
os.makedirs(data, exist_ok=True)

env = dict(os.environ)
env["PEERPARTY_SESSION_HIDDEN"] = "1"
env["PEERPARTY_DATA_DIR"] = data
env["PEERPARTY_GAME_ROOT"] = os.path.dirname(interpreter())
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
log(f"session pid {session.pid}")

done = wait_for(
    lambda: all(os.path.exists(os.path.join(phase_dir, f"gl-{s}.json")) for s in (0, 1)),
    time.time() + 45.0,
)
check("both players completed OpenGL capture cycle", done, sorted(os.listdir(phase_dir)))

reports = {}
for s in (0, 1):
    p = os.path.join(phase_dir, f"gl-{s}.json")
    if os.path.exists(p):
        try:
            with open(p, encoding="utf-8") as fh:
                reports[s] = json.load(fh)
        except (OSError, ValueError) as exc:
            reports[s] = {"error": repr(exc)}

for s in (0, 1):
    r = reports.get(s, {})
    init_sz = r.get("init_size") or [0, 0]
    res_sz = r.get("resized_size") or [0, 0]
    check(f"player {s + 1} OpenGL hooks armed before context creation", r.get("hooks_ready") is True, r)
    check(
        f"player {s + 1} software GDI OpenGL context created and made current",
        r.get("pixel_format", 0) > 0
        and r.get("set_pixel_format") is True
        and r.get("wgl_create_ctx") is True
        and r.get("wgl_make_current") is True,
        r,
    )
    check(
        f"player {s + 1} rendered {FRAMES_PER_PHASE} OpenGL frames at initial size",
        init_sz[0] > 0 and init_sz[1] > 0 and r.get("init_swaps_ok") == FRAMES_PER_PHASE,
        r,
    )
    check(
        f"player {s + 1} resized and rendered {FRAMES_PER_PHASE} OpenGL frames",
        r.get("resize_ok") is True
        and res_sz[0] > 0
        and res_sz[1] > 0
        and r.get("resized_swaps_ok") == FRAMES_PER_PHASE,
        r,
    )
    check(f"player {s + 1} destroyed window cleanly", r.get("destroyed") is True, r)

# Trigger Close all and verify clean session + child teardown.
ev = k32.OpenEventW(0x0002, False, f"Local\\peerparty-close-{session.pid}")
check("session listens for Close all", bool(ev))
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
check("session exited cleanly after Close all", rc is not None and took < 20, f"rc={rc} {took:.1f}s")

pids = [reports[s]["pid"] for s in (0, 1) if "pid" in reports.get(s, {})]
check("both games ended after Close all", len(pids) == 2 and not any(alive(p) for p in pids), pids)

session_err = open(err_path, encoding="utf-8", errors="replace").read()
check(
    "compositor accepted shared textures without fallback",
    "couldn't be shared with the window" not in session_err,
    session_err[-400:] if "couldn't be shared with the window" in session_err else "",
)

for s in (0, 1):
    r = reports.get(s, {})
    pid = r.get("pid")
    init_w, init_h = r.get("init_size") or [0, 0]
    res_w, res_h = r.get("resized_size") or [0, 0]
    own = "".join(
        open(f, encoding="utf-8", errors="replace").read()
        for f in glob.glob(os.path.join(logs, f"*-{pid}.log"))
    )
    check(
        f"player {s + 1} hooked OpenGL swaps",
        "present: OpenGL's swaps hooked" in own,
        f"pid={pid}",
    )
    check(
        f"player {s + 1} reported {init_w}x{init_h} OpenGL capture ring",
        f"video: frames for the session's window in {init_w}x{init_h} textures (format {DXGI_FORMAT_B8G8R8A8_TYPELESS}," in own
        and "opengl" in own,
        f"pid={pid}",
    )
    check(
        f"player {s + 1} reported {res_w}x{res_h} OpenGL capture ring after resize",
        f"video: frames for the session's window in {res_w}x{res_h} textures (format {DXGI_FORMAT_B8G8R8A8_TYPELESS}," in own,
        f"pid={pid}",
    )
    check(
        f"player {s + 1} compositor drew {init_w}x{init_h} and {res_w}x{res_h} shared textures",
        f"session: player {s + 1}'s frames come as {init_w}x{init_h} shared textures" in own
        and f"session: player {s + 1}'s frames come as {res_w}x{res_h} shared textures" in own,
        f"pid={pid}",
    )

if any(not ok for _, ok in RESULTS):
    log("--- peerparty.err tail ---")
    log(session_err[-1200:])
    for f in sorted(glob.glob(os.path.join(logs, "*.log"))):
        log(f"--- {os.path.basename(f)} ---")
        text = open(f, encoding="utf-8", errors="replace").read()
        video_lines = [ln for ln in text.splitlines() if "video:" in ln or "session:" in ln or "present:" in ln]
        log("\n".join(video_lines[-40:]))

finish()
