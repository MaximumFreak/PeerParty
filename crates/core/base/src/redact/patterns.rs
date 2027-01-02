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
    let Some(prev_idx) = i.checked_sub(1) else {
        return true;
    };
    let Some(&prev) = s.as_bytes().get(prev_idx) else {
        return true;
    };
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

pub(super) fn is_path_or_file_uri_start(
    s: &str,
    i: usize,
    check_file_uri: bool,
    drive_prefix: bool,
) -> bool {
    let bytes = s.as_bytes();
    let file_uri_start = check_file_uri
        && i.checked_sub(7)
            .and_then(|st| bytes.get(st..i))
            .is_some_and(|p| p.eq_ignore_ascii_case(b"file://"));
    let file_uri_drive = drive_prefix
        && i.checked_sub(8)
            .and_then(|st| bytes.get(st..i))
            .is_some_and(|p| p.eq_ignore_ascii_case(b"file:///"));
    is_path_token_start(s, i, drive_prefix) || file_uri_start || file_uri_drive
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
        buf.push_str(s.get(last..start)?);
        buf.push_str(repl);
        last = end;
    }
    out.map(|mut buf| {
        if let Some(tail) = s.get(last..) {
            buf.push_str(tail);
        }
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
            if !matches!(b.get(i).copied(), Some(b'p' | b'P')) {
                i += 1;
                continue;
            }
            let prev_alnum = i
                .checked_sub(1)
                .and_then(|p| b.get(p))
                .is_some_and(u8::is_ascii_alphanumeric);
            if !prev_alnum && starts_ci(b, i, b"pp1-") {
                let mut end = i + 4;
                let mut alnum = 0usize;
                while let Some(&c) = b.get(end) {
                    if !(c.is_ascii_alphanumeric() || c == b'-') {
                        break;
                    }
                    if c.is_ascii_alphanumeric() {
                        alnum += 1;
                    }
                    end += 1;
                }
                while end > i + 4 && b.get(end - 1) == Some(&b'-') {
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
            if b.get(i) != Some(&b'g') {
                i += 1;
                continue;
            }
            let prev_word = i
                .checked_sub(1)
                .and_then(|p| b.get(p))
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
            if !prev_word
                && let Some(tail) = b.get(i..)
                && let Some(p) = PREFIXES.iter().find(|p| tail.starts_with(p))
            {
                let body_start = i + p.len();
                let mut end = body_start;
                while b
                    .get(end)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                {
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
            if !matches!(b.get(i).copied(), Some(b'b' | b'B')) {
                i += 1;
                continue;
            }
            let prev_alnum = i
                .checked_sub(1)
                .and_then(|p| b.get(p))
                .is_some_and(u8::is_ascii_alphanumeric);
            if !prev_alnum && starts_ci(b, i, b"bearer") {
                let mut tok_start = i + 6;
                if matches!(b.get(tok_start).copied(), Some(b' ' | b'\t')) {
                    while matches!(b.get(tok_start).copied(), Some(b' ' | b'\t')) {
                        tok_start += 1;
                    }
                    let mut end = tok_start;
                    while b.get(end).is_some_and(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(*c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
                    }) {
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

/// Replaces local IPC auth tokens in `tcp://<host>:<port>#<hex>` URIs and
/// `tcp:<ip>:<port>:<hex>` environment strings.
pub(super) fn scrub_ipc_tokens(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if !bytes.contains(&b':') || !bytes.iter().any(|&c| c == b't' || c == b'T') {
        return None;
    }
    rewrite_matches(s, "<token>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while i + 15 <= b.len() {
            if !matches!(b.get(i).copied(), Some(b't' | b'T')) {
                i += 1;
                continue;
            }
            if starts_ci(b, i, b"tcp://") {
                let mut hash = i + 6;
                while b.get(hash).is_some_and(|c| {
                    c.is_ascii_alphanumeric() || matches!(*c, b'.' | b':' | b'[' | b']' | b'-')
                }) {
                    hash += 1;
                }
                if b.get(hash) == Some(&b'#') {
                    let tok_start = hash + 1;
                    let mut end = tok_start;
                    while b.get(end).is_some_and(u8::is_ascii_hexdigit) {
                        end += 1;
                    }
                    if end - tok_start >= 8 && !b.get(end).is_some_and(u8::is_ascii_alphanumeric) {
                        return Some((tok_start, end));
                    }
                    i = end;
                    continue;
                }
            } else if starts_ci(b, i, b"tcp:") {
                let addr_start = i + 4;
                let colon_after_host = if b.get(addr_start) == Some(&b'[') {
                    let mut p = addr_start + 1;
                    while b
                        .get(p)
                        .is_some_and(|c| c.is_ascii_hexdigit() || matches!(*c, b':' | b'.'))
                    {
                        p += 1;
                    }
                    (b.get(p) == Some(&b']') && b.get(p + 1) == Some(&b':')).then_some(p + 1)
                } else {
                    let mut p = addr_start;
                    while b.get(p).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
                        p += 1;
                    }
                    (b.get(p) == Some(&b':')).then_some(p)
                };
                if let Some(colon1) = colon_after_host {
                    let port_start = colon1 + 1;
                    let mut port_end = port_start;
                    while b.get(port_end).is_some_and(u8::is_ascii_digit) {
                        port_end += 1;
                    }
                    if port_end > port_start
                        && b.get(port_end) == Some(&b':')
                        && s.get(addr_start..port_end)
                            .is_some_and(|addr| addr.parse::<std::net::SocketAddr>().is_ok())
                    {
                        let tok_start = port_end + 1;
                        let mut end = tok_start;
                        while b.get(end).is_some_and(u8::is_ascii_hexdigit) {
                            end += 1;
                        }
                        if (32..=128).contains(&(end - tok_start))
                            && !b.get(end).is_some_and(u8::is_ascii_alphanumeric)
                        {
                            return Some((tok_start, end));
                        }
                    }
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
        while let Some(&sep) = b.get(i) {
            if sep != b'\\' && sep != b'/' {
                i += 1;
                continue;
            }
            if let Some((seg_start, seg_end)) = match_user_path_at(s, i) {
                let seg = s.get(seg_start..seg_end)?;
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
    let &sep = b.get(i)?;
    // Handle JSON-escaped `\\Users\\` as well as single `\` or `/`.
    let lead_len = if sep == b'\\' && b.get(i + 1) == Some(&b'\\') {
        2
    } else {
        1
    };
    let after_lead = i + lead_len;
    let preceded_by_drive = i
        .checked_sub(2)
        .and_then(|st| b.get(st..i))
        .is_some_and(|p| matches!(p, [c, b':'] if c.is_ascii_alphabetic()));
    let preceded_by_file_uri = i
        .checked_sub(7)
        .and_then(|st| b.get(st..i))
        .is_some_and(|p| p.eq_ignore_ascii_case(b"file://"));
    let at_token_start = is_path_or_file_uri_start(s, i, true, false);

    let (marker_len, is_home_slash) = if sep == b'\\' {
        // Backslash paths never appear in HTTP URLs: accept drive, NT device
        // (`\Device\HarddiskVolume3\Users\`), Volume GUID, and UNC paths alike.
        (match_user_marker_ci(b, after_lead)?, false)
    } else {
        // Forward-slash paths: with a Windows drive (`C:/Users/`, `Z:/home/`) or WSL mount
        // (`/mnt/c/Users/`) any case is a path; otherwise accept `/Users/`, `/home/`,
        // `/var/home/` (immutable distros), and `/run/host/home/` (Flatpak / Pressure Vessel)
        // while leaving HTTP routes like `https://.../users/123` or `GET /users/v1` intact.
        let preceded_by_wsl_mnt = i
            .checked_sub(6)
            .and_then(|st| b.get(st..i).map(|p| (st, p)))
            .is_some_and(|(st, p)| {
                p.get(..5).is_some_and(|m| m.eq_ignore_ascii_case(b"/mnt/"))
                    && p.get(5).is_some_and(u8::is_ascii_alphabetic)
                    && is_path_or_file_uri_start(s, st, true, false)
            });
        let preceded_by_var_or_host = i.checked_sub(4).is_some_and(|st| {
            b.get(st..i) == Some(b"/var") && is_path_or_file_uri_start(s, st, true, false)
        }) || i.checked_sub(9).is_some_and(|st| {
            b.get(st..i) == Some(b"/run/host") && is_path_or_file_uri_start(s, st, true, false)
        });
        if preceded_by_drive || preceded_by_wsl_mnt {
            (match_user_marker_ci(b, after_lead)?, false)
        } else if preceded_by_var_or_host {
            if b.get(after_lead..).is_some_and(|r| r.starts_with(b"home")) {
                (4, false)
            } else {
                return None;
            }
        } else if at_token_start {
            if b.get(after_lead..).is_some_and(|r| r.starts_with(b"Users")) {
                (5, false)
            } else if b.get(after_lead..).is_some_and(|r| r.starts_with(b"home")) {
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
    if b.get(seg_start..).is_some_and(|r| r.starts_with(b"<user>")) {
        return Some((seg_start, seg_start + 6));
    }
    let mut seg_end = seg_start;
    while let Some(&c) = b.get(seg_end) {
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
    if b.get(seg_end) == Some(&b' ') {
        let mut look = seg_end;
        let mut spaces = 0usize;
        while let Some(&c) = b.get(look) {
            if look - seg_start > 64 {
                break;
            }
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
    at.checked_add(lit.len())
        .and_then(|end| b.get(at..end))
        .is_some_and(|s| s.eq_ignore_ascii_case(lit))
}

fn preceded_by_http_verb(s: &str, i: usize) -> bool {
    let Some(prefix) = s.get(..i).map(|p| p.trim_end_matches(' ')) else {
        return false;
    };
    ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"]
        .iter()
        .any(|v| {
            prefix.ends_with(v)
                && prefix
                    .len()
                    .checked_sub(v.len() + 1)
                    .and_then(|idx| prefix.as_bytes().get(idx))
                    .is_none_or(|c| !c.is_ascii_alphanumeric())
        })
}

pub(super) fn scrub_emails(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'@') {
        return None;
    }
    rewrite_matches(s, "<email>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while let Some(&cur) = b.get(i) {
            if cur != b'@' {
                i += 1;
                continue;
            }
            let mut start = i;
            while start > from && b.get(start - 1).is_some_and(|&c| is_email_local(c)) {
                start -= 1;
            }
            while start < i && b.get(start) == Some(&b'.') {
                start += 1;
            }
            let mut end = i + 1;
            while b.get(end).is_some_and(|&c| is_email_domain(c)) {
                end += 1;
            }
            while end > i + 1 && matches!(b.get(end - 1).copied(), Some(b'.' | b'-')) {
                end -= 1;
            }
            if let Some(local) = s.get(start..i)
                && let Some(domain) = s.get(i + 1..end)
                && !local.is_empty()
                && !local.ends_with('.')
                && is_valid_email_domain(domain)
            {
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
    if s.len() < 14 || !s.as_bytes().contains(&b'-') {
        return None;
    }
    rewrite_matches(s, "<sid>", |s, from| {
        let b = s.as_bytes();
        let mut i = from;
        while let Some(&cur) = b.get(i) {
            if cur != b's' && cur != b'S' {
                i += 1;
                continue;
            }
            let prev_alnum = i
                .checked_sub(1)
                .and_then(|p| b.get(p))
                .is_some_and(u8::is_ascii_alphanumeric);
            if !prev_alnum && let Some(prefix) = PREFIXES.iter().find(|p| starts_ci(b, i, p)) {
                let mut j = i + prefix.len();
                let mut groups = 0;
                loop {
                    let g_start = j;
                    while b.get(j).is_some_and(u8::is_ascii_digit) {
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
                if groups >= 3 && !b.get(j).is_some_and(u8::is_ascii_alphanumeric) {
                    return Some((i, j));
                }
            }
            i += 1;
        }
        None
    })
}
