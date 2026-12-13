#!/usr/bin/env python3
"""Headless Linux runtime and Vulkan capture layer smoke probes for CI.

Verifies without a physical GPU or display server:
  1. Launcher CLI smoke checks (`--help`, `--new-room`) when `--peerparty` is given.
  2. `libpeerparty_vk_layer.so` dynamic load (`dlopen` with `RTLD_NOW`) and exported
     Vulkan/OpenGL C ABI entry points when `--vk-layer` is given.
  3. Real Khronos Vulkan Loader discovery, negotiation, and instance/device creation
     against a software Vulkan ICD (Mesa Lavapipe) via `vulkaninfo --summary`:
       - Implicit layer activation (`XDG_DATA_HOME/vulkan/implicit_layer.d` + `PEERPARTY_VK_LAYER=1`)
       - Explicit layer activation (`VK_LAYER_PATH` + `VK_INSTANCE_LAYERS=VK_LAYER_PEERPARTY_capture`)
       - Disabled pass-through (`DISABLE_PEERPARTY_VK_LAYER=1`)
       - `LD_PRELOAD` collision safety alongside `libvulkan.so.1`
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

LAYER_NAME = "VK_LAYER_PEERPARTY_capture"

REQUIRED_SYMBOLS = (
    "peerparty_vkNegotiateLoaderLayerInterfaceVersion",
    "peerparty_vkGetInstanceProcAddr",
    "peerparty_vkGetDeviceProcAddr",
    "glXSwapBuffers",
    "glXGetProcAddress",
    "glXGetProcAddressARB",
    "eglSwapBuffers",
    "eglGetProcAddress",
)


def fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    raise SystemExit(1)


def passed(msg: str) -> None:
    print(f"PASS: {msg}")


def run_cmd(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    timeout: int = 30,
) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            cmd,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        fail(f"command timed out after {timeout}s: {' '.join(cmd)} ({exc})")
        raise


def build_layer_manifest(library_path: pathlib.Path, *, implicit: bool) -> dict[str, object]:
    layer: dict[str, object] = {
        "name": LAYER_NAME,
        "type": "GLOBAL",
        "library_path": str(library_path),
        "library_arch": "64",
        "api_version": "1.3.0",
        "implementation_version": "1",
        "description": "PeerParty zero-copy DMA-BUF split-screen capture layer",
        "functions": {
            "vkNegotiateLoaderLayerInterfaceVersion": "peerparty_vkNegotiateLoaderLayerInterfaceVersion",
            "vkGetInstanceProcAddr": "peerparty_vkGetInstanceProcAddr",
            "vkGetDeviceProcAddr": "peerparty_vkGetDeviceProcAddr",
        },
    }
    if implicit:
        layer["enable_environment"] = {"PEERPARTY_VK_LAYER": "1"}
        layer["disable_environment"] = {"DISABLE_PEERPARTY_VK_LAYER": "1"}
    return {
        "file_format_version": "1.2.1",
        "layer": layer,
    }


def probe_launcher_cli(peerparty_bin: pathlib.Path) -> None:
    if not peerparty_bin.is_file():
        fail(f"launcher binary not found: {peerparty_bin}")

    res_help = run_cmd([str(peerparty_bin), "--help"])
    if res_help.returncode != 0:
        fail(f"--help exited {res_help.returncode}: {res_help.stderr.strip()}")
    help_text = res_help.stdout + "\n" + res_help.stderr
    for flag in ("--split-screen", "--new-room"):
        if flag not in help_text:
            fail(f"--help output missing expected flag {flag!r}")
    passed("launcher --help exits 0 and prints usage")

    res_room = run_cmd([str(peerparty_bin), "--new-room"])
    if res_room.returncode != 0:
        fail(f"--new-room exited {res_room.returncode}: {res_room.stderr.strip()}")
    room_code = res_room.stdout.strip().splitlines()[0].strip() if res_room.stdout.strip() else ""
    if not re.fullmatch(r"PP1-[A-Z0-9-]+", room_code):
        fail(f"--new-room produced unexpected output: stdout={res_room.stdout!r} stderr={res_room.stderr!r}")
    passed(f"launcher --new-room exits 0 and generates a valid room code ({room_code[:7]}...)")


def probe_vk_layer(vk_layer_path: pathlib.Path) -> None:
    lib_path = vk_layer_path.resolve()
    if not lib_path.is_file():
        fail(f"Vulkan layer shared library not found: {lib_path}")

    # 1. Verify dlopen with RTLD_NOW (no unresolved symbols) and required C ABI exports.
    try:
        lib = ctypes.CDLL(str(lib_path), mode=os.RTLD_NOW)
    except OSError as exc:
        fail(f"dlopen(RTLD_NOW) failed for {lib_path}: {exc}")

    missing = [sym for sym in REQUIRED_SYMBOLS if not hasattr(lib, sym)]
    if missing:
        fail(f"{lib_path.name} missing required exported symbols: {', '.join(missing)}")
    passed(f"{lib_path.name} loads via dlopen(RTLD_NOW) with all {len(REQUIRED_SYMBOLS)} required ABI symbols")

    vulkaninfo = shutil.which("vulkaninfo")
    if not vulkaninfo:
        fail("vulkaninfo not found in PATH (install vulkan-tools)")

    base_env = os.environ.copy()
    # Strip any ambient Vulkan layer / display state so the probe is deterministic.
    for key in (
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "VK_LAYER_PATH",
        "VK_ADD_LAYER_PATH",
        "VK_INSTANCE_LAYERS",
        "VK_LOADER_LAYERS_ENABLE",
        "VK_LOADER_LAYERS_DISABLE",
        "PEERPARTY_VK_LAYER",
        "DISABLE_PEERPARTY_VK_LAYER",
        "PEERPARTY_DMABUF_SOCK",
        "PEERPARTY_VRAM_SHARE",
        "LD_PRELOAD",
    ):
        base_env.pop(key, None)

    # Prefer Lavapipe software ICD when available on headless runners.
    if "VK_ICD_FILENAMES" not in base_env and "VK_DRIVER_FILES" not in base_env:
        lvp_icd = pathlib.Path("/usr/share/vulkan/icd.d/lvp_icd.x86_64.json")
        if lvp_icd.is_file():
            base_env["VK_ICD_FILENAMES"] = str(lvp_icd)

    with tempfile.TemporaryDirectory(prefix="pp-vk-probe-") as td:
        tmp = pathlib.Path(td)
        xdg_data = tmp / "xdg_data"
        implicit_dir = xdg_data / "vulkan" / "implicit_layer.d"
        explicit_dir = tmp / "explicit_layer.d"
        implicit_dir.mkdir(parents=True)
        explicit_dir.mkdir(parents=True)

        (implicit_dir / "peerparty_vk_layer.json").write_text(
            json.dumps(build_layer_manifest(lib_path, implicit=True), indent=2) + "\n",
            encoding="utf-8",
        )
        (explicit_dir / "peerparty_vk_layer.json").write_text(
            json.dumps(build_layer_manifest(lib_path, implicit=False), indent=2) + "\n",
            encoding="utf-8",
        )

        # 2. Implicit layer activation (production PeerParty path) + VRAM share hook active.
        env_impl = base_env.copy()
        env_impl["XDG_DATA_HOME"] = str(xdg_data)
        env_impl["PEERPARTY_VK_LAYER"] = "1"
        env_impl["PEERPARTY_DMABUF_SOCK"] = str(tmp / "dmabuf.sock")
        env_impl["PEERPARTY_VRAM_SHARE"] = "2"
        env_impl["VK_LOADER_DEBUG"] = "layer"
        res_impl = run_cmd([vulkaninfo, "--summary"], env=env_impl)
        if res_impl.returncode != 0:
            fail(
                f"implicit layer vulkaninfo --summary exited {res_impl.returncode}\n"
                f"stdout:\n{res_impl.stdout[-1500:]}\nstderr:\n{res_impl.stderr[-1500:]}"
            )
        combined_impl = res_impl.stdout + "\n" + res_impl.stderr
        if LAYER_NAME not in combined_impl:
            fail(f"implicit layer {LAYER_NAME} not reported by Vulkan loader:\n{res_impl.stderr[-1500:]}")
        if lib_path.name not in res_impl.stderr:
            fail(f"Vulkan loader debug log did not load {lib_path.name}:\n{res_impl.stderr[-1500:]}")
        passed("implicit layer loads and negotiates cleanly via XDG_DATA_HOME + PEERPARTY_VK_LAYER=1")

        # 3. Explicit layer activation via VK_LAYER_PATH + VK_INSTANCE_LAYERS.
        env_expl = base_env.copy()
        env_expl["XDG_DATA_HOME"] = str(tmp / "empty_xdg")
        env_expl["VK_LAYER_PATH"] = str(explicit_dir)
        env_expl["VK_INSTANCE_LAYERS"] = LAYER_NAME
        env_expl["PEERPARTY_VK_LAYER"] = "1"
        env_expl["VK_LOADER_DEBUG"] = "layer"
        res_expl = run_cmd([vulkaninfo, "--summary"], env=env_expl)
        if res_expl.returncode != 0:
            fail(
                f"explicit layer vulkaninfo --summary exited {res_expl.returncode}\n"
                f"stdout:\n{res_expl.stdout[-1500:]}\nstderr:\n{res_expl.stderr[-1500:]}"
            )
        if LAYER_NAME not in (res_expl.stdout + "\n" + res_expl.stderr) or lib_path.name not in res_expl.stderr:
            fail(f"explicit layer {LAYER_NAME} did not load via VK_LAYER_PATH:\n{res_expl.stderr[-1500:]}")
        passed("explicit layer loads and negotiates cleanly via VK_LAYER_PATH + VK_INSTANCE_LAYERS")

        # 4. Disabled pass-through via DISABLE_PEERPARTY_VK_LAYER=1.
        env_dis = base_env.copy()
        env_dis["XDG_DATA_HOME"] = str(xdg_data)
        env_dis["PEERPARTY_VK_LAYER"] = "1"
        env_dis["DISABLE_PEERPARTY_VK_LAYER"] = "1"
        env_dis["VK_LOADER_DEBUG"] = "layer"
        res_dis = run_cmd([vulkaninfo, "--summary"], env=env_dis)
        if res_dis.returncode != 0:
            fail(
                f"disabled layer vulkaninfo --summary exited {res_dis.returncode}\n"
                f"stderr:\n{res_dis.stderr[-1500:]}"
            )
        if f"Insert instance layer \"{LAYER_NAME}\"" in res_dis.stderr or f"Insert instance layer {LAYER_NAME}" in res_dis.stderr:
            fail(f"layer was inserted despite DISABLE_PEERPARTY_VK_LAYER=1:\n{res_dis.stderr[-1500:]}")
        passed("DISABLE_PEERPARTY_VK_LAYER=1 cleanly bypasses layer insertion")

        # 5. LD_PRELOAD collision safety alongside libvulkan.so.1.
        env_preload = base_env.copy()
        env_preload["XDG_DATA_HOME"] = str(tmp / "empty_xdg")
        env_preload["LD_PRELOAD"] = str(lib_path)
        res_preload = run_cmd([vulkaninfo, "--summary"], env=env_preload)
        if res_preload.returncode != 0:
            fail(
                f"LD_PRELOAD vulkaninfo --summary exited {res_preload.returncode}\n"
                f"stderr:\n{res_preload.stderr[-1500:]}"
            )
        passed("LD_PRELOAD of libpeerparty_vk_layer.so causes no libvulkan symbol collisions")


def main() -> int:
    parser = argparse.ArgumentParser(description="Headless Linux runtime and Vulkan layer smoke probes")
    parser.add_argument("--peerparty", type=pathlib.Path, help="Path to Linux peerparty binary")
    parser.add_argument("--vk-layer", type=pathlib.Path, help="Path to libpeerparty_vk_layer.so")
    args = parser.parse_args()

    if not args.peerparty and not args.vk_layer:
        parser.error("specify at least one of --peerparty or --vk-layer")

    t0 = time.monotonic()
    if args.peerparty:
        probe_launcher_cli(args.peerparty)
    if args.vk_layer:
        probe_vk_layer(args.vk_layer)
    elapsed = time.monotonic() - t0
    print(f"All Linux headless runtime probes passed in {elapsed:.1f}s.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
