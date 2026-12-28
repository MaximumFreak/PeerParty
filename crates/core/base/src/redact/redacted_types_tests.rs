use super::*;
use std::collections::HashSet;
use std::net::Ipv6Addr;

#[test]
fn redacted_addr_redacts_display_and_debug() {
    let addrs = [
        ("203.0.113.42:7777", "203.0.113.42", "7777", false),
        ("[2001:db8::42]:7777", "2001:db8::42", "7777", false),
        ("127.0.0.1:7777", "127.0.0.1", "7777", true),
        ("[::1]:7777", "::1", "7777", true),
        ("192.168.1.5:10", "192.168.1.5", "10", true),
        ("10.0.0.7:1234", "10.0.0.7", "1234", true),
        ("[fd00::1]:9000", "fd00::1", "9000", true),
        ("[fe80::1]:9000", "fe80::1", "9000", true),
    ];

    let mut seen = HashSet::new();
    for (raw_str, ip_part, port_part, is_local_addr) in addrs {
        let raw: SocketAddr = raw_str.parse().unwrap();
        let wrapped = RedactedAddr::new(raw);
        let copied = wrapped;
        assert_eq!(wrapped.get(), raw);
        assert_eq!(wrapped.raw(), raw);
        assert_eq!(wrapped.into_inner(), raw);
        assert_eq!(wrapped.addr(), raw);
        assert_eq!(wrapped.ip(), RedactedIp::new(raw.ip()));
        assert_eq!(RedactedAddr::from(raw), copied);
        assert!(seen.insert(wrapped));

        let shown = format!("{wrapped}");
        let debugged = format!("{wrapped:?}");
        let expected = addr(raw);
        assert_eq!(shown, expected);
        assert_eq!(debugged, expected);
        if !debug() {
            let is_peer_tag = shown.strip_prefix("peer-").is_some_and(|t| {
                t.len() == 6
                    && t.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            });
            assert!(is_peer_tag, "{raw_str} -> {shown}");
            assert!(!shown.contains(ip_part), "{raw_str} -> {shown}");
            assert!(!debugged.contains(ip_part), "{raw_str} -> {debugged}");
        }

        let own_wrapped = RedactedOwnAddr::new(raw);
        assert_eq!(own_wrapped.get(), raw);
        assert_eq!(own_wrapped.into_inner(), raw);
        assert_eq!(own_wrapped.addr(), raw);
        assert_eq!(own_wrapped.ip(), RedactedIp::new(raw.ip()));
        assert_eq!(RedactedOwnAddr::from(raw), own_wrapped);
        assert_eq!(format!("{own_wrapped}"), own(raw));
        assert_eq!(format!("{own_wrapped:?}"), own(raw));
        if !debug() {
            assert!(!format!("{own_wrapped}").contains(ip_part));
            assert!(!format!("{own_wrapped:?}").contains(ip_part));
            assert!(format!("{own_wrapped}").contains(port_part));
        }

        let lan_wrapped = RedactedLanAddr::new(raw);
        assert_eq!(lan_wrapped.get(), raw);
        assert_eq!(lan_wrapped.into_inner(), raw);
        assert_eq!(lan_wrapped.addr(), raw);
        assert_eq!(lan_wrapped.ip(), RedactedIp::new(raw.ip()));
        assert_eq!(RedactedLanAddr::from(raw), lan_wrapped);
        assert_eq!(format!("{lan_wrapped}"), lan(raw));
        assert_eq!(format!("{lan_wrapped:?}"), lan(raw));
        if is_local_addr {
            assert_eq!(format!("{lan_wrapped}"), raw.to_string());
            assert_eq!(format!("{lan_wrapped:?}"), raw.to_string());
        } else if !debug() {
            assert!(format!("{lan_wrapped}").starts_with("peer-"));
            assert!(!format!("{lan_wrapped}").contains(ip_part));
            assert!(!format!("{lan_wrapped:?}").contains(ip_part));
        }
    }

    assert_eq!(
        std::mem::size_of::<RedactedAddr>(),
        std::mem::size_of::<SocketAddr>()
    );
}

#[test]
fn redacted_ip_redacts_display_and_debug() {
    let ips: [(&str, &str); 8] = [
        ("203.0.113.42", "203.0.113.42"),
        ("2001:db8::42", "2001:db8::42"),
        ("127.0.0.1", "127.0.0.1"),
        ("::1", "::1"),
        ("192.168.1.5", "192.168.1.5"),
        ("10.0.0.7", "10.0.0.7"),
        ("fd00::1", "fd00::1"),
        ("fe80::1", "fe80::1"),
    ];

    let mut seen = HashSet::new();
    for (raw_str, ip_part) in ips {
        let raw: IpAddr = raw_str.parse().unwrap();
        let wrapped = RedactedIp::new(raw);
        let copied = wrapped;
        assert_eq!(wrapped.get(), raw);
        assert_eq!(wrapped.raw(), raw);
        assert_eq!(wrapped.into_inner(), raw);
        assert_eq!(RedactedIp::from(raw), copied);
        assert!(seen.insert(wrapped));

        let shown = format!("{wrapped}");
        let debugged = format!("{wrapped:?}");
        let expected = ip(raw);
        assert_eq!(shown, expected);
        assert_eq!(debugged, expected);
        if !debug() {
            assert!(shown.starts_with("peer-"), "{raw_str} -> {shown}");
            assert!(!shown.contains(ip_part), "{raw_str} -> {shown}");
            assert!(!debugged.contains(ip_part), "{raw_str} -> {debugged}");
        }
    }

    let v4 = Ipv4Addr::new(203, 0, 113, 99);
    assert_eq!(RedactedIp::from(v4), RedactedIp::new(IpAddr::V4(v4)));
    let v6: Ipv6Addr = "2001:db8::99".parse().unwrap();
    assert_eq!(RedactedIp::from(v6), RedactedIp::new(IpAddr::V6(v6)));
    assert_eq!(
        std::mem::size_of::<RedactedIp>(),
        std::mem::size_of::<IpAddr>()
    );
}
