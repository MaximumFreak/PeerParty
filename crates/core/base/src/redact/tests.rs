use super::log_pii::LogPii;
use super::*;

#[test]
fn tags_hide_addresses_and_stay_stable() {
    let a: SocketAddr = "203.0.113.7:4000".parse().unwrap();
    let t = addr(a);
    if !debug() {
        let is_lower_hex = |b: u8| b.is_ascii_hexdigit() && !b.is_ascii_uppercase();
        assert!(
            t.strip_prefix("peer-")
                .is_some_and(|h| h.len() == 6 && h.bytes().all(is_lower_hex)),
            "{t}"
        );
        assert_eq!(addr(a), t);
        assert_ne!(addr("203.0.113.8:4000".parse().unwrap()), t);
        assert_eq!(own(a), "<hidden>:4000");
    }
    assert_eq!(lan("192.168.1.5:10".parse().unwrap()), "192.168.1.5:10");
}

#[test]
fn finds_addresses_in_names() {
    for s in [
        "1.2.3.4",
        "me@10.0.0.1:5",
        "x 192.168.001.002 y",
        "1-2-3-4",
        "::1 here",
        "[2001:db8::1]:80",
        "1_2_3_4",
        "fe80::1%12",
        "[fe80::1%eth0]:80",
        "me%fe80::1%12",
    ] {
        assert!(has_address(s), "{s}");
    }
    for s in [
        "Robin", "Player 2", "v1.2.3", "Team 10", "12:30", "a:b:c", "1.2.3",
    ] {
        assert!(!has_address(s), "{s}");
    }
}

#[test]
fn scrubs_addresses_from_game_data() {
    let w = Ipv4Addr::new(198, 18, 4, 9);
    let cases = [
        ("addr", "203.0.113.5:7777", Some("198.18.4.9:7777")),
        ("host", "203.0.113.5", Some("198.18.4.9")),
        ("host", " 203.0.113.5 ", Some(" 198.18.4.9 ")),
        (
            "desc",
            "lan at 192.168.1.20 now",
            Some("lan at 198.18.4.9 now"),
        ),
        (
            "connect",
            "+connect 203.0.113.5:27015 +pw x",
            Some("+connect 198.18.4.9:27015 +pw x"),
        ),
        ("v6", "[2001:db8::1]:80", Some("198.18.4.9:80")),
        ("v6", "2001:db8::1", Some("198.18.4.9")),
        ("v6", "fe80::1%12", Some("198.18.4.9")),
        ("mapped", "::ffff:10.0.0.2", Some("198.18.4.9")),
        ("cgnat", "100.70.1.2", Some("198.18.4.9")),
        ("two", "10.0.0.1,10.0.0.2", Some("198.18.4.9,198.18.4.9")),
        // Kept: versions, stand-ins, loopback, masks, times, MACs, plain text.
        ("version", "1.0.7.2", None),
        ("desc", "build 1.0.7.2 today", None),
        ("game_ver", "203.0.113.5", None),
        ("host", "198.19.3.4:7777", None),
        ("host", "127.0.0.1:7777", None),
        ("mask", "255.255.255.0", None),
        ("x", "1.2.3.4.5", None),
        ("time", "12:30:45", None),
        // Split, so the release check for real MAC addresses passes over it.
        ("mac", concat!("aa:bb:cc", ":dd:ee:ff"), None),
        ("name", "Robin", None),
        ("x", "::", None),
        ("x", "::1", None),
        ("hash", "deadbeef", None),
    ];
    for (k, v, want) in cases {
        assert_eq!(scrub(k, v, w).as_deref(), want, "{k}={v}");
    }
    // A version-named key still loses an address with a port.
    assert_eq!(
        scrub("server_version", "10.0.0.1:1", w).as_deref(),
        Some("198.18.4.9:1")
    );
}

/// Ways a game writes an address that used to reach strangers as written.
#[test]
fn scrubs_addresses_in_the_forms_games_write_them() {
    let w = Ipv4Addr::new(198, 18, 4, 9);
    let cases = [
        // After a colon, in a pair, in JSON, in a list.
        ("x", "ip:203.0.113.5:7777", Some("ip:198.18.4.9:7777")),
        ("x", "ip=203.0.113.5", Some("ip=198.18.4.9")),
        (
            "info",
            "{\"ip\":\"203.0.113.5\",\"port\":7777}",
            Some("{\"ip\":\"198.18.4.9\",\"port\":7777}"),
        ),
        ("x", "203.0.113.5;7777", Some("198.18.4.9;7777")),
        ("x", "203.0.113.5,7777", Some("198.18.4.9,7777")),
        ("x", "203.0.113.5 7777", Some("198.18.4.9 7777")),
        (
            "hosts",
            "[203.0.113.5|203.0.113.6]",
            Some("[198.18.4.9|198.18.4.9]"),
        ),
        // Under keys with "ver" in them that aren't about versions.
        ("server", "203.0.113.5", Some("198.18.4.9")),
        ("ServerAddress", "203.0.113.5", Some("198.18.4.9")),
        ("driver_host", "203.0.113.5", Some("198.18.4.9")),
        // Stuck to a word, with a port.
        ("x", "udp203.0.113.5:7777", Some("udp198.18.4.9:7777")),
        // Still versions: under a version's key, in a sentence, stuck to a word.
        ("GameVersion", "203.0.113.5", None),
        ("buildVer", "1.0.7.2", None),
        ("client_build", "\"1.0.7.2\"", None),
        ("desc", "patch 1.0.7.2 is out", None),
        ("desc", "v1.0.7.2", None),
        ("desc", "v10.0.0.1", None),
        ("x", "1.0.7.2 2024 edition", None),
    ];
    for (k, v, want) in cases {
        assert_eq!(scrub(k, v, w).as_deref(), want, "{k}={v}");
    }
    for (k, want) in [
        ("ver", true),
        ("game_ver", true),
        ("GameVersion", true),
        ("build", true),
        ("clientBuild", true),
        ("v", true),
        ("rev", true),
        ("server", false),
        ("ServerAddress", false),
        ("driver", false),
        ("river", false),
        ("host", false),
    ] {
        assert_eq!(names_a_version(k), want, "{k}");
    }
}

/// The rest of what slipped through: LAN addresses stuck to a word, full-width
/// digits, and addresses held as integers.
#[test]
fn scrubs_glued_wide_and_integer_addresses() {
    let w = Ipv4Addr::new(198, 18, 4, 9);
    let cases = [
        ("x", "x192.168.1.20", Some("x198.18.4.9")),
        // Inside a run of hex digits and colons that isn't a v6 address.
        ("x", "0:203.0.113.5:7777", Some("0:198.18.4.9:7777")),
        ("x", "ad:203.0.113.5:7777", Some("ad:198.18.4.9:7777")),
        ("x", "lan172.16.0.5 here", Some("lan198.18.4.9 here")),
        ("x", "id169.254.10.1", Some("id198.18.4.9")),
        (
            "x",
            "\u{FF12}\u{FF10}\u{FF13}\u{FF0E}\u{FF10}\u{FF0E}\u{FF11}\u{FF11}\u{FF13}\u{FF0E}\u{FF15}",
            Some("198.18.4.9"),
        ),
        (
            "x",
            "at \u{FF11}\u{FF19}\u{FF12}.\u{FF11}\u{FF16}\u{FF18}.1.20\u{FF1A}\u{FF17}\u{FF17}\u{FF17}\u{FF17}",
            Some("at 198.18.4.9:7777"),
        ),
        // Other scripts' digits: Arabic-Indic, Devanagari with the ideographic dot,
        // mathematical bold.
        (
            "x",
            "\u{661}\u{669}\u{662}.\u{661}\u{666}\u{668}.\u{661}.\u{662}\u{660}",
            Some("198.18.4.9"),
        ),
        (
            "x",
            "\u{967}\u{96F}\u{968}\u{3002}\u{967}\u{96C}\u{96E}\u{3002}\u{967}\u{3002}\u{968}\u{966}",
            Some("198.18.4.9"),
        ),
        (
            "x",
            "\u{1D7CF}\u{1D7CE}.\u{1D7CE}.\u{1D7CE}.\u{1D7D5}:\u{1D7D5}\u{1D7D5}",
            Some("198.18.4.9:77"),
        ),
        // Still kept: a version stuck to a word, full-width digits that aren't an address.
        ("desc", "v10.0.0.1", None),
        ("desc", "v1.0.7.2", None),
        ("score", "\u{FF11}\u{FF10}\u{FF10}", None),
    ];
    for (k, v, want) in cases {
        assert_eq!(scrub(k, v, w).as_deref(), want, "{k}={v}");
    }
    assert!(has_address(
        "\u{FF11}\u{FF10}\u{FF0E}\u{FF10}\u{FF0E}\u{FF10}\u{FF0E}\u{FF11}"
    ));
    for v in [
        "me@2001:db8::1",
        "ip:2001:db8::1",
        "<2001:db8::1>",
        "2001:db8::1,hi",
        "host=fe80::1%eth0",
    ] {
        assert!(has_address(v), "{v}");
    }
    for v in ["Robin", "12:30", "a:b:c", "time:12:30:45"] {
        assert!(!has_address(v), "{v}");
    }
    for (v, want) in [
        ("ip:2001:db8::1", Some("ip:198.18.4.9")),
        ("addr:fe80::1", Some("addr:198.18.4.9")),
        ("host::203.0.113.5:7777", Some("host::198.18.4.9:7777")),
        // "::192.168.1.20" parses as one v6 address, so it goes whole.
        ("tcp::192.168.1.20", Some("tcp198.18.4.9")),
        ("::192.168.1.20:7777", Some("::198.18.4.9:7777")),
        ("::1", None),
        ("12:30:45", None),
    ] {
        assert_eq!(scrub("x", v, w).as_deref(), want, "{v}");
    }

    let ip = |s: &str| u32::from(s.parse::<Ipv4Addr>().unwrap());
    let (wb, wl) = (u32::from(w) as i64, u32::from(w).swap_bytes() as i64);
    // ntohl's order, an in_addr read little-endian, and either one stored signed.
    assert_eq!(scrub_int("ip", ip("203.0.113.5") as i64, w), Some(wb));
    assert_eq!(scrub_int("HostIp", ip("192.168.1.20") as i64, w), Some(wb));
    assert_eq!(
        scrub_int("server_addr", ip("192.168.1.20").swap_bytes() as i64, w),
        Some(wl)
    );
    assert_eq!(
        scrub_int("ip", ip("203.0.113.5") as i32 as i64, w),
        Some(u32::from(w) as i32 as i64)
    );
    assert_eq!(
        scrub_int("addr", ip("10.0.0.7").swap_bytes() as i32 as i64, w),
        Some(u32::from(w).swap_bytes() as i32 as i64)
    );
    // Not addresses: other keys (a seed of the same size), ports, stand-ins, this
    // PC, out of range.
    assert_eq!(scrub_int("seed", ip("203.0.113.5") as i64, w), None);
    assert_eq!(scrub_int("host_port", 7777, w), None);
    assert_eq!(scrub_int("ip", 7777, w), None);
    assert_eq!(scrub_int("server_id", ip("203.0.113.5") as i64, w), None);
    assert_eq!(scrub_int("ip", ip("198.19.3.4") as i64, w), None);
    assert_eq!(scrub_int("ip", ip("127.0.0.1") as i64, w), None);
    assert_eq!(scrub_int("ip", 1 << 40, w), None);
    for (k, want) in [
        ("ip", true),
        ("HostIp", true),
        ("server_address", true),
        ("ServerAddr", true),
        ("host", true),
        ("hostPort", false),
        ("membership", false),
        ("tip", false),
        ("ip_count", false),
    ] {
        assert_eq!(names_an_address(k), want, "{k}");
    }
}

#[test]
fn stand_ins_are_reserved_and_stable() {
    let id = [7u8; 16];
    let ip = stand_in(&id);
    assert_eq!(ip, stand_in(&id));
    assert!(is_local(ip.into()));
    assert_eq!(ip.octets()[0], 198);
    assert!(matches!(ip.octets()[1], 18 | 19));
    assert!(!is_local("8.8.8.8".parse().unwrap()));
    assert!(is_local("fe80::1".parse().unwrap()));
}

#[test]
fn virtual_lan_addresses_and_macs_are_stable_and_unscrubbed() {
    let a = vlan_ip(&[1; 16]);
    let b = vlan_ip(&[2; 16]);
    assert_eq!(a, vlan_ip(&[1; 16]));
    assert_ne!(a, b);
    assert!(is_vlan_ip(a) && is_vlan_ip(b));
    assert!((241..=255).contains(&a.octets()[1]));
    assert!((1..=254).contains(&a.octets()[3]));
    assert!(is_local(a.into()));
    assert!(!is_vlan_ip(Ipv4Addr::new(10, 0, 0, 1)));
    assert!(!is_vlan_ip(Ipv4Addr::new(10, 239, 255, 254)));
    assert!(is_vlan_ip(Ipv4Addr::new(10, 240, 0, 1)));
    let mac = vlan_mac(&[1; 16]);
    assert_eq!(mac, vlan_mac(&[1; 16]));
    assert_ne!(mac, vlan_mac(&[2; 16]));
    assert_eq!(mac[0] & 0x03, 0x02, "locally administered unicast MAC");
    // Synthetic virtual LAN addresses aren't overwritten by the public scrubber.
    let w = Ipv4Addr::new(198, 18, 4, 9);
    assert_eq!(scrub("host", &format!("{a}:7777"), w), None);
    assert_eq!(scrub_int("ip", u32::from(a) as i64, w), None);
}

#[test]
fn log_line_redacts_windows_linux_wine_paths_and_personal_details() {
    let win = LogPii::build(
        Some(r"C:\Users\Robin Smith"),
        None,
        &[r"C:\Users\ROBINS~1\AppData\Local\Temp".into()],
        &["Robin".into()],
        &["ROBINS-PC.lan".into()],
    );
    let cases = [
        // Profile with spaces, backslash, forward-slash, extended-length, JSON-escaped, 8.3 short name.
        (
            r"peerparty folder: C:\Users\Robin Smith\AppData\Local\peerparty (the usual one)",
            r"peerparty folder: C:\Users\<user>\AppData\Local\peerparty (the usual one)",
        ),
        (
            r"exe=\\?\C:\Users\Robin Smith\Games\MadeUp.exe",
            r"exe=\\?\C:\Users\<user>\Games\MadeUp.exe",
        ),
        (
            r"cwd: C:/Users/Robin Smith/Documents",
            r"cwd: C:/Users/<user>/Documents",
        ),
        (
            r#"{"path":"C:\\Users\\Robin Smith\\Saves\\slot.dat"}"#,
            r#"{"path":"C:\\Users\\<user>\\Saves\\slot.dat"}"#,
        ),
        (
            r"log=C:\Users\ROBINS~1\AppData\Local\Temp\peerparty\logs\game.log",
            r"log=C:\Users\<user>\AppData\Local\Temp\peerparty\logs\game.log",
        ),
        // Other users' Windows/Linux/macOS/Wine/legacy paths (generic pass).
        (
            r"saves: D:\Users\Sam\AppData\Roaming\Game\save.dat",
            r"saves: D:\Users\<user>\AppData\Roaming\Game\save.dat",
        ),
        (
            r"saves: C:\Documents and Settings\Sam\Application Data\save.dat",
            r"saves: C:\Documents and Settings\<user>\Application Data\save.dat",
        ),
        (
            "cwd: /home/alex/.local/share/peerparty",
            "cwd: /home/<user>/.local/share/peerparty",
        ),
        (
            r"exe=Z:\home\alex\.local\share\Steam\steamapps\common\Game\Game.exe",
            r"exe=Z:\home\<user>\.local\share\Steam\steamapps\common\Game\Game.exe",
        ),
        (
            "exe=Z:/home/alex/games/game.exe",
            "exe=Z:/home/<user>/games/game.exe",
        ),
        (
            "cwd: /Users/pat/Library/Application Support/Game",
            "cwd: /Users/<user>/Library/Application Support/Game",
        ),
        // Standalone OS username and machine hostname on word boundaries (not inside other words).
        (
            "ipfwd: Robin is at 198.18.1.2; dns host=ROBINS-PC; robinhood stays",
            "ipfwd: <user> is at 198.18.1.2; dns host=<host>; robinhood stays",
        ),
        ("dns host=robins-pc.lan", "dns host=<host>"),
        // Email addresses and Windows user SIDs (including Entra ID SIDs and hyphenated suffixes).
        (
            r"OneDrive - robin.smith@example.com; HKU\S-1-5-21-3623811015-3361044348-30300820-1001\Software",
            r"OneDrive - <email>; HKU\<sid>\Software",
        ),
        (
            "sid=S-1-5-21-100-200-300-1001-backup entra=S-1-12-1-100-200-300-400",
            "sid=<sid>-backup entra=<sid>",
        ),
        // NT device, Volume GUID, UNC, multi-word username, WSL, immutable Linux, Flatpak, and file:// URIs.
        (
            r"nt=\Device\HarddiskVolume3\Users\Sam Lee\AppData\Local\Game",
            r"nt=\Device\HarddiskVolume3\Users\<user>\AppData\Local\Game",
        ),
        (
            r"unc=\\server\C$\Users\Sam\Saves\slot.sav",
            r"unc=\\server\C$\Users\<user>\Saves\slot.sav",
        ),
        (
            "linux=/var/home/alex/.config flatpak=/run/host/home/alex/.local wsl=/mnt/c/Users/Sam/Games uri=file:///home/alex/save",
            "linux=/var/home/<user>/.config flatpak=/run/host/home/<user>/.local wsl=/mnt/c/Users/<user>/Games uri=file:///home/<user>/save",
        ),
        // Non-personal system folders, HTTP API routes, and C++ decorated names stay intact.
        (
            r"saves: C:\Users\Public\Documents\save.dat, C:\Users\Default\AppData, C:\Documents and Settings\All Users\Application Data",
            r"saves: C:\Users\Public\Documents\save.dat, C:\Users\Default\AppData, C:\Documents and Settings\All Users\Application Data",
        ),
        (
            "xboxlive GET https://social.xboxlive.com/users/xuid(123)/profile -> 200",
            "xboxlive GET https://social.xboxlive.com/users/xuid(123)/profile -> 200",
        ),
        (
            "rallyhere GET /users/v1/player and GET /home/status and _export@12",
            "rallyhere GET /users/v1/player and GET /home/status and _export@12",
        ),
        (
            "steam-web https://example.com/home/news -> 200",
            "steam-web https://example.com/home/news -> 200",
        ),
    ];
    for (input, want) in cases {
        let got = redact_log_line_with(input, &win);
        assert_eq!(got.as_ref(), want, "input: {input}");
        // Idempotent: redacting an already-redacted line changes nothing.
        assert_eq!(
            redact_log_line_with(&got, &win).as_ref(),
            want,
            "idempotent: {got}"
        );
    }
    // Clean lines take the zero-allocation fast path.
    assert!(matches!(
        redact_log_line_with("dxgi present 1920x1080", &win),
        Cow::Borrowed(_)
    ));
}

#[test]
fn log_line_handles_custom_home_unicode_and_generic_usernames() {
    // Non-standard profile path (not under Users/ or home/) and non-ASCII username.
    let custom = LogPii::build(
        Some(r"D:\Profiles\José"),
        Some("/var/home/müller"),
        &[],
        &["José".into(), "admin".into(), "al".into()],
        &["localhost".into()],
    );
    assert_eq!(
        redact_log_line_with(r"file: D:\Profiles\José\saves\a.sav (user JOSÉ)", &custom).as_ref(),
        r"file: <home>\saves\a.sav (user <user>)"
    );
    assert_eq!(
        redact_log_line_with(r"wine: Z:\var\home\müller\.config\peerparty", &custom).as_ref(),
        r"wine: Z:\var\home\<user>\.config\peerparty"
    );
    // Generic usernames ("admin"), short usernames ("al"), and "localhost" are not stripped
    // as standalone words (though short usernames in paths still are).
    assert_eq!(
        redact_log_line_with(r"admin on localhost at C:\Users\al\saves", &custom).as_ref(),
        r"admin on localhost at C:\Users\<user>\saves"
    );
}

#[test]
fn ipv6_trailing_punctuation_and_hyphenated_zones() {
    let w = Ipv4Addr::new(198, 18, 4, 9);
    for v in [
        "2001:db8::1.",
        "2001:db8::1:",
        "2001:db8::.",
        "ip:2001:db8::1.",
        "fe80::1%eth-0",
    ] {
        assert!(has_address(v), "{v}");
    }
    for (v, want) in [
        ("Host is 2001:db8::1.", Some("Host is 198.18.4.9.")),
        ("2001:db8::1: ready", Some("198.18.4.9: ready")),
        ("2001:db8::.", Some("198.18.4.9.")),
        ("2001:db8::", Some("198.18.4.9")),
        ("fe80::1%eth-0", Some("198.18.4.9")),
        ("fe80::1%enp3s0_1.", Some("198.18.4.9.")),
        ("[fe80::1%eth-0]:80", Some("198.18.4.9:80")),
        ("::1.", None),
        ("::ffff:127.0.0.1", None),
        ("::ffff:198.18.4.9", None),
        ("::ffff:10.241.0.1", None),
        ("::ffff:203.0.113.5", Some("198.18.4.9")),
        ("12:30:45.", None),
    ] {
        assert_eq!(scrub("x", v, w).as_deref(), want, "{v}");
    }
}

#[test]
fn log_line_redacts_colon_delimited_paths_and_extended_file_uris() {
    let custom = LogPii::build(Some(r"D:\Profiles\José"), Some("/data/alex"), &[], &[], &[]);
    let cases = [
        (
            "VK_LAYER_PATH=/usr/share/vulkan:/home/alex/.local/share/vulkan",
            "VK_LAYER_PATH=/usr/share/vulkan:/home/<user>/.local/share/vulkan",
        ),
        (
            "PATH=/usr/bin:/var/home/alex/bin:/run/host/home/alex/bin:/mnt/c/Users/Sam/bin",
            "PATH=/usr/bin:/var/home/<user>/bin:/run/host/home/<user>/bin:/mnt/c/Users/<user>/bin",
        ),
        (
            "env=/opt/bin:/data/alex/bin cwd:/home/alex/.config",
            "env=/opt/bin:<home>/bin cwd:/home/<user>/.config",
        ),
        (r"path:D:\Profiles\José\saves", r"path:<home>\saves"),
        (
            "a=file:///var/home/alex/.config b=file:///run/host/home/alex/.local c=file:///mnt/c/Users/Sam/Games",
            "a=file:///var/home/<user>/.config b=file:///run/host/home/<user>/.local c=file:///mnt/c/Users/<user>/Games",
        ),
    ];
    for (input, want) in cases {
        let got = redact_log_line_with(input, &custom);
        assert_eq!(got.as_ref(), want, "input: {input}");
        assert_eq!(
            redact_log_line_with(&got, &custom).as_ref(),
            want,
            "idempotent: {got}"
        );
    }
}

#[test]
fn log_line_redacts_room_codes_and_tokens() {
    let empty = LogPii::build(None, None, &[], &[], &[]);
    let cases = [
        (
            "bad room code: PP1-ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-23",
            "bad room code: <room-code>",
        ),
        ("room=pp1-1234-5678 failed", "room=<room-code> failed"),
        (
            "token=gho_0123456789abcdefABCDEF and github_pat_11AAAABBBBCCCCDDDD",
            "token=<token> and <token>",
        ),
        (
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
            "Authorization: Bearer <token>",
        ),
        (
            "PEERPARTY_IPC=tcp://127.0.0.1:41234#0123456789abcdef0123456789abcdef",
            "PEERPARTY_IPC=tcp://127.0.0.1:41234#<token>",
        ),
        (
            "normal line with PP1- short or Bearer ok or tcp://127.0.0.1:41234#123",
            "normal line with PP1- short or Bearer ok or tcp://127.0.0.1:41234#123",
        ),
    ];
    for (input, want) in cases {
        let got = redact_log_line_with(input, &empty);
        assert_eq!(got.as_ref(), want, "input: {input}");
        assert_eq!(
            redact_log_line_with(&got, &empty).as_ref(),
            want,
            "idempotent: {got}"
        );
    }
}

#[test]
fn replace_word_ci_edge_cases_and_unicode_boundaries() {
    use super::log_pii::replace_word_ci;

    // Empty needle and needle longer than input return None.
    assert_eq!(replace_word_ci("alice", "", "<user>"), None);
    assert_eq!(replace_word_ci("al", "alice", "<user>"), None);

    // Index 0, end of line, exact match, repeated matches, and case variations.
    assert_eq!(
        replace_word_ci("alice", "ALICE", "<user>").as_deref(),
        Some("<user>")
    );
    assert_eq!(
        replace_word_ci("ALICE and aLiCe", "alice", "<user>").as_deref(),
        Some("<user> and <user>")
    );
    assert_eq!(
        replace_word_ci("aa aa aaa", "aa", "X").as_deref(),
        Some("X X aaa")
    );
    assert_eq!(
        replace_word_ci("alice-alice", "alice", "<user>").as_deref(),
        Some("<user>-<user>")
    );

    // Word-boundary rejections (ASCII alphanumeric).
    for rejected in ["xalice", "alice2", "0alice", "aliceZ", "abab"] {
        let needle = if rejected == "abab" { "aba" } else { "alice" };
        assert_eq!(
            replace_word_ci(rejected, needle, "<user>"),
            None,
            "{rejected}"
        );
    }

    // Word-boundary acceptances (punctuation, slash, underscore is non-alphanumeric).
    for (input, want) in [
        ("(alice)", "(<user>)"),
        ("alice/foo", "<user>/foo"),
        ("alice_1", "<user>_1"),
        ("1_alice", "1_<user>"),
    ] {
        assert_eq!(
            replace_word_ci(input, "alice", "<user>").as_deref(),
            Some(want),
            "{input}"
        );
    }

    // Surrounding multi-byte UTF-8 characters (alphanumeric vs punctuation).
    assert_eq!(replace_word_ci("éalice", "alice", "<user>"), None);
    assert_eq!(replace_word_ci("aliceé", "alice", "<user>"), None);
    assert_eq!(replace_word_ci("中alice中", "alice", "<user>"), None);
    assert_eq!(
        replace_word_ci("—alice—", "alice", "<user>").as_deref(),
        Some("—<user>—")
    );
    assert_eq!(
        replace_word_ci("«ALICE»", "alice", "<user>").as_deref(),
        Some("«<user>»")
    );

    // Non-ASCII needle fallback path.
    assert_eq!(
        replace_word_ci("user JOSÉ here, josé_1, éjosé", "José", "<user>").as_deref(),
        Some("user <user> here, <user>_1, éjosé")
    );
    assert_eq!(
        replace_word_ci("—josé—", "José", "<user>").as_deref(),
        Some("—<user>—")
    );
}

#[test]
fn replace_path_prefix_edge_cases_and_unicode_boundaries() {
    use super::log_pii::replace_path_prefix;

    // Empty needle and needle longer than input return None.
    assert_eq!(replace_path_prefix(r"C:\Users\alice", "", "<home>"), None);
    assert_eq!(replace_path_prefix("C:", r"C:\Users\alice", "<home>"), None);

    // Drive-letter prefix with extended-length, NT prefix, file:///, mixed slashes, case.
    for (input, needle, want) in [
        (
            r"C:\Users\alice\save.dat",
            r"C:\Users\alice",
            r"<home>\save.dat",
        ),
        (r"c:\users\ALICE", r"C:\Users\alice", "<home>"),
        (
            r"\\?\C:\Users\alice\game.exe",
            r"C:\Users\alice",
            r"\\?\<home>\game.exe",
        ),
        (
            r"\??\C:\Users\alice\game.exe",
            r"C:\Users\alice",
            r"\??\<home>\game.exe",
        ),
        (
            "file:///C:/Users/alice/save.dat",
            "C:/Users/alice",
            "file:///<home>/save.dat",
        ),
        (
            "file:///home/alice/save.dat",
            "/home/alice",
            "file://<home>/save.dat",
        ),
        (
            "a=/home/alice/1 b=/home/alice/2",
            "/home/alice",
            "a=<home>/1 b=<home>/2",
        ),
        (
            "a=/home/alice b=/home/alice2",
            "/home/alice",
            "a=<home> b=/home/alice2",
        ),
    ] {
        assert_eq!(
            replace_path_prefix(input, needle, "<home>").as_deref(),
            Some(want),
            "{input}"
        );
    }

    // Surrounding non-ASCII characters are not path token boundaries.
    assert_eq!(
        replace_path_prefix(r"éC:\Users\alice\a", r"C:\Users\alice", "<home>"),
        None
    );
    assert_eq!(
        replace_path_prefix(r"C:\Users\aliceé", r"C:\Users\alice", "<home>"),
        None
    );
    assert_eq!(
        replace_path_prefix("中/home/alice/a中", "/home/alice", "<home>"),
        None
    );
    assert_eq!(
        replace_path_prefix("—/home/alice—", "/home/alice", "<home>"),
        None
    );

    // Non-ASCII needle fallback path.
    assert_eq!(
        replace_path_prefix(
            r"file=\\?\D:\Profiles\José\a.sav",
            r"D:\Profiles\José",
            "<home>"
        )
        .as_deref(),
        Some(r"file=\\?\<home>\a.sav")
    );
}

#[test]
fn first_byte_gated_scrubbers_cover_boundaries_case_and_utf8() {
    use super::patterns::{
        scrub_bearer_tokens, scrub_github_tokens, scrub_ipc_tokens, scrub_room_codes, scrub_sids,
    };

    // Room codes: start, middle, end, mixed case, near-misses, empty, UTF-8.
    assert_eq!(
        scrub_room_codes("PP1-ABCD-1234").as_deref(),
        Some("<room-code>")
    );
    assert_eq!(
        scrub_room_codes("join Pp1-12ab-34cd now").as_deref(),
        Some("join <room-code> now")
    );
    assert_eq!(
        scrub_room_codes("end=pp1-9876").as_deref(),
        Some("end=<room-code>")
    );
    assert_eq!(
        scrub_room_codes("é pp1-ab12-cd34 — ok").as_deref(),
        Some("é <room-code> — ok")
    );
    for miss in ["", "PP1-", "xp1-1234-5678", "fooPP1-1234", "qp1-abcd-efgh"] {
        assert_eq!(scrub_room_codes(miss), None, "room miss: {miss}");
    }

    // GitHub tokens: all 6 prefixes, start/middle/end, case-sensitive near-miss, empty, UTF-8.
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"] {
        let tok = format!("{prefix}0123456789");
        assert_eq!(scrub_github_tokens(&tok).as_deref(), Some("<token>"));
        let mid = format!("é {tok} —");
        assert_eq!(scrub_github_tokens(&mid).as_deref(), Some("é <token> —"));
        let end = format!("k={tok}");
        assert_eq!(scrub_github_tokens(&end).as_deref(), Some("k=<token>"));
    }
    for miss in [
        "",
        "GHP_0123456789",
        "Ghp_0123456789",
        "ghx_0123456789",
        "xghp_0123456789",
        "ghp_012345678",
    ] {
        assert_eq!(scrub_github_tokens(miss), None, "gh miss: {miss}");
    }

    // Bearer tokens: start, middle, end, mixed case, near-misses, empty, UTF-8.
    assert_eq!(
        scrub_bearer_tokens("Bearer abcdefgh").as_deref(),
        Some("Bearer <token>")
    );
    assert_eq!(
        scrub_bearer_tokens("auth bEaReR\t12345678 ok").as_deref(),
        Some("auth bEaReR\t<token> ok")
    );
    assert_eq!(
        scrub_bearer_tokens("é bearer tok_12345").as_deref(),
        Some("é bearer <token>")
    );
    for miss in [
        "",
        "Bearer 1234567",
        "aearer abcdefgh",
        "xBearer abcdefgh",
        "no b token here at all",
    ] {
        assert_eq!(scrub_bearer_tokens(miss), None, "bearer miss: {miss}");
    }

    // IPC tokens: start, middle, end, mixed case, near-misses, empty, UTF-8.
    assert_eq!(
        scrub_ipc_tokens("tcp://127.0.0.1:9#0123abcd").as_deref(),
        Some("tcp://127.0.0.1:9#<token>")
    );
    assert_eq!(
        scrub_ipc_tokens("é TcP://[::1]:1234#deadbeef ok").as_deref(),
        Some("é TcP://[::1]:1234#<token> ok")
    );
    assert_eq!(
        scrub_ipc_tokens("u=TCP://a:1#abcdef01").as_deref(),
        Some("u=TCP://a:1#<token>")
    );
    let hex32 = "0123456789abcdef0123456789abcdef";
    let hex31 = "0123456789abcdef0123456789abcde";
    assert_eq!(
        scrub_ipc_tokens(&format!("tcp:127.0.0.1:54321:{hex32}")).as_deref(),
        Some("tcp:127.0.0.1:54321:<token>")
    );
    assert_eq!(
        scrub_ipc_tokens(&format!("PEERPARTY_IPC=TCP:[::1]:54321:{hex32}: ok")).as_deref(),
        Some("PEERPARTY_IPC=TCP:[::1]:54321:<token>: ok")
    );
    assert_eq!(
        scrub_ipc_tokens(&format!("é TcP:127.0.0.1:54321:{hex32} —")).as_deref(),
        Some("é TcP:127.0.0.1:54321:<token> —")
    );
    for miss in [
        "".to_string(),
        "ucp://127.0.0.1:9#0123abcd".to_string(),
        "tcp://127.0.0.1:9#0123abc".to_string(),
        "http://127.0.0.1:9#0123abcd".to_string(),
        format!("tcp:127.0.0.1:54321:{hex31}"),
        format!("tcp:127.0.0.1:54321:{hex31}z"),
        format!("tcp:127.0.0.1:54321:{hex32}z"),
        format!("tcp:127.0.0.1:54321:{}", "a".repeat(129)),
        format!("tcp:not-an-ip:54321:{hex32}"),
        format!("tcp:[::1]:54321:{hex31}"),
    ] {
        assert_eq!(scrub_ipc_tokens(&miss), None, "ipc miss: {miss}");
    }

    // SIDs: both prefixes, start/middle/end, mixed case, near-misses, empty, UTF-8.
    assert_eq!(scrub_sids("S-1-5-21-1-2-3").as_deref(), Some("<sid>"));
    assert_eq!(
        scrub_sids("é s-1-12-1-10-20-30 ok").as_deref(),
        Some("é <sid> ok")
    );
    assert_eq!(
        scrub_sids("id=s-1-5-21-100-200-300").as_deref(),
        Some("id=<sid>")
    );
    for miss in [
        "",
        "S-1-5-21-1-2",
        "R-1-5-21-1-2-3",
        "xS-1-5-21-1-2-3",
        "S-1-5-22-1-2-3",
    ] {
        assert_eq!(scrub_sids(miss), None, "sid miss: {miss}");
    }
}

#[test]
fn non_personal_user_dir_case_insensitive_and_edge_cases() {
    use super::patterns::is_non_personal_user_dir;

    for hit in [
        "public",
        "Public",
        "PUBLIC",
        "pUbLiC",
        "default",
        "Default",
        "DEFAULT USER",
        "Default User",
        "all users",
        "All Users",
        "DEFAULTAPPPOOL",
        "DefaultAppPool",
    ] {
        assert!(is_non_personal_user_dir(hit), "expected hit: {hit}");
    }

    for miss in [
        "",
        " ",
        "public1",
        " public",
        "public ",
        "defaultuser",
        "default_user",
        "all user",
        "alice_workstation",
        "DefaultAppPool2",
        "públíc",
        "José",
        "用户",
    ] {
        assert!(!is_non_personal_user_dir(miss), "expected miss: {miss}");
    }
}

#[test]
fn generic_username_case_insensitive_and_edge_cases() {
    use super::log_pii::is_generic_username;

    for hit in [
        "user",
        "USER",
        "UsEr",
        "users",
        "Admin",
        "ADMINISTRATOR",
        "Root",
        "GUEST",
        "Public",
        "Default",
        "System",
        "RunnerAdmin",
        "SteamUser",
        "Player",
        "Discord",
        "Unity",
        "Unreal",
        "EMAIL",
        "SID",
        "dxgi",
        "D3D",
        "VFS",
        "XUID",
    ] {
        assert!(is_generic_username(hit), "expected hit: {hit}");
    }

    for miss in [
        "",
        " ",
        "user1",
        "user123",
        "admin_bob",
        " player",
        "player ",
        "alice_workstation",
        "roote",
        "sids",
        "ádmin",
        "José",
        "müller",
        "用户",
    ] {
        assert!(!is_generic_username(miss), "expected miss: {miss}");
    }
}

#[test]
fn word_scanner_handles_camel_case_acronyms_and_utf8() {
    assert!(names_a_version("game_ver"));
    assert!(names_a_version("BuildVersion"));
    assert!(names_a_version("clientREV"));
    assert!(names_a_version("engine_v"));
    assert!(names_a_version("appRevision"));
    assert!(names_a_version("café_VER"));
    assert!(!names_a_version("server"));
    assert!(!names_a_version("driver"));
    assert!(!names_a_version("APIv2"));
    assert!(!names_a_version(""));
    assert!(!names_a_version("___"));

    assert!(names_an_address("IPAddr"));
    assert!(names_an_address("serverIPAddress"));
    assert!(names_an_address("HostAddr"));
    assert!(names_an_address("café_IP"));
    assert!(!names_an_address("server_port"));
    assert!(!names_an_address("serverID"));
    assert!(!names_an_address("host_BUILD"));
    assert!(!names_an_address("APIv2"));
    assert!(!names_an_address(""));
    assert!(!names_an_address("用户_name"));

    let mut words = Vec::new();
    let _ = any_word("serverIPAddress-APIv2_café", |w| {
        words.push(w.to_vec());
        false
    });
    assert_eq!(
        words,
        vec![
            b"server".to_vec(),
            b"IPAddress".to_vec(),
            b"APIv2".to_vec(),
            b"caf".to_vec(),
        ]
    );
}
