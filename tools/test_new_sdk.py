#!/usr/bin/env python3
"""Unit tests for tools/new_sdk.py golden BaaS hook scaffolder."""

from __future__ import annotations

import contextlib
import io
import pathlib
import sys
import tempfile
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import new_sdk  # noqa: E402


class NewSdkTests(unittest.TestCase):
    def test_validate_slug_accepts_and_rejects(self) -> None:
        self.assertEqual(new_sdk.validate_slug("acme_net"), "acme_net")
        for bad in ["", "Acme", "hook_acme", "123sdk", "acme-net", "../evil"]:
            with self.assertRaises(ValueError, msg=bad):
                new_sdk.validate_slug(bad)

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
            self.assertFalse((root / "hook_acme").exists())
            out = buf.getvalue()
            self.assertIn("Would create: hook_acme/Cargo.toml", out)
            self.assertIn("Would create: hook_acme/src/lib.rs", out)
            self.assertIn("Would create: hook_acme/src/config.rs", out)
            self.assertIn("Would create: hook_acme/src/state.rs", out)
            self.assertIn("Would create: hook_acme/src/http.rs", out)
            self.assertIn("Would create: hook_acme/src/tests.rs", out)
            for item in [
                "Cargo.toml",
                "protocol/src/catalog.rs",
                "hook/src/hub/mod.rs",
                "hook/src/watch/sdk.rs",
                "scan/src/compat.rs",
                "docs/architecture-map.md",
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

            crate = root / "hook_acme_cloud"
            expected = [
                "Cargo.toml",
                "src/lib.rs",
                "src/config.rs",
                "src/state.rs",
                "src/http.rs",
                "src/tests.rs",
            ]
            for rel in expected:
                self.assertTrue((crate / rel).is_file(), f"missing {rel}")

            cargo = (crate / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn('name = "peerparty_hook_acme_cloud"', cargo)
            self.assertIn("[lints]\nworkspace = true", cargo)
            self.assertIn('features = ["test-util"]', cargo)

            lib_rs = (crate / "src/lib.rs").read_text(encoding="utf-8")
            self.assertIn("#![forbid(unsafe_code)]", lib_rs)
            self.assertIn("pub const SESSION_NS: &str = \"acme_cloud.session\";", lib_rs)

            state_rs = (crate / "src/state.rs").read_text(encoding="utf-8")
            self.assertIn("peerparty_core::sync::traced::Mutex", state_rs)
            self.assertNotIn("std::sync::Mutex", state_rs)

            tests_rs = (crate / "src/tests.rs").read_text(encoding="utf-8")
            self.assertIn(
                "peerparty_hook_rt::conformance::assert_baas_http_conformance",
                tests_rs,
            )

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


if __name__ == "__main__":
    unittest.main()
