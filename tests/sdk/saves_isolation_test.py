"""Headless Windows hook_saves runtime probe for CI and local testing:
run as `run_pair.ps1 saves_isolation_test.py -Roles A -Direct` (PPTEST_PEERPARTY = the
peerparty.exe to test). Needs no hardware GPU, no user input, and no SDK DLLs.

Role A is the driver, run without PeerParty: it launches a two-player split-screen
session with `PEERPARTY_SESSION_HIDDEN=1` and isolated `PEERPARTY_DATA_DIR`. Both
injected copies (slot 0 / Player 1 and slot 1 / Player 2) target the exact same logical
save paths under unique ephemeral subfolders of `%APPDATA%` (Roaming) and
`%LOCALAPPDATA%` (Local), verifying:
  - Concurrent exclusive `CreateFileW` writes (`dwShareMode = 0`) to the same logical
    path succeed without sharing violations or cross-slot overwrites.
  - Each slot reads back only its own isolated payload across both `%APPDATA%` and
    `%LOCALAPPDATA%`.
  - `GetFileAttributesW` and `FindFirstFileW`/`FindNextFileW` reflect only the slot's
    own files (no cross-slot visibility).
  - Atomic temp-file replacement via `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` stays
    isolated per slot.
  - `DeleteFileW` in Player 2's sandbox removes only Player 2's file while leaving
    Player 1's file intact.
  - `WritePrivateProfileStringW` / `GetPrivateProfileStringW` INI redirection stays
    isolated per slot.
  - Isolated files persist on disk in their expected per-slot storage locations
    (real folders for Player 1, `<data>\\saves\\<game>\\player-2\\fs\\<Zone>\\...` for
    Player 2) with no `.peerparty-*` sibling pollution.
  - Clean `Close all` teardown (no leftover processes) and guaranteed cleanup of all
    ephemeral `%APPDATA%` / `%LOCALAPPDATA%` test folders.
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
import uuid

DIR = os.environ["PPTEST_DIR"]
ROLE = sys.argv[1]
HERE = os.path.abspath(__file__)
NO_WINDOW = 0x08000000

GENERIC_READ = 0x80000000
GENERIC_WRITE = 0x40000000
CREATE_ALWAYS = 2
OPEN_EXISTING = 3
FILE_ATTRIBUTE_NORMAL = 0x80
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value
INVALID_FILE_ATTRIBUTES = 0xFFFFFFFF
MOVEFILE_REPLACE_EXISTING = 0x1


def interpreter():
    """pythonw beside python: no console window of its own on screen."""
    w = os.path.join(os.path.dirname(sys.executable), "pythonw.exe")
    return w if os.path.exists(w) else sys.executable


class FILETIME(ctypes.Structure):
    _fields_ = [
        ("dwLowDateTime", ctypes.c_uint32),
        ("dwHighDateTime", ctypes.c_uint32),
    ]


class WIN32_FIND_DATAW(ctypes.Structure):
    _fields_ = [
        ("dwFileAttributes", ctypes.c_uint32),
        ("ftCreationTime", FILETIME),
        ("ftLastAccessTime", FILETIME),
        ("ftLastWriteTime", FILETIME),
        ("nFileSizeHigh", ctypes.c_uint32),
        ("nFileSizeLow", ctypes.c_uint32),
        ("dwReserved0", ctypes.c_uint32),
        ("dwReserved1", ctypes.c_uint32),
        ("cFileName", ctypes.c_wchar * 260),
        ("cAlternateFileName", ctypes.c_wchar * 14),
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


def barrier(phase_dir, name, slot, timeout=30.0):
    marker = os.path.join(phase_dir, f"{name}-{slot}")
    with open(marker, "w", encoding="utf-8") as fh:
        fh.write(str(os.getpid()))
    deadline = time.time() + timeout
    while time.time() < deadline:
        if all(os.path.exists(os.path.join(phase_dir, f"{name}-{s}")) for s in (0, 1)):
            return True
        time.sleep(0.05)
    return False


def make_kernel32():
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.CreateDirectoryW.restype = ctypes.c_int
    k32.CreateDirectoryW.argtypes = [ctypes.c_wchar_p, ctypes.c_void_p]
    k32.CreateFileW.restype = ctypes.c_void_p
    k32.CreateFileW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_void_p,
    ]
    k32.WriteFile.restype = ctypes.c_int
    k32.WriteFile.argtypes = [
        ctypes.c_void_p,
        ctypes.c_char_p,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_uint32),
        ctypes.c_void_p,
    ]
    k32.ReadFile.restype = ctypes.c_int
    k32.ReadFile.argtypes = [
        ctypes.c_void_p,
        ctypes.c_char_p,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_uint32),
        ctypes.c_void_p,
    ]
    k32.CloseHandle.restype = ctypes.c_int
    k32.CloseHandle.argtypes = [ctypes.c_void_p]
    k32.GetFileAttributesW.restype = ctypes.c_uint32
    k32.GetFileAttributesW.argtypes = [ctypes.c_wchar_p]
    k32.FindFirstFileW.restype = ctypes.c_void_p
    k32.FindFirstFileW.argtypes = [ctypes.c_wchar_p, ctypes.POINTER(WIN32_FIND_DATAW)]
    k32.FindNextFileW.restype = ctypes.c_int
    k32.FindNextFileW.argtypes = [ctypes.c_void_p, ctypes.POINTER(WIN32_FIND_DATAW)]
    k32.FindClose.restype = ctypes.c_int
    k32.FindClose.argtypes = [ctypes.c_void_p]
    k32.MoveFileExW.restype = ctypes.c_int
    k32.MoveFileExW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_uint32]
    k32.DeleteFileW.restype = ctypes.c_int
    k32.DeleteFileW.argtypes = [ctypes.c_wchar_p]
    k32.WritePrivateProfileStringW.restype = ctypes.c_int
    k32.WritePrivateProfileStringW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
    ]
    k32.GetPrivateProfileStringW.restype = ctypes.c_uint32
    k32.GetPrivateProfileStringW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_wchar_p,
    ]
    return k32


def win32_write_file(k32, path, payload_bytes, hold_secs=0.0):
    h = k32.CreateFileW(
        path,
        GENERIC_WRITE,
        0,  # exclusive write: detects cross-slot sharing collisions
        None,
        CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        None,
    )
    if h in (None, INVALID_HANDLE_VALUE):
        return ctypes.get_last_error()
    try:
        written = ctypes.c_uint32(0)
        ok = k32.WriteFile(
            ctypes.c_void_p(h),
            payload_bytes,
            len(payload_bytes),
            ctypes.byref(written),
            None,
        )
        if not ok or written.value != len(payload_bytes):
            return ctypes.get_last_error() or 1
        if hold_secs > 0:
            time.sleep(hold_secs)
        return 0
    finally:
        k32.CloseHandle(ctypes.c_void_p(h))


def win32_read_file(k32, path):
    h = k32.CreateFileW(
        path,
        GENERIC_READ,
        1,  # FILE_SHARE_READ
        None,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        None,
    )
    if h in (None, INVALID_HANDLE_VALUE):
        return None, ctypes.get_last_error()
    try:
        buf = ctypes.create_string_buffer(4096)
        got = ctypes.c_uint32(0)
        ok = k32.ReadFile(ctypes.c_void_p(h), buf, 4096, ctypes.byref(got), None)
        if not ok:
            return None, ctypes.get_last_error()
        return buf.raw[: got.value].decode("utf-8", errors="replace"), 0
    finally:
        k32.CloseHandle(ctypes.c_void_p(h))


def win32_list_sav(k32, directory):
    fd = WIN32_FIND_DATAW()
    h = k32.FindFirstFileW(os.path.join(directory, "*.sav"), ctypes.byref(fd))
    if h in (None, INVALID_HANDLE_VALUE):
        return [], ctypes.get_last_error()
    names = []
    try:
        while True:
            names.append(fd.cFileName)
            if not k32.FindNextFileW(ctypes.c_void_p(h), ctypes.byref(fd)):
                break
    finally:
        k32.FindClose(ctypes.c_void_p(h))
    return sorted(names), 0


def run_saves_probe():
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    phase_dir = os.environ["PPTEST_PHASE_DIR"]
    log_dir = os.environ["PPTEST_LOG_DIR"]
    tag = os.environ["PPTEST_SAVES_TAG"]

    roaming_root = os.path.join(os.environ["APPDATA"], tag)
    roaming_dir = os.path.join(roaming_root, "Profile")
    roaming_save = os.path.join(roaming_dir, "profile.sav")
    roaming_ini = os.path.join(roaming_dir, "settings.ini")
    roaming_marker = os.path.join(roaming_dir, "marker.tmp")
    own_slot_file = os.path.join(roaming_dir, f"slot{slot}_only.sav")
    other_slot_file = os.path.join(roaming_dir, f"slot{1 - slot}_only.sav")

    local_root = os.path.join(os.environ["LOCALAPPDATA"], tag)
    local_dir = os.path.join(local_root, "Saved")
    local_save = os.path.join(local_dir, "progress.sav")
    local_tmp = os.path.join(local_dir, "progress.sav.new")

    report = {
        "slot": slot,
        "pid": os.getpid(),
        "expected_roaming": f"roaming-slot-{slot}-pid-{os.getpid()}",
        "expected_local": f"local-atomic-slot-{slot}-pid-{os.getpid()}",
        "expected_ini": f"owner-slot-{slot}",
    }

    # Wait until hook_saves is active in slot 1 (and hook initialized in slot 0).
    deadline = time.time() + 15.0
    hooks_ready = False
    while time.time() < deadline:
        text = read_own_log(log_dir)
        if slot == 0:
            if text:
                hooks_ready = True
                break
        else:
            if "saves: player 2's saves are its own" in text:
                hooks_ready = True
                break
        time.sleep(0.05)
    report["hooks_ready"] = hooks_ready

    k32 = make_kernel32()

    # 1. Synchronize both copies before writing to the same logical paths.
    report["barrier_ready"] = barrier(phase_dir, "ready", slot)
    if not report["barrier_ready"]:
        return report

    k32.CreateDirectoryW(roaming_root, None)
    k32.CreateDirectoryW(roaming_dir, None)
    k32.CreateDirectoryW(local_root, None)
    k32.CreateDirectoryW(local_dir, None)

    # Exclusive concurrent writes to %APPDATA%\<tag>\Profile\profile.sav.
    report["roaming_write_err"] = win32_write_file(
        k32,
        roaming_save,
        report["expected_roaming"].encode("utf-8"),
        hold_secs=0.4,
    )
    report["own_slot_write_err"] = win32_write_file(
        k32,
        own_slot_file,
        f"exclusive-slot-{slot}".encode("utf-8"),
    )
    report["marker_write_err"] = win32_write_file(
        k32,
        roaming_marker,
        f"marker-slot-{slot}".encode("utf-8"),
    )

    # INI redirection via WritePrivateProfileStringW.
    ini_ok = bool(
        k32.WritePrivateProfileStringW("Profile", "Owner", report["expected_ini"], roaming_ini)
    )
    k32.WritePrivateProfileStringW(None, None, None, roaming_ini)
    report["ini_write_ok"] = ini_ok

    # Initial write + atomic MoveFileExW replacement in %LOCALAPPDATA%\<tag>\Saved\progress.sav.
    report["local_init_err"] = win32_write_file(
        k32,
        local_save,
        f"local-initial-slot-{slot}".encode("utf-8"),
    )
    report["local_tmp_err"] = win32_write_file(
        k32,
        local_tmp,
        report["expected_local"].encode("utf-8"),
    )
    report["local_move_ok"] = bool(
        k32.MoveFileExW(local_tmp, local_save, MOVEFILE_REPLACE_EXISTING)
    )
    report["local_move_err"] = 0 if report["local_move_ok"] else ctypes.get_last_error()

    # 2. Wait until both copies have completed all writes.
    report["barrier_written"] = barrier(phase_dir, "written", slot)
    if not report["barrier_written"]:
        return report

    # Player 2 deletes its marker file; Player 1's must remain untouched.
    if slot == 1:
        report["marker_delete_ok"] = bool(k32.DeleteFileW(roaming_marker))
        report["marker_delete_err"] = 0 if report["marker_delete_ok"] else ctypes.get_last_error()
    else:
        report["marker_delete_ok"] = True
        report["marker_delete_err"] = 0

    report["barrier_deleted"] = barrier(phase_dir, "deleted", slot)
    if not report["barrier_deleted"]:
        return report

    # 3. Read back from the same logical paths and verify strict per-slot isolation.
    roaming_got, roaming_read_err = win32_read_file(k32, roaming_save)
    local_got, local_read_err = win32_read_file(k32, local_save)
    report["roaming_read"] = roaming_got
    report["roaming_read_err"] = roaming_read_err
    report["local_read"] = local_got
    report["local_read_err"] = local_read_err

    ini_buf = ctypes.create_unicode_buffer(256)
    k32.GetPrivateProfileStringW("Profile", "Owner", "", ini_buf, 256, roaming_ini)
    report["ini_read"] = ini_buf.value

    report["roaming_save_attrs"] = int(k32.GetFileAttributesW(roaming_save))
    report["own_slot_attrs"] = int(k32.GetFileAttributesW(own_slot_file))
    report["other_slot_attrs"] = int(k32.GetFileAttributesW(other_slot_file))
    report["marker_attrs"] = int(k32.GetFileAttributesW(roaming_marker))

    sav_list, find_err = win32_list_sav(k32, roaming_dir)
    report["sav_list"] = sav_list
    report["find_err"] = find_err

    return report


if ROLE == "G":
    phase_dir = os.environ["PPTEST_PHASE_DIR"]
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    try:
        res = run_saves_probe()
    except Exception:
        res = {"slot": slot, "pid": os.getpid(), "error": traceback.format_exc()}
    report_path = os.path.join(phase_dir, f"savesprobe-{slot}.json")
    tmp_path = report_path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as fh:
        json.dump(res, fh)
    os.replace(tmp_path, report_path)
    time.sleep(60)
    sys.exit(0)


# ---- Role A: driver ----

RESULTS = []
ACTIVE_SESSIONS = []
CLEANUP_DIRS = []
phase_dir = None
logs = None
reports = {}


def log(*a):
    with open(os.path.join(DIR, f"{ROLE}.log"), "a", encoding="utf-8") as fh:
        fh.write(" ".join(str(x) for x in a) + "\n")


def _crash(kind, value, tb):
    log("FAIL exception", "".join(traceback.format_exception(kind, value, tb)))
    try:
        cleanup_all()
    except Exception:
        pass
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
k32.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
k32.GetExitCodeProcess.restype = ctypes.c_int
k32.GetExitCodeProcess.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32)]
k32.TerminateProcess.restype = ctypes.c_int
k32.TerminateProcess.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
k32.WaitForSingleObject.restype = ctypes.c_uint32
k32.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
k32.OpenEventW.restype = ctypes.c_void_p
k32.OpenEventW.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_wchar_p]
k32.SetEvent.restype = ctypes.c_int
k32.SetEvent.argtypes = [ctypes.c_void_p]
k32.CloseHandle.restype = ctypes.c_int
k32.CloseHandle.argtypes = [ctypes.c_void_p]


def alive(pid):
    h = k32.OpenProcess(0x1000, False, pid)
    if not h:
        return False
    try:
        code = ctypes.c_uint32(0)
        ok = k32.GetExitCodeProcess(ctypes.c_void_p(h), ctypes.byref(code))
        return bool(ok) and code.value == 259
    finally:
        k32.CloseHandle(ctypes.c_void_p(h))


def terminate_pid(pid):
    # PROCESS_TERMINATE (0x0001) | SYNCHRONIZE (0x00100000)
    h = k32.OpenProcess(0x00100001, False, pid)
    if not h:
        return
    try:
        k32.TerminateProcess(ctypes.c_void_p(h), 1)
        k32.WaitForSingleObject(ctypes.c_void_p(h), 3000)
    finally:
        k32.CloseHandle(ctypes.c_void_p(h))


def _collect_child_pids():
    exclude = {os.getpid()} | {p.pid for p in ACTIVE_SESSIONS if p.pid}
    pids = set()
    for r in reports.values():
        pid = r.get("pid") if isinstance(r, dict) else None
        if isinstance(pid, int) and pid > 0:
            pids.add(pid)
    if phase_dir and os.path.isdir(phase_dir):
        for pat in ("ready-*", "written-*", "deleted-*"):
            for path in glob.glob(os.path.join(phase_dir, pat)):
                try:
                    val = int(open(path, encoding="utf-8").read().strip())
                    if val > 0:
                        pids.add(val)
                except (OSError, ValueError):
                    pass
    if logs and os.path.isdir(logs):
        for path in glob.glob(os.path.join(logs, "*-*.log")):
            stem = os.path.splitext(os.path.basename(path))[0]
            tail = stem.rsplit("-", 1)[-1]
            if tail.isdigit():
                val = int(tail)
                if val > 0:
                    pids.add(val)
    return pids - exclude


def cleanup_all():
    for proc in ACTIVE_SESSIONS:
        if proc.poll() is None:
            ev = k32.OpenEventW(0x0002, False, f"Local\\peerparty-close-{proc.pid}")
            if ev:
                try:
                    k32.SetEvent(ctypes.c_void_p(ev))
                finally:
                    k32.CloseHandle(ctypes.c_void_p(ev))
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
            if proc.poll() is None:
                proc.kill()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
    for pid in _collect_child_pids():
        if alive(pid):
            terminate_pid(pid)
    for root in CLEANUP_DIRS:
        for _ in range(5):
            if not os.path.exists(root):
                break
            shutil.rmtree(root, ignore_errors=True)
            if os.path.exists(root):
                time.sleep(0.1)


atexit.register(cleanup_all)


def read_text(path):
    if not path or not os.path.exists(path):
        return None
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fh.read()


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

TAG = f"PeerPartySavesProbe_{os.getpid()}_{uuid.uuid4().hex[:8]}"
ROAMING_ROOT = os.path.join(os.environ["APPDATA"], TAG)
LOCAL_ROOT = os.path.join(os.environ["LOCALAPPDATA"], TAG)
CLEANUP_DIRS.extend([ROAMING_ROOT, LOCAL_ROOT])
ROAMING_DIR = os.path.join(ROAMING_ROOT, "Profile")
LOCAL_DIR = os.path.join(LOCAL_ROOT, "Saved")

GAME = os.path.join(DIR, "saves_isolation_game.py")
shutil.copyfile(HERE, GAME)

phase_dir = os.path.join(DIR, "phase-saves")
logs = os.path.join(phase_dir, "logs")
data = os.path.join(phase_dir, "data")
os.makedirs(logs, exist_ok=True)
os.makedirs(data, exist_ok=True)

env = dict(os.environ)
env["PEERPARTY_SESSION_HIDDEN"] = "1"
env["PEERPARTY_DATA_DIR"] = data
env["PEERPARTY_GAME_ROOT"] = os.path.dirname(interpreter())
env["PEERPARTY_SEPARATE_SAVES"] = "1"
env["PPTEST_PHASE_DIR"] = phase_dir
env["PPTEST_LOG_DIR"] = logs
env["PPTEST_SAVES_TAG"] = TAG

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
session = None
reports = {}
try:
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
        lambda: all(
            os.path.exists(os.path.join(phase_dir, f"savesprobe-{s}.json")) for s in (0, 1)
        ),
        time.time() + 45.0,
    )
    check("both players completed saves isolation probe", done, sorted(os.listdir(phase_dir)))

    for s in (0, 1):
        p = os.path.join(phase_dir, f"savesprobe-{s}.json")
        if os.path.exists(p):
            try:
                with open(p, encoding="utf-8") as fh:
                    reports[s] = json.load(fh)
            except (OSError, ValueError) as exc:
                reports[s] = {"error": repr(exc)}

    for s in (0, 1):
        r = reports.get(s, {})
        check(
            f"player {s + 1} hooks ready and barriers synchronized",
            r.get("hooks_ready") is True
            and r.get("barrier_ready") is True
            and r.get("barrier_written") is True
            and r.get("barrier_deleted") is True,
            r,
        )
        check(
            f"player {s + 1} exclusive APPDATA write and read-back isolated",
            r.get("roaming_write_err") == 0
            and r.get("roaming_read_err") == 0
            and r.get("roaming_read") == r.get("expected_roaming"),
            r,
        )
        check(
            f"player {s + 1} LOCALAPPDATA atomic MoveFileExW and read-back isolated",
            r.get("local_init_err") == 0
            and r.get("local_tmp_err") == 0
            and r.get("local_move_ok") is True
            and r.get("local_read_err") == 0
            and r.get("local_read") == r.get("expected_local"),
            r,
        )
        check(
            f"player {s + 1} INI WritePrivateProfileStringW/GetPrivateProfileStringW isolated",
            r.get("ini_write_ok") is True and r.get("ini_read") == r.get("expected_ini"),
            r,
        )
        check(
            f"player {s + 1} GetFileAttributesW sees own files and hides other slot's file",
            r.get("roaming_save_attrs", INVALID_FILE_ATTRIBUTES) != INVALID_FILE_ATTRIBUTES
            and r.get("own_slot_attrs", INVALID_FILE_ATTRIBUTES) != INVALID_FILE_ATTRIBUTES
            and r.get("other_slot_attrs") == INVALID_FILE_ATTRIBUTES,
            r,
        )
        want_marker_present = s == 0
        got_marker_present = r.get("marker_attrs", INVALID_FILE_ATTRIBUTES) != INVALID_FILE_ATTRIBUTES
        check(
            f"player {s + 1} DeleteFileW isolated across slots",
            r.get("marker_delete_ok") is True and got_marker_present is want_marker_present,
            r,
        )
        check(
            f"player {s + 1} FindFirstFileW lists only own slot's saves",
            r.get("find_err") == 0 and r.get("sav_list") == ["profile.sav", f"slot{s}_only.sav"],
            r,
        )

    # Trigger Close all and verify clean session + child teardown before inspecting disk/cleanup.
    ev = k32.OpenEventW(0x0002, False, f"Local\\peerparty-close-{session.pid}")
    check("session listens for Close all", bool(ev))
    asked = time.time()
    if ev:
        k32.SetEvent(ctypes.c_void_p(ev))
        k32.CloseHandle(ctypes.c_void_p(ev))
    try:
        rc = session.wait(timeout=25)
    except subprocess.TimeoutExpired:
        rc = None
        session.kill()
        try:
            session.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
    took = time.time() - asked
    check("session exited cleanly after Close all", rc is not None and took < 20, f"rc={rc} {took:.1f}s")

    pids = [reports[s]["pid"] for s in (0, 1) if "pid" in reports.get(s, {})]
    check("both games ended after Close all", len(pids) == 2 and not any(alive(p) for p in pids), pids)

    # On-disk persistence verification (unhooked driver view).
    r0 = reports.get(0, {})
    r1 = reports.get(1, {})

    real_roaming_save = os.path.join(ROAMING_DIR, "profile.sav")
    real_local_save = os.path.join(LOCAL_DIR, "progress.sav")
    real_roaming_ini = os.path.join(ROAMING_DIR, "settings.ini")
    real_roaming_marker = os.path.join(ROAMING_DIR, "marker.tmp")
    real_slot0_file = os.path.join(ROAMING_DIR, "slot0_only.sav")
    real_slot1_file = os.path.join(ROAMING_DIR, "slot1_only.sav")

    real_roaming_text = read_text(real_roaming_save)
    real_local_text = read_text(real_local_save)
    real_ini_text = read_text(real_roaming_ini) or ""
    check(
        "player 1 saves persisted in real APPDATA and LOCALAPPDATA folders",
        real_roaming_text == r0.get("expected_roaming")
        and real_local_text == r0.get("expected_local")
        and "Owner=owner-slot-0" in real_ini_text
        and os.path.exists(real_roaming_marker)
        and os.path.exists(real_slot0_file)
        and not os.path.exists(real_slot1_file),
        {
            "roaming": real_roaming_text,
            "local": real_local_text,
            "marker": os.path.exists(real_roaming_marker),
            "slot1_bleed": os.path.exists(real_slot1_file),
        },
    )
    roaming_entries = os.listdir(ROAMING_DIR) if os.path.isdir(ROAMING_DIR) else []
    local_entries = os.listdir(LOCAL_DIR) if os.path.isdir(LOCAL_DIR) else []
    check(
        "no .peerparty-* sibling pollution beside player 1 saves",
        not any(".peerparty-" in n for n in roaming_entries + local_entries),
        {"roaming": roaming_entries, "local": local_entries},
    )

    p2_roaming_matches = glob.glob(
        os.path.join(data, "saves", "*", "player-2", "fs", "Roaming", TAG, "Profile", "profile.sav")
    )
    p2_local_matches = glob.glob(
        os.path.join(data, "saves", "*", "player-2", "fs", "Local", TAG, "Saved", "progress.sav")
    )
    p2_roaming_dir = os.path.dirname(p2_roaming_matches[0]) if len(p2_roaming_matches) == 1 else ""
    p2_roaming_text = read_text(p2_roaming_matches[0]) if len(p2_roaming_matches) == 1 else None
    p2_local_text = read_text(p2_local_matches[0]) if len(p2_local_matches) == 1 else None
    p2_ini_path = os.path.join(p2_roaming_dir, "settings.ini") if p2_roaming_dir else ""
    p2_ini_text = read_text(p2_ini_path) or ""
    check(
        "player 2 saves persisted in isolated player-2/fs Roaming and Local directories",
        len(p2_roaming_matches) == 1
        and len(p2_local_matches) == 1
        and p2_roaming_text == r1.get("expected_roaming")
        and p2_local_text == r1.get("expected_local")
        and "Owner=owner-slot-1" in p2_ini_text
        and os.path.exists(os.path.join(p2_roaming_dir, "slot1_only.sav"))
        and not os.path.exists(os.path.join(p2_roaming_dir, "slot0_only.sav"))
        and not os.path.exists(os.path.join(p2_roaming_dir, "marker.tmp")),
        {
            "roaming_matches": p2_roaming_matches,
            "local_matches": p2_local_matches,
            "roaming_text": p2_roaming_text,
            "local_text": p2_local_text,
        },
    )

    p2_pid = r1.get("pid")
    p2_log = "".join(
        open(f, encoding="utf-8", errors="replace").read()
        for f in glob.glob(os.path.join(logs, f"*-{p2_pid}.log"))
    )
    check(
        "player 2 hook log confirmed isolated save VFS activation",
        "saves: player 2's saves are its own" in p2_log,
        f"pid={p2_pid}",
    )
finally:
    err_fh.close()
    cleanup_all()

check(
    "ephemeral APPDATA and LOCALAPPDATA test directories cleaned up",
    not os.path.exists(ROAMING_ROOT) and not os.path.exists(LOCAL_ROOT),
    {"roaming_exists": os.path.exists(ROAMING_ROOT), "local_exists": os.path.exists(LOCAL_ROOT)},
)

if any(not ok for _, ok in RESULTS):
    session_err = open(err_path, encoding="utf-8", errors="replace").read()
    log("--- peerparty.err tail ---")
    log(session_err[-1200:])
    for f in sorted(glob.glob(os.path.join(logs, "*.log"))):
        log(f"--- {os.path.basename(f)} ---")
        text = open(f, encoding="utf-8", errors="replace").read()
        relevant = [ln for ln in text.splitlines() if "saves:" in ln or "session:" in ln]
        log("\n".join(relevant[-40:]))

finish()
