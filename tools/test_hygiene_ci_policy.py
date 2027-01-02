#!/usr/bin/env python3
"""Unit tests for Dockerfile FROM digest pinning and tool-based signing step checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from hygiene import ci_policy_checks  # noqa: E402

_DIGEST = "a" * 64
_ACTION_SHA = "b" * 40


class HygieneCiPolicyTests(unittest.TestCase):
    def test_dockerfile_from_requires_sha256_digest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            ci_dir = root / ".github" / "ci"
            dev_dir = root / ".devcontainer"
            ci_dir.mkdir(parents=True)
            dev_dir.mkdir(parents=True)

            (ci_dir / "Dockerfile.linux").write_text(
                f"FROM ubuntu:22.04@sha256:{_DIGEST} AS base\nFROM base AS final\nFROM scratch\n",
                encoding="utf-8",
            )
            (dev_dir / "Dockerfile").write_text(
                f"FROM --platform=linux/amd64 ghcr.io/example/ci:1.0@sha256:{_DIGEST}\n",
                encoding="utf-8",
            )
            self.assertEqual(ci_policy_checks.check_action_sha_pinning(root), [])

            (ci_dir / "Dockerfile.linux").write_text(
                "FROM ubuntu:22.04\nFROM alpine:3.20@sha256:deadbeef\n",
                encoding="utf-8",
            )
            (dev_dir / "Dockerfile").write_text(
                f"FROM ghcr.io/example/ci:1.0@sha256:{'A' * 64}\n",
                encoding="utf-8",
            )
            errs = ci_policy_checks.check_action_sha_pinning(root)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("Dockerfile.linux:1" in e and "ubuntu:22.04" in e for e in errs))
            self.assertTrue(any("Dockerfile.linux:2" in e and "alpine:3.20" in e for e in errs))
            self.assertTrue(any(".devcontainer/Dockerfile:1" in e for e in errs))

    def test_signing_steps_detects_tools_independent_of_name(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "release.yml").write_text(
                "jobs:\n"
                "  publish:\n"
                "    steps:\n"
                "      - name: Finalize container\n"
                "        run: cosign sign --yes ghcr.io/example/app@sha256:abc\n"
                "      - name: Authenticode step\n"
                "        run: signtool sign /fd SHA256 app.exe\n"
                "      - name: Provenance metadata\n"
                f"        uses: actions/attest-build-provenance@{_ACTION_SHA}\n",
                encoding="utf-8",
            )
            self.assertEqual(ci_policy_checks.check_signing_steps(root), [])

            (wf / "release.yml").write_text(
                "jobs:\n"
                "  publish:\n"
                "    steps:\n"
                "      - name: Finalize container\n"
                "        continue-on-error: true\n"
                "        run: cosign sign --yes ghcr.io/example/app@sha256:abc\n"
                "      - name: Authenticode step\n"
                "        continue-on-error: true\n"
                "        run: signtool sign /fd SHA256 app.exe\n"
                "      - name: Provenance metadata\n"
                "        continue-on-error: true\n"
                f"        uses: actions/attest-build-provenance@{_ACTION_SHA}\n"
                "      - name: Sign release binary\n"
                "        run: echo skipping\n",
                encoding="utf-8",
            )
            errs = ci_policy_checks.check_signing_steps(root)
            self.assertEqual(len(errs), 4, errs)
            self.assertTrue(
                any("Finalize container" in e and "continue-on-error" in e for e in errs)
            )
            self.assertTrue(
                any("Authenticode step" in e and "continue-on-error" in e for e in errs)
            )
            self.assertTrue(
                any("Provenance metadata" in e and "continue-on-error" in e for e in errs)
            )
            self.assertTrue(any("Sign release binary" in e and "claims signing" in e for e in errs))

    def test_signing_steps_accepts_signtool_and_attest_with_sign_name(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "release.yml").write_text(
                "jobs:\n"
                "  publish:\n"
                "    steps:\n"
                "      - name: Sign Windows binary\n"
                "        run: signtool sign /fd SHA256 app.exe\n"
                "      - name: Sign provenance\n"
                f"        uses: actions/attest-build-provenance@{_ACTION_SHA}\n",
                encoding="utf-8",
            )
            self.assertEqual(ci_policy_checks.check_signing_steps(root), [])


if __name__ == "__main__":
    unittest.main()
