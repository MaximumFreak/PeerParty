//! Lutris YAML manifest and Wine/Proton runner resolution.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::common::{
    ResolvedRunner, compat_mounts_for_paths, expand_tilde, find_linux_runtime,
    find_proton_in_roots, is_single_normal_component, join_library_paths, normalize_tool_name,
    path_matches_exe, prefix_slug, proton_compat_root, tool_score,
};

#[derive(Default)]
struct LutrisYaml {
    exe: Option<String>,
    prefix: Option<String>,
    working_dir: Option<String>,
    arch: Option<String>,
    wine_version: Option<String>,
    custom_wine_path: Option<String>,
    esync: Option<bool>,
    fsync: Option<bool>,
    overrides: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
}

impl LutrisYaml {
    fn merge_from(&mut self, other: Self) {
        if other.exe.is_some() {
            self.exe = other.exe;
        }
        if other.prefix.is_some() {
            self.prefix = other.prefix;
        }
        if other.working_dir.is_some() {
            self.working_dir = other.working_dir;
        }
        if other.arch.is_some() {
            self.arch = other.arch;
        }
        if other.wine_version.is_some() {
            self.wine_version = other.wine_version;
        }
        if other.custom_wine_path.is_some() {
            self.custom_wine_path = other.custom_wine_path;
        }
        if other.esync.is_some() {
            self.esync = other.esync;
        }
        if other.fsync.is_some() {
            self.fsync = other.fsync;
        }
        self.overrides.extend(other.overrides);
        self.env.extend(other.env);
    }
}

fn strip_yaml_inline_comment(raw: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_ws = true;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_ws => return &raw[..idx],
            _ => {}
        }
        prev_ws = ch.is_ascii_whitespace();
    }
    raw
}

fn strip_yaml_scalar(raw: &str) -> &str {
    let v = strip_yaml_inline_comment(raw).trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

fn parse_yaml_bool(raw: &str) -> Option<bool> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("yes")
        || s == "1"
        || s.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("no")
        || s == "0"
        || s.eq_ignore_ascii_case("off")
    {
        Some(false)
    } else {
        None
    }
}

fn parse_lutris_yaml(text: &str) -> LutrisYaml {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        Game,
        Wine,
        System,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SubMap {
        None,
        WineOverrides,
        SystemEnv,
    }

    let mut out = LutrisYaml::default();
    let mut section = Section::None;
    let mut submap = SubMap::None;
    let mut submap_indent: usize = 0;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        if indent == 0 {
            submap = SubMap::None;
            section = match strip_yaml_inline_comment(trimmed).trim() {
                "game:" => Section::Game,
                "wine:" => Section::Wine,
                "system:" => Section::System,
                _ => Section::None,
            };
            continue;
        }

        if submap != SubMap::None && indent <= submap_indent {
            submap = SubMap::None;
        }

        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = strip_yaml_scalar(raw_key);
        let val = strip_yaml_scalar(raw_val);

        if submap != SubMap::None {
            if !key.is_empty() {
                match submap {
                    SubMap::WineOverrides => {
                        out.overrides.insert(key.to_string(), val.to_string());
                    }
                    SubMap::SystemEnv => {
                        out.env.insert(key.to_string(), val.to_string());
                    }
                    SubMap::None => {}
                }
            }
            continue;
        }

        match section {
            Section::Game => match key {
                "exe" if !val.is_empty() => out.exe = Some(val.to_string()),
                "prefix" if !val.is_empty() => out.prefix = Some(val.to_string()),
                "working_dir" if !val.is_empty() => out.working_dir = Some(val.to_string()),
                "arch" if !val.is_empty() => out.arch = Some(val.to_string()),
                _ => {}
            },
            Section::Wine => match key {
                "version" if !val.is_empty() => out.wine_version = Some(val.to_string()),
                "custom_wine_path" if !val.is_empty() => {
                    out.custom_wine_path = Some(val.to_string());
                }
                "esync" => out.esync = parse_yaml_bool(val),
                "fsync" => out.fsync = parse_yaml_bool(val),
                "overrides" if val.is_empty() => {
                    submap = SubMap::WineOverrides;
                    submap_indent = indent;
                }
                _ => {}
            },
            Section::System => {
                if key == "env" && val.is_empty() {
                    submap = SubMap::SystemEnv;
                    submap_indent = indent;
                }
            }
            Section::None => {}
        }
    }
    out
}

fn parse_lutris_conf_runner_dir(conf: &str, home: &Path) -> Option<PathBuf> {
    let mut in_lutris = false;
    for line in conf.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_lutris = trimmed.eq_ignore_ascii_case("[lutris]");
            continue;
        }
        if in_lutris
            && let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("runner_dir")
        {
            let val = strip_yaml_scalar(v);
            if !val.is_empty() {
                return Some(expand_tilde(&val.replace('\\', "/"), home));
            }
        }
    }
    None
}

fn lutris_dirs(
    home: &Path,
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut config_dirs = Vec::new();
    let mut push_cfg = |dir: PathBuf| {
        if !config_dirs.contains(&dir) {
            config_dirs.push(dir);
        }
    };
    if let Some(d) = xdg_data_home {
        push_cfg(d.join("lutris"));
    }
    if let Some(c) = xdg_config_home {
        push_cfg(c.join("lutris"));
    }
    push_cfg(home.join(".local/share/lutris"));
    push_cfg(home.join(".config/lutris"));
    push_cfg(home.join(".var/app/net.lutris.Lutris/data/lutris"));
    push_cfg(home.join(".var/app/net.lutris.Lutris/config/lutris"));

    let mut runner_dirs = Vec::new();
    let mut push_runner = |dir: PathBuf| {
        if !runner_dirs.contains(&dir) {
            runner_dirs.push(dir);
        }
    };
    for cfg_dir in &config_dirs {
        if let Ok(conf) = fs::read_to_string(cfg_dir.join("lutris.conf"))
            && let Some(rd) = parse_lutris_conf_runner_dir(&conf, home)
        {
            push_runner(rd);
        }
    }
    if let Some(d) = xdg_data_home {
        push_runner(d.join("lutris/runners"));
    }
    push_runner(home.join(".local/share/lutris/runners"));
    push_runner(home.join(".var/app/net.lutris.Lutris/data/lutris/runners"));

    (config_dirs, runner_dirs)
}

fn expand_lutris_path(raw: &str, home: &Path) -> PathBuf {
    expand_tilde(&raw.replace('\\', "/"), home)
}

fn is_proton_binary(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "proton")
}

fn contains_proton_ascii(bytes: &[u8]) -> bool {
    bytes.windows(6).any(|w| w.eq_ignore_ascii_case(b"proton"))
}

pub(super) fn find_lutris_wine_in_dir(
    wine_dir: &Path,
    version: &str,
) -> Option<(PathBuf, bool, String)> {
    if !is_single_normal_component(version) {
        return None;
    }
    let probe = |cand_ver: &str| {
        let base = wine_dir.join(cand_ver);
        let proton = base.join("proton");
        if proton.is_file() {
            return Some((proton, true, format!("Lutris ({cand_ver})")));
        }
        let wine = base.join("bin/wine");
        if wine.is_file() {
            return Some((wine, false, format!("Lutris Wine ({cand_ver})")));
        }
        let proton_wine = base.join("files/bin/wine");
        if proton_wine.is_file() {
            return Some((proton_wine, false, format!("Lutris Wine ({cand_ver})")));
        }
        None
    };
    if let Some(found) = probe(version) {
        return Some(found);
    }
    if !version.ends_with("-x86_64") {
        let alt = format!("{version}-x86_64");
        return probe(&alt);
    }
    None
}

fn resolve_lutris_wine_runner(
    cfg: &LutrisYaml,
    home: &Path,
    runner_dirs: &[PathBuf],
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
) -> Option<(PathBuf, bool, String)> {
    let version = cfg
        .wine_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ge-proton");

    if version.eq_ignore_ascii_case("custom") {
        let custom = cfg
            .custom_wine_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| expand_lutris_path(p, home))?;
        return custom.is_file().then(|| {
            (
                custom.clone(),
                is_proton_binary(&custom),
                "Lutris Wine (custom)".into(),
            )
        });
    }

    if version.eq_ignore_ascii_case("system") {
        for cand in ["/usr/bin/wine", "/usr/local/bin/wine"] {
            let p = PathBuf::from(cand);
            if p.is_file() {
                return Some((p, false, "Lutris Wine (system)".into()));
            }
        }
        return None;
    }

    for rd in runner_dirs {
        let wine_dir = rd.join("wine");
        if let Some(found) = find_lutris_wine_in_dir(&wine_dir, version) {
            return Some(found);
        }
    }

    let wants_proton =
        version.eq_ignore_ascii_case("ge-proton") || contains_proton_ascii(version.as_bytes());
    if wants_proton {
        // Scan Lutris wine runner dirs for GE-Proton / Proton builds when `ge-proton`
        // alias is used (Lutris's default).
        let mut best: Option<(i32, String, PathBuf, bool, String)> = None;
        let pref_norm = normalize_tool_name(version);
        for rd in runner_dirs {
            let Ok(entries) = fs::read_dir(rd.join("wine")) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let raw_name = entry.file_name();
                let name_lossy = raw_name.to_string_lossy();
                if !contains_proton_ascii(name_lossy.as_bytes()) {
                    continue;
                }
                let score = tool_score(&name_lossy, Some(&pref_norm), true);
                let (bin, is_proton) = if path.join("proton").is_file() {
                    (path.join("proton"), true)
                } else if path.join("files/bin/wine").is_file() {
                    (path.join("files/bin/wine"), false)
                } else if path.join("bin/wine").is_file() {
                    (path.join("bin/wine"), false)
                } else {
                    continue;
                };
                if best.as_ref().is_none_or(|(b_score, b_name, _, _, _)| {
                    score > *b_score || (score == *b_score && name_lossy.as_ref() > b_name.as_str())
                }) {
                    let owned = name_lossy.into_owned();
                    let label = format!("Lutris ({owned})");
                    best = Some((score, owned, bin, is_proton, label));
                }
            }
        }
        if let Some((_, _, bin, is_proton, label)) = best {
            return Some((bin, is_proton, label));
        }

        if let Some((proton, proton_name)) =
            find_proton_in_roots(steam_roots, libraries, Some(version))
        {
            return Some((proton, true, format!("Lutris ({proton_name})")));
        }
    }

    None
}

fn lutris_companion_config_dir(
    dir: &Path,
    home: &Path,
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(d) = xdg_data_home
        && dir == d.join("lutris")
    {
        return Some(
            xdg_config_home
                .map(|c| c.join("lutris"))
                .unwrap_or_else(|| home.join(".config/lutris")),
        );
    }
    if dir == home.join(".local/share/lutris") {
        return Some(home.join(".config/lutris"));
    }
    if dir == home.join(".var/app/net.lutris.Lutris/data/lutris") {
        return Some(home.join(".var/app/net.lutris.Lutris/config/lutris"));
    }
    None
}

fn is_reserved_lutris_env_key(key: &str) -> bool {
    matches!(
        key,
        "WINEPREFIX"
            | "STEAM_COMPAT_DATA_PATH"
            | "STEAM_COMPAT_CLIENT_INSTALL_PATH"
            | "STEAM_COMPAT_APP_ID"
            | "STEAM_COMPAT_INSTALL_PATH"
            | "STEAM_COMPAT_LIBRARY_PATHS"
            | "STEAM_COMPAT_MOUNTS"
            | "SteamAppId"
            | "SteamGameId"
            | "SteamOverlayGameId"
            | "WINEDLLOVERRIDES"
    )
}

pub(super) fn resolve_lutris(
    exe: &Path,
    home: &Path,
    data_dir: &Path,
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<ResolvedRunner> {
    let (config_dirs, runner_dirs) = lutris_dirs(home, xdg_config_home, xdg_data_home);
    for cfg_dir in &config_dirs {
        let games_dir = cfg_dir.join("games");
        let Ok(rd) = fs::read_dir(&games_dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "yml"))
            .collect();
        files.sort();

        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let game_cfg = parse_lutris_yaml(&text);
            let Some(raw_exe) = game_cfg.exe.as_deref() else {
                continue;
            };
            let mut candidate_exe = expand_lutris_path(raw_exe, home);
            if candidate_exe.is_relative()
                && let Some(wd) = game_cfg.working_dir.as_deref()
            {
                candidate_exe = expand_lutris_path(wd, home).join(candidate_exe);
            }
            if !path_matches_exe(exe, &candidate_exe) {
                continue;
            }

            // Cascade: companion config dir (when games live in a data dir) -> cfg_dir
            // for system.yml and runners/wine.yml -> games/<id>.yml.
            let mut merged = LutrisYaml::default();
            let companion =
                lutris_companion_config_dir(cfg_dir, home, xdg_config_home, xdg_data_home)
                    .filter(|c| c != cfg_dir);
            if let Some(comp) = &companion
                && let Ok(sys_text) = fs::read_to_string(comp.join("system.yml"))
            {
                merged.merge_from(parse_lutris_yaml(&sys_text));
            }
            if let Ok(sys_text) = fs::read_to_string(cfg_dir.join("system.yml")) {
                merged.merge_from(parse_lutris_yaml(&sys_text));
            }
            if let Some(comp) = &companion
                && let Ok(wine_text) = fs::read_to_string(comp.join("runners/wine.yml"))
            {
                merged.merge_from(parse_lutris_yaml(&wine_text));
            }
            if let Ok(wine_text) = fs::read_to_string(cfg_dir.join("runners/wine.yml")) {
                merged.merge_from(parse_lutris_yaml(&wine_text));
            }
            merged.merge_from(game_cfg);

            let Some((bin, is_proton, label)) =
                resolve_lutris_wine_runner(&merged, home, &runner_dirs, steam_roots, libraries)
            else {
                continue;
            };

            let prefix = merged
                .prefix
                .as_deref()
                .map(|p| expand_lutris_path(p, home));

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

            let mut env = Vec::new();
            let mut env_remove = Vec::new();
            let compat_data = if is_proton {
                let client_install = steam_roots
                    .first()
                    .cloned()
                    .unwrap_or_else(|| home.join(".local/share/Steam"));
                let install_path = exe.parent().unwrap_or(exe).to_path_buf();
                let compat = prefix
                    .as_deref()
                    .map(proton_compat_root)
                    .unwrap_or_else(|| data_dir.join("prefixes").join(prefix_slug(exe)));
                let _ = fs::create_dir_all(&compat);
                env.push((
                    "STEAM_COMPAT_CLIENT_INSTALL_PATH".into(),
                    client_install.to_string_lossy().into_owned(),
                ));
                env.push(("STEAM_COMPAT_APP_ID".into(), "0".into()));
                env.push((
                    "STEAM_COMPAT_INSTALL_PATH".into(),
                    install_path.to_string_lossy().into_owned(),
                ));
                if let Some(lib_paths) = join_library_paths(libraries) {
                    env.push(("STEAM_COMPAT_LIBRARY_PATHS".into(), lib_paths));
                }
                env.push((
                    "STEAM_COMPAT_DATA_PATH".into(),
                    compat.to_string_lossy().into_owned(),
                ));
                env.push((
                    "WINEPREFIX".into(),
                    compat.join("pfx").to_string_lossy().into_owned(),
                ));
                if let Some(mounts) =
                    compat_mounts_for_paths(home, &[install_path.as_path(), compat.as_path()])
                {
                    env.push(("STEAM_COMPAT_MOUNTS".into(), mounts));
                }
                env.push(("SteamAppId".into(), "0".into()));
                env_remove.push("SteamGameId".into());
                env.push(("SteamOverlayGameId".into(), String::new()));
                Some(compat)
            } else {
                if let Some(p) = &prefix {
                    env.push(("WINEPREFIX".into(), p.to_string_lossy().into_owned()));
                }
                prefix
            };

            if let Some(arch) = merged.arch.as_deref()
                && (arch == "win32" || arch == "win64")
            {
                env.push(("WINEARCH".into(), arch.to_string()));
            }
            if let Some(esync) = merged.esync {
                env.push(("WINEESYNC".into(), if esync { "1" } else { "0" }.into()));
            }
            if let Some(fsync) = merged.fsync {
                env.push(("WINEFSYNC".into(), if fsync { "1" } else { "0" }.into()));
            }

            let mut dll_overrides: Vec<String> = Vec::new();
            if let Some(sys_ovr) = merged.env.get("WINEDLLOVERRIDES")
                && !sys_ovr.trim().is_empty()
            {
                dll_overrides.push(sys_ovr.trim().to_string());
            }
            for (dll, mode) in &merged.overrides {
                if !dll.is_empty() {
                    dll_overrides.push(format!("{dll}={mode}"));
                }
            }
            if !dll_overrides.is_empty() {
                env.push(("WINEDLLOVERRIDES".into(), dll_overrides.join(";")));
            }
            for (k, v) in merged.env {
                if !k.is_empty() && !is_reserved_lutris_env_key(&k) {
                    env.push((k, v));
                }
            }

            return Some(ResolvedRunner {
                prefix_args,
                env,
                env_remove,
                compat_data,
                label,
            });
        }
    }
    None
}
