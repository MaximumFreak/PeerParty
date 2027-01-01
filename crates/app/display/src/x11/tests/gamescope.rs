use crate::x11::ffi::XWindowAttributes;
use crate::x11::focus::{parse_proc_ppid, pid_in_session_tree};
use crate::x11::gamescope::{
    DemoteWindowInfo, GAMESCOPE_NON_STEAM_GAME_ID, gamescope_app_steam_game_cardinal,
    gamescope_steam_game_id, gamescope_steam_overlay_state, pane_became_live, parse_host_pid,
    resolve_gamescope_steam_game_id, should_demote_gamescope_window, should_reclaim_stacking,
};

#[test]
fn gamescope_steam_game_id_decodes_steam_and_shortcut_game_ids() {
    // Normal 32-bit Steam AppID wins when non-zero.
    assert_eq!(gamescope_steam_game_id(Some("480"), Some("480")), Some(480));
    assert_eq!(gamescope_steam_game_id(Some(" 730 "), None), Some(730));
    // Non-Steam shortcut: SteamAppId=0, SteamGameId = (shortcut_appid << 32) | 0x0200_0000.
    let shortcut_appid: u32 = 0x8123_4567;
    let game_id = (u64::from(shortcut_appid) << 32) | 0x0200_0000;
    assert_eq!(
        gamescope_steam_game_id(Some("0"), Some(&game_id.to_string())),
        Some(shortcut_appid),
        "Non-Steam shortcut must extract upper 32-bit shortcut appid, not 0x0200_0000"
    );
    // Shortcut with zero upper 32 bits falls back to Gamescope's canonical non-Steam ID (769).
    assert_eq!(
        gamescope_steam_game_id(Some("0"), Some(&0x0200_0000u64.to_string())),
        Some(GAMESCOPE_NON_STEAM_GAME_ID)
    );
    // GameMod (type 1) keeps the 24-bit base AppID.
    let mod_id = (1u64 << 32) | (1u64 << 24) | 480u64;
    assert_eq!(
        gamescope_steam_game_id(None, Some(&mod_id.to_string())),
        Some(480)
    );
    // Unset or zero returns None.
    assert_eq!(gamescope_steam_game_id(None, None), None);
    assert_eq!(gamescope_steam_game_id(Some("0"), Some("0")), None);

    // Under Gamescope, live GAMESCOPE_FOCUSED_APP takes priority over env vars, with
    // fallback to decoded SteamAppId/SteamGameId and finally 769 (non-Steam).
    assert_eq!(
        resolve_gamescope_steam_game_id(Some(0x9000_0001), Some("480"), None, true),
        Some(0x9000_0001)
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(Some(0), Some("480"), None, true),
        Some(480)
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(None, None, None, true),
        Some(GAMESCOPE_NON_STEAM_GAME_ID)
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(Some(0x9000_0001), None, None, false),
        None
    );
    assert_eq!(
        resolve_gamescope_steam_game_id(None, Some("480"), None, false),
        Some(480)
    );

    // Yielding launcher focus stamps STEAM_GAME=0; restoring prefers cached app ID over transient focused_app.
    assert_eq!(
        gamescope_app_steam_game_cardinal(false, 0x9000_0001, Some(0x9000_0001), Some("480"), None),
        0
    );
    assert_eq!(
        gamescope_app_steam_game_cardinal(true, 0x9000_0001, Some(769), Some("480"), None),
        0x9000_0001
    );
    assert_eq!(
        gamescope_app_steam_game_cardinal(true, 0, Some(0x9000_0001), Some("480"), None),
        0x9000_0001
    );
    assert_eq!(
        gamescope_app_steam_game_cardinal(true, 0, None, Some("480"), None),
        480
    );
    assert_eq!(
        gamescope_app_steam_game_cardinal(true, 0, None, None, None),
        GAMESCOPE_NON_STEAM_GAME_ID
    );

    assert_eq!(parse_host_pid(Some("42728")), Some(42728));
    assert_eq!(parse_host_pid(Some("1")), None);
    assert_eq!(parse_host_pid(Some("0")), None);
    assert_eq!(parse_host_pid(Some("bad")), None);
    assert_eq!(parse_host_pid(None), None);
}

#[test]
fn gamescope_steam_overlay_state_detects_steam_menus_and_fails_open() {
    let peer_shortcut = Some(0x9000_0001u32);
    // Normal PeerParty focus (shortcut appid) -> not in Steam overlay.
    assert!(!gamescope_steam_overlay_state(
        peer_shortcut,
        peer_shortcut,
        peer_shortcut,
        false
    ));
    // Steam menu / Quick Access `...` menu over PeerParty: focused_app=769, gfx=PeerParty.
    assert!(gamescope_steam_overlay_state(
        Some(769),
        peer_shortcut,
        peer_shortcut,
        false
    ));
    // Steam Home / Library while PeerParty runs in background: focused_app=769, gfx=769.
    assert!(gamescope_steam_overlay_state(
        Some(769),
        Some(769),
        peer_shortcut,
        false
    ));
    // Solo Steam game (480) launched from PeerParty: focused_app=480 -> not Steam overlay.
    assert!(!gamescope_steam_overlay_state(
        Some(480),
        Some(480),
        peer_shortcut,
        false
    ));
    // Steam menu / QAM over solo Steam game (480): focused_app=769, gfx=480.
    assert!(gamescope_steam_overlay_state(
        Some(769),
        Some(480),
        peer_shortcut,
        false
    ));
    // Missing or zero focused_app fails open.
    assert!(!gamescope_steam_overlay_state(
        None,
        peer_shortcut,
        peer_shortcut,
        false
    ));
    assert!(!gamescope_steam_overlay_state(
        Some(0),
        peer_shortcut,
        peer_shortcut,
        false
    ));
    // Nested Gamescope without SteamGameId (our_app_id=None): PeerParty window itself
    // stays focused; only treat 769 as overlay when underlying gfx is a different app.
    assert!(!gamescope_steam_overlay_state(
        Some(769),
        Some(769),
        None,
        false
    ));
    assert!(!gamescope_steam_overlay_state(
        Some(769),
        Some(480),
        None,
        true
    ));
    assert!(gamescope_steam_overlay_state(
        Some(769),
        Some(480),
        None,
        false
    ));
}

#[test]
fn proc_ppid_and_session_tree_match_direct_and_proton_descendants() {
    // Process name with spaces and parentheses must still parse field 4 (ppid).
    assert_eq!(
        parse_proc_ppid("4200 (Game (x64) Win) S 3100 3100 1000"),
        Some(3100)
    );
    assert_eq!(
        parse_proc_ppid("99 (wine64-preloader) R 1234 99 99"),
        Some(1234)
    );
    assert_eq!(parse_proc_ppid("malformed"), None);

    let parents = |p: u32| match p {
        4200 => Some(3100), // game.exe -> wine64
        3100 => Some(2000), // wine64 -> proton launcher (tracked instance pid)
        2000 => Some(1),
        9000 => Some(8000), // unrelated browser
        8000 => Some(1),
        _ => None,
    };
    assert!(
        pid_in_session_tree(2000, &[2000, 2001], parents),
        "direct instance PID matches"
    );
    assert!(
        pid_in_session_tree(4200, &[2000, 2001], parents),
        "Proton/Wine descendant matches"
    );
    assert!(
        !pid_in_session_tree(9000, &[2000, 2001], parents),
        "unrelated process rejected"
    );
    assert!(!pid_in_session_tree(0, &[2000], parents));
    assert!(!pid_in_session_tree(4200, &[], parents));
}

#[test]
fn reclaim_stacking_and_newly_live_pane_rules() {
    assert!(
        should_reclaim_stacking(true, false, false),
        "Gamescope always reclaims X11 stacking above child game windows"
    );
    assert!(
        should_reclaim_stacking(false, true, false),
        "Desktop Mode reclaims stacking when ShellUi/overlay is open"
    );
    assert!(
        should_reclaim_stacking(false, false, true),
        "Desktop Mode reclaims stacking while PeerParty is focused"
    );
    assert!(
        !should_reclaim_stacking(false, false, false),
        "Desktop Mode does not fight Alt-Tab to unrelated apps"
    );

    assert!(!pane_became_live(&[], &[]));
    assert!(!pane_became_live(&[false, false], &[false, false]));
    assert!(pane_became_live(&[false, false], &[true, false]));
    assert!(
        pane_became_live(&[true, false], &[true, true]),
        "second pane mapping later triggers raise"
    );
    assert!(
        pane_became_live(&[true], &[true, true]),
        "newly appended live pane triggers raise"
    );
    assert!(
        !pane_became_live(&[true, true], &[true, true]),
        "steady state does not re-raise"
    );
    assert!(
        !pane_became_live(&[true, true], &[true, false]),
        "pane going offline does not re-raise"
    );
}

#[test]
fn gamescope_child_demotion_rules_and_xwa_layout() {
    let base = DemoteWindowInfo {
        is_peer: false,
        is_steam_system: false,
        is_steam_pid: false,
        steam_game: None,
        has_wine_hwnd_style: false,
        is_session_child: false,
        viewable: true,
        width: 640,
        height: 800,
    };
    // Never demote PeerParty's own windows, Steam/Gamescope system UI, unmapped windows, or 1x1 helpers.
    assert!(!should_demote_gamescope_window(
        DemoteWindowInfo {
            is_peer: true,
            steam_game: Some(769),
            is_session_child: true,
            width: 1280,
            ..base
        },
        true
    ));
    assert!(!should_demote_gamescope_window(
        DemoteWindowInfo {
            is_steam_system: true,
            steam_game: Some(769),
            width: 1280,
            ..base
        },
        true
    ));
    assert!(!should_demote_gamescope_window(
        DemoteWindowInfo {
            is_steam_pid: true,
            width: 1280,
            ..base
        },
        true
    ));
    assert!(
        !should_demote_gamescope_window(
            DemoteWindowInfo {
                steam_game: Some(769),
                has_wine_hwnd_style: true,
                viewable: false,
                ..base
            },
            true
        ),
        "unmapped Wine windows must wait until mapped so PropertyNotify runs after Gamescope map_win"
    );
    assert!(
        !should_demote_gamescope_window(
            DemoteWindowInfo {
                steam_game: Some(480),
                has_wine_hwnd_style: true,
                width: 1,
                height: 1,
                ..base
            },
            true
        ),
        "1x1 Wine helper windows are ignored"
    );

    // Already-zeroed viewable windows are skipped on passive sweeps, but rewritten on
    // force_rewrite (MAP_NOTIFY / pane_live / shell_open) so PropertyNotify fires post-map.
    assert!(!should_demote_gamescope_window(
        DemoteWindowInfo {
            steam_game: Some(0),
            has_wine_hwnd_style: true,
            is_session_child: true,
            ..base
        },
        false
    ));
    assert!(should_demote_gamescope_window(
        DemoteWindowInfo {
            steam_game: Some(0),
            has_wine_hwnd_style: true,
            is_session_child: true,
            ..base
        },
        true
    ));
    assert!(should_demote_gamescope_window(
        DemoteWindowInfo {
            steam_game: Some(0),
            ..base
        },
        true
    ));

    // Demote viewable (>1x1) Wine/Proton windows, session child windows, or unlabelled non-Steam windows.
    assert!(should_demote_gamescope_window(
        DemoteWindowInfo {
            has_wine_hwnd_style: true,
            ..base
        },
        false
    ));
    assert!(should_demote_gamescope_window(
        DemoteWindowInfo {
            steam_game: Some(480),
            has_wine_hwnd_style: true,
            ..base
        },
        false
    ));
    assert!(should_demote_gamescope_window(
        DemoteWindowInfo {
            steam_game: Some(480),
            is_session_child: true,
            ..base
        },
        false
    ));
    assert!(should_demote_gamescope_window(base, false));
    assert!(!should_demote_gamescope_window(
        DemoteWindowInfo {
            width: 1,
            height: 1,
            ..base
        },
        false
    ));
    assert!(!should_demote_gamescope_window(
        DemoteWindowInfo {
            steam_game: Some(769),
            width: 1280,
            ..base
        },
        false
    ));

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<XWindowAttributes>(), 136);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, map_state), 92);
        assert_eq!(
            std::mem::offset_of!(XWindowAttributes, override_redirect),
            120
        );
    }
}

#[test]
fn should_demote_xwayland_window_only_demotes_viewable_session_windows() {
    use crate::x11::gamescope::should_demote_xwayland_window;

    // Only a viewable window belonging to a tracked PeerParty session PID (and not
    // PeerParty itself, a peer XID, or Steam) may be demoted.
    assert!(should_demote_xwayland_window(
        false, false, false, true, true
    ));
    // Unrelated Wine/Proton desktop window (not in session PIDs) must never be demoted.
    assert!(!should_demote_xwayland_window(
        false, false, false, false, true
    ));
    // Guarded identities / non-viewable windows must not be demoted.
    assert!(!should_demote_xwayland_window(
        true, false, false, true, true
    ));
    assert!(!should_demote_xwayland_window(
        false, true, false, true, true
    ));
    assert!(!should_demote_xwayland_window(
        false, false, true, true, true
    ));
    assert!(!should_demote_xwayland_window(
        false, false, false, true, false
    ));
}
