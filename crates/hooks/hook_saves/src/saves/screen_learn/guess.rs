//! On-sight saved resolution guessing (`guess`) helpers for `screen_learn`.

use std::sync::atomic::Ordering;

use super::scan::{as_text, excluded, numbers, occurrences, pair_of};
use super::state::{
    MAX_FILE_BYTES, Rule, STATE, file_id, key_path, learned, not_the_games, remember, text_like,
};
use crate::log;

/// A width and its height are this many lines apart at most, for a guess.
const GUESS_NEAR: usize = 3;
/// Places recognised in one file at most (a windowed and a fullscreen resolution).
const MAX_GUESSES: usize = 2;
/// Files read to recognise a resolution in, per run.
const MAX_GUESS_FILES: usize = 48;
/// Runs a guess may go unconfirmed in before it's dropped.
const GUESS_TRIES: u32 = 3;

/// Pure helper: a width that may be a display mode's.
pub(crate) fn display_w(v: u32) -> bool {
    (640..=7680).contains(&v)
}

/// Pure helper: a height that may be a display mode's.
pub(crate) fn display_h(v: u32) -> bool {
    (480..=4320).contains(&v)
}

/// Pure helper: a size that may be a display mode, 5:4 to 32:9.
pub(crate) fn display_mode(w: u32, h: u32) -> bool {
    display_w(w)
        && display_h(h)
        && u64::from(w) * 100 >= u64::from(h) * 120
        && u64::from(w) * 100 <= u64::from(h) * 360
}

/// Whether `k` (lowercase) has `res` as a word of its own: `res`, `resx`, `res_w`,
/// `x_res`, `defaultres`, `resolution` (not `resource`, `rest`, `result`).
fn res_word(k: &str) -> bool {
    if k.contains("resolution") || k.ends_with("res") {
        return true;
    }
    let b = k.as_bytes();
    let mut from = 0;
    while let Some(off) = k[from..].find("res") {
        let i = from + off;
        let before = i == 0 || !b.get(i - 1).is_some_and(u8::is_ascii_alphabetic);
        let after = b.get(i + 3).is_none_or(|c| {
            matches!(c, b'x' | b'y' | b'w' | b'h' | b'_' | b'.' | b'-' | b' ') || c.is_ascii_digit()
        });
        if before && after {
            return true;
        }
        from = i + 3;
    }
    false
}

/// Whether a key or section name (lowercase) says it's about the screen.
pub(crate) fn screen_word(k: &str) -> bool {
    res_word(k)
        || [
            "screen",
            "display",
            "window",
            "video",
            "fullscreen",
            "backbuffer",
            "viewport",
            "render",
            "gfx",
            "graphic",
            "monitor",
        ]
        .iter()
        .any(|x| k.contains(x))
}

/// The name of the section around line `line` of `t`: the nearest `[name]`, `name {` /
/// `"name": {` or `<name>` above it, lowercase (None: none within 30 lines).
fn section_of(lines: &[&[u8]], line: usize) -> Option<String> {
    for l in lines.get(..line).unwrap_or(lines).iter().rev().take(30) {
        let s = String::from_utf8_lossy(l);
        let s = s.trim();
        let header = (s.starts_with('[') && s.ends_with(']'))
            || s.ends_with('{')
            || (s.starts_with('<')
                && !s.starts_with("</")
                && !s.starts_with("<?")
                && !s.starts_with("<!")
                && s.ends_with('>')
                && !s.ends_with("/>")
                && !s[1..].contains('<'));
        if header {
            let name: String = s
                .chars()
                .take(64)
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            return Some(name.to_ascii_lowercase());
        }
    }
    None
}

/// Pure helper: the places in text `t` that are its saved resolution on sight, with no
/// frames to go by (see the module comment); none when more than `MAX_GUESSES`.
pub(crate) fn guess_rules(t: &[u8]) -> Vec<Rule> {
    let nums = numbers(t);
    let lines: Vec<&[u8]> = t.split(|b| *b == b'\n').collect();
    let mut rules: Vec<Rule> = Vec::new();
    let mut add = |r: Rule| {
        if !rules.contains(&r) {
            rules.push(r);
        }
    };
    for n in &nums {
        let Some(k) = n.key.as_deref() else { continue };
        if excluded(k) {
            continue;
        }
        if let Some((_, _, bv)) = n.joined {
            if display_mode(n.value, bv) && screen_word(k) {
                add(Rule::Joined(k.to_owned()));
            }
            continue;
        }
        if !display_w(n.value) {
            continue;
        }
        for m in &nums {
            let Some(mk) = m.key.as_deref() else { continue };
            if m.joined.is_some()
                || n.line.abs_diff(m.line) > GUESS_NEAR
                || !display_mode(n.value, m.value)
                || !pair_of(k, mk)
            {
                continue;
            }
            if (screen_word(k) && screen_word(mk))
                || section_of(&lines, n.line.min(m.line)).is_some_and(|s| screen_word(&s))
            {
                add(Rule::Pair(k.to_owned(), mk.to_owned()));
            }
        }
    }
    // Every place of every rule must hold a display mode: one holding anything else
    // isn't a resolution as this reads it.
    let ok = rules.iter().all(|r| {
        occurrences(&nums, r)
            .iter()
            .all(|(a, b)| display_mode(a.2, b.2))
    });
    if !ok || rules.len() > MAX_GUESSES {
        Vec::new()
    } else {
        rules
    }
}

/// Pure helper: whether `path` is named like a settings file worth reading to recognise
/// a resolution in.
pub(crate) fn settings_named(path: &str) -> bool {
    if !text_like(path) {
        return false;
    }
    let name = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name.as_str(), ""));
    if [
        "ini",
        "cfg",
        "conf",
        "config",
        "prefs",
        "settings",
        "set",
        "opt",
        "options",
        "properties",
    ]
    .contains(&ext)
    {
        return true;
    }
    if ![
        "json", "xml", "txt", "toml", "yaml", "yml", "lua", "vdf", "",
    ]
    .contains(&ext)
    {
        return false;
    }
    [
        "config",
        "setting",
        "option",
        "pref",
        "video",
        "display",
        "graphic",
        "screen",
        "user",
        "setup",
        "engine",
        "game",
        "profile",
        "system",
        "launcher",
        "default",
        "window",
        "render",
        "gfx",
        "resolution",
        "client",
    ]
    .iter()
    .any(|x| stem.contains(x))
}

/// What's recognised as the saved resolution in the file at `path`, read once a run
/// (`guess`; none: read as it is). Runs where PeerParty's own file calls aren't routed
/// (screen_ini.rs `route`).
pub(crate) fn guessed_for(path: &str) -> Vec<Rule> {
    if !crate::config::screen_on("guess")
        || !settings_named(path)
        || not_the_games(&path.to_lowercase())
    {
        return Vec::new();
    }
    let id = file_id(path);
    {
        let guesses = crate::saves::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses");
        if let Some(r) = guesses.get(&id) {
            return r.clone();
        }
        if guesses.len() >= MAX_GUESS_FILES {
            return Vec::new();
        }
    }
    let dropped = {
        let g = crate::saves::lock_sdk(learned(), "saves.screen_learn.learned");
        g.tried.get(&id).copied().unwrap_or(0) >= GUESS_TRIES && !g.confirmed.contains(&id)
    };
    let rules = if dropped {
        Vec::new()
    } else {
        let bytes = {
            let _busy = crate::saves::Busy::enter();
            std::fs::metadata(path)
                .ok()
                .filter(|m| m.is_file() && m.len() <= MAX_FILE_BYTES)
                .and_then(|_| std::fs::read(path).ok())
        };
        bytes
            .and_then(|b| as_text(&b))
            .map(|(_, t)| guess_rules(&t))
            .unwrap_or_default()
    };
    if !rules.is_empty() {
        STATE.any_guesses.store(true, Ordering::Release);
    }
    {
        let mut guesses = crate::saves::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses");
        guesses.insert(id.clone(), rules.clone());
        if guesses.len() >= MAX_GUESS_FILES {
            STATE.guess_full.store(true, Ordering::Release);
        }
    }
    if !rules.is_empty() {
        {
            let _busy = crate::saves::Busy::enter();
            remember(&format!("tried\t{id}"));
        }
        let what: Vec<String> = rules.iter().map(Rule::describe).collect();
        log!(
            "screen: {path} looks like it holds the game's saved resolution ({}): a split-screen copy reads it as its pane's from the start (recognised on sight; PEERPARTY_SCREEN_OFF=guess turns this off)",
            what.join(", ")
        );
    }
    rules
}

/// The game's frames came at its pane's size: the files whose saved resolution was
/// recognised this run are kept as right (once a run, off the game's thread).
pub(super) fn confirm_guesses() {
    let ids: Vec<String> = crate::saves::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses")
        .iter()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, _)| i.clone())
        .collect();
    if ids.is_empty() || STATE.confirmed.swap(true, Ordering::Relaxed) {
        return;
    }
    if let Err(err) = std::thread::Builder::new().name("peerparty-screen-confirm".into()).spawn(move || {
        crate::saves::BUSY.with(|b| b.set(true));
        let l = learned();
        for id in ids {
            let new = crate::saves::lock_sdk(l, "saves.screen_learn.learned").confirmed.insert(id.clone());
            if new {
                remember(&format!("confirmed\t{id}"));
            }
        }
        log!("screen: the game draws at its pane's size: the saved resolution recognised on sight was right");
    }) {
        log!("screen: failed to spawn peerparty-screen-confirm thread: {err}");
    }
}

/// Pure helper: which side a registry value (lowercase) recognised on sight as a saved
/// resolution is (true: the width), or None.
pub(crate) fn guess_reg_side(n: &str) -> Option<bool> {
    if n.starts_with("screenmanager") || excluded(n) || !screen_word(n) {
        return None;
    }
    if n.contains("width") {
        return Some(true);
    }
    if n.contains("height") {
        return Some(false);
    }
    let t = n.trim_end_matches(['_', '.', ' ']);
    let axis = t.chars().last()?;
    let rest = &t[..t.len() - axis.len_utf8()];
    if !(res_word(rest) || rest.contains("size")) {
        return None;
    }
    match axis {
        'x' | 'w' => Some(true),
        'y' | 'h' => Some(false),
        _ => None,
    }
}

/// Whether registry key `key` (and `sub`) is a program's own under the user's or the
/// machine's `Software`, not Windows' or a driver's.
pub(super) fn games_own_key(key: isize, sub: Option<&str>) -> bool {
    let mut p = key_path(key).unwrap_or_default().to_ascii_lowercase();
    if let Some(s) = sub.filter(|s| !s.is_empty()) {
        p.push('\\');
        p.push_str(&s.to_ascii_lowercase());
    }
    p.starts_with("\\registry\\")
        && p.contains("\\software\\")
        && ![
            "\\microsoft\\",
            "\\classes\\",
            "\\policies\\",
            "\\nvidia",
            "\\amd",
            "\\intel",
            "\\wow6432node\\microsoft",
        ]
        .iter()
        .any(|x| p.contains(x))
}
