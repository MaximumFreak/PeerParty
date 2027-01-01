//! Text scanning, rule matching, and byte splicing helpers for `screen_learn`.

use super::state::{NEAR_LINES, Rule};

pub(super) fn plausible_w(v: u32) -> bool {
    (320..=16384).contains(&v)
}

pub(super) fn plausible_h(v: u32) -> bool {
    (200..=16384).contains(&v)
}

/// Words in a key that name something other than the screen that has a size.
const EXCLUDED: &[&str] = &[
    "min",
    "max",
    "reference",
    "design",
    "font",
    "icon",
    "thumb",
    "texture",
    "shadow",
    "capture",
    "record",
    "screenshot",
    "minimap",
    "cursor",
    "border",
    "margin",
    "padding",
    "button",
    "panel",
    "column",
    "tile",
    "grid",
    "sprite",
    "image",
    "photo",
    "movie",
    "cinematic",
    "scale",
    "percent",
    "chat",
    "console",
    "editor",
    "debug",
    "crop",
    "offset",
    "pos",
    "map",
    "atlas",
    "buffer",
    "cache",
    "particle",
    "decal",
];

pub(super) fn excluded(k: &str) -> bool {
    EXCLUDED.iter().any(|x| k.contains(x))
}

/// Whether a key holding both numbers names the screen's size.
fn screenish(k: &str) -> bool {
    [
        "res", "size", "mode", "screen", "display", "window", "video", "dim",
    ]
    .iter()
    .any(|x| k.contains(x))
}

/// Pure helper: whether keys `a` and `b` (lowercase) are a width and its height.
pub(crate) fn pair_of(a: &str, b: &str) -> bool {
    if a == b || excluded(a) || excluded(b) {
        return false;
    }
    for (w, h, need_context) in [
        ("width", "height", false),
        ("w", "h", true),
        ("x", "y", true),
    ] {
        let mut from = 0;
        while let Some(off) = a[from..].find(w) {
            let i = from + off;
            let prefix = &a[..i];
            let suffix = &a[i + w.len()..];
            if b.len() == prefix.len() + h.len() + suffix.len()
                && b.starts_with(prefix)
                && b[prefix.len()..].starts_with(h)
                && b.ends_with(suffix)
                && (!need_context
                    || ["res", "size", "dim"]
                        .iter()
                        .any(|c| contains_split(prefix, suffix, c)))
            {
                return true;
            }
            from = i + w.len();
        }
    }
    // Source's `setting.defaultres` / `setting.defaultresheight`.
    b.strip_suffix("height")
        .is_some_and(|base| base == a && a.contains("res"))
}

fn contains_split(prefix: &str, suffix: &str, needle: &str) -> bool {
    if prefix.contains(needle) || suffix.contains(needle) {
        return true;
    }
    let nb = needle.as_bytes();
    let max_left = nb.len().saturating_sub(1).min(prefix.len());
    for left in 1..=max_left {
        let right = nb.len() - left;
        if right <= suffix.len()
            && nb
                .get(..left)
                .is_some_and(|l| prefix.as_bytes().ends_with(l))
            && nb
                .get(left..)
                .is_some_and(|r| suffix.as_bytes().starts_with(r))
        {
            return true;
        }
    }
    false
}

/// A number in the text, the key before it, and the number joined to it in one value.
#[derive(Clone, Debug)]
pub(super) struct Num {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) value: u32,
    pub(super) key: Option<String>,
    pub(super) line: usize,
    pub(super) joined: Option<(usize, usize, u32)>,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.'
}

/// What may come between a key and its value: `=`, `:`, quotes, tags, brackets, spaces.
const SEPS: &[u8] = b" \t=:\"'<>,[({";

fn is_joiner(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'x' | b'X' | b'*' | b',' | b';')
}

/// A whole number standing on its own at `i`: its end and value.
fn digits_at(t: &[u8], i: usize) -> Option<(usize, u32)> {
    let mut e = i;
    while t.get(e).is_some_and(u8::is_ascii_digit) {
        e += 1;
    }
    if e == i || e - i > 5 {
        return None;
    }
    if let Some(&n) = t.get(e) {
        if n == b'_' || (n.is_ascii_alphabetic() && n != b'x' && n != b'X') {
            return None;
        }
        if n == b'.' && t.get(e + 1).is_some_and(u8::is_ascii_digit) {
            return None;
        }
    }
    let v = std::str::from_utf8(t.get(i..e)?).ok()?.parse().ok()?;
    Some((e, v))
}

/// The second number of a value holding exactly two (`1024 768`, `1920x1080`,
/// `1920, 1080`) after the first ending at `e`.
fn joined_after(t: &[u8], e: usize) -> Option<(usize, usize, u32)> {
    let mut j = e;
    while j - e < 3 && t.get(j).is_some_and(|&b| is_joiner(b)) {
        j += 1;
    }
    if j == e || !t.get(j).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let (be, bv) = digits_at(t, j)?;
    // A third number after them: a list, not a resolution.
    let mut k = be;
    while k - be < 3 && t.get(k).is_some_and(|&b| is_joiner(b)) {
        k += 1;
    }
    if k > be && t.get(k).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some((j, be, bv))
}

/// The key a value at `start` belongs to: the name before it on its line, past `=`, `:`,
/// quotes, tags and brackets (lowercase).
fn key_before(t: &[u8], start: usize) -> Option<String> {
    let mut j = start;
    while j > 0 && t.get(j - 1).is_some_and(|b| SEPS.contains(b)) {
        j -= 1;
        if start - j > 64 {
            return None;
        }
    }
    let end = j;
    while j > 0 && end - j <= 96 && t.get(j - 1).is_some_and(|&b| is_ident(b)) {
        j -= 1;
    }
    let k = t.get(j..end)?;
    let first = k
        .iter()
        .position(|b| b.is_ascii_alphabetic() || *b == b'_')?;
    let k = k.get(first..)?;
    (!k.is_empty() && k.len() <= 64).then(|| String::from_utf8_lossy(k).to_ascii_lowercase())
}

pub(super) fn numbers(t: &[u8]) -> Vec<Num> {
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 0usize);
    while let Some(&b) = t.get(i) {
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if !b.is_ascii_digit() {
            i += 1;
            continue;
        }
        let prev = i
            .checked_sub(1)
            .and_then(|p| t.get(p).copied())
            .unwrap_or(b'\n');
        let glued =
            prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'-' | b'+' | b'#');
        let mut e = i;
        while t.get(e).is_some_and(u8::is_ascii_digit) {
            e += 1;
        }
        if !glued && let Some((end, value)) = digits_at(t, i) {
            let joined = joined_after(t, end);
            out.push(Num {
                start: i,
                end,
                value,
                key: key_before(t, i),
                line,
                joined,
            });
            if let Some((_, be, _)) = joined {
                i = be;
                continue;
            }
        }
        i = e;
    }
    out
}

pub(super) type Span = (usize, usize, u32);

/// Each place `rule` is in, in order: the width's span and value, the height's.
pub(super) fn occurrences(nums: &[Num], rule: &Rule) -> Vec<(Span, Span)> {
    match rule {
        Rule::Joined(k) => nums
            .iter()
            .filter(|n| n.key.as_deref() == Some(k.as_str()))
            .filter_map(|n| {
                n.joined
                    .map(|(bs, be, bv)| ((n.start, n.end, n.value), (bs, be, bv)))
            })
            .collect(),
        Rule::Pair(a, b) => {
            let mut used = vec![false; nums.len()];
            let mut out = Vec::new();
            for n in nums
                .iter()
                .filter(|n| n.key.as_deref() == Some(a.as_str()) && n.joined.is_none())
            {
                let best = nums
                    .iter()
                    .enumerate()
                    .filter(|(j, m)| {
                        !used.get(*j).copied().unwrap_or(true)
                            && m.key.as_deref() == Some(b.as_str())
                            && m.joined.is_none()
                            && n.line.abs_diff(m.line) <= NEAR_LINES
                    })
                    .min_by_key(|(_, m)| (n.line.abs_diff(m.line), n.start.abs_diff(m.start)))
                    .map(|(j, m)| (j, (m.start, m.end, m.value)));
                if let Some((j, span)) = best {
                    if let Some(u) = used.get_mut(j) {
                        *u = true;
                    }
                    out.push(((n.start, n.end, n.value), span));
                }
            }
            out
        }
    }
}

/// Pure helper: the places in text `t` that hold exactly the frames' `w`×`h` and look
/// like the game's resolution.
pub(crate) fn find_rules(t: &[u8], w: u32, h: u32) -> Vec<Rule> {
    let nums = numbers(t);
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
            if n.value == w && bv == h && screenish(k) {
                add(Rule::Joined(k.to_owned()));
            }
            continue;
        }
        if n.value != w {
            continue;
        }
        for m in &nums {
            if let Some(mk) = m.key.as_deref()
                && m.joined.is_none()
                && m.value == h
                && n.line.abs_diff(m.line) <= NEAR_LINES
                && pair_of(k, mk)
            {
                add(Rule::Pair(k.to_owned(), mk.to_owned()));
            }
        }
    }
    rules
}

fn splice(t: &[u8], mut edits: Vec<Span>) -> Vec<u8> {
    edits.sort_by_key(|e| e.0);
    edits.dedup_by_key(|e| e.0);
    let mut out = Vec::with_capacity(t.len() + 16);
    let mut at = 0;
    for (s, e, v) in edits {
        if s < at {
            continue;
        }
        if let Some(chunk) = t.get(at..s) {
            out.extend_from_slice(chunk);
        }
        out.extend_from_slice(v.to_string().as_bytes());
        at = e;
    }
    if let Some(rest) = t.get(at..) {
        out.extend_from_slice(rest);
    }
    out
}

/// Pure helper: text `t` with `rules`' places the pane's `w`×`h` (where they hold a
/// plausible screen size), and what changed.
pub(crate) fn apply(t: &[u8], rules: &[Rule], w: u32, h: u32) -> (Vec<u8>, Vec<String>) {
    let nums = numbers(t);
    let mut edits = Vec::new();
    let mut changed = Vec::new();
    for r in rules {
        for (a, b) in occurrences(&nums, r) {
            if !plausible_w(a.2) || !plausible_h(b.2) {
                continue;
            }
            if (a.2, b.2) != (w, h) {
                changed.push(format!("{} {}x{}->{w}x{h}", r.describe(), a.2, b.2));
            }
            edits.push((a.0, a.1, w));
            edits.push((b.0, b.1, h));
        }
    }
    (splice(t, edits), changed)
}

/// Pure helper: what the game wrote, `written`, with `rules`' places as `before` (the
/// real file) has them, in order; kept as written where it has none.
pub(crate) fn restore(written: &[u8], before: &[u8], rules: &[Rule]) -> Vec<u8> {
    let (wn, bn) = (numbers(written), numbers(before));
    let mut edits = Vec::new();
    for r in rules {
        let old = occurrences(&bn, r);
        for (i, (a, b)) in occurrences(&wn, r).into_iter().enumerate() {
            if let Some((oa, ob)) = old.get(i) {
                edits.push((a.0, a.1, oa.2));
                edits.push((b.0, b.1, ob.2));
            }
        }
    }
    splice(written, edits)
}

/// Decodes a UTF-16LE byte slice starting after its `0xFF 0xFE` BOM.
pub(crate) fn decode_utf16_le(rest: &[u8]) -> Option<String> {
    if !rest.len().is_multiple_of(2) {
        return None;
    }
    let w: Vec<u16> = rest
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    String::from_utf16(&w).ok()
}

/// Encodes `s` as UTF-16LE with a leading `0xFF 0xFE` BOM.
pub(crate) fn encode_utf16_le_bom(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + s.len().saturating_mul(2));
    out.extend_from_slice(&[0xFF, 0xFE]);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// A file's bytes as text the scanner reads: UTF-16 (with its byte-order mark) as
/// UTF-8, anything ASCII-based as it is; a binary file (NUL bytes) is none.
pub(super) fn as_text(bytes: &[u8]) -> Option<(bool, Vec<u8>)> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16_le(rest).map(|s| (true, s.into_bytes()));
    }
    if bytes.contains(&0) {
        return None;
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    Some((false, bytes.to_vec()))
}

fn from_text(utf16: bool, t: Vec<u8>) -> Vec<u8> {
    if !utf16 {
        return t;
    }
    // Only ASCII digits changed in text that came from a string: still UTF-8.
    let s = String::from_utf8_lossy(&t);
    encode_utf16_le_bom(&s)
}

/// A learned file's bytes as a copy in a `w`×`h` pane reads them, and what changed.
pub(crate) fn view_bytes(
    bytes: &[u8],
    rules: &[Rule],
    w: u32,
    h: u32,
) -> Option<(Vec<u8>, Vec<String>)> {
    let (u, t) = as_text(bytes)?;
    let (out, changed) = apply(&t, rules, w, h);
    Some((from_text(u, out), changed))
}

/// What the game wrote to a learned file, with its resolution as the real file had it.
pub(crate) fn restore_bytes(written: &[u8], before: &[u8], rules: &[Rule]) -> Option<Vec<u8>> {
    let (u, wt) = as_text(written)?;
    let bt = as_text(before).map(|x| x.1).unwrap_or_default();
    Some(from_text(u, restore(&wt, &bt, rules)))
}

#[cfg(test)]
mod tests {
    use super::as_text;

    #[test]
    fn as_text_strips_utf8_bom() {
        let input = b"\xEF\xBB\xBFwidth=1920\n";
        assert_eq!(as_text(input), Some((false, b"width=1920\n".to_vec())));
    }
}
