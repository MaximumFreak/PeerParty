//! SteamOS / Linux Gaming Mode self-installation:
//!
//! - Detects SteamOS (`/etc/os-release` `ID=steamos` or Steam Deck hardware/env).
//! - Reads and writes Steam's binary `userdata/*/config/shortcuts.vdf` without forcing
//!   Proton, preserving every existing Non-Steam shortcut and backing up the file first.
//! - Installs PeerParty cleanly under `~/.local/share/peerparty` (no root/sudo),
//!   symlinks `~/.local/bin/peerparty`, writes `~/.local/share/applications/peerparty.desktop`,
//!   and generates PeerParty icon (`icon_art`) and Steam grid poster artwork (`steamos_art`) in code.
//!
//! All parsers, VDF round-tripping, SteamOS detection, and temp-directory installation
//! logic compile and run unit tests on both Windows and Linux.
#![deny(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]
#![deny(missing_docs)]
pub mod handoff;
#[cfg(test)]
mod tests;
mod vdf;

use peerparty_base::sync::Mutex;
use peerparty_rt::icon_art;
use peerparty_sys::{linux_vk_layer, steamos_art};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
pub use vdf::ensure_peerparty_gamepad_shortcut;
#[cfg(test)]
use vdf::{MAX_VDF_DEPTH, crc32_ieee};
pub use vdf::{
    VdfEntry, VdfError, VdfValue, find_peerparty_shortcut_in_vdf, is_peerparty_shortcut,
    is_registered, is_registered_in_steam_root, is_registered_in_vdf, parse_vdf_map,
    set_peerparty_allow_desktop_config, steam_shortcut_appid, steam_shortcut_rungameid,
    upsert_shortcuts_vdf, write_vdf_map,
};

/// Error returned during SteamOS self-installation or binary synchronization.
#[derive(Debug, thiserror::Error)]
pub enum SteamosError {
    /// Failed to parse or update binary `shortcuts.vdf`.
    #[error(transparent)]
    Vdf(#[from] VdfError),
    /// Generic filesystem I/O error at `path`.
    #[error("{path}: {source}")]
    Io {
        /// Filesystem path involved in the failed operation.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed copying a binary or asset from `src` to `dst`.
    #[error("copy {src} -> {dst}: {source}")]
    Copy {
        /// Source file path.
        src: String,
        /// Destination file path.
        dst: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed atomically renaming a staged file into `path`.
    #[error("install {path}: {source}")]
    Install {
        /// Target installation path.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed creating the user-local symlink at `path`.
    #[error("symlink {path}: {source}")]
    Symlink {
        /// Symlink path that could not be created.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed encoding or saving generated PNG artwork to `path`.
    #[error("{path}: {source}")]
    Image {
        /// Destination image path.
        path: String,
        /// Underlying image encoding error.
        #[source]
        source: image::ImageError,
    },
    /// `HOME` environment variable was not set.
    #[error("HOME is not set")]
    HomeNotSet,
    /// Could not determine the running executable path.
    #[error("current_exe: {0}")]
    CurrentExe(#[source] std::io::Error),
    /// Operation is unsupported on this OS platform.
    #[error("SteamOS Gaming Mode installation is only available on Linux/SteamOS")]
    UnsupportedPlatform,
}

impl SteamosError {
    fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.display().to_string(),
            source,
        }
    }
}

/// Serializes writes to `~/.local/share/peerparty` so startup auto-sync and a manual
/// "Add to Steam Gaming Mode" click can never race on the install directory.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unique_tmp_path(dst: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = dst
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".tmp.{}.{seq}", std::process::id()));
    dst.with_file_name(name)
}

/// Filename written inside `~/.local/share/peerparty` to record the installed build version.
pub const VERSION_FILE: &str = ".version";

static BUILD_ID: OnceLock<String> = OnceLock::new();

/// Registers the running binary's build version tag (called at app startup).
pub fn set_current_build_id(tag: String) {
    let _ = BUILD_ID.set(tag);
}

/// Build version identifier for the currently running PeerParty binary.
pub fn current_build_id() -> String {
    BUILD_ID
        .get()
        .cloned()
        .unwrap_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")))
}

/// Returns true when the SteamOS prompt dismissal applies to the currently running build.
/// Dismissals from a different (or legacy unstamped) build reset so launching a newly
/// downloaded AppImage while unregistered offers Gaming Mode setup again.
pub fn is_prompt_dismissed(
    dismissed: bool,
    dismissed_version: Option<&str>,
    current_build: &str,
) -> bool {
    dismissed && dismissed_version.is_some_and(|v| v == current_build)
}

/// Whether the SteamOS Gaming Mode setup prompt should be shown in the PeerParty UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptDecision {
    /// Show the setup prompt.
    Show,
    /// Hide because the host is not running SteamOS.
    HiddenNotSteamOs,
    /// Hide because PeerParty is already registered in Steam shortcuts.
    HiddenAlreadyRegistered,
    /// Hide because the user dismissed the prompt for this build.
    HiddenDismissed,
}

/// Pure decision function for showing the SteamOS setup prompt.
pub fn prompt_decision(on_steamos: bool, registered: bool, dismissed: bool) -> PromptDecision {
    if !on_steamos {
        PromptDecision::HiddenNotSteamOs
    } else if registered {
        PromptDecision::HiddenAlreadyRegistered
    } else if dismissed {
        PromptDecision::HiddenDismissed
    } else {
        PromptDecision::Show
    }
}

pub use peerparty_rt::steamos::{is_steamos, open_steam_keyboard, should_open_steam_keyboard};
#[cfg(test)]
use peerparty_rt::steamos::{is_steamos_env, is_steamos_os_release};

/// Discovers candidate Steam roots containing a `userdata` folder, deduplicated by
/// canonical path.
pub fn steam_roots_from(home: &Path, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(xdg) = xdg_data_home {
        candidates.push(xdg.join("Steam"));
    }
    candidates.push(home.join(".local/share/Steam"));
    candidates.push(home.join(".steam/steam"));
    candidates.push(home.join(".steam/root"));
    candidates.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
    let mut out = Vec::new();
    for dir in candidates {
        if !dir.join("userdata").is_dir() {
            continue;
        }
        let real = fs::canonicalize(&dir).unwrap_or(dir);
        if !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// Finds the active Steam root on Linux/SteamOS.
pub fn find_steam_root() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let home = peerparty_rt::os::linux::home()?;
        let xdg = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        steam_roots_from(&home, xdg.as_deref()).into_iter().next()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Lists numeric Steam user profile directories under `<steam_root>/userdata` (skipping `0`).
pub fn steam_user_dirs(steam_root: &Path) -> Vec<PathBuf> {
    let userdata = steam_root.join("userdata");
    let mut dirs: Vec<PathBuf> = fs::read_dir(userdata)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    !n.is_empty() && n != "0" && n.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .collect();
    dirs.sort();
    dirs
}

// ---- Artwork generation (no committed PNGs) ----

fn write_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<(), SteamosError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| SteamosError::io(parent, e))?;
    }
    let tmp = unique_tmp_path(path);
    if let Err(e) = image::save_buffer_with_format(
        &tmp,
        rgba,
        w,
        h,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    ) {
        let _ = fs::remove_file(&tmp);
        return Err(SteamosError::Image {
            path: path.display().to_string(),
            source: e,
        });
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        SteamosError::io(path, e)
    })
}

fn write_artwork(install_dir: &Path, icon_dir: &Path) -> Result<(), SteamosError> {
    let icon_px = icon_art::icon_rgba(256);
    write_png(&install_dir.join("peerparty.png"), &icon_px, 256, 256)?;
    write_png(&icon_dir.join("peerparty.png"), &icon_px, 256, 256)?;

    let (cw, ch) = steamos_art::CAPSULE_SIZE;
    let capsule = steamos_art::render_capsule();
    write_png(&install_dir.join("grid-capsule.png"), &capsule, cw, ch)?;

    let (ww, wh) = steamos_art::WIDE_SIZE;
    let wide = steamos_art::render_wide();
    write_png(&install_dir.join("grid-wide.png"), &wide, ww, wh)?;

    let (hw, hh) = steamos_art::HERO_SIZE;
    let hero = steamos_art::render_hero();
    write_png(&install_dir.join("grid-hero.png"), &hero, hw, hh)?;

    let (lw, lh) = steamos_art::LOGO_SIZE;
    let logo = steamos_art::render_logo();
    write_png(&install_dir.join("grid-logo.png"), &logo, lw, lh)?;
    Ok(())
}

// ---- Self-installation ----

/// Target filesystem paths for user-local SteamOS installation.
#[derive(Clone, Debug)]
pub struct InstallPaths {
    /// Source PeerParty executable (or AppImage) to install.
    pub current_exe: PathBuf,
    /// Installation directory (typically `~/.local/share/peerparty`).
    pub install_dir: PathBuf,
    /// User binary directory for the `peerparty` symlink (typically `~/.local/bin`).
    pub bin_dir: PathBuf,
    /// XDG applications directory for `peerparty.desktop`.
    pub apps_dir: PathBuf,
    /// Icon directory for `peerparty.png`.
    pub icon_dir: PathBuf,
    /// Active Steam root directory, when present.
    pub steam_root: Option<PathBuf>,
}

/// Summary returned after installing PeerParty into SteamOS user directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallReport {
    /// Directory where PeerParty binaries and artwork were installed.
    pub install_dir: PathBuf,
    /// Number of Steam user profiles whose `shortcuts.vdf` was updated.
    pub profiles_updated: usize,
    /// Non-Steam shortcut `appid` written for the last updated profile, if any.
    pub appid: Option<u32>,
    /// Whether a sibling `peerparty.exe` Windows helper was copied alongside the binary.
    pub copied_windows_exe: bool,
}

fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn copy_atomic(src: &Path, dst: &Path, executable: bool) -> Result<(), SteamosError> {
    if same_file(src, dst) {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| SteamosError::io(parent, e))?;
    }
    let tmp = unique_tmp_path(dst);
    if let Err(e) = fs::copy(src, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(SteamosError::Copy {
            src: src.display().to_string(),
            dst: dst.display().to_string(),
            source: e,
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = executable;
    fs::rename(&tmp, dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        SteamosError::Install {
            path: dst.display().to_string(),
            source: e,
        }
    })
}

fn desktop_entry_content(install_dir: &Path) -> String {
    let dir = install_dir.display();
    let exec_path = format!("{dir}/peerparty");
    let exec_bin = handoff::desktop_exec_arg(Path::new(&exec_path));
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty\n\
         Comment=Local LAN, split-screen, and internet co-op\n\
         Exec={exec_bin}\n\
         Path={dir}\n\
         Icon={dir}/peerparty.png\n\
         Terminal=false\n\
         Categories=Game;Utility;\n\
         StartupWMClass=peerparty\n"
    )
}

fn write_version_stamp(install_dir: &Path, build_id: &str) -> Result<(), SteamosError> {
    let dst = install_dir.join(VERSION_FILE);
    let tmp = unique_tmp_path(&dst);
    if let Err(e) = fs::write(&tmp, format!("{}\n", build_id.trim())) {
        let _ = fs::remove_file(&tmp);
        return Err(SteamosError::io(&tmp, e));
    }
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        SteamosError::io(&dst, e)
    })
}

fn parse_stable_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let s = tag.trim().strip_prefix('v').unwrap_or(tag.trim());
    let mut parts = s.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true when both tags are plain stable semvers and `running` is strictly older
/// than `installed` (so launching an older AppImage won't silently downgrade Gaming Mode).
pub fn is_older_semver(running: &str, installed: &str) -> bool {
    match (parse_stable_semver(running), parse_stable_semver(installed)) {
        (Some(r), Some(i)) => r < i,
        _ => false,
    }
}

/// Returns true when the running process is executing from `install_dir/peerparty`
/// (either directly via `current_exe` or as an AppImage via `$APPIMAGE`).
pub fn is_running_from_install_dir(
    current_exe: &Path,
    appimage_env: Option<&Path>,
    install_dir: &Path,
) -> bool {
    let installed_bin = install_dir.join("peerparty");
    same_file(current_exe, &installed_bin)
        || appimage_env.is_some_and(|a| same_file(a, &installed_bin))
}

/// Returns true when an installed copy already exists in `install_dir`, we are running from
/// an external binary/AppImage, and the installed copy is missing a `.version` stamp or
/// differs from `current_build` without being a newer stable semver.
pub fn should_sync_installed_copy(
    current_exe: &Path,
    appimage_env: Option<&Path>,
    install_dir: &Path,
    current_build: &str,
) -> bool {
    if !install_dir.join("peerparty").is_file() {
        return false;
    }
    if is_running_from_install_dir(current_exe, appimage_env, install_dir) {
        return false;
    }
    let running = current_build.trim();
    match fs::read_to_string(install_dir.join(VERSION_FILE)) {
        Ok(raw) => {
            let installed = raw.trim();
            if installed.is_empty() {
                true
            } else if installed == running {
                false
            } else {
                !is_older_semver(running, installed)
            }
        }
        Err(_) => true,
    }
}

/// Resolves the binary to copy into `~/.local/share/peerparty`: prefers `$APPIMAGE` when
/// running as an AppImage (where `current_exe()` is the unwrapped ELF inside a temporary
/// FUSE mount) so Gaming Mode keeps the full self-contained AppImage bundle.
pub fn source_exe_for_install(current_exe: &Path, appimage_env: Option<&Path>) -> PathBuf {
    if let Some(appimage) = appimage_env
        && appimage.is_file()
    {
        return appimage.to_path_buf();
    }
    current_exe.to_path_buf()
}

/// Atomically updates `peerparty`, sibling `peerparty.exe` (if present), optional
/// `libpeerparty_vk_layer.so` (for unpacked installs), and `.version` in `install_dir`
/// without touching `shortcuts.vdf`. Returns true if `peerparty.exe` was copied.
pub fn sync_installed_binaries(
    current_exe: &Path,
    install_dir: &Path,
    build_id: &str,
) -> Result<bool, SteamosError> {
    let _guard = INSTALL_LOCK.lock();
    sync_installed_binaries_locked(current_exe, install_dir, build_id)
}

fn sync_installed_binaries_locked(
    current_exe: &Path,
    install_dir: &Path,
    build_id: &str,
) -> Result<bool, SteamosError> {
    let installed_bin = install_dir.join("peerparty");
    copy_atomic(current_exe, &installed_bin, true)?;

    let mut copied_windows_exe = false;
    if let Some(exe_dir) = current_exe.parent() {
        let sibling_exe = exe_dir.join("peerparty.exe");
        if sibling_exe.is_file() {
            copy_atomic(&sibling_exe, &install_dir.join("peerparty.exe"), true)?;
            copied_windows_exe = true;
        }
    }

    if let Some(layer_so) = linux_vk_layer::find_layer_so(Some(current_exe)) {
        copy_atomic(
            &layer_so,
            &install_dir.join(linux_vk_layer::LAYER_SO_NAME),
            true,
        )?;
    }

    if let Some(layer_so_32) = linux_vk_layer::find_layer_so_32(Some(current_exe)) {
        copy_atomic(
            &layer_so_32,
            &install_dir.join(linux_vk_layer::LAYER_SO_32_NAME),
            true,
        )?;
    } else {
        let _ = fs::remove_file(install_dir.join(linux_vk_layer::LAYER_SO_32_NAME));
    }

    write_version_stamp(install_dir, build_id)?;
    Ok(copied_windows_exe)
}

/// Installs PeerParty into `paths` (no root/sudo) and registers it in Steam's
/// `shortcuts.vdf` when `paths.steam_root` is present.
pub fn install_to(paths: &InstallPaths) -> Result<InstallReport, SteamosError> {
    let _guard = INSTALL_LOCK.lock();
    for d in [
        &paths.install_dir,
        &paths.bin_dir,
        &paths.apps_dir,
        &paths.icon_dir,
    ] {
        fs::create_dir_all(d).map_err(|e| SteamosError::io(d, e))?;
    }

    let installed_bin = paths.install_dir.join("peerparty");
    let build_id = current_build_id();
    let copied_windows_exe =
        sync_installed_binaries_locked(&paths.current_exe, &paths.install_dir, &build_id)?;

    #[cfg(unix)]
    {
        let link = paths.bin_dir.join("peerparty");
        if fs::symlink_metadata(&link).is_ok() {
            let _ = fs::remove_file(&link);
        }
        std::os::unix::fs::symlink(&installed_bin, &link).map_err(|e| SteamosError::Symlink {
            path: link.display().to_string(),
            source: e,
        })?;
    }

    write_artwork(&paths.install_dir, &paths.icon_dir)?;

    let desktop_path = paths.apps_dir.join("peerparty.desktop");
    let desktop_tmp = unique_tmp_path(&desktop_path);
    if let Err(e) = fs::write(&desktop_tmp, desktop_entry_content(&paths.install_dir)) {
        let _ = fs::remove_file(&desktop_tmp);
        return Err(SteamosError::io(&desktop_path, e));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&desktop_tmp, fs::Permissions::from_mode(0o644));
    }
    fs::rename(&desktop_tmp, &desktop_path).map_err(|e| {
        let _ = fs::remove_file(&desktop_tmp);
        SteamosError::io(&desktop_path, e)
    })?;
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&paths.apps_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    let mut profiles_updated = 0usize;
    let mut last_appid = None;
    if let Some(steam_root) = &paths.steam_root {
        let exe_str = installed_bin.to_string_lossy().into_owned();
        let dir_str = paths.install_dir.to_string_lossy().into_owned();
        let icon_str = paths
            .install_dir
            .join("peerparty.png")
            .to_string_lossy()
            .into_owned();
        for user_dir in steam_user_dirs(steam_root) {
            let config_dir = user_dir.join("config");
            let vdf_path = config_dir.join("shortcuts.vdf");
            let existing = if vdf_path.is_file() {
                let raw = fs::read(&vdf_path).map_err(|e| SteamosError::io(&vdf_path, e))?;
                if !raw.is_empty() {
                    let bak = config_dir.join("shortcuts.vdf.peerparty.bak");
                    if !bak.exists() {
                        let _ = fs::copy(&vdf_path, &bak);
                    }
                }
                Some(raw)
            } else {
                None
            };
            let (appid, out_bytes) =
                upsert_shortcuts_vdf(existing.as_deref(), &exe_str, &dir_str, &icon_str)?;
            fs::create_dir_all(&config_dir).map_err(|e| SteamosError::io(&config_dir, e))?;
            let tmp = unique_tmp_path(&vdf_path);
            if let Err(e) = fs::write(&tmp, &out_bytes) {
                let _ = fs::remove_file(&tmp);
                return Err(SteamosError::io(&tmp, e));
            }
            fs::rename(&tmp, &vdf_path).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                SteamosError::io(&vdf_path, e)
            })?;

            let grid_dir = config_dir.join("grid");
            fs::create_dir_all(&grid_dir).map_err(|e| SteamosError::io(&grid_dir, e))?;
            let art_map = [
                ("grid-capsule.png", format!("{appid}p.png")),
                ("grid-wide.png", format!("{appid}.png")),
                ("grid-hero.png", format!("{appid}_hero.png")),
                ("grid-logo.png", format!("{appid}_logo.png")),
                ("peerparty.png", format!("{appid}_icon.png")),
            ];
            for (src_name, dst_name) in art_map {
                let src = paths.install_dir.join(src_name);
                if src.is_file() {
                    let _ = copy_atomic(&src, &grid_dir.join(dst_name), false);
                }
            }
            profiles_updated += 1;
            last_appid = Some(appid);
        }
    }

    Ok(InstallReport {
        install_dir: paths.install_dir.clone(),
        profiles_updated,
        appid: last_appid,
        copied_windows_exe,
    })
}

/// Resolves default user-local paths on Linux/SteamOS and runs `install_to`.
#[cfg(unix)]
pub fn install_self() -> Result<InstallReport, SteamosError> {
    let home = peerparty_rt::os::linux::home().ok_or(SteamosError::HomeNotSet)?;
    let current_exe = std::env::current_exe().map_err(SteamosError::CurrentExe)?;
    let appimage_env = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let source_exe = source_exe_for_install(&current_exe, appimage_env.as_deref());
    let local_share = peerparty_rt::os::linux::xdg_dir("XDG_DATA_HOME", ".local/share")
        .unwrap_or_else(|| home.join(".local/share"));
    let paths = InstallPaths {
        current_exe: source_exe,
        install_dir: local_share.join("peerparty"),
        bin_dir: home.join(".local/bin"),
        apps_dir: local_share.join("applications"),
        icon_dir: local_share.join("icons/hicolor/256x256/apps"),
        steam_root: find_steam_root(),
    };
    install_to(&paths)
}

/// Resolves default user-local paths on Linux/SteamOS and runs `install_to`.
#[cfg(not(unix))]
pub fn install_self() -> Result<InstallReport, SteamosError> {
    Err(SteamosError::UnsupportedPlatform)
}

/// If PeerParty is already installed under `~/.local/share/peerparty` and the user launches
/// a newer/different binary (such as a freshly downloaded AppImage in Desktop Mode),
/// atomically updates the installed binaries and `.version` stamp in place.
/// Also refreshes `.version` when running directly from `~/.local/share/peerparty` (e.g.
/// after an in-app update inside Gaming Mode).
#[cfg(unix)]
pub fn sync_installed_self_if_needed() -> Option<Result<String, SteamosError>> {
    let home = peerparty_rt::os::linux::home()?;
    let current_exe = std::env::current_exe().ok()?;
    let appimage_env = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let local_share = peerparty_rt::os::linux::xdg_dir("XDG_DATA_HOME", ".local/share")
        .unwrap_or_else(|| home.join(".local/share"));
    let install_dir = local_share.join("peerparty");
    let build_id = current_build_id();

    if is_running_from_install_dir(&current_exe, appimage_env.as_deref(), &install_dir) {
        let existing = fs::read_to_string(install_dir.join(VERSION_FILE)).ok();
        if existing.as_deref().map(str::trim) != Some(build_id.as_str()) {
            let _ = write_version_stamp(&install_dir, &build_id);
        }
        return None;
    }

    if !should_sync_installed_copy(
        &current_exe,
        appimage_env.as_deref(),
        &install_dir,
        &build_id,
    ) {
        return None;
    }

    let source_exe = source_exe_for_install(&current_exe, appimage_env.as_deref());
    Some(sync_installed_binaries(&source_exe, &install_dir, &build_id).map(|_| build_id))
}

/// Updates an existing `~/.local/share/peerparty` install on Linux/SteamOS when running
/// from a different binary/AppImage. Always returns `None` on non-Unix platforms.
#[cfg(not(unix))]
pub fn sync_installed_self_if_needed() -> Option<Result<String, SteamosError>> {
    None
}
