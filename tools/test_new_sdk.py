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
                "docs/design.md",
                "### Acme Net (`hook_acme/`)",
                "AGENTS.md",
                "## Layout",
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
            self.assertIn("## Verification", agents_md)

            cargo = (crate / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn('name = "peerparty_hook_acme_cloud"', cargo)
            self.assertIn('peerparty_base = { path = "../../core/base" }', cargo)
            self.assertIn("rust-version.workspace = true", cargo)
            self.assertIn("[lints]\nworkspace = true", cargo)
            self.assertIn('features = ["test-util"]', cargo)

            lib_rs = (crate / "src/lib.rs").read_text(encoding="utf-8")
            self.assertIn("#![forbid(unsafe_code)]", lib_rs)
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

            http_rs = (crate / "src/acme_cloud/http.rs").read_text(encoding="utf-8")
            self.assertIn("Json::u64(", http_rs)
            self.assertNotIn("Json::num(", http_rs)

            state_rs = (crate / "src/acme_cloud/state.rs").read_text(encoding="utf-8")
            self.assertIn("peerparty_base::sync::traced::Mutex", state_rs)
            self.assertIn("lock_ordered(", state_rs)
            self.assertNotIn("STATE.lock().map(", state_rs)
            self.assertNotIn("if let Ok(mut s) = STATE.lock()", state_rs)
            self.assertNotIn("std::sync::Mutex", state_rs)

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

    def test_json_output_mode(self) -> None:
        import json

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
            self.assertIn("### Acme Json (`hook_acme_json/`)", payload["checklist"])


if __name__ == "__main__":
    unittest.main()
