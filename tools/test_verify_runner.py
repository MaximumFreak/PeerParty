#!/usr/bin/env python3
"""Unit tests for tools/verify.py runner, WSL dispatch, CLI, and diagnostics."""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import pathlib
import subprocess
import sys
import tempfile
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
                "severity": "error",
            },
        )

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
        self.assertIn(
            'python3 -m unittest discover -s tools -p "test_demo.py" -k test_fail',
            str(diags[0]["suggestion"]),
        )
        self.assertEqual(diags[1]["line"], 22)
        self.assertEqual(diags[1]["code"], "ValueError")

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
            has_mypy=True,
            has_typos=True,
            shellcheck_files=(".githooks/pre-push",),
            check_linters=True,
            python_exe="python3",
        )
        from verify import runner as vr

        self.assertIn("cargo-deny-fuzz", vr._PARALLEL_PRE_CARGO_STEPS)
        self.assertIn("check-vendor-retour", vr._PARALLEL_PRE_CARGO_STEPS)
        names = [s.name for s in steps]
        first_cargo = names.index("clippy-linux")
        pre_cargo = names[:first_cargo]
        self.assertIn("cargo-deny-fuzz", pre_cargo)
        self.assertIn("check-vendor-retour", pre_cargo)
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

    def test_list_shellcheck_files_unions_tracked_and_untracked(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            for rel in (".githooks/pre-push", "tests/new.sh", "tests/unit.sh"):
                p = root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("#!/usr/bin/env bash\n", encoding="utf-8")

            def fake_git_lines(_root: pathlib.Path, args: list[str]) -> tuple[int, list[str]]:
                if "--others" in args:
                    return 0, ["tests/new.sh", "tests/unit.sh"]
                return 0, [".githooks/pre-push", "tests/unit.sh", "tests/deleted.sh"]

            with mock.patch.object(verify, "_git_lines", side_effect=fake_git_lines):
                files = verify._list_shellcheck_files(root)
            self.assertEqual(files, (".githooks/pre-push", "tests/new.sh", "tests/unit.sh"))

    def test_ci_parity_triggers_and_test_turns_env(self) -> None:
        from verify import common as vc
        from verify import plan as vp

        self.assertEqual(vc._cargo_env()["PEERPARTY_TEST_TURNS"], "10")
        self.assertTrue(vp._needs_shellcheck([".github/workflows/other.yml"]))
        self.assertTrue(vp._needs_shellcheck([".github/actions/foo/action.yml"]))
        self.assertFalse(vp._needs_shellcheck(["docs/readme.md"]))
        self.assertTrue(vp._needs_mypy(["tests/foo.py"]))
        self.assertTrue(vp._needs_mypy(["pyproject.toml"]))
        self.assertFalse(vp._needs_mypy(["docs/readme.md"]))

    def test_diag_parsers_registers_tests_core(self) -> None:
        from verify import runner as vr

        self.assertIn("tests-core", vr._DIAG_PARSERS)
        root = pathlib.Path(__file__).resolve().parent.parent
        output = (
            "test core::sample_fail ... FAILED\n"
            "\n"
            "failures:\n"
            "\n"
            "---- core::sample_fail stdout ----\n"
            "thread 'core::sample_fail' panicked at crates/core/core/src/lib.rs:12:5:\n"
            "assertion failed: false\n"
        )
        steps = [
            verify.Step(
                "tests-core",
                (sys.executable, "-c", f"import sys; print({output!r}); sys.exit(101)"),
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
        self.assertEqual(rc, 101)
        data = json.loads(buf.getvalue())
        self.assertEqual(data["steps"][0]["tail"], "")
        self.assertEqual(len(data["steps"][0]["diagnostics"]), 1)
        self.assertEqual(data["steps"][0]["diagnostics"][0]["file"], "crates/core/core/src/lib.rs")

    def test_run_steps_handles_missing_executable_oserror_in_json_and_parallel(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            verify.Step("hygiene", ("nonexistent-peerparty-tool-xyz", "--check")),
            verify.Step("ruff", (sys.executable, "-c", "print('ok')")),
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
        self.assertEqual(rc, 127)
        data = json.loads(buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertEqual(data["steps"][0]["name"], "hygiene")
        self.assertFalse(data["steps"][0]["ok"])
        self.assertEqual(data["steps"][0]["rc"], 127)
        self.assertIn("failed to execute", data["steps"][0]["tail"])
        self.assertEqual(
            data["steps"][0]["diagnostics"][0]["code"],
            "missing-executable",
        )
        self.assertEqual(data["steps"][0]["diagnostics"][0]["severity"], "error")
        self.assertTrue(data["steps"][1]["ok"])

    def test_execute_step_permission_oserror_returns_exec_error_diagnostic(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        step = verify.Step("perm-step", ("/non/executable/tool",))
        with mock.patch.object(
            vr.subprocess,
            "run",
            side_effect=PermissionError(13, "Permission denied"),
        ):
            entry, out = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(entry["ok"])
        self.assertEqual(entry["rc"], 1)
        self.assertIn("failed to execute", out)
        diags = entry.get("diagnostics")
        self.assertIsInstance(diags, list)
        assert isinstance(diags, list)
        self.assertEqual(len(diags), 1)
        self.assertEqual(diags[0]["code"], "exec-error")
        self.assertEqual(diags[0]["severity"], "error")

    def test_execute_step_timeout_returns_structured_diagnostic(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        step = verify.Step("slow-step", (sys.executable, "-c", "import time; time.sleep(5)"))
        entry, out = vr._execute_step(step, root=root, as_json=True, capture=True, timeout_s=0.1)
        self.assertFalse(entry["ok"])
        self.assertEqual(entry["rc"], 124)
        self.assertIn("timed out", str(entry["tail"]))
        self.assertIn("timed out", out)
        diags = entry.get("diagnostics")
        self.assertIsInstance(diags, list)
        assert isinstance(diags, list)
        self.assertEqual(diags[0]["code"], "timeout")
        self.assertEqual(diags[0]["severity"], "error")

    def test_git_lines_and_detect_i686_target_handle_timeout(self) -> None:
        from verify import common as vc

        root = pathlib.Path(__file__).resolve().parent.parent
        with mock.patch.object(
            vc.subprocess,
            "run",
            side_effect=subprocess.TimeoutExpired(cmd=["git"], timeout=1.0),
        ):
            rc, lines = vc._git_lines(root, ["status"])
        self.assertEqual((rc, lines), (124, []))

        with (
            mock.patch.object(vc.shutil, "which", return_value="/usr/bin/rustup"),
            mock.patch.object(
                vc.subprocess,
                "run",
                side_effect=subprocess.TimeoutExpired(cmd=["rustup"], timeout=1.0),
            ),
        ):
            self.assertFalse(vc.detect_i686_target())

    def test_detect_changed_files_warns_on_shallow_fallback_and_strict_fails(self) -> None:
        from verify import common as vc

        root = pathlib.Path(__file__).resolve().parent.parent

        def fake_git(_root: pathlib.Path, args: list[str]) -> tuple[int, list[str]]:
            if "origin/main...HEAD" in args:
                return 128, []
            if args == ["diff", "--name-only", "HEAD"]:
                return 0, ["README.md"]
            return 0, []

        warnings: list[str] = []
        with mock.patch.object(vc, "_git_lines", side_effect=fake_git):
            files = vc.detect_changed_files(root, "origin/main", warnings=warnings, strict=False)
        self.assertEqual(files, ["README.md"])
        self.assertEqual(len(warnings), 1)
        self.assertIn("origin/main...HEAD", warnings[0])
        self.assertNotIn("(--strict)", warnings[0])

        out_buf = io.StringIO()
        with (
            mock.patch.object(vc, "_git_lines", side_effect=fake_git),
            mock.patch.object(verify, "run_steps") as mock_run_steps,
            contextlib.redirect_stdout(out_buf),
        ):
            rc = verify.main(["--no-cargo", "--no-linters", "--strict", "--json"])
        self.assertEqual(rc, 1)
        mock_run_steps.assert_not_called()
        data = json.loads(out_buf.getvalue())
        self.assertFalse(data["ok"])
        self.assertIn("origin/main...HEAD", data["error"])


if __name__ == "__main__":
    unittest.main()
