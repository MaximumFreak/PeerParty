//! GFWL protected buffers (`XLivePBuffer*`) and XNet address/key/QoS state.

use peerparty_core::sync::traced;
use std::collections::HashMap;
use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::Cryptography::BCryptGenRandom;
use windows_sys::Win32::System::Threading::SetEvent;

use super::{
    E_INVALIDARG, ERROR_SUCCESS, XNET_GET_XNADDR_ETHERNET, XNET_GET_XNADDR_ONLINE,
    XNET_GET_XNADDR_STATIC, XNET_XNKID_MASK, XNET_XNKID_SYSTEM_LINK_XPLAT, get_system_link_port,
    local_xuid,
};
use crate::gfwl::lock_sdk;

// --- Protected Buffers ------------------------------------------------------------------

/// Maximum aggregate bytes allocated across all active protected buffers (256 MiB).
const MAX_TOTAL_PBUFFER_BYTES: usize = 256 << 20;

#[derive(Default)]
struct PBufferStore {
    map: HashMap<usize, Vec<u8>>,
    total_bytes: usize,
}

static PBUFFERS: LazyLock<traced::Mutex<PBufferStore>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.pbuffers", Default::default()));

/// Allocates a tracked protected buffer of `size` payload bytes (plus 4-byte length prefix).
///
/// # Safety
/// - If `out_ptr` is non-null, it must be valid for a `*mut u8` write.
pub unsafe fn pbuffer_alloc(size: u32, out_ptr: *mut *mut u8) -> u32 {
    const MAX_PBUFFER_SIZE: u32 = 64 * 1024 * 1024;
    const MAX_PBUFFERS: usize = 4096;
    if out_ptr.is_null() || size > MAX_PBUFFER_SIZE {
        return E_INVALIDARG;
    }
    let Some(total) = (size as usize).checked_add(4) else {
        return E_INVALIDARG;
    };
    let mut store = lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
    if store.map.len() >= MAX_PBUFFERS
        || store.total_bytes.saturating_add(total) > MAX_TOTAL_PBUFFER_BYTES
    {
        return E_INVALIDARG;
    }
    let mut buf = vec![0u8; total];
    if let Some(hdr) = buf.get_mut(..4) {
        hdr.copy_from_slice(&size.to_le_bytes());
    }
    let ptr = buf.as_mut_ptr();
    let key = ptr as usize;
    store.total_bytes = store.total_bytes.saturating_add(total);
    store.map.insert(key, buf);
    drop(store);
    // SAFETY: `out_ptr` was checked non-null and caller guarantees it is writable.
    unsafe { out_ptr.write_unaligned(ptr) };
    ERROR_SUCCESS
}

pub fn pbuffer_free(ptr: *mut u8) -> u32 {
    if !ptr.is_null() {
        let mut store = lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
        if let Some(removed) = store.map.remove(&(ptr as usize)) {
            store.total_bytes = store.total_bytes.saturating_sub(removed.len());
        }
    }
    ERROR_SUCCESS
}

fn pbuffer_range(buf_len: usize, offset: u32, size: u32) -> Option<std::ops::Range<usize>> {
    let start = (offset as usize).checked_add(4)?;
    let end = start.checked_add(size as usize)?;
    (end <= buf_len).then_some(start..end)
}

/// Copies `size` bytes from protected buffer `ptr` at `offset` into `dst`.
///
/// # Safety
/// - If `dst` is non-null, it must be valid for writes of at least `size` bytes.
pub unsafe fn pbuffer_get_bytes(ptr: *mut u8, offset: u32, dst: *mut u8, size: u32) -> u32 {
    let store = lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
    let Some(buf) = store.map.get(&(ptr as usize)) else {
        return E_INVALIDARG;
    };
    let Some(range) = pbuffer_range(buf.len(), offset, size) else {
        return E_INVALIDARG;
    };
    if dst.is_null() {
        return E_INVALIDARG;
    }
    let Some(slice) = buf.get(range) else {
        return E_INVALIDARG;
    };
    // SAFETY: `range` is bounds-checked within `buf`, and caller guarantees `dst` has `size` writable bytes.
    unsafe { std::ptr::copy_nonoverlapping(slice.as_ptr(), dst, size as usize) };
    ERROR_SUCCESS
}

/// Copies `size` bytes from `src` into protected buffer `ptr` at `offset`.
///
/// # Safety
/// - If `src` is non-null, it must be valid for reads of at least `size` bytes.
pub unsafe fn pbuffer_set_bytes(ptr: *mut u8, offset: u32, src: *const u8, size: u32) -> u32 {
    let mut store = lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
    let Some(buf) = store.map.get_mut(&(ptr as usize)) else {
        return E_INVALIDARG;
    };
    let Some(range) = pbuffer_range(buf.len(), offset, size) else {
        return E_INVALIDARG;
    };
    if src.is_null() {
        return E_INVALIDARG;
    }
    let Some(slice) = buf.get_mut(range) else {
        return E_INVALIDARG;
    };
    // SAFETY: `range` is bounds-checked within `buf`, and caller guarantees `src` has `size` readable bytes.
    unsafe { std::ptr::copy_nonoverlapping(src, slice.as_mut_ptr(), size as usize) };
    ERROR_SUCCESS
}

// --- XNet -------------------------------------------------------------------------------

pub const WSAEINVAL: i32 = 10022;

type XnetAddrMap = HashMap<u32, ([u8; 36], [u8; 8])>;

static XNET_ADDRS: LazyLock<traced::Mutex<XnetAddrMap>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.xnet_addrs", Default::default()));
static XNET_QOS: LazyLock<traced::Mutex<HashMap<usize, Vec<u8>>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.xnet_qos", Default::default()));

/// XNADDR is 36 bytes:
///   +0: ina (4), +4: inaOnline (4), +8: wPortOnline (2, big-endian),
///   +10: abEnet (6), +16: abOnline (20)
pub fn fill_xnaddr(dst: *mut u8, ip: Ipv4Addr, id: u64) -> u32 {
    if dst.is_null() {
        return 0;
    }
    let octets = ip.octets();
    let port = get_system_link_port();
    // SAFETY: Non-null `dst` is required by the XNet ABI to be a writable 36-byte `XNADDR`.
    unsafe {
        std::ptr::write_bytes(dst, 0, 36);
        std::ptr::copy_nonoverlapping(octets.as_ptr(), dst, 4);
        std::ptr::copy_nonoverlapping(octets.as_ptr(), dst.add(4), 4);
        dst.add(8).cast::<u16>().write_unaligned(port.to_be());
        let id_bytes = id.to_le_bytes();
        std::ptr::copy_nonoverlapping(id_bytes.as_ptr(), dst.add(10), 6);
        std::ptr::copy_nonoverlapping(id_bytes.as_ptr(), dst.add(16), 8);
    }
    XNET_GET_XNADDR_STATIC | XNET_GET_XNADDR_ETHERNET | XNET_GET_XNADDR_ONLINE
}

/// Fills an optional 8-byte `XNKID` and 16-byte `XNKEY` using the OS CSPRNG.
///
/// # Safety
/// - If `pxnkid` is non-null, it must be valid for writes of 8 bytes.
/// - If `pxnkey` is non-null, it must be valid for writes of 16 bytes.
pub unsafe fn create_key(pxnkid: *mut u8, pxnkey: *mut u8) -> i32 {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    if !pxnkid.is_null() {
        // SAFETY: Caller guarantees non-null `pxnkid` has 8 writable bytes.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                pxnkid,
                8,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            crate::log!("gfwl: BCryptGenRandom(pxnkid) failed: {status:#x}");
            return WSAEINVAL;
        }
        // SAFETY: Same 8-byte writable `pxnkid` buffer.
        let first = unsafe { pxnkid.read() };
        // SAFETY: Same 8-byte writable `pxnkid` buffer.
        unsafe { pxnkid.write((first & !XNET_XNKID_MASK) | XNET_XNKID_SYSTEM_LINK_XPLAT) };
    }
    if !pxnkey.is_null() {
        // SAFETY: Caller guarantees non-null `pxnkey` has 16 writable bytes.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                pxnkey,
                16,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            crate::log!("gfwl: BCryptGenRandom(pxnkey) failed: {status:#x}");
            return WSAEINVAL;
        }
    }
    0
}

/// Allocates a 32-bit `XNQOS` block reporting immediate low-latency connectivity for
/// `count` targets and signals `event` when non-null.
///
/// # Safety
/// - If `out_qos` is non-null, it must be valid for a `*mut c_void` write.
/// - If `event` is non-null, it must be a valid Win32 event handle.
pub unsafe fn qos_lookup(count: u32, event: HANDLE, out_qos: *mut *mut c_void) -> i32 {
    if out_qos.is_null() {
        return WSAEINVAL;
    }
    let n = count.min(64) as usize;
    // XNQOS header: cxnqos (4), cxnqosPending (4), then n * XNQOSINFO (24 bytes each on x86).
    const INFO_SIZE: usize = 24;
    let total = 8 + n.max(1) * INFO_SIZE;
    let mut buf = vec![0u8; total];
    if let Some(dst) = buf.get_mut(0..4) {
        dst.copy_from_slice(&(n as u32).to_le_bytes());
    }
    if let Some(dst) = buf.get_mut(4..8) {
        dst.copy_from_slice(&0u32.to_le_bytes()); // cxnqosPending = 0
    }
    for i in 0..n {
        let o = 8 + i * INFO_SIZE;
        if let Some(entry) = buf.get_mut(o..o + INFO_SIZE) {
            if let Some(flags) = entry.get_mut(0) {
                *flags = 0x01 | 0x02; // XNET_XNQOSINFO_COMPLETE | XNET_XNQOSINFO_TARGET_CONTACTED
            }
            if let Some(dst) = entry.get_mut(2..4) {
                dst.copy_from_slice(&4u16.to_le_bytes()); // cProbesXmit
            }
            if let Some(dst) = entry.get_mut(4..6) {
                dst.copy_from_slice(&4u16.to_le_bytes()); // cProbesRecv
            }
            if let Some(dst) = entry.get_mut(12..14) {
                dst.copy_from_slice(&1u16.to_le_bytes()); // wRttMinInMsecs
            }
            if let Some(dst) = entry.get_mut(14..16) {
                dst.copy_from_slice(&1u16.to_le_bytes()); // wRttMedInMsecs
            }
            if let Some(dst) = entry.get_mut(16..20) {
                dst.copy_from_slice(&1_000_000u32.to_le_bytes()); // dwUpBitsPerSec
            }
            if let Some(dst) = entry.get_mut(20..24) {
                dst.copy_from_slice(&1_000_000u32.to_le_bytes()); // dwDnBitsPerSec
            }
        }
    }
    let ptr = buf.as_mut_ptr().cast::<c_void>();
    {
        let mut map = lock_sdk(&XNET_QOS, "gfwl.state.xnet_qos");
        if map.len() >= 256 {
            return WSAEINVAL;
        }
        map.insert(ptr as usize, buf);
    }
    // SAFETY: `out_qos` was checked non-null and caller guarantees it is writable.
    unsafe { out_qos.write_unaligned(ptr) };
    if !event.is_null() {
        // SAFETY: Caller guarantees non-null `event` is a valid Win32 event handle.
        unsafe { SetEvent(event) };
    }
    0
}

pub fn qos_release(qos: *mut c_void) -> i32 {
    if !qos.is_null() {
        lock_sdk(&XNET_QOS, "gfwl.state.xnet_qos").remove(&(qos as usize));
    }
    0
}

pub fn fill_title_xnaddr(dst: *mut u8) -> u32 {
    let ip = crate::net::vlan::own_virtual_ip().unwrap_or(Ipv4Addr::LOCALHOST);
    fill_xnaddr(dst, ip, local_xuid())
}

/// Registers an `XNADDR` / optional `XNKID` pair and returns its mapped `IN_ADDR`.
///
/// # Safety
/// - If `pxna` is non-null, it must be valid for reads of 36 bytes.
/// - If `pxnkid` is non-null, it must be valid for reads of 8 bytes.
/// - If `pina` is non-null, it must be valid for a `u32` write.
pub unsafe fn register_xnaddr(pxna: *const u8, pxnkid: *const u8, pina: *mut u32) -> i32 {
    if pxna.is_null() || pina.is_null() {
        return WSAEINVAL;
    }
    let mut raw = [0u8; 36];
    // SAFETY: Caller guarantees non-null `pxna` has 36 readable bytes.
    unsafe { std::ptr::copy_nonoverlapping(pxna, raw.as_mut_ptr(), 36) };
    let mut xnkid = [0u8; 8];
    if !pxnkid.is_null() {
        // SAFETY: Caller guarantees non-null `pxnkid` has 8 readable bytes.
        unsafe { std::ptr::copy_nonoverlapping(pxnkid, xnkid.as_mut_ptr(), 8) };
    }
    let ina_local = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let ina_online = u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let ina = if ina_local != 0 {
        ina_local
    } else if ina_online != 0 {
        ina_online
    } else {
        u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets())
    };
    {
        let mut map = lock_sdk(&XNET_ADDRS, "gfwl.state.xnet_addrs");
        if map.len() < 1024 {
            map.insert(ina, (raw, xnkid));
        } else if let Some(slot) = map.get_mut(&ina) {
            *slot = (raw, xnkid);
        } else {
            return WSAEINVAL;
        }
    }
    // SAFETY: Caller guarantees non-null `pina` is writable for a `u32`.
    unsafe { pina.write_unaligned(ina) };
    0
}

/// Looks up a previously registered `XNADDR` / `XNKID` by `IN_ADDR`.
///
/// # Safety
/// - If `pxna` is non-null, it must be valid for writes of 36 bytes.
/// - If `pxnkid` is non-null, it must be valid for writes of 8 bytes.
pub unsafe fn lookup_xnaddr(ina: u32, pxna: *mut u8, pxnkid: *mut u8) -> i32 {
    let Some((raw, xnkid)) = lock_sdk(&XNET_ADDRS, "gfwl.state.xnet_addrs")
        .get(&ina)
        .copied()
    else {
        return WSAEINVAL;
    };
    if !pxna.is_null() {
        // SAFETY: Caller guarantees non-null `pxna` has 36 writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(raw.as_ptr(), pxna, 36) };
    }
    if !pxnkid.is_null() {
        // SAFETY: Caller guarantees non-null `pxnkid` has 8 writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(xnkid.as_ptr(), pxnkid, 8) };
    }
    0
}

pub fn unregister_inaddr(ina: u32) -> i32 {
    lock_sdk(&XNET_ADDRS, "gfwl.state.xnet_addrs").remove(&ina);
    0
}
