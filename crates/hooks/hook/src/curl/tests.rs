use super::*;
use peerparty_core::sync::Mutex;

/// A host the tests have answered here, without a service's DNS behind it.
pub(super) static LOCAL_HOST: Mutex<Option<String>> = Mutex::new(None);

unsafe extern "C" fn sink(_: *mut u8, size: usize, n: usize, _: usize) -> usize {
    size * n
}

/// A real libcurl DLL (`PPTEST_LIBCURL`, a 64-bit one in a 64-bit test: Git for
/// Windows ships `mingw64\bin\libcurl-4.dll`), hooked as the hook does any DLL that
/// exports curl, and called the way a game calls it: `curl_easy_setopt` through its
/// `...`. The game's code never turns curl's checks off, yet the request to
/// PeerParty's server goes through, so the hook saw the URL through the ellipsis and
/// gave curl the pin; with the hook gone the same handle would fail the check.
#[test]
fn a_libcurl_dll_reaches_peerpartys_server_through_its_hooked_setopt() {
    let Ok(path) = std::env::var("PPTEST_LIBCURL") else {
        eprintln!("skipped: PPTEST_LIBCURL not set");
        return;
    };
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is null-terminated UTF-16 and flags are valid constants.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
    };
    assert!(!module.is_null(), "{path} doesn't load");
    // SAFETY: `module` is a valid loaded PE image handle.
    let table = unsafe { crate::sys::pe::exports(module as *const u8).unwrap() };
    let f = |n: &str| export(&table.code, n);
    // What the game calls: curl's own declarations, the setopt one with its ellipsis.
    type Init = unsafe extern "C" fn() -> usize;
    type Setopt = unsafe extern "C" fn(usize, u32, ...) -> u32;
    type Perform = unsafe extern "C" fn(usize) -> u32;
    type GetInfo = unsafe extern "C" fn(usize, u32, ...) -> u32;
    type Done = unsafe extern "C" fn(usize);
    // SAFETY: Export addresses resolve to libcurl's standard C API functions with matching ABIs.
    let init: Init = unsafe { std::mem::transmute(f("curl_easy_init")) };
    // SAFETY: Export address resolves to `curl_easy_setopt`.
    let setopt: Setopt = unsafe { std::mem::transmute(f("curl_easy_setopt")) };
    // SAFETY: Export address resolves to `curl_easy_perform`.
    let perform: Perform = unsafe { std::mem::transmute(f("curl_easy_perform")) };
    // SAFETY: Export address resolves to `curl_easy_getinfo`.
    let getinfo: GetInfo = unsafe { std::mem::transmute(f("curl_easy_getinfo")) };
    // SAFETY: Export address resolves to `curl_easy_cleanup`.
    let done: Done = unsafe { std::mem::transmute(f("curl_easy_cleanup")) };
    assert_eq!(
        attach_library("libcurl-test.dll", &table.code),
        3,
        "setopt, cleanup and reset"
    );

    let ip = crate::https::server().expect("server").to_string();
    *crate::sys::lock(&LOCAL_HOST) = Some(ip.clone());
    let url = std::ffi::CString::new(format!("https://{ip}/Client/LoginWithCustomID")).unwrap();
    let body = std::ffi::CString::new("{\"CustomId\":\"x\"}").unwrap();
    // SAFETY: `init` is libcurl's `curl_easy_init`.
    let h = unsafe { init() };
    assert_ne!(h, 0);
    // SAFETY: `h` is a live curl handle; option pointers and lengths stay valid for the call.
    unsafe {
        assert_eq!(setopt(h, OPT_URL, url.as_ptr()), 0);
        assert_eq!(setopt(h, OPT_WRITEFUNCTION, sink as DataFn), 0);
        // CURLOPT_POSTFIELDS, and a curl_off_t one: CURLOPT_POSTFIELDSIZE_LARGE.
        assert_eq!(setopt(h, 10015, body.as_ptr()), 0);
        assert_eq!(setopt(h, 30120, body.as_bytes().len() as i64), 0);
        // CURLOPT_TIMEOUT.
        assert_eq!(setopt(h, 13, 10 as std::ffi::c_long), 0);
    }
    assert!(
        crate::sys::lock(&STATE.tls).is_ours(h),
        "the hook read the URL through the ellipsis"
    );
    // SAFETY: `h` is a live curl handle.
    let code = unsafe { perform(h) };
    let mut status: std::ffi::c_long = 0;
    // CURLINFO_RESPONSE_CODE.
    // SAFETY: `h` is a live curl handle and `&mut status` is a writable `c_long`.
    unsafe { getinfo(h, 0x200002, &mut status as *mut std::ffi::c_long) };
    assert_eq!(code, 0, "curl_easy_perform: CURLcode {code}");
    assert!(status >= 200, "an HTTP answer: {status}");
    // Pointed at another host, the handle is the game's again.
    let other = std::ffi::CString::new("https://www.example.com/").unwrap();
    // SAFETY: `h` is a live curl handle and `other` is a valid C string.
    unsafe { setopt(h, OPT_URL, other.as_ptr()) };
    assert!(!crate::sys::lock(&STATE.tls).is_ours(h));
    // SAFETY: `h` is a live curl handle.
    unsafe { done(h) };
    // The control: the same request, with the host not answered here, so the hook
    // leaves the handle alone; curl's own check refuses PeerParty's certificate.
    *crate::sys::lock(&LOCAL_HOST) = None;
    // SAFETY: `init` is libcurl's `curl_easy_init`.
    let h = unsafe { init() };
    // SAFETY: `h` is a live curl handle and option arguments are valid.
    unsafe {
        setopt(h, OPT_URL, url.as_ptr());
        setopt(h, OPT_WRITEFUNCTION, sink as DataFn);
        setopt(h, 13, 10 as std::ffi::c_long);
    }
    assert!(!crate::sys::lock(&STATE.tls).is_ours(h));
    // SAFETY: `h` is a live curl handle.
    let code = unsafe { perform(h) };
    // CURLE_PEER_FAILED_VERIFICATION, or CURLE_SSL_CONNECT_ERROR from some back ends.
    assert!(
        matches!(code, 60 | 35),
        "without the pin curl must refuse: CURLcode {code}"
    );
    // SAFETY: `h` is a live curl handle.
    unsafe { done(h) };
}

#[test]
fn splits_urls() {
    assert_eq!(
        split_url("https://social.xboxlive.com/users/xuid(1)/people?view=All"),
        ("social.xboxlive.com", "/users/xuid(1)/people?view=All")
    );
    assert_eq!(
        split_url("https://rta.xboxlive.com"),
        ("rta.xboxlive.com", "/")
    );
    assert_eq!(
        split_url("https://rta.xboxlive.com?redirect=https://other.example/x"),
        ("rta.xboxlive.com", "/")
    );
    assert_eq!(
        split_url("https://rta.xboxlive.com#frag"),
        ("rta.xboxlive.com", "/")
    );
    assert!(is_xbox("https://social.xboxlive.com?view=All"));
    assert!(is_xbox(
        "https://sessiondirectory.xboxlive.com/handles/query"
    ));
    assert!(is_xbox("https://user@Social.XboxLive.com:443/x"));
    assert!(!is_xbox("https://telemetry.example.net/x"));
    assert!(!is_xbox("https://xboxlive.com.example.org/"));
}

/// Windows' own curl.exe, with the settings tls.rs gives a handle (checks off, the
/// pin on), reaches PeerParty's server; with another key pinned it doesn't connect.
#[test]
fn a_real_curl_takes_peerpartys_server_by_its_pin_alone() {
    crate::register_host_services();
    let curl = std::path::Path::new(&std::env::var("SystemRoot").unwrap_or_default())
        .join(r"System32\curl.exe");
    if !curl.is_file() {
        eprintln!("skipped: no curl.exe");
        return;
    }
    let ip = crate::https::server().expect("server");
    let pin = crate::https::tls::curl_pin()
        .expect("pin")
        .to_str()
        .unwrap()
        .to_string();
    let run = |pin: &str| {
        use std::os::windows::process::CommandExt;
        std::process::Command::new(&curl)
            .creation_flags(0x0800_0000)
            .args([
                "-s",
                "-o",
                "NUL",
                "-w",
                "%{http_code}",
                "--max-time",
                "10",
                "-k",
                "--pinnedpubkey",
                pin,
            ])
            .arg(format!("https://{ip}/"))
            .output()
            .expect("curl.exe")
    };
    let out = run(&pin);
    let code = String::from_utf8_lossy(&out.stdout).to_string();
    // CURLE_NOT_BUILT_IN, CURLE_UNKNOWN_OPTION: a curl.exe without pinning.
    if matches!(out.status.code(), Some(2 | 4 | 48)) {
        eprintln!("skipped: this curl.exe can't pin ({:?})", out.status.code());
        return;
    }
    assert!(
        out.status.success(),
        "curl failed: {:?} {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(code.len() == 3 && code != "000", "an HTTP answer: {code}");
    let wrong = format!("sha256//{}", crate::util::encoding::base64(&[7u8; 32]));
    let out = run(&wrong);
    // CURLE_SSL_PINNEDPUBKEYNOTMATCH.
    assert_eq!(
        out.status.code(),
        Some(90),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_trace_keeps_to_known_services() {
    crate::register_host_services();
    assert!(traced(Kind::XCurl, "https://social.xboxlive.com/x"));
    assert!(
        !traced(Kind::XCurl, "https://a1b2.playfabapi.com/Client/Login"),
        "XCurl's trace is Xbox Live's"
    );
    assert!(traced(
        Kind::Listed,
        "https://a1b2.playfabapi.com/Client/Login"
    ));
    assert!(traced(Kind::Library, "https://profile.xboxlive.com/users"));
    assert!(!traced(Kind::Listed, "https://telemetry.example.net/x"));
}

#[test]
fn a_callback_is_wrapped_once_its_data_is_known_in_either_order() {
    let ours = |s: &'static Slot| s as *const Slot as usize;
    let wrapper = write_wrap as DataFn as usize;
    // Callback first: passed on as it is until the data comes, then both swap.
    let s = new_slot(1).expect("slot");
    assert_eq!(body_option(s, true, true, 0x1111), (0x1111, None));
    assert_eq!(
        body_option(s, true, false, 0x2222),
        (ours(s), Some((OPT_WRITEFUNCTION, wrapper, true)))
    );
    assert_eq!(
        original(ours(s), true).map(|(h, f, d)| (h, f as usize, d)),
        Some((1, 0x1111, 0x2222))
    );
    // Data first.
    let s = new_slot(2).expect("slot");
    assert_eq!(body_option(s, true, false, 0x2222), (0x2222, None));
    assert_eq!(
        body_option(s, true, true, 0x1111),
        (wrapper, Some((OPT_WRITEDATA, ours(s), false)))
    );
    // Back to curl's own callback: the game's data pointer goes back after the callback clears.
    assert_eq!(
        body_option(s, true, true, 0),
        (0, Some((OPT_WRITEDATA, 0x2222, true)))
    );
    // Data alone never becomes the slot (curl's default callback would write to it).
    let s = new_slot(3).expect("slot");
    assert_eq!(body_option(s, false, false, 0x3333), (0x3333, None));
    assert!(original(ours(s), false).is_none());
}

/// The fake curl's options as it was given them: (handle, option, value).
static FAKE: Mutex<Vec<(usize, u32, usize)>> = Mutex::new(Vec::new());

/// A curl that only notes its options, with a prologue long enough for a detour.
#[inline(never)]
unsafe extern "C" fn fake_setopt(h: usize, option: u32, value: usize, high: usize) -> u32 {
    let (h, option, value) = (
        std::hint::black_box(h),
        std::hint::black_box(option),
        std::hint::black_box(value),
    );
    let _ = std::hint::black_box(high);
    crate::sys::lock(&FAKE).push((h, option, value));
    0
}

#[inline(never)]
unsafe extern "C" fn fake_cleanup(h: usize) {
    let h = std::hint::black_box(h);
    crate::sys::lock(&FAKE).retain(|(x, _, _)| *x != h);
}

/// `curl_easy_reset`: the handle's options go, the handle stays.
#[inline(never)]
unsafe extern "C" fn fake_reset(h: usize) {
    let h = std::hint::black_box(h);
    let mut fake = crate::sys::lock(&FAKE);
    fake.retain(|(x, _, _)| *x != h);
    fake.shrink_to_fit();
}

/// What the fake curl holds for `h`'s `option`.
fn fake_value(h: usize, option: u32) -> Option<usize> {
    crate::sys::lock(&FAKE)
        .iter()
        .rev()
        .find(|(x, o, _)| *x == h && *o == option)
        .map(|(_, _, v)| *v)
}

const GAME_DATA: usize = 0x6A3E;

/// The game's write callback: takes everything when given its own data pointer.
unsafe extern "C" fn game_sink(_: *mut u8, size: usize, n: usize, data: usize) -> usize {
    if data == GAME_DATA { size * n } else { 0 }
}

/// The fake curl answering `h`'s call: `body` through the write callback it holds, in pieces.
fn answer(h: usize, body: &[u8]) {
    // SAFETY: `OPT_WRITEFUNCTION` was registered as a `DataFn` pointer for handle `h`.
    let f =
        unsafe { std::mem::transmute::<usize, DataFn>(fake_value(h, OPT_WRITEFUNCTION).unwrap()) };
    let data = fake_value(h, OPT_WRITEDATA).unwrap();
    for piece in body.chunks(10) {
        assert_eq!(
            // SAFETY: `piece` is readable for `piece.len()` bytes and `data` is the registered userdata.
            unsafe { f(piece.as_ptr() as *mut u8, 1, piece.len(), data) },
            piece.len(),
            "the game's callback got its data"
        );
    }
}

/// A fake curl hooked as any curl is, called the way a game calls it, with the
/// RallyHere layer in official mode for `api.example.test` (on this thread): the
/// answers of its title-data routes reach the harvest's files once each call is over;
/// another route's or another host's answer is not held or written.
#[test]
fn an_official_call_to_the_title_reaches_the_harvest_through_the_hooked_curl() {
    crate::hub::init_tables();
    let dir = crate::rallyhere::tests_support::temp_dir("curl-harvest");
    crate::rallyhere::harvest::TEST
        .with(|t| *t.borrow_mut() = Some(("api.example.test".into(), dir.clone())));
    let hooked = install(
        Kind::Library,
        "fake-curl.dll",
        fake_setopt as SetOpt as usize,
        fake_cleanup as Cleanup as usize,
        fake_reset as Cleanup as usize,
        false,
    );
    assert_eq!(hooked, 3, "setopt, cleanup and reset");
    let setopt = std::hint::black_box(fake_setopt as SetOpt);
    let cleanup = std::hint::black_box(fake_cleanup as Cleanup);
    let reset = std::hint::black_box(fake_reset as Cleanup);
    let method = |h: usize| {
        crate::sys::lock(&STATE.calls)
            .by_handle
            .get(&h)
            .map(Call::method)
    };
    let custom = |h: usize, m: Option<&std::ffi::CStr>| {
        // SAFETY: `m` (if `Some`) is a valid null-terminated C string for the duration of the call.
        unsafe {
            setopt(
                h,
                OPT_CUSTOMREQUEST,
                m.map_or(0, |m| m.as_ptr() as usize),
                0,
            )
        }
    };
    let start = |h: usize, url: &str| {
        let url = CString::new(url).unwrap();
        // SAFETY: `url` stays alive for the call and `game_sink`/`GAME_DATA` match `DataFn`.
        unsafe {
            setopt(h, OPT_WRITEFUNCTION, game_sink as DataFn as usize, 0);
            setopt(h, OPT_WRITEDATA, GAME_DATA, 0);
            setopt(h, OPT_URL, url.as_ptr() as usize, 0);
        }
    };

    let h = 0x7E57_0001;
    start(h, "https://api.example.test/session/v1/template");
    assert_eq!(
        fake_value(h, OPT_WRITEFUNCTION),
        Some(write_wrap as DataFn as usize),
        "curl was given the wrapper"
    );
    answer(
        h,
        br#"{"templates":{"example_party":{"joinable":true,"owner":"someone"}}}"#,
    );
    assert!(
        !crate::rallyhere::config::TEMPLATE_FILE.path(&dir).exists(),
        "not before the call is over"
    );
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::TEMPLATE_FILE.path(&dir)).unwrap(),
        r#"{"example_party":{"joinable":true}}"#
    );

    // A handle used again: its first call is over when it is given its next URL.
    let h = 0x7E57_0002;
    start(h, "https://api.example.test/config/v2/kv");
    answer(
        h,
        br#"{"kvs":{"motd":"hello"},"kick_before_hint":"2020-01-01T00:00:00Z"}"#,
    );
    let login = CString::new("https://api.example.test/users/v1/login").unwrap();
    // SAFETY: `login` is a valid C string for the call.
    unsafe { setopt(h, OPT_URL, login.as_ptr() as usize, 0) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::KV_FILE.path(&dir)).unwrap(),
        r#"{"motd":"hello"}"#
    );
    // Sign-in holds no title data: its answer isn't even held.
    answer(h, br#"{"access_token":"made-up"}"#);
    assert!(
        crate::sys::lock(&STATE.calls)
            .by_handle
            .get(&h)
            .is_some_and(|c| !c.harvest && c.got.is_empty())
    );
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };

    // Another host isn't watched.
    let h = 0x7E57_0003;
    start(h, "https://other.example.test/config/v2/kv");
    answer(h, br#"{"kvs":{"motd":"other"}}"#);
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::KV_FILE.path(&dir)).unwrap(),
        r#"{"motd":"hello"}"#
    );

    // curl_easy_reset ends the handle's call.
    let h = 0x7E57_0004;
    start(h, "https://api.example.test/session/v1/regions");
    answer(
        h,
        br#"{"regions":[{"region_id":"eu","ping_host":"x"}],"cursor":0}"#,
    );
    assert!(!crate::rallyhere::config::REGIONS_FILE.path(&dir).exists());
    let slot_before = *crate::sys::lock(&STATE.calls)
        .slots
        .get(&h)
        .expect("slot before reset");
    // SAFETY: `fake_reset` accepts any synthetic handle ID in tests.
    unsafe { reset(h) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::REGIONS_FILE.path(&dir)).unwrap(),
        r#"[{"region_id":"eu"}]"#
    );
    {
        let calls = crate::sys::lock(&STATE.calls);
        assert!(!calls.slots.contains_key(&h));
    }
    assert!(crate::sys::lock(&slot_before.write).wrapped());
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };

    // A POST to a read-only route isn't taken; CURLOPT_HTTPGET makes the handle's call a GET again.
    let h = 0x7E57_0005;
    // SAFETY: `fake_setopt` accepts integer option values in tests.
    unsafe { setopt(h, OPT_POST, 1, 0) };
    start(h, "https://api.example.test/config/v2/kv");
    answer(h, br#"{"kvs":{"motd":"posted"}}"#);
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::KV_FILE.path(&dir)).unwrap(),
        r#"{"motd":"hello"}"#
    );
    let h = 0x7E57_0006;
    // SAFETY: `fake_setopt` accepts integer option values in tests.
    unsafe {
        setopt(h, OPT_POST, 1, 0);
        setopt(h, OPT_HTTPGET, 1, 0);
    }
    start(h, "https://api.example.test/config/v2/kv");
    assert_eq!(method(h), Some("GET"));
    answer(h, br#"{"kvs":{"motd":"again"}}"#);
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::KV_FILE.path(&dir)).unwrap(),
        r#"{"motd":"again"}"#
    );

    // A handle used again with only a new method: the GET that went out is over first,
    // and the PATCH that follows (same URL) is its own call.
    let h = 0x7E57_0007;
    start(h, "https://api.example.test/session/v1/template");
    answer(h, br#"{"templates":{"example_match":{"num_teams":2}}}"#);
    let patch = CString::new("PATCH").unwrap();
    custom(h, Some(&patch));
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::TEMPLATE_FILE.path(&dir)).unwrap(),
        r#"{"example_match":{"num_teams":2}}"#
    );
    assert_eq!(method(h), Some("PATCH"));
    answer(h, br#"{"templates":{"example_other":{}}}"#);
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };
    assert_eq!(
        std::fs::read_to_string(crate::rallyhere::config::TEMPLATE_FILE.path(&dir)).unwrap(),
        r#"{"example_match":{"num_teams":2}}"#,
        "a PATCH isn't taken"
    );

    // Turning a method option off goes back to the method the others make.
    let h = 0x7E57_0008;
    let delete = CString::new("delete").unwrap();
    custom(h, Some(&delete));
    assert_eq!(method(h), Some("DELETE"));
    custom(h, None);
    assert_eq!(method(h), Some("GET"));
    for (opt, m) in [
        (OPT_POST, "POST"),
        (OPT_NOBODY, "HEAD"),
        (OPT_UPLOAD, "PUT"),
    ] {
        // SAFETY: `fake_setopt` accepts integer option values in tests.
        unsafe { setopt(h, opt, 1, 0) };
        assert_eq!(method(h), Some(m));
        // SAFETY: `fake_setopt` accepts integer option values in tests.
        unsafe { setopt(h, opt, 0, 0) };
        assert_eq!(method(h), Some("GET"));
    }
    // SAFETY: `fake_setopt` accepts integer option values in tests.
    unsafe { setopt(h, OPT_UPLOAD, 1, 0) };
    custom(h, Some(&patch));
    assert_eq!(method(h), Some("PATCH"), "a custom request wins");
    // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
    unsafe { cleanup(h) };

    // CURLOPT_POSTFIELDS / CURLOPT_COPYPOSTFIELDS imply POST unless a custom request overrides it.
    let body = CString::new("{}").unwrap();
    for opt in [OPT_POSTFIELDS, OPT_COPYPOSTFIELDS] {
        let h = 0x7E57_0009;
        // SAFETY: `body` is a valid C string for the call.
        unsafe { setopt(h, opt, body.as_ptr() as usize, 0) };
        assert_eq!(method(h), Some("POST"));
        custom(h, Some(&patch));
        assert_eq!(method(h), Some("PATCH"));
        custom(h, None);
        assert_eq!(method(h), Some("POST"));
        // SAFETY: `fake_setopt` accepts integer option values in tests.
        unsafe { setopt(h, OPT_HTTPGET, 1, 0) };
        assert_eq!(method(h), Some("GET"));
        // SAFETY: `fake_cleanup` accepts any synthetic handle ID in tests.
        unsafe { cleanup(h) };
    }

    let list = |d: &std::path::Path| -> Vec<String> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    };
    let mut apis = list(&dir);
    apis.sort();
    assert_eq!(apis, ["config", "session"]);
    let mut names: Vec<String> = apis
        .iter()
        .flat_map(|a| {
            list(&dir.join(a))
                .into_iter()
                .map(move |n| format!("{a}/{n}"))
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "config/kv.json",
            "session/regions.json",
            "session/template.json"
        ],
        "each in the folder of its API"
    );

    crate::rallyhere::harvest::TEST.with(|t| *t.borrow_mut() = None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn checked_slice_len_rejects_overflow_and_isize_max() {
    assert_eq!(checked_slice_len(1, 0), Some(0));
    assert_eq!(checked_slice_len(4, 16), Some(64));
    assert_eq!(
        checked_slice_len(1, isize::MAX as usize),
        Some(isize::MAX as usize)
    );
    assert_eq!(checked_slice_len(1, (isize::MAX as usize) + 1), None);
    assert_eq!(checked_slice_len(usize::MAX, 2), None);
}

#[test]
fn try_reserve_slot_enforces_cap() {
    let counter = std::sync::atomic::AtomicUsize::new(0);
    assert!(try_reserve_slot(&counter, 2));
    assert!(try_reserve_slot(&counter, 2));
    assert!(!try_reserve_slot(&counter, 2));
    assert_eq!(counter.load(Ordering::Relaxed), 2);
}

#[test]
fn curl_state_try_claim_copy_reclaims_released_slots_out_of_order() {
    let state = CurlState::new();
    let slots: Vec<usize> = (0..COPIES_MAX)
        .filter_map(|_| state.try_claim_copy())
        .collect();
    assert_eq!(slots, (0..COPIES_MAX).collect::<Vec<_>>());
    assert_eq!(state.try_claim_copy(), None);

    // Releasing an earlier slot makes it reusable even while later slots stay occupied.
    state.copies[1].occupied.store(false, Ordering::Release);
    assert_eq!(state.try_claim_copy(), Some(1));
    assert_eq!(state.try_claim_copy(), None);
}

#[test]
fn copy_can_reclaim_rejects_slot_with_populated_what() {
    let copy = Copy::new();
    assert!(copy.can_reclaim());
    let _ = copy.what.set((Kind::XCurl, "XCurl.dll".into()));
    assert!(!copy.can_reclaim());
}
