"""Unit tests for high-risk runtime probe and IPC schema triggers in ci_plan."""

from __future__ import annotations

import pathlib
import sys
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg


class CiPlanTriggerTests(unittest.TestCase):
    graph: wg.WorkspaceGraph

    @classmethod
    def setUpClass(cls) -> None:
        cls.graph = wg.load_workspace()

    def _plan(
        self,
        changed_files: list[str],
        *,
        pr_labels: set[str] | None = None,
    ) -> dict[str, object]:
        return wg.compute_ci_plan(
            self.graph,
            event_name="pull_request",
            changed_files=changed_files,
            pr_labels=pr_labels or set(),
        )

    def test_windows_high_risk_paths_trigger_win_full_build_only(self) -> None:
        for path in (
            "crates/hooks/hook_video/src/lib.rs",
            "crates/hooks/hook_window/src/lib.rs",
            "crates/hooks/hook_saves/src/lib.rs",
            "crates/app/app/src/backend/windows/mod.rs",
            r"crates\app\app\src\backend\windows\launch.rs",
        ):
            with self.subTest(path=path):
                plan = self._plan([path])
                self.assertFalse(plan["run_all"])
                self.assertTrue(plan["win_full_build"])
                self.assertFalse(plan["linux_full_build"])

    def test_linux_high_risk_paths_trigger_linux_full_build_only(self) -> None:
        for path in (
            "crates/app/app/src/backend/linux/mod.rs",
            r"crates\app\app\src\backend\linux\launch.rs",
            "crates/core/vk_layer/src/lib.rs",
        ):
            with self.subTest(path=path):
                plan = self._plan([path])
                self.assertFalse(plan["run_all"])
                self.assertFalse(plan["win_full_build"])
                self.assertTrue(plan["linux_full_build"])

    def test_shared_backend_mod_triggers_both_full_builds(self) -> None:
        plan = self._plan(["crates/app/app/src/backend/mod.rs"])
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["win_full_build"])
        self.assertTrue(plan["linux_full_build"])

    def test_unrelated_hook_does_not_trigger_full_builds(self) -> None:
        plan = self._plan(["crates/hooks/hook_steam/src/lib.rs"])
        self.assertFalse(plan["run_all"])
        self.assertFalse(plan["win_full_build"])
        self.assertFalse(plan["linux_full_build"])

    def test_build_exe_label_still_triggers_both_full_builds(self) -> None:
        plan = self._plan(["crates/hooks/hook_steam/src/lib.rs"], pr_labels={"build-exe"})
        self.assertFalse(plan["run_all"])
        self.assertTrue(plan["win_full_build"])
        self.assertTrue(plan["linux_full_build"])

    def test_protocol_ipc_changes_trigger_tools_tests(self) -> None:
        for path in (
            "crates/core/protocol/src/ipc/messages.rs",
            "crates/core/protocol/src/ipc/notice.rs",
        ):
            with self.subTest(path=path):
                plan = self._plan([path])
                self.assertFalse(plan["run_all"])
                self.assertTrue(plan["run_tools_tests"])

    def test_non_ipc_protocol_change_does_not_trigger_tools_tests(self) -> None:
        plan = self._plan(["crates/core/protocol/src/env.rs"])
        self.assertFalse(plan["run_all"])
        self.assertFalse(plan["run_tools_tests"])

    def test_mutants_workflow_and_ruff_toml_are_non_code(self) -> None:
        for path in (
            ".github/workflows/mutants.yml",
            "ruff.toml",
        ):
            with self.subTest(path=path):
                plan = self._plan([path])
                self.assertFalse(plan["run_all"])
                self.assertFalse(plan["linux_ci"])
                self.assertFalse(plan["test_core"])
                self.assertFalse(plan["test_hook"])
                self.assertFalse(plan["test_app"])
                self.assertFalse(plan["win_full_build"])
                self.assertFalse(plan["linux_full_build"])

    def test_ruff_and_pyproject_toml_trigger_run_ruff(self) -> None:
        for path in ("ruff.toml", "pyproject.toml"):
            with self.subTest(path=path):
                plan = self._plan([path])
                self.assertFalse(plan["run_all"])
                self.assertTrue(plan["run_ruff"])

    def test_push_with_non_shippable_diff_skips_rust_and_nightly(self) -> None:
        for path in ("docs/usage.md", "tools/hygiene_check.py", "README.md"):
            with self.subTest(path=path):
                plan = wg.compute_ci_plan(
                    self.graph,
                    event_name="push",
                    changed_files=[path],
                    pr_labels=set(),
                )
                self.assertFalse(plan["run_all"])
                self.assertFalse(plan["test_core"])
                self.assertFalse(plan["test_hook"])
                self.assertFalse(plan["test_app"])
                self.assertFalse(plan["linux_ci"])
                self.assertFalse(plan["win_full_build"])
                self.assertFalse(plan["linux_full_build"])

    def test_push_with_app_diff_scopes_tests_and_keeps_full_builds(self) -> None:
        plan = wg.compute_ci_plan(
            self.graph,
            event_name="push",
            changed_files=["crates/app/shell_ui/src/lib.rs"],
            pr_labels=set(),
        )
        self.assertFalse(plan["run_all"])
        self.assertFalse(plan["test_core"])
        self.assertFalse(plan["test_hook"])
        self.assertTrue(plan["test_app"])
        self.assertTrue(plan["linux_ci"])
        self.assertTrue(plan["win_full_build"])
        self.assertTrue(plan["linux_full_build"])

    def test_hook_sharding_scales_and_covers_all_crates_disjointly(self) -> None:
        small = self._plan(["crates/hooks/hook_steam/src/lib.rs"])
        self.assertEqual(small["hook_x64_shards"], [0])
        self.assertEqual(small["hook_x86_shards"], [0])

        full = wg.compute_ci_plan(
            self.graph, event_name="push", changed_files=None, pr_labels=set()
        )
        self.assertEqual(full["hook_x64_shards"], [0, 1, 2])
        self.assertEqual(full["hook_x86_shards"], [0, 1, 2])

        for key in ("hook_pkgs", "hook_x86_pkgs"):
            pkgs = full[key]
            assert isinstance(pkgs, list)
            for total in (1, 2, 3):
                bins = wg.shard_packages(self.graph, pkgs, total)
                self.assertEqual(len(bins), total)
                seen: list[str] = []
                for b in bins:
                    self.assertTrue(b, f"Empty shard in {key} with total={total}")
                    seen.extend(b)
                self.assertEqual(sorted(seen), sorted(pkgs))
                self.assertEqual(len(seen), len(set(seen)))

    def test_tests_paths_scope_without_running_all_crates(self) -> None:
        win_probe_pr = self._plan(["tests/run_all.ps1", "tests/sdk/ipfwd_test.py"])
        self.assertFalse(win_probe_pr["run_all"])
        self.assertFalse(win_probe_pr["test_core"])
        self.assertFalse(win_probe_pr["test_hook"])
        self.assertFalse(win_probe_pr["test_app"])
        self.assertFalse(win_probe_pr["linux_ci"])
        self.assertTrue(win_probe_pr["win_full_build"])
        self.assertFalse(win_probe_pr["linux_full_build"])
        self.assertTrue(win_probe_pr["run_ruff"])

        win_probe_push = wg.compute_ci_plan(
            self.graph,
            event_name="push",
            changed_files=["tests/run_all.ps1", "tests/sdk/ipfwd_test.py"],
            pr_labels=set(),
        )
        self.assertFalse(win_probe_push["run_all"])
        self.assertFalse(win_probe_push["win_full_build"])
        self.assertFalse(win_probe_push["linux_full_build"])

        linux_probe_pr = self._plan(["tests/linux_runtime_probe.py"])
        self.assertFalse(linux_probe_pr["run_all"])
        self.assertFalse(linux_probe_pr["test_core"])
        self.assertFalse(linux_probe_pr["win_full_build"])
        self.assertTrue(linux_probe_pr["linux_ci"])
        self.assertTrue(linux_probe_pr["linux_full_build"])


if __name__ == "__main__":
    unittest.main()
