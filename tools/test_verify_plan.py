#!/usr/bin/env python3
"""Unit tests for path-gated verification planning in tools/verify/plan.py."""

from __future__ import annotations

import pathlib
import sys
import unittest
from unittest import mock

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import verify.plan as vp  # noqa: E402
import workspace_graph as wg  # noqa: E402


class VerifyPlanPathGatingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.graph = wg.load_workspace()

    def _plan(
        self,
        changed_files: list[str] | None,
        *,
        run_all: bool = False,
        platform_name: str = "linux",
        has_cargo_deny: bool = True,
        has_cargo_machete: bool = True,
        gate_by_paths: bool = True,
    ) -> tuple[list[str], list[str]]:
        _, steps, warnings = vp.build_plan(
            self.graph,
            platform_name=platform_name,
            changed_files=changed_files,
            run_all=run_all,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_cargo_deny=has_cargo_deny,
            has_cargo_machete=has_cargo_machete,
            python_exe="python3",
            gate_by_paths=gate_by_paths,
        )
        return [s.name for s in steps], warnings

    def test_rust_only_pr_skips_unrelated_checks(self) -> None:
        names, warnings = self._plan(["crates/core/base/src/lib.rs"])
        self.assertIn("hygiene", names)
        self.assertIn("rustfmt", names)
        self.assertIn("clippy-linux", names)
        self.assertIn("cargo-machete", names)
        self.assertIn("feature-check-no-default-peerparty_base", names)
        self.assertIn("feature-check-all-peerparty_base", names)
        self.assertNotIn("tools-tests", names)
        self.assertNotIn("rustfmt-fuzz", names)
        self.assertNotIn("cargo-deny", names)
        self.assertNotIn("cargo-deny-fuzz", names)
        self.assertNotIn("check-notices", names)
        self.assertEqual(warnings, [])

    def test_rust_only_pr_warns_missing_machete_only(self) -> None:
        names, warnings = self._plan(
            ["crates/core/base/src/lib.rs"],
            has_cargo_deny=False,
            has_cargo_machete=False,
        )
        self.assertNotIn("cargo-deny", names)
        self.assertNotIn("cargo-deny-fuzz", names)
        self.assertNotIn("check-notices", names)
        self.assertNotIn("cargo-machete", names)
        self.assertEqual(len(warnings), 1)
        self.assertIn("cargo-machete", warnings[0])

    def test_cargo_toml_pr_includes_supply_chain(self) -> None:
        names, _ = self._plan(["crates/core/base/Cargo.toml"])
        self.assertIn("cargo-deny", names)
        self.assertIn("cargo-deny-fuzz", names)
        self.assertIn("check-notices", names)
        self.assertIn("cargo-machete", names)
        self.assertNotIn("rustfmt-fuzz", names)
        self.assertNotIn("tools-tests", names)

    def test_nested_cargo_lock_includes_supply_chain(self) -> None:
        names, _ = self._plan(["fuzz/Cargo.lock"])
        self.assertIn("cargo-deny", names)
        self.assertIn("cargo-deny-fuzz", names)
        self.assertIn("check-notices", names)
        self.assertIn("cargo-machete", names)

    def test_root_cargo_toml_includes_all_gated_checks(self) -> None:
        names, _ = self._plan(["Cargo.toml"])
        self.assertIn("tools-tests", names)
        self.assertIn("rustfmt", names)
        self.assertIn("cargo-deny", names)
        self.assertIn("cargo-deny-fuzz", names)
        self.assertIn("check-notices", names)
        self.assertIn("cargo-machete", names)

    def test_fuzz_pr_includes_rustfmt_fuzz(self) -> None:
        names, _ = self._plan(["fuzz/fuzz_targets/decode.rs"])
        self.assertIn("rustfmt", names)
        self.assertIn("rustfmt-fuzz", names)
        self.assertIn("cargo-machete", names)
        self.assertNotIn("tools-tests", names)
        self.assertNotIn("cargo-deny", names)
        self.assertNotIn("cargo-deny-fuzz", names)
        self.assertNotIn("check-notices", names)

    def test_docs_only_pr_skips_rustfmt_and_supply_chain(self) -> None:
        names, _ = self._plan(["docs/architecture.md"])
        self.assertEqual(names, ["hygiene", "tools-tests"])

    def test_readme_only_pr_runs_only_hygiene(self) -> None:
        names, _ = self._plan(["README.md"])
        self.assertEqual(names, ["hygiene"])

    def test_windows_backslash_and_dot_slash_normalized(self) -> None:
        names, _ = self._plan([r".\tools\verify\plan.py"])
        self.assertIn("tools-tests", names)
        self.assertNotIn("rustfmt", names)

        names_ci, _ = self._plan([r".\.github\workflows\ci.yml"])
        self.assertIn("tools-tests", names_ci)
        self.assertNotIn("rustfmt", names_ci)

    def test_windows_app_non_binary_crate_skips_bin_check(self) -> None:
        fake_plan = {
            "core_pkgs": [],
            "hook_pkgs": [],
            "hook_x86_pkgs": [],
            "app_pkgs": ["peerparty_ui_kit"],
            "linux_pkgs": [],
        }
        with mock.patch.object(wg, "compute_ci_plan", return_value=fake_plan):
            names, _ = self._plan(["crates/app/ui_kit/src/lib.rs"], platform_name="win32")
        self.assertIn("clippy-app", names)
        self.assertNotIn("bin-check", names)

    def test_run_all_includes_all_steps_even_with_gate_by_paths(self) -> None:
        names, _ = self._plan(["README.md"], run_all=True, gate_by_paths=True)
        for expected in (
            "hygiene",
            "tools-tests",
            "rustfmt",
            "rustfmt-fuzz",
            "cargo-deny",
            "cargo-deny-fuzz",
            "check-notices",
            "cargo-machete",
        ):
            self.assertIn(expected, names)

    def test_empty_changed_files_keeps_full_checks(self) -> None:
        names, _ = self._plan([], run_all=False, gate_by_paths=True)
        for expected in (
            "hygiene",
            "tools-tests",
            "rustfmt",
            "rustfmt-fuzz",
            "cargo-deny",
            "cargo-machete",
        ):
            self.assertIn(expected, names)

    def test_default_gates_by_paths_without_explicit_kwarg(self) -> None:
        _, steps, warnings = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["README.md"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_cargo_deny=True,
            has_cargo_machete=True,
            python_exe="python3",
        )
        self.assertEqual([s.name for s in steps], ["hygiene"])
        self.assertEqual(warnings, [])

    def test_explicit_gate_by_paths_false_preserves_legacy_behavior(self) -> None:
        names, _ = self._plan(["README.md"], gate_by_paths=False)
        for expected in (
            "hygiene",
            "tools-tests",
            "rustfmt",
            "rustfmt-fuzz",
            "cargo-deny",
            "cargo-machete",
        ):
            self.assertIn(expected, names)


if __name__ == "__main__":
    unittest.main()
