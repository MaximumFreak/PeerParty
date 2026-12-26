//! Process-wide shell/session coordination atomics and shared traits.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Closes one copy of a session: the backend's, which knows all of its programs (on
/// Windows its job, tree.rs).
pub trait StopCopy: Send {
    /// Asks its windows to close as their close buttons would, `known` among them (its
    /// window as the session knows it, 0: none) even while hidden. How many were asked.
    fn ask(&self, known: u64) -> usize;
    /// Ends every program of it now.
    fn force(&self);
}

static CLOSE_ASKED: AtomicBool = AtomicBool::new(false);
static UNIFIED_SHELL_MODE: AtomicBool = AtomicBool::new(false);
static PERSISTENT_SHELL_HWND: AtomicUsize = AtomicUsize::new(0);
static PENDING_SPLIT_SWITCH: AtomicBool = AtomicBool::new(false);
static GAMESCOPE_OVERLAY_HOOK: OnceLock<fn() -> bool> = OnceLock::new();

/// Asks the split-screen session in this process to close every copy.
pub fn close_session() {
    CLOSE_ASKED.store(true, Ordering::Release);
}

/// Reads whether `close_session()` has been requested.
pub fn close_asked() -> bool {
    CLOSE_ASKED.load(Ordering::Acquire)
}

/// Takes (reads and clears) any pending `close_session()` request.
pub fn take_close_asked() -> bool {
    CLOSE_ASKED.swap(false, Ordering::AcqRel)
}

/// Clears `CLOSE_ASKED` before a new session starts.
pub fn reset_close_asked() {
    CLOSE_ASKED.store(false, Ordering::Release);
}

/// Marks whether `SessionHost` is running inside the unified GPU shell process.
pub fn set_unified_shell_mode(on: bool) {
    UNIFIED_SHELL_MODE.store(on, Ordering::Release);
}

/// Returns whether `SessionHost` is running inside the unified GPU shell process.
pub fn is_unified_shell_mode() -> bool {
    UNIFIED_SHELL_MODE.load(Ordering::Acquire)
}

/// Registers the main thread's persistent shell `HWND` so `CompositorWindow` adopts it
/// for monitor 0 instead of creating a second window. Resets `CLOSE_ASKED` up front so an
/// early Cancel Launch is preserved rather than wiped when `run_session()` starts.
pub fn register_persistent_shell(hwnd: usize) {
    CLOSE_ASKED.store(false, Ordering::Release);
    PERSISTENT_SHELL_HWND.store(hwnd, Ordering::Release);
}

/// Unregisters the persistent shell `HWND` before `shell_win` exits.
pub fn clear_persistent_shell() {
    PERSISTENT_SHELL_HWND.store(0, Ordering::Release);
}

/// Returns the registered persistent shell `HWND` (or `0` for headless / CLI sessions).
pub fn persistent_shell_hwnd() -> usize {
    PERSISTENT_SHELL_HWND.load(Ordering::Acquire)
}

/// Records whether a split-to-split game switch is currently queued.
pub fn set_pending_split_switch(pending: bool) {
    PENDING_SPLIT_SWITCH.store(pending, Ordering::Release);
}

/// True when a split-to-split game switch is queued, so dropping the current session's
/// `HostWindow` keeps the persistent window in borderless fullscreen with zero desktop flash.
pub fn has_pending_split_switch() -> bool {
    PENDING_SPLIT_SWITCH.load(Ordering::Acquire)
}

/// Registers the X11/Gamescope Steam overlay activity detector so crates below `x11`
/// (such as `input` and `platform`) can query it without a dependency cycle.
pub fn register_gamescope_steam_overlay_hook(f: fn() -> bool) {
    let _ = GAMESCOPE_OVERLAY_HOOK.set(f);
}

/// Returns true under Gamescope while Steam's own system UI owns input focus, if a hook
/// has been registered.
pub fn gamescope_steam_overlay_active() -> bool {
    GAMESCOPE_OVERLAY_HOOK.get().is_some_and(|f| f())
}

/// True when the launcher should run in SteamOS Game Mode / couch fullscreen.
pub fn want_couch_fullscreen() -> bool {
    if let Ok(v) = std::env::var(peerparty_protocol::env::COUCH) {
        let t = v.trim();
        if t == "1"
            || t.eq_ignore_ascii_case("true")
            || t.eq_ignore_ascii_case("yes")
            || t.eq_ignore_ascii_case("on")
        {
            return true;
        }
        if t == "0"
            || t.eq_ignore_ascii_case("false")
            || t.eq_ignore_ascii_case("no")
            || t.eq_ignore_ascii_case("off")
        {
            return false;
        }
    }
    if std::env::var_os("SteamDeck").is_some_and(|v| v == "1")
        || std::env::var_os("SteamGamepadUI").is_some_and(|v| v == "1")
    {
        return true;
    }
    #[cfg(unix)]
    if crate::linux_display::in_gamescope() {
        return true;
    }
    #[cfg(not(unix))]
    if std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some() {
        return true;
    }
    false
}

/// True when this session runs inside SteamOS Game Mode / couch fullscreen.
pub fn is_couch_session() -> bool {
    #[cfg(not(windows))]
    {
        want_couch_fullscreen()
    }
    #[cfg(windows)]
    {
        false
    }
}

/// Target pixels-per-point for couch/Gaming Mode fullscreen so the library and in-game
/// shell render at a crisp 10-foot scale (`1.0` at 720p/800p handheld, `1.2` at 1080p,
/// `1.4` at 1440p, `2.0` at 4K) while clamping so the logical viewport never shrinks
/// below `1100x640` points.
pub fn couch_target_ppp(
    couch: bool,
    physical_w: f32,
    physical_h: f32,
    env_override: Option<&str>,
) -> f32 {
    if let Some(raw) = env_override
        && let Ok(v) = raw.trim().parse::<f32>()
        && v.is_finite()
    {
        return v.clamp(0.5, 3.0);
    }
    if !couch {
        return 1.0;
    }
    let ideal: f32 = if physical_w >= 3200.0 && physical_h >= 1800.0 {
        2.0
    } else if physical_w >= 2400.0 && physical_h >= 1300.0 {
        1.4
    } else if physical_w >= 1800.0 && physical_h >= 960.0 {
        1.2
    } else {
        1.0
    };
    if physical_w.is_finite() && physical_h.is_finite() && physical_w > 0.0 && physical_h > 0.0 {
        let max_safe = (physical_w / 1100.0)
            .min(physical_h / 640.0)
            .clamp(0.75, 2.5);
        ideal.min(max_safe)
    } else {
        ideal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn want_couch_fullscreen_accepts_all_truthy_and_falsy_env_values() {
        let prev = std::env::var_os(peerparty_protocol::env::COUCH);
        for v in ["1", "true", "TRUE", "yes", "Yes", "on", " ON "] {
            // SAFETY: Single test owns COUCH env var restoration before returning.
            unsafe { std::env::set_var(peerparty_protocol::env::COUCH, v) };
            assert!(want_couch_fullscreen(), "expected true for {v:?}");
        }
        for v in ["0", "false", "FALSE", "no", "No", "off", " OFF "] {
            // SAFETY: Single test owns COUCH env var restoration before returning.
            unsafe { std::env::set_var(peerparty_protocol::env::COUCH, v) };
            assert!(!want_couch_fullscreen(), "expected false for {v:?}");
        }
        match prev {
            // SAFETY: Restores original env value.
            Some(old) => unsafe { std::env::set_var(peerparty_protocol::env::COUCH, old) },
            // SAFETY: Restores unset env state.
            None => unsafe { std::env::remove_var(peerparty_protocol::env::COUCH) },
        }
    }
}
