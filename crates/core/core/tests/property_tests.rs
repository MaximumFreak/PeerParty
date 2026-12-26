//! Zero-dependency deterministic property-based tests for `peerparty_core`.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use peerparty_core::inet::code::RoomCode;
use peerparty_core::inet::dht::B;
use peerparty_core::inet::public;
use peerparty_core::redact;

const CASES: usize = 1_500;

/// Minimal deterministic SplitMix64 PRNG (zero external dependencies).
#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn range_usize(&mut self, max: usize) -> usize {
        if max == 0 {
            0
        } else {
            (self.next_u64() as usize) % max
        }
    }

    fn gen_bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.range_usize(max_len + 1);
        (0..len).map(|_| self.next_u32() as u8).collect()
    }

    fn gen_bencode(&mut self, depth: usize) -> B {
        let tag = if depth == 0 {
            self.range_usize(2)
        } else {
            self.range_usize(4)
        };
        match tag {
            0 => B::Int(self.next_u64() as i64),
            1 => B::Bytes(self.gen_bytes(24)),
            2 => {
                let len = self.range_usize(5);
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.gen_bencode(depth - 1));
                }
                B::List(items)
            }
            _ => {
                let len = self.range_usize(5);
                let mut map = BTreeMap::new();
                for _ in 0..len {
                    let key = self.gen_bytes(12);
                    map.insert(key, self.gen_bencode(depth - 1));
                }
                B::Dict(map)
            }
        }
    }

    fn gen_messy_name(&mut self, max_len: usize) -> String {
        let len = self.range_usize(max_len + 1);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let c = match self.range_usize(16) {
                0 => char::from_u32(self.next_u32() % 0x20).unwrap_or(' '),
                1 => '\u{007f}',
                2 => '\u{200b}',
                3 => '\u{202e}',
                4 => '\u{feff}',
                5 => '\u{200f}',
                6 | 7 => ' ',
                8 => '\t',
                9 => '\n',
                10 => 'é',
                11 => '🎮',
                _ => char::from(b'!' + (self.next_u32() % 93) as u8),
            };
            s.push(c);
        }
        s
    }

    fn gen_public_ipv4(&mut self) -> Ipv4Addr {
        loop {
            let a = (self.next_u32() as u8).max(1);
            let b = self.next_u32() as u8;
            let c = self.next_u32() as u8;
            let d = (self.next_u32() as u8).max(1);
            let ip = Ipv4Addr::new(a, b, c, d);
            if !redact::is_local(IpAddr::V4(ip))
                && !redact::is_vlan_ip(ip)
                && a < 224
                && !(a == 198 && b & 0xfe == 18)
            {
                return ip;
            }
        }
    }

    fn gen_public_ipv6(&mut self) -> Ipv6Addr {
        loop {
            let s0 = 0x2000 | ((self.next_u32() as u16) & 0x1fff);
            let ip = Ipv6Addr::new(
                s0,
                self.next_u32() as u16,
                self.next_u32() as u16,
                self.next_u32() as u16,
                self.next_u32() as u16,
                self.next_u32() as u16,
                self.next_u32() as u16,
                (self.next_u32() as u16).max(1),
            );
            if !redact::is_local(IpAddr::V6(ip)) && !ip.is_multicast() {
                return ip;
            }
        }
    }
}

#[test]
fn room_code_parse_display_round_trip() {
    let seed = 0xc0de_0001_cafe_babe;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let code = RoomCode::generate();
        let canonical = code.to_string();
        assert_eq!(
            RoomCode::parse(&canonical).as_ref(),
            Some(&code),
            "seed={seed:#x} case={case} canonical={canonical}"
        );

        let mut variant = if rng.next_bool() {
            canonical.clone()
        } else {
            canonical.replacen("PP1-", "", 1)
        };
        if rng.next_bool()
            && let Some(rest) = variant.strip_prefix("PP1-")
        {
            variant = format!("LB1-{rest}");
        }
        if rng.next_bool() {
            variant = variant.to_ascii_lowercase();
        }
        if rng.next_bool() {
            variant = variant.replace('-', " ");
        } else if rng.next_bool() {
            variant = variant.replace('-', "");
        }
        if rng.next_bool() {
            let zero = if rng.next_bool() { "o" } else { "O" };
            let one = if rng.next_bool() { "l" } else { "I" };
            // Keep the optional PP1/LB1 prefix intact while injecting 0/1 typos into the body.
            let split = if variant.len() >= 3
                && (variant[..3].eq_ignore_ascii_case("PP1")
                    || variant[..3].eq_ignore_ascii_case("LB1"))
            {
                3
            } else {
                0
            };
            let (prefix, body) = variant.split_at(split);
            variant = format!("{prefix}{}", body.replace('0', zero).replace('1', one));
        }
        assert_eq!(
            RoomCode::parse(&variant).as_ref(),
            Some(&code),
            "seed={seed:#x} case={case} variant={variant:?}"
        );
        // Debug must only ever expose the fingerprint (checking !contains(&canonical[4..8])
        // flakes when 4 all-digit Crockford chars randomly appear inside the 8-hex fingerprint).
        assert_eq!(
            format!("{code:?}"),
            format!("RoomCode({})", code.fingerprint()),
            "seed={seed:#x} case={case} Debug must only show fingerprint"
        );

        // Panic-freedom on arbitrary invalid inputs.
        let junk = rng.gen_messy_name(48);
        let _ = RoomCode::parse(&junk);
    }
}

#[test]
fn redact_invariants_never_leak_raw_ips() {
    let seed = 0xc0de_0002_dead_beef;
    let mut rng = Rng::new(seed);
    let stand_in = Ipv4Addr::new(198, 18, 4, 9);
    let debug_mode = redact::debug();

    for case in 0..CASES {
        let ip4 = rng.gen_public_ipv4();
        let port = (rng.next_u32() % 65534 + 1) as u16;
        let sa4 = SocketAddr::new(IpAddr::V4(ip4), port);
        let raw4 = ip4.to_string();

        assert!(
            redact::has_address(&raw4),
            "seed={seed:#x} case={case} raw4={raw4}"
        );
        if !debug_mode {
            assert!(
                !redact::addr(sa4).contains(&raw4),
                "seed={seed:#x} case={case} addr leaked {raw4}"
            );
            let own4 = redact::own(sa4);
            assert!(
                !own4.contains(&raw4) && own4.ends_with(&format!(":{port}")),
                "seed={seed:#x} case={case} own4={own4} raw4={raw4}"
            );
            assert!(
                !redact::lan(sa4).contains(&raw4),
                "seed={seed:#x} case={case} lan leaked {raw4}"
            );
        }

        let with_port = format!("{raw4}:{port}");
        let scrubbed = redact::scrub("server_ip", &with_port, stand_in);
        let Some(clean) = scrubbed else {
            panic!("seed={seed:#x} case={case} scrub missed {with_port}");
        };
        assert!(
            !clean.contains(&raw4) && clean.ends_with(&format!(":{port}")),
            "seed={seed:#x} case={case} with_port={with_port} clean={clean}"
        );

        let ip6 = rng.gen_public_ipv6();
        let sa6 = SocketAddr::new(IpAddr::V6(ip6), port);
        let raw6 = ip6.to_string();
        assert!(
            redact::has_address(&raw6),
            "seed={seed:#x} case={case} raw6={raw6}"
        );
        if !debug_mode {
            assert!(
                !redact::addr(sa6).contains(&raw6),
                "seed={seed:#x} case={case} addr leaked {raw6}"
            );
            assert!(
                !redact::own(sa6).contains(&raw6),
                "seed={seed:#x} case={case} own leaked {raw6}"
            );
            assert!(
                !redact::lan(sa6).contains(&raw6),
                "seed={seed:#x} case={case} lan leaked {raw6}"
            );
        }
        let v6_with_port = format!("[{raw6}]:{port}");
        let scrubbed6 = redact::scrub("endpoint", &v6_with_port, stand_in);
        let Some(clean6) = scrubbed6 else {
            panic!("seed={seed:#x} case={case} scrub missed {v6_with_port}");
        };
        assert!(
            !clean6.contains(&raw6) && clean6.ends_with(&format!(":{port}")),
            "seed={seed:#x} case={case} v6_with_port={v6_with_port} clean6={clean6}"
        );

        let mut id = [0u8; 16];
        id[..8].copy_from_slice(&rng.next_u64().to_le_bytes());
        id[8..].copy_from_slice(&rng.next_u64().to_le_bytes());
        let si = redact::stand_in(&id);
        assert_eq!(si.octets()[0], 198, "seed={seed:#x} case={case}");
        assert_eq!(si.octets()[1] & 0xfe, 18, "seed={seed:#x} case={case}");
        assert!(
            redact::is_vlan_ip(redact::vlan_ip(&id)),
            "seed={seed:#x} case={case}"
        );
    }
}

#[test]
fn public_sanitize_name_invariants() {
    let seed = 0xc0de_0003_1234_5678;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let raw = if rng.range_usize(8) == 0 {
            let ip = rng.gen_public_ipv4();
            format!("{} {ip} {}", rng.gen_messy_name(6), rng.gen_messy_name(6))
        } else {
            rng.gen_messy_name(120)
        };
        let out = public::sanitize_name(&raw);
        assert!(!out.is_empty(), "seed={seed:#x} case={case} raw={raw:?}");
        assert!(
            out.chars().count() <= public::MAX_NAME,
            "seed={seed:#x} case={case} out={out:?}"
        );
        assert!(
            !out.chars().any(char::is_control),
            "seed={seed:#x} case={case} out={out:?}"
        );
        assert_eq!(out, out.trim(), "seed={seed:#x} case={case} out={out:?}");
        assert!(
            !redact::has_address(&out),
            "seed={seed:#x} case={case} out={out:?}"
        );
        assert_eq!(
            public::sanitize_name(&out),
            out,
            "seed={seed:#x} case={case} non-idempotent out={out:?}"
        );
    }
}

#[test]
fn bencode_round_trip_and_panic_freedom() {
    let seed = 0xc0de_0004_9876_5432;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let val = rng.gen_bencode(4);
        let enc = val.to_vec();
        let decoded = B::decode(&enc);
        assert_eq!(
            decoded.as_ref(),
            Some(&val),
            "seed={seed:#x} case={case} enc={enc:?}"
        );

        // Truncated valid encoding never panics and fails cleanly.
        if !enc.is_empty() {
            let cut = rng.range_usize(enc.len());
            assert_eq!(
                B::decode(&enc[..cut]),
                None,
                "seed={seed:#x} case={case} cut={cut}"
            );
        }

        // Arbitrary byte slices never panic.
        let junk = rng.gen_bytes(64);
        let _ = B::decode(&junk);

        // Deep nesting past 32 levels is rejected cleanly.
        let depth = 34 + rng.range_usize(64);
        let mut deep = vec![b'l'; depth];
        deep.resize(depth * 2, b'e');
        assert_eq!(B::decode(&deep), None, "seed={seed:#x} case={case}");
    }
}
