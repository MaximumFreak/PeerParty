//! Linux's side of `platform` (other Unix systems use it too): the XDG folders, the
//! system's fonts, the locale, `/proc` for processes, one launcher window per user (a
//! lock file), and the game libraries (backend/linux/scan.rs).

use std::path::{Path, PathBuf};

use super::Rgba;
use crate::backend::linux::{self, xdg_dir};

pub use crate::backend::linux::control::close_game;
pub use peerparty_rt::os::linux::{local_time, logs_dir, process_exe, quiet, user_name};

/// Windows' background mode has no match here (a lowered priority can't be raised
/// again without privileges): nothing changes.
pub fn background(_on: bool) {}

/// Whether a point (egui logical points) falls within any currently connected monitor
/// (prevents off-screen launcher restoration after undocking in X11 Desktop Mode).
/// Uses the saved `dpi` (`native_pixels_per_point * 96`) when present, else the unclamped
/// global desktop DPI (`Xft.dpi` / toolkit scale) so mixed-DPI setups where a smaller
/// secondary screen has a clamped per-output `MonitorBounds.dpi` still restore accurately.
pub fn on_screen(x: f32, y: f32, dpi: Option<u32>) -> bool {
    let mons = peerparty_host::MonitorBounds::all();
    let scale = dpi
        .filter(|&d| (48..=576).contains(&d))
        .unwrap_or_else(crate::backend::linux::display::desktop_dpi) as f32
        / 96.0;
    point_on_monitors(x, y, &mons, scale)
}

fn point_on_monitors(x: f32, y: f32, mons: &[peerparty_host::MonitorBounds], scale: f32) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    if mons.is_empty() {
        return true;
    }
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let px = (x * s).round();
    let py = (y * s).round();
    if !px.is_finite() || !py.is_finite() {
        return false;
    }
    let px = px as i32;
    let py = py as i32;
    mons.iter().any(|m| {
        let w = i32::try_from(m.width).unwrap_or(i32::MAX);
        let h = i32::try_from(m.height).unwrap_or(i32::MAX);
        px >= m.x && py >= m.y && px < m.x.saturating_add(w) && py < m.y.saturating_add(h)
    })
}

/// A Windows program's own icon at about `size` pixels, read directly from its PE
/// `RT_GROUP_ICON` / `RT_ICON` resources.
pub fn exe_icon(exe: &Path, size: i32) -> Option<Rgba> {
    super::pe_icon::extract_exe_icon(exe, size)
}

fn spawn_xdg_open(target: std::ffi::OsString) {
    let _ = std::thread::Builder::new()
        .name("peerparty-xdg".into())
        .spawn(move || {
            let _ = std::process::Command::new("xdg-open")
                .arg(target)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
}

/// Opens a folder (a file's folder) in the desktop's file manager.
pub fn reveal(path: &Path) {
    let dir = if path.is_file() {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    spawn_xdg_open(dir.as_os_str().to_os_string());
}

/// Opens a web page (an https link only) in the desktop's browser.
pub fn open_url(url: &str) {
    if url.starts_with("https://") {
        spawn_xdg_open(std::ffi::OsString::from(url));
    }
}

/// Whether the window is the one the player uses: under Gamescope, pauses controller
/// input whenever Steam's system UI (Steam menu, Quick Access `...` menu, OSK, or Steam
/// Home) owns focus; on a regular desktop returns true.
pub fn in_front() -> bool {
    !peerparty_display::x11::gamescope_steam_overlay_active()
}

/// Only one launcher window runs per user: a second would keep its own copy of the
/// settings and save over the first's. The first holds a lock on `launcher.lock` in the
/// runtime folder for as long as it runs (the system lets go when it ends). False when
/// another one has it.
///
/// `after_update`: the window that put this program in place started it and is closing,
/// still holding the lock; it is waited for (10 s at most).
pub fn first_instance(after_update: bool) -> bool {
    let path = linux::runtime_dir().join("launcher.lock");
    let tries = if after_update { 100 } else { 1 };
    for i in 0..tries {
        match lock(&path) {
            Some(true) => return true,
            // A lock that can't be made at all counts as free: a launcher never refuses
            // to open over it.
            None => return true,
            Some(false) if i + 1 < tries => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Some(false) => {}
        }
    }
    eprintln!("peerparty: the PeerParty window is open already");
    false
}

/// Takes the lock on `path` for the rest of the process: Some(false) when another
/// process holds it, None when it can't be tried.
fn lock(path: &Path) -> Option<bool> {
    use std::os::fd::IntoRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let fd = f.into_raw_fd();
    // SAFETY: `fd` is a valid, exclusively owned file descriptor obtained from `into_raw_fd`.
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        // Kept open (and locked) until the process ends.
        return Some(true);
    }
    let busy = std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK);
    // SAFETY: `flock` failed so this fd will not be retained; we own it and close it once.
    unsafe { libc::close(fd) };
    if busy { Some(false) } else { None }
}

/// Extracts `key`'s value from a NUL-delimited `/proc/<pid>/environ` buffer.
fn environ_value<'a>(raw: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let prefix = key.as_bytes();
    raw.split(|&b| b == 0).find_map(|entry| {
        let rest = entry.strip_prefix(prefix)?;
        let val = rest.strip_prefix(b"=")?;
        (!val.is_empty()).then_some(val)
    })
}

fn process_appimage(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let val = environ_value(&raw, "APPIMAGE")?;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(val));
    path.is_absolute().then_some(path)
}

fn is_same_copy(
    other_exe: Option<&Path>,
    my_exe: &Path,
    my_appimage: Option<&Path>,
    other_appimage: impl FnOnce() -> Option<PathBuf>,
) -> bool {
    let Some(other_exe) = other_exe else {
        return false;
    };
    if other_exe == my_exe {
        return true;
    }
    let Some(my_appimage) = my_appimage else {
        return false;
    };
    other_exe.file_name() == my_exe.file_name() && other_appimage().as_deref() == Some(my_appimage)
}

/// How many other processes run the program `exe` (or the same `$APPIMAGE`, since each
/// AppImage invocation mounts at a distinct ephemeral `/tmp/.mount_*` path).
pub fn copies_running(exe: &Path) -> usize {
    let me = std::process::id();
    let appimage = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    linux::processes()
        .into_iter()
        .filter(|&p| {
            p != me
                && is_same_copy(process_exe(p).as_deref(), exe, appimage.as_deref(), || {
                    process_appimage(p)
                })
        })
        .count()
}

/// The 256-pixel icon PNG generated by `build.rs` from `icon_art.rs`, embedded so the
/// launcher can install it for Wayland/desktop icon resolution without re-encoding.
const ICON_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/peerparty.png"));

/// Marker line on `.desktop` files created by `ensure_desktop_entry`, so `Exec=` can be
/// updated if the binary or AppImage moves without overwriting user-customized entries.
const DESKTOP_MARKER: &str = "# Managed by PeerParty";

/// Best-effort desktop integration on Linux startup: installs the 256x256 icon PNG under
/// `$XDG_DATA_HOME/icons/hicolor/256x256/apps/peerparty.png` and writes
/// `$XDG_DATA_HOME/applications/peerparty.desktop` matching `app_id("peerparty")` so
/// Wayland compositors resolve the PeerParty icon instead of a generic fallback.
/// Non-fatal and requires no elevated privileges.
pub fn ensure_desktop_entry() {
    let Some(data_home) = xdg_dir("XDG_DATA_HOME", ".local/share") else {
        return;
    };
    let Some(exe) = desktop_exec_path() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("peerparty-xdg-icon".into())
        .spawn(move || {
            if install_desktop_entry_in(&data_home, &exe) {
                let apps_dir = data_home.join("applications");
                let hicolor_dir = data_home.join("icons/hicolor");
                let _ = std::process::Command::new("update-desktop-database")
                    .arg(&apps_dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                let _ = std::process::Command::new("gtk-update-icon-cache")
                    .args(["-q", "-f", "-t"])
                    .arg(&hicolor_dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        });
}

/// Executable path for `Exec=`: prefers `$APPIMAGE` when running as an AppImage (where
/// `current_exe()` points to the ephemeral FUSE mount), otherwise `current_exe()`.
fn desktop_exec_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::current_exe().ok())
}

/// Formats an executable path for a `.desktop` `Exec=` field per the Freedesktop Desktop
/// Entry Specification: quotes paths containing whitespace or reserved characters and
/// escapes `"`, `` ` ``, `$`, `\`, and `%`.
fn escape_desktop_exec(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let escaped_pct = raw.replace('%', "%%");
    let needs_quote = escaped_pct.is_empty()
        || escaped_pct.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\''
                        | '\\'
                        | '>'
                        | '<'
                        | '~'
                        | '|'
                        | '&'
                        | ';'
                        | '$'
                        | '*'
                        | '?'
                        | '#'
                        | '('
                        | ')'
                        | '`'
                )
        });
    if !needs_quote {
        return escaped_pct;
    }
    let mut out = String::with_capacity(escaped_pct.len() + 2);
    out.push('"');
    for c in escaped_pct.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Builds the managed `peerparty.desktop` file content for `exe`.
fn desktop_entry_text(exe: &Path) -> String {
    let exec = escape_desktop_exec(exe);
    format!(
        "{DESKTOP_MARKER}\n\
         [Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty\n\
         Comment=Local LAN, split-screen, and internet co-op launcher\n\
         Exec={exec}\n\
         Icon=peerparty\n\
         Terminal=false\n\
         Categories=Game;\n\
         StartupWMClass=peerparty\n"
    )
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file created with
/// `O_NOFOLLOW` and mode `0o644`, removing the temp file on any write/rename error.
fn write_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let pid = std::process::id();
    let mut attempts = 0u32;
    let (tmp_path, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.tmp.{pid}.{seq}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o644)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 16 => {
                attempts += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let res = res.and_then(|()| std::fs::rename(&tmp_path, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    res
}

/// Installs or updates the hicolor PNG icon and `peerparty.desktop` inside `data_home`.
/// Returns `true` if either file was created or updated.
fn install_desktop_entry_in(data_home: &Path, exe: &Path) -> bool {
    let mut changed = false;

    let icon_dir = data_home.join("icons/hicolor/256x256/apps");
    let icon_path = icon_dir.join("peerparty.png");
    if std::fs::read(&icon_path).ok().as_deref() != Some(ICON_PNG)
        && std::fs::create_dir_all(&icon_dir).is_ok()
        && write_file_atomic(&icon_path, ICON_PNG).is_ok()
    {
        changed = true;
    }

    if exe.to_string_lossy().contains(['\r', '\n']) {
        return changed;
    }

    let apps_dir = data_home.join("applications");
    let desktop_path = apps_dir.join("peerparty.desktop");
    let existing = std::fs::read_to_string(&desktop_path).ok();
    let should_write = match existing.as_deref() {
        None => true,
        Some(text) => text.starts_with(DESKTOP_MARKER),
    };
    if should_write {
        let desired = desktop_entry_text(exe);
        if existing.as_deref() != Some(desired.as_str())
            && std::fs::create_dir_all(&apps_dir).is_ok()
            && write_file_atomic(&desktop_path, desired.as_bytes()).is_ok()
        {
            changed = true;
        }
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_and_the_clock() {
        assert_eq!(
            process_exe(std::process::id()),
            std::env::current_exe().ok()
        );
        let [y, mo, d, h, mi, s] = local_time();
        assert!(
            y >= 2024
                && (1..=12).contains(&mo)
                && (1..=31).contains(&d)
                && h < 24
                && mi < 60
                && s < 61
        );
    }

    #[test]
    fn on_screen_checks_connected_monitor_rects() {
        let mons = [
            peerparty_host::MonitorBounds {
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
                dpi: 96,
            },
            peerparty_host::MonitorBounds {
                x: 1280,
                y: 0,
                width: 1920,
                height: 1080,
                dpi: 96,
            },
        ];
        assert!(point_on_monitors(640.0, 400.0, &mons, 1.0));
        assert!(point_on_monitors(1920.0, 200.0, &mons, 1.0));
        assert!(
            !point_on_monitors(3500.0, 200.0, &mons, 1.0),
            "undocked monitor position is off-screen"
        );
        assert!(!point_on_monitors(-100.0, 100.0, &mons, 1.0));
        assert!(
            point_on_monitors(9999.0, 9999.0, &[], 1.0),
            "empty monitor list does not block"
        );
    }

    #[test]
    fn on_screen_uses_desktop_scale_for_mixed_dpi_docked_display() {
        // Docked Steam Deck (1280x800, per-output clamped to 120 DPI) beside a 4K TV at
        // 200% global KDE Xft.dpi (192 DPI): winit saves logical x = 3840 / 2.0 = 1920.
        let mons = [
            peerparty_host::MonitorBounds {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
                dpi: 192,
            },
            peerparty_host::MonitorBounds {
                x: 3840,
                y: 0,
                width: 1280,
                height: 800,
                dpi: 120,
            },
        ];
        // Window centered on the Deck screen in 2.0x logical coordinates -> physical x = 4480.
        assert!(
            point_on_monitors(2240.0, 200.0, &mons, 2.0),
            "saved position on clamped-DPI secondary display must remain on-screen"
        );
        // After undocking to only the 4K TV, that same logical point is off-screen.
        assert!(
            !point_on_monitors(2240.0, 200.0, &mons[..1], 2.0),
            "undocked secondary display position must be rejected"
        );
    }

    /// A second holder of the lock is refused while the first has it.
    #[test]
    fn one_instance_at_a_time() {
        let path = std::env::temp_dir().join(format!("peerparty-lock-test-{}", std::process::id()));
        assert_eq!(lock(&path), Some(true));
        assert_eq!(
            lock(&path),
            Some(false),
            "flock is per open file: a second open is a second holder"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn desktop_entry_formats_exec_and_fields() {
        let plain = desktop_entry_text(Path::new("/home/player/.local/bin/peerparty"));
        assert!(plain.starts_with(DESKTOP_MARKER));
        assert!(plain.contains("[Desktop Entry]\n"));
        assert!(plain.contains("Type=Application\n"));
        assert!(plain.contains("Name=PeerParty\n"));
        assert!(plain.contains("Exec=/home/player/.local/bin/peerparty\n"));
        assert!(plain.contains("Icon=peerparty\n"));
        assert!(plain.contains("Categories=Game;\n"));
        assert!(plain.contains("StartupWMClass=peerparty\n"));

        let spaced = desktop_entry_text(Path::new(
            "/home/player/My Apps/PeerParty 100% $v1.AppImage",
        ));
        assert!(spaced.contains(r#"Exec="/home/player/My Apps/PeerParty 100%% \$v1.AppImage""#));
    }

    #[test]
    fn install_desktop_entry_writes_icon_updates_managed_and_preserves_custom() {
        let data_home =
            std::env::temp_dir().join(format!("peerparty-desktop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data_home);

        let exe1 = Path::new("/opt/peerparty/peerparty");
        assert!(
            install_desktop_entry_in(&data_home, exe1),
            "first install writes icon and .desktop"
        );

        let icon_path = data_home.join("icons/hicolor/256x256/apps/peerparty.png");
        let icon_bytes = std::fs::read(&icon_path).expect("icon PNG written");
        assert_eq!(icon_bytes.as_slice(), ICON_PNG);
        assert!(
            icon_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "valid PNG signature"
        );

        let desktop_path = data_home.join("applications/peerparty.desktop");
        let desktop = std::fs::read_to_string(&desktop_path).expect(".desktop written");
        assert!(desktop.contains("Exec=/opt/peerparty/peerparty\n"));
        assert!(desktop.contains("Icon=peerparty\n"));
        assert!(desktop.contains("StartupWMClass=peerparty\n"));

        assert!(
            !install_desktop_entry_in(&data_home, exe1),
            "second run with same path is a no-op"
        );

        let exe2 = Path::new("/home/player/Downloads/PeerParty.AppImage");
        assert!(
            install_desktop_entry_in(&data_home, exe2),
            "moved binary updates managed .desktop"
        );
        let updated = std::fs::read_to_string(&desktop_path).unwrap();
        assert!(updated.contains("Exec=/home/player/Downloads/PeerParty.AppImage\n"));

        let custom =
            "[Desktop Entry]\nType=Application\nName=My Custom PeerParty\nExec=/custom/bin\n";
        std::fs::write(&desktop_path, custom).unwrap();
        assert!(
            !install_desktop_entry_in(&data_home, Path::new("/tmp/other/peerparty")),
            "user-customized .desktop is not overwritten"
        );
        assert_eq!(std::fs::read_to_string(&desktop_path).unwrap(), custom);

        let _ = std::fs::remove_dir_all(&data_home);
    }

    #[test]
    fn appimage_copy_matching_tracks_distinct_mounts_without_false_positives() {
        let raw = b"HOME=/home/player\0APPIMAGE=/home/player/PeerParty.AppImage\0USER=player\0";
        assert_eq!(
            environ_value(raw, "APPIMAGE"),
            Some(b"/home/player/PeerParty.AppImage".as_slice())
        );
        assert_eq!(environ_value(raw, "APPIMAGE_OTHER"), None);
        assert_eq!(environ_value(b"APPIMAGE=\0", "APPIMAGE"), None);

        let my_exe = Path::new("/tmp/.mount_PeerPaAAA/usr/bin/peerparty");
        let my_app = Path::new("/home/player/PeerParty.AppImage");
        // Another invocation of the same AppImage mounted at a different /tmp/.mount_* path.
        assert!(is_same_copy(
            Some(Path::new("/tmp/.mount_PeerPaBBB/usr/bin/peerparty")),
            my_exe,
            Some(my_app),
            || Some(my_app.to_path_buf()),
        ));
        // Own FUSE runtime parent or a spawned browser inheriting $APPIMAGE must not match.
        assert!(!is_same_copy(
            Some(Path::new("/home/player/PeerParty.AppImage")),
            my_exe,
            Some(my_app),
            || Some(my_app.to_path_buf()),
        ));
        assert!(!is_same_copy(
            Some(Path::new("/usr/bin/firefox")),
            my_exe,
            Some(my_app),
            || Some(my_app.to_path_buf()),
        ));
        // Different AppImage file on disk must not match.
        assert!(!is_same_copy(
            Some(Path::new("/tmp/.mount_PeerPaCCC/usr/bin/peerparty")),
            my_exe,
            Some(my_app),
            || Some(PathBuf::from("/opt/other/PeerParty.AppImage")),
        ));
    }

    #[test]
    fn point_on_monitors_rejects_non_finite_and_overflowing_coords() {
        let mon = peerparty_host::MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        };
        assert!(point_on_monitors(100.0, 100.0, &[mon], 1.0));
        assert!(!point_on_monitors(f32::NAN, 100.0, &[mon], 1.0));
        assert!(!point_on_monitors(100.0, f32::NAN, &[mon], 1.0));
        assert!(!point_on_monitors(f32::INFINITY, 100.0, &[mon], 1.0));
        assert!(!point_on_monitors(f32::MAX, 100.0, &[mon], 2.0));
        assert!(!point_on_monitors(f32::NAN, f32::NAN, &[], 1.0));
    }
}
