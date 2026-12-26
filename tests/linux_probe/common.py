"""Shared helpers for headless Linux runtime and Vulkan capture probes."""

from __future__ import annotations

import pathlib
import subprocess
import sys
from typing import NoReturn

WORKER_SCRIPT = pathlib.Path(__file__).resolve().parent.parent / "linux_runtime_probe.py"


def fail(msg: str) -> NoReturn:
    print(f"FAIL: {msg}", file=sys.stderr)
    raise SystemExit(1)


def passed(msg: str) -> None:
    print(f"PASS: {msg}")


def run_cmd(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    timeout: int = 30,
) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            cmd,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        fail(f"command timed out after {timeout}s: {' '.join(cmd)} ({exc})")


def parse_stage_spec(spec: str) -> tuple[int, int, int]:
    dims, frames_str = spec.split(":", 1)
    w_str, h_str = dims.split("x", 1)
    return int(w_str), int(h_str), int(frames_str)
