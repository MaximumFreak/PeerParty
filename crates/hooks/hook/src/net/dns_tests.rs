use super::*;

/// The record dnsapi makes from ours reads back as an A record for the name and
/// address, and frees as any DnsQuery answer does.
#[test]
fn an_answer_is_a_record_dnsapi_made() {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let lib: Vec<u16> = "dnsapi.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: `lib` is a NUL-terminated UTF-16 DLL name.
    let m = unsafe { LoadLibraryW(lib.as_ptr()) };
    assert!(!m.is_null());
    // SAFETY: `m` is `dnsapi.dll` and `DnsRecordCopyEx` matches `RecordCopyEx`.
    let copy: RecordCopyEx = unsafe {
        std::mem::transmute(GetProcAddress(m, c"DnsRecordCopyEx".as_ptr().cast()).unwrap())
    };
    // SAFETY: `m` is `dnsapi.dll` and `DnsFree` matches the `(ptr, free_type)` signature.
    let free: unsafe extern "system" fn(*mut core::ffi::c_void, u32) =
        unsafe { std::mem::transmute(GetProcAddress(m, c"DnsFree".as_ptr().cast()).unwrap()) };
    let name: Vec<u16> = "titleid.playfabapi.com"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let r = a_record(
        copy,
        std::net::Ipv4Addr::new(127, 80, 1, 2),
        name.as_ptr().cast(),
        CHARSET_UNICODE,
    )
    .expect("a record");
    // SAFETY: `a_record` returned a non-null `DnsRecord` allocated by `DnsRecordCopyEx`.
    let rec = unsafe { &*r };
    assert_eq!((rec.ty, rec.data_len), (DNS_TYPE_A, 4));
    assert_eq!(rec.ip.to_ne_bytes(), [127, 80, 1, 2]);
    assert_ne!(rec.name, name.as_ptr().cast(), "the name is dnsapi's copy");
    assert_eq!(
        read::wstr(rec.name as usize).as_deref(),
        Some("titleid.playfabapi.com")
    );
    // DnsFreeRecordList.
    // SAFETY: `r` was allocated by `DnsRecordCopyEx` and is freed once here.
    unsafe { free(r.cast(), 1) };
}

#[test]
fn extract_dns_record_v4s_collects_routable_a_records_and_stops_on_loops() {
    let mut r3 = DnsRecord {
        next: std::ptr::null_mut(),
        name: std::ptr::null(),
        ty: DNS_TYPE_A,
        data_len: 4,
        flags: 0,
        ttl: 60,
        reserved: 0,
        ip: u32::from_ne_bytes([198, 51, 100, 7]),
    };
    let mut r2 = DnsRecord {
        next: &mut r3,
        name: std::ptr::null(),
        ty: DNS_TYPE_AAAA,
        data_len: 16,
        flags: 0,
        ttl: 60,
        reserved: 0,
        ip: u32::from_ne_bytes([1, 2, 3, 4]),
    };
    let r1 = DnsRecord {
        next: &mut r2,
        name: std::ptr::null(),
        ty: DNS_TYPE_A,
        data_len: 4,
        flags: 0,
        ttl: 60,
        reserved: 0,
        ip: u32::from_ne_bytes([127, 0, 0, 1]),
    };
    assert_eq!(
        extract_dns_record_v4s(&r1),
        vec![std::net::Ipv4Addr::new(198, 51, 100, 7)]
    );
    assert!(extract_dns_record_v4s(std::ptr::null()).is_empty());

    // Self-referential list terminates cleanly.
    r3.next = &mut r3;
    assert_eq!(
        extract_dns_record_v4s(&r3),
        vec![std::net::Ipv4Addr::new(198, 51, 100, 7)]
    );
}

#[test]
fn host_readers_distinguish_null_from_empty_string_and_preserve_null_in_gai() {
    assert_eq!(host_a(std::ptr::null()), "-");
    assert_eq!(host_a(c"".as_ptr()), "");
    assert_eq!(host_w(std::ptr::null()), "-");
    let empty_w: [u16; 1] = [0];
    assert_eq!(host_w(empty_w.as_ptr()), "");

    // `getaddrinfo(NULL, ...)` (e.g. AI_PASSIVE wildcard bind) must always forward NULL.
    let mut saw_null = false;
    // SAFETY: Calling `gai_impl` with null node/result pointers and a static C string service.
    let rc = unsafe {
        gai_impl(
            "test gai",
            std::ptr::null::<i8>(),
            c"8080".as_ptr(),
            std::ptr::null_mut(),
            |n| {
                saw_null = n.is_null();
                0
            },
        )
    };
    assert_eq!(rc, 0);
    assert!(saw_null);

    // WinSock `gethostbyname(NULL)` resolves the local host (same as `""`), so map NULL to `""`.
    assert_eq!(ghbn_lookup_host(std::ptr::null(), "-"), "");
    assert_eq!(ghbn_lookup_host(c"".as_ptr(), ""), "");
    assert_eq!(
        ghbn_lookup_host(c"example.com".as_ptr(), "example.com"),
        "example.com"
    );
}

#[test]
fn extract_hostent_v4s_filters_loopback_unspecified_and_non_v4() {
    let a_lo: [u8; 4] = [127, 0, 0, 1];
    let a_zero: [u8; 4] = [0, 0, 0, 0];
    let a_pub: [u8; 4] = [198, 51, 100, 42];
    let list: [*const u8; 4] = [
        a_lo.as_ptr(),
        a_zero.as_ptr(),
        a_pub.as_ptr(),
        std::ptr::null(),
    ];
    let he = HostEnt {
        name: std::ptr::null(),
        aliases: std::ptr::null(),
        addrtype: AF_INET,
        length: 4,
        addr_list: list.as_ptr(),
    };
    assert_eq!(
        extract_hostent_v4s((&he as *const HostEnt).cast()),
        vec![std::net::Ipv4Addr::new(198, 51, 100, 42)]
    );
    assert!(extract_hostent_v4s(std::ptr::null()).is_empty());

    let he_v6 = HostEnt {
        addrtype: 23,
        length: 16,
        ..he
    };
    assert!(extract_hostent_v4s((&he_v6 as *const HostEnt).cast()).is_empty());
}

#[test]
fn interned_rejects_interior_nul_and_deduplicates_valid_ips() {
    assert!(interned("127.0.0.1\0bad".into()).is_none());
    let (a1, w1) = interned("127.80.1.9".into()).expect("valid ip");
    let (a2, w2) = interned("127.80.1.9".into()).expect("cached ip");
    assert_eq!(a1.as_ptr(), a2.as_ptr());
    assert_eq!(w1.as_ptr(), w2.as_ptr());
    assert_eq!(a1.to_str().unwrap(), "127.80.1.9");
}

#[test]
fn intern_in_enforces_cap_while_serving_existing_entries() {
    let mut table = InternedTexts::new();
    let (a1, _) = intern_in(&mut table, "127.80.1.10".into(), 2).expect("first");
    assert!(intern_in(&mut table, "127.80.1.11".into(), 2).is_some());
    assert_eq!(table.len(), 2);
    // Existing entry still resolves after hitting cap.
    let (a1_again, _) = intern_in(&mut table, "127.80.1.10".into(), 2).expect("cached");
    assert_eq!(a1.as_ptr(), a1_again.as_ptr());
    // New entry is refused once at cap.
    assert!(intern_in(&mut table, "127.80.1.12".into(), 2).is_none());
    assert_eq!(table.len(), 2);
}

#[test]
fn strip_peer_ip_port_normalizes_only_nonzero_peerparty_virtual_ips() {
    // Stand-in range 198.18.0.0/15 (both 198.18.x.y and 198.19.x.y) is always stripped.
    for routes_vlan in [true, false] {
        assert_eq!(
            strip_peer_ip_port_with("198.18.210.66:55435", routes_vlan).as_deref(),
            Some("198.18.210.66")
        );
        assert_eq!(
            strip_peer_ip_port_with("198.19.42.7:12345", routes_vlan).as_deref(),
            Some("198.19.42.7")
        );
        // Whitespace around IP:port is trimmed.
        assert_eq!(
            strip_peer_ip_port_with("  198.18.210.66:55435 \t", routes_vlan).as_deref(),
            Some("198.18.210.66")
        );
    }
    // Virtual LAN range 10.240.0.0/12 is stripped only when 10.240/12 is actively routed.
    assert_eq!(
        strip_peer_ip_port_with("10.240.12.34:55435", true).as_deref(),
        Some("10.240.12.34")
    );
    assert_eq!(strip_peer_ip_port_with("10.240.12.34:55435", false), None);

    // Rejected / untouched cases.
    assert_eq!(strip_peer_ip_port_with("198.18.210.66:0", true), None);
    assert_eq!(strip_peer_ip_port_with("10.240.12.34:0", true), None);
    assert_eq!(strip_peer_ip_port_with("198.18.210.66", true), None);
    assert_eq!(strip_peer_ip_port_with("10.240.12.34", true), None);
    assert_eq!(strip_peer_ip_port_with("217.145.230.203:55435", true), None);
    assert_eq!(strip_peer_ip_port_with("192.168.1.5:55435", true), None);
    assert_eq!(strip_peer_ip_port_with("127.0.0.1:8080", true), None);
    assert_eq!(strip_peer_ip_port_with("example.com", true), None);
    assert_eq!(strip_peer_ip_port_with("example.com:55435", true), None);
}

#[test]
fn gai_impl_strips_peer_ip_port_without_interning() {
    let before = lock_ordered(&STATE.texts, LockLevel::Net, "dns.texts").len();
    let input_a = c"198.18.210.66:55435";
    let mut saw_a = String::new();
    // SAFETY: `input_a` and `service` are valid static C strings; `result` is null.
    let rc_a = unsafe {
        gai_impl(
            "test gai a",
            input_a.as_ptr(),
            c"55435".as_ptr(),
            std::ptr::null_mut(),
            |n| {
                saw_a = host_a(n);
                0
            },
        )
    };
    assert_eq!(rc_a, 0);
    assert_eq!(saw_a, "198.18.210.66");

    let input_w: Vec<u16> = "10.240.5.6:4444".encode_utf16().chain(Some(0)).collect();
    let svc_w: Vec<u16> = "4444".encode_utf16().chain(Some(0)).collect();
    let mut saw_w = String::new();
    // SAFETY: `input_w` and `svc_w` are NUL-terminated UTF-16 buffers; `result` is null.
    let rc_w = unsafe {
        gai_impl(
            "test gai w",
            input_w.as_ptr(),
            svc_w.as_ptr(),
            std::ptr::null_mut(),
            |n| {
                saw_w = host_w(n);
                0
            },
        )
    };
    assert_eq!(rc_w, 0);
    assert_eq!(saw_w, "10.240.5.6");

    let after = lock_ordered(&STATE.texts, LockLevel::Net, "dns.texts").len();
    assert_eq!(
        before, after,
        "synchronous IP:port stripping must not leak into dns.texts"
    );
}

#[test]
fn redirect_respects_bypass_for_peer_ip_port() {
    assert_eq!(
        redirect("198.18.210.66:55435").as_deref(),
        Some("198.18.210.66")
    );
    BYPASS.with(|b| b.set(true));
    let bypassed = redirect("198.18.210.66:55435");
    BYPASS.with(|b| b.set(false));
    assert_eq!(bypassed, None);
}

#[test]
fn redact_addrinfos_for_log_preserves_local_and_redacts_public_ips() {
    assert_eq!(redact_addrinfos_for_log(""), "");
    assert_eq!(
        redact_addrinfos_for_log(
            "127.0.0.1,192.168.1.5,198.18.0.2,10.240.1.3,198.51.100.42,::1,fe80::1,2001:db8::1"
        ),
        "127.0.0.1,192.168.1.5,198.18.0.2,10.240.1.3,<redacted>,::1,fe80::1,<redacted>"
    );
}
