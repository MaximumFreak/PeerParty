//! DNS lookup hooks. The hostname is the thing phase 0 has to record: which
//! online services the game actually contacts. Lookups are unchanged, except that
//! in a game started through PeerParty the hosts of the services in hub/mod.rs `DNS`
//! resolve elsewhere: PlayFab's, Unity's, Demonware's and Xbox Live's to PeerParty's
//! local HTTPS server (https/), Photon Cloud's to the LAN's Photon servers (photon/):
//! the lookup runs on that address's text instead (getaddrinfo, GetAddrInfoW,
//! GetAddrInfoExA/W, gethostbyname), or for DnsQuery_A/W and DnsQueryEx, an A record
//! with that address is the answer (made by dnsapi's own DnsRecordCopyEx, so the game
//! frees it as it frees any), and an AAAA query gets none.

use peerparty_core::sync::traced::Mutex;
use std::sync::OnceLock;

use crate::log;
use crate::sys::detour::{DetourSlot, RewrapSlot};
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::pe::Export;
use crate::sys::read;
use crate::sys::win::LastErrorGuard;

mod hooks;
mod records;

#[cfg(test)]
use hooks::ghbn_lookup_host;
use hooks::{
    detour_dnsa, detour_dnsex, detour_dnsw, detour_gai, detour_gai_outer, detour_gaiexa,
    detour_gaiexw, detour_gaiexw_outer, detour_gaiw, detour_gaiw_outer, detour_ghbn,
};
#[cfg(test)]
use records::{
    AF_INET, DNS_TYPE_A, DNS_TYPE_AAAA, HostEnt, a_record, extract_dns_record_v4s,
    extract_hostent_v4s,
};
use records::{CHARSET_ANSI, CHARSET_UNICODE, DnsRecord, note_resolved_v4};
use records::{DnsQueryRequest, DnsQueryResult, dns_answer, dns_probe_answer, note_dns_records};

type GetAddrInfoA =
    unsafe extern "system" fn(*const i8, *const i8, *const core::ffi::c_void, *mut *mut u8) -> i32;
type GetAddrInfoW = unsafe extern "system" fn(
    *const u16,
    *const u16,
    *const core::ffi::c_void,
    *mut *mut u8,
) -> i32;
type GetAddrInfoExW = unsafe extern "system" fn(
    *const u16,
    *const u16,
    u32,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    *mut *mut u8,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;
type DnsQueryA = unsafe extern "system" fn(
    *const i8,
    u16,
    u32,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;
type DnsQueryW = unsafe extern "system" fn(
    *const u16,
    u16,
    u32,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;

type GetAddrInfoExA = unsafe extern "system" fn(
    *const i8,
    *const i8,
    u32,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    *mut *mut u8,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;
type GetHostByName = unsafe extern "system" fn(*const i8) -> *mut u8;
type DnsQueryEx = unsafe extern "system" fn(
    *const DnsQueryRequest,
    *mut DnsQueryResult,
    *mut core::ffi::c_void,
) -> i32;
type RecordCopyEx = unsafe extern "system" fn(*const DnsRecord, u32, u32) -> *mut DnsRecord;

type InternedTexts = Vec<(String, &'static std::ffi::CStr, &'static [u16])>;

/// Armed Winsock / `dnsapi` detours (`DetourSlot`) and `DnsRecordCopyEx` handle (`OnceLock`,
/// write-once at attach, lock-free on read).
struct DnsHooks {
    gai: RewrapSlot<GetAddrInfoA>,
    gaiw: RewrapSlot<GetAddrInfoW>,
    gaiexw: RewrapSlot<GetAddrInfoExW>,
    dnsa: DetourSlot<DnsQueryA>,
    dnsw: DetourSlot<DnsQueryW>,
    gaiexa: DetourSlot<GetAddrInfoExA>,
    ghbn: DetourSlot<GetHostByName>,
    dnsex: DetourSlot<DnsQueryEx>,
    /// dnsapi's DnsRecordCopyEx, which allocates a record the way DnsRecordListFree frees.
    record_copy: OnceLock<RecordCopyEx>,
}

impl DnsHooks {
    const fn new() -> Self {
        Self {
            gai: RewrapSlot::new(),
            gaiw: RewrapSlot::new(),
            gaiexw: RewrapSlot::new(),
            dnsa: DetourSlot::new(),
            dnsw: DetourSlot::new(),
            gaiexa: DetourSlot::new(),
            ghbn: DetourSlot::new(),
            dnsex: DetourSlot::new(),
            record_copy: OnceLock::new(),
        }
    }
}

/// Consolidated runtime state for DNS redirect string interning.
///
/// Lock discipline:
/// - `texts` is a leaf traced mutex (`LockLevel::Net`) acquired only briefly to look up
///   or insert interned redirect IP strings; never hold it across Winsock or `dnsapi` calls.
struct DnsState {
    texts: Mutex<InternedTexts>,
}

impl DnsState {
    const fn new() -> Self {
        Self {
            texts: Mutex::new("dns.texts", Vec::new()),
        }
    }
}

static HOOKS: DnsHooks = DnsHooks::new();
static STATE: DnsState = DnsState::new();

pub(crate) struct DnsHttpsHooks {
    pub server: fn() -> Option<std::net::Ipv4Addr>,
    pub offline_probe: fn(&str) -> Option<String>,
}

static HTTPS_HOOKS: OnceLock<DnsHttpsHooks> = OnceLock::new();

pub(crate) fn register_https_hooks(hooks: DnsHttpsHooks) {
    if HTTPS_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: net::dns::register_https_hooks called more than once; ignoring duplicate"
        );
    }
}

fn offline_probe_redirect(host: &str) -> Option<String> {
    if BYPASS.with(|b| b.get()) || crate::net::skip("dns") {
        return None;
    }
    (HTTPS_HOOKS.get()?.offline_probe)(host)
}

pub fn attach_winsock(exports: &[Export]) -> usize {
    let mut n = 0;
    n += hook_one(exports, "getaddrinfo", |addr| {
        // SAFETY: `addr` is the `getaddrinfo` export matching `GetAddrInfoA`'s signature.
        let target: GetAddrInfoA = unsafe { std::mem::transmute(addr) };
        HOOKS.gai.arm(target, detour_gai, "dns", "getaddrinfo")
    });
    n += hook_one(exports, "GetAddrInfoW", |addr| {
        // SAFETY: `addr` is the `GetAddrInfoW` export matching `GetAddrInfoW`'s signature.
        let target: GetAddrInfoW = unsafe { std::mem::transmute(addr) };
        HOOKS.gaiw.arm(target, detour_gaiw, "dns", "GetAddrInfoW")
    });
    n += hook_one(exports, "GetAddrInfoExW", |addr| {
        // SAFETY: `addr` is the `GetAddrInfoExW` export matching `GetAddrInfoExW`'s signature.
        let target: GetAddrInfoExW = unsafe { std::mem::transmute(addr) };
        HOOKS
            .gaiexw
            .arm(target, detour_gaiexw, "dns", "GetAddrInfoExW")
    });
    n += hook_one(exports, "GetAddrInfoExA", |addr| {
        // SAFETY: `addr` is the `GetAddrInfoExA` export matching `GetAddrInfoExA`'s signature.
        let target: GetAddrInfoExA = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.gaiexa, target, detour_gaiexa, "GetAddrInfoExA")
    });
    n += hook_one(exports, "gethostbyname", |addr| {
        // SAFETY: `addr` is the `gethostbyname` export matching `GetHostByName`'s signature.
        let target: GetHostByName = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.ghbn, target, detour_ghbn, "gethostbyname")
    });
    n
}

pub fn attach_dnsapi(exports: &[Export]) -> usize {
    let mut n = 0;
    n += hook_one(exports, "DnsQuery_A", |addr| {
        // SAFETY: `addr` is the `DnsQuery_A` export matching `DnsQueryA`'s signature.
        let target: DnsQueryA = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.dnsa, target, detour_dnsa, "DnsQuery_A")
    });
    n += hook_one(exports, "DnsQuery_W", |addr| {
        // SAFETY: `addr` is the `DnsQuery_W` export matching `DnsQueryW`'s signature.
        let target: DnsQueryW = unsafe { std::mem::transmute(addr) };
        arm(&HOOKS.dnsw, target, detour_dnsw, "DnsQuery_W")
    });
    if let Some(e) = exports.iter().find(|e| e.name == "DnsRecordCopyEx") {
        let _ = HOOKS
            .record_copy
            // SAFETY: `e.addr` is the `DnsRecordCopyEx` export matching `RecordCopyEx`'s signature.
            .set(unsafe { std::mem::transmute::<*const (), RecordCopyEx>(e.addr) });
    }
    // Windows 8 and later.
    if exports.iter().any(|e| e.name == "DnsQueryEx") {
        n += hook_one(exports, "DnsQueryEx", |addr| {
            // SAFETY: `addr` is the `DnsQueryEx` export matching `DnsQueryEx`'s signature.
            let target: DnsQueryEx = unsafe { std::mem::transmute(addr) };
            arm(&HOOKS.dnsex, target, detour_dnsex, "DnsQueryEx")
        });
    }
    n
}

fn hook_one(exports: &[Export], name: &str, install: impl FnOnce(*const ()) -> bool) -> usize {
    crate::sys::detour::hook_one(exports, "dns", name, install)
}

fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm(target, detour, "dns", label)
}

pub use crate::service_types::DnsService;

static SERVICES: OnceLock<&'static [&'static DnsService]> = OnceLock::new();

/// Registers the static DNS service table once from `hub::init_tables`.
pub(crate) fn register_services(services: &'static [&'static DnsService]) {
    if SERVICES.set(services).is_err() {
        crate::log!(
            "warning: net::dns::register_services called more than once; ignoring duplicate"
        );
    }
}

fn services() -> &'static [&'static DnsService] {
    SERVICES.get().copied().unwrap_or(&[])
}

fn strip_peer_ip_port_with(host: &str, routes_vlan: bool) -> Option<String> {
    let addr: std::net::SocketAddrV4 = host.trim().parse().ok()?;
    if addr.port() == 0 {
        return None;
    }
    let ip = *addr.ip();
    (peerparty_core::fwd::is_stand_in(ip) || (routes_vlan && peerparty_core::fwd::is_vlan_ip(ip)))
        .then(|| ip.to_string())
}

/// Strips the `:port` suffix when an actively routed PeerParty virtual address
/// (`198.18.0.0/15` stand-in, or `10.240.0.0/12` when virtual LAN / RFC 1918 stand-in
/// mode is active) is pasted into a host-only address field.
fn strip_peer_ip_port(host: &str) -> Option<String> {
    strip_peer_ip_port_with(
        host,
        crate::net::vlan::active() || crate::net::ipfwd::routes_vlan_ip(),
    )
}

/// Where a lookup of `host` goes instead: the first service in `services()` whose
/// host it is and that redirects it (PeerParty's web stand-ins on its HTTPS server, or
/// the copy of PeerParty on the LAN that hosts Photon's servers), this slot's virtual
/// LAN IP when a split-screen copy looks up its own hostname, or a bare PeerParty
/// virtual IP when `IP:port` is pasted into a host-only address field.
/// Returns `(ip, is_peer_ip_port)`.
fn redirect_kind(host: &str) -> Option<(String, bool)> {
    if BYPASS.with(|b| b.get()) {
        return None;
    }
    if let Some(ip) = crate::net::vlan::local_dns_ip(host) {
        return Some((ip, false));
    }
    if let Some(ip) = strip_peer_ip_port(host) {
        return Some((ip, true));
    }
    if crate::net::skip("dns") {
        return None;
    }
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let ip = services()
        .iter()
        .filter(|s| (s.is_host)(&h))
        .find_map(|s| {
            // A service the player turned off for this game: the overlay says what that costs.
            if crate::net::enabled() {
                crate::net::needed_but_off(s.layer);
            }
            (s.redirect)(host)
        })?;
    Some((ip, false))
}

fn redirect(host: &str) -> Option<String> {
    redirect_kind(host).map(|(ip, _)| ip)
}

/// Whether a lookup of `host` comes to PeerParty's own HTTPS server (https/), so a
/// connection to it reaches PeerParty's certificate. It's the same answer the lookup
/// itself will get (and, like it, may start the server).
pub fn answered_here(host: &str) -> bool {
    let Some(to) = redirect(host) else {
        return false;
    };
    let Some(hooks) = HTTPS_HOOKS.get() else {
        return false;
    };
    (hooks.server)().is_some_and(|ip| to.parse::<std::net::Ipv4Addr>() == Ok(ip))
}

/// Whether `host` is redirected by PeerParty (local HTTPS stand-in, LAN Photon, or vLAN).
pub fn is_redirected(host: &str) -> bool {
    redirect(host).is_some()
}

/// Re-wraps Winsock DNS exports if a later module overwrote PeerParty's prologues.
pub fn rewrap_patched() -> usize {
    let a = HOOKS
        .gai
        .rewrap_if_overwritten(detour_gai_outer, "dns", "getaddrinfo");
    let b = HOOKS
        .gaiw
        .rewrap_if_overwritten(detour_gaiw_outer, "dns", "GetAddrInfoW");
    let c = HOOKS
        .gaiexw
        .rewrap_if_overwritten(detour_gaiexw_outer, "dns", "GetAddrInfoExW");
    usize::from(a) + usize::from(b) + usize::from(c)
}

/// Whether `host` is one of a service PeerParty stands in for, answered here or not.
pub fn is_service_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    services().iter().any(|s| (s.is_host)(&h))
}

thread_local! {
    /// Set on PeerParty's own threads whose lookups must reach the real hosts (modes.rs).
    static BYPASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// This thread's lookups are never redirected.
pub fn bypass_this_thread() {
    BYPASS.with(|b| b.set(true));
}

/// Cap on interned redirect strings kept in [`DnsState::texts`].
const MAX_INTERNED_TEXTS: usize = 128;

fn intern_in(
    t: &mut InternedTexts,
    ip: String,
    cap: usize,
) -> Option<(&'static std::ffi::CStr, &'static [u16])> {
    if let Some((_, a, w)) = t.iter().find(|(s, _, _)| *s == ip) {
        return Some((a, w));
    }
    if t.len() >= cap {
        log::throttled_key(("dns", "texts-cap"), 1, |n| {
            log!("dns intern table full ({cap}), refusing new redirect ip n={n}");
        });
        return None;
    }
    let cstr = std::ffi::CString::new(ip.clone()).ok()?;
    let a: &'static std::ffi::CStr = Box::leak(cstr.into_boxed_c_str());
    let w: &'static [u16] = Box::leak(crate::sys::win::wide(&ip).into_boxed_slice());
    t.push((ip, a, w));
    Some((a, w))
}

/// Each redirect address as a C string and a wide string, kept for the whole run so
/// lookups that finish later can keep pointing at it (bounded to [`MAX_INTERNED_TEXTS`]).
fn interned(ip: String) -> Option<(&'static std::ffi::CStr, &'static [u16])> {
    let mut t = lock_ordered(&STATE.texts, LockLevel::Net, "dns.texts");
    intern_in(&mut t, ip, MAX_INTERNED_TEXTS)
}

enum RedirectBuf<C> {
    Static(*const C),
    Owned(Vec<C>),
}

impl<C: Copy> RedirectBuf<C> {
    fn as_ptr(&self) -> *const C {
        match self {
            Self::Static(p) => *p,
            Self::Owned(v) => v.as_ptr(),
        }
    }
}

fn resolve_redirect<C: DnsChar>(host: &str, synchronous: bool) -> Option<RedirectBuf<C>> {
    let (ip, is_peer_ip_port) = redirect_kind(host)?;
    if is_peer_ip_port && synchronous {
        return C::owned_buf(&ip).map(RedirectBuf::Owned);
    }
    let (a, w) = interned(ip)?;
    Some(RedirectBuf::Static(C::static_ptr(a, w)))
}

fn probe_a(host: &str) -> Option<*const i8> {
    Some(interned(offline_probe_redirect(host)?)?.0.as_ptr())
}

fn probe_w(host: &str) -> Option<*const u16> {
    Some(interned(offline_probe_redirect(host)?)?.1.as_ptr())
}

fn host_a(p: *const i8) -> String {
    if p.is_null() {
        "-".into()
    } else {
        read::cstr(p as usize).unwrap_or_else(|| "?".into())
    }
}

fn host_w(p: *const u16) -> String {
    if p.is_null() {
        "-".into()
    } else {
        read::wstr(p as usize).unwrap_or_else(|| "?".into())
    }
}

trait DnsChar: Copy {
    const CHARSET: u32;
    fn read_host(p: *const Self) -> String;
    fn static_ptr(a: &'static std::ffi::CStr, w: &'static [u16]) -> *const Self;
    fn owned_buf(ip: &str) -> Option<Vec<Self>>;
    fn probe_ptr(host: &str) -> Option<*const Self>;
}

impl DnsChar for i8 {
    const CHARSET: u32 = CHARSET_ANSI;
    fn read_host(p: *const Self) -> String {
        host_a(p)
    }
    fn static_ptr(a: &'static std::ffi::CStr, _w: &'static [u16]) -> *const Self {
        a.as_ptr()
    }
    fn owned_buf(ip: &str) -> Option<Vec<Self>> {
        let c = std::ffi::CString::new(ip).ok()?;
        Some(
            c.into_bytes_with_nul()
                .into_iter()
                .map(|b| b as i8)
                .collect(),
        )
    }
    fn probe_ptr(host: &str) -> Option<*const Self> {
        probe_a(host)
    }
}

impl DnsChar for u16 {
    const CHARSET: u32 = CHARSET_UNICODE;
    fn read_host(p: *const Self) -> String {
        host_w(p)
    }
    fn static_ptr(_a: &'static std::ffi::CStr, w: &'static [u16]) -> *const Self {
        w.as_ptr()
    }
    fn owned_buf(ip: &str) -> Option<Vec<Self>> {
        Some(crate::sys::win::wide(ip))
    }
    fn probe_ptr(host: &str) -> Option<*const Self> {
        probe_w(host)
    }
}

fn redact_addrinfos_for_log(addrs: &str) -> String {
    if addrs.is_empty() {
        return String::new();
    }
    addrs
        .split(',')
        .map(|raw| {
            let s = raw.trim();
            match s.parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(ip))
                    if ip.is_loopback()
                        || ip.is_private()
                        || ip.is_link_local()
                        || ip.is_unspecified()
                        || peerparty_core::fwd::is_stand_in(ip)
                        || peerparty_core::fwd::is_vlan_ip(ip) =>
                {
                    s.to_string()
                }
                Ok(std::net::IpAddr::V6(ip))
                    if ip.is_loopback()
                        || ip.is_unique_local()
                        || ip.is_unicast_link_local()
                        || ip.is_unspecified() =>
                {
                    s.to_string()
                }
                Ok(_) => "<redacted>".to_string(),
                Err(_) => s.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// # Safety
///
/// `node`, `service`, and `result` (when non-null) must be valid pointers for the
/// lifetime of the underlying `getaddrinfo`/`GetAddrInfoW` call.
unsafe fn gai_impl<C: DnsChar>(
    label: &'static str,
    node: *const C,
    service: *const C,
    result: *mut *mut u8,
    mut call: impl FnMut(*const C) -> i32,
) -> i32 {
    let host = C::read_host(node);
    let service_name = C::read_host(service);
    let redirected = if node.is_null() {
        None
    } else {
        resolve_redirect::<C>(&host, true)
    };
    let mut rc = call(redirected.as_ref().map_or(node, RedirectBuf::as_ptr));
    if rc != 0
        && redirected.is_none()
        && !node.is_null()
        && let Some(probe) = C::probe_ptr(&host)
    {
        rc = call(probe);
    }
    let _err = LastErrorGuard::new();
    let addrs = if rc == 0 && !result.is_null() {
        // SAFETY: `result` is non-null and `call` succeeded, initializing `*result`.
        read::addrinfos(unsafe { *result } as *const u8, read::ADDRINFO_NEXT)
    } else {
        String::new()
    };
    note_resolved_v4(&addrs);
    log::throttled_key((label, &host), 4, |n| {
        let shown = redact_addrinfos_for_log(&addrs);
        log!("{label} n={n} host={host} service={service_name} -> {rc} {shown}");
    });
    rc
}

/// # Safety
///
/// `name`, `service`, `result`, and `overlapped` (when non-null) must be valid pointers
/// for the lifetime of the underlying `GetAddrInfoEx*` call.
unsafe fn gaiex_impl<C: DnsChar>(
    label: &'static str,
    name: *const C,
    service: *const C,
    result: *mut *mut u8,
    overlapped: *mut core::ffi::c_void,
    mut call: impl FnMut(*const C) -> i32,
) -> i32 {
    let host = C::read_host(name);
    let service_name = C::read_host(service);
    let redirected = if name.is_null() {
        None
    } else {
        resolve_redirect::<C>(&host, overlapped.is_null())
    };
    let mut rc = call(redirected.as_ref().map_or(name, RedirectBuf::as_ptr));
    if rc != 0
        && redirected.is_none()
        && overlapped.is_null()
        && !name.is_null()
        && let Some(probe) = C::probe_ptr(&host)
    {
        rc = call(probe);
    }
    let _err = LastErrorGuard::new();
    // Overlapped lookups complete later; the addresses aren't filled in yet.
    let addrs = if rc == 0 && overlapped.is_null() && !result.is_null() {
        // SAFETY: `result` is non-null and synchronous `call` succeeded, initializing `*result`.
        read::addrinfos(unsafe { *result } as *const u8, read::ADDRINFOEX_NEXT)
    } else {
        String::new()
    };
    note_resolved_v4(&addrs);
    log::throttled_key((label, &host), 4, |n| {
        let shown = redact_addrinfos_for_log(&addrs);
        log!("{label} n={n} host={host} service={service_name} -> {rc} {shown}");
    });
    rc
}

/// # Safety
///
/// `name` and `results` (when non-null) must be valid pointers for the underlying
/// `DnsQuery_*` call; `results` must be writable when non-null.
unsafe fn dns_query_impl<C: DnsChar>(
    label: &'static str,
    name: *const C,
    ty: u16,
    results: *mut *mut core::ffi::c_void,
    call: impl FnOnce() -> i32,
) -> i32 {
    let host = C::read_host(name);
    if !name.is_null()
        && !results.is_null()
        && let Some(answer) = dns_answer(&host, ty, name.cast(), C::CHARSET)
    {
        log!("{label} host={host} type={ty} -> answered here");
        return match answer {
            Ok(r) => {
                // SAFETY: Caller guarantees `results` is a valid writable out-pointer.
                unsafe { *results = r.cast() };
                0
            }
            Err(code) => {
                // SAFETY: Caller guarantees `results` is a valid writable out-pointer.
                unsafe { *results = std::ptr::null_mut() };
                code
            }
        };
    }
    let rc = call();
    let _err = LastErrorGuard::new();
    if rc != 0
        && !name.is_null()
        && !results.is_null()
        && let Some(answer) = dns_probe_answer(&host, ty, name.cast(), C::CHARSET)
    {
        return match answer {
            Ok(r) => {
                // SAFETY: Caller guarantees `results` is a valid writable out-pointer.
                unsafe { *results = r.cast() };
                0
            }
            Err(code) => {
                // SAFETY: Caller guarantees `results` is a valid writable out-pointer.
                unsafe { *results = std::ptr::null_mut() };
                code
            }
        };
    }
    if rc == 0 && !results.is_null() {
        // SAFETY: `results` is non-null and `call` succeeded, initializing `*results`.
        note_dns_records(unsafe { *results }.cast());
    }
    log::throttled_key((label, &host, &ty), 4, |n| {
        log!("{label} n={n} host={host} type={ty} -> {rc}");
    });
    rc
}

#[cfg(test)]
#[path = "dns_tests.rs"]
mod tests;
