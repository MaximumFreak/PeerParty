"""Standalone unit tests for test-only file exclusion in hook_hash_files."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import textwrap
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg


class HookHashTestExclusionTests(unittest.TestCase):
    def test_live_workspace_excludes_test_only_sources(self) -> None:
        g = wg.load_workspace()
        files = set(wg.hook_hash_files(g))

        # No `tests.rs` or `*_tests.rs` file inside `src/` should feed the hook hash.
        leaked = [
            f
            for f in sorted(files)
            if "/src/" in f
            and f.endswith(".rs")
            and (
                pathlib.PurePosixPath(f).stem == "tests"
                or pathlib.PurePosixPath(f).stem.endswith("_tests")
            )
        ]
        self.assertEqual(leaked, [])

        # Known non-test-only support module gated on `feature = "test-util"` must stay hashed.
        self.assertIn("crates/hooks/hook_rallyhere/src/rallyhere/tests_support.rs", files)

        # Known production hook entry point must stay hashed.
        self.assertIn("crates/hooks/hook/src/lib.rs", files)

    def test_editing_test_only_files_preserves_hash(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                textwrap.dedent("""\
                    [workspace]
                    members = ["crates/hooks/hook"]
                """),
                encoding="utf-8",
            )
            src = root / "crates/hooks/hook/src"
            src.mkdir(parents=True)
            (root / "crates/hooks/hook/Cargo.toml").write_text(
                textwrap.dedent("""\
                    [package]
                    name = "peerparty_hook"
                    version = "0.1.0"
                """),
                encoding="utf-8",
            )
            prod = src / "lib.rs"
            prod.write_text("pub fn ok() -> bool { true }\n", encoding="utf-8")
            unit_tests = src / "tests.rs"
            unit_tests.write_text("#[test] fn a() {}\n", encoding="utf-8")
            named_tests = src / "feature_tests.rs"
            named_tests.write_text("#[test] fn b() {}\n", encoding="utf-8")
            support = src / "tests_support.rs"
            support.write_text("pub fn helper() {}\n", encoding="utf-8")
            fixture = src / "tests_fixture.hex"
            fixture.write_text("deadbeef\n", encoding="utf-8")

            g = wg.load_workspace(root)
            digest_before, files_before = wg.compute_hook_hash(g)
            self.assertNotIn("crates/hooks/hook/src/tests.rs", files_before)
            self.assertNotIn("crates/hooks/hook/src/feature_tests.rs", files_before)
            self.assertIn("crates/hooks/hook/src/lib.rs", files_before)
            self.assertIn("crates/hooks/hook/src/tests_support.rs", files_before)
            self.assertIn("crates/hooks/hook/src/tests_fixture.hex", files_before)

            unit_tests.write_text("#[test] fn a() { assert!(true); }\n", encoding="utf-8")
            named_tests.write_text("#[test] fn b() { assert!(true); }\n", encoding="utf-8")
            digest_after_test_edit, _ = wg.compute_hook_hash(g)
            self.assertEqual(digest_before, digest_after_test_edit)

            support.write_text("pub fn helper() -> u32 { 1 }\n", encoding="utf-8")
            digest_after_support_edit, _ = wg.compute_hook_hash(g)
            self.assertNotEqual(digest_before, digest_after_support_edit)

            prod.write_text("pub fn ok() -> bool { false }\n", encoding="utf-8")
            digest_after_prod_edit, _ = wg.compute_hook_hash(g)
            self.assertNotEqual(digest_after_support_edit, digest_after_prod_edit)


if __name__ == "__main__":
    unittest.main()
