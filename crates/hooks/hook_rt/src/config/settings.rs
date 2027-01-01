//! Settings that can change while the game runs. Each starts from the environment the
//! launcher set up (`PEERPARTY_INVITES`, ...) and can be
//! changed afterwards by the launcher process over the pipe (ipc.rs), when the player
//! flips a switch in the overlay or the launcher window.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::log;

const UNINIT: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

/// Consolidated mutable runtime settings for `hook_rt`.
///
/// Lock discipline: lock-free atomics only. `auto_accept` uses a single tri-state
/// `AtomicU8` (`UNINIT`/`OFF`/`ON`) initialized via `compare_exchange` so concurrent
/// readers never observe a half-initialized value and concurrent `set()` calls are
/// never clobbered by a racing first-read initializer.
struct RuntimeSettings {
    /// Invites from other players are accepted without asking (`UNINIT`/`OFF`/`ON`).
    /// Off unless `PEERPARTY_INVITES=auto`: with it off the game hears an invite arrived
    /// (where its SDK has such an event) and the overlay asks the player.
    auto_accept: AtomicU8,
}

impl RuntimeSettings {
    const fn new() -> Self {
        Self {
            auto_accept: AtomicU8::new(UNINIT),
        }
    }

    fn ensure_init(&self) -> u8 {
        let cur = self.auto_accept.load(Ordering::Acquire);
        if cur != UNINIT {
            return cur;
        }
        let invites = &super::HookConfig::global().process.invites;
        let next = if parse_auto_accept(invites) { ON } else { OFF };
        match self
            .auto_accept
            .compare_exchange(UNINIT, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => next,
            Err(existing) => existing,
        }
    }

    #[cfg(test)]
    fn reset_for_test(&self) {
        self.auto_accept.store(UNINIT, Ordering::Release);
    }
}

static SETTINGS: RuntimeSettings = RuntimeSettings::new();

fn parse_auto_accept(v: &str) -> bool {
    let t = v.trim();
    ["auto", "accept", "on", "1", "lan"]
        .iter()
        .any(|&kw| t.eq_ignore_ascii_case(kw))
}

/// Returns whether incoming invites are accepted automatically without prompting.
pub fn auto_accept() -> bool {
    SETTINGS.ensure_init() == ON
}

/// A setting changed in the launcher process. Unknown keys are ignored (an older hook
/// under a newer launcher). Returns whether the key was known.
pub fn set(key: &str, value: &str) -> bool {
    SETTINGS.ensure_init();
    match key {
        "auto_accept" => {
            let on = parse_auto_accept(value);
            let next = if on { ON } else { OFF };
            if SETTINGS.auto_accept.swap(next, Ordering::AcqRel) != next {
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

/// Resets runtime settings to uninitialized for isolated unit tests.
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
