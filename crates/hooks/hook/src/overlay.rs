//! The game's side of PeerParty's overlay. The overlay itself (pages, controllers,
//! drawing) lives in the peerparty.exe that started the game (`crates/app/host/src/`); this
//! is what the game process does for it:
//!
//! - SDK calls that would open Steam's, Epic's or GOG's overlay (an invite dialog, the
//!   friends list) ask the launcher for the matching page (`steam_dialog`,
//!   `invite_dialog`, `page`). Without a launcher they return false and the caller does
//!   what it did before.
//! - While the overlay shows, the game hears its SDK's overlay event
//!   (each `OverlayListener`: `GameOverlayActivated_t`, EOS's display settings, Galaxy's
//!   overlay listener) and controllers stop reaching it
//!   (padblock.rs). The launcher holds keyboard and mouse itself; the hook adds the raw-input
//!   mouse reports, which its mouse hook leaves (relative motion), and the raw-input key presses,
//!   behind a keyboard hook Windows may drop (`input::keep_raw`).
//! - When it closes with a controller button still down (the Start or B that closed
//!   it), controllers stay held back until the launcher reads that button up (`pads_held`):
//!   let go at once, the game would read the button as a fresh press and open its pause
//!   menu or back out of a menu.
//! - When it opens with a controller button down (the game's own invite button, pressed
//!   to ask for it), a controller the game reads directly (HID) goes on reporting as it
//!   is until the launcher reads that button up (`pads_held` again), and is held at a
//!   report from then on (`hid_reports_fresh`): held at one with the button down, the
//!   game would read it held for as long as the overlay shows, and press the button it's
//!   on over and over.
//! - `frame_ready`: the launcher's shared frame for drawing inside the game (present.rs).

use peerparty_core::sync::traced;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{Lobby, PeerId};

use crate::log;

pub use crate::service_types::OverlayListener;

pub(crate) struct OverlayIpcHooks {
    pub send: fn(peerparty_protocol::ipc::HookMsg),
    pub open: fn(&str, Option<PeerId>) -> bool,
    pub connected: fn() -> bool,
}

static IPC_HOOKS: std::sync::OnceLock<OverlayIpcHooks> = std::sync::OnceLock::new();

/// Registers IPC callbacks once from `hub::init_tables`.
pub(crate) fn register_ipc_hooks(hooks: OverlayIpcHooks) {
    if IPC_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: overlay::register_ipc_hooks called more than once; ignoring duplicate"
        );
    }
}

static LISTENERS: std::sync::OnceLock<&'static [&'static OverlayListener]> =
    std::sync::OnceLock::new();

/// Registers the static overlay listener table once from `hub::init_tables`.
pub(crate) fn register_listeners(listeners: &'static [&'static OverlayListener]) {
    if LISTENERS.set(listeners).is_err() {
        crate::log!(
            "warning: overlay::register_listeners called more than once; ignoring duplicate"
        );
    }
}

fn listeners() -> &'static [&'static OverlayListener] {
    LISTENERS.get().copied().unwrap_or(&[])
}

/// Consolidated runtime state for the game-side overlay bridge.
///
/// Lock discipline: `hold`, `fresh`, and `dialog` are independent leaf mutexes
/// (`overlay.hold`, `overlay.fresh`, `overlay.dialog`); never hold more than one at a
/// time, and never call into input hooks or overlay listeners while holding any of them.
struct OverlayState {
    visible: AtomicBool,
    /// Set while controllers are held back after the overlay closed (`hold` says how long).
    held: AtomicBool,
    hold: traced::Mutex<Hold>,
    /// Set while the overlay is open and the buttons down when it opened aren't up yet
    /// (`hid_reports_fresh`), and a moment after they are.
    fresh: traced::Mutex<Hold>,
    /// What the game's invite dialog asked to invite to: used by the overlay's invite
    /// buttons until the overlay closes.
    dialog: traced::Mutex<Option<(String, Option<Lobby>)>>,
}

impl OverlayState {
    const fn new() -> Self {
        Self {
            visible: AtomicBool::new(false),
            held: AtomicBool::new(false),
            hold: traced::Mutex::new("overlay.hold", Hold { until: None }),
            fresh: traced::Mutex::new("overlay.fresh", Hold { until: None }),
            dialog: traced::Mutex::new("overlay.dialog", None),
        }
    }
}

static STATE: OverlayState = OverlayState::new();
/// The launcher says when the buttons are up (within a second); this is in case it
/// never does.
const PADS_HELD_FOR: Duration = Duration::from_secs(2);

/// Controllers held back from the game after the overlay closed with buttons down.
struct Hold {
    until: Option<Instant>,
}

impl Hold {
    fn start(&mut self, now: Instant) {
        self.until = Some(now + PADS_HELD_FOR);
    }

    /// Ends `d` from `now`, if it's on and would last longer.
    fn shorten(&mut self, now: Instant, d: Duration) {
        if let Some(u) = self.until.as_mut() {
            *u = (*u).min(now + d);
        }
    }

    fn on(&self, now: Instant) -> bool {
        self.until.is_some_and(|u| now < u)
    }

    /// True if a hold ended (timed out or not): padblock's state for that opening goes.
    fn end(&mut self) -> bool {
        self.until.take().is_some()
    }
}

/// How long reports are still taken once the launcher read the buttons up: its reading
/// and the game's are a few milliseconds apart.
const FRESH_AFTER_UP: Duration = Duration::from_millis(60);

/// Whether a controller the game reads directly reports as it is while the overlay
/// shows (the buttons that opened it aren't up yet), its held report taken afresh.
pub fn hid_reports_fresh() -> bool {
    crate::sys::lock(&STATE.fresh).on(Instant::now())
}

pub fn visible() -> bool {
    STATE.visible.load(Ordering::Acquire)
}

/// Whether controllers are held back from the game: while the overlay shows, and after
/// it closed with buttons down until they're up (padblock's detours ask this).
pub fn pads_held_back() -> bool {
    if visible() {
        return true;
    }
    if !STATE.held.load(Ordering::Acquire) {
        return false;
    }
    if crate::sys::lock(&STATE.hold).on(Instant::now()) {
        return true;
    }
    // The launcher never said the buttons were up (PADS_HELD_FOR): the hold ends here,
    // and what the input layers held for it goes, as when it says so. Off the game's
    // input call, which is where this is asked.
    if end_hold() {
        log!(
            "overlay: controllers reach the game again: the launcher didn't say the buttons were up within {} s",
            PADS_HELD_FOR.as_secs()
        );
        // Not in tests: it would reset the input counters other tests read, out of turn.
        #[cfg(not(test))]
        if let Err(err) = std::thread::Builder::new()
            .name("peerparty-hold".into())
            .spawn(crate::input::hidden)
        {
            crate::log!("overlay: failed to spawn peerparty-hold thread: {err}");
        }
    }
    false
}

/// Tests that make the overlay "show" take turns (the switch is one per process), as do
/// tests over the input seat and the DirectInput pad bindings, also one per process.
#[cfg(test)]
pub fn test_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: peerparty_core::sync::Mutex<()> = peerparty_core::sync::Mutex::new(());
    crate::sys::lock(&TURN)
}

/// Tests: the overlay "shows" without anything else happening.
#[cfg(test)]
pub fn set_visible_for_test(on: bool) {
    crate::register_host_services();
    STATE.visible.store(on, Ordering::Release);
}

/// The launcher showed or hid the overlay.
pub fn set_visible(on: bool) {
    set_visible_holding(on, false);
}

/// `pads_held`: it closed with controller buttons down, so controllers stay held back
/// until `pads_released` (or PADS_HELD_FOR); or it opened with them down, so a
/// controller the game reads directly is held at a report taken once they're up.
pub fn set_visible_holding(on: bool, pads_held: bool) {
    let (was_visible, ended_hold_on_open, still_held_on_close) = {
        let mut hold = crate::sys::lock(&STATE.hold);
        let was_visible = STATE.visible.load(Ordering::Acquire);
        // Held before visible goes false, so no read in between gets through.
        if !on && pads_held && was_visible {
            hold.start(Instant::now());
            STATE.held.store(true, Ordering::Release);
        }
        STATE.visible.store(on, Ordering::Release);
        let ended_hold_on_open = if on && !was_visible {
            let ended = hold.end();
            STATE.held.store(false, Ordering::Release);
            ended
        } else {
            false
        };
        let still_held_on_close = STATE.held.load(Ordering::Acquire);
        (was_visible, ended_hold_on_open, still_held_on_close)
    };
    if on && pads_held && !was_visible {
        crate::sys::lock(&STATE.fresh).start(Instant::now());
    }
    if !on {
        crate::sys::lock(&STATE.fresh).end();
    }
    if was_visible == on {
        return;
    }
    let note = match (on, pads_held) {
        (true, true) => ", the game's controllers held once the buttons down now are up",
        (false, true) => ", controllers held back until their buttons are up",
        _ => "",
    };
    log!("overlay {}{note}", if on { "shown" } else { "hidden" });
    if on {
        // A hold from the last close that timed out: its state goes before this opening.
        if ended_hold_on_open {
            crate::input::hidden();
        }
        crate::input::install();
    } else {
        *crate::sys::lock(&STATE.dialog) = None;
        if !still_held_on_close {
            crate::input::hidden();
        }
    }
    for l in listeners() {
        (l.on_overlay_visible)(on);
    }
}

/// The launcher read the buttons that were down when the overlay closed up again (or
/// stopped waiting for them, or went away): controllers reach the game again. While
/// it's open, the ones down when it opened are up: the game's held reports are taken
/// from now.
pub fn pads_released() {
    if visible() {
        crate::sys::lock(&STATE.fresh).shorten(Instant::now(), FRESH_AFTER_UP);
        return;
    }
    if end_hold() && !visible() {
        log!("overlay: controller buttons up, controllers reach the game again");
        crate::input::hidden();
    }
}

fn end_hold() -> bool {
    let mut hold = crate::sys::lock(&STATE.hold);
    let ended = hold.end();
    STATE.held.store(false, Ordering::Release);
    ended
}

/// Asks the launcher to close the overlay (a game's "hide the friends list").
pub fn close() {
    if let Some(h) = IPC_HOOKS.get() {
        (h.send)(peerparty_protocol::ipc::HookMsg::Close);
    }
}

/// Asks for an overlay page. False when there's no overlay to show it.
pub fn page(page: &str, peer: Option<PeerId>) -> bool {
    IPC_HOOKS.get().is_some_and(|h| (h.open)(page, peer))
}

/// The game's own invite dialog: the overlay's invite page, inviting to `connect`
/// and/or `lobby`.
pub fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
    if !IPC_HOOKS.get().is_some_and(|h| (h.connected)()) {
        return false;
    }
    *crate::sys::lock(&STATE.dialog) = Some((connect.to_string(), lobby));
    page("invite", None)
}

/// What the game's invite dialog asked to invite to, while the overlay is open.
pub fn dialog_target() -> Option<(String, Option<Lobby>)> {
    if !visible() {
        return None;
    }
    crate::sys::lock(&STATE.dialog).clone()
}

/// Steam's `ActivateGameOverlay` / `ActivateGameOverlayToUser` dialog names, to pages.
pub fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
    page(steam_page(dialog, peer.is_some()), peer)
}

/// The overlay page for Steam dialog `dialog`, about a LAN player or not. A game's "Add
/// friend" button (`friendadd`, and the other friend-request dialogs with no one named)
/// gets the players page with a word that there's nothing to add: everyone playing
/// through PeerParty is a friend already.
fn steam_page(dialog: &str, peer: bool) -> &'static str {
    let d = dialog.to_ascii_lowercase();
    match (d.as_str(), peer) {
        (_, true) => "profile",
        ("friends" | "players" | "community" | "chat" | "officialgamegroup", false) => "friends",
        ("friendadd" | "friendrequestaccept" | "friendrequestignore" | "friendremove", false) => {
            "friendadd"
        }
        ("lobbyinvite", false) => "invite",
        ("settings", false) => "settings",
        _ => "home",
    }
}

/// The launcher's frame for drawing inside the game is ready (`video`).
pub fn frame_ready(name: &str) {
    crate::video::attach(name);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steam's dialog names reach the page that does what the game's button meant: its
    /// friends and invite buttons the players page, its "Add friend" button the players
    /// page saying everyone there is a friend already, a LAN player's dialog their page.
    #[test]
    fn steam_dialogs_open_the_page_their_button_meant() {
        assert_eq!(steam_page("friends", false), "friends");
        assert_eq!(steam_page("Players", false), "friends");
        assert_eq!(steam_page("friendadd", false), "friendadd");
        assert_eq!(steam_page("FriendRequestAccept", false), "friendadd");
        assert_eq!(steam_page("friendadd", true), "profile");
        assert_eq!(steam_page("lobbyinvite", false), "invite");
        assert_eq!(steam_page("achievements", false), "home");
    }

    /// A hold the launcher never ends (it didn't see the buttons go up) ends by itself:
    /// controllers reach the game again, and the hold is gone (not ended again at the
    /// next opening).
    #[test]
    fn a_hold_that_times_out_lets_the_controllers_go() {
        let _turn = test_turn();
        set_visible_for_test(false);
        crate::sys::lock(&STATE.hold).until = Some(Instant::now() - Duration::from_millis(1));
        STATE.held.store(true, Ordering::Relaxed);
        assert!(!pads_held_back());
        assert!(
            !STATE.held.load(Ordering::Relaxed) && crate::sys::lock(&STATE.hold).until.is_none()
        );
        // One still on holds them.
        crate::sys::lock(&STATE.hold).start(Instant::now());
        STATE.held.store(true, Ordering::Relaxed);
        assert!(pads_held_back());
        end_hold();
    }

    /// A hold lasts until it's ended or PADS_HELD_FOR passes, and ending it says once
    /// that there was one (so padblock's state for that opening goes once).
    #[test]
    fn a_hold_ends_when_released_or_after_a_while() {
        let now = Instant::now();
        let mut h = Hold { until: None };
        assert!(!h.on(now));
        assert!(!h.end(), "nothing to end");
        h.start(now);
        assert!(h.on(now) && h.on(now + Duration::from_millis(1900)));
        assert!(
            !h.on(now + PADS_HELD_FOR),
            "not held for ever if the launcher never says"
        );
        assert!(h.end());
        assert!(!h.on(now) && !h.end());
        // Timed out, it still ends once.
        h.start(now);
        assert!(!h.on(now + Duration::from_secs(3)));
        assert!(h.end() && !h.end());
        // Shortened: over soon after, never made longer, nothing when off.
        h.start(now);
        h.shorten(now, FRESH_AFTER_UP);
        assert!(h.on(now) && !h.on(now + FRESH_AFTER_UP));
        h.shorten(now, PADS_HELD_FOR * 2);
        assert!(!h.on(now + FRESH_AFTER_UP));
        assert!(h.end());
        h.shorten(now, FRESH_AFTER_UP);
        assert!(!h.on(now));
    }
}
