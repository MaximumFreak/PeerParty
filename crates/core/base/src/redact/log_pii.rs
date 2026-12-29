//! Environment-derived PII matching and log-line redaction.

use std::borrow::Cow;
use std::sync::OnceLock;

use super::patterns::{
    is_non_personal_user_dir, is_path_token_start, rewrite_matches, scrub_bearer_tokens,
    scrub_emails, scrub_github_tokens, scrub_ipc_tokens, scrub_room_codes, scrub_sids,
    scrub_user_paths,
};

/// Personal details gathered once from the process environment (safe under the Windows
/// loader lock: reads only the process environment block).
pub(super) struct LogPii {
    /// Exact home/profile roots to replace (longest first): `(needle, replacement)`.
    home_prefixes: Vec<(String, String)>,
    /// Machine hostname / computer name to replace on word boundaries (longest first).
    hostnames: Vec<String>,
    /// OS login / profile folder names to replace on word boundaries (longest first).
    usernames: Vec<String>,
}

pub(super) fn log_pii() -> &'static LogPii {
    static PII: OnceLock<LogPii> = OnceLock::new();
    PII.get_or_init(LogPii::from_env)
}

impl LogPii {
    fn from_env() -> Self {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let userprofile = var("USERPROFILE");
        let home = var("HOME");
        let path_envs: Vec<String> = [
            "LOCALAPPDATA",
            "APPDATA",
            "TEMP",
            "TMP",
            "OneDrive",
            "OneDriveConsumer",
            "OneDriveCommercial",
        ]
        .into_iter()
        .filter_map(var)
        .collect();
        let users: Vec<String> = ["USERNAME", "USER", "LOGNAME"]
            .into_iter()
            .filter_map(var)
            .collect();
        #[cfg_attr(not(unix), expect(unused_mut, reason = "used only on Unix targets"))]
        let mut hosts: Vec<String> = ["COMPUTERNAME", "HOSTNAME"]
            .into_iter()
            .filter_map(var)
            .collect();
        #[cfg(unix)]
        if hosts.is_empty()
            && let Ok(h) = std::fs::read_to_string("/etc/hostname")
        {
            let h = h.trim();
            if !h.is_empty() {
                hosts.push(h.to_string());
            }
        }
        Self::build(
            userprofile.as_deref(),
            home.as_deref(),
            &path_envs,
            &users,
            &hosts,
        )
    }

    pub(super) fn build(
        userprofile: Option<&str>,
        home: Option<&str>,
        path_envs: &[String],
        raw_users: &[String],
        raw_hosts: &[String],
    ) -> Self {
        let mut home_prefixes: Vec<(String, String)> = Vec::new();
        let mut candidate_users: Vec<String> = raw_users.to_vec();

        for root in [userprofile, home].into_iter().flatten() {
            let trimmed = root.trim().trim_end_matches(['\\', '/']);
            if trimmed.is_empty() || is_bare_root(trimmed) {
                continue;
            }
            if let Some((prefix, repl, seg)) = extract_user_dir_prefix(trimmed) {
                add_path_variants(&mut home_prefixes, &prefix, &repl);
                candidate_users.push(seg);
            } else {
                add_path_variants(&mut home_prefixes, trimmed, "<home>");
            }
        }

        for p in path_envs {
            if let Some((prefix, repl, seg)) = extract_user_dir_prefix(p.trim()) {
                add_path_variants(&mut home_prefixes, &prefix, &repl);
                candidate_users.push(seg);
            }
        }

        home_prefixes.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        home_prefixes.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));

        let mut hostnames: Vec<String> = Vec::new();
        for h in raw_hosts {
            let h = h.trim();
            if h.len() >= 3 && !is_generic_hostname(h) {
                hostnames.push(h.to_string());
            }
            if let Some((short, _)) = h.split_once('.')
                && short.len() >= 3
                && !is_generic_hostname(short)
            {
                hostnames.push(short.to_string());
            }
        }
        hostnames.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        hostnames.dedup_by(|a, b| a.eq_ignore_ascii_case(b));

        let mut usernames: Vec<String> = candidate_users
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| u.len() >= 3 && !is_generic_username(u) && !is_non_personal_user_dir(u))
            .collect();
        usernames.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        usernames.dedup_by(|a, b| a.eq_ignore_ascii_case(b));

        Self {
            home_prefixes,
            hostnames,
            usernames,
        }
    }
}

fn is_bare_root(p: &str) -> bool {
    let b = p.as_bytes();
    b.is_empty() || p == "/" || p == "\\" || matches!(b, [c, b':'] if c.is_ascii_alphabetic())
}

fn add_path_variants(out: &mut Vec<(String, String)>, path: &str, repl: &str) {
    let path = path.trim_end_matches(['\\', '/']);
    let repl = repl.trim_end_matches(['\\', '/']);
    if path.is_empty() || is_bare_root(path) {
        return;
    }
    out.push((path.to_string(), repl.to_string()));
    if path.contains('\\') {
        out.push((path.replace('\\', "/"), repl.replace('\\', "/")));
        out.push((path.replace('\\', "\\\\"), repl.replace('\\', "\\\\")));
    }
    // Unix paths also appear through Wine/Proton as `Z:\...`, `Z:/...`, and JSON-escaped `Z:\\...`.
    if path.starts_with('/') {
        let repl_bs = if repl.starts_with('/') {
            format!("Z:{}", repl.replace('/', "\\"))
        } else {
            repl.to_string()
        };
        let repl_fs = if repl.starts_with('/') {
            format!("Z:{repl}")
        } else {
            repl.to_string()
        };
        let repl_esc = if repl.starts_with('/') {
            format!("Z:{}", repl.replace('/', "\\\\"))
        } else {
            repl.to_string()
        };
        out.push((format!("Z:{}", path.replace('/', "\\")), repl_bs));
        out.push((format!("Z:{path}"), repl_fs));
        out.push((format!("Z:{}", path.replace('/', "\\\\")), repl_esc));
    }
}

/// If `path` contains a user-home segment (`\Users\<name>`, `/home/<name>`,
/// `\Documents and Settings\<name>`, `/Users/<name>`), returns `(prefix, redacted_prefix, name)`.
fn extract_user_dir_prefix(path: &str) -> Option<(String, String, String)> {
    const MARKERS: [&str; 6] = [
        "\\users\\",
        "/users/",
        "\\documents and settings\\",
        "/documents and settings/",
        "/home/",
        "\\home\\",
    ];
    let lower = path.to_ascii_lowercase();
    for m in MARKERS {
        let Some(pos) = lower.find(m) else { continue };
        let seg_start = pos + m.len();
        let Some(rest) = path.get(seg_start..) else {
            continue;
        };
        let seg_len = rest.find(['\\', '/']).unwrap_or(rest.len());
        let Some(seg) = rest.get(..seg_len) else {
            continue;
        };
        if seg.is_empty() || seg == "<user>" || is_non_personal_user_dir(seg) {
            continue;
        }
        let Some(prefix) = path.get(..seg_start + seg_len) else {
            continue;
        };
        let Some(lead) = path.get(..seg_start) else {
            continue;
        };
        let repl = format!("{lead}<user>");
        return Some((prefix.to_string(), repl, seg.to_string()));
    }
    None
}

pub(super) fn is_generic_username(u: &str) -> bool {
    const NAMES: &[&str] = &[
        "user",
        "users",
        "admin",
        "administrator",
        "root",
        "guest",
        "public",
        "default",
        "system",
        "local",
        "home",
        "temp",
        "tmp",
        "test",
        "runner",
        "runneradmin",
        "steamuser",
        "deck",
        "player",
        "host",
        "client",
        "game",
        "server",
        "steam",
        "peer",
        "lan",
        "log",
        "logs",
        "window",
        "screen",
        "save",
        "saves",
        "input",
        "video",
        "audio",
        "voice",
        "main",
        "init",
        "none",
        "null",
        "true",
        "false",
        "auto",
        "open",
        "close",
        "start",
        "stop",
        "error",
        "warn",
        "info",
        "debug",
        "hook",
        "shell",
        "pipe",
        "port",
        "addr",
        "name",
        "file",
        "path",
        "dir",
        "data",
        "app",
        "bin",
        "lib",
        "dll",
        "exe",
        "win",
        "linux",
        "wine",
        "proton",
        "vulkan",
        "dxgi",
        "d3d",
        "gpu",
        "cpu",
        "fps",
        "pad",
        "mouse",
        "key",
        "keys",
        "mode",
        "slot",
        "copy",
        "pane",
        "session",
        "lobby",
        "room",
        "chat",
        "mesh",
        "inet",
        "stun",
        "dht",
        "udp",
        "tcp",
        "http",
        "https",
        "dns",
        "tls",
        "ssl",
        "ipc",
        "shm",
        "vfs",
        "ini",
        "reg",
        "xuid",
        "eos",
        "ugs",
        "gfwl",
        "xbox",
        "playfab",
        "photon",
        "galaxy",
        "discord",
        "vivox",
        "fusion",
        "unity",
        "unreal",
        "email",
        "sid",
    ];
    NAMES.iter().any(|k| u.eq_ignore_ascii_case(k))
}

fn is_generic_hostname(h: &str) -> bool {
    const NAMES: &[&str] = &[
        "localhost",
        "local",
        "host",
        "pc",
        "linux",
        "ubuntu",
        "windows",
        "steamdeck",
        "archlinux",
        "fedora",
        "debian",
        "runner",
        "github",
    ];
    NAMES.iter().any(|k| h.eq_ignore_ascii_case(k))
}

pub(super) fn redact_log_line_with<'a>(s: &'a str, pii: &LogPii) -> Cow<'a, str> {
    let mut cur: Cow<'a, str> = Cow::Borrowed(s);
    for (needle, repl) in &pii.home_prefixes {
        if let Some(next) = replace_path_prefix(&cur, needle, repl) {
            cur = Cow::Owned(next);
        }
    }
    if let Some(next) = scrub_user_paths(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_emails(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_sids(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_room_codes(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_github_tokens(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_bearer_tokens(&cur) {
        cur = Cow::Owned(next);
    }
    if let Some(next) = scrub_ipc_tokens(&cur) {
        cur = Cow::Owned(next);
    }
    for host in &pii.hostnames {
        if let Some(next) = replace_word_ci(&cur, host, "<host>") {
            cur = Cow::Owned(next);
        }
    }
    for user in &pii.usernames {
        if let Some(next) = replace_word_ci(&cur, user, "<user>") {
            cur = Cow::Owned(next);
        }
    }
    cur
}

/// Case-insensitive prefix match at `s[i..]` returning the byte length matched in `s`.
/// Uses a fast byte loop for ASCII needles and char-by-char folding for non-ASCII needles
/// so multi-byte UTF-8 usernames never split a character boundary.
fn match_ci_at(s: &str, i: usize, needle: &str) -> Option<usize> {
    if needle.is_ascii() {
        let end = i.checked_add(needle.len())?;
        if s.is_char_boundary(end)
            && s.as_bytes()
                .get(i..end)
                .is_some_and(|slice| slice.eq_ignore_ascii_case(needle.as_bytes()))
        {
            return Some(needle.len());
        }
        return None;
    }
    let mut s_chars = s.get(i..)?.char_indices();
    let mut matched = 0;
    for nc in needle.chars() {
        let (off, sc) = s_chars.next()?;
        if !sc.to_lowercase().eq(nc.to_lowercase()) {
            return None;
        }
        matched = off + sc.len_utf8();
    }
    Some(matched)
}

fn is_path_token_end(s: &str, end: usize) -> bool {
    s.as_bytes().get(end).is_none_or(|&b| {
        matches!(
            b,
            b'\\'
                | b'/'
                | b' '
                | b'\t'
                | b'\r'
                | b'\n'
                | b'"'
                | b'\''
                | b')'
                | b']'
                | b'}'
                | b','
                | b';'
                | b':'
                | b'>'
        )
    })
}

pub(super) fn replace_path_prefix(s: &str, needle: &str, repl: &str) -> Option<String> {
    if needle.is_empty() || (needle.is_ascii() && s.len() < needle.len()) {
        return None;
    }
    // Drive-letter prefixes (`C:\...`) can sit right after `\\?\`, `\??\`, or `file:///`.
    let drive_prefix = matches!(needle.as_bytes(), [c, b':', ..] if c.is_ascii_alphabetic());
    if needle.is_ascii() {
        let nbytes = needle.as_bytes();
        let nlen = nbytes.len();
        let &n0 = nbytes.first()?;
        let n0_lo = n0.to_ascii_lowercase();
        let n0_hi = n0.to_ascii_uppercase();
        let check_file_uri = needle.starts_with('/') || drive_prefix;
        return rewrite_matches(s, repl, |s, from| {
            let bytes = s.as_bytes();
            let limit = bytes.len().checked_sub(nlen)?;
            if from > limit {
                return None;
            }
            let mut i = from;
            while i <= limit {
                if let Some(&b) = bytes.get(i)
                    && (b == n0_lo || b == n0_hi)
                {
                    let end = i + nlen;
                    if bytes
                        .get(i..end)
                        .is_some_and(|slice| slice.eq_ignore_ascii_case(nbytes))
                        && is_path_token_end(s, end)
                    {
                        let file_uri_start = check_file_uri
                            && i.checked_sub(7)
                                .and_then(|st| bytes.get(st..i))
                                .is_some_and(|p| p.eq_ignore_ascii_case(b"file://"));
                        let file_uri_drive = drive_prefix
                            && i.checked_sub(8)
                                .and_then(|st| bytes.get(st..i))
                                .is_some_and(|p| p.eq_ignore_ascii_case(b"file:///"));
                        if is_path_token_start(s, i, drive_prefix)
                            || file_uri_start
                            || file_uri_drive
                        {
                            return Some((i, end));
                        }
                    }
                }
                i += 1;
            }
            None
        });
    }
    rewrite_matches(s, repl, |s, from| {
        let bytes = s.as_bytes();
        for (off, _) in s.get(from..)?.char_indices() {
            let i = from + off;
            let file_uri_start = (needle.starts_with('/') || drive_prefix)
                && i.checked_sub(7)
                    .and_then(|st| bytes.get(st..i))
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"file://"));
            let file_uri_drive = drive_prefix
                && i.checked_sub(8)
                    .and_then(|st| bytes.get(st..i))
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"file:///"));
            if (is_path_token_start(s, i, drive_prefix) || file_uri_start || file_uri_drive)
                && let Some(len) = match_ci_at(s, i, needle)
                && is_path_token_end(s, i + len)
            {
                return Some((i, i + len));
            }
        }
        None
    })
}

pub(super) fn replace_word_ci(s: &str, needle: &str, repl: &str) -> Option<String> {
    if needle.is_empty() || (needle.is_ascii() && s.len() < needle.len()) {
        return None;
    }
    if needle.is_ascii() {
        let nbytes = needle.as_bytes();
        let nlen = nbytes.len();
        let &n0 = nbytes.first()?;
        let n0_lo = n0.to_ascii_lowercase();
        let n0_hi = n0.to_ascii_uppercase();
        return rewrite_matches(s, repl, |s, from| {
            let bytes = s.as_bytes();
            let limit = bytes.len().checked_sub(nlen)?;
            if from > limit {
                return None;
            }
            let mut i = from;
            while i <= limit {
                if let Some(&b) = bytes.get(i)
                    && (b == n0_lo || b == n0_hi)
                {
                    let end = i + nlen;
                    if bytes
                        .get(i..end)
                        .is_some_and(|slice| slice.eq_ignore_ascii_case(nbytes))
                    {
                        let left_ok =
                            i.checked_sub(1)
                                .and_then(|p| bytes.get(p))
                                .is_none_or(|&prev| {
                                    if prev.is_ascii() {
                                        !prev.is_ascii_alphanumeric()
                                    } else {
                                        !s.get(..i)
                                            .and_then(|p| p.chars().next_back())
                                            .is_some_and(char::is_alphanumeric)
                                    }
                                });
                        if left_ok {
                            let right_ok = bytes.get(end).is_none_or(|&next| {
                                if next.is_ascii() {
                                    !next.is_ascii_alphanumeric()
                                } else {
                                    !s.get(end..)
                                        .and_then(|p| p.chars().next())
                                        .is_some_and(char::is_alphanumeric)
                                }
                            });
                            if right_ok {
                                return Some((i, end));
                            }
                        }
                    }
                }
                i += 1;
            }
            None
        });
    }
    rewrite_matches(s, repl, |s, from| {
        for (off, _) in s.get(from..)?.char_indices() {
            let i = from + off;
            if s.get(..i)
                .and_then(|p| p.chars().next_back())
                .is_some_and(char::is_alphanumeric)
            {
                continue;
            }
            if let Some(len) = match_ci_at(s, i, needle) {
                let end = i + len;
                if s.get(end..)
                    .and_then(|p| p.chars().next())
                    .is_none_or(|c| !c.is_alphanumeric())
                {
                    return Some((i, end));
                }
            }
        }
        None
    })
}
