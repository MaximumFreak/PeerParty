"""Shared constants, data types, and environment detectors for `tools/verify/`."""

from __future__ import annotations

import dataclasses
import json
import os
import pathlib
import shutil
import subprocess
import sys
import threading

import workspace_graph as wg

ROOT_DEFAULT = wg.ROOT_DEFAULT

DOCTEST_EXCLUDE = wg.DOCTEST_EXCLUDE
linux_doc_crates = wg.linux_doc_crates


@dataclasses.dataclass(frozen=True)
class Step:
    name: str
    cmd: tuple[str, ...]
    env: dict[str, str] = dataclasses.field(default_factory=dict)

    def to_dict(self) -> dict[str, object]:
        return {"name": self.name, "cmd": list(self.cmd), "env": dict(self.env)}


def _pkg_args(pkgs: list[str]) -> list[str]:
    out: list[str] = []
    for p in pkgs:
        out.extend(["-p", p])
    return out


def _cargo_env() -> dict[str, str]:
    return {
        "PEERPARTY_HOOKS": "none",
        "PEERPARTY_LOOPBACK": "1",
        "PEERPARTY_NO_BUILD_SHA": "1",
        "PEERPARTY_TEST_TURNS": "10",
    }


def _format_cmd(cmd: tuple[str, ...]) -> str:
    parts = []
    for tok in cmd:
        if " " in tok:
            parts.append(f'"{tok}"')
        else:
            parts.append(tok)
    return " ".join(parts)


def _emit_error(
    msg: str,
    *,
    platform_name: str,
    as_json: bool,
    warnings: list[str] | None = None,
) -> int:
    if as_json:
        print(
            json.dumps(
                {
                    "ok": False,
                    "platform": platform_name,
                    "total_s": 0.0,
                    "warnings": list(warnings or []),
                    "steps": [],
                    "error": msg,
                },
                indent=2,
            )
        )
    else:
        for w in warnings or ():
            print(f"WARN: {w}", file=sys.stderr)
        print(f"ERROR: {msg}", file=sys.stderr)
    return 1


DEFAULT_GIT_TIMEOUT_S = 15.0
DEFAULT_RUSTUP_TIMEOUT_S = 15.0


_GIT_STATE = threading.local()


def _format_stderr_tail(stderr: str | None, *, max_chars: int = 300) -> str:
    lines = [line.strip() for line in (stderr or "").splitlines() if line.strip()]
    if not lines:
        return ""
    tail = " | ".join(lines[-3:])
    if len(tail) > max_chars:
        return tail[: max_chars - 3] + "..."
    return tail


def _git_lines(
    root: pathlib.Path,
    args: list[str],
    *,
    timeout: float = DEFAULT_GIT_TIMEOUT_S,
) -> tuple[int, list[str]]:
    try:
        res = subprocess.run(
            ["git", "-C", str(root), *args],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        _GIT_STATE.last_stderr = f"timed out after {timeout:g}s"
        return 124, []
    if res.returncode != 0:
        _GIT_STATE.last_stderr = _format_stderr_tail(res.stderr)
        return res.returncode, []
    _GIT_STATE.last_stderr = ""
    return 0, [line.strip() for line in res.stdout.splitlines() if line.strip()]


def _last_git_stderr() -> str:
    return str(getattr(_GIT_STATE, "last_stderr", "") or "")


def _fmt_git_err(rc: int, detail: str) -> str:
    return f"rc={rc}: {detail}" if detail else f"rc={rc}"


def detect_changed_files(
    root: pathlib.Path,
    base: str,
    *,
    warnings: list[str] | None = None,
    strict: bool = False,
    strict_errors: list[str] | None = None,
) -> list[str]:
    """Collect committed, staged, unstaged, and untracked paths relative to `base`."""
    changed: set[str] = set()
    _GIT_STATE.last_stderr = ""
    rc, lines = _git_lines(root, ["diff", "--name-only", f"{base}...HEAD"])
    diff_err = _last_git_stderr()
    if rc != 0 and base != "HEAD":
        msg = (
            f"git diff {base}...HEAD failed ({_fmt_git_err(rc, diff_err)}; shallow clone or missing ref), "
            "fell back to HEAD — committed branch changes may be skipped"
        )
        if warnings is not None:
            warnings.append(f"{msg} (--strict)" if strict else msg)
        if strict and strict_errors is not None:
            strict_errors.append(msg)
        _GIT_STATE.last_stderr = ""
        rc_head, lines = _git_lines(root, ["diff", "--name-only", "HEAD"])
        head_err = _last_git_stderr()
        if rc_head != 0:
            head_msg = f"git diff --name-only HEAD failed ({_fmt_git_err(rc_head, head_err)})"
            if warnings is not None:
                warnings.append(f"{head_msg} (--strict)" if strict else head_msg)
            if strict and strict_errors is not None:
                strict_errors.append(head_msg)
    elif rc != 0:
        head_msg = f"git diff --name-only {base}...HEAD failed ({_fmt_git_err(rc, diff_err)})"
        if warnings is not None:
            warnings.append(f"{head_msg} (--strict)" if strict else head_msg)
        if strict and strict_errors is not None:
            strict_errors.append(head_msg)
    changed.update(lines)
    for extra in (
        ["diff", "--name-only"],
        ["diff", "--cached", "--name-only"],
        ["ls-files", "--others", "--exclude-standard"],
    ):
        _GIT_STATE.last_stderr = ""
        rc_extra, lines = _git_lines(root, extra)
        extra_err = _last_git_stderr()
        if rc_extra != 0:
            extra_msg = f"git {' '.join(extra)} failed ({_fmt_git_err(rc_extra, extra_err)})"
            if warnings is not None:
                warnings.append(f"{extra_msg} (--strict)" if strict else extra_msg)
            if strict and strict_errors is not None:
                strict_errors.append(extra_msg)
            continue
        changed.update(lines)
    return sorted(changed)


def detect_i686_target(*, timeout: float = DEFAULT_RUSTUP_TIMEOUT_S) -> bool:
    rustup = shutil.which("rustup")
    if not rustup:
        return False
    try:
        res = subprocess.run(
            [rustup, "target", "list", "--installed"],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return False
    if res.returncode != 0:
        return False
    return "i686-pc-windows-msvc" in res.stdout.splitlines()


def detect_tool(name: str) -> bool:
    """Return True if executable `name` is available on PATH."""
    return shutil.which(name) is not None


def detect_nextest() -> bool:
    return detect_tool("cargo-nextest")


def detect_cargo_deny() -> bool:
    return detect_tool("cargo-deny")


def detect_cargo_machete() -> bool:
    return detect_tool("cargo-machete")


def detect_actionlint() -> bool:
    return detect_tool("actionlint")


def detect_shellcheck() -> bool:
    return detect_tool("shellcheck")


def detect_ruff() -> bool:
    return detect_tool("ruff")


def resolve_mypy() -> str | None:
    """Return path to `mypy` executable on PATH or in `~/.local/share/mypy-venv/{bin/mypy,Scripts/mypy.exe}`."""
    found = shutil.which("mypy")
    if found:
        return found
    try:
        venv_dir = pathlib.Path.home() / ".local" / "share" / "mypy-venv"
    except (NotImplementedError, OSError, RuntimeError):
        return None
    for rel in (("bin", "mypy"), ("Scripts", "mypy.exe")):
        candidate = venv_dir.joinpath(*rel)
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


def detect_mypy() -> bool:
    return resolve_mypy() is not None


def detect_typos() -> bool:
    return detect_tool("typos")


def resolve_target_platform(
    host_platform: str,
    *,
    platform_arg: str = "auto",
    force_linux: bool = False,
) -> str:
    """Resolve the target platform name from host OS and CLI flags."""
    if force_linux:
        return "linux"
    if platform_arg != "auto":
        return platform_arg
    return host_platform
