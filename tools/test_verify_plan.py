#!/usr/bin/env python3
"""Unit tests for path-gated verification planning in tools/verify/plan.py."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import sys
import unittest
from unittest import mock

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import verify.diagnostics as vd  # noqa: E402
import verify.plan as vp  # noqa: E402
import verify.runner as vr  # noqa: E402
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
        self.assertNotIn("check-vendor-retour", names)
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
        self.assertEqual(mypy_step.cmd, ("/opt/mypy-venv/bin/mypy", "tools"))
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
        self.assertEqual(mypy_step.cmd, ("mypy", "tools"))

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
            ["fix-fmt", "fix-ruff-check", "fix-ruff-fmt", "fix-map"],
        )
        by_name = {s.name: s for s in steps_with_ruff}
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
        self.assertEqual([s.name for s in steps_without_ruff], ["fix-fmt", "fix-map"])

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


class LinterDiagnosticsTests(unittest.TestCase):
    def test_parse_ruff_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        item = {
            "code": "F401",
            "filename": str(root / "tools" / "demo.py"),
            "location": {"row": 5, "column": 8},
            "message": "`os` imported but unused",
            "fix": {"message": "Remove unused import: `os`"},
        }
        syntax_item = {
            "code": None,
            "filename": "tools/bad.py",
            "location": {"row": 1, "column": 1},
            "message": "SyntaxError: invalid syntax",
            "fix": None,
        }
        raw = json.dumps([item, item, syntax_item])
        diags = vd.parse_ruff_diagnostics(raw, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": "tools/demo.py",
                "line": 5,
                "code": "F401",
                "message": "`os` imported but unused",
                "suggestion": "Remove unused import: `os`",
            },
        )
        self.assertEqual(diags[1]["code"], "")
        self.assertEqual(diags[1]["suggestion"], "")

    def test_parse_typos_diagnostics(self) -> None:
        sample = "t" + "eh"
        raw = "\n".join(
            [
                json.dumps(
                    {
                        "type": "typo",
                        "path": "./docs/guide.md",
                        "line_num": 12,
                        "typo": sample,
                        "corrections": ["the"],
                    }
                ),
                json.dumps(
                    {
                        "type": "typo",
                        "path": "README.md",
                        "line_num": 3,
                        "typo": "fo",
                        "corrections": ["for", "of"],
                    }
                ),
                json.dumps({"type": "other", "path": "README.md", "line_num": 1}),
            ]
        )
        diags = vd.parse_typos_diagnostics(raw)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": "docs/guide.md",
                "line": 12,
                "code": "typo",
                "message": f"`{sample}` should be `the`",
                "suggestion": "the",
            },
        )
        self.assertEqual(diags[1]["suggestion"], "for, of")

    def test_parse_shellcheck_diagnostics(self) -> None:
        raw = json.dumps(
            [
                {
                    "file": ".githooks/pre-push",
                    "line": 15,
                    "code": 2086,
                    "message": "Double quote to prevent globbing and word splitting.",
                    "fix": {"replacements": [{"replacement": '"$var"'}]},
                },
                {
                    "file": ".githooks/pre-push",
                    "line": 22,
                    "code": 2034,
                    "message": "foo appears unused.",
                    "fix": None,
                },
            ]
        )
        diags = vd.parse_shellcheck_diagnostics(raw)
        self.assertEqual(len(diags), 2)
        self.assertEqual(diags[0]["code"], "SC2086")
        self.assertEqual(diags[0]["suggestion"], '"$var"')
        self.assertEqual(diags[1]["code"], "SC2034")
        self.assertEqual(diags[1]["suggestion"], "")

    def test_parse_actionlint_diagnostics(self) -> None:
        self.assertEqual(vd.parse_actionlint_diagnostics("null"), [])
        self.assertEqual(vd.parse_actionlint_diagnostics(""), [])
        raw = json.dumps(
            [
                {
                    "message": "shellcheck reported issue in this script",
                    "filepath": ".github/workflows/ci.yml",
                    "line": 42,
                    "kind": "shellcheck",
                },
                {
                    "message": "unexpected key",
                    "filepath": ".github/workflows/ci.yml",
                    "line": 7,
                    "kind": "",
                },
            ]
        )
        diags = vd.parse_actionlint_diagnostics(raw)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": ".github/workflows/ci.yml",
                "line": 42,
                "code": "shellcheck",
                "message": "shellcheck reported issue in this script",
                "suggestion": "",
            },
        )
        self.assertEqual(diags[1]["code"], "actionlint")

    def test_parse_cargo_deny_diagnostics(self) -> None:
        err_line = json.dumps(
            {
                "type": "diagnostic",
                "fields": {
                    "severity": "error",
                    "code": "B0001",
                    "message": "found 1 duplicate entry",
                    "filename": "Cargo.lock",
                    "labels": [{"line": 99, "message": "duplicate crate"}],
                    "notes": ["upgrade crate to unify versions"],
                },
            }
        )
        warn_line = json.dumps(
            {
                "type": "diagnostic",
                "fields": {
                    "severity": "warning",
                    "code": "L0002",
                    "message": "unused allow rule",
                },
            }
        )
        summary_line = json.dumps({"type": "summary", "fields": {"errors": 1}})
        raw = f"{err_line}\n{err_line}\n{summary_line}\n"
        diags = vd.parse_cargo_deny_diagnostics(raw)
        self.assertEqual(len(diags), 1)
        self.assertEqual(
            diags[0],
            {
                "file": "Cargo.lock",
                "line": 99,
                "code": "B0001",
                "message": "found 1 duplicate entry",
                "suggestion": "upgrade crate to unify versions",
            },
        )
        self.assertTrue(vd._has_cargo_deny_error_diagnostic(raw))
        self.assertFalse(vd._has_cargo_deny_error_diagnostic(warn_line))

    def test_parse_cargo_machete_diagnostics(self) -> None:
        raw = (
            "cargo-machete found the following unused dependencies in this directory:\n"
            "peerparty_core -- ./crates/core/core/Cargo.toml:\n"
            "\tserde_json\n"
            "\trand\n"
            "\n"
            "peerparty_base -- ./crates/core/base/Cargo.toml:\n"
            "\tthiserror\n"
            "\n"
            "If you believe cargo-machete has made a mistake, please ignore it.\n"
        )
        diags = vd.parse_cargo_machete_diagnostics(raw)
        self.assertEqual(len(diags), 3)
        self.assertEqual(diags[0]["file"], "crates/core/core/Cargo.toml")
        self.assertIsNone(diags[0]["line"])
        self.assertEqual(diags[0]["code"], "unused-dependency")
        self.assertIn("serde_json", str(diags[0]["message"]))
        self.assertEqual(diags[2]["file"], "crates/core/base/Cargo.toml")
        self.assertIn("thiserror", str(diags[2]["message"]))

    def test_run_steps_dispatches_linter_diagnostics_and_warning_tail(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        ruff_payload = json.dumps(
            [
                {
                    "code": "F401",
                    "filename": "tools/a.py",
                    "location": {"row": 1, "column": 1},
                    "message": "unused import",
                    "fix": {"message": "Remove import"},
                }
            ]
        )
        deny_warn = json.dumps(
            {
                "type": "diagnostic",
                "fields": {"severity": "warning", "code": "L0002", "message": "warn only"},
            }
        )
        steps = [
            vp.Step(
                "ruff",
                (sys.executable, "-c", f"import sys; print({ruff_payload!r}); sys.exit(1)"),
            ),
            vp.Step(
                "cargo-deny",
                (
                    sys.executable,
                    "-c",
                    f"import sys; print({deny_warn!r}); print('fatal config error'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "typos",
                (sys.executable, "-c", "import sys; print('not json failure'); sys.exit(2)"),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        by_name = {s["name"]: s for s in data["steps"]}
        self.assertEqual(by_name["ruff"]["tail"], "")
        self.assertEqual(len(by_name["ruff"]["diagnostics"]), 1)
        self.assertEqual(len(by_name["cargo-deny"]["diagnostics"]), 1)
        self.assertIn("fatal config error", by_name["cargo-deny"]["tail"])
        self.assertNotIn("diagnostics", by_name["typos"])
        self.assertIn("not json failure", by_name["typos"]["tail"])

    def test_parse_mypy_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        raw = (
            f"{root / 'tools' / 'demo.py'}:12: error: Incompatible return value type "
            "[return-value]\n"
            "tools/other.py:5:8: note: Revealed type is 'builtins.int'\n"
            "Found 1 error in 1 file (checked 10 source files)\n"
        )
        diags = vd.parse_mypy_diagnostics(raw, root=root)
        self.assertEqual(len(diags), 1)
        self.assertEqual(
            diags[0],
            {
                "file": "tools/demo.py",
                "line": 12,
                "code": "return-value",
                "message": "Incompatible return value type",
                "suggestion": "",
            },
        )

    def test_parse_ruff_format_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        raw = (
            f"Would reformat: {root / 'tools' / 'a.py'}\n"
            "Would reformat: tests/b.py\n"
            "2 files would be reformatted, 10 files already formatted\n"
        )
        diags = vd.parse_ruff_format_diagnostics(raw, root=root)
        self.assertEqual(
            diags,
            [
                {
                    "file": "tools/a.py",
                    "line": None,
                    "code": "format",
                    "message": "Would reformat: tools/a.py",
                    "suggestion": "Run: ruff format tools tests",
                },
                {
                    "file": "tests/b.py",
                    "line": None,
                    "code": "format",
                    "message": "Would reformat: tests/b.py",
                    "suggestion": "Run: ruff format tools tests",
                },
            ],
        )

    def test_run_steps_dispatches_mypy_and_ruff_format_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            vp.Step(
                "mypy",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('tools/a.py:3: error: bad type [assignment]'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "ruff-format",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('Would reformat: tools/b.py'); sys.exit(1)",
                ),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        by_name = {s["name"]: s for s in data["steps"]}
        self.assertEqual(len(by_name["mypy"]["diagnostics"]), 1)
        self.assertEqual(by_name["mypy"]["diagnostics"][0]["code"], "assignment")
        self.assertEqual(len(by_name["ruff-format"]["diagnostics"]), 1)
        self.assertEqual(by_name["ruff-format"]["diagnostics"][0]["file"], "tools/b.py")

    def test_parse_rustfmt_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        raw = (
            f"Diff in {root / 'crates' / 'core' / 'base' / 'src' / 'lib.rs'} at line 42:\n"
            "-let x=1;\n"
            "+let x = 1;\n"
            "Diff in fuzz/fuzz_targets/decode.rs:7:\n"
        )
        diags = vd.parse_rustfmt_diagnostics(raw, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(diags[0]["file"], "crates/core/base/src/lib.rs")
        self.assertEqual(diags[0]["line"], 42)
        self.assertEqual(diags[0]["code"], "format")
        self.assertEqual(diags[0]["suggestion"], "Run: cargo fmt --all")
        self.assertEqual(diags[1]["file"], "fuzz/fuzz_targets/decode.rs")
        self.assertEqual(diags[1]["line"], 7)

        fuzz_diags = vd.parse_rustfmt_diagnostics(
            "Diff in fuzz/fuzz_targets/decode.rs at line 3:\n", is_fuzz=True
        )
        self.assertEqual(
            fuzz_diags[0]["suggestion"], "Run: cargo fmt --manifest-path fuzz/Cargo.toml"
        )

    def test_parse_notices_and_vendor_retour_diagnostics(self) -> None:
        notices_raw = (
            "THIRD-PARTY-NOTICES.md: header declares 10 crates but 9 crate bullets were found\n"
            "THIRD-PARTY-NOTICES.md: crate 'foo 1.0.0' is not present in Cargo.lock\n"
            "THIRD-PARTY-NOTICES.md: direct runtime dependency 'bar' is missing from notices\n"
        )
        ndiags = vd.parse_notices_diagnostics(notices_raw)
        self.assertEqual(len(ndiags), 3)
        self.assertEqual(
            [d["code"] for d in ndiags],
            ["count-mismatch", "stale-notice", "missing-notice"],
        )
        self.assertEqual(ndiags[0]["file"], "THIRD-PARTY-NOTICES.md")

        retour_raw = (
            "vendor/retour/src/error.rs: SHA-256 mismatch (expected aaa, actual bbb)\n"
            "vendor/retour/PATCHES.md: missing documentation entry for `src/error.rs`\n"
        )
        vdiags = vd.parse_vendor_retour_diagnostics(retour_raw)
        self.assertEqual(len(vdiags), 2)
        self.assertEqual(vdiags[0]["file"], "vendor/retour/src/error.rs")
        self.assertEqual(vdiags[0]["code"], "sha256-mismatch")
        self.assertEqual(vdiags[1]["file"], "vendor/retour/PATCHES.md")
        self.assertEqual(vdiags[1]["code"], "missing-file")

    def test_run_steps_dispatches_rustfmt_notices_vendor_retour_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            vp.Step(
                "rustfmt",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('Diff in crates/core/base/src/lib.rs at line 5:'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "rustfmt-fuzz",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('Diff in fuzz/fuzz_targets/a.rs at line 2:'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "check-notices",
                (
                    sys.executable,
                    "-c",
                    "import sys; print(\"THIRD-PARTY-NOTICES.md: direct runtime dependency 'x' is missing from notices\"); sys.exit(1)",
                ),
            ),
            vp.Step(
                "check-vendor-retour",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('vendor/retour/src/util.rs: SHA-256 mismatch (expected a, actual b)'); sys.exit(1)",
                ),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        by_name = {s["name"]: s for s in data["steps"]}
        self.assertEqual(by_name["rustfmt"]["tail"], "")
        self.assertEqual(by_name["rustfmt"]["diagnostics"][0]["line"], 5)
        self.assertEqual(
            by_name["rustfmt-fuzz"]["diagnostics"][0]["suggestion"],
            "Run: cargo fmt --manifest-path fuzz/Cargo.toml",
        )
        self.assertEqual(by_name["check-notices"]["tail"], "")
        self.assertEqual(by_name["check-notices"]["diagnostics"][0]["code"], "missing-notice")
        self.assertEqual(by_name["check-vendor-retour"]["tail"], "")
        self.assertEqual(
            by_name["check-vendor-retour"]["diagnostics"][0]["code"], "sha256-mismatch"
        )

    def test_parse_test_diagnostics_nextest_and_cargo_test(self) -> None:
        from verify import diagnostics as vd

        nextest_out = (
            "    FAIL [   0.012s] (1/2) peerparty_base foo::bar\n"
            "--- STDERR: peerparty_base foo::bar ---\n"
            "thread 'foo::bar' panicked at crates/core/base/src/foo.rs:42:9:\n"
            "assertion failed: x == y\n"
            "    TIMEOUT [  60.000s] (2/2) peerparty_core baz::qux\n"
        )
        ndiags = vd.parse_test_diagnostics(nextest_out)
        self.assertEqual(len(ndiags), 2)
        self.assertEqual(ndiags[0]["code"], "fail")
        self.assertEqual(ndiags[0]["file"], "crates/core/base/src/foo.rs")
        self.assertEqual(ndiags[0]["line"], 42)
        self.assertIn("assertion failed: x == y", str(ndiags[0]["message"]))
        self.assertEqual(ndiags[0]["suggestion"], "Re-run: cargo nextest run foo::bar")
        self.assertEqual(ndiags[1]["code"], "timeout")
        self.assertEqual(ndiags[1]["file"], "")
        self.assertIsNone(ndiags[1]["line"])

        cargo_test_out = (
            "running 2 tests\n"
            "test alpha::ok ... ok\n"
            "test beta::boom ... FAILED\n"
            "\n"
            "failures:\n"
            "\n"
            "---- beta::boom stdout ----\n"
            "thread 'beta::boom' panicked at 'boom detail', crates/core/base/src/beta.rs:17:5\n"
            "\n"
            "failures:\n"
            "    beta::boom\n"
        )
        cdiags = vd.parse_test_diagnostics(cargo_test_out)
        self.assertEqual(len(cdiags), 1)
        self.assertEqual(cdiags[0]["code"], "test-failed")
        self.assertEqual(cdiags[0]["file"], "crates/core/base/src/beta.rs")
        self.assertEqual(cdiags[0]["line"], 17)
        self.assertIn("boom detail", str(cdiags[0]["message"]))
        self.assertEqual(cdiags[0]["suggestion"], "Re-run: cargo test -- beta::boom")

    def test_run_steps_dispatches_test_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            vp.Step(
                "tests",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('test gamma::bad ... FAILED'); sys.exit(1)",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        step = data["steps"][0]
        self.assertEqual(step["tail"], "")
        self.assertEqual(step["diagnostics"][0]["code"], "test-failed")
        self.assertIn("gamma::bad", step["diagnostics"][0]["message"])


if __name__ == "__main__":
    unittest.main()
