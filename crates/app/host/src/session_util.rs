use super::*;

/// Whether to draw the overlay inside the game's frames rather than in a window over
/// them: always where no window shows over a game (`over_games` false: Gamescope) or the
/// hook would rather (`prefer_ingame`: Gamescope, `PEERPARTY_DRAW=ingame`); else as the
/// player set it (`draw`), automatically when the hook already draws there or the game
/// is in exclusive fullscreen, where a window over it can't show. (Whether the hook can
/// draw there isn't known until it has: `UNSEEN_FOR` in instance.rs.)
pub(super) fn draws_inside(
    over_games: bool,
    prefer_ingame: bool,
    draw: &str,
    hook_draws: bool,
    exclusive: impl FnOnce() -> bool,
) -> bool {
    if !over_games || prefer_ingame {
        return true;
    }
    match draw {
        "window" => false,
        "ingame" => true,
        _ => hook_draws || exclusive(),
    }
}

/// A readable name for the game: its folder's, unless that's a generic one.
pub(super) fn game_title(exe: &Path, stem: &str) -> String {
    const GENERIC: &[&[u8]] = &[
        b"bin",
        b"binaries",
        b"win64",
        b"x64",
        b"game",
        b"content",
        b"wingdk",
        b"shipping",
    ];
    for dir in exe.ancestors().skip(1).take(4) {
        let Some(name) = dir.file_name() else {
            continue;
        };
        let bytes = name.as_encoded_bytes();
        if !bytes.is_empty()
            && !GENERIC.iter().any(|g| bytes.eq_ignore_ascii_case(g))
            && !bytes.ends_with(b":")
        {
            return name.to_string_lossy().into_owned();
        }
    }
    stem.to_string()
}

/// `peerparty --pads`: every controller PeerParty reads for the overlay, and its buttons
/// as they change, for `seconds` (to see why a button doesn't open the overlay).
pub fn print_pads(seconds: u64) {
    let mut pads = pad::Pads::new();
    pads.poll();
    std::thread::sleep(Duration::from_millis(600));
    let start = Instant::now();
    let mut last: Vec<(String, u32)> = Vec::new();
    println!("Controllers peerparty reads for the overlay (press buttons; {seconds} s):");
    while start.elapsed() < Duration::from_secs(seconds) {
        pads.poll();
        let now = pads.describe();
        for (name, b) in &now {
            if !last.iter().any(|(n, _)| n == name) {
                println!("  found  {name}");
            }
            if last.iter().find(|(n, _)| n == name).map(|(_, x)| *x) != Some(*b) && *b != 0 {
                println!(
                    "  {:>5.1}s {name}: {}",
                    start.elapsed().as_secs_f32(),
                    pad::names(*b)
                );
            }
        }
        for (name, _) in &last {
            if !now.iter().any(|(n, _)| n == name) {
                println!("  gone   {name}");
            }
        }
        last = now;
        std::thread::sleep(Duration::from_millis(30));
    }
    if last.is_empty() {
        println!("  none: no controller peerparty can read (hidden by HidHide, or none connected)");
    }
}

pub(super) fn down(vk: i32) -> bool {
    desktop::key_down(vk)
}

/// Ctrl+Alt for the session's keys, by `down` (each side's key: VK_LCONTROL ... VK_RMENU):
/// left Alt with either Ctrl, or right Alt with right Ctrl. AltGr is right Alt with a
/// left Ctrl Windows adds itself, and types characters on many keyboards (AltGr+Z is a
/// letter on a Polish one): it isn't the chord.
pub(crate) fn ctrl_alt(down: impl Fn(i32) -> bool) -> bool {
    let (lctrl, rctrl, lalt, ralt) = (down(0xA2), down(0xA3), down(0xA4), down(0xA5));
    (lalt && (lctrl || rctrl)) || (ralt && rctrl)
}

/// Default controller menu chord in SteamOS / couch mode when no custom chord is
/// configured (`View + Menu` / `Back + Start`), since Gamescope intercepts the Guide button.
pub const COUCH_DEFAULT_CHORD: u32 = pad::BACK | pad::START;
/// Snappier chord hold duration in SteamOS / couch mode: fires cleanly before Steam Deck
/// Desktop Mode's ~1 s Hold-Menu Action Set toggle intercepts Menu.
pub(crate) const COUCH_CHORD_HOLD: Duration = Duration::from_millis(250);

pub use peerparty_rt::shell_state::is_couch_session;

/// Effective controller menu chord: honors an explicit recorded chord first, otherwise
/// enables `COUCH_DEFAULT_CHORD` (`View + Menu`) in SteamOS / couch mode so controllers
/// always have a working way to open the Unified Shell even when Gamescope intercepts Guide.
pub(crate) fn effective_chord(prefs: &Prefs, couch: bool) -> u32 {
    if prefs.hotkeys.chord.count_ones() >= 2 {
        prefs.hotkeys.chord
    } else if couch {
        COUCH_DEFAULT_CHORD
    } else {
        0
    }
}

/// Whether `run_session` should immediately open `ShellUi` in launching mode.
/// On Windows this follows `UNIFIED_SHELL_MODE`; on Unix/SteamOS it opens automatically
/// whenever overlays and the Vulkan split-screen compositor are active.
pub(crate) fn should_open_launching_shell(
    unified_mode: bool,
    is_unix: bool,
    overlay: bool,
    has_compositor: bool,
) -> bool {
    unified_mode || (is_unix && overlay && has_compositor)
}

/// Whether an overlay open trigger on `target_mon` should open the full Unified Shell
/// (`ShellUi`) directly instead of a per-pane Compact Overlay.
/// Single-pane Monitor 0, global KBM hotkeys on Monitor 0, and SteamOS / couch sessions on
/// any monitor open `ShellUi` directly on `target_mon` so handheld/TV players always get
/// the full console UI on the invoking player's screen.
pub(crate) fn should_open_full_shell_on_trigger(
    shell_visible: bool,
    target_mon: usize,
    panes_on_mon: usize,
    from_global_kbm: bool,
    couch: bool,
) -> bool {
    !shell_visible && (couch || (target_mon == 0 && (panes_on_mon <= 1 || from_global_kbm)))
}

/// Which monitor (if any) should host the full Unified Shell (`ShellUi`) for an overlay
/// open trigger on `target_mon`. Returns `Some(target_mon)` (rather than hardcoded
/// Monitor 0) when triggered so secondary-monitor players open the shell on their own display.
pub(crate) fn full_shell_monitor_on_trigger(
    shell_visible: bool,
    target_mon: usize,
    panes_on_mon: usize,
    from_global_kbm: bool,
    couch: bool,
) -> Option<usize> {
    should_open_full_shell_on_trigger(
        shell_visible,
        target_mon,
        panes_on_mon,
        from_global_kbm,
        couch,
    )
    .then_some(target_mon)
}

/// Whether Home / Guide opens the overlay.
pub(crate) fn guide_opens(prefs: &Prefs) -> bool {
    prefs.hotkeys.guide
}

/// The Internet page's firewall row for a check's result.
pub(super) fn firewall_row(v: &firewall::Verdict) -> Option<ui::Firewall> {
    use peerparty_rt::t;
    let (title, detail) = if v.block_all {
        (
            t!("overlay.fw_all").to_string(),
            t!("overlay.fw_all_detail").to_string(),
        )
    } else if v.blocked() {
        let title = if v.blocks.iter().all(|r| r.policy) {
            t!("overlay.fw_blocks_policy", exe = v.exe)
        } else {
            t!("overlay.fw_blocks", exe = v.exe)
        };
        (title, t!("overlay.fw_blocks_detail").to_string())
    } else if !v.allowed {
        (
            t!("overlay.fw_not_allowed", exe = v.exe),
            t!("overlay.fw_not_allowed_detail").to_string(),
        )
    } else {
        return None;
    };
    let detail = if v.public {
        t!("overlay.fw_public", detail = detail)
    } else {
        detail
    };
    Some(ui::Firewall { title, detail })
}

/// Whether the game can have its controllers back after the overlay closed with buttons
/// down at `since`: the buttons are up (the d-pad and stick don't count), or it's been
/// long enough.
pub(super) fn pads_let_go(pad: u32, since: Instant, now: Instant) -> bool {
    pad & PAD_BUTTONS == 0 || now.duration_since(since) >= PADS_HELD_MAX
}

#[cfg(test)]
mod tests {
    use super::game_title;
    use std::path::Path;

    fn title(path: &str, stem: &str) -> String {
        game_title(Path::new(path), stem)
    }

    #[test]
    fn game_title_skips_mixed_case_generic_folders() {
        let p1 = "MyCoolGame/Binaries/Win64/Shipping/Game.exe";
        assert_eq!(title(p1, "Game"), "MyCoolGame");
        let p2 = "OtherGame/CONTENT/WinGDK/x64/app.exe";
        assert_eq!(title(p2, "app"), "OtherGame");
        // All 4 walked ancestors are generic -> falls back to stem.
        let p3 = "RealName/Game/Bin/Binaries/Shipping/app.exe";
        assert_eq!(title(p3, "app"), "app");
    }

    #[test]
    fn game_title_skips_drive_roots() {
        assert_eq!(title("C:/Bin/game.exe", "game"), "game");
        assert_eq!(title("C:/MyGame/Bin/game.exe", "game"), "MyGame");
        assert_eq!(title("Games/C:/bin/app.exe", "app"), "Games");
    }

    #[test]
    fn game_title_handles_empty_filenames() {
        assert_eq!(title("", "fallback"), "fallback");
        assert_eq!(title("game.exe", "game"), "game");
    }

    #[test]
    fn game_title_returns_normal_folder_name() {
        assert_eq!(title("CoolGame/game.exe", "game"), "CoolGame");
        assert_eq!(
            title("Studio/Awesome Title/app.exe", "app"),
            "Awesome Title"
        );
    }

    #[test]
    fn game_title_preserves_non_ascii_folders() {
        assert_eq!(title("Café/Bin/game.exe", "game"), "Café");
        assert_eq!(title("日本語/Win64/app.exe", "app"), "日本語");
    }
}
