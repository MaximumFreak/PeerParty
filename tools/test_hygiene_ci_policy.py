#!/usr/bin/env python3
"""Unit tests for Dockerfile FROM digest pinning and tool-based signing step checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from hygiene import ci_checks, ci_policy_checks  # noqa: E402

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

    def test_workflow_container_and_services_require_sha256_digest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)

            (wf / "ok.yml").write_text(
                "jobs:\n"
                "  a:\n"
                "    container:\n"
                f"      image: ghcr.io/example/ci:1.0@sha256:{_DIGEST}\n"
                "    services:\n"
                "      redis:\n"
                f"        image: redis:7@sha256:{_DIGEST}\n"
                "  b:\n"
                "    container: ${{ matrix.image }}\n"
                "    services:\n"
                "      db:\n"
                '        image: "${{ env.DB_IMAGE }}"\n',
                encoding="utf-8",
            )
            self.assertEqual(ci_policy_checks.check_action_sha_pinning(root), [])

            (wf / "bad.yml").write_text(
                "jobs:\n"
                "  a:\n"
                "    container:\n"
                "      image: ghcr.io/example/ci:1.0\n"
                "    services:\n"
                "      redis:\n"
                "        image: redis:7@sha256:deadbeef\n"
                "  b:\n"
                "    container: ubuntu:22.04\n",
                encoding="utf-8",
            )
            errs = ci_policy_checks.check_action_sha_pinning(root)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("bad.yml:4" in e and "container image" in e for e in errs), errs)
            self.assertTrue(any("bad.yml:7" in e and "services image" in e for e in errs), errs)
            self.assertTrue(any("bad.yml:9" in e and "ubuntu:22.04" in e for e in errs), errs)

    def test_ci_image_tag_enforces_cosign_sha256_verification(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            act_file = root / ".github" / "actions" / "verify-ci-image" / "action.yml"
            act_file.parent.mkdir(parents=True)
            sha_ok = "9" * 64
            sha_bad = "1" * 64
            (root / ".github" / "tool-versions.toml").write_text(
                '[tools.cosign]\nversion = "3.1.5"\n'
                f'sha256_linux_x86_64 = "{sha_ok}"\n'
                'locations = [".github/actions/verify-ci-image/action.yml"]\n',
                encoding="utf-8",
            )
            head = (
                "steps:\n"
                "  - name: Install\n"
                f"    uses: sigstore/cosign-installer@{_ACTION_SHA}\n"
                "    with:\n"
                "      cosign-release: v3.1.5\n"
            )
            act_file.write_text(
                f"{head}"
                "  - name: Verify\n"
                "    run: |\n"
                f'      COSIGN_SHA256="{sha_ok}"\n'
                '      printf "%s  %s\\n" "$COSIGN_SHA256" "$(command -v cosign)" | sha256sum -c -\n',
                encoding="utf-8",
            )
            self.assertEqual(ci_checks.check_ci_image_tags(root), [])

            act_file.write_text(head, encoding="utf-8")
            errs = ci_checks.check_ci_image_tags(root)
            self.assertTrue(
                any(
                    "verify-ci-image/action.yml" in e and f'COSIGN_SHA256="{sha_ok}"' in e
                    for e in errs
                ),
                errs,
            )

            act_file.write_text(
                f'{head}  - name: Verify\n    run: COSIGN_SHA256="{sha_bad}"\n',
                encoding="utf-8",
            )
            errs = ci_checks.check_ci_image_tags(root)
            self.assertTrue(
                any(
                    "verify-ci-image/action.yml" in e
                    and f"cosign SHA-256 {sha_bad}" in e
                    and sha_ok in e
                    for e in errs
                ),
                errs,
            )

    def test_structural_yaml_handles_block_scalars_multiline_anchors_and_expressions(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)

            # Ignore block scalar lines, resolve multiline/anchors, and allowlist expressions.
            (wf / "structural.yml").write_text(
                "x-pinned-img: &pinned_img\n"
                f"  ghcr.io/example/ci:1.0@sha256:{_DIGEST}\n"
                "jobs:\n"
                "  ok:\n"
                "    container:\n"
                "      image: *pinned_img\n"
                "    services:\n"
                "      db:\n"
                "        image:\n"
                f'          "redis:7@sha256:{_DIGEST}" # trailing comment\n'
                "    steps:\n"
                "      - name: Valid multiline uses\n"
                "        uses:\n"
                f"          actions/checkout@{_ACTION_SHA}\n"
                "      - name: Script with YAML-like text\n"
                "        run: |\n"
                "          echo 'uses: evil/action@main'\n"
                "          echo 'container: ubuntu:latest'\n"
                "          echo 'image: alpine:3.20'\n"
                "  expr_ok:\n"
                "    container: ${{ matrix.image }}\n"
                "    services:\n"
                "      cache:\n"
                '        image: "${{ vars.CACHE_IMAGE }}"\n'
                "  partial_expr_bad:\n"
                '    container: "ubuntu:${{ env.TAG }}"\n'
                "    services:\n"
                "      bad:\n"
                "        image:\n"
                "          redis:7-alpine\n"
                "    steps:\n"
                "      - name: Bad multiline uses\n"
                "        uses:\n"
                "          actions/setup-node@v4\n",
                encoding="utf-8",
            )
            errs = ci_policy_checks.check_action_sha_pinning(root)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("ubuntu:${{ env.TAG }}" in e for e in errs), errs)
            self.assertTrue(any("redis:7-alpine" in e for e in errs), errs)
            self.assertTrue(any("actions/setup-node@v4" in e for e in errs), errs)

    def test_structural_yaml_anchors_resolve_unpinned_images(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "anchor.yml").write_text(
                "jobs:\n"
                "  first:\n"
                "    container:\n"
                "      image: &unpinned ghcr.io/example/app:latest\n"
                "  second:\n"
                "    services:\n"
                "      app:\n"
                "        image: *unpinned\n",
                encoding="utf-8",
            )
            errs = ci_policy_checks.check_action_sha_pinning(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(
                any("container image `ghcr.io/example/app:latest`" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("services image `ghcr.io/example/app:latest`" in e for e in errs),
                errs,
            )


if __name__ == "__main__":
    unittest.main()
