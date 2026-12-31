"""Unit tests for tools/ci_prune_caches.py."""

from __future__ import annotations

import pathlib
import sys
import unittest

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import ci_prune_caches as cpc  # noqa: E402


class CiPruneCachesTests(unittest.TestCase):
    def test_keeps_newest_per_ws_prefix_and_preserves_other_caches(self) -> None:
        caches = [
            # Two rolling buckets for the same win-dev-core prefix -> keep newest (id=2).
            {
                "id": 1,
                "key": "v0-rust-ci-win-dev-core-ws-v1-Windows_NT-x64-88fe5d16-11111111",
                "created_at": "2026-12-31T08:00:00Z",
                "size_in_bytes": 200_000_000,
            },
            {
                "id": 2,
                "key": "v0-rust-ci-win-dev-core-ws-v1-Windows_NT-x64-88fe5d16-22222222",
                "created_at": "2026-12-31T12:00:00Z",
                "size_in_bytes": 210_000_000,
            },
            # Single surviving testexe cache -> must be preserved!
            {
                "id": 3,
                "key": "v0-rust-ci-win-testexe-app-ws-v1-Windows_NT-x64-88fe5d16-33333333",
                "created_at": "2026-12-31T04:00:00Z",
                "size_in_bytes": 300_000_000,
            },
            # Active release-check cache -> must be preserved!
            {
                "id": 4,
                "key": "v0-rust-ci-linux-release-check-v1-Linux-x64-0944b1a4-df24a591",
                "created_at": "2026-12-31T01:00:00Z",
                "size_in_bytes": 400_000_000,
            },
            # Dead legacy pre-ws-v1 CI cache -> should be pruned.
            {
                "id": 5,
                "key": "v0-rust-ci-win-dev-app-Windows_NT-x64-88fe5d16-df24a591",
                "created_at": "2026-12-30T12:00:00Z",
                "size_in_bytes": 500_000_000,
            },
            # Non-CI caches (hook DLLs, fuzz, rustup) -> untouched.
            {
                "id": 6,
                "key": "hooks-testexe-v6-x64-abcdef0123456789",
                "created_at": "2026-12-31T00:00:00Z",
                "size_in_bytes": 8_000_000,
            },
            {
                "id": 7,
                "key": "v0-rust-fuzz-shard-linux-v1-Linux-x64-a543ee33-5f58d140",
                "created_at": "2026-12-31T00:00:00Z",
                "size_in_bytes": 380_000_000,
            },
        ]

        stale = cpc.select_caches_to_prune(caches, keep_per_group=1)
        stale_ids = sorted(int(c["id"]) for c in stale)
        self.assertEqual(stale_ids, [1, 5])

    def test_keep_multiple_generations(self) -> None:
        caches = [
            {
                "id": 10,
                "key": "v0-rust-ci-linux-dev-core-ws-v1-Linux-x64-f2c93b8a-aaaaaaaa",
                "created_at": "2026-12-31T00:00:00Z",
            },
            {
                "id": 11,
                "key": "v0-rust-ci-linux-dev-core-ws-v1-Linux-x64-f2c93b8a-bbbbbbbb",
                "created_at": "2026-12-31T04:00:00Z",
            },
            {
                "id": 12,
                "key": "v0-rust-ci-linux-dev-core-ws-v1-Linux-x64-f2c93b8a-cccccccc",
                "created_at": "2026-12-31T08:00:00Z",
            },
        ]
        stale = cpc.select_caches_to_prune(caches, keep_per_group=2)
        self.assertEqual([c["id"] for c in stale], [10])


if __name__ == "__main__":
    unittest.main()
