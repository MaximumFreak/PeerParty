#!/usr/bin/env python3
"""Unit tests for build-action hardening RUSTFLAGS parity checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from hygiene import ci_policy_checks  # noqa: E402

_CARGO_CONFIG = """\
[target.x86_64-pc-windows-msvc]
rustflags = ["-C", "target-feature=+crt-static", "-C", "control-flow-guard", "-C", "link-arg=/CETCOMPAT"]

[target.i686-pc-windows-msvc]
rustflags = ["-C", "target-feature=+crt-static", "-C", "force-frame-pointers=yes", "-C", "control-flow-guard"]

[target.x86_64-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-Wl,-z,relro,-z,now"]

[target.i686-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-Wl,-z,relro,-z,now"]
"""

_WIN_ACTION = """\
runs:
  steps:
    - name: Build
      run: |
        $commonFlags = @(
          "-Clink-arg=/PDBALTPATH:%_PDB%",
          "-Ctarget-feature=+crt-static",
          "-C",
          "control-flow-guard"
        )
        $flags = $commonFlags + @("-Clink-arg=/CETCOMPAT")
        $hookFlags = $commonFlags + @("-Cforce-frame-pointers=yes")
"""

_HOOK_ACTION = """\
runs:
  steps:
    - name: Build hook
      run: |
        $flags = @(
          "-Clink-arg=/PDBALTPATH:%_PDB%",
          "-Ctarget-feature=+crt-static",
          "-Cforce-frame-pointers=yes",
          "-C",
          "control-flow-guard"
        )
        if ($env:HOOK_ARCH -eq "x64") {
          $flags += "-Clink-arg=/CETCOMPAT"
        }
"""

_LINUX_ACTION = """\
runs:
  steps:
    - name: Build
      run: |
        export RUSTFLAGS="-C link-arg=-fuse-ld=lld -C link-arg=-Wl,-z,relro,-z,now"
"""


class HygieneRustflagsParityTests(unittest.TestCase):
    def _write_tree(
        self,
        root: pathlib.Path,
        cargo_cfg: str = _CARGO_CONFIG,
        win_action: str = _WIN_ACTION,
        linux_action: str = _LINUX_ACTION,
        hook_action: str | None = _HOOK_ACTION,
    ) -> None:
        (root / ".cargo").mkdir(parents=True, exist_ok=True)
        (root / ".github" / "actions" / "build-win-app").mkdir(parents=True, exist_ok=True)
        (root / ".github" / "actions" / "build-linux-app").mkdir(parents=True, exist_ok=True)
        (root / ".cargo" / "config.toml").write_text(cargo_cfg, encoding="utf-8")
        (root / ".github" / "actions" / "build-win-app" / "action.yml").write_text(
            win_action, encoding="utf-8"
        )
        (root / ".github" / "actions" / "build-linux-app" / "action.yml").write_text(
            linux_action, encoding="utf-8"
        )
        if hook_action is not None:
            (root / ".github" / "actions" / "build-win-hook").mkdir(parents=True, exist_ok=True)
            (root / ".github" / "actions" / "build-win-hook" / "action.yml").write_text(
                hook_action, encoding="utf-8"
            )

    def test_parity_passes_when_flags_match(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._write_tree(root)
            self.assertEqual(ci_policy_checks.check_hardening_rustflags_parity(root), [])

    def test_detects_missing_win_x64_and_x86_flags(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            bad_win = _WIN_ACTION.replace('"-Clink-arg=/CETCOMPAT"', "").replace(
                '"-Cforce-frame-pointers=yes"', ""
            )
            self._write_tree(root, win_action=bad_win)
            errs = ci_policy_checks.check_hardening_rustflags_parity(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any("link-arg=/CETCOMPAT" in e for e in errs))
            self.assertTrue(any("force-frame-pointers=yes" in e for e in errs))

    def test_detects_missing_hook_x64_and_x86_flags(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            bad_hook = _HOOK_ACTION.replace('"-Clink-arg=/CETCOMPAT"', "").replace(
                '"-Cforce-frame-pointers=yes",', ""
            )
            self._write_tree(root, hook_action=bad_hook)
            errs = ci_policy_checks.check_hardening_rustflags_parity(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any("build-win-hook" in e and "link-arg=/CETCOMPAT" in e for e in errs))
            self.assertTrue(
                any("build-win-hook" in e and "force-frame-pointers=yes" in e for e in errs)
            )

    def test_detects_missing_linux_relro_flag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            bad_linux = _LINUX_ACTION.replace(" -C link-arg=-Wl,-z,relro,-z,now", "")
            self._write_tree(root, linux_action=bad_linux)
            errs = ci_policy_checks.check_hardening_rustflags_parity(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("link-arg=-Wl,-z,relro,-z,now", errs[0])


if __name__ == "__main__":
    unittest.main()
