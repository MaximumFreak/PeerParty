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
        check_linters: bool = False,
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
            check_linters=check_linters,
        )
        return [s.name for s in steps], warnings

    def test_check_linters_enabled_by_default(self) -> None:
        _, steps, warnings = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["tools/verify/plan.py"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_actionlint=True,
            has_shellcheck=True,
            has_ruff=True,
            has_mypy=True,
            has_typos=True,
            python_exe="python3",
        )
        names = [s.name for s in steps]
        self.assertIn("ruff", names)
        self.assertIn("mypy", names)
        self.assertIn("typos", names)
        self.assertEqual(warnings, [])

    def test_rust_only_pr_skips_unrelated_checks(self) -> None:
        names, warnings = self._plan(["crates/core/base/src/lib.rs"])
        self.assertIn("hygiene", names)
        self.assertIn("rustfmt", names)
        self.assertIn("clippy-linux", names)
        self.assertIn("cargo-machete", names)
        for crate in (
            "peerparty_base",
            "peerparty_protocol",
            "peerparty_vk_proto",
            "peerparty_core",
        ):
            self.assertIn(f"feature-check-no-default-{crate}", names)
            self.assertIn(f"feature-check-all-{crate}", names)
        self.assertNotIn("tools-tests", names)
        self.assertNotIn("rustfmt-fuzz", names)
        self.assertNotIn("cargo-deny", names)
        self.assertNotIn("cargo-deny-fuzz", names)
        self.assertNotIn("check-notices", names)
        self.assertIn("check-vendor-retour", names)
        self.assertEqual(warnings, [])

    def test_skip_deny_still_runs_check_notices(self) -> None:
        _, steps, warnings = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["Cargo.toml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_cargo_deny=True,
            has_cargo_machete=True,
            skip_deny=True,
            python_exe="python3",
        )
        names = [s.name for s in steps]
        self.assertNotIn("cargo-deny", names)
        self.assertNotIn("cargo-deny-fuzz", names)
        self.assertIn("check-notices", names)
        self.assertIn("check-vendor-retour", names)
        self.assertEqual(warnings, [])

    def test_vendor_change_gates_check_vendor_retour(self) -> None:
        names, warnings = self._plan(["vendor/retour/src/error.rs"])
        self.assertIn("check-vendor-retour", names)
        self.assertEqual(warnings, [])

    def test_shaders_check_gated_on_paths_and_naga(self) -> None:
        with mock.patch.object(vp.shutil, "which", return_value="/usr/bin/naga"):
            names_shader, warnings_shader = self._plan(["crates/app/gfx/src/glsl/compositor.frag"])
            self.assertIn("shaders-check", names_shader)
            self.assertEqual(warnings_shader, [])
            names_other, warnings_other = self._plan(["README.md"])
            self.assertNotIn("shaders-check", names_other)
            self.assertEqual(warnings_other, [])
        with mock.patch.object(vp.shutil, "which", return_value=None):
            names_missing, warnings_missing = self._plan(
                ["crates/app/gfx/src/glsl/compositor.frag"]
            )
            self.assertNotIn("shaders-check", names_missing)
            self.assertTrue(any("naga" in w for w in warnings_missing), warnings_missing)
            _, _, strict_warnings = vp.build_plan(
                self.graph,
                platform_name="linux",
                changed_files=["crates/app/gfx/src/glsl/compositor.frag"],
                run_all=False,
                include_x86=False,
                skip_tests=True,
                has_nextest=True,
                has_i686_target=False,
                strict=True,
                check_linters=False,
                python_exe="python3",
            )
            self.assertTrue(
                any("naga" in w and "(--strict)" not in w for w in strict_warnings),
                strict_warnings,
            )

    def test_linux_steps_propagate_vk_icd_filenames_when_present(self) -> None:
        orig_is_file = vp.pathlib.Path.is_file

        def _icd_present(p: vp.pathlib.Path) -> bool:
            return True if str(p) == vp._LINUX_LVP_ICD_PATH else orig_is_file(p)

        def _icd_absent(p: vp.pathlib.Path) -> bool:
            return False if str(p) == vp._LINUX_LVP_ICD_PATH else orig_is_file(p)

        with mock.patch.object(vp.pathlib.Path, "is_file", autospec=True, side_effect=_icd_present):
            _, steps_present, _ = vp.build_plan(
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
                check_linters=False,
                python_exe="python3",
            )
        by_name_present = {s.name: s for s in steps_present}
        expected_icd = "/usr/share/vulkan/icd.d/lvp_icd.x86_64.json"
        self.assertEqual(by_name_present["tests-core"].env.get("VK_ICD_FILENAMES"), expected_icd)
        self.assertEqual(by_name_present["tests"].env.get("VK_ICD_FILENAMES"), expected_icd)
        self.assertEqual(by_name_present["doctests"].env.get("VK_ICD_FILENAMES"), expected_icd)
        self.assertEqual(
            by_name_present["vk-layer-probe"].env.get("VK_ICD_FILENAMES"), expected_icd
        )

        with mock.patch.object(vp.pathlib.Path, "is_file", autospec=True, side_effect=_icd_absent):
            _, steps_absent, _ = vp.build_plan(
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
                check_linters=False,
                python_exe="python3",
            )
        by_name_absent = {s.name: s for s in steps_absent}
        self.assertNotIn("VK_ICD_FILENAMES", by_name_absent["tests-core"].env)
        self.assertNotIn("VK_ICD_FILENAMES", by_name_absent["tests"].env)
        self.assertNotIn("VK_ICD_FILENAMES", by_name_absent["doctests"].env)
        self.assertNotIn("VK_ICD_FILENAMES", by_name_absent["vk-layer-probe"].env)

    def test_linux_cargo_steps_apply_lld_when_available_and_preserve_rustflags(self) -> None:
        with (
            mock.patch.object(
                vp.shutil,
                "which",
                side_effect=lambda name: "/usr/bin/ld.lld" if name == "ld.lld" else None,
            ),
            mock.patch.dict(vp.os.environ, {"RUSTFLAGS": "-C target-cpu=native"}, clear=False),
        ):
            _, steps, _ = vp.build_plan(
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
                check_linters=False,
                python_exe="python3",
            )
        by_name = {s.name: s for s in steps}
        for name in (
            "clippy-linux",
            "doc-check",
            "bin-check",
            "tests-core",
            "tests",
            "doctests",
            "vk-layer-build",
        ):
            self.assertEqual(
                by_name[name].env.get("RUSTFLAGS"),
                "-C target-cpu=native -C link-arg=-fuse-ld=lld",
                name,
            )

    def test_pyproject_toml_triggers_ruff_and_mypy(self) -> None:
        _, steps, warnings = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["pyproject.toml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            has_ruff=True,
            has_mypy=True,
            mypy_exe="/opt/mypy-venv/bin/mypy",
            check_linters=True,
            python_exe="python3",
        )
        names = [s.name for s in steps]
        self.assertIn("ruff", names)
        self.assertIn("ruff-format", names)
        self.assertIn("mypy", names)
        mypy_step = next(s for s in steps if s.name == "mypy")
        self.assertEqual(mypy_step.cmd, ("/opt/mypy-venv/bin/mypy", "tools", "tests"))
        self.assertEqual(warnings, [])

    def test_resolve_mypy_venv_fallback(self) -> None:
        import tempfile
        import verify.common as vc

        with tempfile.TemporaryDirectory() as tmp:
            fake_home = pathlib.Path(tmp)
            venv_mypy = fake_home / ".local" / "share" / "mypy-venv" / "bin" / "mypy"
            venv_mypy.parent.mkdir(parents=True)
            venv_mypy.write_text("#!/bin/sh\n", encoding="utf-8")
            with (
                mock.patch.object(vc.shutil, "which", return_value=None),
                mock.patch.object(vc.pathlib.Path, "home", return_value=fake_home),
                mock.patch.object(vc.os, "access", return_value=True),
            ):
                self.assertEqual(vc.resolve_mypy(), str(venv_mypy))
                self.assertTrue(vc.detect_mypy())

            with (
                mock.patch.object(vc.shutil, "which", return_value=None),
                mock.patch.object(vc.pathlib.Path, "home", return_value=fake_home),
                mock.patch.object(vc.os, "access", return_value=False),
            ):
                self.assertIsNone(vc.resolve_mypy())
                self.assertFalse(vc.detect_mypy())

            venv_mypy.unlink()
            win_mypy = fake_home / ".local" / "share" / "mypy-venv" / "Scripts" / "mypy.exe"
            win_mypy.parent.mkdir(parents=True)
            win_mypy.write_bytes(b"MZ")
            with (
                mock.patch.object(vc.shutil, "which", return_value=None),
                mock.patch.object(vc.pathlib.Path, "home", return_value=fake_home),
                mock.patch.object(vc.os, "access", return_value=True),
            ):
                self.assertEqual(vc.resolve_mypy(), str(win_mypy))
                self.assertTrue(vc.detect_mypy())

    def test_linter_parity_path_gating_and_strict_warnings(self) -> None:
        _, steps_py, warnings_py = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["tools/verify/plan.py"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_actionlint=True,
            has_shellcheck=True,
            has_ruff=True,
            has_mypy=True,
            has_typos=True,
            shellcheck_files=(".githooks/pre-push",),
            check_linters=True,
            python_exe="python3",
        )
        names_py = [s.name for s in steps_py]
        self.assertIn("ruff", names_py)
        self.assertIn("mypy", names_py)
        self.assertIn("typos", names_py)
        self.assertNotIn("actionlint", names_py)
        self.assertNotIn("shellcheck", names_py)
        self.assertEqual(warnings_py, [])
        ruff_step = next(s for s in steps_py if s.name == "ruff")
        self.assertEqual(ruff_step.cmd, ("ruff", "check", "tools", "tests"))
        ruff_fmt_step = next(s for s in steps_py if s.name == "ruff-format")
        self.assertEqual(ruff_fmt_step.cmd, ("ruff", "format", "--check", "tools", "tests"))
        mypy_step = next(s for s in steps_py if s.name == "mypy")
        self.assertEqual(mypy_step.cmd, ("mypy", "tools", "tests"))

        _, steps_wf, warnings_wf = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=[".github/workflows/ci.yml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_actionlint=False,
            has_shellcheck=False,
            has_ruff=False,
            has_mypy=False,
            has_typos=False,
            strict=True,
            check_linters=True,
            python_exe="python3",
        )
        self.assertEqual(len(warnings_wf), 5)
        for tool in ("actionlint", "shellcheck", "ruff", "mypy", "typos"):
            self.assertTrue(
                any(tool in w and "(--strict)" in w for w in warnings_wf),
                tool,
            )

        _, steps_sc_empty, warnings_sc_empty = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=[".github/workflows/ci.yml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=True,
            has_i686_target=False,
            has_actionlint=True,
            has_shellcheck=True,
            has_ruff=True,
            has_typos=True,
            shellcheck_files=(),
            check_linters=True,
            python_exe="python3",
        )
        self.assertNotIn("shellcheck", [s.name for s in steps_sc_empty])
        self.assertTrue(
            any("no shellcheck target files" in w for w in warnings_sc_empty),
            warnings_sc_empty,
        )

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
        self.assertEqual(names, ["hygiene", "tools-tests", "check-vendor-retour"])

    def test_readme_only_pr_runs_only_hygiene(self) -> None:
        names, _ = self._plan(["README.md"])
        self.assertEqual(names, ["hygiene", "check-vendor-retour"])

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

    def test_empty_changed_files_skips_path_gated_checks(self) -> None:
        names, warnings = self._plan([], run_all=False, gate_by_paths=True)
        self.assertEqual(names, ["hygiene", "check-vendor-retour"])
        self.assertEqual(warnings, [])

        names_strict_linters, warnings_strict_linters = self._plan(
            [],
            run_all=False,
            gate_by_paths=True,
            check_linters=True,
        )
        self.assertEqual(names_strict_linters, ["hygiene", "check-vendor-retour"])
        self.assertEqual(warnings_strict_linters, [])

        names_none, _ = self._plan(None, run_all=False, gate_by_paths=True)
        for expected in (
            "hygiene",
            "tools-tests",
            "rustfmt",
            "rustfmt-fuzz",
            "cargo-deny",
            "cargo-machete",
        ):
            self.assertIn(expected, names_none)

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

    def test_build_fix_steps_includes_ruff_check_fix_when_available(self) -> None:
        steps_with_ruff = vp.build_fix_steps("python3", has_ruff=True)
        self.assertEqual(
            [s.name for s in steps_with_ruff],
            ["fix-fmt", "fix-fmt-fuzz", "fix-ruff-check", "fix-ruff-fmt", "fix-map"],
        )
        by_name = {s.name: s for s in steps_with_ruff}
        self.assertEqual(
            by_name["fix-fmt-fuzz"].cmd,
            ("cargo", "fmt", "--manifest-path", "fuzz/Cargo.toml"),
        )
        self.assertEqual(
            by_name["fix-ruff-check"].cmd, ("ruff", "check", "--fix", "tools", "tests")
        )
        self.assertEqual(by_name["fix-ruff-fmt"].cmd, ("ruff", "format", "tools", "tests"))

        steps_no_cargo_ruff = vp.build_fix_steps("python3", no_cargo=True, has_ruff=True)
        self.assertEqual(
            [s.name for s in steps_no_cargo_ruff],
            ["fix-ruff-check", "fix-ruff-fmt", "fix-map"],
        )

        steps_without_ruff = vp.build_fix_steps("python3", has_ruff=False)
        self.assertEqual(
            [s.name for s in steps_without_ruff], ["fix-fmt", "fix-fmt-fuzz", "fix-map"]
        )

        steps_docs_only = vp.build_fix_steps("python3", has_ruff=False, changed_files=["README.md"])
        self.assertEqual([s.name for s in steps_docs_only], [])

        steps_docs_ruff = vp.build_fix_steps("python3", has_ruff=True, changed_files=["README.md"])
        self.assertEqual([s.name for s in steps_docs_ruff], [])

        steps_py_ruff = vp.build_fix_steps(
            "python3", has_ruff=True, changed_files=[r".\tools\verify\plan.py"]
        )
        self.assertEqual(
            [s.name for s in steps_py_ruff],
            ["fix-ruff-check", "fix-ruff-fmt"],
        )

        steps_fuzz_only = vp.build_fix_steps(
            "python3", has_ruff=False, changed_files=["fuzz/fuzz_targets/wire.rs"]
        )
        self.assertEqual([s.name for s in steps_fuzz_only], ["fix-fmt", "fix-fmt-fuzz"])

        steps_ws_only = vp.build_fix_steps(
            "python3", has_ruff=False, changed_files=["crates/core/base/src/lib.rs"]
        )
        self.assertEqual([s.name for s in steps_ws_only], ["fix-fmt", "fix-map"])

        steps_agents = vp.build_fix_steps(
            "python3", has_ruff=False, changed_files=["crates/core/base/AGENTS.md"]
        )
        self.assertEqual([s.name for s in steps_agents], ["fix-map"])

    def test_build_plan_json_flags_for_optional_linters_and_cargo_deny(self) -> None:
        _, json_steps, _ = vp.build_plan(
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
            as_json=True,
            check_linters=True,
            python_exe="python3",
        )
        jmap = {s.name: s.cmd for s in json_steps}
        self.assertEqual(jmap["actionlint"], ("actionlint", "-format", "{{json .}}"))
        self.assertEqual(jmap["shellcheck"], ("shellcheck", "-f", "json", ".githooks/pre-push"))
        self.assertEqual(jmap["ruff"], ("ruff", "check", "--output-format=json", "tools", "tests"))
        self.assertEqual(jmap["ruff-format"], ("ruff", "format", "--check", "tools", "tests"))
        self.assertEqual(jmap["typos"][:3], ("typos", "--format", "json"))
        self.assertEqual(jmap["cargo-deny"][:4], ("cargo", "deny", "--format", "json"))
        self.assertEqual(jmap["cargo-deny-fuzz"][:4], ("cargo", "deny", "--format", "json"))
        self.assertEqual(jmap["check-notices"], ("python3", "tools/check_notices.py", "--json"))
        self.assertEqual(jmap["cargo-machete"], ("cargo", "machete"))

        _, text_steps, _ = vp.build_plan(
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
            as_json=False,
            check_linters=True,
            python_exe="python3",
        )
        tmap = {s.name: s.cmd for s in text_steps}
        self.assertEqual(tmap["actionlint"], ("actionlint",))
        self.assertEqual(tmap["shellcheck"], ("shellcheck", ".githooks/pre-push"))
        self.assertEqual(tmap["ruff"], ("ruff", "check", "tools", "tests"))
        self.assertEqual(tmap["typos"][0], "typos")
        self.assertNotIn("--format", tmap["typos"])
        self.assertNotIn("--format", tmap["cargo-deny"])
        self.assertNotIn("--format", tmap["cargo-deny-fuzz"])

    def test_resolve_target_dir_precedence_and_vk_layer_probe_cmd(self) -> None:
        import json
        import subprocess

        with mock.patch.dict(vp.os.environ, {"CARGO_TARGET_DIR": "/custom/target/"}, clear=False):
            self.assertEqual(vp.resolve_target_dir(), "/custom/target")
            _, steps, _ = vp.build_plan(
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
                check_linters=False,
                python_exe="python3",
            )
            vk_probe = next(s for s in steps if s.name == "vk-layer-probe")
            self.assertEqual(
                vk_probe.cmd,
                (
                    "python3",
                    "tests/linux_runtime_probe.py",
                    "--vk-layer",
                    "/custom/target/debug/libpeerparty_vk_layer.so",
                ),
            )

        meta_stdout = json.dumps({"target_directory": "/meta/target/"})
        fake_res = subprocess.CompletedProcess(
            args=["cargo", "metadata"], returncode=0, stdout=meta_stdout, stderr=""
        )
        with (
            mock.patch.dict(vp.os.environ, {"CARGO_TARGET_DIR": ""}, clear=False),
            mock.patch.object(vp.shutil, "which", return_value="/usr/bin/cargo"),
            mock.patch.object(vp.subprocess, "run", return_value=fake_res) as mock_run,
        ):
            self.assertEqual(vp.resolve_target_dir(), "/meta/target")
            fake_root = pathlib.Path("/tmp/fake-repo")
            self.assertEqual(vp.resolve_target_dir(fake_root), "/meta/target")
            call_args = mock_run.call_args
            self.assertIn("--manifest-path", call_args.args[0])
            self.assertIn(str(fake_root / "Cargo.toml"), call_args.args[0])
            self.assertEqual(call_args.kwargs.get("cwd"), fake_root)

        with (
            mock.patch.dict(vp.os.environ, {"CARGO_TARGET_DIR": ""}, clear=False),
            mock.patch.object(vp.shutil, "which", return_value=None),
        ):
            self.assertEqual(vp.resolve_target_dir(), "target")

        with (
            mock.patch.dict(vp.os.environ, {"CARGO_TARGET_DIR": ""}, clear=False),
            mock.patch.object(vp.shutil, "which", return_value="/usr/bin/cargo"),
            mock.patch.object(vp.subprocess, "run") as mock_run,
        ):
            self.assertEqual(vp.resolve_target_dir(dry_run=True), "target")
            mock_run.assert_not_called()

        with (
            mock.patch.dict(vp.os.environ, {"CARGO_TARGET_DIR": "/env/target/"}, clear=False),
            mock.patch.object(vp.subprocess, "run") as mock_run,
        ):
            self.assertEqual(vp.resolve_target_dir(dry_run=True), "/env/target")
            mock_run.assert_not_called()

        with (
            mock.patch.dict(vp.os.environ, {"CARGO_TARGET_DIR": ""}, clear=False),
            mock.patch.object(vp.shutil, "which", return_value="/usr/bin/cargo"),
            mock.patch.object(
                vp.subprocess,
                "run",
                side_effect=subprocess.TimeoutExpired(cmd=["cargo", "metadata"], timeout=30.0),
            ) as mock_run,
        ):
            self.assertEqual(vp.resolve_target_dir(), "target")
            self.assertEqual(mock_run.call_args.kwargs.get("timeout"), 30.0)

    def test_no_cargo_runs_check_notices_when_supply_chain_triggered(self) -> None:
        _, steps_sc, _ = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["Cargo.toml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            no_cargo=True,
            check_linters=False,
            python_exe="python3",
        )
        sc_names = [s.name for s in steps_sc]
        self.assertIn("check-notices", sc_names)
        notices_step = next(s for s in steps_sc if s.name == "check-notices")
        self.assertEqual(notices_step.cmd, ("python3", "tools/check_notices.py", "--lockfile-only"))
        self.assertNotIn("cargo-deny", sc_names)
        self.assertNotIn("cargo-deny-fuzz", sc_names)
        self.assertNotIn("cargo-machete", sc_names)

        _, steps_strict_cargo, _ = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["Cargo.toml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            no_cargo=False,
            strict=True,
            as_json=True,
            check_linters=False,
            python_exe="python3",
        )
        strict_notices = next(s for s in steps_strict_cargo if s.name == "check-notices")
        self.assertEqual(
            strict_notices.cmd,
            ("python3", "tools/check_notices.py", "--strict-metadata", "--json"),
        )

        _, steps_net_cargo, _ = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["Cargo.toml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            no_cargo=False,
            strict=True,
            allow_network=True,
            as_json=True,
            check_linters=False,
            python_exe="python3",
        )
        net_notices = next(s for s in steps_net_cargo if s.name == "check-notices")
        self.assertEqual(
            net_notices.cmd,
            (
                "python3",
                "tools/check_notices.py",
                "--strict-metadata",
                "--allow-network",
                "--json",
            ),
        )

        _, steps_net_no_cargo, _ = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["Cargo.toml"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            no_cargo=True,
            allow_network=True,
            check_linters=False,
            python_exe="python3",
        )
        net_no_cargo_notices = next(s for s in steps_net_no_cargo if s.name == "check-notices")
        self.assertEqual(
            net_no_cargo_notices.cmd,
            ("python3", "tools/check_notices.py", "--lockfile-only"),
        )

        _, steps_docs, _ = vp.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=["README.md"],
            run_all=False,
            include_x86=False,
            skip_tests=True,
            has_nextest=False,
            has_i686_target=False,
            no_cargo=True,
            check_linters=False,
            python_exe="python3",
        )
        self.assertNotIn("check-notices", [s.name for s in steps_docs])

    def test_map_regen_trigger_includes_workspace_graph(self) -> None:
        self.assertTrue(vp._needs_map_regen(["tools/workspace_graph.py"]))

    def test_append_test_steps_caps_core_threads_without_nextest(self) -> None:
        steps: list[vp.Step] = []
        vp._append_test_steps(
            steps,
            ["peerparty_base", "peerparty_core"],
            has_nextest=False,
            env={"PEERPARTY_HOOKS": "none"},
        )
        self.assertEqual([s.name for s in steps], ["tests-core", "tests"])
        self.assertEqual(
            steps[0].cmd,
            ("cargo", "test", "--locked", "-p", "peerparty_core", "--", "--test-threads", "6"),
        )
        self.assertEqual(
            steps[1].cmd,
            ("cargo", "test", "--locked", "-p", "peerparty_base"),
        )


if __name__ == "__main__":
    unittest.main()
