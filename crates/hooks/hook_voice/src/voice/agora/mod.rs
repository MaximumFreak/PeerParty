//! Agora RTC (Iris C API / `AgoraRtcWrapper.dll`) local LAN stand-in on PeerParty's
//! LAN voice rooms.
//!
//! Intercepts the Iris C entry points (`CreateIrisApiEngine`, `DestroyIrisApiEngine`,
//! `CreateIrisEventHandler`, `DestroyIrisEventHandler`, `CallIrisApi`, plus the
//! `ILocalSpatialAudioEngine_*`, `IMediaEngine_*`, and `IrisRtcRendering` C exports)
//! used by Unity, C#, Flutter, and Electron games shipping Agora RTC SDK 4.x.

#[cfg_attr(
    all(not(target_arch = "x86_64"), not(test)),
    expect(dead_code, reason = "used only on x86_64 targets")
)]
mod state;

#[cfg_attr(
    all(not(target_arch = "x86_64"), not(test)),
    expect(dead_code, reason = "used only on x86_64 targets")
)]
mod api;

#[cfg(target_arch = "x86_64")]
mod iris;

#[cfg(test)]
mod tests;

#[cfg(target_arch = "x86_64")]
mod x64 {
    use peerparty_core::sync::traced::Mutex;
    use std::collections::{HashMap, HashSet};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use crate::log;
    use crate::net;
    use crate::sys::pe::Export;

    use super::iris;

    static REAL: OnceLock<HashMap<String, usize>> = OnceLock::new();
    static SDK_BASE: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    static IMPORTS_DONE: AtomicBool = AtomicBool::new(false);

    pub(super) fn real(name: &str) -> usize {
        REAL.get().and_then(|m| m.get(name).copied()).unwrap_or(0)
    }

    pub(super) fn active() -> bool {
        *ACTIVE.get_or_init(|| {
            let on = net::enabled()
                && !net::skip("agora")
                && crate::config::HookConfig::global().sdk.agora != Some(false);
            if on {
                log!("agora: PeerParty answers the game's Agora RTC calls (LAN voice rooms)");
            } else {
                log!("agora: left to the real Agora RTC SDK");
            }
            on
        })
    }

    /// Registers the loaded Agora RTC module exports with the swap table.
    pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
        let _ = REAL.set(
            exports
                .iter()
                .map(|e| (e.name.clone(), e.addr as usize))
                .collect(),
        );
        SDK_BASE.store(base, Ordering::Relaxed);
        crate::swap::register(base, module_name, iris::resolve);
        log!(
            "agora: {module_name} found (Iris C API); its voice calls come to PeerParty once the game creates an engine"
        );
        exports.iter().map(|e| e.addr as usize).collect()
    }

    /// Rewrites cached imports after the game looks up Agora exports.
    pub fn looked_up(_module: usize) {
        if IMPORTS_DONE.load(Ordering::Relaxed) || SDK_BASE.load(Ordering::Relaxed) == 0 {
            return;
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new("voice.agora.x64.last", None);
        {
            let mut last = crate::sys::lock(&LAST);
            if last.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
                return;
            }
            *last = Some(Instant::now());
        }
        crate::swap::patch_imports();
        if crate::swap::importers_patched(SDK_BASE.load(Ordering::Relaxed)) > 0 {
            IMPORTS_DONE.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub use x64::{attach, looked_up};

/// No-op non-x86_64 stub; PeerParty only hooks 64-bit Agora RTC.
#[cfg(not(target_arch = "x86_64"))]
pub fn attach(
    _base: usize,
    module_name: &str,
    _exports: &[crate::sys::pe::Export],
) -> std::collections::HashSet<usize> {
    crate::log!(
        "agora: {module_name} found; PeerParty hooks 64-bit Agora RTC only, so the game's own SDK answers"
    );
    std::collections::HashSet::new()
}

/// No-op non-x86_64 stub for post-lookup Agora handling.
#[cfg(not(target_arch = "x86_64"))]
pub fn looked_up(_module: usize) {}
