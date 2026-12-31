#!/usr/bin/env python3
"""Prune superseded rolling workspace caches in GitHub Actions.

Keeping workspace crate caches fresh via rolling time buckets creates a new cache key
whenever a bucket rolls over on `main`. This script keeps the newest cache per
`v0-rust-ci-*-ws-v1-*` restore-key prefix and deletes older superseded buckets plus
any dead legacy non-`-ws-v1` `v0-rust-ci-*` caches (preserving `release-check-v1` and
every active `testexe`/`nightly`/`dev` prefix's newest entry) so repository cache usage
stays well below GitHub's 10 GiB eviction cap.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from typing import Any

# Matches `Swatinem/rust-cache` keys of the form:
#   v0-rust-ci-<shared-key>-<OS>-<Arch>-<envHash>-<lockHash>
# Grouping by everything before `-<lockHash>` preserves the newest cache per
# `(shared-key, OS, Arch, envHash)` while pruning superseded rolling buckets.
_WS_CACHE_RE = re.compile(r"^(v0-rust-ci-[^-]+(?:-[^-]+)*-ws-v\d+-.+)-[0-9a-f]{8}$")
_KEEP_LEGACY_SUBSTRINGS = ("-release-check-v1-",)


def select_caches_to_prune(
    caches: list[dict[str, Any]],
    *,
    keep_per_group: int = 1,
) -> list[dict[str, Any]]:
    """Return cache entries that are superseded or dead legacy CI Rust caches."""
    groups: dict[str, list[dict[str, Any]]] = {}
    to_delete: list[dict[str, Any]] = []

    for entry in caches:
        key = entry.get("key")
        if not isinstance(key, str):
            continue
        m = _WS_CACHE_RE.match(key)
        if m:
            groups.setdefault(m.group(1), []).append(entry)
            continue
        is_kept_legacy = any(sub in key for sub in _KEEP_LEGACY_SUBSTRINGS)
        if key.startswith("v0-rust-ci-") and not is_kept_legacy:
            to_delete.append(entry)

    keep = max(1, keep_per_group)
    for entries in groups.values():
        ordered = sorted(
            entries,
            key=lambda c: (str(c.get("created_at") or ""), int(c.get("id") or 0)),
            reverse=True,
        )
        to_delete.extend(ordered[keep:])

    return to_delete


def _fetch_caches(repo: str) -> list[dict[str, Any]]:
    """List all active GitHub Actions caches for `repo` via `gh api --paginate`."""
    raw = subprocess.check_output(
        [
            "gh",
            "api",
            "--paginate",
            "--slurp",
            f"repos/{repo}/actions/caches?per_page=100",
        ],
        text=True,
    )
    pages = json.loads(raw)
    result: list[dict[str, Any]] = []
    if isinstance(pages, list):
        for page in pages:
            if isinstance(page, dict):
                items = page.get("actions_caches")
                if isinstance(items, list):
                    result.extend(item for item in items if isinstance(item, dict))
    return result


def _delete_cache(repo: str, cache_id: int) -> bool:
    proc = subprocess.run(
        ["gh", "api", "-X", "DELETE", f"repos/{repo}/actions/caches/{cache_id}"],
        capture_output=True,
        text=True,
    )
    return proc.returncode == 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Prune superseded rolling CI Rust caches")
    parser.add_argument(
        "--repo",
        default=os.environ.get("REPO", ""),
        help="GitHub repository in owner/name form (defaults to $REPO)",
    )
    parser.add_argument(
        "--keep",
        type=int,
        default=1,
        help="Number of newest caches to keep per workspace restore-key prefix (default: 1)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print caches that would be deleted without deleting them",
    )
    args = parser.parse_args(argv)

    if not args.repo:
        print("ci_prune_caches: --repo / $REPO not set; skipping.", file=sys.stderr)
        return 0

    caches = _fetch_caches(args.repo)
    stale = select_caches_to_prune(caches, keep_per_group=args.keep)
    total_mib = sum(int(c.get("size_in_bytes") or 0) for c in stale) / (1024 * 1024)
    print(
        f"ci_prune_caches: scanned {len(caches)} caches, "
        f"selected {len(stale)} superseded/legacy entries ({total_mib:.1f} MiB)."
    )

    if args.dry_run or not stale:
        for c in stale:
            print(f"  [dry-run] id={c.get('id')} key={c.get('key')}")
        return 0

    deleted = 0
    for c in stale:
        cid = c.get("id")
        if not isinstance(cid, int):
            continue
        if _delete_cache(args.repo, cid):
            deleted += 1
        else:
            print(f"  warning: failed to delete cache id={cid} ({c.get('key')})", file=sys.stderr)
    print(f"ci_prune_caches: deleted {deleted}/{len(stale)} caches.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
