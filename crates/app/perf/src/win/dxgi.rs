//! DXGI adapter discovery and VRAM fallback queries for Windows performance telemetry.

use peerparty_gfx::gpu::system_proc_pub;

#[repr(C)]
struct DxgiAdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid_low: u32,
    luid_high: i32,
    flags: u32,
}

const IID_IDXGIFACTORY1: peerparty_rt::os::windows::Guid = peerparty_rt::os::windows::Guid(
    0x770aae78,
    0xf26f,
    0x4dba,
    [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
);

/// Returns `true` when candidate `(cand_is_sw, cand_vram_mib)` should replace `best`.
/// Always prefers a hardware adapter over a software adapter (even a 0-MiB iGPU over WARP),
/// and breaks ties within the same class by highest dedicated VRAM.
pub(super) fn should_replace_adapter(
    best: Option<(bool, u32)>,
    cand_is_sw: bool,
    cand_vram_mib: u32,
) -> bool {
    match best {
        None => true,
        Some((best_is_sw, best_vram_mib)) => match (best_is_sw, cand_is_sw) {
            (true, false) => true,
            (false, true) => false,
            _ => cand_vram_mib > best_vram_mib,
        },
    }
}

pub(super) fn query_primary_adapter_desc() -> Option<((u32, i32), String, u32)> {
    use peerparty_rt::os::windows::{Guid, com_release as release};
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let p = system_proc_pub("dxgi.dll", c"CreateDXGIFactory1")?;
    // SAFETY: `CreateDXGIFactory1` in dxgi.dll matches `CreateFactory1`.
    let create: CreateFactory1 = unsafe { std::mem::transmute(p) };
    let mut factory = 0usize;
    // SAFETY: `IID_IDXGIFACTORY1` is a valid static GUID and `factory` is a writable out-pointer.
    let hr = unsafe { create(&IID_IDXGIFACTORY1, &mut factory) };
    if hr < 0 || factory == 0 {
        return None;
    }
    // SAFETY: `factory` is a live `IDXGIFactory1` COM object whose first field is its vtable pointer.
    let vt_f = unsafe { *(factory as *const *const usize) };
    // SAFETY: `IDXGIFactory1::EnumAdapters1` is vtable slot 12.
    let enum_adapters1: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt_f.add(12)) };
    type BestAdapter = (((u32, i32), String, u32), bool);
    let mut best: Option<BestAdapter> = None;
    for idx in 0..8u32 {
        let mut adapter = 0usize;
        // SAFETY: `factory` is live and `adapter` is a writable out-pointer.
        let enum_hr = unsafe { enum_adapters1(factory, idx, &mut adapter) };
        if enum_hr < 0 || adapter == 0 {
            break;
        }
        // SAFETY: `adapter` is a live `IDXGIAdapter1` COM object with a valid vtable pointer.
        let vt_a = unsafe { *(adapter as *const *const usize) };
        // SAFETY: `IDXGIAdapter1::GetDesc1` is vtable slot 10.
        let get_desc1: unsafe extern "system" fn(usize, *mut DxgiAdapterDesc1) -> i32 =
            unsafe { std::mem::transmute(*vt_a.add(10)) };
        // SAFETY: `DxgiAdapterDesc1` is a plain C struct for which zero-initialization is valid.
        let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
        // SAFETY: `adapter` is live and `desc` is a valid writable `DxgiAdapterDesc1`.
        let desc_hr = unsafe { get_desc1(adapter, &mut desc) };
        if desc_hr >= 0 {
            let is_sw = desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0;
            let end = desc
                .description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.description.len());
            let name =
                String::from_utf16_lossy(desc.description.get(..end).unwrap_or(&desc.description))
                    .trim()
                    .to_string();
            let vram_mib = (desc.dedicated_video_memory / (1024 * 1024)) as u32;
            let cand = ((desc.luid_low, desc.luid_high), name, vram_mib);
            if should_replace_adapter(best.as_ref().map(|(b, sw)| (*sw, b.2)), is_sw, vram_mib) {
                best = Some((cand, is_sw));
            }
        }
        // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
        unsafe { release(adapter) };
    }
    // SAFETY: `factory` is a non-null owned `IDXGIFactory1` returned by `CreateDXGIFactory1` above.
    unsafe { release(factory) };
    best.map(|(b, _)| b)
}

fn query_adapter_vram(adapter: usize) -> (u32, u32) {
    use peerparty_rt::os::windows::{Guid, com_release as release};
    #[repr(C)]
    struct VideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }
    const IID_IDXGIADAPTER3: Guid = Guid(
        0x645967a4,
        0x1392,
        0x4310,
        [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    );
    let mut out = (0u32, 0u32);
    let mut a3 = 0usize;
    // SAFETY: `adapter` is a live COM object pointer passed by the caller.
    let vt_a = unsafe { *(adapter as *const *const usize) };
    // SAFETY: `IUnknown::QueryInterface` is vtable slot 0.
    let qi: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt_a) };
    // SAFETY: `adapter` is live, `IID_IDXGIADAPTER3` is valid, and `a3` is writable.
    let qi_hr = unsafe { qi(adapter, &IID_IDXGIADAPTER3, &mut a3) };
    if qi_hr >= 0 && a3 != 0 {
        // SAFETY: `VideoMemoryInfo` is a plain C struct of `u64` fields for which zero is valid.
        let mut info: VideoMemoryInfo = unsafe { std::mem::zeroed() };
        // SAFETY: `a3` is a live `IDXGIAdapter3` COM object with a valid vtable pointer.
        let vt_a3 = unsafe { *(a3 as *const *const usize) };
        // SAFETY: `IDXGIAdapter3::QueryVideoMemoryInfo` is vtable slot 14.
        let qvmi: unsafe extern "system" fn(usize, u32, u32, *mut VideoMemoryInfo) -> i32 =
            unsafe { std::mem::transmute(*vt_a3.add(14)) };
        // SAFETY: `a3` is live and `info` is a valid writable `VideoMemoryInfo`.
        let q_hr = unsafe { qvmi(a3, 0, 0, &mut info) };
        if q_hr >= 0 {
            out = (
                (info.current_usage / (1024 * 1024)) as u32,
                (info.budget / (1024 * 1024)) as u32,
            );
        }
        // SAFETY: `a3` is a non-null owned `IDXGIAdapter3` returned by `QueryInterface` above.
        unsafe { release(a3) };
    }
    out
}

pub(super) fn query_dxgi_vram_fallback(target_luid: (u32, i32)) -> (u32, u32) {
    use peerparty_rt::os::windows::{Guid, com_release as release};

    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let Some(p) = system_proc_pub("dxgi.dll", c"CreateDXGIFactory1") else {
        return (0, 0);
    };
    // SAFETY: `CreateDXGIFactory1` in dxgi.dll matches `CreateFactory1`.
    let create: CreateFactory1 = unsafe { std::mem::transmute(p) };
    let mut factory = 0usize;
    // SAFETY: `IID_IDXGIFACTORY1` is a valid static GUID and `factory` is a writable out-pointer.
    let hr = unsafe { create(&IID_IDXGIFACTORY1, &mut factory) };
    if hr < 0 || factory == 0 {
        return (0, 0);
    }
    // SAFETY: `factory` is a live `IDXGIFactory1` COM object with a valid vtable pointer.
    let vt_f = unsafe { *(factory as *const *const usize) };
    // SAFETY: `IDXGIFactory1::EnumAdapters1` is vtable slot 12.
    let enum_adapters1: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt_f.add(12)) };
    let mut fallback = None;
    let mut out = (0u32, 0u32);
    for idx in 0..8u32 {
        let mut adapter = 0usize;
        // SAFETY: `factory` is live and `adapter` is a writable out-pointer.
        let enum_hr = unsafe { enum_adapters1(factory, idx, &mut adapter) };
        if enum_hr < 0 || adapter == 0 {
            break;
        }
        if target_luid == (0, 0) {
            out = query_adapter_vram(adapter);
            // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
            unsafe { release(adapter) };
            break;
        }
        // SAFETY: `adapter` is a live `IDXGIAdapter1` COM object with a valid vtable pointer.
        let vt_a = unsafe { *(adapter as *const *const usize) };
        // SAFETY: `IDXGIAdapter1::GetDesc1` is vtable slot 10.
        let get_desc1: unsafe extern "system" fn(usize, *mut DxgiAdapterDesc1) -> i32 =
            unsafe { std::mem::transmute(*vt_a.add(10)) };
        // SAFETY: `DxgiAdapterDesc1` is a plain C struct for which zero-initialization is valid.
        let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
        // SAFETY: `adapter` is live and `desc` is a valid writable `DxgiAdapterDesc1`.
        let desc_hr = unsafe { get_desc1(adapter, &mut desc) };
        if desc_hr >= 0 && (desc.luid_low, desc.luid_high) == target_luid {
            out = query_adapter_vram(adapter);
            // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
            unsafe { release(adapter) };
            fallback = None;
            break;
        }
        if idx == 0 {
            fallback = Some(query_adapter_vram(adapter));
        }
        // SAFETY: `adapter` is a non-null owned `IDXGIAdapter1` returned by `EnumAdapters1` above.
        unsafe { release(adapter) };
    }
    // SAFETY: `factory` is a non-null owned `IDXGIFactory1` returned by `CreateDXGIFactory1` above.
    unsafe { release(factory) };
    fallback.unwrap_or(out)
}
