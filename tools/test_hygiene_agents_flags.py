#!/usr/bin/env python3
"""Unit tests for AGENTS.md verify.py flag count parity checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from hygiene.agents_checks import check_agents_verify_flags  # noqa: E402


class AgentsVerifyFlagCountTests(unittest.TestCase):
    def test_rejects_mismatched_flag_count_in_agents_md(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "tools" / "verify").mkdir(parents=True)
            (root / "tools" / "verify" / "__init__.py").write_text(
                'parser.add_argument("--all", action="store_true")\n'
                'parser.add_argument("--dry-run", action="store_true")\n',
                encoding="utf-8",
            )
            (root / "CONTRIBUTING.md").write_text(
                "## Development & Verification\n\n"
                "- `--all`: full workspace.\n"
                "- `--dry-run`: preview.\n\n"
                "## Next\n",
                encoding="utf-8",
            )
            (root / "AGENTS.md").write_text(
                "See CONTRIBUTING.md for the full 18-flag reference.\n"
                "```\n"
                "Ignore fenced 99-flag example.\n"
                "```\n",
                encoding="utf-8",
            )
            errs = check_agents_verify_flags(root)
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:1: prose claims `18-flag` "
                    "but tools/verify/__init__.py defines 2 flags"
                ],
            )

    def test_accepts_matching_flag_count_in_agents_md(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "tools" / "verify").mkdir(parents=True)
            (root / "tools" / "verify" / "__init__.py").write_text(
                'parser.add_argument("--all", action="store_true")\n'
                'parser.add_argument("--dry-run", action="store_true")\n',
                encoding="utf-8",
            )
            (root / "CONTRIBUTING.md").write_text(
                "## Development & Verification\n\n"
                "- `--all`: full workspace.\n"
                "- `--dry-run`: preview.\n\n"
                "## Next\n",
                encoding="utf-8",
            )
            (root / "AGENTS.md").write_text(
                "See CONTRIBUTING.md for the full 2-flag reference.\n",
                encoding="utf-8",
            )
            self.assertEqual(check_agents_verify_flags(root), [])


if __name__ == "__main__":
    unittest.main()
