#!/usr/bin/env python3
"""Unit tests for tools/hygiene_check.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class HygieneCheckTests(unittest.TestCase):
    def test_iter_prod_lines_skips_cfg_test_module(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "lib.rs"
            p.write_text(
                "fn prod() { let _ = map.get(&k); }\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t() { let _ = map.get(&k).unwrap(); }\n"
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertIn("fn prod() { let _ = map.get(&k); }", lines)
            self.assertIn("fn after() {}", lines)
            self.assertFalse(any("unwrap" in l for l in lines))

    def test_iter_prod_lines_skips_whole_test_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "test_only.rs"
            p.write_text("#![cfg(test)]\nfn f() { map.get(&1).unwrap(); }\n", encoding="utf-8")
            self.assertEqual(list(hc.iter_prod_lines(p)), [])

    def test_ci_image_tag_matches_toolchain(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8")
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0\n"
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:latest\n"
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:${{ steps.rust.outputs.channel }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

    def test_ci_image_tag_detects_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8")
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("1.100.0", errs[0])
            self.assertIn("1.101.0", errs[0])

    def test_regex_rules(self) -> None:
        self.assertIsNotNone(hc.BRITTLE_UNWRAP_RE.search("map.get(&k).unwrap()"))
        self.assertIsNone(hc.BRITTLE_UNWRAP_RE.search("ONCE.get().unwrap()"))
        self.assertIsNotNone(hc.RAW_DETOUR_RE.search("static HOOK: OnceLock<GenericDetour<Fn>> = ..."))
        self.assertIsNotNone(hc.UNTRACED_MUTEX_RE.search("use std::sync::Mutex;"))
        self.assertIsNone(
            hc.UNTRACED_MUTEX_RE.search(
                hc.TRACED_GROUP_RE.sub("", "use peerparty_core::sync::traced::{Mutex, RwLock};")
            )
        )
        self.assertIsNotNone(hc.ENV_LIT_RE.search('std::env::var("PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('option_env!("PEERPARTY_FOO")'))


if __name__ == "__main__":
    unittest.main()
