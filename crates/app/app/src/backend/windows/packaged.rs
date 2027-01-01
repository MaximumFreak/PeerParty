//! Microsoft Store / Xbox app (GDK) games. They're MSIX packages: started like any
//! program they fail or quit, because they need their package identity, and their
//! package's entry point is `GameLaunchHelper.exe`, which then starts the real game.
//!
//! So PeerParty starts them the documented way for packaged apps:
//!
//! 1. `IPackageDebugSettings::EnableDebugging(<package>, "peerparty.exe --attach", env)`:
//!    Windows will start the package's next process suspended and run that command with
//!    `-p <pid> -tid <thread>` appended, with PeerParty's variables (`env`) in the game's
//!    environment.
//! 2. `IApplicationActivationManager::ActivateApplication(<family>!<app id>)` starts it,
//!    as the Xbox app would. `DisableDebugging` follows at once, so starting the game
//!    any other way afterwards is untouched.
//! 3. `peerparty --attach -p … -tid …` (a second copy of peerparty.exe, run by Windows)
//!    injects the hook into the suspended helper and resumes it. The hook follows the
//!    helper into the game it starts (hook/src/child.rs).
//! 4. This copy finds the game's process (the `Executable` MicrosoftGame.config names),
//!    hosts the overlay for it and waits for it to exit.
//!
//! Package names come from the install folder's appxmanifest.xml (Identity, Application
//! Id); the full and family names are computed by Windows (`PackageFullNameFromId`).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;

use super::{Guid, vcall, wide};

pub struct Package {
    pub full_name: String,
    pub aumid: String,
    /// The game's own program (MicrosoftGame.config's Executable), not the helper.
    pub game: PathBuf,
}

use peerparty_scan::xml_config::{
    attr, executables, main_program, read_config, read_xml, tag, tags,
};

/// The package a program belongs to, if it's installed as one (an appxmanifest.xml in
/// one of its folders).
pub fn find(exe: &Path) -> Option<Package> {
    let content = exe
        .ancestors()
        .skip(1)
        .find(|d| d.join("appxmanifest.xml").is_file())?
        .to_path_buf();
    let manifest = read_xml(&content.join("appxmanifest.xml"))?;
    let identity = tag(&manifest, "Identity")?;
    let name = attr(identity, "Name")?;
    let publisher = attr(identity, "Publisher")?;
    let version = attr(identity, "Version").unwrap_or_else(|| "0.0.0.0".into());
    let arch = attr(identity, "ProcessorArchitecture").unwrap_or_else(|| "x64".into());
    // Part of the full name when present (often "Base").
    let resource = attr(identity, "ResourceId").unwrap_or_default();
    let config = read_config(&content).unwrap_or_default();
    let (game, app_id) = pick(exe, &content, &config, &manifest)?;
    let (full_name, family) = names(&name, &publisher, &version, &arch, &resource)?;
    let installed_path = registered_path(&full_name)?;
    if !same_package_dir(&installed_path, &content) {
        return None;
    }
    Some(Package {
        full_name,
        aumid: format!("{family}!{app_id}"),
        game,
    })
}

/// Returns the registered install path for `full_name` for this user, or `None` if it is
/// not registered as an installed MSIX/AppX package. Unpackaged WinGDK copies may carry
/// an `appxmanifest.xml` on disk without being registered and must launch as Win32.
fn registered_path(full_name: &str) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows_sys::Win32::Storage::Packaging::Appx::GetPackagePathByFullName;
    let w = wide(full_name);
    let mut len: u32 = 0;
    // SAFETY: `w` is a null-terminated UTF-16 string; passing `len = 0` and a null
    // output buffer queries package registration and required length without writing.
    let rc = unsafe { GetPackagePathByFullName(w.as_ptr(), &mut len, std::ptr::null_mut()) };
    if rc != ERROR_SUCCESS && rc != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    if len == 0 {
        return Some(PathBuf::new());
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `w` is null-terminated and `buf` has capacity for `len` UTF-16 code units.
    let rc = unsafe { GetPackagePathByFullName(w.as_ptr(), &mut len, buf.as_mut_ptr()) };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let end = (len as usize).saturating_sub(1).min(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(
        buf.get(..end).unwrap_or(&buf),
    )))
}

/// Whether `content` (the folder containing `appxmanifest.xml`) matches the registered
/// package's install path. When either path cannot be canonicalized (for example due to
/// `WindowsApps` ACLs), returns `true` so legitimate Store installs are not rejected.
fn same_package_dir(registered: &Path, content: &Path) -> bool {
    if registered.as_os_str().is_empty() {
        return true;
    }
    let (Ok(reg), Ok(cur)) = (
        std::fs::canonicalize(registered),
        std::fs::canonicalize(content),
    ) else {
        return true;
    };
    reg.to_string_lossy()
        .eq_ignore_ascii_case(&cur.to_string_lossy())
}

/// The program a launch of `exe` runs and the Application that starts it. A package can
/// list several programs (each its own Application, matched by Id); `exe` is one of them,
/// or else (the launch helper, a tool) the package's main one.
fn pick(exe: &Path, content: &Path, config: &str, manifest: &str) -> Option<(PathBuf, String)> {
    let programs = executables(config);
    let wanted = exe.to_string_lossy();
    let listed = programs.iter().find(|(n, _)| {
        content
            .join(n)
            .to_string_lossy()
            .eq_ignore_ascii_case(&wanted)
    });
    let main = main_program(config);
    let chosen = listed.or_else(|| programs.iter().find(|(n, _)| Some(n) == main.as_ref()));
    let apps: Vec<String> = tags(manifest, "Application")
        .into_iter()
        .filter_map(|t| attr(t, "Id"))
        .collect();
    let app = chosen
        .and_then(|(_, id)| id.as_ref())
        .and_then(|id| apps.iter().find(|a| a.eq_ignore_ascii_case(id)))
        .or(apps.first())?
        .clone();
    let game = chosen
        .map(|(n, _)| content.join(n))
        .unwrap_or_else(|| exe.to_path_buf());
    if programs.len() > 1 {
        let how = if listed.is_some() {
            "the one picked"
        } else {
            "the package's main one, as the one picked isn't listed"
        };
        crate::launch::shell_note(&format!(
            "package lists {} programs; starting {} through app {app} ({how})",
            programs.len(),
            game.display()
        ));
    }
    Some((game, app))
}

/// The package's full and family names, as Windows computes them.
fn names(
    name: &str,
    publisher: &str,
    version: &str,
    arch: &str,
    resource: &str,
) -> Option<(String, String)> {
    use windows_sys::Win32::Storage::Packaging::Appx::{
        PACKAGE_ID, PACKAGE_VERSION, PACKAGE_VERSION_0, PackageFamilyNameFromId,
        PackageFullNameFromId,
    };
    let mut parts = version
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0) & 0xffff);
    let packed = (parts.next().unwrap_or(0) << 48)
        | (parts.next().unwrap_or(0) << 32)
        | (parts.next().unwrap_or(0) << 16)
        | parts.next().unwrap_or(0);
    let arch = if arch.eq_ignore_ascii_case("x86") {
        0
    } else if arch.eq_ignore_ascii_case("arm") {
        5
    } else if arch.eq_ignore_ascii_case("neutral") {
        11
    } else if arch.eq_ignore_ascii_case("arm64") {
        12
    } else {
        9
    };
    let (n, p, r) = (wide(name), wide(publisher), wide(resource));
    let id = PACKAGE_ID {
        reserved: 0,
        processorArchitecture: arch,
        version: PACKAGE_VERSION {
            Anonymous: PACKAGE_VERSION_0 { Version: packed },
        },
        name: n.as_ptr() as *mut u16,
        publisher: p.as_ptr() as *mut u16,
        resourceId: if resource.is_empty() {
            std::ptr::null_mut()
        } else {
            r.as_ptr() as *mut u16
        },
        publisherId: std::ptr::null_mut(),
    };
    let get = |f: unsafe extern "system" fn(
        *const PACKAGE_ID,
        *mut u32,
        windows_sys::core::PWSTR,
    ) -> u32| {
        let mut buf = vec![0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: `id` references live UTF-16 buffers (`n`, `p`, `r`), and `buf` has capacity `len`.
        (unsafe { f(&id, &mut len, buf.as_mut_ptr()) } == 0).then(|| {
            let end = (len as usize).saturating_sub(1).min(buf.len());
            String::from_utf16_lossy(buf.get(..end).unwrap_or(&buf))
        })
    };
    Some((get(PackageFullNameFromId)?, get(PackageFamilyNameFromId)?))
}

const CLSID_PACKAGE_DEBUG_SETTINGS: Guid = Guid(
    0xB1AEC16F,
    0x2383,
    0x4852,
    [0xB0, 0xE9, 0x8F, 0x0B, 0x1D, 0xC6, 0x6B, 0x4D],
);
const IID_IPACKAGE_DEBUG_SETTINGS: Guid = Guid(
    0xF27C3930,
    0x8029,
    0x4AD1,
    [0x94, 0xE3, 0x3D, 0xBA, 0x41, 0x78, 0x10, 0xC1],
);
const CLSID_APPLICATION_ACTIVATION_MANAGER: Guid = Guid(
    0x45BA127D,
    0x10A8,
    0x46EA,
    [0x8A, 0xB7, 0x56, 0xEA, 0x90, 0x78, 0x94, 0x3C],
);
const IID_IAPPLICATION_ACTIVATION_MANAGER: Guid = Guid(
    0x2e941141,
    0x7f97,
    0x4756,
    [0xba, 0x1d, 0x9d, 0xec, 0xde, 0x89, 0x4a, 0x3d],
);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PackagedError(pub String);

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            use windows_sys::Win32::System::Com::CoUninitialize;
            // SAFETY: Paired with a successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn init_com() -> ComGuard {
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    // SAFETY: `pvReserved` is null and `COINIT_APARTMENTTHREADED` initializes COM for this thread.
    let init_hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    ComGuard(init_hr >= 0)
}

fn create(clsid: &Guid, iid: &Guid, _com: &ComGuard) -> Result<usize, PackagedError> {
    use windows_sys::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    let mut obj = std::ptr::null_mut();
    // SAFETY: `clsid` and `iid` are valid 16-byte `Guid` references matching Win32 `GUID` layout,
    // and `obj` is a valid writable output pointer.
    let hr = unsafe {
        CoCreateInstance(
            clsid as *const Guid as *const _,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            iid as *const Guid as *const _,
            &mut obj,
        )
    };
    if hr < 0 || obj.is_null() {
        return Err(PackagedError(format!("CoCreateInstance failed ({hr:#x})")));
    }
    Ok(obj as usize)
}

/// Starts the package with PeerParty injected (steps 1-3 above). Returns the helper's
/// process id.
pub fn start(
    pkg: &Package,
    peerparty: &Path,
    args: &str,
    env: &[(String, String)],
) -> Result<u32, PackagedError> {
    let com = init_com();
    let debug = create(
        &CLSID_PACKAGE_DEBUG_SETTINGS,
        &IID_IPACKAGE_DEBUG_SETTINGS,
        &com,
    )?;
    let command = wide(format!("\"{}\" --attach", peerparty.display()));
    let mut block: Vec<u16> = Vec::new();
    let env_ptr = if env.is_empty() {
        std::ptr::null()
    } else {
        for (k, v) in env {
            block.extend(OsStr::new(&format!("{k}={v}")).encode_wide());
            block.push(0);
        }
        block.push(0);
        block.as_ptr()
    };
    let full = wide(&pkg.full_name);
    let hr = vcall!(
        debug,
        3,
        fn(*const u16, *const u16, *const u16) -> i32,
        full.as_ptr(),
        command.as_ptr(),
        env_ptr
    );
    if hr < 0 {
        vcall!(debug, 2, fn() -> u32);
        return Err(PackagedError(format!(
            "couldn't arrange for peerparty to start with {} ({hr:#x}); is it installed?",
            pkg.full_name
        )));
    }
    let result = (|| {
        let manager = create(
            &CLSID_APPLICATION_ACTIVATION_MANAGER,
            &IID_IAPPLICATION_ACTIVATION_MANAGER,
            &com,
        )?;
        let aumid = wide(&pkg.aumid);
        let arguments = wide(args);
        let mut pid = 0u32;
        let hr = vcall!(
            manager,
            3,
            fn(*const u16, *const u16, u32, *mut u32) -> i32,
            aumid.as_ptr(),
            arguments.as_ptr(),
            0,
            &mut pid
        );
        vcall!(manager, 2, fn() -> u32);
        if hr < 0 {
            return Err(PackagedError(format!(
                "starting {} failed ({hr:#x})",
                pkg.aumid
            )));
        }
        Ok(pid)
    })();
    vcall!(debug, 4, fn(*const u16) -> i32, full.as_ptr());
    vcall!(debug, 2, fn() -> u32);
    result
}

/// The game's process once the helper has started it (by its program's path), waiting up
/// to two minutes; the helper's own process when it never appears.
pub fn wait_for_game(pkg: &Package, helper: u32) -> Option<(HANDLE, u32)> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    let want = pkg.game.to_string_lossy();
    let want_utf16: Vec<u16> = want.encode_utf16().collect();
    let mut pids = Vec::with_capacity(4096);
    let mut buf = [0u16; 1024];
    // Fast path: when Windows launched the game directly (no launch helper), skip
    // full-system `EnumProcesses` scanning.
    if helper != 0 && image_matches(helper, &want_utf16, &want, &mut buf) {
        // SAFETY: `OpenProcess` takes plain integer access flags and PID; result is null-checked.
        let h = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                helper,
            )
        };
        if !h.is_null() {
            return Some((h, helper));
        }
    }
    let started = Instant::now();
    let deadline = started + Duration::from_secs(120);
    let mut checked: HashSet<u32> = HashSet::new();
    let mut live: HashSet<u32> = HashSet::new();
    while Instant::now() < deadline {
        if processes(&mut pids) {
            live.clear();
            live.extend(pids.iter().copied());
            checked.retain(|pid| live.contains(pid));
            for &pid in &pids {
                if checked.contains(&pid) {
                    continue;
                }
                // The process started may be the game itself (no launch helper in between):
                // then it's the one, not one to pass over.
                if image_matches(pid, &want_utf16, &want, &mut buf) {
                    // SAFETY: `OpenProcess` takes plain integer access flags and PID; result is null-checked.
                    let h = unsafe {
                        OpenProcess(
                            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                            0,
                            pid,
                        )
                    };
                    if !h.is_null() {
                        return Some((h, pid));
                    }
                }
                checked.insert(pid);
            }
        }
        let elapsed = started.elapsed();
        let sleep_for = if elapsed < Duration::from_secs(1) {
            Duration::from_millis(25)
        } else if elapsed < Duration::from_secs(3) {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(250)
        };
        std::thread::sleep(sleep_for);
    }
    // SAFETY: `OpenProcess` takes plain integer access flags and `helper` PID; result is null-checked.
    let h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            helper,
        )
    };
    (!h.is_null()).then_some((h, helper))
}

fn processes(pids: &mut Vec<u32>) -> bool {
    use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
    if pids.len() < 4096 {
        pids.resize(4096, 0);
    }
    loop {
        let mut got = 0u32;
        let bytes = (pids.len() * std::mem::size_of::<u32>()) as u32;
        // SAFETY: `pids` is writable for `bytes` bytes and `got` is a valid out-param.
        if unsafe { EnumProcesses(pids.as_mut_ptr(), bytes, &mut got) } == 0 {
            pids.clear();
            return false;
        }
        if got < bytes || pids.len() >= 65_536 {
            pids.truncate(got as usize / std::mem::size_of::<u32>());
            return true;
        }
        let next = (pids.len() * 2).min(65_536);
        pids.resize(next, 0);
    }
}

fn utf16_path_matches(path: &[u16], want_utf16: &[u16], want_str: &str) -> bool {
    if path.iter().any(|&u| u >= 128) || want_utf16.iter().any(|&u| u >= 128) {
        return String::from_utf16_lossy(path).eq_ignore_ascii_case(want_str);
    }
    path.len() == want_utf16.len()
        && path
            .iter()
            .zip(want_utf16)
            .all(|(&a, &b)| (a as u8).eq_ignore_ascii_case(&(b as u8)))
}

fn image_matches(pid: u32, want_utf16: &[u16], want_str: &str, buf: &mut [u16; 1024]) -> bool {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    // SAFETY: `OpenProcess` takes plain scalar arguments; `h` is null-checked and closed once.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut len = buf.len() as u32;
    // SAFETY: `h` is open with `PROCESS_QUERY_LIMITED_INFORMATION` and `buf` has capacity `len`.
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) } != 0;
    // SAFETY: `h` is owned by this function and closed once.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    ok && buf
        .get(..len as usize)
        .is_some_and(|p| utf16_path_matches(p, want_utf16, want_str))
}

fn should_hide_xlive_attach(process: windows_sys::Win32::Foundation::HANDLE) -> bool {
    use peerparty_protocol::env as penv;
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
    let network = std::env::var(penv::NETWORK).ok();
    let skip = std::env::var(penv::SKIP).ok();
    if !crate::backend::windows::should_hide_xlive_env(
        std::env::var_os(penv::ACTIVE).is_some(),
        network.as_deref(),
        skip.as_deref(),
    ) {
        return false;
    }
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `process` is a live process handle opened by caller and `buf` has capacity `len`.
    if unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) } == 0 {
        return false;
    }
    let img = String::from_utf16_lossy(buf.get(..len as usize).unwrap_or(&buf));
    // This launcher is x64 and the target is WOW64 x86, so only SysWOW64 is loadable by it.
    let sys_root =
        std::env::var_os("SystemRoot").unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    let path = std::env::var_os("PATH");
    !crate::backend::windows::xlive_on_disk_at(
        Path::new(&img),
        None,
        Path::new(&sys_root),
        false,
        path.as_deref(),
    )
}

/// `--attach -p <pid> -tid <tid>`: Windows runs this for a packaged game's first
/// process (`start()` above), and the hook runs it for a child of the other bitness,
/// which it can't inject itself (a 32-bit starter of a 64-bit game). Inject and resume it.
pub fn attach(args: &[String]) -> Result<u32, PackagedError> {
    use windows_sys::Win32::System::Threading::*;
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse::<u32>().ok())
    };
    let (pid, tid) = (
        value("-p").ok_or_else(|| PackagedError("no -p".to_string()))?,
        value("-tid").ok_or_else(|| PackagedError("no -tid".to_string()))?,
    );
    // SAFETY: `OpenProcess` takes plain integer flags and PID; result is null-checked below.
    let process = unsafe { OpenProcess(PROCESS_ALL_ACCESS, 0, pid) };
    // SAFETY: `OpenThread` takes plain integer flags and TID; result is null-checked below.
    let thread = unsafe { OpenThread(THREAD_ALL_ACCESS, 0, tid) };
    if process.is_null() || thread.is_null() {
        let e = std::io::Error::last_os_error();
        for h in [process, thread] {
            if !h.is_null() {
                // SAFETY: `h` is non-null and owned by this function.
                unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
            }
        }
        return Err(PackagedError(format!("couldn't open process {pid}: {e}")));
    }
    let (mut machine, mut native) = (0u16, 0u16);
    // SAFETY: `process` is valid and `machine`/`native` are valid writable out-params.
    if unsafe { IsWow64Process2(process, &mut machine, &mut native) } == 0 {
        let e = std::io::Error::last_os_error();
        // SAFETY: Both handles were opened above and are closed exactly once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(thread);
            windows_sys::Win32::Foundation::CloseHandle(process);
        }
        return Err(PackagedError(format!(
            "couldn't query process architecture for {pid}: {e}"
        )));
    }
    let x86 = match machine {
        0x014c => true,
        0 | 0x8664 => false,
        other => {
            // SAFETY: Both handles were opened above and are closed exactly once.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(thread);
                windows_sys::Win32::Foundation::CloseHandle(process);
            }
            return Err(PackagedError(format!(
                "unsupported process architecture {other:#x} for {pid}"
            )));
        }
    };
    let pi = PROCESS_INFORMATION {
        hProcess: process,
        hThread: thread,
        dwProcessId: pid,
        dwThreadId: tid,
    };
    let hide_xlive = x86 && should_hide_xlive_attach(process);
    // SAFETY: `pi` contains valid suspended process/thread handles opened with full access above.
    let result = crate::hooks::extract(x86)
        .map_err(|e| PackagedError(e.to_string()))
        .and_then(|dll| unsafe {
            if x86 {
                super::wow64::inject(&pi, &dll, hide_xlive)
                    .map_err(|e| PackagedError(e.to_string()))
            } else {
                super::launch::inject_x64(&pi, &dll).map_err(|e| PackagedError(e.to_string()))
            }
        });
    // The hook's child following (hook/src/child.rs) asks for this when the program
    // that started the child wanted it suspended. Do not resume if injection failed.
    if result.is_ok() && !args.iter().any(|a| a == "--keep-suspended") {
        // SAFETY: `thread` is still open and valid until closed immediately below.
        unsafe { ResumeThread(thread) };
    }
    // SAFETY: Both handles were opened above and are closed exactly once.
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(thread);
        windows_sys::Win32::Foundation::CloseHandle(process);
    }
    result.map(|_| 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_follow_windows_rules() {
        // A known package: Microsoft's Windows Terminal (publisher id 8wekyb3d8bbwe).
        let (full, family) = names(
            "Microsoft.WindowsTerminal",
            "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
            "1.21.3231.0",
            "x64",
            "",
        )
        .unwrap();
        assert_eq!(family, "Microsoft.WindowsTerminal_8wekyb3d8bbwe");
        assert_eq!(
            full,
            "Microsoft.WindowsTerminal_1.21.3231.0_x64__8wekyb3d8bbwe"
        );
        // A GDK-style package.
        let (full, _) = names("Contoso.SampleGame", "CN=Contoso", "1.4.6.0", "x64", "").unwrap();
        assert_eq!(full, "Contoso.SampleGame_1.4.6.0_x64__h91ms92gdsmmt");
        // One with a resource id (Identity has ResourceId="Base").
        let (full, _) = names(
            "Fabrikam.578840CD64788",
            "CN=Fabrikam",
            "1.124.4948.0",
            "x64",
            "Base",
        )
        .unwrap();
        assert_eq!(
            full,
            "Fabrikam.578840CD64788_1.124.4948.0_x64_Base_rf71fm6tkk4qe"
        );
    }

    #[test]
    fn attributes_are_read_by_whole_name() {
        let t = r#"<Identity xName="no" Name="Contoso.Game" Publisher="CN=Contoso" Version="1.0.0.0" Broken="x"#;
        assert_eq!(attr(t, "Name").as_deref(), Some("Contoso.Game"));
        assert_eq!(attr(t, "Publisher").as_deref(), Some("CN=Contoso"));
        assert_eq!(attr(t, "Missing"), None);
        assert_eq!(attr(t, "Broken"), None);
        assert_eq!(
            attr(r#"<Application Id="App""#, "Id").as_deref(),
            Some("App")
        );
    }

    // A package with a campaign and a multiplayer program, each its own Application, the
    // tags broken after their names.
    const TWO_PROGRAMS: &str = "<ExecutableList>\n  <Executable\n    Name=\"solo.exe\"\n    Id=\"GameSolo\" />\n  <Executable\n    Name=\"bin/versus.exe\"\n    Id=\"GameVersus\" />\n</ExecutableList>\n<DesktopRegistration>\n  <MultiplayerProtocol\n    Executable=\"bin/versus.exe\">true</MultiplayerProtocol>\n</DesktopRegistration>";
    const TWO_APPS: &str = "<Applications>\n<Application Id=\"GameSolo\" Executable=\"GameLaunchHelper.exe\">\n</Application>\n<Application\n  Id=\"GameVersus\" Executable=\"GameLaunchHelper.exe\"></Application></Applications>";

    #[test]
    fn tags_end_at_any_whitespace_not_inside_longer_names() {
        assert_eq!(tags(TWO_PROGRAMS, "Executable").len(), 2);
        assert_eq!(tags(TWO_APPS, "Application").len(), 2);
        assert_eq!(
            tag("<Identity\r\n\tName=\"A\"/>", "Identity")
                .and_then(|t| attr(t, "Name"))
                .as_deref(),
            Some("A")
        );
    }

    #[test]
    fn the_main_program_is_the_multiplayer_one() {
        assert_eq!(
            main_program(TWO_PROGRAMS).as_deref(),
            Some(r"bin\versus.exe")
        );
        assert_eq!(
            main_program("<Executable Name=\"only.exe\" Id=\"Game\"/>").as_deref(),
            Some("only.exe")
        );
        // A MultiplayerProtocol naming no listed program is passed over.
        assert_eq!(main_program("<Executable Name=\"a.exe\"/><Executable Name=\"b.exe\"/><MultiplayerProtocol Executable=\"c.exe\">").as_deref(), Some("a.exe"));
        assert_eq!(main_program("<ExecutableList></ExecutableList>"), None);
    }

    #[test]
    fn each_program_starts_through_its_own_application() {
        let content = Path::new(r"C:\Games\Contoso\Content");
        let run = |exe: &str| pick(&content.join(exe), content, TWO_PROGRAMS, TWO_APPS).unwrap();
        assert_eq!(
            run("solo.exe"),
            (content.join("solo.exe"), "GameSolo".into())
        );
        assert_eq!(
            run(r"BIN\Versus.exe"),
            (content.join(r"bin\versus.exe"), "GameVersus".into())
        );
        // The launch helper (or anything not listed) starts the main program.
        assert_eq!(
            run("gamelaunchhelper.exe"),
            (content.join(r"bin\versus.exe"), "GameVersus".into())
        );
        // No config: the first Application, and the program as given.
        let helper = content.join("helper.exe");
        assert_eq!(
            pick(&helper, content, "", TWO_APPS).unwrap(),
            (helper, "GameSolo".into())
        );
    }

    #[test]
    #[ignore = "requires local C:\\XboxGames"]
    fn finds_installed_xbox_games() {
        // Only where the Xbox app has installed games (by default C:\XboxGames).
        let Ok(dir) = std::fs::read_dir(r"C:\XboxGames") else {
            return;
        };
        for e in dir.flatten() {
            let content = e.path().join("Content");
            let Some(exe) = std::fs::read_dir(&content).ok().and_then(|d| {
                d.flatten()
                    .map(|f| f.path())
                    .find(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
            }) else {
                continue;
            };
            if let Some(p) = find(&exe) {
                assert!(p.aumid.contains('!'), "{}", p.aumid);
                assert!(p.full_name.contains('_'), "{}", p.full_name);
            }
        }
    }

    #[test]
    fn unregistered_manifest_is_not_treated_as_packaged() {
        assert!(registered_path("Contoso.NotInstalled_1.0.0.0_x64__h91ms92gdsmmt").is_none());
        let tmp =
            std::env::temp_dir().join(format!("peerparty-packaged-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            tmp.join("appxmanifest.xml"),
            r#"<?xml version="1.0" encoding="utf-8"?>
<Package>
  <Identity Name="Contoso.NotInstalled" Publisher="CN=Contoso" Version="1.0.0.0" ProcessorArchitecture="x64" />
  <Applications>
    <Application Id="Game" Executable="GameLaunchHelper.exe" />
  </Applications>
</Package>"#,
        )
        .unwrap();
        let exe = tmp.join("game.exe");
        std::fs::write(&exe, b"").unwrap();
        assert!(find(&exe).is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn registered_path_mismatch_is_rejected() {
        let base = std::env::temp_dir().join(format!(
            "peerparty-packaged-dir-test-{}",
            std::process::id()
        ));
        let dir_a = base.join("store");
        let dir_b = base.join("copy");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        assert!(same_package_dir(&dir_a, &dir_a));
        assert!(same_package_dir(Path::new(""), &dir_a));
        assert!(!same_package_dir(&dir_a, &dir_b));
        // Unreadable / non-existent registered path falls back to true.
        assert!(same_package_dir(&base.join("missing"), &dir_a));

        let _ = std::fs::remove_dir_all(&base);
    }
}
