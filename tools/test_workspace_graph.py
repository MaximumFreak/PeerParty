"""Unit tests for tools/workspace_graph.py live workspace and CLI checks."""

from __future__ import annotations

import contextlib
import io
import json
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
        self.assertEqual(g_std.dep_targets, g_fb.dep_targets)
        self.assertEqual(g_std.dev_deps, g_fb.dev_deps)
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
        scheduled_full: set[str] = set()
        for bucket in ("core_pkgs", "hook_pkgs", "app_pkgs", "linux_pkgs"):
            pkgs = full_plan[bucket]
            assert isinstance(pkgs, list)
            scheduled_full.update(pkgs)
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
            scheduled: set[str] = set()
            for bucket in ("core_pkgs", "hook_pkgs", "app_pkgs", "linux_pkgs"):
                pkgs = plan[bucket]
                assert isinstance(pkgs, list)
                scheduled.update(pkgs)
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
        for m in ("crates/app/ui_kit", "crates/app/scan", "crates/app/steamos"):
            self.assertEqual(wg.detect_unsafe_policy(g.root, m), "forbid")
        self.assertEqual(wg.detect_unsafe_policy(g.root, "crates/app/shell_ui"), "forbid (prod)")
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
            bucket_pkgs = plan[bucket]
            assert isinstance(bucket_pkgs, list)
            self.assertIn(
                expected_pkg,
                bucket_pkgs,
                f"Editing {changed} did not include {expected_pkg} in {bucket}",
            )

        fuzz_deny_plan = wg.compute_ci_plan(
            g, event_name="pull_request", changed_files=["fuzz/deny.toml"], pr_labels=set()
        )
        self.assertTrue(fuzz_deny_plan["run_deny"], "Editing fuzz/deny.toml must set run_deny=True")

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

        self.assertEqual(g.deps["crates/core/vk_layer"] & (hooks | launchers), frozenset())

        for m in g.hook_members:
            if m == "crates/hooks/hook":
                self.assertEqual(g.deps[m] & (launchers | {"crates/core/vk_layer"}), frozenset())
            else:
                self.assertEqual(
                    g.deps[m] & ({"crates/hooks/hook", "crates/core/vk_layer"} | launchers),
                    frozenset(),
                    f"{m} violates hook leaf boundary: {sorted(g.deps[m])}",
                )

        for m in g.app_members:
            self.assertEqual(
                g.deps[m] & (hooks | {"crates/core/vk_layer"}),
                frozenset(),
                f"{m} violates app boundary: {sorted(g.deps[m])}",
            )

        self.assertNotIn("crates/app/overlay", g.deps["crates/app/shell_ui"])
        self.assertNotIn("crates/app/shell_ui", g.deps["crates/app/overlay"])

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

    def test_check_tier_direction_enforces_tier0_ordering(self) -> None:
        g = wg.load_workspace()
        self.assertEqual(wg.check_tier_direction(g), [])
        self.assertEqual(wg.check_dev_tier_direction(g), [])

        def with_deps(
            overrides: dict[str, frozenset[str]],
            *,
            dev_overrides: dict[str, frozenset[str]] | None = None,
        ) -> wg.WorkspaceGraph:
            deps = dict(g.deps)
            deps.update(overrides)
            dev_deps = dict(g.dev_deps)
            if dev_overrides:
                dev_deps.update(dev_overrides)
            return wg.WorkspaceGraph(
                root=g.root,
                members=g.members,
                pkg_name=g.pkg_name,
                deps=deps,
                all_deps=g.all_deps,
                rev_deps=g.rev_deps,
                dep_targets=g.dep_targets,
                dev_deps=dev_deps,
            )

        dev_up_errs = wg.check_dev_tier_direction(
            with_deps(
                {},
                dev_overrides={"crates/core/protocol": frozenset({"crates/core/base"})},
            )
        )
        self.assertTrue(
            any("crates/core/protocol" in e for e in dev_up_errs),
            dev_up_errs,
        )
        self.assertEqual(
            g.dep_targets.get(("crates/app/host", "crates/app/steamos")),
            frozenset({"unix"}),
        )

        proto_errs = wg.check_tier_direction(
            with_deps({"crates/core/protocol": frozenset({"crates/core/base"})})
        )
        self.assertTrue(
            any("crates/core/protocol" in e and "zero workspace deps" in e for e in proto_errs),
            proto_errs,
        )

        base_errs = wg.check_tier_direction(
            with_deps({"crates/core/base": frozenset({"crates/core/vk_proto"})})
        )
        self.assertTrue(
            any("crates/core/base" in e and "crates/core/vk_proto" in e for e in base_errs),
            base_errs,
        )

        vk_errs = wg.check_tier_direction(
            with_deps({"crates/core/vk_proto": frozenset({"crates/core/base"})})
        )
        self.assertTrue(
            any("crates/core/vk_proto" in e and "crates/core/base" in e for e in vk_errs),
            vk_errs,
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


class WorkspaceGraphCliTests(unittest.TestCase):
    def test_cycles_subcommand_and_module_detection(self) -> None:
        buf_live = io.StringIO()
        with contextlib.redirect_stdout(buf_live):
            rc = wg.main(["cycles", "--json"])
        self.assertEqual(rc, 0)
        live_payload = json.loads(buf_live.getvalue())
        self.assertEqual(live_payload["crate_cycles"], [])
        self.assertIsInstance(live_payload["module_cycles"], dict)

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
            (root / "c1" / "src" / "alpha.rs").write_text(
                "use crate::beta::B;\npub struct A;\n", encoding="utf-8"
            )
            (root / "c1" / "src" / "beta.rs").write_text(
                "use crate::alpha::A;\npub struct B;\n", encoding="utf-8"
            )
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

            # Inline crate::<mod>:: reference cycle (no `use` statement).
            (root / "c2" / "src" / "alpha.rs").write_text(
                "pub fn a() { crate::beta::b(); }\n", encoding="utf-8"
            )
            (root / "c2" / "src" / "beta.rs").write_text(
                "pub fn b() { crate::alpha::a(); }\n", encoding="utf-8"
            )
            buf_inline = io.StringIO()
            with contextlib.redirect_stdout(buf_inline):
                rc = wg.main(["--root", str(root), "cycles", "--json"])
            self.assertEqual(rc, 0)
            payload_inline = json.loads(buf_inline.getvalue())
            self.assertEqual(
                payload_inline["module_cycles"],
                {"c1": [["alpha", "beta"]], "c2": [["alpha", "beta"]]},
            )

            # Inline super::<mod>:: and self::super::<mod>:: sibling cycles are detected
            # when include_inline_relative=True, while self::child:: delegation stays acyclic.
            from workspace_graph.cycles import find_module_cycles

            (root / "c2" / "src" / "alpha.rs").write_text(
                "mod child;\npub fn a() { self::child::c(); super::beta::b(); }\n",
                encoding="utf-8",
            )
            (root / "c2" / "src" / "alpha").mkdir(parents=True, exist_ok=True)
            (root / "c2" / "src" / "alpha" / "child.rs").write_text(
                "pub fn c() { super::a(); }\n", encoding="utf-8"
            )
            (root / "c2" / "src" / "beta.rs").write_text(
                "pub fn b() { self::super::alpha::a(); }\n", encoding="utf-8"
            )
            self.assertEqual(find_module_cycles(root, ["c2"]), {})
            self.assertEqual(
                find_module_cycles(root, ["c2"], include_inline_relative=True),
                {"c2": [["alpha", "beta"]]},
            )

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
            #[cfg(any(test, feature = "test-util"))]
            mod test_util {
                use crate::fake_any_test::G;
            }
            #[cfg(all(unix, test))]
            mod unix_tests {
                use crate::fake_unix_test::H;
            }
            #[cfg(all(unix, not(test)))]
            mod unix_prod {
                use crate::real_not_test::I;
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
        self.assertNotIn("fake_any_test", stripped)
        self.assertNotIn("fake_unix_test", stripped)
        self.assertNotIn("'", stripped)
        self.assertIn("use crate::real_not_test::I;", stripped)
        self.assertIn("use crate::real_mod::E;", stripped)

    def test_cycles_path_attr_extraction_and_resolution(self) -> None:
        from workspace_graph.cycles import (
            _extract_path_mod_decls,
            _resolve_module_map,
            _resolve_target_module,
            find_module_cycles,
        )

        src = textwrap.dedent(
            """\
            // #[path = "commented.rs"] mod commented;
            /* #[path = "block.rs"] mod block; */
            let s = r#"#[path = "raw_str.rs"] mod raw_str;"#;
            #[path = "dispatch.rs"]
            mod dispatch;
            #[path = "sub/extra.rs"]
            #[cfg(unix)]
            pub(super) mod extra;
            #[path = r"raw_path.rs"] mod raw_path;
            #[cfg(test)]
            #[path = "tests.rs"]
            mod tests;
            """
        )
        self.assertEqual(
            _extract_path_mod_decls(src),
            [
                ("dispatch.rs", "dispatch"),
                ("sub/extra.rs", "extra"),
                ("raw_path.rs", "raw_path"),
            ],
        )

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            session = root / "c" / "src" / "inet" / "session"
            session.mkdir(parents=True)
            (root / "c" / "Cargo.toml").write_text('[package]\nname = "c"\n', encoding="utf-8")
            (root / "c" / "src" / "lib.rs").write_text("mod inet;\n", encoding="utf-8")
            (root / "c" / "src" / "inet" / "mod.rs").write_text("mod session;\n", encoding="utf-8")
            (session / "mod.rs").write_text("mod registry;\nmod other;\n", encoding="utf-8")
            (session / "registry.rs").write_text(
                '#[path = "dispatch.rs"]\n'
                "mod dispatch;\n"
                "pub use dispatch::on_packet;\n"
                "pub struct SessionRegistry;\n",
                encoding="utf-8",
            )
            (session / "dispatch.rs").write_text(
                "use super::SessionRegistry;\npub fn on_packet() {}\n", encoding="utf-8"
            )
            (session / "other.rs").write_text("pub struct Other;\n", encoding="utf-8")

            # Verify dispatch.rs maps to inet::session::registry::dispatch and super:: hits registry.
            default_mods = {
                (root / "c" / "src" / "lib.rs").resolve(): "",
                (root / "c" / "src" / "inet" / "mod.rs").resolve(): "inet",
                (session / "mod.rs").resolve(): "inet::session",
                (session / "registry.rs").resolve(): "inet::session::registry",
                (session / "dispatch.rs").resolve(): "inet::session::dispatch",
                (session / "other.rs").resolve(): "inet::session::other",
            }
            raw_texts = {p: p.read_text(encoding="utf-8") for p in default_mods}
            resolved = _resolve_module_map(default_mods, raw_texts)
            dispatch_key = (session / "dispatch.rs").resolve()
            self.assertEqual(resolved[dispatch_key], "inet::session::registry::dispatch")
            known = {m for m in resolved.values() if m}
            self.assertEqual(
                _resolve_target_module(
                    "inet::session::registry::dispatch", "super", "SessionRegistry", known
                ),
                "inet::session::registry",
            )
            self.assertEqual(
                _resolve_target_module(
                    "inet::session::registry::dispatch", "super", "super::other::Other", known
                ),
                "inet::session::other",
            )

            # Standard parent/child #[path] pair with relative `use dispatch::...` stays acyclic.
            self.assertEqual(find_module_cycles(root, ["c"]), {})

            # Sibling/cross-tree cycle through #[path] module is caught with true module path.
            (session / "other.rs").write_text(
                "use crate::inet::session::registry::dispatch::on_packet;\npub struct Other;\n",
                encoding="utf-8",
            )
            (session / "dispatch.rs").write_text(
                "use super::SessionRegistry;\n"
                "use super::super::other::Other;\n"
                "pub fn on_packet() {}\n",
                encoding="utf-8",
            )
            self.assertEqual(
                find_module_cycles(root, ["c"]),
                {"c": [["inet::session::other", "inet::session::registry::dispatch"]]},
            )

            # Missing target and test #[path] declarations are ignored gracefully.
            (session / "registry.rs").write_text(
                '#[path = "missing.rs"]\nmod missing;\n'
                '#[path = "dispatch.rs"]\nmod dispatch;\n'
                "pub struct SessionRegistry;\n",
                encoding="utf-8",
            )
            (session / "dispatch.rs").write_text(
                "use super::SessionRegistry;\npub fn on_packet() {}\n", encoding="utf-8"
            )
            (session / "other.rs").write_text("pub struct Other;\n", encoding="utf-8")
            self.assertEqual(find_module_cycles(root, ["c"]), {})

    def test_cycles_self_and_relative_child_imports(self) -> None:
        from workspace_graph.cycles import _resolve_target_module, find_module_cycles

        known = {"tls", "tls::mint", "tls::stream", "other"}
        self.assertEqual(
            _resolve_target_module("tls", "self", "mint::Cert", known),
            "tls::mint",
        )
        self.assertEqual(
            _resolve_target_module("tls", "self", "stream::TlsStream", known),
            "tls::stream",
        )

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            src = root / "c" / "src"
            (src / "parent").mkdir(parents=True)
            (root / "c" / "Cargo.toml").write_text('[package]\nname = "c"\n', encoding="utf-8")
            (src / "lib.rs").write_text("mod parent;\n", encoding="utf-8")

            # Facade re-export (`pub(crate) use child::...`) must not trigger a false-positive cycle.
            (src / "parent.rs").write_text(
                "mod child;\npub(crate) use child::Helper;\npub struct Parent;\n",
                encoding="utf-8",
            )
            (src / "parent" / "child.rs").write_text(
                "use super::Parent;\npub struct Helper;\n", encoding="utf-8"
            )
            self.assertEqual(find_module_cycles(root, ["c"]), {})

            # Private bare child-module import (`use child::...`) is standard parent/child delegation.
            (src / "parent.rs").write_text(
                "mod child;\nuse child::Helper;\npub struct Parent;\n",
                encoding="utf-8",
            )
            self.assertEqual(find_module_cycles(root, ["c"]), {})

            # Private `use self::child::...` import is also standard parent/child delegation.
            (src / "parent.rs").write_text(
                "mod child;\nuse self::child::Helper;\npub struct Parent;\n",
                encoding="utf-8",
            )
            self.assertEqual(find_module_cycles(root, ["c"]), {})

            # `pub use self::child::...` facade re-export stays acyclic.
            (src / "parent.rs").write_text(
                "mod child;\npub use self::child::Helper;\npub struct Parent;\n",
                encoding="utf-8",
            )
            self.assertEqual(find_module_cycles(root, ["c"]), {})

            # `use self::super::...` navigating to a sibling module MUST still detect a real cycle.
            (src / "sibling.rs").write_text(
                "use self::super::parent::Parent;\npub struct Sibling;\n",
                encoding="utf-8",
            )
            (src / "lib.rs").write_text("mod parent;\nmod sibling;\n", encoding="utf-8")
            (src / "parent.rs").write_text(
                "mod child;\nuse self::super::sibling::Sibling;\npub struct Parent;\n",
                encoding="utf-8",
            )
            self.assertEqual(
                find_module_cycles(root, ["c"]),
                {"c": [["parent", "sibling"]]},
            )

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

    def test_classify_target_cfg_compound_expressions(self) -> None:
        from workspace_graph.graph import classify_target_cfg

        cases = [
            ("cfg(windows)", "windows"),
            ("cfg(unix)", "unix"),
            ("cfg(not(unix))", "windows"),
            ("cfg(not(windows))", "unix"),
            ("cfg(any(windows, unix))", "always"),
            ("cfg(all(windows, not(unix)))", "windows"),
            ("cfg(all(unix, not(windows)))", "unix"),
            ('cfg(target_os = "windows")', "windows"),
            ('cfg(target_os = "linux")', "unix"),
            ('cfg(all(windows, target_arch = "x86_64"))', "windows"),
            ('cfg(target_arch = "x86_64")', "always"),
            ('cfg(not(target_os = "windows"))', "unix"),
            ('cfg(not(target_os = "linux"))', "windows"),
            ('cfg(any(target_os = "linux", target_os = "macos"))', "unix"),
            ('cfg(all(target_os != "windows", target_arch = "x86_64"))', "unix"),
            ('cfg(target_os != "windows")', "unix"),
            ('cfg(not(any(unix, target_os = "macos")))', "windows"),
            ('cfg(any(windows, target_arch = "x86_64"))', "always"),
            ("cfg(all(windows, unix))", "always"),
            ("x86_64-pc-windows-msvc", "windows"),
            ("x86_64-unknown-linux-gnu", "unix"),
        ]
        for expr, expected in cases:
            with self.subTest(expr=expr):
                self.assertEqual(classify_target_cfg(expr), expected)

    def test_tier1_and_tier2b_subranks_enforced(self) -> None:
        from dataclasses import replace

        from workspace_graph import check_dev_tier_direction, check_tier_direction, load_workspace

        g = load_workspace()
        self.assertEqual(check_tier_direction(g), [])
        self.assertEqual(check_dev_tier_direction(g), [])
        core, hook_rt, vk_layer = (g.find_member(n) for n in ("core", "hook_rt", "vk_layer"))
        hook_input, hook_window, hook_saves = (
            g.find_member(n) for n in ("hook_input", "hook_window", "hook_saves")
        )
        assert core and hook_rt and vk_layer and hook_input and hook_window and hook_saves

        # Tier 1: core -> hook_rt forbidden; vk_layer must remain isolated.
        bad_t1 = replace(g, deps={**g.deps, core: g.deps[core] | frozenset({hook_rt})})
        self.assertTrue(any("higher Tier 1 sub-rank" in e for e in check_tier_direction(bad_t1)))
        bad_vk = replace(g, deps={**g.deps, vk_layer: g.deps[vk_layer] | frozenset({core})})
        self.assertTrue(any("isolated/sibling Tier 1" in e for e in check_tier_direction(bad_vk)))
        # Tier 2b: hook_input -> hook_window and hook_window -> hook_saves forbidden.
        up_2b = g.deps[hook_input] | frozenset({hook_window})
        bad_2b = replace(g, deps={**g.deps, hook_input: up_2b})
        self.assertTrue(any("higher Tier 2b sub-rank" in e for e in check_tier_direction(bad_2b)))
        dev_saves = g.dev_deps.get(hook_window, frozenset()) | frozenset({hook_saves})
        bad_dev = replace(g, dev_deps={**g.dev_deps, hook_window: dev_saves})
        errs_dev = check_dev_tier_direction(bad_dev)
        self.assertTrue(any("higher Tier 2b sub-rank" in e for e in errs_dev))


if __name__ == "__main__":
    unittest.main()
