//! Pattern-based redactors for tokens, emails, SIDs, room codes, and user paths.

pub(super) fn is_non_personal_user_dir(seg: &str) -> bool {
    const NAMES: &[&str] = &[
        "public",
        "default",
        "default user",
        "all users",
        "defaultapppool",
    ];
    NAMES.iter().any(|k| seg.eq_ignore_ascii_case(k))
}

pub(super) fn is_path_token_start(s: &str, i: usize, allow_backslash: bool) -> bool {
    if i == 0 {
        return true;
    }
    let prev = s.as_bytes()[i - 1];
    matches!(
        prev,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | b'"'
            | b'\''
            | b'='
            | b'('
            | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'<'
            | b'>'
    ) || (allow_backslash && prev == b'\\')
}

pub(super) fn is_path_or_file_uri_start(s: &str, i: usize) -> bool {
    is_path_token_start(s, i, false)
        || (i >= 7 && s.as_bytes()[i - 7..i].eq_ignore_ascii_case(b"file://"))
}

pub(super) fn rewrite_matches(
    s: &str,
    repl: &str,
    mut find_next: impl FnMut(&str, usize) -> Option<(usize, usize)>,
) -> Option<String> {
    let mut out: Option<String> = None;
    let mut last = 0;
    while last < s.len() {
        let Some((start, end)) = find_next(s, last) else {
            break;
        };
        let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
        buf.push_str(&s[last..start]);
        buf.push_str(repl);
        last = end;
    }
    out.map(|mut buf| {
        buf.push_str(&s[last..]);
        buf
    })
}

/// Replaces PeerParty room codes (`PP1-XXXX-...`) with `<room-code>`.
pub(super) fn scrub_room_codes(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'-') {
        return None;
    }
    rewrite_matches(s, "<room-code>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 4 < b.len() {
            if b[i] != b'p' && b[i] != b'P' {
                i += 1;
                continue;
            }
            if (i == 0 || !b[i - 1].is_ascii_alphanumeric()) && starts_ci(b, i, b"pp1-") {
                let mut end = i + 4;
                let mut alnum = 0usize;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'-') {
                    if b[end].is_ascii_alphanumeric() {
                        alnum += 1;
                    }
                    end += 1;
                }
                while end > i + 4 && b[end - 1] == b'-' {
                    end -= 1;
                }
                if alnum >= 4 {
                    return Some((i, end));
                }
                i = end;
                continue;
            }
            i += 1;
        }
        None
    })
}

/// Replaces GitHub personal/OAuth tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`).
pub(super) fn scrub_github_tokens(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'_') {
        return None;
    }
    const PREFIXES: &[&[u8]] = &[b"github_pat_", b"ghp_", b"gho_", b"ghu_", b"ghs_", b"ghr_"];
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 14 <= b.len() {
            if b[i] != b'g' {
                i += 1;
                continue;
            }
            if (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
                && let Some(p) = PREFIXES.iter().find(|p| b[i..].starts_with(p))
            {
                let body_start = i + p.len();
                let mut end = body_start;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                    end += 1;
                }
                if end - body_start >= 10 {
                    return Some((i, end));
                }
                i = end;
                continue;
            }
            i += 1;
        }
        None
    })
}

/// Replaces HTTP `Bearer <token>` values while keeping the `Bearer ` prefix.
pub(super) fn scrub_bearer_tokens(s: &str) -> Option<String> {
    if s.len() < 15 || !s.as_bytes().iter().any(|&c| c == b'b' || c == b'B') {
        return None;
    }
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 15 <= b.len() {
            if b[i] != b'b' && b[i] != b'B' {
                i += 1;
                continue;
            }
            if (i == 0 || !b[i - 1].is_ascii_alphanumeric()) && starts_ci(b, i, b"bearer") {
                let mut tok_start = i + 6;
                if tok_start < b.len() && matches!(b[tok_start], b' ' | b'\t') {
                    while tok_start < b.len() && matches!(b[tok_start], b' ' | b'\t') {
                        tok_start += 1;
                    }
                    let mut end = tok_start;
                    while end < b.len()
                        && (b[end].is_ascii_alphanumeric()
                            || matches!(b[end], b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-'))
                    {
                        end += 1;
                    }
                    if end - tok_start >= 8 {
                        return Some((tok_start, end));
                    }
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        None
    })
}

/// Replaces local IPC auth tokens in `tcp://<host>:<port>#<hex>` URIs.
pub(super) fn scrub_ipc_tokens(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'#') {
        return None;
    }
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 15 <= b.len() {
            if b[i] != b't' && b[i] != b'T' {
                i += 1;
                continue;
            }
            if starts_ci(b, i, b"tcp://") {
                let mut hash = i + 6;
                while hash < b.len()
                    && (b[hash].is_ascii_alphanumeric()
                        || matches!(b[hash], b'.' | b':' | b'[' | b']' | b'-'))
                {
                    hash += 1;
                }
                if hash < b.len() && b[hash] == b'#' {
                    let tok_start = hash + 1;
                    let mut end = tok_start;
                    while end < b.len() && b[end].is_ascii_hexdigit() {
                        end += 1;
                    }
                    if end - tok_start >= 8 && (end == b.len() || !b[end].is_ascii_alphanumeric()) {
                        return Some((tok_start, end));
                    }
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        None
    })
}

/// Replaces the username segment after user-directory markers (`\Users\`, `C:/Users/`,
/// `/Users/`, `\Documents and Settings\`, `\home\`, `Z:/home/`, `/home/`) even when the
/// path doesn't match the current process's env vars.
pub(super) fn scrub_user_paths(s: &str) -> Option<String> {
    if !s.as_bytes().iter().any(|&b| b == b'\\' || b == b'/') {
        return None;
    }
    rewrite_matches(s, "<user>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if b[i] != b'\\' && b[i] != b'/' {
                i += 1;
                continue;
            }
            if let Some((seg_start, seg_end)) = match_user_path_at(s, i) {
                let seg = &s[seg_start..seg_end];
                if !seg.is_empty() && seg != "<user>" && !is_non_personal_user_dir(seg) {
                    return Some((seg_start, seg_end));
                }
                i = seg_end;
                continue;
            }
            i += 1;
        }
        None
    })
}

fn match_user_marker_ci(b: &[u8], at: usize) -> Option<usize> {
    [b"users".as_slice(), b"documents and settings", b"home"]
        .into_iter()
        .find(|m| starts_ci(b, at, m))
        .map(|m| m.len())
}

fn match_user_path_at(s: &str, i: usize) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let sep = b[i];
    // Handle JSON-escaped `\\Users\\` as well as single `\` or `/`.
    let lead_len = if sep == b'\\' && b.get(i + 1) == Some(&b'\\') {
        2
    } else {
        1
    };
    let after_lead = i + lead_len;
    let preceded_by_drive = i >= 2 && b[i - 1] == b':' && b[i - 2].is_ascii_alphabetic();
    let preceded_by_file_uri = i >= 7 && b[i - 7..i].eq_ignore_ascii_case(b"file://");
    let at_token_start = is_path_or_file_uri_start(s, i);

    let (marker_len, is_home_slash) = if sep == b'\\' {
        // Backslash paths never appear in HTTP URLs: accept drive, NT device
        // (`\Device\HarddiskVolume3\Users\`), Volume GUID, and UNC paths alike.
        (match_user_marker_ci(b, after_lead)?, false)
    } else {
        // Forward-slash paths: with a Windows drive (`C:/Users/`, `Z:/home/`) or WSL mount
        // (`/mnt/c/Users/`) any case is a path; otherwise accept `/Users/`, `/home/`,
        // `/var/home/` (immutable distros), and `/run/host/home/` (Flatpak / Pressure Vessel)
        // while leaving HTTP routes like `https://.../users/123` or `GET /users/v1` intact.
        let preceded_by_wsl_mnt = i >= 6
            && b[i - 1].is_ascii_alphabetic()
            && &b[i - 6..i - 1] == b"/mnt/"
            && is_path_or_file_uri_start(s, i - 6);
        let preceded_by_var_or_host =
            (i >= 4 && &b[i - 4..i] == b"/var" && is_path_or_file_uri_start(s, i - 4))
                || (i >= 9 && &b[i - 9..i] == b"/run/host" && is_path_or_file_uri_start(s, i - 9));
        if preceded_by_drive || preceded_by_wsl_mnt {
            (match_user_marker_ci(b, after_lead)?, false)
        } else if preceded_by_var_or_host {
            if b[after_lead..].starts_with(b"home") {
                (4, false)
            } else {
                return None;
            }
        } else if at_token_start {
            if b[after_lead..].starts_with(b"Users") {
                (5, false)
            } else if b[after_lead..].starts_with(b"home") {
                (4, !preceded_by_file_uri)
            } else {
                return None;
            }
        } else {
            return None;
        }
    };

    if is_home_slash && preceded_by_http_verb(s, i) {
        return None;
    }

    let after_marker = after_lead + marker_len;
    let trail_len = if sep == b'\\' {
        if lead_len == 2 && b.get(after_marker..after_marker + 2) == Some(b"\\\\") {
            2
        } else if b.get(after_marker) == Some(&b'\\') {
            1
        } else {
            return None;
        }
    } else if b.get(after_marker) == Some(&b'/') {
        1
    } else {
        return None;
    };

    let seg_start = after_marker + trail_len;
    // Skip an already-redacted `<user>` placeholder so a second pass never stops at `>`
    // and turns `<user>` into `<user>>`.
    if b[seg_start..].starts_with(b"<user>") {
        return Some((seg_start, seg_start + 6));
    }
    let mut seg_end = seg_start;
    while seg_end < b.len() {
        let c = b[seg_end];
        if matches!(
            c,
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
                | b'>'
        ) {
            break;
        }
        seg_end += 1;
    }
    // If the segment continues across spaces directly to the next path separator (e.g.
    // `C:\Users\Robin Smith\AppData` or `C:\Documents and Settings\All Users\...`), extend
    // to that separator so multi-word user folders are handled as a single segment without
    // swallowing surrounding log prose.
    if seg_end < b.len() && b[seg_end] == b' ' {
        let mut look = seg_end;
        let mut spaces = 0usize;
        while look < b.len() && look - seg_start <= 64 {
            let c = b[look];
            if c == b'\\' || c == b'/' {
                seg_end = look;
                break;
            }
            if c == b' ' {
                spaces += 1;
                if spaces > 2 {
                    break;
                }
            } else if matches!(
                c,
                b'\t'
                    | b'\r'
                    | b'\n'
                    | b'"'
                    | b'\''
                    | b')'
                    | b']'
                    | b'}'
                    | b','
                    | b';'
                    | b'>'
                    | b':'
                    | b'='
            ) {
                break;
            }
            look += 1;
        }
    }
    Some((seg_start, seg_end))
}

fn starts_ci(b: &[u8], at: usize, lit: &[u8]) -> bool {
    b.get(at..at + lit.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(lit))
}

fn preceded_by_http_verb(s: &str, i: usize) -> bool {
    let prefix = s[..i].trim_end_matches(' ');
    ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"]
        .iter()
        .any(|v| {
            prefix.ends_with(v)
                && (prefix.len() == v.len()
                    || !prefix.as_bytes()[prefix.len() - v.len() - 1].is_ascii_alphanumeric())
        })
}

pub(super) fn scrub_emails(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'@') {
        return None;
    }
    rewrite_matches(s, "<email>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if b[i] != b'@' {
                i += 1;
                continue;
            }
            let mut start = i;
            while start > from && is_email_local(b[start - 1]) {
                start -= 1;
            }
            while start < i && b[start] == b'.' {
                start += 1;
            }
            let mut end = i + 1;
            while end < b.len() && is_email_domain(b[end]) {
                end += 1;
            }
            while end > i + 1 && matches!(b[end - 1], b'.' | b'-') {
                end -= 1;
            }
            let local = &s[start..i];
            let domain = &s[i + 1..end];
            if !local.is_empty() && !local.ends_with('.') && is_valid_email_domain(domain) {
                return Some((start, end));
            }
            i += 1;
        }
        None
    })
}

fn is_email_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

fn is_valid_email_domain(d: &str) -> bool {
    if d.is_empty() || d.starts_with('.') || d.ends_with('.') || d.contains("..") {
        return false;
    }
    let mut parts = d.split('.');
    let mut count = 0;
    let mut last = "";
    for p in &mut parts {
        if p.is_empty() || p.starts_with('-') || p.ends_with('-') {
            return false;
        }
        count += 1;
        last = p;
    }
    count >= 2 && (2..=24).contains(&last.len()) && last.bytes().all(|c| c.is_ascii_alphabetic())
}

pub(super) fn scrub_sids(s: &str) -> Option<String> {
    // Domain/local user SIDs (`S-1-5-21-...`) and Entra ID / Azure AD SIDs (`S-1-12-1-...`).
    const PREFIXES: [&[u8]; 2] = [b"S-1-5-21-", b"S-1-12-1-"];
    if s.len() < 14 {
        return None;
    }
    rewrite_matches(s, "<sid>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i < b.len() {
            if b[i] != b's' && b[i] != b'S' {
                i += 1;
                continue;
            }
            if let Some(prefix) = PREFIXES.iter().find(|p| starts_ci(b, i, p))
                && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
            {
                let mut j = i + prefix.len();
                let mut groups = 0;
                loop {
                    let g_start = j;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j == g_start {
                        groups = 0;
                        break;
                    }
                    groups += 1;
                    if b.get(j) == Some(&b'-') && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
                        j += 1;
                    } else {
                        break;
                    }
                }
                if groups >= 3 && (j >= b.len() || !b[j].is_ascii_alphanumeric()) {
                    return Some((i, j));
                }
            }
            i += 1;
        }
        None
    })
}
