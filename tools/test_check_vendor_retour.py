from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import pathlib
import tempfile
import unittest

_MODULE_PATH = pathlib.Path(__file__).resolve().parent / "check_vendor_retour.py"
_SPEC = importlib.util.spec_from_file_location("check_vendor_retour", _MODULE_PATH)
assert _SPEC is not None and _SPEC.loader is not None
_MOD = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_MOD)


def _write_fixture(root: pathlib.Path, version: str = "0.3.1") -> dict[str, str]:
    vendor = root / "vendor" / "retour"
    (vendor / "src").mkdir(parents=True)
    cargo = f'[package]\nname = "retour"\nversion = "{version}"\n'
    lib = "pub fn patched() {}\n"
    (vendor / "Cargo.toml").write_text(cargo, encoding="utf-8")
    (vendor / "src" / "lib.rs").write_text(lib, encoding="utf-8")
    (vendor / "PATCHES.md").write_text(
        "# Local Patches\n- `Cargo.toml`\n- `src/lib.rs`\n",
        encoding="utf-8",
    )
    return {
        "Cargo.toml": hashlib.sha256(cargo.encode("utf-8")).hexdigest(),
        "src/lib.rs": hashlib.sha256(lib.encode("utf-8")).hexdigest(),
    }


class CheckVendorRetourTests(unittest.TestCase):
    def test_valid_fixture_passes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root)
            self.assertEqual(_MOD.check_vendor_retour(root, expected_hashes=hashes), [])

    def test_wrong_version_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root, version="0.3.2")
            errors = _MOD.check_vendor_retour(root, expected_hashes=hashes)
            self.assertTrue(any("expected version '0.3.1'" in e for e in errors), errors)

    def test_undocumented_file_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root)
            (root / "vendor" / "retour" / "PATCHES.md").write_text(
                "# Local Patches\n- `Cargo.toml`\n",
                encoding="utf-8",
            )
            errors = _MOD.check_vendor_retour(root, expected_hashes=hashes)
            self.assertTrue(
                any("missing documentation entry for `src/lib.rs`" in e for e in errors),
                errors,
            )

    def test_checksum_drift_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root)
            (root / "vendor" / "retour" / "src" / "lib.rs").write_text(
                "pub fn drifted() {}\n", encoding="utf-8"
            )
            errors = _MOD.check_vendor_retour(root, expected_hashes=hashes)
            self.assertTrue(any("SHA-256 mismatch" in e for e in errors), errors)

    def test_missing_patched_file_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root)
            (root / "vendor" / "retour" / "src" / "lib.rs").unlink()
            errors = _MOD.check_vendor_retour(root, expected_hashes=hashes)
            self.assertTrue(any("missing" in e for e in errors), errors)

    def test_extra_unexpected_file_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root)
            (root / "vendor" / "retour" / "build.rs").write_text("fn main() {}\n", encoding="utf-8")
            errors = _MOD.check_vendor_retour(root, expected_hashes=hashes)
            self.assertTrue(
                any("unexpected extra file" in e and "build.rs" in e for e in errors),
                errors,
            )

    def test_unpatched_file_drift_fails_with_full_tree_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hashes = _write_fixture(root)
            patches = (root / "vendor" / "retour" / "PATCHES.md").read_bytes()
            tree_hashes = {
                **hashes,
                "PATCHES.md": hashlib.sha256(patches).hexdigest(),
                "src/extra.rs": hashlib.sha256(b"pub fn orig() {}\n").hexdigest(),
            }
            (root / "vendor" / "retour" / "src" / "extra.rs").write_text(
                "pub fn tampered() {}\n", encoding="utf-8"
            )
            errors = _MOD.check_vendor_retour(
                root, expected_hashes=hashes, expected_tree_hashes=tree_hashes
            )
            self.assertTrue(
                any("src/extra.rs" in e and "SHA-256 mismatch" in e for e in errors),
                errors,
            )

    def test_json_output_format(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = _MOD.main(["--json"])
        payload = json.loads(buf.getvalue())
        self.assertEqual(rc, 0, payload)
        self.assertEqual(set(payload.keys()), {"ok", "version", "count", "errors"})
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["version"], _MOD.EXPECTED_VERSION)
        self.assertEqual(payload["count"], len(_MOD.VENDOR_TREE_SHA256))
        self.assertEqual(payload["errors"], [])


if __name__ == "__main__":
    unittest.main()
