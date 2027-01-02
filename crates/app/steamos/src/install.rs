//! User-local SteamOS installation, binary sync, desktop entry, and prompt gating.

use std::fs;
use std::path::{Path, PathBuf};

use peerparty_base::sync::Mutex;
pub(crate) use peerparty_rt::store::unique_tmp_path;
use peerparty_sys::linux_vk_layer;

use crate::artwork::write_artwork;
use crate::error::SteamosError;
use crate::handoff;
use crate::prompt::{VERSION_FILE, current_build_id};
#[cfg(unix)]
use crate::steam_root::find_steam_root;
use crate::steam_root::steam_user_dirs;
use crate::vdf::upsert_shortcuts_vdf;

/// Serializes writes to `~/.local/share/peerparty` so startup auto-sync and a manual
/// "Add to Steam Gaming Mode" click can never race on the install directory.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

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

fn same_file_contents(src: &Path, dst: &Path) -> bool {
    let (Ok(sm), Ok(dm)) = (fs::metadata(src), fs::metadata(dst)) else {
        return false;
    };
    if !sm.is_file() || !dm.is_file() || sm.len() != dm.len() {
        return false;
    }
    matches!((fs::read(src), fs::read(dst)), (Ok(sb), Ok(db)) if sb == db)
}

fn copy_atomic(src: &Path, dst: &Path, executable: bool) -> Result<(), SteamosError> {
    if same_file(src, dst) {
        return Ok(());
    }
    let mode = Some(if executable { 0o755 } else { 0o644 });
    peerparty_rt::store::copy_atomic(src, dst, mode).map_err(|e| SteamosError::Install {
        path: dst.display().to_string(),
        source: e,
    })
}

pub(crate) fn desktop_entry_content(install_dir: &Path) -> Result<String, SteamosError> {
    let raw_dir = install_dir.to_string_lossy();
    if raw_dir.contains(['\n', '\r']) {
        return Err(SteamosError::Install {
            path: raw_dir.into_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "install directory path must not contain newline characters",
            ),
        });
    }
    let exec_path = format!("{raw_dir}/peerparty");
    let exec_bin = handoff::desktop_exec_arg(Path::new(&exec_path));
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty\n\
         Comment=Local LAN, split-screen, and internet co-op\n\
         Exec={exec_bin}\n\
         Path={raw_dir}\n\
         Icon={raw_dir}/peerparty.png\n\
         Terminal=false\n\
         Categories=Game;Utility;\n\
         StartupWMClass=peerparty\n"
    ))
}

fn write_version_stamp(install_dir: &Path, build_id: &str) -> Result<(), SteamosError> {
    let dst = install_dir.join(VERSION_FILE);
    peerparty_rt::store::atomic_write(&dst, format!("{}\n", build_id.trim()).as_bytes())
        .map_err(|e| SteamosError::io(&dst, e))
}

struct Semver<'a> {
    core: (u32, u32, u32),
    pre: Option<&'a str>,
}

fn parse_semver(tag: &str) -> Option<Semver<'_>> {
    let trimmed = tag.trim();
    let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    // Build metadata is ignored for SemVer precedence.
    let without_build = without_v.split_once('+').map_or(without_v, |(s, _)| s);
    let (core_str, pre) = match without_build.split_once('-') {
        Some((c, p)) => {
            if p.is_empty()
                || p.split('.').any(|id| {
                    id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return None;
            }
            (c, Some(p))
        }
        None => (without_build, None),
    };
    let mut parts = core_str.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Semver {
        core: (major, minor, patch),
        pre,
    })
}

fn cmp_prerelease_id(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let a_num = a.bytes().all(|c| c.is_ascii_digit());
    let b_num = b.bytes().all(|c| c.is_ascii_digit());
    match (a_num, b_num) {
        (true, true) => match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            _ => {
                let ta = a.trim_start_matches('0');
                let tb = b.trim_start_matches('0');
                ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
            }
        },
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

fn cmp_semver(a: &Semver<'_>, b: &Semver<'_>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match a.core.cmp(&b.core) {
        Ordering::Equal => match (a.pre, b.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(pa), Some(pb)) => {
                let mut ia = pa.split('.');
                let mut ib = pb.split('.');
                loop {
                    match (ia.next(), ib.next()) {
                        (Some(xa), Some(xb)) => {
                            let ord = cmp_prerelease_id(xa, xb);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        (None, None) => return Ordering::Equal,
                        (None, Some(_)) => return Ordering::Less,
                        (Some(_), None) => return Ordering::Greater,
                    }
                }
            }
        },
        ord => ord,
    }
}

/// Returns true when both tags are SemVer tags (`MAJOR.MINOR.PATCH[-prerelease][+build]`)
/// and `running` is strictly older than `installed` (so launching an older release or
/// prerelease won't silently downgrade Gaming Mode).
pub fn is_older_semver(running: &str, installed: &str) -> bool {
    match (parse_semver(running), parse_semver(installed)) {
        (Some(r), Some(i)) => cmp_semver(&r, &i) == std::cmp::Ordering::Less,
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
        let link_tmp = unique_tmp_path(&link);
        std::os::unix::fs::symlink(&installed_bin, &link_tmp).map_err(|e| {
            SteamosError::Symlink {
                path: link.display().to_string(),
                source: e,
            }
        })?;
        fs::rename(&link_tmp, &link).map_err(|e| {
            let _ = fs::remove_file(&link_tmp);
            SteamosError::Symlink {
                path: link.display().to_string(),
                source: e,
            }
        })?;
    }

    write_artwork(&paths.install_dir, &paths.icon_dir)?;

    let desktop_path = paths.apps_dir.join("peerparty.desktop");
    let desktop_content = desktop_entry_content(&paths.install_dir)?;
    let desktop_tmp = unique_tmp_path(&desktop_path);
    if let Err(e) = fs::write(&desktop_tmp, desktop_content) {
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
            peerparty_rt::store::atomic_write(&vdf_path, &out_bytes)
                .map_err(|e| SteamosError::io(&vdf_path, e))?;

            let grid_dir = config_dir.join("grid");
            fs::create_dir_all(&grid_dir).map_err(|e| SteamosError::io(&grid_dir, e))?;
            let art_map = [
                ("grid-capsule.png", "p.png"),
                ("grid-wide.png", ".png"),
                ("grid-hero.png", "_hero.png"),
                ("grid-logo.png", "_logo.png"),
                ("peerparty.png", "_icon.png"),
            ];
            for (src_name, suffix) in art_map {
                let src = paths.install_dir.join(src_name);
                let dst = grid_dir.join(format!("{appid}{suffix}"));
                if src.is_file() && !same_file_contents(&src, &dst) {
                    let _ = copy_atomic(&src, &dst, false);
                }
            }
            profiles_updated += 1;
            last_appid = Some(appid);
        }
    }

    drop(_guard);
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&paths.apps_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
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
