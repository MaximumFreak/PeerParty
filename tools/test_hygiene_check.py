#!/usr/bin/env python3
"""Unit tests for tools/hygiene_check.py core, CI, parity, and workspace checks."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import re
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402
import workspace_graph as wg  # noqa: E402


class HygieneCheckTests(unittest.TestCase):
    def test_check_architecture_map_detects_missing_and_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            with (
                mock.patch("workspace_graph.load_workspace"),
                mock.patch(
                    "workspace_graph.render_architecture_map", return_value="# Map\nexpected\n"
                ),
            ):
                missing = hc.check_architecture_map(root)
                self.assertEqual(len(missing), 1)
                self.assertIn("Missing", missing[0])

                map_file = root / "docs" / "architecture-map.md"
                map_file.parent.mkdir(parents=True)
                map_file.write_text("# Map\nstale\n", encoding="utf-8")
                stale = hc.check_architecture_map(root)
                self.assertEqual(len(stale), 1)
                self.assertIn("Stale", stale[0])

                map_file.write_text("# Map\nexpected\n", encoding="utf-8")
                self.assertEqual(hc.check_architecture_map(root), [])

    def test_tighten_baseline_help_mentions_all_three_baselines(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            with self.assertRaises(SystemExit) as ctx:
                hc.main(["--help"])
        self.assertEqual(ctx.exception.code, 0)
        help_text = buf.getvalue()
        self.assertIn("file_size_baseline.json", help_text)
        self.assertIn("fn_size_baseline.json", help_text)
        self.assertIn("unsafe_safety_baseline.json", help_text)

    def _setup_catalog_repo(
        self,
        root: pathlib.Path,
        *,
        catalog_rs: str,
        hub_mod_rs: str,
        detect_rs: str,
        design_md: str,
    ) -> None:
        (root / "crates" / "core" / "protocol" / "src").mkdir(parents=True)
        (root / "crates" / "hooks" / "hook" / "src" / "hub").mkdir(parents=True)
        (root / "crates" / "hooks" / "hook" / "src" / "watch").mkdir(parents=True)
        (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
            catalog_rs, encoding="utf-8"
        )
        (root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs").write_text(
            hub_mod_rs, encoding="utf-8"
        )
        (root / "crates" / "core" / "protocol" / "src" / "detect.rs").write_text(
            detect_rs, encoding="utf-8"
        )
        (root / "crates" / "hooks" / "hook" / "src" / "watch" / "sdk.rs").write_text(
            "pub enum Sdk {\n    Alpha,\n}\n"
            "pub fn label(sdk: Sdk) -> &'static str {\n"
            '    match sdk { Sdk::Alpha => "alpha" }\n'
            "}\n"
            "pub fn is_anticheat(path: &str) -> bool {\n"
            "    peerparty_protocol::catalog::is_anticheat_name(path)\n"
            "}\n",
            encoding="utf-8",
        )
        (root / "docs").mkdir(exist_ok=True)
        (root / "docs" / "design.md").write_text(design_md, encoding="utf-8")

    def test_check_catalog_sync_clean_and_detects_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._setup_catalog_repo(
                root,
                catalog_rs=(
                    "pub const SDKS: &[SdkEntry] = &[\n"
                    "    SdkEntry {\n"
                    '        layer: Some("alpha"),\n'
                    "        uses_https: true,\n"
                    '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                    "    },\n"
                    "    SdkEntry {\n"
                    '        layer: Some("beta"),\n'
                    "        is_lobby_carrier: true,\n"
                    '        ..sdk("beta", "Beta", env::MODE_BETA, AutoProbe::None)\n'
                    "    },\n"
                    "];\n"
                    "pub const LAYERS: &[LayerEntry] = &[\n"
                    '    service("alpha", true),\n'
                    '    service("beta", true),\n'
                    "];\n"
                ),
                hub_mod_rs=(
                    "pub static DNS: &[&DnsService] = &[\n    &crate::alpha::DNS,\n];\n"
                    "pub static HTTPS: &[&HttpsService] = &[\n    &crate::alpha::HTTPS,\n];\n"
                    "pub static SCHANNEL: &[&SchannelService] = &[\n    &crate::alpha::SCHANNEL,\n];\n"
                    "pub static INVITES: &[&InviteCarrier] = &[\n    &crate::beta::INVITES,\n];\n"
                ),
                detect_rs=(
                    "pub enum DetectedSdk {\n    Alpha,\n    Beta,\n}\n"
                    "impl DetectedSdk {\n"
                    "    pub const ALL: &[DetectedSdk] = &[\n"
                    "        DetectedSdk::Alpha,\n        DetectedSdk::Beta,\n    ];\n"
                    "    pub fn layer(self) -> &'static str {\n"
                    "        match self {\n"
                    '            DetectedSdk::Alpha => "alpha",\n'
                    '            DetectedSdk::Beta => "beta",\n'
                    "        }\n"
                    "    }\n"
                    "}\n"
                ),
                design_md="## Front ends\n\n### Alpha (`hook_alpha/`)\n\n### Beta (`hook_beta/`)\n",
            )
            self.assertEqual(hc.check_catalog_sync(root), [])

            (root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs").write_text(
                "pub static DNS: &[&DnsService] = &[\n    &crate::ghost::DNS,\n];\n"
                "pub static HTTPS: &[&HttpsService] = &[];\n"
                "pub static SCHANNEL: &[&SchannelService] = &[\n    &crate::alpha::SCHANNEL,\n];\n"
                "pub static INVITES: &[&InviteCarrier] = &[];\n",
                encoding="utf-8",
            )
            (root / "docs" / "design.md").write_text(
                "## Front ends\n\n### Alpha (`hook_alpha/`)\n",
                encoding="utf-8",
            )
            errs = hc.check_catalog_sync(root)
            self.assertTrue(any("HTTPS missing" in e and "alpha" in e for e in errs), errs)
            self.assertTrue(any("DNS has unknown" in e and "ghost" in e for e in errs), errs)
            self.assertTrue(any("SCHANNEL has `alpha`" in e for e in errs), errs)
            self.assertTrue(any("INVITES missing" in e and "beta" in e for e in errs), errs)
            self.assertTrue(any("docs/design.md" in e and "beta" in e for e in errs), errs)

    def test_check_catalog_sync_ignores_commented_out_fields_and_braces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._setup_catalog_repo(
                root,
                catalog_rs=(
                    "pub const SDKS: &[SdkEntry] = &[\n"
                    "    SdkEntry {\n"
                    '        layer: Some("alpha"),\n'
                    "        // uses_https: true,\n"
                    "        // is_lobby_carrier: true,\n"
                    "        // stray closing bracket ]\n"
                    '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                    "    },\n"
                    "];\n"
                    "pub const LAYERS: &[LayerEntry] = &[\n"
                    '    service("alpha", true),\n'
                    '    // service("ghost", true),\n'
                    "];\n"
                ),
                hub_mod_rs=(
                    "pub static DNS: &[&DnsService] = &[];\n"
                    "pub static HTTPS: &[&HttpsService] = &[];\n"
                    "pub static SCHANNEL: &[&SchannelService] = &[];\n"
                    "pub static INVITES: &[&InviteCarrier] = &[];\n"
                ),
                detect_rs=(
                    "pub enum DetectedSdk {\n    Alpha,\n    // Ghost,\n}\n"
                    "impl DetectedSdk {\n"
                    "    pub const ALL: &[DetectedSdk] = &[\n"
                    "        DetectedSdk::Alpha,\n"
                    "    ];\n"
                    "    pub fn layer(self) -> &'static str {\n"
                    "        match self {\n"
                    '            DetectedSdk::Alpha => "alpha",\n'
                    "        }\n"
                    "    }\n"
                    "}\n"
                ),
                design_md="## Front ends\n\n### Alpha (`hook_alpha/`)\n",
            )
            self.assertEqual(hc.check_catalog_sync(root), [])

            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                "pub const SDKS: &[SdkEntry] = &[\n"
                "    SdkEntry {\n"
                '        layer: Some("alpha"),\n'
                "        // uses_https: true,\n"
                "        // is_lobby_carrier: true,\n"
                "        // stray closing bracket ]\n"
                '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                "    },\n"
                "];\n"
                "pub const LAYERS: &[LayerEntry] = &[\n"
                '    service("alpha", true),\n'
                '    service("legacy", false),\n'
                "];\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook_legacy").mkdir(parents=True)
            layer_errs = hc.check_catalog_sync(root)
            self.assertTrue(
                any(
                    "missing documentation heading for SDK layer `legacy`" in e for e in layer_errs
                ),
                layer_errs,
            )

    def test_check_catalog_sync_split_front_ends(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._setup_catalog_repo(
                root,
                catalog_rs=(
                    "pub const SDKS: &[SdkEntry] = &[\n"
                    "    SdkEntry {\n"
                    '        layer: Some("alpha"),\n'
                    '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                    "    },\n"
                    "    SdkEntry {\n"
                    '        layer: Some("beta"),\n'
                    '        ..sdk("beta", "Beta", env::MODE_BETA, AutoProbe::None)\n'
                    "    },\n"
                    "];\n"
                    "pub const LAYERS: &[LayerEntry] = &[\n"
                    '    service("alpha", true),\n'
                    '    service("beta", true),\n'
                    "];\n"
                ),
                hub_mod_rs=(
                    "pub static DNS: &[&DnsService] = &[];\n"
                    "pub static HTTPS: &[&HttpsService] = &[];\n"
                    "pub static SCHANNEL: &[&SchannelService] = &[];\n"
                    "pub static INVITES: &[&InviteCarrier] = &[];\n"
                ),
                detect_rs=(
                    "pub enum DetectedSdk {\n    Alpha,\n    Beta,\n}\n"
                    "impl DetectedSdk {\n"
                    "    pub const ALL: &[DetectedSdk] = &[\n"
                    "        DetectedSdk::Alpha,\n        DetectedSdk::Beta,\n    ];\n"
                    "    pub fn layer(self) -> &'static str {\n"
                    "        match self {\n"
                    '            DetectedSdk::Alpha => "alpha",\n'
                    '            DetectedSdk::Beta => "beta",\n'
                    "        }\n"
                    "    }\n"
                    "}\n"
                ),
                design_md="## Front ends\n\nSee [front-ends](design/front-ends/).\n",
            )
            fe = root / "docs" / "design" / "front-ends"
            fe.mkdir(parents=True)
            (fe / "group-a.md").write_text("### Alpha (`hook_alpha/`)\n", encoding="utf-8")
            (fe / "group-b.md").write_text("### Beta (`hook_beta/`)\n", encoding="utf-8")
            self.assertEqual(hc.check_catalog_sync(root), [])

            (fe / "group-b.md").unlink()
            errs = hc.check_catalog_sync(root)
            self.assertTrue(
                any("docs/design/front-ends/" in e and "beta" in e for e in errs),
                errs,
            )

    def test_check_workspace_parity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            ws_rs = root / "crates" / "app" / "app" / "build_support" / "workspace.rs"
            ws_rs.parent.mkdir(parents=True)
            ws_rs.write_text(
                'const ROOT_WATCH_FILES: &[&str] = &["Cargo.toml", "vendor"];\n',
                encoding="utf-8",
            )
            members = ["crates/app/app", "crates/core/base", "crates/hooks/hook_demo"]
            with (
                mock.patch("workspace_graph.APP_MEMBERS", frozenset({"app"})),
                mock.patch("workspace_graph.TIER0_MEMBERS", ("base",)),
                mock.patch("workspace_graph.TIER3_MEMBERS", ("host", "hook")),
                mock.patch("workspace_graph.LINUX_ONLY_MEMBERS", frozenset()),
                mock.patch("workspace_graph.LINUX_HOOK_TEST_MEMBERS", frozenset({"hook_demo"})),
                mock.patch("workspace_graph.HOOK_ROOT_FILES", ("Cargo.toml",)),
                mock.patch("workspace_graph.SANITIZER_COV_APP_PREFIXES", ("crates/app/app/",)),
                mock.patch(
                    "workspace_graph.SANITIZER_CORE_MEMBERS",
                    ("crates/core/base", "crates/core/core"),
                ),
            ):
                self.assertEqual(
                    hc.check_workspace_parity(root, [*members, "crates/core/core"]), []
                )

            with (
                mock.patch("workspace_graph.APP_MEMBERS", frozenset({"app", "missing_app"})),
                mock.patch("workspace_graph.TIER0_MEMBERS", ("base", "missing_t0")),
                mock.patch("workspace_graph.TIER3_MEMBERS", ("host", "hook")),
                mock.patch("workspace_graph.LINUX_ONLY_MEMBERS", frozenset()),
                mock.patch("workspace_graph.LINUX_HOOK_TEST_MEMBERS", frozenset({"hook_demo"})),
                mock.patch("workspace_graph.HOOK_ROOT_FILES", ("Cargo.toml",)),
                mock.patch("workspace_graph.SANITIZER_COV_APP_PREFIXES", ("crates/app/app/",)),
                mock.patch("workspace_graph.SANITIZER_CORE_MEMBERS", ("crates/core/base",)),
            ):
                missing_errs = hc.check_workspace_parity(root, [*members, "crates/app/missing_app"])
                self.assertTrue(
                    any(
                        "SANITIZER_COV_APP_PREFIXES missing" in e and "missing_app" in e
                        for e in missing_errs
                    ),
                    missing_errs,
                )
                self.assertTrue(
                    any(
                        "SANITIZER_CORE_MEMBERS missing" in e and "missing_t0" in e and "core" in e
                        for e in missing_errs
                    ),
                    missing_errs,
                )

            with (
                mock.patch("workspace_graph.APP_MEMBERS", frozenset({"app", "ghost_app"})),
                mock.patch("workspace_graph.TIER0_MEMBERS", ("base",)),
                mock.patch("workspace_graph.TIER3_MEMBERS", ("host", "hook")),
                mock.patch("workspace_graph.LINUX_ONLY_MEMBERS", frozenset({"app", "ghost_linux"})),
                mock.patch(
                    "workspace_graph.LINUX_HOOK_TEST_MEMBERS",
                    frozenset({"hook_demo", "hook_ghost", "base"}),
                ),
                mock.patch("workspace_graph.HOOK_ROOT_FILES", ("Cargo.toml", "Cargo.lock")),
                mock.patch(
                    "workspace_graph.SANITIZER_COV_APP_PREFIXES",
                    ("crates/app/app/", "crates/app/ghost/", "crates/core/base/"),
                ),
                mock.patch(
                    "workspace_graph.SANITIZER_CORE_MEMBERS",
                    (
                        "crates/core/base",
                        "crates/core/ghost",
                        "crates/app/app",
                    ),
                ),
            ):
                errs = hc.check_workspace_parity(root, members)
                self.assertTrue(
                    any("stale APP_MEMBERS" in e and "ghost_app" in e for e in errs), errs
                )
                self.assertTrue(
                    any("stale LINUX_ONLY_MEMBERS" in e and "ghost_linux" in e for e in errs), errs
                )
                self.assertTrue(any("overlap" in e and "app" in e for e in errs), errs)
                self.assertTrue(
                    any(
                        "LINUX_HOOK_TEST_MEMBERS" in e and "hook_ghost" in e and "base" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "stale SANITIZER_COV_APP_PREFIXES" in e and "crates/app/ghost" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "SANITIZER_COV_APP_PREFIXES entries not in APP_MEMBERS" in e
                        and "crates/core/base" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "stale SANITIZER_CORE_MEMBERS" in e and "crates/core/ghost" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "SANITIZER_CORE_MEMBERS entries outside TIER0_MEMBERS + core" in e
                        and "crates/app/app" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any("ROOT_WATCH_FILES" in e and "Cargo.lock" in e for e in errs), errs
                )

    def test_check_repo_collect_all_and_json_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/core/demo"]\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nlicense = "MIT"\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src" / "lib.rs").write_text(
                "#![forbid(unsafe_code)]\npub fn f() {}\n", encoding="utf-8"
            )
            (root / "CONTRIBUTING.md").write_text(
                "Bad `crates/core/demo/src/missing.rs`.\n", encoding="utf-8"
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                violations = hc.check_repo(root, check_git_tracked=False, as_json=True)
            payload = json.loads(buf.getvalue())
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["violations"], violations)
            rules = {v["rule"] for v in payload["violations"]}
            self.assertIn("required-files", rules)
            self.assertIn("doc-paths", rules)
            for v in payload["violations"]:
                self.assertEqual(
                    set(v.keys()), {"rule", "file", "line", "message", "fix_cmd", "severity"}
                )
                self.assertEqual(v["severity"], "error")
            doc_v = next(v for v in payload["violations"] if v["rule"] == "doc-paths")
            self.assertEqual(doc_v["file"], "CONTRIBUTING.md")
            self.assertEqual(doc_v["line"], 1)

    def test_check_script_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tools = root / "tools"
            tools.mkdir()
            (tools / "ok.ps1").write_text("# crates\\app\\app\\build.rs\n", encoding="utf-8")
            (tools / "bad.ps1").write_text("# see launcher\\build.rs\n", encoding="utf-8")
            (tools / "bad.py").write_text('PATH = "launcher/src/main.rs"\n', encoding="utf-8")
            (tools / "test_fixture.py").write_text('FIXTURE = "launcher/src/"\n', encoding="utf-8")
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any("tools/bad.ps1:1" in e for e in errs), errs)
            self.assertTrue(any("tools/bad.py:1" in e for e in errs), errs)

    def test_check_script_paths_scans_tools_hygiene_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hdir = root / "tools" / "hygiene"
            hdir.mkdir(parents=True)
            (hdir / "sample.py").write_text('REF = "launcher/src/app.rs"\n', encoding="utf-8")
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("tools/hygiene/sample.py:1", errs[0])

    def test_check_script_paths_scans_workspace_graph_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wg_dir = root / "tools" / "workspace_graph"
            wg_dir.mkdir(parents=True)
            (wg_dir / "helper.py").write_text('REF = "launcher/build.rs"\n', encoding="utf-8")
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("tools/workspace_graph/helper.py:1", errs[0])

    def test_check_script_paths_scans_justfile_and_githooks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "justfile").write_text("bad:\n    cat launcher/src/main.rs\n", encoding="utf-8")
            hooks = root / ".githooks"
            hooks.mkdir()
            (hooks / "pre-push").write_text("#!/bin/sh\ncat launcher/build.rs\n", encoding="utf-8")
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any("justfile:2" in e for e in errs), errs)
            self.assertTrue(any(".githooks/pre-push:2" in e for e in errs), errs)

    def test_hygiene_exports_check_agents_nextest_profile(self) -> None:
        import hygiene

        self.assertIn("check_agents_nextest_profile", hygiene.__all__)
        self.assertTrue(callable(hygiene.check_agents_nextest_profile))

    def test_prose_crate_count_guards(self) -> None:
        from hygiene import agents_checks, doc_checks

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            members = ["crates/core/protocol", "crates/hooks/hook_demo"]
            (root / "Cargo.toml").write_text(
                f"[workspace]\nmembers = {json.dumps(members)}\n",
                encoding="utf-8",
            )
            for m, name in (
                ("crates/core/protocol", "peerparty_protocol"),
                ("crates/hooks/hook_demo", "peerparty_hook_demo"),
            ):
                p = root / m
                p.mkdir(parents=True)
                (p / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\n',
                    encoding="utf-8",
                )
            (root / "AGENTS.md").write_text(
                "The workspace has 2 crates.\nScoped guides (2 crates).\n",
                encoding="utf-8",
            )
            (root / "docs").mkdir()
            (root / "docs" / "design.md").write_text(
                "Includes 1 Tier 2c crates total.\n",
                encoding="utf-8",
            )
            self.assertEqual(agents_checks.check_agents_crate_count(root), [])
            self.assertEqual(doc_checks.check_design_tier2c_count(root), [])

            (root / "AGENTS.md").write_text(
                "The workspace has 99 crates.\n",
                encoding="utf-8",
            )
            (root / "docs" / "design.md").write_text(
                "Includes 42 Tier 2c crates total.\n",
                encoding="utf-8",
            )
            agents_errs = agents_checks.check_agents_crate_count(root)
            design_errs = doc_checks.check_design_tier2c_count(root)
            self.assertEqual(len(agents_errs), 1)
            self.assertIn("99 crates", agents_errs[0])
            self.assertIn("2 crates", agents_errs[0])
            self.assertEqual(len(design_errs), 1)
            self.assertIn("42 Tier 2c crates", design_errs[0])
            self.assertIn("1 Tier 2c crates", design_errs[0])

    def test_check_agents_guide_sync(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            a = root / "crates" / "core" / "alpha" / "AGENTS.md"
            b = root / "crates" / "app" / "beta" / "AGENTS.md"
            a.parent.mkdir(parents=True)
            b.parent.mkdir(parents=True)
            a.write_text("# alpha\n", encoding="utf-8")
            b.write_text("# beta\n", encoding="utf-8")
            arch_map = root / "docs" / "architecture-map.md"
            arch_map.parent.mkdir(parents=True)
            arch_map.write_text(
                "| `crates/core/alpha` | `alpha` | `forbid` | — | 0 | `crates/core/alpha/AGENTS.md` |\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_guide_sync(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("crates/app/beta/AGENTS.md", errs[0])

            arch_map.write_text(
                "| `crates/core/alpha` | `alpha` | `forbid` | — | 0 | `crates/core/alpha/AGENTS.md` |\n"
                "| `crates/app/beta` | `beta` | `forbid` | — | 0 | `crates/app/beta/AGENTS.md` |\n"
                "| `crates/app/ghost` | `ghost` | `forbid` | — | 0 | `crates/app/ghost/AGENTS.md` |\n",
                encoding="utf-8",
            )
            stale_errs = hc.check_agents_guide_sync(root)
            self.assertEqual(len(stale_errs), 1, stale_errs)
            self.assertIn("crates/app/ghost/AGENTS.md", stale_errs[0])
            self.assertIn("stale", stale_errs[0])

            arch_map.write_text(
                "| `crates/core/alpha` | `alpha` | `forbid` | — | 0 | `crates/core/alpha/AGENTS.md` |\n"
                "| `crates/app/beta` | `beta` | `forbid` | — | 0 | `crates/app/beta/AGENTS.md` |\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_agents_guide_sync(root), [])

            a.write_text(
                "# alpha\n"
                "- `cargo nextest run --locked -p alpha`\n"
                "```sh\n"
                "cargo nextest run --locked -p alpha\n"
                "cargo nextest run --profile ci --locked -p alpha\n"
                "```\n",
                encoding="utf-8",
            )
            nextest_errs = hc.check_agents_guide_sync(root)
            self.assertEqual(len(nextest_errs), 2, nextest_errs)
            self.assertTrue(all("missing --profile ci" in e for e in nextest_errs), nextest_errs)
            self.assertTrue(any("AGENTS.md:2:" in e for e in nextest_errs), nextest_errs)
            self.assertTrue(any("AGENTS.md:4:" in e for e in nextest_errs), nextest_errs)

            a.write_text(
                "# alpha\n"
                "- `cargo nextest run --profile ci --locked -p peerparty_core`\n"
                "- `cargo nextest run --profile ci --test-threads 6 --locked -p peerparty_core`\n",
                encoding="utf-8",
            )
            core_errs = hc.check_agents_guide_sync(root)
            self.assertEqual(len(core_errs), 1, core_errs)
            self.assertIn("missing --test-threads 6", core_errs[0])

    def test_check_repo_emits_non_empty_fix_cmd_for_all_rules(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/core/demo"]\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nlicense = "MIT"\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src" / "lib.rs").write_text(
                "#![forbid(unsafe_code)]\npub fn f() {}\n", encoding="utf-8"
            )
            (root / "CONTRIBUTING.md").write_text(
                "Bad `crates/core/demo/src/missing.rs`.\n", encoding="utf-8"
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                violations = hc.check_repo(root, check_git_tracked=False, as_json=True)
            self.assertTrue(violations)
            payload = json.loads(buf.getvalue())
            for v in payload["violations"]:
                self.assertTrue(v["fix_cmd"].strip(), f"Empty fix_cmd for rule {v['rule']}")

    def test_check_repo_records_tier_direction_loader_errors(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/core/demo"]\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nlicense = "MIT"\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src" / "lib.rs").write_text(
                "#![forbid(unsafe_code)]\npub fn f() {}\n", encoding="utf-8"
            )
            with mock.patch(
                "workspace_graph.load_workspace", side_effect=ValueError("bad manifest")
            ):
                violations = hc.check_repo(root, check_git_tracked=False, as_json=True)
            tier_vs = [v for v in violations if v["rule"] == "tier-direction"]
            self.assertEqual(len(tier_vs), 1, tier_vs)
            self.assertIn("ValueError: bad manifest", str(tier_vs[0]["message"]))

    def test_root_default_unified_with_workspace_graph(self) -> None:
        self.assertIs(hc.ROOT_DEFAULT, wg.ROOT_DEFAULT)

    def test_check_py_file_sizes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tools = root / "tools"
            sub = tools / "sub"
            pycache = tools / "__pycache__"
            sub.mkdir(parents=True)
            pycache.mkdir(parents=True)
            (tools / "ok.py").write_text("x = 1\n" * 5, encoding="utf-8")
            (sub / "too_big.py").write_text("x = 1\n" * 12, encoding="utf-8")
            (tools / "test_big.py").write_text("x = 1\n" * 20, encoding="utf-8")
            (pycache / "cached.py").write_text("x = 1\n" * 20, encoding="utf-8")

            errs = hc.check_py_file_sizes(root, max_lines=10)
            self.assertEqual(
                errs,
                [
                    "tools/sub/too_big.py: 12 lines exceeds limit of 10 (split module under tools/)",
                    "tools/test_big.py: 20 lines exceeds limit of 10 (split module under tools/)",
                ],
            )
            self.assertEqual(hc.check_py_file_sizes(root, max_lines=20), [])

    def test_check_crate_cycles_reports_cycles(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            with mock.patch(
                "workspace_graph.load_workspace", return_value=mock.Mock()
            ) as load_mock:
                with mock.patch("workspace_graph.find_crate_cycles", return_value=[]):
                    self.assertEqual(hc.check_crate_cycles(root), [])
                load_mock.assert_called_once()
                with mock.patch(
                    "workspace_graph.find_crate_cycles",
                    return_value=[["alpha", "beta"]],
                ):
                    errs = hc.check_crate_cycles(root, graph=mock.Mock())
                    self.assertEqual(errs, ["Crate dependency cycle: alpha <-> beta"])

    def test_check_module_cycles_ratchet(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tools = root / "tools"
            tools.mkdir()
            bp = tools / "module_cycles_baseline.json"
            members = ["crates/core/demo"]

            # Missing baseline files (both sibling/cross-module and parent-child).
            missing_errs = hc.check_module_cycles(root, members)
            self.assertEqual(len(missing_errs), 2)
            self.assertIn("baseline file missing", missing_errs[0])
            self.assertIn("parent_child_cycles_baseline.json", missing_errs[1])
            (tools / "parent_child_cycles_baseline.json").write_text("{}", encoding="utf-8")

            # Clean match against baseline (ratchet mode).
            bp.write_text(
                json.dumps({"demo": [["a", "b"]]}),
                encoding="utf-8",
            )

            def _clean_cycles(*_a: object, **kw: object) -> dict[str, list[list[str]]]:
                return {} if kw.get("include_parent_child") else {"demo": [["b", "a"]]}

            with mock.patch("workspace_graph.find_module_cycles", side_effect=_clean_cycles):
                self.assertEqual(
                    hc.check_module_cycles(root, members, require_empty_baseline=False),
                    [],
                )
                empty_errs = hc.check_module_cycles(root, members)
                self.assertEqual(len(empty_errs), 1)
                self.assertIn("baseline must remain empty", empty_errs[0])

            # Newly introduced cycle rejected.
            def _new_cycles(*_a: object, **kw: object) -> dict[str, list[list[str]]]:
                return {} if kw.get("include_parent_child") else {"demo": [["a", "b"], ["c", "d"]]}

            with mock.patch("workspace_graph.find_module_cycles", side_effect=_new_cycles):
                errs = hc.check_module_cycles(root, members, require_empty_baseline=False)
                self.assertEqual(len(errs), 1)
                self.assertIn("new intra-crate module cycle c <-> d", errs[0])

            # Stale baseline entry rejected.
            with mock.patch(
                "workspace_graph.find_module_cycles",
                return_value={},
            ):
                errs = hc.check_module_cycles(root, members, require_empty_baseline=False)
                self.assertEqual(len(errs), 1)
                self.assertIn("stale cycle entry in demo: a <-> b", errs[0])

    def test_check_doc_paths_bare_rs_on_crate_src_line(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "scan" / "src"
            nested = src / "saves"
            nested.mkdir(parents=True)
            (src / "scan.rs").write_text("// ok\n", encoding="utf-8")
            (nested / "fs_ops.rs").write_text("// ok\n", encoding="utf-8")
            (root / "crates" / "app" / "scan" / "AGENTS.md").write_text(
                "- `crates/app/scan/src/scan.rs`, `fs_ops.rs`, `ghost.rs`: discovery.\n"
                "- No prefix here: `ignored_bare.rs`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/app/scan"])
            self.assertEqual(
                errs,
                ["crates/app/scan/AGENTS.md:1: broken path `ghost.rs`"],
            )

    def test_check_doc_index_completeness_checks_design_and_usage(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "design").mkdir(parents=True)
            (root / "docs" / "usage").mkdir(parents=True)
            (root / "docs" / "design" / "linked.md").write_text("# Linked\n", encoding="utf-8")
            (root / "docs" / "design" / "unlinked.md").write_text("# Unlinked\n", encoding="utf-8")
            (root / "docs" / "usage" / "guide.md").write_text("# Guide\n", encoding="utf-8")
            (root / "docs" / "usage" / "missing.md").write_text("# Missing\n", encoding="utf-8")
            (root / "docs" / "README.md").write_text(
                "- [linked.md](design/linked.md)\n- [guide.md](usage/guide.md)\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_index_completeness(root)
            self.assertEqual(
                errs,
                [
                    "docs/README.md: unindexed design doc `docs/design/unlinked.md`",
                    "docs/README.md: unindexed usage guide `docs/usage/missing.md`",
                ],
            )

    def test_check_doc_index_completeness_recursive_and_top_level(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "design" / "front-ends").mkdir(parents=True)
            (root / "docs" / "usage" / "nested").mkdir(parents=True)
            (root / "docs" / "top-linked.md").write_text("# Top linked\n", encoding="utf-8")
            (root / "docs" / "top-missing.md").write_text("# Top missing\n", encoding="utf-8")
            (root / "docs" / "design" / "front-ends" / "linked.md").write_text(
                "# Linked\n", encoding="utf-8"
            )
            (root / "docs" / "design" / "front-ends" / "missing.md").write_text(
                "# Missing\n", encoding="utf-8"
            )
            (root / "docs" / "usage" / "nested" / "sub.md").write_text("# Sub\n", encoding="utf-8")
            (root / "docs" / "README.md").write_text(
                "- [top-linked.md](top-linked.md)\n- [linked.md](design/front-ends/linked.md)\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_index_completeness(root)
            self.assertEqual(
                errs,
                [
                    "docs/README.md: unindexed doc `docs/top-missing.md`",
                    "docs/README.md: unindexed design doc `docs/design/front-ends/missing.md`",
                    "docs/README.md: unindexed usage guide `docs/usage/nested/sub.md`",
                ],
            )

    def test_log_or_note_re_matches_throttled_gap_and_log_module_calls(self) -> None:
        for line in (
            'log_throttled!("peer {}", addr);',
            'log_gap!("missing {}", addr);',
            'log::line(format_args!("peer {}", addr));',
            'log::gap(format_args!("missing {}", addr));',
        ):
            self.assertIsNotNone(hc.LOG_OR_NOTE_RE.search(line), line)

    def test_check_last_error_guard_multiline_and_typed_discard(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                "fn bad_multiline() {\n"
                "    let _ =\n"
                "        LastErrorGuard::new();\n"
                "}\n"
                "fn bad_typed() {\n"
                "    let _: LastErrorGuard = LastErrorGuard::new();\n"
                "}\n"
                "fn ok_bound() {\n"
                "    let _g =\n"
                "        LastErrorGuard::new();\n"
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_last_error_guard(root, ["crates/hooks/hook_demo"])
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any(":3:" in e for e in errs), errs)
            self.assertTrue(any(":6:" in e for e in errs), errs)

    def test_stale_script_path_and_doc_path_ext_regexes(self) -> None:
        for bad in (
            "launcher/src/main.rs",
            "launcher_ui/build.rs",
            "app/src/main.rs",
        ):
            self.assertIsNotNone(hc.STALE_SCRIPT_PATH_RE.search(bad), bad)
        for ext in ("bat", "cmd", "spv", "mjs"):
            self.assertIsNotNone(re.search(hc.DOC_PATH_EXT_RE, f"tools/demo.{ext}"), ext)

    def test_workspace_checks_reexports_ci_checks(self) -> None:
        from hygiene import ci_checks, workspace_checks

        self.assertIs(workspace_checks.check_ci_image_tags, ci_checks.check_ci_image_tags)
        self.assertIs(workspace_checks.check_nightly_pins, ci_checks.check_nightly_pins)
        self.assertEqual(workspace_checks.NIGHTLY_PIN_WORKFLOWS, ci_checks.NIGHTLY_PIN_WORKFLOWS)
        self.assertIs(workspace_checks.NIGHTLY_PIN_RE, ci_checks.NIGHTLY_PIN_RE)

    def test_check_tool_versions_toml_checks_mypy_doc_pins(self) -> None:
        from hygiene import ci_checks

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            gh = root / ".github"
            gh.mkdir()
            (gh / "tool-versions.toml").write_text(
                '[tools.mypy]\nversion = "2.5.0"\nlocations = []\n',
                encoding="utf-8",
            )
            (root / "AGENTS.md").write_text("Install `mypy==2.5.0`.\n", encoding="utf-8")
            (root / "CONTRIBUTING.md").write_text("Install `mypy==2.5.0`.\n", encoding="utf-8")
            (root / "pyproject.toml").write_text("# pip install mypy==2.5.0\n", encoding="utf-8")
            self.assertEqual(ci_checks._check_tool_versions_toml(root, "", []), [])

            (root / "AGENTS.md").write_text("Install `mypy==2.4.0`.\n", encoding="utf-8")
            (root / "CONTRIBUTING.md").write_text("Install `mypy==2.3.0`.\n", encoding="utf-8")
            (root / "pyproject.toml").write_text("# pip install mypy==2.2.0\n", encoding="utf-8")
            errs = ci_checks._check_tool_versions_toml(root, "", [])
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("AGENTS.md:1" in e and "2.4.0" in e for e in errs), errs)
            self.assertTrue(any("CONTRIBUTING.md:1" in e and "2.3.0" in e for e in errs), errs)
            self.assertTrue(any("pyproject.toml:1" in e and "2.2.0" in e for e in errs), errs)

    def test_check_hook_cache_key_parity(self) -> None:
        from hygiene import ci_checks

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                "key: hooks-testexe-v5-x64-abc\nkey: hooks-testexe-v5-${{ matrix.arch }}-def\n",
                encoding="utf-8",
            )
            (wf / "nightly.yml").write_text(
                "key: hooks-testexe-v5-x86-abc\n",
                encoding="utf-8",
            )
            self.assertEqual(ci_checks.check_hook_cache_key_parity(root), [])

            (wf / "nightly.yml").write_text(
                "key: hooks-testexe-v4-x86-abc\n",
                encoding="utf-8",
            )
            errs = ci_checks.check_hook_cache_key_parity(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("nightly.yml:1", errs[0])
            self.assertIn("hooks-testexe-v4-", errs[0])
            self.assertIn("hooks-testexe-v5-", errs[0])

            (wf / "nightly.yml").write_text(
                "key: hooks-testexe-v5-abc\n",
                encoding="utf-8",
            )
            errs = ci_checks.check_hook_cache_key_parity(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("no hooks-testexe-vN- cache key found", errs[0])

    def test_check_action_sha_pinning(self) -> None:
        from hygiene import ci_checks

        sha = "3d3c42e5aac5ba805825da76410c181273ba90b1"
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            act = root / ".github" / "actions" / "demo"
            wf.mkdir(parents=True)
            act.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                f"steps:\n  - uses: actions/checkout@{sha} # v7\n"
                "  - uses: ./.github/actions/demo\n",
                encoding="utf-8",
            )
            (act / "action.yml").write_text(
                f"runs:\n  steps:\n    - uses: owner/repo/sub@{sha}\n",
                encoding="utf-8",
            )
            self.assertEqual(ci_checks.check_action_sha_pinning(root), [])

            (wf / "ci.yml").write_text(
                "steps:\n  - uses: actions/checkout@v4\n"
                "  - uses: actions/setup-node@1234567\n"
                "  - uses: ./.github/actions/demo\n",
                encoding="utf-8",
            )
            errs = ci_checks.check_action_sha_pinning(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any("ci.yml:2" in e and "actions/checkout@v4" in e for e in errs), errs)
            self.assertTrue(
                any("ci.yml:3" in e and "actions/setup-node@1234567" in e for e in errs), errs
            )

    def test_env_lit_re_matches_raw_strings_without_false_positives(self) -> None:
        self.assertIsNotNone(hc.ENV_LIT_RE.search('std::env::var("PEERPARTY_FOO")'))
        m = hc.ENV_LIT_RE.search('std::env::var(r"PEERPARTY_RAW")')
        self.assertIsNotNone(m)
        assert m is not None
        self.assertEqual(m.group(0), 'r"PEERPARTY_RAW"')
        mh = hc.ENV_LIT_RE.search('std::env::var(r#"PEERPARTY_HASH"#)')
        self.assertIsNotNone(mh)
        assert mh is not None
        self.assertEqual(mh.group(0), 'r#"PEERPARTY_HASH"#')
        self.assertIsNone(hc.ENV_LIT_RE.search('env!("PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('option_env!("PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('option_env!(r"PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('env!(r"PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('env!(r#"PEERPARTY_FOO"#)'))
        self.assertIsNone(hc.ENV_LIT_RE.search('option_env!(r#"PEERPARTY_FOO"#)'))
        self.assertIsNone(hc.ENV_LIT_RE.search('env!(r##"PEERPARTY_FOO"##)'))


if __name__ == "__main__":
    unittest.main()
