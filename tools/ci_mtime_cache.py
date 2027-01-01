#!/usr/bin/env python3
"""SHA-256-verified mtime snapshot & restoration for Cargo workspace caching in CI.

On fresh GitHub Actions runners, `actions/checkout` assigns `now()` as the mtime of
every checked-out source file, which is newer than cached `.rlib`/`.rmeta`/`.fingerprint`
artifacts restored by `Swatinem/rust-cache` (`cache-workspace-crates: true`). Cargo's
mtime-based freshness check therefore recompiles every workspace crate even when only
one leaf crate changed.

This helper solves that safely without relying on nightly `-Z checksum-freshness`:

- `save`: records `{rel_path: [sha256_hex, mtime_ns]}` for all workspace source inputs
  into a manifest directory cached alongside `target/`.
- `restore`: hashes every current workspace source input and:
  - Restores the exact cached `mtime_ns` ONLY when the file's SHA-256 matches the
    manifest bit-for-bit (proving it is identical to the file that produced `target/`).
  - Touches any modified or newly added file to `max(now, max_target_mtime) + 2s` so
    Cargo is guaranteed to recompile that crate and all its reverse dependents.
  - Detects files present in the manifest but deleted on disk and touches the owning
    crate's `Cargo.toml` / `src/lib.rs` / `src/main.rs` so Cargo detects removed modules.
  - Fails open (exits 0 without modifying mtimes) when the manifest is missing or corrupt.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import shutil
import sys
import time

MANIFEST_VERSION = 1
BUCKET_DIR = "_ci_cache_bucket"
BUCKET_FILE = "rust-toolchain"

# Top-level files and directories whose contents can affect Cargo builds or `include_*!` macros.
TRACKED_ROOT_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "clippy.toml",
)
TRACKED_DIRS = (
    ".cargo",
    "crates",
    "vendor",
    "docs/examples/patterns",
    "docs/examples/rallyhere",
)
SKIP_DIR_NAMES = frozenset({".git", "target", "__pycache__", ".ci-mtime-cache", BUCKET_DIR})


def stamp_bucket(root: pathlib.Path, bucket: str) -> pathlib.Path:
    """Write a rolling cache-bucket marker hashed by `Swatinem/rust-cache` into `lockHash`.

    `Swatinem/rust-cache` computes `restoreKey` before hashing `**/rust-toolchain` into
    `lockHash`. Writing the bucket marker here before `rust-cache` runs causes the primary
    key to roll over on schedule while still prefix-restoring the previous bucket cleanly.
    """
    marker = root / BUCKET_DIR / BUCKET_FILE
    marker.parent.mkdir(parents=True, exist_ok=True)
    marker.write_text(f"{bucket.strip()}\n", encoding="utf-8")
    return marker


def clean_bucket(root: pathlib.Path) -> None:
    """Remove the temporary rolling bucket marker directory so the checkout stays clean."""
    shutil.rmtree(root / BUCKET_DIR, ignore_errors=True)


def iter_tracked_files(root: pathlib.Path) -> list[pathlib.Path]:
    """Return sorted workspace input files under `root`."""
    found: set[pathlib.Path] = set()
    for rel in TRACKED_ROOT_FILES:
        p = root / rel
        if p.is_file():
            found.add(p)
    for rel_dir in TRACKED_DIRS:
        base = root / rel_dir
        if not base.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIR_NAMES)
            dp = pathlib.Path(dirpath)
            for fname in filenames:
                p = dp / fname
                if p.is_file():
                    found.add(p)
    return sorted(found)


def _sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def _max_target_mtime_ns(target_dir: pathlib.Path) -> int:
    max_ns = 0
    if not target_dir.is_dir():
        return max_ns
    for dirpath, dirnames, filenames in os.walk(target_dir):
        dirnames[:] = [d for d in dirnames if d != "doc"]
        for fname in filenames:
            try:
                mt = os.stat(os.path.join(dirpath, fname)).st_mtime_ns
                if mt > max_ns:
                    max_ns = mt
            except OSError:
                continue
    return max_ns


def save_manifest(root: pathlib.Path, manifest_path: pathlib.Path) -> int:
    """Snapshot SHA-256 and mtime_ns for all tracked workspace inputs."""
    files_map: dict[str, list[str | int]] = {}
    for p in iter_tracked_files(root):
        rel = p.relative_to(root).as_posix()
        st = p.stat()
        files_map[rel] = [_sha256_file(p), st.st_mtime_ns]

    payload = {
        "version": MANIFEST_VERSION,
        "files": files_map,
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = manifest_path.with_suffix(manifest_path.suffix + ".tmp")
    tmp_path.write_text(json.dumps(payload, separators=(",", ":")), encoding="utf-8")
    tmp_path.replace(manifest_path)
    return len(files_map)


def restore_mtimes(
    root: pathlib.Path,
    manifest_path: pathlib.Path,
    target_dir: pathlib.Path | None = None,
) -> tuple[int, int, int]:
    """Restore cached mtimes for SHA-256-verified unchanged files; touch changed/new/deleted.

    Returns `(restored_count, dirty_count, deleted_count)`. Fails open to `(0, 0, 0)`
    if the manifest is missing or invalid.
    """
    if not manifest_path.is_file():
        return (0, 0, 0)
    try:
        raw = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        print(
            f"::warning::ci_mtime_cache restore: corrupt manifest at {manifest_path} "
            f"({exc}); skipping mtime restore.",
            file=sys.stderr,
        )
        return (0, 0, 0)
    if not isinstance(raw, dict) or raw.get("version") != MANIFEST_VERSION:
        print(
            f"::warning::ci_mtime_cache restore: invalid or unsupported manifest version "
            f"at {manifest_path}; skipping mtime restore.",
            file=sys.stderr,
        )
        return (0, 0, 0)
    saved = raw.get("files")
    if not isinstance(saved, dict):
        print(
            f"::warning::ci_mtime_cache restore: corrupt manifest 'files' field "
            f"at {manifest_path}; skipping mtime restore.",
            file=sys.stderr,
        )
        return (0, 0, 0)

    tdir = target_dir if target_dir is not None else (root / "target")
    now_ns = time.time_ns()
    max_target_ns = _max_target_mtime_ns(tdir)
    dirty_ns = max(now_ns, max_target_ns) + 2_000_000_000

    restored = 0
    dirty = 0
    seen: set[str] = set()
    for p in iter_tracked_files(root):
        rel = p.relative_to(root).as_posix()
        seen.add(rel)
        entry = saved.get(rel)
        if (
            isinstance(entry, list)
            and len(entry) == 2
            and isinstance(entry[0], str)
            and isinstance(entry[1], int)
            and _sha256_file(p) == entry[0]
        ):
            try:
                os.utime(p, ns=(entry[1], entry[1]))
                restored += 1
                continue
            except OSError:
                pass
        try:
            os.utime(p, ns=(dirty_ns, dirty_ns))
        except OSError:
            pass
        dirty += 1

    deleted_paths = [rel for rel in saved if isinstance(rel, str) and rel not in seen]
    touched_for_delete: set[pathlib.Path] = set()
    for rel in deleted_paths:
        parts = rel.split("/")
        for depth in range(len(parts) - 1, -1, -1):
            crate_dir = root.joinpath(*parts[:depth]) if depth > 0 else root
            manifest_toml = crate_dir / "Cargo.toml"
            if manifest_toml.is_file():
                for cand in (
                    manifest_toml,
                    crate_dir / "src" / "lib.rs",
                    crate_dir / "src" / "main.rs",
                ):
                    if cand.is_file() and cand not in touched_for_delete:
                        try:
                            os.utime(cand, ns=(dirty_ns, dirty_ns))
                            touched_for_delete.add(cand)
                        except OSError:
                            pass
                break

    return (restored, dirty, len(deleted_paths))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="SHA-256-verified mtime snapshot/restore for Cargo workspace caches"
    )
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=pathlib.Path(__file__).resolve().parent.parent,
        help="Workspace root directory",
    )
    parser.add_argument(
        "--manifest",
        type=pathlib.Path,
        default=pathlib.Path(".ci-mtime-cache/source-hashes.json"),
        help="Path to the cached SHA-256/mtime manifest (relative to --root if not absolute)",
    )
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("save", help="Record current tracked file hashes and mtimes")
    p_stamp = sub.add_parser(
        "stamp", help="Write rolling cache-bucket marker before Swatinem/rust-cache runs"
    )
    p_stamp.add_argument("bucket", help="Rolling bucket identifier (e.g. b-20261231-04)")
    p_restore = sub.add_parser("restore", help="Restore cached mtimes for unchanged files")
    p_restore.add_argument(
        "--target-dir",
        type=pathlib.Path,
        default=None,
        help="Cargo target directory (defaults to <root>/target)",
    )

    args = parser.parse_args(argv)
    root = args.root.resolve()
    manifest = args.manifest if args.manifest.is_absolute() else (root / args.manifest)

    if args.cmd == "stamp":
        bucket = args.bucket.strip()
        if not bucket:
            clean_bucket(root)
            print("ci_mtime_cache stamp: empty bucket; skipped.")
            return 0
        marker = stamp_bucket(root, bucket)
        print(f"ci_mtime_cache stamp: wrote rolling bucket '{bucket}' to {marker}")
        return 0

    if args.cmd == "save":
        clean_bucket(root)
        count = save_manifest(root, manifest)
        print(f"ci_mtime_cache save: recorded {count} workspace files to {manifest}")
        return 0

    if args.cmd == "restore":
        # Always remove the temporary bucket marker before Cargo or tests run,
        # even when mtime restoration itself is skipped.
        clean_bucket(root)
        if os.environ.get("PEERPARTY_NO_BUILD_SHA") != "1":
            print(
                "ci_mtime_cache restore: PEERPARTY_NO_BUILD_SHA=1 is not set; "
                "skipping mtime restore so .git/HEAD changes are not missed.",
                file=sys.stderr,
            )
            return 0
        tdir = (
            args.target_dir
            if args.target_dir is None or args.target_dir.is_absolute()
            else (root / args.target_dir)
        )
        if not manifest.is_file():
            print(f"ci_mtime_cache restore: no manifest at {manifest}; skipping (cold cache).")
            return 0
        restored, dirty, deleted = restore_mtimes(root, manifest, target_dir=tdir)
        print(
            f"ci_mtime_cache restore: {restored} unchanged (mtimes restored), "
            f"{dirty} modified/new, {deleted} deleted"
        )
        return 0

    return 1


if __name__ == "__main__":
    raise SystemExit(main())
