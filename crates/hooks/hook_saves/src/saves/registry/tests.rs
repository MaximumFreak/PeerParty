use super::*;

/// A later player's game keys are under PeerParty's key for it, Windows' stay;
/// player 1's are only noted.
#[test]
fn a_later_players_keys_are_its_own() {
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let base = std::env::temp_dir().join(format!("peerparty-reg-route-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    vfs::tests::install(vfs::tests::test_state(&base, 1, false));
    assert_eq!(
        route(HKCU, r"Software\PeerPartyTest\Game", false),
        Some((
            HKCU,
            r"Software\PeerParty\Saves\test-game-00000000\p2\PeerPartyTest\Game".into()
        ))
    );
    assert_eq!(route(HKCU, r"Software\Microsoft\Windows", true), None);
    assert_eq!(route(HKCU, r"Software", true), None);
    assert_eq!(
        route(0x1234, r"PeerPartyTest\Game", true),
        None,
        "a key not followed"
    );
    follow(0x1234);
    assert_eq!(
        route(0x1234, r"PeerPartyTest\Game", true),
        Some((
            HKCU,
            r"Software\PeerParty\Saves\test-game-00000000\p2\PeerPartyTest\Game".into()
        )),
        "under a handle to Software"
    );
    unfollow(0x1234);
    assert_eq!(STATE.software_len.load(Ordering::Relaxed), 0);
    vfs::tests::install(vfs::tests::test_state(&base, 0, false));
    assert_eq!(route(HKCU, r"Software\PeerPartyTest\Game\Sub", true), None);
    let noted = std::fs::read_to_string(
        base.join(r"data\saves\test-game-00000000\player-1\discovered.txt"),
    )
    .unwrap();
    assert!(
        Discovered::parse_all(&noted)
            .contains(&Discovered::Registry(r"Software\PeerPartyTest\Game".into())),
        "{noted}"
    );
    vfs::tests::uninstall();
    let _ = std::fs::remove_dir_all(&base);
}

/// An installer's key, only read, reads through; one player 1's game writes doesn't.
#[test]
fn only_keys_the_game_never_writes_read_through() {
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let base = std::env::temp_dir().join(format!("peerparty-reg-through-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let st = vfs::tests::test_state(&base, 1, false);
    std::fs::create_dir_all(&st.first).unwrap();
    std::fs::write(
        st.first.join(layout::DISCOVERED),
        "registry\tSoftware\\PeerPartyTest\\Game\r\n",
    )
    .unwrap();
    vfs::tests::install(st);
    vfs::load_noted();
    assert!(
        read_through(HKCU, r"Software\Python\PythonCore\3.12\PythonPath", 2),
        "an installer's key"
    );
    assert!(
        !read_through(HKCU, r"Software\PeerPartyTest\Game", 2),
        "the game writes it"
    );
    assert!(
        !read_through(HKCU, r"Software\PeerPartyTest\Game\Sub", 2),
        "below a key the game writes"
    );
    assert!(
        !read_through(HKCU, r"Software\Python\PythonCore", 0),
        "the player has it"
    );
    assert!(
        !read_through(HKCU, r"Software\Microsoft\Windows", 2),
        "not a game's"
    );
    vfs::tests::uninstall();
    let _ = std::fs::remove_dir_all(&base);
}

/// A later player's key gets the build's screen defaults player 1's holds, and only
/// those: not its saved size or anything else, and not over the player's own.
#[test]
fn a_later_player_starts_with_the_builds_screen_defaults() {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
        RegSetValueExW,
    };
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let tag = format!("{}{}", std::process::id(), std::mem::size_of::<usize>());
    let real = format!(r"Software\PeerPartySeedTest{tag}\Game");
    let game = format!("test-seed-{tag}");
    let mine = format!(
        r"{}\PeerPartySeedTest{tag}\Game",
        layout::registry_key(&game, 1)
    );
    let set = |key: &str, vals: &[(&str, u32)]| {
        let mut h: HKEY = std::ptr::null_mut();
        assert_eq!(
            // SAFETY: `w(key)` is NUL-terminated UTF-16 and `h` is a valid out-pointer.
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    w(key).as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    std::ptr::null(),
                    &mut h,
                    std::ptr::null_mut(),
                )
            },
            0
        );
        for (n, v) in vals {
            // SAFETY: `h` is an open writable key, `w(n)` is NUL-terminated UTF-16, and `v` is 4 bytes.
            unsafe { RegSetValueExW(h, w(n).as_ptr(), 0, REG_DWORD, (v as *const u32).cast(), 4) };
        }
        // SAFETY: `h` was created above and is closed once.
        unsafe { RegCloseKey(h) };
    };
    let get = |key: &str, n: &str| {
        let (mut v, mut len) = (0u32, 4u32);
        // SAFETY: `w(key)` and `w(n)` are NUL-terminated UTF-16; `v` and `len` are writable stack locals.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w(key).as_ptr(),
                w(n).as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut v as *mut u32).cast(),
                &mut len,
            )
        };
        (rc == 0).then_some(v)
    };
    let (width_default, mode_default) = (
        "Screenmanager Resolution Width Default_h680557497",
        "Screenmanager Fullscreen mode Default_h401710285",
    );
    set(
        &real,
        &[
            (width_default, 1280),
            (mode_default, 3),
            ("Screenmanager Resolution Width_h182942802", 3440),
            ("Progress", 7),
        ],
    );
    set(&mine, &[(mode_default, 1)]);
    seed_key(&real, &mine, 1);
    assert_eq!(get(&mine, width_default), Some(1280), "the build's default");
    assert_eq!(get(&mine, mode_default), Some(1), "the player's own stays");
    assert_eq!(
        get(&mine, "Screenmanager Resolution Width_h182942802"),
        None,
        "player 1's saved size isn't copied"
    );
    assert_eq!(get(&mine, "Progress"), None, "nor the game's own values");
    // SAFETY: Each key path is a live NUL-terminated UTF-16 buffer for test cleanup.
    unsafe {
        RegDeleteTreeW(
            HKEY_CURRENT_USER,
            w(&format!(r"Software\PeerPartySeedTest{tag}")).as_ptr(),
        );
        RegDeleteTreeW(
            HKEY_CURRENT_USER,
            w(layout::registry_key(&game, 1).rsplit_once('\\').unwrap().0).as_ptr(),
        );
    }
}

/// The real calls: player 2 writes `HKCU\Software\PeerPartyTest\Game`'s value; the
/// real key is untouched and the value is in player 2's key.
#[test]
fn the_registry_calls_go_to_the_players_key() {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, KEY_READ, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
        RegOpenKeyExW, RegSetValueExW,
    };
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let base = std::env::temp_dir().join(format!(
        "peerparty-reg-{}-{}",
        std::process::id(),
        std::mem::size_of::<usize>()
    ));
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut st = vfs::tests::test_state(&base, 1, false);
    // A game id of this run's own: x64 and x86 tests may run at once.
    st.game = format!(
        "test-game-{:08x}",
        std::process::id() ^ (std::mem::size_of::<usize>() as u32)
    );
    let game = st.game.clone();
    let sub = format!(r"Software\PeerPartyTest{}\Game", std::process::id());
    let mine = format!(
        r"{}\PeerPartyTest{}\Game",
        layout::registry_key(&game, 1),
        std::process::id()
    );
    vfs::tests::install(st);
    let kb = exports_of("kernelbase.dll");
    attach_kernelbase(&kb);
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: `w(&sub)` is NUL-terminated UTF-16 and `h` is a valid out-pointer.
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w(&sub).as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    let v: u32 = 2;
    assert_eq!(
        // SAFETY: `h` is an open writable key, `w("Progress")` is NUL-terminated UTF-16, and `v` is 4 bytes.
        unsafe {
            RegSetValueExW(
                h,
                w("Progress").as_ptr(),
                0,
                REG_DWORD,
                (&v as *const u32).cast(),
                4,
            )
        },
        0
    );
    // SAFETY: `h` was created above and is closed once.
    unsafe { RegCloseKey(h) };
    vfs::tests::uninstall();
    // Seen as player 1 (nothing routed): the real key isn't there, player 2's holds it.
    let mut real: HKEY = std::ptr::null_mut();
    assert_ne!(
        // SAFETY: `w(&sub)` is NUL-terminated UTF-16 and `real` is a valid out-pointer.
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(&sub).as_ptr(), 0, KEY_READ, &mut real) },
        0,
        "the real key untouched"
    );
    let (mut got, mut len) = (0u32, 4u32);
    // SAFETY: `w(&mine)` and `w("Progress")` are NUL-terminated UTF-16; `got` and `len` are writable.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w(&mine).as_ptr(),
            w("Progress").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut got as *mut u32).cast(),
            &mut len,
        )
    };
    assert_eq!((rc, got), (0, 2));
    // SAFETY: Test cleanup key path is a live NUL-terminated UTF-16 buffer.
    unsafe {
        RegDeleteTreeW(
            HKEY_CURRENT_USER,
            w(layout::registry_key(&game, 1).rsplit_once('\\').unwrap().0).as_ptr(),
        )
    };
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn get_value_does_not_read_through_when_player_owns_the_key() {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW,
        RegSetValueExW,
    };
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let tag = format!("{}-{}", std::process::id(), std::mem::size_of::<usize>());
    let base = std::env::temp_dir().join(format!("peerparty-reg-gv-{tag}"));
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut st = vfs::tests::test_state(&base, 1, false);
    st.game = format!(
        "test-gv-{:08x}",
        std::process::id() ^ (std::mem::size_of::<usize>() as u32)
    );
    let game = st.game.clone();
    let vendor_root = format!(r"Software\PeerPartyGetValueTest{tag}");
    let owned_sub = format!(r"{vendor_root}\Owned");
    let missing_sub = format!(r"{vendor_root}\Installer");
    let set_dword = |sub: &str, name: &str, val: u32| {
        let mut h: HKEY = std::ptr::null_mut();
        // SAFETY: `w(sub)` is NUL-terminated UTF-16 and `h` is a valid out-pointer.
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w(sub).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: `h` is an open writable key, `w(name)` is NUL-terminated UTF-16, and `val` is 4 bytes.
        let rc = unsafe {
            RegSetValueExW(
                h,
                w(name).as_ptr(),
                0,
                REG_DWORD,
                (&val as *const u32).cast(),
                4,
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: `h` was created above and is closed once.
        unsafe { RegCloseKey(h) };
    };

    // Seed player 1's real keys before enabling player 2's VFS.
    set_dword(&owned_sub, "Player1Only", 99);
    set_dword(&missing_sub, "InstallFlag", 42);

    vfs::tests::install(st);
    let kb = exports_of("kernelbase.dll");
    attach_kernelbase(&kb);

    // Player 2 creates its own `Owned` key with a different value, leaving `Player1Only` absent.
    set_dword(&owned_sub, "Player2Val", 7);

    let mut got = 0u32;
    let mut len = 4u32;
    // SAFETY: Subkey/value buffers are NUL-terminated UTF-16 and `got`/`len` are writable locals.
    let rc_owned = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w(&owned_sub).as_ptr(),
            w("Player1Only").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut got as *mut u32).cast(),
            &mut len,
        )
    };
    assert_eq!(
        rc_owned, 2,
        "missing value in player 2's own key must not leak player 1's value"
    );

    // A key player 2 does not own at all (not written by player 1 under watch) still reads through.
    let mut inst = 0u32;
    let mut inst_len = 4u32;
    // SAFETY: Subkey/value buffers are NUL-terminated UTF-16 and `inst`/`inst_len` are writable locals.
    let rc_missing = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w(&missing_sub).as_ptr(),
            w("InstallFlag").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut inst as *mut u32).cast(),
            &mut inst_len,
        )
    };
    assert_eq!((rc_missing, inst), (0, 42));

    // Verify `get_value_w_with` (used by screen_prefs::get_w in split-screen panes)
    // preserves identical routing and read-through behavior.
    let real = GET_VALUE_W.get().expect("RegGetValueW hooked");
    let mut p2_val = 0u32;
    let mut p2_len = 4u32;
    let p2_name = w("Player2Val");
    let (rc_p2, eff_k, eff_s) = get_value_w_with(HKCU, w(&owned_sub).as_ptr(), |k, s| {
        // SAFETY: `s`, `p2_name`, `p2_val`, and `p2_len` are valid for the `RegGetValueW` trampoline call.
        unsafe {
            real.call(
                k,
                s,
                p2_name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut p2_val as *mut u32).cast(),
                &mut p2_len,
            )
        }
    });
    assert_eq!((rc_p2, p2_val, eff_k), (0, 7, HKCU));
    assert!(eff_s.is_some(), "owned key must stay routed");

    let mut p1_val = 0u32;
    let mut p1_len = 4u32;
    let p1_name = w("Player1Only");
    let (rc_p1, _, eff_s_owned) = get_value_w_with(HKCU, w(&owned_sub).as_ptr(), |k, s| {
        // SAFETY: `s`, `p1_name`, `p1_val`, and `p1_len` are valid for the `RegGetValueW` trampoline call.
        unsafe {
            real.call(
                k,
                s,
                p1_name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut p1_val as *mut u32).cast(),
                &mut p1_len,
            )
        }
    });
    assert_eq!(rc_p1, 2);
    assert!(eff_s_owned.is_some());

    let mut fb_val = 0u32;
    let mut fb_len = 4u32;
    let fb_name = w("InstallFlag");
    let (rc_fb, eff_k_fb, eff_s_fb) = get_value_w_with(HKCU, w(&missing_sub).as_ptr(), |k, s| {
        // SAFETY: `s`, `fb_name`, `fb_val`, and `fb_len` are valid for the `RegGetValueW` trampoline call.
        unsafe {
            real.call(
                k,
                s,
                fb_name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut fb_val as *mut u32).cast(),
                &mut fb_len,
            )
        }
    });
    assert_eq!((rc_fb, fb_val, eff_k_fb), (0, 42, HKCU));
    assert!(
        eff_s_fb.is_none(),
        "read-through fallback must report the real subkey"
    );

    vfs::tests::uninstall();
    // SAFETY: Test cleanup key paths are live NUL-terminated UTF-16 buffers.
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, w(&vendor_root).as_ptr());
        RegDeleteTreeW(
            HKEY_CURRENT_USER,
            w(layout::registry_key(&game, 1).rsplit_once('\\').unwrap().0).as_ptr(),
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn ansi_encode_handles_empty_string() {
    assert_eq!(<u8 as RegChar>::encode(""), Some(vec![0]));
}

#[test]
fn subkey_write_blocks_null_and_empty_on_hkcu_or_followed_for_later_players() {
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let base = std::env::temp_dir().join(format!("peerparty-reg-skip-null-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let software_handle = 0x5678isize;
    let redirected_handle = 0x9abcisize;
    let empty_w: [u16; 1] = [0];
    let empty_a: [u8; 1] = [0];

    vfs::tests::install(vfs::tests::test_state(&base, 1, false));
    follow(software_handle);

    let mut called = false;
    assert_eq!(
        subkey_write_impl(HKCU, std::ptr::null::<u16>(), true, |_, _| {
            called = true;
            0
        }),
        ERROR_ACCESS_DENIED
    );
    assert!(!called);

    assert_eq!(
        subkey_write_impl(software_handle, std::ptr::null::<u16>(), true, |_, _| {
            called = true;
            0
        }),
        ERROR_ACCESS_DENIED
    );
    assert!(!called);

    assert_eq!(
        subkey_write_impl(software_handle, empty_w.as_ptr(), true, |_, _| {
            called = true;
            0
        }),
        ERROR_ACCESS_DENIED
    );
    assert!(!called);

    assert_eq!(
        subkey_write_impl(software_handle, empty_a.as_ptr(), true, |_, _| {
            called = true;
            0
        }),
        ERROR_ACCESS_DENIED
    );
    assert!(!called);

    // An already-redirected handle passes through untouched.
    assert_eq!(
        subkey_write_impl(redirected_handle, std::ptr::null::<u16>(), true, |k, s| {
            called = true;
            assert_eq!(k, redirected_handle);
            assert!(s.is_null());
            0
        }),
        0
    );
    assert!(called);

    // Player 1 (slot 0) passes through on HKCU and followed handles.
    vfs::tests::install(vfs::tests::test_state(&base, 0, false));
    called = false;
    assert_eq!(
        subkey_write_impl(HKCU, std::ptr::null::<u16>(), true, |k, s| {
            called = true;
            assert_eq!(k, HKCU);
            assert!(s.is_null());
            0
        }),
        0
    );
    assert!(called);

    called = false;
    assert_eq!(
        subkey_write_impl(software_handle, std::ptr::null::<u16>(), true, |k, s| {
            called = true;
            assert_eq!(k, software_handle);
            assert!(s.is_null());
            0
        }),
        0
    );
    assert!(called);

    unfollow(software_handle);
    vfs::tests::uninstall();
    let _ = std::fs::remove_dir_all(&base);
}
