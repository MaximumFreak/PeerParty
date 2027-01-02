//! Which program is a game's own, for a folder with several. The rules of the Game Bar
//! add-on's local games importer (its MainExecutable.cs, from the HTPC's
//! main_program()): of the .exe files up to 6 folders down, not in a redistributables
//! folder and not named as an installer or the like, a Unity game's (the one with its
//! `<name>_Data` folder beside it), else the largest. Ties go to the shallower, then by
//! path. An old renderer's build (`game_dx11.exe`) never wins over the same program
//! beside it with a newer renderer or none (`game.exe`).
//!
//! Two rules on top of the importer's, for folders where a game ships its own tools
//! beside it, each as big as the game and loading the same SDKs: a program named as a
//! tool (an editor, a packer, a dedicated server) wins only when nothing else is left,
//! and one named after the folder ("SG2" or "SomeGame" in "Some Game II") wins over a
//! bigger one that isn't, as long as it's no stub (a quarter of the biggest's size).
//!
//! And one for a folder holding two copies of one build (the same link, by the time
//! stamp in their headers) where one was changed after it shipped: the changed copy is
//! the one the folder is set up to run. Changed means its certificate table is cut off
//! or gone while the other's is whole, or, with nothing to tell them apart there, that
//! it was written later. The other ranks after it, to be picked by hand.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::lnk::norm_path;

/// Maximum directory depth searched below a game root for candidate executables.
pub const MAX_DEPTH: usize = 6;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;

/// A stub (a launcher that starts the real program) is smaller than this share of the
/// biggest program, so naming the folder doesn't make it the game.
const STUB_SHARE: u64 = 4;

/// Two copies of one build differ in size by less than this share of the bigger, so a
/// program and its tool linked in the same second aren't taken for copies.
const COPY_SHARE: u64 = 8;

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    find_bytes(haystack, needle).is_some()
}

fn is_sep(b: u8) -> bool {
    matches!(b, b' ' | b'_' | b'-')
}

fn is_lang_sep(b: u8) -> bool {
    matches!(b, b' ' | b'.' | b'_' | b'-')
}

fn starts_with_any(s: &[u8], prefixes: &[&[u8]]) -> bool {
    prefixes.iter().any(|p| s.starts_with(p))
}

fn matches_bounded_word(s: &[u8], word: &[u8]) -> bool {
    let mut offset = 0;
    while let Some(pos) = s.get(offset..).and_then(|tail| find_bytes(tail, word)) {
        let start = offset + pos;
        let end = start + word.len();
        let before_ok = start == 0 || s.get(start - 1).is_some_and(|&b| is_sep(b));
        let after_ok = end == s.len() || s.get(end).is_some_and(|&b| is_sep(b));
        if before_ok && after_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn matches_crash(s: &[u8]) -> bool {
    const TAILS: &[&[u8]] = &[
        b"handler",
        b"report",
        b"pad",
        b"uploader",
        b"sender",
        b"dump",
        b"rpt",
    ];
    let mut offset = 0;
    while let Some(pos) = s.get(offset..).and_then(|tail| find_bytes(tail, b"crash")) {
        let Some(mut rest) = s.get(offset + pos + b"crash".len()..) else {
            break;
        };
        if let Some((&first, tail)) = rest.split_first()
            && is_sep(first)
        {
            rest = tail;
        }
        if starts_with_any(rest, TAILS) {
            return true;
        }
        offset += pos + 1;
    }
    false
}

fn matches_language(s: &[u8]) -> bool {
    const TAILS: &[&[u8]] = &[b"changer", b"selector", b"select", b"setup"];
    let mut offset = 0;
    while let Some(pos) = s
        .get(offset..)
        .and_then(|tail| find_bytes(tail, b"language"))
    {
        let Some(mut rest) = s.get(offset + pos + b"language".len()..) else {
            break;
        };
        if let Some((&first, tail)) = rest.split_first()
            && is_lang_sep(first)
        {
            rest = tail;
        }
        if starts_with_any(rest, TAILS) {
            return true;
        }
        offset += pos + 1;
    }
    false
}

/// Programs that are never the game (whole `.exe` name, ASCII case ignored).
fn is_main_not(name: &str) -> bool {
    let raw = name.as_bytes();
    let Some(split) = raw.len().checked_sub(4) else {
        return false;
    };
    let (Some(stem), Some(ext)) = (raw.get(..split), raw.get(split..)) else {
        return false;
    };
    if !ext.eq_ignore_ascii_case(b".exe") {
        return false;
    }
    if stem.contains(&b'\n') {
        return false;
    }
    let mut stack = [0u8; 128];
    let owned: Vec<u8>;
    let s: &[u8] = if let Some(dst) = stack.get_mut(..stem.len()) {
        dst.copy_from_slice(stem);
        dst.make_ascii_lowercase();
        dst
    } else {
        owned = stem.to_ascii_lowercase();
        owned.as_slice()
    };

    const EXACT: &[&[u8]] = &[
        b"dxsetup",
        b"dxwebsetup",
        b"dsetup",
        b"oalinst",
        b"easyanticheat_setup",
        b"easyanticheat_eos_setup",
        b"eacoreserver",
        b"eaproxyinstaller",
        b"activationui",
        b"cleanup",
        b"touchup",
        b"blizzardbrowser",
        b"uplaybrowser",
        b"installermessage",
        b"patchprogress",
        b"netimguiserver",
        b"cdb",
    ];
    if EXACT.contains(&s) {
        return true;
    }

    const PREFIXES: &[&[u8]] = &[
        b"uninstall",
        b"vcredist",
        b"vc_redist",
        b"dotnet",
        b"netfx",
        b"windowsdesktop-runtime",
        b"physx",
        b"7z",
        b"dosbox",
        b"directx",
        b"visualc",
        b"xnafx",
        b"crs-",
        b"pbsvc",
        b"eaappinstaller",
        b"battle.net-setup",
        b"ubisoftgamelauncher",
        b"ubisoftconnectinstaller",
        b"dxwnd",
        b"gamingrepair",
    ];
    if starts_with_any(s, PREFIXES) {
        return true;
    }

    const SUBSTRINGS: &[&[u8]] = &[
        b"redist",
        b"breakpad",
        b"webhelper",
        b"subprocess",
        b"overlay",
        b"injector",
        b"bootstrap",
        b"modmanager",
        b"mod manager",
        b"artbook",
    ];
    if SUBSTRINGS.iter().any(|sub| contains_bytes(s, sub)) {
        return true;
    }

    if s.ends_with(b"selector") {
        return true;
    }

    if let Some(rest) = s.strip_prefix(b"unins")
        && rest.iter().all(u8::is_ascii_digit)
    {
        return true;
    }

    if let Some(rest) = s.strip_prefix(b"ndp")
        && rest.first().is_some_and(u8::is_ascii_digit)
    {
        return true;
    }

    if let Some(rest) = s.strip_prefix(b"ue") {
        let after_ver = rest
            .strip_prefix(b"3")
            .or_else(|| rest.strip_prefix(b"4"))
            .or_else(|| rest.strip_prefix(b"5"))
            .unwrap_or(rest);
        if after_ver.starts_with(b"prereqsetup") {
            return true;
        }
    }

    let base = s.strip_suffix(b"64").unwrap_or(s);
    for word in [b"updater".as_slice(), b"patcher"] {
        if let Some(prefix) = base.strip_suffix(word)
            && prefix.last().is_none_or(|&b| is_sep(b))
        {
            return true;
        }
    }

    matches_bounded_word(s, b"setup")
        || matches_bounded_word(s, b"installer")
        || matches_crash(s)
        || matches_language(s)
}

/// Folders whose programs are never the game (whole name, ASCII case ignored).
fn is_not_game_dir(name: &str) -> bool {
    const DIRS: &[&[u8]] = &[
        b"commonredist",
        b"_commonredist",
        b"redist",
        b"redistributable",
        b"redistributables",
        b"_redist",
        b"redsit",
        b"_redsit",
        b"directx",
        b"vcredist",
        b"vc_redist",
        b"dotnet",
        b".net",
        b"physx",
        b"prerequisites",
        b"prereq",
        b"prereqs",
        b"support",
        b"__installer",
        b"installer",
        b"installers",
        b"_installer",
        b"__macosx",
        b"artbook",
        b"gamingrepair",
    ];
    let bytes = name.as_bytes();
    DIRS.iter().any(|d| bytes.eq_ignore_ascii_case(d))
}

/// Subdirectories holding fallback compatibility or legacy builds.
fn is_compat_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case("compat")
        || name.eq_ignore_ascii_case("compatibility")
        || name.eq_ignore_ascii_case("legacy")
}

fn ends_with_ci(bytes: &[u8], suffix: &[u8]) -> bool {
    bytes
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| bytes.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

fn strip_suffix_ci<'a>(bytes: &'a [u8], suffix: &[u8]) -> Option<&'a [u8]> {
    let start = bytes.len().checked_sub(suffix.len())?;
    bytes
        .get(start..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
        .then(|| bytes.get(..start))?
}

fn matches_tool_base(base: &[u8]) -> bool {
    const SUFFIXES: &[&[u8]] = &[
        b"editor",
        b"toolkit",
        b"tools",
        b"tool",
        b"packager",
        b"packer",
        b"unpacker",
        b"modkit",
        b"devkit",
        b"sdk",
        b"uploader",
        b"converter",
        b"compiler",
        b"configurator",
        b"config",
        b"settings",
        b"benchmark",
        b"server",
    ];
    if SUFFIXES.iter().any(|w| ends_with_ci(base, w)) {
        return true;
    }
    for tail in [b"maker".as_slice(), b"builder"] {
        if let Some(rest) = strip_suffix_ci(base, tail) {
            let trimmed = rest
                .strip_suffix(b" ")
                .or_else(|| rest.strip_suffix(b"_"))
                .or_else(|| rest.strip_suffix(b"-"))
                .unwrap_or(rest);
            if ends_with_ci(trimmed, b"map")
                || ends_with_ci(trimmed, b"level")
                || ends_with_ci(trimmed, b"world")
            {
                return true;
            }
        }
    }
    false
}

/// Programs that come with a game and aren't it (whole stem, no ".exe", ASCII case ignored).
fn is_tool(stem: &str) -> bool {
    let raw = stem.as_bytes();
    if raw.contains(&b'\n') {
        return false;
    }
    if matches_tool_base(raw) {
        return true;
    }
    for suffix in [b"x64".as_slice(), b"x86", b"64", b"32"] {
        if let Some(rest) = strip_suffix_ci(raw, suffix) {
            let trimmed = rest
                .strip_suffix(b" ")
                .or_else(|| rest.strip_suffix(b"_"))
                .or_else(|| rest.strip_suffix(b"-"))
                .unwrap_or(rest);
            if matches_tool_base(trimmed) {
                return true;
            }
        }
    }
    false
}

/// Matches `(dx|d3d)(9|10|11|12)` (or without `12` when `allow_12` is false) or
/// `vulkan|vk` (when `allow_vulkan` is true) at `pos`, ASCII case-insensitive.
/// Returns the byte offset immediately after the tag body (before the trailing separator).
fn match_renderer_tag_at(
    bytes: &[u8],
    pos: usize,
    allow_12: bool,
    allow_vulkan: bool,
) -> Option<usize> {
    let rest = bytes.get(pos..)?;
    let first = rest.first()?.to_ascii_lowercase();
    let tag_len = match first {
        b'd' => {
            let after_prefix = match rest.get(1)?.to_ascii_lowercase() {
                b'x' => 2,
                b'3' if rest.get(2)?.eq_ignore_ascii_case(&b'd') => 3,
                _ => return None,
            };
            let ver = rest.get(after_prefix..)?;
            match *ver.first()? {
                b'9' => after_prefix + 1,
                b'1' => match *ver.get(1)? {
                    b'0' | b'1' => after_prefix + 2,
                    b'2' if allow_12 => after_prefix + 2,
                    _ => return None,
                },
                _ => return None,
            }
        }
        b'v' if allow_vulkan => {
            if rest
                .get(..6)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"vulkan"))
            {
                6
            } else if rest.get(1).is_some_and(|b| b.eq_ignore_ascii_case(&b'k')) {
                2
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let end = pos + tag_len;
    if end == bytes.len() || bytes.get(end).is_some_and(|&b| is_lang_sep(b)) {
        Some(end)
    } else {
        None
    }
}

/// Whether `name` contains an old renderer tag (`dx`/`d3d` 9, 10, or 11) before
/// end-of-string or a separator (` `, `_`, `.`, `-`), ASCII case-insensitive.
fn has_old_renderer_tag(name: &str) -> bool {
    let bytes = name.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if (b == b'd' || b == b'D') && match_renderer_tag_at(bytes, i, false, false).is_some() {
            return true;
        }
    }
    false
}

/// Finds the leftmost renderer tag in `bytes[from..]` matching
/// `(?i)[ _.-]?((dx|d3d)(9|10|11|12)|vulkan|vk)($|[ _.-])`.
/// Returns `(start, end)` covering the optional leading separator and the trailing
/// separator (when present).
fn find_renderer_tag(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    for (offset, &b) in bytes.get(from..)?.iter().enumerate() {
        if !matches!(b, b'd' | b'D' | b'v' | b'V') {
            continue;
        }
        let i = from + offset;
        if let Some(tag_end) = match_renderer_tag_at(bytes, i, true, true) {
            let start = if i > from && bytes.get(i - 1).is_some_and(|&prev| is_lang_sep(prev)) {
                i - 1
            } else {
                i
            };
            let end = if tag_end < bytes.len() {
                tag_end + 1
            } else {
                tag_end
            };
            return Some((start, end));
        }
    }
    None
}

/// `name` with each renderer tag taken out (its trailing separator kept).
fn without_tags(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut from = 0;
    let Some((mut start, mut end)) = find_renderer_tag(bytes, from) else {
        return name.to_owned();
    };
    let mut out = String::with_capacity(name.len());
    loop {
        if let Some(part) = name.get(from..start) {
            out.push_str(part);
        }
        // The match ends with the separator after the tag, or at the end of the name
        // (a tag never ends in a separator character).
        if let Some(&last) = end.checked_sub(1).and_then(|idx| bytes.get(idx))
            && is_lang_sep(last)
        {
            out.push(last as char);
        }
        from = end;
        match find_renderer_tag(bytes, from) {
            Some(next) => {
                start = next.0;
                end = next.1;
            }
            None => break,
        }
    }
    if let Some(tail) = name.get(from..) {
        out.push_str(tail);
    }
    out
}

/// The game's main program, or None if the folder has none.
pub fn find(folder: &Path) -> Option<PathBuf> {
    let (exes, data_dirs) = executables_with_data(folder);
    choose_ranked(folder, &exes, None, Some(&data_dirs))
}

/// Like `find`, preferring a non-excluded program targeted by a Desktop or Start Menu
/// shortcut when `shortcuts` contains normalized `.exe` paths.
pub fn find_with_shortcuts(folder: &Path, shortcuts: Option<&HashSet<String>>) -> Option<PathBuf> {
    let (exes, data_dirs) = executables_with_data(folder);
    choose_ranked(folder, &exes, shortcuts, Some(&data_dirs))
}

/// Every program in `folder` that could be the game, the likeliest first (the one
/// `find` picks), for picking another by hand.
pub fn programs(folder: &Path) -> Vec<PathBuf> {
    let (exes, data_dirs) = executables_with_data(folder);
    rank(folder, &exes, None, Some(&data_dirs))
        .into_iter()
        .map(|c| c.path)
        .collect()
}

/// Non-tool, non-excluded `.exe` files directly in `folder` (depth 1), best first.
pub fn root_programs(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut root_exes = Vec::new();
    let mut data_dirs = HashSet::new();
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            record_data_dir(&mut data_dirs, folder, &e.file_name());
        } else if ft.is_file()
            && Path::new(&e.file_name())
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
        {
            root_exes.push(e.path());
        }
    }
    rank(folder, &root_exes, None, Some(&data_dirs))
        .into_iter()
        .filter(|c| !c.tool)
        .map(|c| c.path)
        .collect()
}

mod name;
use name::{names_folder_key, push_words_into, record_data_dir};

/// Strips `(v1.2)` and `[GOG]` style tags from a folder name.
pub fn clean_name(folder: &str) -> String {
    let mut out = String::with_capacity(folder.len());
    let mut depth: usize = 0;
    let mut pending_space = false;
    for c in folder.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' if depth > 0 => depth -= 1,
            c if depth == 0 => {
                if c.is_whitespace() {
                    if !out.is_empty() {
                        pending_space = true;
                    }
                } else {
                    if pending_space {
                        out.push(' ');
                        pending_space = false;
                    }
                    out.push(c);
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        folder.to_string()
    } else {
        out
    }
}

/// Whether a program's name (`stem`, no ".exe") is its folder's: the same letters, the
/// folder's with more after them ("SomeGameClient"), or an abbreviation of them (each
/// letter in order, from the first: "SG2" for "Some Game II"). Build words
/// ("-Win64-Shipping") don't count.
#[cfg(test)]
fn names_folder(stem: &str, folder: &str) -> bool {
    let (mut folder_key, mut stem_buf, mut word_buf) =
        (String::new(), String::new(), String::new());
    push_words_into(&clean_name(folder), false, &mut folder_key, &mut word_buf);
    names_folder_key(stem, &folder_key, &mut stem_buf, &mut word_buf)
}

/// Maximum directory entries inspected when scanning a game root for executables.
const MAX_ENTRIES: usize = 20_000;

/// Every .exe up to MAX_DEPTH folders down, skipping folders that can't hold the game.
pub fn executables(folder: &Path) -> Vec<PathBuf> {
    executables_with_data(folder).0
}

fn executables_with_data(folder: &Path) -> (Vec<PathBuf>, HashSet<(PathBuf, String)>) {
    let mut out = Vec::new();
    let mut data_dirs = HashSet::new();
    let mut stack = vec![(folder.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return (out, data_dirs);
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                let name = e.file_name();
                record_data_dir(&mut data_dirs, &dir, &name);
                if depth < MAX_DEPTH && !is_not_game_dir(&name.to_string_lossy()) {
                    stack.push((e.path(), depth + 1));
                }
            } else if ft.is_file()
                && Path::new(&e.file_name())
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
            {
                out.push(e.path());
            }
        }
    }
    (out, data_dirs)
}

/// Which link a program came from, and whether its certificate table is whole.
#[derive(Clone, Copy)]
struct Build {
    machine: u16,
    stamp: u32,
    certificate: bool,
}

/// `exe`'s build, from its PE headers (`len` bytes long), or None if it isn't a PE file.
fn build(exe: &Path, len: u64) -> Option<Build> {
    let mut buf = [0u8; 4096];
    let mut file = fs::File::open(exe).ok()?;
    let mut filled = 0usize;
    while let Some(dst) = buf.get_mut(filled..) {
        if dst.is_empty() {
            break;
        }
        match file.read(dst) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let head = buf.get(..filled)?;
    let rd16 = |o: usize| {
        let s: [u8; 2] = head.get(o..o.checked_add(2)?)?.try_into().ok()?;
        Some(u16::from_le_bytes(s))
    };
    let rd32 = |o: usize| {
        let s: [u8; 4] = head.get(o..o.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_le_bytes(s))
    };
    let nt = usize::try_from(rd32(0x3c)?).ok()?;
    if rd16(0)? != 0x5a4d || rd32(nt)? != 0x4550 {
        return None;
    }
    let opt = nt.checked_add(24)?;
    let opt_size = usize::from(rd16(nt.checked_add(20)?)?);
    let opt_end = opt.checked_add(opt_size)?;
    let dirs = match rd16(opt)? {
        0x20b => opt.checked_add(112)?,
        0x10b => opt.checked_add(96)?,
        _ => return None,
    };
    // The fifth data directory names the certificate table by its file offset.
    // Ensure SizeOfOptionalHeader covers both NumberOfRvaAndSizes (dirs - 4..dirs)
    // and DataDirectory[4] (dirs + 32..dirs + 40).
    let certificate = dirs.checked_add(40).is_some_and(|end| end <= opt_end)
        && rd32(dirs.checked_sub(4)?)? > 4
        && {
            let (at, size) = (rd32(dirs.checked_add(32)?)?, rd32(dirs.checked_add(36)?)?);
            at >= 0x40
                && size > 0
                && u64::from(at)
                    .checked_add(u64::from(size))
                    .is_some_and(|end| end <= len)
        };
    Some(Build {
        machine: rd16(nt.checked_add(4)?)?,
        stamp: rd32(nt.checked_add(8)?)?,
        certificate,
    })
}

struct BinaryFlags {
    /// 64-bit PE binary, and no stub.
    x64: bool,
    unity: bool,
    old_renderer: bool,
    /// Named after the folder, and no stub.
    named: bool,
}

struct Candidate {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
    build: Option<Build>,
    /// Targeted by a Desktop or Start Menu shortcut.
    shortcut: bool,
    /// A copy of the same build beside it was changed after it shipped.
    superseded: bool,
    /// Lives under a `compat` / `compatibility` / `legacy` subdirectory.
    compat: bool,
    depth: usize,
    sort_key: String,
    dir: PathBuf,
    base: String,
    tool: bool,
    bin: BinaryFlags,
}

/// The rules over these programs of `folder`.
pub fn choose(folder: &Path, exes: &[PathBuf]) -> Option<PathBuf> {
    choose_ranked(folder, exes, None, None)
}

/// Like `choose`, preferring a non-excluded program targeted by `shortcuts`.
pub fn choose_with_shortcuts(
    folder: &Path,
    exes: &[PathBuf],
    shortcuts: Option<&HashSet<String>>,
) -> Option<PathBuf> {
    choose_ranked(folder, exes, shortcuts, None)
}

fn choose_ranked(
    folder: &Path,
    exes: &[PathBuf],
    shortcuts: Option<&HashSet<String>>,
    data_dirs: Option<&HashSet<(PathBuf, String)>>,
) -> Option<PathBuf> {
    let ranked = rank(folder, exes, shortcuts, data_dirs);
    let first = ranked.first()?;
    // Said only where these rules beat the importer's (largest wins), so a game's log
    // shows why its program isn't the biggest one in its folder.
    if let Some(largest) = ranked
        .iter()
        .filter(|c| c.bin.unity == first.bin.unity)
        .max_by_key(|c| c.size)
        && largest.path != first.path
    {
        let why = if first.shortcut && !largest.shortcut {
            "a Desktop or Start Menu shortcut points to it"
        } else if largest.superseded {
            "the same build as shipped; this copy was changed from it"
        } else if largest.tool {
            "named as a tool"
        } else if largest.compat && !first.compat {
            "in a compatibility or legacy folder"
        } else if first.bin.named && !largest.bin.named {
            "not named after the folder"
        } else if first.bin.x64 && !largest.bin.x64 {
            "32-bit; this copy is 64-bit"
        } else {
            "ranked ahead by the folder's rules"
        };
        eprintln!(
            "peerparty: library: {}: {} rather than the bigger {} ({why})",
            folder.display(),
            first.sort_key,
            largest.sort_key
        );
    }
    ranked.into_iter().next().map(|c| c.path)
}

/// Whether two executable sizes are close enough to be copies of the same build.
fn within_copy_window(a: u64, b: u64) -> bool {
    a.abs_diff(b).saturating_mul(COPY_SHARE) < a.max(b)
}

/// Whether reading the 4 KB PE header can affect ranking (non-stub `x64` check or
/// same-directory copy-comparison sibling within `COPY_SHARE`).
fn needs_pe_build(size: u64, biggest: u64, has_copy_sibling: bool) -> bool {
    size.saturating_mul(STUB_SHARE) >= biggest || has_copy_sibling
}

/// `choose`'s candidates, best first.
fn rank(
    folder: &Path,
    exes: &[PathBuf],
    shortcuts: Option<&HashSet<String>>,
    data_dirs: Option<&HashSet<(PathBuf, String)>>,
) -> Vec<Candidate> {
    let folder_name = folder
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let (mut folder_key, mut stem_buf, mut word_buf) =
        (String::new(), String::new(), String::new());
    push_words_into(
        &clean_name(&folder_name),
        false,
        &mut folder_key,
        &mut word_buf,
    );
    let mut surviving = Vec::new();
    for exe in exes {
        let Ok(rel) = exe.strip_prefix(folder) else {
            continue;
        };
        let Some(file) = rel.file_name().map(|f| f.to_string_lossy()) else {
            continue;
        };
        if is_main_not(&file) {
            continue;
        }
        let mut dir_depth = 0usize;
        let mut excluded = false;
        let mut compat = false;
        if let Some(parent) = rel.parent() {
            for comp in parent.components() {
                if let std::path::Component::Normal(os) = comp {
                    dir_depth += 1;
                    if dir_depth > MAX_DEPTH {
                        excluded = true;
                        break;
                    }
                    let d = os.to_string_lossy();
                    if is_not_game_dir(&d) {
                        excluded = true;
                        break;
                    }
                    if is_compat_dir(&d) {
                        compat = true;
                    }
                }
            }
        }
        if excluded {
            continue;
        }
        let Ok(meta) = fs::metadata(exe) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let sort_key = rel.to_string_lossy().replace('\\', "/").to_lowercase();
        surviving.push((exe, dir_depth + 1, sort_key, meta, compat));
    }
    let mut candidates = Vec::with_capacity(surviving.len());
    for (exe, depth, sort_key, meta, compat) in surviving {
        let dir = exe.parent().unwrap_or(folder).to_path_buf();
        let stem = exe
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let shortcut = shortcuts.is_some_and(|s| !s.is_empty() && s.contains(&norm_path(exe)));
        let unity = match data_dirs {
            Some(dirs) => dirs.contains(&(dir.clone(), stem.to_ascii_lowercase())),
            None => dir.join(format!("{stem}_Data")).is_dir(),
        };
        candidates.push(Candidate {
            path: exe.clone(),
            size: meta.len(),
            modified: meta.modified().ok(),
            build: None,
            shortcut,
            superseded: false,
            compat,
            depth,
            sort_key,
            base: without_tags(&stem).to_lowercase(),
            tool: is_tool(&stem),
            bin: BinaryFlags {
                x64: false,
                unity,
                old_renderer: has_old_renderer_tag(&stem),
                named: names_folder_key(&stem, &folder_key, &mut stem_buf, &mut word_buf),
            },
            dir,
        });
    }
    let keep: Vec<bool> = candidates
        .iter()
        .map(|c| {
            !(c.bin.old_renderer
                && !c.shortcut
                && candidates
                    .iter()
                    .any(|o| o.dir == c.dir && o.base == c.base && !o.bin.old_renderer))
        })
        .collect();
    let mut candidates: Vec<Candidate> = candidates
        .into_iter()
        .zip(keep)
        .filter_map(|(c, k)| k.then_some(c))
        .collect();
    // A Unity game's program first (the importer drops the rest; they stay here, after
    // it, to be picked by hand).
    let unity = candidates.iter().any(|c| c.bin.unity);
    let biggest = candidates
        .iter()
        .filter(|c| !c.tool && c.bin.unity == unity)
        .map(|c| c.size)
        .max()
        .unwrap_or(0);
    if candidates.len() > 1 {
        let read_flags: Vec<bool> = candidates
            .iter()
            .map(|c| {
                let has_copy_sibling = candidates.iter().any(|o| {
                    o.path != c.path && o.dir == c.dir && within_copy_window(c.size, o.size)
                });
                needs_pe_build(c.size, biggest, has_copy_sibling)
            })
            .collect();
        for (c, should_read) in candidates.iter_mut().zip(read_flags) {
            if should_read {
                let b = build(&c.path, c.size);
                c.build = b;
                c.bin.x64 = b.is_some_and(|b| b.machine == IMAGE_FILE_MACHINE_AMD64);
            }
        }
    }
    let superseded: Vec<bool> = candidates
        .iter()
        .map(|c| candidates.iter().any(|o| changed_copy_of(o, c)))
        .collect();
    for (c, s) in candidates.iter_mut().zip(superseded) {
        c.superseded = s;
    }
    for c in &mut candidates {
        let non_stub = c.size.saturating_mul(STUB_SHARE) >= biggest;
        c.bin.named &= non_stub;
        c.bin.x64 &= non_stub;
    }
    candidates.sort_by(|a, b| {
        a.tool
            .cmp(&b.tool)
            .then(b.shortcut.cmp(&a.shortcut))
            .then(b.bin.unity.cmp(&a.bin.unity))
            .then(a.superseded.cmp(&b.superseded))
            .then(a.compat.cmp(&b.compat))
            .then(b.bin.named.cmp(&a.bin.named))
            .then(b.bin.x64.cmp(&a.bin.x64))
            .then(b.size.cmp(&a.size))
            .then(a.depth.cmp(&b.depth))
            .then(a.sort_key.cmp(&b.sort_key))
    });
    candidates
}

/// Whether `copy` is `of` (another program in its folder, from the same link) changed
/// after it shipped.
fn changed_copy_of(copy: &Candidate, of: &Candidate) -> bool {
    let (Some(a), Some(b)) = (copy.build, of.build) else {
        return false;
    };
    if copy.path == of.path
        || copy.dir != of.dir
        || a.stamp == 0
        || (a.machine, a.stamp) != (b.machine, b.stamp)
        || copy.size.abs_diff(of.size).saturating_mul(COPY_SHARE) >= copy.size.max(of.size)
    {
        return false;
    }
    if a.certificate != b.certificate {
        return b.certificate;
    }
    matches!((copy.modified, of.modified), (Some(c), Some(o)) if c > o)
}

#[cfg(test)]
mod equiv_tests;
#[cfg(test)]
mod tests;
