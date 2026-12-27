"""CLI argument parsing and dispatch for headless Linux runtime probes."""

from __future__ import annotations

import argparse
import pathlib
import time

from linux_probe.common import parse_stage_spec
from linux_probe.probes import probe_app_cli, probe_vk_layer
from linux_probe.vk_worker import run_headless_vk_worker


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Headless Linux runtime and Vulkan layer smoke probes"
    )
    parser.add_argument("--peerparty", type=pathlib.Path, help="Path to Linux peerparty binary")
    parser.add_argument("--vk-layer", type=pathlib.Path, help="Path to libpeerparty_vk_layer.so")
    parser.add_argument("--_vk-worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--stages", type=str, help=argparse.SUPPRESS)
    parser.add_argument(
        "--expect-reject-after-stage", type=int, default=None, help=argparse.SUPPRESS
    )
    parser.add_argument("--ready-file", type=pathlib.Path, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--go-file", type=pathlib.Path, default=None, help=argparse.SUPPRESS)
    args = parser.parse_args()

    if args._vk_worker:
        if not args.stages:
            parser.error("--stages is required with --_vk-worker")
        stages = [parse_stage_spec(part) for part in args.stages.split(",") if part]
        return run_headless_vk_worker(
            stages,
            expect_reject_after_stage=args.expect_reject_after_stage,
            ready_file=args.ready_file,
            go_file=args.go_file,
        )

    if not args.peerparty and not args.vk_layer:
        parser.error("specify at least one of --peerparty or --vk-layer")

    t0 = time.monotonic()
    if args.peerparty:
        probe_app_cli(args.peerparty)
    if args.vk_layer:
        probe_vk_layer(args.vk_layer)
    elapsed = time.monotonic() - t0
    print(f"All Linux headless runtime probes passed in {elapsed:.1f}s.")
    return 0
