#!/usr/bin/env python3
"""Unit tests for tools/verify.py planning logic."""

from __future__ import annotations

import json
import pathlib
import sys
import tempfile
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
        self.assertEqual([s.name for s in steps], ["hygiene", "check-vendor-retour"])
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
                "check-vendor-retour",
                "rustfmt",
                "clippy-x64",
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
                "check-vendor-retour",
                "rustfmt",
                "rustfmt-fuzz",
                "check-notices",
                "clippy-x64",
                "doc-check",
                "clippy-app",
                "bin-check",
                "tests-core",
                "tests",
                "doctests",
            ],
        )
        by_name = {s.name: s for s in steps}
        self.assertEqual(by_name["doc-check"].env["RUSTDOCFLAGS"], "-D warnings")
        self.assertNotIn("peerparty", by_name["doc-check"].cmd)
        self.assertNotIn("peerparty_hook", by_name["doc-check"].cmd)
        self.assertNotIn("clippy-lib", by_name)
        self.assertIn("-D", by_name["clippy-app"].cmd)
        self.assertIn("dead_code", by_name["clippy-app"].cmd)
        self.assertEqual(by_name["tests"].cmd[:2], ("cargo", "test"))
        self.assertEqual(by_name["doctests"].cmd[:4], ("cargo", "test", "--doc", "--locked"))
        self.assertIn("peerparty_base", by_name["doctests"].cmd)
        self.assertIn("peerparty_protocol", by_name["doctests"].cmd)
        self.assertIn("peerparty_vk_proto", by_name["doctests"].cmd)

    def test_linux_all_plans_linux_clippy_bin_check_and_tests(self) -> None:
        with mock.patch("verify.plan.resolve_target_dir", return_value="target"):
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
        self.assertTrue(all("naga" in w for w in warnings), warnings)
        by_name = {s.name: s for s in steps}
        self.assertEqual(
            by_name["tests-core"].cmd,
            (
                "cargo",
                "nextest",
                "run",
                "--profile",
                "ci",
                "--test-threads",
                "6",
                "--locked",
                "-p",
                "peerparty_core",
            ),
        )
        self.assertNotIn("peerparty_core", by_name["tests"].cmd)
        self.assertNotIn("--test-threads", by_name["tests"].cmd)
        self.assertNotIn("peerparty_hook", by_name["tests"].cmd)
        self.assertIn("peerparty_vk_layer", by_name["tests"].cmd)
        self.assertEqual(by_name["bin-check"].cmd[-2:], ("-D", "warnings"))
        self.assertEqual(by_name["doctests"].cmd[:4], ("cargo", "test", "--doc", "--locked"))
        self.assertIn("peerparty_base", by_name["doctests"].cmd)
        self.assertEqual(
            by_name["vk-layer-build"].cmd,
            ("cargo", "build", "--locked", "-p", "peerparty_vk_layer"),
        )
        if by_name["vk-layer-build"].env.get("RUSTFLAGS") is not None:
            self.assertEqual(
                by_name["vk-layer-build"].env["RUSTFLAGS"],
                "-C link-arg=-fuse-ld=lld",
            )
        self.assertEqual(
            by_name["vk-layer-probe"].cmd,
            (
                "python3",
                "tests/linux_runtime_probe.py",
                "--vk-layer",
                "target/debug/libpeerparty_vk_layer.so",
            ),
        )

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
        self.assertEqual([s.name for s in steps], ["fix-fmt", "fix-fmt-fuzz", "fix-map"])
        fuzz_steps = verify.build_fix_steps("python", changed_files=["fuzz/fuzz_targets/a.rs"])
        self.assertEqual([s.name for s in fuzz_steps], ["fix-fmt", "fix-fmt-fuzz"])
        non_fuzz_steps = verify.build_fix_steps("python", changed_files=["README.md"])
        self.assertEqual([s.name for s in non_fuzz_steps], [])
        ws_steps = verify.build_fix_steps("python", changed_files=["Cargo.toml"])
        self.assertEqual([s.name for s in ws_steps], ["fix-fmt", "fix-map"])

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
            has_ruff=True,
            python_exe="python3",
        )
        self.assertEqual(
            [s.name for s in steps],
            [
                "hygiene",
                "tools-tests",
                "check-vendor-retour",
                "check-notices",
                "ruff",
                "ruff-format",
            ],
        )
        self.assertEqual(len([w for w in warnings if "naga" not in w]), 4)

        _, steps_no_linters, warnings_no_linters = verify.build_plan(
            self.graph,
            platform_name="linux",
            changed_files=None,
            run_all=True,
            include_x86=True,
            skip_tests=False,
            has_nextest=True,
            has_i686_target=True,
            no_cargo=True,
            check_linters=False,
            python_exe="python3",
        )
        self.assertEqual(
            [s.name for s in steps_no_linters],
            ["hygiene", "tools-tests", "check-vendor-retour", "check-notices"],
        )
        self.assertTrue(all("naga" in w for w in warnings_no_linters), warnings_no_linters)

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
                "check-vendor-retour",
                "rustfmt",
                "rustfmt-fuzz",
                "cargo-deny",
                "cargo-deny-fuzz",
                "check-notices",
                "cargo-machete",
            ],
        )
        self.assertTrue(all("naga" in w for w in warnings_present), warnings_present)
        by_name = {s.name: s for s in steps_present}
        self.assertEqual(
            by_name["cargo-deny"].cmd,
            (
                "cargo",
                "deny",
                "--log-level",
                "warn",
                "--manifest-path",
                "./Cargo.toml",
                "--locked",
                "check",
                "licenses",
                "bans",
                "sources",
                "advisories",
            ),
        )
        self.assertEqual(
            by_name["cargo-deny-fuzz"].cmd,
            (
                "cargo",
                "deny",
                "--log-level",
                "warn",
                "--manifest-path",
                "fuzz/Cargo.toml",
                "--config",
                "fuzz/deny.toml",
                "--locked",
                "check",
                "advisories",
                "bans",
                "licenses",
                "sources",
            ),
        )
        self.assertEqual(by_name["check-notices"].cmd, ("python3", "tools/check_notices.py"))
        self.assertEqual(
            by_name["check-vendor-retour"].cmd, ("python3", "tools/check_vendor_retour.py")
        )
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
            [
                "hygiene",
                "tools-tests",
                "check-vendor-retour",
                "rustfmt",
                "rustfmt-fuzz",
                "check-notices",
            ],
        )
        self.assertEqual(len([w for w in warnings_missing if "naga" not in w]), 2)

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
        self.assertEqual([s.name for s in steps_gated], ["hygiene", "check-vendor-retour"])
        self.assertEqual(warnings_gated, [])

    def test_doc_crates_linux_includes_hook_rt(self) -> None:
        self.assertIs(verify.DOC_CRATES_LINUX, wg.DOC_CRATES_LINUX)
        self.assertIs(verify.linux_doc_crates, wg.linux_doc_crates)
        assert isinstance(verify.DOC_CRATES_LINUX, (list, tuple, set, frozenset))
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
            by_name["tests-core"].cmd,
            (
                "cargo",
                "nextest",
                "run",
                "--profile",
                "ci",
                "--test-threads",
                "6",
                "--locked",
                "-p",
                "peerparty_core",
            ),
        )
        self.assertEqual(
            by_name["tests"].cmd[:6],
            ("cargo", "nextest", "run", "--profile", "ci", "--locked"),
        )
        self.assertNotIn("--test-threads", by_name["tests"].cmd)
        self.assertNotIn("peerparty_core", by_name["tests"].cmd)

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
            skip_tests=False,
            has_nextest=False,
            has_i686_target=False,
            skip_deny=True,
            skip_machete=True,
            as_json=True,
            python_exe="python3",
        )
        linux_by_name = {s.name: s for s in linux_steps}
        for name in ("clippy-linux", "doc-check", "bin-check", "vk-layer-build"):
            self.assertIn("--message-format=json", linux_by_name[name].cmd, name)
        self.assertEqual(
            linux_by_name["bin-check"].cmd[:4], ("cargo", "rustc", "--profile", "testexe")
        )
        self.assertEqual(by_name["bin-check"].cmd[:4], ("cargo", "rustc", "--profile", "testexe"))

    def test_build_plan_skips_crates_without_doc_code_blocks(self) -> None:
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
