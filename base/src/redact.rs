//! Keeping internet addresses out of logs, the overlay, Settings and anything a game sees.
//!
//! Logs name an internet peer by a short tag ("peer-3fa9c1"): a keyed hash of its address
//! with a key made fresh for each run, so lines about the same peer match within one log
//! but the tag can't be turned back into the address (nor compared across runs or PCs).
//! `PEERPARTY_INET_DEBUG=1` logs real addresses, for troubleshooting.

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;

/// `PEERPARTY_INET_DEBUG=1`: show real addresses in logs and `--net-test`.
pub fn debug() -> bool {
    static D: OnceLock<bool> = OnceLock::new();
    *D.get_or_init(|| {
        std::env::var(peerparty_protocol::env::INET_DEBUG).is_ok_and(|v| v.trim() == "1")
    })
}

fn key() -> &'static [u8; 32] {
    static K: OnceLock<[u8; 32]> = OnceLock::new();
    K.get_or_init(crate::random_array)
}

fn hash(prefix: &str, what: &str) -> String {
    let m = crate::mac16(key(), &[what.as_bytes()]);
    format!("{prefix}-{:02x}{:02x}{:02x}", m[0], m[1], m[2])
}

/// An internet address as logs show it: a tag, or the address with `debug()`.
pub fn addr(a: SocketAddr) -> String {
    if debug() {
        a.to_string()
    } else {
        hash("peer", &a.to_string())
    }
}

/// Our own public address as logs show it: hidden but for the port (which tells NAT
/// types apart), or all of it with `debug()`.
pub fn own(a: SocketAddr) -> String {
    if debug() {
        a.to_string()
    } else {
        format!("<hidden>:{}", a.port())
    }
}

/// For LAN logs: addresses on the LAN or this PC as they are, anything else tagged.
pub fn lan(a: SocketAddr) -> String {
    if is_local(a.ip()) {
        a.to_string()
    } else {
        addr(a)
    }
}

/// Loopback, private, link-local or unspecified: not an internet address.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified()
                // 100.64/10 (carrier-grade NAT, and VPNs like Tailscale) and 198.18/15
                // (PeerParty's stand-in addresses for internet peers).
                || (v.octets()[0] == 100 && v.octets()[1] & 0xC0 == 64)
                || (v.octets()[0] == 198 && v.octets()[1] & 0xFE == 18)
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_local(IpAddr::V4(v4));
            }
            let s = v.segments()[0];
            v.is_loopback() || v.is_unspecified() || s & 0xfe00 == 0xfc00 || s & 0xffc0 == 0xfe80
        }
    }
}

/// Whether text has something that reads as an IP address in it ("1.2.3.4", with or
/// without a port, or an IPv6 address): display names that do are replaced.
pub fn has_address(s: &str) -> bool {
    if s.chars().any(is_wide) {
        return has_address(&narrow(s));
    }
    // Dotted quads anywhere, with any separators around them.
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let mut j = i;
            let mut groups = 0;
            loop {
                let start = j;
                while j < b.len() && b[j].is_ascii_digit() && j - start < 3 {
                    j += 1;
                }
                if j == start {
                    break;
                }
                groups += 1;
                if groups == 4 || j >= b.len() || !matches!(b[j], b'.' | b',' | b'_' | b'-' | b' ')
                {
                    break;
                }
                j += 1;
            }
            if groups >= 4 {
                return true;
            }
        }
        i += 1;
    }
    let is_v6 = |p: &str| {
        let p = trim_v6_tail(p);
        p.matches(':').count() >= 2 && p.parse::<std::net::Ipv6Addr>().is_ok()
    };
    s.split(|c: char| !(c.is_ascii_hexdigit() || c == ':' || c == '.'))
        .any(|p| {
            is_v6(p)
                || p.strip_prefix(':')
                    .filter(|r| !r.starts_with(':'))
                    .is_some_and(is_v6)
        })
}

/// Strips trailing sentence punctuation (`.` or a single `:`, keeping `::`) from an IPv6
/// candidate run so `"2001:db8::1."` and `"2001:db8::1:"` still parse as addresses.
fn trim_v6_tail(s: &str) -> &str {
    let s = s.trim_end_matches('.');
    if s.ends_with(':') && !s.ends_with("::") {
        &s[..s.len() - 1]
    } else {
        s
    }
}

/// A dotted quad starting at `i` (not part of a longer run of digits and dots): the
/// address and where it ends.
fn quad(b: &[u8], i: usize) -> Option<(Ipv4Addr, usize)> {
    let mut j = i;
    let mut o = [0u8; 4];
    for (g, slot) in o.iter_mut().enumerate() {
        if g > 0 {
            if b.get(j) != Some(&b'.') {
                return None;
            }
            j += 1;
        }
        let start = j;
        while j < b.len() && b[j].is_ascii_digit() && j - start < 3 {
            j += 1;
        }
        if j == start {
            return None;
        }
        *slot = std::str::from_utf8(&b[start..j]).ok()?.parse().ok()?;
    }
    // "1.2.3.4.5" or "1.2.3.45678" is something else (a version, a number).
    if b.get(j).is_some_and(u8::is_ascii_digit)
        || (b.get(j) == Some(&b'.') && b.get(j + 1).is_some_and(u8::is_ascii_digit))
    {
        return None;
    }
    Some((Ipv4Addr::from(o), j))
}

/// Stand-ins, virtual LAN addresses, this PC, masks, multicast and broadcast say nothing
/// about where anyone is.
fn says_nothing(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    (o[0] == 198 && o[1] & 0xFE == 18)
        || is_vlan_ip(ip)
        || ip.is_loopback()
        || o[0] == 0
        || o[0] >= 224
}

/// The first digit (zero) of each run of ten decimal digits Unicode has besides ASCII's
/// (category Nd): full-width, Arabic-Indic, Devanagari, Thai, the mathematical bold and
/// monospace sets and the rest. Each run is 0 to 9 in order.
const DIGIT_ZEROS: [u32; 43] = [
    0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6, 0x0D66,
    0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90,
    0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10,
    0x104A0, 0x11066, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6,
];

/// The value of a decimal digit from any script but ASCII's.
fn other_digit(c: char) -> Option<u8> {
    let c = c as u32;
    DIGIT_ZEROS
        .iter()
        .find(|z| (**z..**z + 10).contains(&c))
        .map(|z| (c - z) as u8)
}

/// Digits from other scripts ("١٩٢", full-width "１９２") and the full-width or ideographic
/// dot and full-width colon ("１９２．１６８．０．１"), which read as an address to a
/// person or a game that converts them.
fn is_wide(c: char) -> bool {
    matches!(c, '\u{FF0E}' | '\u{FF1A}' | '\u{3002}' | '\u{FF61}') || other_digit(c).is_some()
}

/// `s` with such digits, dots and colons as ASCII.
fn narrow(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{FF0E}' | '\u{3002}' | '\u{FF61}' => '.',
            '\u{FF1A}' => ':',
            c => other_digit(c).map_or(c, |d| char::from(b'0' + d)),
        })
        .collect()
}

/// LAN ranges that don't read as a version stuck to a word, as "v10.0.0.1" does:
/// 192.168/16, 172.16/12, link-local and carrier-grade NAT.
fn plainly_lan(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    (o[0] == 192 && o[1] == 168)
        || (o[0] == 172 && o[1] & 0xF0 == 16)
        || ip.is_link_local()
        || (o[0] == 100 && o[1] & 0xC0 == 64)
}

/// Whether `ip` in game data is an address to hide. `port`: it had one (":7777");
/// `apart`: it was the whole value, or a whole item in it (quoted, or between the
/// punctuation of a list or of JSON).
fn hides(ip: Ipv4Addr, port: bool, apart: bool) -> bool {
    // Public addresses only with a port or set apart: "1.0.7.2" in a sentence is more
    // likely a version than an address.
    !says_nothing(ip) && (port || apart || is_local(ip.into()))
}

/// Whether an attribute's name says its value is a version: one of its words is "ver",
/// "rev" or "v", or ends in "version", "build" or "revision" ("game_ver", "BuildVersion").
/// Words, not letters anywhere: "server" and "driver" have "ver" in them, and a server's
/// address under such a key was kept as if it were a version.
fn names_a_version(key: &str) -> bool {
    key_words(key).iter().any(|w| {
        matches!(w.as_str(), "ver" | "rev" | "v")
            || ["version", "build", "revision"]
                .iter()
                .any(|s| w.ends_with(s))
    })
}

/// An attribute name's words, lower case: split at anything not a letter or digit, and
/// where a capital follows a small letter ("ServerAddress": "server", "address").
fn key_words(key: &str) -> Vec<String> {
    let (mut words, mut cur, mut was_lower) = (Vec::new(), String::new(), false);
    for c in key.chars().chain(std::iter::once('\0')) {
        let alnum = c.is_ascii_alphanumeric();
        if (!alnum || (c.is_ascii_uppercase() && was_lower)) && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        if alnum {
            cur.push(c.to_ascii_lowercase());
        }
        was_lower = c.is_ascii_lowercase();
    }
    words
}

/// Whether an attribute's name says its value is an address ("ip", "HostAddr",
/// "server_ip"), and not a number about one ("host_port", "server_id").
fn names_an_address(key: &str) -> bool {
    let words = key_words(key);
    let addressy = |w: &str| {
        matches!(
            w,
            "ip" | "ipv4"
                | "addr"
                | "address"
                | "host"
                | "server"
                | "endpoint"
                | "hostip"
                | "serverip"
                | "ipaddr"
                | "ipaddress"
                | "hostaddr"
                | "serveraddr"
        )
    };
    let other = |w: &str| {
        matches!(
            w,
            "port"
                | "id"
                | "count"
                | "num"
                | "number"
                | "time"
                | "score"
                | "version"
                | "ver"
                | "build"
        )
    };
    words.iter().any(|w| addressy(w)) && !words.iter().any(|w| other(w))
}

/// An integer that holds an IPv4 address (`Value::Int`), under a key that names one
/// (`names_an_address`): the same number for `with`, in the same byte order (`ntohl`'s,
/// or an `in_addr` read as a little-endian integer) and the same sign (a 32-bit value
/// stored signed). `None`: nothing to replace. Without such a key a number is left alone:
/// seeds, scores and hashes are numbers of the same size.
pub fn scrub_int(key: &str, v: i64, with: Ipv4Addr) -> Option<i64> {
    if !names_an_address(key) {
        return None;
    }
    let (raw, signed) = if (0..=u32::MAX as i64).contains(&v) {
        (v as u32, false)
    } else if (i32::MIN as i64..0).contains(&v) {
        (v as i32 as u32, true)
    } else {
        return None;
    };
    // Four octets, the first not 0 whichever end it's at ("7777" is a port).
    if raw < 1 << 24 || raw & 0xFF == 0 {
        return None;
    }
    let (be, le) = (Ipv4Addr::from(raw), Ipv4Addr::from(raw.swap_bytes()));
    // A stand-in, virtual LAN address or this PC in either order is that (the other order
    // reads as some public address, which it isn't).
    let ours = |ip: Ipv4Addr| {
        ip.is_loopback() || (ip.octets()[0] == 198 && ip.octets()[1] & 0xFE == 18) || is_vlan_ip(ip)
    };
    if ours(be) || ours(le) {
        return None;
    }
    let hide = |ip: Ipv4Addr| hides(ip, false, true);
    let as_be = match (hide(be), hide(le)) {
        (false, false) => return None,
        (true, false) => true,
        (false, true) => false,
        // Both read as one: the order that gives a LAN address (what games put there
        // most), else `ntohl`'s.
        (true, true) => !(is_local(le.into()) && !is_local(be.into())),
    };
    let w = if as_be {
        u32::from(with)
    } else {
        u32::from(with).swap_bytes()
    };
    Some(if signed { w as i32 as i64 } else { w as i64 })
}

/// `s` (the value of attribute `key`) with the IP addresses in it replaced by `with`,
/// keeping ports: "203.0.113.5:7777" becomes "198.18.4.9:7777", "[2001:db8::1]:80"
/// becomes "198.18.4.9:80". `None`: nothing to replace. Values of keys that name a
/// version or build keep public-looking quads that stand alone ("1.0.7.2").
/// Full-width digits ("２０３．０．１１３．５") are read as ASCII; a value with an
/// address in them comes back in ASCII.
pub fn scrub(key: &str, s: &str, with: Ipv4Addr) -> Option<String> {
    if s.chars().any(is_wide) {
        return scrub_ascii(key, &narrow(s), with);
    }
    scrub_ascii(key, s, with)
}

fn scrub_ascii(key: &str, s: &str, with: Ipv4Addr) -> Option<String> {
    // Every address has a digit or a colon; most values (names, flags) have neither,
    // and get through without a buffer made for them.
    if !s.bytes().any(|c| c.is_ascii_digit() || c == b':') {
        return None;
    }
    let versiony = names_a_version(key);
    let whole = s.trim();
    let b = s.as_bytes();
    let repl = with.to_string();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    // What sets an item apart inside a value: quotes, and the punctuation of lists,
    // "key=value" pairs and JSON.
    let opens = |i: usize| {
        i == 0
            || matches!(
                b[i - 1],
                b'"' | b'\'' | b'=' | b':' | b'[' | b'{' | b'(' | b',' | b';' | b'|'
            )
    };
    let closes = |end: usize| {
        end == b.len()
            || matches!(
                b[end],
                b'"' | b'\'' | b']' | b'}' | b')' | b',' | b';' | b'|'
            )
    };
    while i < b.len() {
        let starts = |i: usize| i == 0 || !(b[i - 1].is_ascii_hexdigit() || b[i - 1] == b'.');
        // IPv4: after anything but a digit or a dot ("ip:1.2.3.4:7777", `"1.2.3.4"`). A
        // v4-mapped v6 ("::ffff:1.2.3.4") is taken whole by the v6 pass below, which
        // comes to it first.
        if b[i].is_ascii_digit()
            && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.'))
            && let Some((ip, end)) = quad(b, i)
        {
            let digits = |from: usize| {
                b[from.min(b.len())..]
                    .iter()
                    .take_while(|c| c.is_ascii_digit())
                    .count()
            };
            // ":7777", and "1.2.3.4 7777" when that is the whole value.
            let port = (b.get(end) == Some(&b':') && digits(end + 1) > 0)
                || (b.get(end) == Some(&b' ')
                    && s[..i].trim().is_empty()
                    && (2..=5).contains(&digits(end + 1))
                    && end + 1 + digits(end + 1) == s.trim_end().len());
            // Stuck to a word ("v1.0.7.2", "build10.0.0.1"): an address only with a port,
            // or in a LAN range no version looks like ("x192.168.1.20").
            let glued = i > 0 && b[i - 1].is_ascii_alphabetic();
            let apart = &s[i..end] == whole || (opens(i) && closes(end));
            let hide = if glued {
                (port || plainly_lan(ip)) && !says_nothing(ip)
            } else {
                hides(ip, port, apart && !versiony)
            };
            if hide {
                out.push_str(&s[last..i]);
                out.push_str(&repl);
                last = end;
            }
            i = end;
            continue;
        }
        // IPv6: a run of hex digits, colons and dots (and a %zone) that parses as one.
        if (b[i].is_ascii_hexdigit() || b[i] == b':') && starts(i) {
            let mut end = i;
            while end < b.len() && (b[end].is_ascii_hexdigit() || matches!(b[end], b':' | b'.')) {
                end += 1;
            }
            let word = trim_v6_tail(&s[i..end]);
            let v6_end = i + word.len();
            let mut stop = v6_end;
            if v6_end == end && b.get(end) == Some(&b'%') {
                stop = end + 1;
                while stop < b.len()
                    && (b[stop].is_ascii_alphanumeric() || matches!(b[stop], b'-' | b'_'))
                {
                    stop += 1;
                }
            }
            if word.matches(':').count() >= 2
                && let Ok(v6) = word.parse::<std::net::Ipv6Addr>()
            {
                if !v6.is_loopback()
                    && !v6.is_unspecified()
                    && !v6.is_multicast()
                    && !v6.to_ipv4_mapped().is_some_and(says_nothing)
                {
                    // "[v6]:port" becomes "v4:port".
                    let (from, to) = if i > 0 && b[i - 1] == b'[' && b.get(stop) == Some(&b']') {
                        (i - 1, stop + 1)
                    } else {
                        (i, stop)
                    };
                    if from >= last {
                        out.push_str(&s[last..from]);
                        out.push_str(&repl);
                        last = to;
                    }
                }
                i = stop;
                continue;
            }
            // Not one address: look inside the run, which can hold a v4 one after a
            // colon or a dot ("0:203.0.113.5:7777", "ad:203.0.113.5").
        }
        i += 1;
    }
    if last == 0 {
        return None;
    }
    out.push_str(&s[last..]);
    Some(out)
}

/// A stand-in IPv4 address for a peer we only reach through an internet tunnel, for
/// games that ask where a player is: stable for the peer, in 198.18.0.0/15 (reserved
/// for benchmarking, never routed on the internet), never its real address.
pub fn stand_in(id: &[u8; 16]) -> std::net::Ipv4Addr {
    let h = crate::mac16(&[0x5a; 32], &[b"peerparty stand-in address", id]);
    std::net::Ipv4Addr::new(198, 18 + (h[0] & 1), h[1], 1 + h[2] % 254)
}

/// Whether `ip` is in PeerParty's virtual LAN range (`10.240.0.0/12`, mask `255.240.0.0`).
/// RFC1918 private so games treat it as a real LAN subnet, yet kept well clear of typical
/// home and office `10.0.x.y` subnets.
pub fn is_vlan_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 && (o[1] & 0xF0) == 240
}

/// A stable virtual LAN IPv4 address for a peer, in `10.241.0.1`..`10.255.255.254`
/// (inside `10.240.0.0/12`, leaving `10.240.x.y` clear for local fallbacks). Derived from
/// the peer's id so every copy on the LAN or internet agrees on it without revealing any
/// real address.
pub fn vlan_ip(id: &[u8; 16]) -> Ipv4Addr {
    let h = crate::mac16(&[0x5a; 32], &[b"peerparty virtual lan address", id]);
    Ipv4Addr::new(10, 241 + (h[0] % 15), h[1], 1 + (h[2] % 254))
}

/// A deterministic locally-administered unicast MAC address (`02:50:50:xx:yy:zz`) for a
/// peer's virtual LAN adapter, so engines that derive machine ids from adapter MACs see
/// each copy as a distinct machine.
pub fn vlan_mac(id: &[u8; 16]) -> [u8; 6] {
    let h = crate::mac16(&[0x5a; 32], &[b"peerparty virtual lan mac", id]);
    [0x02, 0x50, 0x50, h[0], h[1], h[2]]
}

/// Strips personal details from a log line before it reaches disk: usernames in file
/// paths (`C:\Users\<user>`, `/home/<user>`, Wine `Z:\home\<user>`, custom `USERPROFILE`
/// / `HOME` roots), the OS login name, the PC's hostname, email addresses and Windows
/// user SIDs. Always on, even with `PEERPARTY_INET_DEBUG=1`.
pub fn log_line(s: &str) -> Cow<'_, str> {
    redact_log_line_with(s, log_pii())
}

/// Personal details gathered once from the process environment (safe under the Windows
/// loader lock: reads only the process environment block).
struct LogPii {
    /// Exact home/profile roots to replace (longest first): `(needle, replacement)`.
    home_prefixes: Vec<(String, String)>,
    /// Machine hostname / computer name to replace on word boundaries (longest first).
    hostnames: Vec<String>,
    /// OS login / profile folder names to replace on word boundaries (longest first).
    usernames: Vec<String>,
}

fn log_pii() -> &'static LogPii {
    static PII: OnceLock<LogPii> = OnceLock::new();
    PII.get_or_init(LogPii::from_env)
}

impl LogPii {
    fn from_env() -> Self {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let userprofile = var("USERPROFILE");
        let home = var("HOME");
        let path_envs: Vec<String> = [
            "LOCALAPPDATA",
            "APPDATA",
            "TEMP",
            "TMP",
            "OneDrive",
            "OneDriveConsumer",
            "OneDriveCommercial",
        ]
        .into_iter()
        .filter_map(var)
        .collect();
        let users: Vec<String> = ["USERNAME", "USER", "LOGNAME"]
            .into_iter()
            .filter_map(var)
            .collect();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut hosts: Vec<String> = ["COMPUTERNAME", "HOSTNAME"]
            .into_iter()
            .filter_map(var)
            .collect();
        #[cfg(unix)]
        if hosts.is_empty()
            && let Ok(h) = std::fs::read_to_string("/etc/hostname")
        {
            let h = h.trim();
            if !h.is_empty() {
                hosts.push(h.to_string());
            }
        }
        Self::build(
            userprofile.as_deref(),
            home.as_deref(),
            &path_envs,
            &users,
            &hosts,
        )
    }

    fn build(
        userprofile: Option<&str>,
        home: Option<&str>,
        path_envs: &[String],
        raw_users: &[String],
        raw_hosts: &[String],
    ) -> Self {
        let mut home_prefixes: Vec<(String, String)> = Vec::new();
        let mut candidate_users: Vec<String> = raw_users.to_vec();

        for root in [userprofile, home].into_iter().flatten() {
            let trimmed = root.trim().trim_end_matches(['\\', '/']);
            if trimmed.is_empty() || is_bare_root(trimmed) {
                continue;
            }
            if let Some((prefix, repl, seg)) = extract_user_dir_prefix(trimmed) {
                add_path_variants(&mut home_prefixes, &prefix, &repl);
                candidate_users.push(seg);
            } else {
                add_path_variants(&mut home_prefixes, trimmed, "<home>");
            }
        }

        for p in path_envs {
            if let Some((prefix, repl, seg)) = extract_user_dir_prefix(p.trim()) {
                add_path_variants(&mut home_prefixes, &prefix, &repl);
                candidate_users.push(seg);
            }
        }

        home_prefixes.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        home_prefixes.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));

        let mut hostnames: Vec<String> = Vec::new();
        for h in raw_hosts {
            let h = h.trim();
            if h.len() >= 3 && !is_generic_hostname(h) {
                hostnames.push(h.to_string());
            }
            if let Some((short, _)) = h.split_once('.')
                && short.len() >= 3
                && !is_generic_hostname(short)
            {
                hostnames.push(short.to_string());
            }
        }
        hostnames.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        hostnames.dedup_by(|a, b| a.eq_ignore_ascii_case(b));

        let mut usernames: Vec<String> = candidate_users
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| u.len() >= 3 && !is_generic_username(u) && !is_non_personal_user_dir(u))
            .collect();
        usernames.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        usernames.dedup_by(|a, b| a.eq_ignore_ascii_case(b));

        Self {
            home_prefixes,
            hostnames,
            usernames,
        }
    }
}

fn is_bare_root(p: &str) -> bool {
    let b = p.as_bytes();
    b.is_empty()
        || p == "/"
        || p == "\\"
        || (b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

fn add_path_variants(out: &mut Vec<(String, String)>, path: &str, repl: &str) {
    let path = path.trim_end_matches(['\\', '/']);
    let repl = repl.trim_end_matches(['\\', '/']);
    if path.is_empty() || is_bare_root(path) {
        return;
    }
    out.push((path.to_string(), repl.to_string()));
    if path.contains('\\') {
        out.push((path.replace('\\', "/"), repl.replace('\\', "/")));
        out.push((path.replace('\\', "\\\\"), repl.replace('\\', "\\\\")));
    }
    // Unix paths also appear through Wine/Proton as `Z:\...`, `Z:/...`, and JSON-escaped `Z:\\...`.
    if path.starts_with('/') {
        let repl_bs = if repl.starts_with('/') {
            format!("Z:{}", repl.replace('/', "\\"))
        } else {
            repl.to_string()
        };
        let repl_fs = if repl.starts_with('/') {
            format!("Z:{repl}")
        } else {
            repl.to_string()
        };
        let repl_esc = if repl.starts_with('/') {
            format!("Z:{}", repl.replace('/', "\\\\"))
        } else {
            repl.to_string()
        };
        out.push((format!("Z:{}", path.replace('/', "\\")), repl_bs));
        out.push((format!("Z:{path}"), repl_fs));
        out.push((format!("Z:{}", path.replace('/', "\\\\")), repl_esc));
    }
}

/// If `path` contains a user-home segment (`\Users\<name>`, `/home/<name>`,
/// `\Documents and Settings\<name>`, `/Users/<name>`), returns `(prefix, redacted_prefix, name)`.
fn extract_user_dir_prefix(path: &str) -> Option<(String, String, String)> {
    const MARKERS: [&str; 6] = [
        "\\users\\",
        "/users/",
        "\\documents and settings\\",
        "/documents and settings/",
        "/home/",
        "\\home\\",
    ];
    let lower = path.to_ascii_lowercase();
    for m in MARKERS {
        let Some(pos) = lower.find(m) else { continue };
        let seg_start = pos + m.len();
        let rest = &path[seg_start..];
        let seg_len = rest.find(['\\', '/']).unwrap_or(rest.len());
        let seg = &rest[..seg_len];
        if seg.is_empty() || seg == "<user>" || is_non_personal_user_dir(seg) {
            continue;
        }
        let prefix = path[..seg_start + seg_len].to_string();
        let repl = format!("{}<user>", &path[..seg_start]);
        return Some((prefix, repl, seg.to_string()));
    }
    None
}

fn is_non_personal_user_dir(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "public" | "default" | "default user" | "all users" | "defaultapppool"
    )
}

fn is_generic_username(u: &str) -> bool {
    matches!(
        u.to_ascii_lowercase().as_str(),
        "user"
            | "users"
            | "admin"
            | "administrator"
            | "root"
            | "guest"
            | "public"
            | "default"
            | "system"
            | "local"
            | "home"
            | "temp"
            | "tmp"
            | "test"
            | "runner"
            | "runneradmin"
            | "steamuser"
            | "deck"
            | "player"
            | "host"
            | "client"
            | "game"
            | "server"
            | "steam"
            | "peer"
            | "lan"
            | "log"
            | "logs"
            | "window"
            | "screen"
            | "save"
            | "saves"
            | "input"
            | "video"
            | "audio"
            | "voice"
            | "main"
            | "init"
            | "none"
            | "null"
            | "true"
            | "false"
            | "auto"
            | "open"
            | "close"
            | "start"
            | "stop"
            | "error"
            | "warn"
            | "info"
            | "debug"
            | "hook"
            | "shell"
            | "pipe"
            | "port"
            | "addr"
            | "name"
            | "file"
            | "path"
            | "dir"
            | "data"
            | "app"
            | "bin"
            | "lib"
            | "dll"
            | "exe"
            | "win"
            | "linux"
            | "wine"
            | "proton"
            | "vulkan"
            | "dxgi"
            | "d3d"
            | "gpu"
            | "cpu"
            | "fps"
            | "pad"
            | "mouse"
            | "key"
            | "keys"
            | "mode"
            | "slot"
            | "copy"
            | "pane"
            | "session"
            | "lobby"
            | "room"
            | "chat"
            | "mesh"
            | "inet"
            | "stun"
            | "dht"
            | "udp"
            | "tcp"
            | "http"
            | "https"
            | "dns"
            | "tls"
            | "ssl"
            | "ipc"
            | "shm"
            | "vfs"
            | "ini"
            | "reg"
            | "xuid"
            | "eos"
            | "ugs"
            | "gfwl"
            | "xbox"
            | "playfab"
            | "photon"
            | "galaxy"
            | "discord"
            | "vivox"
            | "fusion"
            | "unity"
            | "unreal"
            | "email"
            | "sid"
    )
}

fn is_generic_hostname(h: &str) -> bool {
    matches!(
        h.to_ascii_lowercase().as_str(),
        "localhost"
            | "local"
            | "host"
            | "pc"
            | "linux"
            | "ubuntu"
            | "windows"
            | "steamdeck"
            | "archlinux"
            | "fedora"
            | "debian"
            | "runner"
            | "github"
    )
}

fn redact_log_line_with<'a>(s: &'a str, pii: &LogPii) -> Cow<'a, str> {
    let mut cur: Cow<'a, str> = Cow::Borrowed(s);
    for (needle, repl) in &pii.home_prefixes {
        if let Some(next) = replace_path_prefix(&cur, needle, repl) {
            cur = Cow::Owned(next);
        }
    }
    if let Some(next) = scrub_user_paths(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_emails(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_sids(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_room_codes(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_github_tokens(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_bearer_tokens(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_ipc_tokens(&cur) {
        cur = Cow::Owned(next);
    }
    for host in &pii.hostnames {
        if let Some(next) = replace_word_ci(&cur, host, "<host>") {
            cur = Cow::Owned(next);
        }
    }
    for user in &pii.usernames {
        if let Some(next) = replace_word_ci(&cur, user, "<user>") {
            cur = Cow::Owned(next);
        }
    }
    cur
}

/// Case-insensitive prefix match at `s[i..]` returning the byte length matched in `s`.
/// Uses a fast byte loop for ASCII needles and char-by-char folding for non-ASCII needles
/// so multi-byte UTF-8 usernames never split a character boundary.
fn match_ci_at(s: &str, i: usize, needle: &str) -> Option<usize> {
    if needle.is_ascii() {
        let end = i.checked_add(needle.len())?;
        if end <= s.len()
            && s.is_char_boundary(end)
            && s.as_bytes()[i..end].eq_ignore_ascii_case(needle.as_bytes())
        {
            return Some(needle.len());
        }
        return None;
    }
    let mut s_chars = s[i..].char_indices();
    let mut matched = 0;
    for nc in needle.chars() {
        let (off, sc) = s_chars.next()?;
        if !sc.to_lowercase().eq(nc.to_lowercase()) {
            return None;
        }
        matched = off + sc.len_utf8();
    }
    Some(matched)
}

fn is_path_token_start(s: &str, i: usize, allow_backslash: bool) -> bool {
    if i == 0 {
        return true;
    }
    let prev = s.as_bytes()[i - 1];
    matches!(
        prev,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | b'"'
            | b'\''
            | b'='
            | b'('
            | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'<'
            | b'>'
    ) || (allow_backslash && prev == b'\\')
}

fn is_path_or_file_uri_start(s: &str, i: usize) -> bool {
    is_path_token_start(s, i, false)
        || (i >= 7 && s.as_bytes()[i - 7..i].eq_ignore_ascii_case(b"file://"))
}

fn is_path_token_end(s: &str, end: usize) -> bool {
    if end >= s.len() {
        return true;
    }
    matches!(
        s.as_bytes()[end],
        b'\\'
            | b'/'
            | b' '
            | b'\t'
            | b'\r'
            | b'\n'
            | b'"'
            | b'\''
            | b')'
            | b']'
            | b'}'
            | b','
            | b';'
            | b':'
            | b'>'
    )
}

fn rewrite_matches(
    s: &str,
    repl: &str,
    mut find_next: impl FnMut(&str, usize) -> Option<(usize, usize)>,
) -> Option<String> {
    let mut out: Option<String> = None;
    let mut last = 0;
    while last < s.len() {
        let Some((start, end)) = find_next(s, last) else {
            break;
        };
        let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
        buf.push_str(&s[last..start]);
        buf.push_str(repl);
        last = end;
    }
    out.map(|mut buf| {
        buf.push_str(&s[last..]);
        buf
    })
}

/// Replaces PeerParty room codes (`PP1-XXXX-...`) with `<room-code>`.
fn scrub_room_codes(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'-') {
        return None;
    }
    rewrite_matches(s, "<room-code>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 4 < b.len() {
            if (i == 0 || !b[i - 1].is_ascii_alphanumeric()) && starts_ci(b, i, b"pp1-") {
                let mut end = i + 4;
                let mut alnum = 0usize;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'-') {
                    if b[end].is_ascii_alphanumeric() {
                        alnum += 1;
                    }
                    end += 1;
                }
                while end > i + 4 && b[end - 1] == b'-' {
                    end -= 1;
                }
                if alnum >= 4 {
                    return Some((i, end));
                }
                i = end;
                continue;
            }
            i += 1;
        }
        None
    })
}

/// Replaces GitHub personal/OAuth tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`).
fn scrub_github_tokens(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'_') {
        return None;
    }
    const PREFIXES: &[&[u8]] = &[b"github_pat_", b"ghp_", b"gho_", b"ghu_", b"ghs_", b"ghr_"];
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 14 <= b.len() {
            if (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
                && let Some(p) = PREFIXES.iter().find(|p| b[i..].starts_with(p))
            {
                let body_start = i + p.len();
                let mut end = body_start;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                    end += 1;
                }
                if end - body_start >= 10 {
                    return Some((i, end));
                }
                i = end;
                continue;
            }
            i += 1;
        }
        None
    })
}

/// Replaces HTTP `Bearer <token>` values while keeping the `Bearer ` prefix.
fn scrub_bearer_tokens(s: &str) -> Option<String> {
    if s.len() < 15 || !s.as_bytes().iter().any(|&c| c == b'b' || c == b'B') {
        return None;
    }
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 15 <= b.len() {
            if (i == 0 || !b[i - 1].is_ascii_alphanumeric()) && starts_ci(b, i, b"bearer") {
                let mut tok_start = i + 6;
                if tok_start < b.len() && matches!(b[tok_start], b' ' | b'\t') {
                    while tok_start < b.len() && matches!(b[tok_start], b' ' | b'\t') {
                        tok_start += 1;
                    }
                    let mut end = tok_start;
                    while end < b.len()
                        && (b[end].is_ascii_alphanumeric()
                            || matches!(b[end], b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-'))
                    {
                        end += 1;
                    }
                    if end - tok_start >= 8 {
                        return Some((tok_start, end));
                    }
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        None
    })
}

/// Replaces local IPC auth tokens in `tcp://<host>:<port>#<hex>` URIs.
fn scrub_ipc_tokens(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'#') {
        return None;
    }
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 15 <= b.len() {
            if starts_ci(b, i, b"tcp://") {
                let mut hash = i + 6;
                while hash < b.len()
                    && (b[hash].is_ascii_alphanumeric()
                        || matches!(b[hash], b'.' | b':' | b'[' | b']' | b'-'))
                {
                    hash += 1;
                }
                if hash < b.len() && b[hash] == b'#' {
                    let tok_start = hash + 1;
                    let mut end = tok_start;
                    while end < b.len() && b[end].is_ascii_hexdigit() {
                        end += 1;
                    }
                    if end - tok_start >= 8 && (end == b.len() || !b[end].is_ascii_alphanumeric()) {
                        return Some((tok_start, end));
                    }
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        None
    })
}

fn replace_path_prefix(s: &str, needle: &str, repl: &str) -> Option<String> {
    if needle.is_empty() || (needle.is_ascii() && s.len() < needle.len()) {
        return None;
    }
    // Drive-letter prefixes (`C:\...`) can sit right after `\\?\`, `\??\`, or `file:///`.
    let drive_prefix = needle.len() >= 2
        && needle.as_bytes()[0].is_ascii_alphabetic()
        && needle.as_bytes()[1] == b':';
    rewrite_matches(s, repl, |s, from| {
        for (off, _) in s[from..].char_indices() {
            let i = from + off;
            let file_uri_start = i >= 7
                && s.as_bytes()[i - 7..i].eq_ignore_ascii_case(b"file://")
                && (needle.starts_with('/') || drive_prefix);
            let file_uri_drive =
                drive_prefix && i >= 8 && s.as_bytes()[i - 8..i].eq_ignore_ascii_case(b"file:///");
            if (is_path_token_start(s, i, drive_prefix) || file_uri_start || file_uri_drive)
                && let Some(len) = match_ci_at(s, i, needle)
                && is_path_token_end(s, i + len)
            {
                return Some((i, i + len));
            }
        }
        None
    })
}

/// Replaces the username segment after user-directory markers (`\Users\`, `C:/Users/`,
/// `/Users/`, `\Documents and Settings\`, `\home\`, `Z:/home/`, `/home/`) even when the
/// path doesn't match the current process's env vars.
fn scrub_user_paths(s: &str) -> Option<String> {
    if !s.as_bytes().iter().any(|&b| b == b'\\' || b == b'/') {
        return None;
    }
    rewrite_matches(s, "<user>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if b[i] != b'\\' && b[i] != b'/' {
                i += 1;
                continue;
            }
            if let Some((seg_start, seg_end)) = match_user_path_at(s, i) {
                let seg = &s[seg_start..seg_end];
                if !seg.is_empty() && seg != "<user>" && !is_non_personal_user_dir(seg) {
                    return Some((seg_start, seg_end));
                }
                i = seg_end;
                continue;
            }
            i += 1;
        }
        None
    })
}

fn match_user_marker_ci(b: &[u8], at: usize) -> Option<usize> {
    [b"users".as_slice(), b"documents and settings", b"home"]
        .into_iter()
        .find(|m| starts_ci(b, at, m))
        .map(|m| m.len())
}

fn match_user_path_at(s: &str, i: usize) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let sep = b[i];
    // Handle JSON-escaped `\\Users\\` as well as single `\` or `/`.
    let lead_len = if sep == b'\\' && b.get(i + 1) == Some(&b'\\') {
        2
    } else {
        1
    };
    let after_lead = i + lead_len;
    let preceded_by_drive = i >= 2 && b[i - 1] == b':' && b[i - 2].is_ascii_alphabetic();
    let preceded_by_file_uri = i >= 7 && b[i - 7..i].eq_ignore_ascii_case(b"file://");
    let at_token_start = is_path_or_file_uri_start(s, i);

    let (marker_len, is_home_slash) = if sep == b'\\' {
        // Backslash paths never appear in HTTP URLs: accept drive, NT device
        // (`\Device\HarddiskVolume3\Users\`), Volume GUID, and UNC paths alike.
        (match_user_marker_ci(b, after_lead)?, false)
    } else {
        // Forward-slash paths: with a Windows drive (`C:/Users/`, `Z:/home/`) or WSL mount
        // (`/mnt/c/Users/`) any case is a path; otherwise accept `/Users/`, `/home/`,
        // `/var/home/` (immutable distros), and `/run/host/home/` (Flatpak / Pressure Vessel)
        // while leaving HTTP routes like `https://.../users/123` or `GET /users/v1` intact.
        let preceded_by_wsl_mnt = i >= 6
            && b[i - 1].is_ascii_alphabetic()
            && &b[i - 6..i - 1] == b"/mnt/"
            && is_path_or_file_uri_start(s, i - 6);
        let preceded_by_var_or_host =
            (i >= 4 && &b[i - 4..i] == b"/var" && is_path_or_file_uri_start(s, i - 4))
                || (i >= 9 && &b[i - 9..i] == b"/run/host" && is_path_or_file_uri_start(s, i - 9));
        if preceded_by_drive || preceded_by_wsl_mnt {
            (match_user_marker_ci(b, after_lead)?, false)
        } else if preceded_by_var_or_host {
            if b[after_lead..].starts_with(b"home") {
                (4, false)
            } else {
                return None;
            }
        } else if at_token_start {
            if b[after_lead..].starts_with(b"Users") {
                (5, false)
            } else if b[after_lead..].starts_with(b"home") {
                (4, !preceded_by_file_uri)
            } else {
                return None;
            }
        } else {
            return None;
        }
    };

    if is_home_slash && preceded_by_http_verb(s, i) {
        return None;
    }

    let after_marker = after_lead + marker_len;
    let trail_len = if sep == b'\\' {
        if lead_len == 2 && b.get(after_marker..after_marker + 2) == Some(b"\\\\") {
            2
        } else if b.get(after_marker) == Some(&b'\\') {
            1
        } else {
            return None;
        }
    } else if b.get(after_marker) == Some(&b'/') {
        1
    } else {
        return None;
    };

    let seg_start = after_marker + trail_len;
    // Skip an already-redacted `<user>` placeholder so a second pass never stops at `>`
    // and turns `<user>` into `<user>>`.
    if b[seg_start..].starts_with(b"<user>") {
        return Some((seg_start, seg_start + 6));
    }
    let mut seg_end = seg_start;
    while seg_end < b.len() {
        let c = b[seg_end];
        if matches!(
            c,
            b'\\'
                | b'/'
                | b' '
                | b'\t'
                | b'\r'
                | b'\n'
                | b'"'
                | b'\''
                | b')'
                | b']'
                | b'}'
                | b','
                | b';'
                | b'>'
        ) {
            break;
        }
        seg_end += 1;
    }
    // If the segment continues across spaces directly to the next path separator (e.g.
    // `C:\Users\Robin Smith\AppData` or `C:\Documents and Settings\All Users\...`), extend
    // to that separator so multi-word user folders are handled as a single segment without
    // swallowing surrounding log prose.
    if seg_end < b.len() && b[seg_end] == b' ' {
        let mut look = seg_end;
        let mut spaces = 0usize;
        while look < b.len() && look - seg_start <= 64 {
            let c = b[look];
            if c == b'\\' || c == b'/' {
                seg_end = look;
                break;
            }
            if c == b' ' {
                spaces += 1;
                if spaces > 2 {
                    break;
                }
            } else if matches!(
                c,
                b'\t'
                    | b'\r'
                    | b'\n'
                    | b'"'
                    | b'\''
                    | b')'
                    | b']'
                    | b'}'
                    | b','
                    | b';'
                    | b'>'
                    | b':'
                    | b'='
            ) {
                break;
            }
            look += 1;
        }
    }
    Some((seg_start, seg_end))
}

fn starts_ci(b: &[u8], at: usize, lit: &[u8]) -> bool {
    b.get(at..at + lit.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(lit))
}

fn preceded_by_http_verb(s: &str, i: usize) -> bool {
    let prefix = s[..i].trim_end_matches(' ');
    ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"]
        .iter()
        .any(|v| {
            prefix.ends_with(v)
                && (prefix.len() == v.len()
                    || !prefix.as_bytes()[prefix.len() - v.len() - 1].is_ascii_alphanumeric())
        })
}

fn scrub_emails(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'@') {
        return None;
    }
    rewrite_matches(s, "<email>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if b[i] != b'@' {
                i += 1;
                continue;
            }
            let mut start = i;
            while start > from && is_email_local(b[start - 1]) {
                start -= 1;
            }
            while start < i && b[start] == b'.' {
                start += 1;
            }
            let mut end = i + 1;
            while end < b.len() && is_email_domain(b[end]) {
                end += 1;
            }
            while end > i + 1 && matches!(b[end - 1], b'.' | b'-') {
                end -= 1;
            }
            let local = &s[start..i];
            let domain = &s[i + 1..end];
            if !local.is_empty() && !local.ends_with('.') && is_valid_email_domain(domain) {
                return Some((start, end));
            }
            i += 1;
        }
        None
    })
}

fn is_email_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

fn is_valid_email_domain(d: &str) -> bool {
    if d.is_empty() || d.starts_with('.') || d.ends_with('.') || d.contains("..") {
        return false;
    }
    let mut parts = d.split('.');
    let mut count = 0;
    let mut last = "";
    for p in &mut parts {
        if p.is_empty() || p.starts_with('-') || p.ends_with('-') {
            return false;
        }
        count += 1;
        last = p;
    }
    count >= 2 && (2..=24).contains(&last.len()) && last.bytes().all(|c| c.is_ascii_alphabetic())
}

fn scrub_sids(s: &str) -> Option<String> {
    // Domain/local user SIDs (`S-1-5-21-...`) and Entra ID / Azure AD SIDs (`S-1-12-1-...`).
    const PREFIXES: [&[u8]; 2] = [b"S-1-5-21-", b"S-1-12-1-"];
    if s.len() < 14 {
        return None;
    }
    rewrite_matches(s, "<sid>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if let Some(prefix) = PREFIXES.iter().find(|p| starts_ci(b, i, p))
                && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
            {
                let mut j = i + prefix.len();
                let mut groups = 0;
                loop {
                    let g_start = j;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j == g_start {
                        groups = 0;
                        break;
                    }
                    groups += 1;
                    if b.get(j) == Some(&b'-') && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
                        j += 1;
                    } else {
                        break;
                    }
                }
                if groups >= 3 && (j >= b.len() || !b[j].is_ascii_alphanumeric()) {
                    return Some((i, j));
                }
            }
            i += 1;
        }
        None
    })
}

fn replace_word_ci(s: &str, needle: &str, repl: &str) -> Option<String> {
    if needle.is_empty() || (needle.is_ascii() && s.len() < needle.len()) {
        return None;
    }
    rewrite_matches(s, repl, |s, from| {
        for (off, _) in s[from..].char_indices() {
            let i = from + off;
            if s[..i]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
            {
                continue;
            }
            if let Some(len) = match_ci_at(s, i, needle) {
                let end = i + len;
                if s[end..].chars().next().is_none_or(|c| !c.is_alphanumeric()) {
                    return Some((i, end));
                }
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_hide_addresses_and_stay_stable() {
        let a: SocketAddr = "203.0.113.7:4000".parse().unwrap();
        let t = addr(a);
        if !debug() {
            assert!(
                t.starts_with("peer-") && !t.contains("203") && !t.contains("4000"),
                "{t}"
            );
            assert_eq!(addr(a), t);
            assert_ne!(addr("203.0.113.8:4000".parse().unwrap()), t);
            assert!(!own(a).contains("203"));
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
            redact_log_line_with(r"file: D:\Profiles\José\saves\a.sav (user JOSÉ)", &custom)
                .as_ref(),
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
}
