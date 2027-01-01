//! EOS's opaque ids and handles, minted by PeerParty.
//!
//! An `EOS_ProductUserId` or `EOS_EpicAccountId` is a pointer to one of these, one per
//! LAN peer per kind, never freed (EOS ids are valid for the process's lifetime). Both
//! kinds carry the peer's `PeerId`, whose hex is also the string form. The real SDK
//! never sees them: every function that takes one is PeerParty's or fails fast.

use peerparty_core::sync::RwLock;
use std::collections::HashMap;
use std::ffi::{CString, c_char};
use std::sync::LazyLock;

use peerparty_core::PeerId;

const MAGIC: u32 = 0x5050_4944; // "PPID"

#[repr(C)]
struct IdObj {
    magic: u32,
    kind: u32,
    peer: PeerId,
    text: CString,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Product = 1,
    Epic = 2,
}

#[derive(Default)]
struct Registry {
    by_peer: HashMap<(Kind, PeerId), usize>,
    by_ptr: HashMap<usize, (Kind, PeerId)>,
    strings: HashMap<String, usize>,
}

static REG: LazyLock<RwLock<Registry>> = LazyLock::new(RwLock::default);

/// Maximum number of permanently leaked `IdObj` handles kept in [`Registry::by_peer`].
const MAX_ID_HANDLES: usize = 16_384;

fn handle_in(r: &mut Registry, kind: Kind, peer: PeerId, cap: usize) -> usize {
    if let Some(p) = r.by_peer.get(&(kind, peer)) {
        return *p;
    }
    if r.by_peer.len() >= cap {
        crate::log::throttled("eos.ids.handle_full", 1, |n| {
            crate::log!("eos-lan id handle table full ({cap}), refusing new handle n={n}");
        });
        return 0;
    }
    let obj = Box::leak(Box::new(IdObj {
        magic: MAGIC,
        kind: kind as u32,
        peer,
        text: CString::new(id_text(peer)).unwrap_or_default(),
    }));
    let p = obj as *const IdObj as usize;
    r.by_peer.insert((kind, peer), p);
    r.by_ptr.insert(p, (kind, peer));
    p
}

/// The handle for a peer's id of that kind (`0` when the handle table is full).
pub fn handle(kind: Kind, peer: PeerId) -> usize {
    if let Some(&p) = REG.read().by_peer.get(&(kind, peer)) {
        return p;
    }
    let mut r = REG.write();
    handle_in(&mut r, kind, peer, MAX_ID_HANDLES)
}

/// The string form of a peer's ids (`EOS_*_ToString`).
pub fn id_text(peer: PeerId) -> String {
    peer.hex()
}

pub fn puid(peer: PeerId) -> usize {
    handle(Kind::Product, peer)
}

pub fn epic(peer: PeerId) -> usize {
    handle(Kind::Epic, peer)
}

/// The peer behind a handle we minted, if it is one and of that kind.
pub fn peer(kind: Kind, handle: usize) -> Option<PeerId> {
    let r = REG.read();
    r.by_ptr
        .get(&handle)
        .filter(|(k, _)| *k == kind)
        .map(|(_, p)| *p)
}

pub fn peer_of_puid(handle: usize) -> Option<PeerId> {
    peer(Kind::Product, handle)
}

pub fn peer_of_epic(handle: usize) -> Option<PeerId> {
    peer(Kind::Epic, handle)
}

/// Resolves two handles of the given kind under a single registry lock.
pub fn peer_pair(kind: Kind, a: usize, b: usize) -> (Option<PeerId>, Option<PeerId>) {
    let r = REG.read();
    let get = |h: usize| {
        r.by_ptr
            .get(&h)
            .filter(|(k, _)| *k == kind)
            .map(|(_, p)| *p)
    };
    (get(a), get(b))
}

/// Maximum number of permanently interned strings kept in [`Registry::strings`].
const MAX_INTERNED_STRINGS: usize = 16_384;

/// A NUL-terminated copy that lives for the rest of the process. For strings handed to
/// callbacks (lobby ids), which a game may keep.
pub fn intern(s: &str) -> *const c_char {
    if let Some(&p) = REG.read().strings.get(s) {
        return p as *const c_char;
    }
    let mut r = REG.write();
    if let Some(&p) = r.strings.get(s) {
        return p as *const c_char;
    }
    if r.strings.len() >= MAX_INTERNED_STRINGS {
        crate::log::throttled("eos.ids.intern_full", 1, |n| {
            crate::log!(
                "eos-lan intern table full ({MAX_INTERNED_STRINGS}), refusing new string n={n}"
            );
        });
        return c"".as_ptr();
    }
    let c = if s.contains('\0') {
        CString::new(s.replace('\0', "")).unwrap_or_default()
    } else {
        CString::new(s).unwrap_or_default()
    };
    let p = c.into_raw() as usize;
    r.strings.insert(s.to_string(), p);
    p as *const c_char
}

/// Maximum bytes read from a caller-provided EOS C string argument.
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// A C string argument, if present, readable, and terminated within [`MAX_TEXT_BYTES`].
/// Decoded as UTF-8 (lossy beyond that).
///
/// # Safety
/// If `p` is non-null, it must point to readable memory containing a NUL-terminated C string
/// or a valid mapped range checked by `sys::read::utf8`.
pub unsafe fn text(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    crate::sys::read::utf8(p as usize, MAX_TEXT_BYTES)
}

/// Copies `text` bytes followed by a NUL terminator into `buf`.
///
/// # Safety
/// `buf` must be non-null and valid for writes of `text.len() + 1` bytes.
unsafe fn write_cstr(text: &str, buf: *mut c_char) {
    // SAFETY: Caller guarantees `buf` is non-null and has room for `text.len() + 1` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
    }
}

/// Shared implementation for [`copy_cstr_i32`] and [`copy_cstr_u32`].
///
/// # Safety
/// If `len` is non-null, it must be valid for reads and writes of `usize` capacity via the
/// caller's integer pointer contract; if `buf` is non-null and capacity fits `text.len() + 1`,
/// `buf` must be valid for writes of `text.len() + 1` bytes.
unsafe fn copy_cstr_len<T>(text: &str, buf: *mut c_char, len: *mut T) -> i32
where
    T: Copy + TryFrom<usize> + Ord,
{
    use super::abi::result::*;
    if len.is_null() {
        return INVALID_PARAMETERS;
    }
    let Some(need) = text.len().checked_add(1).and_then(|n| T::try_from(n).ok()) else {
        return LIMIT_EXCEEDED;
    };
    // SAFETY: Caller guarantees `len` is valid for reads/writes and `buf` has at least `need`
    // writable bytes when non-null and `*len >= need`.
    unsafe {
        if buf.is_null() || *len < need {
            *len = need;
            return LIMIT_EXCEEDED;
        }
        write_cstr(text, buf);
        *len = need;
    }
    SUCCESS
}

/// Writes `text` plus a NUL terminator into `buf` using an `i32` byte-count in/out parameter.
///
/// # Safety
/// If `len` is non-null, it must be valid for reads and writes of `i32`. If `buf` is non-null
/// and `*len >= text.len() + 1`, `buf` must be valid for writes of `text.len() + 1` bytes.
pub(crate) unsafe fn copy_cstr_i32(text: &str, buf: *mut c_char, len: *mut i32) -> i32 {
    // SAFETY: Forwarding identical contract to `copy_cstr_len`.
    unsafe { copy_cstr_len(text, buf, len) }
}

/// Writes `text` plus a NUL terminator into `buf` using a `u32` byte-count in/out parameter.
///
/// # Safety
/// If `len` is non-null, it must be valid for reads and writes of `u32`. If `buf` is non-null
/// and `*len >= text.len() + 1`, `buf` must be valid for writes of `text.len() + 1` bytes.
pub(crate) unsafe fn copy_cstr_u32(text: &str, buf: *mut c_char, len: *mut u32) -> i32 {
    // SAFETY: Forwarding identical contract to `copy_cstr_len`.
    unsafe { copy_cstr_len(text, buf, len) }
}

/// Writes `text` plus a NUL terminator into `out` when caller-supplied `capacity` fits,
/// optionally reporting the required length through `out_len`.
///
/// # Safety
/// If `out_len` is non-null, it must be valid for writes of `i32`. If `out` is non-null and
/// `capacity >= text.len() + 1`, `out` must be valid for writes of `text.len() + 1` bytes.
pub(crate) unsafe fn copy_cstr_sized(
    text: &str,
    capacity: u32,
    out: *mut c_char,
    out_len: *mut i32,
) -> i32 {
    use super::abi::result::*;
    let Some(need_usize) = text.len().checked_add(1) else {
        return LIMIT_EXCEEDED;
    };
    let Ok(need_i32) = i32::try_from(need_usize) else {
        return LIMIT_EXCEEDED;
    };
    if !out_len.is_null() {
        // SAFETY: `out_len` was checked non-null above.
        unsafe { *out_len = need_i32 };
    }
    if out.is_null() || (capacity as usize) < need_usize {
        return LIMIT_EXCEEDED;
    }
    // SAFETY: `out` is non-null and `capacity >= text.len() + 1` leaves room for the NUL byte.
    unsafe { write_cstr(text, out) };
    SUCCESS
}

/// Formats a `PeerId` as 32 lowercase ASCII hex bytes plus a trailing NUL on the stack.
fn peer_hex_cstr(peer: PeerId) -> [u8; 33] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 33];
    for ([dst_hi, dst_lo], &b) in out.as_chunks_mut::<2>().0.iter_mut().zip(peer.0.iter()) {
        if let (Some(&hi), Some(&lo)) =
            (HEX.get(usize::from(b >> 4)), HEX.get(usize::from(b & 0x0f)))
        {
            *dst_hi = hi;
            *dst_lo = lo;
        }
    }
    out
}

/// `EOS_*_ToString`: writes the id's hex into the caller's buffer.
///
/// # Safety
/// If `len` is non-null, it must be valid for reads and writes of `i32`. If `buf` is non-null
/// and `*len` is large enough for the formatted string plus NUL terminator, `buf` must be valid
/// for writes of `*len` bytes.
pub unsafe fn to_string(kind: Kind, id: usize, buf: *mut c_char, len: *mut i32) -> i32 {
    use super::abi::result::*;
    let Some(peer) = peer(kind, id) else {
        return INVALID_PARAMETERS;
    };
    let hex = peer_hex_cstr(peer);
    let text = hex
        .get(..32)
        .and_then(|s| std::str::from_utf8(s).ok())
        .unwrap_or("");
    // SAFETY: Caller upholds `copy_cstr_i32`'s buffer/length contract.
    unsafe { copy_cstr_i32(text, buf, len) }
}

/// `EOS_*_FromString`.
///
/// # Safety
/// If `s` is non-null, it must satisfy the safety contract of [`text`].
pub unsafe fn from_string(kind: Kind, s: *const c_char) -> usize {
    // SAFETY: Caller guarantees `s` is either null or a readable C string for `text`.
    unsafe { text(s) }
        .and_then(|s| PeerId::from_hex(&s))
        .map_or(0, |p| handle(kind, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peers_id_text_is_what_to_string_writes() {
        let p = PeerId([7; 16]);
        let mut buf = [0 as c_char; 40];
        let mut len = 40;
        assert_eq!(
            // SAFETY: `buf` has 40 writable bytes and `len` is a valid mutable stack local.
            unsafe { to_string(Kind::Product, puid(p), buf.as_mut_ptr(), &mut len) },
            super::super::abi::result::SUCCESS
        );
        // SAFETY: `to_string` succeeded and wrote a NUL-terminated string into `buf`.
        let written = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(written, id_text(p));
        assert_eq!(written, super::super::product_user_id(p));
        assert_eq!(PeerId::from_hex(&written), Some(p));
    }

    #[test]
    fn handles_are_stable_and_typed() {
        let p = PeerId([9; 16]);
        let a = puid(p);
        assert_eq!(a, puid(p));
        assert_ne!(a, epic(p));
        assert_eq!(peer_of_puid(a), Some(p));
        assert_eq!(peer_of_epic(a), None);
        assert_eq!(peer_of_puid(12345), None);

        let mut buf = [0 as c_char; 40];
        let mut len = 10;
        assert_eq!(
            // SAFETY: `buf` has 40 writable bytes and `len` is a valid mutable stack local.
            unsafe { to_string(Kind::Product, a, buf.as_mut_ptr(), &mut len) },
            super::super::abi::result::LIMIT_EXCEEDED
        );
        assert_eq!(len, 33);
        assert_eq!(
            // SAFETY: `buf` has 40 writable bytes and `len` is set to 33.
            unsafe { to_string(Kind::Product, a, buf.as_mut_ptr(), &mut len) },
            0
        );
        // SAFETY: `buf` holds the NUL-terminated id string written above.
        assert_eq!(unsafe { from_string(Kind::Product, buf.as_ptr()) }, a);
        assert_eq!(intern("lobby"), intern("lobby"));
    }

    #[test]
    fn epic_to_string_and_from_string_round_trip_and_check_bounds() {
        use super::super::abi::result::*;
        let p = PeerId([0xAB; 16]);
        let e = epic(p);
        assert_eq!(peer_of_epic(e), Some(p));
        assert_eq!(peer_of_puid(e), None);

        let mut buf = [0 as c_char; 33];
        // Null len pointer -> INVALID_PARAMETERS.
        assert_eq!(
            // SAFETY: Null `len` is handled before dereferencing either pointer.
            unsafe { to_string(Kind::Epic, e, buf.as_mut_ptr(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        // Null buffer -> LIMIT_EXCEEDED and reports required length (33).
        let mut len = 0;
        assert_eq!(
            // SAFETY: Null `buf` is handled safely; `len` is a valid mutable stack local.
            unsafe { to_string(Kind::Epic, e, std::ptr::null_mut(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len, 33);
        // Negative or off-by-one length -> LIMIT_EXCEEDED.
        len = -5;
        assert_eq!(
            // SAFETY: `len` is valid and negative so `buf` will not be written.
            unsafe { to_string(Kind::Epic, e, buf.as_mut_ptr(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len, 33);
        len = 32;
        assert_eq!(
            // SAFETY: `len` is valid and smaller than 33 so `buf` will not be written.
            unsafe { to_string(Kind::Epic, e, buf.as_mut_ptr(), &mut len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len, 33);
        // Exact fit -> SUCCESS + NUL-terminated hex.
        assert_eq!(
            // SAFETY: `buf` has 33 writable bytes and `len` is 33.
            unsafe { to_string(Kind::Epic, e, buf.as_mut_ptr(), &mut len) },
            SUCCESS
        );
        assert_eq!(len, 33);
        // SAFETY: `buf` holds the NUL-terminated id string written above.
        assert_eq!(unsafe { from_string(Kind::Epic, buf.as_ptr()) }, e);
    }

    #[test]
    fn to_string_rejects_wrong_kind_zero_and_unknown_handles() {
        use super::super::abi::result::*;
        let p = PeerId([0x12; 16]);
        let mut buf = [0 as c_char; 40];
        let mut len = 40;
        assert_eq!(
            // SAFETY: Invalid handle returns early without touching `buf` or `len`.
            unsafe { to_string(Kind::Product, 0, buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: Invalid handle returns early without touching `buf` or `len`.
            unsafe { to_string(Kind::Epic, 0, buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: Invalid handle returns early without touching `buf` or `len`.
            unsafe { to_string(Kind::Product, 0xBAD, buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: Mismatched handle kind returns early without touching `buf` or `len`.
            unsafe { to_string(Kind::Epic, puid(p), buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: Mismatched handle kind returns early without touching `buf` or `len`.
            unsafe { to_string(Kind::Product, epic(p), buf.as_mut_ptr(), &mut len) },
            INVALID_PARAMETERS
        );
    }

    #[test]
    fn from_string_rejects_null_empty_and_malformed_hex() {
        // SAFETY: Null pointer returns early inside `text`.
        assert_eq!(unsafe { from_string(Kind::Product, std::ptr::null()) }, 0);
        // SAFETY: Null pointer returns early inside `text`.
        assert_eq!(unsafe { from_string(Kind::Epic, std::ptr::null()) }, 0);
        // SAFETY: Valid NUL-terminated C string literal.
        assert_eq!(unsafe { from_string(Kind::Product, c"".as_ptr()) }, 0);
        assert_eq!(
            // SAFETY: Valid NUL-terminated C string literal.
            unsafe { from_string(Kind::Product, c"not-valid-hex".as_ptr()) },
            0
        );
        assert_eq!(
            // SAFETY: Valid NUL-terminated C string literal.
            unsafe { from_string(Kind::Product, c"0102030405060708090a0b0c0d0e0f0".as_ptr()) },
            0
        );
        assert_eq!(
            // SAFETY: Valid NUL-terminated C string literal.
            unsafe { from_string(Kind::Product, c"0102030405060708090a0b0c0d0e0f001".as_ptr()) },
            0
        );
        // Valid uppercase hex parses cleanly.
        let p = PeerId([0xDE; 16]);
        let upper = CString::new(id_text(p).to_ascii_uppercase()).unwrap();
        assert_eq!(
            // SAFETY: `upper` is a valid NUL-terminated `CString` alive for the call.
            unsafe { from_string(Kind::Product, upper.as_ptr()) },
            puid(p)
        );
    }

    #[test]
    fn text_and_intern_handle_null_empty_and_embedded_nuls() {
        // SAFETY: Null pointer returns `None` immediately.
        assert_eq!(unsafe { text(std::ptr::null()) }, None);
        // SAFETY: Valid NUL-terminated C string literal.
        assert_eq!(unsafe { text(c"".as_ptr()) }, Some(String::new()));
        assert_eq!(
            // SAFETY: Valid NUL-terminated C string literal.
            unsafe { text(c"hello-eos".as_ptr()) },
            Some("hello-eos".to_string())
        );
        let bad_utf8: [u8; 4] = [b'a', 0xFF, b'b', 0];
        // SAFETY: `bad_utf8` is a valid NUL-terminated byte slice on the stack.
        let lossy = unsafe { text(bad_utf8.as_ptr().cast()) }.unwrap();
        assert!(lossy.starts_with('a') && lossy.ends_with('b'));

        let stripped = intern("alpha\0beta");
        // SAFETY: `stripped` is an interned NUL-terminated `CString` leaked for process lifetime.
        assert_eq!(unsafe { text(stripped) }.as_deref(), Some("alphabeta"));
        assert_eq!(intern("alpha\0beta"), stripped);
        assert_ne!(intern("unique-a"), intern("unique-b"));
    }

    #[test]
    fn copy_cstr_helpers_report_size_and_copy_safely() {
        use super::super::abi::result::{INVALID_PARAMETERS, LIMIT_EXCEEDED, SUCCESS};

        // Null length pointer returns INVALID_PARAMETERS.
        assert_eq!(
            // SAFETY: Null `len` is rejected before dereferencing.
            unsafe { copy_cstr_i32("abc", std::ptr::null_mut(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            // SAFETY: Null `len` is rejected before dereferencing.
            unsafe { copy_cstr_u32("abc", std::ptr::null_mut(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );

        // Undersized i32 buffer reports required length including NUL.
        let mut len_i32: i32 = 2;
        let mut buf = [0i8; 4];
        assert_eq!(
            // SAFETY: `buf` and `len_i32` are valid stack locals.
            unsafe { copy_cstr_i32("abc", buf.as_mut_ptr(), &mut len_i32) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len_i32, 4);
        // Exact-fit i32 copy writes text and NUL terminator.
        assert_eq!(
            // SAFETY: `buf` holds 4 bytes, matching `len_i32`.
            unsafe { copy_cstr_i32("abc", buf.as_mut_ptr(), &mut len_i32) },
            SUCCESS
        );
        assert_eq!(len_i32, 4);
        assert_eq!(buf, [b'a' as i8, b'b' as i8, b'c' as i8, 0]);

        // Undersized and exact-fit u32 copy.
        let mut len_u32: u32 = 0;
        let mut buf_u32 = [0i8; 4];
        assert_eq!(
            // SAFETY: Null output buffer is rejected after updating `len_u32`.
            unsafe { copy_cstr_u32("abc", std::ptr::null_mut(), &mut len_u32) },
            LIMIT_EXCEEDED
        );
        assert_eq!(len_u32, 4);
        assert_eq!(
            // SAFETY: `buf_u32` holds 4 bytes, matching `len_u32`.
            unsafe { copy_cstr_u32("abc", buf_u32.as_mut_ptr(), &mut len_u32) },
            SUCCESS
        );
        assert_eq!(buf_u32, [b'a' as i8, b'b' as i8, b'c' as i8, 0]);

        // Sized copy (storage filename style).
        let mut out_len: i32 = 0;
        let mut buf_sized = [0i8; 4];
        assert_eq!(
            // SAFETY: `buf_sized` and `out_len` are valid stack locals.
            unsafe { copy_cstr_sized("abc", 3, buf_sized.as_mut_ptr(), &mut out_len) },
            LIMIT_EXCEEDED
        );
        assert_eq!(out_len, 4);
        assert_eq!(
            // SAFETY: `buf_sized` holds 4 bytes.
            unsafe { copy_cstr_sized("abc", 4, buf_sized.as_mut_ptr(), &mut out_len) },
            SUCCESS
        );
        assert_eq!(buf_sized, [b'a' as i8, b'b' as i8, b'c' as i8, 0]);
    }

    #[test]
    fn peer_hex_cstr_matches_id_text_and_nul_terminates() {
        for bytes in [
            [0x00; 16],
            [0xFF; 16],
            [
                0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54,
                0x32, 0x10,
            ],
        ] {
            let p = PeerId(bytes);
            let hex = peer_hex_cstr(p);
            assert_eq!(hex[32], 0);
            let s = std::str::from_utf8(&hex[..32]).unwrap_or("");
            assert_eq!(s, id_text(p));
        }
    }

    #[test]
    fn peer_pair_resolves_both_handles_and_checks_kind() {
        let a = PeerId([0x21; 16]);
        let b = PeerId([0x42; 16]);
        let pa = puid(a);
        let pb = puid(b);
        let ea = epic(a);
        assert_eq!(peer_pair(Kind::Product, pa, pb), (Some(a), Some(b)));
        assert_eq!(peer_pair(Kind::Product, pa, ea), (Some(a), None));
        assert_eq!(peer_pair(Kind::Product, 0, pb), (None, Some(b)));
        assert_eq!(peer_pair(Kind::Product, 0xBAD, 0), (None, None));
        assert_eq!(peer_pair(Kind::Epic, ea, pb), (Some(a), None));
    }

    #[test]
    fn handle_in_enforces_cap_and_returns_zero_when_full() {
        let mut reg = Registry::default();
        let p1 = PeerId([0x01; 16]);
        let p2 = PeerId([0x02; 16]);
        let p3 = PeerId([0x03; 16]);
        let h1 = handle_in(&mut reg, Kind::Product, p1, 2);
        let h2 = handle_in(&mut reg, Kind::Epic, p2, 2);
        assert_ne!(h1, 0);
        assert_ne!(h2, 0);
        assert_eq!(reg.by_peer.len(), 2);
        assert_eq!(reg.by_ptr.len(), 2);
        // Existing handle still resolves when full.
        assert_eq!(handle_in(&mut reg, Kind::Product, p1, 2), h1);
        // New handle returns 0 and is not inserted.
        assert_eq!(handle_in(&mut reg, Kind::Product, p3, 2), 0);
        assert_eq!(handle_in(&mut reg, Kind::Epic, p1, 2), 0);
        assert_eq!(reg.by_peer.len(), 2);
        assert_eq!(reg.by_ptr.len(), 2);
    }
}
