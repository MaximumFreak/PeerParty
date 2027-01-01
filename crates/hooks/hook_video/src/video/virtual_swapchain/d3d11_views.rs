//! Tracks D3D11 virtual swapchain backbuffers allocated as `_TYPELESS` and supplies
//! the swapchain's typed format when callers pass `pDesc == NULL`,
//! `pDesc->Format == DXGI_FORMAT_UNKNOWN (0)`, or the matching `_TYPELESS` format to
//! `ID3D11Device::CreateShaderResourceView` (slot 7), `CreateUnorderedAccessView`
//! (slot 8), or `CreateRenderTargetView` (slot 9).
//!
//! Real DXGI swapchains allow games to create `_UNORM_SRGB` views on an `_UNORM`
//! swapchain while still allowing `pDesc == NULL` or `pDesc->Format == DXGI_FORMAT_UNKNOWN`
//! (defaulting to the swapchain's typed format). Raw `_TYPELESS` `ID3D11Texture2D`
//! resources reject those calls with `E_INVALIDARG`; these hooks preserve exact DXGI
//! backbuffer view-creation semantics.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::ID3D11Device;
use peerparty_base::sync::traced::Mutex;

use crate::sys::detour::DetourSlot;
use crate::video::com::{self, RtvDesc};

use crate::video::E_FAIL;
const DXGI_FORMAT_UNKNOWN: u32 = 0;
const D3D11_DIMENSION_TEXTURE2D: u32 = 4;
const D3D11_DIMENSION_TEXTURE2DMS: u32 = 6;

/// `D3D11_SHADER_RESOURCE_VIEW_DESC` (2D / 2DMS).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SrvDesc {
    format: u32,
    dimension: u32,
    most_detailed_mip: u32,
    mip_levels: u32,
    pad: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<SrvDesc>() == 24);

/// `D3D11_UNORDERED_ACCESS_VIEW_DESC` (2D).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UavDesc {
    format: u32,
    dimension: u32,
    mip_slice: u32,
    pad: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<UavDesc>() == 20);

type CreateSrvFn = unsafe extern "system" fn(usize, usize, *const SrvDesc, *mut usize) -> i32;
type CreateUavFn = unsafe extern "system" fn(usize, usize, *const UavDesc, *mut usize) -> i32;
type CreateRtvFn = unsafe extern "system" fn(usize, usize, *const RtvDesc, *mut usize) -> i32;

#[derive(Clone, Copy, Debug)]
struct BackbufferMeta {
    typed_format: u32,
    is_msaa: bool,
}

const MAX_FAST_SLOTS: usize = 8;
/// Non-zero sentinel bit packed with `(typed_format, is_msaa)` so an empty or clearing slot
/// always reads as `0`.
const META_VALID_BIT: u64 = 1u64 << 33;
const META_MSAA_BIT: u64 = 1u64 << 32;

static SRV_HOOK: DetourSlot<CreateSrvFn> = DetourSlot::new();
static UAV_HOOK: DetourSlot<CreateUavFn> = DetourSlot::new();
static RTV_HOOK: DetourSlot<CreateRtvFn> = DetourSlot::new();
static HAS_BACKBUFFERS: AtomicBool = AtomicBool::new(false);
static FAST_OVERFLOW: AtomicBool = AtomicBool::new(false);
static FAST_SLOTS: [(AtomicUsize, AtomicU64); MAX_FAST_SLOTS] =
    [const { (AtomicUsize::new(0), AtomicU64::new(0)) }; MAX_FAST_SLOTS];
static BACKBUFFERS: Mutex<Vec<(usize, BackbufferMeta)>> =
    Mutex::new("video.virtual_swapchain.d3d11_backbuffers", Vec::new());

#[inline]
const fn pack_meta(meta: BackbufferMeta) -> u64 {
    (meta.typed_format as u64) | if meta.is_msaa { META_MSAA_BIT } else { 0 } | META_VALID_BIT
}

#[inline]
const fn unpack_meta(packed: u64) -> BackbufferMeta {
    BackbufferMeta {
        typed_format: packed as u32,
        is_msaa: (packed & META_MSAA_BIT) != 0,
    }
}

/// Synchronizes `FAST_SLOTS` from `table` while holding `BACKBUFFERS`.
/// Updates write `ptr = 0` before `meta` and publish `ptr = new_ptr` last so a concurrent
/// reader performing `p1 -> meta -> p2` with `Acquire`/`Release` ordering can never observe
/// a torn `(ptr, meta)` pair.
fn sync_fast_slots(table: &[(usize, BackbufferMeta)]) {
    let mut entries = table.iter();
    for (slot_ptr, slot_meta) in &FAST_SLOTS {
        match entries.next() {
            Some(&(ptr, meta)) => {
                let packed = pack_meta(meta);
                let cur_ptr = slot_ptr.load(Ordering::Relaxed);
                let cur_meta = slot_meta.load(Ordering::Relaxed);
                if cur_ptr != ptr || cur_meta != packed {
                    slot_ptr.store(0, Ordering::Release);
                    slot_meta.store(packed, Ordering::Release);
                    slot_ptr.store(ptr, Ordering::Release);
                }
            }
            None => {
                if slot_ptr.load(Ordering::Relaxed) != 0 || slot_meta.load(Ordering::Relaxed) != 0 {
                    slot_ptr.store(0, Ordering::Release);
                    slot_meta.store(0, Ordering::Release);
                }
            }
        }
    }
    FAST_OVERFLOW.store(table.len() > MAX_FAST_SLOTS, Ordering::Release);
    HAS_BACKBUFFERS.store(!table.is_empty(), Ordering::Release);
}

/// Maps 8-bit `UNORM` / `UNORM_SRGB` swapchain formats to their `_TYPELESS` family so
/// callers can create either `_UNORM` or `_UNORM_SRGB` views on the backbuffer.
pub(super) fn typeless_backbuffer_format(format: u32) -> u32 {
    match format {
        28 | 29 => 27, // R8G8B8A8_UNORM / _SRGB -> R8G8B8A8_TYPELESS
        87 | 91 => 90, // B8G8R8A8_UNORM / _SRGB -> B8G8R8A8_TYPELESS
        f => f,
    }
}

pub(super) fn register(ptr: usize, typed_format: u32, is_msaa: bool) {
    if ptr == 0 {
        return;
    }
    let meta = BackbufferMeta {
        typed_format,
        is_msaa,
    };
    let mut table = crate::sys::lock(&BACKBUFFERS);
    if let Some((_, entry)) = table.iter_mut().find(|(p, _)| *p == ptr) {
        *entry = meta;
    } else {
        table.push((ptr, meta));
    }
    sync_fast_slots(&table);
}

pub(super) fn unregister(ptr: usize) {
    if ptr == 0 {
        return;
    }
    let mut table = crate::sys::lock(&BACKBUFFERS);
    table.retain(|(p, _)| *p != ptr);
    sync_fast_slots(&table);
}

fn lookup_slow(ptr: usize) -> Option<BackbufferMeta> {
    let table = crate::sys::lock(&BACKBUFFERS);
    table.iter().find(|(p, _)| *p == ptr).map(|(_, meta)| *meta)
}

fn lookup(ptr: usize) -> Option<BackbufferMeta> {
    if !HAS_BACKBUFFERS.load(Ordering::Acquire) {
        return None;
    }
    for (slot_ptr, slot_meta) in &FAST_SLOTS {
        if slot_ptr.load(Ordering::Acquire) == ptr {
            let packed = slot_meta.load(Ordering::Acquire);
            if slot_ptr.load(Ordering::Acquire) == ptr && packed != 0 {
                return Some(unpack_meta(packed));
            }
            return lookup_slow(ptr);
        }
    }
    if !FAST_OVERFLOW.load(Ordering::Acquire) {
        return None;
    }
    lookup_slow(ptr)
}

/// Returns `true` when all three `ID3D11Device` view-creation hooks are armed.
pub(super) fn hooks_installed() -> bool {
    SRV_HOOK.is_armed() && UAV_HOOK.is_armed() && RTV_HOOK.is_armed()
}

/// Idempotently hooks `ID3D11Device::CreateShaderResourceView` (slot 7),
/// `CreateUnorderedAccessView` (slot 8), and `CreateRenderTargetView` (slot 9).
///
/// Must be called with no locks held (`DetourSlot::try_arm_at` asserts this).
pub(super) fn install(device: &ComPtr<ID3D11Device>) -> bool {
    if hooks_installed() {
        return true;
    }
    let raw = device.as_raw();
    if !SRV_HOOK.is_armed() {
        let addr = com::hook_slot(raw, 7);
        // SAFETY: `addr` was resolved from `ID3D11Device` vtable slot 7 (`CreateShaderResourceView`).
        let _ = unsafe {
            SRV_HOOK.try_arm_at(
                addr,
                detour_create_srv as CreateSrvFn,
                "present",
                "ID3D11Device::CreateShaderResourceView",
                true,
            )
        };
    }
    if !UAV_HOOK.is_armed() {
        let addr = com::hook_slot(raw, 8);
        // SAFETY: `addr` was resolved from `ID3D11Device` vtable slot 8 (`CreateUnorderedAccessView`).
        let _ = unsafe {
            UAV_HOOK.try_arm_at(
                addr,
                detour_create_uav as CreateUavFn,
                "present",
                "ID3D11Device::CreateUnorderedAccessView",
                true,
            )
        };
    }
    if !RTV_HOOK.is_armed() {
        let addr = com::hook_slot(raw, 9);
        // SAFETY: `addr` was resolved from `ID3D11Device` vtable slot 9 (`CreateRenderTargetView`).
        let _ = unsafe {
            RTV_HOOK.try_arm_at(
                addr,
                detour_create_rtv as CreateRtvFn,
                "present",
                "ID3D11Device::CreateRenderTargetView",
                true,
            )
        };
    }
    let ok = hooks_installed();
    if !ok {
        crate::log!(
            "video: D3D11 virtual swapchain view hooks incomplete (srv={}, uav={}, rtv={}); using typed backbuffers",
            SRV_HOOK.is_armed(),
            UAV_HOOK.is_armed(),
            RTV_HOOK.is_armed()
        );
    }
    ok
}

#[inline]
fn needs_typed_format(format: u32, typed_format: u32) -> bool {
    format == DXGI_FORMAT_UNKNOWN || format == typeless_backbuffer_format(typed_format)
}

/// Shared implementation for D3D11 SRV/UAV/RTV creation detours on typeless virtual
/// swap-chain back buffers.
///
/// # Safety
/// `desc`, when non-null, must point to a valid caller-provided descriptor of type `D`.
unsafe fn create_view_with_typed_format<D: Copy>(
    resource: usize,
    desc: *const D,
    allow_msaa: bool,
    format_mut: impl FnOnce(&mut D) -> &mut u32,
    default_desc: impl FnOnce(BackbufferMeta) -> D,
    call_hook: impl FnOnce(*const D) -> i32,
) -> i32 {
    let mut effective = desc;
    let storage;
    if resource != 0
        && let Some(meta) = lookup(resource)
        && (allow_msaa || !meta.is_msaa)
    {
        if desc.is_null() {
            storage = default_desc(meta);
            effective = &storage;
        } else {
            // SAFETY: `desc` is checked non-null and points to a caller-provided `D`.
            let mut copy = unsafe { *desc };
            let fmt = format_mut(&mut copy);
            if needs_typed_format(*fmt, meta.typed_format) {
                *fmt = meta.typed_format;
                storage = copy;
                effective = &storage;
            }
        }
    }
    call_hook(effective)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_srv(
        this: usize,
        resource: usize,
        desc: *const SrvDesc,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Forwarding caller-provided ABI arguments to the shared helper.
        unsafe {
            create_view_with_typed_format(
                resource,
                desc,
                true,
                |d| &mut d.format,
                |meta| SrvDesc {
                    format: meta.typed_format,
                    dimension: if meta.is_msaa {
                        D3D11_DIMENSION_TEXTURE2DMS
                    } else {
                        D3D11_DIMENSION_TEXTURE2D
                    },
                    most_detailed_mip: 0,
                    mip_levels: if meta.is_msaa { 0 } else { 1 },
                    pad: [0; 2],
                },
                |effective| {
                    SRV_HOOK.call_or(E_FAIL, |hook| {
                        // Forwarding to the original `CreateShaderResourceView` with
                        // either the caller's `desc` or our stack-local `storage`.
                        hook.call(this, resource, effective, out)
                    })
                },
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_uav(
        this: usize,
        resource: usize,
        desc: *const UavDesc,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Forwarding caller-provided ABI arguments to the shared helper.
        unsafe {
            create_view_with_typed_format(
                resource,
                desc,
                false,
                |d| &mut d.format,
                |meta| UavDesc {
                    format: meta.typed_format,
                    dimension: D3D11_DIMENSION_TEXTURE2D,
                    mip_slice: 0,
                    pad: [0; 2],
                },
                |effective| {
                    UAV_HOOK.call_or(E_FAIL, |hook| {
                        // Forwarding to the original `CreateUnorderedAccessView` with
                        // either the caller's `desc` or our stack-local `storage`.
                        hook.call(this, resource, effective, out)
                    })
                },
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_rtv(
        this: usize,
        resource: usize,
        desc: *const RtvDesc,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Forwarding caller-provided ABI arguments to the shared helper.
        unsafe {
            create_view_with_typed_format(
                resource,
                desc,
                true,
                |d| &mut d.format,
                |meta| RtvDesc {
                    format: meta.typed_format,
                    dimension: if meta.is_msaa {
                        D3D11_DIMENSION_TEXTURE2DMS
                    } else {
                        D3D11_DIMENSION_TEXTURE2D
                    },
                    mip_slice: 0,
                    pad: [0; 2],
                },
                |effective| {
                    RTV_HOOK.call_or(E_FAIL, |hook| {
                        // Forwarding to the original `CreateRenderTargetView` with
                        // either the caller's `desc` or our stack-local `storage`.
                        hook.call(this, resource, effective, out)
                    })
                },
            )
        }
    }
}
