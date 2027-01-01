#!/usr/bin/env python3
"""Unit tests for tools/check_notices.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import check_notices as cn  # noqa: E402


def _write_repo(
    root: pathlib.Path,
    *,
    lock_toml: str,
    notices_md: str,
    root_toml: str,
    member_toml: str,
) -> None:
    (root / "Cargo.lock").write_text(lock_toml, encoding="utf-8")
    (root / "THIRD-PARTY-NOTICES.md").write_text(notices_md, encoding="utf-8")
    (root / "Cargo.toml").write_text(root_toml, encoding="utf-8")
    member_dir = root / "crates" / "app"
    member_dir.mkdir(parents=True, exist_ok=True)
    (member_dir / "Cargo.toml").write_text(member_toml, encoding="utf-8")


class CheckNoticesTests(unittest.TestCase):
    def test_valid_repo_passes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=(
                    "version = 4\n\n"
                    '[[package]]\nname = "alpha"\nversion = "1.2.3"\n\n'
                    '[[package]]\nname = "beta"\nversion = "0.4.0"\n\n'
                    '[[package]]\nname = "my_app"\nversion = "0.1.0"\n'
                ),
                notices_md=(
                    "# Third-party notices\n\n"
                    "## Rust crates linked into the program\n\n"
                    "2 crates: linked builds\n\n"
                    "### alpha 1.2.3\n\n"
                    "- alpha 1.2.3 (MIT), https://example.com/alpha\n"
                    "- beta 0.4.0 (Apache-2.0), https://example.com/beta\n"
                ),
                root_toml=(
                    '[workspace]\nmembers = ["crates/app"]\n\n'
                    '[workspace.dependencies]\nalpha = "1.2"\n'
                ),
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    "[dependencies]\nalpha = { workspace = true }\n"
                    'beta = "0.4"\n\n'
                    '[dev-dependencies]\ntest_only = "0.1"\n\n'
                    '[target.\'cfg(target_os = "macos")\'.dependencies]\nmac_only = "1.0"\n'
                ),
            )
            self.assertEqual(cn.check_notices(root), [])

    def test_detects_stale_version_in_notices(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=('[[package]]\nname = "alpha"\nversion = "1.3.0"\n'),
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.2.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.3"\n'
                ),
            )
            errs = cn.check_notices(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("alpha 1.2.0", errs[0])
            self.assertIn("1.3.0", errs[0])

    def test_detects_missing_direct_runtime_dep(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=(
                    '[[package]]\nname = "alpha"\nversion = "1.0.0"\n\n'
                    '[[package]]\nname = "gamma"\nversion = "2.0.0"\n'
                ),
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\ngamma = "2.0"\n'
                ),
            )
            errs = cn.check_notices(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("gamma", errs[0])

    def test_detects_count_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml='[[package]]\nname = "alpha"\nversion = "1.0.0"\n',
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "3 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n'
                ),
            )
            errs = cn.check_notices(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("declares 3 crates", errs[0])

    def test_deduplicates_bullets_across_license_groups(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=(
                    '[[package]]\nname = "alpha"\nversion = "1.0.0"\n\n'
                    '[[package]]\nname = "beta"\nversion = "0.2.0"\n'
                ),
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "2 crates: linked builds\n\n"
                    "### alpha 1.0.0\n\n"
                    "- alpha 1.0.0 (MIT OR Apache-2.0), https://example.com/alpha\n\n"
                    "### alpha 1.0.0, beta 0.2.0\n\n"
                    "- alpha 1.0.0 (MIT OR Apache-2.0), https://example.com/alpha\n"
                    "- beta 0.2.0 (Apache-2.0), https://example.com/beta\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\nbeta = "0.2"\n'
                ),
            )
            self.assertEqual(cn.check_notices(root), [])

    def test_negated_and_compound_target_cfgs(self) -> None:
        self.assertTrue(cn._target_applies_to_shipped_builds('cfg(not(target_os = "macos"))'))
        self.assertTrue(cn._target_applies_to_shipped_builds('cfg(not(target_family = "wasm"))'))
        self.assertTrue(
            cn._target_applies_to_shipped_builds('cfg(all(unix, not(target_os = "macos")))')
        )
        self.assertTrue(
            cn._target_applies_to_shipped_builds(
                'cfg(any(target_os = "macos", target_os = "linux"))'
            )
        )
        self.assertTrue(cn._target_applies_to_shipped_builds('cfg(not(feature = "foo"))'))
        self.assertTrue(cn._target_applies_to_shipped_builds("x86_64-unknown-linux-gnu"))
        self.assertFalse(cn._target_applies_to_shipped_builds('cfg(target_os = "macos")'))
        self.assertFalse(
            cn._target_applies_to_shipped_builds('cfg(any(target_os = "macos", target_os = "ios"))')
        )
        self.assertFalse(
            cn._target_applies_to_shipped_builds('cfg(all(target_os = "macos", feature = "foo"))')
        )
        self.assertFalse(cn._target_applies_to_shipped_builds("x86_64-apple-darwin"))
        self.assertFalse(cn._target_applies_to_shipped_builds("wasm32-unknown-unknown"))

    def test_main_json_mode_pass_and_fail(self) -> None:
        import contextlib
        import io
        import json

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml='[[package]]\nname = "alpha"\nversion = "1.0.0"\n',
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n'
                ),
            )
            buf = io.StringIO()
            err_buf = io.StringIO()
            with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(err_buf):
                rc = cn.main(["--root", str(root), "--json"])
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertEqual(
                payload,
                {
                    "ok": True,
                    "count": 1,
                    "resolution_mode": "lockfile-bfs",
                    "errors": [],
                },
            )
            self.assertIn("falling back to Cargo.lock BFS", err_buf.getvalue())

            from unittest import mock

            buf = io.StringIO()
            with (
                mock.patch.object(cn, "_cargo_metadata_runtime_deps", return_value={}),
                contextlib.redirect_stdout(buf),
            ):
                rc = cn.main(["--root", str(root), "--json"])
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(buf.getvalue())["resolution_mode"], "cargo-metadata")

            buf = io.StringIO()
            with (
                mock.patch.object(cn, "parse_notices", wraps=cn.parse_notices) as spy,
                contextlib.redirect_stdout(buf),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                rc = cn.main(["--root", str(root), "--json"])
            self.assertEqual(rc, 0)
            self.assertEqual(spy.call_count, 1)

            (root / "Cargo.lock").write_text(
                '[[package]]\nname = "alpha"\nversion = "2.0.0"\n',
                encoding="utf-8",
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(io.StringIO()):
                rc = cn.main(["--root", str(root), "--json"])
            self.assertEqual(rc, 1)
            payload = json.loads(buf.getvalue())
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["count"], 1)
            self.assertEqual(payload["resolution_mode"], "lockfile-bfs")
            self.assertEqual(len(payload["errors"]), 1)
            self.assertIn("alpha 1.0.0", payload["errors"][0])

    def test_cargo_metadata_timeout_warns_and_falls_back(self) -> None:
        import contextlib
        import io
        import subprocess
        from unittest import mock

        err_buf = io.StringIO()
        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(cn.shutil, "which", return_value="/usr/bin/cargo"),
            mock.patch.object(
                cn.subprocess,
                "run",
                side_effect=subprocess.TimeoutExpired(cmd=["cargo", "metadata"], timeout=5),
            ) as mock_run,
            contextlib.redirect_stderr(err_buf),
        ):
            res = cn._cargo_metadata_runtime_deps(pathlib.Path(tmp), timeout_s=5)
        self.assertIsNone(res)
        self.assertEqual(mock_run.call_args.kwargs.get("timeout"), 5)
        self.assertIn("--offline", mock_run.call_args.args[0])
        self.assertIn("timed out", err_buf.getvalue())
        self.assertIn("Cargo.lock BFS", err_buf.getvalue())

    def test_strict_metadata_fails_closed_on_missing_or_bad_cargo_metadata(self) -> None:
        import contextlib
        import io
        import json
        import subprocess
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml='[[package]]\nname = "alpha"\nversion = "1.0.0"\n',
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n'
                ),
            )
            # Missing cargo binary fails closed in strict mode with JSON payload.
            buf = io.StringIO()
            with (
                mock.patch.object(cn.shutil, "which", return_value=None),
                contextlib.redirect_stdout(buf),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                rc = cn.main(["--root", str(root), "--json", "--strict-metadata"])
            self.assertEqual(rc, 1)
            payload = json.loads(buf.getvalue())
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["resolution_mode"], "cargo-metadata-failed")
            self.assertIn("cargo not found", payload["errors"][0])

            # Non-zero exit / invalid JSON / timeout all fail closed.
            for side_eff, expected in (
                (subprocess.CompletedProcess(["cargo"], 101, "", "boom"), "exited 101"),
                (subprocess.CompletedProcess(["cargo"], 0, "{not-json", ""), "invalid JSON"),
                (subprocess.TimeoutExpired(["cargo"], 10), "timed out"),
            ):
                buf = io.StringIO()
                with (
                    mock.patch.object(cn.shutil, "which", return_value="/usr/bin/cargo"),
                    mock.patch.object(cn.subprocess, "run", side_effect=side_eff)
                    if isinstance(side_eff, Exception)
                    else mock.patch.object(cn.subprocess, "run", return_value=side_eff),
                    contextlib.redirect_stdout(buf),
                    contextlib.redirect_stderr(io.StringIO()),
                ):
                    rc = cn.main(
                        ["--root", str(root), "--json", "--strict-metadata", "--allow-network"]
                    )
                self.assertEqual(rc, 1)
                payload = json.loads(buf.getvalue())
                self.assertFalse(payload["ok"])
                self.assertEqual(payload["resolution_mode"], "cargo-metadata-failed")
                self.assertIn(expected, payload["errors"][0])

            # --allow-network omits --offline and succeeds when cargo metadata is valid.
            good_md = json.dumps(
                {
                    "packages": [{"id": "app-id", "name": "my_app"}],
                    "resolve": {"nodes": [{"id": "app-id", "deps": []}]},
                    "workspace_members": ["app-id"],
                }
            )
            buf = io.StringIO()
            with (
                mock.patch.object(cn.shutil, "which", return_value="/usr/bin/cargo"),
                mock.patch.object(
                    cn.subprocess,
                    "run",
                    return_value=subprocess.CompletedProcess(["cargo"], 0, good_md, ""),
                ) as mock_run,
                contextlib.redirect_stdout(buf),
            ):
                rc = cn.main(
                    ["--root", str(root), "--json", "--strict-metadata", "--allow-network"]
                )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertTrue(payload["ok"])
            self.assertEqual(payload["resolution_mode"], "cargo-metadata")
            self.assertNotIn("--offline", mock_run.call_args.args[0])

    def test_detects_missing_dep_under_negated_macos_cfg(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=(
                    '[[package]]\nname = "alpha"\nversion = "1.0.0"\n\n'
                    '[[package]]\nname = "non_mac"\nversion = "0.5.0"\n'
                ),
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n\n'
                    "[target.'cfg(not(target_os = \"macos\"))'.dependencies]\n"
                    'non_mac = "0.5"\n'
                ),
            )
            errs = cn.check_notices(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("non_mac", errs[0])

    def test_detects_missing_transitive_runtime_dep(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=(
                    '[[package]]\nname = "alpha"\nversion = "1.0.0"\n'
                    'dependencies = ["leaf 0.2.0"]\n\n'
                    '[[package]]\nname = "leaf"\nversion = "0.2.0"\n\n'
                    '[[package]]\nname = "my_app"\nversion = "0.1.0"\n'
                    'dependencies = ["alpha"]\n'
                ),
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n'
                ),
            )
            errs = cn.check_notices(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("transitive", errs[0])
            self.assertIn("leaf", errs[0])
            self.assertIn("alpha -> leaf", errs[0])

    def test_lockfile_only_skips_cargo_metadata_completely(self) -> None:
        import contextlib
        import io
        import json
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml='[[package]]\nname = "alpha"\nversion = "1.0.0"\n',
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n'
                ),
            )
            buf = io.StringIO()
            err_buf = io.StringIO()
            with (
                mock.patch.object(cn, "_cargo_metadata_runtime_deps") as mock_md,
                contextlib.redirect_stdout(buf),
                contextlib.redirect_stderr(err_buf),
            ):
                rc = cn.main(["--root", str(root), "--json", "--lockfile-only"])
            self.assertEqual(rc, 0)
            mock_md.assert_not_called()
            payload = json.loads(buf.getvalue())
            self.assertTrue(payload["ok"])
            self.assertEqual(payload["resolution_mode"], "lockfile-bfs")
            self.assertEqual(err_buf.getvalue(), "")

    def test_ignores_dev_only_transitive_dep(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            _write_repo(
                root,
                lock_toml=(
                    '[[package]]\nname = "alpha"\nversion = "1.0.0"\n\n'
                    '[[package]]\nname = "test_helper"\nversion = "0.1.0"\n'
                    'dependencies = ["test_sub 0.1.0"]\n\n'
                    '[[package]]\nname = "test_sub"\nversion = "0.1.0"\n\n'
                    '[[package]]\nname = "my_app"\nversion = "0.1.0"\n'
                    'dependencies = ["alpha", "test_helper"]\n'
                ),
                notices_md=(
                    "## Rust crates linked into the program\n\n"
                    "1 crates: linked builds\n\n"
                    "- alpha 1.0.0 (MIT), https://example.com/alpha\n"
                ),
                root_toml='[workspace]\nmembers = ["crates/app"]\n',
                member_toml=(
                    '[package]\nname = "my_app"\nversion = "0.1.0"\n\n'
                    '[dependencies]\nalpha = "1.0"\n\n'
                    '[dev-dependencies]\ntest_helper = "0.1"\n'
                ),
            )
            self.assertEqual(cn.check_notices(root), [])


if __name__ == "__main__":
    unittest.main()
