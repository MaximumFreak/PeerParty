#!/usr/bin/env python3
"""Unit tests for workspace hygiene checks in tools/hygiene/workspace_checks.py."""

from __future__ import annotations

import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402
from hygiene import workspace_checks as wc  # noqa: E402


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

    def test_parse_hub_modules_supports_pub_crate_and_non_ref(self) -> None:
        hub_text = """
pub(crate) static OTHER_LOBBIES: &[&str] = &[
    crate::alpha::NS,
    crate::beta::sub::ROOM_NS,
];
pub(crate) static OVERLAY: &[&OverlayListener] = &[
    &crate::steam::OVERLAY,
];
pub(crate) static SCHANNEL: &[&SchannelService] = &[
    &crate::gamma::SCHANNEL,
];
"""
        self.assertEqual(wc._parse_hub_modules(hub_text, "OTHER_LOBBIES"), ["alpha", "beta"])
        self.assertEqual(wc._parse_hub_modules(hub_text, "OVERLAY"), ["steam"])
        self.assertEqual(wc._parse_hub_modules(hub_text, "SCHANNEL"), ["gamma"])

    def test_check_parent_child_cycles_ratchet(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "demo" / "src"
            (src / "parent").mkdir(parents=True)
            (src / "lib.rs").write_text("pub mod parent;\n", encoding="utf-8")
            (src / "parent" / "mod.rs").write_text(
                "pub mod child;\nuse child::X;\n", encoding="utf-8"
            )
            (src / "parent" / "child.rs").write_text(
                "use super::Y;\npub const X: i32 = 1;\n", encoding="utf-8"
            )
            bp = root / "tools" / "parent_child_cycles_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text("{}", encoding="utf-8")

            errs = wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("new parent-child module cycle", errs[0])

            # Baselined cycle passes.
            bp.write_text(
                json.dumps({"crates/demo": [["parent", "parent::child"]]}), encoding="utf-8"
            )
            self.assertEqual(
                wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp), []
            )

            # Removing the cycle triggers stale-entry failure.
            (src / "parent" / "child.rs").write_text("pub const X: i32 = 1;\n", encoding="utf-8")
            stale_errs = wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp)
            self.assertEqual(len(stale_errs), 1, stale_errs)
            self.assertIn("stale cycle entry", stale_errs[0])

    def test_check_parent_child_cycles_scc_size_and_count_ratchet(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "demo" / "src"
            (src / "parent").mkdir(parents=True)
            (src / "lib.rs").write_text("pub mod parent;\n", encoding="utf-8")
            (src / "parent" / "mod.rs").write_text(
                "pub mod a;\npub mod b;\nuse a::A;\nuse b::B;\n", encoding="utf-8"
            )
            (src / "parent" / "a.rs").write_text(
                "use super::Y;\npub const A: i32 = 1;\n", encoding="utf-8"
            )
            (src / "parent" / "b.rs").write_text(
                "use super::Y;\npub const B: i32 = 2;\n", encoding="utf-8"
            )
            bp = root / "tools" / "parent_child_cycles_baseline.json"
            bp.parent.mkdir(parents=True)

            # Growing an existing baselined SCC from 2 to 3 members must fail.
            bp.write_text(json.dumps({"crates/demo": [["parent", "parent::a"]]}), encoding="utf-8")
            grow_errs = wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp)
            self.assertTrue(any("grew" in e or "exceeds" in e for e in grow_errs), grow_errs)
            self.assertTrue(any("multi-module tangle" in e for e in grow_errs), grow_errs)

            # A brand-new 3-member SCC must be reported distinctly as a multi-module tangle.
            bp.write_text("{}", encoding="utf-8")
            new_tangle_errs = wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp)
            self.assertTrue(
                any("new multi-module tangle (3 members)" in e for e in new_tangle_errs),
                new_tangle_errs,
            )

            # Exact 3-member SCC passes.
            bp.write_text(
                json.dumps({"crates/demo": [["parent", "parent::a", "parent::b"]]}),
                encoding="utf-8",
            )
            self.assertEqual(
                wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp), []
            )

            # Adding a second independent cycle increases SCC count beyond baseline.
            (src / "other").mkdir(parents=True)
            (src / "lib.rs").write_text("pub mod parent;\npub mod other;\n", encoding="utf-8")
            (src / "other" / "mod.rs").write_text("pub mod c;\nuse c::C;\n", encoding="utf-8")
            (src / "other" / "c.rs").write_text(
                "use super::Z;\npub const C: i32 = 3;\n", encoding="utf-8"
            )
            count_errs = wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp)
            self.assertTrue(any("count" in e or "other" in e for e in count_errs), count_errs)

            # Replacing a smaller baselined SCC with a larger non-superset SCC must fail max-size check.
            (src / "other" / "d.rs").write_text(
                "use super::Z;\npub const D: i32 = 4;\n", encoding="utf-8"
            )
            (src / "other" / "mod.rs").write_text(
                "pub mod c;\npub mod d;\nuse c::C;\nuse d::D;\n", encoding="utf-8"
            )
            bp.write_text(json.dumps({"crates/demo": [["parent", "parent::a"]]}), encoding="utf-8")
            (src / "parent" / "mod.rs").write_text("pub mod a;\n", encoding="utf-8")
            max_errs = wc.check_parent_child_cycles(root, ["crates/demo"], baseline_path=bp)
            self.assertTrue(
                any(
                    "max parent-child module cycle SCC size grew from 2 to 3" in e for e in max_errs
                ),
                max_errs,
            )


if __name__ == "__main__":
    unittest.main()
