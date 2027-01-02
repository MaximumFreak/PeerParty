#!/usr/bin/env python3
"""Unit tests for CI image tag, cache key parity, and nightly pin hygiene checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402

_SHA = "a" * 40
_HOOK_KEY = "key: hooks-testexe-v5-x64-test\n"


class HygieneCiTests(unittest.TestCase):
    def test_ci_image_tag_matches_toolchain(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            digest = "0" * 64
            (wf / "ci.yml").write_text(
                _HOOK_KEY
                + f"image: ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0@sha256:{digest}\n"
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:latest\n"
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:${{ steps.rust.outputs.channel }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

    def test_ci_image_tag_requires_sha256_digest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            digest_ok = "a" * 64
            (wf / "ci.yml").write_text(
                _HOOK_KEY
                + f"image: ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0@sha256:{digest_ok}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (wf / "ci.yml").write_text(
                _HOOK_KEY
                + f"image: ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0@sha256:{digest_ok}\n"
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0\n"
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0@sha256:bad\n"
                f"image: ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0@md5:{digest_ok}\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(errs), 4, errs)
            self.assertTrue(any("1.100.0" in e and "expected 1.101.0" in e for e in errs), errs)
            self.assertTrue(any("without a sha256 digest" in e for e in errs), errs)
            self.assertTrue(any("invalid digest @sha256:bad" in e for e in errs), errs)
            self.assertTrue(any("invalid digest @md5:" in e for e in errs), errs)

    def test_ci_image_tag_detects_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            digest = "0" * 64
            (wf / "ci.yml").write_text(
                _HOOK_KEY
                + f"image: ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0@sha256:{digest}\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("1.100.0", errs[0])
            self.assertIn("1.101.0", errs[0])

    def test_ci_image_tag_checks_dockerfile_rust_channel(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            ci_dir = root / ".github" / "ci"
            ci_dir.mkdir(parents=True)
            df = ci_dir / "Dockerfile.linux"
            sha_ok = "a" * 64
            df.write_text(
                f"FROM ubuntu:22.04@sha256:{sha_ok}\nARG RUST_CHANNEL=1.101.0\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            df.write_text(
                f"FROM ubuntu:22.04@sha256:{sha_ok}\nARG RUST_CHANNEL=1.100.0\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("Dockerfile.linux", errs[0])
            self.assertIn("1.100.0", errs[0])
            self.assertIn("1.101.0", errs[0])

    def test_ci_image_tag_checks_actions_rust_version_nextest_and_appimagetool(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            (root / "Cargo.toml").write_text(
                '[workspace.package]\nrust-version = "1.101.0"\n', encoding="utf-8"
            )
            fuzz_dir = root / "fuzz"
            fuzz_dir.mkdir()
            (fuzz_dir / "Cargo.toml").write_text(
                '[package]\nrust-version = "1.101.0"\n', encoding="utf-8"
            )
            ci_dir = root / ".github" / "ci"
            ci_dir.mkdir(parents=True)
            sha_ok = "a" * 64
            (ci_dir / "Dockerfile.linux").write_text(
                f"FROM ubuntu:22.04@sha256:{sha_ok}\n"
                "ARG RUST_CHANNEL=1.101.0\n"
                'NEXTEST_VERSION="0.9.154"\n'
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{sha_ok}"\n',
                encoding="utf-8",
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "key: tool-cargo-nextest-0.9.154-Linux-X64\ntool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            (wf / "release.yml").write_text(
                "tool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            act_dir = root / ".github" / "actions" / "package-appimage"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                f"image: ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0@sha256:{sha_ok}\n"
                f"key: appimagetool-1.9.1-{sha_ok}\n"
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{sha_ok}"\n',
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            sha_bad = "b" * 64
            (root / "Cargo.toml").write_text(
                '[workspace.package]\nrust-version = "1.100.0"\n', encoding="utf-8"
            )
            (fuzz_dir / "Cargo.toml").write_text(
                '[package]\nrust-version = "1.99.0"\n', encoding="utf-8"
            )
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "key: tool-cargo-nextest-0.9.153-Linux-X64\ntool: nextest@0.9.153\n",
                encoding="utf-8",
            )
            (wf / "release.yml").write_text(
                "tool: nextest@0.9.152\n",
                encoding="utf-8",
            )
            (act_dir / "action.yml").write_text(
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0\n"
                f"key: appimagetool-1.9.0-{sha_bad}\n"
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.0/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{sha_bad}"\n',
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("package-appimage/action.yml:1" in e and "1.100.0" in e for e in errs), errs
            )
            self.assertTrue(
                any("Cargo.toml" in e and "rust-version" in e and "1.100.0" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("fuzz/Cargo.toml" in e and "rust-version" in e and "1.99.0" in e for e in errs),
                errs,
            )
            self.assertTrue(any("ci.yml" in e and "cargo-nextest 0.9.153" in e for e in errs), errs)
            self.assertTrue(
                any("release.yml" in e and "cargo-nextest 0.9.152" in e for e in errs), errs
            )
            self.assertTrue(any("appimagetool version 1.9.0" in e for e in errs), errs)
            self.assertTrue(any(f"appimagetool SHA-256 {sha_bad}" in e for e in errs), errs)

    def test_ci_image_tag_checks_install_action_cache_key_parity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Restore ruff\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.8-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Restore cargo-nextest\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/cargo-nextest\n"
                "          key: tool-cargo-nextest-0.9.154-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install cargo-nextest\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Restore ruff\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Restore cargo-nextest\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/cargo-nextest\n"
                "          key: tool-cargo-nextest-0.9.153-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install cargo-nextest\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("ruff@0.17.8" in e and "tool-ruff-0.17.7" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("nextest@0.9.154" in e and "tool-cargo-nextest-0.9.153" in e for e in errs),
                errs,
            )

    def test_ci_image_tag_checks_install_action_save_key_and_composite_action(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Restore ruff\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.8-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Save ruff\n"
                f"        uses: actions/cache/save@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            act_dir = root / ".github" / "actions" / "lint"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                "    - name: Restore typos\n"
                f"      uses: actions/cache/restore@{_SHA}\n"
                "      with:\n"
                "        key: tool-typos-1.53.0-${{ runner.os }}\n"
                "    - name: Install typos\n"
                f"      uses: taiki-e/install-action@{_SHA}\n"
                "      with:\n"
                "        tool: typos@1.53.0\n"
                "    - name: Save typos\n"
                f"      uses: actions/cache/save@{_SHA}\n"
                "      with:\n"
                "        key: tool-typos-1.52.0-${{ runner.os }}\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any(
                    "ruff@0.17.8" in e
                    and "trailing save cache key" in e
                    and "tool-ruff-0.17.7" in e
                    for e in errs
                ),
                errs,
            )
            self.assertTrue(
                any(
                    "lint/action.yml" in e and "typos@1.53.0" in e and "tool-typos-1.52.0" in e
                    for e in errs
                ),
                errs,
            )

    def test_ci_image_tag_step_boundary_save_key_and_composite_actionlint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Restore ruff\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.8-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Save ruff\n"
                "        # Comment padding to push key more than 12 lines past tool:\n"
                "        # Line 2\n"
                "        # Line 3\n"
                "        # Line 4\n"
                "        # Line 5\n"
                "        # Line 6\n"
                "        # Line 7\n"
                "        if: >-\n"
                "          steps.restore-ruff.outputs.cache-hit != 'true'\n"
                "          && runner.os == 'Linux'\n"
                "          && runner.arch == 'X64'\n"
                f"        uses: actions/cache/save@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any(
                    "ruff@0.17.8" in e
                    and "trailing save cache key" in e
                    and "tool-ruff-0.17.7" in e
                    for e in errs
                ),
                errs,
            )

            (wf / "ci.yml").write_text(
                _HOOK_KEY + "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Run ruff\n"
                "        run: ruff check .\n"
                "      - name: Save unrelated ruff cache\n"
                f"        uses: actions/cache/save@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            act_dir = root / ".github" / "actions" / "check-workflows"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                "runs:\n"
                "  using: composite\n"
                "  steps:\n"
                "    - name: Restore actionlint\n"
                f"      uses: actions/cache/restore@{_SHA}\n"
                "      with:\n"
                "        key: tool-actionlint-1.7.11-${{ runner.os }}-${{ runner.arch }}\n"
                "    - name: Install actionlint\n"
                "      shell: bash\n"
                "      run: |\n"
                '        url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "    - name: Save actionlint\n"
                f"      uses: actions/cache/save@{_SHA}\n"
                "      with:\n"
                "        key: tool-actionlint-1.7.10-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any(
                    "check-workflows/action.yml" in e
                    and "tool-actionlint-1.7.11" in e
                    and "expected 1.7.12" in e
                    for e in errs
                ),
                errs,
            )
            self.assertTrue(
                any(
                    "check-workflows/action.yml" in e
                    and "tool-actionlint-1.7.10" in e
                    and "expected 1.7.12" in e
                    for e in errs
                ),
                errs,
            )

    def test_ci_image_tag_symmetric_restore_step_boundary_and_uses_anchor(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Restore ruff\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                "        # Comment padding to push tool: more than 12 lines past key:\n"
                "        # Line 2\n"
                "        # Line 3\n"
                "        # Line 4\n"
                "        # Line 5\n"
                "        # Line 6\n"
                "        # Line 7\n"
                "        if: >-\n"
                "          steps.restore-ruff.outputs.cache-hit != 'true'\n"
                "          && runner.os == 'Linux'\n"
                "          && runner.arch == 'X64'\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any(
                    "ruff@0.17.8" in e and "adjacent cache key" in e and "tool-ruff-0.17.7" in e
                    for e in errs
                ),
                errs,
            )

            (wf / "ci.yml").write_text(
                _HOOK_KEY + "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Restore ruff\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Prepare workspace\n"
                "        run: echo ok\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (wf / "ci.yml").write_text(
                _HOOK_KEY + "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Note about actions/cache/save@v4\n"
                "        run: echo 'not actions/cache/save@v4'\n"
                "        with:\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

    def test_ci_image_tag_checks_actionlint_cache_key_parity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Restore actionlint\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.12-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "      - name: Save actionlint\n"
                f"        uses: actions/cache/save@{_SHA}\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.12-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Restore actionlint\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.10-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "      - name: Save actionlint\n"
                f"        uses: actions/cache/save@{_SHA}\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.11-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("tool-actionlint-1.7.10" in e and "expected 1.7.12" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("tool-actionlint-1.7.11" in e and "expected 1.7.12" in e for e in errs),
                errs,
            )

            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Restore actionlint\n"
                f"        uses: actions/cache/restore@{_SHA}\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.12-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "      - name: Save actionlint\n"
                f"        uses: actions/cache/save@{_SHA}\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.11-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            save_only_errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(save_only_errs), 1, save_only_errs)
            self.assertIn("tool-actionlint-1.7.11", save_only_errs[0])
            self.assertIn("expected 1.7.12", save_only_errs[0])

    def test_check_nightly_pins_detects_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "fuzz.yml").write_text(
                "run: rustup install nightly-2026-12-01\n", encoding="utf-8"
            )
            (wf / "miri.yml").write_text(
                "run: rustup install nightly-2026-12-01\n", encoding="utf-8"
            )
            (wf / "sanitizers.yml").write_text(
                "run: rustup install nightly-2026-12-01\n", encoding="utf-8"
            )
            self.assertEqual(hc.check_nightly_pins(root), [])

            (wf / "sanitizers.yml").write_text(
                "run: rustup install nightly-2026-11-15\n", encoding="utf-8"
            )
            errs = hc.check_nightly_pins(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("sanitizers.yml:1", errs[0])
            self.assertIn("nightly-2026-11-15", errs[0])
            self.assertIn("nightly-2026-12-01", errs[0])

    def test_ci_image_tag_enforces_tool_versions_toml_parity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            ci_dir = root / ".github" / "ci"
            ci_dir.mkdir(parents=True)
            nx_sha = "1" * 64
            ai_sha = "2" * 64
            al_sha = "3" * 64
            (root / ".github" / "tool-versions.toml").write_text(
                "[tools.cargo-nextest]\n"
                'version = "0.9.154"\n'
                f'sha256_linux_x86_64 = "{nx_sha}"\n'
                'locations = [".github/ci/Dockerfile.linux", ".github/workflows/ci.yml"]\n\n'
                "[tools.ruff]\n"
                'version = "0.17.8"\n'
                'locations = [".github/workflows/ci.yml"]\n\n'
                "[tools.actionlint]\n"
                'version = "1.7.12"\n'
                f'sha256_linux_x86_64 = "{al_sha}"\n'
                'locations = [".github/workflows/ci.yml"]\n\n'
                "[tools.appimagetool]\n"
                'version = "1.9.1"\n'
                f'sha256_linux_x86_64 = "{ai_sha}"\n'
                'locations = [".github/ci/Dockerfile.linux", ".github/actions/package-appimage/action.yml"]\n',
                encoding="utf-8",
            )
            (ci_dir / "Dockerfile.linux").write_text(
                "ARG RUST_CHANNEL=1.101.0\n"
                'NEXTEST_VERSION="0.9.154"\n'
                f'NEXTEST_SHA256="{nx_sha}"\n'
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{ai_sha}"\n',
                encoding="utf-8",
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Install cargo-nextest\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: nextest@0.9.154\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                f'          sha="{al_sha}"\n',
                encoding="utf-8",
            )
            act_dir = root / ".github" / "actions" / "package-appimage"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                f"key: appimagetool-1.9.1-{ai_sha}\n"
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{ai_sha}"\n',
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            bad_sha = "f" * 64
            (ci_dir / "Dockerfile.linux").write_text(
                "ARG RUST_CHANNEL=1.101.0\n"
                'NEXTEST_VERSION="0.9.153"\n'
                f'NEXTEST_SHA256="{bad_sha}"\n'
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{ai_sha}"\n',
                encoding="utf-8",
            )
            (wf / "ci.yml").write_text(
                _HOOK_KEY + "      - name: Install cargo-nextest\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: nextest@0.9.153\n"
                "      - name: Install ruff\n"
                f"        uses: taiki-e/install-action@{_SHA}\n"
                "        with:\n"
                "          tool: ruff@0.17.7\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                f'          sha="{bad_sha}"\n',
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("cargo-nextest 0.9.153" in e and "tool-versions.toml" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any(
                    f"cargo-nextest SHA-256 {bad_sha}" in e and "tool-versions.toml" in e
                    for e in errs
                ),
                errs,
            )
            self.assertTrue(
                any(
                    "ruff 0.17.7" in e and "0.17.8" in e and "tool-versions.toml" in e for e in errs
                ),
                errs,
            )
            self.assertTrue(
                any(
                    f"actionlint SHA-256 {bad_sha}" in e and "tool-versions.toml" in e for e in errs
                ),
                errs,
            )

    def test_ci_image_tag_flags_missing_tool_versions_location(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            gh_dir = root / ".github"
            wf_dir = gh_dir / "workflows"
            wf_dir.mkdir(parents=True)
            (wf_dir / "empty.yml").write_text("name: empty\n", encoding="utf-8")
            (gh_dir / "tool-versions.toml").write_text(
                "[tools.ruff]\n"
                'version = "0.17.8"\n'
                'locations = [".github/workflows/missing.yml", ".github/workflows/empty.yml"]\n',
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("missing location '.github/workflows/missing.yml'" in e for e in errs), errs
            )
            self.assertTrue(
                any("empty.yml" in e and "no matching pin was found" in e for e in errs), errs
            )

    def test_ci_image_tag_checks_requirements_mypy_txt_parity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            gh_dir = root / ".github"
            wf_dir = gh_dir / "workflows"
            wf_dir.mkdir(parents=True)
            (gh_dir / "tool-versions.toml").write_text(
                '[tools.mypy]\nversion = "2.5.0"\nlocations = [".github/requirements-mypy.txt"]\n'
                '[tools.ruff]\nversion = "0.17.8"\nlocations = [".github/workflows/lint.yml"]\n',
                encoding="utf-8",
            )
            req = gh_dir / "requirements-mypy.txt"
            wf = wf_dir / "lint.yml"
            req.write_text("mypy==2.5.0 \\\n    --hash=sha256:abc\n", encoding="utf-8")
            wf.write_text("run: pip install ruff==0.17.8\n", encoding="utf-8")
            self.assertEqual(hc.check_ci_image_tags(root), [])
            req.write_text("mypy==2.4.1 \\\n    --hash=sha256:abc\n", encoding="utf-8")
            wf.write_text("run: pip install ruff==0.17.7\n", encoding="utf-8")
            errs = hc.check_ci_image_tags(root)
            self.assertTrue(
                any("requirements-mypy.txt:1" in e and "mypy 2.4.1" in e for e in errs), errs
            )
            self.assertTrue(any("lint.yml:1" in e and "ruff 0.17.7" in e for e in errs), errs)

    def test_check_fuzz_deny_parity(self) -> None:
        base_deny = (
            "[graph]\n"
            'targets = ["x86_64-unknown-linux-gnu"]\n\n'
            "[advisories]\n"
            "version = 2\n"
            'yanked = "deny"\n\n'
            "[licenses]\n"
            "version = 2\n"
            "confidence-threshold = 0.8\n"
            'allow = ["MIT", "Apache-2.0"]\n\n'
            "[bans]\n"
            'multiple-versions = "deny"\n'
            "skip = [\n"
            '    { crate = "windows-sys@0.52.0", reason = "root skip" },\n'
            "]\n\n"
            "[sources]\n"
            'unknown-registry = "deny"\n'
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            fuzz_dir = root / "fuzz"
            fuzz_dir.mkdir()
            (root / "deny.toml").write_text(base_deny, encoding="utf-8")
            (fuzz_dir / "deny.toml").write_text(
                base_deny.replace('"Apache-2.0"]', '"Apache-2.0", "NCSA"]').replace(
                    '    { crate = "windows-sys@0.52.0", reason = "root skip" },\n',
                    '    { crate = "windows-sys@0.52.0", reason = "root skip" },\n'
                    '    { crate = "windows-link@0.2.1", reason = "fuzz-only rustix duplicate" },\n'
                    '    { crate = "windows-sys@0.61.2", reason = "fuzz-only rustix duplicate" },\n',
                ),
                encoding="utf-8",
            )
            self.assertEqual(hc.check_fuzz_deny_parity(root), [])

            drifted = (
                base_deny.replace('yanked = "deny"', 'yanked = "warn"')
                .replace('"Apache-2.0"]', '"EPL-2.0"]')
                .replace('multiple-versions = "deny"', 'multiple-versions = "warn"')
                .replace(
                    '    { crate = "windows-sys@0.52.0", reason = "root skip" },\n',
                    '    { crate = "evil-crate@1.0.0", reason = "unauthorized" },\n',
                )
                .replace('unknown-registry = "deny"', 'unknown-registry = "warn"')
            )
            (fuzz_dir / "deny.toml").write_text(drifted, encoding="utf-8")
            errs = hc.check_fuzz_deny_parity(root)
            self.assertTrue(any("[advisories]" in e for e in errs), errs)
            self.assertTrue(any("[sources]" in e for e in errs), errs)
            self.assertTrue(any("[bans] settings" in e for e in errs), errs)
            self.assertTrue(
                any("missing root skip" in e and "windows-sys@0.52.0" in e for e in errs), errs
            )
            self.assertTrue(
                any("unauthorized extra skip" in e and "evil-crate@1.0.0" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("missing root license" in e and "Apache-2.0" in e for e in errs), errs
            )
            self.assertTrue(
                any("unauthorized extra license" in e and "EPL-2.0" in e for e in errs),
                errs,
            )

            non_crate_skip = base_deny.replace(
                '    { crate = "windows-sys@0.52.0", reason = "root skip" },\n',
                '    { crate = "windows-sys@0.52.0", reason = "root skip" },\n'
                '    { crate = "windows-sys@0.52.0", reason = "duplicate" },\n'
                '    { name = "evil-crate", version = "1.0.0" },\n',
            )
            (fuzz_dir / "deny.toml").write_text(non_crate_skip, encoding="utf-8")
            errs = hc.check_fuzz_deny_parity(root)
            self.assertTrue(any("duplicate entry" in e for e in errs), errs)
            self.assertTrue(any("unmatched non-crate skip" in e for e in errs), errs)

    def test_check_signing_steps_enforces_cosign_or_signing_action(self) -> None:
        from hygiene.ci_checks import check_signing_steps

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            sign_act = root / ".github" / "actions" / "sign-release-assets"
            sign_act.mkdir(parents=True)
            (sign_act / "action.yml").write_text(
                "name: Sign Release Assets\n"
                "runs:\n"
                "  using: composite\n"
                "  steps:\n"
                "    - name: Sign blobs\n"
                "      shell: bash\n"
                "      run: cosign sign-blob --yes --bundle foo.bundle foo\n",
                encoding="utf-8",
            )
            wrap_act = root / ".github" / "actions" / "publish-nightly"
            wrap_act.mkdir(parents=True)
            (wrap_act / "action.yml").write_text(
                "name: Publish Nightly\n"
                "runs:\n"
                "  using: composite\n"
                "  steps:\n"
                "    - name: Sign nightly\n"
                "      uses: ./.github/actions/sign-release-assets\n",
                encoding="utf-8",
            )
            (wf / "ok.yml").write_text(
                "jobs:\n"
                "  pub:\n"
                "    steps:\n"
                "      - name: Stage assets for signing\n"
                "        run: cp a b\n"
                "      - name: Sign via wrapper\n"
                "        uses: ./.github/actions/publish-nightly\n"
                "      - name: Sign directly\n"
                "        run: cosign sign --yes img\n",
                encoding="utf-8",
            )
            self.assertEqual(check_signing_steps(root), [])

            (wf / "bad.yml").write_text(
                "jobs:\n"
                "  pub:\n"
                "    steps:\n"
                "      - name: Package, attest, sign, and publish\n"
                "        run: echo nope\n",
                encoding="utf-8",
            )
            errs = check_signing_steps(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("bad.yml:4", errs[0])
            self.assertIn("claims signing", errs[0])

    def test_ci_image_tag_checks_devcontainer_dockerfile_and_ruff_requirements(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            gh_dir = root / ".github"
            gh_dir.mkdir(parents=True)
            dev_dir = root / ".devcontainer"
            dev_dir.mkdir(parents=True)
            img_sha = "1" * 64
            al_sha, bad_sha = "2" * 64, "f" * 64
            (gh_dir / "tool-versions.toml").write_text(
                f'[tools.actionlint]\nversion = "1.7.12"\nsha256_linux_x86_64 = "{al_sha}"\n'
                'locations = [".devcontainer/Dockerfile"]\n\n'
                '[tools.ruff]\nversion = "0.17.8"\n'
                'locations = [".devcontainer/Dockerfile", ".github/requirements-ruff.txt"]\n\n'
                '[tools.just]\nversion = "1.60.0"\nlocations = [".devcontainer/Dockerfile"]\n\n'
                '[tools.mypy]\nversion = "2.5.0"\n'
                'locations = [".devcontainer/Dockerfile", ".github/requirements-mypy.txt"]\n',
                encoding="utf-8",
            )
            (gh_dir / "requirements-mypy.txt").write_text(
                "mypy==2.5.0 \\\n    --hash=sha256:abc\n", encoding="utf-8"
            )
            (gh_dir / "requirements-ruff.txt").write_text(
                "ruff==0.17.8 \\\n    --hash=sha256:abc\n", encoding="utf-8"
            )
            (dev_dir / "Dockerfile").write_text(
                f"FROM ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0@sha256:{img_sha}\n"
                f"ARG ACTIONLINT_VERSION=1.7.12\nARG ACTIONLINT_SHA256={al_sha}\n"
                "ARG JUST_VERSION=1.60.0\n"
                "COPY .github/requirements-mypy.txt /tmp/requirements-mypy.txt\n"
                "COPY .github/requirements-ruff.txt /tmp/requirements-ruff.txt\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (gh_dir / "requirements-ruff.txt").write_text(
                "ruff==0.17.7 \\\n    --hash=sha256:abc\n", encoding="utf-8"
            )
            (dev_dir / "Dockerfile").write_text(
                "FROM ghcr.io/maximumfreak/peerparty-ci-linux:1.100.0\n"
                f"ARG ACTIONLINT_VERSION=1.7.11\nARG ACTIONLINT_SHA256={bad_sha}\n"
                "ARG JUST_VERSION=1.59.0\n",
                encoding="utf-8",
            )
            errs = hc.check_ci_image_tags(root)
            for needle in (
                (".devcontainer/Dockerfile:1", "1.100.0"),
                (".devcontainer/Dockerfile:1", "without a sha256 digest"),
                ("actionlint 1.7.11", "tool-versions.toml"),
                (f"actionlint SHA-256 {bad_sha}", "tool-versions.toml"),
                ("just 1.59.0", "1.60.0"),
                ("requirements-ruff.txt:1", "ruff 0.17.7"),
                ("[tools.ruff]", "no matching pin was found"),
            ):
                self.assertTrue(any(needle[0] in e and needle[1] in e for e in errs), errs)

    def test_ci_image_tag_enforces_cosign_release_pin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            act_file = root / ".github" / "actions" / "verify-ci-image" / "action.yml"
            wf_file = root / ".github" / "workflows" / "ci-image.yml"
            act_file.parent.mkdir(parents=True)
            wf_file.parent.mkdir(parents=True)
            (root / ".github" / "tool-versions.toml").write_text(
                '[tools.cosign]\nversion = "3.1.5"\nlocations = '
                '[".github/actions/verify-ci-image/action.yml", ".github/workflows/ci-image.yml"]\n',
                encoding="utf-8",
            )
            head = f"steps:\n  - name: Install\n    uses: sigstore/cosign-installer@{_SHA}\n"
            act_file.write_text(
                f"{head}    with:\n      cosign-release: v3.1.5\n", encoding="utf-8"
            )
            wf_file.write_text(
                f"{head}    with:\n      cosign-release: 'v3.1.5'\n", encoding="utf-8"
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            act_file.write_text(f"{head}  - name: Verify\n    run: cosign\n", encoding="utf-8")
            wf_file.write_text(f"{head}    with:\n      cosign-release: v3.1.4\n", encoding="utf-8")
            errs = hc.check_ci_image_tags(root)
            for a, b in (
                ("verify-ci-image/action.yml:3", "without cosign-release: v3.1.5"),
                ("ci-image.yml:5", "pins cosign-release v3.1.4, expected v3.1.5"),
            ):
                self.assertTrue(any(a in e and b in e for e in errs), errs)

            act_file.write_text(f"{head}    with:\n      cosign-release: 3.1.5\n", encoding="utf-8")
            wf_file.write_text(f"{head}    with:\n      cosign-release: v3.1.5\n", encoding="utf-8")
            errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("pins cosign-release 3.1.5, expected v3.1.5", errs[0])


if __name__ == "__main__":
    unittest.main()
