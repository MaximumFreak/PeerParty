"""Headless Linux runtime, Vulkan layer discovery, resize, and concurrency probes."""

from __future__ import annotations

import contextlib
import ctypes
import json
import os
import pathlib
import re
import select
import shutil
import subprocess
import sys
import tempfile
import time

from linux_probe.common import WORKER_SCRIPT, fail, passed, run_cmd
from linux_probe.dmabuf_host import DRM_FORMAT_MOD_LINEAR, MockDmabufHost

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


def _extract_worker_report(res: subprocess.CompletedProcess[str], label: str) -> dict[str, object]:
    if res.returncode != 0:
        fail(
            f"{label} exited {res.returncode}\n"
            f"stdout:\n{res.stdout[-1500:]}\nstderr:\n{res.stderr[-1500:]}"
        )
    for line in reversed(res.stdout.splitlines()):
        if line.startswith("WORKER_REPORT:"):
            return json.loads(line[len("WORKER_REPORT:") :])
    fail(
        f"{label} did not emit WORKER_REPORT:\nstdout:\n{res.stdout[-1500:]}\nstderr:\n{res.stderr[-1500:]}"
    )


def _verify_host_capture(
    host: MockDmabufHost,
    *,
    expected_slot: int,
    expected_stages: list[tuple[int, int, int]],
    label: str,
    expect_linear_after_reject_gen: int | None = None,
) -> None:
    if host.errors:
        fail(f"{label} mock host protocol errors: {'; '.join(host.errors)}")
    if not host.hellos:
        fail(f"{label} did not receive PPDB Hello from layer")
    if host.hellos[0]["slot"] != expected_slot:
        fail(f"{label} Hello slot mismatch: got {host.hellos[0]['slot']}, expected {expected_slot}")

    if len(host.surfaces) < len(expected_stages):
        fail(
            f"{label} expected at least {len(expected_stages)} Surface announcements, "
            f"got {len(host.surfaces)}: {host.surfaces}"
        )

    prev_gen = 0
    for idx, (exp_w, exp_h, exp_frames) in enumerate(expected_stages):
        surf = host.surfaces[idx]
        gen = surf["generation"]
        if gen <= prev_gen:
            fail(f"{label} stage {idx} generation did not increase: {gen} <= {prev_gen}")
        prev_gen = gen
        if surf["width"] != exp_w or surf["height"] != exp_h:
            fail(
                f"{label} stage {idx} Surface dimensions mismatch: "
                f"got {surf['width']}x{surf['height']}, expected {exp_w}x{exp_h}"
            )
        if surf["fd_count"] != surf["slot_count"] or surf["slot_count"] == 0:
            fail(f"{label} stage {idx} Surface DMA-BUF fd count mismatch: {surf}")
        if expect_linear_after_reject_gen is not None and gen > expect_linear_after_reject_gen:
            if surf["drm_modifier"] != DRM_FORMAT_MOD_LINEAR:
                fail(
                    f"{label} stage {idx} expected linear modifier after SurfaceReject, "
                    f"got {surf['drm_modifier']:#x}"
                )

        gen_frames = [f for f in host.frames if f["generation"] == gen]
        if len(gen_frames) < exp_frames:
            fail(
                f"{label} stage {idx} (gen={gen}) expected at least {exp_frames} Frame messages, "
                f"got {len(gen_frames)}"
            )
        seqs = [int(f["seq"]) for f in gen_frames]
        if seqs != sorted(seqs) or len(set(seqs)) != len(seqs):
            fail(f"{label} stage {idx} (gen={gen}) non-monotonic Frame seqs: {seqs}")


def probe_headless_swapchain_resize(
    base_env: dict[str, str],
    xdg_data: pathlib.Path,
    tmp: pathlib.Path,
) -> None:
    """Probes swapchain creation, present, resize with oldSwapchain, and SurfaceReject recovery."""
    stages = [(320, 240, 4), (640, 360, 4), (480, 270, 4)]
    sock_path = tmp / "resize.sock"
    # Reject generation 2 after its 4th frame (when virtual swapchain capture is active) to
    # verify VK_ERROR_OUT_OF_DATE_KHR delivery and forced-linear recreation in stage 2.
    host = MockDmabufHost(sock_path, reject_after_frames=(2, 4))
    host.start()
    try:
        env = base_env.copy()
        env["XDG_DATA_HOME"] = str(xdg_data)
        env["PEERPARTY_VK_LAYER"] = "1"
        env["PEERPARTY_DMABUF_SOCK"] = str(sock_path)
        env["PEERPARTY_PLAYER_SLOT"] = "0"
        env["PEERPARTY_VRAM_SHARE"] = "2"

        cmd = [
            sys.executable,
            str(WORKER_SCRIPT),
            "--_vk-worker",
            "--stages",
            ",".join(f"{w}x{h}:{n}" for w, h, n in stages),
            "--expect-reject-after-stage",
            "1",
        ]
        res = run_cmd(cmd, env=env, timeout=30)
    finally:
        host.stop()

    report = _extract_worker_report(res, "headless swapchain resize probe")
    stage_reports = report["stages"]
    assert isinstance(stage_reports, list)
    if len(stage_reports) != len(stages):
        fail(f"resize probe completed {len(stage_reports)}/{len(stages)} stages")

    if report["has_dmabuf"]:
        any_virtual = any(bool(s["virtual_swapchain"]) for s in stage_reports)
        _verify_host_capture(
            host,
            expected_slot=0,
            expected_stages=stages,
            label="swapchain resize probe",
            expect_linear_after_reject_gen=2 if any_virtual else None,
        )
        if any_virtual and not report["observed_out_of_date"]:
            fail("virtual swapchain resize probe did not observe VK_ERROR_OUT_OF_DATE_KHR")
        mode = "virtual swapchain + SurfaceReject recovery" if any_virtual else "copy-capture"
        passed(
            f"headless Vulkan swapchain resize ({mode}): 320x240 -> 640x360 -> 480x270 "
            f"published {len(host.frames)} valid DMA-BUF frames across {len(host.surfaces)} generations"
        )
    else:
        passed(
            "headless Vulkan swapchain resize (Lavapipe fail-open pass-through): "
            "320x240 -> 640x360 -> 480x270 with oldSwapchain completed cleanly without stalling"
        )


def probe_headless_two_copy_concurrent(
    base_env: dict[str, str],
    xdg_data: pathlib.Path,
    tmp: pathlib.Path,
) -> None:
    """Probes 2 independent concurrent Vulkan capture instances with resize."""
    copy_configs = [
        (0, [(320, 240, 6), (480, 270, 6)]),
        (1, [(256, 192, 6), (400, 300, 6)]),
    ]
    hosts: list[MockDmabufHost] = []
    procs: list[subprocess.Popen[str]] = []
    ready_files: list[pathlib.Path] = []
    go_file = tmp / "two_copy.go"

    results: list[subprocess.CompletedProcess[str]] = []
    try:
        for slot, stages in copy_configs:
            sock_path = tmp / f"copy_{slot}.sock"
            ready_file = tmp / f"copy_{slot}.ready"
            host = MockDmabufHost(sock_path)
            host.start()
            hosts.append(host)
            ready_files.append(ready_file)

            env = base_env.copy()
            env["XDG_DATA_HOME"] = str(xdg_data)
            env["PEERPARTY_VK_LAYER"] = "1"
            env["PEERPARTY_DMABUF_SOCK"] = str(sock_path)
            env["PEERPARTY_PLAYER_SLOT"] = str(slot)
            env["PEERPARTY_VRAM_SHARE"] = "2"

            cmd = [
                sys.executable,
                str(WORKER_SCRIPT),
                "--_vk-worker",
                "--stages",
                ",".join(f"{w}x{h}:{n}" for w, h, n in stages),
                "--ready-file",
                str(ready_file),
                "--go-file",
                str(go_file),
            ]
            procs.append(
                subprocess.Popen(
                    cmd,
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
            )

        # Wait until both workers have initialized Vulkan devices before releasing them together.
        deadline = time.monotonic() + 15.0
        while not all(rf.exists() for rf in ready_files):
            for idx, p in enumerate(procs):
                if p.poll() is not None:
                    out, err = p.communicate(timeout=5)
                    fail(
                        f"2-copy worker {idx} exited early ({p.returncode}) before barrier:\n"
                        f"stdout:\n{out[-1500:]}\nstderr:\n{err[-1500:]}"
                    )
            if time.monotonic() > deadline:
                fail("timed out waiting for both 2-copy workers to initialize Vulkan")
            time.sleep(0.01)
        go_file.write_text("go\n", encoding="utf-8")

        for idx, p in enumerate(procs):
            try:
                out, err = p.communicate(timeout=30)
            except subprocess.TimeoutExpired:
                p.kill()
                out, err = p.communicate()
                fail(
                    f"2-copy worker {idx} timed out during concurrent capture:\n"
                    f"stdout:\n{out[-1500:]}\nstderr:\n{err[-1500:]}"
                )
            results.append(subprocess.CompletedProcess(p.args, p.returncode, out, err))
    finally:
        for p in procs:
            if p.poll() is None:
                p.kill()
                p.wait(timeout=5)
            for stream in (p.stdout, p.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except OSError:
                        pass
        for host in hosts:
            host.stop()

    dmabuf_copies = 0
    total_frames = 0
    for (slot, stages), res, host in zip(copy_configs, results, hosts, strict=True):
        report = _extract_worker_report(res, f"2-copy worker slot {slot}")
        if report["has_dmabuf"]:
            dmabuf_copies += 1
            _verify_host_capture(
                host,
                expected_slot=slot,
                expected_stages=stages,
                label=f"2-copy worker slot {slot}",
            )
            total_frames += len(host.frames)

    if dmabuf_copies == len(copy_configs):
        passed(
            f"headless 2-copy concurrent Vulkan capture: both slots published {total_frames} total "
            f"DMA-BUF frames across concurrent resizes without collision or starvation"
        )
    elif dmabuf_copies == 0:
        passed(
            "headless 2-copy concurrent Vulkan swapchain lifecycle (Lavapipe fail-open pass-through): "
            "both concurrent instances rendered and resized cleanly without collision or starvation"
        )
    else:
        fail(
            f"inconsistent DMA-BUF support across 2 concurrent copies ({dmabuf_copies}/{len(copy_configs)})"
        )


def probe_app_cli(peerparty_bin: pathlib.Path) -> None:
    if not peerparty_bin.is_file():
        fail(f"peerparty binary not found: {peerparty_bin}")

    res_help = run_cmd([str(peerparty_bin), "--help"])
    if res_help.returncode != 0:
        fail(f"--help exited {res_help.returncode}: {res_help.stderr.strip()}")
    help_text = res_help.stdout + "\n" + res_help.stderr
    for flag in ("--split-screen", "--new-room"):
        if flag not in help_text:
            fail(f"--help output missing expected flag {flag!r}")
    passed("peerparty --help exits 0 and prints usage")

    res_room = run_cmd([str(peerparty_bin), "--new-room"])
    if res_room.returncode != 0:
        fail(f"--new-room exited {res_room.returncode}: {res_room.stderr.strip()}")
    room_code = res_room.stdout.strip().splitlines()[0].strip() if res_room.stdout.strip() else ""
    if not re.fullmatch(r"PP1-[A-Z0-9-]+", room_code):
        fail(
            f"--new-room produced unexpected output: stdout={res_room.stdout!r} stderr={res_room.stderr!r}"
        )
    passed(f"launcher --new-room exits 0 and generates a valid room code ({room_code[:7]}...)")


@contextlib.contextmanager
def ephemeral_xvfb_display():
    """Starts an ephemeral Xvfb server via `-displayfd` when available, yielding its DISPLAY."""
    xvfb = shutil.which("Xvfb")
    if not xvfb:
        yield None
        return

    r_fd, w_fd = os.pipe()
    proc: subprocess.Popen[bytes] | None = None
    try:
        proc = subprocess.Popen(
            [xvfb, "-displayfd", str(w_fd), "-screen", "0", "1280x720x24", "-nolisten", "tcp"],
            pass_fds=(w_fd,),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        os.close(w_fd)
        w_fd = -1

        buf = bytearray()
        deadline = time.monotonic() + 10.0
        while b"\n" not in buf:
            rem = deadline - time.monotonic()
            if rem <= 0:
                fail("timed out waiting for Xvfb -displayfd readiness")
            rlist, _, _ = select.select([r_fd], [], [], rem)
            if not rlist:
                continue
            chunk = os.read(r_fd, 64)
            if not chunk:
                err = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
                fail(f"Xvfb exited before reporting display: {err.strip()}")
            buf.extend(chunk)
        display_num = buf.decode("utf-8", errors="replace").strip().splitlines()[0].strip()
        yield f":{display_num}"
    finally:
        if r_fd >= 0:
            try:
                os.close(r_fd)
            except OSError:
                pass
        if w_fd >= 0:
            try:
                os.close(w_fd)
            except OSError:
                pass
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
            if proc.stderr is not None:
                try:
                    proc.stderr.close()
                except OSError:
                    pass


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
    passed(
        f"{lib_path.name} loads via dlopen(RTLD_NOW) with all {len(REQUIRED_SYMBOLS)} required ABI symbols"
    )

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
        "PEERPARTY_PLAYER_SLOT",
        "PEERPARTY_VRAM_SHARE",
        "PEERPARTY_VK_VIRTUAL_SWAPCHAIN",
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
            fail(
                f"implicit layer {LAYER_NAME} not reported by Vulkan loader:\n{res_impl.stderr[-1500:]}"
            )
        if lib_path.name not in res_impl.stderr:
            fail(
                f"Vulkan loader debug log did not load {lib_path.name}:\n{res_impl.stderr[-1500:]}"
            )
        passed(
            "implicit layer loads and negotiates cleanly via XDG_DATA_HOME + PEERPARTY_VK_LAYER=1"
        )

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
        if (
            LAYER_NAME not in (res_expl.stdout + "\n" + res_expl.stderr)
            or lib_path.name not in res_expl.stderr
        ):
            fail(
                f"explicit layer {LAYER_NAME} did not load via VK_LAYER_PATH:\n{res_expl.stderr[-1500:]}"
            )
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
        if (
            f'Insert instance layer "{LAYER_NAME}"' in res_dis.stderr
            or f"Insert instance layer {LAYER_NAME}" in res_dis.stderr
        ):
            fail(
                f"layer was inserted despite DISABLE_PEERPARTY_VK_LAYER=1:\n{res_dis.stderr[-1500:]}"
            )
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

        # 6-7. Headless Vulkan swapchain resize/recreation and 2-copy concurrent capture.
        # Use VK_EXT_headless_surface directly when available; provide an ephemeral Xvfb
        # DISPLAY so older Mesa Lavapipe builds without VK_EXT_headless_surface can use
        # VK_KHR_xlib_surface cleanly on headless CI runners.
        with ephemeral_xvfb_display() as xvfb_display:
            vk_probe_env = base_env.copy()
            if xvfb_display:
                vk_probe_env["DISPLAY"] = xvfb_display
            probe_headless_swapchain_resize(vk_probe_env, xdg_data, tmp)
            probe_headless_two_copy_concurrent(vk_probe_env, xdg_data, tmp)
