"""Headless Windows WARP D3D12/DXGI GPU capture probe for CI and local testing:
run as `run_pair.ps1 warp_d3d12_capture_test.py -Roles A -Direct` (PPTEST_PEERPARTY = the
peerparty.exe to test). Needs no hardware GPU and no SDK DLLs.

Role A is the driver, run without PeerParty: it runs two short two-player split-screen
sessions with `PEERPARTY_SESSION_HIDDEN=1` (so nothing covers the screen):
  1. Default mode (zero-copy virtual DXGI swapchain): verifies hook injection,
     `D3D12CreateDevice` on `IDXGIFactory4::EnumWarpAdapter`, `CreateSwapChainForHwnd`
     virtual DXGI swapchain creation (d3d12), 320x240 frame presentation, `ResizeBuffers`
     to 480x360, post-resize presentation, shared-ring surface reporting to the session
     compositor, and clean window/COM/session teardown.
  2. Real DXGI swapchain copy-capture mode (`PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN=0`):
     verifies hooked `IDXGISwapChain::Present` and `ResizeBuffers`, `D3d12Capture`
     shared-ring texture creation and reporting at 320x240 and 480x360, and clean
     teardown.
"""
import atexit
import ctypes
import glob
import json
import os
import shutil
import subprocess
import sys
import time
import traceback

DIR = os.environ["PPTEST_DIR"]
ROLE = sys.argv[1]
HERE = os.path.abspath(__file__)
NO_WINDOW = 0x08000000

D3D_FEATURE_LEVEL_11_0 = 0xB000
DXGI_FORMAT_B8G8R8A8_UNORM = 87
DXGI_FORMAT_B8G8R8A8_TYPELESS = 90
DXGI_USAGE_RENDER_TARGET_OUTPUT = 0x20
DXGI_SWAP_EFFECT_FLIP_DISCARD = 4

D3D12_COMMAND_LIST_TYPE_DIRECT = 0
D3D12_DESCRIPTOR_HEAP_TYPE_RTV = 2
D3D12_RESOURCE_STATE_PRESENT = 0
D3D12_RESOURCE_STATE_RENDER_TARGET = 4
D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES = 0xFFFFFFFF

BUFFER_COUNT = 2
INIT_W, INIT_H = 320, 240
RESIZE_W, RESIZE_H = 480, 360
FRAMES_PER_PHASE = 15


def interpreter():
    """pythonw beside python: no console window of its own on screen."""
    w = os.path.join(os.path.dirname(sys.executable), "pythonw.exe")
    return w if os.path.exists(w) else sys.executable


class GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]


IID_IDXGIFACTORY4 = GUID(
    0x1BC6EA02,
    0xEF36,
    0x464F,
    (ctypes.c_ubyte * 8)(0xBF, 0x0C, 0x21, 0xCA, 0x39, 0xE5, 0x16, 0x8A),
)
IID_IDXGIADAPTER = GUID(
    0x2411E7E1,
    0x12AC,
    0x4CCF,
    (ctypes.c_ubyte * 8)(0xBD, 0x14, 0x97, 0x98, 0xE8, 0x53, 0x4D, 0xC0),
)
IID_IDXGISWAPCHAIN3 = GUID(
    0x94D99BDB,
    0xF1F8,
    0x4AB0,
    (ctypes.c_ubyte * 8)(0xB2, 0x36, 0x7D, 0xA0, 0x17, 0x0E, 0xDA, 0xB1),
)
IID_ID3D12DEVICE = GUID(
    0x189819F1,
    0x1DB6,
    0x4B57,
    (ctypes.c_ubyte * 8)(0xBE, 0x54, 0x18, 0x21, 0x33, 0x9B, 0x85, 0xF7),
)
IID_ID3D12COMMANDQUEUE = GUID(
    0x0EC870A6,
    0x5D7E,
    0x4C22,
    (ctypes.c_ubyte * 8)(0x8C, 0xFC, 0x5B, 0xAA, 0xE0, 0x76, 0x16, 0xED),
)
IID_ID3D12DESCRIPTORHEAP = GUID(
    0x8EFB471D,
    0x616C,
    0x4F49,
    (ctypes.c_ubyte * 8)(0x90, 0xF7, 0x12, 0x7B, 0xB7, 0x63, 0xFA, 0x51),
)
IID_ID3D12COMMANDALLOCATOR = GUID(
    0x6102DEE4,
    0xAF59,
    0x4B09,
    (ctypes.c_ubyte * 8)(0xB9, 0x99, 0xB4, 0x4D, 0x73, 0xF0, 0x9B, 0x24),
)
IID_ID3D12GRAPHICSCOMMANDLIST = GUID(
    0x5B160D0F,
    0xAC1B,
    0x4185,
    (ctypes.c_ubyte * 8)(0x8B, 0xA8, 0xB3, 0xAE, 0x42, 0xA5, 0xA4, 0x55),
)
IID_ID3D12RESOURCE = GUID(
    0x696442BE,
    0xA72E,
    0x4059,
    (ctypes.c_ubyte * 8)(0xBC, 0x79, 0x5B, 0x5C, 0x98, 0x04, 0x0F, 0xAD),
)
IID_ID3D12FENCE = GUID(
    0x0A753DCF,
    0xC4D8,
    0x4B91,
    (ctypes.c_ubyte * 8)(0xAD, 0xF6, 0xBE, 0x5A, 0x60, 0xD9, 0x5A, 0x76),
)


class DXGI_SWAP_CHAIN_DESC1(ctypes.Structure):
    _fields_ = [
        ("Width", ctypes.c_uint32),
        ("Height", ctypes.c_uint32),
        ("Format", ctypes.c_uint32),
        ("Stereo", ctypes.c_int32),
        ("SampleCount", ctypes.c_uint32),
        ("SampleQuality", ctypes.c_uint32),
        ("BufferUsage", ctypes.c_uint32),
        ("BufferCount", ctypes.c_uint32),
        ("Scaling", ctypes.c_uint32),
        ("SwapEffect", ctypes.c_uint32),
        ("AlphaMode", ctypes.c_uint32),
        ("Flags", ctypes.c_uint32),
    ]


class D3D12_RESOURCE_DESC(ctypes.Structure):
    _fields_ = [
        ("Dimension", ctypes.c_uint32),
        ("Alignment", ctypes.c_uint64),
        ("Width", ctypes.c_uint64),
        ("Height", ctypes.c_uint32),
        ("DepthOrArraySize", ctypes.c_uint16),
        ("MipLevels", ctypes.c_uint16),
        ("Format", ctypes.c_uint32),
        ("SampleCount", ctypes.c_uint32),
        ("SampleQuality", ctypes.c_uint32),
        ("Layout", ctypes.c_uint32),
        ("Flags", ctypes.c_uint32),
    ]


class D3D12_RESOURCE_BARRIER(ctypes.Structure):
    _fields_ = [
        ("Type", ctypes.c_uint32),
        ("Flags", ctypes.c_uint32),
        ("pResource", ctypes.c_void_p),
        ("Subresource", ctypes.c_uint32),
        ("StateBefore", ctypes.c_uint32),
        ("StateAfter", ctypes.c_uint32),
    ]


WNDPROC = ctypes.WINFUNCTYPE(
    ctypes.c_ssize_t,
    ctypes.c_void_p,
    ctypes.c_uint32,
    ctypes.c_size_t,
    ctypes.c_ssize_t,
)


class WNDCLASSEXW(ctypes.Structure):
    _fields_ = [
        ("cbSize", ctypes.c_uint32),
        ("style", ctypes.c_uint32),
        ("lpfnWndProc", WNDPROC),
        ("cbClsExtra", ctypes.c_int),
        ("cbWndExtra", ctypes.c_int),
        ("hInstance", ctypes.c_void_p),
        ("hIcon", ctypes.c_void_p),
        ("hCursor", ctypes.c_void_p),
        ("hbrBackground", ctypes.c_void_p),
        ("lpszMenuName", ctypes.c_wchar_p),
        ("lpszClassName", ctypes.c_wchar_p),
        ("hIconSm", ctypes.c_void_p),
    ]


class POINT(ctypes.Structure):
    _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]


class MSG(ctypes.Structure):
    _fields_ = [
        ("hwnd", ctypes.c_void_p),
        ("message", ctypes.c_uint32),
        ("wParam", ctypes.c_size_t),
        ("lParam", ctypes.c_ssize_t),
        ("time", ctypes.c_uint32),
        ("pt", POINT),
    ]


def com_method(ptr, slot, restype, *argtypes):
    vtbl = ctypes.cast(ctypes.c_void_p(ptr), ctypes.POINTER(ctypes.c_void_p))[0]
    fn_ptr = ctypes.cast(ctypes.c_void_p(vtbl), ctypes.POINTER(ctypes.c_void_p))[slot]
    return ctypes.WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)(fn_ptr)


def com_release(ptr):
    if ptr:
        com_method(ptr, 2, ctypes.c_uint32)(ctypes.c_void_p(ptr))


def read_own_log(log_dir):
    out = []
    for path in glob.glob(os.path.join(log_dir, f"*-{os.getpid()}.log")):
        try:
            with open(path, encoding="utf-8", errors="replace") as fh:
                out.append(fh.read())
        except OSError:
            pass
    return "".join(out)


def pump_messages(user32):
    msg = MSG()
    while user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 1):
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))


def run_warp_d3d12_game():
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    log_dir = os.environ["PPTEST_LOG_DIR"]
    report = {"slot": slot, "pid": os.getpid()}

    # Load DXGI and D3D12 so the hook's module watcher installs the early DXGI/D3D12
    # entry-point redirects, then wait until both the capture IPC link and early redirects
    # are armed before creating the factory, device, and swapchain.
    dxgi = ctypes.WinDLL("dxgi")
    d3d12 = ctypes.WinDLL("d3d12")

    deadline = time.time() + 15.0
    hooks_ready = False
    while time.time() < deadline:
        text = read_own_log(log_dir)
        text_lower = text.lower()
        if "video: frames for the session's window on (shared textures)" in text and (
            "video: d3d12.dll loaded in a split-screen copy" in text_lower
            or "video: dxgi.dll loaded in a split-screen copy" in text_lower
            or "DXGI fullscreen calls hooked" in text
        ):
            hooks_ready = True
            break
        time.sleep(0.05)
    report["hooks_ready"] = hooks_ready

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.GetModuleHandleW.restype = ctypes.c_void_p
    kernel32.GetModuleHandleW.argtypes = [ctypes.c_wchar_p]
    kernel32.CreateEventW.restype = ctypes.c_void_p
    kernel32.CreateEventW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_wchar_p,
    ]
    kernel32.WaitForSingleObject.restype = ctypes.c_uint32
    kernel32.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
    kernel32.CloseHandle.restype = ctypes.c_int
    kernel32.CloseHandle.argtypes = [ctypes.c_void_p]

    user32.DefWindowProcW.restype = ctypes.c_ssize_t
    user32.DefWindowProcW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_size_t,
        ctypes.c_ssize_t,
    ]
    user32.RegisterClassExW.restype = ctypes.c_uint16
    user32.RegisterClassExW.argtypes = [ctypes.POINTER(WNDCLASSEXW)]
    user32.CreateWindowExW.restype = ctypes.c_void_p
    user32.CreateWindowExW.argtypes = [
        ctypes.c_uint32,
        ctypes.c_wchar_p,
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ]
    user32.DestroyWindow.restype = ctypes.c_int
    user32.DestroyWindow.argtypes = [ctypes.c_void_p]
    user32.PeekMessageW.restype = ctypes.c_int
    user32.PeekMessageW.argtypes = [
        ctypes.POINTER(MSG),
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_uint32,
    ]
    user32.TranslateMessage.argtypes = [ctypes.POINTER(MSG)]
    user32.DispatchMessageW.argtypes = [ctypes.POINTER(MSG)]

    @WNDPROC
    def wndproc(hwnd, msg, wparam, lparam):
        return user32.DefWindowProcW(hwnd, msg, wparam, lparam)

    hinst = kernel32.GetModuleHandleW(None)
    cls_name = f"PeerPartyWarpD3D12Probe_{os.getpid()}_{slot}"
    wc = WNDCLASSEXW()
    wc.cbSize = ctypes.sizeof(WNDCLASSEXW)
    wc.lpfnWndProc = wndproc
    wc.hInstance = hinst
    wc.lpszClassName = cls_name
    atom = user32.RegisterClassExW(ctypes.byref(wc))
    report["register_class"] = bool(atom)

    # WS_OVERLAPPEDWINDOW without WS_VISIBLE keeps the test headless on desktop runs.
    hwnd = user32.CreateWindowExW(
        0,
        cls_name,
        f"PeerParty WARP D3D12 Probe {slot + 1}",
        0x00CF0000,
        0,
        0,
        INIT_W,
        INIT_H,
        None,
        None,
        hinst,
        None,
    )
    report["hwnd"] = int(hwnd or 0)
    if not hwnd:
        report["error"] = f"CreateWindowExW failed: {ctypes.get_last_error()}"
        return report

    dxgi.CreateDXGIFactory1.restype = ctypes.c_long
    dxgi.CreateDXGIFactory1.argtypes = [
        ctypes.POINTER(GUID),
        ctypes.POINTER(ctypes.c_void_p),
    ]
    d3d12.D3D12CreateDevice.restype = ctypes.c_long
    d3d12.D3D12CreateDevice.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.POINTER(GUID),
        ctypes.POINTER(ctypes.c_void_p),
    ]

    factory = ctypes.c_void_p()
    adapter = ctypes.c_void_p()
    dev = ctypes.c_void_p()
    queue = ctypes.c_void_p()
    swap1 = ctypes.c_void_p()
    swap3 = ctypes.c_void_p()
    rtv_heap = ctypes.c_void_p()
    alloc = ctypes.c_void_p()
    cmd_list = ctypes.c_void_p()
    fence = ctypes.c_void_p()
    fence_event = None
    buffers = []
    fence_val = 0

    try:
        hr = dxgi.CreateDXGIFactory1(ctypes.byref(IID_IDXGIFACTORY4), ctypes.byref(factory))
        report["factory_hr"] = int(hr)
        if hr < 0 or not factory.value:
            return report

        # IDXGIFactory4::EnumWarpAdapter (slot 27)
        hr = com_method(
            factory.value,
            27,
            ctypes.c_long,
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(ctypes.c_void_p(factory.value), ctypes.byref(IID_IDXGIADAPTER), ctypes.byref(adapter))
        report["warp_adapter_hr"] = int(hr)
        if hr < 0 or not adapter.value:
            return report

        hr = d3d12.D3D12CreateDevice(
            adapter,
            D3D_FEATURE_LEVEL_11_0,
            ctypes.byref(IID_ID3D12DEVICE),
            ctypes.byref(dev),
        )
        report["device_hr"] = int(hr)
        if hr < 0 or not dev.value:
            return report

        # ID3D12Device::CreateCommandQueue (slot 8)
        q_desc = (ctypes.c_uint32 * 4)(D3D12_COMMAND_LIST_TYPE_DIRECT, 0, 0, 0)
        hr = com_method(
            dev.value,
            8,
            ctypes.c_long,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(ctypes.c_void_p(dev.value), q_desc, ctypes.byref(IID_ID3D12COMMANDQUEUE), ctypes.byref(queue))
        report["queue_hr"] = int(hr)
        if hr < 0 or not queue.value:
            return report

        # IDXGIFactory2::CreateSwapChainForHwnd (slot 15)
        sc_desc = DXGI_SWAP_CHAIN_DESC1()
        sc_desc.Width = INIT_W
        sc_desc.Height = INIT_H
        sc_desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM
        sc_desc.Stereo = 0
        sc_desc.SampleCount = 1
        sc_desc.SampleQuality = 0
        sc_desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT
        sc_desc.BufferCount = BUFFER_COUNT
        sc_desc.Scaling = 0
        sc_desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD
        sc_desc.AlphaMode = 0
        sc_desc.Flags = 0

        hr = com_method(
            factory.value,
            15,
            ctypes.c_long,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(DXGI_SWAP_CHAIN_DESC1),
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_void_p),
        )(
            ctypes.c_void_p(factory.value),
            queue,
            hwnd,
            ctypes.byref(sc_desc),
            None,
            None,
            ctypes.byref(swap1),
        )
        report["swap_hr"] = int(hr)
        if hr < 0 or not swap1.value:
            return report

        # IUnknown::QueryInterface (slot 0) -> IDXGISwapChain3
        hr = com_method(
            swap1.value,
            0,
            ctypes.c_long,
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(ctypes.c_void_p(swap1.value), ctypes.byref(IID_IDXGISWAPCHAIN3), ctypes.byref(swap3))
        report["swap3_hr"] = int(hr)
        if hr < 0 or not swap3.value:
            return report

        # ID3D12Device::CreateDescriptorHeap (slot 14) for RTVs
        heap_desc = (ctypes.c_uint32 * 4)(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, BUFFER_COUNT, 0, 0)
        hr = com_method(
            dev.value,
            14,
            ctypes.c_long,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(
            ctypes.c_void_p(dev.value),
            heap_desc,
            ctypes.byref(IID_ID3D12DESCRIPTORHEAP),
            ctypes.byref(rtv_heap),
        )
        report["heap_hr"] = int(hr)
        if hr < 0 or not rtv_heap.value:
            return report

        # ID3D12Device::GetDescriptorHandleIncrementSize (slot 15)
        rtv_stride = int(
            com_method(dev.value, 15, ctypes.c_uint32, ctypes.c_uint32)(
                ctypes.c_void_p(dev.value), D3D12_DESCRIPTOR_HEAP_TYPE_RTV
            )
        )
        # ID3D12DescriptorHeap::GetCPUDescriptorHandleForHeapStart (slot 9, MSVC sret)
        rtv_start = ctypes.c_size_t()
        com_method(
            rtv_heap.value, 9, ctypes.c_void_p, ctypes.POINTER(ctypes.c_size_t)
        )(ctypes.c_void_p(rtv_heap.value), ctypes.byref(rtv_start))

        # ID3D12Device::CreateCommandAllocator (slot 9)
        hr = com_method(
            dev.value,
            9,
            ctypes.c_long,
            ctypes.c_uint32,
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(
            ctypes.c_void_p(dev.value),
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            ctypes.byref(IID_ID3D12COMMANDALLOCATOR),
            ctypes.byref(alloc),
        )
        report["alloc_hr"] = int(hr)
        if hr < 0 or not alloc.value:
            return report

        # ID3D12Device::CreateCommandList (slot 12)
        hr = com_method(
            dev.value,
            12,
            ctypes.c_long,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(
            ctypes.c_void_p(dev.value),
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc,
            None,
            ctypes.byref(IID_ID3D12GRAPHICSCOMMANDLIST),
            ctypes.byref(cmd_list),
        )
        report["list_hr"] = int(hr)
        if hr < 0 or not cmd_list.value:
            return report
        # Close initial open command list before Reset() in the render loop.
        com_method(cmd_list.value, 9, ctypes.c_long)(ctypes.c_void_p(cmd_list.value))

        # ID3D12Device::CreateFence (slot 36)
        hr = com_method(
            dev.value,
            36,
            ctypes.c_long,
            ctypes.c_uint64,
            ctypes.c_uint32,
            ctypes.POINTER(GUID),
            ctypes.POINTER(ctypes.c_void_p),
        )(ctypes.c_void_p(dev.value), 0, 0, ctypes.byref(IID_ID3D12FENCE), ctypes.byref(fence))
        report["fence_hr"] = int(hr)
        if hr < 0 or not fence.value:
            return report

        fence_event = kernel32.CreateEventW(None, 0, 0, None)
        if not fence_event:
            report["error"] = "CreateEventW failed"
            return report

        def wait_gpu():
            nonlocal fence_val
            fence_val += 1
            com_method(queue.value, 14, ctypes.c_long, ctypes.c_void_p, ctypes.c_uint64)(
                ctypes.c_void_p(queue.value), fence, fence_val
            )
            completed = com_method(fence.value, 8, ctypes.c_uint64)(ctypes.c_void_p(fence.value))
            if completed < fence_val:
                com_method(fence.value, 9, ctypes.c_long, ctypes.c_uint64, ctypes.c_void_p)(
                    ctypes.c_void_p(fence.value), fence_val, fence_event
                )
                kernel32.WaitForSingleObject(fence_event, 5000)

        def acquire_buffers():
            bufs = []
            info = None
            get_buf = com_method(
                swap3.value,
                9,
                ctypes.c_long,
                ctypes.c_uint32,
                ctypes.POINTER(GUID),
                ctypes.POINTER(ctypes.c_void_p),
            )
            create_rtv = com_method(
                dev.value, 20, None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t
            )
            for i in range(BUFFER_COUNT):
                bb = ctypes.c_void_p()
                hr_gb = get_buf(
                    ctypes.c_void_p(swap3.value), i, ctypes.byref(IID_ID3D12RESOURCE), ctypes.byref(bb)
                )
                if hr_gb < 0 or not bb.value:
                    for b in bufs:
                        com_release(b.value)
                    return hr_gb, [], None
                if i == 0:
                    rd = D3D12_RESOURCE_DESC()
                    # ID3D12Resource::GetDesc (slot 10, MSVC sret)
                    com_method(
                        bb.value, 10, ctypes.c_void_p, ctypes.POINTER(D3D12_RESOURCE_DESC)
                    )(ctypes.c_void_p(bb.value), ctypes.byref(rd))
                    info = (int(rd.Width), int(rd.Height), int(rd.Format))
                create_rtv(ctypes.c_void_p(dev.value), bb, None, rtv_start.value + i * rtv_stride)
                bufs.append(bb)
            return 0, bufs, info

        def release_buffers(bufs):
            for b in bufs:
                com_release(b.value)
            bufs.clear()

        def present_frames(bufs, color, count):
            get_idx = com_method(swap3.value, 36, ctypes.c_uint32)
            alloc_reset = com_method(alloc.value, 8, ctypes.c_long)
            list_reset = com_method(
                cmd_list.value, 10, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p
            )
            list_barrier = com_method(
                cmd_list.value, 26, None, ctypes.c_uint32, ctypes.POINTER(D3D12_RESOURCE_BARRIER)
            )
            list_clear = com_method(
                cmd_list.value,
                48,
                None,
                ctypes.c_size_t,
                ctypes.POINTER(ctypes.c_float),
                ctypes.c_uint32,
                ctypes.c_void_p,
            )
            list_close = com_method(cmd_list.value, 9, ctypes.c_long)
            queue_exec = com_method(
                queue.value, 10, None, ctypes.c_uint32, ctypes.POINTER(ctypes.c_void_p)
            )
            present_fn = com_method(
                swap3.value, 8, ctypes.c_long, ctypes.c_uint32, ctypes.c_uint32
            )

            rgba = (ctypes.c_float * 4)(*color)
            cmd_arr = (ctypes.c_void_p * 1)(cmd_list.value)
            ok = 0
            last_hr = 0
            for _ in range(count):
                pump_messages(user32)
                idx = int(get_idx(ctypes.c_void_p(swap3.value)))
                alloc_reset(ctypes.c_void_p(alloc.value))
                list_reset(ctypes.c_void_p(cmd_list.value), alloc, None)

                b_to_rt = D3D12_RESOURCE_BARRIER(
                    0,
                    0,
                    bufs[idx].value,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )
                list_barrier(ctypes.c_void_p(cmd_list.value), 1, ctypes.byref(b_to_rt))
                list_clear(
                    ctypes.c_void_p(cmd_list.value),
                    rtv_start.value + idx * rtv_stride,
                    rgba,
                    0,
                    None,
                )
                b_to_present = D3D12_RESOURCE_BARRIER(
                    0,
                    0,
                    bufs[idx].value,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PRESENT,
                )
                list_barrier(ctypes.c_void_p(cmd_list.value), 1, ctypes.byref(b_to_present))
                list_close(ctypes.c_void_p(cmd_list.value))
                queue_exec(ctypes.c_void_p(queue.value), 1, cmd_arr)

                last_hr = int(present_fn(ctypes.c_void_p(swap3.value), 0, 0))
                if last_hr >= 0:
                    ok += 1
                wait_gpu()
                time.sleep(0.016)
            return ok, last_hr

        def wait_for_compositor_surface(width, height, timeout=10.0):
            needle = f"session: player {slot + 1}'s frames come as {width}x{height} shared textures"
            end = time.time() + timeout
            while time.time() < end:
                pump_messages(user32)
                if needle in read_own_log(log_dir):
                    return True
                time.sleep(0.05)
            return needle in read_own_log(log_dir)

        hr_buf, buffers, init_info = acquire_buffers()
        report["init_buf_hr"] = int(hr_buf)
        report["init_tex"] = list(init_info) if init_info else None
        if hr_buf < 0 or len(buffers) != BUFFER_COUNT:
            return report

        color = (1.0, 0.0, 1.0, 1.0) if slot == 0 else (0.0, 1.0, 1.0, 1.0)
        ok_init, last_hr_init = present_frames(buffers, color, FRAMES_PER_PHASE)
        report["init_presents_ok"] = ok_init
        report["init_last_present_hr"] = last_hr_init
        # Wait for the compositor to open the initial shared ring before ResizeBuffers replaces it.
        report["init_compositor_ack"] = wait_for_compositor_surface(INIT_W, INIT_H)

        # Drain GPU and release all backbuffer references before ResizeBuffers (required by D3D12).
        wait_gpu()
        release_buffers(buffers)

        hr_resize = com_method(
            swap3.value,
            13,
            ctypes.c_long,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_uint32,
        )(
            ctypes.c_void_p(swap3.value),
            BUFFER_COUNT,
            RESIZE_W,
            RESIZE_H,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            0,
        )
        report["resize_hr"] = int(hr_resize)
        if hr_resize < 0:
            return report

        hr_buf2, buffers, resized_info = acquire_buffers()
        report["resized_buf_hr"] = int(hr_buf2)
        report["resized_tex"] = list(resized_info) if resized_info else None
        if hr_buf2 < 0 or len(buffers) != BUFFER_COUNT:
            return report

        color2 = (0.0, 1.0, 0.0, 1.0) if slot == 0 else (1.0, 1.0, 0.0, 1.0)
        ok_res, last_hr_res = present_frames(buffers, color2, FRAMES_PER_PHASE)
        report["resized_presents_ok"] = ok_res
        report["resized_last_present_hr"] = last_hr_res
        # Wait for the compositor to open the resized shared ring before DestroyWindow drops handles.
        report["resized_compositor_ack"] = wait_for_compositor_surface(RESIZE_W, RESIZE_H)
        wait_gpu()
    finally:
        release_buffers(buffers)
        com_release(fence.value)
        com_release(cmd_list.value)
        com_release(alloc.value)
        com_release(rtv_heap.value)
        com_release(swap3.value)
        com_release(swap1.value)
        com_release(queue.value)
        com_release(dev.value)
        com_release(adapter.value)
        com_release(factory.value)
        if fence_event:
            kernel32.CloseHandle(fence_event)
        report["destroyed"] = bool(user32.DestroyWindow(hwnd))
        pump_messages(user32)

    return report


if ROLE == "G":
    phase_dir = os.environ["PPTEST_PHASE_DIR"]
    spec = json.loads(os.environ.get("PEERPARTY_INSTANCE") or "{}")
    slot = int(spec.get("slot", -1))
    try:
        res = run_warp_d3d12_game()
    except Exception:
        res = {"slot": slot, "pid": os.getpid(), "error": traceback.format_exc()}
    report_path = os.path.join(phase_dir, f"warp12-{slot}.json")
    tmp_path = report_path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as fh:
        json.dump(res, fh)
    os.replace(tmp_path, report_path)
    # Stay alive briefly so the driver can verify Close all tears down both games cleanly.
    time.sleep(60)
    sys.exit(0)


# ---- Role A: driver ----

RESULTS = []


def log(*a):
    with open(os.path.join(DIR, f"{ROLE}.log"), "a", encoding="utf-8") as fh:
        fh.write(" ".join(str(x) for x in a) + "\n")


def _crash(kind, value, tb):
    log("FAIL exception", "".join(traceback.format_exception(kind, value, tb)))
    with open(os.path.join(DIR, f"{ROLE}.result"), "w", encoding="utf-8") as fh:
        fh.write("failed")
    os._exit(1)


sys.excepthook = _crash


def check(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    log("PASS" if ok else "FAIL", name, detail)


def finish():
    bad = [n for n, ok in RESULTS if not ok]
    log("RESULT", "ok" if not bad else "failed: " + ", ".join(bad))
    with open(os.path.join(DIR, f"{ROLE}.result"), "w", encoding="utf-8") as fh:
        fh.write("ok" if not bad else "failed: " + ", ".join(bad))
    sys.exit(0 if not bad else 1)


k32 = ctypes.WinDLL("kernel32", use_last_error=True)
k32.OpenProcess.restype = ctypes.c_void_p
k32.OpenEventW.restype = ctypes.c_void_p


def alive(pid):
    h = k32.OpenProcess(0x1000, False, pid)
    if not h:
        return False
    code = ctypes.c_ulong()
    ok = k32.GetExitCodeProcess(ctypes.c_void_p(h), ctypes.byref(code))
    k32.CloseHandle(ctypes.c_void_p(h))
    return bool(ok) and code.value == 259


def wait_for(pred, until):
    while time.time() < until:
        if pred():
            return True
        time.sleep(0.15)
    return pred()


pp = os.environ.get("PPTEST_PEERPARTY")
if not pp or not os.path.exists(pp):
    log("SKIP no peerparty.exe to test (PPTEST_PEERPARTY)")
    finish()

# Copy the script into the work folder so player 2's save redirection never hides it.
GAME = os.path.join(DIR, "warp_d3d12_capture_game.py")
shutil.copyfile(HERE, GAME)

ACTIVE_SESSIONS = []


def cleanup_sessions():
    for proc in ACTIVE_SESSIONS:
        if proc.poll() is None:
            proc.kill()


atexit.register(cleanup_sessions)


def run_capture_phase(label, virtual_swapchain):
    before_failures = sum(1 for _, ok in RESULTS if not ok)
    phase_dir = os.path.join(DIR, f"phase-{label}")
    logs = os.path.join(phase_dir, "logs")
    data = os.path.join(phase_dir, "data")
    os.makedirs(logs, exist_ok=True)
    os.makedirs(data, exist_ok=True)

    env = dict(os.environ)
    env["PEERPARTY_SESSION_HIDDEN"] = "1"
    env["PEERPARTY_DATA_DIR"] = data
    env["PEERPARTY_GAME_ROOT"] = os.path.dirname(interpreter())
    env["PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN"] = "1" if virtual_swapchain else "0"
    env["PPTEST_PHASE_DIR"] = phase_dir
    env["PPTEST_LOG_DIR"] = logs

    args = [
        pp,
        "--split-screen",
        "--instances",
        "2",
        "--set",
        "overlay=off",
        "--set",
        "toasts=off",
        "--set",
        "voice=off",
        "--log-dir",
        logs,
        interpreter(),
        GAME,
        "G",
    ]
    err_path = os.path.join(phase_dir, "peerparty.err")
    err_fh = open(err_path, "w", encoding="utf-8")
    session = subprocess.Popen(
        args,
        env=env,
        stderr=err_fh,
        stdout=subprocess.DEVNULL,
        creationflags=NO_WINDOW,
        cwd=phase_dir,
    )
    ACTIVE_SESSIONS.append(session)
    log(f"{label}: session pid {session.pid}")

    done = wait_for(
        lambda: all(os.path.exists(os.path.join(phase_dir, f"warp12-{s}.json")) for s in (0, 1)),
        time.time() + 45.0,
    )
    check(
        f"{label}: both players completed WARP D3D12/DXGI cycle",
        done,
        sorted(os.listdir(phase_dir)),
    )

    reports = {}
    for s in (0, 1):
        p = os.path.join(phase_dir, f"warp12-{s}.json")
        if os.path.exists(p):
            try:
                with open(p, encoding="utf-8") as fh:
                    reports[s] = json.load(fh)
            except (OSError, ValueError) as exc:
                reports[s] = {"error": repr(exc)}

    for s in (0, 1):
        r = reports.get(s, {})
        check(
            f"{label}: player {s + 1} hooks armed before swapchain",
            r.get("hooks_ready") is True,
            r,
        )
        check(
            f"{label}: player {s + 1} WARP D3D12 device + swapchain succeeded",
            r.get("device_hr", -1) >= 0
            and r.get("swap_hr", -1) >= 0
            and r.get("swap3_hr", -1) >= 0
            and r.get("init_buf_hr", -1) >= 0,
            r,
        )
        check(
            f"{label}: player {s + 1} presented {FRAMES_PER_PHASE} frames at {INIT_W}x{INIT_H}",
            r.get("init_tex") == [INIT_W, INIT_H, DXGI_FORMAT_B8G8R8A8_UNORM]
            and r.get("init_presents_ok") == FRAMES_PER_PHASE,
            r,
        )
        check(
            f"{label}: player {s + 1} ResizeBuffers to {RESIZE_W}x{RESIZE_H} succeeded",
            r.get("resize_hr", -1) >= 0
            and r.get("resized_tex") == [RESIZE_W, RESIZE_H, DXGI_FORMAT_B8G8R8A8_UNORM],
            r,
        )
        check(
            f"{label}: player {s + 1} presented {FRAMES_PER_PHASE} frames at {RESIZE_W}x{RESIZE_H}",
            r.get("resized_presents_ok") == FRAMES_PER_PHASE,
            r,
        )
        check(f"{label}: player {s + 1} destroyed window cleanly", r.get("destroyed") is True, r)

    # Trigger Close all and verify clean session + child teardown.
    ev = k32.OpenEventW(0x0002, False, f"Local\\peerparty-close-{session.pid}")
    check(f"{label}: session listens for Close all", bool(ev))
    asked = time.time()
    if ev:
        k32.SetEvent(ctypes.c_void_p(ev))
        k32.CloseHandle(ctypes.c_void_p(ev))
    try:
        try:
            rc = session.wait(timeout=25)
        except subprocess.TimeoutExpired:
            rc = None
            session.kill()
            try:
                session.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
    finally:
        err_fh.close()
    took = time.time() - asked
    check(
        f"{label}: session exited cleanly after Close all",
        rc is not None and took < 20,
        f"rc={rc} {took:.1f}s",
    )

    pids = [reports[s]["pid"] for s in (0, 1) if "pid" in reports.get(s, {})]
    check(
        f"{label}: both games ended after Close all",
        len(pids) == 2 and not any(alive(p) for p in pids),
        pids,
    )

    session_err = open(err_path, encoding="utf-8", errors="replace").read()
    check(
        f"{label}: compositor accepted shared textures without fallback",
        "couldn't be shared with the window" not in session_err,
        session_err[-400:] if "couldn't be shared with the window" in session_err else "",
    )

    # Virtual DXGI swapchain reports typed B8G8R8A8_UNORM (87); D3d12Capture copy-capture
    # allocates typeless B8G8R8A8_TYPELESS (90) so the compositor can bind UNORM or sRGB views.
    expected_ring_fmt = (
        DXGI_FORMAT_B8G8R8A8_UNORM if virtual_swapchain else DXGI_FORMAT_B8G8R8A8_TYPELESS
    )
    for s in (0, 1):
        pid = reports.get(s, {}).get("pid")
        own = "".join(
            open(f, encoding="utf-8", errors="replace").read()
            for f in glob.glob(os.path.join(logs, f"*-{pid}.log"))
        )
        if virtual_swapchain:
            check(
                f"{label}: player {s + 1} created zero-copy virtual DXGI swapchain (d3d12)",
                "video: created zero-copy virtual DXGI swapchain (d3d12)" in own,
                f"pid={pid}",
            )
        else:
            check(
                f"{label}: player {s + 1} used real DXGI swapchain (virtual disabled)",
                "video: created zero-copy virtual DXGI swapchain" not in own,
                f"pid={pid}",
            )
            check(
                f"{label}: player {s + 1} hooked ResizeBuffers to {RESIZE_W}x{RESIZE_H}",
                f"video: the game resizes its swap chain's buffers to {RESIZE_W}x{RESIZE_H}" in own,
                f"pid={pid}",
            )
            check(
                f"{label}: player {s + 1} released swapchain state on window destroy",
                "destroyed: released" in own and "swap chain state(s)" in own,
                f"pid={pid}",
            )
        check(
            f"{label}: player {s + 1} reported {INIT_W}x{INIT_H} shared capture ring",
            f"video: frames for the session's window in {INIT_W}x{INIT_H} textures (format {expected_ring_fmt},"
            in own,
            f"pid={pid}",
        )
        check(
            f"{label}: player {s + 1} reported {RESIZE_W}x{RESIZE_H} shared capture ring after resize",
            f"video: frames for the session's window in {RESIZE_W}x{RESIZE_H} textures (format {expected_ring_fmt},"
            in own,
            f"pid={pid}",
        )
        check(
            f"{label}: compositor drew player {s + 1}'s {INIT_W}x{INIT_H} and {RESIZE_W}x{RESIZE_H} shared textures",
            f"session: player {s + 1}'s frames come as {INIT_W}x{INIT_H} shared textures" in own
            and f"session: player {s + 1}'s frames come as {RESIZE_W}x{RESIZE_H} shared textures"
            in own,
            f"pid={pid}",
        )

    after_failures = sum(1 for _, ok in RESULTS if not ok)
    if after_failures > before_failures:
        log(f"--- {label} peerparty.err tail ---")
        log(session_err[-1200:])
        for f in sorted(glob.glob(os.path.join(logs, "*.log"))):
            log(f"--- {label} {os.path.basename(f)} ---")
            text = open(f, encoding="utf-8", errors="replace").read()
            video_lines = [ln for ln in text.splitlines() if "video:" in ln or "session:" in ln]
            log("\n".join(video_lines[-40:]))


run_capture_phase("virtual", virtual_swapchain=True)
run_capture_phase("copy", virtual_swapchain=False)
finish()
