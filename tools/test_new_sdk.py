#!/usr/bin/env python3
"""Unit tests for tools/new_sdk.py golden BaaS hook scaffolder."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import sys
import tempfile
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import new_sdk  # noqa: E402
import workspace_graph as wg  # noqa: E402


class NewSdkTests(unittest.TestCase):
    def test_validate_slug_accepts_and_rejects(self) -> None:
        self.assertEqual(new_sdk.validate_slug("acme_net"), "acme_net")
        for bad in ["", "Acme", "hook_acme", "123sdk", "acme-net", "../evil"]:
            with self.assertRaises(ValueError, msg=bad):
                new_sdk.validate_slug(bad)
        for kw in ["async", "crate", "fn", "gen", "match", "mod", "self", "type", "try", "yield"]:
            with self.assertRaisesRegex(ValueError, "reserved keyword", msg=kw):
                new_sdk.validate_slug(kw)

    def test_validate_display_rejects_blank(self) -> None:
        self.assertEqual(new_sdk.validate_display("  Acme SDK  "), "Acme SDK")
        for bad in ["", "   ", "\t\n"]:
            with self.assertRaisesRegex(ValueError, "display name", msg=repr(bad)):
                new_sdk.validate_display(bad)

    def test_dry_run_writes_nothing_and_prints_checklist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "acme",
                        "--display",
                        "Acme Net",
                        "--root",
                        str(root),
                        "--dry-run",
                    ]
                )
            self.assertEqual(rc, 0)
            self.assertFalse((root / "crates" / "hooks" / "hook_acme").exists())
            out = buf.getvalue()
            self.assertIn("Would create: crates/hooks/hook_acme/AGENTS.md", out)
            self.assertIn("Would create: crates/hooks/hook_acme/Cargo.toml", out)
            self.assertIn("Would create: crates/hooks/hook_acme/src/lib.rs", out)
            self.assertIn("Would create: crates/hooks/hook_acme/src/acme/mod.rs", out)
            self.assertIn("Would create: crates/hooks/hook_acme/src/acme/config.rs", out)
            self.assertIn("Would create: crates/hooks/hook_acme/src/acme/state.rs", out)
            self.assertIn("Would create: crates/hooks/hook_acme/src/acme/http.rs", out)
            self.assertIn("Would create: crates/hooks/hook_acme/src/acme/tests.rs", out)
            for item in [
                "Cargo.toml",
                "crates/core/protocol/src/catalog.rs",
                "crates/hooks/hook/src/hub/mod.rs",
                "crates/hooks/hook/src/watch/sdk.rs",
                "crates/app/scan/src/compat.rs",
                "docs/design/front-ends/*.md",
                "### Acme Net (`crates/hooks/hook_acme/src/acme/`)",
                "docs/env-vars.md",
                "PEERPARTY_MODE_ACME",
                "AGENTS.md",
                "Scoped subsystem guides (N crates)",
                "docs/design.md",
                "docs/architecture-map.md",
                "python3 tools/verify.py  # or `just verify`",
            ]:
                self.assertIn(item, out)

    def test_scaffolds_expected_files_and_invariants(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "acme_cloud",
                        "--display",
                        "Acme Cloud",
                        "--root",
                        str(root),
                    ]
                )
            self.assertEqual(rc, 0)

            crate = root / "crates" / "hooks" / "hook_acme_cloud"
            expected = [
                "AGENTS.md",
                "Cargo.toml",
                "src/lib.rs",
                "src/acme_cloud/mod.rs",
                "src/acme_cloud/config.rs",
                "src/acme_cloud/state.rs",
                "src/acme_cloud/http.rs",
                "src/acme_cloud/tests.rs",
            ]
            for rel in expected:
                self.assertTrue((crate / rel).is_file(), f"missing {rel}")

            agents_md = (crate / "AGENTS.md").read_text(encoding="utf-8")
            self.assertIn("# `hook_acme_cloud` Subsystem Guide", agents_md)
            self.assertIn("## Key Modules", agents_md)
            self.assertIn("## Invariants", agents_md)
            self.assertIn(
                "#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable))]",
                agents_md,
            )
            self.assertIn("## Verification", agents_md)

            cargo = (crate / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn('name = "peerparty_hook_acme_cloud"', cargo)
            self.assertIn('peerparty_base = { path = "../../core/base" }', cargo)
            self.assertNotIn("peerparty_core =", cargo)
            self.assertNotIn("peerparty_protocol =", cargo)
            self.assertIn("# Add peerparty_core or peerparty_protocol when needed.", cargo)
            self.assertIn("rust-version.workspace = true", cargo)
            self.assertIn("[lints]\nworkspace = true", cargo)
            self.assertIn('features = ["test-util"]', cargo)

            lib_rs = (crate / "src/lib.rs").read_text(encoding="utf-8")
            self.assertIn("#![forbid(unsafe_code)]", lib_rs)
            self.assertIn(
                "#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable))]",
                lib_rs,
            )
            self.assertIn("#![deny(missing_docs)]", lib_rs)
            self.assertIn("peerparty_hook_rt::baas_hook_prelude!(log, sys, util);", lib_rs)
            self.assertIn("mod acme_cloud;", lib_rs)
            self.assertNotIn("\npub mod config;", lib_rs)
            self.assertIn(
                "peerparty_hook_rt::baas_conformance_test!(crate::handle);",
                lib_rs,
            )

            mod_rs = (crate / "src/acme_cloud/mod.rs").read_text(encoding="utf-8")
            self.assertIn('pub const SESSION_NS: &str = "acme_cloud.session";', mod_rs)

            config_rs = (crate / "src/acme_cloud/config.rs").read_text(encoding="utf-8")
            self.assertIn("peerparty_protocol::env::ACME_CLOUD_HOSTS", config_rs)

            http_rs = (crate / "src/acme_cloud/http.rs").read_text(encoding="utf-8")
            self.assertIn("Json::u64(", http_rs)
            self.assertNotIn("Json::num(", http_rs)
            self.assertIn("lower.split('/').any(", http_rs)
            self.assertNotIn('lower.contains(&format!("/', http_rs)

            state_rs = (crate / "src/acme_cloud/state.rs").read_text(encoding="utf-8")
            self.assertIn("peerparty_base::sync::traced::Mutex", state_rs)
            self.assertIn("lock_ordered(", state_rs)
            self.assertIn("pub(crate) fn reset_for_test()", state_rs)
            self.assertNotIn("STATE.lock().map(", state_rs)
            self.assertNotIn("if let Ok(mut s) = STATE.lock()", state_rs)
            self.assertNotIn("std::sync::Mutex", state_rs)

            tests_rs = (crate / "src/acme_cloud/tests.rs").read_text(encoding="utf-8")
            self.assertIn("static TEST_LOCK: Mutex<()>", tests_rs)
            self.assertIn("state::reset_for_test();", tests_rs)

            # Refuse overwriting existing files unless --force is passed.
            err_buf = io.StringIO()
            with contextlib.redirect_stderr(err_buf):
                rc_dup = new_sdk.main(
                    [
                        "--name",
                        "acme_cloud",
                        "--display",
                        "Acme Cloud",
                        "--root",
                        str(root),
                    ]
                )
            self.assertEqual(rc_dup, 2)
            self.assertIn("crates/hooks/hook_acme_cloud/AGENTS.md", err_buf.getvalue())
            self.assertIn("refusing to overwrite", err_buf.getvalue())

            # --force allows regeneration.
            with contextlib.redirect_stdout(io.StringIO()):
                rc_force = new_sdk.main(
                    [
                        "--name",
                        "acme_cloud",
                        "--display",
                        "Acme Cloud",
                        "--root",
                        str(root),
                        "--force",
                    ]
                )
            self.assertEqual(rc_force, 0)

    def test_json_output_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "acme_json",
                        "--display",
                        "Acme Json",
                        "--root",
                        str(root),
                        "--dry-run",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertEqual(set(payload.keys()), {"created_files", "checklist"})
            self.assertIn("crates/hooks/hook_acme_json/Cargo.toml", payload["created_files"])
            self.assertIn(
                "### Acme Json (`crates/hooks/hook_acme_json/src/acme_json/`)", payload["checklist"]
            )

    def _make_wiring_repo(self, root: pathlib.Path) -> None:
        (root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/hooks/hook_alpha", "crates/hooks/hook_omega", "crates/core/base"]\n',
            encoding="utf-8",
        )
        hook_cargo = root / "crates" / "hooks" / "hook" / "Cargo.toml"
        hook_cargo.parent.mkdir(parents=True)
        hook_cargo.write_text(
            "[dependencies]\n"
            'peerparty_hook_alpha = { path = "../hook_alpha" }\n'
            'peerparty_hook_omega = { path = "../hook_omega" }\n',
            encoding="utf-8",
        )
        hook_lib = root / "crates" / "hooks" / "hook" / "src" / "lib.rs"
        hook_lib.parent.mkdir(parents=True)
        hook_lib.write_text(
            "// The SDK layers.\nmod alpha;\nmod omega;\n// new_sdk:hook-mod-end\n\nfn end() {}\n",
            encoding="utf-8",
        )
        env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
        env_rs.parent.mkdir(parents=True)
        env_rs.write_text(
            'pub const MODE_PREFIX: &str = "PEERPARTY_MODE_";\n'
            "/// Mode override for Alpha.\n"
            'pub const MODE_ALPHA: &str = "PEERPARTY_MODE_ALPHA";\n'
            "/// Mode override for Omega.\n"
            'pub const MODE_OMEGA: &str = "PEERPARTY_MODE_OMEGA";\n'
            "/// Mode override for Steam player ID handling.\n"
            'pub const MODE_STEAMID: &str = "PEERPARTY_MODE_STEAMID";\n',
            encoding="utf-8",
        )
        catalog_rs = root / "crates" / "core" / "protocol" / "src" / "catalog.rs"
        catalog_rs.write_text(
            "pub const SDKS: &[SdkEntry] = &[\n"
            "    // new_sdk:sdk-entry-end\n"
            "    // Whether the game gets a SteamID of its own\n"
            '    SdkEntry { ..sdk("steamid", "Steam ID", env::MODE_STEAMID, AutoProbe::None) },\n'
            "];\n"
            "pub const LAYERS: &[LayerEntry] = &[\n"
            "    // new_sdk:layer-entry-end\n"
            "    // The game's own SteamID for this PC\n"
            '    LayerEntry { on_game_page: false, ..service("steamown", false) },\n'
            "];\n",
            encoding="utf-8",
        )
        env_doc = root / "docs" / "env-vars.md"
        env_doc.parent.mkdir(parents=True)
        env_doc.write_text(
            "| Constant | Variable | Purpose |\n"
            "| --- | --- | --- |\n"
            "| `MODE_PREFIX` | `PEERPARTY_MODE_` | Prefix for per-SDK mode overrides. |\n"
            "| `MODE_ALPHA` | `PEERPARTY_MODE_ALPHA` | Mode override for Alpha. |\n"
            "| `MODE_OMEGA` | `PEERPARTY_MODE_OMEGA` | Mode override for Omega. |\n"
            "| `MODE_STEAMID` | `PEERPARTY_MODE_STEAMID` | Mode override for Steam player ID handling. |\n",
            encoding="utf-8",
        )
        wg_graph = root / "tools" / "workspace_graph" / "graph.py"
        wg_graph.parent.mkdir(parents=True)
        wg_graph.write_text(
            "LINUX_HOOK_TEST_MEMBERS = frozenset(\n"
            "    {\n"
            '        "hook_rt",\n'
            '        "hook_alpha",\n'
            '        "hook_omega",\n'
            "    }\n"
            ")\n",
            encoding="utf-8",
        )
        agents_md = root / "AGENTS.md"
        agents_md.write_text(
            "# Working on PeerParty\n\n"
            "## Layout\n\n"
            "The workspace has 3 crates grouped under `crates/`.\n\n"
            "Scoped subsystem guides (3 crates) live beside each crate as `crates/*/*/AGENTS.md`\n"
            "and are indexed in `docs/architecture-map.md`.\n",
            encoding="utf-8",
        )
        design_md = root / "docs" / "design.md"
        design_md.write_text(
            "and other SDK layers (2 Tier 2c crates total in `crates/hooks/hook_*/`)\n",
            encoding="utf-8",
        )

    def test_wire_dry_run_does_not_modify_existing_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            orig_cargo = (root / "Cargo.toml").read_text(encoding="utf-8")
            orig_env_doc = (root / "docs" / "env-vars.md").read_text(encoding="utf-8")
            orig_agents = (root / "AGENTS.md").read_text(encoding="utf-8")
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "beta",
                        "--display",
                        "Beta SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--dry-run",
                    ]
                )
            self.assertEqual(rc, 0)
            self.assertEqual((root / "Cargo.toml").read_text(encoding="utf-8"), orig_cargo)
            self.assertEqual(
                (root / "docs" / "env-vars.md").read_text(encoding="utf-8"), orig_env_doc
            )
            self.assertEqual((root / "AGENTS.md").read_text(encoding="utf-8"), orig_agents)
            out = buf.getvalue()
            self.assertIn("Would wire: Cargo.toml", out)
            self.assertIn("Would wire: crates/hooks/hook/Cargo.toml", out)
            self.assertNotIn("Would wire: crates/hooks/hook/src/lib.rs", out)
            self.assertIn("deferred by `--wire` until the shim exists", out)
            self.assertIn("Would wire: crates/core/protocol/src/env.rs", out)
            self.assertIn("Would wire: crates/core/protocol/src/catalog.rs", out)
            self.assertIn("Would wire: tools/workspace_graph/graph.py", out)
            self.assertIn("Would wire: docs/env-vars.md", out)
            self.assertIn("Would wire: AGENTS.md", out)
            self.assertIn("Remaining domain-specific steps", out)
            self.assertIn("`catalog-sync`", out)
            self.assertIn("`cargo-machete`", out)

    def test_wire_applies_edits_and_is_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "beta",
                        "--display",
                        "Beta SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertIs(payload["requires_manual_steps"], True)
            self.assertEqual(
                payload["wired_files"],
                [
                    "Cargo.toml",
                    "crates/hooks/hook/Cargo.toml",
                    "crates/core/protocol/src/env.rs",
                    "crates/core/protocol/src/catalog.rs",
                    "tools/workspace_graph/graph.py",
                    "docs/env-vars.md",
                    "AGENTS.md",
                    "docs/design.md",
                ],
            )
            graph_text = (root / "tools" / "workspace_graph" / "graph.py").read_text(
                encoding="utf-8"
            )
            self.assertIn('"hook_beta",', graph_text)
            self.assertLess(graph_text.index('"hook_alpha"'), graph_text.index('"hook_beta"'))
            self.assertLess(graph_text.index('"hook_beta"'), graph_text.index('"hook_omega"'))
            self.assertEqual(
                (root / "Cargo.toml").read_text(encoding="utf-8"),
                '[workspace]\nmembers = ["crates/hooks/hook_alpha", "crates/hooks/hook_beta", "crates/hooks/hook_omega", "crates/core/base"]\n',
            )
            self.assertIn(
                'peerparty_hook_beta = { path = "../hook_beta" }',
                (root / "crates/hooks/hook/Cargo.toml").read_text(encoding="utf-8"),
            )
            self.assertNotIn(
                "mod beta;",
                (root / "crates/hooks/hook/src/lib.rs").read_text(encoding="utf-8"),
            )
            # Once the shim file exists, re-running wire_workspace registers `mod beta;`.
            (root / "crates/hooks/hook/src/beta.rs").write_text("// shim\n", encoding="utf-8")
            self.assertEqual(
                new_sdk.wire_workspace(root, "beta", "Beta SDK"),
                ["crates/hooks/hook/src/lib.rs"],
            )
            self.assertIn(
                "mod alpha;\nmod beta;\nmod omega;",
                (root / "crates/hooks/hook/src/lib.rs").read_text(encoding="utf-8"),
            )
            env_rs_text = (root / "crates/core/protocol/src/env.rs").read_text(encoding="utf-8")
            self.assertIn(
                '/// Mode override for Beta SDK.\npub const MODE_BETA: &str = "PEERPARTY_MODE_BETA";',
                env_rs_text,
            )
            self.assertIn(
                '/// Mode override for Omega.\npub const MODE_OMEGA: &str = "PEERPARTY_MODE_OMEGA";',
                env_rs_text,
            )
            self.assertLess(env_rs_text.index("MODE_ALPHA"), env_rs_text.index("MODE_BETA"))
            self.assertLess(env_rs_text.index("MODE_BETA"), env_rs_text.index("MODE_OMEGA"))
            cat_text = (root / "crates/core/protocol/src/catalog.rs").read_text(encoding="utf-8")
            self.assertIn('layer: Some("beta")', cat_text)
            self.assertIn('..service("beta", false)', cat_text)

            env_doc = (root / "docs" / "env-vars.md").read_text(encoding="utf-8")
            self.assertIn(
                "| `MODE_BETA` | `PEERPARTY_MODE_BETA` | Mode override for Beta SDK. |", env_doc
            )
            self.assertLess(env_doc.index("MODE_ALPHA"), env_doc.index("MODE_BETA"))
            self.assertLess(env_doc.index("MODE_BETA"), env_doc.index("MODE_OMEGA"))

            agents_text = (root / "AGENTS.md").read_text(encoding="utf-8")
            self.assertIn("The workspace has 4 crates", agents_text)
            self.assertIn("Scoped subsystem guides (4 crates)", agents_text)
            self.assertNotIn("`crates/hooks/hook_beta/AGENTS.md`", agents_text)

            # Re-running wire_workspace is a no-op.
            self.assertEqual(new_sdk.wire_workspace(root, "beta", "Beta SDK"), [])
            self.assertIn(
                "3 Tier 2c crates total",
                (root / "docs" / "design.md").read_text(encoding="utf-8"),
            )

            # Even when Cargo.toml is already wired, a stale docs/design.md count is corrected.
            design_path = root / "docs" / "design.md"
            design_path.write_text(
                "and other SDK layers (99 Tier 2c crates total in `crates/hooks/hook_*/`)\n",
                encoding="utf-8",
            )
            self.assertEqual(
                new_sdk.wire_workspace(root, "beta", "Beta SDK"),
                ["docs/design.md"],
            )
            self.assertIn("3 Tier 2c crates total", design_path.read_text(encoding="utf-8"))

            # Even when AGENTS.md already lists the guide, stale workspace crate counts
            # are detected by _docs_already_in_sync and self-healed on re-run.
            agents_path = root / "AGENTS.md"
            agents_path.write_text(
                agents_path.read_text(encoding="utf-8")
                .replace("The workspace has 4 crates", "The workspace has 99 crates")
                .replace(
                    "Scoped subsystem guides (4 crates)", "Scoped subsystem guides (99 crates)"
                ),
                encoding="utf-8",
            )
            self.assertNotIn(
                "AGENTS.md",
                new_sdk._docs_already_in_sync(root, "beta", dry_run=False),
            )
            self.assertEqual(
                new_sdk.wire_workspace(root, "beta", "Beta SDK"),
                ["AGENTS.md"],
            )
            self.assertIn("The workspace has 4 crates", agents_path.read_text(encoding="utf-8"))
            self.assertIn(
                "Scoped subsystem guides (4 crates)", agents_path.read_text(encoding="utf-8")
            )

            # Re-running main --wire --force when docs/design.md is already in sync
            # suppresses the false-positive manual checklist item.
            buf_rerun = io.StringIO()
            with contextlib.redirect_stdout(buf_rerun):
                rc_rerun = new_sdk.main(
                    [
                        "--name",
                        "beta",
                        "--display",
                        "Beta SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--force",
                        "--json",
                    ]
                )
            self.assertEqual(rc_rerun, 0)
            rerun_payload = json.loads(buf_rerun.getvalue())
            self.assertEqual(rerun_payload["wired_files"], [])
            self.assertNotIn("docs/env-vars.md:", rerun_payload["checklist"])
            self.assertNotIn("AGENTS.md:", rerun_payload["checklist"])
            self.assertNotIn("docs/design.md:", rerun_payload["checklist"])
            self.assertIn("python3 tools/verify.py", rerun_payload["checklist"])

            in_sync = new_sdk._docs_already_in_sync(root, "beta", dry_run=False)
            self.assertIn("docs/env-vars.md", in_sync)
            self.assertIn("AGENTS.md", in_sync)
            self.assertIn("docs/design.md", in_sync)

            # format_remaining_checklist also suppresses docs/architecture-map.md when in_sync.
            suppressed = new_sdk.format_remaining_checklist(
                "beta",
                "Beta SDK",
                [],
                in_sync={
                    "docs/env-vars.md",
                    "AGENTS.md",
                    "docs/design.md",
                    "docs/architecture-map.md",
                },
            )
            self.assertNotIn("docs/env-vars.md:", suppressed)
            self.assertNotIn("AGENTS.md:", suppressed)
            self.assertNotIn("docs/design.md:", suppressed)
            self.assertNotIn("docs/architecture-map.md:", suppressed)

    def test_wire_derives_agents_crate_count_from_cargo_toml(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            agents_path = root / "AGENTS.md"
            agents_path.write_text(
                agents_path.read_text(encoding="utf-8")
                .replace("The workspace has 3 crates", "The workspace has 99 crates")
                .replace(
                    "Scoped subsystem guides (3 crates)", "Scoped subsystem guides (99 crates)"
                ),
                encoding="utf-8",
            )
            wired = new_sdk.wire_workspace(root, "beta", "Beta SDK")
            self.assertIn("AGENTS.md", wired)
            agents_text = agents_path.read_text(encoding="utf-8")
            self.assertIn("The workspace has 4 crates", agents_text)
            self.assertIn("Scoped subsystem guides (4 crates)", agents_text)
            self.assertNotIn("100 crates", agents_text)

    def test_wire_dry_run_keeps_architecture_map_in_checklist(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            map_path = root / "docs" / "architecture-map.md"
            map_path.write_text("# current map\n", encoding="utf-8")

            with (
                mock.patch.object(wg, "load_workspace", return_value={}),
                mock.patch.object(wg, "render_architecture_map", return_value="# current map\n"),
            ):
                self.assertNotIn(
                    "docs/architecture-map.md",
                    new_sdk._docs_already_in_sync(root, "beta", dry_run=True),
                )
                self.assertIn(
                    "docs/architecture-map.md",
                    new_sdk._docs_already_in_sync(root, "beta", dry_run=False),
                )
                buf = io.StringIO()
                with contextlib.redirect_stdout(buf):
                    rc = new_sdk.main(
                        [
                            "--name",
                            "beta",
                            "--display",
                            "Beta SDK",
                            "--root",
                            str(root),
                            "--wire",
                            "--dry-run",
                            "--json",
                        ]
                    )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertIn("docs/architecture-map.md", payload["wired_files"])
            self.assertNotIn("docs/architecture-map.md:", payload["checklist"])

    def test_wire_warns_to_stderr_when_anchor_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hook_lib = root / "crates" / "hooks" / "hook" / "src" / "lib.rs"
            hook_lib.parent.mkdir(parents=True)
            hook_lib.write_text("// No anchor comment here\n", encoding="utf-8")
            (hook_lib.parent / "gamma.rs").write_text("// shim\n", encoding="utf-8")
            err_buf = io.StringIO()
            with contextlib.redirect_stderr(err_buf):
                wired = new_sdk.wire_workspace(root, "gamma", "Gamma SDK")
            self.assertEqual(wired, [])
            self.assertIn("WARN: --wire skipped crates/hooks/hook/src/lib.rs", err_buf.getvalue())
            self.assertIn("// new_sdk:hook-mod-end", err_buf.getvalue())
            self.assertIn(
                "WARN: --wire skipped Cargo.toml: anchor not found (target file missing)",
                err_buf.getvalue(),
            )

    def test_wire_finds_all_anchors_in_live_repo(self) -> None:
        repo_root = pathlib.Path(__file__).resolve().parent.parent
        slug = "zzz_anchor_probe"
        display = "ZZZ Anchor Probe"
        err_buf = io.StringIO()
        with contextlib.redirect_stderr(err_buf):
            wired = new_sdk.wire_workspace(repo_root, slug, display, dry_run=True)
        self.assertEqual(err_buf.getvalue(), "", f"missing anchors: {err_buf.getvalue()}")
        self.assertIn("crates/core/protocol/src/catalog.rs", wired)
        hook_lib_text = (repo_root / "crates" / "hooks" / "hook" / "src" / "lib.rs").read_text(
            encoding="utf-8"
        )
        self.assertIsNotNone(new_sdk._insert_hook_lib_mod(hook_lib_text, slug))

    def test_scaffolded_crate_passes_indexing_slicing_policy(self) -> None:
        import hygiene_check as hc

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            with contextlib.redirect_stdout(io.StringIO()):
                rc = new_sdk.main(
                    [
                        "--name",
                        "acme_lint",
                        "--display",
                        "Acme Lint",
                        "--root",
                        str(root),
                    ]
                )
            self.assertEqual(rc, 0)
            errs = hc.check_indexing_slicing_policy(root, ["crates/hooks/hook_acme_lint"])
            self.assertEqual(errs, [], errs)

    def test_json_mode_emits_errors_to_stdout_and_suppresses_stderr_warnings(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hook_lib = root / "crates" / "hooks" / "hook" / "src" / "lib.rs"
            hook_lib.parent.mkdir(parents=True)
            hook_lib.write_text("// no anchor\n", encoding="utf-8")
            (hook_lib.parent / "delta.rs").write_text("// shim\n", encoding="utf-8")

            # Missing anchor with --wire --json must not write plain text to stderr.
            out_buf = io.StringIO()
            err_buf = io.StringIO()
            with contextlib.redirect_stdout(out_buf), contextlib.redirect_stderr(err_buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "delta",
                        "--display",
                        "Delta SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--dry-run",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 0)
            self.assertEqual(err_buf.getvalue(), "")
            payload = json.loads(out_buf.getvalue())
            self.assertEqual(payload["wired_files"], [])
            self.assertTrue(payload.get("warnings"), payload)
            self.assertTrue(
                any("crates/hooks/hook/src/lib.rs" in w for w in payload["warnings"]),
                payload["warnings"],
            )

            # Whitespace-only --display emits JSON error to stdout.
            bad_out = io.StringIO()
            bad_err = io.StringIO()
            with contextlib.redirect_stdout(bad_out), contextlib.redirect_stderr(bad_err):
                rc_bad = new_sdk.main(
                    [
                        "--name",
                        "delta",
                        "--display",
                        "   ",
                        "--root",
                        str(root),
                        "--json",
                    ]
                )
            self.assertEqual(rc_bad, 2)
            self.assertEqual(bad_err.getvalue(), "")
            self.assertIn("display name", json.loads(bad_out.getvalue())["error"])

            # Missing required flags with --json emits JSON ErrorResult to stdout and exits 2.
            miss_out = io.StringIO()
            miss_err = io.StringIO()
            with (
                contextlib.redirect_stdout(miss_out),
                contextlib.redirect_stderr(miss_err),
                self.assertRaises(SystemExit) as miss_cm,
            ):
                new_sdk.main(["--json"])
            self.assertEqual(miss_cm.exception.code, 2)
            self.assertEqual(miss_err.getvalue(), "")
            miss_payload = json.loads(miss_out.getvalue())
            self.assertEqual(set(miss_payload.keys()), {"error"})
            self.assertIn("required", miss_payload["error"])

            # Unknown flag with --json emits JSON ErrorResult to stdout and exits 2.
            unk_out = io.StringIO()
            unk_err = io.StringIO()
            with (
                contextlib.redirect_stdout(unk_out),
                contextlib.redirect_stderr(unk_err),
                self.assertRaises(SystemExit) as unk_cm,
            ):
                new_sdk.main(["--name", "delta", "--display", "Delta", "--unknown-flag", "--json"])
            self.assertEqual(unk_cm.exception.code, 2)
            self.assertEqual(unk_err.getvalue(), "")
            unk_payload = json.loads(unk_out.getvalue())
            self.assertEqual(set(unk_payload.keys()), {"error"})
            self.assertIn("unrecognized arguments", unk_payload["error"])

    def test_scaffold_rolls_back_on_mid_loop_failure(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            existing_agents = root / "crates" / "hooks" / "hook_roll" / "AGENTS.md"
            existing_agents.parent.mkdir(parents=True)
            existing_agents.write_text("ORIGINAL\n", encoding="utf-8")

            real_write_text = pathlib.Path.write_text
            calls = 0

            def failing_write(self_path, *args, **kwargs):
                nonlocal calls
                calls += 1
                if calls == 3:
                    raise OSError("disk full")
                return real_write_text(self_path, *args, **kwargs)

            with mock.patch.object(pathlib.Path, "write_text", failing_write):
                with self.assertRaises(OSError):
                    new_sdk.scaffold(root, "roll", "Roll SDK", force=True)

            self.assertEqual(existing_agents.read_text(encoding="utf-8"), "ORIGINAL\n")
            self.assertFalse((root / "crates" / "hooks" / "hook_roll" / "Cargo.toml").exists())

    def test_wire_workspace_rolls_back_on_mid_loop_failure(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            orig_cargo = (root / "Cargo.toml").read_text(encoding="utf-8")
            orig_hook_cargo = (root / "crates" / "hooks" / "hook" / "Cargo.toml").read_text(
                encoding="utf-8"
            )

            real_write_text = pathlib.Path.write_text
            calls = 0

            def failing_write(self_path, *args, **kwargs):
                nonlocal calls
                calls += 1
                if calls == 2:
                    raise OSError("simulated failure")
                return real_write_text(self_path, *args, **kwargs)

            with mock.patch.object(pathlib.Path, "write_text", failing_write):
                with self.assertRaises(OSError):
                    new_sdk.wire_workspace(root, "beta", "Beta SDK")

            self.assertEqual((root / "Cargo.toml").read_text(encoding="utf-8"), orig_cargo)
            self.assertEqual(
                (root / "crates" / "hooks" / "hook" / "Cargo.toml").read_text(encoding="utf-8"),
                orig_hook_cargo,
            )

    def test_main_wire_rolls_back_scaffold_when_wire_fails(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            orig_cargo = (root / "Cargo.toml").read_text(encoding="utf-8")
            existing_agents = root / "crates" / "hooks" / "hook_joint" / "AGENTS.md"
            existing_agents.parent.mkdir(parents=True)
            existing_agents.write_text("ORIGINAL\n", encoding="utf-8")

            def failing_wire(*args, **kwargs):
                cargo = root / "Cargo.toml"
                backups = kwargs.get("backups")
                if backups is not None and cargo not in backups:
                    backups[cargo] = cargo.read_bytes()
                cargo.write_text("MODIFIED\n", encoding="utf-8")
                raise OSError("wire boom")

            err_buf = io.StringIO()
            with (
                mock.patch.object(new_sdk, "wire_workspace", side_effect=failing_wire),
                contextlib.redirect_stderr(err_buf),
            ):
                rc = new_sdk.main(
                    [
                        "--name",
                        "joint",
                        "--display",
                        "Joint SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--force",
                    ]
                )
            self.assertEqual(rc, 2)
            self.assertIn("wire boom", err_buf.getvalue())
            self.assertEqual(existing_agents.read_text(encoding="utf-8"), "ORIGINAL\n")
            self.assertFalse((root / "crates" / "hooks" / "hook_joint" / "Cargo.toml").exists())
            self.assertEqual((root / "Cargo.toml").read_text(encoding="utf-8"), orig_cargo)

            out_json = io.StringIO()
            err_json = io.StringIO()
            with (
                mock.patch.object(new_sdk, "wire_workspace", side_effect=failing_wire),
                contextlib.redirect_stdout(out_json),
                contextlib.redirect_stderr(err_json),
            ):
                rc_json = new_sdk.main(
                    [
                        "--name",
                        "joint",
                        "--display",
                        "Joint SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--force",
                        "--json",
                    ]
                )
            self.assertEqual(rc_json, 2)
            self.assertEqual(err_json.getvalue(), "")
            self.assertEqual(json.loads(out_json.getvalue()), {"error": "wire boom"})
            self.assertEqual(existing_agents.read_text(encoding="utf-8"), "ORIGINAL\n")
            self.assertFalse((root / "crates" / "hooks" / "hook_joint" / "Cargo.toml").exists())
            self.assertEqual((root / "Cargo.toml").read_text(encoding="utf-8"), orig_cargo)

    def test_argv_requests_json_skips_option_values_and_stops_at_double_dash(self) -> None:
        self.assertFalse(new_sdk._argv_requests_json(["--name", "demo", "--display", "--json"]))
        self.assertFalse(new_sdk._argv_requests_json(["--name", "--json", "--display", "Demo"]))
        self.assertFalse(new_sdk._argv_requests_json(["--root", "--json"]))
        self.assertFalse(new_sdk._argv_requests_json(["--name", "demo", "--", "--json"]))
        self.assertTrue(
            new_sdk._argv_requests_json(["--name", "demo", "--display", "Demo", "--json"])
        )
        self.assertTrue(new_sdk._argv_requests_json(["--json", "--", "--display", "Demo"]))

    def test_wire_no_linux_test_skips_graph_and_default_includes_reminder(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            orig_graph = (root / "tools" / "workspace_graph" / "graph.py").read_text(
                encoding="utf-8"
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "winonly",
                        "--display",
                        "Win Only SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--no-linux-test",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertNotIn("tools/workspace_graph/graph.py", payload["wired_files"])
            self.assertEqual(
                (root / "tools" / "workspace_graph" / "graph.py").read_text(encoding="utf-8"),
                orig_graph,
            )
            self.assertIn("--no-linux-test", payload["checklist"])

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_wiring_repo(root)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "linok",
                        "--display",
                        "Linux Ok SDK",
                        "--root",
                        str(root),
                        "--wire",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertIn("tools/workspace_graph/graph.py", payload["wired_files"])
            self.assertIn("LINUX_HOOK_TEST_MEMBERS", payload["checklist"])
            self.assertIn("remove it", payload["checklist"].lower())
            self.assertIn("Windows-only", payload["checklist"])


if __name__ == "__main__":
    unittest.main()
