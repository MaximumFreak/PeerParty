"""Headless Windows hook_window / hook_input runtime probe for CI and local testing:
run as `run_pair.ps1 window_input_probe_test.py -Roles A -Direct` (PPTEST_PEERPARTY =
the peerparty.exe to test). Needs no hardware GPU, no user input, and no SDK DLLs.

Role A is the driver, run without PeerParty: it launches a two-player split-screen
session with `PEERPARTY_SESSION_HIDDEN=1`. Each injected Win32 window process (role G)
creates a real top-level window and verifies core `hook_window` and `hook_input` runtime
behavior headlessly:
  - Foreground / active / focus spoofing (`SetForegroundWindow`, `GetForegroundWindow`,
    `GetActiveWindow`, `GetFocus`) and suppression of focus-loss messages
    (`WM_KILLFOCUS`, `WM_ACTIVATE(WA_INACTIVE)`, `WM_ACTIVATEAPP(0)`, `WM_NCACTIVATE(0)`)
    while normal messages still reach the game's `WndProc`.
  - Virtual capture (`SetCapture` / `GetCapture` / `ReleaseCapture`) and suppression of
    external `WM_CAPTURECHANGED` (both null lParam while virtual capture is held and an
    external-process HWND gaining capture).
  - Global low-level hook interception (`SetWindowsHookExW` for `WH_KEYBOARD_LL` and
    `WH_MOUSE_LL` returning synthetic handles and `UnhookWindowsHookEx` cleaning them up).
  - Cursor clipping containment (`ClipCursor` / `GetClipCursor` confining to the copy's
    own clip rect and restoring virtual viewport bounds on unclip).
  - Clean window destruction and `Close all` session teardown.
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

WM_ACTIVATE = 0x0006
WM_KILLFOCUS = 0x0008
WM_ACTIVATEAPP = 0x001C
WM_NCACTIVATE = 0x0086
WM_CAPTURECHANGED = 0x0215
WM_USER_PING = 0x0400 + 42

WH_KEYBOARD_LL = 13
WH_MOUSE_LL = 14
SYNTH_HOOK_BASE = -0x50500000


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

HOOKPROC = ctypes.WINFUNCTYPE(
    ctypes.c_ssize_t,
    ctypes.c_int,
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


def run_window_input_probe():
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    log_dir = os.environ["PPTEST_LOG_DIR"]
    report = {"slot": slot, "pid": os.getpid()}

    # Wait until hook_window and hook_input have armed their entry points.
    deadline = time.time() + 15.0
    hooks_ready = False
    while time.time() < deadline:
        text = read_own_log(log_dir)
        if "window: instance " in text and "input entry points hooked" in text:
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
    user32.SendMessageW.restype = ctypes.c_ssize_t
    user32.SendMessageW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_size_t,
        ctypes.c_ssize_t,
    ]
    user32.GetForegroundWindow.restype = ctypes.c_void_p
    user32.GetActiveWindow.restype = ctypes.c_void_p
    user32.GetFocus.restype = ctypes.c_void_p
    user32.SetForegroundWindow.restype = ctypes.c_int
    user32.SetForegroundWindow.argtypes = [ctypes.c_void_p]
    user32.GetDesktopWindow.restype = ctypes.c_void_p
    user32.SetCapture.restype = ctypes.c_void_p
    user32.SetCapture.argtypes = [ctypes.c_void_p]
    user32.GetCapture.restype = ctypes.c_void_p
    user32.ReleaseCapture.restype = ctypes.c_int
    user32.SetWindowsHookExW.restype = ctypes.c_ssize_t
    user32.SetWindowsHookExW.argtypes = [
        ctypes.c_int,
        HOOKPROC,
        ctypes.c_void_p,
        ctypes.c_uint32,
    ]
    user32.UnhookWindowsHookEx.restype = ctypes.c_int
    user32.UnhookWindowsHookEx.argtypes = [ctypes.c_ssize_t]
    user32.CallNextHookEx.restype = ctypes.c_ssize_t
    user32.CallNextHookEx.argtypes = [
        ctypes.c_ssize_t,
        ctypes.c_int,
        ctypes.c_size_t,
        ctypes.c_ssize_t,
    ]
    user32.ClipCursor.restype = ctypes.c_int
    user32.ClipCursor.argtypes = [ctypes.POINTER(RECT)]
    user32.GetClipCursor.restype = ctypes.c_int
    user32.GetClipCursor.argtypes = [ctypes.POINTER(RECT)]

    focus_loss_leaked = []
    capture_changed_leaked = []
    ping_received = False

    @WNDPROC
    def wndproc(h, msg, wparam, lparam):
        nonlocal ping_received
        if msg == WM_USER_PING:
            ping_received = True
            return 0x1337
        if msg == WM_KILLFOCUS:
            focus_loss_leaked.append("WM_KILLFOCUS")
        elif msg == WM_ACTIVATE and (wparam & 0xFFFF) == 0:
            focus_loss_leaked.append("WM_ACTIVATE(0)")
        elif msg == WM_ACTIVATEAPP and wparam == 0:
            focus_loss_leaked.append("WM_ACTIVATEAPP(0)")
        elif msg == WM_NCACTIVATE and wparam == 0:
            focus_loss_leaked.append("WM_NCACTIVATE(0)")
        elif msg == WM_CAPTURECHANGED:
            capture_changed_leaked.append(int(lparam))
        return user32.DefWindowProcW(h, msg, wparam, lparam)

    hinst = kernel32.GetModuleHandleW(None)
    cls_name = f"PeerPartyWinInputProbe_{os.getpid()}_{slot}"
    wc = WNDCLASSEXW()
    wc.cbSize = ctypes.sizeof(WNDCLASSEXW)
    wc.lpfnWndProc = wndproc
    wc.hInstance = hinst
    wc.lpszClassName = cls_name
    atom = user32.RegisterClassExW(ctypes.byref(wc))
    report["register_class"] = bool(atom)

    hwnd = user32.CreateWindowExW(
        0,
        cls_name,
        f"PeerParty Win/Input Probe {slot + 1}",
        0x00CF0000,
        0,
        0,
        320,
        240,
        None,
        None,
        hinst,
        None,
    )
    hwnd_int = int(hwnd or 0)
    report["hwnd"] = hwnd_int
    if not hwnd_int:
        report["error"] = f"CreateWindowExW failed: {ctypes.get_last_error()}"
        return report

    try:
        pump_messages(user32)

        # 1. Sanity check: non-suppressed messages still reach our WndProc.
        ping_ret = int(user32.SendMessageW(hwnd, WM_USER_PING, 0, 0))
        report["ping_ok"] = ping_received and ping_ret == 0x1337

        # 2. Foreground / active / focus spoofing.
        report["set_fg_ok"] = bool(user32.SetForegroundWindow(hwnd))
        report["get_fg"] = int(user32.GetForegroundWindow() or 0)
        report["get_active"] = int(user32.GetActiveWindow() or 0)
        report["get_focus"] = int(user32.GetFocus() or 0)

        # 3. Focus-loss message suppression.
        user32.SendMessageW(hwnd, WM_KILLFOCUS, 0, 0)
        user32.SendMessageW(hwnd, WM_ACTIVATE, 0, 0)
        user32.SendMessageW(hwnd, WM_ACTIVATEAPP, 0, 0)
        nc_ret = int(user32.SendMessageW(hwnd, WM_NCACTIVATE, 0, 0))
        report["ncactivate_ret"] = nc_ret
        report["focus_loss_leaked"] = list(focus_loss_leaked)

        # 4. Virtual capture + external WM_CAPTURECHANGED suppression.
        user32.SetCapture(hwnd)
        report["capture_after_set"] = int(user32.GetCapture() or 0)
        desktop = int(user32.GetDesktopWindow() or 0)
        user32.SendMessageW(hwnd, WM_CAPTURECHANGED, 0, 0)
        if desktop:
            user32.SendMessageW(hwnd, WM_CAPTURECHANGED, 0, desktop)
        report["capture_after_external_msg"] = int(user32.GetCapture() or 0)
        report["capture_changed_leaked"] = list(capture_changed_leaked)
        report["release_capture_ok"] = bool(user32.ReleaseCapture())
        report["capture_after_release"] = int(user32.GetCapture() or 0)

        # 5. Global low-level hook interception (WH_KEYBOARD_LL and WH_MOUSE_LL).
        @HOOKPROC
        def ll_hook_proc(code, wparam, lparam):
            return user32.CallNextHookEx(0, code, wparam, lparam)

        hk_kbd = int(user32.SetWindowsHookExW(WH_KEYBOARD_LL, ll_hook_proc, hinst, 0))
        hk_mouse = int(user32.SetWindowsHookExW(WH_MOUSE_LL, ll_hook_proc, hinst, 0))
        report["hk_kbd"] = hk_kbd
        report["hk_mouse"] = hk_mouse
        report["hk_kbd_synthetic"] = hk_kbd <= SYNTH_HOOK_BASE
        report["hk_mouse_synthetic"] = hk_mouse <= SYNTH_HOOK_BASE
        report["hk_distinct"] = hk_kbd != hk_mouse
        report["unhook_kbd_ok"] = bool(user32.UnhookWindowsHookEx(hk_kbd)) if hk_kbd else False
        report["unhook_mouse_ok"] = (
            bool(user32.UnhookWindowsHookEx(hk_mouse)) if hk_mouse else False
        )

        # 6. Cursor clipping containment (ClipCursor / GetClipCursor).
        want_clip = RECT(10, 20, 210, 180)
        report["clip_set_ok"] = bool(user32.ClipCursor(ctypes.byref(want_clip)))
        got_clipped = RECT()
        report["get_clip_ok"] = bool(user32.GetClipCursor(ctypes.byref(got_clipped)))
        report["clipped_rect"] = [
            int(got_clipped.left),
            int(got_clipped.top),
            int(got_clipped.right),
            int(got_clipped.bottom),
        ]
        report["clip_clear_ok"] = bool(user32.ClipCursor(None))
        got_unclipped = RECT()
        report["get_unclipped_ok"] = bool(user32.GetClipCursor(ctypes.byref(got_unclipped)))
        report["unclipped_rect"] = [
            int(got_unclipped.left),
            int(got_unclipped.top),
            int(got_unclipped.right),
            int(got_unclipped.bottom),
        ]
    finally:
        report["destroyed"] = bool(user32.DestroyWindow(hwnd))
        pump_messages(user32)

    return report


if ROLE == "G":
    phase_dir = os.environ["PPTEST_PHASE_DIR"]
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    try:
        res = run_window_input_probe()
    except Exception:
        res = {"slot": slot, "pid": os.getpid(), "error": traceback.format_exc()}
    report_path = os.path.join(phase_dir, f"winprobe-{slot}.json")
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

GAME = os.path.join(DIR, "window_input_probe_game.py")
shutil.copyfile(HERE, GAME)

ACTIVE_SESSIONS = []


def cleanup_sessions():
    for proc in ACTIVE_SESSIONS:
        if proc.poll() is None:
            proc.kill()


atexit.register(cleanup_sessions)

phase_dir = os.path.join(DIR, "phase-wininput")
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
    lambda: all(os.path.exists(os.path.join(phase_dir, f"winprobe-{s}.json")) for s in (0, 1)),
    time.time() + 45.0,
)
check("both players completed window/input probe", done, sorted(os.listdir(phase_dir)))

reports = {}
for s in (0, 1):
    p = os.path.join(phase_dir, f"winprobe-{s}.json")
    if os.path.exists(p):
        try:
            with open(p, encoding="utf-8") as fh:
                reports[s] = json.load(fh)
        except (OSError, ValueError) as exc:
            reports[s] = {"error": repr(exc)}

for s in (0, 1):
    r = reports.get(s, {})
    hwnd = r.get("hwnd", 0)
    check(f"player {s + 1} hooks armed and window created", r.get("hooks_ready") is True and hwnd != 0, r)
    check(f"player {s + 1} normal messages reach WndProc", r.get("ping_ok") is True, r)
    check(
        f"player {s + 1} foreground/active/focus spoofed to own window",
        r.get("set_fg_ok") is True
        and r.get("get_fg") == hwnd
        and r.get("get_active") == hwnd
        and r.get("get_focus") == hwnd,
        r,
    )
    check(
        f"player {s + 1} focus-loss messages suppressed",
        r.get("focus_loss_leaked") == [] and r.get("ncactivate_ret") == 1,
        r,
    )
    check(
        f"player {s + 1} virtual capture preserved across external WM_CAPTURECHANGED",
        r.get("capture_after_set") == hwnd
        and r.get("capture_after_external_msg") == hwnd
        and r.get("capture_changed_leaked") == []
        and r.get("release_capture_ok") is True
        and r.get("capture_after_release") == 0,
        r,
    )
    check(
        f"player {s + 1} WH_KEYBOARD_LL/WH_MOUSE_LL intercepted with synthetic handles",
        r.get("hk_kbd_synthetic") is True
        and r.get("hk_mouse_synthetic") is True
        and r.get("hk_distinct") is True
        and r.get("unhook_kbd_ok") is True
        and r.get("unhook_mouse_ok") is True,
        r,
    )
    clipped = r.get("clipped_rect") or [0, 0, 0, 0]
    unclipped = r.get("unclipped_rect") or [0, 0, 0, 0]
    clip_w = clipped[2] - clipped[0]
    clip_h = clipped[3] - clipped[1]
    unclip_w = unclipped[2] - unclipped[0]
    unclip_h = unclipped[3] - unclipped[1]
    check(
        f"player {s + 1} ClipCursor contained and restored on unclip",
        r.get("clip_set_ok") is True
        and r.get("get_clip_ok") is True
        and 0 < clip_w <= 200
        and 0 < clip_h <= 160
        and r.get("clip_clear_ok") is True
        and r.get("get_unclipped_ok") is True
        and unclip_w > clip_w
        and unclip_h > clip_h,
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

for s in (0, 1):
    pid = reports.get(s, {}).get("pid")
    own = "".join(
        open(f, encoding="utf-8", errors="replace").read()
        for f in glob.glob(os.path.join(logs, f"*-{pid}.log"))
    )
    check(
        f"player {s + 1} log confirmed focus wrapper and focus-loss suppression",
        "isn't told when it loses the focus" in own and "window: a focus loss (" in own,
        f"pid={pid}",
    )
    check(
        f"player {s + 1} log confirmed external WM_CAPTURECHANGED suppression",
        "window: suppressed external WM_CAPTURECHANGED" in own,
        f"pid={pid}",
    )
    check(
        f"player {s + 1} log confirmed WH_KEYBOARD_LL and WH_MOUSE_LL interception",
        "SetWindowsHookEx WH_KEYBOARD_LL" in own and "SetWindowsHookEx WH_MOUSE_LL" in own,
        f"pid={pid}",
    )
    check(
        f"player {s + 1} log confirmed ClipCursor confine and release",
        "input: the game confined its cursor to" in own and "input: the game let its cursor go" in own,
        f"pid={pid}",
    )

if any(not ok for _, ok in RESULTS):
    session_err = open(err_path, encoding="utf-8", errors="replace").read()
    log("--- peerparty.err tail ---")
    log(session_err[-1200:])
    for f in sorted(glob.glob(os.path.join(logs, "*.log"))):
        log(f"--- {os.path.basename(f)} ---")
        text = open(f, encoding="utf-8", errors="replace").read()
        relevant = [ln for ln in text.splitlines() if "window:" in ln or "input:" in ln]
        log("\n".join(relevant[-40:]))

finish()
