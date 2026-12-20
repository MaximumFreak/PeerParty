"""Unit tests for tools/workspace_graph.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import textwrap
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import vk_shaders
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

    def test_workspace_members_disk_and_classification_coverage(self) -> None:
        g = wg.load_workspace()
        root = g.root

        # No duplicate workspace members in Cargo.toml.
        self.assertEqual(len(g.members), len(set(g.members)))

        # Every workspace member exists on disk with Cargo.toml and at least one .rs source file.
        for member in g.members:
            mdir = root / member
            self.assertTrue(mdir.is_dir(), f"Workspace member directory missing: {member}")
            self.assertTrue((mdir / "Cargo.toml").is_file(), f"Missing manifest: {member}/Cargo.toml")
            src_dir = mdir / "src"
            self.assertTrue(src_dir.is_dir(), f"Missing src/ directory: {member}/src")
            self.assertTrue(
                any(src_dir.rglob("*.rs")),
                f"Workspace member has no .rs files under {member}/src",
            )

        # Every top-level crate directory on disk must be listed in [workspace].members.
        disk_crates = sorted(
            p.parent.relative_to(root).as_posix() for p in root.glob("*/Cargo.toml")
        )
        self.assertEqual(
            sorted(set(disk_crates) - g.member_set),
            [],
            "Top-level crate directories missing from Cargo.toml [workspace].members",
        )

        # LINUX_ONLY_MEMBERS must not contain stale entries.
        self.assertTrue(
            wg.LINUX_ONLY_MEMBERS.issubset(g.member_set),
            f"Stale LINUX_ONLY_MEMBERS entries: {sorted(wg.LINUX_ONLY_MEMBERS - g.member_set)}",
        )

        # Every workspace member must belong to exactly one classification bucket.
        buckets = {
            "hook_members": set(g.hook_members),
            "launcher_members": set(g.launcher_members),
            "shared_members": set(g.shared_members),
            "linux_only_members": set(g.linux_only_members),
        }
        seen: set[str] = set()
        for name, members in buckets.items():
            overlap = seen & members
            self.assertEqual(overlap, set(), f"Bucket {name} overlaps earlier buckets: {sorted(overlap)}")
            seen |= members
        self.assertEqual(seen, g.member_set, "Classification buckets do not cover all workspace members")

        # Every hook* crate must feed hook_closure so hook DLL caching and x86 tests cover it.
        self.assertEqual(
            sorted(set(g.hook_members) - set(g.hook_closure)),
            [],
            "Hook crate(s) missing from hook_closure",
        )

        # Full CI plan must schedule every workspace member in at least one test job.
        full_plan = wg.compute_ci_plan(
            g, event_name="push", changed_files=None, pr_labels=set()
        )
        scheduled_full = (
            set(full_plan["core_pkgs"])
            | set(full_plan["hook_pkgs"])
            | set(full_plan["launcher_pkgs"])
            | set(full_plan["linux_pkgs"])
        )
        self.assertEqual(scheduled_full, set(g.pkgs_for(g.members)))

        # Every workspace member must trigger a CI test job covering its package when modified.
        for member in g.members:
            sample_rs = next((root / member / "src").rglob("*.rs")).relative_to(root).as_posix()
            plan = wg.compute_ci_plan(
                g,
                event_name="pull_request",
                changed_files=[sample_rs],
                pr_labels=set(),
            )
            scheduled = (
                set(plan["core_pkgs"])
                | set(plan["hook_pkgs"])
                | set(plan["launcher_pkgs"])
                | set(plan["linux_pkgs"])
            )
            self.assertIn(
                g.pkg_name[member],
                scheduled,
                f"Editing {sample_rs} did not schedule CI tests for {member} ({g.pkg_name[member]})",
            )

    def test_workspace_graph_watched_paths_exist(self) -> None:
        g = wg.load_workspace()
        root = g.root

        for rel in (
            *wg.HOOK_ROOT_FILES,
            *wg.FULL_TRIGGER_FILES,
            *wg.NON_CODE_FILES,
        ):
            self.assertTrue((root / rel).is_file(), f"Watched file missing on disk: {rel}")

        for rel in (
            *wg.FULL_TRIGGER_DIRS,
            *wg.NON_CODE_DIRS,
            *wg.CROSS_CRATE_WATCH_DIRS,
        ):
            self.assertTrue((root / rel).is_dir(), f"Watched directory missing on disk: {rel}")

        for rel in wg.FULL_TRIGGER_FILES:
            self.assertRegex(rel, wg.FULL_TRIGGER_RE, f"FULL_TRIGGER_RE did not match {rel}")
        for rel in wg.FULL_TRIGGER_DIRS:
            sample = f"{rel}/sample.txt"
            self.assertRegex(sample, wg.FULL_TRIGGER_RE, f"FULL_TRIGGER_RE did not match {sample}")

        for rel in wg.NON_CODE_FILES:
            self.assertRegex(rel, wg.NON_CODE_RE, f"NON_CODE_RE did not match {rel}")
        for rel in wg.NON_CODE_DIRS:
            sample = f"{rel}/sample.md"
            self.assertRegex(sample, wg.NON_CODE_RE, f"NON_CODE_RE did not match {sample}")

        # Verify each cross-crate watched path routes to its dependent workspace crate(s).
        cross_cases = [
            ("core/tests/sample.rs", "core_pkgs", g.pkg_name["core"]),
            ("launcher_rt/locales/en.txt", "launcher_pkgs", g.pkg_name["launcher_rt"]),
            ("launcher_rt/locales/en.txt", "launcher_pkgs", g.pkg_name["launcher"]),
            ("docs/examples/patterns/sample.json", "hook_pkgs", g.pkg_name["hook_rt"]),
            ("docs/examples/rallyhere/sample.json", "hook_pkgs", g.pkg_name["hook_rallyhere"]),
        ]
        for changed, bucket, expected_pkg in cross_cases:
            plan = wg.compute_ci_plan(
                g, event_name="pull_request", changed_files=[changed], pr_labels=set()
            )
            self.assertIn(
                expected_pkg,
                plan[bucket],
                f"Editing {changed} did not include {expected_pkg} in {bucket}",
            )

    def test_vk_shaders_paths_and_markers(self) -> None:
        self.assertTrue(vk_shaders.GLSL.is_dir(), f"Missing GLSL dir: {vk_shaders.GLSL}")
        self.assertTrue(vk_shaders.HOST_GLSL.is_dir(), f"Missing HOST_GLSL dir: {vk_shaders.HOST_GLSL}")

        for target, glsl_dir, shaders in (
            (vk_shaders.TARGET, vk_shaders.GLSL, vk_shaders.SHADERS),
            (vk_shaders.HOST_TARGET, vk_shaders.HOST_GLSL, vk_shaders.HOST_SHADERS),
        ):
            self.assertTrue(target.is_file(), f"Missing shader target file: {target}")
            text = target.read_text(encoding="utf-8")
            begin = text.find(vk_shaders.BEGIN)
            end = text.find(vk_shaders.END)
            self.assertNotEqual(begin, -1, f"Missing BEGIN marker in {target}")
            self.assertNotEqual(end, -1, f"Missing END marker in {target}")
            self.assertLess(begin, end, f"BEGIN marker appears after END marker in {target}")
            generated = text[begin:end]
            for const_name, src_name, _ in shaders:
                src_path = glsl_dir / src_name
                self.assertTrue(src_path.is_file(), f"Missing shader source: {src_path}")
                self.assertIn(
                    f"pub const {const_name}:",
                    generated,
                    f"Missing generated constant {const_name} in {target}",
                )

    def test_architecture_layer_boundaries(self) -> None:
        g = wg.load_workspace()
        hooks = set(g.hook_members)
        launchers = set(g.launcher_members)

        # Low-level foundation crates stay strictly minimal.
        self.assertEqual(g.deps["protocol"], frozenset())
        self.assertTrue(g.deps["base"].issubset({"protocol"}), g.deps["base"])
        self.assertTrue(g.deps["core"].issubset({"base", "protocol"}), g.deps["core"])
        self.assertTrue(g.deps["vk_proto"].issubset({"protocol"}), g.deps["vk_proto"])

        # Vulkan layer stays isolated from hooks and launcher crates.
        self.assertEqual(g.deps["vk_layer"] & (hooks | launchers), frozenset())

        # Hook runtime and extracted hook_* crates never depend on `hook`, launcher*, or vk_layer.
        for m in g.hook_members:
            if m == "hook":
                self.assertEqual(g.deps[m] & (launchers | {"vk_layer"}), frozenset())
            else:
                self.assertEqual(
                    g.deps[m] & ({"hook", "vk_layer"} | launchers),
                    frozenset(),
                    f"{m} violates hook leaf boundary: {sorted(g.deps[m])}",
                )

        # Launcher crates never depend on hook* or vk_layer.
        for m in g.launcher_members:
            self.assertEqual(
                g.deps[m] & (hooks | {"vk_layer"}),
                frozenset(),
                f"{m} violates launcher boundary: {sorted(g.deps[m])}",
            )

        # Unified Shell UI and compact software overlay are sibling renderers; neither depends on the other.
        self.assertNotIn("launcher_overlay", g.deps["launcher_shell_ui"])
        self.assertNotIn("launcher_shell_ui", g.deps["launcher_overlay"])

        # Dependency DAG must be acyclic across non-dev edges.
        indeg = {m: len(g.deps[m]) for m in g.members}
        ready = [m for m in g.members if indeg[m] == 0]
        seen = 0
        rev_non_dev: dict[str, set[str]] = {m: set() for m in g.members}
        for m, deps in g.deps.items():
            for d in deps:
                rev_non_dev[d].add(m)
        while ready:
            cur = ready.pop()
            seen += 1
            for nxt in rev_non_dev[cur]:
                indeg[nxt] -= 1
                if indeg[nxt] == 0:
                    ready.append(nxt)
        self.assertEqual(seen, len(g.members), "Workspace non-dev dependency graph contains a cycle")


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
