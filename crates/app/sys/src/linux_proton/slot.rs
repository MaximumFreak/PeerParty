//! Per-slot Proton staging, compatdata isolation, and shader cache helpers.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::common::{is_container_reserved_path, prefix_slug};

/// Returns `true` when `found` sits under `/tmp/` (such as an AppImage FUSE mount) or a
/// `pressure-vessel` reserved container prefix where the host path is hidden or replaced
/// inside Steam Linux Runtime.
pub(super) fn needs_container_staging(found: &Path) -> bool {
    let s = found.to_string_lossy();
    s.starts_with("/tmp/") || is_container_reserved_path(found)
}

/// Ensures `peerparty.exe` resides on a path visible inside Steam Linux Runtime's
/// `pressure-vessel` container. AppImage FUSE mounts under `/tmp/.mount_*` and system
/// package paths under `/usr/`, `/app/`, `/var/`, etc. are replaced or hidden inside the
/// container; copying the helper into `data_dir` (`$HOME/.local/share/peerparty/peerparty.exe`)
/// guarantees Proton can always spawn it.
pub fn stage_windows_exe_for_container(found: &Path, data_dir: &Path) -> PathBuf {
    let staged = data_dir.join("peerparty.exe");
    if !needs_container_staging(found) || found == staged {
        return found.to_path_buf();
    }
    let up_to_date = match (fs::metadata(found), fs::metadata(&staged)) {
        (Ok(src), Ok(dst)) => {
            src.len() == dst.len()
                && src
                    .modified()
                    .ok()
                    .is_some_and(|sm| dst.modified().ok().is_some_and(|dm| dm >= sm))
        }
        _ => false,
    };
    if up_to_date {
        return staged;
    }
    let _ = fs::create_dir_all(data_dir);
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = data_dir.join(format!(".peerparty.exe.tmp.{}.{seq}", std::process::id()));
    let copy_res = fs::File::open(found).and_then(|mut src| {
        let mut dst = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        std::io::copy(&mut src, &mut dst)
    });
    match copy_res.and_then(|_| fs::rename(&tmp, &staged)) {
        Ok(()) => {
            eprintln!(
                "peerparty: staged Windows helper for Proton container: {}",
                staged.display()
            );
            staged
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            eprintln!(
                "peerparty: couldn't stage {} to {}: {e}",
                found.display(),
                staged.display()
            );
            found.to_path_buf()
        }
    }
}

/// Adapts a Proton / Steam Linux Runtime command for concurrent split-screen execution.
///
/// Proton's `waitforexitandrun` verb runs `wineserver -w` before launching the target,
/// which blocks Player 2..N forever waiting for Player 1 to exit when sharing the same
/// `STEAM_COMPAT_DATA_PATH`. Rewriting `waitforexitandrun` to `run` for secondary slots
/// (and for all slots during simultaneous `--stagger 0` launches) lets every copy enter
/// the active prefix concurrently without deadlocking.
pub fn command_for_split_slot(
    command: &[OsString],
    slot: u32,
    count: u32,
    simultaneous: bool,
) -> Vec<OsString> {
    if count <= 1 || (slot == 0 && !simultaneous) {
        return command.to_vec();
    }
    let mut out = Vec::with_capacity(command.len());
    for arg in command {
        let s = arg.to_string_lossy();
        if s == "--verb=waitforexitandrun" {
            out.push(OsString::from("--verb=run"));
        } else if s == "waitforexitandrun" {
            out.push(OsString::from("run"));
        } else {
            out.push(arg.clone());
        }
    }
    out
}

/// Returns an isolated per-slot `(STEAM_COMPAT_DATA_PATH, WINEPREFIX)` pair for secondary
/// Proton split-screen copies (`slot > 0`).
///
/// Steam Linux Runtime (`pressure-vessel`) places each launched copy in its own PID
/// namespace. Sharing one `WINEPREFIX` across containers makes Player 2's Wine connect to
/// Player 1's `wineserver` in Container 1, where cross-namespace `WriteProcessMemory`
/// during DLL injection fails with `ERROR_ACCESS_DENIED` (`os error 5`). Giving each
/// secondary slot its own compatdata directory under `data_dir/prefixes/` gives every
/// container its own in-namespace `wineserver` without touching Steam's `compatdata/`.
pub fn compat_data_for_split_slot(
    exe: &Path,
    data_dir: &Path,
    slot: u32,
    count: u32,
    has_compat_data: bool,
) -> Option<(PathBuf, PathBuf)> {
    if count <= 1 || slot == 0 || !has_compat_data {
        return None;
    }
    let slug = prefix_slug(exe);
    let compat = data_dir
        .join("prefixes")
        .join(format!("{slug}-p{}", slot + 1));
    let pfx = compat.join("pfx");
    Some((compat, pfx))
}

/// Returns the per-game shared shader cache root (`data_dir/shader-cache/<slug>`) so
/// isolated split-screen Proton prefixes reuse compiled DXVK, VKD3D-Proton, and Mesa
/// shader caches across all player slots instead of recompiling per prefix.
pub fn shared_shader_cache_dir(exe: &Path, data_dir: &Path) -> PathBuf {
    data_dir.join("shader-cache").join(prefix_slug(exe))
}

/// Returns the per-slot `PROTON_LOG_DIR` subdirectory so `PROTON_LOG=1` writes
/// `steam-$SteamGameId.log` to distinct folders per split-screen player instead of
/// unlinking earlier slots' logs on startup.
pub fn proton_log_dir_for_slot(
    base_dir: Option<&Path>,
    home: Option<&Path>,
    data_dir: &Path,
    slot: u32,
) -> PathBuf {
    let base = base_dir
        .or(home)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_dir.join("logs"));
    base.join(format!("peerparty-p{}", slot + 1))
}

/// Environment variable names and per-backend cache directories under the shared
/// split-screen shader cache root for `exe`.
///
/// `VKD3D_SHADER_CACHE_PATH` is isolated per slot for `slot >= 1` because `vkd3d-proton`
/// opens `<cache>.write` with `O_CREAT | O_EXCL` and unlinks it during startup merge, so
/// concurrent split-screen instances sharing one directory would race on or delete each
/// other's active `.write` file. Call [`seed_vkd3d_slot_cache`] to warm secondary slots
/// from slot 0's merged `*.cache` files.
pub fn shared_shader_cache_env(
    exe: &Path,
    data_dir: &Path,
    slot: u32,
) -> [(&'static str, PathBuf); 3] {
    let root = shared_shader_cache_dir(exe, data_dir);
    let dxvk = root.join("dxvk");
    let vkd3d = if slot == 0 {
        root.join("vkd3d")
    } else {
        root.join(format!("vkd3d-slot-{slot}"))
    };
    [
        ("DXVK_STATE_CACHE_PATH", dxvk),
        ("VKD3D_SHADER_CACHE_PATH", vkd3d),
        ("MESA_SHADER_CACHE_DIR", root.join("mesa")),
    ]
}

/// Copies `src` to `dst`, attempting a zero-byte Linux CoW reflink (`FICLONE`) first
/// to avoid full-byte duplication of large `vkd3d-proton` shader caches on btrfs/XFS.
fn clone_or_copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;

        // Linux `FICLONE` ioctl (`_IOW(0x94, 9, int)`): atomic CoW extent clone.
        const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
        let mut src_file = fs::File::open(src)?;
        let mut dst_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)?;
        // SAFETY: Both `dst_file` and `src_file` are live open file descriptors owned by
        // this function, and `FICLONE` reads the source fd by value without retaining it.
        if unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        std::io::copy(&mut src_file, &mut dst_file).map(|_| ())
    }
    #[cfg(not(target_os = "linux"))]
    {
        fs::copy(src, dst).map(|_| ())
    }
}

/// Seeds a secondary split-screen slot's isolated `vkd3d-proton` cache directory from
/// slot 0's already-merged `*.cache` files (never copying in-flight `*.cache.write`
/// files) when the slot directory does not already contain a `.cache` file.
pub fn seed_vkd3d_slot_cache(exe: &Path, data_dir: &Path, slot: u32) {
    if slot == 0 {
        return;
    }
    let root = shared_shader_cache_dir(exe, data_dir);
    let src_dir = root.join("vkd3d");
    let dst_dir = root.join(format!("vkd3d-slot-{slot}"));
    if fs::create_dir_all(&dst_dir).is_err() {
        return;
    }
    let already_seeded = fs::read_dir(&dst_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("cache"));
    if already_seeded {
        return;
    }
    let Ok(rd) = fs::read_dir(&src_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("cache") {
            let file_name = entry.file_name();
            let dst = dst_dir.join(&file_name);
            if !dst.exists() {
                static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
                let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let mut tmp_name = file_name;
                tmp_name.push(format!(".tmp.{}.{}", std::process::id(), seq));
                let tmp = dst_dir.join(tmp_name);
                if clone_or_copy_file(&path, &tmp).is_ok() {
                    if fs::rename(&tmp, &dst).is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }
}
