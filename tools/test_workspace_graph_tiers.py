"""Unit tests for workspace_graph PR file pagination, cfg classification, and tier sub-ranks."""

from __future__ import annotations

import contextlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from workspace_graph import (  # noqa: E402
    check_dev_tier_direction,
    check_tier_direction,
    load_workspace,
)
from workspace_graph import cli as wg_cli  # noqa: E402
from workspace_graph.graph import classify_target_cfg  # noqa: E402


class WorkspaceGraphTierAndCfgTests(unittest.TestCase):
    def test_fetch_pr_files_counts_raw_objects_before_renames(self) -> None:
        renamed_stdout = "\n".join(
            json.dumps({"filename": f"new_{i}.rs", "previous_filename": f"old_{i}.rs"})
            for i in range(2000)
        )
        with mock.patch.object(
            wg_cli.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["gh"], 0, stdout=renamed_stdout, stderr=""),
        ):
            files = wg_cli.fetch_pr_files("owner/repo", "123")
        self.assertIsNotNone(files)
        assert files is not None
        self.assertEqual(len(files), 4000)
        self.assertEqual(files[:2], ["new_0.rs", "old_0.rs"])

        cap_stdout = "\n".join(
            json.dumps({"filename": f"f_{i}.rs", "previous_filename": None}) for i in range(3000)
        )
        with mock.patch.object(
            wg_cli.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["gh"], 0, stdout=cap_stdout, stderr=""),
        ):
            self.assertIsNone(wg_cli.fetch_pr_files("owner/repo", "123"))

    def test_classify_target_cfg_compound_expressions(self) -> None:
        cases = [
            ("cfg(windows)", "windows"),
            ("cfg(unix)", "unix"),
            ("cfg(not(unix))", "windows"),
            ("cfg(not(windows))", "unix"),
            ("cfg(any(windows, unix))", "always"),
            ("cfg(all(windows, not(unix)))", "windows"),
            ("cfg(all(unix, not(windows)))", "unix"),
            ('cfg(target_os = "windows")', "windows"),
            ('cfg(target_os = "linux")', "unix"),
            ('cfg(all(windows, target_arch = "x86_64"))', "windows"),
            ('cfg(target_arch = "x86_64")', "always"),
            ('cfg(not(target_os = "windows"))', "unix"),
            ('cfg(not(target_os = "linux"))', "windows"),
            ('cfg(any(target_os = "linux", target_os = "macos"))', "unix"),
            ('cfg(all(target_os != "windows", target_arch = "x86_64"))', "unix"),
            ('cfg(target_os != "windows")', "unix"),
            ('cfg(not(any(unix, target_os = "macos")))', "windows"),
            ('cfg(any(windows, target_arch = "x86_64"))', "always"),
            ("cfg(all(windows, unix))", "always"),
            ("x86_64-pc-windows-msvc", "windows"),
            ("x86_64-unknown-linux-gnu", "unix"),
        ]
        for expr, expected in cases:
            with self.subTest(expr=expr):
                self.assertEqual(classify_target_cfg(expr), expected)

    def test_tier1_and_tier2b_subranks_enforced(self) -> None:
        g = load_workspace()
        self.assertEqual(check_tier_direction(g), [])
        self.assertEqual(check_dev_tier_direction(g), [])
        core, hook_rt, vk_layer = (g.find_member(n) for n in ("core", "hook_rt", "vk_layer"))
        hook_input, hook_window, hook_saves = (
            g.find_member(n) for n in ("hook_input", "hook_window", "hook_saves")
        )
        assert core and hook_rt and vk_layer and hook_input and hook_window and hook_saves

        # Tier 1: core -> hook_rt forbidden; vk_layer must remain isolated.
        bad_t1 = replace(g, deps={**g.deps, core: g.deps[core] | frozenset({hook_rt})})
        self.assertTrue(any("higher Tier 1 sub-rank" in e for e in check_tier_direction(bad_t1)))
        bad_vk = replace(g, deps={**g.deps, vk_layer: g.deps[vk_layer] | frozenset({core})})
        self.assertTrue(any("isolated/sibling Tier 1" in e for e in check_tier_direction(bad_vk)))
        # Tier 2b: hook_input -> hook_window and hook_window -> hook_saves forbidden.
        up_2b = g.deps[hook_input] | frozenset({hook_window})
        bad_2b = replace(g, deps={**g.deps, hook_input: up_2b})
        self.assertTrue(any("higher Tier 2b sub-rank" in e for e in check_tier_direction(bad_2b)))
        dev_saves = g.dev_deps.get(hook_window, frozenset()) | frozenset({hook_saves})
        bad_dev = replace(g, dev_deps={**g.dev_deps, hook_window: dev_saves})
        errs_dev = check_dev_tier_direction(bad_dev)
        self.assertTrue(any("higher Tier 2b sub-rank" in e for e in errs_dev))
        # Unapproved same-subrank lateral edges are rejected in both 2a and 2b.
        scan, display, hook_video = (g.find_member(n) for n in ("scan", "display", "hook_video"))
        assert scan and display and hook_video
        bad_lat_2a = replace(g, deps={**g.deps, scan: g.deps[scan] | frozenset({display})})
        self.assertTrue(
            any("unapproved same-subrank" in e for e in check_tier_direction(bad_lat_2a))
        )
        bad_lat_2b = replace(
            g, deps={**g.deps, hook_input: g.deps[hook_input] | frozenset({hook_video})}
        )
        self.assertTrue(
            any("unapproved same-subrank" in e for e in check_tier_direction(bad_lat_2b))
        )

    def test_target_gated_dep_helpers(self) -> None:
        g = load_workspace()
        self.assertTrue(g.dep_is_target_gated("crates/app/host", "crates/app/steamos"))
        self.assertFalse(g.dep_is_target_gated("crates/app/host", "crates/app/rt"))
        self.assertIn("crates/app/steamos", g.deps_for_target("crates/app/host", "unix"))
        self.assertNotIn("crates/app/steamos", g.deps_for_target("crates/app/host", "windows"))
        self.assertIn("crates/app/host", g.rev_deps_for_target("crates/app/steamos", "unix"))
        self.assertNotIn("crates/app/host", g.rev_deps_for_target("crates/app/steamos", "windows"))
        win_aff = g.affected_members_for_target(["crates/app/steamos"], "windows")
        unix_aff = g.affected_members_for_target(["crates/app/steamos"], "unix")
        self.assertIn("crates/app/host", unix_aff)
        self.assertNotIn("crates/app/host", win_aff)

    def test_cycles_cli_flags(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "c" / "src"
            (src / "parent").mkdir(parents=True)
            (root / "Cargo.toml").write_text('[workspace]\nmembers = ["c"]\n', encoding="utf-8")
            (root / "c" / "Cargo.toml").write_text(
                '[package]\nname = "c"\nversion = "0.1.0"\n', encoding="utf-8"
            )
            (src / "lib.rs").write_text("mod parent;\n", encoding="utf-8")
            (src / "parent.rs").write_text(
                "mod child;\npub(crate) use child::Helper;\npub struct Parent;\n",
                encoding="utf-8",
            )
            (src / "parent" / "child.rs").write_text(
                "use super::Parent;\npub struct Helper;\n", encoding="utf-8"
            )

            # Default: ignores parent-child cycles and exits 0.
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = wg_cli.main(["--root", str(root), "cycles", "--json"])
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(buf.getvalue())["module_cycles"], {})

            # --include-parent-child reports the cycle, still exits 0 without --fail-on-module-cycles.
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = wg_cli.main(
                    ["--root", str(root), "cycles", "--include-parent-child", "--json"]
                )
            self.assertEqual(rc, 0)
            self.assertEqual(
                json.loads(buf.getvalue())["module_cycles"],
                {"c": [["parent", "parent::child"]]},
            )

            # --include-parent-child --fail-on-module-cycles exits 1.
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = wg_cli.main(
                    [
                        "--root",
                        str(root),
                        "cycles",
                        "--include-parent-child",
                        "--fail-on-module-cycles",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 1)
            self.assertEqual(
                json.loads(buf.getvalue())["module_cycles"],
                {"c": [["parent", "parent::child"]]},
            )


if __name__ == "__main__":
    unittest.main()
