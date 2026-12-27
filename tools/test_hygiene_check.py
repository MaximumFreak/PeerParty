#!/usr/bin/env python3
"""Unit tests for tools/hygiene_check.py."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402
import workspace_graph as wg  # noqa: E402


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
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8"
            )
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
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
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

    def test_ci_image_tag_checks_dockerfile_rust_channel(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "rust-toolchain.toml").write_text(
                '[toolchain]\nchannel = "1.101.0"\n', encoding="utf-8"
            )
            ci_dir = root / ".github" / "ci"
            ci_dir.mkdir(parents=True)
            df = ci_dir / "Dockerfile.linux"
            df.write_text("FROM ubuntu:22.04\nARG RUST_CHANNEL=1.101.0\n", encoding="utf-8")
            self.assertEqual(hc.check_ci_image_tags(root), [])

            df.write_text("FROM ubuntu:22.04\nARG RUST_CHANNEL=1.100.0\n", encoding="utf-8")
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
                "FROM ubuntu:22.04\n"
                "ARG RUST_CHANNEL=1.101.0\n"
                'NEXTEST_VERSION="0.9.154"\n'
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{sha_ok}"\n',
                encoding="utf-8",
            )
            wf = root / ".github" / "workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(
                "key: tool-cargo-nextest-0.9.154-Linux-X64\ntool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            (wf / "release.yml").write_text(
                "tool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            act_dir = root / ".github" / "actions" / "package-appimage"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                "image: ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0\n"
                f"key: appimagetool-1.9.1-{sha_ok}\n"
                'APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"\n'
                f'APPIMAGETOOL_SHA256="{sha_ok}"\n',
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            # Introduce drift across every new check.
            sha_bad = "b" * 64
            (root / "Cargo.toml").write_text(
                '[workspace.package]\nrust-version = "1.100.0"\n', encoding="utf-8"
            )
            (fuzz_dir / "Cargo.toml").write_text(
                '[package]\nrust-version = "1.99.0"\n', encoding="utf-8"
            )
            (wf / "ci.yml").write_text(
                "key: tool-cargo-nextest-0.9.153-Linux-X64\ntool: nextest@0.9.153\n",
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
                "      - name: Restore ruff\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.8-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Restore cargo-nextest\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/cargo-nextest\n"
                "          key: tool-cargo-nextest-0.9.154-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install cargo-nextest\n"
                "        uses: taiki-e/install-action@v2\n"
                "        with:\n"
                "          tool: nextest@0.9.154\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (wf / "ci.yml").write_text(
                "      - name: Restore ruff\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Restore cargo-nextest\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/cargo-nextest\n"
                "          key: tool-cargo-nextest-0.9.153-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install cargo-nextest\n"
                "        uses: taiki-e/install-action@v2\n"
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
                "      - name: Restore ruff\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.8-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Save ruff\n"
                "        uses: actions/cache/save@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            act_dir = root / ".github" / "actions" / "lint"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                "    - name: Restore typos\n"
                "      uses: actions/cache/restore@v4\n"
                "      with:\n"
                "        key: tool-typos-1.53.0-${{ runner.os }}\n"
                "    - name: Install typos\n"
                "      uses: taiki-e/install-action@v2\n"
                "      with:\n"
                "        tool: typos@1.53.0\n"
                "    - name: Save typos\n"
                "      uses: actions/cache/save@v4\n"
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
            # (i) Trailing actions/cache/save >12 lines below taiki-e/install-action is still caught.
            (wf / "ci.yml").write_text(
                "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Restore ruff\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.8-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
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
                "        uses: actions/cache/save@v4\n"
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

            # (ii) A non-save step between install-action and a later unrelated cache/save does not false-positive.
            (wf / "ci.yml").write_text(
                "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n"
                "      - name: Run ruff\n"
                "        run: ruff check .\n"
                "      - name: Save unrelated ruff cache\n"
                "        uses: actions/cache/save@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            # (iii) An actionlint cache-key mismatch inside .github/actions/<name>/action.yml is caught.
            act_dir = root / ".github" / "actions" / "check-workflows"
            act_dir.mkdir(parents=True)
            (act_dir / "action.yml").write_text(
                "runs:\n"
                "  using: composite\n"
                "  steps:\n"
                "    - name: Restore actionlint\n"
                "      uses: actions/cache/restore@v4\n"
                "      with:\n"
                "        key: tool-actionlint-1.7.11-${{ runner.os }}-${{ runner.arch }}\n"
                "    - name: Install actionlint\n"
                "      shell: bash\n"
                "      run: |\n"
                '        url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "    - name: Save actionlint\n"
                "      uses: actions/cache/save@v4\n"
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
            # (i) Preceding actions/cache/restore key mismatch >12 lines above taiki-e/install-action is still caught.
            (wf / "ci.yml").write_text(
                "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Restore ruff\n"
                "        uses: actions/cache/restore@v4\n"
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
                "        uses: taiki-e/install-action@v2\n"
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

            # (ii) A non-install step between actions/cache/restore and a later taiki-e/install-action does not false-positive.
            (wf / "ci.yml").write_text(
                "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Restore ruff\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          path: ~/.cargo/bin/ruff\n"
                "          key: tool-ruff-0.17.7-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Prepare workspace\n"
                "        run: echo ok\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
                "        with:\n"
                "          tool: ruff@0.17.8\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            # (iii) A name: or run: line mentioning actions/cache/save does not misclassify a step.
            (wf / "ci.yml").write_text(
                "jobs:\n"
                "  lint:\n"
                "    steps:\n"
                "      - name: Install ruff\n"
                "        uses: taiki-e/install-action@v2\n"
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
                "      - name: Restore actionlint\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.12-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "      - name: Save actionlint\n"
                "        uses: actions/cache/save@v4\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.12-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_ci_image_tags(root), [])

            (wf / "ci.yml").write_text(
                "      - name: Restore actionlint\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.10-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "      - name: Save actionlint\n"
                "        uses: actions/cache/save@v4\n"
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

            # Save-key drift alone is caught even when restore key matches the URL.
            (wf / "ci.yml").write_text(
                "      - name: Restore actionlint\n"
                "        uses: actions/cache/restore@v4\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.12-${{ runner.os }}-${{ runner.arch }}\n"
                "      - name: Install actionlint\n"
                "        run: |\n"
                '          url="https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz"\n'
                "      - name: Save actionlint\n"
                "        uses: actions/cache/save@v4\n"
                "        with:\n"
                "          key: tool-actionlint-1.7.11-${{ runner.os }}-${{ runner.arch }}\n",
                encoding="utf-8",
            )
            save_only_errs = hc.check_ci_image_tags(root)
            self.assertEqual(len(save_only_errs), 1, save_only_errs)
            self.assertIn("tool-actionlint-1.7.11", save_only_errs[0])
            self.assertIn("expected 1.7.12", save_only_errs[0])

    def test_regex_rules(self) -> None:
        self.assertIsNotNone(hc.BRITTLE_UNWRAP_RE.search("map.get(&k).unwrap()"))
        self.assertIsNone(hc.BRITTLE_UNWRAP_RE.search("ONCE.get().unwrap()"))
        self.assertIsNotNone(
            hc.RAW_DETOUR_RE.search("static HOOK: OnceLock<GenericDetour<Fn>> = ...")
        )
        self.assertIsNotNone(hc.UNTRACED_MUTEX_RE.search("use std::sync::Mutex;"))
        self.assertIsNone(
            hc.UNTRACED_MUTEX_RE.search(
                hc.TRACED_GROUP_RE.sub("", "use peerparty_core::sync::traced::{Mutex, RwLock};")
            )
        )
        self.assertIsNotNone(hc.ENV_LIT_RE.search('std::env::var("PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('option_env!("PEERPARTY_FOO")'))

    def test_iter_prod_lines_ignores_braces_in_literals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "lib.rs"
            p.write_text(
                "fn before() {}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    fn t() { let _ = "}}}"; let _ = \'}\'; let _ = r#"}}"#; }\n'
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertEqual(lines, ["fn before() {}", "fn after() {}"])

    def test_bare_ffi_catches_extern_after_inline_cfg_test(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook" / "src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                '#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\npub extern "C" fn sneaky() {}\n',
                encoding="utf-8",
            )
            hits = hc.check_bare_ffi(root, ["hook/src"], ffi_allowlist=frozenset())
            self.assertEqual(hits, ["hook/src/lib.rs:5 sneaky"])

    def test_bare_ffi_catches_indented_and_skips_ffi_fn_and_tests_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook" / "src"
            (src / "tests").mkdir(parents=True)
            (src / "nested.rs").write_text(
                "mod inner {\n"
                "    crate::sys::ffi::ffi_fn! {\n"
                '        unsafe extern "C" fn wrapped() -> i32 { 0 }\n'
                "    }\n"
                '    unsafe extern "system" fn bare_nested() -> i32 { 1 }\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "tests" / "helper.rs").write_text(
                '    unsafe extern "system" fn test_cb() -> i32 { 0 }\n',
                encoding="utf-8",
            )
            hits = hc.check_bare_ffi(root, ["hook/src"], ffi_allowlist=frozenset())
            self.assertEqual(hits, ["hook/src/nested.rs:5 bare_nested"])

    def test_check_doc_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "base" / "src").mkdir(parents=True)
            (root / "base" / "src" / "own.rs").write_text("// ok\n", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "AGENTS.md").write_text("See `base/src/own.rs`.\n", encoding="utf-8")
            (root / "docs" / "arch.md").write_text("Old `base/src/missing.rs`.\n", encoding="utf-8")
            errs = hc.check_doc_paths(root, ["base"])
            self.assertEqual(errs, ["docs/arch.md:1: broken path `base/src/missing.rs`"])

    def test_check_doc_paths_catches_docs_and_github_prefixes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir()
            (root / "docs" / "real.md").write_text("# real\n", encoding="utf-8")
            (root / ".github").mkdir()
            (root / ".github" / "ci.yml").write_text("name: ci\n", encoding="utf-8")
            (root / "AGENTS.md").write_text(
                "Valid `docs/real.md` and `.github/ci.yml`.\n"
                "Broken `docs/missing.md` and `.github/workflows/nope.yml`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, [])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:2: broken path `docs/missing.md`",
                    "AGENTS.md:2: broken path `.github/workflows/nope.yml`",
                ],
            )

    def test_check_empty_src_dirs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "core" / "src" / "ghost").mkdir(parents=True)
            (root / "core" / "src" / "real").mkdir(parents=True)
            (root / "core" / "src" / "real" / "mod.rs").write_text("// ok\n", encoding="utf-8")
            self.assertEqual(hc.check_empty_src_dirs(root, ["core"]), ["core/src/ghost"])

    def test_check_cross_crate_reaches(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "alpha" / "src" / "sub").mkdir(parents=True)
            (root / "beta" / "src").mkdir(parents=True)
            (root / "docs" / "examples").mkdir(parents=True)
            (root / "beta" / "src" / "shared.rs").write_text("// beta\n", encoding="utf-8")
            (root / "alpha" / "src" / "sibling.rs").write_text("// alpha\n", encoding="utf-8")
            (root / "docs" / "examples" / "sample.json").write_text("{}\n", encoding="utf-8")
            (root / "alpha" / "build.rs").write_text(
                '#[path = "../beta/src/shared.rs"]\nmod shared;\n',
                encoding="utf-8",
            )
            (root / "alpha" / "src" / "sub" / "mod.rs").write_text(
                '#[path = "../sibling.rs"]\n'
                "mod sibling;\n"
                'const OK: &str = include_str!("../../../docs/examples/sample.json");\n'
                'const BAD: &str = include_str!("../../../beta/src/shared.rs");\n'
                'const COMMENTED: &str = "http://example.com"; // include_str!("../../../beta/src/shared.rs")\n'
                'const RAW_DOC: &str = r#"\n'
                'include_str!("../../../beta/src/shared.rs")\n'
                '"#;\n'
                'const RAW_CLOSE: &str = r#"\n'
                "safe text\n"
                '"#; const TRAILING_BAD: &str = include_str!("../../../beta/src/shared.rs");\n',
                encoding="utf-8",
            )
            errs = hc.check_cross_crate_reaches(root, ["alpha", "beta"])
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("alpha/build.rs:1" in e and "`beta`" in e for e in errs), errs)
            self.assertTrue(
                any("alpha/src/sub/mod.rs:4" in e and "`beta`" in e for e in errs), errs
            )
            self.assertTrue(
                any("alpha/src/sub/mod.rs:11" in e and "`beta`" in e for e in errs), errs
            )
            self.assertIn("CONTRIBUTING.md", hc.REQUIRED_FILES)

    def test_check_file_sizes_ratchet(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "big.rs").write_text("fn a() {}\n" * 12, encoding="utf-8")
            (src / "shrunk.rs").write_text("fn b() {}\n" * 8, encoding="utf-8")
            (src / "new_big.rs").write_text("fn c() {}\n" * 11, encoding="utf-8")
            bp = root / "tools" / "file_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "core/src/big.rs": 11,
                        "core/src/deleted.rs": 15,
                        "core/src/shrunk.rs": 12,
                    }
                ),
                encoding="utf-8",
            )
            errs = hc.check_file_sizes(root, ["core"], max_lines=10, baseline_path=bp)
            self.assertTrue(any("big.rs" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("new_big.rs" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("deleted.rs" in e and "file missing" in e for e in errs), errs)
            self.assertTrue(any("shrunk.rs" in e and "remove it" in e for e in errs), errs)

    def test_check_doc_paths_catches_dirs_extensionless_and_scoped_agents(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "base" / "src").mkdir(parents=True)
            (root / "base" / "src" / "LICENSE-Sample").write_text("MIT\n", encoding="utf-8")
            (root / "base" / "AGENTS.md").write_text(
                "Good dir `base/src/` and file `base/src/LICENSE-Sample`.\n"
                "Skip placeholder `base/src/<mod>/` and `base/src/*.rs`.\n"
                "Bad dir `base/ghost/`.\n",
                encoding="utf-8",
            )
            (root / "AGENTS.md").write_text(
                "Bad extless `base/src/LICENSE-Missing` and retired `launcher/src/`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["base"])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:1: broken path `base/src/LICENSE-Missing`",
                    "base/AGENTS.md:3: broken path `base/ghost/`",
                ],
            )

    def test_check_file_sizes_headroom_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "big.rs").write_text("fn a() {}\n" * 15, encoding="utf-8")
            (src / "small.rs").write_text("fn b() {}\n" * 8, encoding="utf-8")
            bp = root / "tools" / "file_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps({"core/src/big.rs": 45, "core/src/small.rs": 12}),
                encoding="utf-8",
            )
            errs = hc.check_file_sizes(
                root, ["core"], max_lines=10, headroom_slack=25, baseline_path=bp
            )
            self.assertTrue(any("stale headroom" in e and "big.rs" in e for e in errs), errs)
            written = hc.tighten_file_size_baseline(root, ["core"], max_lines=10, baseline_path=bp)
            self.assertEqual(written, 1)
            self.assertEqual(json.loads(bp.read_text(encoding="utf-8")), {"core/src/big.rs": 15})
            self.assertEqual(
                hc.check_file_sizes(
                    root, ["core"], max_lines=10, headroom_slack=25, baseline_path=bp
                ),
                [],
            )

    def test_check_file_sizes_require_empty_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "big.rs").write_text("fn a() {}\n" * 12, encoding="utf-8")
            bp = root / "tools" / "file_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"core/src/big.rs": 12}), encoding="utf-8")
            errs = hc.check_file_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("must remain empty" in e and "core/src/big.rs" in e for e in errs),
                errs,
            )

            # Empty baseline passes when source is clean.
            (src / "big.rs").write_text("fn a() {}\n" * 8, encoding="utf-8")
            bp.write_text("{}\n", encoding="utf-8")
            self.assertEqual(
                hc.check_file_sizes(
                    root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
                ),
                [],
            )

            # Deleting the baseline file must not bypass scanning when require_empty_baseline=True.
            bp.unlink()
            (src / "big.rs").write_text("fn a() {}\n" * 12, encoding="utf-8")
            missing_errs = hc.check_file_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("big.rs" in e and "exceeds 10" in e for e in missing_errs),
                missing_errs,
            )

    def test_check_architecture_map_detects_missing_and_drift(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            with (
                mock.patch("workspace_graph.load_workspace"),
                mock.patch(
                    "workspace_graph.render_architecture_map", return_value="# Map\nexpected\n"
                ),
            ):
                missing = hc.check_architecture_map(root)
                self.assertEqual(len(missing), 1)
                self.assertIn("Missing", missing[0])

                map_file = root / "docs" / "architecture-map.md"
                map_file.parent.mkdir(parents=True)
                map_file.write_text("# Map\nstale\n", encoding="utf-8")
                stale = hc.check_architecture_map(root)
                self.assertEqual(len(stale), 1)
                self.assertIn("Stale", stale[0])

                map_file.write_text("# Map\nexpected\n", encoding="utf-8")
                self.assertEqual(hc.check_architecture_map(root), [])

    def test_count_undocumented_unsafe(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            f = src / "mem.rs"
            f.write_text(
                "// SAFETY: four lines above\n"
                "fn a() {\n"
                "    let x = 1;\n"
                "    let y = 2;\n"
                "    unsafe { let _ = (x, y); }\n"
                "}\n"
                "// SAFETY: five lines above is too far\n"
                "fn b() {\n"
                "    let x = 1;\n"
                "    let y = 2;\n"
                "    let z = 3;\n"
                "    unsafe { let _ = (x, y, z); }\n"
                "}\n"
                "fn c() {\n"
                "    unsafe { /* SAFETY: inline */ }\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t() { unsafe {} }\n"
                "}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.count_undocumented_unsafe(f, rel="base/src/mem.rs"), 1)
            self.assertEqual(hc.count_undocumented_unsafe(f, rel="base/src/tests/mem.rs"), 0)

    def test_count_undocumented_unsafe_rejects_trailing_and_string_safety(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            f = src / "strict.rs"
            f.write_text(
                "fn after_line() {\n"
                "    unsafe {}\n"
                "    // SAFETY: on the line after unsafe must not count\n"
                "}\n"
                "\n"
                "\n"
                "\n"
                "\n"
                "fn string_literal() {\n"
                '    let _ = "SAFETY: not a comment";\n'
                "    unsafe {}\n"
                "}\n"
                "fn block_comment_ok() {\n"
                "    /*\n"
                "     * SAFETY: multiline block comment\n"
                "     */\n"
                "    unsafe {}\n"
                "}\n"
                "fn same_line_comment_before_unsafe() {\n"
                "    /* SAFETY: before */ unsafe {}\n"
                "}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.count_undocumented_unsafe(f, rel="base/src/strict.rs"), 2)

    def test_check_ip_redaction_covers_println_writeln_dbg_and_unqualified_log_macros(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "macros.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr, dst: &mut String) {\n"
                '    println!("a {peer_addr}");\n'
                '    writeln!(dst, "b {remote_ip}");\n'
                "    dbg!(peer_addr);\n"
                '    info!("c {peer_addr}");\n'
                '    warn!("d {remote_ip}");\n'
                '    error!("e {peer_addr}");\n'
                '    debug!("f {remote_ip}");\n'
                '    trace!("g {peer_addr}");\n'
                '    println!("ok {}", redact::addr(peer_addr));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            for ln in range(2, 10):
                self.assertTrue(any(f"macros.rs:{ln}" in e for e in errs), (ln, errs))
            self.assertFalse(any("macros.rs:10" in e for e in errs), errs)

    def test_check_unsafe_safety_ratchet_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            (src / "bad.rs").write_text(
                "fn a() { unsafe {} }\nfn b() { unsafe {} }\n", encoding="utf-8"
            )
            (src / "clean.rs").write_text(
                "fn c() { // SAFETY: ok\n unsafe {} }\n", encoding="utf-8"
            )
            (src / "new_bad.rs").write_text("fn d() { unsafe {} }\n", encoding="utf-8")
            bp = root / "tools" / "unsafe_safety_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "base/src/bad.rs": 1,
                        "base/src/clean.rs": 2,
                        "base/src/missing.rs": 3,
                    }
                ),
                encoding="utf-8",
            )
            errs = hc.check_unsafe_safety(root, ["base"], headroom_slack=25, baseline_path=bp)
            self.assertTrue(any("bad.rs" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("new_bad.rs" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("clean.rs" in e and "remove it" in e for e in errs), errs)
            self.assertTrue(any("missing.rs" in e and "file missing" in e for e in errs), errs)

            written = hc.tighten_unsafe_safety_baseline(root, ["base"], baseline_path=bp)
            self.assertEqual(written, 2)
            self.assertEqual(
                json.loads(bp.read_text(encoding="utf-8")),
                {"base/src/bad.rs": 2, "base/src/new_bad.rs": 1},
            )
            self.assertEqual(hc.check_unsafe_safety(root, ["base"], baseline_path=bp), [])

    def test_check_unsafe_safety_require_empty_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            (src / "bad.rs").write_text("fn a() { unsafe {} }\n", encoding="utf-8")
            bp = root / "tools" / "unsafe_safety_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"base/src/bad.rs": 1}), encoding="utf-8")
            errs = hc.check_unsafe_safety(
                root, ["base"], baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("must remain empty" in e and "base/src/bad.rs" in e for e in errs),
                errs,
            )

            # Empty baseline passes when source is clean.
            (src / "bad.rs").write_text("fn a() { // SAFETY: ok\n unsafe {} }\n", encoding="utf-8")
            bp.write_text("{}\n", encoding="utf-8")
            self.assertEqual(
                hc.check_unsafe_safety(
                    root, ["base"], baseline_path=bp, require_empty_baseline=True
                ),
                [],
            )

            # Deleting the baseline file must not bypass scanning when require_empty_baseline=True.
            bp.unlink()
            (src / "bad.rs").write_text("fn a() { unsafe {} }\n", encoding="utf-8")
            missing_errs = hc.check_unsafe_safety(
                root, ["base"], baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("bad.rs" in e and "undocumented unsafe" in e for e in missing_errs),
                missing_errs,
            )

    def test_check_unsafe_policy_rejects_confined_crates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            policies = {
                "c_forbid": "#![forbid(unsafe_code)]\n",
                "c_forbid_prod": "#![cfg_attr(not(test), forbid(unsafe_code))]\n",
                "c_deny": "#![deny(unsafe_code)]\n",
                "c_doc": "#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]\n",
                "c_confined": "pub fn f() {}\n",
            }
            for name, content in policies.items():
                src = root / name / "src"
                src.mkdir(parents=True)
                (src / "lib.rs").write_text(content, encoding="utf-8")
            errs = hc.check_unsafe_policy(root, list(policies.keys()))
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("c_confined", errs[0])

    def test_scan_long_fns_handles_multiline_arrays_and_decls(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            f = src / "sample.rs"
            body_lines = "".join("    let _ = 1;\n" for _ in range(10))
            f.write_text(
                "trait T {\n"
                "    fn decl(\n"
                "        buf: [u8; 4],\n"
                "    );\n"
                "}\n"
                "pub fn big(\n"
                "    buf: [u8; 4],\n"
                ") -> usize {\n" + body_lines + "    0\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn huge_test() {\n" + ("        let _ = 1;\n" * 20) + "    }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = hc.scan_long_fns(f, rel="core/src/sample.rs", max_lines=10)
            self.assertEqual(hits, {"core/src/sample.rs::big": 15})

    def test_check_fn_sizes_ratchet_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "fn grew() {\n" + ("    let _ = 1;\n" * 11) + "}\n"
                "fn new_big() {\n" + ("    let _ = 1;\n" * 10) + "}\n"
                "fn shrunk() {\n    let _ = 1;\n}\n",
                encoding="utf-8",
            )
            bp = root / "tools" / "fn_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "core/src/a.rs::grew": 12,
                        "core/src/a.rs::shrunk": 15,
                        "core/src/gone.rs::old": 20,
                    }
                ),
                encoding="utf-8",
            )
            errs = hc.check_fn_sizes(
                root, ["core"], max_lines=10, headroom_slack=25, baseline_path=bp
            )
            self.assertTrue(any("grew" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("new_big" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("shrunk" in e and "remove it" in e for e in errs), errs)
            self.assertTrue(any("gone.rs::old" in e and "remove it" in e for e in errs), errs)

            written = hc.tighten_fn_size_baseline(root, ["core"], max_lines=10, baseline_path=bp)
            self.assertEqual(written, 2)
            self.assertEqual(
                json.loads(bp.read_text(encoding="utf-8")),
                {"core/src/a.rs::grew": 13, "core/src/a.rs::new_big": 12},
            )
            self.assertEqual(hc.check_fn_sizes(root, ["core"], max_lines=10, baseline_path=bp), [])

    def test_check_fn_sizes_require_empty_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "fn big() {\n" + ("    let _ = 1;\n" * 10) + "}\n",
                encoding="utf-8",
            )
            bp = root / "tools" / "fn_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"core/src/a.rs::big": 12}), encoding="utf-8")
            errs = hc.check_fn_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("must remain empty" in e and "core/src/a.rs::big" in e for e in errs),
                errs,
            )

            # Empty baseline passes when source is clean.
            (src / "a.rs").write_text("fn big() {\n    let _ = 1;\n}\n", encoding="utf-8")
            bp.write_text("{}\n", encoding="utf-8")
            self.assertEqual(
                hc.check_fn_sizes(
                    root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
                ),
                [],
            )

            # Deleting the baseline file must not bypass scanning when require_empty_baseline=True.
            bp.unlink()
            (src / "a.rs").write_text(
                "fn big() {\n" + ("    let _ = 1;\n" * 10) + "}\n",
                encoding="utf-8",
            )
            missing_errs = hc.check_fn_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("big" in e and "exceeds 10" in e for e in missing_errs),
                missing_errs,
            )

    def test_iter_prod_lines_handles_cfg_test_struct_field(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "lib.rs"
            p.write_text(
                "fn make() -> S {\n"
                "    S {\n"
                "        #[cfg(test)]\n"
                "        field: AtomicU64::new(0),\n"
                "        real: 1,\n"
                "    }\n"
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertIn("real: 1,", lines)
            self.assertIn("fn after() {}", lines)
            self.assertFalse(any("field:" in l for l in lines))

    def test_check_own_socket_registration_flags_unregistered_and_checks_staleness(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "good.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:0");\n'
                "    peerparty_core::own::tcp(1234).forever();\n"
                '    let _ = UdpSocket::bind("127.0.0.1:0");\n'
                "    peerparty_base::own::udp(1234).forever();\n"
                "}\n",
                encoding="utf-8",
            )
            (src / "bad.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:0");\n'
                '    let _ = UdpSocket::bind("127.0.0.1:0");\n'
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    fn t() { let _ = TcpListener::bind("127.0.0.1:0"); }\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "exempt.rs").write_text(
                'fn probe() { let _ = UdpSocket::bind("0.0.0.0:0"); }\n',
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(
                root,
                ["hook_demo/src"],
                allowlist=frozenset(
                    {
                        ("hook_demo/src/exempt.rs", "udp"),
                        ("hook_demo/src/missing.rs", "tcp"),
                    }
                ),
            )
            self.assertTrue(any("bad.rs:2" in e and "TcpListener::bind" in e for e in errs), errs)
            self.assertTrue(any("bad.rs:3" in e and "UdpSocket::bind" in e for e in errs), errs)
            self.assertTrue(any("missing.rs" in e and "Stale" in e for e in errs), errs)
            self.assertFalse(any("good.rs" in e for e in errs), errs)
            self.assertFalse(any("exempt.rs" in e for e in errs), errs)

    def test_check_ip_redaction_flags_raw_and_allows_redacted_or_port(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "bad.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr) {\n"
                '    log!("got {peer_addr}");\n'
                '    self.note(format!("from {}", remote_ip));\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "good.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr) {\n"
                '    log!("got {}", redact::addr(peer_addr));\n'
                '    log!("port {}", peer_addr.port());\n'
                '    log!("ok {remote_ip}", remote_ip = redact::addr(remote_ip));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            self.assertTrue(any("bad.rs:2" in e and "peer_addr" in e for e in errs), errs)
            self.assertTrue(any("bad.rs:3" in e and "remote_ip" in e for e in errs), errs)
            self.assertFalse(any("good.rs:2" in e for e in errs), errs)
            self.assertFalse(any("good.rs:3" in e for e in errs), errs)
            self.assertFalse(any("good.rs:4" in e for e in errs), errs)

    def test_check_ip_redaction_char_literals_raw_strings_single_arg_and_nested_redact(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "cases.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr, s: &str) {\n"
                "    log!(\"delim {}\", s.contains(')'), peer_addr);\n"
                '    log!(r#"raw {peer_addr}"#);\n'
                '    let _ = "log!(peer_addr)";\n'
                "    self.note(peer_addr.to_string());\n"
                '    self.note("plain message");\n'
                '    log!("{remote_ip}", helper(remote_ip = redact::addr(remote_ip)));\n'
                '    log!["bracket {peer_addr}"];\n'
                '    log!{"brace {peer_addr}"};\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            self.assertTrue(any("cases.rs:2" in e and "peer_addr" in e for e in errs), errs)
            self.assertFalse(any("cases.rs:4" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:5" in e and "peer_addr" in e for e in errs), errs)
            self.assertFalse(any("cases.rs:6" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:7" in e and "remote_ip" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:8" in e and "peer_addr" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:9" in e and "peer_addr" in e for e in errs), errs)

    def test_check_own_socket_registration_flags_stale_allowlist_and_ignores_strings(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "now_own.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:0");\n'
                "    peerparty_core::own::tcp(1234).forever();\n"
                "}\n",
                encoding="utf-8",
            )
            (src / "str_only.rs").write_text(
                'fn doc() { let _ = "TcpListener::bind(0)"; }\n',
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(
                root,
                ["hook_demo/src"],
                allowlist=frozenset(
                    {
                        ("hook_demo/src/now_own.rs", "tcp"),
                        ("hook_demo/src/str_only.rs", "tcp"),
                    }
                ),
            )
            self.assertTrue(any("now_own.rs" in e and "own::tcp()" in e for e in errs), errs)
            self.assertTrue(
                any("str_only.rs" in e and "TcpListener::bind not found" in e for e in errs), errs
            )

    def test_check_own_socket_registration_count_aware_and_or_else_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "partial.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:1000");\n'
                "    peerparty_core::own::tcp(1000).forever();\n"
                '    let _ = TcpListener::bind("127.0.0.1:1001");\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "fallback_ok.rs").write_text(
                "fn start() {\n"
                '    let _ = UdpSocket::bind("127.0.0.1:2000")\n'
                '        .or_else(|_| UdpSocket::bind("127.0.0.1:0"));\n'
                "    peerparty_core::own::udp(2000).forever();\n"
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(root, ["hook_demo/src"], allowlist=frozenset())
            self.assertTrue(
                any(
                    "partial.rs:4" in e and "2 TcpListener::bind" in e and "only 1 own::tcp()" in e
                    for e in errs
                ),
                errs,
            )
            self.assertFalse(any("fallback_ok.rs" in e for e in errs), errs)

    def test_tighten_baseline_help_mentions_all_three_baselines(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            with self.assertRaises(SystemExit) as ctx:
                hc.main(["--help"])
        self.assertEqual(ctx.exception.code, 0)
        help_text = buf.getvalue()
        self.assertIn("file_size_baseline.json", help_text)
        self.assertIn("fn_size_baseline.json", help_text)
        self.assertIn("unsafe_safety_baseline.json", help_text)

    def test_check_ip_redaction_skips_cfg_test_and_respects_allowlist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    fn t(peer_addr: SocketAddr) { log!("t {peer_addr}"); }\n'
                "}\n"
                'fn p(src_addr: SocketAddr) { log!("p {src_addr}"); }\n',
                encoding="utf-8",
            )
            self.assertEqual(
                hc.check_ip_redaction(
                    root, ["core/src"], allowlist=frozenset({("core/src/a.rs", "src_addr")})
                ),
                [],
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("a.rs:5", errs[0])

    def test_check_catalog_sync_clean_and_detects_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "core" / "protocol" / "src").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook" / "src" / "hub").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook" / "src" / "watch").mkdir(parents=True)

            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                "pub const SDKS: &[SdkEntry] = &[\n"
                "    SdkEntry {\n"
                '        layer: Some("alpha"),\n'
                "        uses_https: true,\n"
                '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                "    },\n"
                "    SdkEntry {\n"
                '        layer: Some("beta"),\n'
                "        is_lobby_carrier: true,\n"
                '        ..sdk("beta", "Beta", env::MODE_BETA, AutoProbe::None)\n'
                "    },\n"
                "];\n"
                "pub const LAYERS: &[LayerEntry] = &[\n"
                '    service("alpha", true),\n'
                '    service("beta", true),\n'
                "];\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs").write_text(
                "pub static DNS: &[&DnsService] = &[\n    &crate::alpha::DNS,\n];\n"
                "pub static HTTPS: &[&HttpsService] = &[\n    &crate::alpha::HTTPS,\n];\n"
                "pub static SCHANNEL: &[&SchannelService] = &[\n    &crate::alpha::SCHANNEL,\n];\n"
                "pub static INVITES: &[&InviteCarrier] = &[\n    &crate::beta::INVITES,\n];\n",
                encoding="utf-8",
            )
            (root / "crates" / "core" / "protocol" / "src" / "detect.rs").write_text(
                "pub enum DetectedSdk {\n    Alpha,\n    Beta,\n}\n"
                "impl DetectedSdk {\n"
                "    pub const ALL: &[DetectedSdk] = &[\n"
                "        DetectedSdk::Alpha,\n        DetectedSdk::Beta,\n    ];\n"
                "    pub fn layer(self) -> &'static str {\n"
                "        match self {\n"
                '            DetectedSdk::Alpha => "alpha",\n'
                '            DetectedSdk::Beta => "beta",\n'
                "        }\n"
                "    }\n"
                "}\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook" / "src" / "watch" / "sdk.rs").write_text(
                "pub enum Sdk {\n    Alpha,\n}\n"
                "pub fn label(sdk: Sdk) -> &'static str {\n"
                '    match sdk { Sdk::Alpha => "alpha" }\n'
                "}\n"
                "pub fn is_anticheat(path: &str) -> bool {\n"
                "    peerparty_protocol::catalog::is_anticheat_name(path)\n"
                "}\n",
                encoding="utf-8",
            )
            (root / "docs").mkdir()
            (root / "docs" / "design.md").write_text(
                "## Front ends\n\n### Alpha (`hook_alpha/`)\n\n### Beta (`hook_beta/`)\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_catalog_sync(root), [])

            # Introduce drift in hub, detect, and docs/design.md.
            (root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs").write_text(
                "pub static DNS: &[&DnsService] = &[\n    &crate::ghost::DNS,\n];\n"
                "pub static HTTPS: &[&HttpsService] = &[];\n"
                "pub static SCHANNEL: &[&SchannelService] = &[\n    &crate::alpha::SCHANNEL,\n];\n"
                "pub static INVITES: &[&InviteCarrier] = &[];\n",
                encoding="utf-8",
            )
            (root / "docs" / "design.md").write_text(
                "## Front ends\n\n### Alpha (`hook_alpha/`)\n",
                encoding="utf-8",
            )
            errs = hc.check_catalog_sync(root)
            self.assertTrue(any("HTTPS missing" in e and "alpha" in e for e in errs), errs)
            self.assertTrue(any("DNS has unknown" in e and "ghost" in e for e in errs), errs)
            self.assertTrue(any("SCHANNEL has `alpha`" in e for e in errs), errs)
            self.assertTrue(any("INVITES missing" in e and "beta" in e for e in errs), errs)
            self.assertTrue(any("docs/design.md" in e and "beta" in e for e in errs), errs)

    def test_check_catalog_sync_ignores_commented_out_fields_and_braces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "core" / "protocol" / "src").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook" / "src" / "hub").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook" / "src" / "watch").mkdir(parents=True)

            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                "pub const SDKS: &[SdkEntry] = &[\n"
                "    SdkEntry {\n"
                '        layer: Some("alpha"),\n'
                "        // uses_https: true,\n"
                "        // is_lobby_carrier: true,\n"
                "        // stray closing bracket ]\n"
                '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                "    },\n"
                "];\n"
                "pub const LAYERS: &[LayerEntry] = &[\n"
                '    service("alpha", true),\n'
                '    // service("ghost", true),\n'
                "];\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs").write_text(
                "pub static DNS: &[&DnsService] = &[];\n"
                "pub static HTTPS: &[&HttpsService] = &[];\n"
                "pub static SCHANNEL: &[&SchannelService] = &[];\n"
                "pub static INVITES: &[&InviteCarrier] = &[];\n",
                encoding="utf-8",
            )
            (root / "crates" / "core" / "protocol" / "src" / "detect.rs").write_text(
                "pub enum DetectedSdk {\n    Alpha,\n    // Ghost,\n}\n"
                "impl DetectedSdk {\n"
                "    pub const ALL: &[DetectedSdk] = &[\n"
                "        DetectedSdk::Alpha,\n"
                "    ];\n"
                "    pub fn layer(self) -> &'static str {\n"
                "        match self {\n"
                '            DetectedSdk::Alpha => "alpha",\n'
                "        }\n"
                "    }\n"
                "}\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook" / "src" / "watch" / "sdk.rs").write_text(
                "pub enum Sdk {\n    Alpha,\n}\n"
                "pub fn label(sdk: Sdk) -> &'static str {\n"
                '    match sdk { Sdk::Alpha => "alpha" }\n'
                "}\n"
                "pub fn is_anticheat(path: &str) -> bool {\n"
                "    peerparty_protocol::catalog::is_anticheat_name(path)\n"
                "}\n",
                encoding="utf-8",
            )
            (root / "docs").mkdir()
            (root / "docs" / "design.md").write_text(
                "## Front ends\n\n### Alpha (`hook_alpha/`)\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_catalog_sync(root), [])

            # A LAYERS-only entry backed by a crates/hooks/hook_<id>/ dir must also be documented.
            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                "pub const SDKS: &[SdkEntry] = &[\n"
                "    SdkEntry {\n"
                '        layer: Some("alpha"),\n'
                "        // uses_https: true,\n"
                "        // is_lobby_carrier: true,\n"
                "        // stray closing bracket ]\n"
                '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                "    },\n"
                "];\n"
                "pub const LAYERS: &[LayerEntry] = &[\n"
                '    service("alpha", true),\n'
                '    service("legacy", false),\n'
                "];\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook_legacy").mkdir(parents=True)
            layer_errs = hc.check_catalog_sync(root)
            self.assertTrue(
                any(
                    "missing documentation heading for SDK layer `legacy`" in e for e in layer_errs
                ),
                layer_errs,
            )

    def test_check_doc_paths_contributing_and_shorthand(self) -> None:
        self.assertIn("CONTRIBUTING.md", hc.ROOT_DOC_FILES)
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "hooks" / "hook_steam" / "src").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook_steam" / "src" / "ok.rs").write_text(
                "// ok\n", encoding="utf-8"
            )
            (root / "crates" / "app" / "rt" / "locales").mkdir(parents=True)
            (root / "crates" / "app" / "rt" / "locales" / "en.json").write_text(
                "{}\n", encoding="utf-8"
            )
            (root / "CONTRIBUTING.md").write_text(
                "Valid `hook_steam/`, `hook_steam/src/ok.rs`, and `rt/locales/en.json`.\n"
                "Broken `hook_steam/src/nope.rs` and `rt/locales/missing.json`.\n",
                encoding="utf-8",
            )
            members = ["crates/hooks/hook_steam", "crates/app/rt"]
            errs = hc.check_doc_paths(root, members)
            self.assertEqual(
                errs,
                [
                    "CONTRIBUTING.md:2: broken path `hook_steam/src/nope.rs`",
                    "CONTRIBUTING.md:2: broken path `rt/locales/missing.json`",
                ],
            )

    def test_check_workspace_parity(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            ws_rs = root / "crates" / "app" / "app" / "build_support" / "workspace.rs"
            ws_rs.parent.mkdir(parents=True)
            ws_rs.write_text(
                'const ROOT_WATCH_FILES: &[&str] = &["Cargo.toml", "vendor"];\n',
                encoding="utf-8",
            )
            members = ["crates/app/app", "crates/core/base", "crates/hooks/hook_demo"]
            with (
                mock.patch("workspace_graph.APP_MEMBERS", frozenset({"app"})),
                mock.patch("workspace_graph.TIER0_MEMBERS", ("base",)),
                mock.patch("workspace_graph.TIER3_MEMBERS", ("host", "hook")),
                mock.patch("workspace_graph.LINUX_ONLY_MEMBERS", frozenset()),
                mock.patch("workspace_graph.LINUX_HOOK_TEST_MEMBERS", frozenset({"hook_demo"})),
                mock.patch("workspace_graph.HOOK_ROOT_FILES", ("Cargo.toml",)),
                mock.patch("workspace_graph.SANITIZER_COV_APP_PREFIXES", ("crates/app/app/",)),
                mock.patch(
                    "workspace_graph.SANITIZER_CORE_MEMBERS",
                    ("crates/core/base", "crates/core/core"),
                ),
            ):
                self.assertEqual(
                    hc.check_workspace_parity(root, [*members, "crates/core/core"]), []
                )

            with (
                mock.patch("workspace_graph.APP_MEMBERS", frozenset({"app", "missing_app"})),
                mock.patch("workspace_graph.TIER0_MEMBERS", ("base", "missing_t0")),
                mock.patch("workspace_graph.TIER3_MEMBERS", ("host", "hook")),
                mock.patch("workspace_graph.LINUX_ONLY_MEMBERS", frozenset()),
                mock.patch("workspace_graph.LINUX_HOOK_TEST_MEMBERS", frozenset({"hook_demo"})),
                mock.patch("workspace_graph.HOOK_ROOT_FILES", ("Cargo.toml",)),
                mock.patch("workspace_graph.SANITIZER_COV_APP_PREFIXES", ("crates/app/app/",)),
                mock.patch("workspace_graph.SANITIZER_CORE_MEMBERS", ("crates/core/base",)),
            ):
                missing_errs = hc.check_workspace_parity(root, [*members, "crates/app/missing_app"])
                self.assertTrue(
                    any(
                        "SANITIZER_COV_APP_PREFIXES missing" in e and "missing_app" in e
                        for e in missing_errs
                    ),
                    missing_errs,
                )
                self.assertTrue(
                    any(
                        "SANITIZER_CORE_MEMBERS missing" in e and "missing_t0" in e and "core" in e
                        for e in missing_errs
                    ),
                    missing_errs,
                )

            with (
                mock.patch("workspace_graph.APP_MEMBERS", frozenset({"app", "ghost_app"})),
                mock.patch("workspace_graph.TIER0_MEMBERS", ("base",)),
                mock.patch("workspace_graph.TIER3_MEMBERS", ("host", "hook")),
                mock.patch("workspace_graph.LINUX_ONLY_MEMBERS", frozenset({"app", "ghost_linux"})),
                mock.patch(
                    "workspace_graph.LINUX_HOOK_TEST_MEMBERS",
                    frozenset({"hook_demo", "hook_ghost", "base"}),
                ),
                mock.patch("workspace_graph.HOOK_ROOT_FILES", ("Cargo.toml", "Cargo.lock")),
                mock.patch(
                    "workspace_graph.SANITIZER_COV_APP_PREFIXES",
                    ("crates/app/app/", "crates/app/ghost/", "crates/core/base/"),
                ),
                mock.patch(
                    "workspace_graph.SANITIZER_CORE_MEMBERS",
                    (
                        "crates/core/base",
                        "crates/core/ghost",
                        "crates/app/app",
                    ),
                ),
            ):
                errs = hc.check_workspace_parity(root, members)
                self.assertTrue(
                    any("stale APP_MEMBERS" in e and "ghost_app" in e for e in errs), errs
                )
                self.assertTrue(
                    any("stale LINUX_ONLY_MEMBERS" in e and "ghost_linux" in e for e in errs), errs
                )
                self.assertTrue(any("overlap" in e and "app" in e for e in errs), errs)
                self.assertTrue(
                    any(
                        "LINUX_HOOK_TEST_MEMBERS" in e and "hook_ghost" in e and "base" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "stale SANITIZER_COV_APP_PREFIXES" in e and "crates/app/ghost" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "SANITIZER_COV_APP_PREFIXES entries not in APP_MEMBERS" in e
                        and "crates/core/base" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "stale SANITIZER_CORE_MEMBERS" in e and "crates/core/ghost" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any(
                        "SANITIZER_CORE_MEMBERS entries outside TIER0_MEMBERS + core" in e
                        and "crates/app/app" in e
                        for e in errs
                    ),
                    errs,
                )
                self.assertTrue(
                    any("ROOT_WATCH_FILES" in e and "Cargo.lock" in e for e in errs), errs
                )

    def test_check_repo_collect_all_and_json_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/core/demo"]\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nlicense = "MIT"\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src" / "lib.rs").write_text(
                "#![forbid(unsafe_code)]\npub fn f() {}\n", encoding="utf-8"
            )
            (root / "CONTRIBUTING.md").write_text(
                "Bad `crates/core/demo/src/missing.rs`.\n", encoding="utf-8"
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                violations = hc.check_repo(root, check_git_tracked=False, as_json=True)
            payload = json.loads(buf.getvalue())
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["violations"], violations)
            rules = {v["rule"] for v in payload["violations"]}
            # Collect-all mode reports multiple categories in a single pass.
            self.assertIn("required-files", rules)
            self.assertIn("doc-paths", rules)
            for v in payload["violations"]:
                self.assertEqual(set(v.keys()), {"rule", "file", "line", "message", "fix_cmd"})
            doc_v = next(v for v in payload["violations"] if v["rule"] == "doc-paths")
            self.assertEqual(doc_v["file"], "CONTRIBUTING.md")
            self.assertEqual(doc_v["line"], 1)

    def test_check_raw_com_refcount(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            com_rs = root / "crates" / "core" / "base" / "src" / "com.rs"
            com_rs.parent.mkdir(parents=True)
            com_rs.write_text("fn ok(p: &Obj) { p.AddRef(); p.Release(); }\n", encoding="utf-8")

            other_rs = root / "crates" / "hooks" / "hook_demo" / "src" / "bad.rs"
            other_rs.parent.mkdir(parents=True)
            other_rs.write_text(
                "fn prod(p: &Obj) {\n"
                "    p.AddRef();\n"
                "    p.Release();\n"
                "    p.release();\n"
                '    let _ = "p.AddRef()";\n'
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t(p: &Obj) { p.Release(); }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = hc.check_raw_com_refcount(
                root,
                ["crates/core/base/src", "crates/hooks/hook_demo/src"],
            )
            self.assertEqual(
                hits,
                [
                    "crates/hooks/hook_demo/src/bad.rs:2 p.AddRef();",
                    "crates/hooks/hook_demo/src/bad.rs:3 p.Release();",
                ],
            )

    def test_is_test_file_does_not_skip_substring_matches(self) -> None:
        self.assertTrue(hc.is_test_file(pathlib.Path("tests.rs"), "crates/core/base/src/tests.rs"))
        self.assertTrue(
            hc.is_test_file(pathlib.Path("foo_tests.rs"), "crates/core/base/src/foo_tests.rs")
        )
        self.assertTrue(
            hc.is_test_file(pathlib.Path("tests_helper.rs"), "crates/core/base/src/tests_helper.rs")
        )
        self.assertTrue(
            hc.is_test_file(
                pathlib.Path("foo_tests_extra.rs"), "crates/core/base/src/foo_tests_extra.rs"
            )
        )
        self.assertTrue(
            hc.is_test_file(pathlib.Path("helper.rs"), "crates/core/base/src/tests/helper.rs")
        )
        self.assertFalse(
            hc.is_test_file(pathlib.Path("attest.rs"), "crates/core/base/src/attest.rs")
        )
        self.assertFalse(
            hc.is_test_file(pathlib.Path("latest.rs"), "crates/core/base/src/latest.rs")
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook_demo" / "src"
            src.mkdir(parents=True)
            attest = src / "attest.rs"
            attest.write_text("fn a() { unsafe {} }\n", encoding="utf-8")
            latest = src / "latest.rs"
            latest.write_text(
                'fn f(peer_addr: SocketAddr) { log!("got {peer_addr}"); }\n'
                'fn g() { let _ = TcpListener::bind("127.0.0.1:0"); }\n',
                encoding="utf-8",
            )
            self.assertEqual(
                hc.count_undocumented_unsafe(attest, rel="crates/hooks/hook_demo/src/attest.rs"),
                1,
            )
            self.assertEqual(
                hc.check_ip_redaction(root, ["crates/hooks/hook_demo/src"], allowlist=frozenset()),
                [
                    "crates/hooks/hook_demo/src/latest.rs:1: unredacted `peer_addr` in log!/note() (use redact::*)"
                ],
            )
            self.assertEqual(
                hc.check_own_socket_registration(
                    root, ["crates/hooks/hook_demo/src"], allowlist=frozenset()
                ),
                [
                    "crates/hooks/hook_demo/src/latest.rs:2: TcpListener::bind without own::tcp() registration in `g()`"
                ],
            )

    def test_check_script_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tools = root / "tools"
            tools.mkdir()
            (tools / "ok.ps1").write_text("# crates\\app\\app\\build.rs\n", encoding="utf-8")
            (tools / "bad.ps1").write_text(
                "# see launcher\\build.rs\n",
                encoding="utf-8",
            )
            (tools / "bad.py").write_text(
                'PATH = "launcher/src/main.rs"\n',
                encoding="utf-8",
            )
            (tools / "test_fixture.py").write_text(
                'FIXTURE = "launcher/src/"\n',
                encoding="utf-8",
            )
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(any("tools/bad.ps1:1" in e for e in errs), errs)
            self.assertTrue(any("tools/bad.py:1" in e for e in errs), errs)

    def test_check_agents_guide_sync(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            a = root / "crates" / "core" / "alpha" / "AGENTS.md"
            b = root / "crates" / "app" / "beta" / "AGENTS.md"
            a.parent.mkdir(parents=True)
            b.parent.mkdir(parents=True)
            a.write_text("# alpha\n", encoding="utf-8")
            b.write_text("# beta\n", encoding="utf-8")
            arch_map = root / "docs" / "architecture-map.md"
            arch_map.parent.mkdir(parents=True)
            arch_map.write_text(
                "| `crates/core/alpha` | `alpha` | `forbid` | — | 0 | `crates/core/alpha/AGENTS.md` |\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_guide_sync(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("crates/app/beta/AGENTS.md", errs[0])

            arch_map.write_text(
                "| `crates/core/alpha` | `alpha` | `forbid` | — | 0 | `crates/core/alpha/AGENTS.md` |\n"
                "| `crates/app/beta` | `beta` | `forbid` | — | 0 | `crates/app/beta/AGENTS.md` |\n"
                "| `crates/app/ghost` | `ghost` | `forbid` | — | 0 | `crates/app/ghost/AGENTS.md` |\n",
                encoding="utf-8",
            )
            stale_errs = hc.check_agents_guide_sync(root)
            self.assertEqual(len(stale_errs), 1, stale_errs)
            self.assertIn("crates/app/ghost/AGENTS.md", stale_errs[0])
            self.assertIn("stale", stale_errs[0])

            arch_map.write_text(
                "| `crates/core/alpha` | `alpha` | `forbid` | — | 0 | `crates/core/alpha/AGENTS.md` |\n"
                "| `crates/app/beta` | `beta` | `forbid` | — | 0 | `crates/app/beta/AGENTS.md` |\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_agents_guide_sync(root), [])

    def test_check_repo_emits_non_empty_fix_cmd_for_all_rules(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/core/demo"]\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nlicense = "MIT"\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src" / "lib.rs").write_text(
                "#![forbid(unsafe_code)]\npub fn f() {}\n", encoding="utf-8"
            )
            (root / "CONTRIBUTING.md").write_text(
                "Bad `crates/core/demo/src/missing.rs`.\n", encoding="utf-8"
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                violations = hc.check_repo(root, check_git_tracked=False, as_json=True)
            self.assertTrue(violations)
            payload = json.loads(buf.getvalue())
            for v in payload["violations"]:
                self.assertTrue(v["fix_cmd"].strip(), f"Empty fix_cmd for rule {v['rule']}")

    def test_check_repo_records_tier_direction_loader_errors(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/core/demo"]\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nlicense = "MIT"\n', encoding="utf-8"
            )
            (root / "crates" / "core" / "demo" / "src" / "lib.rs").write_text(
                "#![forbid(unsafe_code)]\npub fn f() {}\n", encoding="utf-8"
            )
            with mock.patch(
                "workspace_graph.load_workspace", side_effect=ValueError("bad manifest")
            ):
                violations = hc.check_repo(root, check_git_tracked=False, as_json=True)
            tier_vs = [v for v in violations if v["rule"] == "tier-direction"]
            self.assertEqual(len(tier_vs), 1, tier_vs)
            self.assertIn("ValueError: bad manifest", tier_vs[0]["message"])

    def test_scan_code_line_and_fn_delims_strip_block_comments_and_multiline_raw(self) -> None:
        code, opens, closes = hc._scan_code_line(
            "let x = 1; /* { ignored } /* nested { */ */ let y = { 2 };"
        )
        self.assertEqual((opens, closes), (1, 1))
        self.assertNotIn("ignored", code)
        self.assertNotIn("nested", code)
        self.assertEqual(hc._scan_fn_delims("fn f(/* ( */ a: i32) { /* } */ }"), "(){}")

        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "block.rs"
            p.write_text(
                "fn before() {}\n"
                "/*\n"
                "#[cfg(test)]\n"
                "mod fake { }\n"
                "*/\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    let s = r#"\n'
                "    }}}\n"
                '    "#;\n'
                "    fn hidden() {}\n"
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertIn("fn before() {}", lines)
            self.assertIn("fn after() {}", lines)
            self.assertFalse(any("hidden" in l for l in lines))

    def test_check_ip_redaction_catches_eprintln_and_tracing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "demo" / "src"
            src.mkdir(parents=True)
            (src / "log.rs").write_text(
                "fn f(peer_addr: SocketAddr, client_ip: IpAddr) {\n"
                '    eprintln!("raw {peer_addr}");\n'
                '    tracing::info!("ip {}", client_ip);\n'
                '    tracing::warn!("ok {}", redact::addr(peer_addr));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["crates/app/demo/src"], allowlist=frozenset())
            self.assertTrue(any("log.rs:2" in e and "peer_addr" in e for e in errs), errs)
            self.assertTrue(any("log.rs:3" in e and "client_ip" in e for e in errs), errs)
            self.assertFalse(any("log.rs:4" in e for e in errs), errs)

    def test_check_doc_paths_validates_toml_yml_and_md(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text("", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "docs" / "guide.md").write_text(
                "See crates/core/demo/Cargo.toml, crates/core/demo/missing.yml, and docs/missing.md.\n"
                "Also tools/missing.toml.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/core/demo"])
            self.assertTrue(any("crates/core/demo/missing.yml" in e for e in errs), errs)
            self.assertTrue(any("tools/missing.toml" in e for e in errs), errs)
            self.assertFalse(any("Cargo.toml" in e for e in errs), errs)

    def test_check_script_paths_scans_tools_hygiene_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hdir = root / "tools" / "hygiene"
            hdir.mkdir(parents=True)
            (hdir / "sample.py").write_text('REF = "launcher/src/app.rs"\n', encoding="utf-8")
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("tools/hygiene/sample.py:1", errs[0])

    def test_scan_rust_line_handles_raw_c_strings_and_max_unicode_escape(self) -> None:
        code, opens, closes = hc._scan_code_line('let s = cr#"{"}"#; let c = \'\\u{10FFFF}\'; { }')
        self.assertEqual((opens, closes), (1, 1))
        self.assertIn('cr#"{"}"#', code)
        self.assertEqual(
            hc._scan_fn_delims("let s = cr#\"()[]\"#; let c = '\\u{10FFFF}'; fn f() {}"),
            ";;(){}",
        )

    def test_iter_prod_lines_ignores_cfg_test_inside_multiline_raw_string(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "raw_cfg.rs"
            p.write_text(
                "fn template() -> &'static str {\n"
                '    r#"\n'
                "#[cfg(test)]\n"
                "mod fake {\n"
                "}\n"
                '"#\n'
                "}\n"
                "fn after_template() {}\n",
                encoding="utf-8",
            )
            prod = list(hc.iter_prod_lines(p))
            lines = [code.strip() for _, _, code in prod]
            self.assertIn("fn after_template() {}", lines)
            # Interior raw-string lines must be masked to spaces (never unmasked as code).
            by_lineno = {lineno: code for lineno, _, code in prod}
            self.assertEqual(by_lineno[3], " " * len("#[cfg(test)]"))
            self.assertEqual(by_lineno[4], " " * len("mod fake {"))
            self.assertEqual(by_lineno[5], " " * len("}"))

        import hygiene.common as _hc_common

        masked_nl, opens, closes, delims, depth, rh = _hc_common._scan_rust_line(
            "secret.unwrap()\n", block_depth=0, raw_hashes=1
        )
        self.assertEqual(masked_nl, " " * len("secret.unwrap()") + "\n")
        self.assertEqual((opens, closes, delims, depth, rh), (0, 0, "", 0, 1))

    def test_scan_long_fns_stays_synced_after_cfg_test_opening_block_comment(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "comment_sync.rs"
            p.write_text(
                "#[cfg(test)] fn t() {} /*\n"
                "{\n"
                "*/\n"
                "fn prod() {\n"
                "    let x = 1;\n"
                "    let y = 2;\n"
                "}\n",
                encoding="utf-8",
            )
            long_fns = hc.scan_long_fns(p, rel="demo/src/lib.rs", max_lines=3)
            self.assertEqual(long_fns, {"demo/src/lib.rs::prod": 4})

    def test_root_doc_files_includes_agents_changelog_and_notices(self) -> None:
        self.assertIn("AGENTS.md", hc.ROOT_DOC_FILES)
        self.assertNotIn("CLAUDE.md", hc.ROOT_DOC_FILES)
        self.assertIn("CHANGELOG.md", hc.ROOT_DOC_FILES)
        self.assertIn("THIRD-PARTY-NOTICES.md", hc.ROOT_DOC_FILES)

    def test_check_locale_sync_detects_missing_extra_and_duplicates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            loc = root / "crates" / "app" / "rt" / "locales"
            loc.mkdir(parents=True)
            (loc / "en.txt").write_text(
                "# Comment\n"
                "common.ok = OK\n"
                "common.cancel = Cancel\n"
                "nav.games.one = {n} game\n"
                "nav.games.other = {n} games\n",
                encoding="utf-8",
            )
            (loc / "de.txt").write_text(
                "# Comment\n"
                "common.ok = OK\n"
                "common.cancel = Abbrechen\n"
                "nav.games.one = {n} Spiel\n"
                "nav.games.other = {n} Spiele\n",
                encoding="utf-8",
            )
            (loc / "ja.txt").write_text(
                "common.ok = OK\ncommon.cancel = キャンセル\nnav.games.other = {n} 本\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_locale_sync(root), [])

            (loc / "fr.txt").write_text(
                "common.ok = OK\n"
                "common.ok = OK\n"
                "nav.games.other = {n} jeux\n"
                "common.extra = Extra\n",
                encoding="utf-8",
            )
            errs = hc.check_locale_sync(root)
            self.assertTrue(
                any("fr.txt" in e and "duplicate keys: common.ok" in e for e in errs), errs
            )
            self.assertTrue(
                any("fr.txt" in e and "missing keys vs en.txt: common.cancel" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("fr.txt" in e and "extra keys vs en.txt: common.extra" in e for e in errs), errs
            )

    def test_check_stale_doc_comments_flags_doc_and_glsl_comments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "host" / "src"
            src.mkdir(parents=True)
            (src / "mod.rs").write_text(
                "//! Backend for `launcher/src/host`.\n"
                "//! Unified launcher/session shell.\n"
                "/// Valid `crates/app/app/src/main.rs`.\n"
                "/// Stale `app/src/main.rs`.\n"
                "// Regular comment mentioning launcher/src/host\n"
                "pub fn ok() {}\n",
                encoding="utf-8",
            )
            glsl = root / "crates" / "app" / "gfx" / "src" / "glsl"
            glsl.mkdir(parents=True)
            (glsl / "demo.frag").write_text(
                "// Compiles into launcher_gfx/src/vkblit_shaders.rs.\n"
                "// Compiles into crates/app/gfx/src/vkblit_shaders.rs.\n"
                "void main() {}\n",
                encoding="utf-8",
            )
            errs = hc.check_stale_doc_comments(root)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("crates/app/host/src/mod.rs:1" in e for e in errs), errs)
            self.assertTrue(any("crates/app/host/src/mod.rs:4" in e for e in errs), errs)
            self.assertTrue(any("crates/app/gfx/src/glsl/demo.frag:1" in e for e in errs), errs)

    def test_check_last_error_guard_flags_immediate_drops(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                "fn bad_wildcard() {\n"
                "    let _ = LastErrorGuard::new();\n"
                "}\n"
                "fn bad_bare() {\n"
                "    crate::sys::win::LastErrorGuard::default();\n"
                "}\n"
                "fn bad_drop() {\n"
                "    drop(LastErrorGuard::new());\n"
                "    std::mem::drop(crate::sys::win::LastErrorGuard::default());\n"
                "}\n"
                "fn good() {\n"
                "    let _g = LastErrorGuard::new();\n"
                '    let _ = "let _ = LastErrorGuard::new();";\n'
                '    let _ = "drop(LastErrorGuard::new());";\n'
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t() { let _ = LastErrorGuard::new(); drop(LastErrorGuard::new()); }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = hc.check_last_error_guard(root, ["crates/hooks/hook_demo/src"])
            self.assertEqual(len(hits), 4, hits)
            self.assertTrue(any("lib.rs:2" in h for h in hits), hits)
            self.assertTrue(any("lib.rs:5" in h for h in hits), hits)
            self.assertTrue(any("lib.rs:8" in h for h in hits), hits)
            self.assertTrue(any("lib.rs:9" in h for h in hits), hits)

    def test_check_own_socket_registration_function_scoped(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "two_fns.rs").write_text(
                "fn registered() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:1000");\n'
                "    peerparty_core::own::tcp(1000).forever();\n"
                "    peerparty_core::own::tcp(1001).forever();\n"
                "}\n"
                "fn unregistered() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:2000");\n'
                "}\n"
                "fn udp_reg() {\n"
                '    let _ = UdpSocket::bind("127.0.0.1:3000");\n'
                "    peerparty_base::own::udp(3000).forever();\n"
                "    peerparty_base::own::udp(3001).forever();\n"
                "}\n"
                "fn udp_unreg() {\n"
                '    let _ = UdpSocket::bind("127.0.0.1:4000");\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(root, ["hook_demo/src"], allowlist=frozenset())
            self.assertTrue(
                any("two_fns.rs:7" in e and "`unregistered()`" in e for e in errs), errs
            )
            self.assertTrue(any("two_fns.rs:15" in e and "`udp_unreg()`" in e for e in errs), errs)

    def test_check_own_socket_registration_single_line_fns(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "one_liners.rs").write_text(
                "fn reg() { peerparty_base::own::tcp(1000).forever(); }\n"
                'fn unreg() { let _ = TcpListener::bind("127.0.0.1:2000"); }\n',
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(root, ["hook_demo/src"], allowlist=frozenset())
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("one_liners.rs:2", errs[0])
            self.assertIn("`unreg()`", errs[0])

    def test_check_doc_paths_scans_github_md_and_env_rs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / ".github").mkdir()
            (root / ".github" / "PULL_REQUEST_TEMPLATE.md").write_text(
                "Check `tools/missing_pr_helper.py`.\n", encoding="utf-8"
            )
            env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
            env_rs.parent.mkdir(parents=True)
            env_rs.write_text(
                '/// See `tools/missing_env_ref.py`.\nlet _ = "tools/ignored_code_ref.py";\n',
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/core/protocol"])
            self.assertEqual(
                errs,
                [
                    ".github/PULL_REQUEST_TEMPLATE.md:1: broken path `tools/missing_pr_helper.py`",
                    "crates/core/protocol/src/env.rs:1: broken path `tools/missing_env_ref.py`",
                ],
            )

    def test_check_env_vars_doc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
            env_rs.parent.mkdir(parents=True)
            env_rs.write_text(
                'pub const ALPHA: &str = "PEERPARTY_ALPHA";\n'
                'pub const BETA: &str = "PEERPARTY_BETA";\n'
                'pub const PROSE_ONLY: &str = "PEERPARTY_PROSE_ONLY";\n',
                encoding="utf-8",
            )
            env_doc = root / "docs" / "env-vars.md"
            env_doc.parent.mkdir(parents=True)
            env_doc.write_text(
                "Note: `PROSE_ONLY` is mentioned in prose only.\n\n"
                "| `ALPHA` | `PEERPARTY_ALPHA` | desc |\n"
                "| `STALE_CONST` | `PEERPARTY_STALE_VAR` | removed |\n"
                "| `ALPHA` | `PEERPARTY_MODE_` | prefix allowed |\n"
                "| `ALPHA` | `PEERPARTY_ALPHA*` | wildcard allowed |\n",
                encoding="utf-8",
            )
            errs = hc.check_env_vars_doc(root)
            self.assertEqual(len(errs), 4, errs)
            self.assertTrue(
                any("missing constant `BETA`" in e and "PEERPARTY_BETA" in e for e in errs), errs
            )
            self.assertTrue(
                any(
                    "missing constant `PROSE_ONLY`" in e and "PEERPARTY_PROSE_ONLY" in e
                    for e in errs
                ),
                errs,
            )
            self.assertTrue(any("stale constant `STALE_CONST`" in e for e in errs), errs)
            self.assertTrue(any("stale variable `PEERPARTY_STALE_VAR`" in e for e in errs), errs)

    def test_check_script_paths_scans_workspace_graph_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            wg_dir = root / "tools" / "workspace_graph"
            wg_dir.mkdir(parents=True)
            (wg_dir / "helper.py").write_text('REF = "launcher/build.rs"\n', encoding="utf-8")
            errs = hc.check_script_paths(root)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("tools/workspace_graph/helper.py:1", errs[0])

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

    def test_check_doc_paths_scans_crate_root_inner_docs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "demo" / "src"
            src.mkdir(parents=True)
            (src / "real.rs").write_text("// ok\n", encoding="utf-8")
            (src / "lib.rs").write_text(
                "//! Good `crates/app/demo/src/real.rs`.\n"
                "//! Bad `crates/app/demo/src/ghost.rs`.\n",
                encoding="utf-8",
            )
            (src / "main.rs").write_text(
                "//! Also bad `demo/src/missing.rs`.\n"
                "// Not a doc comment: `demo/src/ignored.rs`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/app/demo"])
            self.assertEqual(
                errs,
                [
                    "crates/app/demo/src/lib.rs:2: broken path `crates/app/demo/src/ghost.rs`",
                    "crates/app/demo/src/main.rs:1: broken path `demo/src/missing.rs`",
                ],
            )

    def test_check_catalog_sync_split_front_ends(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "core" / "protocol" / "src").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook" / "src" / "hub").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook" / "src" / "watch").mkdir(parents=True)
            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                "pub const SDKS: &[SdkEntry] = &[\n"
                "    SdkEntry {\n"
                '        layer: Some("alpha"),\n'
                '        ..sdk("alpha", "Alpha", env::MODE_ALPHA, AutoProbe::None)\n'
                "    },\n"
                "    SdkEntry {\n"
                '        layer: Some("beta"),\n'
                '        ..sdk("beta", "Beta", env::MODE_BETA, AutoProbe::None)\n'
                "    },\n"
                "];\n"
                "pub const LAYERS: &[LayerEntry] = &[\n"
                '    service("alpha", true),\n'
                '    service("beta", true),\n'
                "];\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs").write_text(
                "pub static DNS: &[&DnsService] = &[];\n"
                "pub static HTTPS: &[&HttpsService] = &[];\n"
                "pub static SCHANNEL: &[&SchannelService] = &[];\n"
                "pub static INVITES: &[&InviteCarrier] = &[];\n",
                encoding="utf-8",
            )
            (root / "crates" / "core" / "protocol" / "src" / "detect.rs").write_text(
                "pub enum DetectedSdk {\n    Alpha,\n    Beta,\n}\n"
                "impl DetectedSdk {\n"
                "    pub const ALL: &[DetectedSdk] = &[\n"
                "        DetectedSdk::Alpha,\n        DetectedSdk::Beta,\n"
                "    ];\n"
                "    pub fn layer(self) -> &'static str {\n"
                "        match self {\n"
                '            DetectedSdk::Alpha => "alpha",\n'
                '            DetectedSdk::Beta => "beta",\n'
                "        }\n"
                "    }\n"
                "}\n",
                encoding="utf-8",
            )
            (root / "crates" / "hooks" / "hook" / "src" / "watch" / "sdk.rs").write_text(
                "pub enum Sdk {\n    Alpha,\n}\n"
                "pub fn label(sdk: Sdk) -> &'static str {\n"
                '    match sdk { Sdk::Alpha => "alpha" }\n'
                "}\n"
                "pub fn is_anticheat(path: &str) -> bool {\n"
                "    peerparty_protocol::catalog::is_anticheat_name(path)\n"
                "}\n",
                encoding="utf-8",
            )
            fe = root / "docs" / "design" / "front-ends"
            fe.mkdir(parents=True)
            (root / "docs" / "design.md").write_text(
                "## Front ends\n\nSee [front-ends](design/front-ends/).\n",
                encoding="utf-8",
            )
            (fe / "group-a.md").write_text("### Alpha (`hook_alpha/`)\n", encoding="utf-8")
            (fe / "group-b.md").write_text("### Beta (`hook_beta/`)\n", encoding="utf-8")
            self.assertEqual(hc.check_catalog_sync(root), [])

            (fe / "group-b.md").unlink()
            errs = hc.check_catalog_sync(root)
            self.assertTrue(
                any("docs/design/front-ends/" in e and "beta" in e for e in errs),
                errs,
            )

    def test_check_doc_paths_scans_nested_github_markdown(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tpl_dir = root / ".github" / "ISSUE_TEMPLATE"
            tpl_dir.mkdir(parents=True)
            (root / "docs").mkdir()
            (root / "docs" / "real.md").write_text("# real\n", encoding="utf-8")
            (tpl_dir / "bug.md").write_text(
                "Valid `docs/real.md`.\nBroken `docs/missing.md`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, [])
            self.assertEqual(
                errs,
                [".github/ISSUE_TEMPLATE/bug.md:2: broken path `docs/missing.md`"],
            )

    def test_file_cache_single_pass_and_reset(self) -> None:
        from unittest import mock

        import hygiene.common as _hc_common

        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "sample.rs"
            p.write_text(
                "fn alpha() { let x = 1; }\n#[cfg(test)]\nmod t { fn b() {} }\n", encoding="utf-8"
            )
            with mock.patch.object(
                _hc_common, "_scan_rust_line", wraps=_hc_common._scan_rust_line
            ) as mock_scan:
                with hc.file_cache() as cache:
                    first = list(hc.iter_prod_lines(p))
                    second = list(hc.iter_prod_lines(p))
                    lines = hc.read_cached_lines(p)
                    text = hc.read_cached_text(p)
                    self.assertEqual(first, second)
                    self.assertEqual(len(cache), 1)
                    self.assertEqual(len(lines), 3)
                    self.assertIn("fn alpha()", text)
                    scan_calls_cached = mock_scan.call_count
                    # Re-iterating inside the cache must not re-lex the file.
                    self.assertGreater(scan_calls_cached, 0)
                    _ = list(hc.iter_prod_lines(p))
                    self.assertEqual(mock_scan.call_count, scan_calls_cached)

            # After exiting file_cache(), updated file contents are read fresh.
            p.write_text("fn beta() {}\n", encoding="utf-8")
            fresh_lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertEqual(fresh_lines, ["fn beta() {}"])

    def test_skip_rust_literal_handles_c_raw_strings_and_max_unicode_char(self) -> None:
        import hygiene.common as _hc_common

        sample = 'let a = cr"hello // not a comment"; let b = cr#"x // y"#; let c = \'\\u{10FFFF}\'; // real'
        stripped = _hc_common._strip_rust_line_comments(sample)
        self.assertIn('cr"hello // not a comment"', stripped)
        self.assertIn('cr#"x // y"#', stripped)
        self.assertIn("'\\u{10FFFF}'", stripped)
        self.assertNotIn("// real", stripped)

    def test_root_default_unified_with_workspace_graph(self) -> None:
        self.assertIs(hc.ROOT_DEFAULT, wg.ROOT_DEFAULT)

    def test_extracted_rust_checks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hook_src = root / "crates/hooks/hook_foo/src"
            hook_rt_src = root / "crates/hooks/hook_rt/src"
            hook_src.mkdir(parents=True)
            hook_rt_src.mkdir(parents=True)
            (hook_src / "lib.rs").write_text(
                "use std::sync::Mutex;\n"
                "static D: OnceLock<GenericDetour<fn()>> = OnceLock::new();\n"
                "fn f(m: &std::collections::HashMap<u8, u8>) {\n"
                '    let _ = std::env::var("PEERPARTY_RAW");\n'
                "    let _ = m.get(&1).unwrap();\n"
                "}\n",
                encoding="utf-8",
            )
            (hook_rt_src / "lib.rs").write_text(
                "use std::sync::Mutex;\n"
                "static D: OnceLock<GenericDetour<fn()>> = OnceLock::new();\n",
                encoding="utf-8",
            )
            hook_dirs = ["crates/hooks/hook_foo/src", "crates/hooks/hook_rt/src"]
            self.assertEqual(len(hc.check_brittle_unwraps(root, hook_dirs)), 1)
            self.assertEqual(
                len(hc.check_raw_detours(root, hook_dirs, hook_rt_src="crates/hooks/hook_rt/src")),
                1,
            )
            self.assertEqual(
                len(
                    hc.check_untraced_mutexes(
                        root, hook_dirs, hook_rt_src="crates/hooks/hook_rt/src"
                    )
                ),
                1,
            )
            self.assertEqual(
                len(hc.check_raw_env_literals(root, ["crates/hooks/hook_foo"])),
                1,
            )

    def test_check_ip_redaction_structured_tracing_and_print_eprint_write(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "tracing_cases.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_addr: SocketAddr, buf: &mut String) {\n"
                '    info!(peer_addr = %peer_addr, "connected");\n'
                '    tracing::warn!(remote_addr = ?remote_addr, "drop");\n'
                "    tracing::info!(?peer_addr);\n"
                '    print!("a {peer_addr}");\n'
                '    eprint!("b {remote_addr}");\n'
                '    write!(buf, "c {peer_addr}");\n'
                '    tracing::info!(peer_addr = redact::addr(peer_addr), "{peer_addr}");\n'
                '    info!(peer_addr = %redact::addr(peer_addr), "ok");\n'
                '    tracing::info!(port = peer_addr.port(), "ok");\n'
                '    write!(buf, "ok {}", redact::addr(peer_addr));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            for ln in range(2, 9):
                self.assertTrue(
                    any(f"tracing_cases.rs:{ln}" in e for e in errs),
                    (ln, errs),
                )
            for ln in range(9, 12):
                self.assertFalse(
                    any(f"tracing_cases.rs:{ln}" in e for e in errs),
                    (ln, errs),
                )

    def test_check_doc_links_valid_missing_anchor_and_fences(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "sub").mkdir(parents=True)
            (root / "docs" / "guide.md").write_text(
                "# Title\n\n"
                "## Repeated\n\n"
                "## Repeated\n\n"
                "## Code `fn` & Stuff!\n\n"
                "```\n"
                "## Not A Heading\n"
                "```\n",
                encoding="utf-8",
            )
            (root / "README.md").write_text(
                "Valid [guide](docs/guide.md#repeated-1).\n"
                "Valid [code](docs/guide.md#code-fn--stuff).\n"
                "Valid [ext](https://example.com/nope#bad).\n"
                "Valid [same](#local-section).\n"
                "Inline `[ignored](docs/missing.md)`.\n"
                "Missing [file](docs/missing.md).\n"
                "Broken [anchor](docs/guide.md#not-a-heading).\n"
                "Broken [same](#does-not-exist).\n"
                "```\n"
                "[fenced](docs/missing.md#bad)\n"
                "```\n\n"
                "## Local Section\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_links(root)
            self.assertEqual(
                errs,
                [
                    "README.md:6: broken link `docs/missing.md`",
                    "README.md:7: broken anchor `docs/guide.md#not-a-heading`",
                    "README.md:8: broken anchor `#does-not-exist`",
                ],
            )

    def test_check_doc_links_scans_all_doc_sets_and_angle_bracket_spaces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir()
            (root / "docs" / "my file.md").write_text("# My File\n", encoding="utf-8")
            (root / "SECURITY.md").write_text(
                "Valid [space](<docs/my file.md#my-file>).\nBroken [sec](docs/no_sec.md).\n",
                encoding="utf-8",
            )
            crate_dir = root / "crates" / "core" / "demo"
            crate_dir.mkdir(parents=True)
            (crate_dir / "AGENTS.md").write_text(
                "Valid [space](<../../../docs/my file.md>).\n"
                "Broken [missing](<../../../docs/no file.md>).\n",
                encoding="utf-8",
            )
            gh_dir = root / ".github"
            gh_dir.mkdir()
            (gh_dir / "PULL_REQUEST_TEMPLATE.md").write_text(
                "Broken [gh](../docs/no_gh.md).\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_links(root)
            self.assertEqual(
                errs,
                [
                    "SECURITY.md:2: broken link `docs/no_sec.md`",
                    "crates/core/demo/AGENTS.md:2: broken link `../../../docs/no file.md`",
                    ".github/PULL_REQUEST_TEMPLATE.md:1: broken link `../docs/no_gh.md`",
                ],
            )

    def test_check_py_file_sizes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tools = root / "tools"
            sub = tools / "sub"
            pycache = tools / "__pycache__"
            sub.mkdir(parents=True)
            pycache.mkdir(parents=True)
            (tools / "ok.py").write_text("x = 1\n" * 5, encoding="utf-8")
            (sub / "too_big.py").write_text("x = 1\n" * 12, encoding="utf-8")
            (tools / "test_big.py").write_text("x = 1\n" * 20, encoding="utf-8")
            (pycache / "cached.py").write_text("x = 1\n" * 20, encoding="utf-8")

            errs = hc.check_py_file_sizes(root, max_lines=10)
            self.assertEqual(
                errs,
                ["tools/sub/too_big.py: 12 lines exceeds limit of 10 (split module under tools/)"],
            )
            self.assertEqual(hc.check_py_file_sizes(root, max_lines=12), [])


if __name__ == "__main__":
    unittest.main()
