"""Minimal Cargo.toml parser fallback for Python 3.10 (stdlib only).

Full developer tooling (`tools/verify.py`, `tools/hygiene_check.py`,
`tools/check_notices.py`) requires Python 3.11+ for stdlib `tomllib`.
This fallback exists so CI planners (`tools/workspace_graph.py ci-plan`,
`sanitizer-plan`, `miri-plan`) can parse `Cargo.toml` manifests on Python 3.10
runners (e.g., Ubuntu 22.04) without third-party dependencies.
"""

from __future__ import annotations

import pathlib
import re

try:
    import tomllib
except ModuleNotFoundError:  # Python 3.10 (e.g. Ubuntu 22.04)
    tomllib = None  # type: ignore[assignment]


def _find_unquoted_char(text: str, target: str) -> int:
    """Return index of first `target` outside single/double-quoted TOML strings, or -1."""
    quote: str | None = None
    escaped = False
    for idx, ch in enumerate(text):
        if quote is not None:
            if escaped:
                escaped = False
            elif quote == '"' and ch == "\\":
                escaped = True
            elif ch == quote:
                quote = None
        elif ch in ('"', "'"):
            quote = ch
        elif ch == target:
            return idx
    return -1


def _strip_toml_comment(line: str) -> str:
    idx = _find_unquoted_char(line, "#")
    return line[:idx] if idx != -1 else line


def _extract_quoted_strings(text: str) -> list[str]:
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch in ('"', "'"):
            quote = ch
            i += 1
            buf: list[str] = []
            escaped = False
            while i < n:
                c = text[i]
                i += 1
                if escaped:
                    buf.append(c)
                    escaped = False
                elif quote == '"' and c == "\\":
                    escaped = True
                elif c == quote:
                    break
                else:
                    buf.append(c)
            out.append("".join(buf))
        else:
            i += 1
    return out


def _parse_inline_dep(rhs: str) -> dict[str, object]:
    spec: dict[str, object] = {}
    m_path = re.search(r"""\bpath\s*=\s*(?:"([^"]*)"|'([^']*)')""", rhs)
    if m_path:
        spec["path"] = m_path.group(1) if m_path.group(1) is not None else m_path.group(2)
    if re.search(r"\bworkspace\s*=\s*true\b", rhs):
        spec["workspace"] = True
    return spec


def _fallback_parse_manifest(text: str) -> dict[str, object]:
    """Minimal Cargo.toml parser for Python 3.10 (extracts package.name,
    workspace.members, workspace.dependencies, and dependency path/workspace entries)."""
    result: dict[str, object] = {}
    section = ""
    collecting_members = False
    members: list[str] = []

    def ensure_dict(parent: dict[str, object], key: str) -> dict[str, object]:
        cur = parent.get(key)
        if not isinstance(cur, dict):
            cur = {}
            parent[key] = cur
        return cur

    def dep_table_for(sec: str) -> tuple[dict[str, object] | None, str | None]:
        if sec == "workspace.dependencies":
            return ensure_dict(ensure_dict(result, "workspace"), "dependencies"), None
        if sec.startswith("workspace.dependencies."):
            return (
                ensure_dict(ensure_dict(result, "workspace"), "dependencies"),
                sec[len("workspace.dependencies.") :],
            )
        if sec in ("dependencies", "dev-dependencies", "build-dependencies"):
            return ensure_dict(result, sec), None
        for prefix in ("dependencies.", "dev-dependencies.", "build-dependencies."):
            if sec.startswith(prefix):
                tbl = ensure_dict(result, prefix[:-1])
                return tbl, sec[len(prefix) :]
        m = re.match(
            r"""^target\.(?:'([^']+)'|"((?:\\.|[^"\\])+)"|([^.]+))\.(dependencies|dev-dependencies|build-dependencies)(?:\.(.+))?$""",
            sec,
        )
        if m:
            tgt_key = m.group(1) or m.group(2) or m.group(3)
            kind = m.group(4)
            named = m.group(5)
            tgt = ensure_dict(ensure_dict(result, "target"), tgt_key)
            return ensure_dict(tgt, kind), named
        return None, None

    for raw in text.splitlines():
        line = _strip_toml_comment(raw).strip()
        if not line:
            continue
        if collecting_members:
            close_idx = _find_unquoted_char(line, "]")
            chunk = line[:close_idx] if close_idx != -1 else line
            members.extend(_extract_quoted_strings(chunk))
            if close_idx != -1:
                collecting_members = False
                ensure_dict(result, "workspace")["members"] = members
            continue
        if line.startswith("[[") and line.endswith("]]"):
            section = ""
            continue
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1].strip()
            continue
        if "=" not in line:
            continue
        key_raw, rhs = line.split("=", 1)
        key = key_raw.strip().strip('"').strip("'")
        rhs = rhs.strip()

        if section == "package" and key == "name":
            vals = _extract_quoted_strings(rhs)
            if vals:
                ensure_dict(result, "package")["name"] = vals[0]
            continue

        if section == "workspace" and key == "members":
            bracket = _find_unquoted_char(rhs, "[")
            if bracket != -1:
                after = rhs[bracket + 1 :]
                close_idx = _find_unquoted_char(after, "]")
                chunk = after[:close_idx] if close_idx != -1 else after
                members = _extract_quoted_strings(chunk)
                if close_idx != -1:
                    ensure_dict(result, "workspace")["members"] = members
                else:
                    collecting_members = True
            continue

        tbl, named = dep_table_for(section)
        if tbl is None:
            continue
        if named is not None:
            entry = ensure_dict(tbl, named.strip('"').strip("'"))
            if key == "path":
                vals = _extract_quoted_strings(rhs)
                if vals:
                    entry["path"] = vals[0]
            elif key == "workspace" and rhs == "true":
                entry["workspace"] = True
        elif rhs.startswith("{"):
            spec = _parse_inline_dep(rhs)
            if spec:
                tbl[key] = spec
        elif "." in key_raw:
            dep_part, field_part = key_raw.rsplit(".", 1)
            dep_key = dep_part.strip().strip('"').strip("'")
            field = field_part.strip().strip('"').strip("'")
            if dep_key and field == "path":
                vals = _extract_quoted_strings(rhs)
                if vals:
                    ensure_dict(tbl, dep_key)["path"] = vals[0]
            elif dep_key and field == "workspace" and rhs == "true":
                ensure_dict(tbl, dep_key)["workspace"] = True

    return result


def load_toml(path: pathlib.Path, *, force_fallback: bool = False) -> dict[str, object]:
    text = path.read_text(encoding="utf-8")
    if tomllib is not None and not force_fallback:
        return tomllib.loads(text)
    return _fallback_parse_manifest(text)
