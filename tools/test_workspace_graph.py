"""Unit tests for tools/workspace_graph.py."""

from __future__ import annotations

import pathlib
import tempfile
import textwrap
import unittest

import workspace_graph as wg


class LiveWorkspaceTests(unittest.TestCase):
    def test_fallback_parser_matches_tomllib(self) -> None:
        g_std = wg.load_workspace(force_fallback=False)
        g_fb = wg.load_workspace(force_fallback=True)
        self.assertEqual(g_std.members, g_fb.members)
        self.assertEqual(g_std.pkg_name, g_fb.pkg_name)
        self.assertEqual(g_std.deps, g_fb.deps)
        self.assertEqual(g_std.all_deps, g_fb.all_deps)
        self.assertEqual(g_std.rev_deps, g_fb.rev_deps)
        self.assertEqual(g_std.hook_closure, g_fb.hook_closure)
        self.assertEqual(g_std.vk_layer_closure, g_fb.vk_layer_closure)
        self.assertEqual(wg.compute_hook_hash(g_std), wg.compute_hook_hash(g_fb))

    def test_live_closures_and_test_lists(self) -> None:
        g = wg.load_workspace()
        self.assertIn("hook", g.hook_closure)
        self.assertIn("vk_proto", g.hook_closure)
        self.assertIn("base", g.hook_closure)
        self.assertIn("core", g.hook_closure)
        self.assertIn("protocol", g.hook_closure)
        self.assertNotIn("launcher", g.hook_closure)
        self.assertNotIn("vk_layer", g.hook_closure)

        self.assertEqual(g.vk_layer_closure, ("protocol", "vk_layer", "vk_proto"))

        # Every non-hook member must be in linux_test_members.
        for m in g.members:
            if m == "hook" or m.startswith("hook_"):
                self.assertNotIn(m, g.linux_test_members)
            else:
                self.assertIn(m, g.linux_test_members)

        self.assertEqual(g.windows_test_members, g.members)

        digest1, files1 = wg.compute_hook_hash(g)
        digest2, files2 = wg.compute_hook_hash(g)
        self.assertEqual(digest1, digest2)
        self.assertEqual(files1, files2)
        self.assertEqual(len(digest1), 64)
        self.assertTrue(any(f.startswith("vk_proto/src/") for f in files1))
        self.assertFalse(any(f.startswith("launcher/") for f in files1))
        self.assertFalse(any(f.startswith("vk_layer/") for f in files1))


class SyntheticWorkspaceTests(unittest.TestCase):
    def _make_workspace(self, tmp: pathlib.Path) -> pathlib.Path:
        (tmp / "Cargo.toml").write_text(
            textwrap.dedent(
                """\
                [workspace]
                members = [
                  "launcher",
                  "launcher_rt",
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
        (tmp / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8")
        (tmp / ".cargo").mkdir()
        (tmp / ".cargo/config.toml").write_text("[build]\n", encoding="utf-8")
        (tmp / "vendor/dep").mkdir(parents=True)
        (tmp / "vendor/dep/lib.rs").write_text("// vendor\n", encoding="utf-8")

        manifests = {
            "launcher": """\
                [package]
                name = "peerparty"
                [dependencies]
                peerparty_launcher_rt = { path = "../launcher_rt" }
                """,
            "launcher_rt": """\
                [package]
                name = "peerparty_launcher_rt"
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
                # new_proto and base are transitively pulled in; dev_only_helper, launcher*, vk_layer are not.
                self.assertEqual(g.hook_closure, ("base", "hook", "hook_video", "new_proto"))
                self.assertEqual(g.vk_layer_closure, ("base", "new_proto", "vk_layer"))
                self.assertIn("peerparty_new_proto", g.pkgs_for(g.linux_test_members))
                self.assertIn("peerparty_launcher_rt", g.pkgs_for(g.linux_test_members))
                self.assertNotIn("peerparty_hook", g.pkgs_for(g.linux_test_members))

            g = wg.load_workspace(root)
            h_before, _ = wg.compute_hook_hash(g)

            # Editing launcher or vk_layer must NOT change hook_hash.
            (root / "launcher/src/lib.rs").write_text("// changed launcher\n", encoding="utf-8")
            (root / "vk_layer/src/lib.rs").write_text("// changed vk_layer\n", encoding="utf-8")
            h_after_unrelated, _ = wg.compute_hook_hash(g)
            self.assertEqual(h_before, h_after_unrelated)

            # Editing transitive hook dep new_proto MUST change hook_hash.
            (root / "new_proto/src/lib.rs").write_text("// changed new_proto\n", encoding="utf-8")
            h_after_proto, _ = wg.compute_hook_hash(g)
            self.assertNotEqual(h_before, h_after_proto)

            # CI plan on new_proto change propagates to hook, hook_video, vk_layer, and new_proto.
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
                (mdir / "src/lib.rs").write_bytes(f"// {member}\n".encode("utf-8"))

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

            # CI plan edge cases: vendor/ and launcher/build_support/ trigger run_all; nightly.yml is non-code.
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
                changed_files=["launcher/build_support/hooks.rs"],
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


if __name__ == "__main__":
    unittest.main()
