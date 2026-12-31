//! Shared LAN game-key normalization helpers for wrapper/companion executable names.

/// Separators recognized around build words and companion/server suffixes.
pub const SEPARATORS: [char; 4] = ['_', '-', ' ', '.'];

/// Companion/wrapper suffixes stripped for `game_key()` normalization only (never treated
/// as dedicated servers).
pub const COMPANION_SUFFIX: &[&str] = &[
    "-launcher",
    "_launcher",
    " launcher",
    "-client",
    "_client",
    " client",
    "-bridge",
    "_bridge",
    " bridge",
];

/// Build words after a name (`-Win64-Shipping`, `-Cmd`, `_x64`, `_nullrenderer`), looked
/// past to find a companion or server suffix before them.
pub const BUILD_TAIL: &[&str] = &[
    "win64",
    "win32",
    "x64",
    "x86",
    "shipping",
    "cmd",
    "test",
    "development",
    "debuggame",
    "debug",
    "nullrenderer",
];

/// Peels build words off the end of a lowercase exe stem, returning `(base, kept_tail)`
/// where `-cmd` is dropped from the kept tail.
pub fn split_build_tail(stem: &str) -> (&str, String) {
    let mut base = stem;
    while let Some(cut) = base.rfind(SEPARATORS) {
        let Some(word) = base.get(cut + 1..) else {
            break;
        };
        if !BUILD_TAIL.contains(&word) {
            break;
        }
        let Some(head) = base.get(..cut) else {
            break;
        };
        base = head;
    }
    let mut tail = String::new();
    let Some(mut rest) = stem.get(base.len()..) else {
        return (base, tail);
    };
    while let Some(sep) = rest.chars().next() {
        let Some(after_sep) = rest.get(sep.len_utf8()..) else {
            break;
        };
        let (word, next) = match after_sep.find(SEPARATORS) {
            Some(i) => (
                after_sep.get(..i).unwrap_or(after_sep),
                after_sep.get(i..).unwrap_or(""),
            ),
            None => (after_sep, ""),
        };
        if word != "cmd" {
            tail.push(sep);
            tail.push_str(word);
        }
        rest = next;
    }
    (base, tail)
}

/// Strips a trailing companion suffix (`-launcher`, `_client`, ` bridge`, etc.) after
/// peeling any build tail, returning `None` if the stripped stem is shorter than 3 bytes.
pub fn strip_companion_suffix(stem: &str) -> Option<String> {
    let (base, tail) = split_build_tail(stem);
    for suffix in COMPANION_SUFFIX {
        if let Some(before) = base.strip_suffix(suffix) {
            let client = before.trim_end_matches(SEPARATORS);
            return (client.len() >= 3).then(|| format!("{client}{tail}"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_companion_suffix_normalizes_wrappers() {
        for stem in [
            "foo-launcher",
            "foo_launcher",
            "foo launcher",
            "foo-client",
            "foo_client",
            "foo client",
            "foo-bridge",
            "foo_bridge",
            "foo bridge",
            "foo--launcher",
            "foo__client",
        ] {
            assert_eq!(strip_companion_suffix(stem).as_deref(), Some("foo"));
        }
    }

    #[test]
    fn strip_companion_suffix_preserves_build_tail_and_drops_cmd() {
        assert_eq!(
            strip_companion_suffix("mygame-launcher-win64-shipping").as_deref(),
            Some("mygame-win64-shipping")
        );
        assert_eq!(
            strip_companion_suffix("mygame_client_x64").as_deref(),
            Some("mygame_x64")
        );
        assert_eq!(
            strip_companion_suffix("mygame-bridge-win64-shipping-cmd").as_deref(),
            Some("mygame-win64-shipping")
        );
    }

    #[test]
    fn strip_companion_suffix_leaves_short_or_unseparated_stems() {
        assert_eq!(strip_companion_suffix("ab-launcher"), None);
        assert_eq!(strip_companion_suffix("launcher"), None);
        assert_eq!(strip_companion_suffix("gamelauncher"), None);
        assert_eq!(strip_companion_suffix("ironclient"), None);
        assert_eq!(strip_companion_suffix("netbridge"), None);
    }
}
