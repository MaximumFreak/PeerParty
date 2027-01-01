//! ODIN Voice (4Players) native C SDK stand-in on PeerParty's LAN voice rooms.
//!
//! Supports both ODIN 1.x (`odin_startup`, 43 exports) and ODIN 2.x (`odin_initialize`
//! without `odin_connection_pool_create`, 63 exports), auto-detected from the loaded
//! module's export table at `attach()` time.

#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(dead_code, reason = "used only on x86_64 targets")
)]
mod state;

#[cfg(target_arch = "x86_64")]
mod abi_v1;
#[cfg(target_arch = "x86_64")]
mod abi_v2;

#[cfg(target_arch = "x86_64")]
mod x64 {
    use peerparty_core::sync::traced::Mutex;
    use std::collections::{HashMap, HashSet};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    use crate::log;
    use crate::net;
    use crate::sys::pe::Export;

    use super::{abi_v1, abi_v2};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AbiKind {
        V1,
        V2,
    }

    static REAL: OnceLock<HashMap<String, usize>> = OnceLock::new();
    static ABI: OnceLock<AbiKind> = OnceLock::new();
    static SDK_BASE: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    static IMPORTS_DONE: AtomicBool = AtomicBool::new(false);

    use std::ffi::CString;

    pub(super) fn to_cstring(s: &str) -> CString {
        if !s.as_bytes().contains(&0) {
            return CString::new(s).unwrap_or_default();
        }
        let clean: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
        CString::new(clean).unwrap_or_default()
    }

    /// # Safety
    ///
    /// `ptr` must be null or point to a valid NUL-terminated UTF-8 C string readable for up to
    /// `state::MAX_USER_DATA` bytes.
    pub(super) unsafe fn read_cstr(ptr: *const std::ffi::c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        crate::sys::read::utf8(ptr as usize, super::state::MAX_USER_DATA)
    }

    pub(super) fn real(name: &str) -> usize {
        REAL.get().and_then(|m| m.get(name).copied()).unwrap_or(0)
    }

    pub(super) fn active() -> bool {
        *ACTIVE.get_or_init(|| {
            let on = net::enabled()
                && !net::skip("odin")
                && crate::config::HookConfig::global().sdk.odin != Some(false);
            if on {
                log!("odin: PeerParty answers the game's ODIN Voice calls (LAN voice rooms)");
            } else {
                log!("odin: left to the real ODIN SDK");
            }
            on
        })
    }

    fn detect_abi(exports: &[Export]) -> Option<AbiKind> {
        let mut has_startup = false;
        let mut has_init = false;
        let mut has_pool = false;
        for e in exports {
            match e.name.as_str() {
                "odin_startup" => has_startup = true,
                "odin_initialize" => has_init = true,
                "odin_connection_pool_create" => has_pool = true,
                _ => {}
            }
        }
        if has_startup {
            Some(AbiKind::V1)
        } else if has_init && !has_pool {
            Some(AbiKind::V2)
        } else {
            None
        }
    }

    fn resolve(name: &str) -> Option<usize> {
        match ABI.get().copied()? {
            AbiKind::V1 => abi_v1::resolve(name),
            AbiKind::V2 => abi_v2::resolve(name),
        }
    }

    /// Registers the loaded ODIN module exports with the swap table.
    pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
        let Some(kind) = detect_abi(exports) else {
            log!(
                "odin: {module_name} uses an unsupported ODIN ABI variant (e.g. connection-pool 1.8.x); leaving to the real SDK"
            );
            return HashSet::new();
        };
        let _ = REAL.set(
            exports
                .iter()
                .map(|e| (e.name.clone(), e.addr as usize))
                .collect(),
        );
        let _ = ABI.set(kind);
        SDK_BASE.store(base, Ordering::Relaxed);
        crate::swap::register(base, module_name, resolve);
        log!(
            "odin: {module_name} found ({kind:?} ABI); its voice calls come to PeerParty once the game initializes ODIN"
        );
        exports.iter().map(|e| e.addr as usize).collect()
    }

    /// Rewrites cached imports after the game looks up ODIN exports.
    pub fn looked_up(_module: usize) {
        static LAST: Mutex<Option<Instant>> = Mutex::new("voice.odin.x64.last", None);
        crate::voice::debounced_patch_imports(&IMPORTS_DONE, &SDK_BASE, &LAST);
    }
}

#[cfg(target_arch = "x86_64")]
pub use x64::{attach, looked_up};

/// No-op non-x86_64 stub; PeerParty only hooks 64-bit ODIN Voice.
#[cfg(not(target_arch = "x86_64"))]
pub fn attach(
    _base: usize,
    module_name: &str,
    _exports: &[crate::sys::pe::Export],
) -> std::collections::HashSet<usize> {
    crate::log!(
        "odin: {module_name} found; PeerParty hooks 64-bit ODIN Voice only, so the game's own ODIN answers"
    );
    std::collections::HashSet::new()
}

/// No-op non-x86_64 stub for post-lookup ODIN handling.
#[cfg(not(target_arch = "x86_64"))]
pub fn looked_up(_module: usize) {}
