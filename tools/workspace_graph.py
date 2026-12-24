#!/usr/bin/env python3
"""Executable compatibility shim for the `tools/workspace_graph/` package."""

from __future__ import annotations

import pathlib
import sys

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from workspace_graph import main  # noqa: E402

if __name__ == "__main__":
    raise SystemExit(main())
