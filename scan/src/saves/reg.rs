//! The game's registry keys as data (`registry.json`): a key's values and subkeys.

use super::*;

#[cfg(windows)]
use windows_sys::Win32::System::Registry::*;

/// How deep a key's subkeys are followed, and how many keys at most.
#[cfg(windows)]
const MAX_DEPTH: usize = 16;
#[cfg(windows)]
const MAX_KEYS: usize = 20_000;

#[cfg(windows)]
fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
fn open(path: &str, write: bool) -> Option<HKEY> {
    let mut h: HKEY = std::ptr::null_mut();
    let rc = if write {
        // SAFETY: `path` is converted to NUL-terminated UTF-16 and `h` is a valid out-parameter.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w(path).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        }
    } else {
        // SAFETY: `path` is converted to NUL-terminated UTF-16 and `h` is a valid out-parameter.
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(path).as_ptr(), 0, KEY_READ, &mut h) }
    };
    (rc == 0).then_some(h)
}

pub fn exists(path: &str) -> bool {
    #[cfg(windows)]
    {
        open(path, false)
            .map(|h| {
                // SAFETY: `h` is a live handle returned by `open` above.
                unsafe { RegCloseKey(h) }
            })
            .is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

pub fn delete(path: &str) {
    #[cfg(windows)]
    // SAFETY: `path` is converted to NUL-terminated UTF-16 under `HKEY_CURRENT_USER`.
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, w(path).as_ptr());
        RegDeleteKeyW(HKEY_CURRENT_USER, w(path).as_ptr());
    }
    #[cfg(not(windows))]
    let _ = path;
}

#[cfg(windows)]
fn dump(h: HKEY, depth: usize, count: &mut usize) -> serde_json::Value {
    let mut values = Vec::new();
    let mut keys = serde_json::Map::new();
    *count += 1;
    let mut i = 0;
    loop {
        let mut name = vec![0u16; 16384];
        let mut name_len = name.len() as u32;
        let mut kind = 0u32;
        let mut len = 0u32;
        // SAFETY: `h` is an open registry key and `name` holds `name_len` UTF-16 units.
        let rc = unsafe {
            RegEnumValueW(
                h,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if rc != 0 {
            break;
        }
        let mut data = vec![0u8; len as usize];
        name_len = name.len() as u32;
        // SAFETY: `h` is an open registry key, `name` holds `name_len` UTF-16 units, and `data` holds `len` bytes.
        let rc = unsafe {
            RegEnumValueW(
                h,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr(),
                &mut len,
            )
        };
        if rc == 0 {
            data.truncate(len as usize);
            let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
            values.push(serde_json::json!({"name": String::from_utf16_lossy(&name[..name_len as usize]), "type": kind, "data": hex}));
        }
        i += 1;
    }
    if depth < MAX_DEPTH {
        let mut j = 0;
        loop {
            let mut name = vec![0u16; 256];
            let mut name_len = name.len() as u32;
            // SAFETY: `h` is an open registry key and `name` holds `name_len` UTF-16 units.
            let rc = unsafe {
                RegEnumKeyExW(
                    h,
                    j,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != 0 || *count >= MAX_KEYS {
                break;
            }
            let sub = String::from_utf16_lossy(&name[..name_len as usize]);
            let mut sh: HKEY = std::ptr::null_mut();
            // SAFETY: `h` is open, `w(&sub)` is NUL-terminated UTF-16, and `sh` is a valid out-parameter.
            let open_rc = unsafe { RegOpenKeyExW(h, w(&sub).as_ptr(), 0, KEY_READ, &mut sh) };
            if open_rc == 0 {
                keys.insert(sub, dump(sh, depth + 1, count));
                // SAFETY: `sh` is a live handle opened by `RegOpenKeyExW` above.
                unsafe { RegCloseKey(sh) };
            }
            j += 1;
        }
    }
    serde_json::json!({"values": values, "keys": keys})
}

/// Writes keys `paths` (under HKCU) to `file`, each by its path after `strip`. The
/// keys written.
pub fn export(paths: &[String], strip: &str, file: &Path) -> Result<usize, SaveError> {
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "used only on Windows targets")
    )]
    let mut out = serde_json::Map::new();
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "used only on Windows targets")
    )]
    let mut count = 0;
    #[cfg(windows)]
    for p in paths {
        let Some(h) = open(p, false) else { continue };
        let tree = dump(h, 0, &mut count);
        // SAFETY: `h` is a live handle opened by `open` above.
        unsafe { RegCloseKey(h) };
        let rel = p
            .get(strip.len()..)
            .filter(|_| {
                p.to_ascii_lowercase()
                    .starts_with(&strip.to_ascii_lowercase())
            })
            .unwrap_or("")
            .to_string();
        out.insert(rel, tree);
    }
    #[cfg(not(windows))]
    let _ = (paths, strip);
    if out.is_empty() {
        return Ok(0);
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(out))
        .map_err(|e| SaveError::Io(e.to_string()))?;
    super::atomic_write(file, text.as_bytes()).map_err(|e| io("writing", file, e))?;
    Ok(count)
}

#[cfg(windows)]
fn load(h: HKEY, tree: &serde_json::Value, depth: usize) -> usize {
    let mut n = 1;
    for v in tree["values"].as_array().into_iter().flatten() {
        let (Some(name), Some(kind), Some(hex)) =
            (v["name"].as_str(), v["type"].as_u64(), v["data"].as_str())
        else {
            continue;
        };
        let data: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok())
            .collect();
        // SAFETY: `h` is open, `w(name)` is NUL-terminated UTF-16, and `data` spans `data.len()` bytes.
        unsafe {
            RegSetValueExW(
                h,
                w(name).as_ptr(),
                0,
                kind as u32,
                data.as_ptr(),
                data.len() as u32,
            )
        };
    }
    if depth < MAX_DEPTH {
        for (name, sub) in tree["keys"].as_object().into_iter().flatten() {
            let mut sh: HKEY = std::ptr::null_mut();
            // SAFETY: `h` is open, `w(name)` is NUL-terminated UTF-16, and `sh` is a valid out-parameter.
            let create_rc = unsafe {
                RegCreateKeyExW(
                    h,
                    w(name).as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    std::ptr::null(),
                    &mut sh,
                    std::ptr::null_mut(),
                )
            };
            if create_rc == 0 {
                n += load(sh, sub, depth + 1);
                // SAFETY: `sh` is a live handle created by `RegCreateKeyExW` above.
                unsafe { RegCloseKey(sh) };
            }
        }
    }
    n
}

/// Resolves `(full_registry_path, subtree)` pairs from a `registry.json` object under
/// `under`. When importing a sandbox root dump (`""`) into `HKCU\Software\`, unwraps
/// the root (and any value-less vendor container such as `Software\<Company>`) into
/// individual game keys so `replace` doesn't wipe sibling games and `game_registry_key`
/// validates each key.
fn entries_under<'a>(
    all: &'a serde_json::Value,
    under: &str,
) -> Vec<(String, &'a serde_json::Value)> {
    if under.contains('\0') {
        return Vec::new();
    }
    let valid_seg = |s: &str| !s.is_empty() && !s.contains(['\\', '\0']);
    let mut out = Vec::new();
    let is_software_root = under.eq_ignore_ascii_case("software\\");
    for (rel, tree) in all.as_object().into_iter().flatten() {
        if rel.contains('\0') {
            continue;
        }
        if rel.is_empty() && is_software_root {
            for (vendor, vtree) in tree["keys"].as_object().into_iter().flatten() {
                if !valid_seg(vendor) {
                    continue;
                }
                let has_values = vtree["values"]
                    .as_array()
                    .is_some_and(|vals| !vals.is_empty());
                let subkeys = vtree["keys"].as_object();
                if !has_values
                    && let Some(subs) = subkeys
                    && !subs.is_empty()
                {
                    for (product, ptree) in subs {
                        if valid_seg(product) {
                            out.push((format!("{under}{vendor}\\{product}"), ptree));
                        }
                    }
                } else {
                    out.push((format!("{under}{vendor}"), vtree));
                }
            }
            continue;
        }
        let path = if rel.is_empty() {
            under.trim_end_matches('\\').to_string()
        } else {
            format!("{under}{rel}")
        };
        out.push((path, tree));
    }
    out
}

/// Puts `file`'s keys under `under` (each replaced first when `replace`). The keys
/// written.
pub fn import(file: &Path, under: &str, replace: bool) -> Result<usize, SaveError> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Ok(0);
    };
    let all: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| SaveError::Io(format!("{}: {e}", file.display())))?;
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "used only on Windows targets")
    )]
    let mut n = 0;
    #[cfg(windows)]
    for (path, tree) in entries_under(&all, under) {
        // Only a game's own keys, never Windows' (a backup that names one is wrong).
        if layout::game_registry_key(&path).is_none()
            && !path
                .to_ascii_lowercase()
                .starts_with("software\\peerparty\\saves\\")
        {
            continue;
        }
        if replace {
            delete(&path);
        }
        if let Some(h) = open(&path, true) {
            n += load(h, tree, 0);
            // SAFETY: `h` is a live handle opened by `open` above.
            unsafe { RegCloseKey(h) };
        }
    }
    #[cfg(not(windows))]
    let _ = (all, under, replace);
    Ok(n)
}

/// Lists the valid game registry key paths in `file` under `under`.
pub fn imported_keys(file: &Path, under: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let Ok(all) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    entries_under(&all, under)
        .into_iter()
        .filter_map(|(path, _)| layout::game_registry_key(&path).is_some().then_some(path))
        .collect()
}

/// Steam's folder (`HKCU\Software\Valve\Steam\SteamPath`).
pub fn steam_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let mut buf = vec![0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: Key/value names are NUL-terminated UTF-16 and `buf` holds `len` bytes.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w(r"Software\Valve\Steam").as_ptr(),
                w("SteamPath").as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        (rc == 0).then(|| {
            PathBuf::from(
                String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)])
                    .replace('/', "\\"),
            )
        })
    }
    #[cfg(not(windows))]
    None
}
