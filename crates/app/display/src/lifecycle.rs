//! Pure, cross-platform window/shell/overlay lifecycle state machine shared by
//! the Win32 unified launcher shell (`crates/app/app/src/ui/shell_win`) and the Win32
//! split-screen compositor (`host/src/compositor/win`).
//!
//! Models Desktop / Morphing / Session / Overlay / Minimized phases, focus
//! ownership, and transition invariants without platform dependencies so both
//! Linux and Windows CI test the full transition matrix.

use std::sync::atomic::{AtomicU32, Ordering};

/// High-level lifecycle phase of a PeerParty shell/compositor window.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPhase {
    /// Normal desktop launcher mode (windowed, maximized, or couch fullscreen).
    Desktop = 0,
    /// Borderless fullscreen launch transition before session handoff, or
    /// post-session deferred geometry restore/glide back to `Desktop`.
    Morphing = 1,
    /// Live split-screen compositor owns the window and GPU for gameplay.
    Session = 2,
    /// Live split-screen session while the Unified Shell overlay owns pointer/input.
    Overlay = 3,
    /// Window is minimized (`IsIconic` or mirrored from primary monitor).
    Minimized = 4,
}

impl ShellPhase {
    /// Encodes the phase as its `u8` discriminant.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decodes a `u8` discriminant into a [`ShellPhase`], defaulting to [`ShellPhase::Desktop`].
    pub const fn from_u8(v: u8) -> ShellPhase {
        match v {
            1 => ShellPhase::Morphing,
            2 => ShellPhase::Session,
            3 => ShellPhase::Overlay,
            4 => ShellPhase::Minimized,
            _ => ShellPhase::Desktop,
        }
    }
}

/// Logical owner of keyboard/pointer focus for the current `ShellLifecycle` state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusOwner {
    /// Launcher UI (`egui`) owns input and `WM_CLOSE` exits PeerParty.
    LauncherUi,
    /// Split-screen compositor forwards input to game panes and `WM_CLOSE` ends the session.
    GamePanes,
    /// Unified Shell overlay owns pointer/input over the active session.
    OverlayUi,
    /// Window is minimized; input forwarding and painting are suspended.
    None,
}

/// Lifecycle transition events driven by `shell_win` and `compositor/win`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
    /// Launcher begins early borderless fullscreen morph at split-screen launch start.
    BeginLaunchMorph,
    /// Split-screen compositor attaches (`WM_APP_MORPH_TO_SESSION`).
    AttachSession,
    /// Unified Shell overlay acquires (`true`) or releases (`false`) pointer/input ownership.
    SetOverlayActive(bool),
    /// Split-screen compositor detaches (`WM_APP_RESTORE_TO_SHELL`).
    DetachSession {
        /// Whether to remain in borderless fullscreen after detaching.
        keep_fullscreen: bool,
        /// Whether to defer desktop window geometry restoration for a smooth glide.
        defer_geometry: bool,
    },
    /// Deferred desktop style/placement restoration finishes (`finish_window_restore`).
    FinishGeometryRestore,
    /// Window enters minimized state.
    Minimize,
    /// Window leaves minimized state, returning to its pre-minimize phase.
    RestoreFromMinimize,
}

/// Outcome of applying a `LifecycleEvent` to `ShellLifecycle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionEffect {
    /// Phase before the event was applied.
    pub prev: ShellPhase,
    /// Phase after the event was applied.
    pub next: ShellPhase,
    /// Whether the visible phase changed.
    pub changed: bool,
    /// Logical focus owner after the transition.
    pub focus_owner: FocusOwner,
}

/// Pure, copyable state machine tracking shell/compositor phase, pre-minimize
/// phase memory, couch mode, and deferred placement-restore suppression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellLifecycle {
    phase: ShellPhase,
    pre_minimize: ShellPhase,
    couch: bool,
    restoring_placement: bool,
}

impl Default for ShellLifecycle {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ShellLifecycle {
    /// Creates a lifecycle starting in [`ShellPhase::Desktop`].
    pub const fn new(couch: bool) -> Self {
        Self {
            phase: ShellPhase::Desktop,
            pre_minimize: ShellPhase::Desktop,
            couch,
            restoring_placement: false,
        }
    }

    /// Creates a lifecycle already in `ShellPhase::Session` (used by standalone
    /// compositor outputs such as secondary monitors).
    pub const fn new_session() -> Self {
        Self {
            phase: ShellPhase::Session,
            pre_minimize: ShellPhase::Session,
            couch: false,
            restoring_placement: false,
        }
    }

    /// Returns the current lifecycle phase.
    pub const fn phase(self) -> ShellPhase {
        self.phase
    }

    /// Underlying non-minimized phase (returns `pre_minimize` when minimized).
    pub const fn effective_phase(self) -> ShellPhase {
        match self.phase {
            ShellPhase::Minimized => self.pre_minimize,
            other => other,
        }
    }

    /// Returns whether couch (fullscreen controller-first) mode is active.
    pub const fn is_couch(self) -> bool {
        self.couch
    }

    /// Updates whether couch mode is active.
    pub fn set_couch(&mut self, couch: bool) {
        self.couch = couch;
    }

    /// Returns whether window placement restoration is currently in progress.
    pub const fn is_restoring_placement(self) -> bool {
        self.restoring_placement
    }

    /// Sets whether window placement restoration is currently in progress.
    pub fn set_restoring_placement(&mut self, restoring: bool) {
        self.restoring_placement = restoring;
    }

    /// Returns whether the window is currently minimized.
    pub const fn is_minimized(self) -> bool {
        matches!(self.phase, ShellPhase::Minimized)
    }

    /// True while the split-screen compositor owns the window (including while
    /// minimized or while the overlay is open over the session).
    pub const fn is_session_attached(self) -> bool {
        matches!(
            self.effective_phase(),
            ShellPhase::Session | ShellPhase::Overlay
        )
    }

    /// True when the window holds borderless fullscreen session geometry
    /// (early launch morph, live session, overlay, or deferred post-session glide).
    pub const fn is_fullscreen_morphed(self) -> bool {
        matches!(
            self.effective_phase(),
            ShellPhase::Morphing | ShellPhase::Session | ShellPhase::Overlay
        )
    }

    /// True when the Unified Shell overlay owns pointer/input over the session.
    pub const fn is_overlay_active(self) -> bool {
        matches!(self.effective_phase(), ShellPhase::Overlay)
    }

    /// Current logical focus owner for input routing and cursor decisions.
    pub const fn focus_owner(self) -> FocusOwner {
        match self.phase {
            ShellPhase::Desktop | ShellPhase::Morphing => FocusOwner::LauncherUi,
            ShellPhase::Session => FocusOwner::GamePanes,
            ShellPhase::Overlay => FocusOwner::OverlayUi,
            ShellPhase::Minimized => FocusOwner::None,
        }
    }

    /// True when custom non-client desktop chrome (titlebar drag, resize borders,
    /// `WM_NCCALCSIZE` framing) should be active.
    pub const fn custom_chrome_active(self) -> bool {
        !self.couch && !self.is_fullscreen_morphed()
    }

    /// True when `WM_DPICHANGED` may apply Windows' suggested window rect directly.
    pub const fn allows_dpi_resize(self) -> bool {
        !self.restoring_placement && !self.is_fullscreen_morphed()
    }

    /// True when `WM_CLOSE` should close only the running game session rather than
    /// exiting the PeerParty launcher process.
    pub const fn routes_close_to_session(self) -> bool {
        self.is_session_attached()
    }

    /// True when contained game windows should be hidden due to minimize.
    pub const fn should_hide_game_windows(self) -> bool {
        self.is_minimized() && self.is_session_attached()
    }

    /// Applies `event` according to lifecycle invariants and returns the transition effect.
    pub fn transition(&mut self, event: LifecycleEvent) -> TransitionEffect {
        let prev = self.phase;
        match event {
            LifecycleEvent::BeginLaunchMorph => {
                if self.phase == ShellPhase::Desktop {
                    self.phase = ShellPhase::Morphing;
                    self.pre_minimize = ShellPhase::Morphing;
                } else if self.phase == ShellPhase::Minimized
                    && self.pre_minimize == ShellPhase::Desktop
                {
                    self.pre_minimize = ShellPhase::Morphing;
                }
            }
            LifecycleEvent::AttachSession => {
                if self.phase == ShellPhase::Minimized {
                    self.pre_minimize = ShellPhase::Session;
                } else {
                    self.phase = ShellPhase::Session;
                    self.pre_minimize = ShellPhase::Session;
                }
            }
            LifecycleEvent::SetOverlayActive(active) => match self.phase {
                ShellPhase::Session if active => {
                    self.phase = ShellPhase::Overlay;
                    self.pre_minimize = ShellPhase::Overlay;
                }
                ShellPhase::Overlay if !active => {
                    self.phase = ShellPhase::Session;
                    self.pre_minimize = ShellPhase::Session;
                }
                ShellPhase::Minimized => {
                    if active && self.pre_minimize == ShellPhase::Session {
                        self.pre_minimize = ShellPhase::Overlay;
                    } else if !active && self.pre_minimize == ShellPhase::Overlay {
                        self.pre_minimize = ShellPhase::Session;
                    }
                }
                _ => {}
            },
            LifecycleEvent::DetachSession {
                keep_fullscreen,
                defer_geometry,
            } => {
                let target = if keep_fullscreen || (defer_geometry && !self.couch) {
                    ShellPhase::Morphing
                } else {
                    ShellPhase::Desktop
                };
                if self.phase == ShellPhase::Minimized {
                    self.pre_minimize = target;
                } else {
                    self.phase = target;
                    self.pre_minimize = target;
                }
            }
            LifecycleEvent::FinishGeometryRestore => {
                if self.phase == ShellPhase::Morphing {
                    self.phase = ShellPhase::Desktop;
                    self.pre_minimize = ShellPhase::Desktop;
                } else if self.phase == ShellPhase::Minimized
                    && self.pre_minimize == ShellPhase::Morphing
                {
                    self.pre_minimize = ShellPhase::Desktop;
                }
            }
            LifecycleEvent::Minimize => {
                if self.phase != ShellPhase::Minimized {
                    self.pre_minimize = self.phase;
                    self.phase = ShellPhase::Minimized;
                }
            }
            LifecycleEvent::RestoreFromMinimize => {
                if self.phase == ShellPhase::Minimized {
                    self.phase = self.pre_minimize;
                }
            }
        }
        TransitionEffect {
            prev,
            next: self.phase,
            changed: prev != self.phase,
            focus_owner: self.focus_owner(),
        }
    }

    pub(crate) const fn pack(self) -> u32 {
        (self.phase.as_u8() as u32)
            | ((self.pre_minimize.as_u8() as u32) << 4)
            | ((self.couch as u32) << 8)
            | ((self.restoring_placement as u32) << 9)
    }

    pub(crate) const fn unpack(raw: u32) -> Self {
        let phase = ShellPhase::from_u8((raw & 0x0F) as u8);
        let pre = ShellPhase::from_u8(((raw >> 4) & 0x0F) as u8);
        let pre_minimize = match pre {
            ShellPhase::Minimized => ShellPhase::Desktop,
            other => other,
        };
        Self {
            phase,
            pre_minimize,
            couch: (raw & (1 << 8)) != 0,
            restoring_placement: (raw & (1 << 9)) != 0,
        }
    }
}

/// Lock-free, re-entrancy-safe atomic wrapper around `ShellLifecycle` for
/// cross-thread and Win32 `wnd_proc` use.
pub struct AtomicShellLifecycle(AtomicU32);

impl Default for AtomicShellLifecycle {
    fn default() -> Self {
        Self::new(false)
    }
}

impl AtomicShellLifecycle {
    /// Creates an atomic lifecycle starting in [`ShellPhase::Desktop`].
    pub const fn new(couch: bool) -> Self {
        Self(AtomicU32::new(ShellLifecycle::new(couch).pack()))
    }

    /// Creates an atomic lifecycle starting in [`ShellPhase::Session`].
    pub const fn new_session() -> Self {
        Self(AtomicU32::new(ShellLifecycle::new_session().pack()))
    }

    /// Returns a consistent snapshot of the current lifecycle state.
    pub fn snapshot(&self) -> ShellLifecycle {
        ShellLifecycle::unpack(self.0.load(Ordering::Acquire))
    }

    /// Atomically applies `event` and returns the resulting [`TransitionEffect`].
    pub fn transition(&self, event: LifecycleEvent) -> TransitionEffect {
        let mut effect = TransitionEffect {
            prev: ShellPhase::Desktop,
            next: ShellPhase::Desktop,
            changed: false,
            focus_owner: FocusOwner::LauncherUi,
        };
        let _ = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |raw| {
                let mut st = ShellLifecycle::unpack(raw);
                effect = st.transition(event);
                Some(st.pack())
            });
        effect
    }

    /// Atomically updates the couch-mode flag.
    pub fn set_couch(&self, couch: bool) {
        let _ = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |raw| {
                let mut st = ShellLifecycle::unpack(raw);
                st.set_couch(couch);
                Some(st.pack())
            });
    }

    /// Atomically updates the placement-restore suppression flag.
    pub fn set_restoring_placement(&self, restoring: bool) {
        let _ = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |raw| {
                let mut st = ShellLifecycle::unpack(raw);
                st.set_restoring_placement(restoring);
                Some(st.pack())
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_desktop_to_session_overlay_and_deferred_restore_cycle() {
        let mut lc = ShellLifecycle::new(false);
        assert_eq!(lc.phase(), ShellPhase::Desktop);
        assert_eq!(lc.focus_owner(), FocusOwner::LauncherUi);
        assert!(lc.custom_chrome_active());
        assert!(lc.allows_dpi_resize());
        assert!(!lc.is_session_attached());
        assert!(!lc.is_fullscreen_morphed());
        assert!(!lc.routes_close_to_session());

        // Early fullscreen morph on split-screen launch.
        let e1 = lc.transition(LifecycleEvent::BeginLaunchMorph);
        assert!(e1.changed);
        assert_eq!(e1.prev, ShellPhase::Desktop);
        assert_eq!(e1.next, ShellPhase::Morphing);
        assert_eq!(e1.focus_owner, FocusOwner::LauncherUi);
        assert!(!lc.custom_chrome_active());
        assert!(!lc.allows_dpi_resize());
        assert!(lc.is_fullscreen_morphed());
        assert!(!lc.is_session_attached());

        // Compositor attaches.
        let e2 = lc.transition(LifecycleEvent::AttachSession);
        assert!(e2.changed);
        assert_eq!(e2.next, ShellPhase::Session);
        assert_eq!(e2.focus_owner, FocusOwner::GamePanes);
        assert!(lc.is_session_attached());
        assert!(lc.routes_close_to_session());

        // Overlay opens over live session.
        let e3 = lc.transition(LifecycleEvent::SetOverlayActive(true));
        assert!(e3.changed);
        assert_eq!(e3.next, ShellPhase::Overlay);
        assert_eq!(e3.focus_owner, FocusOwner::OverlayUi);
        assert!(lc.is_overlay_active());
        assert!(lc.is_session_attached());

        // Overlay closes back to live session.
        let e4 = lc.transition(LifecycleEvent::SetOverlayActive(false));
        assert!(e4.changed);
        assert_eq!(e4.next, ShellPhase::Session);
        assert_eq!(e4.focus_owner, FocusOwner::GamePanes);
        assert!(!lc.is_overlay_active());

        // Session ends with deferred geometry glide.
        let e5 = lc.transition(LifecycleEvent::DetachSession {
            keep_fullscreen: false,
            defer_geometry: true,
        });
        assert!(e5.changed);
        assert_eq!(e5.next, ShellPhase::Morphing);
        assert_eq!(e5.focus_owner, FocusOwner::LauncherUi);
        assert!(!lc.is_session_attached());
        assert!(lc.is_fullscreen_morphed());

        // Geometry glide completes and restores desktop chrome.
        let e6 = lc.transition(LifecycleEvent::FinishGeometryRestore);
        assert!(e6.changed);
        assert_eq!(e6.next, ShellPhase::Desktop);
        assert!(lc.custom_chrome_active());
        assert!(lc.allows_dpi_resize());
        assert!(!lc.is_fullscreen_morphed());
    }

    #[test]
    fn minimize_preserves_and_restores_underlying_phase_and_accepts_background_updates() {
        let mut lc = ShellLifecycle::new(false);
        lc.transition(LifecycleEvent::AttachSession);
        lc.transition(LifecycleEvent::SetOverlayActive(true));
        assert_eq!(lc.phase(), ShellPhase::Overlay);

        let m = lc.transition(LifecycleEvent::Minimize);
        assert!(m.changed);
        assert_eq!(m.next, ShellPhase::Minimized);
        assert_eq!(m.focus_owner, FocusOwner::None);
        assert!(lc.is_minimized());
        assert!(lc.is_session_attached());
        assert!(lc.should_hide_game_windows());
        assert!(lc.is_overlay_active());

        // Overlay closes while minimized: pre_minimize updates cleanly to Session.
        let o = lc.transition(LifecycleEvent::SetOverlayActive(false));
        assert!(!o.changed);
        assert_eq!(lc.phase(), ShellPhase::Minimized);
        assert!(!lc.is_overlay_active());

        // Un-minimizing restores to Session (not stale Overlay).
        let r = lc.transition(LifecycleEvent::RestoreFromMinimize);
        assert!(r.changed);
        assert_eq!(r.next, ShellPhase::Session);
        assert_eq!(r.focus_owner, FocusOwner::GamePanes);
        assert!(!lc.should_hide_game_windows());

        // Detaching while minimized clears session ownership cleanly.
        lc.transition(LifecycleEvent::Minimize);
        lc.transition(LifecycleEvent::DetachSession {
            keep_fullscreen: false,
            defer_geometry: false,
        });
        assert!(!lc.is_session_attached());
        assert!(!lc.should_hide_game_windows());
        let r2 = lc.transition(LifecycleEvent::RestoreFromMinimize);
        assert_eq!(r2.next, ShellPhase::Desktop);
    }

    #[test]
    fn couch_mode_never_enables_custom_chrome_and_detaches_straight_to_desktop() {
        let mut lc = ShellLifecycle::new(true);
        assert!(!lc.custom_chrome_active());
        lc.transition(LifecycleEvent::AttachSession);
        assert_eq!(lc.phase(), ShellPhase::Session);

        // Even with defer_geometry=true, couch mode returns directly to Desktop
        // (unless keep_fullscreen=true for a split->split switch).
        lc.transition(LifecycleEvent::DetachSession {
            keep_fullscreen: false,
            defer_geometry: true,
        });
        assert_eq!(lc.phase(), ShellPhase::Desktop);
        assert!(!lc.custom_chrome_active());

        lc.transition(LifecycleEvent::AttachSession);
        lc.transition(LifecycleEvent::DetachSession {
            keep_fullscreen: true,
            defer_geometry: true,
        });
        assert_eq!(lc.phase(), ShellPhase::Morphing);
    }

    #[test]
    fn overlay_event_is_ignored_outside_session_and_atomic_roundtrips() {
        let atomic = AtomicShellLifecycle::new(false);
        let ignored = atomic.transition(LifecycleEvent::SetOverlayActive(true));
        assert!(!ignored.changed);
        assert_eq!(atomic.snapshot().phase(), ShellPhase::Desktop);

        atomic.set_restoring_placement(true);
        assert!(!atomic.snapshot().allows_dpi_resize());
        atomic.set_restoring_placement(false);
        assert!(atomic.snapshot().allows_dpi_resize());

        atomic.transition(LifecycleEvent::AttachSession);
        atomic.transition(LifecycleEvent::SetOverlayActive(true));
        let snap = atomic.snapshot();
        assert_eq!(snap.phase(), ShellPhase::Overlay);
        assert_eq!(snap.focus_owner(), FocusOwner::OverlayUi);
        assert_eq!(ShellLifecycle::unpack(snap.pack()), snap);
    }
}
