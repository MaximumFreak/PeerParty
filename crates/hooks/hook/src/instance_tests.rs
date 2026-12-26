use super::*;

use crate::sys::win::wide;

#[test]
fn renames_only_single_instance_mutexes_once() {
    // SAFETY: `GetCurrentProcessId` is always safe to call and returns this process's ID.
    let pid = unsafe { GetCurrentProcessId() };
    let unity = wide("Some Studio-SingleInstanceMutex-SomeGameApp");
    let got = rename(unity.as_ptr(), "test", false).expect("renamed");
    let got = String::from_utf16(&got[..got.len() - 1]).unwrap();
    assert_eq!(
        got,
        format!("Some Studio-SingleInstanceMutex-SomeGameApp-peerparty-{pid}")
    );
    assert!(rename(wide(&got).as_ptr(), "test", false).is_none());
    assert!(rename(wide("Local\\SomethingElse").as_ptr(), "test", false).is_none());
    assert!(single_instance("Global\\SpaceGame_Instance", "launcher"));
    assert!(single_instance("engine_singleton_mutex", "spacegame"));
    assert!(single_instance("SpaceGameRunning", "spacegame"));
    assert!(
        !single_instance("Steam3Master_SharedMemLock", "steam3master"),
        "a store's own"
    );
    assert!(!single_instance("Global\\EOSOverlayInstance", "spacegame"));
    assert!(!single_instance(
        "EasyAntiCheatLauncherSemaphore",
        "easyanticheat"
    ));
    assert!(!single_instance(
        "Global\\EasyAntiCheat_EOSEventModule",
        "spacegame"
    ));
    assert!(shared_on_purpose("EasyAntiCheatLauncherSemaphore"));
    assert!(shared_on_purpose("Global\\EasyAntiCheat_EOSEventModule"));
    assert!(shared_on_purpose("Local\\easyanticheat_eosbin"));
    assert!(!single_instance("DBWinMutex", "spacegame"));
    assert!(!single_instance("Local\\RenderLock", "spacegame"));
    assert!(rename(std::ptr::null(), "test", true).is_none());
    // A program named `game` doesn't make Windows' GameInput or Game Bar objects its own.
    assert!(!single_instance("Local\\GameInputRedistSvcMutex", "game"));
    assert!(!single_instance("GameBarPresenceWriter", "game"));
    assert!(single_instance("Local\\GameLauncherRunning", "game"));
    assert!(
        !single_instance("Local\\peerparty-frame-7-0102", "frame"),
        "PeerParty's own mappings"
    );
    // An object remembered from a prior Create* in this process is renamed case-insensitively
    // (treating Local\Foo and Foo as the same session-local object, while keeping Global\ distinct).
    remember_renamed("Local\\CustomSyncLock");
    assert!(was_renamed_by_us("local\\customsynclock"));
    assert!(was_renamed_by_us("CustomSyncLock"));
    assert!(!was_renamed_by_us("Global\\CustomSyncLock"));
    let again = rename(wide("CustomSyncLock").as_ptr(), "test", true).expect("renamed via own");
    let again = String::from_utf16(&again[..again.len() - 1]).unwrap();
    assert_eq!(again, format!("CustomSyncLock-peerparty-{pid}"));
    // Failed Create* calls do not populate RENAMED.
    let fail_name = wide("NeverCreatedLock");
    note_created(fail_name.as_ptr(), true, 0);
    assert!(!was_renamed_by_us("NeverCreatedLock"));
}

#[test]
fn pid_detection_skips_per_process_names_only() {
    assert!(contains_pid("Local\\SM0:7108:168:WilStaging_02", 7108));
    assert!(contains_pid("Crashpad_7108_Lock", 7108));
    assert!(contains_pid("7108", 7108));
    assert!(!contains_pid("Local\\SM0:11124:168:WilStaging_02", 7108));
    assert!(!contains_pid(
        "Global\\{52817108-3561-4705-820a-2b3b78be92ba}",
        7108
    ));
    assert!(!contains_pid("engine_7108x_mutex", 7108));
    assert!(!contains_pid("app_42_lock", 42));
}

#[test]
fn caller_classification_isolates_game_modules_only() {
    let dirs = vec![r"c:\games\space game\".to_string()];
    assert_eq!(
        classify_path(r"c:\games\space game\spacegame.exe", &dirs),
        Caller::Game
    );
    assert_eq!(
        classify_path(r"c:\games\space game\bin\launcher.dll", &dirs),
        Caller::Game
    );
    assert_eq!(
        classify_path(r"c:\windows\system32\kernelbase.dll", &dirs),
        Caller::Passed
    );
    assert_eq!(
        classify_path(r"c:\windows\syswow64\kernel32.dll", &dirs),
        Caller::Passed
    );
    assert_eq!(
        classify_path(r"c:\games\space game\vcruntime140.dll", &dirs),
        Caller::Passed
    );
    assert_eq!(
        classify_path(r"c:\windows\system32\d3d9.dll", &dirs),
        Caller::Other
    );
    assert_eq!(
        classify_path(
            r"c:\windows\system32\driverstore\filerepository\nv\nvd3dum.dll",
            &dirs
        ),
        Caller::Other
    );
    assert_eq!(
        classify_path(r"c:\games\space game\bin\steam_api.dll", &dirs),
        Caller::Other
    );
    assert_eq!(
        classify_path(r"c:\games\space game\bin\libcef.dll", &dirs),
        Caller::Other
    );
    assert_eq!(
        classify_path(r"c:\program files (x86)\steam\steamclient.dll", &dirs),
        Caller::Other
    );
}

#[test]
fn noting_a_found_object_keeps_the_games_last_error() {
    assert!(shared_on_purpose("Local\\Steam3Master_SharedMemLock"));
    assert!(!shared_on_purpose("Local\\{0F2A}Lock"));
    let name = wide("Local\\SomeGameStartupLock");
    for (err, open) in [(ERROR_ALREADY_EXISTS, false), (0, true), (5, false)] {
        // SAFETY: `SetLastError` only updates thread-local Win32 error state.
        unsafe { SetLastError(err) };
        found("CreateMutexW", name.as_ptr(), false, 1, open);
        // SAFETY: `GetLastError` only reads thread-local Win32 error state.
        assert_eq!(unsafe { GetLastError() }, err);
    }
    // SAFETY: `SetLastError` only updates thread-local Win32 error state.
    unsafe { SetLastError(ERROR_ALREADY_EXISTS) };
    found("CreateMutexW", std::ptr::null(), false, 1, false);
    // SAFETY: `GetLastError` only reads thread-local Win32 error state.
    assert_eq!(unsafe { GetLastError() }, ERROR_ALREADY_EXISTS);
}

#[test]
fn ascii_ci_helpers_handle_edges() {
    assert!(starts_with_ascii_ci(b"Global\\Foo", b""));
    assert!(starts_with_ascii_ci(b"", b""));
    assert!(!starts_with_ascii_ci(b"ab", b"abc"));
    assert!(starts_with_ascii_ci(b"GameInput", b"gameinput"));
    assert!(!starts_with_ascii_ci(b"\xC3\xA9foo", b"\xC3\x89"));
    assert!(starts_with_ascii_ci(b"\xC3\xA9Foo", b"\xC3\xA9foo"));

    assert!(contains_ascii_ci(b"", b""));
    assert!(contains_ascii_ci(b"abc", b""));
    assert!(!contains_ascii_ci(b"ab", b"abc"));
    assert!(contains_ascii_ci(b"MyInStAnCeMutex", b"instance"));
    assert!(contains_ascii_ci(b"MySiNgLeToN", b"SINGLETON"));
    assert!(contains_ascii_ci(
        b"caf\xC3\xA9_SpaceGame",
        b"\xC3\xA9_spacegame"
    ));
    assert!(!contains_ascii_ci(b"caf\xC3\xA9", b"\xC3\x89"));
}

#[test]
fn single_instance_and_shared_on_purpose_match_reference() {
    fn ref_shared_on_purpose(name: &str) -> bool {
        if crate::watch::sdk::is_anticheat_sync(name) {
            return true;
        }
        let lower = name.to_ascii_lowercase();
        let bare = lower.rsplit('\\').next().unwrap_or(&lower);
        NEVER.iter().any(|n| bare.starts_with(n))
    }

    fn ref_single_instance(name: &str, stem: &str) -> bool {
        if name.contains(MARKER) {
            return true;
        }
        if ref_shared_on_purpose(name) {
            return false;
        }
        let lower = name.to_ascii_lowercase();
        let bare = lower.rsplit('\\').next().unwrap_or(&lower);
        let stem_lower = stem.to_ascii_lowercase();
        bare.contains("instance")
            || bare.contains("singleton")
            || (stem_lower.len() >= 4 && bare.contains(&stem_lower))
    }

    let cases: &[(&str, &str)] = &[
        ("", "game"),
        ("", ""),
        ("NoBackslashInstance", "game"),
        ("NoBackslashSingleton", "other"),
        ("NoBackslashPlain", "game"),
        ("TrailingBackslash\\", "game"),
        ("Local\\Instance\\", "instance"),
        ("Local\\SpaceGame_Mutex", "SpAcEgAmE"),
        ("Local\\Spa", "spa"),
        ("Local\\FooBar", "foo"),
        ("Local\\FooBar", "foob"),
        ("Global\\SingleInstanceMutex", "x"),
        ("Local\\caf\u{00e9}_instance", "caf\u{00e9}"),
        ("Local\\caf\u{00e9}_lock", "caf\u{00e9}"),
        ("Local\\caf\u{00e9}_lock", "CAF\u{00c9}"),
        ("Local\\MyGame\u{00fc}Lock", "mygame"),
        ("Local\\\u{2603}_Singleton", "\u{2603}"),
        ("Local\\a\\b\\C\\MyStEm_Lock", "mystem"),
        ("Global\\EasyAntiCheat_EOS", "easyanticheat"),
        ("Global\\EAC_Test", "eac_test"),
        ("Local\\DBWinMutex", "dbwin"),
        ("Local\\XboxLiveMutex", "xbox"),
        ("Local\\XGameRuntime", "xgame"),
        ("Local\\GameInputSvc", "game"),
        ("Local\\GameBarPresence", "game"),
        ("Local\\MSCTF.Asm.Mutex", "msctf"),
        ("Local\\PlayFabQueue", "playfab"),
        ("Local\\PeerParty_Pipe", "peerparty"),
    ];

    for &(name, stem) in cases {
        assert_eq!(
            shared_on_purpose(name),
            ref_shared_on_purpose(name),
            "shared_on_purpose parity for {name:?}"
        );
        assert_eq!(
            single_instance(name, stem),
            ref_single_instance(name, stem),
            "single_instance parity for ({name:?}, {stem:?})"
        );
    }

    for prefix in NEVER {
        let upper = prefix.to_ascii_uppercase();
        let mixed = format!("Global\\{upper}_Suffix");
        let bare = format!("{prefix}Test");
        let local_lower = format!("Local\\{prefix}");
        for candidate in [mixed.as_str(), bare.as_str(), local_lower.as_str()] {
            assert!(
                shared_on_purpose(candidate),
                "expected shared_on_purpose({candidate:?}) == true"
            );
            assert_eq!(
                shared_on_purpose(candidate),
                ref_shared_on_purpose(candidate),
                "shared_on_purpose parity for {candidate:?}"
            );
            assert_eq!(
                single_instance(candidate, prefix),
                ref_single_instance(candidate, prefix),
                "single_instance parity for ({candidate:?}, {prefix:?})"
            );
            assert!(
                !single_instance(candidate, prefix),
                "expected single_instance({candidate:?}, {prefix:?}) == false"
            );
        }
    }

    // Explicit edge checks for empty string, trailing backslash, short stem, and mixed-case stem.
    assert!(!single_instance("", "game"));
    assert!(!single_instance("Local\\instance\\", "game"));
    assert!(!single_instance("Local\\instance\\foo", "game"));
    assert!(single_instance("Local\\foo\\instance", "game"));
    assert!(!single_instance("Local\\AbcLock", "abc"));
    assert!(single_instance("Local\\AbCdLock", "aBcD"));
}
