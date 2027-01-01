#!/usr/bin/env python3
"""Zero-dependency full-tree integrity and patch verification for vendored `retour` 0.3.1.

Verifies:
1. `vendor/retour/Cargo.toml` declares package `retour` at version `0.3.1`.
2. `vendor/retour/PATCHES.md` documents every patched file tracked in `PATCHED_FILE_SHA256`.
3. The exact set of files in `vendor/retour/` matches `VENDOR_TREE_SHA256` (no missing
   files and no unexpected extra files such as a stray `build.rs`).
4. Every file in `vendor/retour/` matches its recorded SHA-256 digest so unrecorded
   drift in either patched or unpatched files fails CI.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import sys

if sys.version_info < (3, 11):
    raise SystemExit("check_vendor_retour.py requires Python 3.11+ (stdlib tomllib)")

import tomllib  # noqa: E402

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent
EXPECTED_NAME = "retour"
EXPECTED_VERSION = "0.3.1"

# Recorded SHA-256 digests of all locally patched files in vendor/retour/.
PATCHED_FILE_SHA256: dict[str, str] = {
    "Cargo.toml": "3b632fbae0cf33f62cabf9a0f0e6535ddb4fc923a4569ead94242bb0ba2945a8",
    "src/alloc/mod.rs": "a061cf0c99fd82e69a7b9f2bfc47456c4cc2dafe814bcf1bb6192f1b6c6651be",
    "src/alloc/search.rs": "9f2bad697df586436c985e13081944aaf973f364a0d27cd3671def7c0e6670ff",
    "src/arch/detour.rs": "9eff490047eb8f35d833c3746b89303ca89259175b68e55d6919500b468911a6",
    "src/arch/memory.rs": "297e6367abba0d1d1c321ad97e61f61e0fa3a1bdc261c2695ea7cd7e2c70e0bb",
    "src/arch/x86/trampoline/disasm.rs": "a33c8d5654e702e2885cc1ca4c624e644a4d872236b2f108155714ec9bb7f42a",
    "src/arch/x86/trampoline/mod.rs": "5676ee80424180f00a6aef228fc1bdf9ce6a4a5836e3865f83c72189d15aa064",
    "src/error.rs": "f75fbc432fec36c65fd8c091eca692a031e0d9ed83498c3ff723c37322067c43",
    "src/macros.rs": "0b9223a823904e075593c69cf2f19b99a7675b5267aef7ccbdcc0825aac6cfad",
    "src/pic/emitter.rs": "7bd367a0722bbfc148ecc8bff8b6db7b636f9f2948596e528df0547b2ad1d57c",
    "src/pic/mod.rs": "c9383470192fcab032015709b61975b1c3403870b417cfa0c4a2d2a8ba733aa3",
    "src/pic/thunk.rs": "d289a172d7318ea2143d26ce675ba327fdcb76a1b892ee3fc5f08c990303eb23",
    "src/util.rs": "c1fc7d31a68e7dba1a9bfefa842b26542d1edcb0dcc715c4987786dcf26c9b91",
}

# Full-tree SHA-256 manifest for every file under vendor/retour/.
VENDOR_TREE_SHA256: dict[str, str] = {
    ".editorconfig": "8372718bbb6636fb7e7af6ba2368af38221a02861085bd598406120c6bc96852",
    ".gitignore": "f9b1ca6ae27d1c18215265024629a8960c31379f206d9ed20f64e0b2dcf79805",
    "CHANGELOG.md": "6575fd55214cfd01cced2768fd25ceee346fb31a57e1783a4d9b5490b95339cf",
    "Cargo.toml": "3b632fbae0cf33f62cabf9a0f0e6535ddb4fc923a4569ead94242bb0ba2945a8",
    "Cargo.toml.orig": "fe443bb754a028128c1b1400db98249ac3ad8b3e276447a5ecda3c11d1126d1c",
    "LICENSE": "31283bd91b810d6692f584c4b5655502fe41093daa636be5e675e614e8560c75",
    "PATCHES.md": "125f981e32560edfcc9b8b121000b9cdafad31348f1f7d7decd9594848a8f66c",
    "README.md": "6722985f527908e6ffa8bcb4a945543142f2e5a6b79febdce5ef1e7ba0a19f7a",
    "clippy.toml": "e1e1345f25de7e8912a02300d8b7c87cac2edba07808904d79989753a1b98215",
    "examples/cat_detour.rs": "02928410a823dc6ce7658cc7c2f23cc8ba9a62a93b90852c59542b7bb1a020d9",
    "examples/com_dxgi_present.rs": "e46b095d111b4eb043e87723642ce15afd8606c29cb379f2297c33e11dfe34a0",
    "examples/kernel32_detour.rs": "462402cbe589627e54bc9754c968a843ad4d54acbbcd67897aff44a8cd870428",
    "examples/messageboxw_detour.rs": "990c4b659d965b7dbbbaa59d266a75277e44db93e229d289014bc411f89f6aa9",
    "rustfmt.toml": "1f52414f587e1e5e0e4ebef797bed1aaca7c6c562d7d034a77b2283fb22e175b",
    "src/alloc/mod.rs": "a061cf0c99fd82e69a7b9f2bfc47456c4cc2dafe814bcf1bb6192f1b6c6651be",
    "src/alloc/proximity.rs": "065bb7962b4a3ef7fc0acb18af7148f93f47093430186c5724a5ebd7801c4db0",
    "src/alloc/search.rs": "9f2bad697df586436c985e13081944aaf973f364a0d27cd3671def7c0e6670ff",
    "src/arch/detour.rs": "9eff490047eb8f35d833c3746b89303ca89259175b68e55d6919500b468911a6",
    "src/arch/memory.rs": "297e6367abba0d1d1c321ad97e61f61e0fa3a1bdc261c2695ea7cd7e2c70e0bb",
    "src/arch/mod.rs": "5ea11479e83c4d6bc68c18cf2ccc2b3d394554eb749c51589da91aa7b56fab78",
    "src/arch/x86/meta.rs": "d6169576cd1c741b788a8ff7d44fe6e1676b0fb14ff50a3ce97042eaf307b625",
    "src/arch/x86/mod.rs": "dae5b65290d384f9303ae5373afadc687671efb9639ed0296f2361ea4a46f321",
    "src/arch/x86/patcher.rs": "f0ac4b010212a0eba71a6af1fcdf7e719631f14ab612ea5b43ffd25d3984ab61",
    "src/arch/x86/thunk/mod.rs": "019c9961648e6a1c84a2f1b29188516c5b554759fc8cb7d0402f01af1616afed",
    "src/arch/x86/thunk/x64.rs": "71a622ba733e5e30789281f24912d6ac1dce6c770f9f0532da5928e4d0be3f62",
    "src/arch/x86/thunk/x86.rs": "9a8c21c8f03ff8b240546a8ad00de978a0203da07470441e77673cf6a4b57edd",
    "src/arch/x86/trampoline/disasm.rs": "a33c8d5654e702e2885cc1ca4c624e644a4d872236b2f108155714ec9bb7f42a",
    "src/arch/x86/trampoline/mod.rs": "5676ee80424180f00a6aef228fc1bdf9ce6a4a5836e3865f83c72189d15aa064",
    "src/detours/generic.rs": "37a2dfc997987b424a360ab337c6e151ffaa0c71f1df5924dcf8f11d950c57ab",
    "src/detours/mod.rs": "9ee516ee64dad9397fe3c4b8b42efe951395c66ffcdd052d8899b272b27eef14",
    "src/detours/raw.rs": "d517853e3b04feffbceb297ac4cf39291a30ad6f65257e9a47679ef0ccd7dd84",
    "src/detours/statik.rs": "7b677c2771e5dfe50563ee96c4816a4c9d0fb924a4d9b3aed52f1085e8dfcbdc",
    "src/error.rs": "f75fbc432fec36c65fd8c091eca692a031e0d9ed83498c3ff723c37322067c43",
    "src/lib.rs": "aa0ff4ab9222532d467eb2cac7867ac9e2c2888d0f8865589890d1196bb56753",
    "src/macros.rs": "0b9223a823904e075593c69cf2f19b99a7675b5267aef7ccbdcc0825aac6cfad",
    "src/pic/emitter.rs": "7bd367a0722bbfc148ecc8bff8b6db7b636f9f2948596e528df0547b2ad1d57c",
    "src/pic/mod.rs": "c9383470192fcab032015709b61975b1c3403870b417cfa0c4a2d2a8ba733aa3",
    "src/pic/thunk.rs": "d289a172d7318ea2143d26ce675ba327fdcb76a1b892ee3fc5f08c990303eb23",
    "src/traits.rs": "1e0785a32e23114c43030afca45e255d69a3dac8c5186184deab946cd8d61830",
    "src/util.rs": "c1fc7d31a68e7dba1a9bfefa842b26542d1edcb0dcc715c4987786dcf26c9b91",
    "tests/lib.rs": "53b07bdcd00cab3ce3456317809a2da0d6ad94bcc0a232104e169c54badcd0ee",
}


def sha256_file(path: pathlib.Path) -> str:
    """Return lowercase hexadecimal SHA-256 digest of a file."""
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_vendor_retour(
    root: pathlib.Path = ROOT_DEFAULT,
    expected_hashes: dict[str, str] | None = None,
    expected_version: str = EXPECTED_VERSION,
    expected_tree_hashes: dict[str, str] | None = None,
) -> list[str]:
    """Return a list of violation strings (empty when vendor/retour matches expectations)."""
    vendor_dir = root / "vendor" / "retour"
    cargo_toml = vendor_dir / "Cargo.toml"
    patches_md = vendor_dir / "PATCHES.md"
    patched_hashes = PATCHED_FILE_SHA256 if expected_hashes is None else expected_hashes
    if expected_tree_hashes is not None:
        tree_hashes = expected_tree_hashes
    elif expected_hashes is None:
        tree_hashes = VENDOR_TREE_SHA256
    else:
        tree_hashes = expected_hashes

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

    for rel_path in sorted(patched_hashes):
        if patches_text and f"`{rel_path}`" not in patches_text:
            errors.append(f"vendor/retour/PATCHES.md: missing documentation entry for `{rel_path}`")

    actual_files = {
        p.relative_to(vendor_dir).as_posix() for p in vendor_dir.rglob("*") if p.is_file()
    }
    expected_files = set(tree_hashes)

    # When callers supply only patched hashes (e.g. minimal fixtures), PATCHES.md may be present
    # without being listed in `expected_hashes`.
    extra_files = actual_files - expected_files
    if expected_tree_hashes is None and expected_hashes is not None:
        extra_files.discard("PATCHES.md")
    for rel_path in sorted(extra_files):
        errors.append(f"vendor/retour/{rel_path}: unexpected extra file not in pinned manifest")

    for rel_path, expected_digest in sorted(tree_hashes.items()):
        target = vendor_dir / rel_path
        if not target.is_file():
            errors.append(f"vendor/retour/{rel_path}: pinned file is missing")
            continue
        actual_digest = sha256_file(target)
        if actual_digest != expected_digest:
            errors.append(
                f"vendor/retour/{rel_path}: SHA-256 mismatch "
                f"(expected {expected_digest}, actual {actual_digest})"
            )

    return errors


def print_hashes(root: pathlib.Path = ROOT_DEFAULT) -> int:
    """Print current SHA-256 digests for all files in vendor/retour/."""
    vendor_dir = root / "vendor" / "retour"
    if not vendor_dir.is_dir():
        print(f"MISSING {vendor_dir}", file=sys.stderr)
        return 1
    files = sorted(
        p.relative_to(vendor_dir).as_posix() for p in vendor_dir.rglob("*") if p.is_file()
    )
    for rel_path in files:
        target = vendor_dir / rel_path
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
        help="Print current SHA-256 digests for all files in vendor/retour/ and exit.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit structured {ok, version, count, errors} JSON output to stdout.",
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    if args.print_hashes:
        return print_hashes(root)

    errors = check_vendor_retour(root)
    if args.as_json:
        print(
            json.dumps(
                {
                    "ok": not errors,
                    "version": EXPECTED_VERSION,
                    "count": len(VENDOR_TREE_SHA256),
                    "errors": errors,
                },
                indent=2,
            )
        )
        return 1 if errors else 0
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    print(
        f"vendor/retour OK (version {EXPECTED_VERSION}, {len(VENDOR_TREE_SHA256)} files verified)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
