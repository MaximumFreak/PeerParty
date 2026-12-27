"""Unit tests for tools/workspace_graph.py."""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import tomllib
import unittest
from unittest import mock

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
        self.assertIn("crates/hooks/hook", g.hook_closure)
        self.assertIn("crates/core/vk_proto", g.hook_closure)
        self.assertIn("crates/core/base", g.hook_closure)
        self.assertIn("crates/core/core", g.hook_closure)
        self.assertIn("crates/core/protocol", g.hook_closure)
        self.assertNotIn("crates/app/app", g.hook_closure)
        self.assertNotIn("crates/core/vk_layer", g.hook_closure)

        self.assertEqual(
            g.vk_layer_closure,
            ("crates/core/protocol", "crates/core/vk_layer", "crates/core/vk_proto"),
        )

        # Every non-hook member and every opted-in pure hook member must be in linux_test_members.
        for m in g.members:
            name = wg.member_name(m)
            if name == "hook" or name.startswith("hook_"):
                if name in wg.LINUX_HOOK_TEST_MEMBERS:
                    self.assertIn(m, g.linux_test_members)
                else:
                    self.assertNotIn(m, g.linux_test_members)
            else:
                self.assertIn(m, g.linux_test_members)

        self.assertEqual(g.windows_test_members, g.members)
        self.assertIn("peerparty", wg.DOCTEST_EXCLUDE)
        self.assertIn("peerparty_hook", wg.DOCTEST_EXCLUDE)

        expected_doc_linux = set(
            g.pkgs_for(
                [
                    *g.shared_members,
                    *g.linux_only_members,
                    *(m for m in g.app_members if wg.member_name(m) != "app"),
                ]
            )
        ) | {"peerparty_hook_rt"}
        self.assertEqual(wg.DOC_CRATES_LINUX, frozenset(expected_doc_linux))

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = wg.main(["doc-crates-linux"])
        self.assertEqual(rc, 0)
        self.assertEqual(buf.getvalue().strip().split(), sorted(expected_doc_linux))

        digest1, files1 = wg.compute_hook_hash(g)
        digest2, files2 = wg.compute_hook_hash(g)
        self.assertEqual(digest1, digest2)
        self.assertEqual(files1, files2)
        self.assertEqual(len(digest1), 64)
        self.assertTrue(any(f.startswith("crates/core/vk_proto/src/") for f in files1))
        self.assertFalse(any(f.startswith("crates/app/app/") for f in files1))
        self.assertFalse(any(f.startswith("crates/core/vk_layer/") for f in files1))

    def test_workspace_members_disk_and_classification_coverage(self) -> None:
        g = wg.load_workspace()
        root = g.root

        # No duplicate workspace members in Cargo.toml.
        self.assertEqual(len(g.members), len(set(g.members)))

        # Every workspace member exists on disk with Cargo.toml and at least one .rs source file.
        for member in g.members:
            mdir = root / member
            self.assertTrue(mdir.is_dir(), f"Workspace member directory missing: {member}")
            self.assertTrue(
                (mdir / "Cargo.toml").is_file(), f"Missing manifest: {member}/Cargo.toml"
            )
            src_dir = mdir / "src"
            self.assertTrue(src_dir.is_dir(), f"Missing src/ directory: {member}/src")
            self.assertTrue(
                any(src_dir.rglob("*.rs")),
                f"Workspace member has no .rs files under {member}/src",
            )

        # Every crate directory on disk must be listed in [workspace].members or [workspace].exclude.
        excludes = set(
            tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
            .get("workspace", {})
            .get("exclude", [])
        )
        disk_crates = sorted(
            {
                *(p.parent.relative_to(root).as_posix() for p in root.glob("*/Cargo.toml")),
                *(
                    p.parent.relative_to(root).as_posix()
                    for p in root.glob("crates/*/*/Cargo.toml")
                ),
            }
        )
        self.assertEqual(
            sorted(set(disk_crates) - g.member_set - excludes),
            [],
            "Workspace crate directories missing from Cargo.toml [workspace].members",
        )

        # APP_MEMBERS, LINUX_ONLY_MEMBERS, and LINUX_HOOK_TEST_MEMBERS must not contain stale entries.
        member_names = {wg.member_name(m) for m in g.members}
        self.assertTrue(
            wg.APP_MEMBERS.issubset(member_names),
            f"Stale APP_MEMBERS entries: {sorted(wg.APP_MEMBERS - member_names)}",
        )
        self.assertTrue(
            wg.LINUX_ONLY_MEMBERS.issubset(member_names),
            f"Stale LINUX_ONLY_MEMBERS entries: {sorted(wg.LINUX_ONLY_MEMBERS - member_names)}",
        )
        hook_member_names = {wg.member_name(m) for m in g.hook_members}
        self.assertTrue(
            wg.LINUX_HOOK_TEST_MEMBERS.issubset(hook_member_names),
            f"Non-hook or stale LINUX_HOOK_TEST_MEMBERS entries: {sorted(wg.LINUX_HOOK_TEST_MEMBERS - hook_member_names)}",
        )

        # Every workspace member must belong to exactly one classification bucket.
        buckets = {
            "hook_members": set(g.hook_members),
            "app_members": set(g.app_members),
            "shared_members": set(g.shared_members),
            "linux_only_members": set(g.linux_only_members),
        }
        seen: set[str] = set()
        for name, members in buckets.items():
            overlap = seen & members
            self.assertEqual(
                overlap, set(), f"Bucket {name} overlaps earlier buckets: {sorted(overlap)}"
            )
            seen |= members
        self.assertEqual(
            seen, g.member_set, "Classification buckets do not cover all workspace members"
        )

        # Every hook* crate must feed hook_closure so hook DLL caching and x86 tests cover it.
        self.assertEqual(
            sorted(set(g.hook_members) - set(g.hook_closure)),
            [],
            "Hook crate(s) missing from hook_closure",
        )

        # Full CI plan must schedule every workspace member in at least one test job.
        full_plan = wg.compute_ci_plan(g, event_name="push", changed_files=None, pr_labels=set())
        scheduled_full = (
            set(full_plan["core_pkgs"])
            | set(full_plan["hook_pkgs"])
            | set(full_plan["app_pkgs"])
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
                | set(plan["app_pkgs"])
                | set(plan["linux_pkgs"])
            )
            self.assertIn(
                g.pkg_name[member],
                scheduled,
                f"Editing {sample_rs} did not schedule CI tests for {member} ({g.pkg_name[member]})",
            )

    def test_workspace_rs_matches_workspace_graph(self) -> None:
        g = wg.load_workspace()
        ws_rs = (g.root / "crates" / "app" / "app" / "build_support" / "workspace.rs").read_text(
            encoding="utf-8"
        )
        m = re.search(r"const ROOT_WATCH_FILES: &\[&str\] = &\[(.*?)\];", ws_rs, re.S)
        self.assertIsNotNone(
            m, "ROOT_WATCH_FILES not found in crates/app/app/build_support/workspace.rs"
        )
        assert m is not None
        rs_watch = set(re.findall(r'"([^"]+)"', m.group(1)))
        self.assertEqual(rs_watch, set(wg.HOOK_ROOT_FILES) | {"vendor"})

        cargo = shutil.which("cargo")
        if cargo is None:
            self.skipTest("cargo not installed")
        proc = subprocess.run(
            [
                cargo,
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
                "--manifest-path",
                str(g.root / "Cargo.toml"),
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        meta = json.loads(proc.stdout)
        ws_root = pathlib.Path(meta["workspace_root"]).resolve()
        member_deps: dict[str, set[str]] = {}
        for pkg in meta["packages"]:
            rel = (
                pathlib.Path(pkg["manifest_path"]).resolve().parent.relative_to(ws_root).as_posix()
            )
            deps: set[str] = set()
            for dep in pkg.get("dependencies", []):
                if dep.get("kind") == "dev":
                    continue
                dep_path = dep.get("path")
                if not dep_path:
                    continue
                try:
                    dep_rel = pathlib.Path(dep_path).resolve().relative_to(ws_root).as_posix()
                except ValueError:
                    continue
                if dep_rel in g.member_set:
                    deps.add(dep_rel)
            member_deps[rel] = deps

        seen: set[str] = set()
        queue = ["crates/hooks/hook"]
        while queue:
            cur = queue.pop()
            if cur in seen:
                continue
            seen.add(cur)
            for dep in member_deps.get(cur, ()):
                if dep not in seen:
                    queue.append(dep)
        self.assertEqual(tuple(sorted(seen)), g.hook_closure)

    def test_architecture_map_and_scoped_agents_classification(self) -> None:
        g = wg.load_workspace()
        rendered = wg.render_architecture_map(g)
        for m in g.members:
            self.assertIn(f"| `{m}` |", rendered)
        for m in ("crates/app/ui_kit", "crates/app/scan"):
            self.assertEqual(wg.detect_unsafe_policy(g.root, m), "forbid")
        self.assertEqual(wg.detect_unsafe_policy(g.root, "crates/app/shell_ui"), "forbid (prod)")
        self.assertEqual(wg.detect_unsafe_policy(g.root, "crates/app/steamos"), "deny")
        for m in (
            "crates/core/base",
            "crates/core/protocol",
            "crates/core/vk_proto",
            "crates/core/core",
            "crates/app/rt",
            "crates/hooks/hook_rt",
            "crates/hooks/hook",
        ):
            self.assertEqual(wg.detect_unsafe_policy(g.root, m), "documented")
        confined = [m for m in g.members if wg.detect_unsafe_policy(g.root, m) == "confined"]
        self.assertEqual(
            confined, [], f"Workspace crates with `confined` unsafe policy: {confined}"
        )

        map_path = g.root / wg.ARCHITECTURE_MAP_REL
        self.assertTrue(map_path.is_file(), f"Missing {wg.ARCHITECTURE_MAP_REL}")
        self.assertEqual(map_path.read_text(encoding="utf-8").replace("\r\n", "\n"), rendered)

        self.assertRegex("crates/core/core/AGENTS.md", wg.NON_CODE_RE)
        self.assertRegex("crates/hooks/hook_video/AGENTS.md", wg.NON_CODE_RE)
        self.assertNotRegex("crates/core/core/src/lib.rs", wg.NON_CODE_RE)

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
            ("crates/core/core/tests/sample.rs", "core_pkgs", g.pkg_name["crates/core/core"]),
            ("crates/app/rt/locales/en.txt", "app_pkgs", g.pkg_name["crates/app/rt"]),
            ("crates/app/rt/locales/en.txt", "app_pkgs", g.pkg_name["crates/app/app"]),
            ("docs/examples/patterns/sample.json", "hook_pkgs", g.pkg_name["crates/hooks/hook_rt"]),
            (
                "docs/examples/rallyhere/sample.json",
                "hook_pkgs",
                g.pkg_name["crates/hooks/hook_rallyhere"],
            ),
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
        self.assertTrue(
            vk_shaders.HOST_GLSL.is_dir(), f"Missing HOST_GLSL dir: {vk_shaders.HOST_GLSL}"
        )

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
        launchers = set(g.app_members)

        # Low-level foundation crates stay strictly minimal.
        self.assertEqual(g.deps["crates/core/protocol"], frozenset())
        self.assertTrue(
            g.deps["crates/core/base"].issubset({"crates/core/protocol"}),
            g.deps["crates/core/base"],
        )
        self.assertTrue(
            g.deps["crates/core/core"].issubset({"crates/core/base", "crates/core/protocol"}),
            g.deps["crates/core/core"],
        )
        self.assertTrue(
            g.deps["crates/core/vk_proto"].issubset({"crates/core/protocol"}),
            g.deps["crates/core/vk_proto"],
        )

        # Vulkan layer stays isolated from hooks and launcher crates.
        self.assertEqual(g.deps["crates/core/vk_layer"] & (hooks | launchers), frozenset())

        # Hook runtime and extracted hook_* crates never depend on `hook`, app crates, or vk_layer.
        for m in g.hook_members:
            if m == "crates/hooks/hook":
                self.assertEqual(g.deps[m] & (launchers | {"crates/core/vk_layer"}), frozenset())
            else:
                self.assertEqual(
                    g.deps[m] & ({"crates/hooks/hook", "crates/core/vk_layer"} | launchers),
                    frozenset(),
                    f"{m} violates hook leaf boundary: {sorted(g.deps[m])}",
                )

        # App crates never depend on hook* or vk_layer.
        for m in g.app_members:
            self.assertEqual(
                g.deps[m] & (hooks | {"crates/core/vk_layer"}),
                frozenset(),
                f"{m} violates app boundary: {sorted(g.deps[m])}",
            )

        # Unified Shell UI and compact software overlay are sibling renderers; neither depends on the other.
        self.assertNotIn("crates/app/overlay", g.deps["crates/app/shell_ui"])
        self.assertNotIn("crates/app/shell_ui", g.deps["crates/app/overlay"])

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
        self.assertEqual(
            seen, len(g.members), "Workspace non-dev dependency graph contains a cycle"
        )

    def test_fuzz_workflow_covers_transitive_deps(self) -> None:
        g = wg.load_workspace()
        root = g.root
        fuzz_toml = tomllib.loads((root / "fuzz" / "Cargo.toml").read_text(encoding="utf-8"))
        direct_roots: set[str] = set()

        def collect(tbl: object) -> None:
            if not isinstance(tbl, dict):
                return
            for spec in tbl.values():
                if not isinstance(spec, dict) or not isinstance(spec.get("path"), str):
                    continue
                try:
                    rel = (root / "fuzz" / spec["path"]).resolve().relative_to(root).as_posix()
                except ValueError:
                    continue
                if rel in g.member_set:
                    direct_roots.add(rel)

        collect(fuzz_toml.get("dependencies"))
        collect(fuzz_toml.get("build-dependencies"))
        targets = fuzz_toml.get("target", {})
        if isinstance(targets, dict):
            for tgt in targets.values():
                if isinstance(tgt, dict):
                    collect(tgt.get("dependencies"))
                    collect(tgt.get("build-dependencies"))

        self.assertTrue(direct_roots, "No local workspace dependencies found in fuzz/Cargo.toml")
        closure = g.transitive_deps(direct_roots, include_dev=False)

        workflow_text = (root / ".github" / "workflows" / "fuzz.yml").read_text(encoding="utf-8")
        section_paths: dict[str, set[str]] = {}
        current_event: str | None = None
        in_paths = False
        for line in workflow_text.splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            indent = len(line) - len(line.lstrip(" "))
            if indent == 2 and stripped.endswith(":"):
                current_event = stripped[:-1]
                in_paths = False
                continue
            if current_event in ("pull_request", "push"):
                if indent == 4 and stripped == "paths:":
                    in_paths = True
                    section_paths[current_event] = set()
                    continue
                if in_paths:
                    if indent >= 6 and stripped.startswith("- "):
                        section_paths[current_event].add(stripped[2:].strip().strip("'\""))
                    elif indent <= 4:
                        in_paths = False

        for event in ("pull_request", "push"):
            self.assertIn(
                event, section_paths, f"Missing on.{event}.paths in .github/workflows/fuzz.yml"
            )
            missing = [
                f"{member}/**" for member in closure if f"{member}/**" not in section_paths[event]
            ]
            self.assertEqual(
                missing,
                [],
                f".github/workflows/fuzz.yml on.{event}.paths missing transitive fuzz dep(s): {missing}",
            )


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
                # new_proto and base are transitively pulled in; dev_only_helper, app crates, vk_layer are not.
                self.assertEqual(g.hook_closure, ("base", "hook", "hook_video", "new_proto"))
                self.assertEqual(g.vk_layer_closure, ("base", "new_proto", "vk_layer"))
                self.assertIn("peerparty_new_proto", g.pkgs_for(g.linux_test_members))
                self.assertIn("peerparty_rt", g.pkgs_for(g.linux_test_members))
                self.assertNotIn("peerparty_hook", g.pkgs_for(g.linux_test_members))

            g = wg.load_workspace(root)
            h_before, _ = wg.compute_hook_hash(g)

            # Editing app or vk_layer must NOT change hook_hash.
            (root / "app/src/lib.rs").write_text("// changed app\n", encoding="utf-8")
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

            # CI plan edge cases: vendor/ and app/build_support/ trigger run_all; nightly.yml is non-code.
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

            # fuzz.yml and fuzz/ are standalone off-workspace files (do not trigger run_all).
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

            # clippy.toml and nextest config still trigger full CI.
            for rel in ("clippy.toml", ".config/nextest.toml"):
                p_cfg = wg.compute_ci_plan(
                    g_std,
                    event_name="pull_request",
                    changed_files=[rel],
                    pr_labels=set(),
                )
                self.assertTrue(p_cfg["run_all"], rel)

            # deny.toml and rustfmt.toml have dedicated CI jobs and do not trigger full rebuilds.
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

            # Standalone tools/ scripts and hygiene/map helpers do not trigger full rebuilds.
            for rel in (
                "tools/new_sdk.py",
                "tools/test_schemas.py",
                "tools/hygiene/common.py",
                "tools/hygiene_check.py",
                "tools/workspace_graph/arch_map.py",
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

            # dll-search-check.ps1 triggers Windows full build only, not run_all.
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

            # Repo-root non-code files do not trigger builds, fmt, or deny.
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

            # Live workspace: app non-src/ changes do not fan out to rt; src/ changes do.
            g_live = wg.load_workspace()
            p_app_test = wg.compute_ci_plan(
                g_live,
                event_name="pull_request",
                changed_files=["crates/app/ui_kit/tests/smoke.rs"],
                pr_labels=set(),
            )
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

            # Non-code doc change skips fmt/deny/tools when outside tools/.github/docs/.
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
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(
                any("crates/core/base" in e and "crates/app/app" in e for e in errs), errs
            )
            self.assertTrue(
                any("crates/app/input" in e and "crates/hooks/hook_demo" in e for e in errs), errs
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
        self.assertIn("peerparty_vk_proto", plan_proto["sanitizer_core_pkgs"])
        self.assertFalse(plan_proto["coverage"])

        plan_proto_labeled = wg.compute_sanitizer_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/core/vk_proto/src/lib.rs"],
            pr_labels={"coverage"},
        )
        self.assertTrue(plan_proto_labeled["coverage"])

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

        # Import the module where sanitizer_cov_app_pkgs reads the constant.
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

    def test_cycles_subcommand_and_module_detection(self) -> None:
        # Live workspace must have zero crate-level cycles.
        buf_live = io.StringIO()
        with contextlib.redirect_stdout(buf_live):
            rc = wg.main(["cycles", "--json"])
        self.assertEqual(rc, 0)
        live_payload = json.loads(buf_live.getvalue())
        self.assertEqual(live_payload["crate_cycles"], [])
        self.assertIsInstance(live_payload["module_cycles"], dict)

        # Synthetic workspace: crate cycle fails (rc=1).
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["a", "b"]\n', encoding="utf-8"
            )
            for name, dep in (("a", "b"), ("b", "a")):
                d = root / name
                (d / "src").mkdir(parents=True)
                (d / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\n[dependencies]\n{dep} = {{ path = "../{dep}" }}\n',
                    encoding="utf-8",
                )
                (d / "src" / "lib.rs").write_text("pub fn f() {}\n", encoding="utf-8")
            buf_out = io.StringIO()
            with contextlib.redirect_stdout(buf_out):
                rc = wg.main(["--root", str(root), "cycles", "--json"])
            self.assertEqual(rc, 1)
            payload = json.loads(buf_out.getvalue())
            self.assertEqual(payload["crate_cycles"], [["a", "b"]])

        # Synthetic workspace: intra-crate module cycle detected without cross-crate false positives.
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["c1", "c2"]\n', encoding="utf-8"
            )
            for name in ("c1", "c2"):
                d = root / name / "src"
                d.mkdir(parents=True)
                (root / name / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\n', encoding="utf-8"
                )
                (d / "lib.rs").write_text("mod alpha;\nmod beta;\n", encoding="utf-8")
            # c1 has alpha <-> beta cycle.
            (root / "c1" / "src" / "alpha.rs").write_text(
                "use crate::beta::B;\npub struct A;\n", encoding="utf-8"
            )
            (root / "c1" / "src" / "beta.rs").write_text(
                "use crate::alpha::A;\npub struct B;\n", encoding="utf-8"
            )
            # c2 only has a one-way edge and references c1::alpha (external crate), so no cycle.
            (root / "c2" / "src" / "alpha.rs").write_text(
                "use c1::beta::B;\npub struct A;\n", encoding="utf-8"
            )
            (root / "c2" / "src" / "beta.rs").write_text(
                "use super::alpha::A;\npub struct B;\n", encoding="utf-8"
            )
            buf_mod = io.StringIO()
            with contextlib.redirect_stdout(buf_mod):
                rc = wg.main(["--root", str(root), "cycles", "--json"])
            self.assertEqual(rc, 0)
            payload = json.loads(buf_mod.getvalue())
            self.assertEqual(payload["crate_cycles"], [])
            self.assertEqual(payload["module_cycles"], {"c1": [["alpha", "beta"]]})

    def test_cycles_strip_nested_comments_and_literals(self) -> None:
        from workspace_graph.cycles import _strip_comments_and_cfg_test

        src = textwrap.dedent(
            """\
            /* outer /* nested */ still in comment
               use crate::fake_nested::A; */
            let s = "/* not a comment } */ use crate::fake_str::B;";
            let ml = "line 1
                /* not a comment }
                use crate::fake_multiline::F;
            ";
            let q = '\\''; let ok = '{';
            let r = r#"/* also not a comment {
                use crate::fake_raw::C;
            }"#;
            #[cfg(test)]
            mod tests {
                let b = "}";
                use crate::fake_test::D;
            }
            use crate::real_mod::E;
            """
        )
        stripped = _strip_comments_and_cfg_test(src)
        self.assertNotIn("fake_nested", stripped)
        self.assertNotIn("fake_str", stripped)
        self.assertNotIn("fake_multiline", stripped)
        self.assertNotIn("fake_raw", stripped)
        self.assertNotIn("fake_test", stripped)
        self.assertNotIn("'", stripped)
        self.assertIn("use crate::real_mod::E;", stripped)

    def test_fetch_pr_files_counts_raw_objects_before_renames(self) -> None:
        from workspace_graph import cli as wg_cli

        renamed_stdout = "\n".join(
            json.dumps({"filename": f"new_{i}.rs", "previous_filename": f"old_{i}.rs"})
            for i in range(2000)
        )
        with mock.patch.object(
            wg_cli.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["gh"], 0, stdout=renamed_stdout, stderr=""),
        ):
            files = wg_cli.fetch_pr_files("owner/repo", "123")
        self.assertIsNotNone(files)
        assert files is not None
        self.assertEqual(len(files), 4000)
        self.assertEqual(files[:2], ["new_0.rs", "old_0.rs"])

        cap_stdout = "\n".join(
            json.dumps({"filename": f"f_{i}.rs", "previous_filename": None}) for i in range(3000)
        )
        with mock.patch.object(
            wg_cli.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["gh"], 0, stdout=cap_stdout, stderr=""),
        ):
            self.assertIsNone(wg_cli.fetch_pr_files("owner/repo", "123"))


if __name__ == "__main__":
    unittest.main()
