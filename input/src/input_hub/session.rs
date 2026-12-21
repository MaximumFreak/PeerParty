//! Generation-stamped session lifecycle coordinator for `launcher_input::input_hub`.
//!
//! Centralizes the `0 -> 1` (session start) and `1 -> 0` (session stop) boundaries across
//! process-wide Raw Input / evdev listeners so held keys, held mouse buttons, pending
//! overlay hotkey requests, and per-thread `DirectEngine` caches reset in one place
//! without clobbering live state on idempotent re-attaches.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Result of attaching or detaching an active input session boundary.
#[cfg_attr(not(test), allow(dead_code, reason = "used only by unit tests"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionTransition {
    /// First active session started (`0 -> 1`); generation advanced and transient state reset.
    Started { generation: u64 },
    /// Session was already active (idempotent or nested attach); live state preserved.
    AlreadyActive { generation: u64 },
    /// Last active session stopped (`1 -> 0`); generation advanced and transient state reset.
    Stopped { generation: u64 },
    /// Still active (`N -> N-1`, `N > 1`) or already idle (`0 -> 0`); live state preserved.
    Unchanged { generation: u64 },
}

/// Generation-stamped coordinator for active input sessions.
pub(crate) struct SessionLifecycle {
    active_count: AtomicUsize,
    generation: AtomicU64,
}

impl SessionLifecycle {
    pub(crate) const fn new() -> Self {
        Self {
            active_count: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn is_active(&self) -> bool {
        self.active_count.load(Ordering::Acquire) > 0
    }

    #[cfg(any(windows, unix, test))]
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Enters an active session; resets transient state only on `0 -> 1`.
    pub(crate) fn attach(&self, on_reset: impl FnOnce(u64)) -> SessionTransition {
        let prev = self.active_count.fetch_add(1, Ordering::AcqRel);
        if prev == 0 {
            let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
            on_reset(next_gen);
            SessionTransition::Started {
                generation: next_gen,
            }
        } else {
            SessionTransition::AlreadyActive {
                generation: self.generation.load(Ordering::Acquire),
            }
        }
    }

    /// Leaves an active session; resets transient state only on `1 -> 0`.
    /// Uses checked decrement so stray detaches at `0` never underflow.
    pub(crate) fn detach(&self, on_reset: impl FnOnce(u64)) -> SessionTransition {
        match self
            .active_count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| c.checked_sub(1))
        {
            Ok(1) => {
                let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
                on_reset(next_gen);
                SessionTransition::Stopped {
                    generation: next_gen,
                }
            }
            Ok(_) | Err(_) => SessionTransition::Unchanged {
                generation: self.generation.load(Ordering::Acquire),
            },
        }
    }

    /// Idempotently attaches a single hub using its local `attached` flag.
    #[cfg(any(windows, unix, test))]
    pub(crate) fn attach_idempotent(
        &self,
        attached: &mut bool,
        on_reset: impl FnOnce(u64),
    ) -> SessionTransition {
        if *attached {
            return SessionTransition::AlreadyActive {
                generation: self.generation(),
            };
        }
        *attached = true;
        self.attach(on_reset)
    }

    /// Idempotently detaches a single hub using its local `attached` flag.
    #[cfg(any(windows, unix, test))]
    pub(crate) fn detach_idempotent(
        &self,
        attached: &mut bool,
        on_reset: impl FnOnce(u64),
    ) -> SessionTransition {
        if !*attached {
            return SessionTransition::Unchanged {
                generation: self.generation(),
            };
        }
        *attached = false;
        self.detach(on_reset)
    }
}

#[cfg(any(windows, unix))]
static SESSION: SessionLifecycle = SessionLifecycle::new();

#[cfg(windows)]
pub(super) fn is_active() -> bool {
    SESSION.is_active()
}

#[cfg(any(windows, unix))]
pub(super) fn generation() -> u64 {
    SESSION.generation()
}

/// Single centralized transient-state reset invoked on `0 -> 1` and `1 -> 0` session boundaries.
#[cfg(any(windows, unix))]
fn reset_session_transient_state(_generation: u64) {
    super::raw_kbm().lock().release_all();
    super::direct::clear_overlay_request();
    #[cfg(unix)]
    super::linux_raw::reset_transient_state();
}

#[cfg(any(windows, unix))]
pub(super) fn attach_hub(attached: &mut bool) -> SessionTransition {
    SESSION.attach_idempotent(attached, reset_session_transient_state)
}

#[cfg(any(windows, unix))]
pub(super) fn detach_hub(attached: &mut bool) -> SessionTransition {
    SESSION.detach_idempotent(attached, reset_session_transient_state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_hub::{Kbm, RawEvent};
    use peerparty_protocol::input_shm::MOUSE_LEFT;

    #[test]
    fn lifecycle_resets_only_on_zero_one_and_one_zero_boundaries() {
        let lifecycle = SessionLifecycle::new();
        let mut kbm = Kbm::default();
        let mut resets = Vec::new();
        let mut hub_a = false;
        let mut hub_b = false;

        assert!(!lifecycle.is_active());
        assert_eq!(lifecycle.generation(), 0);

        // Seed stale held key/button from idle launcher mode before session starts.
        kbm.apply(RawEvent::Key {
            device: 1,
            vk: 0x57,
            down: true,
        });
        kbm.apply(RawEvent::Buttons {
            device: 2,
            down: MOUSE_LEFT,
            up: 0,
        });

        // 0 -> 1: starts generation 1 and clears stale held KBM state.
        assert_eq!(
            lifecycle.attach_idempotent(&mut hub_a, |g| {
                kbm.release_all();
                resets.push(g);
            }),
            SessionTransition::Started { generation: 1 }
        );
        assert!(hub_a);
        assert!(lifecycle.is_active());
        assert_eq!(lifecycle.generation(), 1);
        assert_eq!(resets, vec![1]);
        assert!(kbm.keyboards.get(&1).is_some_and(|k| !k.is_down(0x57)));
        assert_eq!(kbm.mice.get(&2).map(|m| m.buttons), Some(0));

        // Live input during generation 1.
        kbm.apply(RawEvent::Key {
            device: 1,
            vk: 0x41,
            down: true,
        });

        // Idempotent re-attach of hub_a preserves live state and generation.
        assert_eq!(
            lifecycle.attach_idempotent(&mut hub_a, |g| {
                kbm.release_all();
                resets.push(g);
            }),
            SessionTransition::AlreadyActive { generation: 1 }
        );
        assert_eq!(resets, vec![1]);
        assert!(kbm.keyboards.get(&1).is_some_and(|k| k.is_down(0x41)));

        // Nested second hub (1 -> 2) preserves live state and generation.
        assert_eq!(
            lifecycle.attach_idempotent(&mut hub_b, |g| {
                kbm.release_all();
                resets.push(g);
            }),
            SessionTransition::AlreadyActive { generation: 1 }
        );
        assert!(hub_b);
        assert_eq!(resets, vec![1]);
        assert!(kbm.keyboards.get(&1).is_some_and(|k| k.is_down(0x41)));

        // Detaching hub_b (2 -> 1) preserves live state while hub_a remains active.
        assert_eq!(
            lifecycle.detach_idempotent(&mut hub_b, |g| {
                kbm.release_all();
                resets.push(g);
            }),
            SessionTransition::Unchanged { generation: 1 }
        );
        assert!(!hub_b);
        assert!(lifecycle.is_active());
        assert_eq!(resets, vec![1]);
        assert!(kbm.keyboards.get(&1).is_some_and(|k| k.is_down(0x41)));

        // Detaching final hub_a (1 -> 0) advances generation to 2 and clears held state.
        assert_eq!(
            lifecycle.detach_idempotent(&mut hub_a, |g| {
                kbm.release_all();
                resets.push(g);
            }),
            SessionTransition::Stopped { generation: 2 }
        );
        assert!(!hub_a);
        assert!(!lifecycle.is_active());
        assert_eq!(lifecycle.generation(), 2);
        assert_eq!(resets, vec![1, 2]);
        assert!(kbm.keyboards.get(&1).is_some_and(|k| !k.is_down(0x41)));

        // Extra detach at 0 is an idempotent no-op and never underflows.
        assert_eq!(
            lifecycle.detach(|g| resets.push(g)),
            SessionTransition::Unchanged { generation: 2 }
        );
        assert_eq!(resets, vec![1, 2]);

        // Starting a fresh session advances generation to 3 and resets cleanly.
        assert_eq!(
            lifecycle.attach_idempotent(&mut hub_a, |g| resets.push(g)),
            SessionTransition::Started { generation: 3 }
        );
        assert_eq!(resets, vec![1, 2, 3]);
    }
}
