use super::*;

#[test]
fn a_registration_call_looked_up_through_another_modules_redirect_reaches_the_runtime() {
    // A loader DLL beside the game redirected the engine's GetProcAddress before
    // PeerParty did, and its redirect asks GetProcAddress itself, which comes to
    // PeerParty again: one lookup is answered twice, inner pass first.
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn runtime_add(_name: *const u8, f: usize) {
        assert_eq!(f, 0x5678);
        CALLS.fetch_add(1, Ordering::AcqRel);
    }
    fn real_get_proc(_name: *const u8) -> usize {
        runtime_add as AddInternalCall as usize
    }
    fn peerparty_get_proc(name: *const u8, next: fn(*const u8) -> usize) -> usize {
        wrap_lookup(name, next(name))
    }
    fn loader_redirect(name: *const u8) -> usize {
        peerparty_get_proc(name, real_get_proc)
    }
    let name: *const u8 = c"mono_add_internal_call".as_ptr().cast();
    let got = peerparty_get_proc(name, loader_redirect);
    assert_eq!(
        got, add_mono as AddInternalCall as usize,
        "the engine gets the wrapper"
    );
    // Checked before calling: noting the wrapper as the real call makes it call
    // itself until the stack runs out.
    assert_eq!(
        STATE.real_add_mono.load(Ordering::Acquire),
        runtime_add as AddInternalCall as usize
    );
    // SAFETY: `got` is the `add_mono` wrapper with signature `AddInternalCall`.
    let add: AddInternalCall = unsafe { std::mem::transmute(got) };
    // SAFETY: Passing a static C string literal to our test `runtime_add`.
    unsafe { add(c"UnityEngine.Object::GetName".as_ptr().cast(), 0x5678) };
    assert_eq!(
        CALLS.load(Ordering::Acquire),
        1,
        "registered with the runtime once"
    );
    // A plain lookup later (no redirect) answers the same and keeps the real call.
    assert_eq!(peerparty_get_proc(name, real_get_proc), got);
    assert_eq!(peerparty_get_proc(name, loader_redirect), got);
    assert_eq!(
        STATE.real_add_mono.load(Ordering::Acquire),
        runtime_add as AddInternalCall as usize
    );
    // Other names pass through untouched.
    let other: *const u8 = c"mono_jit_init_version".as_ptr().cast();
    assert_eq!(
        peerparty_get_proc(other, loader_redirect),
        real_get_proc(other)
    );
}

#[test]
fn a_lookup_that_comes_through_twice_keeps_the_real_call() {
    let slot = AtomicUsize::new(0);
    let (real, wrapper, other) = (0x1000usize, 0x2000usize, 0x3000usize);
    let ours = [wrapper, other];
    // The inner pass (another module's redirect asking GetProcAddress) sees the real one.
    assert_eq!(note_real(&slot, real, &ours), (wrapper, true));
    // The outer pass gets the wrapper back: the real one stays noted.
    assert_eq!(note_real(&slot, wrapper, &ours), (wrapper, false));
    assert_eq!(
        note_real(&slot, other, &ours),
        (wrapper, false),
        "any of ours"
    );
    assert_eq!(slot.load(Ordering::Acquire), real);
    // A later plain lookup notes the real one again, not as the first.
    assert_eq!(note_real(&slot, real, &ours), (wrapper, false));
    assert_eq!(slot.load(Ordering::Acquire), real);
}

#[test]
fn the_wrappers_are_never_noted_as_the_real_calls() {
    let (mono, il2cpp) = (
        add_mono as AddInternalCall as usize,
        add_il2cpp as AddInternalCall as usize,
    );
    let slot = AtomicUsize::new(0);
    assert_eq!(note_real(&slot, mono, &[mono, il2cpp, mono]), (mono, false));
    assert_eq!(slot.load(Ordering::Acquire), 0);
    let res = set_resolution as SetResolution as usize;
    let slot = AtomicUsize::new(0x4000);
    assert_eq!(
        note_real(&slot, res, &[res]),
        (res, false),
        "an engine function already wrapped"
    );
    assert_eq!(slot.load(Ordering::Acquire), 0x4000);
}

#[test]
fn the_engines_screen_values_are_told_apart() {
    assert_eq!(
        screen_value("Screenmanager Resolution Width_h182942802"),
        Some(Screen::Width)
    );
    assert_eq!(
        screen_value("Screenmanager Resolution Height_h2627697771"),
        Some(Screen::Height)
    );
    assert_eq!(
        screen_value("Screenmanager Resolution Window Width_h2524650974"),
        Some(Screen::Width),
        "the windowed size"
    );
    assert_eq!(
        screen_value("Screenmanager Resolution Window Height_h1684712807"),
        Some(Screen::Height)
    );
    assert_eq!(
        screen_value("Screenmanager Resolution Use Native_h1405027254"),
        Some(Screen::UseNative)
    );
    assert_eq!(
        screen_value("Screenmanager Resolution Width Default_h680557497"),
        Some(Screen::Default),
        "the build's default"
    );
    assert_eq!(
        screen_value("Screenmanager Resolution Use Native Default_h1405981789"),
        Some(Screen::Default)
    );
    assert_eq!(
        screen_value("Screenmanager Fullscreen mode_h3630240806"),
        Some(Screen::FullscreenMode)
    );
    assert_eq!(
        screen_value("Screenmanager Is Fullscreen mode_h3981298716"),
        Some(Screen::IsFullscreen)
    );
    assert_eq!(
        screen_value("Screenmanager Fullscreen mode Default_h401710285"),
        Some(Screen::Default),
        "the build's default"
    );
    assert_eq!(
        screen_value("Screenmanager Window Position X_h4088080503"),
        Some(Screen::Other)
    );
    assert_eq!(
        screen_value("VSyncSetting_h1635279426"),
        None,
        "the game's own"
    );
}

#[test]
fn missing_screen_values_answer_probes_and_reads() {
    const NOT_FOUND: i32 = 2;
    const MORE_DATA: i32 = 234;
    let pane = Some((3440, 720));

    // HasKey-style existence probe: both data and len are null.
    assert_eq!(
        missing_with(
            Some("Screenmanager Resolution Window Width_h2524650974".into()),
            pane,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            NOT_FOUND
        ),
        ERROR_SUCCESS
    );
    assert_eq!(
        missing_with(
            Some("Screenmanager Resolution Use Native_h1405027254".into()),
            pane,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            NOT_FOUND
        ),
        ERROR_SUCCESS
    );
    assert_eq!(
        missing_with(
            Some("Screenmanager Window Position X_h4088080503".into()),
            pane,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            NOT_FOUND
        ),
        NOT_FOUND,
        "unhandled screen values stay missing"
    );

    // Size query: data null, len non-null.
    let (mut kind, mut len) = (0u32, 0u32);
    assert_eq!(
        missing_with(
            Some("Screenmanager Resolution Width_h182942802".into()),
            pane,
            &mut kind,
            std::ptr::null_mut(),
            &mut len,
            NOT_FOUND
        ),
        ERROR_SUCCESS
    );
    assert_eq!((kind, len), (REG_DWORD, 4));

    // Buffer too small returns ERROR_MORE_DATA and reports needed size.
    let mut small = [0u8; 2];
    let mut small_len = 2u32;
    assert_eq!(
        missing_with(
            Some("Screenmanager Resolution Height_h2627697771".into()),
            pane,
            std::ptr::null_mut(),
            small.as_mut_ptr(),
            &mut small_len,
            NOT_FOUND
        ),
        MORE_DATA
    );
    assert_eq!(small_len, 4);

    // Full value reads answer width, height, use-native=0, fullscreen=3.
    for (name, expected) in [
        ("Screenmanager Resolution Window Width_h2524650974", 3440u32),
        ("Screenmanager Resolution Window Height_h1684712807", 720u32),
        ("Screenmanager Resolution Use Native_h1405027254", 0u32),
        ("Screenmanager Fullscreen mode_h3630240806", 3u32),
    ] {
        let (mut kind, mut val, mut len) = (0u32, u32::MAX, 4u32);
        assert_eq!(
            missing_with(
                Some(name.into()),
                pane,
                &mut kind,
                (&mut val as *mut u32).cast(),
                &mut len,
                NOT_FOUND
            ),
            ERROR_SUCCESS,
            "{name}"
        );
        assert_eq!((kind, val, len), (REG_DWORD, expected, 4), "{name}");
    }
}

#[test]
fn the_engines_set_resolution_is_found_and_sized_to_the_pane() {
    assert!(is_set_resolution(
        "UnityEngine.Screen::SetResolution_Injected"
    ));
    assert!(is_set_resolution("UnityEngine.Screen::SetResolution"));
    assert!(is_set_resolution(
        "UnityEngine.Screen::SetResolution(int,int,bool,int)"
    ));
    assert!(!is_set_resolution("UnityEngine.Screen::set_fullScreenMode"));
    assert!(!is_set_resolution("UnityEngine.Screen::SetResolutionX"));

    assert_eq!(
        pane_resolution(1280, 720, Some((3440, 720))),
        (3440, 720),
        "fresh save's smaller default promoted to pane"
    );
    assert_eq!(
        pane_resolution(3840, 2160, Some((3440, 720))),
        (3440, 720),
        "larger saved size matches pane"
    );
    assert_eq!(
        pane_resolution(1280, 720, Some((1720, 1440))),
        (1720, 1440),
        "tall side-by-side pane"
    );
    assert_eq!(
        pane_resolution(1280, 720, Some((1152, 720))),
        (1152, 720),
        "custom ratio pane"
    );
    assert_eq!(pane_resolution(1280, 720, None), (1280, 720), "no pane");
    assert_eq!(
        pane_resolution(0, 0, Some((3440, 720))),
        (0, 0),
        "invalid size untouched"
    );
}

#[test]
fn only_set_resolution_is_registered_through_the_wrapper() {
    static SEEN: peerparty_core::sync::Mutex<Vec<(String, usize)>> =
        peerparty_core::sync::Mutex::new(Vec::new());
    static ASKED: peerparty_core::sync::Mutex<Vec<(i32, i32, usize, usize)>> =
        peerparty_core::sync::Mutex::new(Vec::new());
    unsafe extern "C" fn runtime_add(name: *const u8, f: usize) {
        // SAFETY: Test always passes valid static C string literals.
        let n = unsafe { std::ffi::CStr::from_ptr(name.cast()) }
            .to_string_lossy()
            .into_owned();
        SEEN.lock().push((n, f));
    }
    unsafe extern "C" fn engine_set_resolution(w: i32, h: i32, mode: usize, rate: usize) {
        ASKED.lock().push((w, h, mode, rate));
    }
    STATE
        .real_add_il2cpp
        .store(runtime_add as AddInternalCall as usize, Ordering::Release);
    let engine = engine_set_resolution as SetResolution as usize;
    // SAFETY: Calling `add_il2cpp` with static C string literals and valid test function pointer.
    unsafe {
        add_il2cpp(c"UnityEngine.Screen::get_width".as_ptr().cast(), 0x1234);
        add_il2cpp(
            c"UnityEngine.Screen::SetResolution_Injected"
                .as_ptr()
                .cast(),
            engine,
        );
    }
    let seen = SEEN.lock().clone();
    assert_eq!(seen[0], ("UnityEngine.Screen::get_width".into(), 0x1234));
    assert_eq!(seen[1].1, set_resolution as SetResolution as usize);
    // No pane active in tests: passes size and mode straight through.
    // SAFETY: `real_set_resolution` points to our test `engine_set_resolution`.
    unsafe { set_resolution(1280, 720, 3, 0xdead) };
    assert_eq!(ASKED.lock().as_slice(), &[(1280, 720, 3, 0xdead)]);
}
