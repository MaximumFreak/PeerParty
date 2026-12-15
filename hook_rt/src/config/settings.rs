//! Settings that can change while the game runs. Each starts from the environment the
//! launcher set up (`PEERPARTY_INVITES`, ...) and can be
//! changed afterwards by the launcher process over the pipe (ipc.rs), when the player
//! flips a switch in the overlay or the launcher window.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::log;

/// Consolidated mutable runtime settings for `hook_rt`.
///
/// Lock discipline: lock-free atomics only. `initialized` guards lazy first-read seeding
/// from `HookConfig::global()` and can be cleared in tests via `reset_for_test`.
struct RuntimeSettings {
    /// Invites from other players are accepted without asking. Off unless
    /// `PEERPARTY_INVITES=auto`: with it off the game hears an invite arrived (where its SDK
    /// has such an event) and the overlay asks the player.
    auto_accept: AtomicBool,
    initialized: AtomicBool,
}

impl RuntimeSettings {
    const fn new() -> Self {
        Self {
            auto_accept: AtomicBool::new(false),
            initialized: AtomicBool::new(false),
        }
    }

    fn ensure_init(&self) {
        if !self.initialized.load(Ordering::Acquire) {
            let invites = &super::HookConfig::global().invites;
            let on = parse_auto_accept(invites);
            if !self.initialized.swap(true, Ordering::AcqRel) {
                self.auto_accept.store(on, Ordering::Relaxed);
            }
        }
    }

    #[cfg(test)]
    fn reset_for_test(&self) {
        self.auto_accept.store(false, Ordering::Relaxed);
        self.initialized.store(false, Ordering::Release);
    }
}

static SETTINGS: RuntimeSettings = RuntimeSettings::new();

fn parse_auto_accept(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "auto" | "accept" | "on" | "1" | "lan"
    )
}

pub fn auto_accept() -> bool {
    SETTINGS.ensure_init();
    SETTINGS.auto_accept.load(Ordering::Relaxed)
}

/// A setting changed in the launcher process. Unknown keys are ignored (an older hook
/// under a newer launcher). Returns whether the key was known.
pub fn set(key: &str, value: &str) -> bool {
    SETTINGS.ensure_init();
    match key {
        "auto_accept" => {
            let on = parse_auto_accept(value);
            if SETTINGS.auto_accept.swap(on, Ordering::Relaxed) != on {
                log!(
                    "settings: invites from other players are {}",
                    if on {
                        "accepted at once"
                    } else {
                        "asked about"
                    }
                );
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
pub fn reset_for_test() {
    SETTINGS.reset_for_test();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_parse() {
        assert!(parse_auto_accept("auto"));
        assert!(parse_auto_accept(" ON "));
        assert!(!parse_auto_accept("ask"));
        assert!(!parse_auto_accept(""));
    }

    #[test]
    fn runtime_settings_reset_restores_initial_state() {
        reset_for_test();
        let initial = auto_accept();
        assert!(set("auto_accept", if initial { "ask" } else { "auto" }));
        assert_eq!(auto_accept(), !initial);
        assert!(!set("unknown_key", "1"));
        reset_for_test();
        assert_eq!(auto_accept(), initial);
    }
}
