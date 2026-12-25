#!/usr/bin/env python3
"""Headless Linux runtime and Vulkan capture layer smoke probes for CI.

Thin CLI shim delegating to the cohesive `tests/linux_probe/` package so every
existing CI workflow, script, and doc invocation (`python3 tests/linux_runtime_probe.py ...`)
works identically.
"""

from __future__ import annotations

from linux_probe.cli import main

if __name__ == "__main__":
    raise SystemExit(main())
