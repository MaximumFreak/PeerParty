//! Runtime staging of PeerParty's native Linux Vulkan implicit capture layer
//! (`libpeerparty_vk_layer.so` + `VkLayer_peerparty_capture.json`) for zero-copy
//! DMA-BUF split-screen frame sharing.
//!
//! AppImage FUSE mounts live under `/tmp/.mount_*`, which SteamOS's `pressure-vessel`
//! container hides behind a private tmpfs. Copying the `.so` and generating its Vulkan
//! layer manifest under `<data_dir>/vk_layer/` (`~/.local/share/peerparty/vk_layer/`)
//! makes both visible to Proton/Wine Vulkan loaders inside the container.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Shared library filename for the 64-bit native Linux Vulkan capture layer.
pub const LAYER_SO_NAME: &str = "libpeerparty_vk_layer.so";
/// Shared library filename for the staged 32-bit native Linux Vulkan capture layer
/// (used by 32-bit Linux games and 32-bit Windows games under Proton/Wine).
pub const LAYER_SO_32_NAME: &str = "libpeerparty_vk_layer32.so";
/// Vulkan implicit layer manifest filename generated beside the staged 64-bit `.so`.
pub const LAYER_MANIFEST_NAME: &str = "VkLayer_peerparty_capture.json";
/// Vulkan implicit layer manifest filename generated beside the staged 32-bit `.so`.
pub const LAYER_MANIFEST_32_NAME: &str = "VkLayer_peerparty_capture_32.json";
/// Subdirectory under `<data_dir>` holding the staged layer `.so` and JSON manifest.
pub const LAYER_DIR_NAME: &str = "vk_layer";
/// Registered Khronos layer name in `VkLayer_peerparty_capture.json`.
pub const LAYER_NAME: &str = "VK_LAYER_PEERPARTY_capture";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_tmp_path(dir: &Path, stem: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{stem}.tmp.{}.{seq}", std::process::id()))
}

fn json_escape(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let b = c as u8;
                out.push_str("\\u00");
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out
}

/// Builds the Khronos Vulkan implicit layer manifest JSON referencing `library_path`
/// for `library_arch` (`"64"` or `"32"`) and the prefixed C symbols exported by
/// `vk_layer/src/lib.rs` (prefixed so preloading the same `.so` via `LD_PRELOAD` for
/// OpenGL DMA-BUF capture never collides with `libvulkan.so.1`).
pub fn manifest_json_for_arch(library_path: &Path, library_arch: &str) -> String {
    let escaped = json_escape(&library_path.to_string_lossy());
    let arch = json_escape(library_arch);
    format!(
        "{{\n  \"file_format_version\": \"1.2.1\",\n  \"layer\": {{\n    \"name\": \"{LAYER_NAME}\",\n    \"type\": \"GLOBAL\",\n    \"library_path\": \"{escaped}\",\n    \"library_arch\": \"{arch}\",\n    \"api_version\": \"1.3.0\",\n    \"implementation_version\": \"1\",\n    \"description\": \"PeerParty zero-copy DMA-BUF split-screen capture layer\",\n    \"functions\": {{\n      \"vkNegotiateLoaderLayerInterfaceVersion\": \"peerparty_vkNegotiateLoaderLayerInterfaceVersion\",\n      \"vkGetInstanceProcAddr\": \"peerparty_vkGetInstanceProcAddr\",\n      \"vkGetDeviceProcAddr\": \"peerparty_vkGetDeviceProcAddr\"\n    }},\n    \"enable_environment\": {{\n      \"PEERPARTY_VK_LAYER\": \"1\"\n    }},\n    \"disable_environment\": {{\n      \"DISABLE_PEERPARTY_VK_LAYER\": \"1\"\n    }}\n  }}\n}}\n"
    )
}

/// Builds the 64-bit Khronos Vulkan implicit layer manifest JSON referencing `library_path`.
pub fn manifest_json(library_path: &Path) -> String {
    manifest_json_for_arch(library_path, "64")
}

/// Builds the 32-bit Khronos Vulkan implicit layer manifest JSON referencing `library_path`.
pub fn manifest_json_32(library_path: &Path) -> String {
    manifest_json_for_arch(library_path, "32")
}

/// Locates the 64-bit `libpeerparty_vk_layer.so` relative to the running executable:
/// 1. `../lib/libpeerparty_vk_layer.so` (AppImage `usr/bin/peerparty` -> `usr/lib/`).
/// 2. Sibling `libpeerparty_vk_layer.so` (dev `target/release/` or `target/debug/`).
pub fn find_layer_so(self_exe: Option<&Path>) -> Option<PathBuf> {
    let me = self_exe?;
    let mut candidates = Vec::with_capacity(2);
    if let Some(prefix) = me.parent().and_then(Path::parent) {
        candidates.push(prefix.join("lib").join(LAYER_SO_NAME));
    }
    candidates.push(me.with_file_name(LAYER_SO_NAME));
    candidates.into_iter().find(|p| p.is_file())
}

/// Locates the 32-bit `libpeerparty_vk_layer.so` relative to the running executable:
/// 1. `../lib32/libpeerparty_vk_layer.so` (AppImage `usr/bin/peerparty` -> `usr/lib32/`).
/// 2. Sibling `libpeerparty_vk_layer32.so` (unpacked install or flat release bundle).
/// 3. `../i686-unknown-linux-gnu/<profile>/libpeerparty_vk_layer.so` (dev `target/`).
pub fn find_layer_so_32(self_exe: Option<&Path>) -> Option<PathBuf> {
    let me = self_exe?;
    let mut candidates = Vec::with_capacity(3);
    if let Some(prefix) = me.parent().and_then(Path::parent) {
        candidates.push(prefix.join("lib32").join(LAYER_SO_NAME));
        if let Some(profile) = me.parent().and_then(Path::file_name) {
            candidates.push(
                prefix
                    .join("i686-unknown-linux-gnu")
                    .join(profile)
                    .join(LAYER_SO_NAME),
            );
        }
    }
    candidates.push(me.with_file_name(LAYER_SO_32_NAME));
    candidates.into_iter().find(|p| p.is_file())
}

/// User-wide Khronos Vulkan implicit layer manifest directory:
/// `${XDG_DATA_HOME:-$HOME/.local/share}/vulkan/implicit_layer.d`.
pub fn default_implicit_layer_dir() -> Option<PathBuf> {
    peerparty_rt::os::linux::xdg_dir("XDG_DATA_HOME", ".local/share")
        .map(|d| d.join("vulkan").join("implicit_layer.d"))
}

fn write_manifest_atomic(dir: &Path, filename: &str, manifest: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let manifest_path = dir.join(filename);
    let manifest_current = fs::read_to_string(&manifest_path).ok().as_deref() == Some(manifest);
    if !manifest_current {
        let tmp_json = unique_tmp_path(dir, filename);
        if let Err(e) =
            fs::write(&tmp_json, manifest).and_then(|_| fs::rename(&tmp_json, &manifest_path))
        {
            let _ = fs::remove_file(&tmp_json);
            return Err(e);
        }
    }
    Ok(())
}

fn copy_so_atomic(src_so: &Path, dst_so: &Path) -> io::Result<()> {
    let parent = dst_so.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let up_to_date = match (fs::metadata(src_so), fs::metadata(dst_so)) {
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
        return Ok(());
    }
    let tmp_so = unique_tmp_path(parent, LAYER_SO_NAME);
    let copy_res = fs::copy(src_so, &tmp_so).and_then(|_| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_so, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&tmp_so, dst_so)
    });
    if let Err(e) = copy_res {
        let _ = fs::remove_file(&tmp_so);
        return Err(e);
    }
    Ok(())
}

/// Ensures a per-arch 64-bit `LD_PRELOAD` alias (`lib/` for Arch/SteamOS hosts,
/// `lib64/` for Fedora/openSUSE hosts, and `lib/x86_64-linux-gnu/` for Debian-based
/// Sniper containers) points to the staged `.so`, using an atomic relative symlink on
/// Unix with an atomic copy fallback.
fn ensure_arch_preload_link(
    target_rel: &str,
    link_path: &Path,
    staged_so: &Path,
) -> io::Result<()> {
    let parent = link_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        if fs::read_link(link_path).ok().as_deref() == Some(Path::new(target_rel)) {
            return Ok(());
        }
        let tmp = unique_tmp_path(parent, LAYER_SO_NAME);
        if std::os::unix::fs::symlink(target_rel, &tmp).is_ok() {
            if fs::rename(&tmp, link_path).is_ok() {
                return Ok(());
            }
            let _ = fs::remove_file(&tmp);
        }
    }
    let _ = target_rel;
    copy_so_atomic(staged_so, link_path)
}

/// Returns the `$LIB`-tokenized `LD_PRELOAD` path (`<layer_dir>/$LIB/libpeerparty_vk_layer.so`)
/// so both `pressure-vessel`'s `pv-adverb` (Sniper: `lib/x86_64-linux-gnu` / `lib/i386-linux-gnu`)
/// and host `ld.so` (Arch/SteamOS: `lib` / `lib32`, Fedora/openSUSE: `lib64`) load the
/// architecture-matching capture library (skipping 32-bit cleanly if no 32-bit `.so` was staged).
pub fn ld_preload_path(layer_dir: &Path) -> PathBuf {
    layer_dir.join("$LIB").join(LAYER_SO_NAME)
}

fn stage_layer_32(src_32: &Path, layer_dir: &Path, implicit_dir: Option<&Path>) -> io::Result<()> {
    let staged_so_32 = layer_dir.join(LAYER_SO_32_NAME);
    copy_so_atomic(src_32, &staged_so_32)?;
    ensure_arch_preload_link(
        &format!("../{LAYER_SO_32_NAME}"),
        &layer_dir.join("lib32").join(LAYER_SO_NAME),
        &staged_so_32,
    )?;
    ensure_arch_preload_link(
        &format!("../../{LAYER_SO_32_NAME}"),
        &layer_dir
            .join("lib")
            .join("i386-linux-gnu")
            .join(LAYER_SO_NAME),
        &staged_so_32,
    )?;

    let manifest_32 = manifest_json_32(&staged_so_32);
    write_manifest_atomic(layer_dir, LAYER_MANIFEST_32_NAME, &manifest_32)?;

    if let Some(imp_dir) = implicit_dir
        && imp_dir != layer_dir
        && let Err(e) = write_manifest_atomic(imp_dir, LAYER_MANIFEST_32_NAME, &manifest_32)
    {
        eprintln!(
            "peerparty: vk_layer: couldn't write 32-bit implicit manifest into {}: {e}",
            imp_dir.display()
        );
    }
    Ok(())
}

fn cleanup_stale_layer_32(layer_dir: &Path, implicit_dir: Option<&Path>) {
    let _ = fs::remove_file(layer_dir.join(LAYER_SO_32_NAME));
    let _ = fs::remove_file(layer_dir.join("lib32").join(LAYER_SO_NAME));
    let _ = fs::remove_dir(layer_dir.join("lib32"));
    let _ = fs::remove_file(
        layer_dir
            .join("lib")
            .join("i386-linux-gnu")
            .join(LAYER_SO_NAME),
    );
    let _ = fs::remove_dir(layer_dir.join("lib").join("i386-linux-gnu"));
    let _ = fs::remove_file(layer_dir.join(LAYER_MANIFEST_32_NAME));
    if let Some(imp_dir) = implicit_dir
        && imp_dir != layer_dir
    {
        let _ = fs::remove_file(imp_dir.join(LAYER_MANIFEST_32_NAME));
    }
}

/// Stages `src_so` (64-bit) and optional `src_so_32` (32-bit) along with their generated
/// manifest JSON files into `<data_dir>/vk_layer/` using atomic temp-file + rename writes
/// so concurrent slot launches never observe partial files, populates `$LIB` aliases
/// (`lib/`, `lib64/`, `lib/x86_64-linux-gnu/` for 64-bit; `lib32/`, `lib/i386-linux-gnu/`
/// when 32-bit is provided), and best-effort mirrors the manifests into `implicit_dir`
/// (normally `${XDG_DATA_HOME:-$HOME/.local/share}/vulkan/implicit_layer.d`). Skips
/// copying a `.so` when the staged copy already matches length and mtime. Optional 32-bit
/// staging failures log and keep 64-bit capture active; omitting `src_so_32` cleans up
/// any stale 32-bit files from earlier installs.
pub fn stage_layer_from_pair(
    src_so: &Path,
    src_so_32: Option<&Path>,
    data_dir: &Path,
    implicit_dir: Option<&Path>,
) -> io::Result<PathBuf> {
    let layer_dir = data_dir.join(LAYER_DIR_NAME);
    fs::create_dir_all(&layer_dir)?;

    let staged_so = layer_dir.join(LAYER_SO_NAME);
    copy_so_atomic(src_so, &staged_so)?;
    ensure_arch_preload_link(
        &format!("../{LAYER_SO_NAME}"),
        &layer_dir.join("lib").join(LAYER_SO_NAME),
        &staged_so,
    )?;
    ensure_arch_preload_link(
        &format!("../{LAYER_SO_NAME}"),
        &layer_dir.join("lib64").join(LAYER_SO_NAME),
        &staged_so,
    )?;
    ensure_arch_preload_link(
        &format!("../../{LAYER_SO_NAME}"),
        &layer_dir
            .join("lib")
            .join("x86_64-linux-gnu")
            .join(LAYER_SO_NAME),
        &staged_so,
    )?;

    let manifest = manifest_json(&staged_so);
    write_manifest_atomic(&layer_dir, LAYER_MANIFEST_NAME, &manifest)?;

    if let Some(imp_dir) = implicit_dir
        && imp_dir != layer_dir.as_path()
        && let Err(e) = write_manifest_atomic(imp_dir, LAYER_MANIFEST_NAME, &manifest)
    {
        eprintln!(
            "peerparty: vk_layer: couldn't write implicit manifest into {}: {e}",
            imp_dir.display()
        );
    }

    if let Some(src_32) = src_so_32 {
        if let Err(e) = stage_layer_32(src_32, &layer_dir, implicit_dir) {
            eprintln!(
                "peerparty: vk_layer: couldn't stage 32-bit {} into {}: {e}; 64-bit capture remains active",
                src_32.display(),
                layer_dir.display()
            );
        }
    } else {
        cleanup_stale_layer_32(&layer_dir, implicit_dir);
    }

    Ok(layer_dir)
}

/// Stages `src_so` (64-bit only) and its generated manifest JSON into `<data_dir>/vk_layer/`.
pub fn stage_layer_from(
    src_so: &Path,
    data_dir: &Path,
    implicit_dir: Option<&Path>,
) -> io::Result<PathBuf> {
    stage_layer_from_pair(src_so, None, data_dir, implicit_dir)
}

/// Locates and stages the 64-bit (and optional 32-bit) Vulkan capture layer into
/// `<data_dir>/vk_layer/` and mirrors manifests into
/// `${XDG_DATA_HOME:-$HOME/.local/share}/vulkan/implicit_layer.d`.
/// Fails open cleanly by logging and returning `None` so callers fall back to CPU SHM.
pub fn stage_layer(self_exe: Option<&Path>, data_dir: &Path) -> Option<PathBuf> {
    let Some(src_so) = find_layer_so(self_exe) else {
        eprintln!("peerparty: vk_layer: {LAYER_SO_NAME} not found; using CPU SHM frame path");
        return None;
    };
    let src_so_32 = find_layer_so_32(self_exe);
    let implicit_dir = default_implicit_layer_dir();
    match stage_layer_from_pair(
        &src_so,
        src_so_32.as_deref(),
        data_dir,
        implicit_dir.as_deref(),
    ) {
        Ok(dir) => Some(dir),
        Err(e) => {
            eprintln!(
                "peerparty: vk_layer: couldn't stage {} into {}: {e}; using CPU SHM frame path",
                src_so.display(),
                data_dir.display()
            );
            None
        }
    }
}

/// Appends `layer_dir` to an existing `VK_ADD_IMPLICIT_LAYER_PATH` value using `:`,
/// avoiding duplicate entries when `layer_dir` is already present.
pub fn append_vk_layer_path(existing: Option<&str>, layer_dir: &Path) -> String {
    let dir_str = layer_dir.to_string_lossy();
    match existing.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prev) => {
            if prev.split(':').any(|entry| entry == dir_str.as_ref()) {
                prev.to_string()
            } else {
                format!("{prev}:{dir_str}")
            }
        }
        None => dir_str.into_owned(),
    }
}

/// Returns `true` when zero-copy OpenGL DMA-BUF capture should be preloaded via
/// `LD_PRELOAD` (default on unless `PEERPARTY_GL_LAYER` is explicitly set to `0`/`off`/`false`/`no`).
pub fn should_preload_gl_layer(gl_layer_env: Option<&str>) -> bool {
    gl_layer_env.and_then(peerparty_protocol::env::parse_bool) != Some(false)
}

fn is_mangohud_preload_token(token: &str) -> bool {
    let file_name = token.rsplit('/').next().unwrap_or(token);
    file_name.starts_with("libMangoHud") && file_name.contains(".so")
}

fn is_obs_glcapture_preload_token(token: &str) -> bool {
    let file_name = token.rsplit('/').next().unwrap_or(token);
    file_name.starts_with("libobs_glcapture") && file_name.contains(".so")
}

fn strip_ld_preload_matching(
    existing: Option<&str>,
    should_strip: impl Fn(&str) -> bool,
) -> Option<String> {
    let prev = existing?;
    let kept: Vec<&str> = prev
        .split(|c: char| c == ':' || c.is_ascii_whitespace())
        .filter(|entry| !entry.is_empty() && !should_strip(entry))
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(":"))
    }
}

/// Removes MangoHud preload libraries (`libMangoHud*.so*`) from an `LD_PRELOAD`
/// value, splitting on `:` and ASCII whitespace as `ld.so` does and preserving
/// all other entries in order. Returns `None` if no entries remain.
pub fn strip_mangohud_ld_preload(existing: Option<&str>) -> Option<String> {
    strip_ld_preload_matching(existing, is_mangohud_preload_token)
}

/// Removes `obs-vkcapture` OpenGL preload libraries (`libobs_glcapture*.so*`) from an
/// `LD_PRELOAD` value, splitting on `:` and ASCII whitespace as `ld.so` does and
/// preserving all other entries in order. Returns `None` if no entries remain.
pub fn strip_obs_glcapture_ld_preload(existing: Option<&str>) -> Option<String> {
    strip_ld_preload_matching(existing, is_obs_glcapture_preload_token)
}

/// Returns `true` when an `LD_PRELOAD` value contains GameMode's auto-preload library
/// (`libgamemodeauto*.so*`).
pub fn has_gamemode_preload(existing: Option<&str>) -> bool {
    existing.is_some_and(|prev| {
        prev.split(|c: char| c == ':' || c.is_ascii_whitespace())
            .any(|entry| {
                let file_name = entry.rsplit('/').next().unwrap_or(entry);
                file_name.starts_with("libgamemodeauto") && file_name.contains(".so")
            })
    })
}

/// Prepends `library_path` ahead of an existing `LD_PRELOAD` value using `:`,
/// deduplicating any prior occurrence whether the existing list is colon- or
/// space-separated.
pub fn prepend_ld_preload(existing: Option<&str>, library_path: &Path) -> String {
    let lib_str = library_path.to_string_lossy();
    let mut entries = vec![lib_str.as_ref()];
    if let Some(prev) = existing {
        for entry in prev.split(|c: char| c == ':' || c.is_ascii_whitespace()) {
            if !entry.is_empty() && entry != lib_str.as_ref() {
                entries.push(entry);
            }
        }
    }
    entries.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "peerparty-vklayer-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn manifest_json_has_expected_fields_and_escapes_path() {
        let lib =
            Path::new("/home/player/.local/share/peerparty/vk_layer/libpeerparty_vk_layer.so");
        let text = manifest_json(lib);
        let json = peerparty_protocol::Json::parse(&text).expect("valid manifest JSON");
        assert_eq!(json.get("file_format_version").as_str(), Some("1.2.1"));
        let layer = json.get("layer");
        assert_eq!(layer.get("name").as_str(), Some(LAYER_NAME));
        assert_eq!(layer.get("type").as_str(), Some("GLOBAL"));
        assert_eq!(
            layer.get("library_path").as_str(),
            Some(lib.to_string_lossy().as_ref())
        );
        assert_eq!(layer.get("library_arch").as_str(), Some("64"));
        let funcs = layer.get("functions");
        assert_eq!(
            funcs.get("vkNegotiateLoaderLayerInterfaceVersion").as_str(),
            Some("peerparty_vkNegotiateLoaderLayerInterfaceVersion")
        );
        assert_eq!(
            funcs.get("vkGetInstanceProcAddr").as_str(),
            Some("peerparty_vkGetInstanceProcAddr")
        );
        assert_eq!(
            funcs.get("vkGetDeviceProcAddr").as_str(),
            Some("peerparty_vkGetDeviceProcAddr")
        );
        assert_eq!(
            layer
                .get("enable_environment")
                .get("PEERPARTY_VK_LAYER")
                .as_str(),
            Some("1")
        );
        assert_eq!(
            layer
                .get("disable_environment")
                .get("DISABLE_PEERPARTY_VK_LAYER")
                .as_str(),
            Some("1")
        );

        // Verify backslashes and quotes in paths escape cleanly into valid JSON.
        let tricky = Path::new(r#"C:\Users\p "1"\vk_layer\libpeerparty_vk_layer.so"#);
        let tricky_json =
            peerparty_protocol::Json::parse(&manifest_json(tricky)).expect("escaped JSON");
        assert_eq!(
            tricky_json.get("layer").get("library_path").as_str(),
            Some(tricky.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn find_layer_so_checks_appimage_lib_and_sibling() {
        let root = temp_test_dir("find");

        // AppImage layout: usr/bin/peerparty -> usr/lib/libpeerparty_vk_layer.so
        let app_bin = root.join("app/usr/bin/peerparty");
        let app_lib = root.join("app/usr/lib").join(LAYER_SO_NAME);
        fs::create_dir_all(app_bin.parent().unwrap()).unwrap();
        fs::create_dir_all(app_lib.parent().unwrap()).unwrap();
        fs::write(&app_bin, b"bin").unwrap();
        fs::write(&app_lib, b"so").unwrap();
        assert_eq!(find_layer_so(Some(&app_bin)), Some(app_lib));

        // Dev build layout: target/release/peerparty -> target/release/libpeerparty_vk_layer.so
        let dev_bin = root.join("dev/target/release/peerparty");
        let dev_so = root.join("dev/target/release").join(LAYER_SO_NAME);
        fs::create_dir_all(dev_bin.parent().unwrap()).unwrap();
        fs::write(&dev_bin, b"bin").unwrap();
        fs::write(&dev_so, b"so").unwrap();
        assert_eq!(find_layer_so(Some(&dev_bin)), Some(dev_so));

        // Missing layout fails open with None.
        let empty_bin = root.join("empty/bin/peerparty");
        fs::create_dir_all(empty_bin.parent().unwrap()).unwrap();
        fs::write(&empty_bin, b"bin").unwrap();
        assert_eq!(find_layer_so(Some(&empty_bin)), None);
        assert_eq!(find_layer_so(None), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_layer_from_copies_atomically_and_updates_on_change() {
        let root = temp_test_dir("stage");
        let src_so = root.join(LAYER_SO_NAME);
        let data_dir = root.join("data");
        let implicit_dir = root.join("xdg_data/vulkan/implicit_layer.d");
        fs::write(&src_so, b"\x7fELF-v1").unwrap();

        let staged_dir =
            stage_layer_from(&src_so, &data_dir, Some(&implicit_dir)).expect("initial stage");
        assert_eq!(staged_dir, data_dir.join(LAYER_DIR_NAME));
        let staged_so = staged_dir.join(LAYER_SO_NAME);
        let manifest_path = staged_dir.join(LAYER_MANIFEST_NAME);
        let implicit_manifest_path = implicit_dir.join(LAYER_MANIFEST_NAME);
        assert_eq!(fs::read(&staged_so).unwrap(), b"\x7fELF-v1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&staged_so).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
        for path in [&manifest_path, &implicit_manifest_path] {
            let manifest_text = fs::read_to_string(path).unwrap();
            let parsed = peerparty_protocol::Json::parse(&manifest_text).expect("manifest parses");
            assert_eq!(
                parsed.get("layer").get("library_path").as_str(),
                Some(staged_so.to_string_lossy().as_ref())
            );
            assert_eq!(parsed.get("layer").get("library_arch").as_str(), Some("64"));
        }

        // Re-staging an unchanged .so succeeds and leaves no stray temp files.
        let staged_dir2 =
            stage_layer_from(&src_so, &data_dir, Some(&implicit_dir)).expect("repeat stage");
        assert_eq!(staged_dir2, staged_dir);
        let mut entries: Vec<String> = fs::read_dir(&staged_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                LAYER_MANIFEST_NAME.to_string(),
                "lib".to_string(),
                "lib64".to_string(),
                LAYER_SO_NAME.to_string(),
            ]
        );
        // 64-bit $LIB aliases resolve to the staged .so while 32-bit paths remain absent.
        let lib_so = staged_dir.join("lib").join(LAYER_SO_NAME);
        let lib64_so = staged_dir.join("lib64").join(LAYER_SO_NAME);
        let multiarch_so = staged_dir
            .join("lib")
            .join("x86_64-linux-gnu")
            .join(LAYER_SO_NAME);
        assert_eq!(fs::read(&lib_so).unwrap(), b"\x7fELF-v1");
        assert_eq!(fs::read(&lib64_so).unwrap(), b"\x7fELF-v1");
        assert_eq!(fs::read(&multiarch_so).unwrap(), b"\x7fELF-v1");
        assert!(!staged_dir.join("lib32").exists());
        assert!(!staged_dir.join("lib").join("i386-linux-gnu").exists());
        assert_eq!(
            ld_preload_path(&staged_dir),
            staged_dir.join("$LIB").join(LAYER_SO_NAME)
        );
        let imp_entries: Vec<String> = fs::read_dir(&implicit_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(imp_entries.len(), 1);

        // Updating the source .so length triggers a fresh atomic copy and updates $LIB targets.
        fs::write(&src_so, b"\x7fELF-v2-longer").unwrap();
        stage_layer_from(&src_so, &data_dir, None).expect("updated stage");
        assert_eq!(fs::read(&staged_so).unwrap(), b"\x7fELF-v2-longer");
        assert_eq!(fs::read(&lib_so).unwrap(), b"\x7fELF-v2-longer");
        assert_eq!(fs::read(&lib64_so).unwrap(), b"\x7fELF-v2-longer");
        assert_eq!(fs::read(&multiarch_so).unwrap(), b"\x7fELF-v2-longer");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn find_layer_so_32_checks_appimage_lib32_sibling_and_dev_target() {
        let root = temp_test_dir("find32");

        // AppImage layout: usr/bin/peerparty -> usr/lib32/libpeerparty_vk_layer.so
        let app_bin = root.join("app/usr/bin/peerparty");
        let app_lib32 = root.join("app/usr/lib32").join(LAYER_SO_NAME);
        fs::create_dir_all(app_bin.parent().unwrap()).unwrap();
        fs::create_dir_all(app_lib32.parent().unwrap()).unwrap();
        fs::write(&app_bin, b"bin").unwrap();
        fs::write(&app_lib32, b"so32").unwrap();
        assert_eq!(find_layer_so_32(Some(&app_bin)), Some(app_lib32));

        // Unpacked install layout: sibling libpeerparty_vk_layer32.so
        let unpacked_bin = root.join("unpacked/peerparty");
        let unpacked_so32 = root.join("unpacked").join(LAYER_SO_32_NAME);
        fs::create_dir_all(unpacked_bin.parent().unwrap()).unwrap();
        fs::write(&unpacked_bin, b"bin").unwrap();
        fs::write(&unpacked_so32, b"so32").unwrap();
        assert_eq!(find_layer_so_32(Some(&unpacked_bin)), Some(unpacked_so32));

        // Dev build layout: target/release/peerparty -> target/i686-unknown-linux-gnu/release/libpeerparty_vk_layer.so
        let dev_bin = root.join("dev/target/release/peerparty");
        let dev_so32 = root
            .join("dev/target/i686-unknown-linux-gnu/release")
            .join(LAYER_SO_NAME);
        fs::create_dir_all(dev_bin.parent().unwrap()).unwrap();
        fs::create_dir_all(dev_so32.parent().unwrap()).unwrap();
        fs::write(&dev_bin, b"bin").unwrap();
        fs::write(&dev_so32, b"so32").unwrap();
        assert_eq!(find_layer_so_32(Some(&dev_bin)), Some(dev_so32));

        // Missing layout fails open with None.
        let empty_bin = root.join("empty/bin/peerparty");
        fs::create_dir_all(empty_bin.parent().unwrap()).unwrap();
        fs::write(&empty_bin, b"bin").unwrap();
        assert_eq!(find_layer_so_32(Some(&empty_bin)), None);
        assert_eq!(find_layer_so_32(None), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_layer_from_pair_stages_32bit_so_manifest_and_lib_aliases() {
        let root = temp_test_dir("stage32");
        let src_so_64 = root.join(LAYER_SO_NAME);
        let src_so_32 = root.join(LAYER_SO_32_NAME);
        let data_dir = root.join("data");
        let implicit_dir = root.join("xdg_data/vulkan/implicit_layer.d");
        fs::write(&src_so_64, b"\x7fELF64-v1").unwrap();
        fs::write(&src_so_32, b"\x7fELF32-v1").unwrap();

        let staged_dir =
            stage_layer_from_pair(&src_so_64, Some(&src_so_32), &data_dir, Some(&implicit_dir))
                .expect("stage 64+32");

        let staged_so_32 = staged_dir.join(LAYER_SO_32_NAME);
        let lib32_so = staged_dir.join("lib32").join(LAYER_SO_NAME);
        let i386_so = staged_dir
            .join("lib")
            .join("i386-linux-gnu")
            .join(LAYER_SO_NAME);
        assert_eq!(fs::read(&staged_so_32).unwrap(), b"\x7fELF32-v1");
        assert_eq!(fs::read(&lib32_so).unwrap(), b"\x7fELF32-v1");
        assert_eq!(fs::read(&i386_so).unwrap(), b"\x7fELF32-v1");

        for dir in [&staged_dir, &implicit_dir] {
            let m32_text = fs::read_to_string(dir.join(LAYER_MANIFEST_32_NAME)).unwrap();
            let parsed =
                peerparty_protocol::Json::parse(&m32_text).expect("32-bit manifest parses");
            assert_eq!(parsed.get("layer").get("name").as_str(), Some(LAYER_NAME));
            assert_eq!(parsed.get("layer").get("library_arch").as_str(), Some("32"));
            assert_eq!(
                parsed.get("layer").get("library_path").as_str(),
                Some(staged_so_32.to_string_lossy().as_ref())
            );
        }

        // Updating 32-bit .so updates staged file and $LIB aliases.
        fs::write(&src_so_32, b"\x7fELF32-v2-longer").unwrap();
        stage_layer_from_pair(&src_so_64, Some(&src_so_32), &data_dir, Some(&implicit_dir))
            .expect("re-stage updated 32-bit");
        assert_eq!(fs::read(&staged_so_32).unwrap(), b"\x7fELF32-v2-longer");
        assert_eq!(fs::read(&lib32_so).unwrap(), b"\x7fELF32-v2-longer");
        assert_eq!(fs::read(&i386_so).unwrap(), b"\x7fELF32-v2-longer");

        // Re-staging without a 32-bit .so removes stale 32-bit files and manifests while keeping 64-bit.
        stage_layer_from_pair(&src_so_64, None, &data_dir, Some(&implicit_dir))
            .expect("re-stage 64-bit only");
        assert!(!staged_so_32.exists());
        assert!(!lib32_so.exists());
        assert!(!i386_so.exists());
        assert!(!staged_dir.join("lib32").exists());
        assert!(!staged_dir.join("lib").join("i386-linux-gnu").exists());
        assert!(!staged_dir.join(LAYER_MANIFEST_32_NAME).exists());
        assert!(!implicit_dir.join(LAYER_MANIFEST_32_NAME).exists());
        assert_eq!(
            fs::read(staged_dir.join(LAYER_SO_NAME)).unwrap(),
            b"\x7fELF64-v1"
        );
        assert!(staged_dir.join(LAYER_MANIFEST_NAME).is_file());
        assert!(implicit_dir.join(LAYER_MANIFEST_NAME).is_file());

        // A missing/unreadable optional 32-bit .so logs and fails open without disabling 64-bit staging.
        let missing_32 = root.join("does-not-exist-32.so");
        let kept_dir = stage_layer_from_pair(
            &src_so_64,
            Some(&missing_32),
            &data_dir,
            Some(&implicit_dir),
        )
        .expect("64-bit staging succeeds when optional 32-bit fails");
        assert_eq!(kept_dir, staged_dir);
        assert_eq!(
            fs::read(staged_dir.join(LAYER_SO_NAME)).unwrap(),
            b"\x7fELF64-v1"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn append_vk_layer_path_handles_empty_existing_and_duplicate() {
        let dir = Path::new("/home/player/.local/share/peerparty/vk_layer");
        assert_eq!(
            append_vk_layer_path(None, dir),
            "/home/player/.local/share/peerparty/vk_layer"
        );
        assert_eq!(
            append_vk_layer_path(Some("   "), dir),
            "/home/player/.local/share/peerparty/vk_layer"
        );
        assert_eq!(
            append_vk_layer_path(Some("/usr/share/vulkan/implicit_layer.d"), dir),
            "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
        );
        assert_eq!(
            append_vk_layer_path(
                Some(
                    "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
                ),
                dir
            ),
            "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
        );
    }

    #[test]
    fn should_preload_gl_layer_defaults_on_and_honors_opt_out() {
        assert!(should_preload_gl_layer(None));
        assert!(should_preload_gl_layer(Some("")));
        assert!(should_preload_gl_layer(Some("1")));
        assert!(should_preload_gl_layer(Some("true")));
        assert!(should_preload_gl_layer(Some("on")));
        assert!(!should_preload_gl_layer(Some("0")));
        assert!(!should_preload_gl_layer(Some("off")));
        assert!(!should_preload_gl_layer(Some("false")));
        assert!(!should_preload_gl_layer(Some("no")));
        assert!(!should_preload_gl_layer(Some(" OFF ")));
    }

    #[test]
    fn prepend_ld_preload_prepends_and_deduplicates_colon_and_space_lists() {
        let lib =
            Path::new("/home/player/.local/share/peerparty/vk_layer/libpeerparty_vk_layer.so");
        let lib_str = lib.to_string_lossy();
        assert_eq!(prepend_ld_preload(None, lib), lib_str);
        assert_eq!(prepend_ld_preload(Some("   "), lib), lib_str);
        assert_eq!(
            prepend_ld_preload(Some("/usr/lib/gameoverlayrenderer.so"), lib),
            format!("{lib_str}:/usr/lib/gameoverlayrenderer.so")
        );
        // Existing colon-separated duplicate at the end is deduplicated and moved to front.
        let colon = format!("/usr/lib/a.so:{lib_str}");
        assert_eq!(
            prepend_ld_preload(Some(&colon), lib),
            format!("{lib_str}:/usr/lib/a.so")
        );
        // Existing space- or tab-separated duplicate is also deduplicated and moved to front.
        let space = format!("/usr/lib/a.so {lib_str} /usr/lib/b.so");
        assert_eq!(
            prepend_ld_preload(Some(&space), lib),
            format!("{lib_str}:/usr/lib/a.so:/usr/lib/b.so")
        );
        let tab = format!("/usr/lib/a.so\t{lib_str}");
        assert_eq!(
            prepend_ld_preload(Some(&tab), lib),
            format!("{lib_str}:/usr/lib/a.so")
        );
    }

    #[test]
    fn strip_mangohud_ld_preload_removes_mangohud_and_preserves_others() {
        assert_eq!(strip_mangohud_ld_preload(None), None);
        assert_eq!(strip_mangohud_ld_preload(Some("   ")), None);
        assert_eq!(
            strip_mangohud_ld_preload(Some(
                "/usr/$LIB/mangohud/libMangoHud_shim.so:/usr/$LIB/mangohud/libMangoHud_opengl.so"
            )),
            None
        );
        assert_eq!(
            strip_mangohud_ld_preload(Some(
                "/home/player/.local/share/peerparty/vk_layer/$LIB/libpeerparty_vk_layer.so:/usr/$LIB/mangohud/libMangoHud_dlsym.so /usr/lib/mangohud/libMangoHud.so.0:/usr/lib/libcustom.so"
            )),
            Some(
                "/home/player/.local/share/peerparty/vk_layer/$LIB/libpeerparty_vk_layer.so:/usr/lib/libcustom.so"
                    .to_string()
            )
        );
        // Non-MangoHud entries and non-.so paths are preserved intact.
        assert_eq!(
            strip_mangohud_ld_preload(Some(
                "/usr/lib/gameoverlayrenderer.so /tmp/libMangoHud_notes.txt"
            )),
            Some("/usr/lib/gameoverlayrenderer.so:/tmp/libMangoHud_notes.txt".to_string())
        );
    }

    #[test]
    fn strip_obs_glcapture_ld_preload_removes_obs_and_preserves_others() {
        assert_eq!(strip_obs_glcapture_ld_preload(None), None);
        assert_eq!(strip_obs_glcapture_ld_preload(Some("   ")), None);
        assert_eq!(
            strip_obs_glcapture_ld_preload(Some("/usr/$LIB/obs_glcapture/libobs_glcapture.so")),
            None
        );
        assert_eq!(
            strip_obs_glcapture_ld_preload(Some(
                "/home/player/.local/share/peerparty/vk_layer/$LIB/libpeerparty_vk_layer.so:/usr/$LIB/obs_glcapture/libobs_glcapture.so libgamemodeauto.so.0"
            )),
            Some(
                "/home/player/.local/share/peerparty/vk_layer/$LIB/libpeerparty_vk_layer.so:libgamemodeauto.so.0"
                    .to_string()
            )
        );
        assert_eq!(
            strip_obs_glcapture_ld_preload(Some("/tmp/libobs_glcapture_notes.txt")),
            Some("/tmp/libobs_glcapture_notes.txt".to_string())
        );
    }

    #[test]
    fn has_gamemode_preload_detects_bare_and_full_paths() {
        assert!(!has_gamemode_preload(None));
        assert!(!has_gamemode_preload(Some("/usr/lib/libcustom.so")));
        assert!(has_gamemode_preload(Some("libgamemodeauto.so.0")));
        assert!(has_gamemode_preload(Some(
            "/usr/lib/a.so /usr/$LIB/libgamemodeauto.so.0"
        )));
        assert!(!has_gamemode_preload(Some("/tmp/libgamemodeauto.txt")));
    }

    #[test]
    fn json_escape_matches_control_chars_and_utf8() {
        assert_eq!(json_escape("a\\b\"c\n\r\t"), "a\\\\b\\\"c\\n\\r\\t");
        assert_eq!(json_escape("café"), "café");
        for code in 0u8..0x20 {
            let ch = char::from(code);
            let s = ch.to_string();
            let got = json_escape(&s);
            let expected = match ch {
                '\n' => "\\n".to_string(),
                '\r' => "\\r".to_string(),
                '\t' => "\\t".to_string(),
                _ => format!("\\u{code:04x}"),
            };
            assert_eq!(got, expected, "mismatch for control byte 0x{code:02x}");
        }
    }
}
