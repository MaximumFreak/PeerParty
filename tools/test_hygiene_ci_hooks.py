#!/usr/bin/env python3
"""Unit tests for profile-prefixed hook cache key parity checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from hygiene import ci_checks  # noqa: E402


class HygieneCiHookCacheTests(unittest.TestCase):
    def test_check_hook_cache_key_parity_supports_profile_prefixes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            expr = (
                "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' "
                "&& 'nightly' || 'testexe' }}"
            )
            (wf / "ci.yml").write_text(
                f"key: hooks-{expr}-v8-x64-abc\nkey: hooks-{expr}-v8-${{{{ matrix.arch }}}}-def\n",
                encoding="utf-8",
            )
            (wf / "nightly.yml").write_text(
                "key: hooks-nightly-v8-x64-abc\n"
                "key: hooks-nightly-v8-x86-abc\n"
                "key: hooks-nightly-v8-${{ matrix.arch }}-def\n",
                encoding="utf-8",
            )
            self.assertEqual(ci_checks.check_hook_cache_key_parity(root), [])

            (wf / "nightly.yml").write_text(
                "key: hooks-nightly-v7-x64-abc\n",
                encoding="utf-8",
            )
            errs = ci_checks.check_hook_cache_key_parity(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("nightly.yml:1", errs[0])
            self.assertIn("v7", errs[0])
            self.assertIn("v8", errs[0])


if __name__ == "__main__":
    unittest.main()
