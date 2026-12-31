#!/usr/bin/env python3
"""Unit tests for tests/unit.sh and contract parity checks for tests/unit.ps1."""

from __future__ import annotations

import os
import pathlib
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

    def test_unit_ps1_contract_parity(self) -> None:
        text = UNIT_PS1.read_text(encoding="utf-8")
        self.assertIn("$env:PEERPARTY_HOOKS = 'none'", text)
        self.assertIn("$env:PEERPARTY_LOOPBACK = '1'", text)
        self.assertIn("$env:PEERPARTY_TEST_TURNS = '10'", text)
        self.assertIn("elseif ($a -eq '--manifest-path')", text)
        self.assertIn("elseif ($a -like '--manifest-path=*')", text)
        self.assertIn("$restArgs.Add($CargoArgs[$i + 1])", text)
        self.assertIn("@('--test-threads', '6')", text)
        # Ensure the --manifest-path branch advances $i to consume its value.
        idx = text.index("elseif ($a -eq '--manifest-path')")
        branch = text[idx : idx + 280]
        self.assertIn("$i++", branch)


if __name__ == "__main__":
    unittest.main()
