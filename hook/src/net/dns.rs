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

/// DNS_RECORD's head and an A record's data (windns.h): pNext, pName, wType,
/// wDataLength, Flags, dwTtl, dwReserved, then DNS_A_DATA.
#[repr(C)]
struct DnsRecord {
    next: *mut DnsRecord,
    name: *const core::ffi::c_void,
    ty: u16,
    data_len: u16,
    flags: u32,
    ttl: u32,
    reserved: u32,
    ip: u32,
}

/// DNS_QUERY_REQUEST (version 1): what DnsQueryEx is asked.
#[repr(C)]
struct DnsQueryRequest {
    version: u32,
    name: *const u16,
    ty: u16,
    options: u64,
    servers: *mut core::ffi::c_void,
    interface: u32,
    callback: *mut core::ffi::c_void,
    context: *mut core::ffi::c_void,
}

/// DNS_QUERY_RESULT: where DnsQueryEx answers.
#[repr(C)]
struct DnsQueryResult {
    version: u32,
    status: i32,
    options: u64,
    records: *mut DnsRecord,
    reserved: *mut core::ffi::c_void,
}

/// Winsock `HOSTENT` layout (winsock2.h): `h_name`, `h_aliases`, `h_addrtype`,
/// `h_length`, `h_addr_list`.
#[repr(C)]
#[expect(dead_code, reason = "mirrors C ABI Winsock hostent layout")]
struct HostEnt {
    name: *const i8,
    aliases: *const *const i8,
    addrtype: i16,
    length: i16,
    addr_list: *const *const u8,
}

const AF_INET: i16 = 2;

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_AAAA: u16 = 28;
/// DNS_INFO_NO_RECORDS: the name is there, with no records of that type.
const DNS_INFO_NO_RECORDS: i32 = 9501;
const CHARSET_UNICODE: u32 = 1;
const CHARSET_ANSI: u32 = 3;

/// A redirected name's answer to a DnsQuery: Some(Ok(record)) for an A query (the
/// record allocated by dnsapi), Some(Err(code)) for an AAAA one, None to let the query
/// go on as it is (not redirected, another type, or no DnsRecordCopyEx).
fn dns_answer(
    host: &str,
    ty: u16,
    name: *const core::ffi::c_void,
    charset: u32,
) -> Option<Result<*mut DnsRecord, i32>> {
    if ty != DNS_TYPE_A && ty != DNS_TYPE_AAAA {
        return None;
    }
    let ip: std::net::Ipv4Addr = redirect(host)?.parse().ok()?;
    if ty == DNS_TYPE_AAAA {
        return Some(Err(DNS_INFO_NO_RECORDS));
    }
    a_record(*HOOKS.record_copy.get()?, ip, name, charset).map(Ok)
}

/// Offline DNS-failure fallback answer for a speculative BaaS probe.
/// Only probes IPv4 (`DNS_TYPE_A`) queries so healthy IPv4-only hosts whose `AAAA`
/// lookup returns `DNS_INFO_NO_RECORDS` do not pollute `pending_probes`.
fn dns_probe_answer(
    host: &str,
    ty: u16,
    name: *const core::ffi::c_void,
    charset: u32,
) -> Option<Result<*mut DnsRecord, i32>> {
    if ty != DNS_TYPE_A {
        return None;
    }
    let ip: std::net::Ipv4Addr = offline_probe_redirect(host)?.parse().ok()?;
    a_record(*HOOKS.record_copy.get()?, ip, name, charset).map(Ok)
}

fn offline_probe_redirect(host: &str) -> Option<String> {
    if BYPASS.with(|b| b.get()) || crate::net::skip("dns") {
        return None;
    }
    crate::https::learn::try_offline_probe(host)
}

/// An A record for `name` (a string in `charset`) at `ip`, allocated by dnsapi.
fn a_record(
    copy: RecordCopyEx,
    ip: std::net::Ipv4Addr,
    name: *const core::ffi::c_void,
    charset: u32,
) -> Option<*mut DnsRecord> {
    // Section answer (1), the name's character set in bits 3-4.
    let rec = DnsRecord {
        next: std::ptr::null_mut(),
        name,
        ty: DNS_TYPE_A,
        data_len: 4,
        flags: 1 | (charset << 3),
        ttl: 60,
        reserved: 0,
        ip: u32::from_ne_bytes(ip.octets()),
    };
    // SAFETY: `copy` is `dnsapi!DnsRecordCopyEx` and `rec` is a valid initialized `DnsRecord` for the call duration.
    let made = unsafe { copy(&rec, charset, charset) };
    (!made.is_null()).then_some(made)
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

/// A service whose hosts' lookups PeerParty answers (the table: hub/mod.rs `DNS`).
pub struct DnsService {
    /// Its layer (`PEERPARTY_SKIP`, catalog id): when it's turned off for this game, a
    /// lookup of its hosts is noted for the overlay.
    pub layer: &'static str,
    /// Whether a looked-up name (lowercase, no trailing dot) is one of its hosts.
    pub is_host: fn(&str) -> bool,
    /// Where a lookup of `host` goes instead, as an address's text; None leaves it
    /// alone (the service is off for this game, or isn't up).
    pub redirect: fn(&str) -> Option<String>,
}

/// Where a lookup of `host` goes instead: the first service in hub/mod.rs `DNS` whose
/// host it is and that redirects it (PeerParty's web stand-ins on its HTTPS server, or
/// the copy of PeerParty on the LAN that hosts Photon's servers), or this slot's virtual
/// LAN IP when a split-screen copy looks up its own hostname.
fn redirect(host: &str) -> Option<String> {
    if BYPASS.with(|b| b.get()) {
        return None;
    }
    if let Some(ip) = crate::net::vlan::local_dns_ip(host) {
        return Some(ip);
    }
    if crate::net::skip("dns") {
        return None;
    }
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    crate::hub::DNS
        .iter()
        .filter(|s| (s.is_host)(&h))
        .find_map(|s| {
            // A service the player turned off for this game: the overlay says what that costs.
            if crate::net::enabled() {
                crate::net::needed_but_off(s.layer);
            }
            (s.redirect)(host)
        })
}

/// Extracts non-loopback, non-unspecified IPv4 addresses from a `DNS_RECORD` chain.
fn extract_dns_record_v4s(head: *const DnsRecord) -> Vec<std::net::Ipv4Addr> {
    let mut ips = Vec::new();
    let mut cur = head;
    for _ in 0..16 {
        if cur.is_null() || !read::readable(cur as usize, std::mem::size_of::<DnsRecord>()) {
            break;
        }
        // SAFETY: `read::readable` verified at least `size_of::<DnsRecord>()` readable bytes at `cur`.
        let rec = unsafe { cur.read_unaligned() };
        if rec.ty == DNS_TYPE_A && rec.data_len == 4 {
            let ip = std::net::Ipv4Addr::from(rec.ip.to_ne_bytes());
            if !ip.is_loopback() && !ip.is_unspecified() {
                ips.push(ip);
            }
        }
        if rec.next == cur.cast_mut() {
            break;
        }
        cur = rec.next;
    }
    ips
}

/// Records real IPv4 A records returned by `DnsQuery_A`/`DnsQuery_W`/`DnsQueryEx` for the
/// virtual LAN Public Sessions SSRF guard.
fn note_dns_records(head: *const DnsRecord) {
    if head.is_null() || !crate::net::vlan::active() {
        return;
    }
    let ips = extract_dns_record_v4s(head);
    crate::net::vlan::note_dns_ips(&ips);
}

/// Extracts non-loopback, non-unspecified IPv4 addresses from a Winsock `HOSTENT`.
fn extract_hostent_v4s(he: *const u8) -> Vec<std::net::Ipv4Addr> {
    if he.is_null() || !read::readable(he as usize, std::mem::size_of::<HostEnt>()) {
        return Vec::new();
    }
    // SAFETY: `read::readable` verified at least `size_of::<HostEnt>()` readable bytes at `he`.
    let ent = unsafe { he.cast::<HostEnt>().read_unaligned() };
    if ent.addrtype != AF_INET || ent.length != 4 || ent.addr_list.is_null() {
        return Vec::new();
    }
    let mut ips = Vec::new();
    for i in 0..16usize {
        // SAFETY: Pointer arithmetic stays within the `h_addr_list` array terminated by a null pointer and guarded by `read::readable`.
        let slot = unsafe { ent.addr_list.add(i) };
        if !read::readable(slot as usize, std::mem::size_of::<*const u8>()) {
            break;
        }
        // SAFETY: `read::readable` verified pointer-sized readability at `slot`.
        let addr_ptr = unsafe { slot.read_unaligned() };
        if addr_ptr.is_null() || !read::readable(addr_ptr as usize, 4) {
            break;
        }
        // SAFETY: `read::readable` verified 4 readable bytes at `addr_ptr`.
        let octets = unsafe { addr_ptr.cast::<[u8; 4]>().read_unaligned() };
        let ip = std::net::Ipv4Addr::from(octets);
        if !ip.is_loopback() && !ip.is_unspecified() {
            ips.push(ip);
        }
    }
    ips
}

/// Records real IPv4 addresses returned by `gethostbyname` for the virtual LAN Public
/// Sessions SSRF guard.
fn note_hostent(he: *const u8) {
    if he.is_null() || !crate::net::vlan::active() {
        return;
    }
    let ips = extract_hostent_v4s(he);
    crate::net::vlan::note_dns_ips(&ips);
}

/// Records real IPv4 addresses parsed from `read::addrinfos` output for the virtual LAN
/// Public Sessions SSRF guard.
fn note_resolved_v4(addrs: &str) {
    if addrs.is_empty() || !crate::net::vlan::active() {
        return;
    }
    let ips: Vec<std::net::Ipv4Addr> = addrs
        .split(',')
        .filter_map(|p| p.trim().parse::<std::net::Ipv4Addr>().ok())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .collect();
    crate::net::vlan::note_dns_ips(&ips);
}

/// Whether a lookup of `host` comes to PeerParty's own HTTPS server (https/), so a
/// connection to it reaches PeerParty's certificate. It's the same answer the lookup
/// itself will get (and, like it, may start the server).
pub fn answered_here(host: &str) -> bool {
    let Some(to) = redirect(host) else {
        return false;
    };
    crate::https::server().is_some_and(|ip| ip.to_string() == to)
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
    crate::hub::DNS.iter().any(|s| (s.is_host)(&h))
}

thread_local! {
    /// Set on PeerParty's own threads whose lookups must reach the real hosts (modes.rs).
    static BYPASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// This thread's lookups are never redirected.
pub fn bypass_this_thread() {
    BYPASS.with(|b| b.set(true));
}

/// Each redirect address as a C string and a wide string, kept for the whole run so
/// lookups that finish later can keep pointing at it (a handful of addresses at most).
fn interned(ip: String) -> Option<(&'static std::ffi::CStr, &'static [u16])> {
    let mut t = lock_ordered(&STATE.texts, LockLevel::Net, "dns.texts");
    if let Some((_, a, w)) = t.iter().find(|(s, _, _)| *s == ip) {
        return Some((a, w));
    }
    let cstr = std::ffi::CString::new(ip.clone()).ok()?;
    let a: &'static std::ffi::CStr = Box::leak(cstr.into_boxed_c_str());
    let w: &'static [u16] = Box::leak(
        ip.encode_utf16()
            .chain(Some(0))
            .collect::<Vec<u16>>()
            .into_boxed_slice(),
    );
    t.push((ip, a, w));
    Some((a, w))
}

fn redirect_a(host: &str) -> Option<*const i8> {
    Some(interned(redirect(host)?)?.0.as_ptr())
}

fn redirect_w(host: &str) -> Option<*const u16> {
    Some(interned(redirect(host)?)?.1.as_ptr())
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
    fn redirect_ptr(host: &str) -> Option<*const Self>;
    fn probe_ptr(host: &str) -> Option<*const Self>;
}

impl DnsChar for i8 {
    const CHARSET: u32 = CHARSET_ANSI;
    fn read_host(p: *const Self) -> String {
        host_a(p)
    }
    fn redirect_ptr(host: &str) -> Option<*const Self> {
        redirect_a(host)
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
    fn redirect_ptr(host: &str) -> Option<*const Self> {
        redirect_w(host)
    }
    fn probe_ptr(host: &str) -> Option<*const Self> {
        probe_w(host)
    }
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
        C::redirect_ptr(&host)
    };
    let mut rc = call(redirected.unwrap_or(node));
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
        log!("{label} n={n} host={host} service={service_name} -> {rc} {addrs}");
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
        C::redirect_ptr(&host)
    };
    let mut rc = call(redirected.unwrap_or(name));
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
        log!("{label} n={n} host={host} service={service_name} -> {rc} {addrs}");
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

thread_local! {
    /// Set while an outer cooperative DNS detour chains through a third-party patch.
    static IN_DNS_OUTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gai(
        node: *const i8,
        service: *const i8,
        hints: *const core::ffi::c_void,
        result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gai.get() else { return 11001 };
        if IN_DNS_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe { hook.call(node, service, hints, result) };
        }
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `getaddrinfo`.
        unsafe { gai_impl("dns getaddrinfo", node, service, result, |n| hook.call(n, service, hints, result)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gai_outer(
        node: *const i8, service: *const i8, hints: *const core::ffi::c_void, result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gai.get() else { return 11001 };
        // SAFETY: Pass-through if a third-party hook re-enters the exported `getaddrinfo`.
        if IN_DNS_OUTER.with(|f| f.get()) { return unsafe { hook.call(node, service, hints, result) }; }
        if !node.is_null() && redirect(&host_a(node)).is_some() {
            // SAFETY: Redirected PeerParty host bypasses third-party DNS patch via clean trampoline.
            return unsafe { gai_impl("dns getaddrinfo", node, service, result, |n| hook.call(n, service, hints, result)) };
        }
        crate::sys::detour::with_reentry_guard(&IN_DNS_OUTER, || {
            // SAFETY: Non-PeerParty host chains through the third-party DNS hook.
            HOOKS.gai.call_chained(11001, |next| unsafe { next.call(node, service, hints, result) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gaiw(
        node: *const u16,
        service: *const u16,
        hints: *const core::ffi::c_void,
        result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiw.get() else { return 11001 };
        if IN_DNS_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe { hook.call(node, service, hints, result) };
        }
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `GetAddrInfoW`.
        unsafe { gai_impl("dns GetAddrInfoW", node, service, result, |n| hook.call(n, service, hints, result)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gaiw_outer(
        node: *const u16, service: *const u16, hints: *const core::ffi::c_void, result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiw.get() else { return 11001 };
        // SAFETY: Pass-through if a third-party hook re-enters the exported `GetAddrInfoW`.
        if IN_DNS_OUTER.with(|f| f.get()) { return unsafe { hook.call(node, service, hints, result) }; }
        if !node.is_null() && redirect(&host_w(node)).is_some() {
            // SAFETY: Redirected PeerParty host bypasses third-party DNS patch via clean trampoline.
            return unsafe { gai_impl("dns GetAddrInfoW", node, service, result, |n| hook.call(n, service, hints, result)) };
        }
        crate::sys::detour::with_reentry_guard(&IN_DNS_OUTER, || {
            // SAFETY: Non-PeerParty host chains through the third-party DNS hook.
            HOOKS.gaiw.call_chained(11001, |next| unsafe { next.call(node, service, hints, result) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gaiexw(
        name: *const u16, service: *const u16, namespace: u32,
        nsp: *mut core::ffi::c_void, hints: *const core::ffi::c_void, result: *mut *mut u8,
        timeout: *mut core::ffi::c_void, overlapped: *mut core::ffi::c_void,
        completion: *mut core::ffi::c_void, handle: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiexw.get() else { return 11001 };
        if IN_DNS_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe {
                hook.call(name, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            };
        }
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `GetAddrInfoExW`.
        unsafe {
            gaiex_impl("dns GetAddrInfoExW", name, service, result, overlapped, |n| {
                hook.call(n, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gaiexw_outer(
        name: *const u16, service: *const u16, namespace: u32,
        nsp: *mut core::ffi::c_void, hints: *const core::ffi::c_void, result: *mut *mut u8,
        timeout: *mut core::ffi::c_void, overlapped: *mut core::ffi::c_void,
        completion: *mut core::ffi::c_void, handle: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiexw.get() else { return 11001 };
        // SAFETY: Pass-through if a third-party hook re-enters the exported `GetAddrInfoExW`.
        if IN_DNS_OUTER.with(|f| f.get()) { return unsafe { hook.call(name, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle) }; }
        if !name.is_null() && redirect(&host_w(name)).is_some() {
            // SAFETY: Redirected PeerParty host bypasses third-party DNS patch via clean trampoline.
            return unsafe {
                gaiex_impl("dns GetAddrInfoExW", name, service, result, overlapped, |n| {
                    hook.call(n, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
                })
            };
        }
        crate::sys::detour::with_reentry_guard(&IN_DNS_OUTER, || {
            // SAFETY: Non-PeerParty host chains through the third-party DNS hook.
            HOOKS.gaiexw.call_chained(11001, |next| unsafe {
                next.call(name, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_dnsa(
        name: *const i8,
        ty: u16,
        options: u32,
        extra: *mut core::ffi::c_void,
        results: *mut *mut core::ffi::c_void,
        reserved: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.dnsa.get() else { return 9003 };
        // SAFETY: Forwards caller-provided `dnsapi` arguments directly to the real `DnsQuery_A`.
        unsafe { dns_query_impl("dns DnsQuery_A", name, ty, results, || hook.call(name, ty, options, extra, results, reserved)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_dnsw(
        name: *const u16,
        ty: u16,
        options: u32,
        extra: *mut core::ffi::c_void,
        results: *mut *mut core::ffi::c_void,
        reserved: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.dnsw.get() else { return 9003 };
        // SAFETY: Forwards caller-provided `dnsapi` arguments directly to the real `DnsQuery_W`.
        unsafe { dns_query_impl("dns DnsQuery_W", name, ty, results, || hook.call(name, ty, options, extra, results, reserved)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gaiexa(
        name: *const i8,
        service: *const i8,
        namespace: u32,
        nsp: *mut core::ffi::c_void,
        hints: *const core::ffi::c_void,
        result: *mut *mut u8,
        timeout: *mut core::ffi::c_void,
        overlapped: *mut core::ffi::c_void,
        completion: *mut core::ffi::c_void,
        handle: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiexa.get() else { return 11001 };
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `GetAddrInfoExA`.
        unsafe {
            gaiex_impl("dns GetAddrInfoExA", name, service, result, overlapped, |n| {
                hook.call(n, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            })
        }
    }
}

fn ghbn_lookup_host(name: *const i8, host: &str) -> &str {
    // WinSock gethostbyname(NULL) resolves the local host, identical to gethostbyname("").
    if name.is_null() { "" } else { host }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_ghbn(name: *const i8) -> *mut u8 {
        let Some(hook) = HOOKS.ghbn.get() else {
            return std::ptr::null_mut();
        };
        let host = host_a(name);
        // gethostbyname takes a dotted address too; NULL and "" both resolve the local host.
        let redirected = redirect_a(ghbn_lookup_host(name, &host));
        // SAFETY: Forwards `redirected` (static interned C string) or caller's `name` to real `gethostbyname`.
        let mut r = unsafe { hook.call(redirected.unwrap_or(name)) };
        if r.is_null()
            && redirected.is_none()
            && !name.is_null()
            && let Some(probe) = probe_a(&host)
        {
            // SAFETY: `probe` is a static interned C string.
            r = unsafe { hook.call(probe) };
        }
        let _err = LastErrorGuard::new();
        if !r.is_null() {
            note_hostent(r);
        }
        log::throttled_key(("dns gethostbyname", &host), 4, |n| {
            log!("dns gethostbyname n={n} host={host} -> {}", if r.is_null() { "failed" } else { "found" });
        });
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_dnsex(req: *const DnsQueryRequest, res: *mut DnsQueryResult, cancel: *mut core::ffi::c_void) -> i32 {
        let Some(hook) = HOOKS.dnsex.get() else { return 9003 };
        if !req.is_null() && !res.is_null() {
            // SAFETY: `req` is non-null and points to a valid `DnsQueryRequest` per `DnsQueryEx` contract.
            let (name, ty) = unsafe { ((*req).name, (*req).ty) };
            let host = host_w(name);
            if !name.is_null()
                && let Some(answer) = dns_answer(&host, ty, name.cast(), CHARSET_UNICODE)
            {
                // Answered at once: a request with a callback may complete synchronously.
                log!("dns DnsQueryEx host={host} type={ty} -> answered here");
                let (status, records) = match answer {
                    Ok(r) => (0, r),
                    Err(code) => (code, std::ptr::null_mut()),
                };
                // SAFETY: `res` is non-null and writable per `DnsQueryEx` contract.
                unsafe { ((*res).status, (*res).records) = (status, records) };
                return status;
            }
        }
        // SAFETY: Forwards caller-provided `DnsQueryEx` arguments directly to the real function.
        let rc = unsafe { hook.call(req, res, cancel) };
        let _err = LastErrorGuard::new();
        if rc != 0
            && !req.is_null()
            && !res.is_null()
            // SAFETY: `req` is non-null and points to a valid `DnsQueryRequest`.
            && unsafe { (*req).callback.is_null() }
        {
            // SAFETY: `req` is non-null and points to a valid `DnsQueryRequest`.
            let (name, ty) = unsafe { ((*req).name, (*req).ty) };
            let host = host_w(name);
            if !name.is_null()
                && let Some(answer) = dns_probe_answer(&host, ty, name.cast(), CHARSET_UNICODE)
            {
                let (status, records) = match answer {
                    Ok(r) => (0, r),
                    Err(code) => (code, std::ptr::null_mut()),
                };
                // SAFETY: `res` is non-null and writable per `DnsQueryEx` contract.
                unsafe { ((*res).status, (*res).records) = (status, records) };
                return status;
            }
        }
        if rc == 0 && !res.is_null() {
            // SAFETY: `res` is non-null and `hook.call` succeeded, initializing `(*res).records`.
            note_dns_records(unsafe { (*res).records });
        }
        rc
    }
}

#[cfg(test)]
#[path = "dns_tests.rs"]
mod tests;
