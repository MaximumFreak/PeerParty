"""Headless Vulkan client worker for swapchain create, present, resize, and teardown."""

from __future__ import annotations

import ctypes
import json
import pathlib
import time
from typing import Any

from linux_probe.common import fail
from linux_probe.dmabuf_host import VIRTUAL_SWAPCHAIN_HANDLE_BASE
from linux_probe.vk_abi import (
    VK_ACCESS_TRANSFER_WRITE_BIT,
    VK_COMMAND_BUFFER_LEVEL_PRIMARY,
    VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
    VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
    VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
    VK_ERROR_OUT_OF_DATE_KHR,
    VK_FENCE_CREATE_SIGNALED_BIT,
    VK_FORMAT_B8G8R8A8_UNORM,
    VK_FORMAT_R8G8B8A8_UNORM,
    VK_IMAGE_ASPECT_COLOR_BIT,
    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
    VK_IMAGE_LAYOUT_UNDEFINED,
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
    VK_IMAGE_USAGE_TRANSFER_DST_BIT,
    VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
    VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_TRANSFER_BIT,
    VK_PRESENT_MODE_FIFO_KHR,
    VK_QUEUE_FAMILY_IGNORED,
    VK_QUEUE_GRAPHICS_BIT,
    VK_SHARING_MODE_EXCLUSIVE,
    VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
    VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
    VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
    VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
    VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
    VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
    VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT,
    VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
    VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
    VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
    VK_STRUCTURE_TYPE_SUBMIT_INFO,
    VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
    VK_SUBOPTIMAL_KHR,
    VK_SUCCESS,
    VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
    VK_TRUE,
    VkClearColorValue,
    VkCommandBufferAllocateInfo,
    VkCommandBufferBeginInfo,
    VkCommandPoolCreateInfo,
    VkDeviceCreateInfo,
    VkDeviceQueueCreateInfo,
    VkExtensionProperties,
    VkExtent2D,
    VkFenceCreateInfo,
    VkHeadlessSurfaceCreateInfoEXT,
    VkImageMemoryBarrier,
    VkImageSubresourceRange,
    VkPresentInfoKHR,
    VkQueueFamilyProperties,
    VkSemaphoreCreateInfo,
    VkSubmitInfo,
    VkSurfaceCapabilitiesKHR,
    VkSurfaceFormatKHR,
    VkSwapchainCreateInfoKHR,
)
from linux_probe.vk_context import (
    create_instance,
    create_xlib_surface,
    load_device_procs,
    load_instance_procs,
    make_proc_loader,
)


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

    load_inst = make_proc_loader(gipa, "vkGetInstanceProcAddr")
    load_dev = make_proc_loader(gdpa, "vkGetDeviceProcAddr")

    inst, surface_mode = create_instance(load_inst)
    ip = load_instance_procs(load_inst, inst, surface_mode)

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
    d: dict[str, Any] = {}

    try:
        phys_count = ctypes.c_uint32(0)
        res = ip["enum_phys"](inst, ctypes.byref(phys_count), None)
        if res != VK_SUCCESS or phys_count.value == 0:
            fail(f"vkEnumeratePhysicalDevices failed or found 0 devices (res={res})")
        phys_list = (ctypes.c_void_p * phys_count.value)()
        res = ip["enum_phys"](inst, ctypes.byref(phys_count), phys_list)
        if res != VK_SUCCESS:
            fail(f"vkEnumeratePhysicalDevices(list) failed: {res}")
        phys = phys_list[0]

        dev_ext_count = ctypes.c_uint32(0)
        res = ip["enum_dev_ext"](phys, None, ctypes.byref(dev_ext_count), None)
        if res != VK_SUCCESS:
            fail(f"vkEnumerateDeviceExtensionProperties(count) failed: {res}")
        dev_exts = (VkExtensionProperties * dev_ext_count.value)()
        res = ip["enum_dev_ext"](phys, None, ctypes.byref(dev_ext_count), dev_exts)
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
            surf_ci = VkHeadlessSurfaceCreateInfoEXT(
                sType=VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT,
                pNext=None,
                flags=0,
            )
            res = ip["create_headless"](inst, ctypes.byref(surf_ci), None, ctypes.byref(surface))
            if res != VK_SUCCESS or not surface.value:
                fail(f"vkCreateHeadlessSurfaceEXT failed: {res}")
        else:
            surface, x11_lib, x11_dpy, x11_win = create_xlib_surface(
                inst, ip["create_xlib"], stages[0][0], stages[0][1]
            )

        qf_count = ctypes.c_uint32(0)
        ip["get_qf"](phys, ctypes.byref(qf_count), None)
        qfs = (VkQueueFamilyProperties * qf_count.value)()
        ip["get_qf"](phys, ctypes.byref(qf_count), qfs)
        gfx_qf = None
        for idx in range(qf_count.value):
            if not (qfs[idx].queueFlags & VK_QUEUE_GRAPHICS_BIT):
                continue
            supported = ctypes.c_uint32(0)
            if (
                ip["get_surf_support"](phys, idx, surface, ctypes.byref(supported)) == VK_SUCCESS
                and supported.value
            ):
                gfx_qf = idx
                break
        if gfx_qf is None:
            fail("no graphics+present queue family found for headless surface")

        caps = VkSurfaceCapabilitiesKHR()
        res = ip["get_surf_caps"](phys, surface, ctypes.byref(caps))
        if res != VK_SUCCESS:
            fail(f"vkGetPhysicalDeviceSurfaceCapabilitiesKHR failed: {res}")
        min_images = max(2, caps.minImageCount)
        if caps.maxImageCount > 0:
            min_images = min(min_images, caps.maxImageCount)

        fmt_count = ctypes.c_uint32(0)
        res = ip["get_surf_fmts"](phys, surface, ctypes.byref(fmt_count), None)
        if res != VK_SUCCESS or fmt_count.value == 0:
            fail(f"vkGetPhysicalDeviceSurfaceFormatsKHR(count) failed: {res}")
        fmts = (VkSurfaceFormatKHR * fmt_count.value)()
        res = ip["get_surf_fmts"](phys, surface, ctypes.byref(fmt_count), fmts)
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
        res = ip["create_device"](phys, ctypes.byref(dev_ci), None, ctypes.byref(dev))
        if res != VK_SUCCESS or not dev.value:
            fail(f"vkCreateDevice failed: {res}")

        d = load_device_procs(load_dev, dev)

        queue = ctypes.c_void_p()
        d["get_queue"](dev, gfx_qf, 0, ctypes.byref(queue))
        if not queue.value:
            fail("vkGetDeviceQueue returned null")

        pool_ci = VkCommandPoolCreateInfo(
            sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext=None,
            flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex=gfx_qf,
        )
        if (
            d["create_cmd_pool"](dev, ctypes.byref(pool_ci), None, ctypes.byref(cmd_pool))
            != VK_SUCCESS
        ):
            fail("vkCreateCommandPool failed")

        cb_ai = VkCommandBufferAllocateInfo(
            sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext=None,
            commandPool=cmd_pool,
            level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount=1,
        )
        cmd_buf = ctypes.c_void_p()
        if d["alloc_cb"](dev, ctypes.byref(cb_ai), ctypes.byref(cmd_buf)) != VK_SUCCESS:
            fail("vkAllocateCommandBuffers failed")

        fence_ci = VkFenceCreateInfo(
            sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext=None,
            flags=VK_FENCE_CREATE_SIGNALED_BIT,
        )
        if d["create_fence"](dev, ctypes.byref(fence_ci), None, ctypes.byref(fence)) != VK_SUCCESS:
            fail("vkCreateFence failed")

        sem_ci = VkSemaphoreCreateInfo(
            sType=VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, pNext=None, flags=0
        )
        if d["create_sem"](dev, ctypes.byref(sem_ci), None, ctypes.byref(acq_sem)) != VK_SUCCESS:
            fail("vkCreateSemaphore(acquire) failed")
        if d["create_sem"](dev, ctypes.byref(sem_ci), None, ctypes.byref(ren_sem)) != VK_SUCCESS:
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
            r = ip["get_surf_caps"](phys, surface, ctypes.byref(stage_caps))
            if r != VK_SUCCESS:
                fail(f"vkGetPhysicalDeviceSurfaceCapabilitiesKHR(stage) failed: {r}")
            eff_w = max(
                stage_caps.minImageExtent.width, min(width, stage_caps.maxImageExtent.width)
            )
            eff_h = max(
                stage_caps.minImageExtent.height, min(height, stage_caps.maxImageExtent.height)
            )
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
            r = d["create_sc"](dev, ctypes.byref(sc_ci), None, ctypes.byref(new_sc))
            if r != VK_SUCCESS or not new_sc.value:
                fail(f"vkCreateSwapchainKHR({width}x{height}, old={old_sc:#x}) failed: {r}")

            img_count = ctypes.c_uint32(0)
            r = d["get_sc_imgs"](dev, new_sc, ctypes.byref(img_count), None)
            if r != VK_SUCCESS or img_count.value == 0:
                fail(f"vkGetSwapchainImagesKHR(count) failed: {r}")
            imgs = (ctypes.c_uint64 * img_count.value)()
            r = d["get_sc_imgs"](dev, new_sc, ctypes.byref(img_count), imgs)
            if r != VK_SUCCESS:
                fail(f"vkGetSwapchainImagesKHR(list) failed: {r}")
            return int(new_sc.value), [int(imgs[i]) for i in range(img_count.value)]

        def present_one(sc_handle: int, imgs: list[int], stage_idx: int, frame_idx: int) -> int:
            if d["wait_fences"](dev, 1, ctypes.byref(fence), VK_TRUE, 5_000_000_000) != VK_SUCCESS:
                fail("vkWaitForFences failed")
            img_idx = ctypes.c_uint32(0)
            r = d["acquire"](dev, sc_handle, 5_000_000_000, acq_sem, 0, ctypes.byref(img_idx))
            if r == VK_ERROR_OUT_OF_DATE_KHR:
                return VK_ERROR_OUT_OF_DATE_KHR
            if r not in (VK_SUCCESS, VK_SUBOPTIMAL_KHR):
                fail(f"vkAcquireNextImageKHR failed: {r}")
            if img_idx.value >= len(imgs):
                fail(
                    f"vkAcquireNextImageKHR returned out-of-range index {img_idx.value} >= {len(imgs)}"
                )

            if d["reset_fences"](dev, 1, ctypes.byref(fence)) != VK_SUCCESS:
                fail("vkResetFences failed")
            if d["reset_cb"](cmd_buf, 0) != VK_SUCCESS:
                fail("vkResetCommandBuffer failed")
            begin_info = VkCommandBufferBeginInfo(
                sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                pNext=None,
                flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
                pInheritanceInfo=None,
            )
            if d["begin_cb"](cmd_buf, ctypes.byref(begin_info)) != VK_SUCCESS:
                fail("vkBeginCommandBuffer failed")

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
            d["barrier"](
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
            d["clear"](
                cmd_buf,
                imgs[img_idx.value],
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                ctypes.byref(clear_val),
                1,
                ctypes.byref(subrange),
            )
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
            d["barrier"](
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
            if d["end_cb"](cmd_buf) != VK_SUCCESS:
                fail("vkEndCommandBuffer failed")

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
            if d["submit"](queue, 1, ctypes.byref(submit_info), fence) != VK_SUCCESS:
                fail("vkQueueSubmit failed")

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
            r = d["present"](queue, ctypes.byref(present_info))
            if r == VK_ERROR_OUT_OF_DATE_KHR or present_res.value == VK_ERROR_OUT_OF_DATE_KHR:
                return VK_ERROR_OUT_OF_DATE_KHR
            if r not in (VK_SUCCESS, VK_SUBOPTIMAL_KHR):
                fail(f"vkQueuePresentKHR failed: {r} (pResults={present_res.value})")
            return VK_SUCCESS

        stage_reports: list[dict[str, object]] = []
        observed_out_of_date = False

        for stage_idx, (width, height, frame_count) in enumerate(stages):
            if cur_sc.value:
                d["dev_wait_idle"](dev)
            old_sc = int(cur_sc.value)
            new_sc, imgs = create_swapchain(width, height, old_sc)
            cur_sc = ctypes.c_uint64(new_sc)
            if old_sc:
                d["destroy_sc"](dev, old_sc, None)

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
                    fail(
                        "virtual swapchain did not return VK_ERROR_OUT_OF_DATE_KHR after SurfaceReject"
                    )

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

        d["dev_wait_idle"](dev)
        report = {
            "has_dmabuf": has_dmabuf,
            "has_ext_fence": has_ext_fence,
            "observed_out_of_date": observed_out_of_date,
            "stages": stage_reports,
        }
        print("WORKER_REPORT:" + json.dumps(report))
        return 0
    finally:
        if dev.value and "dev_wait_idle" in d:
            d["dev_wait_idle"](dev)
        if cur_sc.value and "destroy_sc" in d:
            d["destroy_sc"](dev, cur_sc, None)
        if ren_sem.value and "destroy_sem" in d:
            d["destroy_sem"](dev, ren_sem, None)
        if acq_sem.value and "destroy_sem" in d:
            d["destroy_sem"](dev, acq_sem, None)
        if fence.value and "destroy_fence" in d:
            d["destroy_fence"](dev, fence, None)
        if cmd_pool.value and "destroy_cmd_pool" in d:
            d["destroy_cmd_pool"](dev, cmd_pool, None)
        if dev.value and "destroy_device" in d:
            d["destroy_device"](dev, None)
        if surface.value:
            ip["destroy_surface"](inst, surface, None)
        if x11_lib is not None and x11_dpy:
            if x11_win:
                x11_lib.XDestroyWindow(x11_dpy, x11_win)
            x11_lib.XCloseDisplay(x11_dpy)
        if inst.value:
            ip["destroy_inst"](inst, None)
