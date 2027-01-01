#!/usr/bin/env python3
"""Unit tests for tools/verify.py runner diagnostics, parallelism, and error handling."""

from __future__ import annotations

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


class VerifyRunnerDiagnosticsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.graph = wg.load_workspace()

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
            verify.Step(
                "hygiene",
                (
                    sys.executable,
                    "-c",
                    "import sys, time; time.sleep(0.2); print('bad'); sys.exit(2)",
                ),
            ),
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
        # In human mode, completed steps stream as they finish (fast rustfmt before slow hygiene).
        self.assertLess(out.index("==> [rustfmt]"), out.index("==> [hygiene]"))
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

    def test_execute_step_json_separates_stderr_warning_from_stdout_json(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        notices_payload = json.dumps(
            {
                "ok": False,
                "errors": ["THIRD-PARTY-NOTICES.md: foo 1.0.0 missing from notices"],
            }
        )
        script = (
            "import sys; "
            "sys.stderr.write('warning: check_notices.py: fallback notice\\n'); "
            f"sys.stdout.write({notices_payload!r} + '\\n'); "
            "sys.exit(1)"
        )
        step = verify.Step("check-notices", (sys.executable, "-c", script))
        entry, _ = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(entry["ok"])
        self.assertEqual(entry["rc"], 1)
        self.assertEqual(entry["tail"], "warning: check_notices.py: fallback notice")
        diags = entry.get("diagnostics")
        self.assertIsInstance(diags, list)
        assert isinstance(diags, list)
        self.assertEqual(len(diags), 1)
        self.assertIn("foo 1.0.0", str(diags[0]["message"]))

        # When JSON parsing fails / yields no diagnostics, stderr is still preserved in tail.
        err_only_step = verify.Step(
            "check-notices",
            (sys.executable, "-c", "import sys; sys.stderr.write('fatal crash\\n'); sys.exit(2)"),
        )
        err_entry, combined_out = vr._execute_step(
            err_only_step, root=root, as_json=True, capture=True
        )
        self.assertFalse(err_entry["ok"])
        self.assertEqual(err_entry["rc"], 2)
        self.assertIn("fatal crash", str(err_entry["tail"]))
        self.assertIn("fatal crash", combined_out)

    def test_execute_step_json_hygiene_preserves_stderr_note_on_failure(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        hygiene_payload = json.dumps(
            {
                "ok": False,
                "violations": [
                    {
                        "rule": "doc-paths",
                        "file": "README.md",
                        "line": 1,
                        "message": "missing link",
                        "fix_cmd": "",
                        "severity": "error",
                    }
                ],
            }
        )
        script = (
            "import sys; "
            "sys.stderr.write('warning: stray diagnostic\\n'); "
            f"sys.stdout.write({hygiene_payload!r} + '\\n'); "
            "sys.exit(2)"
        )
        step = verify.Step("hygiene", (sys.executable, "-c", script))
        entry, _ = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(entry["ok"])
        self.assertEqual(entry["tail"], "warning: stray diagnostic")
        violations = entry.get("violations")
        self.assertIsInstance(violations, list)
        assert isinstance(violations, list)
        self.assertEqual(len(violations), 1)
        self.assertEqual(violations[0]["rule"], "doc-paths")

    def test_execute_step_json_preserves_bounded_stderr_with_error_diag(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        err_msg = json.dumps(
            {
                "reason": "compiler-message",
                "message": {
                    "level": "error",
                    "code": {"code": "E0425"},
                    "message": "cannot find value `x`",
                    "spans": [
                        {
                            "file_name": "crates/core/base/src/lib.rs",
                            "line_start": 10,
                            "is_primary": True,
                        }
                    ],
                },
            }
        )
        long_stderr = "fatal linker error: " + ("x" * 1200)
        script = (
            "import sys; "
            f"sys.stdout.write({err_msg!r} + '\\n'); "
            f"sys.stderr.write({long_stderr!r} + '\\n'); "
            "sys.exit(101)"
        )
        step = verify.Step("clippy-linux", (sys.executable, "-c", script, "--message-format=json"))
        entry, _ = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(entry["ok"])
        diagnostics = entry["diagnostics"]
        assert isinstance(diagnostics, list)
        self.assertEqual(len(diagnostics), 1)
        tail = str(entry["tail"])
        self.assertTrue(tail.startswith("fatal linker error: "))
        self.assertTrue(tail.endswith("..."))
        self.assertLessEqual(len(tail), 1003)

    def test_map_path_to_wsl_handles_timeout(self) -> None:
        from verify import runner as vr

        with mock.patch.object(
            vr.subprocess,
            "run",
            side_effect=subprocess.TimeoutExpired(cmd=["wsl"], timeout=30.0),
        ) as mock_run:
            result = vr.map_path_to_wsl(pathlib.Path("C:/repo"), "wsl.exe")
        self.assertIsNone(result)
        self.assertEqual(mock_run.call_args.kwargs.get("timeout"), 30.0)

    def test_execute_step_json_parses_stderr_for_non_json_diag_steps(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        unittest_stderr = (
            "======================================================================\n"
            "FAIL: test_boom (test_demo.DemoTests.test_boom)\n"
            "----------------------------------------------------------------------\n"
            "Traceback (most recent call last):\n"
            f'  File "{root / "tools" / "test_demo.py"}", line 7, in test_boom\n'
            "    self.assertTrue(False)\n"
            "AssertionError: False is not true\n"
            "----------------------------------------------------------------------\n"
        )
        script = f"import sys; sys.stderr.write({unittest_stderr!r}); sys.exit(1)"
        step = verify.Step("tools-tests", (sys.executable, "-c", script))
        entry, _ = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(entry["ok"])
        self.assertIn("AssertionError: False is not true", str(entry["tail"]))
        diags = entry.get("diagnostics")
        self.assertIsInstance(diags, list)
        assert isinstance(diags, list)
        self.assertEqual(len(diags), 1)
        self.assertEqual(diags[0]["file"], "tools/test_demo.py")
        self.assertEqual(diags[0]["code"], "AssertionError")

        deny_stderr = json.dumps(
            {
                "type": "diagnostic",
                "fields": {
                    "severity": "error",
                    "code": "B001",
                    "message": "banned dependency",
                    "filename": "Cargo.toml",
                },
            }
        )
        deny_step = verify.Step(
            "cargo-deny",
            (
                sys.executable,
                "-c",
                f"import sys; sys.stderr.write({deny_stderr!r} + '\\n'); sys.exit(1)",
            ),
        )
        deny_entry, _ = vr._execute_step(deny_step, root=root, as_json=True, capture=True)
        self.assertFalse(deny_entry["ok"])
        self.assertIn("banned dependency", str(deny_entry["tail"]))
        deny_diags = deny_entry.get("diagnostics")
        self.assertIsInstance(deny_diags, list)
        assert isinstance(deny_diags, list)
        self.assertEqual(len(deny_diags), 1)
        self.assertEqual(deny_diags[0]["code"], "B001")

    def test_execute_step_capture_uses_utf8_encoding(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        step = verify.Step("hygiene", ("python3", "tools/hygiene_check.py"))
        fake_res = subprocess.CompletedProcess(step.cmd, 0, stdout="ok\n", stderr="")
        with mock.patch.object(vr.subprocess, "run", return_value=fake_res) as mock_run:
            entry, out = vr._execute_step(step, root=root, as_json=False, capture=True)
        self.assertTrue(entry["ok"])
        self.assertEqual(out, "ok\n")
        self.assertEqual(mock_run.call_args.kwargs.get("encoding"), "utf-8")

    def test_execute_step_json_surfaces_zero_exit_warnings_and_timeout_budget(self) -> None:
        from verify import runner as vr

        self.assertEqual(vr.step_timeout_s("check-notices"), 180.0)
        root = pathlib.Path(__file__).resolve().parent.parent
        sc_payload = json.dumps(
            [
                {
                    "file": "tests/unit.sh",
                    "line": 5,
                    "level": "warning",
                    "code": 2086,
                    "message": "Double quote to prevent globbing",
                }
            ]
        )
        sc_step = verify.Step(
            "shellcheck",
            (
                sys.executable,
                "-c",
                f"import sys; sys.stdout.write({sc_payload!r} + '\\n'); sys.exit(0)",
            ),
        )
        sc_entry, _ = vr._execute_step(sc_step, root=root, as_json=True, capture=True)
        self.assertTrue(sc_entry["ok"])
        self.assertEqual(sc_entry["rc"], 0)
        self.assertEqual(sc_entry["tail"], "")
        sc_diags = sc_entry.get("diagnostics")
        self.assertIsInstance(sc_diags, list)
        assert isinstance(sc_diags, list)
        self.assertEqual(len(sc_diags), 1)
        self.assertEqual(sc_diags[0]["code"], "SC2086")
        self.assertEqual(sc_diags[0]["severity"], "warning")

        mypy_out = "tools/demo.py:10: warning: Unused ignore comment  [unused-ignore]\n"
        mypy_step = verify.Step(
            "mypy",
            (
                sys.executable,
                "-c",
                f"import sys; sys.stdout.write({mypy_out!r}); sys.exit(0)",
            ),
        )
        mypy_entry, _ = vr._execute_step(mypy_step, root=root, as_json=True, capture=True)
        self.assertTrue(mypy_entry["ok"])
        mypy_diags = mypy_entry.get("diagnostics")
        self.assertIsInstance(mypy_diags, list)
        assert isinstance(mypy_diags, list)
        self.assertEqual(len(mypy_diags), 1)
        self.assertEqual(mypy_diags[0]["code"], "unused-ignore")
        self.assertEqual(mypy_diags[0]["severity"], "warning")

        # Non-warning error-level entries on rc == 0 must not leak as diagnostics.
        err_on_zero_step = verify.Step(
            "shellcheck",
            (
                sys.executable,
                "-c",
                "import json; print(json.dumps([{'file':'a.sh','line':1,'level':'error','code':1000,'message':'nope'}]))",
            ),
        )
        err_entry, _ = vr._execute_step(err_on_zero_step, root=root, as_json=True, capture=True)
        self.assertTrue(err_entry["ok"])
        self.assertNotIn("diagnostics", err_entry)

    def test_execute_step_missing_executable_and_os_error_suggestion(self) -> None:
        from verify import runner as vr

        root = pathlib.Path(__file__).resolve().parent.parent
        step = verify.Step("ruff", ("definitely-missing-tool-xyz", "check"))
        with mock.patch.object(
            vr.subprocess, "run", side_effect=FileNotFoundError(2, "No such file or directory")
        ):
            missing_entry, _ = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(missing_entry["ok"])
        self.assertEqual(missing_entry["rc"], 127)
        missing_diags = missing_entry.get("diagnostics")
        self.assertIsInstance(missing_diags, list)
        assert isinstance(missing_diags, list)
        self.assertEqual(missing_diags[0]["code"], "missing-executable")
        self.assertIn("PATH", str(missing_diags[0]["suggestion"]))

        with mock.patch.object(
            vr.subprocess, "run", side_effect=PermissionError(13, "Permission denied")
        ):
            perm_entry, _ = vr._execute_step(step, root=root, as_json=True, capture=True)
        self.assertFalse(perm_entry["ok"])
        self.assertEqual(perm_entry["rc"], 1)
        perm_diags = perm_entry.get("diagnostics")
        self.assertIsInstance(perm_diags, list)
        assert isinstance(perm_diags, list)
        self.assertEqual(perm_diags[0]["code"], "exec-error")
        self.assertTrue(str(perm_diags[0]["suggestion"]))


if __name__ == "__main__":
    unittest.main()
