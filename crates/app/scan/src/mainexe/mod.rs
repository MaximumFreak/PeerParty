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
use std::sync::LazyLock;
use std::time::SystemTime;

use crate::lnk::norm_path;
use peerparty_ui_kit::pattern::Pattern;

/// Maximum directory depth searched below a game root for candidate executables.
pub const MAX_DEPTH: usize = 6;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;

/// Programs that are never the game. Whole names, case ignored, no ".exe".
const UTILITY_NAMES: &[&str] = &[
    r"unins\d*",
    r"uninstall.*",
    r".*crash[ _-]?(handler|report|pad|uploader|sender|dump|rpt).*",
    r"dxsetup",
    r"dxwebsetup",
    r"dsetup",
    r"vc_?redist.*",
    r"vcredist.*",
    r"dotnet.*",
    r"ndp\d.*",
    r"netfx.*",
    r"windowsdesktop-runtime.*",
    r"physx.*",
    r"oalinst",
    r"ue[345]?prereqsetup.*",
    r"easyanticheat_(eos_)?setup",
    r"7z.*",
    r"dosbox.*",
];

/// Never the main program of an installed game, on top of UTILITY_NAMES.
const MAIN_NOT_EXTRA: &[&str] = &[
    r"(.*[ _-])?(setup|installer)([ _-].*)?",
    r"(.*[ _-])?(updater|patcher)(64)?",
    r".*redist.*",
    r"directx.*",
    r"visualc.*",
    r"xnafx.*",
    r"crs-.*",
    r".*breakpad.*",
    r".*language[ ._-]?(changer|select(or)?|setup).*",
    r".*selector",
    r".*webhelper.*",
    r".*subprocess.*",
    r".*overlay.*",
    r".*injector.*",
    r".*bootstrap.*",
    r".*mod ?manager.*",
    r".*artbook.*",
    r"pbsvc.*",
    r"eacoreserver",
    r"eaproxyinstaller",
    r"eaappinstaller.*",
    r"activationui",
    r"cleanup",
    r"touchup",
    r"battle\.net-setup.*",
    r"blizzardbrowser",
    r"ubisoftgamelauncher.*",
    r"ubisoftconnectinstaller.*",
    r"uplaybrowser",
    r"installermessage",
    r"patchprogress",
    r"dxwnd.*",
    r"gamingrepair.*",
    r"netimguiserver",
    r"cdb",
];

/// Folders whose programs are never the game.
const REDIST_DIRS: &[&str] = &[
    r"_?commonredist",
    r"redist",
    r"redistributables?",
    r"_redist",
    r"_?redsit",
    r"directx",
    r"vcredist",
    r"vc_?redist",
    r"dotnet",
    r"\.net",
    r"physx",
    r"prerequisites",
    r"prereqs?",
    r"support",
    r"__installer",
    r"installers?",
    r"_installer",
    r"__macosx",
    r"artbook",
    r"gamingrepair",
];

/// Subdirectories holding fallback compatibility or legacy builds; ranked after normal
/// builds rather than excluded, so a sibling `x64/` build beats `compat/` instead of
/// losing alphabetically.
const COMPAT_DIRS: &[&str] = &[r"compat(ibility)?", r"legacy"];

/// Programs that come with a game and aren't it. Whole names, case ignored, no ".exe";
/// ranked last rather than left out, since a game's own name may end in one of these.
const TOOL_NAMES: &[&str] = &[
    r".*(editor|toolkit|tools?|packager|packer|unpacker|modkit|devkit|sdk|uploader|converter|compiler|configurator|config|settings|benchmark|server)([ _-]?(64|32|x64|x86))?",
    r".*(map|level|world)[ _-]?(maker|builder)([ _-]?(64|32|x64|x86))?",
];

/// Words of a program's name that say how it was built, not what it is.
const BUILD_WORDS: &[&str] = &[
    "win64", "win32", "x64", "x86", "64", "32", "shipping", "release", "final",
];

/// A stub (a launcher that starts the real program) is smaller than this share of the
/// biggest program, so naming the folder doesn't make it the game.
const STUB_SHARE: u64 = 4;

/// Two copies of one build differ in size by less than this share of the bigger, so a
/// program and its tool linked in the same second aren't taken for copies.
const COPY_SHARE: u64 = 8;

const RENDERER_TAGS: &[&str] = &[r"(dx|d3d)(9|10|11|12)", r"vulkan", r"vk"];
const OLD_RENDERER_TAGS: &[&str] = &[r"(dx|d3d)(9|10|11)"];

fn whole(names: &[&[&str]], suffix: &str) -> Pattern {
    let all: Vec<&str> = names.iter().flat_map(|n| n.iter().copied()).collect();
    Pattern::new(&format!("(?i)^({}){suffix}$", all.join("|")))
}

/// A renderer tag at the end of a name or before a separator. (The C# original uses a
/// lookahead for the separator; here it's matched and put back, `without_tags`.)
fn tag(tags: &[&str]) -> Pattern {
    Pattern::new(&format!(
        r"(?i)[ _.-]?({})(?P<sep>$|[ _.-])",
        tags.join("|")
    ))
}

/// `name` with each renderer tag taken out (its separator kept).
fn without_tags(tags: &Pattern, name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut from = 0;
    while let Some((start, end)) = tags.find(name, from) {
        out.push_str(&name[from..start]);
        // The match ends with the separator after the tag, or at the end of the name
        // (a tag never ends in a separator character).
        let last = name.as_bytes()[end - 1];
        if b" _.-".contains(&last) {
            out.push(last as char);
        }
        from = end;
    }
    out.push_str(&name[from..]);
    out
}

static MAIN_NOT: LazyLock<Pattern> =
    LazyLock::new(|| whole(&[UTILITY_NAMES, MAIN_NOT_EXTRA], r"\.exe"));
static TOOL: LazyLock<Pattern> = LazyLock::new(|| whole(&[TOOL_NAMES], ""));
static NOT_GAME_DIR: LazyLock<Pattern> = LazyLock::new(|| whole(&[REDIST_DIRS], ""));
static COMPAT_DIR: LazyLock<Pattern> = LazyLock::new(|| whole(&[COMPAT_DIRS], ""));
static RENDERER_TAG: LazyLock<Pattern> = LazyLock::new(|| tag(RENDERER_TAGS));
static OLD_RENDERER_TAG: LazyLock<Pattern> = LazyLock::new(|| tag(OLD_RENDERER_TAGS));

/// The game's main program, or None if the folder has none.
pub fn find(folder: &Path) -> Option<PathBuf> {
    choose(folder, &executables(folder))
}

/// Like `find`, preferring a non-excluded program targeted by a Desktop or Start Menu
/// shortcut when `shortcuts` contains normalized `.exe` paths.
pub fn find_with_shortcuts(folder: &Path, shortcuts: Option<&HashSet<String>>) -> Option<PathBuf> {
    choose_with_shortcuts(folder, &executables(folder), shortcuts)
}

/// Every program in `folder` that could be the game, the likeliest first (the one
/// `find` picks), for picking another by hand.
pub fn programs(folder: &Path) -> Vec<PathBuf> {
    rank(folder, &executables(folder), None)
        .into_iter()
        .map(|c| c.path)
        .collect()
}

/// Non-tool, non-excluded `.exe` files directly in `folder` (depth 1), best first.
pub fn root_programs(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let root_exes: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
        .collect();
    rank(folder, &root_exes, None)
        .into_iter()
        .filter(|c| !c.tool)
        .map(|c| c.path)
        .collect()
}

/// A name's words for matching: lower case, letters and digits only, a roman numeral
/// as its number ("Some Game II" is some, game, 2).
fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let w = w.to_lowercase();
            const ROMAN: &[&str] = &["ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x"];
            match ROMAN.iter().position(|r| *r == w) {
                Some(i) => (i + 2).to_string(),
                None => w,
            }
        })
        .collect()
}

/// Whether a program's name (`stem`, no ".exe") is its folder's: the same letters, the
/// folder's with more after them ("SomeGameClient"), or an abbreviation of them (each
/// letter in order, from the first: "SG2" for "Some Game II"). Build words
/// ("-Win64-Shipping") don't count.
fn names_folder(stem: &str, folder: &str) -> bool {
    let folder: String = words(&crate::scan::clean_name(folder)).concat();
    let stem: String = words(stem)
        .into_iter()
        .filter(|w| !BUILD_WORDS.contains(&w.as_str()))
        .collect();
    if stem.chars().count() < 2 || folder.is_empty() {
        return false;
    }
    if stem.starts_with(&folder) {
        return true;
    }
    if stem.chars().next() != folder.chars().next() {
        return false;
    }
    let mut rest = folder.chars();
    stem.chars().all(|c| rest.any(|f| f == c))
}

/// Every .exe up to MAX_DEPTH folders down, skipping folders that can't hold the game.
pub fn executables(folder: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(folder.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                let name = e.file_name().to_string_lossy().to_string();
                if depth < MAX_DEPTH && !NOT_GAME_DIR.is_match(&name) {
                    stack.push((path, depth + 1));
                }
            } else if path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
            {
                out.push(path);
            }
        }
    }
    out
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
    let mut head = Vec::with_capacity(4096);
    fs::File::open(exe)
        .ok()?
        .take(4096)
        .read_to_end(&mut head)
        .ok()?;
    let rd16 = |o: usize| {
        o.checked_add(2)
            .and_then(|end| head.get(o..end))
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let rd32 = |o: usize| {
        o.checked_add(4)
            .and_then(|end| head.get(o..end))
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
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
            size > 0 && u64::from(at) + u64::from(size) <= len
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
    choose_with_shortcuts(folder, exes, None)
}

/// Like `choose`, preferring a non-excluded program targeted by `shortcuts`.
pub fn choose_with_shortcuts(
    folder: &Path,
    exes: &[PathBuf],
    shortcuts: Option<&HashSet<String>>,
) -> Option<PathBuf> {
    let ranked = rank(folder, exes, shortcuts);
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

/// `choose`'s candidates, best first.
fn rank(folder: &Path, exes: &[PathBuf], shortcuts: Option<&HashSet<String>>) -> Vec<Candidate> {
    let folder_name = folder
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let mut candidates = Vec::new();
    for exe in exes {
        let Ok(rel) = exe.strip_prefix(folder) else {
            continue;
        };
        let parts: Vec<String> = rel
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let Some((file, dirs)) = parts.split_last() else {
            continue;
        };
        if dirs.len() > MAX_DEPTH
            || dirs.iter().any(|d| NOT_GAME_DIR.is_match(d))
            || MAIN_NOT.is_match(file)
        {
            continue;
        }
        let Ok(meta) = fs::metadata(exe) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let dir = exe.parent().unwrap_or(folder).to_path_buf();
        let stem = exe
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let b = build(exe, meta.len());
        let shortcut = shortcuts.is_some_and(|s| !s.is_empty() && s.contains(&norm_path(exe)));
        candidates.push(Candidate {
            path: exe.clone(),
            size: meta.len(),
            modified: meta.modified().ok(),
            build: b,
            shortcut,
            superseded: false,
            compat: dirs.iter().any(|d| COMPAT_DIR.is_match(d)),
            depth: parts.len(),
            sort_key: parts.join("/").to_lowercase(),
            base: without_tags(&RENDERER_TAG, &stem).to_lowercase(),
            tool: TOOL.is_match(&stem),
            bin: BinaryFlags {
                x64: b.is_some_and(|b| b.machine == IMAGE_FILE_MACHINE_AMD64),
                unity: dir.join(format!("{stem}_Data")).is_dir(),
                old_renderer: OLD_RENDERER_TAG.is_match(&stem),
                named: names_folder(&stem, &folder_name),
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
    let superseded: Vec<bool> = candidates
        .iter()
        .map(|c| candidates.iter().any(|o| changed_copy_of(o, c)))
        .collect();
    for (c, s) in candidates.iter_mut().zip(superseded) {
        c.superseded = s;
    }
    // A Unity game's program first (the importer drops the rest; they stay here, after
    // it, to be picked by hand).
    let unity = candidates.iter().any(|c| c.bin.unity);
    let biggest = candidates
        .iter()
        .filter(|c| !c.tool && c.bin.unity == unity)
        .map(|c| c.size)
        .max()
        .unwrap_or(0);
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
mod tests;
