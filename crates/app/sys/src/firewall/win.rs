//! Windows-specific firewall rule reading, COM profile query, and elevated fix helpers.

use std::path::{Path, PathBuf};

use peerparty_rt::os::windows::{Guid, owner_and, wide};

use super::{
    ALL, DOMAIN, FirewallError, IMPORT, Outcome, PRIVATE, PUBLIC, Profiles, Rule, assess,
    expand_env, fix_script, on_public_network, parse, plan,
};

macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)*) => {{
        // SAFETY: `$obj` is a live `INetFwPolicy2` COM interface pointer with a valid vtable
        // containing `$slot` with the matching `extern "system"` signature.
        let vt = unsafe { *($obj as *const *const usize) };
        // SAFETY: `$slot` is within the `INetFwPolicy2` vtable bounds and its entry matches
        // the declared function pointer signature.
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
        // SAFETY: Caller passes valid arguments for the live COM method invocation.
        unsafe { f($obj $(, $arg)*) }
    }};
}

pub(super) const RULES_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";
const POLICY_RULES_KEY: &str = r"SOFTWARE\Policies\Microsoft\WindowsFirewall\FirewallRules";
const PROFILES_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy";

/// The start of the name of the pipe the elevated fix says why it failed on. The fix
/// runs hidden, so otherwise only its exit code would come back. A pipe the launcher
/// makes, not a file: an administrator writing to a file named on its command line could
/// be pointed at any file.
pub(super) const REPORT_PIPE: &str = r"\\.\pipe\peerparty-fix-";

/// Every firewall rule: the local store's, then Group Policy's.
pub fn rules() -> Vec<Rule> {
    let mut out = Vec::new();
    for (key, policy) in [(RULES_KEY, false), (POLICY_RULES_KEY, true)] {
        for (id, text) in reg_values(key) {
            if let Some(r) = parse(&id, &text, policy, &expand_env) {
                out.push(r);
            }
        }
    }
    out
}

/// The firewall's profiles, from `INetFwPolicy2` (or, failing that, the registry, with
/// every profile taken as in use).
pub fn profiles() -> Profiles {
    com_profiles().unwrap_or_else(|| {
        let mut enabled = 0;
        for (bit, name) in [
            (DOMAIN, "DomainProfile"),
            (PRIVATE, "StandardProfile"),
            (PUBLIC, "PublicProfile"),
        ] {
            if reg_dword(&format!(r"{PROFILES_KEY}\{name}"), "EnableFirewall").unwrap_or(1) != 0 {
                enabled |= bit;
            }
        }
        Profiles {
            current: ALL,
            enabled,
            block_all: 0,
            default_block: ALL,
        }
    })
}

/// `peerparty --remove-firewall`, run elevated: every rule PeerParty added (its group),
/// for every game. Block rules it turned off stay off (they were the game's own prompt
/// answers, and turning them back on would lock the players out again). How many went.
pub fn remove_all() -> Result<String, FirewallError> {
    let script = format!(
        "{IMPORT}$r = @(Get-NetFirewallRule -Group 'peerparty' -ErrorAction SilentlyContinue); if ($r.Count) {{ $r | Remove-NetFirewallRule }}; $r.Count"
    );
    let out = std::process::Command::new(powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .creation_flags_no_window()
        .output()
        .map_err(FirewallError::Spawn)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(FirewallError::CommandFailed(
            err.lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("PowerShell")
                .trim()
                .to_string(),
        ));
    }
    let n = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(format!("removed {n} firewall rule(s) peerparty had added"))
}

/// `peerparty --fix-firewall <exe> [--public]`, run elevated.
pub fn fix(exe: &Path, public: bool) -> Result<String, FirewallError> {
    let profiles = PRIVATE | DOMAIN | if public { PUBLIC } else { 0 };
    let all = rules();
    let (disable, remove, policy) = plan(&all, exe, profiles);
    let script = fix_script(&disable, &remove, &exe.to_string_lossy(), profiles);
    let out = std::process::Command::new(powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .creation_flags_no_window()
        .output()
        .map_err(FirewallError::Spawn)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("PowerShell")
            .trim()
            .to_string();
        return Err(FirewallError::CommandFailed(line));
    }
    let mut msg = format!(
        "turned off {} block rule(s) and allowed {} in",
        disable.len(),
        exe.display()
    );
    if policy > 0 {
        msg.push_str(&format!("; {policy} rule(s) from Group Policy still block it (only its administrator can change those)"));
    }
    Ok(msg)
}

/// Windows PowerShell, by its full path in the system folder: a bare `powershell.exe` is
/// looked for beside peerparty.exe first (a Downloads folder, often), and this runs as
/// administrator.
pub(super) fn powershell() -> PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    // SAFETY: `buf` is valid for `buf.len()` writable UTF-16 code units.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let system = if n > 0 && n < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    } else {
        PathBuf::from(r"C:\Windows\System32")
    };
    system
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

pub(super) trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

impl NoWindow for std::process::Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
    }
}

/// The launcher's end of the report pipe.
pub(super) struct Report(
    pub(super) windows_sys::Win32::Foundation::HANDLE,
    pub(super) String,
);

impl Report {
    /// Only this user and the administrators (the fix runs as one, which may be another
    /// account when a standard user is given an administrator's password) may open it:
    /// another user's program can't write the reason the window shows.
    pub(super) fn new() -> Option<Report> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND,
        };
        use windows_sys::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("{REPORT_PIPE}{}-{nanos}", std::process::id());
        let sd = owner_and(&["BA"])?;
        let sa = sd.attributes();
        let name_w = wide(&name);
        // SAFETY: `name_w` is a live NUL-terminated UTF-16 string and `sa` references the
        // live security descriptor `sd` for the duration of the call.
        let h = unsafe {
            CreateNamedPipeW(
                name_w.as_ptr(),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                4096,
                0,
                &sa,
            )
        };
        (h != INVALID_HANDLE_VALUE).then(|| Report(h, name))
    }

    /// What the fix wrote, once it has exited.
    pub(super) fn read(&self) -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::ReadFile;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let mut avail = 0u32;
        // SAFETY: `self.0` is a valid inbound named pipe handle owned by `Report` and
        // `avail` is a valid out-pointer.
        let peeked = unsafe {
            PeekNamedPipe(
                self.0,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut avail,
                std::ptr::null_mut(),
            )
        };
        if peeked == 0 || avail == 0 {
            return None;
        }
        let mut buf = vec![0u8; avail.min(4096) as usize];
        let mut got = 0u32;
        // SAFETY: `self.0` is a live pipe handle and `buf` is valid for `buf.len()` writable bytes.
        let read_ok = unsafe {
            ReadFile(
                self.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if read_ok == 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&buf[..got as usize])
            .trim()
            .to_string();
        (!text.is_empty()).then_some(text)
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid pipe handle owned exclusively by `Report` and closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// `--fix-firewall ... --report PIPE`: the elevated fix tells the launcher why it
/// failed. Only to a pipe the launcher made (`REPORT_PIPE`), never a file.
pub fn report(pipe: &str, why: &str) -> bool {
    use std::io::Write;
    pipe.starts_with(REPORT_PIPE)
        && !pipe[REPORT_PIPE.len()..].contains(['\\', '/', '.'])
        && std::fs::OpenOptions::new()
            .write(true)
            .open(pipe)
            .and_then(|mut f| f.write_all(why.as_bytes()))
            .is_ok()
}

/// Quotes a single argument for Windows `CommandLineToArgvW` (escaping `"` and any
/// backslashes immediately preceding `"` or the closing quote).
fn quote_win_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut slashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                for _ in 0..slashes * 2 + 1 {
                    out.push('\\');
                }
                out.push('"');
                slashes = 0;
            }
            _ => {
                for _ in 0..slashes {
                    out.push('\\');
                }
                out.push(ch);
                slashes = 0;
            }
        }
    }
    for _ in 0..slashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Runs `peerparty --fix-firewall` elevated (Windows shows its administrator prompt) and
/// waits for it. Blocks: call it off the UI thread.
pub fn fix_elevated(peerparty: &Path, exe: &Path, public: bool) -> Outcome {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    let verb = wide("runas");
    let file = wide(peerparty);
    let mut params = format!("--fix-firewall {}", quote_win_arg(&exe.to_string_lossy()));
    if public {
        params.push_str(" --public");
    }
    let report = Report::new();
    if let Some(r) = &report {
        params.push_str(&format!(" --report {}", r.1));
    }
    let params = wide(&params);
    // SAFETY: `SHELLEXECUTEINFOW` is a plain C struct where all-zero is a valid initial state.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = 0; // SW_HIDE
    // SAFETY: `info` and the UTF-16 buffers its pointers reference remain alive for the call.
    let launched = unsafe { ShellExecuteExW(&mut info) };
    if launched == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last-error value with no preconditions.
        let e = unsafe { GetLastError() };
        return if e == 1223 {
            Outcome::Declined
        } else {
            Outcome::Failed(peerparty_rt::t!("firewall.fix_not_started", error = e))
        };
    }
    if info.hProcess.is_null() {
        // SAFETY: `GetLastError` reads the calling thread's last-error value with no preconditions.
        let e = unsafe { GetLastError() };
        return Outcome::Failed(peerparty_rt::t!("firewall.fix_not_started", error = e));
    }
    let mut code = 1u32;
    // SAFETY: `info.hProcess` is a non-null process handle returned by `ShellExecuteExW`
    // with `SEE_MASK_NOCLOSEPROCESS`, waited on and closed exactly once here.
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    match (code, report.and_then(|r| r.read())) {
        (0, _) => Outcome::Fixed,
        (_, Some(why)) => Outcome::Failed(peerparty_rt::t!("firewall.fix_failed", error = why)),
        // peerparty.exe started from a drive the administrator can't see (a mapped network
        // drive, say) never gets as far as the fix, or saying why.
        _ => Outcome::Failed(peerparty_rt::t!(
            "firewall.fix_exit",
            code = if code > 0xffff {
                format!("0x{code:08X}")
            } else {
                code.to_string()
            }
        )),
    }
}

/// Opens the firewall's "Allowed apps" settings (or, failing that, its full rules).
pub fn open_settings() -> bool {
    shell_open(
        "control.exe",
        "/name Microsoft.WindowsFirewall /page pageConfigureApps",
    ) || shell_open("wf.msc", "")
}

fn shell_open(file: &str, params: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let (verb, file, params) = (wide("open"), wide(file), wide(params));
    // SAFETY: All UTF-16 string buffers remain alive for the synchronous `ShellExecuteW` call.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            1,
        )
    };
    r as usize > 32
}

/// The fix as the player's click does it: elevated, else the firewall's settings (not
/// when the player said no to the administrator prompt: that's their answer). Returns
/// what to tell the player, and whether it was fixed.
pub fn fix_or_open(peerparty: &Path, exe: &Path, public: bool) -> (String, bool) {
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // The network in use is always covered: on one Windows calls public, a fix for
    // private networks only leaves the game shut out of the very network it's on (and
    // Windows asks again when it goes online).
    let public = public || on_public_network();
    let why = match fix_elevated(peerparty, exe, public) {
        Outcome::Fixed => {
            let v = assess(&rules(), exe, profiles());
            if !v.blocked() && v.allowed {
                return (peerparty_rt::t!("firewall.fixed", exe = name), true);
            }
            if !v.blocked() {
                return (
                    peerparty_rt::t!(
                        "firewall.still_blocked",
                        exe = name,
                        why = peerparty_rt::t!("firewall.left_not_allowed")
                    ),
                    false,
                );
            }
            let left = if v.block_all {
                peerparty_rt::t!("firewall.left_block_all")
            } else if v.blocks.iter().all(|r| r.policy) {
                peerparty_rt::t!("firewall.left_policy")
            } else if v.public && !public {
                peerparty_rt::t!("firewall.left_public")
            } else {
                peerparty_rt::t!("firewall.left_rules")
            };
            return (
                peerparty_rt::t!("firewall.still_blocked", exe = name, why = left),
                false,
            );
        }
        Outcome::Declined => {
            return (
                peerparty_rt::t!(
                    "firewall.not_changed",
                    exe = name,
                    why = peerparty_rt::t!("firewall.declined")
                ),
                false,
            );
        }
        Outcome::Failed(e) => e,
    };
    if open_settings() {
        (
            peerparty_rt::t!("firewall.opened_settings", exe = name, why = why),
            false,
        )
    } else {
        (
            peerparty_rt::t!("firewall.open_yourself", exe = name, why = why),
            false,
        )
    }
}

fn hklm(key: &str) -> Option<windows_sys::Win32::System::Registry::HKEY> {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegOpenKeyExW,
    };
    let k = wide(key);
    let mut h = std::ptr::null_mut();
    // SAFETY: `k` is a live NUL-terminated UTF-16 key name and `h` is a valid out-pointer.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut h,
        )
    };
    (status == 0).then_some(h)
}

/// A key's string values, as (name, text).
pub(super) fn reg_values(key: &str) -> Vec<(String, String)> {
    use windows_sys::Win32::System::Registry::{REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumValueW};
    let Some(h) = hklm(key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut name = vec![0u16; 16384];
    let mut data = vec![0u8; 65536];
    for i in 0.. {
        let mut name_len = name.len() as u32;
        let mut data_len = data.len() as u32;
        let mut kind = 0u32;
        // SAFETY: `h` is a valid opened registry key; `name`, `data`, and the length/type
        // out-pointers are valid for the stated buffer capacities.
        let r = unsafe {
            RegEnumValueW(
                h,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr(),
                &mut data_len,
            )
        };
        match r {
            0 => {}
            234 => continue, // ERROR_MORE_DATA: too big to be a rule
            _ => break,      // ERROR_NO_MORE_ITEMS, or anything else
        }
        if kind != REG_SZ && kind != REG_EXPAND_SZ {
            continue;
        }
        let units: Vec<u16> = data[..data_len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|u| *u != 0)
            .collect();
        out.push((
            String::from_utf16_lossy(&name[..name_len as usize]),
            String::from_utf16_lossy(&units),
        ));
    }
    // SAFETY: `h` was opened by `hklm` and is closed exactly once before returning.
    unsafe { RegCloseKey(h) };
    out
}

fn reg_dword(key: &str, value: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };
    let (k, v) = (wide(key), wide(value));
    let mut out = 0u32;
    let mut len = 4u32;
    // SAFETY: `k` and `v` are live NUL-terminated UTF-16 strings; `out` holds 4 bytes as
    // indicated by `len`.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            v.as_ptr(),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            (&mut out as *mut u32).cast(),
            &mut len,
        )
    };
    (r == 0).then_some(out)
}

const CLSID_NET_FW_POLICY2: Guid = Guid(
    0xE2B3C97F,
    0x6AE1,
    0x41AC,
    [0x81, 0x7A, 0xF6, 0xF9, 0x21, 0x66, 0xD7, 0xDD],
);
const IID_INET_FW_POLICY2: Guid = Guid(
    0x98325047,
    0xC671,
    0x4174,
    [0x8D, 0x81, 0xDE, 0xFC, 0xD3, 0xF0, 0x31, 0x86],
);

fn com_profiles() -> Option<Profiles> {
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    // SAFETY: `CoInitializeEx` has no pointer preconditions with a null reserved pointer.
    let init = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let result = (|| {
        let mut obj = std::ptr::null_mut();
        // SAFETY: Both GUID constants match `INetFwPolicy2` and `obj` is a valid out-pointer.
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_NET_FW_POLICY2 as *const Guid as *const _,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_INET_FW_POLICY2 as *const Guid as *const _,
                &mut obj,
            )
        };
        if hr < 0 || obj.is_null() {
            return None;
        }
        let obj = obj as usize;
        // INetFwPolicy2, after IDispatch's 7 slots: 7 get_CurrentProfileTypes,
        // 8 get_FirewallEnabled, 12 get_BlockAllInboundTraffic, 23 get_DefaultInboundAction.
        let mut current = 0i32;
        let ok = vcall!(obj, 7, fn(*mut i32) -> i32, &mut current) >= 0;
        let mut p = Profiles {
            current: current as u32 & ALL,
            enabled: 0,
            block_all: 0,
            default_block: 0,
        };
        for bit in [DOMAIN, PRIVATE, PUBLIC] {
            let (mut on, mut all, mut action) = (0i16, 0i16, 0i32);
            if vcall!(obj, 8, fn(i32, *mut i16) -> i32, bit as i32, &mut on) >= 0 && on != 0 {
                p.enabled |= bit;
            }
            if vcall!(obj, 12, fn(i32, *mut i16) -> i32, bit as i32, &mut all) >= 0 && all != 0 {
                p.block_all |= bit;
            }
            // NET_FW_ACTION_BLOCK is 0; a failed read counts as Block, the default.
            if vcall!(obj, 23, fn(i32, *mut i32) -> i32, bit as i32, &mut action) < 0 || action == 0
            {
                p.default_block |= bit;
            }
        }
        vcall!(obj, 2, fn() -> u32);
        (ok && p.current != 0).then_some(p)
    })();
    if init >= 0 {
        // SAFETY: Matches the successful `CoInitializeEx` call above on this thread.
        unsafe { CoUninitialize() };
    }
    result
}
