"""Unit tests for .github/tool-versions.toml URL/SHA hygiene checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import hygiene_check as hc


class ToolVersionsHygieneTests(unittest.TestCase):
    """Tests for pinned tool URL and SHA-256 validation."""

    def test_tool_versions_validates_url_and_sha_pair(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            (root / ".github").mkdir(parents=True)
            (root / ".github" / "tool-versions.toml").write_text(
                '[tools.demo]\nversion = "1.2.3"\n'
                'url_linux_x86_64 = "https://example.com/demo-1.2.0.tar.gz"\n'
                'sha256_linux_x86_64 = "not-a-sha"\n',
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("without a valid 64-hex sha256_linux_x86_64" in e for e in errs), errs
            )
            self.assertTrue(any("does not contain pinned version '1.2.3'" in e for e in errs), errs)


if __name__ == "__main__":
    unittest.main()
