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
                    'version = 4\n\n'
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
                    '[dependencies]\nalpha = { workspace = true }\n'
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
                lock_toml=(
                    '[[package]]\nname = "alpha"\nversion = "1.3.0"\n'
                ),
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


if __name__ == "__main__":
    unittest.main()
