"""Scoped crate `AGENTS.md` sync and clippy-flag alignment checks."""

from __future__ import annotations

import pathlib
import re

from .workspace_checks import check_agents_guide_sync as _base_check_agents_guide_sync

_CLIPPY_CMD_RE = re.compile(r"`([^`]*\bcargo clippy\b[^`]*)`")
_REQUIRED_CLIPPY_FLAGS = ("-D warnings", "-D dead_code", "-D unused_imports")


def check_agents_clippy_flags(root: pathlib.Path) -> list[str]:
    """Verify every `cargo clippy` command in root and crate `AGENTS.md` / `CONTRIBUTING.md` includes CI deny flags."""
    errors: list[str] = []
    paths = [p for name in ("AGENTS.md", "CONTRIBUTING.md") if (p := root / name).is_file()]
    paths.extend(sorted(p for p in root.glob("crates/*/*/AGENTS.md") if p.is_file()))
    for path in paths:
        rel = path.relative_to(root).as_posix()
        for ln, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            for match in _CLIPPY_CMD_RE.finditer(line):
                cmd = match.group(1)
                missing = [flag for flag in _REQUIRED_CLIPPY_FLAGS if flag not in cmd]
                if missing:
                    errors.append(f"{rel}:{ln}: cargo clippy snippet missing {', '.join(missing)}")
    return errors


def check_agents_guide_sync(root: pathlib.Path) -> list[str]:
    """Verify `docs/architecture-map.md` Local Guides and crate `AGENTS.md` clippy flags."""
    errors = _base_check_agents_guide_sync(root)
    errors.extend(check_agents_clippy_flags(root))
    return errors
