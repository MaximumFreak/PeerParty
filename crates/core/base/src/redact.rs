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
        let enabled =
            std::env::var(peerparty_protocol::env::INET_DEBUG).is_ok_and(|v| v.trim() == "1");
        if enabled {
            warn_inet_debug_once();
        }
        enabled
    })
}

fn warn_inet_debug_once() {
    static WARN: std::sync::Once = std::sync::Once::new();
    WARN.call_once(|| {
        eprintln!(
            "WARNING: PEERPARTY_INET_DEBUG=1 is set — IP address redaction is DISABLED. \
             Logs will contain REAL IP addresses. Do NOT share these logs publicly."
        );
    });
}

fn key() -> &'static [u8; 32] {
    static K: OnceLock<[u8; 32]> = OnceLock::new();
    K.get_or_init(crate::random_array)
}

/// Fixed stack buffer for formatting a [`SocketAddr`] or [`IpAddr`] without heap allocation.
struct StackFmtBuf {
    buf: [u8; 64],
    len: usize,
}

impl StackFmtBuf {
    fn fmt_addr(a: SocketAddr) -> Self {
        use std::fmt::Write as _;
        let mut buf = Self {
            buf: [0u8; 64],
            len: 0,
        };
        // IPv4/IPv6 SocketAddr <= 58 bytes (IPv6 with %scope_id) < 64-byte StackFmtBuf.
        let ok = write!(buf, "{a}").is_ok();
        debug_assert!(ok, "SocketAddr formatting exceeded 64-byte StackFmtBuf");
        buf
    }

    fn fmt_ip(ip: IpAddr) -> Self {
        use std::fmt::Write as _;
        let mut buf = Self {
            buf: [0u8; 64],
            len: 0,
        };
        // IPv4/IPv6 IpAddr <= 45 bytes (IPv4-mapped IPv6) < 64-byte StackFmtBuf.
        let ok = write!(buf, "{ip}").is_ok();
        debug_assert!(ok, "IpAddr formatting exceeded 64-byte StackFmtBuf");
        buf
    }

    fn as_bytes(&self) -> &[u8] {
        self.buf.get(..self.len).unwrap_or(&self.buf)
    }
}

impl std::fmt::Write for StackFmtBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(std::fmt::Error)?;
        self.buf
            .get_mut(self.len..end)
            .ok_or(std::fmt::Error)?
            .copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

fn fmt_tagged(buf: &StackFmtBuf, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let [m0, m1, m2, ..] = crate::mac16(key(), &[buf.as_bytes()]);
    write!(f, "peer-{m0:02x}{m1:02x}{m2:02x}")
}

fn fmt_addr(a: SocketAddr, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if debug() {
        return write!(f, "{a}");
    }
    fmt_tagged(&StackFmtBuf::fmt_addr(a), f)
}

fn fmt_ip(ip: IpAddr, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if debug() {
        return write!(f, "{ip}");
    }
    fmt_tagged(&StackFmtBuf::fmt_ip(ip), f)
}

fn fmt_own(a: SocketAddr, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if debug() {
        write!(f, "{a}")
    } else {
        write!(f, "<hidden>:{}", a.port())
    }
}

fn fmt_lan(a: SocketAddr, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if is_local(a.ip()) {
        write!(f, "{a}")
    } else {
        fmt_addr(a, f)
    }
}

/// Zero-cost wrapper around an [`IpAddr`] whose [`std::fmt::Display`] and
/// [`std::fmt::Debug`] implementations always format through [`ip`], ensuring raw
/// external peer IP addresses cannot accidentally be formatted into logs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct RedactedIp(IpAddr);

impl RedactedIp {
    /// Wraps `ip` so any `Display` or `Debug` formatting is automatically redacted.
    pub const fn new(ip: IpAddr) -> Self {
        Self(ip)
    }

    /// Returns the underlying IP address for networking operations.
    pub const fn get(self) -> IpAddr {
        self.0
    }
}

impl From<IpAddr> for RedactedIp {
    fn from(ip: IpAddr) -> Self {
        Self(ip)
    }
}

impl From<Ipv4Addr> for RedactedIp {
    fn from(ip: Ipv4Addr) -> Self {
        Self(IpAddr::V4(ip))
    }
}

impl From<std::net::Ipv6Addr> for RedactedIp {
    fn from(ip: std::net::Ipv6Addr) -> Self {
        Self(IpAddr::V6(ip))
    }
}

impl std::fmt::Display for RedactedIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt_ip(self.0, f)
    }
}

impl std::fmt::Debug for RedactedIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt_ip(self.0, f)
    }
}

macro_rules! define_redacted_addr {
    ($(#[$doc:meta])* $name:ident => $fmt_fn:ident, $new_doc:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(transparent)]
        pub struct $name(SocketAddr);

        impl $name {
            #[doc = $new_doc]
            pub const fn new(addr: SocketAddr) -> Self {
                Self(addr)
            }

            /// Returns the underlying socket address for networking operations.
            pub const fn get(self) -> SocketAddr {
                self.0
            }

            /// Returns the redacted IP component so it stays wrapped against raw formatting.
            pub const fn ip(self) -> RedactedIp {
                RedactedIp::new(self.0.ip())
            }
        }

        impl From<SocketAddr> for $name {
            fn from(addr: SocketAddr) -> Self {
                Self(addr)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                $fmt_fn(self.0, f)
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                $fmt_fn(self.0, f)
            }
        }
    };
}

define_redacted_addr!(
    /// Zero-cost wrapper around a [`SocketAddr`] whose [`std::fmt::Display`] and
    /// [`std::fmt::Debug`] implementations always format through [`addr`], ensuring raw
    /// external peer IP addresses cannot accidentally be formatted into logs.
    RedactedAddr => fmt_addr,
    "Wraps `addr` so any `Display` or `Debug` formatting is automatically redacted."
);

define_redacted_addr!(
    /// Zero-cost wrapper around our own public [`SocketAddr`] whose [`std::fmt::Display`]
    /// and [`std::fmt::Debug`] implementations always format through [`own`], hiding the IP
    /// while keeping the port for NAT diagnostics unless `debug()` is enabled.
    RedactedOwnAddr => fmt_own,
    "Wraps `addr` so any `Display` or `Debug` formatting goes through [`own`]."
);

define_redacted_addr!(
    /// Zero-cost wrapper around a LAN-facing [`SocketAddr`] whose [`std::fmt::Display`] and
    /// [`std::fmt::Debug`] implementations always format through [`lan`], showing local
    /// addresses verbatim and tagging external addresses.
    RedactedLanAddr => fmt_lan,
    "Wraps `addr` so any `Display` or `Debug` formatting goes through [`lan`]."
);

/// An internet address as logs show it: a tag, or the address with `debug()`.
pub fn addr(a: SocketAddr) -> String {
    RedactedAddr::new(a).to_string()
}

/// An IP address as logs show it: a tag, or the address with `debug()`.
pub fn ip(a: IpAddr) -> String {
    RedactedIp::new(a).to_string()
}

/// Our own public address as logs show it: hidden but for the port (which tells NAT
/// types apart), or all of it with `debug()`.
pub fn own(a: SocketAddr) -> String {
    RedactedOwnAddr::new(a).to_string()
}

/// For LAN logs: addresses on the LAN or this PC as they are, anything else tagged.
pub fn lan(a: SocketAddr) -> String {
    RedactedLanAddr::new(a).to_string()
}

/// Loopback, private, link-local or unspecified: not an internet address.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [o0, o1, ..] = v.octets();
            v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified()
                // 100.64/10 (carrier-grade NAT, and VPNs like Tailscale) and 198.18/15
                // (PeerParty's stand-in addresses for internet peers).
                || (o0 == 100 && o1 & 0xC0 == 64)
                || (o0 == 198 && o1 & 0xFE == 18)
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_local(IpAddr::V4(v4));
            }
            let [s, ..] = v.segments();
            v.is_loopback() || v.is_unspecified() || s & 0xfe00 == 0xfc00 || s & 0xffc0 == 0xfe80
        }
    }
}

/// Whether text has something that reads as an IP address in it ("1.2.3.4", with or
/// without a port, or an IPv6 address): display names that do are replaced.
pub fn has_address(s: &str) -> bool {
    if !s.is_ascii() && s.chars().any(is_wide) {
        return has_address(&narrow(s));
    }
    // Dotted quads anywhere, with any separators around them.
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(&cur) = b.get(i) {
        let prev_is_digit = i
            .checked_sub(1)
            .and_then(|p| b.get(p))
            .is_some_and(u8::is_ascii_digit);
        if cur.is_ascii_digit() && !prev_is_digit {
            let mut j = i;
            let mut groups = 0;
            loop {
                let start = j;
                while b.get(j).is_some_and(u8::is_ascii_digit) && j - start < 3 {
                    j += 1;
                }
                if j == start {
                    break;
                }
                groups += 1;
                if groups == 4
                    || !matches!(b.get(j).copied(), Some(b'.' | b',' | b'_' | b'-' | b' '))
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
        s.strip_suffix(':').unwrap_or(s)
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
        while b.get(j).is_some_and(u8::is_ascii_digit) && j - start < 3 {
            j += 1;
        }
        if j == start {
            return None;
        }
        *slot = std::str::from_utf8(b.get(start..j)?).ok()?.parse().ok()?;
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
    let [o0, o1, ..] = ip.octets();
    (o0 == 198 && o1 & 0xFE == 18) || is_vlan_ip(ip) || ip.is_loopback() || o0 == 0 || o0 >= 224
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
    let [o0, o1, ..] = ip.octets();
    (o0 == 192 && o1 == 168)
        || (o0 == 172 && o1 & 0xF0 == 16)
        || ip.is_link_local()
        || (o0 == 100 && o1 & 0xC0 == 64)
}

/// Whether `ip` in game data is an address to hide. `port`: it had one (":7777");
/// `apart`: it was the whole value, or a whole item in it (quoted, or between the
/// punctuation of a list or of JSON).
fn hides(ip: Ipv4Addr, port: bool, apart: bool) -> bool {
    // Public addresses only with a port or set apart: "1.0.7.2" in a sentence is more
    // likely a version than an address.
    !says_nothing(ip) && (port || apart || is_local(ip.into()))
}

fn ends_with_ascii_ci(word: &[u8], suffix: &[u8]) -> bool {
    word.len()
        .checked_sub(suffix.len())
        .and_then(|start| word.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

/// Whether an attribute's name says its value is a version: one of its words is "ver",
/// "rev" or "v", or ends in "version", "build" or "revision" ("game_ver", "BuildVersion").
/// Words, not letters anywhere: "server" and "driver" have "ver" in them, and a server's
/// address under such a key was kept as if it were a version.
fn names_a_version(key: &str) -> bool {
    any_word(key, |w| {
        w.eq_ignore_ascii_case(b"ver")
            || w.eq_ignore_ascii_case(b"rev")
            || w.eq_ignore_ascii_case(b"v")
            || ends_with_ascii_ci(w, b"version")
            || ends_with_ascii_ci(w, b"build")
            || ends_with_ascii_ci(w, b"revision")
    })
}

/// Calls `f` for each ASCII-alphanumeric word in `key`, splitting at anything not an
/// ASCII letter or digit and where an ASCII capital follows an ASCII small letter
/// ("ServerAddress": b"Server", b"Address"). Returns `true` on the first match.
fn any_word(key: &str, mut f: impl FnMut(&[u8]) -> bool) -> bool {
    let bytes = key.as_bytes();
    let mut start: Option<usize> = None;
    let mut was_lower = false;
    for (i, &b) in bytes.iter().enumerate() {
        let alnum = b.is_ascii_alphanumeric();
        if (!alnum || (b.is_ascii_uppercase() && was_lower))
            && let Some(s) = start.take()
            && bytes.get(s..i).is_some_and(&mut f)
        {
            return true;
        }
        if alnum && start.is_none() {
            start = Some(i);
        }
        was_lower = b.is_ascii_lowercase();
    }
    if let Some(s) = start {
        return bytes.get(s..).is_some_and(f);
    }
    false
}

/// Whether an attribute's name says its value is an address ("ip", "HostAddr",
/// "server_ip"), and not a number about one ("host_port", "server_id").
fn names_an_address(key: &str) -> bool {
    const ADDR_WORDS: &[&[u8]] = &[
        b"ip",
        b"ipv4",
        b"addr",
        b"address",
        b"host",
        b"server",
        b"endpoint",
        b"hostip",
        b"serverip",
        b"ipaddr",
        b"ipaddress",
        b"hostaddr",
        b"serveraddr",
    ];
    const OTHER_WORDS: &[&[u8]] = &[
        b"port", b"id", b"count", b"num", b"number", b"time", b"score", b"version", b"ver",
        b"build",
    ];
    let mut has_addr = false;
    let has_other = any_word(key, |w| {
        if OTHER_WORDS.iter().any(|o| w.eq_ignore_ascii_case(o)) {
            return true;
        }
        if !has_addr && ADDR_WORDS.iter().any(|a| w.eq_ignore_ascii_case(a)) {
            has_addr = true;
        }
        false
    });
    has_addr && !has_other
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
        let [o0, o1, ..] = ip.octets();
        ip.is_loopback() || (o0 == 198 && o1 & 0xFE == 18) || is_vlan_ip(ip)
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
/// keeping ports: "203.0.113.5:7777" becomes "198.18.4.9:7777", `"[2001:db8::1]:80"`
/// becomes "198.18.4.9:80". `None`: nothing to replace. Values of keys that name a
/// version or build keep public-looking quads that stand alone ("1.0.7.2").
/// Full-width digits ("２０３．０．１１３．５") are read as ASCII; a value with an
/// address in them comes back in ASCII.
pub fn scrub(key: &str, s: &str, with: Ipv4Addr) -> Option<String> {
    if !s.is_ascii() && s.chars().any(is_wide) {
        return scrub_ascii(key, &narrow(s), with);
    }
    scrub_ascii(key, s, with)
}

/// Fixed stack buffer for formatting an [`Ipv4Addr`] (at most 15 bytes) without heap allocation.
struct Ipv4FmtBuf {
    buf: [u8; 15],
    len: usize,
}

impl Ipv4FmtBuf {
    fn fmt(ip: Ipv4Addr) -> Self {
        use std::fmt::Write as _;
        let mut buf = Self {
            buf: [0u8; 15],
            len: 0,
        };
        let ok = write!(buf, "{ip}").is_ok();
        debug_assert!(ok, "Ipv4Addr formatting exceeded 15-byte Ipv4FmtBuf");
        buf
    }

    fn as_str(&self) -> &str {
        self.buf
            .get(..self.len)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or_default()
    }
}

impl std::fmt::Write for Ipv4FmtBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(std::fmt::Error)?;
        self.buf
            .get_mut(self.len..end)
            .ok_or(std::fmt::Error)?
            .copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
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
    let mut repl: Option<Ipv4FmtBuf> = None;
    let mut out: Option<String> = None;
    let mut last = 0;
    let mut i = 0;
    // What sets an item apart inside a value: quotes, and the punctuation of lists,
    // "key=value" pairs and JSON.
    let opens = |i: usize| {
        i.checked_sub(1).and_then(|p| b.get(p)).is_none_or(|&c| {
            matches!(
                c,
                b'"' | b'\'' | b'=' | b':' | b'[' | b'{' | b'(' | b',' | b';' | b'|'
            )
        })
    };
    let closes = |end: usize| {
        b.get(end)
            .is_none_or(|&c| matches!(c, b'"' | b'\'' | b']' | b'}' | b')' | b',' | b';' | b'|'))
    };
    while let Some(&cur) = b.get(i) {
        let prev = i.checked_sub(1).and_then(|p| b.get(p)).copied();
        let starts = prev.is_none_or(|c| !(c.is_ascii_hexdigit() || c == b'.'));
        // IPv4: after anything but a digit or a dot ("ip:1.2.3.4:7777", `"1.2.3.4"`). A
        // v4-mapped v6 ("::ffff:1.2.3.4") is taken whole by the v6 pass below, which
        // comes to it first.
        if cur.is_ascii_digit()
            && prev.is_none_or(|c| !(c.is_ascii_digit() || c == b'.'))
            && let Some((ip, end)) = quad(b, i)
        {
            let digits = |from: usize| {
                b.get(from.min(b.len())..)
                    .into_iter()
                    .flatten()
                    .take_while(|c| c.is_ascii_digit())
                    .count()
            };
            // ":7777", and "1.2.3.4 7777" when that is the whole value.
            let port = (b.get(end) == Some(&b':') && digits(end + 1) > 0)
                || (b.get(end) == Some(&b' ')
                    && s.get(..i).is_some_and(|p| p.trim().is_empty())
                    && (2..=5).contains(&digits(end + 1))
                    && end + 1 + digits(end + 1) == s.trim_end().len());
            // Stuck to a word ("v1.0.7.2", "build10.0.0.1"): an address only with a port,
            // or in a LAN range no version looks like ("x192.168.1.20").
            let glued = prev.is_some_and(|c| c.is_ascii_alphabetic());
            let apart = s.get(i..end) == Some(whole) || (opens(i) && closes(end));
            let hide = if glued {
                (port || plainly_lan(ip)) && !says_nothing(ip)
            } else {
                hides(ip, port, apart && !versiony)
            };
            if hide && let Some(prefix) = s.get(last..i) {
                let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
                let r = repl.get_or_insert_with(|| Ipv4FmtBuf::fmt(with));
                buf.push_str(prefix);
                buf.push_str(r.as_str());
                last = end;
            }
            i = end;
            continue;
        }
        // IPv6: a run of hex digits, colons and dots (and a %zone) that parses as one.
        if (cur.is_ascii_hexdigit() || cur == b':') && starts {
            let mut end = i;
            while b
                .get(end)
                .is_some_and(|&c| c.is_ascii_hexdigit() || matches!(c, b':' | b'.'))
            {
                end += 1;
            }
            let word = trim_v6_tail(s.get(i..end).unwrap_or_default());
            let v6_end = i + word.len();
            let mut stop = v6_end;
            if v6_end == end && b.get(end) == Some(&b'%') {
                stop = end + 1;
                while b
                    .get(stop)
                    .is_some_and(|&c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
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
                    let (from, to) = if prev == Some(b'[') && b.get(stop) == Some(&b']') {
                        (i - 1, stop + 1)
                    } else {
                        (i, stop)
                    };
                    if from >= last
                        && let Some(prefix) = s.get(last..from)
                    {
                        let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
                        let r = repl.get_or_insert_with(|| Ipv4FmtBuf::fmt(with));
                        buf.push_str(prefix);
                        buf.push_str(r.as_str());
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
    let mut out = out?;
    if let Some(tail) = s.get(last..) {
        out.push_str(tail);
    }
    Some(out)
}

/// A stand-in IPv4 address for a peer we only reach through an internet tunnel, for
/// games that ask where a player is: stable for the peer, in 198.18.0.0/15 (reserved
/// for benchmarking, never routed on the internet), never its real address.
pub fn stand_in(id: &[u8; 16]) -> std::net::Ipv4Addr {
    let [h0, h1, h2, ..] = crate::mac16(&[0x5a; 32], &[b"peerparty stand-in address", id]);
    std::net::Ipv4Addr::new(198, 18 + (h0 & 1), h1, 1 + h2 % 254)
}

/// Whether `ip` is in PeerParty's virtual LAN range (`10.240.0.0/12`, mask `255.240.0.0`).
/// RFC1918 private so games treat it as a real LAN subnet, yet kept well clear of typical
/// home and office `10.0.x.y` subnets.
pub fn is_vlan_ip(ip: Ipv4Addr) -> bool {
    let [o0, o1, ..] = ip.octets();
    o0 == 10 && (o1 & 0xF0) == 240
}

/// A stable virtual LAN IPv4 address for a peer, in `10.241.0.1`..`10.255.255.254`
/// (inside `10.240.0.0/12`, leaving `10.240.x.y` clear for local fallbacks). Derived from
/// the peer's id so every copy on the LAN or internet agrees on it without revealing any
/// real address.
pub fn vlan_ip(id: &[u8; 16]) -> Ipv4Addr {
    let [h0, h1, h2, ..] = crate::mac16(&[0x5a; 32], &[b"peerparty virtual lan address", id]);
    Ipv4Addr::new(10, 241 + (h0 % 15), h1, 1 + (h2 % 254))
}

/// A deterministic locally-administered unicast MAC address (`02:50:50:xx:yy:zz`) for a
/// peer's virtual LAN adapter, so engines that derive machine ids from adapter MACs see
/// each copy as a distinct machine.
pub fn vlan_mac(id: &[u8; 16]) -> [u8; 6] {
    let [h0, h1, h2, ..] = crate::mac16(&[0x5a; 32], &[b"peerparty virtual lan mac", id]);
    [0x02, 0x50, 0x50, h0, h1, h2]
}

/// Strips personal details from a log line before it reaches disk: usernames in file
/// paths (`C:\Users\<user>`, `/home/<user>`, Wine `Z:\home\<user>`, custom `USERPROFILE`
/// / `HOME` roots), the OS login name, the PC's hostname, email addresses and Windows
/// user SIDs. Always on, even with `PEERPARTY_INET_DEBUG=1`.
pub fn log_line(s: &str) -> Cow<'_, str> {
    redact_log_line_with(s, log_pii())
}

mod log_pii;
mod patterns;
#[cfg(test)]
mod redacted_types_tests;
#[cfg(test)]
mod tests;

use log_pii::{log_pii, redact_log_line_with};
