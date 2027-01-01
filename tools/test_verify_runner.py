#!/usr/bin/env python3
"""Unit tests for tools/verify.py runner, WSL dispatch, and CLI flags."""

from __future__ import annotations

import argparse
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


class VerifyRunnerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.graph = wg.load_workspace()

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
                mock.patch.object(verify, "detect_mypy", return_value=False),
                mock.patch.object(verify, "detect_typos", return_value=False),
                mock.patch.object(verify.shutil, "which", return_value=None),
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
                    "check-vendor-retour",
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
                    "tests-core",
                    "tests",
                    "doctests",
                    "vk-layer-build",
                    "vk-layer-probe",
                ],
            )
            self.assertEqual(len(data["warnings"]), 8)
            self.assertTrue(any("cargo-deny" in w for w in data["warnings"]))
            self.assertTrue(any("cargo-machete" in w for w in data["warnings"]))
            self.assertTrue(any("naga" in w for w in data["warnings"]))
            for linter in ("actionlint", "shellcheck", "ruff", "mypy", "typos"):
                self.assertTrue(any(linter in w for w in data["warnings"]), linter)

    def test_main_no_cargo_skips_detectors_and_wsl(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify, "detect_changed_files", return_value=[]),
            mock.patch.object(verify, "dispatch_to_wsl") as mock_wsl,
            mock.patch.object(verify, "detect_nextest") as mock_nextest,
            mock.patch.object(verify, "detect_cargo_deny") as mock_deny,
            mock.patch.object(verify, "detect_cargo_machete") as mock_machete,
            mock.patch.object(verify, "detect_actionlint", return_value=True),
            mock.patch.object(verify, "detect_shellcheck", return_value=True),
            mock.patch.object(verify, "detect_ruff", return_value=True),
            mock.patch.object(verify, "detect_mypy", return_value=True),
            mock.patch.object(verify, "detect_typos", return_value=True),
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
            [
                "hygiene",
                "check-vendor-retour",
            ],
        )
        self.assertTrue(all("naga" in w for w in data["warnings"]), data["warnings"])

    def test_main_linux_on_windows_dispatches_to_wsl(self) -> None:
        def fake_run(cmd, **kwargs):
            if "wslpath" in cmd:
                return subprocess.CompletedProcess(
                    cmd, 0, stdout="/mnt/c/repo/PeerParty\n", stderr=""
                )
            if "sh" in cmd and "-c" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="python3.12\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout='{"ok": true}\n', stderr="")

        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "nt"),
            mock.patch.object(verify.shutil, "which", return_value=r"C:\Windows\System32\wsl.exe"),
            mock.patch.object(verify.subprocess, "run", side_effect=fake_run) as mock_run,
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.main(
                [
                    "--linux",
                    "--changed",
                    "--base",
                    "main",
                    "--skip-tests",
                    "--fix",
                    "--step-timeout",
                    "42.5",
                    "--wsl-timeout",
                    "120",
                    "--json",
                ]
            )
        self.assertEqual(rc, 0)
        self.assertEqual(mock_run.call_count, 3)
        wslpath_call = mock_run.call_args_list[0].args[0]
        self.assertEqual(
            wslpath_call[:5], [r"C:\Windows\System32\wsl.exe", "--", "wslpath", "-a", "-u"]
        )
        dispatch_call = mock_run.call_args_list[2].args[0]
        self.assertEqual(mock_run.call_args_list[2].kwargs.get("timeout"), 120.0)
        self.assertEqual(
            dispatch_call,
            [
                r"C:\Windows\System32\wsl.exe",
                "--",
                "python3.12",
                "/mnt/c/repo/PeerParty/tools/verify.py",
                "--root",
                "/mnt/c/repo/PeerParty",
                "--changed",
                "--base",
                "main",
                "--skip-tests",
                "--fix",
                "--step-timeout",
                "42.5",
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
                        "severity": "error",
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
            allow_network=True,
            fix=False,
            keep_going=True,
            as_json=True,
        )
        cmd = verify.build_wsl_command(args, wsl_exe="wsl.exe", wsl_root="/mnt/c/repo")
        self.assertIn("--no-linters", cmd)
        self.assertIn("--strict", cmd)
        self.assertIn("--allow-network", cmd)
        self.assertIn("--keep-going", cmd)
        self.assertIn("--json", cmd)

    def test_strict_fails_when_optional_tools_missing(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(verify.os, "name", "posix"),
            mock.patch.object(verify.sys, "platform", "linux"),
            mock.patch.object(verify, "detect_changed_files", return_value=None),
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

    def test_strict_with_no_cargo_checks_missing_linters(self) -> None:
        out_buf = io.StringIO()
        err_buf = io.StringIO()
        with (
            mock.patch.object(verify, "detect_changed_files", return_value=None),
            mock.patch.object(verify, "detect_actionlint", return_value=False),
            mock.patch.object(verify, "detect_shellcheck", return_value=False),
            mock.patch.object(verify, "detect_ruff", return_value=False),
            mock.patch.object(verify, "detect_mypy", return_value=False),
            mock.patch.object(verify, "detect_typos", return_value=False),
            mock.patch.object(verify, "run_steps") as mock_run_steps,
            contextlib.redirect_stdout(out_buf),
            contextlib.redirect_stderr(err_buf),
        ):
            rc = verify.main(["--strict", "--no-cargo", "--json"])
        self.assertEqual(rc, 1)
        mock_run_steps.assert_not_called()
        self.assertEqual(err_buf.getvalue(), "")
        data = json.loads(out_buf.getvalue())
        self.assertFalse(data["ok"])
        for linter in ("actionlint", "shellcheck", "ruff", "mypy", "typos"):
            self.assertIn(linter, data["error"])
            self.assertTrue(any(linter in w for w in data["warnings"]), linter)

        txt_out = io.StringIO()
        txt_err = io.StringIO()
        with (
            mock.patch.object(verify, "detect_changed_files", return_value=None),
            mock.patch.object(verify.shutil, "which", return_value="/usr/bin/naga"),
            contextlib.redirect_stdout(txt_out),
            contextlib.redirect_stderr(txt_err),
        ):
            rc = verify.main(["--strict", "--no-cargo", "--no-linters", "--dry-run", "--json"])
        self.assertEqual(rc, 0)
        self.assertEqual(txt_err.getvalue(), "")
        txt_data = json.loads(txt_out.getvalue())
        self.assertEqual(txt_data["base"], "origin/main")
        self.assertIs(txt_data["no_cargo"], True)
        self.assertIs(txt_data["no_x86"], False)
        self.assertIs(txt_data["skip_deny"], False)
        self.assertIs(txt_data["skip_machete"], False)
        self.assertIs(txt_data["skip_tests"], False)
        self.assertIs(txt_data["strict"], True)
        self.assertIs(txt_data["fix"], False)
        self.assertIs(txt_data["keep_going"], False)
        self.assertEqual(txt_data["warnings"], [])
        self.assertEqual(
            [s["name"] for s in txt_data["steps"]],
            ["hygiene", "tools-tests", "check-vendor-retour", "shaders-check", "check-notices"],
        )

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

    def test_dispatch_to_wsl_json_timeout_and_non_json_error(self) -> None:
        args = argparse.Namespace(
            all=True,
            changed=False,
            base="origin/main",
            no_x86=False,
            no_cargo=False,
            skip_deny=False,
            skip_machete=False,
            no_linters=False,
            skip_tests=False,
            strict=False,
            fix=False,
            keep_going=False,
            as_json=True,
        )
        root = pathlib.Path(__file__).resolve().parent.parent

        def fake_timeout(cmd, **kwargs):
            if "wslpath" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="/mnt/c/repo\n", stderr="")
            if "sh" in cmd and "-c" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="python3\n", stderr="")
            raise subprocess.TimeoutExpired(cmd, timeout=5)

        out_timeout = io.StringIO()
        with (
            mock.patch.object(verify.shutil, "which", return_value="wsl.exe"),
            mock.patch.object(verify.subprocess, "run", side_effect=fake_timeout),
            contextlib.redirect_stdout(out_timeout),
        ):
            rc = verify.dispatch_to_wsl(root, args, as_json=True, timeout_s=5)
        self.assertEqual(rc, 1)
        data = json.loads(out_timeout.getvalue())
        self.assertFalse(data["ok"])
        self.assertIn("timed out", data["error"])

        def fake_crash(cmd, **kwargs):
            if "wslpath" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="/mnt/c/repo\n", stderr="")
            if "sh" in cmd and "-c" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="python3\n", stderr="")
            self.assertEqual(kwargs.get("encoding"), "utf-8")
            return subprocess.CompletedProcess(cmd, 2, stdout="", stderr="python3: not found\n")

        out_crash = io.StringIO()
        with (
            mock.patch.object(verify.shutil, "which", return_value="wsl.exe"),
            mock.patch.object(verify.subprocess, "run", side_effect=fake_crash),
            contextlib.redirect_stdout(out_crash),
        ):
            rc = verify.dispatch_to_wsl(root, args, as_json=True)
        self.assertEqual(rc, 1)
        crash_data = json.loads(out_crash.getvalue())
        self.assertFalse(crash_data["ok"])
        self.assertIn("python3: not found", crash_data["error"])

        def fake_non_dict_json(cmd, **kwargs):
            if "wslpath" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="/mnt/c/repo\n", stderr="")
            if "sh" in cmd and "-c" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="python3\n", stderr="")
            self.assertEqual(kwargs.get("encoding"), "utf-8")
            return subprocess.CompletedProcess(cmd, 0, stdout="[1, 2, 3]\n", stderr="")

        out_non_dict = io.StringIO()
        with (
            mock.patch.object(verify.shutil, "which", return_value="wsl.exe"),
            mock.patch.object(verify.subprocess, "run", side_effect=fake_non_dict_json),
            contextlib.redirect_stdout(out_non_dict),
        ):
            rc = verify.dispatch_to_wsl(root, args, as_json=True)
        self.assertEqual(rc, 1)
        non_dict_data = json.loads(out_non_dict.getvalue())
        self.assertFalse(non_dict_data["ok"])
        self.assertIn("without valid JSON output", non_dict_data["error"])

        def fake_old_python(cmd, **kwargs):
            if "wslpath" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="/mnt/c/repo\n", stderr="")
            return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="")

        out_old_py = io.StringIO()
        with (
            mock.patch.object(verify.shutil, "which", return_value="wsl.exe"),
            mock.patch.object(verify.subprocess, "run", side_effect=fake_old_python),
            contextlib.redirect_stdout(out_old_py),
        ):
            rc = verify.dispatch_to_wsl(root, args, as_json=True)
        self.assertEqual(rc, 1)
        old_py_data = json.loads(out_old_py.getvalue())
        self.assertFalse(old_py_data["ok"])
        self.assertIn("Python 3.11+", old_py_data["error"])

    def test_detect_changed_files_reports_git_failures(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        warnings: list[str] = []
        strict_errors: list[str] = []

        def fake_git(_root, args, **_kwargs):
            if args[0] == "diff" and args[1:] == ["--cached", "--name-only"]:
                return 128, []
            if args[0] == "ls-files":
                return 129, []
            return 0, ["README.md"]

        with mock.patch("verify.common._git_lines", side_effect=fake_git):
            changed = verify.detect_changed_files(
                root,
                "origin/main",
                warnings=warnings,
                strict=True,
                strict_errors=strict_errors,
            )
        self.assertEqual(changed, ["README.md"])
        self.assertTrue(any("diff --cached" in w for w in warnings), warnings)
        self.assertTrue(any("ls-files" in w for w in warnings), warnings)
        self.assertEqual(len(strict_errors), 2)

    def test_detect_changed_files_surfaces_git_stderr_tail(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        warnings: list[str] = []

        def fake_run(cmd, **_kwargs):
            if "diff" in cmd and "--cached" in cmd:
                return subprocess.CompletedProcess(
                    cmd,
                    128,
                    stdout="",
                    stderr="fatal: dubious ownership in repository\n",
                )
            return subprocess.CompletedProcess(cmd, 0, stdout="README.md\n", stderr="")

        with mock.patch("verify.common.subprocess.run", side_effect=fake_run):
            changed = verify.detect_changed_files(root, "origin/main", warnings=warnings)
        self.assertEqual(changed, ["README.md"])
        self.assertTrue(
            any("diff --cached" in w and "dubious ownership" in w for w in warnings),
            warnings,
        )

    def test_stdout_only_diag_step_preserves_stderr_without_breaking_json(self) -> None:
        fake_json = json.dumps(
            {
                "ok": False,
                "count": 1,
                "resolution_mode": "lockfile-bfs",
                "errors": ["THIRD-PARTY-NOTICES.md: crate 'alpha 1.0.0' missing"],
            }
        )
        steps = [
            verify.Step(
                "check-notices",
                (
                    sys.executable,
                    "-c",
                    "import sys; "
                    f"print({fake_json!r}); "
                    "print('warning: cargo missing', file=sys.stderr); "
                    "sys.exit(1)",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                steps,
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        step = data["steps"][0]
        self.assertEqual(len(step["diagnostics"]), 1)
        self.assertIn("warning: cargo missing", step["tail"])

    def test_build_plan_returns_typed_plan_result_with_strict_errors(self) -> None:
        res = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            has_cargo_deny=False,
            has_cargo_machete=False,
            strict=True,
            check_linters=False,
            python_exe="python3",
        )
        self.assertIsInstance(res, verify.PlanResult)
        self.assertTrue(any("cargo-deny" in e for e in res.strict_errors))
        self.assertTrue(any("cargo-machete" in e for e in res.strict_errors))
        self.assertFalse(any("naga" in e for e in res.strict_errors))
        plan, steps, warnings = res
        self.assertIs(plan, res.plan)
        self.assertIs(steps, res.steps)
        self.assertIs(warnings, res.warnings)

    def test_timeout_preserves_partial_stdout_and_stderr_in_tail(self) -> None:
        step = verify.Step("tests", ("cargo", "nextest", "run"))
        exc = subprocess.TimeoutExpired(
            cmd=list(step.cmd),
            timeout=10.0,
            output=b"Running crate_alpha\nRunning crate_beta\n",
            stderr=b"hung in test_stall\n",
        )
        buf = io.StringIO()
        with (
            mock.patch.object(verify.subprocess, "run", side_effect=exc),
            contextlib.redirect_stdout(buf),
        ):
            rc = verify.run_steps(
                [step],
                root=pathlib.Path(__file__).resolve().parent.parent,
                warnings=[],
                platform_name="linux",
                as_json=True,
                step_timeout=10.0,
            )
        self.assertEqual(rc, 124)
        data = json.loads(buf.getvalue())
        entry = data["steps"][0]
        self.assertFalse(entry["ok"])
        self.assertEqual(entry["rc"], 124)
        # Concise timeout message stays in diagnostics[0]["message"].
        diag_msg = entry["diagnostics"][0]["message"]
        self.assertIn("timed out after 10s", diag_msg)
        self.assertNotIn("crate_beta", diag_msg)
        self.assertEqual(
            entry["diagnostics"][0]["suggestion"],
            "Re-run with --step-timeout <seconds> if the step is legitimately slow.",
        )
        # Partial stdout + stderr are preserved in tail.
        self.assertIn("timed out after 10s", entry["tail"])
        self.assertIn("Running crate_alpha", entry["tail"])
        self.assertIn("Running crate_beta", entry["tail"])
        self.assertIn("hung in test_stall", entry["tail"])

    def test_timeout_tail_caps_lines_and_length_with_invalid_utf8(self) -> None:
        step = verify.Step("clippy-linux", ("cargo", "clippy"))
        many_lines = "".join(f"line {i:03d}: " + ("x" * 120) + "\n" for i in range(50))
        raw_out = many_lines.encode("utf-8") + b"final_bad=\xff\xfe\n"
        exc = subprocess.TimeoutExpired(
            cmd=list(step.cmd), timeout=5.0, output=raw_out, stderr=None
        )
        with mock.patch.object(verify.subprocess, "run", side_effect=exc):
            entry, combined = verify.runner._execute_step(
                step,
                root=pathlib.Path(__file__).resolve().parent.parent,
                as_json=True,
                capture=True,
                timeout_s=5.0,
            )
        tail = str(entry["tail"])
        self.assertIn("timed out after 5s", tail)
        self.assertIn("final_bad=\ufffd\ufffd", tail)
        self.assertIn("...", tail)
        self.assertNotIn("line 000:", tail)
        self.assertLessEqual(len(tail), 2200)
        self.assertIn("final_bad=\ufffd\ufffd", combined)

    def test_run_steps_human_text_mode_prints_rerun_hints(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        # Sequential failure
        seq_steps = [
            verify.Step(
                "clippy-linux",
                (sys.executable, "-c", "import sys; sys.exit(2)"),
            )
        ]
        seq_buf = io.StringIO()
        with contextlib.redirect_stdout(seq_buf):
            rc_seq = verify.run_steps(
                seq_steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=False,
            )
        self.assertEqual(rc_seq, 2)
        seq_out = seq_buf.getvalue()
        self.assertIn("Rerun: ", seq_out)
        self.assertIn("sys.exit(2)", seq_out)

        # Parallel pre-Cargo batch failure
        par_steps = [
            verify.Step("ruff", (sys.executable, "-c", "import sys; sys.exit(1)")),
            verify.Step("mypy", (sys.executable, "-c", "print('ok')")),
        ]
        par_buf = io.StringIO()
        with contextlib.redirect_stdout(par_buf):
            rc_par = verify.run_steps(
                par_steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=False,
            )
        self.assertEqual(rc_par, 1)
        par_out = par_buf.getvalue()
        self.assertIn("Rerun: ", par_out)
        self.assertIn("sys.exit(1)", par_out)
        self.assertEqual(par_out.count("Rerun: "), 1)


if __name__ == "__main__":
    unittest.main()
