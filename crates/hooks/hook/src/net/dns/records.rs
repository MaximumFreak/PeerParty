//! DNS wire structs (`DNS_RECORD`, `DNS_QUERY_REQUEST`, `DNS_QUERY_RESULT`, `HOSTENT`),
//! synthetic A-record synthesis, and IPv4 extraction for the virtual LAN SSRF guard.

use super::{HOOKS, RecordCopyEx, offline_probe_redirect, read, redirect};

/// DNS_RECORD's head and an A record's data (windns.h): pNext, pName, wType,
/// wDataLength, Flags, dwTtl, dwReserved, then DNS_A_DATA.
#[repr(C)]
pub(super) struct DnsRecord {
    pub(super) next: *mut DnsRecord,
    pub(super) name: *const core::ffi::c_void,
    pub(super) ty: u16,
    pub(super) data_len: u16,
    pub(super) flags: u32,
    pub(super) ttl: u32,
    pub(super) reserved: u32,
    pub(super) ip: u32,
}

/// DNS_QUERY_REQUEST (version 1): what DnsQueryEx is asked.
#[repr(C)]
pub(super) struct DnsQueryRequest {
    pub(super) version: u32,
    pub(super) name: *const u16,
    pub(super) ty: u16,
    pub(super) options: u64,
    pub(super) servers: *mut core::ffi::c_void,
    pub(super) interface: u32,
    pub(super) callback: *mut core::ffi::c_void,
    pub(super) context: *mut core::ffi::c_void,
}

/// DNS_QUERY_RESULT: where DnsQueryEx answers.
#[repr(C)]
pub(super) struct DnsQueryResult {
    pub(super) version: u32,
    pub(super) status: i32,
    pub(super) options: u64,
    pub(super) records: *mut DnsRecord,
    pub(super) reserved: *mut core::ffi::c_void,
}

/// Winsock `HOSTENT` layout (winsock2.h): `h_name`, `h_aliases`, `h_addrtype`,
/// `h_length`, `h_addr_list`.
#[repr(C)]
pub(super) struct HostEnt {
    pub(super) name: *const i8,
    pub(super) aliases: *const *const i8,
    pub(super) addrtype: i16,
    pub(super) length: i16,
    pub(super) addr_list: *const *const u8,
}

pub(super) const AF_INET: i16 = 2;

pub(super) const DNS_TYPE_A: u16 = 1;
#[cfg(test)]
pub(super) const DNS_TYPE_AAAA: u16 = 28;
#[cfg(not(test))]
const DNS_TYPE_AAAA: u16 = 28;
/// DNS_INFO_NO_RECORDS: the name is there, with no records of that type.
const DNS_INFO_NO_RECORDS: i32 = 9501;
pub(super) const CHARSET_UNICODE: u32 = 1;
pub(super) const CHARSET_ANSI: u32 = 3;

/// A redirected name's answer to a DnsQuery: Some(Ok(record)) for an A query (the
/// record allocated by dnsapi), Some(Err(code)) for an AAAA one, None to let the query
/// go on as it is (not redirected, another type, or no DnsRecordCopyEx).
pub(super) fn dns_answer(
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
pub(super) fn dns_probe_answer(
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

/// An A record for `name` (a string in `charset`) at `ip`, allocated by dnsapi.
pub(super) fn a_record(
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

/// Extracts non-loopback, non-unspecified IPv4 addresses from a `DNS_RECORD` chain.
pub(super) fn extract_dns_record_v4s(head: *const DnsRecord) -> Vec<std::net::Ipv4Addr> {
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
pub(super) fn note_dns_records(head: *const DnsRecord) {
    if head.is_null() || !crate::net::vlan::active() {
        return;
    }
    let ips = extract_dns_record_v4s(head);
    crate::net::vlan::note_dns_ips(&ips);
}

/// Extracts non-loopback, non-unspecified IPv4 addresses from a Winsock `HOSTENT`.
pub(super) fn extract_hostent_v4s(he: *const u8) -> Vec<std::net::Ipv4Addr> {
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
pub(super) fn note_hostent(he: *const u8) {
    if he.is_null() || !crate::net::vlan::active() {
        return;
    }
    let ips = extract_hostent_v4s(he);
    crate::net::vlan::note_dns_ips(&ips);
}

/// Records real IPv4 addresses parsed from `read::addrinfos` output for the virtual LAN
/// Public Sessions SSRF guard.
pub(super) fn note_resolved_v4(addrs: &str) {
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
