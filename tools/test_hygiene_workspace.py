#!/usr/bin/env python3
"""Unit tests for workspace hygiene checks in tools/hygiene/workspace_checks.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class HygieneWorkspaceTests(unittest.TestCase):
    def test_check_py_file_sizes_scans_tools_and_tests(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tools_dir = root / "tools"
            tests_dir = root / "tests" / "sdk"
            pycache_dir = tests_dir / "__pycache__"
            tools_dir.mkdir(parents=True)
            pycache_dir.mkdir(parents=True)

            (tools_dir / "ok_tool.py").write_text("x = 1\n" * 5, encoding="utf-8")
            (tools_dir / "big_tool.py").write_text("x = 1\n" * 12, encoding="utf-8")
            (tests_dir / "ok_test.py").write_text("y = 2\n" * 5, encoding="utf-8")
            (tests_dir / "big_test.py").write_text("y = 2\n" * 12, encoding="utf-8")
            (pycache_dir / "ignored.py").write_text("z = 3\n" * 20, encoding="utf-8")

            errs = hc.check_py_file_sizes(root, max_lines=10)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(
                any("tools/big_tool.py: 12 lines exceeds limit of 10" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("tests/sdk/big_test.py: 12 lines exceeds limit of 10" in e for e in errs),
                errs,
            )


if __name__ == "__main__":
    unittest.main()
