//! Per online service, whether PeerParty's LAN stand-in answers it or the official
//! servers do: `PEERPARTY_MODE_<SDK>` = `lan`, `official` or `auto` (the launcher sets
//! these from its settings). Without the variable a service is `lan`, as before modes
//! existed.
//!
//! Official leaves the game's own SDK alone, so it meets real online players. Auto is
//! official when
//! the service answers, else LAN: each auto service is checked once, in a thread started
//! with the hook, by a short TCP connect to its host (or, for Steam and GOG Galaxy,
//! whether their client is running). The answer sticks for the run.
//!
//! A decision needed before the check has finished (an SDK DLL the game links statically
//! loads at start-up, under the loader lock, where waiting isn't safe) falls back to LAN.
//! Decisions made from the game's own threads (host lookups) wait for the check, up to
//! two seconds.

use peerparty_core::sync::{Condvar, traced};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::catalog::{AutoProbe, SDKS, SdkEntry, sdk_entry, sdk_label};
pub use peerparty_protocol::env::SdkMode as Mode;

use crate::log;

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const WAIT: Duration = Duration::from_secs(2);

/// Consolidated runtime state for per-SDK `lan`/`official`/`auto` mode probes and decisions.
///
/// Lock discipline:
/// - `probed` and `decided` are independent leaf mutexes; never hold both at the same time.
/// - `probed_cv` is always notified after inserting into `probed` (or marking probing done)
///   so `decide(..., true)` wakes immediately without polling.
struct ModesState {
    /// Each auto service's check result, when it has finished.
    probed: traced::Mutex<Vec<(&'static str, bool)>>,
    probed_cv: Condvar,
    /// Decisions already made (they don't change during a run).
    decided: traced::Mutex<Vec<(&'static str, bool)>>,
    /// Whether `start()` has been invoked for this run.
    started: AtomicBool,
}

impl ModesState {
    const fn new() -> Self {
        Self {
            probed: traced::Mutex::new("config.modes.probed", Vec::new()),
            probed_cv: Condvar::new(),
            decided: traced::Mutex::new("config.modes.decided", Vec::new()),
            started: AtomicBool::new(false),
        }
    }

    fn record_probe(&self, sdk: &'static str, up: bool) {
        self.probed.lock().push((sdk, up));
        self.probed_cv.notify_all();
    }

    fn cancel_start(&self) {
        let _probed = self.probed.lock();
        self.started.store(false, Ordering::Release);
        self.probed_cv.notify_all();
    }

    fn wait_for_probe(&self, sdk: &'static str, timeout: Duration) -> Option<bool> {
        let mut probed = self.probed.lock();
        if let Some((_, v)) = probed.iter().find(|(s, _)| *s == sdk) {
            return Some(*v);
        }
        if timeout.is_zero() || !self.started.load(Ordering::Acquire) {
            return None;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return probed.iter().find(|(s, _)| *s == sdk).map(|(_, v)| *v);
            }
            let (guard, timed_out) =
                probed.wait_timeout_while(&self.probed_cv, remaining, |list| {
                    !list.iter().any(|(s, _)| *s == sdk) && self.started.load(Ordering::Acquire)
                });
            probed = guard;
            if let Some((_, v)) = probed.iter().find(|(s, _)| *s == sdk) {
                return Some(*v);
            }
            if timed_out.timed_out() || !self.started.load(Ordering::Acquire) {
                return None;
            }
        }
    }

    #[cfg(test)]
    fn reset_for_test(&self) {
        self.started.store(false, Ordering::Release);
        self.probed.lock().clear();
        crate::sys::lock(&self.decided).clear();
        self.probed_cv.notify_all();
    }
}

static STATE: ModesState = ModesState::new();
static DNS_BYPASS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();
static IN_LOADER: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

pub(crate) fn register_dns_bypass(f: fn()) {
    if DNS_BYPASS.set(f).is_err() {
        crate::log!(
            "warning: config::modes::register_dns_bypass called more than once; ignoring duplicate"
        );
    }
}

pub(crate) fn register_in_loader(f: fn() -> bool) {
    if IN_LOADER.set(f).is_err() {
        crate::log!(
            "warning: config::modes::register_in_loader called more than once; ignoring duplicate"
        );
    }
}

pub fn mode(sdk: &str) -> Mode {
    super::HookConfig::global().mode(sdk)
}

/// Starts the checks for auto services (once).
pub fn start() {
    if !crate::net::enabled() || STATE.started.swap(true, Ordering::AcqRel) {
        return;
    }
    // The services with a check (catalog.rs); one without (the Steam player ID's
    // setting) decides its auto where it's read.
    let auto: Vec<&'static SdkEntry> = SDKS
        .iter()
        .filter(|s| s.auto_probe != AutoProbe::None && mode(s.id) == Mode::Auto)
        .collect();
    if auto.is_empty() {
        return;
    }
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-modes".into())
        .spawn(move || {
            // This thread's own lookups must reach the real hosts.
            if let Some(bypass) = DNS_BYPASS.get() {
                bypass();
            }
            for s in auto {
                let up = match s.auto_probe {
                    AutoProbe::Tcp { host, port } => reachable(host, port),
                    AutoProbe::SteamClient => steam_running(),
                    AutoProbe::Process(exe) => process_running(exe),
                    AutoProbe::None => false,
                };
                log!(
                    "modes: {} is auto: {}",
                    s.id,
                    if up {
                        "official servers answer, using them"
                    } else {
                        "no answer, using LAN"
                    }
                );
                STATE.record_probe(s.id, up);
            }
        })
    {
        STATE.cancel_start();
        log!("modes: failed to spawn probe thread ({err}); using LAN");
    }
}

fn reachable(host: &str, port: u16) -> bool {
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs
        .take(2)
        .any(|a| TcpStream::connect_timeout(&a, PROBE_TIMEOUT).is_ok())
}

/// Whether the Steam client is running for this user (its registry key names a
/// live process).
fn steam_running() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let key = crate::sys::win::wide("Software\\Valve\\Steam\\ActiveProcess");
    let val = crate::sys::win::wide("pid");
    let mut pid = 0u32;
    let mut len = 4u32;
    // SAFETY: `key` and `val` are NUL-terminated UTF-16; `pid` and `len` are valid writable 4-byte locals.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut pid as *mut u32).cast(),
            &mut len,
        )
    };
    rc == 0 && pid != 0 && process_alive(pid)
}

fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: `OpenProcess` takes only plain integer flags and a PID.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: `h` is a valid non-null process handle and `code` is a valid local out-pointer.
    let ok =
        unsafe { windows_sys::Win32::System::Threading::GetExitCodeProcess(h, &mut code) } != 0;
    // SAFETY: `h` is an owned handle opened by `OpenProcess` and closed once here.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    ok && code == 259 // STILL_ACTIVE
}

/// Iterates running Win32 processes via `CreateToolhelp32Snapshot`, invoking `f(pid, exe_name)`
/// until `f` returns `false` or iteration ends.
pub(crate) fn for_each_process(mut f: impl FnMut(u32, &str) -> bool) {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap as isize == -1 {
        return;
    }
    // SAFETY: `PROCESSENTRY32W` is a plain Win32 C struct where all-zeroes is valid before setting `dwSize`.
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: `snap` is a valid snapshot handle and `e` is initialized with `dwSize`.
    let mut ok = unsafe { Process32FirstW(snap, &mut e) } != 0;
    while ok {
        let n = e
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(e.szExeFile.len());
        let name = String::from_utf16_lossy(e.szExeFile.get(..n).unwrap_or(&e.szExeFile));
        if !f(e.th32ProcessID, &name) {
            break;
        }
        // SAFETY: `snap` is a valid snapshot handle and `e` holds the previous entry.
        ok = unsafe { Process32NextW(snap, &mut e) } != 0;
    }
    // SAFETY: `snap` is an owned snapshot handle closed once here.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(snap) };
}

fn process_running(exe: &str) -> bool {
    let mut found = false;
    for_each_process(|_, name| {
        if name.eq_ignore_ascii_case(exe) {
            found = true;
            return false;
        }
        true
    });
    found
}

fn decide(sdk: &'static str, wait: bool) -> bool {
    if let Some((_, v)) = crate::sys::lock(&STATE.decided)
        .iter()
        .find(|(s, _)| *s == sdk)
    {
        return *v;
    }
    let official = match mode(sdk) {
        Mode::Lan => false,
        Mode::Official => true,
        Mode::Auto => {
            // Nothing to probe (RallyHere, the Steam player id, Xbox Live): auto is LAN.
            // No check is started, so waiting would only stall the game.
            if sdk_entry(sdk).is_none_or(|s| s.auto_probe == AutoProbe::None) {
                false
            } else {
                // Under the loader lock the check's thread can't load what it needs, so
                // waiting for it would only stall the game.
                let in_loader = IN_LOADER.get().is_some_and(|f| f());
                let timeout = if wait && !in_loader {
                    WAIT
                } else {
                    Duration::ZERO
                };
                match STATE.wait_for_probe(sdk, timeout) {
                    Some(v) => v,
                    None => {
                        log!("modes: {sdk} is auto but its check hasn't finished; using LAN");
                        false
                    }
                }
            }
        }
    };
    let mut decided = crate::sys::lock(&STATE.decided);
    if let Some((_, v)) = decided.iter().find(|(s, _)| *s == sdk) {
        return *v;
    }
    if mode(sdk) == Mode::Official {
        log!("modes: {sdk} uses its official servers");
    }
    decided.push((sdk, official));
    official
}

/// Whether `sdk` goes to its official servers, from a place that can't wait (a module
/// load): an unfinished auto check counts as LAN.
pub fn official_now(sdk: &'static str) -> bool {
    decide(sdk, false)
}

/// The services this run decided to leave on their official servers (decided only once
/// the game used them), by name for the overlay: PeerParty can't invite through these.
pub fn official_in_use() -> Vec<&'static str> {
    crate::sys::lock(&STATE.decided)
        .iter()
        .filter(|(_, official)| *official)
        .map(|(sdk, _)| sdk_label(sdk))
        .collect()
}

/// Whether `sdk` goes to its official servers, waiting for an auto check if needed.
pub fn official(sdk: &'static str) -> bool {
    decide(sdk, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_read_from_the_environment() {
        let official = super::super::HookConfig::from_vars([(
            "PEERPARTY_MODE_TESTSDK".to_string(),
            "Official".to_string(),
        )]);
        assert_eq!(official.mode("testsdk"), Mode::Official);
        let auto = super::super::HookConfig::from_vars([(
            "PEERPARTY_MODE_TESTSDK".to_string(),
            "auto".to_string(),
        )]);
        assert_eq!(auto.mode("testsdk"), Mode::Auto);
        let default = super::super::HookConfig::from_vars(std::iter::empty());
        assert_eq!(default.mode("testsdk"), Mode::Lan);
    }

    #[test]
    fn wait_for_probe_wakes_via_condvar_and_resets_cleanly() {
        let state = ModesState::new();
        state.started.store(true, Ordering::Release);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(15));
                state.record_probe("eos", true);
            });
            assert_eq!(
                state.wait_for_probe("eos", Duration::from_secs(5)),
                Some(true)
            );
        });
        state.reset_for_test();
        assert_eq!(state.wait_for_probe("eos", Duration::from_millis(5)), None);
    }

    #[test]
    fn wait_for_probe_wakes_immediately_when_start_is_cancelled() {
        let state = ModesState::new();
        state.started.store(true, Ordering::Release);
        let start = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(15));
                state.cancel_start();
            });
            assert_eq!(state.wait_for_probe("eos", Duration::from_secs(5)), None);
        });
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
