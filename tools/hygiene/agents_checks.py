"""Scoped crate `AGENTS.md` sync, clippy-flag, and nextest-profile alignment checks."""

from __future__ import annotations

import pathlib
import re

from .workspace_checks import check_agents_guide_sync as _base_check_agents_guide_sync

_CLIPPY_CMD_RE = re.compile(r"\bcargo clippy\b")
_REQUIRED_CLIPPY_FLAGS = ("-D warnings", "-D dead_code", "-D unused_imports")
_NEXTEST_CMD_RE = re.compile(r"\bcargo nextest run\b[^\n`]*")
_INLINE_CODE_RE = re.compile(r"`([^`]+)`")
_FENCE_RE = re.compile(r"^\s*```")
_REQUIRED_NEXTEST_FLAG = "--profile ci"


def _iter_doc_commands(text: str) -> list[tuple[int, str]]:
    """Return `(line_no, snippet)` for inline code spans and lines inside fenced code blocks."""
    out: list[tuple[int, str]] = []
    in_fence = False
    for ln, line in enumerate(text.splitlines(), 1):
        if _FENCE_RE.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            out.append((ln, line))
        else:
            for match in _INLINE_CODE_RE.finditer(line):
                out.append((ln, match.group(1)))
    return out


def _agent_doc_paths(root: pathlib.Path) -> list[pathlib.Path]:
    paths = [p for name in ("AGENTS.md", "CONTRIBUTING.md") if (p := root / name).is_file()]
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


def check_agents_nextest_profile(root: pathlib.Path) -> list[str]:
    """Verify every `cargo nextest run` command in root and crate `AGENTS.md` / `CONTRIBUTING.md` includes `--profile ci`."""
    errors: list[str] = []
    for path in _agent_doc_paths(root):
        rel = path.relative_to(root).as_posix()
        for ln, cmd in _iter_doc_commands(path.read_text(encoding="utf-8")):
            for match in _NEXTEST_CMD_RE.finditer(cmd):
                if _REQUIRED_NEXTEST_FLAG not in match.group(0):
                    errors.append(
                        f"{rel}:{ln}: cargo nextest run snippet missing {_REQUIRED_NEXTEST_FLAG}"
                    )
    return errors


def check_agents_guide_sync(root: pathlib.Path) -> list[str]:
    """Verify `docs/architecture-map.md` Local Guides and crate `AGENTS.md` clippy/nextest flags."""
    errors = _base_check_agents_guide_sync(root)
    errors.extend(check_agents_clippy_flags(root))
    errors.extend(check_agents_nextest_profile(root))
    return errors
