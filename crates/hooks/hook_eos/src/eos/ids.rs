//! EOS's opaque ids and handles, minted by PeerParty.
//!
//! An `EOS_ProductUserId` or `EOS_EpicAccountId` is a pointer to one of these, one per
//! LAN peer per kind, never freed (EOS ids are valid for the process's lifetime). Both
//! kinds carry the peer's `PeerId`, whose hex is also the string form. The real SDK
//! never sees them: every function that takes one is PeerParty's or fails fast.

use peerparty_core::sync::traced::Mutex;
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

static REG: LazyLock<Mutex<Registry>> =
    LazyLock::new(|| Mutex::new("eos.ids.reg", Default::default()));

/// The handle for a peer's id of that kind.
pub fn handle(kind: Kind, peer: PeerId) -> usize {
    let mut r = crate::sys::lock(&REG);
    if let Some(p) = r.by_peer.get(&(kind, peer)) {
        return *p;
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
    let r = crate::sys::lock(&REG);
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

/// A NUL-terminated copy that lives for the rest of the process. For strings handed to
/// callbacks (lobby ids), which a game may keep.
pub fn intern(s: &str) -> *const c_char {
    let mut r = crate::sys::lock(&REG);
    if let Some(p) = r.strings.get(s) {
        return *p as *const c_char;
    }
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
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
    if len.is_null() {
        return INVALID_PARAMETERS;
    }
    let text = id_text(peer);
    let Some(need) = text
        .len()
        .checked_add(1)
        .and_then(|n| i32::try_from(n).ok())
    else {
        return LIMIT_EXCEEDED;
    };
    // SAFETY: Caller guarantees `len` is valid for reads/writes and `buf` has at least `need`
    // writable bytes when non-null and `*len >= need`.
    unsafe {
        if buf.is_null() || *len < need {
            *len = need;
            return LIMIT_EXCEEDED;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
        *len = need;
    }
    SUCCESS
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
}
