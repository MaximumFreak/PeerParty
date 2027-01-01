"""Shared Win32 ctypes, COM, message-pump, and log helpers for headless tests/sdk/*.py probes."""

import ctypes
import glob
import json
import os
import shutil
import subprocess
import sys
import time

NO_WINDOW = 0x08000000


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


_WINFUNCTYPE = getattr(ctypes, "WINFUNCTYPE", ctypes.CFUNCTYPE)

WNDPROC = _WINFUNCTYPE(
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


def com_method(ptr, slot, restype, *argtypes):
    vtbl = ctypes.cast(ctypes.c_void_p(ptr), ctypes.POINTER(ctypes.c_void_p))[0]
    fn_ptr = ctypes.cast(ctypes.c_void_p(vtbl), ctypes.POINTER(ctypes.c_void_p))[slot]
    return _WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)(fn_ptr)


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


def bind_probe_window_api(user32, kernel32):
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


def open_k32_session_api():
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.OpenProcess.restype = ctypes.c_void_p
    k32.OpenEventW.restype = ctypes.c_void_p
    return k32


def pid_alive(k32, pid):
    h = k32.OpenProcess(0x1000, False, pid)
    if not h:
        return False
    code = ctypes.c_ulong()
    ok = k32.GetExitCodeProcess(ctypes.c_void_p(h), ctypes.byref(code))
    k32.CloseHandle(ctypes.c_void_p(h))
    return bool(ok) and code.value == 259


def wait_for(pred, until, interval=0.15):
    while time.time() < until:
        if pred():
            return True
        time.sleep(interval)
    return pred()


def cleanup_sessions(sessions):
    """Kill any still-running session subprocesses recorded in `sessions`."""
    for proc in sessions:
        if proc.poll() is None:
            proc.kill()


def close_and_wait_session(k32, session, err_fh, *, wait_timeout=25, kill_timeout=5):
    ev = k32.OpenEventW(0x0002, False, f"Local\\peerparty-close-{session.pid}")
    asked = time.time()
    if ev:
        k32.SetEvent(ctypes.c_void_p(ev))
        k32.CloseHandle(ctypes.c_void_p(ev))
    try:
        try:
            rc = session.wait(timeout=wait_timeout)
        except subprocess.TimeoutExpired:
            rc = None
            session.kill()
            try:
                session.wait(timeout=kill_timeout)
            except subprocess.TimeoutExpired:
                pass
    finally:
        err_fh.close()
    return bool(ev), rc, time.time() - asked


def wait_for_hooks_ready(log_dir, pred, timeout=15.0, interval=0.05):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if pred(read_own_log(log_dir)):
            return True
        time.sleep(interval)
    return False


def write_json_atomic(path, data):
    tmp_path = path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as fh:
        json.dump(data, fh)
    os.replace(tmp_path, path)


def copy_probe_scripts(src_path, dest_dir, game_name):
    """Copy a probe script and `_win32_capture.py` into `dest_dir` so save redirection never hides them."""
    game = os.path.join(dest_dir, game_name)
    shutil.copyfile(src_path, game)
    shutil.copyfile(
        os.path.join(os.path.dirname(src_path), "_win32_capture.py"),
        os.path.join(dest_dir, "_win32_capture.py"),
    )
    return game


def run_warp_capture_phase(
    harness,
    k32,
    pp,
    game,
    work_dir,
    active_sessions,
    *,
    label,
    api_label,
    report_prefix,
    virtual_swapchain,
    init_w,
    init_h,
    resize_w,
    resize_h,
    expected_ring_fmt,
    virtual_log_needle,
    check_reports,
    extra_virtual_label=None,
):
    """Shared Role A driver phase for WARP D3D11/D3D12 DXGI capture probes."""
    log, check = harness.log, harness.check
    before_failures = sum(1 for ok in harness.results if not ok)
    phase_dir = os.path.join(work_dir, f"phase-{label}")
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
        game,
        "G",
    ]
    err_path = os.path.join(phase_dir, "peerparty.err")
    with open(err_path, "w", encoding="utf-8") as err_fh:
        session = subprocess.Popen(
            args,
            env=env,
            stderr=err_fh,
            stdout=subprocess.DEVNULL,
            creationflags=NO_WINDOW,
            cwd=phase_dir,
        )
        active_sessions.append(session)
        log(f"{label}: session pid {session.pid}")

        done = wait_for(
            lambda: all(
                os.path.exists(os.path.join(phase_dir, f"{report_prefix}-{s}.json")) for s in (0, 1)
            ),
            time.time() + 45.0,
        )
        check(
            f"{label}: both players completed {api_label} cycle",
            done,
            sorted(os.listdir(phase_dir)),
        )

        reports = {}
        for s in (0, 1):
            p = os.path.join(phase_dir, f"{report_prefix}-{s}.json")
            if os.path.exists(p):
                try:
                    with open(p, encoding="utf-8") as fh:
                        reports[s] = json.load(fh)
                except (OSError, ValueError) as exc:
                    reports[s] = {"error": repr(exc)}

        check_reports(label, reports, virtual_swapchain)

        listened, rc, took = close_and_wait_session(k32, session, err_fh)
    check(f"{label}: session listens for Close all", listened)
    check(
        f"{label}: session exited cleanly after Close all",
        rc is not None and took < 20,
        f"rc={rc} {took:.1f}s",
    )

    pids = [reports[s]["pid"] for s in (0, 1) if "pid" in reports.get(s, {})]
    check(
        f"{label}: both games ended after Close all",
        len(pids) == 2 and not any(pid_alive(k32, p) for p in pids),
        pids,
    )

    with open(err_path, encoding="utf-8", errors="replace") as fh:
        session_err = fh.read()
    check(
        f"{label}: compositor accepted shared textures without fallback",
        "couldn't be shared with the window" not in session_err,
        session_err[-400:] if "couldn't be shared with the window" in session_err else "",
    )

    v_label = (
        extra_virtual_label
        if extra_virtual_label is not None
        else "created zero-copy virtual DXGI swapchain"
    )
    for s in (0, 1):
        pid = reports.get(s, {}).get("pid")
        own_parts = []
        for f in glob.glob(os.path.join(logs, f"*-{pid}.log")):
            with open(f, encoding="utf-8", errors="replace") as fh:
                own_parts.append(fh.read())
        own = "".join(own_parts)
        if virtual_swapchain:
            check(
                f"{label}: player {s + 1} {v_label}",
                virtual_log_needle in own,
                f"pid={pid}",
            )
        else:
            check(
                f"{label}: player {s + 1} used real DXGI swapchain (virtual disabled)",
                "video: created zero-copy virtual DXGI swapchain" not in own,
                f"pid={pid}",
            )
            check(
                f"{label}: player {s + 1} hooked ResizeBuffers to {resize_w}x{resize_h}",
                f"video: the game resizes its swap chain's buffers to {resize_w}x{resize_h}" in own,
                f"pid={pid}",
            )
            check(
                f"{label}: player {s + 1} released swapchain state on window destroy",
                "destroyed: released" in own and "swap chain state(s)" in own,
                f"pid={pid}",
            )
        check(
            f"{label}: player {s + 1} reported {init_w}x{init_h} shared capture ring",
            f"video: frames for the session's window in {init_w}x{init_h} textures (format {expected_ring_fmt},"
            in own,
            f"pid={pid}",
        )
        check(
            f"{label}: player {s + 1} reported {resize_w}x{resize_h} shared capture ring after resize",
            f"video: frames for the session's window in {resize_w}x{resize_h} textures (format {expected_ring_fmt},"
            in own,
            f"pid={pid}",
        )
        check(
            f"{label}: compositor drew player {s + 1}'s {init_w}x{init_h} and {resize_w}x{resize_h} shared textures",
            f"session: player {s + 1}'s frames come as {init_w}x{init_h} shared textures" in own
            and f"session: player {s + 1}'s frames come as {resize_w}x{resize_h} shared textures"
            in own,
            f"pid={pid}",
        )

    after_failures = sum(1 for ok in harness.results if not ok)
    if after_failures > before_failures:
        log(f"--- {label} peerparty.err tail ---")
        log(session_err[-1200:])
        for f in sorted(glob.glob(os.path.join(logs, "*.log"))):
            log(f"--- {label} {os.path.basename(f)} ---")
            with open(f, encoding="utf-8", errors="replace") as fh:
                text = fh.read()
            video_lines = [ln for ln in text.splitlines() if "video:" in ln or "session:" in ln]
            log("\n".join(video_lines[-40:]))
