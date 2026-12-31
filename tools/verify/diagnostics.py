"""Structured diagnostic parsers for hygiene, Cargo, unittest, and linter output."""

from __future__ import annotations

import json
import pathlib
import re

from .diagnostics_probes import (
    parse_rustc_text_diagnostics as _parse_rustc_text_diagnostics,
    parse_vk_layer_probe_diagnostics as _parse_vk_layer_probe_diagnostics,
)

_UNITTEST_DIVIDER_RE = re.compile(r"-{70}|={70}")
_UNITTEST_HEADER_RE = re.compile(r"^(FAIL|ERROR):\s+(.+)$")
_UNITTEST_FRAME_RE = re.compile(r'^\s*File\s+"([^"]+)",\s+line\s+(\d+),\s+in\s+(.+)$')
_UNITTEST_EXC_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_.]*(?:Error|Exception|Warning)?):\s*(.*)$")
_MACHETE_HEADER_RE = re.compile(r"^([^\s]+)\s+--\s+(.+?):?\s*$")
_MACHETE_DEP_RE = re.compile(r"^\s+([A-Za-z0-9_-]+)\s*$")
_MYPY_DIAG_RE = re.compile(
    r"^(.+?):(\d+)(?::\d+)?:\s+(error|warning|note):\s+(.*?)(?:\s+\[([A-Za-z0-9_-]+)\])?\s*$"
)
_RUFF_FORMAT_RE = re.compile(r"^Would reformat:\s+(.+?)\s*$")
_RUSTFMT_DIFF_RE = re.compile(r"^Diff in (.+?)(?:\s+at line\s+(\d+)|:(\d+)):?\s*$")
_VENDOR_RETOUR_LINE_RE = re.compile(r"^(vendor/retour/[^:\s]+):\s+(.+)$")
_SHADER_DRIFT_RE = re.compile(r"^DRIFT:\s+(\S+)\s+is out of date;\s*(.+)$")
_SHADER_NAGA_FAIL_RE = re.compile(r"^naga failed on\s+(\S+):\s*$")
_SHADER_NAGA_LINE_RE = re.compile(r":(\d+):(\d+)")
_MISSING_FILE_RE = re.compile(r"^Missing (?:directory:\s+)?(.+)$")
_NEXTEST_FAIL_RE = re.compile(
    r"^\s*(FAIL|TIMEOUT|SIGABRT|SIGSEGV|SIGKILL|LEAK)\s+\[[^\]]+\]\s+(?:\([^)]+\)\s+)?(\S+)\s+(\S+)\s*$"
)
_CARGO_TEST_FAIL_RE = re.compile(r"^test\s+(\S+)\s+\.\.\.\s+FAILED\s*$")
_CARGO_TEST_STDOUT_HDR_RE = re.compile(r"^----\s+(\S+)\s+stdout\s+----\s*$")
_NEXTEST_SECTION_HDR_RE = re.compile(r"^---\s+(?:STDOUT|STDERR):\s+(\S+)\s+(\S+)\s+---\s*$")
_RUST_PANIC_AT_RE = re.compile(
    r"^thread\s+'([^']+)'(?:\s+\(\d+\))?\s+panicked\s+at\s+"
    r"(?:'([^']*)',\s+)?([^:\s]+):(\d+):(\d+):?\s*$"
)


def _normalize_diag_path(raw_path: str, root: pathlib.Path | None = None) -> str:
    """Normalize a diagnostic file path to POSIX slashes, relative to `root` when possible."""
    text = (raw_path or "").strip()
    if not text:
        return ""
    norm_path = text.replace("\\", "/")
    if norm_path.startswith("./"):
        norm_path = norm_path[2:]
    if root is not None:
        try:
            norm_path = pathlib.Path(text).resolve().relative_to(root.resolve()).as_posix()
        except (OSError, ValueError):
            pass
    return norm_path


def _parse_json_items(stdout: str) -> list[dict[str, object]]:
    """Parse either a JSON array or NDJSON stream into a list of dicts."""
    raw = (stdout or "").strip()
    if not raw:
        return []
    try:
        data = json.loads(raw)
        if isinstance(data, list):
            return [item for item in data if isinstance(item, dict)]
        if isinstance(data, dict):
            return [data]
        return []
    except json.JSONDecodeError:
        items: list[dict[str, object]] = []
        for raw_line in raw.splitlines():
            line = raw_line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict):
                items.append(obj)
        return items


def _dedup_append(
    diags: list[dict[str, object]],
    seen: set[tuple[str, int | None, str, str]],
    *,
    file: str,
    line: int | None,
    code: str,
    message: str,
    suggestion: str,
    severity: str = "error",
) -> None:
    key = (file, line, code, message)
    if key in seen:
        return
    seen.add(key)
    diags.append(
        {
            "file": file,
            "line": line,
            "code": code,
            "message": message,
            "suggestion": suggestion,
            "severity": severity,
        }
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
        test_target = test_label
        if "(" in test_label and test_label.endswith(")"):
            test_target = test_label[test_label.find("(") + 1 : -1].strip()
        suggestion = f"Re-run: python3 -m unittest {test_target}" if test_target else ""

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


def parse_ruff_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `ruff check --output-format=json` output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for obj in _parse_json_items(stdout):
        filename = _normalize_diag_path(str(obj.get("filename") or ""), root=root)
        loc = obj.get("location")
        line_no = loc.get("row") if isinstance(loc, dict) else None
        if not isinstance(line_no, int):
            line_no = None
        code = str(obj.get("code") or "")
        message = str(obj.get("message") or "")
        fix = obj.get("fix")
        suggestion = str(fix.get("message") or "") if isinstance(fix, dict) else ""
        if not message and not code:
            continue
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=line_no,
            code=code,
            message=message,
            suggestion=suggestion,
        )
    return diags


def parse_typos_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `typos --format json` NDJSON output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for obj in _parse_json_items(stdout):
        if obj.get("type") != "typo":
            continue
        filename = _normalize_diag_path(str(obj.get("path") or ""), root=root)
        line_no = obj.get("line_num")
        if not isinstance(line_no, int):
            line_no = None
        typo = str(obj.get("typo") or "")
        raw_corr = obj.get("corrections")
        corrections = (
            [str(c) for c in raw_corr if c is not None] if isinstance(raw_corr, list) else []
        )
        if corrections:
            corr_msg = ", ".join(f"`{c}`" for c in corrections)
            message = f"`{typo}` should be {corr_msg}"
            suggestion = ", ".join(corrections)
        else:
            message = f"typo: `{typo}`"
            suggestion = ""
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=line_no,
            code="typo",
            message=message,
            suggestion=suggestion,
        )
    return diags


def parse_shellcheck_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `shellcheck -f json` output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for obj in _parse_json_items(stdout):
        filename = _normalize_diag_path(str(obj.get("file") or ""), root=root)
        line_no = obj.get("line")
        if not isinstance(line_no, int):
            line_no = None
        raw_code = obj.get("code")
        if isinstance(raw_code, int):
            code = f"SC{raw_code}"
        else:
            code = str(raw_code or "")
        message = str(obj.get("message") or "")
        suggestion = ""
        fix = obj.get("fix")
        if isinstance(fix, dict):
            repls = fix.get("replacements")
            if isinstance(repls, list):
                for rep in repls:
                    if isinstance(rep, dict) and rep.get("replacement"):
                        suggestion = str(rep["replacement"])
                        break
        if not message and not code:
            continue
        raw_level = str(obj.get("level") or "").lower()
        diag_severity = "warning" if raw_level in ("warning", "info", "style") else "error"
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=line_no,
            code=code,
            message=message,
            suggestion=suggestion,
            severity=diag_severity,
        )
    return diags


def parse_actionlint_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `actionlint -format '{{json .}}'` output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for obj in _parse_json_items(stdout):
        filename = _normalize_diag_path(str(obj.get("filepath") or ""), root=root)
        line_no = obj.get("line")
        if not isinstance(line_no, int):
            line_no = None
        code = str(obj.get("kind") or "actionlint")
        message = str(obj.get("message") or "")
        if not message:
            continue
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=line_no,
            code=code,
            message=message,
            suggestion="",
        )
    return diags


def parse_cargo_deny_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `cargo deny --format json check` NDJSON output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for obj in _parse_json_items(stdout):
        if obj.get("type") != "diagnostic":
            continue
        fields = obj.get("fields")
        if not isinstance(fields, dict):
            continue
        severity = str(fields.get("severity") or "").lower()
        if severity and severity not in ("error", "warning"):
            continue
        code = str(fields.get("code") or "")
        message = str(fields.get("message") or "")
        if not message and not code:
            continue

        file_name = _normalize_diag_path(str(fields.get("filename") or ""), root=root)
        line_no: int | None = None
        suggestion = ""
        labels = fields.get("labels")
        if isinstance(labels, list):
            for lbl in labels:
                if not isinstance(lbl, dict):
                    continue
                if not file_name and lbl.get("file"):
                    file_name = _normalize_diag_path(str(lbl["file"]), root=root)
                if line_no is None and isinstance(lbl.get("line"), int):
                    line_no = lbl["line"]
                if not suggestion and lbl.get("message"):
                    suggestion = str(lbl["message"])
        notes = fields.get("notes")
        if isinstance(notes, list):
            for note in notes:
                if note:
                    suggestion = str(note)
                    break

        diag_severity = "warning" if severity == "warning" else "error"
        _dedup_append(
            diags,
            seen,
            file=file_name,
            line=line_no,
            code=code,
            message=message,
            suggestion=suggestion,
            severity=diag_severity,
        )
    return diags


def _has_cargo_deny_error_diagnostic(stdout: str) -> bool:
    """Return True if `cargo deny --format json` contains an error-level diagnostic."""
    for obj in _parse_json_items(stdout):
        if obj.get("type") != "diagnostic":
            continue
        fields = obj.get("fields")
        if isinstance(fields, dict) and str(fields.get("severity") or "").lower() == "error":
            return True
    return False


def parse_cargo_machete_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `cargo machete` text output into structured unused-dependency diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    current_crate = ""
    current_manifest = ""
    for raw_line in (stdout or "").splitlines():
        if not raw_line.strip():
            current_crate = ""
            current_manifest = ""
            continue
        hm = _MACHETE_HEADER_RE.match(raw_line.strip())
        if hm:
            current_crate = hm.group(1)
            current_manifest = _normalize_diag_path(hm.group(2), root=root)
            continue
        if current_crate and current_manifest:
            dm = _MACHETE_DEP_RE.match(raw_line)
            if dm:
                dep = dm.group(1)
                _dedup_append(
                    diags,
                    seen,
                    file=current_manifest,
                    line=None,
                    code="unused-dependency",
                    message=f"Unused dependency `{dep}` in crate `{current_crate}`",
                    suggestion=(
                        f"Remove `{dep}` from {current_manifest} "
                        "or add it to [package.metadata.cargo-machete].ignored"
                    ),
                )
    return diags


def parse_mypy_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `mypy` text output (`path:line: error: ...`) into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for raw_line in (stdout or "").splitlines():
        m = _MYPY_DIAG_RE.match(raw_line.strip())
        if not m:
            continue
        severity = m.group(3)
        if severity == "note":
            continue
        filename = _normalize_diag_path(m.group(1), root=root)
        line_no = int(m.group(2))
        message = m.group(4).strip()
        code = m.group(5) or "mypy"
        if not message:
            continue
        diag_severity = "warning" if severity == "warning" else "error"
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=line_no,
            code=code,
            message=message,
            suggestion="",
            severity=diag_severity,
        )
    return diags


def parse_ruff_format_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `ruff format --check` output (`Would reformat: <path>`) into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for raw_line in (stdout or "").splitlines():
        m = _RUFF_FORMAT_RE.match(raw_line.strip())
        if not m:
            continue
        filename = _normalize_diag_path(m.group(1), root=root)
        if not filename:
            continue
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=None,
            code="format",
            message=f"Would reformat: {filename}",
            suggestion="Run: ruff format tools tests",
        )
    return diags


def parse_rustfmt_diagnostics(
    stdout: str, root: pathlib.Path | None = None, *, is_fuzz: bool = False
) -> list[dict[str, object]]:
    """Parse `cargo fmt --check` output (`Diff in <path> at line <n>:`) into diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    suggestion = (
        "Run: cargo fmt --manifest-path fuzz/Cargo.toml" if is_fuzz else "Run: cargo fmt --all"
    )
    for raw_line in (stdout or "").splitlines():
        m = _RUSTFMT_DIFF_RE.match(raw_line.strip())
        if not m:
            continue
        filename = _normalize_diag_path(m.group(1), root=root)
        line_str = m.group(2) or m.group(3)
        line_no = int(line_str) if line_str else None
        if not filename:
            continue
        msg = f"Diff in {filename}:{line_no}" if line_no is not None else f"Diff in {filename}"
        _dedup_append(
            diags,
            seen,
            file=filename,
            line=line_no,
            code="format",
            message=msg,
            suggestion=suggestion,
        )
    return diags


def parse_notices_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `tools/check_notices.py` output (text or `--json`) into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    suggestion = (
        "Regenerate THIRD-PARTY-NOTICES.md via third-party-notices.py "
        "(on Windows with cargo metadata)"
    )
    raw_lines: list[str]
    stripped_out = (stdout or "").strip()
    if stripped_out.startswith("{"):
        try:
            payload = json.loads(stripped_out)
        except json.JSONDecodeError:
            raw_lines = (stdout or "").splitlines()
        else:
            if isinstance(payload, dict) and isinstance(payload.get("errors"), list):
                raw_lines = [str(e) for e in payload["errors"]]
            else:
                raw_lines = (stdout or "").splitlines()
    else:
        raw_lines = (stdout or "").splitlines()
    for raw_line in raw_lines:
        line = raw_line.strip()
        if not line:
            continue
        if line.startswith("THIRD-PARTY-NOTICES.md: "):
            msg = line[len("THIRD-PARTY-NOTICES.md: ") :].strip()
            if "missing from notices" in msg:
                code = "missing-notice"
            elif "not present in Cargo.lock" in msg:
                code = "stale-notice"
            elif "does not match Cargo.lock" in msg:
                code = "version-mismatch"
            elif "header declares" in msg:
                code = "count-mismatch"
            else:
                code = "notices"
            _dedup_append(
                diags,
                seen,
                file="THIRD-PARTY-NOTICES.md",
                line=None,
                code=code,
                message=msg,
                suggestion=suggestion,
            )
            continue
        mm = _MISSING_FILE_RE.match(line)
        if mm:
            filename = _normalize_diag_path(mm.group(1), root=root)
            _dedup_append(
                diags,
                seen,
                file=filename,
                line=None,
                code="missing-file",
                message=line,
                suggestion=suggestion,
            )
    return diags


def parse_vendor_retour_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `tools/check_vendor_retour.py` output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    suggestion = (
        "Update vendor/retour/PATCHES.md and PATCHED_FILE_SHA256 "
        "in tools/check_vendor_retour.py if intentional"
    )
    for raw_line in (stdout or "").splitlines():
        line = raw_line.strip()
        if not line:
            continue
        vm = _VENDOR_RETOUR_LINE_RE.match(line)
        if vm:
            filename = _normalize_diag_path(vm.group(1), root=root)
            msg = vm.group(2).strip()
            if "SHA-256 mismatch" in msg:
                code = "sha256-mismatch"
            elif "missing" in msg.lower():
                code = "missing-file"
            else:
                code = "vendor-retour"
            _dedup_append(
                diags,
                seen,
                file=filename,
                line=None,
                code=code,
                message=msg,
                suggestion=suggestion,
            )
            continue
        mm = _MISSING_FILE_RE.match(line)
        if mm:
            filename = _normalize_diag_path(mm.group(1), root=root)
            _dedup_append(
                diags,
                seen,
                file=filename,
                line=None,
                code="missing-file",
                message=line,
                suggestion=suggestion,
            )
    return diags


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
    i = 0
    while i < len(lines):
        raw = lines[i]
        key_name: str | None = None
        alt_name: str | None = None
        nh = _NEXTEST_SECTION_HDR_RE.match(raw)
        ch = _CARGO_TEST_STDOUT_HDR_RE.match(raw) if not nh else None
        if nh:
            alt_name = nh.group(2)
            key_name = f"{nh.group(1)} {nh.group(2)}"
        elif ch:
            key_name = ch.group(1)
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
    for raw in lines:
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
            suggestion = f"Re-run: cargo nextest run {test_name}"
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
            message = f"{test_name}: {p_msg}" if p_msg else f"FAILED: {test_name}"
            suggestion = f"Re-run: cargo test -- {test_name}"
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


def parse_shader_diagnostics(
    stdout: str, root: pathlib.Path | None = None
) -> list[dict[str, object]]:
    """Parse `tools/vk_shaders.py --check` output into structured diagnostics."""
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    lines = (stdout or "").splitlines()
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i].strip()
        if not line:
            i += 1
            continue
        dm = _SHADER_DRIFT_RE.match(line)
        if dm:
            filename = _normalize_diag_path(dm.group(1), root=root)
            _dedup_append(
                diags,
                seen,
                file=filename,
                line=None,
                code="shader-drift",
                message=f"{filename} is out of date",
                suggestion="Run: python3 tools/vk_shaders.py",
            )
            i += 1
            continue
        nm = _SHADER_NAGA_FAIL_RE.match(line)
        if nm:
            filename = _normalize_diag_path(nm.group(1), root=root)
            detail_lines: list[str] = []
            line_no: int | None = None
            j = i + 1
            while j < n:
                cand = lines[j].strip()
                if not cand:
                    j += 1
                    continue
                if _SHADER_DRIFT_RE.match(cand) or _SHADER_NAGA_FAIL_RE.match(cand):
                    break
                if line_no is None:
                    lm = _SHADER_NAGA_LINE_RE.search(cand)
                    if lm:
                        line_no = int(lm.group(1))
                detail_lines.append(cand)
                j += 1
            message = (
                f"naga failed on {filename}: {' | '.join(detail_lines[:3])}"
                if detail_lines
                else f"naga failed on {filename}"
            )
            _dedup_append(
                diags,
                seen,
                file=filename,
                line=line_no,
                code="naga-compile-error",
                message=message,
                suggestion="Fix GLSL shader syntax and run: python3 tools/vk_shaders.py",
            )
            i = j
            continue
        if line.startswith("naga isn't on PATH"):
            _dedup_append(
                diags,
                seen,
                file="tools/vk_shaders.py",
                line=None,
                code="missing-tool",
                message=line,
                suggestion="Install naga: cargo install naga-cli",
            )
        i += 1
    return diags
