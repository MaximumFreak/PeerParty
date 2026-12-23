use super::*;

/// A console program's copies are started without a console window: it's told from
/// a windowed one by its header.
#[test]
fn a_console_game_is_told_from_a_windowed_one() {
    let windir = env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    assert_eq!(
        pe_machine(&windir.join(r"System32\cmd.exe")).unwrap(),
        (0x8664, true)
    );
    assert!(
        !pe_machine(&windir.join("explorer.exe")).unwrap().1,
        "a windowed program"
    );
    // PeerParty itself is a windowed one (main.rs), as this test binary is.
    assert!(!pe_machine(&env::current_exe().unwrap()).unwrap().1);
}

/// A session ends with its first player's exit code, unless another player's game
/// crashed.
#[test]
fn a_session_ends_with_its_worst_copy() {
    let ex = |v: &[Option<u32>]| session_exit(v.iter().map(|&c| Exited(c)).collect()).0;
    assert_eq!(ex(&[Some(0), Some(0)]), Some(0));
    assert_eq!(ex(&[Some(0), Some(0xC000_0005)]), Some(0xC000_0005));
    assert_eq!(ex(&[Some(3), Some(0xC000_0005)]), Some(3));
    assert_eq!(ex(&[Some(0), None]), None);
    assert_eq!(ex(&[]), Some(0));
}

#[test]
fn a_unity_copy_gets_its_own_log() {
    let dir = env::temp_dir().join(format!("peerparty-unitylog-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("Game_Data")).unwrap();
    let exe = dir.join("Game.exe");
    let logs = Path::new(r"C:\logs");
    let got = unity_log_for(&exe, &[], logs, "20261123-204051", 2, 2);
    assert_eq!(
        got,
        Some(logs.join("Game-20261123-204051-player2.unity.log"))
    );
    // The game's own arguments win; a game that isn't Unity gets none.
    assert_eq!(
        unity_log_for(&exe, &["-logFile".into(), "x.log".into()], logs, "s", 1, 2),
        None
    );
    assert_eq!(
        unity_log_for(&dir.join("Other.exe"), &[], logs, "s", 1, 2),
        None
    );
    // A copy alone keeps its usual log (one_copy).
    assert_eq!(unity_log_for(&exe, &[], logs, "s", 1, 1), None);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn one_copy_gets_the_keyboard_mouse_and_every_controller() {
    let split = SplitScreen {
        instances: 1,
        ..SplitScreen::default()
    };
    let got = solo_inputs(&split, 1).input(0).to_profile();
    assert_eq!(got.to_token(), "kbm+auto+auto+auto+auto");
    // Explicit inputs are kept, and two copies keep the usual default.
    let explicit = SplitScreen {
        inputs: vec![launch::SlotInput::Auto],
        ..split.clone()
    };
    assert_eq!(solo_inputs(&explicit, 1).inputs, explicit.inputs);
    assert!(solo_inputs(&split, 2).inputs.is_empty());
}

#[test]
fn one_copy_gets_the_pane_defaults_but_no_shared_budget() {
    let mut env = ChildEnv::default();
    let sdl = [
        "SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS",
        "FNA_WIN32_IGNORE_WM_PAINT",
    ];
    // Whatever this process was started with stays out of the test.
    for key in sdl.into_iter().chain([penv::VRAM_SHARE]) {
        env.remove(key);
    }
    pane_env_defaults(&mut env, 1, false);
    for key in sdl {
        assert_eq!(env.get(key).as_deref(), Some("1".as_ref()), "{key}");
    }
    assert!(env.get(penv::VRAM_SHARE).is_none());
    assert_eq!(compute_cpu_balance(false, 1), (Vec::new(), None));
    pane_env_defaults(&mut env, 2, false);
    assert_eq!(env.get(penv::VRAM_SHARE).as_deref(), Some("2".as_ref()));
}

#[test]
fn working_dir_handles_wrapper_caller_and_subdir_builds() {
    let base = env::temp_dir().join(format!("peerparty-cwd-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("Some Game");
    let sub = root.join("compat");
    let x64 = root.join("x64");
    let bin = root.join("bin");
    let outside = base.join("Launcher");
    for d in [&sub, &x64, &bin, &outside] {
        fs::create_dir_all(d).unwrap();
    }
    let root_exe = root.join("SomeGame.exe");
    let sub_exe = sub.join("SomeGame.exe");
    let x64_exe = x64.join("SomeGame.exe");
    let bin_exe = bin.join("DifferentName.exe");
    for f in [&root_exe, &sub_exe, &x64_exe, &bin_exe] {
        fs::write(f, b"MZ").unwrap();
    }

    // Subdir build with same-named exe in root -> uses root even from an unrelated cwd or subdir cwd.
    assert_eq!(
        working_dir(&sub_exe, None, Some(&root), Some(&outside)).0,
        root
    );
    assert_eq!(working_dir(&sub_exe, None, Some(&root), Some(&sub)).0, root);
    assert_eq!(working_dir(&x64_exe, None, Some(&root), None).0, root);

    // Subdir exe without a same-named ancestor stays in its own folder unless caller set cwd inside root.
    assert_eq!(
        working_dir(&bin_exe, None, Some(&root), Some(&outside)).0,
        bin
    );
    assert_eq!(
        working_dir(&bin_exe, None, Some(&root), Some(&root)).0,
        root
    );

    // Wrapper script's explicit cwd always wins.
    assert_eq!(
        working_dir(&sub_exe, Some(&sub), Some(&root), Some(&root)).0,
        sub
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn seed_compositor_hwnd_populates_only_when_unset_and_nonzero() {
    let mut snap = peerparty_protocol::input_shm::InputSnapshot::default();
    seed_compositor_hwnd(&mut snap, 0);
    assert_eq!(snap.pane.compositor_hwnd, 0);
    seed_compositor_hwnd(&mut snap, 0x1234);
    assert_eq!(snap.pane.compositor_hwnd, 0x1234);
    // Existing non-zero compositor HWND is preserved.
    seed_compositor_hwnd(&mut snap, 0x5678);
    assert_eq!(snap.pane.compositor_hwnd, 0x1234);
}

#[test]
fn follow_all_env_parses_boolean_values() {
    let mut env = ChildEnv::default();
    env.set(penv::FOLLOW, "1");
    assert!(follow_all_env(&env));
    env.set(penv::FOLLOW, "true");
    assert!(follow_all_env(&env));
    env.set(penv::FOLLOW, "0");
    assert!(!follow_all_env(&env));
    env.set(penv::FOLLOW, "off");
    assert!(!follow_all_env(&env));
}

#[test]
fn is_fake_epic_launcher_stub_matches_case_insensitively() {
    assert!(is_fake_epic_launcher_stub(Path::new(
        r"C:\Users\player\AppData\Roaming\heroic\tools\EpicGamesLauncher.exe"
    )));
    assert!(is_fake_epic_launcher_stub(Path::new(
        r"D:\Stubs\epicgameslauncher.EXE"
    )));
    assert!(!is_fake_epic_launcher_stub(Path::new(
        r"C:\Games\Lantern\Lantern.exe"
    )));
    assert!(!is_fake_epic_launcher_stub(Path::new(
        r"C:\Games\EpicGamesLauncher.exe\Game.exe"
    )));
}

#[test]
fn resolve_player_name_follows_split_and_env_precedence() {
    let mut env = ChildEnv::default();
    env.set(penv::NAME, "Alex");
    env.set(penv::OTHER_NAME, "Sam");

    assert_eq!(resolve_player_name(&env, None, 0), "Alex");
    assert_eq!(resolve_player_name(&env, None, 1), "Sam");
    assert_eq!(resolve_player_name(&env, None, 2), "Alex (3)");

    let split = SplitScreen {
        names: vec!["P1".into(), "".into(), "P3".into()],
        ..SplitScreen::default()
    };
    assert_eq!(resolve_player_name(&env, Some(&split), 0), "P1");
    assert_eq!(resolve_player_name(&env, Some(&split), 1), "Sam");
    assert_eq!(resolve_player_name(&env, Some(&split), 2), "P3");

    // Single-player `--player N` and `--hosted` split-screen pass per-player names
    // via `PEERPARTY_INSTANCE.identity_override` with `split = None`.
    let mut spec = InstanceSpec::solo(InstanceId(0), 2);
    spec.identity_override = Some(" Robin ".into());
    env.set(penv::INSTANCE, spec.to_json().to_string());
    assert_eq!(resolve_player_name(&env, None, 2), "Robin");
    assert_eq!(resolve_player_slot(&env), 2);

    // Explicit `PEERPARTY_PLAYER_SLOT` still takes precedence over `PEERPARTY_INSTANCE.slot`.
    env.set(penv::PLAYER_SLOT, "3");
    assert_eq!(resolve_player_slot(&env), 3);
}

#[test]
fn close_listener_stops_on_drop_and_resets_across_sessions() {
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

    let name = crate::backend::windows::wide(format!(
        "Local\\peerparty.test.close_listener.{}",
        std::process::id()
    ));
    // SAFETY: `name` is a null-terminated UTF-16 event name; default security attributes.
    let ev = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
    assert!(!ev.is_null());

    // Pre-signal the event to simulate a stale signal before a session starts.
    // SAFETY: `ev` was just verified non-null.
    unsafe { SetEvent(ev) };
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        let listener = listen_for_close_named(name.clone(), move || {
            calls.fetch_add(1, Ordering::SeqCst);
        });
        assert!(listener.is_some());
        assert_eq!(
            // SAFETY: `ev` is a valid open event handle.
            unsafe { WaitForSingleObject(ev, 0) },
            WAIT_TIMEOUT,
            "listener should clear stale close signal on startup"
        );
        // Dropping without signaling should stop the thread without invoking `close`.
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Signaling while a listener is active invokes `close` once and resets the event.
    let (tx, rx) = mpsc::channel();
    {
        let calls = Arc::clone(&calls);
        let listener = listen_for_close_named(name.clone(), move || {
            calls.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(());
        });
        assert!(listener.is_some());
        // SAFETY: `ev` is a valid open event handle.
        unsafe { SetEvent(ev) };
        rx.recv_timeout(Duration::from_secs(5))
            .expect("close callback should run when event is signaled");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        // SAFETY: `ev` is a valid open event handle.
        unsafe { WaitForSingleObject(ev, 0) },
        WAIT_TIMEOUT,
        "close event should be reset after firing"
    );

    // A subsequent session on the same event name must not spuriously trigger.
    {
        let calls = Arc::clone(&calls);
        let listener = listen_for_close_named(name, move || {
            calls.fetch_add(1, Ordering::SeqCst);
        });
        assert!(listener.is_some());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // SAFETY: `ev` is the sole remaining handle owned by this test.
    unsafe { CloseHandle(ev) };
}

#[test]
fn remaining_wait_ms_bounds_and_saturates() {
    let now = Instant::now();
    assert_eq!(remaining_wait_ms(now, now), 0);
    assert_eq!(
        remaining_wait_ms(now + Duration::from_millis(1250), now),
        1250
    );
    assert_eq!(remaining_wait_ms(now, now + Duration::from_millis(50)), 0);
    // Never collapses to `INFINITE` (`u32::MAX`).
    let far = now + Duration::from_secs(u64::from(u32::MAX));
    assert_eq!(remaining_wait_ms(far, now), u32::MAX - 1);
    assert_ne!(remaining_wait_ms(far, now), INFINITE);
}

#[test]
fn unified_launch_cancel_consumes_close_asked() {
    use peerparty_rt::shell_state;
    shell_state::set_unified_shell_mode(true);
    shell_state::reset_close_asked();
    assert!(!is_unified_launch_canceled());

    shell_state::close_session();
    assert!(is_unified_launch_canceled());
    // Subsequent launch must not see a stale cancel from the prior session.
    assert!(!is_unified_launch_canceled());
    assert!(!shell_state::is_close_asked());

    shell_state::set_unified_shell_mode(false);
    shell_state::reset_close_asked();
}

#[test]
fn copy_spec_handles_multi_copy_dwm_and_mismatched_instance_slot() {
    let split = SplitScreen {
        instances: 2,
        ..SplitScreen::default()
    };
    let mut env = ChildEnv::default();
    env.set(penv::PLAYER_SLOT, "2");
    let mut chosen = InstanceSpec::solo(InstanceId(0), 2);
    chosen.identity_override = Some("Sam".into());
    env.set(penv::INSTANCE, chosen.to_json().to_string());

    // When count >= 2, PLAYER_SLOT and INSTANCE are ignored for slot/name selection.
    let multi = copy_spec(&env, &split, 0, 2, false);
    assert_eq!((multi.id.0, multi.slot), (0, 0));
    assert_eq!(multi.identity_override, None);
    assert!(multi.compositor_capture);
    assert!(multi.focus_spoof);

    // DWM mode disables compositor_capture; focus_spoof stays false for single copy.
    let dwm_solo = copy_spec(&env, &split, 0, 1, true);
    assert!(!dwm_solo.compositor_capture);
    assert!(!dwm_solo.focus_spoof);
    assert_eq!(dwm_solo.slot, 2);
    assert_eq!(dwm_solo.identity_override.as_deref(), Some("Sam"));

    // DWM mode keeps focus_spoof on when count >= 2.
    let dwm_multi = copy_spec(&env, &split, 1, 2, true);
    assert!(!dwm_multi.compositor_capture);
    assert!(dwm_multi.focus_spoof);

    // Mismatched PEERPARTY_INSTANCE.slot is ignored when count == 1.
    let mut mismatched = ChildEnv::default();
    mismatched.set(penv::PLAYER_SLOT, "2");
    let mut wrong = InstanceSpec::solo(InstanceId(0), 1);
    wrong.identity_override = Some("Wrong".into());
    mismatched.set(penv::INSTANCE, wrong.to_json().to_string());
    let spec = copy_spec(&mismatched, &split, 0, 1, false);
    assert_eq!(spec.slot, 2);
    assert_eq!(spec.identity_override, None);
}
