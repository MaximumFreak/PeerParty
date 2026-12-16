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
  4. Headless Vulkan (`VK_EXT_headless_surface`) swapchain capture lifecycle probe:
       - Swapchain creation, acquire/clear/submit/present loop, and resize/recreation
         passing `oldSwapchain` to new dimensions without crashing or stalling.
       - When the active ICD supports DMA-BUF export (`VK_EXT_external_memory_dma_buf`),
         verifies the full `PPDB` v3 Unix-socket + `SCM_RIGHTS` capture protocol
         (`Hello` -> `HostCaps` -> `Surface` -> `Frame` -> `Release`), generation
         bump and new dimensions across resize, and `SurfaceReject` ->
         `VK_ERROR_OUT_OF_DATE_KHR` -> linear fallback recreation on virtual swapchains.
  5. Headless 2-copy concurrent Vulkan capture probe:
       - Launches two independent headless Vulkan worker processes concurrently with
         distinct `PEERPARTY_PLAYER_SLOT` values and `PEERPARTY_DMABUF_SOCK` endpoints,
         performing concurrent present + swapchain resize without colliding or starving
         each other.
"""

from __future__ import annotations

import argparse
import array
import contextlib
import ctypes
import json
import os
import pathlib
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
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

# --- PeerParty DMA-BUF wire protocol (vk_proto/src/dmabuf.rs) ---

PPDB_MAGIC = b"PPDB"
PPDB_VERSION = 3
TAG_HELLO = 1
TAG_SURFACE = 2
TAG_FRAME = 3
TAG_RELEASE = 4
TAG_HOST_CAPS = 5
TAG_SURFACE_REJECT = 6
DRM_FORMAT_MOD_LINEAR = 0
VIRTUAL_SWAPCHAIN_HANDLE_BASE = 0x5050_5653_0000_0001

# --- Minimal Vulkan 1.x C ABI definitions (x86_64 Linux) ---

VK_SUCCESS = 0
VK_SUBOPTIMAL_KHR = 1000001003
VK_ERROR_OUT_OF_DATE_KHR = -1000001004
VK_TRUE = 1
VK_FALSE = 0

VK_STRUCTURE_TYPE_APPLICATION_INFO = 0
VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO = 1
VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO = 2
VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO = 3
VK_STRUCTURE_TYPE_SUBMIT_INFO = 4
VK_STRUCTURE_TYPE_FENCE_CREATE_INFO = 8
VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO = 9
VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO = 39
VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO = 40
VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO = 42
VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER = 45
VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR = 1000001000
VK_STRUCTURE_TYPE_PRESENT_INFO_KHR = 1000001001
VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR = 1000004000
VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT = 1000256000

VK_FORMAT_B8G8R8A8_UNORM = 44
VK_FORMAT_R8G8B8A8_UNORM = 37
VK_COLOR_SPACE_SRGB_NONLINEAR_KHR = 0

VK_IMAGE_USAGE_TRANSFER_SRC_BIT = 0x00000001
VK_IMAGE_USAGE_TRANSFER_DST_BIT = 0x00000002
VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT = 0x00000010
VK_SHARING_MODE_EXCLUSIVE = 0
VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR = 0x00000001
VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR = 0x00000001
VK_PRESENT_MODE_FIFO_KHR = 2

VK_QUEUE_GRAPHICS_BIT = 0x00000001
VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT = 0x00000002
VK_COMMAND_BUFFER_LEVEL_PRIMARY = 0
VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT = 0x00000001
VK_FENCE_CREATE_SIGNALED_BIT = 0x00000001
VK_IMAGE_ASPECT_COLOR_BIT = 0x00000001
VK_IMAGE_LAYOUT_UNDEFINED = 0
VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL = 7
VK_IMAGE_LAYOUT_PRESENT_SRC_KHR = 1000001002
VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT = 0x00000001
VK_PIPELINE_STAGE_TRANSFER_BIT = 0x00001000
VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT = 0x00002000
VK_ACCESS_TRANSFER_WRITE_BIT = 0x00001000
VK_QUEUE_FAMILY_IGNORED = 0xFFFFFFFF


def vk_make_version(major: int, minor: int, patch: int) -> int:
    return (major << 22) | (minor << 12) | patch


class VkApplicationInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("pApplicationName", ctypes.c_char_p),
        ("applicationVersion", ctypes.c_uint32),
        ("pEngineName", ctypes.c_char_p),
        ("engineVersion", ctypes.c_uint32),
        ("apiVersion", ctypes.c_uint32),
    ]


class VkInstanceCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("pApplicationInfo", ctypes.POINTER(VkApplicationInfo)),
        ("enabledLayerCount", ctypes.c_uint32),
        ("ppEnabledLayerNames", ctypes.POINTER(ctypes.c_char_p)),
        ("enabledExtensionCount", ctypes.c_uint32),
        ("ppEnabledExtensionNames", ctypes.POINTER(ctypes.c_char_p)),
    ]


class VkExtensionProperties(ctypes.Structure):
    _fields_ = [
        ("extensionName", ctypes.c_char * 256),
        ("specVersion", ctypes.c_uint32),
    ]


class VkExtent2D(ctypes.Structure):
    _fields_ = [
        ("width", ctypes.c_uint32),
        ("height", ctypes.c_uint32),
    ]


class VkExtent3D(ctypes.Structure):
    _fields_ = [
        ("width", ctypes.c_uint32),
        ("height", ctypes.c_uint32),
        ("depth", ctypes.c_uint32),
    ]


class VkQueueFamilyProperties(ctypes.Structure):
    _fields_ = [
        ("queueFlags", ctypes.c_uint32),
        ("queueCount", ctypes.c_uint32),
        ("timestampValidBits", ctypes.c_uint32),
        ("minImageTransferGranularity", VkExtent3D),
    ]


class VkHeadlessSurfaceCreateInfoEXT(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
    ]


class VkXlibSurfaceCreateInfoKHR(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("dpy", ctypes.c_void_p),
        ("window", ctypes.c_ulong),
    ]


class VkDeviceQueueCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("queueFamilyIndex", ctypes.c_uint32),
        ("queueCount", ctypes.c_uint32),
        ("pQueuePriorities", ctypes.POINTER(ctypes.c_float)),
    ]


class VkDeviceCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("queueCreateInfoCount", ctypes.c_uint32),
        ("pQueueCreateInfos", ctypes.POINTER(VkDeviceQueueCreateInfo)),
        ("enabledLayerCount", ctypes.c_uint32),
        ("ppEnabledLayerNames", ctypes.POINTER(ctypes.c_char_p)),
        ("enabledExtensionCount", ctypes.c_uint32),
        ("ppEnabledExtensionNames", ctypes.POINTER(ctypes.c_char_p)),
        ("pEnabledFeatures", ctypes.c_void_p),
    ]


class VkSurfaceCapabilitiesKHR(ctypes.Structure):
    _fields_ = [
        ("minImageCount", ctypes.c_uint32),
        ("maxImageCount", ctypes.c_uint32),
        ("currentExtent", VkExtent2D),
        ("minImageExtent", VkExtent2D),
        ("maxImageExtent", VkExtent2D),
        ("maxImageArrayLayers", ctypes.c_uint32),
        ("supportedTransforms", ctypes.c_uint32),
        ("currentTransform", ctypes.c_uint32),
        ("supportedCompositeAlpha", ctypes.c_uint32),
        ("supportedUsageFlags", ctypes.c_uint32),
    ]


class VkSurfaceFormatKHR(ctypes.Structure):
    _fields_ = [
        ("format", ctypes.c_uint32),
        ("colorSpace", ctypes.c_uint32),
    ]


class VkSwapchainCreateInfoKHR(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("surface", ctypes.c_uint64),
        ("minImageCount", ctypes.c_uint32),
        ("imageFormat", ctypes.c_uint32),
        ("imageColorSpace", ctypes.c_uint32),
        ("imageExtent", VkExtent2D),
        ("imageArrayLayers", ctypes.c_uint32),
        ("imageUsage", ctypes.c_uint32),
        ("imageSharingMode", ctypes.c_uint32),
        ("queueFamilyIndexCount", ctypes.c_uint32),
        ("pQueueFamilyIndices", ctypes.POINTER(ctypes.c_uint32)),
        ("preTransform", ctypes.c_uint32),
        ("compositeAlpha", ctypes.c_uint32),
        ("presentMode", ctypes.c_uint32),
        ("clipped", ctypes.c_uint32),
        ("oldSwapchain", ctypes.c_uint64),
    ]


class VkCommandPoolCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("queueFamilyIndex", ctypes.c_uint32),
    ]


class VkCommandBufferAllocateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("commandPool", ctypes.c_uint64),
        ("level", ctypes.c_uint32),
        ("commandBufferCount", ctypes.c_uint32),
    ]


class VkCommandBufferBeginInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("pInheritanceInfo", ctypes.c_void_p),
    ]


class VkFenceCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
    ]


class VkSemaphoreCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
    ]


class VkImageSubresourceRange(ctypes.Structure):
    _fields_ = [
        ("aspectMask", ctypes.c_uint32),
        ("baseMipLevel", ctypes.c_uint32),
        ("levelCount", ctypes.c_uint32),
        ("baseArrayLayer", ctypes.c_uint32),
        ("layerCount", ctypes.c_uint32),
    ]


class VkImageMemoryBarrier(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("srcAccessMask", ctypes.c_uint32),
        ("dstAccessMask", ctypes.c_uint32),
        ("oldLayout", ctypes.c_uint32),
        ("newLayout", ctypes.c_uint32),
        ("srcQueueFamilyIndex", ctypes.c_uint32),
        ("dstQueueFamilyIndex", ctypes.c_uint32),
        ("image", ctypes.c_uint64),
        ("subresourceRange", VkImageSubresourceRange),
    ]


class VkClearColorValue(ctypes.Union):
    _fields_ = [
        ("float32", ctypes.c_float * 4),
        ("int32", ctypes.c_int32 * 4),
        ("uint32", ctypes.c_uint32 * 4),
    ]


class VkSubmitInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("waitSemaphoreCount", ctypes.c_uint32),
        ("pWaitSemaphores", ctypes.POINTER(ctypes.c_uint64)),
        ("pWaitDstStageMask", ctypes.POINTER(ctypes.c_uint32)),
        ("commandBufferCount", ctypes.c_uint32),
        ("pCommandBuffers", ctypes.POINTER(ctypes.c_void_p)),
        ("signalSemaphoreCount", ctypes.c_uint32),
        ("pSignalSemaphores", ctypes.POINTER(ctypes.c_uint64)),
    ]


class VkPresentInfoKHR(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_uint32),
        ("pNext", ctypes.c_void_p),
        ("waitSemaphoreCount", ctypes.c_uint32),
        ("pWaitSemaphores", ctypes.POINTER(ctypes.c_uint64)),
        ("swapchainCount", ctypes.c_uint32),
        ("pSwapchains", ctypes.POINTER(ctypes.c_uint64)),
        ("pImageIndices", ctypes.POINTER(ctypes.c_uint32)),
        ("pResults", ctypes.POINTER(ctypes.c_int32)),
    ]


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


def _encode_ppdb_header(tag: int) -> bytes:
    return struct.pack("<4sIB3s", PPDB_MAGIC, PPDB_VERSION, tag, b"\x00\x00\x00")


def encode_host_caps_linear_only() -> bytes:
    payload = _encode_ppdb_header(TAG_HOST_CAPS) + bytes(16) + bytes(16) + struct.pack("<BB", 0, 0)
    return struct.pack("<I", len(payload)) + payload


def encode_release(generation: int, slot: int) -> bytes:
    payload = _encode_ppdb_header(TAG_RELEASE) + struct.pack("<IB", generation, slot)
    return struct.pack("<I", len(payload)) + payload


def encode_surface_reject(generation: int, *, force_linear: bool) -> bytes:
    payload = _encode_ppdb_header(TAG_SURFACE_REJECT) + struct.pack(
        "<IB", generation, 1 if force_linear else 0
    )
    return struct.pack("<I", len(payload)) + payload


class MockDmabufHost:
    """In-process Unix socket server speaking PeerParty's `PPDB` v3 DMA-BUF protocol."""

    def __init__(
        self,
        sock_path: pathlib.Path,
        *,
        reject_after_frames: tuple[int, int] | None = None,
    ) -> None:
        self.sock_path = sock_path
        # Optional (generation, frame_count_in_generation) after which to send SurfaceReject(force_linear=True).
        self.reject_after_frames = reject_after_frames
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(str(sock_path))
        self._srv.listen(4)
        self._srv.setblocking(False)

        self.hellos: list[dict[str, int]] = []
        self.surfaces: list[dict[str, int]] = []
        self.frames: list[dict[str, int | bool]] = []
        self.errors: list[str] = []
        self.rejected_generations: list[int] = []
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        self._thread.join(timeout=5.0)
        try:
            self._srv.close()
        except OSError:
            pass

    def _run(self) -> None:
        try:
            while True:
                timeout = 0.0 if self._stop.is_set() else 0.05
                rlist, _, _ = select.select([self._srv], [], [], timeout)
                if not rlist:
                    if self._stop.is_set():
                        break
                    continue
                try:
                    conn, _ = self._srv.accept()
                except OSError:
                    if self._stop.is_set():
                        break
                    continue
                with conn:
                    self._serve_conn(conn)
        except Exception as exc:
            self.errors.append(f"mock host exception: {exc}")

    def _send_all(self, conn: socket.socket, data: bytes) -> bool:
        view = memoryview(data)
        sent = 0
        deadline = time.monotonic() + 2.0
        while sent < len(data):
            try:
                n = conn.send(view[sent:])
                if n == 0:
                    return False
                sent += n
            except BlockingIOError:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    self.errors.append("mock host send timed out")
                    return False
                _, wlist, _ = select.select([], [conn], [], rem)
                if not wlist:
                    continue
            except (BrokenPipeError, ConnectionResetError):
                return False
        return True

    def _serve_conn(self, conn: socket.socket) -> None:
        conn.setblocking(False)
        buf = bytearray()
        fds: list[int] = []
        gen_frame_counts: dict[int, int] = {}
        try:
            while True:
                timeout = 0.0 if self._stop.is_set() else 0.05
                rlist, _, _ = select.select([conn], [], [], timeout)
                if not rlist:
                    if self._stop.is_set():
                        break
                    continue
                try:
                    data, ancdata, _, _ = conn.recvmsg(4096, socket.CMSG_SPACE(16 * array.array("i").itemsize))
                except BlockingIOError:
                    if self._stop.is_set():
                        break
                    continue
                except (ConnectionResetError, BrokenPipeError):
                    break
                except OSError as exc:
                    self.errors.append(f"recvmsg error: {exc}")
                    break
                if not data:
                    break
                buf.extend(data)
                for cmsg_level, cmsg_type, cmsg_data in ancdata:
                    if cmsg_level == socket.SOL_SOCKET and cmsg_type == socket.SCM_RIGHTS:
                        arr = array.array("i")
                        arr.frombytes(cmsg_data[: len(cmsg_data) - (len(cmsg_data) % arr.itemsize)])
                        fds.extend(arr)

                while len(buf) >= 4:
                    msg_len = struct.unpack_from("<I", buf, 0)[0]
                    if msg_len == 0 or msg_len > 65536:
                        self.errors.append(f"invalid PPDB frame length: {msg_len}")
                        return
                    if len(buf) < 4 + msg_len:
                        break
                    payload = bytes(buf[4 : 4 + msg_len])
                    del buf[: 4 + msg_len]
                    self._handle_payload(conn, payload, fds, gen_frame_counts)
        finally:
            for fd in fds:
                try:
                    os.close(fd)
                except OSError:
                    pass

    def _pop_fds(self, fds: list[int], count: int, label: str) -> list[int]:
        if len(fds) < count:
            self.errors.append(f"{label}: expected {count} SCM_RIGHTS fd(s), got {len(fds)}")
            got = list(fds)
            fds.clear()
            return got
        got = fds[:count]
        del fds[:count]
        return got

    def _handle_payload(
        self,
        conn: socket.socket,
        payload: bytes,
        fds: list[int],
        gen_frame_counts: dict[int, int],
    ) -> None:
        if len(payload) < 12:
            self.errors.append(f"truncated PPDB header ({len(payload)} bytes)")
            return
        magic, version, tag, pad = struct.unpack_from("<4sIB3s", payload, 0)
        if magic != PPDB_MAGIC or version != PPDB_VERSION or pad != b"\x00\x00\x00":
            self.errors.append(f"invalid PPDB header: magic={magic!r} version={version} pad={pad!r}")
            return

        if tag == TAG_HELLO:
            if len(payload) != 20:
                self.errors.append(f"unexpected Hello length: {len(payload)}")
                return
            pid, slot = struct.unpack_from("<II", payload, 12)
            self.hellos.append({"pid": pid, "slot": slot})
            self._send_all(conn, encode_host_caps_linear_only())
        elif tag == TAG_SURFACE:
            if len(payload) != 79:
                self.errors.append(f"unexpected Surface length: {len(payload)}")
                return
            gen, w, h, vk_fmt, dxgi_fmt, cs, modifier, plane_cnt, slot_cnt = struct.unpack_from(
                "<IIIIIIQBB", payload, 12
            )
            planes = []
            off = 12 + struct.calcsize("<IIIIIIQBB")
            for _ in range(4):
                p_off, p_stride = struct.unpack_from("<II", payload, off)
                planes.append((p_off, p_stride))
                off += 8
            y_flip = payload[off]
            surf_fds = self._pop_fds(fds, slot_cnt, f"Surface(gen={gen})")
            for fd in surf_fds:
                try:
                    os.close(fd)
                except OSError:
                    pass
            if gen == 0 or w == 0 or h == 0 or slot_cnt == 0 or plane_cnt == 0:
                self.errors.append(
                    f"invalid Surface fields: gen={gen} {w}x{h} slots={slot_cnt} planes={plane_cnt}"
                )
            elif any(planes[i][1] == 0 for i in range(min(plane_cnt, 4))):
                self.errors.append(f"Surface(gen={gen}) has zero plane stride: {planes}")
            self.surfaces.append(
                {
                    "generation": gen,
                    "width": w,
                    "height": h,
                    "vk_format": vk_fmt,
                    "dxgi_format": dxgi_fmt,
                    "color_space": cs,
                    "drm_modifier": modifier,
                    "plane_count": plane_cnt,
                    "slot_count": slot_cnt,
                    "y_flip": y_flip,
                    "fd_count": len(surf_fds),
                }
            )
        elif tag == TAG_FRAME:
            if len(payload) != 22:
                self.errors.append(f"unexpected Frame length: {len(payload)}")
                return
            gen, slot, has_sync_fd, seq = struct.unpack_from("<IBBI", payload, 12)
            frame_fds = self._pop_fds(fds, 1 if has_sync_fd else 0, f"Frame(gen={gen}, seq={seq})")
            for fd in frame_fds:
                try:
                    os.close(fd)
                except OSError:
                    pass
            self.frames.append(
                {
                    "generation": gen,
                    "slot": slot,
                    "has_sync_fd": bool(has_sync_fd),
                    "seq": seq,
                }
            )
            if not self._send_all(conn, encode_release(gen, slot)):
                return
            gen_frame_counts[gen] = gen_frame_counts.get(gen, 0) + 1
            if (
                self.reject_after_frames is not None
                and gen == self.reject_after_frames[0]
                and gen_frame_counts[gen] == self.reject_after_frames[1]
                and gen not in self.rejected_generations
            ):
                self.rejected_generations.append(gen)
                self._send_all(conn, encode_surface_reject(gen, force_linear=True))
        else:
            self.errors.append(f"unexpected PPDB tag from layer: {tag}")


def _parse_stage_spec(spec: str) -> tuple[int, int, int]:
    dims, frames_str = spec.split(":", 1)
    w_str, h_str = dims.split("x", 1)
    return int(w_str), int(h_str), int(frames_str)


def run_headless_vk_worker(
    stages: list[tuple[int, int, int]],
    *,
    expect_reject_after_stage: int | None,
    ready_file: pathlib.Path | None,
    go_file: pathlib.Path | None,
) -> int:
    """Headless Vulkan client exercising swapchain create, present, resize, and teardown."""
    libvk = ctypes.CDLL("libvulkan.so.1")

    gipa = libvk.vkGetInstanceProcAddr
    gipa.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    gipa.restype = ctypes.c_void_p

    gdpa = libvk.vkGetDeviceProcAddr
    gdpa.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    gdpa.restype = ctypes.c_void_p

    def load_inst(inst: ctypes.c_void_p | None, name: bytes, restype: object, argtypes: list[object]):
        addr = gipa(inst, name)
        if not addr:
            fail(f"vkGetInstanceProcAddr failed for {name.decode()}")
        return ctypes.CFUNCTYPE(restype, *argtypes)(addr)

    def load_dev(dev: ctypes.c_void_p, name: bytes, restype: object, argtypes: list[object]):
        addr = gdpa(dev, name)
        if not addr:
            fail(f"vkGetDeviceProcAddr failed for {name.decode()}")
        return ctypes.CFUNCTYPE(restype, *argtypes)(addr)

    fn_enum_inst_ext = load_inst(
        None,
        b"vkEnumerateInstanceExtensionProperties",
        ctypes.c_int32,
        [ctypes.c_char_p, ctypes.POINTER(ctypes.c_uint32), ctypes.POINTER(VkExtensionProperties)],
    )
    inst_ext_count = ctypes.c_uint32(0)
    res = fn_enum_inst_ext(None, ctypes.byref(inst_ext_count), None)
    if res != VK_SUCCESS:
        fail(f"vkEnumerateInstanceExtensionProperties(count) failed: {res}")
    inst_exts = (VkExtensionProperties * inst_ext_count.value)()
    res = fn_enum_inst_ext(None, ctypes.byref(inst_ext_count), inst_exts)
    if res != VK_SUCCESS:
        fail(f"vkEnumerateInstanceExtensionProperties failed: {res}")
    inst_ext_names = {e.extensionName.decode("utf-8", errors="replace") for e in inst_exts}
    if "VK_KHR_surface" not in inst_ext_names:
        fail("required instance extension missing: VK_KHR_surface")
    if "VK_EXT_headless_surface" in inst_ext_names:
        surface_mode = "headless"
        surf_ext_bytes = b"VK_EXT_headless_surface"
    elif "VK_KHR_xlib_surface" in inst_ext_names:
        surface_mode = "xlib"
        surf_ext_bytes = b"VK_KHR_xlib_surface"
    else:
        fail("neither VK_EXT_headless_surface nor VK_KHR_xlib_surface is available")

    fn_create_inst = load_inst(
        None,
        b"vkCreateInstance",
        ctypes.c_int32,
        [ctypes.POINTER(VkInstanceCreateInfo), ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)],
    )
    app_info = VkApplicationInfo(
        sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        pNext=None,
        pApplicationName=b"peerparty_linux_runtime_probe",
        applicationVersion=vk_make_version(1, 0, 0),
        pEngineName=b"peerparty_probe",
        engineVersion=vk_make_version(1, 0, 0),
        apiVersion=vk_make_version(1, 1, 0),
    )
    req_inst_exts = (ctypes.c_char_p * 2)(b"VK_KHR_surface", surf_ext_bytes)
    inst_ci = VkInstanceCreateInfo(
        sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        pNext=None,
        flags=0,
        pApplicationInfo=ctypes.pointer(app_info),
        enabledLayerCount=0,
        ppEnabledLayerNames=None,
        enabledExtensionCount=2,
        ppEnabledExtensionNames=req_inst_exts,
    )
    inst = ctypes.c_void_p()
    res = fn_create_inst(ctypes.byref(inst_ci), None, ctypes.byref(inst))
    if res != VK_SUCCESS or not inst.value:
        fail(f"vkCreateInstance failed: {res}")

    fn_destroy_inst = load_inst(inst, b"vkDestroyInstance", None, [ctypes.c_void_p, ctypes.c_void_p])
    fn_enum_phys = load_inst(
        inst,
        b"vkEnumeratePhysicalDevices",
        ctypes.c_int32,
        [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32), ctypes.POINTER(ctypes.c_void_p)],
    )
    fn_enum_dev_ext = load_inst(
        inst,
        b"vkEnumerateDeviceExtensionProperties",
        ctypes.c_int32,
        [
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(VkExtensionProperties),
        ],
    )
    fn_get_qf = load_inst(
        inst,
        b"vkGetPhysicalDeviceQueueFamilyProperties",
        None,
        [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32), ctypes.POINTER(VkQueueFamilyProperties)],
    )
    fn_create_headless = None
    fn_create_xlib = None
    if surface_mode == "headless":
        fn_create_headless = load_inst(
            inst,
            b"vkCreateHeadlessSurfaceEXT",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkHeadlessSurfaceCreateInfoEXT),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
    else:
        fn_create_xlib = load_inst(
            inst,
            b"vkCreateXlibSurfaceKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkXlibSurfaceCreateInfoKHR),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
    fn_destroy_surface = load_inst(
        inst, b"vkDestroySurfaceKHR", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
    )
    fn_get_surf_support = load_inst(
        inst,
        b"vkGetPhysicalDeviceSurfaceSupportKHR",
        ctypes.c_int32,
        [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint64, ctypes.POINTER(ctypes.c_uint32)],
    )
    fn_get_surf_caps = load_inst(
        inst,
        b"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        ctypes.c_int32,
        [ctypes.c_void_p, ctypes.c_uint64, ctypes.POINTER(VkSurfaceCapabilitiesKHR)],
    )
    fn_get_surf_fmts = load_inst(
        inst,
        b"vkGetPhysicalDeviceSurfaceFormatsKHR",
        ctypes.c_int32,
        [
            ctypes.c_void_p,
            ctypes.c_uint64,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(VkSurfaceFormatKHR),
        ],
    )
    fn_create_device = load_inst(
        inst,
        b"vkCreateDevice",
        ctypes.c_int32,
        [
            ctypes.c_void_p,
            ctypes.POINTER(VkDeviceCreateInfo),
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_void_p),
        ],
    )

    surface = ctypes.c_uint64(0)
    x11_lib = None
    x11_dpy = None
    x11_win = 0
    dev = ctypes.c_void_p()
    cmd_pool = ctypes.c_uint64(0)
    fence = ctypes.c_uint64(0)
    acq_sem = ctypes.c_uint64(0)
    ren_sem = ctypes.c_uint64(0)
    cur_sc = ctypes.c_uint64(0)
    fn_destroy_device = None
    fn_dev_wait_idle = None
    fn_destroy_sc = None
    fn_destroy_cmd_pool = None
    fn_destroy_fence = None
    fn_destroy_sem = None

    try:
        phys_count = ctypes.c_uint32(0)
        res = fn_enum_phys(inst, ctypes.byref(phys_count), None)
        if res != VK_SUCCESS or phys_count.value == 0:
            fail(f"vkEnumeratePhysicalDevices failed or found 0 devices (res={res})")
        phys_list = (ctypes.c_void_p * phys_count.value)()
        res = fn_enum_phys(inst, ctypes.byref(phys_count), phys_list)
        if res != VK_SUCCESS:
            fail(f"vkEnumeratePhysicalDevices(list) failed: {res}")
        phys = phys_list[0]

        dev_ext_count = ctypes.c_uint32(0)
        res = fn_enum_dev_ext(phys, None, ctypes.byref(dev_ext_count), None)
        if res != VK_SUCCESS:
            fail(f"vkEnumerateDeviceExtensionProperties(count) failed: {res}")
        dev_exts = (VkExtensionProperties * dev_ext_count.value)()
        res = fn_enum_dev_ext(phys, None, ctypes.byref(dev_ext_count), dev_exts)
        if res != VK_SUCCESS:
            fail(f"vkEnumerateDeviceExtensionProperties failed: {res}")
        dev_ext_names = {e.extensionName.decode("utf-8", errors="replace") for e in dev_exts}
        if "VK_KHR_swapchain" not in dev_ext_names:
            fail("physical device missing VK_KHR_swapchain")
        has_dmabuf = (
            "VK_KHR_external_memory_fd" in dev_ext_names
            and "VK_EXT_external_memory_dma_buf" in dev_ext_names
        )
        has_ext_fence = "VK_KHR_external_fence_fd" in dev_ext_names

        if surface_mode == "headless":
            assert fn_create_headless is not None
            surf_ci = VkHeadlessSurfaceCreateInfoEXT(
                sType=VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT,
                pNext=None,
                flags=0,
            )
            res = fn_create_headless(inst, ctypes.byref(surf_ci), None, ctypes.byref(surface))
            if res != VK_SUCCESS or not surface.value:
                fail(f"vkCreateHeadlessSurfaceEXT failed: {res}")
        else:
            assert fn_create_xlib is not None
            x11_lib = ctypes.CDLL("libX11.so.6")
            x11_lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
            x11_lib.XOpenDisplay.restype = ctypes.c_void_p
            x11_lib.XDefaultScreen.argtypes = [ctypes.c_void_p]
            x11_lib.XDefaultScreen.restype = ctypes.c_int
            x11_lib.XRootWindow.argtypes = [ctypes.c_void_p, ctypes.c_int]
            x11_lib.XRootWindow.restype = ctypes.c_ulong
            x11_lib.XCreateSimpleWindow.argtypes = [
                ctypes.c_void_p,
                ctypes.c_ulong,
                ctypes.c_int,
                ctypes.c_int,
                ctypes.c_uint,
                ctypes.c_uint,
                ctypes.c_uint,
                ctypes.c_ulong,
                ctypes.c_ulong,
            ]
            x11_lib.XCreateSimpleWindow.restype = ctypes.c_ulong
            x11_lib.XMapWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
            x11_lib.XMapWindow.restype = ctypes.c_int
            x11_lib.XResizeWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_uint, ctypes.c_uint]
            x11_lib.XResizeWindow.restype = ctypes.c_int
            x11_lib.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
            x11_lib.XSync.restype = ctypes.c_int
            x11_lib.XDestroyWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
            x11_lib.XDestroyWindow.restype = ctypes.c_int
            x11_lib.XCloseDisplay.argtypes = [ctypes.c_void_p]
            x11_lib.XCloseDisplay.restype = ctypes.c_int

            x11_dpy = x11_lib.XOpenDisplay(None)
            if not x11_dpy:
                fail(f"XOpenDisplay failed (DISPLAY={os.environ.get('DISPLAY')!r})")
            screen = x11_lib.XDefaultScreen(x11_dpy)
            root = x11_lib.XRootWindow(x11_dpy, screen)
            init_w, init_h = stages[0][0], stages[0][1]
            x11_win = x11_lib.XCreateSimpleWindow(x11_dpy, root, 0, 0, init_w, init_h, 0, 0, 0)
            if not x11_win:
                fail("XCreateSimpleWindow failed")
            x11_lib.XMapWindow(x11_dpy, x11_win)
            x11_lib.XSync(x11_dpy, 0)

            xlib_ci = VkXlibSurfaceCreateInfoKHR(
                sType=VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,
                pNext=None,
                flags=0,
                dpy=x11_dpy,
                window=x11_win,
            )
            res = fn_create_xlib(inst, ctypes.byref(xlib_ci), None, ctypes.byref(surface))
            if res != VK_SUCCESS or not surface.value:
                fail(f"vkCreateXlibSurfaceKHR failed: {res}")

        qf_count = ctypes.c_uint32(0)
        fn_get_qf(phys, ctypes.byref(qf_count), None)
        qfs = (VkQueueFamilyProperties * qf_count.value)()
        fn_get_qf(phys, ctypes.byref(qf_count), qfs)
        gfx_qf = None
        for idx in range(qf_count.value):
            if not (qfs[idx].queueFlags & VK_QUEUE_GRAPHICS_BIT):
                continue
            supported = ctypes.c_uint32(0)
            if fn_get_surf_support(phys, idx, surface, ctypes.byref(supported)) == VK_SUCCESS and supported.value:
                gfx_qf = idx
                break
        if gfx_qf is None:
            fail("no graphics+present queue family found for headless surface")

        caps = VkSurfaceCapabilitiesKHR()
        res = fn_get_surf_caps(phys, surface, ctypes.byref(caps))
        if res != VK_SUCCESS:
            fail(f"vkGetPhysicalDeviceSurfaceCapabilitiesKHR failed: {res}")
        min_images = max(2, caps.minImageCount)
        if caps.maxImageCount > 0:
            min_images = min(min_images, caps.maxImageCount)

        fmt_count = ctypes.c_uint32(0)
        res = fn_get_surf_fmts(phys, surface, ctypes.byref(fmt_count), None)
        if res != VK_SUCCESS or fmt_count.value == 0:
            fail(f"vkGetPhysicalDeviceSurfaceFormatsKHR(count) failed: {res}")
        fmts = (VkSurfaceFormatKHR * fmt_count.value)()
        res = fn_get_surf_fmts(phys, surface, ctypes.byref(fmt_count), fmts)
        if res != VK_SUCCESS:
            fail(f"vkGetPhysicalDeviceSurfaceFormatsKHR failed: {res}")
        chosen_fmt = fmts[0].format
        chosen_cs = fmts[0].colorSpace
        for f in fmts:
            if f.format in (VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_R8G8B8A8_UNORM):
                chosen_fmt = f.format
                chosen_cs = f.colorSpace
                break

        prio = ctypes.c_float(1.0)
        q_ci = VkDeviceQueueCreateInfo(
            sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            pNext=None,
            flags=0,
            queueFamilyIndex=gfx_qf,
            queueCount=1,
            pQueuePriorities=ctypes.pointer(prio),
        )
        req_dev_exts = (ctypes.c_char_p * 1)(b"VK_KHR_swapchain")
        dev_ci = VkDeviceCreateInfo(
            sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            pNext=None,
            flags=0,
            queueCreateInfoCount=1,
            pQueueCreateInfos=ctypes.pointer(q_ci),
            enabledLayerCount=0,
            ppEnabledLayerNames=None,
            enabledExtensionCount=1,
            ppEnabledExtensionNames=req_dev_exts,
            pEnabledFeatures=None,
        )
        res = fn_create_device(phys, ctypes.byref(dev_ci), None, ctypes.byref(dev))
        if res != VK_SUCCESS or not dev.value:
            fail(f"vkCreateDevice failed: {res}")

        fn_destroy_device = load_dev(dev, b"vkDestroyDevice", None, [ctypes.c_void_p, ctypes.c_void_p])
        fn_dev_wait_idle = load_dev(dev, b"vkDeviceWaitIdle", ctypes.c_int32, [ctypes.c_void_p])
        fn_get_queue = load_dev(
            dev,
            b"vkGetDeviceQueue",
            None,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.POINTER(ctypes.c_void_p)],
        )
        fn_create_sc = load_dev(
            dev,
            b"vkCreateSwapchainKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkSwapchainCreateInfoKHR),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
        fn_destroy_sc = load_dev(
            dev, b"vkDestroySwapchainKHR", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        )
        fn_get_sc_imgs = load_dev(
            dev,
            b"vkGetSwapchainImagesKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.c_uint64,
                ctypes.POINTER(ctypes.c_uint32),
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
        fn_acquire = load_dev(
            dev,
            b"vkAcquireNextImageKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.c_uint64,
                ctypes.c_uint64,
                ctypes.c_uint64,
                ctypes.c_uint64,
                ctypes.POINTER(ctypes.c_uint32),
            ],
        )
        fn_present = load_dev(
            dev, b"vkQueuePresentKHR", ctypes.c_int32, [ctypes.c_void_p, ctypes.POINTER(VkPresentInfoKHR)]
        )
        fn_create_cmd_pool = load_dev(
            dev,
            b"vkCreateCommandPool",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkCommandPoolCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
        fn_destroy_cmd_pool = load_dev(
            dev, b"vkDestroyCommandPool", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        )
        fn_alloc_cb = load_dev(
            dev,
            b"vkAllocateCommandBuffers",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkCommandBufferAllocateInfo),
                ctypes.POINTER(ctypes.c_void_p),
            ],
        )
        fn_reset_cb = load_dev(dev, b"vkResetCommandBuffer", ctypes.c_int32, [ctypes.c_void_p, ctypes.c_uint32])
        fn_begin_cb = load_dev(
            dev, b"vkBeginCommandBuffer", ctypes.c_int32, [ctypes.c_void_p, ctypes.POINTER(VkCommandBufferBeginInfo)]
        )
        fn_end_cb = load_dev(dev, b"vkEndCommandBuffer", ctypes.c_int32, [ctypes.c_void_p])
        fn_barrier = load_dev(
            dev,
            b"vkCmdPipelineBarrier",
            None,
            [
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.POINTER(VkImageMemoryBarrier),
            ],
        )
        fn_clear = load_dev(
            dev,
            b"vkCmdClearColorImage",
            None,
            [
                ctypes.c_void_p,
                ctypes.c_uint64,
                ctypes.c_uint32,
                ctypes.POINTER(VkClearColorValue),
                ctypes.c_uint32,
                ctypes.POINTER(VkImageSubresourceRange),
            ],
        )
        fn_submit = load_dev(
            dev,
            b"vkQueueSubmit",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(VkSubmitInfo), ctypes.c_uint64],
        )
        fn_create_fence = load_dev(
            dev,
            b"vkCreateFence",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkFenceCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
        fn_destroy_fence = load_dev(
            dev, b"vkDestroyFence", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        )
        fn_wait_fences = load_dev(
            dev,
            b"vkWaitForFences",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.POINTER(ctypes.c_uint64),
                ctypes.c_uint32,
                ctypes.c_uint64,
            ],
        )
        fn_reset_fences = load_dev(
            dev,
            b"vkResetFences",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(ctypes.c_uint64)],
        )
        fn_create_sem = load_dev(
            dev,
            b"vkCreateSemaphore",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkSemaphoreCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        )
        fn_destroy_sem = load_dev(
            dev, b"vkDestroySemaphore", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        )

        queue = ctypes.c_void_p()
        fn_get_queue(dev, gfx_qf, 0, ctypes.byref(queue))
        if not queue.value:
            fail("vkGetDeviceQueue returned null")

        pool_ci = VkCommandPoolCreateInfo(
            sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext=None,
            flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex=gfx_qf,
        )
        res = fn_create_cmd_pool(dev, ctypes.byref(pool_ci), None, ctypes.byref(cmd_pool))
        if res != VK_SUCCESS:
            fail(f"vkCreateCommandPool failed: {res}")

        cb_ai = VkCommandBufferAllocateInfo(
            sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext=None,
            commandPool=cmd_pool,
            level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount=1,
        )
        cmd_buf = ctypes.c_void_p()
        res = fn_alloc_cb(dev, ctypes.byref(cb_ai), ctypes.byref(cmd_buf))
        if res != VK_SUCCESS:
            fail(f"vkAllocateCommandBuffers failed: {res}")

        fence_ci = VkFenceCreateInfo(
            sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext=None,
            flags=VK_FENCE_CREATE_SIGNALED_BIT,
        )
        res = fn_create_fence(dev, ctypes.byref(fence_ci), None, ctypes.byref(fence))
        if res != VK_SUCCESS:
            fail(f"vkCreateFence failed: {res}")

        sem_ci = VkSemaphoreCreateInfo(sType=VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, pNext=None, flags=0)
        if fn_create_sem(dev, ctypes.byref(sem_ci), None, ctypes.byref(acq_sem)) != VK_SUCCESS:
            fail("vkCreateSemaphore(acquire) failed")
        if fn_create_sem(dev, ctypes.byref(sem_ci), None, ctypes.byref(ren_sem)) != VK_SUCCESS:
            fail("vkCreateSemaphore(render) failed")

        # Synchronize concurrent workers so both enter the render/resize loop together.
        if ready_file is not None:
            ready_file.write_text("ready\n", encoding="utf-8")
        if go_file is not None:
            deadline = time.monotonic() + 15.0
            while not go_file.exists():
                if time.monotonic() > deadline:
                    fail(f"timed out waiting for barrier file {go_file}")
                time.sleep(0.01)

        def create_swapchain(width: int, height: int, old_sc: int) -> tuple[int, list[int]]:
            if surface_mode == "xlib" and x11_lib is not None and x11_dpy and x11_win:
                x11_lib.XResizeWindow(x11_dpy, x11_win, width, height)
                x11_lib.XSync(x11_dpy, 0)
            stage_caps = VkSurfaceCapabilitiesKHR()
            r = fn_get_surf_caps(phys, surface, ctypes.byref(stage_caps))
            if r != VK_SUCCESS:
                fail(f"vkGetPhysicalDeviceSurfaceCapabilitiesKHR(stage) failed: {r}")
            eff_w = max(stage_caps.minImageExtent.width, min(width, stage_caps.maxImageExtent.width))
            eff_h = max(stage_caps.minImageExtent.height, min(height, stage_caps.maxImageExtent.height))
            usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT
            if stage_caps.supportedUsageFlags & VK_IMAGE_USAGE_TRANSFER_SRC_BIT:
                usage |= VK_IMAGE_USAGE_TRANSFER_SRC_BIT
            sc_ci = VkSwapchainCreateInfoKHR(
                sType=VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                pNext=None,
                flags=0,
                surface=surface.value,
                minImageCount=min_images,
                imageFormat=chosen_fmt,
                imageColorSpace=chosen_cs,
                imageExtent=VkExtent2D(width=eff_w, height=eff_h),
                imageArrayLayers=1,
                imageUsage=usage,
                imageSharingMode=VK_SHARING_MODE_EXCLUSIVE,
                queueFamilyIndexCount=0,
                pQueueFamilyIndices=None,
                preTransform=VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
                compositeAlpha=VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
                presentMode=VK_PRESENT_MODE_FIFO_KHR,
                clipped=VK_TRUE,
                oldSwapchain=old_sc,
            )
            new_sc = ctypes.c_uint64(0)
            r = fn_create_sc(dev, ctypes.byref(sc_ci), None, ctypes.byref(new_sc))
            if r != VK_SUCCESS or not new_sc.value:
                fail(f"vkCreateSwapchainKHR({width}x{height}, old={old_sc:#x}) failed: {r}")

            img_count = ctypes.c_uint32(0)
            r = fn_get_sc_imgs(dev, new_sc, ctypes.byref(img_count), None)
            if r != VK_SUCCESS or img_count.value == 0:
                fail(f"vkGetSwapchainImagesKHR(count) failed: {r}")
            imgs = (ctypes.c_uint64 * img_count.value)()
            r = fn_get_sc_imgs(dev, new_sc, ctypes.byref(img_count), imgs)
            if r != VK_SUCCESS:
                fail(f"vkGetSwapchainImagesKHR(list) failed: {r}")
            return int(new_sc.value), [int(imgs[i]) for i in range(img_count.value)]

        def present_one(sc_handle: int, imgs: list[int], stage_idx: int, frame_idx: int) -> int:
            r = fn_wait_fences(dev, 1, ctypes.byref(fence), VK_TRUE, 5_000_000_000)
            if r != VK_SUCCESS:
                fail(f"vkWaitForFences failed: {r}")
            img_idx = ctypes.c_uint32(0)
            r = fn_acquire(dev, sc_handle, 5_000_000_000, acq_sem, 0, ctypes.byref(img_idx))
            if r == VK_ERROR_OUT_OF_DATE_KHR:
                return VK_ERROR_OUT_OF_DATE_KHR
            if r not in (VK_SUCCESS, VK_SUBOPTIMAL_KHR):
                fail(f"vkAcquireNextImageKHR failed: {r}")
            if img_idx.value >= len(imgs):
                fail(f"vkAcquireNextImageKHR returned out-of-range index {img_idx.value} >= {len(imgs)}")

            r = fn_reset_fences(dev, 1, ctypes.byref(fence))
            if r != VK_SUCCESS:
                fail(f"vkResetFences failed: {r}")
            r = fn_reset_cb(cmd_buf, 0)
            if r != VK_SUCCESS:
                fail(f"vkResetCommandBuffer failed: {r}")
            begin_info = VkCommandBufferBeginInfo(
                sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                pNext=None,
                flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
                pInheritanceInfo=None,
            )
            r = fn_begin_cb(cmd_buf, ctypes.byref(begin_info))
            if r != VK_SUCCESS:
                fail(f"vkBeginCommandBuffer failed: {r}")

            subrange = VkImageSubresourceRange(
                aspectMask=VK_IMAGE_ASPECT_COLOR_BIT,
                baseMipLevel=0,
                levelCount=1,
                baseArrayLayer=0,
                layerCount=1,
            )
            to_dst = VkImageMemoryBarrier(
                sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                pNext=None,
                srcAccessMask=0,
                dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
                oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,
                newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
                dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
                image=imgs[img_idx.value],
                subresourceRange=subrange,
            )
            fn_barrier(
                cmd_buf,
                VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                VK_PIPELINE_STAGE_TRANSFER_BIT,
                0,
                0,
                None,
                0,
                None,
                1,
                ctypes.byref(to_dst),
            )
            clear_val = VkClearColorValue()
            clear_val.float32[0] = ((stage_idx + 1) * 0.25) % 1.0
            clear_val.float32[1] = ((frame_idx + 1) * 0.15) % 1.0
            clear_val.float32[2] = 0.5
            clear_val.float32[3] = 1.0
            fn_clear(cmd_buf, imgs[img_idx.value], VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, ctypes.byref(clear_val), 1, ctypes.byref(subrange))

            to_present = VkImageMemoryBarrier(
                sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                pNext=None,
                srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
                dstAccessMask=0,
                oldLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                newLayout=VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
                dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
                image=imgs[img_idx.value],
                subresourceRange=subrange,
            )
            fn_barrier(
                cmd_buf,
                VK_PIPELINE_STAGE_TRANSFER_BIT,
                VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
                0,
                0,
                None,
                0,
                None,
                1,
                ctypes.byref(to_present),
            )
            r = fn_end_cb(cmd_buf)
            if r != VK_SUCCESS:
                fail(f"vkEndCommandBuffer failed: {r}")

            wait_stage = ctypes.c_uint32(VK_PIPELINE_STAGE_TRANSFER_BIT)
            submit_info = VkSubmitInfo(
                sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,
                pNext=None,
                waitSemaphoreCount=1,
                pWaitSemaphores=ctypes.pointer(acq_sem),
                pWaitDstStageMask=ctypes.pointer(wait_stage),
                commandBufferCount=1,
                pCommandBuffers=ctypes.pointer(cmd_buf),
                signalSemaphoreCount=1,
                pSignalSemaphores=ctypes.pointer(ren_sem),
            )
            r = fn_submit(queue, 1, ctypes.byref(submit_info), fence)
            if r != VK_SUCCESS:
                fail(f"vkQueueSubmit failed: {r}")

            sc_arr = ctypes.c_uint64(sc_handle)
            present_res = ctypes.c_int32(0)
            present_info = VkPresentInfoKHR(
                sType=VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                pNext=None,
                waitSemaphoreCount=1,
                pWaitSemaphores=ctypes.pointer(ren_sem),
                swapchainCount=1,
                pSwapchains=ctypes.pointer(sc_arr),
                pImageIndices=ctypes.pointer(img_idx),
                pResults=ctypes.pointer(present_res),
            )
            r = fn_present(queue, ctypes.byref(present_info))
            if r == VK_ERROR_OUT_OF_DATE_KHR or present_res.value == VK_ERROR_OUT_OF_DATE_KHR:
                return VK_ERROR_OUT_OF_DATE_KHR
            if r not in (VK_SUCCESS, VK_SUBOPTIMAL_KHR):
                fail(f"vkQueuePresentKHR failed: {r} (pResults={present_res.value})")
            return VK_SUCCESS

        stage_reports: list[dict[str, object]] = []
        observed_out_of_date = False

        for stage_idx, (width, height, frame_count) in enumerate(stages):
            if cur_sc.value:
                fn_dev_wait_idle(dev)
            old_sc = int(cur_sc.value)
            new_sc, imgs = create_swapchain(width, height, old_sc)
            cur_sc = ctypes.c_uint64(new_sc)
            if old_sc:
                fn_destroy_sc(dev, old_sc, None)

            is_virtual = new_sc >= VIRTUAL_SWAPCHAIN_HANDLE_BASE
            presented = 0
            for f_idx in range(frame_count):
                pr = present_one(new_sc, imgs, stage_idx, f_idx)
                if pr == VK_ERROR_OUT_OF_DATE_KHR:
                    fail(
                        f"unexpected VK_ERROR_OUT_OF_DATE_KHR during stage {stage_idx} frame {f_idx}"
                    )
                presented += 1

            # If the host is configured to send SurfaceReject after this stage on a virtual
            # swapchain, probe that the layer surfaces VK_ERROR_OUT_OF_DATE_KHR cleanly.
            if (
                expect_reject_after_stage is not None
                and stage_idx == expect_reject_after_stage
                and is_virtual
            ):
                deadline = time.monotonic() + 3.0
                while time.monotonic() < deadline:
                    pr = present_one(new_sc, imgs, stage_idx, presented)
                    if pr == VK_ERROR_OUT_OF_DATE_KHR:
                        observed_out_of_date = True
                        break
                    presented += 1
                    time.sleep(0.01)
                if not observed_out_of_date:
                    fail(f"virtual swapchain did not return VK_ERROR_OUT_OF_DATE_KHR after SurfaceReject")

            stage_reports.append(
                {
                    "stage": stage_idx,
                    "width": width,
                    "height": height,
                    "image_count": len(imgs),
                    "presented": presented,
                    "virtual_swapchain": is_virtual,
                }
            )

        fn_dev_wait_idle(dev)
        report = {
            "has_dmabuf": has_dmabuf,
            "has_ext_fence": has_ext_fence,
            "observed_out_of_date": observed_out_of_date,
            "stages": stage_reports,
        }
        print("WORKER_REPORT:" + json.dumps(report))
        return 0
    finally:
        if dev.value and fn_dev_wait_idle is not None:
            fn_dev_wait_idle(dev)
        if cur_sc.value and fn_destroy_sc is not None:
            fn_destroy_sc(dev, cur_sc, None)
        if ren_sem.value and fn_destroy_sem is not None:
            fn_destroy_sem(dev, ren_sem, None)
        if acq_sem.value and fn_destroy_sem is not None:
            fn_destroy_sem(dev, acq_sem, None)
        if fence.value and fn_destroy_fence is not None:
            fn_destroy_fence(dev, fence, None)
        if cmd_pool.value and fn_destroy_cmd_pool is not None:
            fn_destroy_cmd_pool(dev, cmd_pool, None)
        if dev.value and fn_destroy_device is not None:
            fn_destroy_device(dev, None)
        if surface.value:
            fn_destroy_surface(inst, surface, None)
        if x11_lib is not None and x11_dpy:
            if x11_win:
                x11_lib.XDestroyWindow(x11_dpy, x11_win)
            x11_lib.XCloseDisplay(x11_dpy)
        if inst.value:
            fn_destroy_inst(inst, None)


def _extract_worker_report(res: subprocess.CompletedProcess[str], label: str) -> dict[str, object]:
    if res.returncode != 0:
        fail(
            f"{label} exited {res.returncode}\n"
            f"stdout:\n{res.stdout[-1500:]}\nstderr:\n{res.stderr[-1500:]}"
        )
    for line in reversed(res.stdout.splitlines()):
        if line.startswith("WORKER_REPORT:"):
            return json.loads(line[len("WORKER_REPORT:") :])
    fail(f"{label} did not emit WORKER_REPORT:\nstdout:\n{res.stdout[-1500:]}\nstderr:\n{res.stderr[-1500:]}")
    raise AssertionError("unreachable")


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
            str(pathlib.Path(__file__).resolve()),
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
                str(pathlib.Path(__file__).resolve()),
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
    for (slot, stages), res, host in zip(copy_configs, results, hosts):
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
        fail(f"inconsistent DMA-BUF support across 2 concurrent copies ({dmabuf_copies}/{len(copy_configs)})")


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


def main() -> int:
    parser = argparse.ArgumentParser(description="Headless Linux runtime and Vulkan layer smoke probes")
    parser.add_argument("--peerparty", type=pathlib.Path, help="Path to Linux peerparty binary")
    parser.add_argument("--vk-layer", type=pathlib.Path, help="Path to libpeerparty_vk_layer.so")
    parser.add_argument("--_vk-worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--stages", type=str, help=argparse.SUPPRESS)
    parser.add_argument("--expect-reject-after-stage", type=int, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--ready-file", type=pathlib.Path, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--go-file", type=pathlib.Path, default=None, help=argparse.SUPPRESS)
    args = parser.parse_args()

    if args._vk_worker:
        if not args.stages:
            parser.error("--stages is required with --_vk-worker")
        stages = [_parse_stage_spec(part) for part in args.stages.split(",") if part]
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
        probe_launcher_cli(args.peerparty)
    if args.vk_layer:
        probe_vk_layer(args.vk_layer)
    elapsed = time.monotonic() - t0
    print(f"All Linux headless runtime probes passed in {elapsed:.1f}s.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
