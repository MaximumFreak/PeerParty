#!/usr/bin/env python3
"""Zero-dependency patch verification for vendored `retour` 0.3.1.

Verifies:
1. `vendor/retour/Cargo.toml` declares package `retour` at version `0.3.1`.
2. `vendor/retour/PATCHES.md` documents every patched file tracked below.
3. Each tracked patched file exists and matches its recorded SHA-256 digest so
   unrecorded local drift fails CI.
"""

from __future__ import annotations

import argparse
import hashlib
import pathlib
import sys
import tomllib

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent
EXPECTED_NAME = "retour"
EXPECTED_VERSION = "0.3.1"

# Recorded SHA-256 digests of all locally patched files in vendor/retour/.
PATCHED_FILE_SHA256: dict[str, str] = {
    "Cargo.toml": "3b632fbae0cf33f62cabf9a0f0e6535ddb4fc923a4569ead94242bb0ba2945a8",
    "src/alloc/mod.rs": "a061cf0c99fd82e69a7b9f2bfc47456c4cc2dafe814bcf1bb6192f1b6c6651be",
    "src/alloc/search.rs": "9f2bad697df586436c985e13081944aaf973f364a0d27cd3671def7c0e6670ff",
    "src/arch/detour.rs": "80f3961a000fd1f812310c52967ea2e0509d8fe0e51021232ec5128285499d7a",
    "src/arch/x86/trampoline/disasm.rs": "b7959f6ae9b9bf286f4f3c3439c990eccab21dd14e403596ec39e9cc585a6942",
    "src/arch/x86/trampoline/mod.rs": "2e17c169d9f59360c1208eb5a7417debc4ebb3b73ab16391ae2da2287be67123",
    "src/error.rs": "f75fbc432fec36c65fd8c091eca692a031e0d9ed83498c3ff723c37322067c43",
    "src/macros.rs": "0b9223a823904e075593c69cf2f19b99a7675b5267aef7ccbdcc0825aac6cfad",
    "src/util.rs": "c1fc7d31a68e7dba1a9bfefa842b26542d1edcb0dcc715c4987786dcf26c9b91",
}


def sha256_file(path: pathlib.Path) -> str:
    """Return lowercase hexadecimal SHA-256 digest of a file."""
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_vendor_retour(
    root: pathlib.Path = ROOT_DEFAULT,
    expected_hashes: dict[str, str] | None = None,
    expected_version: str = EXPECTED_VERSION,
) -> list[str]:
    """Return a list of violation strings (empty when vendor/retour matches expectations)."""
    vendor_dir = root / "vendor" / "retour"
    cargo_toml = vendor_dir / "Cargo.toml"
    patches_md = vendor_dir / "PATCHES.md"
    hashes = PATCHED_FILE_SHA256 if expected_hashes is None else expected_hashes

    errors: list[str] = []
    if not vendor_dir.is_dir():
        return [f"Missing directory: {vendor_dir}"]
    if not cargo_toml.is_file():
        errors.append(f"Missing {cargo_toml}")
    else:
        data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
        pkg = data.get("package", {})
        name = pkg.get("name")
        version = pkg.get("version")
        if name != EXPECTED_NAME:
            errors.append(
                f"vendor/retour/Cargo.toml: expected package name {EXPECTED_NAME!r}, got {name!r}"
            )
        if version != expected_version:
            errors.append(
                f"vendor/retour/Cargo.toml: expected version {expected_version!r}, got {version!r}"
            )

    if not patches_md.is_file():
        errors.append(f"Missing {patches_md}")
        patches_text = ""
    else:
        patches_text = patches_md.read_text(encoding="utf-8")

    for rel_path, expected_digest in sorted(hashes.items()):
        target = vendor_dir / rel_path
        if patches_text and f"`{rel_path}`" not in patches_text:
            errors.append(f"vendor/retour/PATCHES.md: missing documentation entry for `{rel_path}`")
        if not target.is_file():
            errors.append(f"vendor/retour/{rel_path}: tracked patched file is missing")
            continue
        actual_digest = sha256_file(target)
        if actual_digest != expected_digest:
            errors.append(
                f"vendor/retour/{rel_path}: SHA-256 mismatch "
                f"(expected {expected_digest}, actual {actual_digest})"
            )

    return errors


def print_hashes(root: pathlib.Path = ROOT_DEFAULT) -> int:
    """Print current SHA-256 digests for all tracked patched files."""
    vendor_dir = root / "vendor" / "retour"
    for rel_path in sorted(PATCHED_FILE_SHA256):
        target = vendor_dir / rel_path
        if not target.is_file():
            print(f"MISSING {rel_path}", file=sys.stderr)
            return 1
        print(f'    "{rel_path}": "{sha256_file(target)}",')
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT_DEFAULT,
        help="Repository root directory (default: parent of tools/)",
    )
    parser.add_argument(
        "--print-hashes",
        action="store_true",
        help="Print current SHA-256 digests for tracked patched files and exit.",
    )
    args = parser.parse_args(argv)
    if args.print_hashes:
        return print_hashes(args.root)

    errors = check_vendor_retour(args.root)
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    print(
        f"vendor/retour OK (version {EXPECTED_VERSION}, "
        f"{len(PATCHED_FILE_SHA256)} patched files verified)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
