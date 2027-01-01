"""Structured diagnostic parsers for hygiene, Cargo, unittest, and linter output."""

from __future__ import annotations

import json
import os
import pathlib
import re

from .diagnostics_linters import (  # noqa: F401
    _MACHETE_DEP_RE,
    _MACHETE_HEADER_RE,
    _MISSING_FILE_RE,
    _MYPY_DIAG_RE,
    _RUFF_FORMAT_RE,
    _RUSTFMT_DIFF_RE,
    _SHADER_DRIFT_RE,
    _SHADER_NAGA_FAIL_RE,
    _SHADER_NAGA_LINE_RE,
    _VENDOR_RETOUR_LINE_RE,
    _dedup_append,
    _has_cargo_deny_error_diagnostic,
    _normalize_diag_path,
    _parse_json_items,
    parse_actionlint_diagnostics,
    parse_cargo_deny_diagnostics,
    parse_cargo_machete_diagnostics,
    parse_mypy_diagnostics,
    parse_notices_diagnostics,
    parse_ruff_diagnostics,
    parse_ruff_format_diagnostics,
    parse_rustfmt_diagnostics,
    parse_shader_diagnostics,
    parse_shellcheck_diagnostics,
    parse_typos_diagnostics,
    parse_vendor_retour_diagnostics,
)
from .diagnostics_probes import (
    parse_rustc_text_diagnostics as _parse_rustc_text_diagnostics,
    parse_vk_layer_probe_diagnostics as _parse_vk_layer_probe_diagnostics,
)

_UNITTEST_DIVIDER_RE = re.compile(r"-{70}|={70}")
_UNITTEST_HEADER_RE = re.compile(r"^(FAIL|ERROR):\s+(.+)$")
_UNITTEST_FRAME_RE = re.compile(r'^\s*File\s+"([^"]+)",\s+line\s+(\d+),\s+in\s+(.+)$')
_UNITTEST_EXC_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_.]*(?:Error|Exception|Warning)?):\s*(.*)$")
_NEXTEST_FAIL_RE = re.compile(
    r"^\s*(FAIL|TIMEOUT|SIGABRT|SIGSEGV|SIGKILL|LEAK)\s+\[[^\]]+\]\s+(?:\([^)]+\)\s+)?(\S+)\s+(\S+)\s*$"
)
_CARGO_TEST_FAIL_RE = re.compile(r"^test\s+(\S+)\s+\.\.\.\s+FAILED\s*$")
_CARGO_TEST_RUNNING_RE = re.compile(
    r"^\s*Running\s+(unittests|tests|benches)\b.*?\([^)]*[\\/]([^\\/()]+?)-[0-9a-fA-F]{8,}(?:\.exe)?\)\s*$"
)
_CARGO_TEST_STDOUT_HDR_RE = re.compile(r"^----\s+(\S+)\s+stdout\s+----\s*$")
_NEXTEST_SECTION_HDR_RE = re.compile(r"^---\s+(?:STDOUT|STDERR):\s+(\S+)\s+(\S+)\s+---\s*$")
_RUST_PANIC_AT_RE = re.compile(
    r"^thread\s+'([^']+)'(?:\s+\(\d+\))?\s+panicked\s+at\s+"
    r"(?:'([^']*)',\s+)?([^:\s]+):(\d+):(\d+):?\s*$"
)


def _extract_hygiene_violations(stdout: str) -> list[dict[str, object]] | None:
    """Parse structured `{ok, violations}` JSON emitted by `hygiene_check.py --json`."""
    raw = (stdout or "").strip()
    if not raw:
        return None
    try:
        data = json.loads(raw)
    except json.JSONDecodeError:
        return None
    if isinstance(data, dict) and isinstance(data.get("violations"), list):
        return data["violations"]
    return None


def _iter_cargo_messages(stdout: str):
    """Yield `message` dicts from Cargo `--message-format=json` compiler-message lines."""
    for raw_line in (stdout or "").splitlines():
        line = raw_line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(obj, dict) or obj.get("reason") != "compiler-message":
            continue
        msg = obj.get("message")
        if isinstance(msg, dict):
            yield msg


def parse_cargo_diagnostics(stdout: str) -> list[dict[str, object]]:
    """Parse Cargo `--message-format=json` lines into structured diagnostics.

    Returns a deduplicated list of `{file, line, code, message, suggestion}` dicts
    for compiler warnings and errors.
    """
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for msg in _iter_cargo_messages(stdout):
        level = str(msg.get("level") or "")
        if level not in ("error", "warning") and not level.startswith("error"):
            continue
        code_obj = msg.get("code")
        code = str(code_obj.get("code") or "") if isinstance(code_obj, dict) else ""
        text = str(msg.get("message") or "")
        spans = msg.get("spans")
        primary: dict[str, object] | None = None
        if isinstance(spans, list) and spans:
            primary = next(
                (s for s in spans if isinstance(s, dict) and s.get("is_primary")),
                spans[0] if isinstance(spans[0], dict) else None,
            )
        file_name = str(primary.get("file_name") or "").replace("\\", "/") if primary else ""
        line_no = primary.get("line_start") if primary else None
        if not isinstance(line_no, int):
            line_no = None

        suggestion = ""
        if isinstance(spans, list):
            for sp in spans:
                if isinstance(sp, dict) and sp.get("suggested_replacement"):
                    suggestion = str(sp["suggested_replacement"])
                    break
        if not suggestion:
            children = msg.get("children")
            if isinstance(children, list):
                for child in children:
                    if not isinstance(child, dict):
                        continue
                    if child.get("level") != "help":
                        continue
                    child_spans = child.get("spans")
                    if isinstance(child_spans, list):
                        for sp in child_spans:
                            if isinstance(sp, dict) and sp.get("suggested_replacement"):
                                suggestion = str(sp["suggested_replacement"])
                                break
                    if not suggestion and child.get("message"):
                        suggestion = str(child["message"])
                    if suggestion:
                        break

        key = (file_name, line_no, code, text)
        if key in seen:
            continue
        seen.add(key)
        severity = "warning" if level == "warning" else "error"
        diags.append(
            {
                "file": file_name,
                "line": line_no,
                "code": code,
                "message": text,
                "suggestion": suggestion,
                "severity": severity,
            }
        )
    return diags


def _format_unittest_rerun_suggestion(test_label: str) -> str:
    """Format a repo-root runnable unittest re-run command from a unittest header label."""
    if "(" in test_label and test_label.endswith(")"):
        test_method = test_label[: test_label.find("(")].strip()
        test_target = test_label[test_label.find("(") + 1 : -1].strip()
    else:
        test_target = test_label.strip()
        test_method = ""
    if not test_target:
        return ""
    parts = [p for p in test_target.split(".") if p]
    if not parts:
        return ""
    mod_name = parts[1] if parts[0] == "tools" and len(parts) > 1 else parts[0]
    py = "python" if os.name == "nt" else "python3"
    if test_method:
        return f'Re-run: {py} -m unittest discover -s tools -p "{mod_name}.py" -k {test_method}'
    return f'Re-run: {py} -m unittest discover -s tools -p "{mod_name}.py"'


def parse_unittest_diagnostics(
    output: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse Python `unittest` FAIL/ERROR blocks into structured diagnostics.

    Returns a deduplicated list of `{file, line, code, message, suggestion}` dicts.
    """
    lines = (output or "").splitlines()
    root_resolved = root.resolve() if root is not None else None
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()

    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        if not _UNITTEST_DIVIDER_RE.fullmatch(line.strip()):
            i += 1
            continue
        if i + 1 >= n:
            break
        hm = _UNITTEST_HEADER_RE.match(lines[i + 1].strip())
        if not hm:
            i += 1
            continue
        kind, test_label = hm.group(1), hm.group(2).strip()
        j = i + 2
        if j < n and _UNITTEST_DIVIDER_RE.fullmatch(lines[j].strip()):
            j += 1
        block_lines: list[str] = []
        while j < n and not _UNITTEST_DIVIDER_RE.fullmatch(lines[j].strip()):
            block_lines.append(lines[j])
            j += 1

        frames: list[tuple[str, int]] = []
        for bl in block_lines:
            fm = _UNITTEST_FRAME_RE.match(bl)
            if fm:
                raw_path = fm.group(1)
                line_no = int(fm.group(2))
                norm_path = raw_path.replace("\\", "/")
                if root_resolved is not None:
                    try:
                        norm_path = (
                            pathlib.Path(raw_path).resolve().relative_to(root_resolved).as_posix()
                        )
                    except (OSError, ValueError):
                        pass
                frames.append((norm_path, line_no))

        # Prefer the last frame under the repo (or `tools/`), else the last frame overall.
        chosen_file = ""
        chosen_line: int | None = None
        if frames:
            repo_frames = [
                (fp, ln)
                for fp, ln in frames
                if not fp.startswith("/") and not (len(fp) >= 2 and fp[1] == ":")
            ]
            chosen_file, chosen_line = repo_frames[-1] if repo_frames else frames[-1]

        detail_line = ""
        for bl in reversed(block_lines):
            stripped = bl.strip()
            if stripped:
                detail_line = stripped
                break
        code = kind
        if detail_line:
            em = _UNITTEST_EXC_RE.match(detail_line)
            if em:
                code = em.group(1)
        message = f"{test_label}: {detail_line}" if detail_line else f"{kind}: {test_label}"
        suggestion = _format_unittest_rerun_suggestion(test_label)

        key = (chosen_file, chosen_line, code, message)
        if key not in seen:
            seen.add(key)
            diags.append(
                {
                    "file": chosen_file,
                    "line": chosen_line,
                    "code": code,
                    "message": message,
                    "suggestion": suggestion,
                    "severity": "error",
                }
            )
        i = j

    return diags


def _has_error_diagnostic(stdout: str) -> bool:
    """Return True if Cargo JSON output contains at least one error-level compiler message."""
    return any(
        str(msg.get("level") or "").startswith("error") for msg in _iter_cargo_messages(stdout)
    )


def _format_test_rerun_suggestion(
    tool: str,
    test_name: str,
    binary: str = "",
    *,
    is_windows: bool | None = None,
) -> str:
    """Format a copy-pasteable rerun command matching CI/wrapper defaults."""
    pkg = binary.split("::", 1)[0].strip() if binary else ""
    win = (os.name == "nt") if is_windows is None else is_windows
    env_prefix = ["$env:PEERPARTY_HOOKS='none';"] if win else ["PEERPARTY_HOOKS=none"]
    if tool == "nextest":
        parts = [*env_prefix, "cargo", "nextest", "run", "--profile", "ci", "--locked"]
        if pkg:
            parts.extend(["-p", pkg])
        if pkg == "peerparty_core":
            parts.extend(["--test-threads", "6"])
        parts.extend(["-E", f"'test(={test_name})'"])
        return f"Re-run: {' '.join(parts)}"
    parts = [*env_prefix, "cargo", "test", "--locked"]
    if pkg:
        parts.extend(["-p", pkg])
    parts.append("--")
    if pkg == "peerparty_core":
        parts.extend(["--test-threads", "6"])
    parts.extend(["--exact", test_name])
    return f"Re-run: {' '.join(parts)}"


def parse_test_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `cargo nextest` and `cargo test` failure output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    lines = (stdout or "").splitlines()

    # Pass 1: extract panic location and detail per test from stdout/stderr sections.
    # Keyed by test name (or `binary test_name` for nextest).
    details: dict[str, tuple[str, int | None, str]] = {}
    test_pkgs: dict[str, str] = {}
    current_pkg = ""
    i = 0
    while i < len(lines):
        raw = lines[i]
        rm = _CARGO_TEST_RUNNING_RE.match(raw)
        if rm:
            current_pkg = rm.group(2) if rm.group(1) == "unittests" else ""
            i += 1
            continue
        key_name: str | None = None
        alt_name: str | None = None
        nh = _NEXTEST_SECTION_HDR_RE.match(raw)
        ch = _CARGO_TEST_STDOUT_HDR_RE.match(raw) if not nh else None
        if nh:
            alt_name = nh.group(2)
            key_name = f"{nh.group(1)} {nh.group(2)}"
        elif ch:
            key_name = ch.group(1)
            if current_pkg:
                test_pkgs.setdefault(key_name, current_pkg)
        if key_name is None:
            i += 1
            continue

        j = i + 1
        panic_file = ""
        panic_line: int | None = None
        panic_msg = ""
        while j < len(lines):
            ln = lines[j]
            if (
                _NEXTEST_SECTION_HDR_RE.match(ln)
                or _CARGO_TEST_STDOUT_HDR_RE.match(ln)
                or ln.startswith("failures:")
            ):
                break
            pm = _RUST_PANIC_AT_RE.match(ln.strip())
            if pm:
                panic_file = _normalize_diag_path(pm.group(3), root=root)
                panic_line = int(pm.group(4))
                if pm.group(2):
                    panic_msg = pm.group(2).strip()
                else:
                    msg_lines: list[str] = []
                    k = j + 1
                    while k < len(lines):
                        cand = lines[k]
                        cand_s = cand.strip()
                        if (
                            not cand_s
                            or cand_s.startswith("note: run with")
                            or _NEXTEST_SECTION_HDR_RE.match(cand)
                            or _CARGO_TEST_STDOUT_HDR_RE.match(cand)
                            or cand.startswith("failures:")
                        ):
                            break
                        msg_lines.append(cand_s)
                        k += 1
                    panic_msg = "\n".join(msg_lines)
                break
            j += 1

        if panic_file or panic_msg:
            info = (panic_file, panic_line, panic_msg)
            details.setdefault(key_name, info)
            if alt_name:
                details.setdefault(alt_name, info)
        i = j

    # Pass 2: emit one diagnostic per failing test summary line.
    current_pkg = ""
    for raw in lines:
        rm = _CARGO_TEST_RUNNING_RE.match(raw)
        if rm:
            current_pkg = rm.group(2) if rm.group(1) == "unittests" else ""
            continue
        nm = _NEXTEST_FAIL_RE.match(raw)
        if nm:
            status = nm.group(1)
            binary = nm.group(2)
            test_name = nm.group(3)
            full_key = f"{binary} {test_name}"
            p_file, p_line, p_msg = (
                details.get(full_key) or details.get(test_name) or ("", None, "")
            )
            message = f"{full_key}: {p_msg}" if p_msg else f"{status}: {full_key}"
            suggestion = _format_test_rerun_suggestion("nextest", test_name, binary=binary)
            _dedup_append(
                diags,
                seen,
                file=p_file,
                line=p_line,
                code=status.lower(),
                message=message,
                suggestion=suggestion,
            )
            continue

        cm = _CARGO_TEST_FAIL_RE.match(raw)
        if cm:
            test_name = cm.group(1)
            p_file, p_line, p_msg = details.get(test_name) or ("", None, "")
            pkg = test_pkgs.get(test_name) or current_pkg
            message = f"{test_name}: {p_msg}" if p_msg else f"FAILED: {test_name}"
            suggestion = _format_test_rerun_suggestion("cargo-test", test_name, binary=pkg)
            _dedup_append(
                diags,
                seen,
                file=p_file,
                line=p_line,
                code="test-failed",
                message=message,
                suggestion=suggestion,
            )

    if not diags:
        _parse_rustc_text_diagnostics(
            lines,
            root=root,
            normalize_path=_normalize_diag_path,
            dedup_append=_dedup_append,
            diags=diags,
            seen=seen,
        )

    return diags


def parse_vk_layer_probe_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `tests/linux_runtime_probe.py --vk-layer ...` FAIL output into diagnostics."""
    return _parse_vk_layer_probe_diagnostics(
        stdout,
        root=root,
        normalize_path=_normalize_diag_path,
        dedup_append=_dedup_append,
    )
