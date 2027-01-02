//! SteamOS / Steam Deck environment detection shared across launcher crates.

#[cfg(unix)]
use std::fs;

/// Returns `true` if `haystack` contains the ASCII byte sequence `needle`, ignoring ASCII case.
pub fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Parses `/etc/os-release` content to detect SteamOS / handheld gaming OSes (SteamOS,
/// ChimeraOS, Bazzite-Deck, etc.).
pub fn is_steamos_os_release(content: &str) -> bool {
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'').trim();
        if key == "ID"
            && (val.eq_ignore_ascii_case("steamos") || val.eq_ignore_ascii_case("chimeraos"))
        {
            return true;
        }
        if key == "VARIANT_ID"
            && (val.eq_ignore_ascii_case("steamdeck")
                || contains_ascii_ci(val, b"deck")
                || contains_ascii_ci(val, b"handheld"))
        {
            return true;
        }
        if key == "ID_LIKE"
            && val
                .split_whitespace()
                .any(|tok| tok.eq_ignore_ascii_case("steamos"))
        {
            return true;
        }
    }
    false
}

/// Pure detector combining `/etc/os-release`, `SteamDeck=1`, and DMI product name.
pub fn is_steamos_env(
    os_release: Option<&str>,
    steam_deck_env: Option<&str>,
    dmi_product: Option<&str>,
) -> bool {
    if os_release.is_some_and(is_steamos_os_release) {
        return true;
    }
    if steam_deck_env.is_some_and(|v| v.trim() == "1") {
        return true;
    }
    if let Some(prod) = dmi_product {
        let trimmed = prod.trim();
        if trimmed.eq_ignore_ascii_case("jupiter")
            || trimmed.eq_ignore_ascii_case("galileo")
            || contains_ascii_ci(trimmed, b"steam deck")
        {
            return true;
        }
    }
    false
}

/// Whether pressing `A` on a focused text input should invoke Steam's native On-Screen Keyboard (OSK).
pub fn should_open_steam_keyboard(
    pad_mode: bool,
    in_gamescope: bool,
    on_steamos: bool,
    wants_kb: bool,
) -> bool {
    wants_kb && pad_mode && (in_gamescope || on_steamos)
}

/// Invokes Steam's native on-screen keyboard (`steam://open/keyboard`) on a short-lived
/// worker thread so the UI never blocks and the child process is always reaped (no zombies).
/// Only falls back to `xdg-open` inside Gamescope so desktop sessions never cold-launch Steam.
#[cfg_attr(
    not(target_os = "linux"),
    expect(unused_variables, reason = "used only on Linux targets")
)]
pub fn open_steam_keyboard(in_gamescope: bool) {
    #[cfg(target_os = "linux")]
    let _ = std::thread::Builder::new()
        .name("peerparty-osk".into())
        .spawn(move || {
            use std::process::{Command, Stdio};
            let ok = Command::new("steam")
                .args(["-ifrunning", "steam://open/keyboard"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok && in_gamescope {
                let _ = Command::new("xdg-open")
                    .arg("steam://open/keyboard")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        });
}

/// True when running on SteamOS / Steam Deck.
pub fn is_steamos() -> bool {
    #[cfg(unix)]
    {
        static IS_STEAMOS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *IS_STEAMOS.get_or_init(|| {
            let os_release = fs::read_to_string("/etc/os-release").ok();
            let steam_deck = std::env::var("SteamDeck").ok();
            let dmi = fs::read_to_string("/sys/devices/virtual/dmi/id/product_name").ok();
            is_steamos_env(os_release.as_deref(), steam_deck.as_deref(), dmi.as_deref())
        })
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steamos_detection_matches_case_insensitively() {
        assert!(is_steamos_os_release("VARIANT_ID=\"SteamDeck\"\n"));
        assert!(is_steamos_os_release("VARIANT_ID=MyHandHeld\n"));
        assert!(!is_steamos_os_release("ID=ubuntu\nVARIANT_ID=desktop\n"));
        assert!(is_steamos_env(None, None, Some(" Jupiter \n")));
        assert!(is_steamos_env(None, None, Some("GALILEO")));
        assert!(is_steamos_env(None, None, Some("Valve Steam Deck OLED")));
        assert!(!is_steamos_env(None, None, Some("ThinkPad")));
        assert!(contains_ascii_ci("abc", b""));
        assert!(!contains_ascii_ci("ab", b"abc"));
    }
}
