//! Shared types, path/VDF helpers, and Proton/runtime discovery utilities.

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Returns `true` when `name` is a single normal path component with no separators,
/// traversal markers (`.` / `..`), NUL bytes, or Windows drive/root prefixes.
pub(super) fn is_single_normal_component(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// Returns `true` when `id` is a non-empty string of ASCII digits only.
pub(super) fn is_ascii_digits_only(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// Resolved compatibility runner and environment variables for a Windows `.exe` on Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRunner {
    /// Command prefix placed before `peerparty.exe --hosted <game.exe> ...`.
    /// Example: `["/.../SteamLinuxRuntime_sniper/_v2-entry-point", "--verb=waitforexitandrun", "--", "/.../Proton - Experimental/proton", "waitforexitandrun"]`.
    pub prefix_args: Vec<OsString>,
    /// Environment variables required by Proton / Wine (e.g. `STEAM_COMPAT_DATA_PATH`,
    /// `STEAM_COMPAT_CLIENT_INSTALL_PATH`, `STEAM_COMPAT_APP_ID`, `WINEPREFIX`).
    pub env: Vec<(String, String)>,
    /// Environment variables to unset in the child process unless explicitly overridden
    /// (e.g. `SteamGameId` for non-Steam Proton launches so Proton's `steam_helper` does
    /// not initialize `lsteamclient` against the host Steam client).
    pub env_remove: Vec<String>,
    /// Resolved compatdata / Wine prefix root (for save-path discovery as well).
    pub compat_data: Option<PathBuf>,
    /// Human-readable description for logs (e.g. `"Proton - Experimental (app 12345)"`).
    pub label: String,
}

/// Prefixes replaced or reserved by Steam Linux Runtime's `pressure-vessel` container
/// runtime that cannot be exposed reliably via `STEAM_COMPAT_MOUNTS` or host paths.
const PV_RESERVED_PREFIXES: &[&str] = &[
    "/usr",
    "/etc",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/app",
    "/var",
    "/run/user",
];

/// Returns `true` when `path` lies under a `pressure-vessel` reserved container prefix.
pub fn is_container_reserved_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    PV_RESERVED_PREFIXES.iter().copied().any(|prefix| {
        s == prefix || (s.starts_with(prefix) && s.as_bytes().get(prefix.len()) == Some(&b'/'))
    })
}

/// Joins unique, non-empty paths outside `home` (and outside `pressure-vessel` reserved
/// container prefixes) with `:` for `STEAM_COMPAT_MOUNTS` so Steam Linux Runtime's
/// `pressure-vessel` bind-mounts external libraries (e.g. SD cards) and symlink targets
/// outside `$HOME`.
pub fn compat_mounts_for_paths(home: &Path, paths: &[&Path]) -> Option<String> {
    let canon = |p: &Path| {
        #[cfg(unix)]
        {
            fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
        }
        #[cfg(not(unix))]
        {
            p.to_path_buf()
        }
    };
    let home_canon = if home.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        canon(home)
    };
    let mut mounts: Vec<String> = Vec::new();
    for p in paths {
        if p.as_os_str().is_empty() {
            continue;
        }
        let p_canon = canon(p);
        if is_container_reserved_path(&p_canon) {
            continue;
        }
        if !home_canon.as_os_str().is_empty() && p_canon.starts_with(&home_canon) {
            continue;
        }
        let s = p_canon.to_string_lossy().into_owned();
        if !mounts.contains(&s) {
            mounts.push(s);
        }
    }
    (!mounts.is_empty()).then(|| mounts.join(":"))
}

pub(super) fn join_library_paths(libraries: &[PathBuf]) -> Option<String> {
    if libraries.is_empty() {
        return None;
    }
    Some(
        libraries
            .iter()
            .map(|p| {
                if p.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
                {
                    p.to_string_lossy()
                } else {
                    std::borrow::Cow::Owned(p.join("steamapps").to_string_lossy().into_owned())
                }
            })
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// Finds Steam Linux Runtime (`sniper` > `SteamLinuxRuntime_4` > `soldier`) `_v2-entry-point`.
pub fn find_steam_linux_runtime(libraries: &[PathBuf]) -> Option<PathBuf> {
    for dir_name in [
        "SteamLinuxRuntime_sniper",
        "SteamLinuxRuntime_4",
        "SteamLinuxRuntime_soldier",
    ] {
        for lib in libraries {
            let common = if lib
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
            {
                lib.join("common")
            } else {
                lib.join("steamapps").join("common")
            };
            let entry = common.join(dir_name).join("_v2-entry-point");
            if entry.is_file() {
                return Some(entry);
            }
        }
    }
    None
}

/// Finds UMU's own container runtime (`steamrt3` > `steamrt4`) `_v2-entry-point` under
/// `$XDG_DATA_HOME/umu` or `~/.local/share/umu` when no Steam Linux Runtime is installed.
fn find_umu_linux_runtime(home: &Path, xdg_data_home: Option<&Path>) -> Option<PathBuf> {
    let mut bases = Vec::with_capacity(2);
    if let Some(xdg) = xdg_data_home.filter(|p| !p.as_os_str().is_empty()) {
        bases.push(xdg.join("umu"));
    }
    let default_base = home.join(".local/share/umu");
    if !bases.contains(&default_base) {
        bases.push(default_base);
    }
    for base in bases {
        for rt in ["steamrt3", "steamrt4"] {
            let entry = base.join(rt).join("_v2-entry-point");
            if entry.is_file() {
                return Some(entry);
            }
        }
    }
    None
}

pub(super) fn find_linux_runtime(
    libraries: &[PathBuf],
    home: &Path,
    xdg_data_home: Option<&Path>,
) -> Option<PathBuf> {
    find_steam_linux_runtime(libraries).or_else(|| find_umu_linux_runtime(home, xdg_data_home))
}

pub(super) fn find_proton_in_roots(
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
    preferred_tool: Option<&str>,
) -> Option<(PathBuf, String)> {
    let mut candidates: Vec<(i32, PathBuf, String)> = Vec::new();
    let pref_norm = preferred_tool.map(normalize_tool_name);

    // 1. Custom compatibility tools (GE-Proton, etc.) in compatibilitytools.d across all roots.
    let mut custom_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_custom: Vec<PathBuf> = Vec::new();
    for steam_root in steam_roots {
        for dir in [
            Some(steam_root.join("compatibilitytools.d")),
            steam_root.parent().map(|p| p.join("compatibilitytools.d")),
        ]
        .into_iter()
        .flatten()
        {
            let canon = canonical_or_lexical(&dir);
            if !seen_custom.contains(&canon) {
                seen_custom.push(canon);
                custom_dirs.push(dir);
            }
        }
    }
    for dir in custom_dirs {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let p = entry.path().join("proton");
            if p.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let score = tool_score(&name, pref_norm.as_deref(), true);
                candidates.push((score, p, name));
            }
        }
    }

    // 2. Official Steam Proton installations across all libraries.
    for lib in libraries {
        let common = lib.join("steamapps").join("common");
        let Ok(rd) = fs::read_dir(&common) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name
                .as_bytes()
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"proton"))
            {
                continue;
            }
            let p = entry.path().join("proton");
            if p.is_file() {
                let score = tool_score(&name, pref_norm.as_deref(), false);
                candidates.push((score, p, name));
            }
        }
    }

    candidates
        .into_iter()
        .min_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)))
        .map(|(_, p, n)| (p, n))
}

pub(super) fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

pub(super) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match out.components().next_back() {
                Some(std::path::Component::Normal(_)) => {
                    out.pop();
                }
                Some(std::path::Component::RootDir | std::path::Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(super) fn has_normal_component(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, std::path::Component::Normal(_)))
}

pub(super) fn canonical_or_lexical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path))
}

pub(super) fn exe_is_in_dir(exe: &Path, dir: &Path) -> bool {
    let norm_dir = lexical_normalize(dir);
    if !has_normal_component(&norm_dir) {
        return false;
    }
    let canon_dir = canonical_or_lexical(dir);
    (has_normal_component(&canon_dir) && canonical_or_lexical(exe).starts_with(&canon_dir))
        || lexical_normalize(exe).starts_with(&norm_dir)
}

pub(super) fn path_matches_exe(exe: &Path, candidate: &Path) -> bool {
    if candidate.as_os_str().is_empty() {
        return false;
    }
    canonical_or_lexical(exe) == canonical_or_lexical(candidate)
        || lexical_normalize(exe) == lexical_normalize(candidate)
}

pub(super) fn prefix_slug(exe: &Path) -> String {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let hash = peerparty_base::hash::fnv1a32(exe.to_string_lossy().as_bytes());
    let clean = clean.trim_matches('-');
    if clean.is_empty() {
        format!("game-{hash:08x}")
    } else {
        format!("{clean}-{hash:08x}")
    }
}

pub(super) fn normalize_tool_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(super) fn tool_score(dir_name: &str, preferred_norm: Option<&str>, is_custom: bool) -> i32 {
    let norm = normalize_tool_name(dir_name);
    if let Some(pref) = preferred_norm
        && (norm == pref || norm.contains(pref) || pref.contains(&norm))
    {
        return 10_000;
    }
    let mut score = if is_custom { 400 } else { 500 };
    if norm.contains("experimental") {
        score += 300;
    } else if norm.contains("hotfix") {
        score += 250;
    } else {
        // Prefer higher major Proton version (e.g. Proton 10 > Proton 9.0 > Proton 8.0).
        let ver: i32 = dir_name
            .split(|c: char| !c.is_ascii_digit())
            .find(|s| !s.is_empty())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        score += ver * 20;
    }
    score
}

pub(super) fn proton_compat_root(prefix: &Path) -> PathBuf {
    let norm = lexical_normalize(prefix);
    if norm.file_name().is_some_and(|n| n == "pfx")
        && let Some(parent) = norm.parent()
        && has_normal_component(parent)
    {
        return parent.to_path_buf();
    }
    norm
}

pub(super) fn contains_proton_ascii(bytes: &[u8]) -> bool {
    bytes.windows(6).any(|w| w.eq_ignore_ascii_case(b"proton"))
}

pub(super) fn build_proton_prefix_args(
    bin: PathBuf,
    is_proton: bool,
    libraries: &[PathBuf],
    home: &Path,
    xdg_data_home: Option<&Path>,
) -> Vec<OsString> {
    let mut prefix_args: Vec<OsString> = Vec::new();
    if is_proton && let Some(slr) = find_linux_runtime(libraries, home, xdg_data_home) {
        prefix_args.push(slr.into_os_string());
        prefix_args.push("--verb=waitforexitandrun".into());
        prefix_args.push("--".into());
    }
    prefix_args.push(bin.into_os_string());
    if is_proton {
        prefix_args.push("waitforexitandrun".into());
    }
    prefix_args
}

pub(super) fn build_proton_env(
    client_install: &Path,
    app_id_str: &str,
    install_path: &Path,
    compat_data: &Path,
    home: &Path,
    libraries: &[PathBuf],
) -> (Vec<(String, String)>, Vec<String>) {
    let mut env = vec![
        (
            "STEAM_COMPAT_CLIENT_INSTALL_PATH".into(),
            client_install.to_string_lossy().into_owned(),
        ),
        ("STEAM_COMPAT_APP_ID".into(), app_id_str.to_string()),
        (
            "STEAM_COMPAT_INSTALL_PATH".into(),
            install_path.to_string_lossy().into_owned(),
        ),
        (
            "STEAM_COMPAT_DATA_PATH".into(),
            compat_data.to_string_lossy().into_owned(),
        ),
        (
            "WINEPREFIX".into(),
            compat_data.join("pfx").to_string_lossy().into_owned(),
        ),
    ];
    if let Some(lib_paths) = join_library_paths(libraries) {
        env.push(("STEAM_COMPAT_LIBRARY_PATHS".into(), lib_paths));
    }
    if let Some(mounts) = compat_mounts_for_paths(home, &[install_path, compat_data]) {
        env.push(("STEAM_COMPAT_MOUNTS".into(), mounts));
    }
    let mut env_remove = Vec::new();
    if app_id_str != "0" {
        env.push(("SteamAppId".into(), app_id_str.to_string()));
        env.push(("SteamGameId".into(), app_id_str.to_string()));
    } else {
        // Zero SteamAppId and unset SteamGameId so PeerParty's own Gaming Mode
        // shortcut ID never leaks and Proton's steam_helper skips host Steam IPC.
        env.push(("SteamAppId".into(), "0".into()));
        env_remove.push("SteamGameId".into());
    }
    // Clear SteamOverlayGameId so Gaming Mode's shortcut ID never leaks and
    // hook::ipc::foreign_overlays() does not mistake PeerParty's direct Proton
    // launch for an active Steam GameOverlayUI session.
    env.push(("SteamOverlayGameId".into(), String::new()));
    (env, env_remove)
}
