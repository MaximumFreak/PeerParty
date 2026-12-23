use peerparty_core::sync::traced::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};

use super::hook::CreateInternal;
use super::path::{detect_package_roots, detect_temp_roots, detect_unreal_root, norm_dir};

/// Consolidated process-global state for child-process following, hand-over arbitration,
/// and root-folder discovery.
///
/// Lock discipline:
/// - `grants` is a leaf traced mutex (`LockLevel::SdkState`); only acquire it briefly to
///   push, remove, retain, or check emptiness. Never hold it across Win32 waits
///   (`WaitForMultipleObjects`), event creation/closing, `CreateProcessInternalW`, or
///   other subsystem locks (`ipc`, `net`, `video`, `sys::hook`).
/// - `create` is a write-once `DetourSlot` populated under `sys::detour::arm_at` during
///   `attach_kernelbase` and read lock-free on every `create_hook` call.
/// - `granted` (`SeqCst` swap), `followed` (`Release`/`Acquire`), and `sdk_seen`
///   (`Relaxed`) are lock-free atomics.
/// - Discovery caches (`enabled`, `is_helper`, `game_root`, `unreal_root`,
///   `package_roots`, `temp_roots`) are write-once `OnceLock`s, lock-free after init.
pub(super) struct ChildState {
    pub(super) create: DetourSlot<CreateInternal>,
    /// The grant events made for followed children, by pid, until their claim is answered.
    grants: Mutex<Vec<(u32, usize)>>,
    /// Whether a child's claim to be the game was granted (the first one only).
    granted: AtomicBool,
    /// Whether this process itself was started by a followed starter (`claim_later`).
    followed: AtomicBool,
    /// Set once this process loads a game SDK: it is the game, so what it starts from then
    /// on (a server, a tool) isn't followed, and a followed child may take the pipe.
    sdk_seen: AtomicBool,
    enabled: OnceLock<bool>,
    is_helper: OnceLock<bool>,
    game_root: OnceLock<Option<String>>,
    unreal_root: OnceLock<Option<String>>,
    package_roots: OnceLock<Vec<String>>,
    temp_roots: OnceLock<Vec<String>>,
}

impl ChildState {
    pub(super) const fn new() -> Self {
        Self {
            create: DetourSlot::new(),
            grants: Mutex::new("child.grants", Vec::new()),
            granted: AtomicBool::new(false),
            followed: AtomicBool::new(false),
            sdk_seen: AtomicBool::new(false),
            enabled: OnceLock::new(),
            is_helper: OnceLock::new(),
            game_root: OnceLock::new(),
            unreal_root: OnceLock::new(),
            package_roots: OnceLock::new(),
            temp_roots: OnceLock::new(),
        }
    }

    pub(super) fn push_grant(&self, pid: u32, handle: usize) {
        lock_ordered(&self.grants, LockLevel::SdkState, "child.grants").push((pid, handle));
    }

    pub(super) fn remove_grant(&self, pid: u32) -> Option<usize> {
        let mut g = lock_ordered(&self.grants, LockLevel::SdkState, "child.grants");
        g.iter().position(|(p, _)| *p == pid).map(|i| g.remove(i).1)
    }

    pub(super) fn retain_grants_without(&self, pid: u32) {
        lock_ordered(&self.grants, LockLevel::SdkState, "child.grants").retain(|&(p, _)| p != pid);
    }

    pub(super) fn has_pending_grants(&self) -> bool {
        !lock_ordered(&self.grants, LockLevel::SdkState, "child.grants").is_empty()
    }

    /// Marks the overlay grant as claimed, returning `true` if another child already took it.
    pub(super) fn claim_grant(&self) -> bool {
        self.granted.swap(true, Ordering::SeqCst)
    }

    pub(super) fn mark_followed(&self) {
        self.followed.store(true, Ordering::Release);
    }

    pub(super) fn was_followed(&self) -> bool {
        self.followed.load(Ordering::Acquire)
    }

    pub(super) fn sdk_seen(&self) -> bool {
        self.sdk_seen.load(Ordering::Relaxed)
    }

    pub(super) fn mark_sdk_seen(&self) -> bool {
        self.sdk_seen.swap(true, Ordering::Relaxed)
    }

    /// The game's install folder, as the launcher found it (`PEERPARTY_GAME_ROOT`).
    pub(super) fn game_root(&'static self) -> Option<&'static str> {
        self.game_root
            .get_or_init(|| {
                crate::config::HookConfig::global()
                    .process
                    .game_root
                    .as_deref()
                    .and_then(norm_dir)
            })
            .as_deref()
    }

    /// The install folder, lower case with a trailing backslash, when this process is
    /// Unreal's starter (see `is_unreal_starter_dir`).
    pub(super) fn unreal_root(&'static self) -> Option<&'static str> {
        self.unreal_root.get_or_init(detect_unreal_root).as_deref()
    }

    /// Where this process's package is installed, lower case with a trailing backslash:
    /// the package's path as Windows reports it, and the folder of the helper or starter
    /// (`C:\Program Files\WindowsApps\<package>\`; an Xbox app install shows through there).
    /// Empty for a process without package identity, and under Wine, which installs no
    /// packages (its package functions are stubs; wine.rs).
    pub(super) fn package_roots(&'static self) -> &'static [String] {
        self.package_roots.get_or_init(detect_package_roots)
    }

    /// The user's temp folder(s), lower case with a trailing backslash: self-extracting
    /// game wrappers (IExpress, 7-Zip/WinRAR SFX, PyInstaller, .NET single-file, etc.)
    /// unpack the real game executable into a temp folder before starting it. Both raw
    /// and long-path forms are kept so 8.3 short paths match long paths.
    pub(super) fn temp_roots(&'static self) -> &'static [String] {
        self.temp_roots.get_or_init(detect_temp_roots)
    }

    /// Whether this process only launches the game (e.g. `GameLaunchHelper.exe` or a
    /// hybrid-store bridge launcher): it never claims the overlay, split-screen pane,
    /// virtual input, or LAN slot, and passes `Follow::HandOver` on to the real game.
    pub(super) fn is_helper(&'static self) -> bool {
        *self.is_helper.get_or_init(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase())
                })
                .is_some_and(|n| is_helper_exe_name(&n))
        })
    }

    /// Whether this process's children get the hook.
    pub(super) fn enabled(&'static self) -> bool {
        *self.enabled.get_or_init(|| {
            self.is_helper()
                || follow_all()
                || !self.package_roots().is_empty()
                || self.game_root().is_some()
                || self.unreal_root().is_some()
        })
    }

    /// Resets mutable hand-over and SDK flags for clean unit-test isolation.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        lock_ordered(&self.grants, LockLevel::SdkState, "child.grants").clear();
        self.granted.store(false, Ordering::SeqCst);
        self.followed.store(false, Ordering::Release);
        self.sdk_seen.store(false, Ordering::Relaxed);
    }
}

pub(super) static STATE: ChildState = ChildState::new();

pub(super) fn follow_all() -> bool {
    crate::config::HookConfig::global().process.follow
}

/// True when this process was launched by a starter that passed PeerParty on.
pub fn was_followed() -> bool {
    STATE.was_followed()
}

/// Whether this process's children get the hook.
pub fn enabled() -> bool {
    STATE.enabled()
}

/// Whether a game SDK loaded in this process (so it is the game).
pub fn sdk_seen() -> bool {
    STATE.sdk_seen()
}

/// Whether this process may still turn out to be only the game's starter: no game SDK
/// here, and a program it started (and peerparty followed) hasn't yet said whether it
/// is the game.
pub fn starter_pending() -> bool {
    !sdk_seen() && STATE.has_pending_grants()
}

/// Whether a lowercase executable filename is a pure starter/bridge helper that never
/// hosts the game itself.
pub(super) fn is_helper_exe_name(file_name: &str) -> bool {
    file_name.eq_ignore_ascii_case("gamelaunchhelper.exe")
        || super::filter::is_bridge_launcher(file_name)
}

/// A game SDK loaded here (watch.rs).
pub fn sdk_loaded(name: &str) {
    // Pure starter/bridge helpers may load a store SDK DLL to validate ownership before
    // launching the real game; never mark them as the game itself.
    if is_helper() {
        return;
    }
    if !STATE.mark_sdk_seen() && enabled() && !follow_all() {
        log!(
            "child: {name} is a game SDK, so this process is the game; programs it starts from now on aren't followed"
        );
    }
}

/// Whether this process only launches the game (GameLaunchHelper): nothing but child
/// following runs in it.
pub fn is_helper() -> bool {
    STATE.is_helper()
}
