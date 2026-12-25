"""Structured diagnostic parsers for hygiene, Cargo JSON, and unittest output."""

from __future__ import annotations

import json
import pathlib
import re

_UNITTEST_HEADER_RE = re.compile(r"^(FAIL|ERROR):\s+(.+)$")
_UNITTEST_FRAME_RE = re.compile(r'^\s*File\s+"([^"]+)",\s+line\s+(\d+),\s+in\s+(.+)$')
_UNITTEST_EXC_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_.]*(?:Error|Exception|Warning)?):\s*(.*)$")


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


def parse_cargo_diagnostics(stdout: str) -> list[dict[str, object]]:
    """Parse Cargo `--message-format=json` lines into structured diagnostics.

    Returns a deduplicated list of `{file, line, code, message, suggestion}` dicts
    for compiler warnings and errors.
    """
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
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
        if not isinstance(msg, dict):
            continue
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
        file_name = (
            str(primary.get("file_name") or "").replace("\\", "/") if primary else ""
        )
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
        diags.append(
            {
                "file": file_name,
                "line": line_no,
                "code": code,
                "message": text,
                "suggestion": suggestion,
            }
        )
    return diags


def parse_unittest_diagnostics(output: str, root: pathlib.Path | None = None) -> list[dict[str, object]]:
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
        if not line.startswith("=" * 20):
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
        if j < n and lines[j].startswith("-" * 20):
            j += 1
        block_lines: list[str] = []
        while j < n and not lines[j].startswith("=" * 20) and not lines[j].startswith("-" * 20):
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
                        norm_path = pathlib.Path(raw_path).resolve().relative_to(root_resolved).as_posix()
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
                }
            )
        i = j

    return diags


def _has_error_diagnostic(stdout: str) -> bool:
    """Return True if Cargo JSON output contains at least one error-level compiler message."""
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
        if isinstance(msg, dict) and str(msg.get("level") or "").startswith("error"):
            return True
    return False
