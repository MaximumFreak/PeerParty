"""Unit tests for tools/ci_mtime_cache.py."""

from __future__ import annotations

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import ci_mtime_cache as cmc  # noqa: E402


class CiMtimeCacheTests(unittest.TestCase):
    def _make_mini_workspace(self, root: pathlib.Path) -> None:
        (root / "Cargo.toml").write_text(
            '[workspace]\nresolver = "3"\nmembers = ["crates/a", "crates/b"]\n',
            encoding="utf-8",
        )
        (root / "crates" / "a" / "src").mkdir(parents=True)
        (root / "crates" / "a" / "Cargo.toml").write_text(
            '[package]\nname = "a"\nversion = "0.1.0"\nedition = "2024"\n',
            encoding="utf-8",
        )
        (root / "crates" / "a" / "src" / "lib.rs").write_text(
            "pub fn val() -> u32 { 1 }\n",
            encoding="utf-8",
        )
        (root / "crates" / "b" / "src").mkdir(parents=True)
        (root / "crates" / "b" / "Cargo.toml").write_text(
            '[package]\nname = "b"\nversion = "0.1.0"\nedition = "2024"\n'
            '[dependencies]\na = { path = "../a" }\n',
            encoding="utf-8",
        )
        (root / "crates" / "b" / "src" / "lib.rs").write_text(
            "pub fn val2() -> u32 { a::val() + 1 }\n"
            "#[test]\nfn check_val() { assert_eq!(val2(), 2); }\n",
            encoding="utf-8",
        )

    def test_missing_or_corrupt_manifest_fails_open(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            self.assertEqual(cmc.restore_mtimes(root, manifest), (0, 0, 0))
            manifest.parent.mkdir(parents=True)
            manifest.write_text("{corrupt json", encoding="utf-8")
            self.assertEqual(cmc.restore_mtimes(root, manifest), (0, 0, 0))
            manifest.write_text('{"version": 999, "files": {}}', encoding="utf-8")
            self.assertEqual(cmc.restore_mtimes(root, manifest), (0, 0, 0))

    def test_cli_restore_warns_on_corrupt_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            manifest.parent.mkdir(parents=True)
            env_ok = dict(os.environ, PEERPARTY_NO_BUILD_SHA="1")

            for label, content in (
                ("invalid-json", "{corrupt json"),
                ("bad-version", '{"version": 999, "files": {}}'),
                ("bad-files", '{"version": 1, "files": []}'),
            ):
                with self.subTest(case=label):
                    manifest.write_text(content, encoding="utf-8")
                    r = subprocess.run(
                        [
                            sys.executable,
                            str(pathlib.Path(cmc.__file__)),
                            "--root",
                            str(root),
                            "restore",
                        ],
                        env=env_ok,
                        capture_output=True,
                        text=True,
                    )
                    self.assertEqual(r.returncode, 0, r.stderr)
                    self.assertIn("::warning::", r.stderr)
                    self.assertIn("skipping mtime restore", r.stderr)

    def test_deleted_file_touches_owning_crate_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            extra = root / "crates" / "b" / "src" / "extra.rs"
            extra.write_text("pub fn helper() {}\n", encoding="utf-8")
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            cmc.save_manifest(root, manifest)

            b_toml = root / "crates" / "b" / "Cargo.toml"
            old_mtime = b_toml.stat().st_mtime_ns
            extra.unlink()
            restored, dirty, deleted = cmc.restore_mtimes(root, manifest)
            self.assertEqual(deleted, 1)
            self.assertGreater(restored, 0)
            self.assertEqual(dirty, 0)
            self.assertGreater(b_toml.stat().st_mtime_ns, old_mtime)

    def test_cli_restore_requires_no_build_sha_env(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            cmc.save_manifest(root, manifest)
            lib_rs = root / "crates" / "a" / "src" / "lib.rs"
            saved_mtime = lib_rs.stat().st_mtime_ns
            future = saved_mtime + 10_000_000_000
            os.utime(lib_rs, ns=(future, future))

            # Without PEERPARTY_NO_BUILD_SHA=1, restore refuses to modify mtimes so .git/HEAD changes aren't missed.
            env_missing = {k: v for k, v in os.environ.items() if k != "PEERPARTY_NO_BUILD_SHA"}
            r_skip = subprocess.run(
                [sys.executable, str(pathlib.Path(cmc.__file__)), "--root", str(root), "restore"],
                env=env_missing,
                capture_output=True,
                text=True,
            )
            self.assertEqual(r_skip.returncode, 0, r_skip.stderr)
            self.assertIn("PEERPARTY_NO_BUILD_SHA=1", r_skip.stderr)
            self.assertEqual(lib_rs.stat().st_mtime_ns, future)

            # With PEERPARTY_NO_BUILD_SHA=1, restore proceeds normally.
            env_ok = dict(env_missing, PEERPARTY_NO_BUILD_SHA="1")
            r_ok = subprocess.run(
                [sys.executable, str(pathlib.Path(cmc.__file__)), "--root", str(root), "restore"],
                env=env_ok,
                capture_output=True,
                text=True,
            )
            self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
            self.assertEqual(lib_rs.stat().st_mtime_ns, saved_mtime)

    def test_cli_restore_skips_when_no_build_sha_is_zero(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            cmc.save_manifest(root, manifest)
            lib_rs = root / "crates" / "a" / "src" / "lib.rs"
            saved_mtime = lib_rs.stat().st_mtime_ns
            future = saved_mtime + 10_000_000_000
            os.utime(lib_rs, ns=(future, future))

            env_zero = dict(os.environ, PEERPARTY_NO_BUILD_SHA="0")
            r_zero = subprocess.run(
                [sys.executable, str(pathlib.Path(cmc.__file__)), "--root", str(root), "restore"],
                env=env_zero,
                capture_output=True,
                text=True,
            )
            self.assertEqual(r_zero.returncode, 0, r_zero.stderr)
            self.assertIn("PEERPARTY_NO_BUILD_SHA=1", r_zero.stderr)
            self.assertIn(".git/HEAD", r_zero.stderr)
            self.assertEqual(lib_rs.stat().st_mtime_ns, future)

    def test_cli_restore_skips_when_no_build_sha_is_empty_or_whitespace(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            cmc.save_manifest(root, manifest)
            lib_rs = root / "crates" / "a" / "src" / "lib.rs"
            saved_mtime = lib_rs.stat().st_mtime_ns
            future = saved_mtime + 10_000_000_000
            os.utime(lib_rs, ns=(future, future))

            for val in ("", "   "):
                with self.subTest(val=val):
                    env_empty = dict(os.environ, PEERPARTY_NO_BUILD_SHA=val)
                    r_empty = subprocess.run(
                        [
                            sys.executable,
                            str(pathlib.Path(cmc.__file__)),
                            "--root",
                            str(root),
                            "restore",
                        ],
                        env=env_empty,
                        capture_output=True,
                        text=True,
                    )
                    self.assertEqual(r_empty.returncode, 0, r_empty.stderr)
                    self.assertIn("PEERPARTY_NO_BUILD_SHA=1", r_empty.stderr)
                    self.assertEqual(lib_rs.stat().st_mtime_ns, future)

    def test_cargo_incremental_reuse_and_invalidation(self) -> None:
        if shutil.which("cargo") is None:
            self.skipTest("cargo not installed")
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            manifest = root / ".ci-mtime-cache" / "source-hashes.json"
            env = dict(os.environ, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")

            # 1. Cold build + snapshot manifest
            r1 = subprocess.run(
                ["cargo", "test"], cwd=root, env=env, capture_output=True, text=True
            )
            self.assertEqual(r1.returncode, 0, r1.stderr)
            count = cmc.save_manifest(root, manifest)
            self.assertGreaterEqual(count, 5)

            # 2. Simulate fresh checkout (all mtimes bumped) with NO edits -> 0 crates recompiled
            future = time.time_ns() + 10_000_000_000
            for p in cmc.iter_tracked_files(root):
                os.utime(p, ns=(future, future))
            restored, dirty, deleted = cmc.restore_mtimes(root, manifest)
            self.assertEqual((restored, dirty, deleted), (count, 0, 0))
            r2 = subprocess.run(
                ["cargo", "test"], cwd=root, env=env, capture_output=True, text=True
            )
            self.assertEqual(r2.returncode, 0, r2.stderr)
            self.assertNotIn("Compiling a", r2.stderr)
            self.assertNotIn("Compiling b", r2.stderr)

            # 3. Same-length edit in leaf crate `b` -> ONLY `b` recompiles, `a` stays cached
            (root / "crates" / "b" / "src" / "lib.rs").write_text(
                "pub fn val2() -> u32 { a::val() + 2 }\n"
                "#[test]\nfn check_val() { assert_eq!(val2(), 3); }\n",
                encoding="utf-8",
            )
            for p in cmc.iter_tracked_files(root):
                os.utime(p, ns=(future + 5_000_000_000, future + 5_000_000_000))
            restored, dirty, deleted = cmc.restore_mtimes(root, manifest)
            self.assertEqual((restored, dirty, deleted), (count - 1, 1, 0))
            r3 = subprocess.run(
                ["cargo", "test"], cwd=root, env=env, capture_output=True, text=True
            )
            self.assertEqual(r3.returncode, 0, r3.stderr)
            self.assertNotIn("Compiling a", r3.stderr)
            self.assertIn("Compiling b", r3.stderr)

            # 4. Edit upstream crate `a` -> BOTH `a` and `b` recompile and test catches change
            (root / "crates" / "a" / "src" / "lib.rs").write_text(
                "pub fn val() -> u32 { 9 }\n",
                encoding="utf-8",
            )
            for p in cmc.iter_tracked_files(root):
                os.utime(p, ns=(future + 10_000_000_000, future + 10_000_000_000))
            restored, dirty, deleted = cmc.restore_mtimes(root, manifest)
            self.assertEqual((restored, dirty, deleted), (count - 2, 2, 0))
            r4 = subprocess.run(
                ["cargo", "test"], cwd=root, env=env, capture_output=True, text=True
            )
            self.assertNotEqual(r4.returncode, 0)
            self.assertIn("Compiling a", r4.stderr)
            self.assertIn("Compiling b", r4.stderr)

    def test_stamp_bucket_and_restore_cleanup(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._make_mini_workspace(root)
            marker = root / cmc.BUCKET_DIR / cmc.BUCKET_FILE

            rc = cmc.main(["--root", str(root), "stamp", "b-20261231-04"])
            self.assertEqual(rc, 0)
            self.assertTrue(marker.is_file())
            self.assertEqual(marker.read_text(encoding="utf-8").strip(), "b-20261231-04")

            # Restore removes the bucket marker even when PEERPARTY_NO_BUILD_SHA=0.
            env_zero = dict(os.environ, PEERPARTY_NO_BUILD_SHA="0")
            r = subprocess.run(
                [sys.executable, str(pathlib.Path(cmc.__file__)), "--root", str(root), "restore"],
                env=env_zero,
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertFalse((root / cmc.BUCKET_DIR).exists())


if __name__ == "__main__":
    unittest.main()
