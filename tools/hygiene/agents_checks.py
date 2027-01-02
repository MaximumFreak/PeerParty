"""Scoped crate `AGENTS.md` sync, clippy-flag, and nextest-profile alignment checks."""

from __future__ import annotations

import pathlib
import re

from .doc_checks import check_design_tier2c_count
from .workspace_checks import check_agents_guide_sync as _base_check_agents_guide_sync

_CLIPPY_CMD_RE = re.compile(r"\bcargo clippy\b")
_REQUIRED_CLIPPY_FLAGS = ("-D warnings", "-D dead_code", "-D unused_imports")
_NEXTEST_CMD_RE = re.compile(r"\bcargo nextest run\b[^\n`]*")
_INLINE_CODE_RE = re.compile(r"`([^`]+)`")
_FENCE_RE = re.compile(r"^\s*```")
_REQUIRED_NEXTEST_FLAG = "--profile ci"
_AGENTS_CRATE_COUNT_RE = re.compile(r"(?<!Tier\s)\b(\d+)\s+crates\b", re.IGNORECASE)


def _iter_doc_commands(text: str) -> list[tuple[int, str]]:
    """Return `(line_no, snippet)` for inline code spans and lines inside fenced code blocks."""
    out: list[tuple[int, str]] = []
    in_fence = False
    buf_start: int | None = None
    buf_parts: list[str] = []

    def _flush() -> None:
        nonlocal buf_start, buf_parts
        if buf_start is not None:
            out.append((buf_start, " ".join(buf_parts)))
            buf_start = None
            buf_parts = []

    for ln, line in enumerate(text.splitlines(), 1):
        if _FENCE_RE.match(line):
            if in_fence:
                _flush()
            in_fence = not in_fence
            continue
        if in_fence:
            stripped = line.rstrip()
            if stripped.endswith("\\"):
                if buf_start is None:
                    buf_start = ln
                part = stripped[:-1].strip() if buf_parts else stripped[:-1].rstrip()
                buf_parts.append(part)
            elif buf_start is not None:
                buf_parts.append(stripped.lstrip())
                _flush()
            else:
                out.append((ln, line))
        else:
            for match in _INLINE_CODE_RE.finditer(line):
                out.append((ln, match.group(1)))
    _flush()
    return out


def _agent_doc_paths(root: pathlib.Path) -> list[pathlib.Path]:
    paths = [
        p for name in ("AGENTS.md", "CONTRIBUTING.md", "README.md") if (p := root / name).is_file()
    ]
    docs_dir = root / "docs"
    if docs_dir.is_dir():
        adr_dir = docs_dir / "adr"
        for p in sorted(docs_dir.rglob("*.md")):
            if not p.is_file():
                continue
            if adr_dir in p.parents:
                continue
            paths.append(p)
    paths.extend(sorted(p for p in root.glob("crates/*/*/AGENTS.md") if p.is_file()))
    return paths


def check_agents_clippy_flags(root: pathlib.Path) -> list[str]:
    """Verify every `cargo clippy` command in root and crate `AGENTS.md` / `CONTRIBUTING.md` includes CI deny flags."""
    errors: list[str] = []
    for path in _agent_doc_paths(root):
        rel = path.relative_to(root).as_posix()
        for ln, cmd in _iter_doc_commands(path.read_text(encoding="utf-8")):
            if _CLIPPY_CMD_RE.search(cmd):
                missing = [flag for flag in _REQUIRED_CLIPPY_FLAGS if flag not in cmd]
                if missing:
                    errors.append(f"{rel}:{ln}: cargo clippy snippet missing {', '.join(missing)}")
    return errors


_CORE_PKG_RE = re.compile(r"(?:-p|--package)(?:=|\s+)peerparty_core\b")
_CORE_TEST_THREADS_RE = re.compile(r"--test-threads(?:=|\s+)6\b")


def check_agents_nextest_profile(root: pathlib.Path) -> list[str]:
    """Verify every `cargo nextest run` command in root and crate `AGENTS.md` / `CONTRIBUTING.md` includes `--profile ci` and `--test-threads 6` for `peerparty_core`."""
    errors: list[str] = []
    for path in _agent_doc_paths(root):
        rel = path.relative_to(root).as_posix()
        for ln, cmd in _iter_doc_commands(path.read_text(encoding="utf-8")):
            for match in _NEXTEST_CMD_RE.finditer(cmd):
                snippet = match.group(0)
                if _REQUIRED_NEXTEST_FLAG not in snippet:
                    errors.append(
                        f"{rel}:{ln}: cargo nextest run snippet missing {_REQUIRED_NEXTEST_FLAG}"
                    )
                if _CORE_PKG_RE.search(snippet) and not _CORE_TEST_THREADS_RE.search(snippet):
                    errors.append(
                        f"{rel}:{ln}: peerparty_core cargo nextest run snippet missing "
                        "--test-threads 6"
                    )
    return errors


def check_agents_crate_count(root: pathlib.Path) -> list[str]:
    """Verify workspace crate count prose in `AGENTS.md` matches the live workspace graph."""
    agents_md = root / "AGENTS.md"
    if not agents_md.is_file() or not (root / "Cargo.toml").is_file():
        return []
    import workspace_graph as wg

    graph = wg.load_workspace(root)
    expected = len(graph.members)
    errors: list[str] = []
    in_fence = False
    for ln, line in enumerate(agents_md.read_text(encoding="utf-8").splitlines(), 1):
        if _FENCE_RE.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        for m in _AGENTS_CRATE_COUNT_RE.finditer(line):
            found = int(m.group(1))
            if found != expected:
                errors.append(
                    f"AGENTS.md:{ln}: prose claims `{m.group(0)}` "
                    f"but workspace has {expected} crates"
                )
    return errors


_VERIFY_ADD_ARG_RE = re.compile(r"\.add_argument\(\s*\"(--[a-z0-9-]+)\"")
_VERIFY_DOC_FLAG_BULLET_RE = re.compile(r"^\s*-\s+`(--[a-z0-9-]+)(?:[\s`])")
_AGENTS_VERIFY_FLAG_COUNT_RE = re.compile(r"\b(\d+)-flag\b", re.IGNORECASE)


def check_agents_verify_flags(root: pathlib.Path) -> list[str]:
    """Verify `verify.py` CLI flags documented in `CONTRIBUTING.md` match `tools/verify/__init__.py`."""
    init_path = root / "tools" / "verify" / "__init__.py"
    contrib_path = root / "CONTRIBUTING.md"
    if not init_path.is_file() or not contrib_path.is_file():
        return []
    init_text = init_path.read_text(encoding="utf-8")
    actual_flags = set(_VERIFY_ADD_ARG_RE.findall(init_text))
    if not actual_flags:
        return []
    errors: list[str] = []
    agents_path = root / "AGENTS.md"
    if agents_path.is_file():
        expected = len(actual_flags)
        in_fence = False
        for ln, line in enumerate(agents_path.read_text(encoding="utf-8").splitlines(), 1):
            if _FENCE_RE.match(line):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            for flag_m in _AGENTS_VERIFY_FLAG_COUNT_RE.finditer(line):
                found = int(flag_m.group(1))
                if found != expected:
                    errors.append(
                        f"AGENTS.md:{ln}: prose claims `{flag_m.group(0)}` "
                        f"but tools/verify/__init__.py defines {expected} flags"
                    )
    contrib_text = contrib_path.read_text(encoding="utf-8")
    sec_m = re.search(
        r"(?ms)^##\s+Development & Verification\s*\n(.*?)(?=^## |\Z)",
        contrib_text,
    )
    if not sec_m:
        return errors
    doc_flags: set[str] = set()
    for line in sec_m.group(1).splitlines():
        m = _VERIFY_DOC_FLAG_BULLET_RE.match(line)
        if m:
            doc_flags.add(m.group(1))
    missing = sorted(actual_flags - doc_flags)
    stale = sorted(doc_flags - actual_flags)
    if missing:
        errors.append(f"CONTRIBUTING.md: missing verify.py flag(s): {', '.join(missing)}")
    if stale:
        errors.append(f"CONTRIBUTING.md: stale/unknown verify.py flag(s): {', '.join(stale)}")
    return errors


def check_agents_guide_sync(root: pathlib.Path) -> list[str]:
    """Verify `docs/architecture-map.md` Local Guides, crate counts, and crate `AGENTS.md` flags."""
    errors = _base_check_agents_guide_sync(root)
    errors.extend(check_agents_clippy_flags(root))
    errors.extend(check_agents_nextest_profile(root))
    errors.extend(check_agents_crate_count(root))
    errors.extend(check_agents_verify_flags(root))
    errors.extend(check_design_tier2c_count(root))
    return errors
