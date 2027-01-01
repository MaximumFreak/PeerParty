"""Unit tests for tools/workspace_graph.py synthetic workspaces and CI/sanitizer/miri plans."""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import sys
import tempfile
import textwrap
import unittest
from unittest import mock

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402


class SyntheticWorkspaceTests(unittest.TestCase):
    def _make_workspace(self, tmp: pathlib.Path) -> pathlib.Path:
        (tmp / "Cargo.toml").write_text(
            textwrap.dedent(
                """\
                [workspace]
                members = [
                  "app",
                  "rt",
                  "hook",
                  "hook_video",
                  "base",
                  "new_proto",
                  "dev_only_helper",
                  "vk_layer",
                ]

                [workspace.dependencies]
                peerparty_base = { path = "base" }
                """
            ),
            encoding="utf-8",
        )
        (tmp / "Cargo.lock").write_text("# lock\n", encoding="utf-8")
        (tmp / "rust-toolchain.toml").write_text(
            '[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8"
        )
        (tmp / ".cargo").mkdir()
        (tmp / ".cargo/config.toml").write_text("[build]\n", encoding="utf-8")
        (tmp / "vendor/dep").mkdir(parents=True)
        (tmp / "vendor/dep/lib.rs").write_text("// vendor\n", encoding="utf-8")

        manifests = {
            "app": """\
                [package]
                name = "peerparty"
                [dependencies]
                peerparty_rt = { path = "../rt" }
                """,
            "rt": """\
                [package]
                name = "peerparty_rt"
                [dependencies]
                peerparty_base = { workspace = true }
                """,
            "hook": """\
                [package]
                name = "peerparty_hook"
                [dependencies]
                peerparty_hook_video = { path = "../hook_video" }
                [dev-dependencies]
                peerparty_dev_only = { path = "../dev_only_helper" }
                """,
            "hook_video": """\
                [package]
                name = "peerparty_hook_video"
                [target.'cfg(windows)'.dependencies]
                peerparty_new_proto = { path = "../new_proto" }
                """,
            "base": """\
                [package]
                name = "peerparty_base"
                [dependencies]
                """,
            "new_proto": """\
                [package]
                name = "peerparty_new_proto"
                [dependencies]
                peerparty_base = { workspace = true }
                """,
            "dev_only_helper": """\
                [package]
                name = "peerparty_dev_only"
                [dependencies]
                """,
            "vk_layer": """\
                [package]
                name = "peerparty_vk_layer"
                [dependencies]
                peerparty_new_proto = { path = "../new_proto" }
                """,
        }
        for member, content in manifests.items():
            mdir = tmp / member
            (mdir / "src").mkdir(parents=True)
            (mdir / "Cargo.toml").write_text(textwrap.dedent(content), encoding="utf-8")
            (mdir / "src/lib.rs").write_text(f"// {member}\n", encoding="utf-8")
        return tmp

    def test_transitive_closure_and_hash_invariance(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = self._make_workspace(pathlib.Path(td))
            for fb in (False, True):
                g = wg.load_workspace(root, force_fallback=fb)
                self.assertEqual(g.hook_closure, ("base", "hook", "hook_video", "new_proto"))
                self.assertEqual(g.vk_layer_closure, ("base", "new_proto", "vk_layer"))
                self.assertIn("peerparty_new_proto", g.pkgs_for(g.linux_test_members))
                self.assertIn("peerparty_rt", g.pkgs_for(g.linux_test_members))
                self.assertNotIn("peerparty_hook", g.pkgs_for(g.linux_test_members))

            g = wg.load_workspace(root)
            h_before, _ = wg.compute_hook_hash(g)

            (root / "app/src/lib.rs").write_text("// changed app\n", encoding="utf-8")
            (root / "vk_layer/src/lib.rs").write_text("// changed vk_layer\n", encoding="utf-8")
            h_after_unrelated, _ = wg.compute_hook_hash(g)
            self.assertEqual(h_before, h_after_unrelated)

            (root / "new_proto/src/lib.rs").write_text("// changed new_proto\n", encoding="utf-8")
            h_after_proto, _ = wg.compute_hook_hash(g)
            self.assertNotEqual(h_before, h_after_proto)

            plan = wg.compute_ci_plan(
                g,
                event_name="pull_request",
                changed_files=["new_proto/src/lib.rs"],
                pr_labels=set(),
            )
            self.assertFalse(plan["run_all"])
            self.assertEqual(plan["core_pkgs"], ["peerparty_new_proto"])
            self.assertEqual(plan["hook_pkgs"], ["peerparty_hook", "peerparty_hook_video"])
            self.assertEqual(
                plan["hook_x86_pkgs"],
                ["peerparty_hook", "peerparty_hook_video", "peerparty_new_proto"],
            )
            self.assertEqual(plan["linux_pkgs"], ["peerparty_vk_layer"])
            self.assertTrue(plan["linux_ci"])

    def test_toml_fallback_resets_section_on_array_of_tables(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                textwrap.dedent(
                    """\
                    [workspace]
                    members = ["app", "dep"]
                    """
                ),
                encoding="utf-8",
            )
            for member, content in (
                (
                    "app",
                    """\
                    [package]
                    name = "peerparty_app"
                    [[bin]]
                    name = "clobber_bin"
                    path = "src/bin/extra.rs"
                    [dependencies.peerparty_dep]
                    path = "../dep"
                    [[test]]
                    name = "clobber_test"
                    path = "tests/extra.rs"
                    """,
                ),
                (
                    "dep",
                    """\
                    [package]
                    name = "peerparty_dep"
                    """,
                ),
            ):
                mdir = root / member
                (mdir / "src").mkdir(parents=True)
                (mdir / "Cargo.toml").write_text(textwrap.dedent(content), encoding="utf-8")
                (mdir / "src/lib.rs").write_text("// ok\n", encoding="utf-8")

            g_std = wg.load_workspace(root, force_fallback=False)
            g_fb = wg.load_workspace(root, force_fallback=True)
            self.assertEqual(g_fb.pkg_name, g_std.pkg_name)
            self.assertEqual(g_fb.pkg_name["app"], "peerparty_app")
            self.assertEqual(g_fb.deps, g_std.deps)
            self.assertEqual(g_fb.deps["app"], frozenset({"dep"}))

    def test_toml_fallback_members_quoted_bracket_and_comment(self) -> None:
        from workspace_graph.toml_fallback import _fallback_parse_manifest

        parsed = _fallback_parse_manifest(
            textwrap.dedent(
                """\
                [workspace]
                members = [
                    "crates/a]b", # inline comment with ]
                    "crates/c#d",
                ] # trailing comment
                """
            )
        )
        ws = parsed.get("workspace")
        assert isinstance(ws, dict)
        self.assertEqual(ws.get("members"), ["crates/a]b", "crates/c#d"])

    def test_toml_fallback_edge_cases_and_crlf_invariance(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                textwrap.dedent(
                    """\
                    [workspace]
                    members = ["hook", "base", "sub_ws", "dotted_dep", "escaped_tgt"]

                    [workspace.dependencies.peerparty_sub_ws]
                    path = "sub_ws"

                    [workspace.dependencies]
                    peerparty_base.path = "base"
                    """
                ),
                encoding="utf-8",
            )
            manifests = {
                "hook": """\
                    [package]
                    name = "peerparty_hook"
                    [dependencies]
                    peerparty_sub_ws.workspace = true
                    peerparty_dotted.path = "../dotted_dep"
                    [target."cfg(target_os = \\"windows\\")".dependencies]
                    peerparty_escaped = { path = "../escaped_tgt" }
                    """,
                "base": """\
                    [package]
                    name = "peerparty_base"
                    """,
                "sub_ws": """\
                    [package]
                    name = "peerparty_sub_ws"
                    [dependencies]
                    peerparty_base = { workspace = true }
                    """,
                "dotted_dep": """\
                    [package]
                    name = "peerparty_dotted"
                    """,
                "escaped_tgt": """\
                    [package]
                    name = "peerparty_escaped"
                    """,
            }
            for member, content in manifests.items():
                mdir = root / member
                (mdir / "src").mkdir(parents=True)
                (mdir / "Cargo.toml").write_text(textwrap.dedent(content), encoding="utf-8")
                (mdir / "src/lib.rs").write_bytes(f"// {member}\n".encode())

            g_std = wg.load_workspace(root, force_fallback=False)
            g_fb = wg.load_workspace(root, force_fallback=True)
            expected = ("base", "dotted_dep", "escaped_tgt", "hook", "sub_ws")
            self.assertEqual(g_std.hook_closure, expected)
            self.assertEqual(g_fb.hook_closure, expected)
            self.assertEqual(g_std.deps, g_fb.deps)

            h_lf, _ = wg.compute_hook_hash(g_std)
            (root / "base/src/lib.rs").write_bytes(b"// base\r\n")
            h_crlf, _ = wg.compute_hook_hash(g_std)
            self.assertEqual(h_lf, h_crlf)

            p_vendor = wg.compute_ci_plan(
                g_std,
                event_name="pull_request",
                changed_files=["vendor/retour/src/lib.rs"],
                pr_labels=set(),
            )
            self.assertTrue(p_vendor["run_all"])
            p_build_support = wg.compute_ci_plan(
                g_std,
                event_name="pull_request",
                changed_files=["crates/app/app/build_support/hooks.rs"],
                pr_labels=set(),
            )
            self.assertTrue(p_build_support["run_all"])
            self.assertTrue(p_build_support["win_full_build"])
            self.assertTrue(p_build_support["linux_full_build"])
            p_nightly = wg.compute_ci_plan(
                g_std,
                event_name="pull_request",
                changed_files=[".github/workflows/nightly.yml"],
                pr_labels=set(),
            )
            self.assertFalse(p_nightly["run_all"])
            self.assertFalse(p_nightly["test_core"])
            self.assertFalse(p_nightly["test_hook"])
            self.assertFalse(p_nightly["linux_ci"])

            for rel in (".github/workflows/fuzz.yml", "fuzz/fuzz_targets/core_wire.rs"):
                p_fuzz = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertFalse(p_fuzz["run_all"], rel)
                self.assertFalse(p_fuzz["test_core"], rel)
                self.assertFalse(p_fuzz["test_hook"], rel)
                self.assertFalse(p_fuzz["linux_ci"], rel)

            for rel in ("clippy.toml", ".config/nextest.toml"):
                p_cfg = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertTrue(p_cfg["run_all"], rel)

            for rel in ("deny.toml", "rustfmt.toml"):
                p_non_build = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertFalse(p_non_build["run_all"], rel)
                self.assertFalse(p_non_build["test_core"], rel)
                self.assertFalse(p_non_build["test_hook"], rel)
                self.assertFalse(p_non_build["linux_ci"], rel)

            for rel in (
                "tools/new_sdk.py",
                "tools/test_schemas.py",
                "tools/hygiene/common.py",
                "tools/hygiene_check.py",
            ):
                p_tool = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertFalse(p_tool["run_all"], rel)
                self.assertFalse(p_tool["test_core"], rel)
                self.assertFalse(p_tool["test_hook"], rel)
                self.assertFalse(p_tool["linux_ci"], rel)
                self.assertTrue(p_tool["run_tools_tests"], rel)
                self.assertFalse(p_tool["run_fmt"], rel)
                self.assertFalse(p_tool["run_deny"], rel)

            for rel in (
                "tools/workspace_graph/arch_map.py",
                "tools/workspace_graph/cycles.py",
            ):
                p_full_tool = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertTrue(p_full_tool["run_all"], rel)

            p_dll = wg.compute_ci_plan(
                g_std,
                event_name="pull_request",
                changed_files=["tools/dll-search-check.ps1"],
                pr_labels=set(),
            )
            self.assertFalse(p_dll["run_all"])
            self.assertTrue(p_dll["win_full_build"])
            self.assertFalse(p_dll["linux_full_build"])

            for rel in (
                "tools/workspace_graph.py",
                "tools/workspace_graph/__init__.py",
                "tools/workspace_graph/ci_plan.py",
                "tools/workspace_graph/cli.py",
                "tools/workspace_graph/graph.py",
                "tools/workspace_graph/toml_fallback.py",
            ):
                p_ci_tool = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertTrue(p_ci_tool["run_all"], rel)
                self.assertTrue(p_ci_tool["run_fmt"], rel)
                self.assertTrue(p_ci_tool["run_deny"], rel)
                self.assertTrue(p_ci_tool["run_tools_tests"], rel)

            for rel in (
                ".editorconfig",
                ".gitattributes",
                ".typos.toml",
                "justfile",
                ".githooks/pre-commit",
            ):
                p_nc = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertFalse(p_nc["run_all"], rel)
                self.assertFalse(p_nc["test_core"], rel)
                self.assertFalse(p_nc["run_fmt"], rel)
                self.assertFalse(p_nc["run_fmt_fuzz"], rel)
                self.assertFalse(p_nc["run_deny"], rel)
                self.assertFalse(p_nc["run_machete"], rel)
                self.assertFalse(p_nc["run_tools_tests"], rel)

            g_live = wg.load_workspace()
            p_app_test = wg.compute_ci_plan(
                g_live,
                event_name="pull_request",
                changed_files=["crates/app/ui_kit/tests/smoke.rs"],
                pr_labels=set(),
            )
            assert isinstance(p_app_test["app_pkgs"], list)
            self.assertNotIn("peerparty_rt", p_app_test["app_pkgs"])
            self.assertTrue(p_app_test["run_fmt"])
            self.assertTrue(p_app_test["run_machete"])
            self.assertFalse(p_app_test["run_deny"])
            self.assertFalse(p_app_test["run_tools_tests"])

            p_app_src = wg.compute_ci_plan(
                g_live,
                event_name="pull_request",
                changed_files=["crates/app/ui_kit/src/lib.rs"],
                pr_labels=set(),
            )
            assert isinstance(p_app_src["app_pkgs"], list)
            assert isinstance(p_app_src["linux_app_pkgs"], list)
            assert isinstance(p_app_src["linux_hook_pkgs"], list)
            self.assertIn("peerparty_rt", p_app_src["app_pkgs"])
            self.assertEqual(
                p_app_src["linux_app_pkgs"] + p_app_src["linux_hook_pkgs"],
                p_app_src["linux_pkgs"],
            )
            self.assertTrue(p_app_src["linux_app_pkgs"])
            self.assertEqual(p_app_src["linux_hook_pkgs"], [])

            p_hook_only = wg.compute_ci_plan(
                g_live,
                event_name="pull_request",
                changed_files=["crates/hooks/hook_photon/src/lib.rs"],
                pr_labels=set(),
            )
            self.assertEqual(p_hook_only["linux_app_pkgs"], [])
            self.assertEqual(p_hook_only["linux_hook_pkgs"], ["peerparty_hook_photon"])
            self.assertEqual(p_hook_only["linux_pkgs"], ["peerparty_hook_photon"])

            p_fuzz_only = wg.compute_ci_plan(
                g_live,
                event_name="pull_request",
                changed_files=["fuzz/fuzz_targets/core_wire.rs"],
                pr_labels=set(),
            )
            self.assertTrue(p_fuzz_only["run_fmt_fuzz"])
            self.assertFalse(p_fuzz_only["run_deny"])
            self.assertFalse(p_fuzz_only["run_tools_tests"])

    def test_check_tier_direction_live_and_violations(self) -> None:
        g_live = wg.load_workspace()
        self.assertEqual(wg.check_tier_direction(g_live), [])

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                textwrap.dedent(
                    """\
                    [workspace]
                    members = [
                      "crates/core/base",
                      "crates/app/input",
                      "crates/hooks/hook_input",
                      "crates/hooks/hook_demo",
                      "crates/app/app",
                    ]
                    """
                ),
                encoding="utf-8",
            )
            manifests = {
                "crates/core/base": '[package]\nname = "peerparty_base"\n[dependencies]\npeerparty = { path = "../../app/app" }\n',
                "crates/app/input": '[package]\nname = "peerparty_input"\n[dependencies]\npeerparty_hook_demo = { path = "../../hooks/hook_demo" }\n',
                "crates/hooks/hook_input": '[package]\nname = "peerparty_hook_input"\n[dependencies]\npeerparty_hook_demo = { path = "../hook_demo" }\n',
                "crates/hooks/hook_demo": '[package]\nname = "peerparty_hook_demo"\n[dependencies]\n',
                "crates/app/app": '[package]\nname = "peerparty"\n[dependencies]\n',
            }
            for member, content in manifests.items():
                mdir = root / member
                (mdir / "src").mkdir(parents=True)
                (mdir / "Cargo.toml").write_text(content, encoding="utf-8")
                (mdir / "src/lib.rs").write_text("// ok\n", encoding="utf-8")
            g_bad = wg.load_workspace(root)
            errs = wg.check_tier_direction(g_bad)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(
                any("crates/core/base" in e and "crates/app/app" in e for e in errs), errs
            )
            self.assertTrue(
                any("crates/app/input" in e and "crates/hooks/hook_demo" in e for e in errs), errs
            )
            self.assertTrue(
                any("crates/hooks/hook_input" in e and "crates/hooks/hook_demo" in e for e in errs),
                errs,
            )


class SanitizerAndMiriPlanTests(unittest.TestCase):
    def setUp(self) -> None:
        self.graph = wg.load_workspace()

    def test_sanitizer_plan_scoped_and_full(self) -> None:
        plan_docs = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["README.md"],
        )
        self.assertFalse(plan_docs["sanitizers"])
        self.assertEqual(plan_docs["sanitizer_core_pkgs"], [])
        self.assertFalse(plan_docs["sanitizer_hook_rt"])
        self.assertFalse(plan_docs["coverage"])

        plan_proto = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/core/vk_proto/src/lib.rs"],
        )
        self.assertTrue(plan_proto["sanitizers"])
        assert isinstance(plan_proto["sanitizer_core_pkgs"], list)
        self.assertIn("peerparty_vk_proto", plan_proto["sanitizer_core_pkgs"])
        self.assertTrue(plan_proto["coverage"])

        plan_hook_rt = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_rt/src/lib.rs"],
        )
        self.assertTrue(plan_hook_rt["sanitizers"])
        self.assertTrue(plan_hook_rt["sanitizer_hook_rt"])
        self.assertTrue(plan_hook_rt["coverage"])

        plan_hook_unlabeled = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_video/src/lib.rs"],
        )
        self.assertFalse(plan_hook_unlabeled["sanitizers"])
        self.assertFalse(plan_hook_unlabeled["coverage"])

        plan_hook_labeled = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_video/src/lib.rs"],
            pr_labels={"coverage"},
        )
        self.assertTrue(plan_hook_labeled["coverage"])

        plan_win_hook_push = wg.compute_sanitizer_plan(
            self.graph,
            event_name="push",
            changed_files=["crates/hooks/hook_video/src/lib.rs"],
        )
        self.assertFalse(plan_win_hook_push["sanitizers"])
        self.assertFalse(plan_win_hook_push["coverage"])

        plan_linux_hook_push = wg.compute_sanitizer_plan(
            self.graph,
            event_name="push",
            changed_files=["crates/hooks/hook_photon/src/lib.rs"],
        )
        self.assertFalse(plan_linux_hook_push["sanitizers"])
        self.assertTrue(plan_linux_hook_push["coverage"])

        plan_full = wg.compute_sanitizer_plan(
            self.graph,
            event_name="push",
            changed_files=None,
        )
        self.assertTrue(plan_full["sanitizers"])
        self.assertEqual(
            plan_full["sanitizer_core_pkgs"],
            ["peerparty_base", "peerparty_protocol", "peerparty_vk_proto", "peerparty_core"],
        )
        self.assertTrue(plan_full["sanitizer_hook_rt"])
        self.assertTrue(plan_full["coverage"])

        self.assertEqual(
            wg.sanitizer_cov_app_pkgs(self.graph),
            [
                "peerparty_companion",
                "peerparty_display",
                "peerparty_gfx",
                "peerparty_input",
                "peerparty_layout",
                "peerparty_overlay",
                "peerparty_perf",
                "peerparty_rt",
                "peerparty_scan",
                "peerparty_shell_ui",
                "peerparty_steamos",
                "peerparty_sys",
                "peerparty_ui_kit",
            ],
        )

        import workspace_graph.ci_plan as ci_plan

        with mock.patch.object(
            ci_plan,
            "SANITIZER_COV_APP_PREFIXES",
            (*ci_plan.SANITIZER_COV_APP_PREFIXES, "crates/app/ghost/"),
        ):
            with self.assertRaises(ValueError) as ctx:
                wg.sanitizer_cov_app_pkgs(self.graph)
            self.assertIn("crates/app/ghost", str(ctx.exception))

        self.assertEqual(
            wg.sanitizer_core_pkgs(self.graph),
            ["peerparty_base", "peerparty_protocol", "peerparty_vk_proto", "peerparty_core"],
        )
        with mock.patch.object(
            ci_plan,
            "SANITIZER_CORE_MEMBERS",
            (*ci_plan.SANITIZER_CORE_MEMBERS, "crates/core/ghost"),
        ):
            with self.assertRaises(ValueError) as ctx:
                wg.sanitizer_core_pkgs(self.graph)
            self.assertIn("crates/core/ghost", str(ctx.exception))

        hook_cov_pkgs = wg.sanitizer_cov_hook_pkgs(self.graph)
        self.assertNotIn("peerparty_hook_rt", hook_cov_pkgs)
        self.assertIn("peerparty_hook_photon", hook_cov_pkgs)
        self.assertEqual(hook_cov_pkgs, sorted(hook_cov_pkgs))
        with mock.patch.object(
            ci_plan,
            "LINUX_HOOK_TEST_MEMBERS",
            ci_plan.LINUX_HOOK_TEST_MEMBERS | {"hook_ghost"},
        ):
            with self.assertRaises(ValueError) as ctx:
                wg.sanitizer_cov_hook_pkgs(self.graph)
            self.assertIn("hook_ghost", str(ctx.exception))

        plan_wg = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["tools/workspace_graph/ci_plan.py"],
        )
        self.assertTrue(plan_wg["sanitizers"])
        self.assertEqual(
            plan_wg["sanitizer_core_pkgs"],
            ["peerparty_base", "peerparty_protocol", "peerparty_vk_proto", "peerparty_core"],
        )
        self.assertTrue(plan_wg["sanitizer_hook_rt"])
        self.assertFalse(plan_wg["coverage"])

        for non_rust_path in (
            "tools/hygiene_check.py",
            "tools/test_verify_runner.py",
            "tests/sdk/common.py",
        ):
            san_skip = wg.compute_sanitizer_plan(
                self.graph,
                event_name="pull_request",
                changed_files=[non_rust_path],
            )
            self.assertFalse(san_skip["sanitizers"], non_rust_path)
            self.assertFalse(san_skip["coverage"], non_rust_path)
            miri_skip = wg.compute_miri_plan(
                self.graph,
                event_name="pull_request",
                changed_files=[non_rust_path],
            )
            self.assertFalse(miri_skip["run_miri"], non_rust_path)
            self.assertEqual(miri_skip["shards"], [], non_rust_path)

    def test_cli_sanitizer_plan_empty_changed_fails_safe(self) -> None:
        for event in ("pull_request", "push", "schedule", "workflow_dispatch"):
            for env in ({}, {"CHANGED": ""}, {"CHANGED": "   \n\n  "}):
                buf = io.StringIO()
                with (
                    mock.patch.dict(os.environ, env, clear=False),
                    contextlib.redirect_stdout(buf),
                ):
                    os.environ.pop("CHANGED", None) if not env else None
                    os.environ.pop("PR_LABELS", None)
                    rc = wg.main(["sanitizer-plan", "--event", event, "--dry-run"])
                self.assertEqual(rc, 0, (event, env))
                data = json.loads(buf.getvalue())
                self.assertTrue(data["sanitizers"], (event, env))
                self.assertEqual(
                    data["sanitizer_core_pkgs"],
                    [
                        "peerparty_base",
                        "peerparty_protocol",
                        "peerparty_vk_proto",
                        "peerparty_core",
                    ],
                    (event, env),
                )
                self.assertTrue(data["sanitizer_hook_rt"], (event, env))
                self.assertEqual(data["coverage"], event != "pull_request", (event, env))

    def test_miri_plan_scoped_and_full(self) -> None:
        plan_docs = wg.compute_miri_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["docs/usage/cli.md"],
        )
        self.assertFalse(plan_docs["run_all"])
        self.assertFalse(plan_docs["run_miri"])
        self.assertEqual(plan_docs["shards"], [])
        self.assertEqual(plan_docs["first_shard"], "")

        plan_core = wg.compute_miri_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/core/core/src/lib.rs"],
        )
        self.assertFalse(plan_core["run_all"])
        self.assertTrue(plan_core["run_miri"])
        self.assertEqual(
            plan_core["shards"],
            ["hook_rt", "core-wire", "core-crypto", "core-mesh", "core-inbox", "core-lobby"],
        )
        self.assertEqual(plan_core["first_shard"], "hook_rt")

        for full_path in (
            "Cargo.toml",
            ".cargo/other.toml",
            ".github/actions/install-rustup-nightly/action.yml",
            "vendor/retour/src/lib.rs",
            "tools/workspace_graph.py",
            "tools/workspace_graph/ci_plan.py",
            "unrecognized/path/foo.txt",
        ):
            plan_full = wg.compute_miri_plan(
                self.graph,
                event_name="pull_request",
                changed_files=[full_path],
            )
            self.assertTrue(plan_full["run_all"], full_path)
            self.assertTrue(plan_full["run_miri"], full_path)
            self.assertEqual(plan_full["shards"], list(wg.MIRI_ALL_SHARDS), full_path)
            self.assertEqual(plan_full["first_shard"], "base", full_path)

            san_full = wg.compute_sanitizer_plan(
                self.graph,
                event_name="pull_request",
                changed_files=[full_path],
            )
            self.assertTrue(san_full["sanitizers"], full_path)
            self.assertEqual(
                san_full["sanitizer_core_pkgs"],
                ["peerparty_base", "peerparty_protocol", "peerparty_vk_proto", "peerparty_core"],
                full_path,
            )
            self.assertTrue(san_full["sanitizer_hook_rt"], full_path)
            self.assertFalse(san_full["coverage"], full_path)

    def test_cli_doctest_crates(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["with_doc", "no_doc"]\n',
                encoding="utf-8",
            )
            for name, src in (
                ("with_doc", "/// ```\n/// let x = 1;\n/// ```\npub fn f() {}\n"),
                ("no_doc", "/// Plain doc without code fence.\npub fn g() {}\n"),
            ):
                d = root / name / "src"
                d.mkdir(parents=True)
                (root / name / "Cargo.toml").write_text(
                    f'[package]\nname = "peerparty_{name}"\n',
                    encoding="utf-8",
                )
                (d / "lib.rs").write_text(src, encoding="utf-8")

            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = wg.main(
                    [
                        "--root",
                        str(root),
                        "doctest-crates",
                        "peerparty_with_doc",
                        "peerparty_no_doc",
                        "peerparty_unknown",
                    ]
                )
            self.assertEqual(rc, 0)
            self.assertEqual(buf.getvalue().strip(), "peerparty_with_doc")

    def test_cli_sanitizer_and_miri_dry_run(self) -> None:
        buf_san = io.StringIO()
        with contextlib.redirect_stdout(buf_san):
            rc = wg.main(
                ["sanitizer-plan", "--event", "pull_request", "--file", "README.md", "--dry-run"]
            )
        self.assertEqual(rc, 0)
        self.assertFalse(json.loads(buf_san.getvalue())["sanitizers"])

        buf_san_lbl = io.StringIO()
        with contextlib.redirect_stdout(buf_san_lbl):
            rc = wg.main(
                [
                    "sanitizer-plan",
                    "--event",
                    "pull_request",
                    "--file",
                    "README.md",
                    "--label",
                    "coverage",
                    "--dry-run",
                ]
            )
        self.assertEqual(rc, 0)
        self.assertTrue(json.loads(buf_san_lbl.getvalue())["coverage"])

        buf_san_env = io.StringIO()
        with (
            mock.patch.dict(os.environ, {"PR_LABELS": '["coverage"]'}, clear=False),
            contextlib.redirect_stdout(buf_san_env),
        ):
            rc = wg.main(
                ["sanitizer-plan", "--event", "pull_request", "--file", "README.md", "--dry-run"]
            )
        self.assertEqual(rc, 0)
        self.assertTrue(json.loads(buf_san_env.getvalue())["coverage"])

        for bad_labels in ("{not-json", "123", '"coverage"', '{"a": 1}', '["coverage", 123]'):
            buf_out = io.StringIO()
            buf_err = io.StringIO()
            with (
                mock.patch.dict(os.environ, {"PR_LABELS": bad_labels}, clear=False),
                contextlib.redirect_stdout(buf_out),
                contextlib.redirect_stderr(buf_err),
            ):
                rc = wg.main(
                    [
                        "sanitizer-plan",
                        "--event",
                        "pull_request",
                        "--file",
                        "README.md",
                        "--dry-run",
                    ]
                )
            self.assertEqual(rc, 0)
            self.assertFalse(json.loads(buf_out.getvalue())["coverage"])
            self.assertIn("Warning: invalid PR_LABELS JSON", buf_err.getvalue())

        for nc_path in (".github/dependabot.yml", ".github/CODEOWNERS"):
            self.assertRegex(nc_path, wg.NON_CODE_RE, nc_path)
            plan_nc = wg.compute_ci_plan(
                self.graph,
                event_name="pull_request",
                changed_files=[nc_path],
                pr_labels=set(),
            )
            self.assertFalse(plan_nc["run_all"], nc_path)
            self.assertFalse(plan_nc["test_core"], nc_path)

        buf_miri = io.StringIO()
        with contextlib.redirect_stdout(buf_miri):
            rc = wg.main(
                [
                    "miri-plan",
                    "--event",
                    "pull_request",
                    "--file",
                    "crates/core/vk_proto/src/lib.rs",
                    "--dry-run",
                ]
            )
        self.assertEqual(rc, 0)
        data = json.loads(buf_miri.getvalue())
        self.assertTrue(data["run_miri"])
        self.assertIn("vk_proto", data["shards"])

        buf_miri_push = io.StringIO()
        with (
            mock.patch.dict(
                os.environ,
                {"EVENT_NAME": "push", "CHANGED": "crates/core/vk_proto/src/lib.rs\n"},
                clear=False,
            ),
            contextlib.redirect_stdout(buf_miri_push),
        ):
            rc = wg.main(["miri-plan", "--dry-run"])
        self.assertEqual(rc, 0)
        push_data = json.loads(buf_miri_push.getvalue())
        self.assertFalse(push_data["run_all"])
        self.assertTrue(push_data["run_miri"])
        self.assertEqual(push_data["shards"], ["vk_proto"])


if __name__ == "__main__":
    unittest.main()
