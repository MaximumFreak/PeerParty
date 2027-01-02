//! The game's registry keys as data (`registry.json`): a key's values and subkeys.

use super::*;

#[cfg(windows)]
use peerparty_sys::win_reg::{Hive, RegKey, delete_hkcu_tree, reg_string};

/// How deep a key's subkeys are followed, and how many keys at most.
#[cfg(windows)]
const MAX_DEPTH: usize = 16;
#[cfg(windows)]
const MAX_KEYS: usize = 20_000;

/// Returns whether the HKCU registry key at `path` exists.
pub fn exists(path: &str) -> bool {
    #[cfg(windows)]
    {
        RegKey::open_hkcu_read(path).is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Deletes the HKCU registry key tree at `path`.
pub fn delete(path: &str) {
    #[cfg(windows)]
    delete_hkcu_tree(path);
    #[cfg(not(windows))]
    let _ = path;
}

#[cfg(windows)]
fn dump(key: &RegKey, depth: usize, count: &mut usize) -> serde_json::Value {
    let mut values = Vec::new();
    let mut keys = serde_json::Map::new();
    *count += 1;
    for (name, kind, data) in key.enum_values() {
        let hex = peerparty_core::hex(&data);
        values.push(serde_json::json!({"name": name, "type": kind, "data": hex}));
    }
    if depth < MAX_DEPTH {
        for sub in key.enum_subkeys() {
            if *count >= MAX_KEYS {
                break;
            }
            if let Some(sh) = key.open_subkey_read(&sub) {
                keys.insert(sub, dump(&sh, depth + 1, count));
            }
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
        let Some(key) = RegKey::open_hkcu_read(p) else {
            continue;
        };
        let tree = dump(&key, 0, &mut count);
        let rel = p
            .get(..strip.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(strip))
            .and_then(|_| p.get(strip.len()..))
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

#[cfg(any(windows, test))]
fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

#[cfg(windows)]
fn load(key: &RegKey, tree: &serde_json::Value, depth: usize) -> usize {
    let mut n = 1;
    for v in tree["values"].as_array().into_iter().flatten() {
        let (Some(name), Some(kind), Some(hex)) =
            (v["name"].as_str(), v["type"].as_u64(), v["data"].as_str())
        else {
            continue;
        };
        let Some(data) = decode_hex(hex) else {
            continue;
        };
        key.set_value(name, kind as u32, &data);
    }
    if depth < MAX_DEPTH {
        for (name, sub) in tree["keys"].as_object().into_iter().flatten() {
            if let Some(sh) = key.create_subkey(name) {
                n += load(&sh, sub, depth + 1);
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
    import_with_keys(file, under, replace).map(|(n, _)| n)
}

/// Puts `file`'s keys under `under` (each replaced first when `replace`) and returns
/// `(keys_written, valid_game_registry_keys)` from a single read and parse pass.
pub fn import_with_keys(
    file: &Path,
    under: &str,
    replace: bool,
) -> Result<(usize, Vec<String>), SaveError> {
    let Ok(text) = crate::read_to_string_bounded(file, crate::MAX_SCAN_FILE_BYTES) else {
        return Ok((0, Vec::new()));
    };
    let all: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| SaveError::Io(format!("{}: {e}", file.display())))?;
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "used only on Windows targets")
    )]
    let mut n = 0;
    let mut keys = Vec::new();
    for (path, tree) in entries_under(&all, under) {
        let is_game_key = layout::game_registry_key(&path).is_some();
        #[cfg(windows)]
        {
            // Only a game's own keys, never Windows' (a backup that names one is wrong).
            const SAVES_PREFIX: &str = "software\\peerparty\\saves\\";
            let allowed = is_game_key
                || path
                    .get(..SAVES_PREFIX.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(SAVES_PREFIX));
            if !allowed {
                continue;
            }
            if replace {
                delete(&path);
            }
            if let Some(key) = RegKey::create_hkcu(&path) {
                n += load(&key, tree, 0);
            }
        }
        #[cfg(not(windows))]
        let _ = (tree, replace);
        if is_game_key {
            keys.push(path);
        }
    }
    Ok((n, keys))
}

/// Lists the valid game registry key paths in `file` under `under`.
#[cfg(test)]
pub fn imported_keys(file: &Path, under: &str) -> Vec<String> {
    let Ok(text) = crate::read_to_string_bounded(file, crate::MAX_SCAN_FILE_BYTES) else {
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
        reg_string(Hive::User, r"Software\Valve\Steam", "SteamPath")
            .map(|s| PathBuf::from(s.replace('/', "\\")))
    }
    #[cfg(not(windows))]
    None
}

#[cfg(test)]
mod tests {
    use super::decode_hex;

    #[test]
    fn decode_hex_rejects_malformed_or_odd_input() {
        assert_eq!(decode_hex("00ff0a"), Some(vec![0x00, 0xff, 0x0a]));
        assert_eq!(decode_hex(""), Some(vec![]));
        assert_eq!(decode_hex("0"), None);
        assert_eq!(decode_hex("00zz"), None);
        assert_eq!(decode_hex("0g11"), None);
    }
}
