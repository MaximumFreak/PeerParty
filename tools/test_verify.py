#!/usr/bin/env python3
"""Unit tests for tools/verify.py planning logic."""

from __future__ import annotations

import pathlib
import sys
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import verify  # noqa: E402
import workspace_graph as wg  # noqa: E402


class VerifyPlanTests(unittest.TestCase):
    def setUp(self) -> None:
        self.graph = wg.load_workspace()

    def test_windows_docs_only_skips_cargo_checks_and_tests(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["README.md"],
            run_all=False,
            include_x86=True,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=True,
            python_exe="python",
        )
        self.assertEqual([s.name for s in steps], ["hygiene", "tools-tests", "rustfmt"])
        self.assertEqual(warnings, [])

    def test_windows_hook_change_plans_x64_x86_and_nextest(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["hook_shift/src/lib.rs"],
            run_all=False,
            include_x86=True,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=True,
            python_exe="python",
        )
        names = [s.name for s in steps]
        self.assertEqual(
            names,
            ["hygiene", "tools-tests", "rustfmt", "clippy-x64", "clippy-lib", "clippy-x86", "tests"],
        )
        self.assertEqual(warnings, [])
        by_name = {s.name: s for s in steps}
        self.assertIn("i686-pc-windows-msvc", by_name["clippy-x86"].cmd)
        self.assertEqual(by_name["tests"].cmd[:3], ("cargo", "nextest", "run"))
        self.assertEqual(by_name["tests"].env["PEERPARTY_HOOKS"], "none")

    def test_windows_missing_i686_warns_cleanly(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["hook_shift/src/lib.rs"],
            run_all=False,
            include_x86=True,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            python_exe="python",
        )
        self.assertNotIn("clippy-x86", [s.name for s in steps])
        self.assertNotIn("tests", [s.name for s in steps])
        self.assertEqual(len(warnings), 1)
        self.assertIn("i686-pc-windows-msvc", warnings[0])

    def test_windows_all_includes_app_clippy_and_bin_check(self) -> None:
        _, steps, _ = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=None,
            run_all=True,
            include_x86=False,
            skip_tests=False,
            has_nextest=False,
            has_i686_target=True,
            python_exe="python",
        )
        names = [s.name for s in steps]
        self.assertEqual(
            names,
            [
                "hygiene",
                "tools-tests",
                "rustfmt",
                "clippy-x64",
                "clippy-lib",
                "doc-check",
                "clippy-app",
                "bin-check",
                "tests",
            ],
        )
        by_name = {s.name: s for s in steps}
        self.assertEqual(by_name["doc-check"].env["RUSTDOCFLAGS"], "-D warnings")
        self.assertIn("dead_code", by_name["clippy-lib"].cmd)
        self.assertIn("-D", by_name["clippy-app"].cmd)
        self.assertIn("dead_code", by_name["clippy-app"].cmd)
        self.assertEqual(by_name["tests"].cmd[:2], ("cargo", "test"))

    def test_linux_all_plans_linux_clippy_bin_check_and_tests(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=True,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=False,
            python_exe="python3",
        )
        self.assertEqual(
            [s.name for s in steps],
            ["hygiene", "tools-tests", "rustfmt", "clippy-linux", "doc-check", "bin-check", "tests"],
        )
        self.assertEqual(warnings, [])
        by_name = {s.name: s for s in steps}
        self.assertNotIn("peerparty_hook", by_name["tests"].cmd)
        self.assertIn("peerparty_vk_layer", by_name["tests"].cmd)

    def test_rt_change_schedules_doc_check_on_windows_and_linux(self) -> None:
        _, win_steps, _ = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["rt/src/lib.rs"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            python_exe="python",
        )
        win_by_name = {s.name: s for s in win_steps}
        self.assertIn("doc-check", win_by_name)
        self.assertIn("peerparty_rt", win_by_name["doc-check"].cmd)
        self.assertEqual(win_by_name["doc-check"].env["RUSTDOCFLAGS"], "-D warnings")

        _, linux_steps, _ = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["rt/src/lib.rs"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            python_exe="python3",
        )
        linux_by_name = {s.name: s for s in linux_steps}
        self.assertIn("doc-check", linux_by_name)
        self.assertIn("peerparty_rt", linux_by_name["doc-check"].cmd)
        self.assertEqual(linux_by_name["doc-check"].env["RUSTDOCFLAGS"], "-D warnings")

        for plat, py in (("win32", "python"), ("linux", "python3")):
            _, scan_steps, _ = verify.build_plan(
                self.graph,
                platform_name=plat,
                changed_files=["scan/src/lib.rs"],
                run_all=False,
                include_x86=False,
                skip_tests=True,
                has_nextest=True,
                has_i686_target=False,
                python_exe=py,
            )
            by_name = {s.name: s for s in scan_steps}
            self.assertIn("doc-check", by_name)
            self.assertIn("peerparty_scan", by_name["doc-check"].cmd)
            self.assertEqual(by_name["doc-check"].env["RUSTDOCFLAGS"], "-D warnings")

    def test_build_fix_steps_order(self) -> None:
        steps = verify.build_fix_steps("python")
        self.assertEqual([s.name for s in steps], ["fix-fmt", "fix-map", "fix-baseline"])

    def test_run_steps_json_pass_and_fail(self) -> None:
        import contextlib
        import io
        import json

        ok_steps = [verify.Step("ok-step", (sys.executable, "-c", "print('hello')"))]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                ok_steps,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=["w1"],
                platform_name="win32",
                as_json=True,
            )
        self.assertEqual(rc, 0)
        data = json.loads(buf.getvalue())
        self.assertTrue(data["ok"])
        self.assertEqual(data["warnings"], ["w1"])
        self.assertEqual(data["steps"][0]["name"], "ok-step")
        self.assertEqual(data["steps"][0]["tail"], "")

        fail_steps = [
            verify.Step("fail-step", (sys.executable, "-c", "import sys; print('boom'); sys.exit(3)")),
            verify.Step("skipped-step", (sys.executable, "-c", "print('never')")),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                fail_steps,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="win32",
                as_json=True,
            )
        self.assertEqual(rc, 3)
        data = json.loads(buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertEqual(len(data["steps"]), 1)
        self.assertEqual(data["steps"][0]["rc"], 3)
        self.assertIn("boom", data["steps"][0]["tail"])


if __name__ == "__main__":
    unittest.main()
