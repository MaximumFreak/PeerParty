use super::*;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;

#[test]
fn second_copy_of_a_hooked_sdk_is_left_untouched() {
    let mut attached = HashMap::new();
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::SteamApi,
            0x1000,
            r"C:\game\steam_api64.dll",
            false
        ),
        None
    );
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::SteamApi,
            0x1000,
            r"C:\game\steam_api64.dll",
            true
        ),
        None
    );
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::SteamApi,
            0x2000,
            r"C:\game\wrapper\steam_api64.dll",
            false
        )
        .as_deref(),
        Some(r"C:\game\steam_api64.dll")
    );
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::SteamApi,
            0x2000,
            r"C:\game\wrapper\steam_api64.dll",
            true
        )
        .as_deref(),
        Some(r"C:\game\steam_api64.dll")
    );
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::Eos,
            0x3000,
            r"C:\game\EOSSDK-Win64-Shipping.dll",
            true
        ),
        None
    );
    // Unloading an unrelated module keeps the hooked one; unloading the hooked one frees it.
    release_attached_sdk(&mut attached, 0x2000);
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::SteamApi,
            0x4000,
            r"C:\game\steam_api64.dll",
            false
        )
        .as_deref(),
        Some(r"C:\game\steam_api64.dll")
    );
    release_attached_sdk(&mut attached, 0x1000);
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::SteamApi,
            0x4000,
            r"C:\game\steam_api64.dll",
            true
        ),
        None
    );
    assert_eq!(
        claim_sdk(
            &mut attached,
            sdk::Sdk::Eos,
            0x5000,
            r"C:\game\other\EOSSDK-Win64-Shipping.dll",
            false
        )
        .as_deref(),
        Some(r"C:\game\EOSSDK-Win64-Shipping.dll")
    );
    assert!(!single_instance_sdk(sdk::Sdk::SteamClient));
    assert!(!single_instance_sdk(sdk::Sdk::PlayFabCore));
    assert!(single_instance_sdk(sdk::Sdk::SteamApi));
}

/// A module the loader names without a file name gets its path's last part, split
/// at either slash (Wine paths).
#[test]
fn a_module_without_a_name_takes_its_paths() {
    assert_eq!(
        file_name("steam_api64.dll".into(), r"C:\x\other.dll"),
        "steam_api64.dll"
    );
    assert_eq!(
        file_name(String::new(), r"Z:\home\me\Game\sdk.dll"),
        "sdk.dll"
    );
    assert_eq!(
        file_name(String::new(), r"Z:\home/me/Game/sdk.dll"),
        "sdk.dll"
    );
    assert_eq!(file_name(String::new(), "/home/me/Game/sdk.dll"), "sdk.dll");
    assert_eq!(file_name(String::new(), ""), "");
}

#[test]
fn installs_hooks_on_real_sdk_images() {
    // Maps the DLL without running its DllMain, then hooks the real prologues.
    // The functions are not called: unresolved imports would crash. Steam's client
    // DLL is checked where Steam is installed; PPTEST_SDK_DLLS (PPTEST_SDK_DLLS_X86 for
    // a 32-bit build) adds SDK DLLs copied from games you have installed, separated by `;`, each
    // of which must be recognised as an SDK.
    const DONT_RESOLVE: u32 = 0x1;
    #[cfg(target_arch = "x86")]
    let client = r"C:\Program Files (x86)\Steam\steamclient.dll";
    #[cfg(target_arch = "x86_64")]
    let client = r"C:\Program Files (x86)\Steam\steamclient64.dll";
    let listed = std::env::var(if cfg!(target_arch = "x86") {
        "PPTEST_SDK_DLLS_X86"
    } else {
        "PPTEST_SDK_DLLS"
    })
    .unwrap_or_default();
    let mut cases: Vec<(String, Option<sdk::Sdk>)> =
        vec![(client.to_string(), Some(sdk::Sdk::SteamClient))];
    cases.extend(
        listed
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| (s.to_string(), None)),
    );
    // Earlier runs' copies (made over ten minutes ago: a run going now may be about to
    // load its own) go, unless a process still has one loaded.
    let old = |e: &std::fs::DirEntry| {
        e.metadata()
            .and_then(|m| m.created())
            .is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 600))
    };
    for e in std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        if e.file_name()
            .to_string_lossy()
            .starts_with("peerparty-probe-")
            && old(&e)
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let mut ran = 0;
    for (path, expect) in &cases {
        let path = path.as_str();
        if !Path::new(path).is_file() {
            assert!(expect.is_some(), "PPTEST_SDK_DLLS: {path} isn't a file");
            continue;
        }
        ran += 1;
        let file_name = Path::new(path).file_name().unwrap();
        // This process's own copy: a loaded DLL can't be overwritten, and another
        // test run (the 32-bit one, a second checkout) may have its copy loaded now.
        let copy = std::env::temp_dir().join(format!(
            "peerparty-probe-{}-{ran}-{}",
            std::process::id(),
            file_name.to_string_lossy()
        ));
        std::fs::copy(path, &copy).unwrap_or_else(|e| panic!("copy {path}: {e}"));
        let wide: Vec<u16> = OsStr::new(&copy).encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path to a copied DLL mapped with `DONT_RESOLVE`.
        let base = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), DONT_RESOLVE) };
        assert!(
            !base.is_null(),
            "{path}: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: `base` is a valid non-null module handle loaded above.
        let table = unsafe { pe::exports(base.cast()).unwrap() };
        let names: Vec<&str> = table.code.iter().map(|e| e.name.as_str()).collect();
        let found = sdk::identify(names);
        assert!(
            found.is_some() && (expect.is_none() || found == *expect),
            "{path}: {found:?}"
        );
        let expect = found.unwrap();
        let typed = crate::steam::attach(expect, &table.code);
        let summary = crate::sys::hook::install(&table.code, &typed.skip, None);
        let ok = summary.hooked + typed.hooked;
        assert!(
            ok > 20,
            "{path} hooked {ok} failed {} {:?}",
            summary.failed,
            summary.samples
        );
        assert!(
            summary.failed * 5 < ok.max(1),
            "{path} too many failures ({}/{}) {:?}",
            summary.failed,
            ok,
            summary.samples
        );
        if matches!(expect, sdk::Sdk::SteamApi | sdk::Sdk::SteamClient) {
            assert!(
                typed.hooked > 0,
                "{path} typed hooks did not install: failed {:?}",
                summary.samples
            );
        }
    }
    if ran == 0 {
        crate::skip("no SDK image to probe: no Steam client here and PPTEST_SDK_DLLS names none");
    }
}

#[test]
fn find_plugin_dll_dir_handles_semicolon_paths() {
    let base = std::env::temp_dir().join(format!("peerparty-semi-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let normal_dir = base.join("normal_game");
    let normal_arch =
        normal_dir
            .join("App_Data")
            .join("Plugins")
            .join(if cfg!(target_pointer_width = "64") {
                "x86_64"
            } else {
                "x86"
            });
    std::fs::create_dir_all(&normal_arch).unwrap();
    assert_eq!(find_plugin_dll_dir(&normal_dir.join("App.exe")), None);

    let semi_dir = base.join("escaped;folder;game");
    let semi_plugins = semi_dir.join("App_Data").join("Plugins");
    std::fs::create_dir_all(&semi_plugins).unwrap();
    assert_eq!(
        find_plugin_dll_dir(&semi_dir.join("App.exe")),
        Some(semi_plugins.clone())
    );

    let semi_arch = semi_plugins.join(if cfg!(target_pointer_width = "64") {
        "x86_64"
    } else {
        "x86"
    });
    std::fs::create_dir_all(&semi_arch).unwrap();
    assert_eq!(
        find_plugin_dll_dir(&semi_dir.join("App.exe")),
        Some(semi_arch.clone())
    );

    let dummy_dll = semi_arch.join("native_plugin.dll");
    std::fs::write(&dummy_dll, b"").unwrap();
    assert_eq!(
        resolve_plugin_dll(&semi_arch, "native_plugin"),
        Some(dummy_dll.clone())
    );
    assert_eq!(
        resolve_plugin_dll(&semi_arch, "native_plugin.dll"),
        Some(dummy_dll)
    );
    assert_eq!(
        resolve_plugin_dll(&semi_arch, "sub\\native_plugin.dll"),
        None
    );
    assert_eq!(
        resolve_plugin_dll(&semi_arch, "C:\\native_plugin.dll"),
        None
    );
    assert_eq!(resolve_plugin_dll(&semi_arch, "missing"), None);
    assert!(is_system32_only_search(LOAD_LIBRARY_SEARCH_SYSTEM32));
    assert!(!is_system32_only_search(
        LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS
    ));
    assert!(!is_system32_only_search(0));
    let _ = std::fs::remove_dir_all(&base);
}
