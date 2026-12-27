#!/usr/bin/env python3
"""Unit tests for tools/verify.py planning logic."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import subprocess
import sys
import unittest
from unittest import mock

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
            skip_deny=True,
            skip_machete=True,
            check_linters=False,
            python_exe="python",
        )
        self.assertEqual([s.name for s in steps], ["hygiene"])
        self.assertEqual(warnings, [])

    def test_windows_hook_change_plans_x64_x86_and_nextest(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["crates/hooks/hook_shift/src/lib.rs"],
            run_all=False,
            include_x86=True,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=True,
            skip_deny=True,
            skip_machete=True,
            check_linters=False,
            python_exe="python",
        )
        names = [s.name for s in steps]
        self.assertEqual(
            names,
            [
                "hygiene",
                "rustfmt",
                "clippy-x64",
                "clippy-lib",
                "doc-check",
                "clippy-x86",
                "tests",
                "tests-x86",
            ],
        )
        self.assertEqual(warnings, [])
        by_name = {s.name: s for s in steps}
        self.assertIn("dead_code", by_name["clippy-x64"].cmd)
        self.assertIn("unused_imports", by_name["clippy-x64"].cmd)
        self.assertIn("i686-pc-windows-msvc", by_name["clippy-x86"].cmd)
        self.assertIn("dead_code", by_name["clippy-x86"].cmd)
        self.assertIn("unused_imports", by_name["clippy-x86"].cmd)
        self.assertEqual(by_name["tests"].cmd[:3], ("cargo", "nextest", "run"))
        self.assertEqual(by_name["tests"].env["PEERPARTY_HOOKS"], "none")
        self.assertEqual(
            by_name["tests-x86"].cmd[:5], ("cargo", "nextest", "run", "--profile", "ci")
        )
        self.assertIn("--lib", by_name["tests-x86"].cmd)
        self.assertIn("i686-pc-windows-msvc", by_name["tests-x86"].cmd)
        self.assertIn("peerparty_hook_shift", by_name["tests-x86"].cmd)
        self.assertEqual(by_name["tests-x86"].env["PEERPARTY_HOOKS"], "none")

    def test_windows_missing_i686_warns_cleanly(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["crates/hooks/hook_shift/src/lib.rs"],
            run_all=False,
            include_x86=True,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            skip_deny=True,
            skip_machete=True,
            check_linters=False,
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
            skip_deny=True,
            skip_machete=True,
            python_exe="python",
        )
        names = [s.name for s in steps]
        self.assertEqual(
            names,
            [
                "hygiene",
                "tools-tests",
                "rustfmt",
                "rustfmt-fuzz",
                "check-notices",
                "clippy-x64",
                "clippy-lib",
                "doc-check",
                "clippy-app",
                "bin-check",
                "tests",
                "doctests",
            ],
        )
        by_name = {s.name: s for s in steps}
        self.assertEqual(by_name["doc-check"].env["RUSTDOCFLAGS"], "-D warnings")
        self.assertIn("dead_code", by_name["clippy-lib"].cmd)
        self.assertIn("-D", by_name["clippy-app"].cmd)
        self.assertIn("dead_code", by_name["clippy-app"].cmd)
        self.assertEqual(by_name["tests"].cmd[:2], ("cargo", "test"))
        self.assertEqual(by_name["doctests"].cmd[:4], ("cargo", "test", "--doc", "--locked"))
        self.assertIn("peerparty_base", by_name["doctests"].cmd)
        self.assertIn("peerparty_protocol", by_name["doctests"].cmd)
        self.assertIn("peerparty_vk_proto", by_name["doctests"].cmd)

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
            skip_deny=True,
            skip_machete=True,
            check_linters=False,
            python_exe="python3",
        )
        self.assertEqual(
            [s.name for s in steps],
            [
                "hygiene",
                "tools-tests",
                "rustfmt",
                "rustfmt-fuzz",
                "check-notices",
                "clippy-linux",
                "doc-check",
                "bin-check",
                "feature-check-no-default-peerparty_base",
                "feature-check-all-peerparty_base",
                "feature-check-no-default-peerparty_protocol",
                "feature-check-all-peerparty_protocol",
                "feature-check-no-default-peerparty_vk_proto",
                "feature-check-all-peerparty_vk_proto",
                "feature-check-no-default-peerparty_core",
                "feature-check-all-peerparty_core",
                "tests",
                "doctests",
            ],
        )
        self.assertEqual(warnings, [])
        by_name = {s.name: s for s in steps}
        self.assertNotIn("peerparty_hook", by_name["tests"].cmd)
        self.assertIn("peerparty_vk_layer", by_name["tests"].cmd)
        self.assertEqual(by_name["doctests"].cmd[:4], ("cargo", "test", "--doc", "--locked"))
        self.assertIn("peerparty_base", by_name["doctests"].cmd)

    def test_rt_change_schedules_doc_check_on_windows_and_linux(self) -> None:
        _, win_steps, _ = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=["crates/app/rt/src/lib.rs"],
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
            changed_files=["crates/app/rt/src/lib.rs"],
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
                changed_files=["crates/app/scan/src/lib.rs"],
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
        self.assertEqual([s.name for s in steps], ["fix-fmt", "fix-map"])

    def test_run_steps_json_pass_and_fail(self) -> None:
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
            verify.Step(
                "fail-step", (sys.executable, "-c", "import sys; print('boom'); sys.exit(3)")
            ),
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

    def test_resolve_target_platform(self) -> None:
        self.assertEqual(verify.resolve_target_platform("win32"), "win32")
        self.assertEqual(verify.resolve_target_platform("linux"), "linux")
        self.assertEqual(verify.resolve_target_platform("win32", force_linux=True), "linux")
        self.assertEqual(verify.resolve_target_platform("win32", platform_arg="linux"), "linux")
        self.assertEqual(verify.resolve_target_platform("linux", platform_arg="win32"), "win32")
        self.assertEqual(verify.resolve_target_platform("linux", platform_arg="auto"), "linux")

    def test_main_linux_dry_run_text_on_windows_host(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify, "detect_nextest", return_value=True),
            mock.patch.object(verify, "dispatch_to_wsl") as mock_wsl,
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(["--linux", "--all", "--dry-run"])
        self.assertEqual(rc, 0)
        mock_wsl.assert_not_called()
        out = buf.getvalue()
        self.assertIn("verify plan (linux, all workspace crates):", out)
        self.assertIn("[clippy-linux]", out)
        self.assertIn("[doc-check]", out)
        self.assertIn("[bin-check]", out)
        self.assertNotIn("[clippy-x64]", out)

    def test_main_linux_and_platform_dry_run_json(self) -> None:
        for flag_args in (["--linux"], ["--platform", "linux"]):
            buf = io.StringIO()
            with (
                mock.patch.object(verify.os, "name", "nt"),
                mock.patch.object(verify, "detect_nextest", return_value=False),
                mock.patch.object(verify, "detect_cargo_deny", return_value=False),
                mock.patch.object(verify, "detect_cargo_machete", return_value=False),
                mock.patch.object(verify, "detect_actionlint", return_value=False),
                mock.patch.object(verify, "detect_shellcheck", return_value=False),
                mock.patch.object(verify, "detect_ruff", return_value=False),
                mock.patch.object(verify, "detect_typos", return_value=False),
                mock.patch.object(verify, "detect_i686_target") as mock_i686,
                contextlib.redirect_stdout(buf),
            ):
                rc = verify.main([*flag_args, "--all", "--dry-run", "--json"])
            self.assertEqual(rc, 0)
            mock_i686.assert_not_called()
            data = json.loads(buf.getvalue())
            self.assertEqual(data["platform"], "linux")
            self.assertTrue(data["run_all"])
            self.assertEqual(data["base"], "origin/main")
            self.assertIs(data["no_cargo"], False)
            self.assertIs(data["no_x86"], False)
            self.assertIs(data["skip_deny"], False)
            self.assertIs(data["skip_machete"], False)
            self.assertIs(data["skip_tests"], False)
            self.assertIs(data["strict"], False)
            self.assertIs(data["fix"], False)
            self.assertIs(data["keep_going"], False)
            names = [s["name"] for s in data["steps"]]
            self.assertEqual(
                names,
                [
                    "hygiene",
                    "tools-tests",
                    "rustfmt",
                    "rustfmt-fuzz",
                    "check-notices",
                    "clippy-linux",
                    "doc-check",
                    "bin-check",
                    "feature-check-no-default-peerparty_base",
                    "feature-check-all-peerparty_base",
                    "feature-check-no-default-peerparty_protocol",
                    "feature-check-all-peerparty_protocol",
                    "feature-check-no-default-peerparty_vk_proto",
                    "feature-check-all-peerparty_vk_proto",
                    "feature-check-no-default-peerparty_core",
                    "feature-check-all-peerparty_core",
                    "tests",
                    "doctests",
                ],
            )
            self.assertEqual(len(data["warnings"]), 6)
            self.assertTrue(any("cargo-deny" in w for w in data["warnings"]))
            self.assertTrue(any("cargo-machete" in w for w in data["warnings"]))
            for linter in ("actionlint", "shellcheck", "ruff", "typos"):
                self.assertTrue(any(linter in w for w in data["warnings"]), linter)

    def test_no_cargo_plan_and_fix_steps(self) -> None:
        _, steps, warnings = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=True,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=True,
            no_cargo=True,
            has_cargo_deny=True,
            has_cargo_machete=True,
            python_exe="python3",
        )
        self.assertEqual([s.name for s in steps], ["hygiene", "tools-tests"])
        self.assertEqual(warnings, [])

        fix_steps = verify.build_fix_steps("python3", no_cargo=True)
        self.assertEqual([s.name for s in fix_steps], ["fix-map"])

    def test_optional_cargo_deny_and_machete_plan(self) -> None:
        _, steps_present, warnings_present = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["README.md"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            has_cargo_deny=True,
            has_cargo_machete=True,
            python_exe="python3",
            gate_by_paths=False,
            check_linters=False,
        )
        self.assertEqual(
            [s.name for s in steps_present],
            [
                "hygiene",
                "tools-tests",
                "rustfmt",
                "rustfmt-fuzz",
                "cargo-deny",
                "cargo-deny-fuzz",
                "check-notices",
                "cargo-machete",
            ],
        )
        self.assertEqual(warnings_present, [])
        by_name = {s.name: s for s in steps_present}
        self.assertEqual(
            by_name["cargo-deny"].cmd,
            ("cargo", "deny", "check", "licenses", "bans", "sources", "advisories", "--locked"),
        )
        self.assertEqual(
            by_name["cargo-deny-fuzz"].cmd,
            (
                "cargo",
                "deny",
                "check",
                "advisories",
                "sources",
                "--config",
                "deny.toml",
                "--locked",
                "--manifest-path",
                "fuzz/Cargo.toml",
            ),
        )
        self.assertEqual(by_name["check-notices"].cmd, ("python3", "tools/check_notices.py"))
        self.assertEqual(by_name["cargo-machete"].cmd, ("cargo", "machete"))

        _, steps_missing, warnings_missing = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["README.md"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            has_cargo_deny=False,
            has_cargo_machete=False,
            python_exe="python3",
            gate_by_paths=False,
            check_linters=False,
        )
        self.assertEqual(
            [s.name for s in steps_missing],
            ["hygiene", "tools-tests", "rustfmt", "rustfmt-fuzz", "check-notices"],
        )
        self.assertEqual(len(warnings_missing), 2)

        _, steps_gated, warnings_gated = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["README.md"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            has_cargo_deny=True,
            has_cargo_machete=True,
            check_linters=False,
            python_exe="python3",
        )
        self.assertEqual([s.name for s in steps_gated], ["hygiene"])
        self.assertEqual(warnings_gated, [])

    def test_doc_crates_linux_includes_hook_rt(self) -> None:
        self.assertIs(verify.DOC_CRATES_LINUX, wg.DOC_CRATES_LINUX)
        self.assertIs(verify.linux_doc_crates, wg.linux_doc_crates)
        self.assertIn("peerparty_hook_rt", verify.DOC_CRATES_LINUX)

    def test_linux_doc_crates_is_derived_from_workspace_graph(self) -> None:
        derived = verify.linux_doc_crates(self.graph)
        self.assertEqual(derived, verify.DOC_CRATES_LINUX)
        self.assertIn("peerparty_base", derived)
        self.assertIn("peerparty_vk_layer", derived)
        self.assertIn("peerparty_rt", derived)
        self.assertIn("peerparty_hook_rt", derived)
        self.assertNotIn("peerparty", derived)
        self.assertNotIn("peerparty_hook", derived)

        # Adding a synthetic app crate to a copy of the graph updates the derived set.
        extra_member = "crates/app/synth_doc_crate"
        custom_graph = wg.WorkspaceGraph(
            root=self.graph.root,
            members=(*self.graph.members, extra_member),
            pkg_name={**self.graph.pkg_name, extra_member: "peerparty_synth_doc_crate"},
            deps={**self.graph.deps, extra_member: frozenset()},
            all_deps={**self.graph.all_deps, extra_member: frozenset()},
            rev_deps={**self.graph.rev_deps, extra_member: frozenset()},
        )
        with mock.patch.object(wg, "APP_MEMBERS", wg.APP_MEMBERS | {"synth_doc_crate"}):
            self.assertIn("peerparty_synth_doc_crate", verify.linux_doc_crates(custom_graph))

    def test_main_no_cargo_skips_detectors_and_wsl(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify, "dispatch_to_wsl") as mock_wsl,
            mock.patch.object(verify, "detect_nextest") as mock_nextest,
            mock.patch.object(verify, "detect_cargo_deny") as mock_deny,
            mock.patch.object(verify, "detect_cargo_machete") as mock_machete,
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(["--linux", "--fix", "--no-cargo", "--dry-run", "--json"])
        self.assertEqual(rc, 0)
        mock_wsl.assert_not_called()
        mock_nextest.assert_not_called()
        mock_deny.assert_not_called()
        mock_machete.assert_not_called()
        data = json.loads(buf.getvalue())
        self.assertEqual(data["base"], "origin/main")
        self.assertIs(data["no_cargo"], True)
        self.assertIs(data["no_x86"], False)
        self.assertIs(data["skip_deny"], False)
        self.assertIs(data["skip_machete"], False)
        self.assertIs(data["skip_tests"], False)
        self.assertIs(data["strict"], False)
        self.assertIs(data["fix"], True)
        self.assertIs(data["keep_going"], False)
        self.assertEqual(
            [s["name"] for s in data["steps"]],
            ["fix-map", "hygiene", "tools-tests"],
        )
        self.assertEqual(data["warnings"], [])

    def test_main_linux_on_windows_dispatches_to_wsl(self) -> None:
        def fake_run(cmd, **kwargs):
            if "wslpath" in cmd:
                return subprocess.CompletedProcess(
                    cmd, 0, stdout="/mnt/c/repo/PeerParty\n", stderr=""
                )
            return subprocess.CompletedProcess(cmd, 0)

        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify.shutil, "which", return_value=r"C:\Windows\System32\wsl.exe"),
            mock.patch.object(verify.subprocess, "run", side_effect=fake_run) as mock_run,
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(
                ["--linux", "--changed", "--base", "main", "--skip-tests", "--fix", "--json"]
            )
        self.assertEqual(rc, 0)
        self.assertEqual(mock_run.call_count, 2)
        wslpath_call = mock_run.call_args_list[0].args[0]
        self.assertEqual(
            wslpath_call[:5], [r"C:\Windows\System32\wsl.exe", "--", "wslpath", "-a", "-u"]
        )
        dispatch_call = mock_run.call_args_list[1].args[0]
        self.assertEqual(
            dispatch_call,
            [
                r"C:\Windows\System32\wsl.exe",
                "--",
                "python3",
                "/mnt/c/repo/PeerParty/tools/verify.py",
                "--root",
                "/mnt/c/repo/PeerParty",
                "--changed",
                "--base",
                "main",
                "--skip-tests",
                "--fix",
                "--json",
            ],
        )

    def test_main_linux_on_windows_missing_wsl_errors_cleanly(self) -> None:
        err_buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify.shutil, "which", return_value=None),
            contextlib.redirect_stderr(err_buf),
        ):
            rc = verify.main(["--linux", "--all"])
        self.assertEqual(rc, 1)
        self.assertIn("wsl", err_buf.getvalue().lower())
        self.assertIn("--dry-run", err_buf.getvalue())

        out_buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify.shutil, "which", return_value=None),
            contextlib.redirect_stdout(out_buf),
        ):
            rc = verify.main(["--linux", "--all", "--json"])
        self.assertEqual(rc, 1)
        data = json.loads(out_buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertEqual(data["platform"], "linux")
        self.assertIn("wsl", data["error"].lower())

    def test_main_linux_on_windows_wslpath_failure_errors_cleanly(self) -> None:
        fake_fail = subprocess.CompletedProcess(
            ["wsl", "wslpath"], 1, stdout="", stderr="no distro"
        )
        err_buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify.shutil, "which", return_value="wsl.exe"),
            mock.patch.object(verify.subprocess, "run", return_value=fake_fail) as mock_run,
            contextlib.redirect_stderr(err_buf),
        ):
            rc = verify.main(["--linux", "--all"])
        self.assertEqual(rc, 1)
        self.assertEqual(mock_run.call_count, 1)
        self.assertIn("wslpath", err_buf.getvalue())

    def test_main_linux_on_linux_runs_natively(self) -> None:
        with (
            mock.patch.object(verify.os, "name", "posix"),
            mock.patch.object(verify.sys, "platform", "linux"),
            mock.patch.object(verify, "dispatch_to_wsl") as mock_wsl,
            mock.patch.object(verify, "run_steps", return_value=0) as mock_run_steps,
        ):
            rc = verify.main(["--linux", "--all"])
        self.assertEqual(rc, 0)
        mock_wsl.assert_not_called()
        mock_run_steps.assert_called_once()
        self.assertEqual(mock_run_steps.call_args.kwargs["platform_name"], "linux")

    def test_main_win32_on_linux_errors_without_dry_run(self) -> None:
        err_buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "posix"),
            mock.patch.object(verify.sys, "platform", "linux"),
            mock.patch.object(verify, "run_steps") as mock_run_steps,
            contextlib.redirect_stderr(err_buf),
        ):
            rc = verify.main(["--platform", "win32", "--all"])
        self.assertEqual(rc, 1)
        mock_run_steps.assert_not_called()
        self.assertIn("--platform win32", err_buf.getvalue())
        self.assertIn("--dry-run", err_buf.getvalue())

        out_buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "posix"),
            mock.patch.object(verify.sys, "platform", "linux"),
            mock.patch.object(verify, "run_steps") as mock_run_steps,
            contextlib.redirect_stdout(out_buf),
        ):
            rc = verify.main(["--platform", "win32", "--all", "--json"])
        self.assertEqual(rc, 1)
        mock_run_steps.assert_not_called()
        data = json.loads(out_buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertEqual(data["platform"], "win32")
        self.assertIn("--platform win32", data["error"])

    def test_nextest_uses_ci_profile(self) -> None:
        _, steps, _ = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=False,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=False,
            skip_deny=True,
            skip_machete=True,
            python_exe="python3",
        )
        by_name = {s.name: s for s in steps}
        self.assertEqual(
            by_name["tests"].cmd[:8],
            ("cargo", "nextest", "run", "--profile", "ci", "--test-threads", "6", "--locked"),
        )

    def test_build_plan_json_passes_json_to_hygiene(self) -> None:
        _, steps_json, _ = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["README.md"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            no_cargo=True,
            as_json=True,
            python_exe="python3",
        )
        self.assertEqual(steps_json[0].cmd, ("python3", "tools/hygiene_check.py", "--json"))

    def test_run_steps_keep_going_and_hygiene_violations(self) -> None:
        payload = json.dumps(
            {
                "ok": False,
                "violations": [
                    {
                        "rule": "doc-paths",
                        "file": "README.md",
                        "line": 1,
                        "message": "broken path",
                        "fix_cmd": "",
                    }
                ],
            }
        )
        steps = [
            verify.Step(
                "hygiene",
                (
                    sys.executable,
                    "-c",
                    f"import sys; print({payload!r}); sys.exit(2)",
                ),
            ),
            verify.Step(
                "after-fail",
                (sys.executable, "-c", "print('still ran')"),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                steps,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 2)
        data = json.loads(buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertEqual([s["name"] for s in data["steps"]], ["hygiene", "after-fail"])
        self.assertEqual(data["steps"][0]["tail"], "")
        self.assertEqual(len(data["steps"][0]["violations"]), 1)
        self.assertEqual(data["steps"][0]["violations"][0]["rule"], "doc-paths")
        self.assertTrue(data["steps"][1]["ok"])

    def test_build_wsl_command_forwards_keep_going(self) -> None:
        import argparse

        args = argparse.Namespace(
            all=False,
            changed=True,
            base="origin/main",
            no_x86=False,
            no_cargo=False,
            skip_deny=False,
            skip_machete=False,
            no_linters=True,
            skip_tests=False,
            strict=True,
            fix=False,
            keep_going=True,
            as_json=True,
        )
        cmd = verify.build_wsl_command(args, wsl_exe="wsl.exe", wsl_root="/mnt/c/repo")
        self.assertIn("--no-linters", cmd)
        self.assertIn("--strict", cmd)
        self.assertIn("--keep-going", cmd)
        self.assertIn("--json", cmd)

    def test_strict_fails_when_optional_tools_missing(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "posix"),
            mock.patch.object(verify.sys, "platform", "linux"),
            mock.patch.object(verify, "detect_nextest", return_value=False),
            mock.patch.object(verify, "detect_cargo_deny", return_value=False),
            mock.patch.object(verify, "detect_cargo_machete", return_value=False),
            mock.patch.object(verify, "detect_actionlint", return_value=False),
            mock.patch.object(verify, "detect_shellcheck", return_value=False),
            mock.patch.object(verify, "detect_ruff", return_value=False),
            mock.patch.object(verify, "detect_typos", return_value=False),
            mock.patch.object(verify, "run_steps") as mock_run_steps,
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(["--linux", "--strict", "--json"])
        self.assertEqual(rc, 1)
        mock_run_steps.assert_not_called()
        data = json.loads(buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertIn("cargo-deny", data["error"])
        self.assertIn("cargo-machete", data["error"])
        self.assertTrue(data["warnings"])
        self.assertTrue(any("cargo-deny" in w for w in data["warnings"]))

    def test_strict_with_no_cargo_warns_once(self) -> None:
        out_buf = io.StringIO()
        err_buf = io.StringIO()
        with (
            contextlib.redirect_stdout(out_buf),
            contextlib.redirect_stderr(err_buf),
        ):
            rc = verify.main(["--strict", "--no-cargo", "--dry-run", "--json"])
        self.assertEqual(rc, 0)
        # In --json mode, warnings are emitted only in JSON `warnings` (not duplicated to stderr).
        self.assertEqual(err_buf.getvalue(), "")
        data = json.loads(out_buf.getvalue())
        self.assertTrue(
            any("--strict has no effect with --no-cargo" in w for w in data["warnings"])
        )
        self.assertEqual(data["base"], "origin/main")
        self.assertIs(data["no_cargo"], True)
        self.assertIs(data["no_x86"], False)
        self.assertIs(data["skip_deny"], False)
        self.assertIs(data["skip_machete"], False)
        self.assertIs(data["skip_tests"], False)
        self.assertIs(data["strict"], True)
        self.assertIs(data["fix"], False)
        self.assertIs(data["keep_going"], False)
        self.assertEqual([s["name"] for s in data["steps"]], ["hygiene", "tools-tests"])

        # In text mode, the warning appears exactly once.
        txt_out = io.StringIO()
        txt_err = io.StringIO()
        with (
            contextlib.redirect_stdout(txt_out),
            contextlib.redirect_stderr(txt_err),
        ):
            rc = verify.main(["--strict", "--no-cargo", "--dry-run"])
        self.assertEqual(rc, 0)
        self.assertEqual(txt_err.getvalue(), "")
        self.assertEqual(txt_out.getvalue().count("--strict has no effect with --no-cargo"), 1)

    def test_main_dry_run_json_emits_all_boolean_flags(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify, "detect_nextest", return_value=False),
            mock.patch.object(verify, "detect_cargo_deny", return_value=False),
            mock.patch.object(verify, "detect_cargo_machete", return_value=False),
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(
                [
                    "--platform",
                    "linux",
                    "--no-x86",
                    "--skip-deny",
                    "--skip-machete",
                    "--skip-tests",
                    "--keep-going",
                    "--dry-run",
                    "--json",
                ]
            )
        self.assertEqual(rc, 0)
        data = json.loads(buf.getvalue())
        self.assertEqual(data["base"], "origin/main")
        self.assertIs(data["no_cargo"], False)
        self.assertIs(data["no_x86"], True)
        self.assertIs(data["skip_deny"], True)
        self.assertIs(data["skip_machete"], True)
        self.assertIs(data["skip_tests"], True)
        self.assertIs(data["strict"], False)
        self.assertIs(data["fix"], False)
        self.assertIs(data["keep_going"], True)

    def test_build_plan_json_passes_message_format_json_to_cargo_steps(self) -> None:
        _, steps, _ = verify.build_plan(
            self.graph,
            platform_name="win32",
            changed_files=None,
            run_all=True,
            include_x86=True,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=True,
            skip_deny=True,
            skip_machete=True,
            as_json=True,
            python_exe="python3",
        )
        by_name = {s.name: s for s in steps}
        for name in (
            "clippy-x64",
            "clippy-lib",
            "clippy-x86",
            "clippy-app",
            "doc-check",
            "bin-check",
        ):
            self.assertIn("--message-format=json", by_name[name].cmd, name)

        _, linux_steps, _ = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            skip_deny=True,
            skip_machete=True,
            as_json=True,
            python_exe="python3",
        )
        linux_by_name = {s.name: s for s in linux_steps}
        for name in ("clippy-linux", "doc-check", "bin-check"):
            self.assertIn("--message-format=json", linux_by_name[name].cmd, name)

    def test_parse_cargo_diagnostics_and_run_steps_fallback(self) -> None:
        msg = json.dumps(
            {
                "reason": "compiler-message",
                "message": {
                    "level": "error",
                    "code": {"code": "E0425"},
                    "message": "cannot find value `x` in this scope",
                    "spans": [
                        {
                            "file_name": "crates/core/base/src/lib.rs",
                            "line_start": 12,
                            "is_primary": True,
                            "suggested_replacement": "y",
                        }
                    ],
                },
            }
        )
        diag_list = verify.parse_cargo_diagnostics(f"{msg}\n{msg}\nnot json\n")
        self.assertEqual(len(diag_list), 1)
        self.assertEqual(
            diag_list[0],
            {
                "file": "crates/core/base/src/lib.rs",
                "line": 12,
                "code": "E0425",
                "message": "cannot find value `x` in this scope",
                "suggestion": "y",
            },
        )

        # Structured diagnostics clear tail.
        steps_diag = [
            verify.Step(
                "clippy-linux",
                (
                    sys.executable,
                    "-c",
                    f"import sys; print({msg!r}); sys.exit(101)",
                    "--message-format=json",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                steps_diag,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 101)
        data = json.loads(buf.getvalue())
        self.assertEqual(data["steps"][0]["tail"], "")
        self.assertEqual(len(data["steps"][0]["diagnostics"]), 1)

        # Warning-only JSON diagnostics must NOT clear tail on non-zero exit (e.g. linker error).
        warn_msg = json.dumps(
            {
                "reason": "compiler-message",
                "message": {
                    "level": "warning",
                    "code": {"code": "dead_code"},
                    "message": "function `unused` is never used",
                    "spans": [
                        {
                            "file_name": "crates/core/base/src/lib.rs",
                            "line_start": 4,
                            "is_primary": True,
                        }
                    ],
                },
            }
        )
        steps_warn_only = [
            verify.Step(
                "clippy-linux",
                (
                    sys.executable,
                    "-c",
                    f"import sys; print({warn_msg!r}); print('error: linking with cc failed'); sys.exit(101)",
                    "--message-format=json",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                steps_warn_only,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 101)
        data = json.loads(buf.getvalue())
        self.assertEqual(len(data["steps"][0]["diagnostics"]), 1)
        self.assertIn("error: linking with cc failed", data["steps"][0]["tail"])

        # Fallback keeps tail when no JSON diagnostics exist.
        steps_fallback = [
            verify.Step(
                "clippy-linux",
                (sys.executable, "-c", "import sys; print('linker failure'); sys.exit(1)"),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                steps_fallback,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        self.assertIn("linker failure", data["steps"][0]["tail"])
        self.assertNotIn("diagnostics", data["steps"][0])

    def test_parse_unittest_diagnostics_and_run_steps(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        output = (
            "test_ok (test_demo.DemoTests.test_ok) ... ok\n"
            "test_fail (test_demo.DemoTests.test_fail) ... FAIL\n"
            "test_err (test_demo.DemoTests.test_err) ... ERROR\n"
            "\n"
            "======================================================================\n"
            "FAIL: test_fail (test_demo.DemoTests.test_fail)\n"
            "----------------------------------------------------------------------\n"
            "Traceback (most recent call last):\n"
            f'  File "{root / "tools" / "test_demo.py"}", line 14, in test_fail\n'
            "    self.assertEqual(1, 2)\n"
            "AssertionError: 1 != 2\n"
            "\n"
            "======================================================================\n"
            "ERROR: test_err (test_demo.DemoTests.test_err)\n"
            "----------------------------------------------------------------------\n"
            "Traceback (most recent call last):\n"
            f'  File "{root / "tools" / "test_demo.py"}", line 22, in test_err\n'
            "    raise ValueError('bad input')\n"
            "ValueError: bad input\n"
            "----------------------------------------------------------------------\n"
            "Ran 3 tests in 0.01s\n"
        )
        diags = verify.parse_unittest_diagnostics(output, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(diags[0]["file"], "tools/test_demo.py")
        self.assertEqual(diags[0]["line"], 14)
        self.assertEqual(diags[0]["code"], "AssertionError")
        self.assertIn("1 != 2", str(diags[0]["message"]))
        self.assertIn("test_demo.DemoTests.test_fail", str(diags[0]["suggestion"]))
        self.assertEqual(diags[1]["line"], 22)
        self.assertEqual(diags[1]["code"], "ValueError")

        # Short 20-char dividers inside traceback/assertion output must not split blocks.
        short_div_output = (
            "======================================================================\n"
            "FAIL: test_div (test_demo.DemoTests.test_div)\n"
            "----------------------------------------------------------------------\n"
            "Traceback (most recent call last):\n"
            f'  File "{root / "tools" / "test_demo.py"}", line 30, in test_div\n'
            "    assert_text()\n"
            "--------------------\n"
            "AssertionError: mismatch after short divider\n"
            "----------------------------------------------------------------------\n"
        )
        short_diags = verify.parse_unittest_diagnostics(short_div_output, root=root)
        self.assertEqual(len(short_diags), 1)
        self.assertEqual(short_diags[0]["code"], "AssertionError")
        self.assertIn("mismatch after short divider", str(short_diags[0]["message"]))

        steps = [
            verify.Step(
                "tools-tests",
                (sys.executable, "-c", f"import sys; print({output!r}); sys.exit(1)"),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        self.assertEqual(data["steps"][0]["tail"], "")
        self.assertEqual(len(data["steps"][0]["diagnostics"]), 2)

    def test_run_steps_parallel_pre_cargo_preserves_order_and_stops_before_cargo(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        # First step sleeps longer than the second; output order must remain deterministic.
        steps = [
            verify.Step(
                "hygiene", (sys.executable, "-c", "import time; time.sleep(0.15); print('h')")
            ),
            verify.Step("tools-tests", (sys.executable, "-c", "print('t')")),
            verify.Step("rustfmt", (sys.executable, "-c", "print('r')")),
            verify.Step("clippy-linux", (sys.executable, "-c", "print('c')")),
        ]
        json_buf = io.StringIO()
        with contextlib.redirect_stdout(json_buf):
            rc = verify.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 0)
        data = json.loads(json_buf.getvalue())
        self.assertEqual(
            [s["name"] for s in data["steps"]],
            ["hygiene", "tools-tests", "rustfmt", "clippy-linux"],
        )

        # Failure in parallel batch must stop before subsequent Cargo step when keep_going=False.
        fail_steps = [
            verify.Step("hygiene", (sys.executable, "-c", "import sys; print('bad'); sys.exit(2)")),
            verify.Step("rustfmt", (sys.executable, "-c", "print('ok')")),
            verify.Step("clippy-linux", (sys.executable, "-c", "print('should-not-run')")),
        ]
        human_buf = io.StringIO()
        with contextlib.redirect_stdout(human_buf):
            rc = verify.run_steps(
                fail_steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=False,
                keep_going=False,
            )
        self.assertEqual(rc, 2)
        out = human_buf.getvalue()
        self.assertIn("[parallel] hygiene, rustfmt", out)
        self.assertLess(out.index("==> [hygiene]"), out.index("==> [rustfmt]"))
        self.assertNotIn("should-not-run", out)

    def test_parallel_pre_cargo_steps_includes_cargo_deny_fuzz_and_all_pre_cargo_steps(
        self,
    ) -> None:
        _, steps, _ = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            has_cargo_deny=True,
            has_cargo_machete=True,
            has_actionlint=True,
            has_shellcheck=True,
            has_ruff=True,
            has_typos=True,
            shellcheck_files=(".githooks/pre-push",),
            check_linters=True,
            python_exe="python3",
        )
        from verify import runner as vr

        self.assertIn("cargo-deny-fuzz", vr._PARALLEL_PRE_CARGO_STEPS)
        names = [s.name for s in steps]
        first_cargo = names.index("clippy-linux")
        pre_cargo = names[:first_cargo]
        self.assertIn("cargo-deny-fuzz", pre_cargo)
        missing = [n for n in pre_cargo if n not in vr._PARALLEL_PRE_CARGO_STEPS]
        self.assertEqual(
            missing, [], f"Pre-Cargo step(s) missing from _PARALLEL_PRE_CARGO_STEPS: {missing}"
        )

    def test_strict_dry_run_outputs_planned_steps_and_warnings(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "posix"),
            mock.patch.object(verify.sys, "platform", "linux"),
            mock.patch.object(verify, "detect_nextest", return_value=False),
            mock.patch.object(verify, "detect_cargo_deny", return_value=False),
            mock.patch.object(verify, "detect_cargo_machete", return_value=False),
            mock.patch.object(verify, "detect_actionlint", return_value=False),
            mock.patch.object(verify, "detect_shellcheck", return_value=False),
            mock.patch.object(verify, "detect_ruff", return_value=False),
            mock.patch.object(verify, "detect_typos", return_value=False),
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(["--linux", "--all", "--strict", "--dry-run", "--json"])
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        self.assertTrue(data["strict"])
        self.assertTrue(any("cargo-deny" in w and "(--strict)" in w for w in data["warnings"]))
        self.assertIn("plan", data)
        self.assertTrue(any(s["name"] == "hygiene" for s in data["steps"]))
        self.assertTrue(any(s["name"] == "clippy-linux" for s in data["steps"]))

    def test_build_plan_skips_crates_without_doc_code_blocks(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            core_stubs = ("base", "protocol", "vk_proto", "core")
            members = [
                "crates/core/with_doc",
                "crates/core/no_doc",
                *(f"crates/core/{c}" for c in core_stubs),
            ]
            (root / "Cargo.toml").write_text(
                f"[workspace]\nmembers = {json.dumps(members)}\n",
                encoding="utf-8",
            )
            for leaf, body in (
                ("with_doc", "/// ```\n/// let x = 1;\n/// ```\npub fn f() {}\n"),
                ("no_doc", "/// Plain doc without code block.\npub fn g() {}\n"),
                *((c, "/// Plain doc.\npub fn stub() {}\n") for c in core_stubs),
            ):
                src = root / "crates" / "core" / leaf / "src"
                src.mkdir(parents=True)
                (root / "crates" / "core" / leaf / "Cargo.toml").write_text(
                    f'[package]\nname = "peerparty_{leaf}"\n',
                    encoding="utf-8",
                )
                (src / "lib.rs").write_text(body, encoding="utf-8")

            synth_graph = wg.load_workspace(root)
            for plat in ("win32", "linux"):
                _, steps, _ = verify.build_plan(
                    synth_graph,
                    platform_name=plat,
                    changed_files=None,
                    run_all=True,
                    include_x86=False,
                    skip_tests=False,
                    has_nextest=False,
                    has_i686_target=False,
                    skip_deny=True,
                    skip_machete=True,
                    python_exe="python3",
                )
                by_name = {s.name: s for s in steps}
                self.assertIn("doctests", by_name, plat)
                self.assertIn("peerparty_with_doc", by_name["doctests"].cmd, plat)
                self.assertNotIn("peerparty_no_doc", by_name["doctests"].cmd, plat)

            # When only the crate without doc-code blocks changes, omit the doctests step.
            for plat in ("win32", "linux"):
                _, steps_none, _ = verify.build_plan(
                    synth_graph,
                    platform_name=plat,
                    changed_files=["crates/core/no_doc/src/lib.rs"],
                    run_all=False,
                    include_x86=False,
                    skip_tests=False,
                    has_nextest=False,
                    has_i686_target=False,
                    skip_deny=True,
                    skip_machete=True,
                    python_exe="python3",
                )
                self.assertNotIn("doctests", [s.name for s in steps_none], plat)


if __name__ == "__main__":
    unittest.main()
