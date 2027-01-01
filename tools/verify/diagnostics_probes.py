"""Structured diagnostic parsers for rustc text errors and vk-layer-probe output."""

from __future__ import annotations

import pathlib
import re
from collections.abc import Callable

_RUSTC_ERROR_HDR_RE = re.compile(r"^error(?:\[([A-Za-z0-9_]+)\])?:\s+(.+)$")
_RUSTC_SPAN_ARROW_RE = re.compile(r"^\s*-->\s+([^:\s]+):(\d+):(\d+)\s*$")
_VK_PROBE_FAIL_RE = re.compile(r"^FAIL:\s+(.+)$")
_VK_PROBE_PATH_RE = re.compile(r"([A-Za-z0-9_./\\-]*libpeerparty_vk_layer\.so)")


def parse_rustc_text_diagnostics(
    lines: list[str],
    *,
    root: pathlib.Path | None,
    normalize_path: Callable[[str, pathlib.Path | None], str],
    dedup_append: Callable[..., None],
    diags: list[dict[str, object]],
    seen: set[tuple[str, int | None, str, str]],
) -> None:
    """Extract `rustc` error headers and `--> file:line:col` spans from text build output."""
    pending: list[tuple[str, int | None, str, str]] = []
    saw_span = False
    i = 0
    n = len(lines)
    while i < n:
        raw = lines[i]
        m = _RUSTC_ERROR_HDR_RE.match(raw.strip())
        if not m:
            i += 1
            continue
        code = m.group(1) or "rustc-error"
        message = m.group(2).strip()
        if not message:
            i += 1
            continue
        file_name = ""
        line_no: int | None = None
        for j in range(i + 1, min(i + 4, n)):
            sm = _RUSTC_SPAN_ARROW_RE.match(lines[j])
            if sm:
                file_name = normalize_path(sm.group(1), root)
                line_no = int(sm.group(2))
                saw_span = True
                break
        if message.startswith(("aborting due to ", "could not compile ")):
            pending.append((file_name, line_no, code, message))
        else:
            dedup_append(
                diags,
                seen,
                file=file_name,
                line=line_no,
                code=code,
                message=message,
                suggestion="",
            )
        i += 1

    if not saw_span and not diags:
        for file_name, line_no, code, message in pending:
            dedup_append(
                diags,
                seen,
                file=file_name,
                line=line_no,
                code=code,
                message=message,
                suggestion="",
            )


def _classify_vk_probe_code(message: str) -> str:
    low = message.lower()
    if "dlopen" in low:
        return "dlopen-failed"
    if "missing required exported symbols" in low:
        return "missing-symbols"
    if "not found in path" in low:
        return "missing-tool"
    if "not found" in low:
        return "missing-file"
    if "timed out" in low:
        return "timeout"
    if "disable_peerparty_vk_layer" in low:
        return "disable-bypass-failed"
    if "ld_preload" in low:
        return "preload-collision"
    return "probe-failed"


def parse_vk_layer_probe_diagnostics(
    stdout: str,
    *,
    root: pathlib.Path | None = None,
    normalize_path: Callable[[str, pathlib.Path | None], str],
    dedup_append: Callable[..., None],
) -> list[dict[str, object]]:
    """Parse `tests/linux_runtime_probe.py --vk-layer ...` FAIL output into diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for raw_line in (stdout or "").splitlines():
        m = _VK_PROBE_FAIL_RE.match(raw_line.strip())
        if not m:
            continue
        message = m.group(1).strip()
        if not message:
            continue
        pm = _VK_PROBE_PATH_RE.search(message)
        if pm:
            file_name = normalize_path(pm.group(1), root)
            vk_layer_path = file_name
        else:
            file_name = "tests/linux_runtime_probe.py"
            vk_layer_path = "target/debug/libpeerparty_vk_layer.so"
        suggestion = f"Re-run: python3 tests/linux_runtime_probe.py --vk-layer {vk_layer_path}"
        dedup_append(
            diags,
            seen,
            file=file_name,
            line=None,
            code=_classify_vk_probe_code(message),
            message=message,
            suggestion=suggestion,
        )
    return diags
