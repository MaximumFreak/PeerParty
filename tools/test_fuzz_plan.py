"""Unit tests for tools/fuzz_plan.py."""

from __future__ import annotations

import pathlib
import sys
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import fuzz_plan as fp
import workspace_graph as wg


class FuzzPlanTests(unittest.TestCase):
    def setUp(self) -> None:
        self.graph = wg.load_workspace()

    def test_every_fuzz_target_maps_to_workspace_crates(self) -> None:
        closures = fp.discover_fuzz_target_closures(self.graph)
        self.assertGreaterEqual(len(closures), 20)
        for target, members in closures.items():
            self.assertTrue(
                members, f"Fuzz target `{target}` resolved no workspace crate dependencies"
            )

    def test_single_hook_crate_pr_scopes_to_one_target_and_one_shard(self) -> None:
        plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_photon/src/photon/ws.rs"],
        )
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["run_fuzz"])
        self.assertEqual(plan["targets"], ["photon_proto"])
        self.assertEqual(plan["shard_count"], 1)
        self.assertEqual(plan["shards"], [0])

    def test_new_hook_targets_scope_to_expected_crates(self) -> None:
        eos_plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_eos/src/eos/custominvites.rs"],
        )
        self.assertEqual(eos_plan["targets"], ["eos_proto"])

        pf_plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_playfab/src/playfab/api.rs"],
        )
        self.assertEqual(pf_plan["targets"], ["playfab_proto"])

        voice_plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/hooks/hook_voice/src/voice/opus.rs"],
        )
        self.assertEqual(voice_plan["targets"], ["eos_proto", "playfab_proto", "voice_proto"])

    def test_companion_targets_scope_to_companion_and_gfx(self) -> None:
        companion_plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/app/companion/src/tls/handshake.rs"],
        )
        self.assertFalse(companion_plan["run_all"])
        self.assertTrue(companion_plan["run_fuzz"])
        self.assertEqual(
            companion_plan["targets"],
            ["companion_http_ws", "companion_proto", "companion_tls"],
        )
        self.assertEqual(companion_plan["shards"], [0])

        gfx_plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/app/gfx/src/lib.rs"],
        )
        self.assertFalse(gfx_plan["run_all"])
        self.assertEqual(
            gfx_plan["targets"],
            ["companion_http_ws", "companion_proto", "companion_tls"],
        )

    def test_app_rt_change_scopes_to_scan_parsers(self) -> None:
        plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/app/rt/src/store/mod.rs"],
        )
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["run_fuzz"])
        self.assertEqual(
            plan["targets"],
            [
                "companion_http_ws",
                "companion_proto",
                "companion_tls",
                "scan_parsers",
            ],
        )
        self.assertEqual(plan["shards"], [0])

    def test_core_base_change_fans_out_transitively(self) -> None:
        plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["crates/core/base/src/hex.rs"],
        )
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["run_fuzz"])
        self.assertIn("core_wire", plan["targets"])
        self.assertIn("photon_proto", plan["targets"])
        self.assertEqual(plan["shard_count"], 4)
        self.assertEqual(plan["shards"], [0, 1, 2, 3])

    def test_direct_fuzz_target_edit_runs_only_that_target(self) -> None:
        plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["fuzz/fuzz_targets/core_wire.rs"],
        )
        self.assertFalse(plan["run_all"])
        self.assertEqual(plan["targets"], ["core_wire"])
        self.assertEqual(plan["shards"], [0])

    def test_agents_md_inside_crate_skips_fuzzing(self) -> None:
        for path in (
            "crates/hooks/hook_photon/AGENTS.md",
            "tools/hygiene_check.py",
            "tests/sdk/common.py",
        ):
            with self.subTest(path=path):
                plan = fp.compute_fuzz_plan(
                    self.graph,
                    event_name="pull_request",
                    changed_files=[path],
                )
                self.assertFalse(plan["run_all"])
                self.assertFalse(plan["run_fuzz"])
                self.assertEqual(plan["targets"], [])
                self.assertEqual(plan["shards"], [])

    def test_root_config_and_push_fail_open_to_all_targets(self) -> None:
        all_targets = sorted(fp.discover_fuzz_target_closures(self.graph))
        for event, files in [
            ("push", None),
            ("schedule", None),
            ("pull_request", ["Cargo.lock"]),
            ("pull_request", [".cargo/other.toml"]),
            ("pull_request", [".github/actions/install-rustup-nightly/action.yml"]),
            ("pull_request", [".github/workflows/fuzz.yml"]),
            ("pull_request", ["fuzz/Cargo.toml"]),
            ("pull_request", ["tools/workspace_graph.py"]),
        ]:
            plan = fp.compute_fuzz_plan(self.graph, event_name=event, changed_files=files)
            self.assertTrue(plan["run_all"], f"{event} {files}")
            self.assertTrue(plan["run_fuzz"])
            self.assertEqual(plan["targets"], all_targets)
            self.assertEqual(plan["shards"], [0, 1, 2, 3])

    def test_fuzz_cargo_toml_features_match_targets(self) -> None:
        import re
        import tomllib

        manifest = tomllib.loads(
            (self.graph.root / "fuzz" / "Cargo.toml").read_text(encoding="utf-8")
        )
        features = manifest.get("features", {})
        all_feat = set(features.get("all", []))
        bins = manifest.get("bin", [])
        self.assertGreaterEqual(len(bins), 20)
        pat = re.compile(r"\b(peerparty_[a-z0-9_]+)\b")
        for b in bins:
            name = b["name"]
            self.assertEqual(b.get("required-features"), [name], name)
            self.assertIn(name, features, name)
            self.assertIn(name, all_feat, name)
            target_path = self.graph.root / "fuzz" / b["path"]
            sources = fp._read_target_sources(target_path)
            expected_deps = {f"dep:{pkg}" for s in sources for pkg in pat.findall(s)}
            self.assertEqual(set(features[name]), expected_deps, name)

    def test_push_with_scoped_diff_only_fuzzes_affected_targets(self) -> None:
        plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="push",
            changed_files=["crates/hooks/hook_photon/src/photon/ws.rs"],
        )
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["run_fuzz"])
        self.assertEqual(plan["targets"], ["photon_proto"])
        self.assertEqual(plan["shards"], [0])

        skip = fp.compute_fuzz_plan(
            self.graph,
            event_name="push",
            changed_files=["docs/usage.md", "tools/hygiene_check.py"],
        )
        self.assertFalse(skip["run_all"])
        self.assertFalse(skip["run_fuzz"])
        self.assertEqual(skip["targets"], [])

    def test_discover_follows_path_module_refs(self) -> None:
        import dataclasses
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            targets_dir = root / "fuzz" / "fuzz_targets"
            targets_dir.mkdir(parents=True)
            (targets_dir / "helper_mod.rs").write_text(
                "pub fn check() { let _ = peerparty_hook_photon::VERSION; }\n",
                encoding="utf-8",
            )
            (targets_dir / "sample.rs").write_text(
                '#[path = "helper_mod.rs"]\nmod helper_mod;\n',
                encoding="utf-8",
            )
            fake_graph = dataclasses.replace(self.graph, root=root)
            closures = fp.discover_fuzz_target_closures(fake_graph)
            self.assertIn("sample", closures)
            self.assertIn("crates/hooks/hook_photon", closures["sample"])

    def test_fuzz_common_helper_scopes_only_including_targets(self) -> None:
        helpers = fp.discover_fuzz_target_helpers(self.graph)
        self.assertIn("fuzz/common.rs", helpers)
        expected = list(helpers["fuzz/common.rs"])
        self.assertEqual(len(expected), 12)
        plan = fp.compute_fuzz_plan(
            self.graph,
            event_name="pull_request",
            changed_files=["fuzz/common.rs"],
        )
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["run_fuzz"])
        self.assertEqual(plan["targets"], expected)
        self.assertEqual(plan["shard_count"], 2)


if __name__ == "__main__":
    unittest.main()
