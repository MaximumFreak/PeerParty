//! Safe reads of argument pointers. A bad pointer must skip the detail, not crash the game.

use crate::sys::win::readable_end as region_end;

/// Whether `len` bytes from `p` can be read.
pub use crate::sys::win::readable;

/// ASCII string, or `None` when `p` isn't a readable C string.
pub fn cstr(p: usize) -> Option<String> {
    let end = region_end(p)?;
    let mut out = String::new();
    let mut cur = p;
    while cur < end && out.len() < 512 {
        // SAFETY: `cur` lies strictly below `region_end(p)` in a committed readable region.
        let b = unsafe { (cur as *const u8).read() };
        if b == 0 {
            return Some(out);
        }
        if !(0x20..0x7f).contains(&b) {
            return None;
        }
        out.push(b as char);
        cur += 1;
    }
    None
}

/// A C string as the game wrote it: any bytes up to the NUL, UTF-8 (lossy), at most `max`
/// bytes, and allowed to run across memory regions. `None` when unreadable or unterminated.
/// [`cstr`] is for logging; this is for values the game hands over as data.
pub fn utf8(p: usize, max: usize) -> Option<String> {
    let mut end = region_end(p)?;
    let mut out = Vec::new();
    let mut cur = p;
    while out.len() < max {
        if cur >= end {
            end = region_end(cur)?;
        }
        // SAFETY: `cur` lies strictly below `region_end(cur)` in a committed readable region.
        let b = unsafe { (cur as *const u8).read() };
        if b == 0 {
            return Some(String::from_utf8_lossy(&out).into_owned());
        }
        out.push(b);
        cur += 1;
    }
    None
}

/// Lossy UTF-16 string read from `p` (up to 512 code units), or `None` if unreadable.
pub fn wstr(p: usize) -> Option<String> {
    let end = region_end(p)?;
    let mut units = Vec::new();
    let mut cur = p;
    while end.saturating_sub(cur) >= 2 && units.len() < 512 {
        // SAFETY: At least 2 bytes remain below `region_end(p)` in a committed readable region.
        let u = unsafe { (cur as *const u16).read_unaligned() };
        if u == 0 {
            return Some(String::from_utf16_lossy(&units));
        }
        units.push(u);
        cur += 2;
    }
    None
}

/// `SteamUser023\0SteamFriends017\0\0`, the blob passed to `SteamInternal_SteamAPI_Init`.
/// Stops at the extra NUL, so adjacent unrelated strings in `.rdata` stay out.
pub fn steam_version_blob(p: usize) -> Option<String> {
    let mut parts = Vec::new();
    let mut cur = p;
    let mut budget = 4096usize;
    for _ in 0..64 {
        let Some(s) = cstr(cur) else {
            break;
        };
        if s.is_empty() || !s.starts_with("Steam") || s.len() + 1 > budget {
            break;
        }
        let step = s.len() + 1;
        budget -= step;
        parts.push(s);
        let Some(next_cur) = cur.checked_add(step) else {
            break;
        };
        cur = next_cur;
        let Some(end) = region_end(cur) else {
            break;
        };
        if cur >= end {
            break;
        }
        // SAFETY: `cur` lies strictly below `region_end(cur)` in a committed readable region.
        let next = unsafe { (cur as *const u8).read() };
        if next == 0 {
            break;
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// Formats a 4-byte IPv4 address slice as dotted decimal, or `0.0.0.0` if shorter.
pub fn ipv4(b: &[u8]) -> String {
    let Some(&[a, b1, c, d]) = b.first_chunk::<4>() else {
        return "0.0.0.0".into();
    };
    format!("{a}.{b1}.{c}.{d}")
}

/// Formats a 16-byte IPv6 address slice as colon-separated hex groups, or all zeros if shorter.
pub fn ipv6(b: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let Some(bytes) = b.first_chunk::<16>() else {
        return "0:0:0:0:0:0:0:0".into();
    };
    let mut out = String::with_capacity(39);
    let (groups, _) = bytes.as_chunks::<2>();
    for (i, &g) in groups.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        let v = u16::from_be_bytes(g);
        if v == 0 {
            out.push('0');
            continue;
        }
        let mut started = false;
        for shift in [12, 8, 4, 0] {
            let nibble = usize::from((v >> shift) & 0xf);
            if started || nibble != 0 {
                started = true;
                if let Some(ch) = HEX.get(nibble).copied() {
                    out.push(ch as char);
                }
            }
        }
    }
    out
}

const PTR: usize = size_of::<usize>();
/// `ai_addr` in both `addrinfo` and `ADDRINFOEXW`: four ints, `ai_addrlen` (size_t),
/// `ai_canonname`, then `ai_addr`.
const AI_ADDR: usize = 16 + 2 * PTR;
/// `addrinfo.ai_next`, right after `ai_addr`.
pub const ADDRINFO_NEXT: usize = AI_ADDR + PTR;
/// `ADDRINFOEXW.ai_next`, after `ai_addr`, `ai_blob`, `ai_bloblen` and `ai_provider`.
pub const ADDRINFOEX_NEXT: usize = AI_ADDR + 4 * PTR;

/// First few addresses from an `addrinfo` / `ADDRINFOEX` chain.
pub fn addrinfos(head: *const u8, next_offset: usize) -> String {
    let mut out = Vec::new();
    let mut cur = head;
    for _ in 0..32 {
        if cur.is_null() || out.len() >= 4 {
            break;
        }
        let Some(end) = region_end(cur as usize) else {
            break;
        };
        let Some(req) = next_offset.max(AI_ADDR).checked_add(PTR) else {
            break;
        };
        if end.saturating_sub(cur as usize) < req {
            break;
        }
        // SAFETY: `req` bytes from `cur` stay within `region_end(cur)` in a readable region.
        let addr = unsafe { cur.add(AI_ADDR).cast::<*const u8>().read_unaligned() };
        // SAFETY: `req` bytes from `cur` stay within `region_end(cur)` in a readable region.
        let next = unsafe { cur.add(next_offset).cast::<*const u8>().read_unaligned() };
        if let Some(s) = sockaddr(addr) {
            out.push(s);
        }
        if next == cur {
            break;
        }
        cur = next;
    }
    out.join(",")
}

fn sockaddr(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let end = region_end(p as usize)?;
    if end.saturating_sub(p as usize) < 8 {
        return None;
    }
    // SAFETY: At least 8 bytes remain below `region_end(p)` in a readable region.
    let family = unsafe { p.cast::<u16>().read_unaligned() };
    match family {
        2 => {
            // SAFETY: At least 8 bytes remain below `region_end(p)`, covering `p[4..8]`.
            let b = unsafe { std::slice::from_raw_parts(p.add(4), 4) };
            Some(ipv4(b))
        }
        23 => {
            if end.saturating_sub(p as usize) < 24 {
                return None;
            }
            // SAFETY: At least 24 bytes remain below `region_end(p)`, covering `p[8..24]`.
            let b = unsafe { std::slice::from_raw_parts(p.add(8), 16) };
            Some(ipv6(b))
        }
        _ => None,
    }
}

#[cfg(test)]
mod pure_tests {
    use super::*;

    #[test]
    fn ipv4_formats_valid_and_falls_back_on_short_slices() {
        assert_eq!(ipv4(&[]), "0.0.0.0");
        assert_eq!(ipv4(&[1]), "0.0.0.0");
        assert_eq!(ipv4(&[1, 2, 3]), "0.0.0.0");
        assert_eq!(ipv4(&[0, 0, 0, 0]), "0.0.0.0");
        assert_eq!(ipv4(&[127, 0, 0, 1]), "127.0.0.1");
        assert_eq!(ipv4(&[255, 255, 255, 255, 99]), "255.255.255.255");
    }

    #[test]
    fn ipv6_formats_valid_and_falls_back_on_short_slices() {
        assert_eq!(ipv6(&[]), "0:0:0:0:0:0:0:0");
        assert_eq!(ipv6(&[0x20; 15]), "0:0:0:0:0:0:0:0");
        assert_eq!(
            ipv6(&[
                0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff
            ]),
            "2001:db8:0:0:0:0:0:1"
        );
        assert_eq!(ipv6(&[0xff; 16]), "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff");
    }

    #[test]
    fn addrinfo_offsets_are_ordered_and_pointer_aligned() {
        const { assert!(ADDRINFO_NEXT < ADDRINFOEX_NEXT) };
        assert_eq!(ADDRINFO_NEXT % PTR, 0);
        assert_eq!(ADDRINFOEX_NEXT % PTR, 0);
        assert_eq!(ADDRINFOEX_NEXT - ADDRINFO_NEXT, 3 * PTR);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn reads_cstr_and_stops_at_non_ascii() {
        let s = CString::new("SteamMatchMaking009").unwrap();
        assert_eq!(
            cstr(s.as_ptr() as usize).as_deref(),
            Some("SteamMatchMaking009")
        );
        assert_eq!(cstr(0), None);
        assert_eq!(cstr(1), None);
    }

    #[test]
    fn version_blob_stops_at_the_extra_nul() {
        let mut blob = b"SteamUser023\0SteamFriends017\0\0not a version".to_vec();
        let got = steam_version_blob(blob.as_mut_ptr() as usize).unwrap();
        assert_eq!(got, "SteamUser023 SteamFriends017");
    }

    #[test]
    fn version_blob_keeps_earlier_parts_when_trailing_string_exceeds_limit() {
        let mut blob = b"SteamUser023\0SteamFriends017\0".to_vec();
        blob.extend(std::iter::repeat_n(b'A', 600));
        blob.push(0);
        let got = steam_version_blob(blob.as_mut_ptr() as usize).unwrap();
        assert_eq!(got, "SteamUser023 SteamFriends017");
    }

    #[test]
    fn formats_sockaddr_chain() {
        #[repr(C)]
        struct Addr {
            family: u16,
            port: u16,
            ip: [u8; 4],
        }
        #[repr(C)]
        struct Info {
            pad: [u8; AI_ADDR],
            addr: *const Addr,
            next: *const Info,
        }
        let sa = Addr {
            family: 2,
            port: 0,
            ip: [1, 2, 3, 4],
        };
        let info = Info {
            pad: [0; AI_ADDR],
            addr: &sa,
            next: std::ptr::null(),
        };
        assert_eq!(std::mem::offset_of!(Info, next), ADDRINFO_NEXT);
        assert_eq!(
            addrinfos((&info as *const Info).cast(), ADDRINFO_NEXT),
            "1.2.3.4"
        );
        assert_eq!(
            ipv6(&[0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            "2001:db8:0:0:0:0:0:1"
        );
    }

    #[test]
    fn reads_unaligned_wstr_and_sockaddr() {
        let mut buf = [0u8; 1 + 10];
        for (i, ch) in "test\0".encode_utf16().enumerate() {
            buf[1 + i * 2..1 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        // SAFETY: Offset 1 into the 11-byte stack array leaves 10 valid bytes for `"test\0"`.
        let unaligned_ptr = unsafe { buf.as_ptr().add(1) } as usize;
        assert_eq!(wstr(unaligned_ptr).as_deref(), Some("test"));

        let mut sa_buf = [0u8; 1 + 8];
        sa_buf[1..3].copy_from_slice(&2u16.to_ne_bytes());
        sa_buf[5..9].copy_from_slice(&[10, 0, 0, 5]);
        // SAFETY: Offset 1 into the 9-byte stack array leaves an 8-byte IPv4 sockaddr.
        let sa_ptr = unsafe { sa_buf.as_ptr().add(1) };
        assert_eq!(sockaddr(sa_ptr).as_deref(), Some("10.0.0.5"));
    }

    #[test]
    fn ipv4_and_ipv6_handle_short_slices() {
        assert_eq!(ipv4(&[]), "0.0.0.0");
        assert_eq!(ipv4(&[1, 2, 3]), "0.0.0.0");
        assert_eq!(ipv4(&[1, 2, 3, 4]), "1.2.3.4");
        assert_eq!(ipv6(&[]), "0:0:0:0:0:0:0:0");
        assert_eq!(ipv6(&[0x20u8; 14]), "0:0:0:0:0:0:0:0");
    }
}
