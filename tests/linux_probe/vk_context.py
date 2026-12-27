"""Vulkan instance, surface, and device procedure loading helpers for probes."""

from __future__ import annotations

import ctypes
import os
from typing import Any

from linux_probe.common import fail
from linux_probe.vk_abi import (
    VK_STRUCTURE_TYPE_APPLICATION_INFO,
    VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
    VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,
    VK_SUCCESS,
    VkApplicationInfo,
    VkCommandBufferAllocateInfo,
    VkCommandBufferBeginInfo,
    VkCommandPoolCreateInfo,
    VkDeviceCreateInfo,
    VkExtensionProperties,
    VkFenceCreateInfo,
    VkHeadlessSurfaceCreateInfoEXT,
    VkImageMemoryBarrier,
    VkInstanceCreateInfo,
    VkPresentInfoKHR,
    VkQueueFamilyProperties,
    VkSemaphoreCreateInfo,
    VkSubmitInfo,
    VkSurfaceCapabilitiesKHR,
    VkSurfaceFormatKHR,
    VkSwapchainCreateInfoKHR,
    VkXlibSurfaceCreateInfoKHR,
    VkClearColorValue,
    VkImageSubresourceRange,
    vk_make_version,
)


def make_proc_loader(getter: Any, label: str) -> Any:
    def load(handle: ctypes.c_void_p | None, name: bytes, restype: object, argtypes: list[object]):
        addr = getter(handle, name)
        if not addr:
            fail(f"{label} failed for {name.decode()}")
        return ctypes.CFUNCTYPE(restype, *argtypes)(addr)

    return load


def create_instance(load_inst: Any) -> tuple[ctypes.c_void_p, str]:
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
    return inst, surface_mode


def load_instance_procs(load_inst: Any, inst: ctypes.c_void_p, surface_mode: str) -> dict[str, Any]:
    procs: dict[str, Any] = {
        "destroy_inst": load_inst(
            inst, b"vkDestroyInstance", None, [ctypes.c_void_p, ctypes.c_void_p]
        ),
        "enum_phys": load_inst(
            inst,
            b"vkEnumeratePhysicalDevices",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32), ctypes.POINTER(ctypes.c_void_p)],
        ),
        "enum_dev_ext": load_inst(
            inst,
            b"vkEnumerateDeviceExtensionProperties",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.c_char_p,
                ctypes.POINTER(ctypes.c_uint32),
                ctypes.POINTER(VkExtensionProperties),
            ],
        ),
        "get_qf": load_inst(
            inst,
            b"vkGetPhysicalDeviceQueueFamilyProperties",
            None,
            [
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint32),
                ctypes.POINTER(VkQueueFamilyProperties),
            ],
        ),
        "destroy_surface": load_inst(
            inst, b"vkDestroySurfaceKHR", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        ),
        "get_surf_support": load_inst(
            inst,
            b"vkGetPhysicalDeviceSurfaceSupportKHR",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint64, ctypes.POINTER(ctypes.c_uint32)],
        ),
        "get_surf_caps": load_inst(
            inst,
            b"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.c_uint64, ctypes.POINTER(VkSurfaceCapabilitiesKHR)],
        ),
        "get_surf_fmts": load_inst(
            inst,
            b"vkGetPhysicalDeviceSurfaceFormatsKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.c_uint64,
                ctypes.POINTER(ctypes.c_uint32),
                ctypes.POINTER(VkSurfaceFormatKHR),
            ],
        ),
        "create_device": load_inst(
            inst,
            b"vkCreateDevice",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkDeviceCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_void_p),
            ],
        ),
    }
    if surface_mode == "headless":
        procs["create_headless"] = load_inst(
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
        procs["create_xlib"] = load_inst(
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
    return procs


def create_xlib_surface(
    inst: ctypes.c_void_p,
    fn_create_xlib: Any,
    init_w: int,
    init_h: int,
) -> tuple[ctypes.c_uint64, Any, Any, int]:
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
    x11_win = x11_lib.XCreateSimpleWindow(x11_dpy, root, 0, 0, init_w, init_h, 0, 0, 0)
    if not x11_win:
        fail("XCreateSimpleWindow failed")
    x11_lib.XMapWindow(x11_dpy, x11_win)
    x11_lib.XSync(x11_dpy, 0)

    surface = ctypes.c_uint64(0)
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
    return surface, x11_lib, x11_dpy, x11_win


def load_device_procs(load_dev: Any, dev: ctypes.c_void_p) -> dict[str, Any]:
    return {
        "destroy_device": load_dev(
            dev, b"vkDestroyDevice", None, [ctypes.c_void_p, ctypes.c_void_p]
        ),
        "dev_wait_idle": load_dev(dev, b"vkDeviceWaitIdle", ctypes.c_int32, [ctypes.c_void_p]),
        "get_queue": load_dev(
            dev,
            b"vkGetDeviceQueue",
            None,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.POINTER(ctypes.c_void_p)],
        ),
        "create_sc": load_dev(
            dev,
            b"vkCreateSwapchainKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkSwapchainCreateInfoKHR),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        ),
        "destroy_sc": load_dev(
            dev, b"vkDestroySwapchainKHR", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        ),
        "get_sc_imgs": load_dev(
            dev,
            b"vkGetSwapchainImagesKHR",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.c_uint64,
                ctypes.POINTER(ctypes.c_uint32),
                ctypes.POINTER(ctypes.c_uint64),
            ],
        ),
        "acquire": load_dev(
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
        ),
        "present": load_dev(
            dev,
            b"vkQueuePresentKHR",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.POINTER(VkPresentInfoKHR)],
        ),
        "create_cmd_pool": load_dev(
            dev,
            b"vkCreateCommandPool",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkCommandPoolCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        ),
        "destroy_cmd_pool": load_dev(
            dev, b"vkDestroyCommandPool", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        ),
        "alloc_cb": load_dev(
            dev,
            b"vkAllocateCommandBuffers",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkCommandBufferAllocateInfo),
                ctypes.POINTER(ctypes.c_void_p),
            ],
        ),
        "reset_cb": load_dev(
            dev, b"vkResetCommandBuffer", ctypes.c_int32, [ctypes.c_void_p, ctypes.c_uint32]
        ),
        "begin_cb": load_dev(
            dev,
            b"vkBeginCommandBuffer",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.POINTER(VkCommandBufferBeginInfo)],
        ),
        "end_cb": load_dev(dev, b"vkEndCommandBuffer", ctypes.c_int32, [ctypes.c_void_p]),
        "barrier": load_dev(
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
        ),
        "clear": load_dev(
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
        ),
        "submit": load_dev(
            dev,
            b"vkQueueSubmit",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(VkSubmitInfo), ctypes.c_uint64],
        ),
        "create_fence": load_dev(
            dev,
            b"vkCreateFence",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkFenceCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        ),
        "destroy_fence": load_dev(
            dev, b"vkDestroyFence", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        ),
        "wait_fences": load_dev(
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
        ),
        "reset_fences": load_dev(
            dev,
            b"vkResetFences",
            ctypes.c_int32,
            [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(ctypes.c_uint64)],
        ),
        "create_sem": load_dev(
            dev,
            b"vkCreateSemaphore",
            ctypes.c_int32,
            [
                ctypes.c_void_p,
                ctypes.POINTER(VkSemaphoreCreateInfo),
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_uint64),
            ],
        ),
        "destroy_sem": load_dev(
            dev, b"vkDestroySemaphore", None, [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p]
        ),
    }
