#!/usr/bin/env python3
"""Executable compatibility shim for the `tools/verify/` package."""

from __future__ import annotations

import pathlib
import sys

if sys.version_info < (3, 11):
    raise SystemExit(
        f"tools/verify.py requires Python 3.11+ (stdlib tomllib); "
        f"found {sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}. "
        f"Install Python 3.11+ or run inside the dev container."
    )

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from verify import main  # noqa: E402

if __name__ == "__main__":
    raise SystemExit(main())
