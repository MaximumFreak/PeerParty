//! Standalone helper functions shared across `peerparty_host` session modules.

use std::time::{Duration, Instant};

use peerparty_ui_kit::shared::{EdgeLatch, KeyEdges};

use peerparty_input::pad;

pub(crate) fn is_gamebar_exe(name: &str) -> bool {
    name.eq_ignore_ascii_case("gamebar.exe")
        || name.eq_ignore_ascii_case("xboxgamebarwidgets.exe")
        || name.eq_ignore_ascii_case("gamebarftserver.exe")
}

/// Whether `pid` belongs to Xbox Game Bar (which can momentarily take focus or overlay
/// the screen when the Xbox Guide button is pressed).
pub(crate) fn is_gamebar_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Some(exe) = peerparty_rt::os::process_exe(pid) else {
        return false;
    };
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    is_gamebar_exe(name)
}

pub(crate) fn fg_process_label(pid: u32, none: bool) -> String {
    if none || pid == 0 {
        return "no foreground window".into();
    }
    if pid == std::process::id() {
        return "PeerParty".into();
    }
    peerparty_rt::os::process_exe(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| format!("pid {pid}"))
}

/// Rising-edge poll for `Esc` and the active overlay hotkeys (e.g. Shift+Tab) while the
/// overlay is open, returning `(back, close)` and updating `esc_down` / `close_keys_down`.
/// Mirrors Layout Studio's Esc poll so dismissing works even when another low-level
/// keyboard hook ahead of ours handles or remaps keys, or when Shift stayed held from
/// opening the overlay.
pub(crate) fn poll_dismiss_keys(
    hotkeys: [(bool, u32); 4],
    shift: bool,
    alt: bool,
    esc_now: bool,
    keys_now: [bool; 4],
    esc_prev: &mut EdgeLatch,
    keys_prev: &mut KeyEdges<4>,
) -> (bool, bool) {
    let back = esc_prev.update(esc_now);
    let mut close = false;
    for (k, ((on, _), &now)) in hotkeys.iter().zip(keys_now.iter()).enumerate() {
        let rose = keys_prev.update(k, now);
        if *on && shift && !alt && rose {
            close = true;
        }
    }
    (back, close)
}

/// How long after Home on a controller a copy was given a Home on one no copy was is
/// the same press seen twice (`real_homes`).
const TWIN_HOME: Duration = Duration::from_millis(150);

/// This tick's Home presses, `(seat, name, given to a copy)`: the ones that open an
/// overlay, and the names of the ones that don't. One player's controller can be there
/// twice (a PlayStation pad, and the Xbox pad a remapper makes of it), one press showing
/// on both: a press on a controller no copy was given, with or just after one on a
/// controller a copy was, is that one's (opened on the focused copy, it would open a
/// second overlay on another player's pane).
pub(crate) fn real_homes(
    homes: Vec<(Option<usize>, String, bool)>,
    given_at: &mut Option<Instant>,
    now: Instant,
) -> (Vec<(Option<usize>, String)>, Vec<String>) {
    if homes.iter().any(|(_, _, given)| *given) {
        *given_at = Some(now);
    }
    let twin = given_at.is_some_and(|t| now.duration_since(t) < TWIN_HOME);
    let (mut keep, mut twins) = (Vec::new(), Vec::new());
    for (k, name, given) in homes {
        if !given && twin {
            twins.push(name);
        } else {
            keep.push((k, name));
        }
    }
    (keep, twins)
}

/// A controller's kind as the overlay names it.
pub(crate) fn style_word(s: pad::Style) -> &'static str {
    match s {
        pad::Style::Xbox => "Xbox",
        pad::Style::PlayStation => "PlayStation",
        pad::Style::Nintendo => "Nintendo",
    }
}
