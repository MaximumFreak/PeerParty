#!/usr/bin/env python3
"""Unit tests for tests/unit.sh and contract parity checks for tests/unit.ps1."""

from __future__ import annotations

import os
import pathlib
import re
import shutil
import stat
import subprocess
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
UNIT_SH = REPO_ROOT / "tests" / "unit.sh"
UNIT_PS1 = REPO_ROOT / "tests" / "unit.ps1"


class UnitRunnersTests(unittest.TestCase):
    def _run_unit_sh(
        self,
        args: list[str],
        *,
        with_nextest: bool = True,
    ) -> tuple[int, list[str]]:
        bash = shutil.which("bash")
        if not bash:
            self.skipTest("bash not available")
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = pathlib.Path(tmp) / "bin"
            bin_dir.mkdir()
            log_file = pathlib.Path(tmp) / "cargo.log"
            stub = f'#!/usr/bin/env bash\nprintf "%s\\n" "$*" >> "{log_file}"\nexit 0\n'
            cargo_path = bin_dir / "cargo"
            cargo_path.write_text(stub, encoding="utf-8")
            cargo_path.chmod(cargo_path.stat().st_mode | stat.S_IXUSR)
            if with_nextest:
                nextest_path = bin_dir / "cargo-nextest"
                nextest_path.write_text("#!/usr/bin/env bash\nexit 0\n", encoding="utf-8")
                nextest_path.chmod(nextest_path.stat().st_mode | stat.S_IXUSR)
            env = os.environ.copy()
            env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
            proc = subprocess.run(
                [bash, str(UNIT_SH), *args],
                cwd=REPO_ROOT,
                env=env,
                capture_output=True,
                text=True,
            )
            invocations = (
                log_file.read_text(encoding="utf-8").splitlines() if log_file.is_file() else []
            )
            return proc.returncode, invocations

    def test_unit_sh_manifest_path_does_not_split_core(self) -> None:
        rc, calls = self._run_unit_sh(["--manifest-path", "fuzz/Cargo.toml"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --locked --manifest-path fuzz/Cargo.toml"],
        )

    def test_unit_sh_manifest_path_equals_form(self) -> None:
        rc, calls = self._run_unit_sh(["--manifest-path=fuzz/Cargo.toml"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --locked --manifest-path=fuzz/Cargo.toml"],
        )

    def test_unit_sh_core_uses_thread_cap(self) -> None:
        rc, calls = self._run_unit_sh(["-p", "peerparty_core"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --test-threads 6 --locked -p peerparty_core"],
        )

    def test_unit_sh_workspace_excluding_core_skips_core_split(self) -> None:
        rc, calls = self._run_unit_sh(["--workspace", "--exclude", "peerparty_core"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --locked --workspace --exclude peerparty_core"],
        )

    def test_unit_sh_fallback_to_cargo_test_without_nextest(self) -> None:
        rc, calls = self._run_unit_sh(["-p", "peerparty_base"], with_nextest=False)
        self.assertEqual(rc, 0)
        self.assertEqual(calls, ["test --locked -p peerparty_base"])

    def test_unit_sh_no_nextest_flag_forces_cargo_test(self) -> None:
        rc, calls = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_base", "--", "--nocapture"],
            with_nextest=True,
        )
        self.assertEqual(rc, 0)
        self.assertEqual(calls, ["test --locked -p peerparty_base -- --nocapture"])

    def test_unit_sh_no_nextest_flag_after_double_dash_is_passthrough(self) -> None:
        rc, calls = self._run_unit_sh(
            ["-p", "peerparty_base", "--", "--no-nextest"],
            with_nextest=True,
        )
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --locked -p peerparty_base -- --no-nextest"],
        )

    def test_unit_sh_double_dash_stops_flag_parsing(self) -> None:
        rc, calls = self._run_unit_sh(["-p", "peerparty_core", "--", "-p", "bogus", "--nocapture"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            [
                "nextest run --profile ci --test-threads 6 --locked "
                "-p peerparty_core -- -p bogus --nocapture"
            ],
        )

    def test_unit_sh_fails_when_workspace_graph_fails_or_is_empty(self) -> None:
        bash = shutil.which("bash")
        if not bash:
            self.skipTest("bash not available")
        for script_body in ("exit 1\n", "exit 0\n"):
            with tempfile.TemporaryDirectory() as tmp:
                bin_dir = pathlib.Path(tmp) / "bin"
                bin_dir.mkdir()
                log_file = pathlib.Path(tmp) / "cargo.log"
                cargo_path = bin_dir / "cargo"
                cargo_path.write_text(
                    f'#!/usr/bin/env bash\nprintf "%s\\n" "$*" >> "{log_file}"\nexit 0\n',
                    encoding="utf-8",
                )
                cargo_path.chmod(cargo_path.stat().st_mode | stat.S_IXUSR)
                py_path = bin_dir / "python3"
                py_path.write_text(f"#!/usr/bin/env bash\n{script_body}", encoding="utf-8")
                py_path.chmod(py_path.stat().st_mode | stat.S_IXUSR)
                env = os.environ.copy()
                env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
                proc = subprocess.run(
                    [bash, str(UNIT_SH)],
                    cwd=REPO_ROOT,
                    env=env,
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertFalse(log_file.is_file())

    def test_unit_sh_resolves_repo_root_and_sets_no_build_sha(self) -> None:
        bash = shutil.which("bash")
        if not bash:
            self.skipTest("bash not available")
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = pathlib.Path(tmp) / "bin"
            bin_dir.mkdir()
            sub_dir = pathlib.Path(tmp) / "elsewhere"
            sub_dir.mkdir()
            log_file = pathlib.Path(tmp) / "cargo.log"
            stub = (
                "#!/usr/bin/env bash\n"
                f'printf "%s|%s\\n" "$PWD" "${{PEERPARTY_NO_BUILD_SHA:-}}" >> "{log_file}"\n'
                "exit 0\n"
            )
            cargo_path = bin_dir / "cargo"
            cargo_path.write_text(stub, encoding="utf-8")
            cargo_path.chmod(cargo_path.stat().st_mode | stat.S_IXUSR)
            nextest_path = bin_dir / "cargo-nextest"
            nextest_path.write_text("#!/usr/bin/env bash\nexit 0\n", encoding="utf-8")
            nextest_path.chmod(nextest_path.stat().st_mode | stat.S_IXUSR)
            env = os.environ.copy()
            env.pop("PEERPARTY_NO_BUILD_SHA", None)
            env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
            proc = subprocess.run(
                [bash, str(UNIT_SH), "-p", "peerparty_base"],
                cwd=sub_dir,
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(
                log_file.read_text(encoding="utf-8").splitlines(),
                [f"{REPO_ROOT}|1"],
            )

    @staticmethod
    def _extract_ps_branch(text: str, header_pattern: str) -> str:
        match = re.search(header_pattern, text)
        if match is None:
            raise AssertionError(f"PowerShell branch header not found: {header_pattern!r}")
        brace_start = text.find("{", match.end() - 1)
        if brace_start == -1:
            raise AssertionError(f"Opening brace not found for branch: {header_pattern!r}")
        depth = 0
        for idx in range(brace_start, len(text)):
            ch = text[idx]
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    return text[brace_start : idx + 1]
        raise AssertionError(f"Unclosed brace for branch: {header_pattern!r}")

    def test_unit_sh_help_prints_usage_and_exits_zero(self) -> None:
        bash = shutil.which("bash")
        if not bash:
            self.skipTest("bash not available")
        for flag in ("-h", "--help"):
            with tempfile.TemporaryDirectory() as tmp:
                bin_dir = pathlib.Path(tmp) / "bin"
                bin_dir.mkdir()
                log_file = pathlib.Path(tmp) / "cargo.log"
                cargo_path = bin_dir / "cargo"
                cargo_path.write_text(
                    f'#!/usr/bin/env bash\nprintf "%s\\n" "$*" >> "{log_file}"\nexit 0\n',
                    encoding="utf-8",
                )
                cargo_path.chmod(cargo_path.stat().st_mode | stat.S_IXUSR)
                env = os.environ.copy()
                env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
                proc = subprocess.run(
                    [bash, str(UNIT_SH), flag],
                    cwd=REPO_ROOT,
                    env=env,
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertIn("Usage:", proc.stdout)
                self.assertIn("--no-nextest", proc.stdout)
                self.assertFalse(log_file.is_file(), f"cargo should not run for {flag}")

    def test_unit_sh_help_after_double_dash_is_passthrough(self) -> None:
        rc, calls = self._run_unit_sh(["-p", "peerparty_base", "--", "--help"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --locked -p peerparty_base -- --help"],
        )

    def test_unit_sh_missing_package_or_exclude_value_fails_fast(self) -> None:
        for flag in ("-p", "--package", "--exclude", "--test-threads", "--manifest-path"):
            rc, calls = self._run_unit_sh([flag])
            self.assertEqual(rc, 2, f"expected exit 2 for dangling {flag}")
            self.assertEqual(calls, [], f"cargo should not run for dangling {flag}")

    def test_unit_sh_cargo_test_fallback_caps_core_threads(self) -> None:
        # Single peerparty_core package fallback caps at --test-threads 6.
        rc, calls = self._run_unit_sh(["--no-nextest", "-p", "peerparty_core"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["test --locked -p peerparty_core -- --test-threads 6"],
        )

        # Multiple packages split peerparty_core with 6 threads and run others normally.
        rc_split, calls_split = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_core", "-p", "peerparty_base"]
        )
        self.assertEqual(rc_split, 0)
        self.assertEqual(
            calls_split,
            [
                "test --locked -p peerparty_core -- --test-threads 6",
                "test --locked -p peerparty_base",
            ],
        )

        # Duplicate peerparty_core packages skip the empty second pass.
        rc_dup, calls_dup = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_core", "-p", "peerparty_core"]
        )
        self.assertEqual(rc_dup, 0)
        self.assertEqual(
            calls_dup,
            ["test --locked -p peerparty_core -- --test-threads 6"],
        )

        # Workspace splits peerparty_core with 6 threads and excludes it from the second pass.
        rc_ws, calls_ws = self._run_unit_sh(["--no-nextest", "--workspace"], with_nextest=False)
        self.assertEqual(rc_ws, 0)
        self.assertEqual(
            calls_ws,
            [
                "test --locked -p peerparty_core -- --test-threads 6",
                "test --locked --workspace --exclude peerparty_core",
            ],
        )

        # Explicit --test-threads overrides the default cap and avoids splitting.
        rc_ovr, calls_ovr = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_core", "-p", "peerparty_base", "--test-threads", "3"]
        )
        self.assertEqual(rc_ovr, 0)
        self.assertEqual(
            calls_ovr,
            ["test --locked -p peerparty_core -p peerparty_base -- --test-threads 3"],
        )

    @unittest.skipUnless(shutil.which("pwsh"), "pwsh not installed")
    def test_unit_ps1_pwsh_dangling_test_threads_exits_two(self) -> None:
        pwsh = shutil.which("pwsh")
        assert pwsh is not None
        for flag, expected in (
            ("--test-threads", "requires a thread count"),
            ("--manifest-path", "requires a path"),
        ):
            proc = subprocess.run(
                [pwsh, "-NoProfile", "-File", str(UNIT_PS1), flag],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 2, f"{flag}: {proc.stderr}")
            self.assertIn(expected, proc.stderr)

    def test_unit_sh_test_threads_nextest_passes_directly(self) -> None:
        rc, calls = self._run_unit_sh(["-p", "peerparty_core", "--test-threads", "4"])
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["nextest run --profile ci --test-threads 4 --locked -p peerparty_core"],
        )

        rc_eq, calls_eq = self._run_unit_sh(["-p", "peerparty_core", "--test-threads=3"])
        self.assertEqual(rc_eq, 0)
        self.assertEqual(
            calls_eq,
            ["nextest run --profile ci --test-threads=3 --locked -p peerparty_core"],
        )

    def test_unit_sh_test_threads_cargo_test_placed_after_double_dash(self) -> None:
        rc, calls = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_base", "--test-threads", "4"]
        )
        self.assertEqual(rc, 0)
        self.assertEqual(
            calls,
            ["test --locked -p peerparty_base -- --test-threads 4"],
        )

        rc_eq, calls_eq = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_base", "--test-threads=2", "--", "--nocapture"]
        )
        self.assertEqual(rc_eq, 0)
        self.assertEqual(
            calls_eq,
            ["test --locked -p peerparty_base -- --test-threads=2 --nocapture"],
        )

        rc_after, calls_after = self._run_unit_sh(
            ["--no-nextest", "-p", "peerparty_base", "--", "--test-threads", "5", "--nocapture"]
        )
        self.assertEqual(rc_after, 0)
        self.assertEqual(
            calls_after,
            ["test --locked -p peerparty_base -- --test-threads 5 --nocapture"],
        )

        rc_absent, calls_absent = self._run_unit_sh(
            ["-p", "peerparty_base", "--test-threads", "3"],
            with_nextest=False,
        )
        self.assertEqual(rc_absent, 0)
        self.assertEqual(
            calls_absent,
            ["test --locked -p peerparty_base -- --test-threads 3"],
        )

    def test_unit_ps1_contract_parity(self) -> None:
        text = UNIT_PS1.read_text(encoding="utf-8")
        self.assertIn("$env:PEERPARTY_HOOKS = 'none'", text)
        self.assertIn("$env:PEERPARTY_LOOPBACK = '1'", text)
        self.assertIn("$env:PEERPARTY_TEST_TURNS = '10'", text)
        self.assertIn("$env:PEERPARTY_NO_BUILD_SHA = '1'", text)
        self.assertIn("Env:\\PEERPARTY_NO_BUILD_SHA", text)
        self.assertIn("[switch]$Help", text)
        self.assertIn("Show-Usage", text)
        self.assertIn("elseif ($a -eq '-h' -or $a -eq '--help')", text)
        self.assertIn("if ($a -eq '--')", text)
        self.assertIn("elseif ($a -eq '-p' -or $a -eq '--package')", text)
        self.assertIn("requires a package name", text)
        self.assertLess(
            text.index("if ($a -eq '--')"),
            text.index("elseif ($a -eq '-p' -or $a -eq '--package')"),
        )
        dd_branch = self._extract_ps_branch(text, r"if\s*\(\$a -eq '--'\)\s*\{")
        self.assertIn("$restArgs.Add($CargoArgs[$j])", dd_branch)
        self.assertIn("break", dd_branch)
        self.assertIn("elseif ($a -like '--manifest-path=*')", text)
        self.assertIn("$restArgs.Add($CargoArgs[$i + 1])", text)
        self.assertIn("@('--test-threads', '6')", text)
        self.assertIn("$excludedPkgs = [System.Collections.Generic.List[string]]::new()", text)
        ex_branch = self._extract_ps_branch(text, r"elseif\s*\(\$a -eq '--exclude'\)\s*\{")
        self.assertIn("$excludedPkgs.Add($pkg)", ex_branch)
        self.assertNotIn("$restArgs.Add", ex_branch)
        ex_eq_branch = self._extract_ps_branch(text, r"elseif\s*\(\$a -like '--exclude=\*'\)\s*\{")
        self.assertIn("$excludedPkgs.Add($pkg)", ex_eq_branch)
        self.assertNotIn("$restArgs.Add", ex_eq_branch)
        self.assertIn("@otherExcludeArgs @restArgs", text)
        # Ensure the --manifest-path branch advances $i to consume its value.
        manifest_branch = self._extract_ps_branch(
            text, r"elseif\s*\(\$a -eq '--manifest-path'\)\s*\{"
        )
        self.assertIn("$i++", manifest_branch)
        # Ensure wrapper-parsed --test-threads is isolated and placed after -- for cargo test.
        self.assertIn("$testThreadsArgs = @()", text)
        self.assertIn(
            "$cargoPassthroughArgs = [System.Collections.Generic.List[string]]::new()",
            text,
        )
        tt_branch = self._extract_ps_branch(text, r"elseif\s*\(\$a -eq '--test-threads'\)\s*\{")
        self.assertIn("$testThreadsArgs = @('--test-threads', $CargoArgs[$i + 1])", tt_branch)
        self.assertNotIn("$restArgs.Add", tt_branch)
        self.assertNotIn("$cargoPassthroughArgs.Add", tt_branch)
        tt_eq_branch = self._extract_ps_branch(
            text, r"elseif\s*\(\$a -like '--test-threads=\*'\)\s*\{"
        )
        self.assertIn("$testThreadsArgs = @($a)", tt_eq_branch)
        self.assertNotIn("$restArgs.Add", tt_eq_branch)
        self.assertNotIn("$cargoPassthroughArgs.Add", tt_eq_branch)
        self.assertIn("@coreThreadArgs @testThreadsArgs --locked -p peerparty_core @restArgs", text)
        self.assertIn("if ($effectiveThreadArgs.Count -gt 0)", text)
        self.assertIn("$out.Add('--')", text)


if __name__ == "__main__":
    unittest.main()
