//! Following a launcher into the game it starts. Microsoft Store (GDK) games start
//! `GameLaunchHelper.exe`, which starts the real game; PeerParty is injected into the
//! helper (launcher/src/packaged.rs) and, from there, into each process the helper
//! creates: `CreateProcessInternalW` (what CreateProcessW, -A and -AsUser all reach) gets
//! CREATE_SUSPENDED added, the hook DLL is queued to load on the child's main thread (an
//! early-bird APC, as the launcher does), and the child resumes unless the caller asked
//! for it suspended.
//!
//! On in packaged processes (the helper and what it starts), following only programs
//! inside the game's own package: the helper also starts Microsoft's GamingServicesUI
//! for sign-in, which is left alone. In a game started from a folder, the launcher names
//! the game's install folder (`PEERPARTY_GAME_ROOT`, launcher/src/gameroot.rs), and a
//! program started from inside it is followed, as long as the process starting it hasn't
//! become the game itself (loaded a game SDK): a starter (Unreal's `<Game>.exe`
//! bootstrap, a Unity or .NET launcher, any `Launcher.exe` beside the game) passes the
//! hook on, a game starting a helper of its own doesn't. Before a game SDK loads, a
//! program unpacked into the user's temp folder (self-extracting wrappers such as
//! IExpress, 7-Zip/WinRAR SFX, or single-file bundles) is also followed. Never followed:
//! anything else outside that folder, crash reporters, Epic's helper, anti-cheat starters
//! (the game refuses anti-cheat anyway) and installers of redistributables (`never_followed`).
//! Without a folder from the launcher, Unreal's layout still marks its starter (`unreal_root`).
//! With `PEERPARTY_FOLLOW=1` (any game) every child is followed. In the helper the hook
//! does nothing else: no pipe to the launcher, no LAN.
//!
//! The pipe to the launcher (the overlay) goes to the process that turns out to be the
//! game. A followed child doesn't connect at once: the parent makes an event named for
//! the child's pid (`Local\peerparty-follow-<pid>`), and the child signals it once it
//! loads a game SDK, shows a window of a game's size, or its parent has gone. Then the
//! parent lets the launcher go (ipc.rs `hand_over`) and the child connects. A starter
//! that starts nothing that turns into the game keeps the pipe.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use retour::GenericDetour;

use crate::log;
use crate::sys::hook::with_lock;
use crate::sys::pe::Export;
use crate::sys::win::wide;

type CreateInternal = unsafe extern "system" fn(
    usize,
    *const u16,
    *mut u16,
    usize,
    usize,
    i32,
    u32,
    usize,
    *const u16,
    usize,
    *mut ProcessInformation,
    usize,
) -> i32;

static CREATE: OnceLock<GenericDetour<CreateInternal>> = OnceLock::new();

/// The grant events made for followed children, by pid, until their claim is answered.
static GRANTS: peerparty_core::sync::Mutex<Vec<(u32, usize)>> =
    peerparty_core::sync::Mutex::new(Vec::new());
/// Whether a child's claim to be the game was granted (the first one only).
static GRANTED: AtomicBool = AtomicBool::new(false);
/// Whether this process itself was started by a followed starter (`claim_later`).
static FOLLOWED: AtomicBool = AtomicBool::new(false);

/// True when this process was launched by a starter that passed PeerParty on.
pub fn was_followed() -> bool {
    FOLLOWED.load(Ordering::Acquire)
}

#[repr(C)]
pub struct ProcessInformation {
    process: usize,
    thread: usize,
    pid: u32,
    tid: u32,
}

const CREATE_SUSPENDED: u32 = 0x4;
const DETACHED_PROCESS: u32 = 0x8;
const CREATE_NEW_CONSOLE: u32 = 0x10;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x400;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The flags a split-screen copy (`split`) starts a program with, when they change: a
/// console program started from a process without a console (`has_console`) gets a new
/// console window, in Windows Terminal on Windows 11, over the session's window, where it
/// only hides the panes. CREATE_NO_WINDOW gives it its console without the window (and is
/// ignored for a program that isn't a console one). A program that asked for a console of
/// its own (CREATE_NEW_CONSOLE) or for none (DETACHED_PROCESS) is started as it asked, and
/// one started from a process with a console shares that console, window or not.
fn hidden_console(flags: u32, split: bool, has_console: bool) -> Option<u32> {
    (split
        && !has_console
        && flags & (CREATE_NEW_CONSOLE | DETACHED_PROCESS | CREATE_NO_WINDOW) == 0)
        .then_some(flags | CREATE_NO_WINDOW)
}

/// Whether this process has a console (shown or not).
fn has_console() -> bool {
    let mut pid = 0u32;
    unsafe { windows_sys::Win32::System::Console::GetConsoleProcessList(&mut pid, 1) != 0 }
}

/// Whether the program `path` is a console one (its PE Subsystem is
/// IMAGE_SUBSYSTEM_WINDOWS_CUI), when its file can be read.
fn console_program(path: &str) -> Option<bool> {
    use std::io::Read;
    let mut head = Vec::with_capacity(1024);
    std::fs::File::open(path.trim_matches('"'))
        .ok()?
        .take(1024)
        .read_to_end(&mut head)
        .ok()?;
    console_subsystem(&head)
}

/// Whether a PE file starting with `head` is a console program.
fn console_subsystem(head: &[u8]) -> Option<bool> {
    let rd16 = |o: usize| head.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let nt = head
        .get(0x3c..0x40)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))? as usize;
    if rd16(0)? != 0x5a4d || head.get(nt..nt.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    // Subsystem sits at the same offset in PE32 and PE32+ optional headers.
    Some(rd16(nt.checked_add(24 + 68)?)? == 3)
}

/// What a child's log line adds when it was started without a console window.
fn console_note(image: &str) -> &'static str {
    match console_program(image) {
        Some(true) => {
            "; a console program: its console has no window (one would cover the split-screen session's window)"
        }
        Some(false) => "",
        None => {
            "; if it's a console program, its console has no window (one would cover the split-screen session's window)"
        }
    }
}

/// Says in a split-screen copy's log whether it's a console program, and so whether the
/// launcher started it with its console's window hidden (launcher launch.rs).
pub fn note_own_console() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if console_program(&exe.to_string_lossy()) == Some(true) {
        log!(
            "child: {} is a console program: {} (in split screen a console window would cover the session's window, and closing it would close the game)",
            exe.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            if has_console() {
                "its console has no window (the launcher started it so)"
            } else {
                "it has no console"
            }
        );
    }
}

/// An environment block, as CreateProcess takes it.
enum Block {
    Wide(Vec<u16>),
    Ansi(Vec<u8>),
}

/// Whether an environment entry ("NAME=value") is one of PeerParty's.
fn is_ours<T: Copy + Into<u32>>(entry: &[T]) -> bool {
    const PREFIX: &[u8] = b"PEERPARTY_";
    entry.len() >= PREFIX.len()
        && entry
            .iter()
            .zip(PREFIX)
            .all(|(&c, &p)| c.into() < 128 && (c.into() as u8).to_ascii_uppercase() == p)
}

/// PeerParty variables stripped when spawning a companion server child: UI, overlay
/// IPC, split-screen viewport/capture/input/GPU/CPU caps, and variables replaced
/// explicitly for the companion (`PEERPARTY_DEDICATED`, `PEERPARTY_GAME`,
/// `PEERPARTY_COMPANION_OF`). Launcher-only UI variables (`PEERPARTY_UI_SCALE`,
/// `PEERPARTY_COUCH`) are not read by the hook and are intentionally left out.
const COMPANION_STRIP: &[&str] = &[
    peerparty_protocol::env::PIPE,
    peerparty_protocol::env::IPC,
    peerparty_protocol::env::FRAME,
    peerparty_protocol::env::DRAW,
    peerparty_protocol::env::VOICE,
    peerparty_protocol::env::VOICE_AEC,
    peerparty_protocol::env::INSTANCE,
    peerparty_protocol::env::INPUT_SHM,
    peerparty_protocol::env::VRAM_SHARE,
    peerparty_protocol::env::CPU_CORES,
    peerparty_protocol::env::SCREEN_OFF,
    peerparty_protocol::env::COMPOSITOR,
    peerparty_protocol::env::DXVK,
    peerparty_protocol::env::D3D9ON12,
    peerparty_protocol::env::DMABUF_SOCK,
    peerparty_protocol::env::VK_LAYER,
    peerparty_protocol::env::GL_LAYER,
    peerparty_protocol::env::GL_SKIP_SWAP,
    peerparty_protocol::env::VK_VIRTUAL_SWAPCHAIN,
    peerparty_protocol::env::DXGI_VIRTUAL_SWAPCHAIN,
    peerparty_protocol::env::PAD_STANDBY,
    peerparty_protocol::env::SAVE_WATCH,
    peerparty_protocol::env::COPY_SAVES,
    peerparty_protocol::env::PUBLIC,
    peerparty_protocol::env::PUBLIC_PORT,
    peerparty_protocol::env::INET_PORT,
    peerparty_protocol::env::FOLLOW,
    peerparty_protocol::env::DEDICATED,
    peerparty_protocol::env::GAME,
    peerparty_protocol::env::COMPANION_OF,
];

/// Whether an environment entry ("NAME=value") has a name in `COMPANION_STRIP`.
fn is_companion_strip<T: Copy + Into<u32>>(entry: &[T]) -> bool {
    let eq = entry
        .iter()
        .position(|&c| c.into() == b'=' as u32)
        .unwrap_or(entry.len());
    let name = &entry[..eq];
    COMPANION_STRIP.iter().any(|&strip| {
        name.len() == strip.len()
            && name
                .iter()
                .zip(strip.bytes())
                .all(|(&c, s)| c.into() < 128 && (c.into() as u8).to_ascii_uppercase() == s)
    })
}

/// Copies an environment block without `COMPANION_STRIP` entries and appends `extras`,
/// encoding each `KEY=VALUE` pair via `push`.
///
/// # Safety
/// `block` points at a whole environment block ending in an empty entry.
/// Case-insensitive ASCII/Unicode key sort for Win32 environment blocks (`CreateProcessW`
/// expects entries sorted alphabetically by variable name).
fn env_key_upper<T: Copy + Into<u32>>(entry: &[T]) -> Vec<u32> {
    let eq = entry
        .iter()
        .position(|&c| c.into() == b'=' as u32)
        .unwrap_or(entry.len());
    entry[..eq]
        .iter()
        .map(|&c| {
            let u = c.into();
            if u < 128 {
                (u as u8).to_ascii_uppercase() as u32
            } else {
                u
            }
        })
        .collect()
}

unsafe fn companion_block<T: Copy + Into<u32> + From<u8>>(
    block: *const T,
    extras: &[(&str, String)],
    push: impl Fn(&str, &mut Vec<T>),
) -> Vec<T> {
    let mut entries: Vec<Vec<T>> = Vec::new();
    let mut at = block;
    loop {
        let len = (0..)
            .take_while(|&i| unsafe { *at.add(i) }.into() != 0)
            .count();
        if len == 0 {
            break;
        }
        let entry = unsafe { std::slice::from_raw_parts(at, len) };
        if !is_companion_strip(entry) {
            entries.push(entry.to_vec());
        }
        at = unsafe { at.add(len + 1) };
    }
    for (k, v) in extras {
        let mut line = Vec::new();
        push(k, &mut line);
        line.push(T::from(b'='));
        push(v, &mut line);
        entries.push(line);
    }
    entries.sort_by_key(|a| env_key_upper(a));
    let mut out = Vec::new();
    for entry in entries {
        out.extend_from_slice(&entry);
        out.push(T::from(0));
    }
    if out.is_empty() {
        out.push(T::from(0));
    }
    out.push(T::from(0));
    out
}

/// The environment a companion server child gets: the caller's (or this process's)
/// environment without split-screen/IPC vars, plus `extras`.
fn companion_env(env: usize, unicode: bool, extras: &[(&str, String)]) -> Option<Block> {
    use windows_sys::Win32::System::Environment::{
        FreeEnvironmentStringsW, GetEnvironmentStringsW,
    };
    let push_wide = |s: &str, out: &mut Vec<u16>| out.extend(s.encode_utf16());
    let push_ansi = |s: &str, out: &mut Vec<u8>| out.extend_from_slice(s.as_bytes());
    if env != 0 {
        return Some(if unicode {
            Block::Wide(unsafe { companion_block(env as *const u16, extras, push_wide) })
        } else {
            Block::Ansi(unsafe { companion_block(env as *const u8, extras, push_ansi) })
        });
    }
    let own = unsafe { GetEnvironmentStringsW() };
    if own.is_null() {
        return None;
    }
    let block = unsafe { companion_block(own as *const u16, extras, push_wide) };
    unsafe { FreeEnvironmentStringsW(own) };
    Some(Block::Wide(block))
}

/// The entries of a block that ends in an empty one, without PeerParty's; None when it
/// has none of PeerParty's (it can go as it is).
///
/// # Safety
/// `block` points at a whole environment block.
unsafe fn filter_block<T: Copy + Into<u32>>(block: *const T) -> Option<Vec<T>> {
    let mut out = Vec::new();
    let mut dropped = false;
    let mut at = block;
    loop {
        let len = (0..)
            .take_while(|&i| unsafe { *at.add(i) }.into() != 0)
            .count();
        if len == 0 {
            break;
        }
        let entry = unsafe { std::slice::from_raw_parts(at, len) };
        if is_ours(entry) {
            dropped = true;
        } else {
            out.extend_from_slice(entry);
            out.push(unsafe { *at.add(len) });
        }
        at = unsafe { at.add(len + 1) };
    }
    // The block's end: an empty entry (two NULs for an empty block).
    let nul = unsafe { *at };
    if out.is_empty() {
        out.push(nul);
    }
    out.push(nul);
    dropped.then_some(out)
}

/// The environment a child left alone gets: the one it was given (wide or ANSI), else
/// this process's, without PeerParty's variables. None: nothing to take out.
fn scrubbed_env(env: usize, unicode: bool) -> Option<Block> {
    use windows_sys::Win32::System::Environment::{
        FreeEnvironmentStringsW, GetEnvironmentStringsW,
    };
    if env != 0 {
        return if unicode {
            unsafe { filter_block(env as *const u16) }.map(Block::Wide)
        } else {
            unsafe { filter_block(env as *const u8) }.map(Block::Ansi)
        };
    }
    let own = unsafe { GetEnvironmentStringsW() };
    if own.is_null() {
        return None;
    }
    let block = unsafe { filter_block(own as *const u16) };
    unsafe { FreeEnvironmentStringsW(own) };
    block.map(Block::Wide)
}

fn follow_all() -> bool {
    crate::config::HookConfig::global().follow
}

/// Whether this process's children get the hook.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        is_helper()
            || follow_all()
            || !package_roots().is_empty()
            || game_root().is_some()
            || unreal_root().is_some()
    })
}

/// A folder as the comparisons here want it: lower case, backslashes, a trailing one,
/// no `\\?\` prefix.
fn norm_dir(s: &str) -> Option<String> {
    let mut s = norm_path(s);
    if s.is_empty() {
        return None;
    }
    if !s.ends_with('\\') {
        s.push('\\');
    }
    Some(s)
}

fn norm_path(s: &str) -> String {
    let s = s
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_ascii_lowercase();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else {
        s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
    };
    let (prefix, rest) = if let Some(after) = s.strip_prefix(r"\\") {
        let mut parts = after.split('\\').filter(|c| !c.is_empty());
        match (parts.next(), parts.next()) {
            (Some(srv), Some(share)) => {
                let tail: Vec<&str> = parts.collect();
                (format!(r"\\{srv}\{share}"), tail)
            }
            _ => return s,
        }
    } else if s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        (
            s[..2].to_string(),
            s[2..].split('\\').filter(|c| !c.is_empty()).collect(),
        )
    } else {
        (
            String::new(),
            s.split('\\').filter(|c| !c.is_empty()).collect(),
        )
    };
    let rooted = !prefix.is_empty() || s.starts_with('\\');
    let mut stack: Vec<&str> = Vec::with_capacity(rest.len());
    for comp in rest {
        match comp {
            "." => {}
            ".." => {
                if stack.last().is_some_and(|&last| last != "..") {
                    stack.pop();
                } else if !rooted {
                    stack.push("..");
                }
            }
            c => stack.push(c),
        }
    }
    if prefix.is_empty() {
        if rooted {
            format!(r"\{}", stack.join(r"\"))
        } else {
            stack.join(r"\")
        }
    } else if stack.is_empty() {
        format!(r"{prefix}\")
    } else {
        format!(r"{prefix}\{}", stack.join(r"\"))
    }
}

/// The game's install folder, as the launcher found it (`PEERPARTY_GAME_ROOT`).
fn game_root() -> Option<&'static str> {
    static ROOT: OnceLock<Option<String>> = OnceLock::new();
    ROOT.get_or_init(|| {
        crate::config::HookConfig::global()
            .game_root
            .as_deref()
            .and_then(norm_dir)
    })
    .as_deref()
}

/// Set once this process loads a game SDK: it is the game, so what it starts from then
/// on (a server, a tool) isn't followed, and a followed child may take the pipe.
static SDK_SEEN: AtomicBool = AtomicBool::new(false);

/// Whether a game SDK loaded in this process (so it is the game).
pub fn sdk_seen() -> bool {
    SDK_SEEN.load(Ordering::Relaxed)
}

/// Whether this process may still turn out to be only the game's starter: no game SDK
/// here, and a program it started (and peerparty followed) hasn't yet said whether it
/// is the game.
pub fn starter_pending() -> bool {
    !sdk_seen() && !crate::sys::lock(&GRANTS).is_empty()
}

/// A game SDK loaded here (watch.rs).
pub fn sdk_loaded(name: &str) {
    if !SDK_SEEN.swap(true, Ordering::Relaxed) && enabled() && !follow_all() && !is_helper() {
        log!(
            "child: {name} is a game SDK, so this process is the game; programs it starts from now on aren't followed"
        );
    }
}

/// The install folder, lower case with a trailing backslash, when this process is
/// Unreal's starter (see `is_unreal_starter_dir`).
fn unreal_root() -> Option<&'static str> {
    static ROOT: OnceLock<Option<String>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        if !is_unreal_starter_dir(dir) {
            return None;
        }
        let mut s = dir
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('/', "\\");
        if !s.ends_with('\\') {
            s.push('\\');
        }
        log!(
            "child: {} is Unreal's starter; the game it starts gets peerparty",
            exe.display()
        );
        Some(s)
    })
    .as_deref()
}

/// Whether `dir` is an Unreal game's install folder holding its starter: an `Engine`
/// folder beside a `<Project>\Binaries\<Platform>\` folder with a `*-Shipping.exe` in
/// it. The game itself lives in that Binaries folder, so it never matches this.
fn is_unreal_starter_dir(dir: &std::path::Path) -> bool {
    if !dir.join("Engine").is_dir() {
        return false;
    }
    let Ok(projects) = std::fs::read_dir(dir) else {
        return false;
    };
    projects
        .flatten()
        .filter(|p| p.path().is_dir())
        .any(|project| {
            let Ok(platforms) = std::fs::read_dir(project.path().join("Binaries")) else {
                return false;
            };
            platforms.flatten().any(|platform| {
                let Ok(files) = std::fs::read_dir(platform.path()) else {
                    return false;
                };
                files.flatten().any(|f| {
                    f.file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .ends_with("-shipping.exe")
                })
            })
        })
}

/// Whether this process only launches the game (GameLaunchHelper): nothing but child
/// following runs in it.
pub fn is_helper() -> bool {
    static HELPER: OnceLock<bool> = OnceLock::new();
    *HELPER.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
            })
            .is_some_and(|n| n == "gamelaunchhelper.exe")
    })
}

/// Where this process's package is installed, lower case with a trailing backslash:
/// the package's path as Windows reports it, and the folder of the helper or starter
/// (`C:\Program Files\WindowsApps\<package>\`; an Xbox app install shows through there).
/// Empty for a process without package identity, and under Wine, which installs no
/// packages (its package functions are stubs; wine.rs).
fn package_roots() -> &'static [String] {
    static ROOTS: OnceLock<Vec<String>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        if crate::sys::wine::is_wine() {
            return Vec::new();
        }
        let k32: Vec<u16> = "kernel32.dll".encode_utf16().chain(Some(0)).collect();
        let Some(f) = (unsafe {
            GetProcAddress(
                GetModuleHandleW(k32.as_ptr()),
                c"GetCurrentPackagePath".as_ptr().cast(),
            )
        }) else {
            return Vec::new();
        };
        let get: unsafe extern "system" fn(*mut u32, *mut u16) -> i32 =
            unsafe { std::mem::transmute(f) };
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        if unsafe { get(&mut len, buf.as_mut_ptr()) } != 0 {
            return Vec::new();
        }
        let norm = |s: String| {
            let mut s = s.to_ascii_lowercase().replace('/', "\\");
            if !s.ends_with('\\') {
                s.push('\\');
            }
            s
        };
        let mut roots = vec![norm(String::from_utf16_lossy(
            &buf[..len.saturating_sub(1) as usize],
        ))];
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
        {
            let dir = norm(dir);
            if !roots.iter().any(|r| dir.starts_with(r.as_str())) {
                roots.push(dir);
            }
        }
        roots
    })
}

/// A NUL-terminated UTF-16 string of any length up to 32K units (command lines are
/// often longer than read::wstr allows).
fn long_wstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while n < 32768 && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// The program a CreateProcess call starts: its application name, or what Windows reads
/// from its command line (`program_of`), in `dir` when relative.
fn image_of(app: *const u16, cmd: *const u16, dir: *const u16) -> String {
    let a = long_wstr(app);
    if !a.is_empty() {
        return full_image(&a, dir);
    }
    program_of(&long_wstr(cmd), &|candidate: &str| {
        let full = full_image(candidate, dir);
        let p = std::path::Path::new(&full);
        p.is_file() || (p.extension().is_none() && p.with_extension("exe").is_file())
    })
    .map(|p| full_image(&p, dir))
    .unwrap_or_default()
}

/// The program a command line starts, as CreateProcess reads one without an application
/// name: a quoted first word as it is; unquoted, the shortest run of its first words
/// (split at spaces and tabs) that names a file (`exists`), so `C:\Program Files\Game\
/// game.exe -x` is the game, not `C:\Program`. Else the first word. `.exe` is added
/// to a name without an extension, as Windows does.
fn program_of(line: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let line = line.trim_start_matches([' ', '\t']);
    if let Some(rest) = line.strip_prefix('"') {
        let p = rest.split('"').next().unwrap_or("");
        return (!p.is_empty()).then(|| with_exe(p));
    }
    let mut first = None;
    for (i, c) in line
        .char_indices()
        .chain(std::iter::once((line.len(), ' ')))
    {
        if c == ' ' || c == '\t' {
            let candidate = &line[..i];
            if candidate.is_empty() {
                continue;
            }
            first.get_or_insert(candidate);
            if exists(candidate) {
                return Some(with_exe(candidate));
            }
        }
    }
    first.map(with_exe)
}

fn with_exe(p: &str) -> String {
    if std::path::Path::new(p).extension().is_none() {
        format!("{p}.exe")
    } else {
        p.to_string()
    }
}

/// Programs a game starts beside itself that are never the game: crash reporters and
/// Epic's helper. Following one gave it the overlay (a game can start its crash
/// reporter before it has a window), and some games end themselves when their crash
/// reporter is interfered with.
const NOT_GAMES: [&str; 17] = [
    "crashreportclient",
    "unitycrashhandler",
    "crashpad_handler",
    "epiconlineservices",
    "crashreporter",
    "crashsender",
    "crashhandler",
    "crashrpt",
    "bssndrpt",
    "bugsplat",
    "sentry_",
    "werfault",
    "steamerrorreporter",
    "backtrace",
    "bugreporter",
    "errorreporter",
    "minidump",
];

/// Programs that only show a page or a store inside a game (embedded browsers, store
/// and launcher helpers): a window of theirs can be game-sized, so following one could
/// hand it the overlay.
const HELPERS: [&str; 10] = [
    "cefsharp.browsersubprocess",
    "cefprocess",
    "qtwebengineprocess",
    "msedgewebview2",
    "steamwebhelper",
    "upc.exe",
    "uplaywebcore",
    "ubisoftconnect",
    "eaconnect",
    "eabackgroundservice",
];

/// Anti-cheat starters: the game refuses anti-cheat (watch.rs), and touching these is
/// what gets a player flagged.
const ANTICHEAT: [&str; 14] = [
    "start_protected_game",
    "easyanticheat",
    "eac_launcher",
    "battleye",
    "beservice",
    "beclient",
    "eac_",
    "gameguard",
    "gamemon",
    "xigncode",
    "xxd-",
    "vgc.exe",
    "vgtray",
    "ace-",
];

/// Installers of what a game needs (run on its first start by some stores and
/// starters), and uninstallers.
const INSTALLERS: [&str; 16] = [
    "vcredist",
    "vc_redist",
    "dxsetup",
    "dxwebsetup",
    "dotnetfx",
    "ndp4",
    "windowsdesktop-runtime",
    "dotnet-runtime",
    "physx",
    "oalinst",
    "ue4prereqsetup",
    "ue5prereqsetup",
    "ueprereqsetup",
    "ue3redist",
    "unins",
    "setup",
];

/// Folders inside a game's that hold installers or anti-cheat, never the game.
const NOT_GAME_DIRS: [&str; 12] = [
    "\\_commonredist\\",
    "\\redist\\",
    "\\redistributables\\",
    "\\directx\\",
    "\\prerequisites\\",
    "\\prereqs\\",
    "\\__installer\\",
    "\\easyanticheat\\",
    "\\battleye\\",
    "\\gameguard\\",
    "\\xigncode\\",
    "\\crashreporter\\",
];

/// Why a program is never followed, whatever folder it is in. `path` is `norm_path`'s.
fn never_followed(path: &str) -> Option<&'static str> {
    let file = path.rsplit('\\').next().unwrap_or(path);
    if NOT_GAMES.iter().any(|n| file.starts_with(n)) {
        return Some("a crash reporter or Epic's helper");
    }
    if HELPERS.iter().any(|n| file.starts_with(n)) {
        return Some("a browser or store helper");
    }
    if ANTICHEAT.iter().any(|n| file.starts_with(n)) || file.ends_with("_be.exe") {
        return Some("anti-cheat");
    }
    if INSTALLERS.iter().any(|n| file.starts_with(n)) {
        return Some("an installer");
    }
    if NOT_GAME_DIRS.iter().any(|d| path.contains(d)) {
        return Some("in a folder of installers or anti-cheat");
    }
    None
}

/// How a followed child process relates to this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Follow {
    /// A starter launching the real game: the child may claim the overlay and LAN slot.
    HandOver,
    /// A running game launching a sidecar server (e.g. TerrariaServer.exe): the parent
    /// keeps the overlay, split-screen pane, and player slot while the child joins the
    /// same LAN mesh as a dedicated companion server.
    CompanionServer,
}

/// Command-line flags indicating a game is re-executing its own binary as a server.
const SERVER_ARGS: &[&str] = &[
    "-server",
    "--server",
    "-dedicated",
    "--dedicated",
    "-headless",
    "--headless",
    "-batchmode",
    "-nographics",
];

/// Whether `cmdline` contains a standalone server-mode flag.
fn has_server_arg(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|tok| {
        let t = tok.trim_matches('"').to_ascii_lowercase();
        SERVER_ARGS.contains(&t.as_str())
    })
}

/// Whether `path` (normalized) is a companion server child: either its exe name looks
/// like a dedicated server (`net::server_exe`, e.g. `TerrariaServer.exe`), or the game
/// is re-executing its own binary with server-mode flags.
fn is_companion_server(path: &str, cmdline: &str, self_path: Option<&str>) -> bool {
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file.strip_suffix(".exe").unwrap_or(file);
    if crate::net::server_exe(stem) != crate::net::ServerExe::No {
        return true;
    }
    self_path.is_some_and(|me| me == path) && has_server_arg(cmdline)
}

/// Expands Windows 8.3 short path components (`~1`) via `GetLongPathNameW` without
/// opening file handles through `CreateFileW` (which could re-enter save file hooks).
fn long_path_name(s: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let src = wide(s);
    let need = unsafe { GetLongPathNameW(src.as_ptr(), std::ptr::null_mut(), 0) } as usize;
    if need == 0 || need > 32768 {
        return None;
    }
    let mut buf = vec![0u16; need];
    let got =
        unsafe { GetLongPathNameW(src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if got == 0 || got >= buf.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..got]))
}

/// Normalizes a candidate temp folder and rejects paths too broad to treat as temp
/// (relative paths, drive/UNC roots, `%WINDIR%`/`%SystemRoot%`, or bare `%USERPROFILE%`,
/// which `GetTempPathW` falls back to when `TEMP`/`TMP` are unset).
fn safe_temp_dir(path: &str, windir: Option<&str>, userprofile: Option<&str>) -> Option<String> {
    let dir = norm_dir(path)?;
    let is_deep_drive = dir.len() > 3
        && dir.as_bytes()[0].is_ascii_alphabetic()
        && dir.as_bytes()[1] == b':'
        && dir.as_bytes()[2] == b'\\';
    let is_deep_unc = dir
        .strip_prefix(r"\\")
        .is_some_and(|rest| rest.split('\\').filter(|c| !c.is_empty()).count() >= 3);
    if !is_deep_drive && !is_deep_unc {
        return None;
    }
    if windir.and_then(norm_dir).is_some_and(|w| dir == w) {
        return None;
    }
    if userprofile.and_then(norm_dir).is_some_and(|u| dir == u) {
        return None;
    }
    Some(dir)
}

/// The user's temp folder(s), lower case with a trailing backslash: self-extracting
/// game wrappers (IExpress, 7-Zip/WinRAR SFX, PyInstaller, .NET single-file, etc.)
/// unpack the real game executable into a temp folder before starting it. Both raw
/// and long-path forms are kept so 8.3 short paths match long paths.
fn temp_roots() -> &'static [String] {
    static ROOTS: OnceLock<Vec<String>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let windir = std::env::var("SystemRoot")
            .or_else(|_| std::env::var("WINDIR"))
            .ok();
        let userprofile = std::env::var("USERPROFILE").ok();
        let mut out = Vec::new();
        let mut push = |raw: String| {
            if let Some(d) = safe_temp_dir(&raw, windir.as_deref(), userprofile.as_deref())
                && !out.contains(&d)
            {
                out.push(d);
            }
            if let Some(long) = long_path_name(&raw)
                && let Some(d) = safe_temp_dir(&long, windir.as_deref(), userprofile.as_deref())
                && !out.contains(&d)
            {
                out.push(d);
            }
        };
        push(std::env::temp_dir().to_string_lossy().into_owned());
        for var in ["TEMP", "TMP"] {
            if let Ok(v) = std::env::var(var) {
                push(v);
            }
        }
        out
    })
}

/// Whether a child started as `image` gets the hook, and if not, why.
fn follow_verdict(image: &str, cmdline: &str) -> Result<Follow, &'static str> {
    let mut path = norm_path(image);
    // Resolve 8.3 short names (common in IExpress and older SFX wrappers) so both
    // `never_followed` and folder prefix checks see the real path.
    if path.contains('~')
        && let Some(long) = long_path_name(image.trim().trim_matches('"'))
    {
        path = norm_path(&long);
    }
    if is_peerparty(
        &path,
        crate::config::HookConfig::global()
            .exe
            .as_deref()
            .map(norm_path)
            .as_deref(),
    ) {
        return Err("PeerParty itself");
    }
    let self_path = std::env::current_exe()
        .ok()
        .map(|p| norm_path(&p.to_string_lossy()));
    verdict(
        &path,
        cmdline,
        self_path.as_deref(),
        follow_all(),
        package_roots(),
        game_root().or(unreal_root()),
        temp_roots(),
        SDK_SEEN.load(Ordering::Relaxed),
    )
}

/// PeerParty's own program (the launcher's `PEERPARTY_EXE`, or any `peerparty.exe`): its
/// `--attach` helper, started from here for a child of the other bitness, mustn't be
/// followed in turn. `path` and `exe` are `norm_path`'s.
fn is_peerparty(path: &str, exe: Option<&str>) -> bool {
    exe.is_some_and(|e| e == path) || path.rsplit('\\').next() == Some("peerparty.exe")
}

#[allow(clippy::too_many_arguments)]
fn verdict(
    path: &str,
    cmdline: &str,
    self_path: Option<&str>,
    all: bool,
    packages: &[String],
    root: Option<&str>,
    temps: &[String],
    sdk_seen: bool,
) -> Result<Follow, &'static str> {
    if let Some(why) = never_followed(path) {
        return Err(why);
    }
    let mode = if sdk_seen && is_companion_server(path, cmdline, self_path) {
        Follow::CompanionServer
    } else {
        Follow::HandOver
    };
    if all {
        return Ok(mode);
    }
    if packages.iter().any(|r| path.starts_with(r.as_str())) {
        return Ok(mode);
    }
    let in_temp = temps.iter().any(|t| path.starts_with(t.as_str()));
    match root {
        Some(root) if path.starts_with(root) => {
            if !sdk_seen {
                Ok(Follow::HandOver)
            } else if mode == Follow::CompanionServer {
                Ok(Follow::CompanionServer)
            } else {
                Err("this process is the game (a game SDK loaded), so what it starts isn't")
            }
        }
        Some(_) if in_temp => {
            if !sdk_seen {
                Ok(Follow::HandOver)
            } else {
                Err("this process is the game (a game SDK loaded), so what it starts isn't")
            }
        }
        Some(_) => Err("outside the game's folder"),
        None if !packages.is_empty() && in_temp => {
            if !sdk_seen {
                Ok(Follow::HandOver)
            } else {
                Err("this process is the game (a game SDK loaded), so what it starts isn't")
            }
        }
        None => Err("not part of the game"),
    }
}

/// The program a CreateProcess call starts, as a full path where it can be: a relative
/// one is the starting folder's (or ours).
fn full_image(image: &str, dir: *const u16) -> String {
    let p = std::path::Path::new(image.trim_matches('"'));
    if p.is_absolute() || image.starts_with(r"\\") {
        return image.to_string();
    }
    // Where CreateProcess looks for a relative name: this program's folder, then the
    // current folder (the child's `dir` isn't searched, but is the best guess left).
    let bases: Vec<std::path::PathBuf> = [
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.to_path_buf())),
        std::env::current_dir().ok(),
        Some(long_wstr(dir))
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from),
    ]
    .into_iter()
    .flatten()
    .collect();
    let found = bases
        .iter()
        .map(|b| b.join(p))
        .find(|f| f.is_file() || (f.extension().is_none() && f.with_extension("exe").is_file()));
    match found.or_else(|| bases.last().map(|b| b.join(p))) {
        Some(f) => f.to_string_lossy().into_owned(),
        None => image.to_string(),
    }
}
/// The event a parent makes for a child it followed; the child signals it when it turns
/// out to be the game.
fn follow_event(pid: u32) -> Vec<u16> {
    wide(&format!("Local\\peerparty-follow-{pid}"))
}

/// The event a parent sets for a child whose claim it granted: the child connects to the
/// launcher only then (or once the parent is gone), so of two children that both look
/// like the game, only the first gets the overlay.
fn grant_event(pid: u32) -> Vec<u16> {
    wide(&format!("Local\\peerparty-follow-{pid}-go"))
}

/// In the parent, before the child `pid` runs: the event it signals once it is the game
/// (and its grant, `grant_event`, made with it).
fn make_follow_event(pid: u32) -> Option<usize> {
    let grant = unsafe {
        windows_sys::Win32::System::Threading::CreateEventW(
            std::ptr::null(),
            1,
            0,
            grant_event(pid).as_ptr(),
        )
    };
    if grant.is_null() {
        log!(
            "child: no grant event for pid {pid}: {}",
            std::io::Error::last_os_error()
        );
        return None;
    }
    crate::sys::lock(&GRANTS).push((pid, grant as usize));
    let event = unsafe {
        windows_sys::Win32::System::Threading::CreateEventW(
            std::ptr::null(),
            1,
            0,
            follow_event(pid).as_ptr(),
        )
    };
    if event.is_null() {
        log!(
            "child: no hand-over event for pid {pid}: {}",
            std::io::Error::last_os_error()
        );
        // Nothing will hand over to this child, so nothing would ever take its grant
        // back: left listed, a starter would look pending for the whole run.
        crate::sys::lock(&GRANTS).retain(|&(p, _)| p != pid);
        unsafe { windows_sys::Win32::Foundation::CloseHandle(grant) };
        return None;
    }
    Some(event as usize)
}

/// In the parent: once the child `pid` signals `event` (it is the game), let the
/// launcher's pipe go to it. A child that ends without becoming the game ends the wait.
fn hand_over_when_claimed(event: usize, process: usize, pid: u32, image: &str) {
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, INFINITE, WaitForMultipleObjects,
    };
    // Our own handle to the child: the caller may close the one CreateProcess gave it.
    let mut child: HANDLE = std::ptr::null_mut();
    let me = unsafe { GetCurrentProcess() };
    let dup = unsafe {
        DuplicateHandle(
            me,
            process as _,
            me,
            &mut child,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let child = if dup { child as usize } else { 0 };
    let image = image.to_string();
    let _ = std::thread::Builder::new().name("peerparty-follow".into()).spawn(move || {
        let handles: Vec<HANDLE> = [event, child].into_iter().filter(|&h| h != 0).map(|h| h as HANDLE).collect();
        let claimed = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE) } == 0;
        let grant = {
            let mut g = crate::sys::lock(&GRANTS);
            let at = g.iter().position(|(p, _)| *p == pid);
            at.map(|i| g.remove(i).1)
        };
        if claimed {
            // Once: a second program that looks like the game too doesn't take the
            // overlay from the first.
            if GRANTED.swap(true, Ordering::SeqCst) || crate::ipc::handed_over() {
                log!("child: {image} (pid {pid}) looks like the game too, but the overlay went to another program already");
            } else {
                log!("child: {image} (pid {pid}) is the game: the launcher goes to it");
                give_up_lan();
                // Its frames aren't the game's: the game's copy of the hook shares its own
                // into the same ring once it's told to (the session sends it again).
                if crate::video::capture::enabled() {
                    log!("child: this starter's frames stop going to the split-screen window");
                    crate::video::set_capture(false, None, None, None, false);
                }
                crate::ipc::hand_over();
                if let Some(g) = grant {
                    unsafe { windows_sys::Win32::System::Threading::SetEvent(g as _) };
                }
            }
        }
        for h in handles.into_iter().chain(grant.map(|g| g as HANDLE)) {
            unsafe { CloseHandle(h) };
        }
    });
}

/// A starter that started its LAN before the game it started said it is the game (it
/// waited long enough to take itself for the game: a menu before the game starts, with
/// internet play set up) lets it go: its player slot goes to the game, which waits for
/// it (core's `take_slot_from`), and its peers see it leave.
fn give_up_lan() {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    // A starter that loaded a game SDK itself still holds its slot, which the game waits
    // for: it goes all the same, as the game is the other program now.
    let sdk = if sdk_seen() {
        " (it loaded a game SDK, but the game is the program it started)"
    } else {
        ""
    };
    log!("child: this starter's LAN goes, so the game it started is this PC's player{sdk}");
    lan.release_port_maps();
    lan.shutdown();
    lan.release_slot();
}

/// The process that started this one, opened to wait on (None if it is gone already).
fn parent_process() -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_SYNCHRONIZE,
    };
    #[repr(C)]
    struct BasicInfo {
        exit_status: isize,
        peb: usize,
        affinity: usize,
        priority: isize,
        pid: usize,
        parent: usize,
    }
    let ntdll = unsafe { GetModuleHandleW(wide("ntdll.dll").as_ptr()) };
    let f = unsafe { GetProcAddress(ntdll, c"NtQueryInformationProcess".as_ptr().cast()) }?;
    let query: unsafe extern "system" fn(isize, u32, *mut BasicInfo, u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(f) };
    let mut info: BasicInfo = unsafe { std::mem::zeroed() };
    if unsafe {
        query(
            GetCurrentProcess() as isize,
            0,
            &mut info,
            std::mem::size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    } != 0
    {
        return None;
    }
    // Query rights too: `claim_later` asks the handle for the parent's id, and
    // GetProcessId answers 0 on a handle that can only be waited on.
    use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
    let mut h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            info.parent as u32,
        )
    };
    if h.is_null() {
        h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, info.parent as u32) };
    }
    (!h.is_null()).then_some(h as usize)
}

/// The smallest window taken for a game's: 640x360, or half a split-screen pane when
/// that is smaller (a game kept in a quarter of an 800-line screen is 400 lines tall).
fn game_window_min(pane: Option<(u32, u32)>) -> (i32, i32) {
    let (w, h) = pane.map_or((640, 360), |(w, h)| ((w / 2).min(640), (h / 2).min(360)));
    (w.max(1) as i32, h.max(1) as i32)
}

/// Whether this process shows a window the size of a game's (not a splash or a tray
/// helper's).
fn game_window() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    };
    struct Look {
        min: (i32, i32),
        found: bool,
    }
    unsafe extern "system" fn each(w: HWND, look: LPARAM) -> i32 {
        let look = unsafe { &mut *(look as *mut Look) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(w, &mut pid) };
        if pid != std::process::id() || unsafe { IsWindowVisible(w) } == 0 {
            return 1;
        }
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if unsafe { GetWindowRect(w, &mut r) } != 0
            && r.right - r.left >= look.min.0
            && r.bottom - r.top >= look.min.1
        {
            look.found = true;
            return 0;
        }
        1
    }
    let mut look = Look {
        min: game_window_min(crate::window::virtual_size()),
        found: false,
    };
    unsafe { EnumWindows(Some(each), &mut look as *mut Look as LPARAM) };
    look.found
}

/// In a child a parent followed (it made our event): true, and the pipe to the launcher
/// waits until this process turns out to be the game (a game SDK, a game-sized window,
/// or the parent gone), then connects. False otherwise: connect now.
pub fn claim_later() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let event = unsafe {
        OpenEventW(
            EVENT_MODIFY_STATE,
            0,
            follow_event(std::process::id()).as_ptr(),
        )
    };
    if event.is_null() {
        return false;
    }
    FOLLOWED.store(true, Ordering::Release);
    let event = event as usize;
    let parent = parent_process();
    // A slot the starter holds is ours once this is the game (`give_up_lan` there).
    if let Some(p) = parent {
        let pid = unsafe { windows_sys::Win32::System::Threading::GetProcessId(p as _) };
        if pid != 0 {
            peerparty_core::take_slot_from(pid);
        }
    }
    log!(
        "child: started by a starter that passed peerparty on; the overlay comes here once this is the game"
    );
    let _ = std::thread::Builder::new()
        .name("peerparty-claim".into())
        .spawn(move || {
            let why = loop {
                // A program this one started took the pipe first: nothing to claim.
                if crate::ipc::handed_over() {
                    unsafe {
                        CloseHandle(event as _);
                        if let Some(p) = parent {
                            CloseHandle(p as _);
                        }
                    }
                    return;
                }
                if SDK_SEEN.load(Ordering::Relaxed) {
                    break "a game SDK loaded";
                }
                if game_window() {
                    break "it shows a game-sized window";
                }
                if parent.is_none_or(|p| unsafe { WaitForSingleObject(p as _, 0) } == 0) {
                    break "the program that started it has ended";
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            };
            log!("child: this is the game ({why}): asking for the launcher's pipe");
            // The parent's answer: its grant (no other program took the overlay first), or
            // its end (then nothing else holds the pipe).
            let grant =
                unsafe { OpenEventW(SYNCHRONIZE, 0, grant_event(std::process::id()).as_ptr()) };
            unsafe {
                SetEvent(event as _);
                CloseHandle(event as _);
            }
            let granted = match (grant.is_null(), parent) {
                (true, _) | (_, None) => true,
                (false, Some(p)) => {
                    let handles = [grant, p as _];
                    let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 10_000) };
                    r == 0 || r == 1
                }
            };
            unsafe {
                if !grant.is_null() {
                    CloseHandle(grant);
                }
                if let Some(p) = parent {
                    CloseHandle(p as _);
                }
            }
            if !granted {
                log!("child: the overlay went to another program; this one goes without it");
                return;
            }
            crate::ipc::start();
        });
    true
}

pub fn attach_kernelbase(exports: &[Export]) -> usize {
    let Some(e) = exports.iter().find(|e| e.name == "CreateProcessInternalW") else {
        log!("child: CreateProcessInternalW not exported");
        return 0;
    };
    with_lock(|| {
        let target: CreateInternal = unsafe { std::mem::transmute(e.addr) };
        match unsafe { GenericDetour::new(target, create_hook as CreateInternal) } {
            Ok(h) => {
                let _ = CREATE.set(h);
                usize::from(unsafe { CREATE.get().unwrap().enable() }.is_ok())
            }
            Err(err) => {
                log!("child: CreateProcessInternalW not hooked: {err}");
                0
            }
        }
    })
}

/// This DLL's own path (the child loads the same file).
fn own_path() -> Option<Vec<u16>> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut m = std::ptr::null_mut();
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            own_path as *const u16,
            &mut m,
        )
    };
    if ok == 0 {
        return None;
    }
    let mut cap = 1024usize;
    loop {
        let mut buf = vec![0u16; cap];
        let n = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            buf.truncate(n);
            buf.push(0);
            return Some(buf);
        }
        if cap >= 32768 {
            return None;
        }
        cap *= 2;
    }
}

/// Whether a process is 32-bit (under WOW64); None if Windows won't say.
fn is_x86(process: usize) -> Option<bool> {
    use windows_sys::Win32::System::Threading::IsWow64Process2;
    let (mut proc_machine, mut native) = (0u16, 0u16);
    if unsafe { IsWow64Process2(process as _, &mut proc_machine, &mut native) } == 0 {
        return None;
    }
    Some(proc_machine == 0x014c)
}

/// Has `peerparty.exe --attach` inject the hook into the suspended child (used for
/// cross-bitness children and 32-bit children needing an `xlive.dll` import bypass).
/// Always passes `--keep-suspended` so `create_hook` can set up hand-over before the
/// sole `ResumeThread`.
fn attach_from_outside(pi: &ProcessInformation) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = crate::config::HookConfig::global()
        .exe
        .clone()
        .ok_or("no PEERPARTY_EXE to attach to child")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "--attach",
        "-p",
        &pi.pid.to_string(),
        "-tid",
        &pi.tid.to_string(),
        "--keep-suspended",
    ]);
    // CREATE_NO_WINDOW.
    let status = cmd
        .creation_flags(0x0800_0000)
        .status()
        .map_err(|e| format!("running peerparty --attach: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("peerparty --attach failed ({status})"))
    }
}

/// Whether the PE32 image at `path` statically imports `target` (ASCII case-insensitive).
fn pe_imports_dll(path: &std::path::Path, target: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut dos = [0u8; 64];
    if f.read_exact(&mut dos).is_err() || u16::from_le_bytes([dos[0], dos[1]]) != 0x5A4D {
        return false;
    }
    let lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as u64;
    if lfanew > 0x10_0000 || f.seek(SeekFrom::Start(lfanew)).is_err() {
        return false;
    }
    // Signature (4) + COFF FileHeader (20) + PE32 OptionalHeader through DataDirectory[1] (112).
    let mut hdr = [0u8; 136];
    if f.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"PE\0\0" {
        return false;
    }
    let num_sections = u16::from_le_bytes([hdr[6], hdr[7]]) as usize;
    let opt_size = u16::from_le_bytes([hdr[20], hdr[21]]) as usize;
    let magic = u16::from_le_bytes([hdr[24], hdr[25]]);
    if magic != 0x010B || opt_size < 112 || num_sections == 0 || num_sections > 96 {
        return false;
    }
    let num_rva = u32::from_le_bytes([hdr[116], hdr[117], hdr[118], hdr[119]]);
    if num_rva < 2 {
        return false;
    }
    let import_rva = u32::from_le_bytes([hdr[128], hdr[129], hdr[130], hdr[131]]);
    if import_rva == 0 {
        return false;
    }
    let sec_off = match lfanew.checked_add(24 + opt_size as u64) {
        Some(o) => o,
        None => return false,
    };
    if f.seek(SeekFrom::Start(sec_off)).is_err() {
        return false;
    }
    let mut sec_buf = vec![0u8; num_sections * 40];
    if f.read_exact(&mut sec_buf).is_err() {
        return false;
    }
    let sections: Vec<(u32, u32, u32, u32)> = sec_buf
        .chunks_exact(40)
        .map(|s| {
            let vs = u32::from_le_bytes([s[8], s[9], s[10], s[11]]);
            let va = u32::from_le_bytes([s[12], s[13], s[14], s[15]]);
            let raw_size = u32::from_le_bytes([s[16], s[17], s[18], s[19]]);
            let raw_ptr = u32::from_le_bytes([s[20], s[21], s[22], s[23]]);
            (va, vs, raw_ptr, raw_size)
        })
        .collect();
    let rva_to_off = |rva: u32| -> Option<u64> {
        for &(va, vs, raw_ptr, raw_size) in &sections {
            let span = vs.max(raw_size);
            if rva >= va && rva < va.saturating_add(span) {
                let delta = rva - va;
                if delta < raw_size {
                    return Some(raw_ptr as u64 + delta as u64);
                }
            }
        }
        None
    };
    let Some(imp_off) = rva_to_off(import_rva) else {
        return false;
    };
    if f.seek(SeekFrom::Start(imp_off)).is_err() {
        return false;
    }
    let mut imp_buf = vec![0u8; 256 * 20];
    let n = f.read(&mut imp_buf).unwrap_or(0);
    let mut name_buf = [0u8; 64];
    for desc in imp_buf[..n].chunks_exact(20) {
        if desc.iter().all(|&b| b == 0) {
            break;
        }
        let name_rva = u32::from_le_bytes([desc[12], desc[13], desc[14], desc[15]]);
        if name_rva == 0 {
            break;
        }
        let Some(name_off) = rva_to_off(name_rva) else {
            continue;
        };
        if f.seek(SeekFrom::Start(name_off)).is_err() {
            continue;
        }
        let got = f.read(&mut name_buf).unwrap_or(0);
        let end = name_buf[..got].iter().position(|&b| b == 0).unwrap_or(got);
        if let Ok(dll) = std::str::from_utf8(&name_buf[..end]) {
            if dll.eq_ignore_ascii_case(target) {
                return true;
            }
        }
    }
    false
}

/// Whether a 32-bit child needs `peerparty --attach` to temporarily hide its static
/// `xlive.dll` import descriptor because no `xlive.dll` exists on disk.
fn needs_xlive_bypass(image: &str) -> bool {
    if !crate::gfwl::wanted() {
        return false;
    }
    let path = std::path::Path::new(image.trim_matches('"'));
    if path.parent().is_some_and(|d| d.join("xlive.dll").is_file()) {
        return false;
    }
    let sys_root =
        std::env::var_os("SystemRoot").unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    if std::path::Path::new(&sys_root)
        .join(r"SysWOW64\xlive.dll")
        .is_file()
    {
        return false;
    }
    if std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("xlive.dll").is_file()))
    {
        return false;
    }
    pe_imports_dll(path, "xlive.dll")
}

/// Queues `LoadLibraryW(<this DLL>)` on the suspended child's main thread (a child of
/// our own bitness), or has the launcher inject the hook (attach_from_outside).
fn inject(pi: &ProcessInformation, image: &str) -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx,
    };
    use windows_sys::Win32::System::Threading::QueueUserAPC;
    let child_x86 = is_x86(pi.process).ok_or("its bitness is unknown")?;
    if child_x86 != cfg!(target_arch = "x86") || (child_x86 && needs_xlive_bypass(image)) {
        return attach_from_outside(pi);
    }
    let path = own_path().ok_or("own path unknown")?;
    let bytes: Vec<u8> = path.iter().flat_map(|u| u.to_le_bytes()).collect();
    let remote = unsafe {
        VirtualAllocEx(
            pi.process as _,
            std::ptr::null(),
            bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote.is_null()
        || unsafe {
            WriteProcessMemory(
                pi.process as _,
                remote,
                bytes.as_ptr().cast(),
                bytes.len(),
                std::ptr::null_mut(),
            )
        } == 0
    {
        return Err(format!(
            "writing the path failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let k32: Vec<u16> = "kernel32.dll".encode_utf16().chain(Some(0)).collect();
    let load = unsafe {
        GetProcAddress(
            GetModuleHandleW(k32.as_ptr()),
            c"LoadLibraryW".as_ptr().cast(),
        )
    }
    .ok_or("no LoadLibraryW")?;
    let apc: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(load) };
    if unsafe { QueueUserAPC(Some(apc), pi.thread as _, remote as usize) } == 0 {
        return Err(format!(
            "QueueUserAPC failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_hook(
        token: usize,
        app: *const u16,
        cmd: *mut u16,
        pa: usize,
        ta: usize,
        inherit: i32,
        flags: u32,
        env: usize,
        dir: *const u16,
        si: usize,
        pi: *mut ProcessInformation,
        new_token: usize,
    ) -> i32 {
        let real = CREATE.get().unwrap();
        // A process started while one is being followed (`attach_from_outside` starts
        // `peerparty.exe --attach`) is just started.
        thread_local!(static INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if INSIDE.with(|i| i.replace(true)) {
            return unsafe { real.call(token, app, cmd, pa, ta, inherit, flags, env, dir, si, pi, new_token) };
        }
        struct Leave;
        impl Drop for Leave {
            fn drop(&mut self) {
                INSIDE.with(|i| i.set(false));
            }
        }
        let _leave = Leave;
        let image = image_of(app, cmd, dir);
        let cmdline = long_wstr(cmd);
        let (flags, console) = match hidden_console(flags, crate::window::wants_hooks(), has_console()) {
            Some(f) => (f, console_note(&image)),
            None => (flags, ""),
        };
        let mode = match follow_verdict(&image, &cmdline) {
            Ok(mode) => mode,
            Err(why) => {
                log!("child: {image} is left alone ({why}){console}");
                // A program left alone gets no PeerParty variables: they mean nothing to it, and
                // the room code and pipe name shouldn't travel on in a crash report's copy of its
                // environment. PeerParty's own program keeps them (its `--attach` needs them).
                let ours = is_peerparty(&norm_path(&image), crate::config::HookConfig::global().exe.as_deref().map(norm_path).as_deref());
                if !ours && let Some(block) = scrubbed_env(env, flags & CREATE_UNICODE_ENVIRONMENT != 0) {
                    let (env, flags) = match &block {
                        Block::Wide(b) => (b.as_ptr() as usize, flags | CREATE_UNICODE_ENVIRONMENT),
                        Block::Ansi(b) => (b.as_ptr() as usize, flags),
                    };
                    return unsafe { real.call(token, app, cmd, pa, ta, inherit, flags, env, dir, si, pi, new_token) };
                }
                return unsafe { real.call(token, app, cmd, pa, ta, inherit, flags, env, dir, si, pi, new_token) };
            }
        };
        let asked_suspended = flags & CREATE_SUSPENDED != 0;
        let companion_block = if mode == Follow::CompanionServer {
            let key = crate::net::game_key();
            let game = key.strip_prefix("exe:").unwrap_or(&key).to_string();
            let mut extras = vec![
                (peerparty_protocol::env::DEDICATED, "1".to_string()),
                (peerparty_protocol::env::GAME, game),
            ];
            let host = crate::config::HookConfig::global()
                .companion_of
                .clone()
                .or_else(|| crate::net::lan().map(|l| l.me().hex()));
            if let Some(host) = host {
                extras.push((peerparty_protocol::env::COMPANION_OF, host));
            }
            companion_env(env, flags & CREATE_UNICODE_ENVIRONMENT != 0, &extras)
        } else {
            None
        };
        let (child_env, child_flags) = match &companion_block {
            Some(Block::Wide(b)) => (b.as_ptr() as usize, flags | CREATE_UNICODE_ENVIRONMENT),
            Some(Block::Ansi(b)) => (b.as_ptr() as usize, flags),
            None => (env, flags),
        };
        let ok = unsafe { real.call(token, app, cmd, pa, ta, inherit, child_flags | CREATE_SUSPENDED, child_env, dir, si, pi, new_token) };
        if ok == 0 || pi.is_null() {
            return ok;
        }
        let info = unsafe { &*pi };
        // Made before the child can run (`--attach` may resume it). The helper has no pipe
        // to give (its game connects at once), and a companion server leaves the parent's
        // overlay and LAN session untouched.
        let event = (mode == Follow::HandOver && !is_helper() && crate::ipc::enabled())
            .then(|| make_follow_event(info.pid))
            .flatten();
        match inject(info, &image) {
            Ok(()) => {
                if mode == Follow::CompanionServer {
                    log!("child: peerparty goes into companion server {image} (pid {}){console}", info.pid);
                } else {
                    log!("child: peerparty goes into {image} (pid {}){console}", info.pid);
                }
                if let Some(event) = event {
                    hand_over_when_claimed(event, info.process, info.pid, &image);
                }
            }
            Err(e) => {
                if let Some(event) = event {
                    unsafe { windows_sys::Win32::Foundation::CloseHandle(event as _) };
                    // Nothing will claim its grant: left listed, this starter would look
                    // pending (`starter_pending`) for the whole run.
                    let grant = {
                        let mut g = crate::sys::lock(&GRANTS);
                        g.iter().position(|(p, _)| *p == info.pid).map(|i| g.remove(i).1)
                    };
                    if let Some(g) = grant {
                        unsafe { windows_sys::Win32::Foundation::CloseHandle(g as _) };
                    }
                }
                log!("child: {image} (pid {}) started without peerparty: {e} (flags {flags:#x}, token {token:#x}){console}", info.pid)
            }
        }
        if !asked_suspended {
            unsafe { windows_sys::Win32::System::Threading::ResumeThread(info.thread as _) };
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::{CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, CREATE_SUSPENDED, DETACHED_PROCESS};
    use super::{
        Follow, companion_block, console_program, console_subsystem, filter_block, game_window_min,
        has_server_arg, hidden_console, is_peerparty, is_unreal_starter_dir, norm_dir, norm_path,
        program_of, safe_temp_dir, verdict,
    };
    use std::fs;

    /// A split-screen copy without a console starts console programs without a window;
    /// one that asked for a console of its own, or none, and one outside split screen
    /// are started as they asked.
    #[test]
    fn a_split_screen_copys_consoles_have_no_window() {
        assert_eq!(
            hidden_console(CREATE_SUSPENDED, true, false),
            Some(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        );
        assert_eq!(hidden_console(0, false, false), None, "not split screen");
        assert_eq!(
            hidden_console(0, true, true),
            None,
            "it shares this process's console"
        );
        assert_eq!(hidden_console(CREATE_NEW_CONSOLE, true, false), None);
        assert_eq!(hidden_console(DETACHED_PROCESS, true, false), None);
        assert_eq!(
            hidden_console(CREATE_NO_WINDOW, true, false),
            None,
            "already without one"
        );
    }

    #[test]
    fn console_programs_are_told_from_windowed_ones() {
        // The test binary is a console program.
        assert_eq!(
            console_program(&std::env::current_exe().unwrap().to_string_lossy()),
            Some(true)
        );
        let mut pe = vec![0u8; 0x200];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x80 + 24 + 68..0x80 + 24 + 70].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(console_subsystem(&pe), Some(false), "a windowed program");
        pe[0x80 + 24 + 68] = 3;
        assert_eq!(console_subsystem(&pe), Some(true));
        assert_eq!(console_subsystem(&pe[..0x90]), None, "cut short");
        assert_eq!(console_subsystem(b"not a program"), None);
        pe[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            console_subsystem(&pe),
            None,
            "a header pointing past the file"
        );
        assert_eq!(console_program(r"C:\no such folder\game.exe"), None);
    }

    fn follows(image: &str, root: &str, sdk_seen: bool) -> bool {
        verdict(
            &norm_path(image),
            "",
            None,
            false,
            &[],
            norm_dir(root).as_deref(),
            &[],
            sdk_seen,
        )
        .is_ok()
    }

    /// A split-screen copy's window is its pane's size: a quarter of a small screen is
    /// still the game's.
    #[test]
    fn a_game_window_in_a_small_pane_is_the_games() {
        assert_eq!(game_window_min(None), (640, 360));
        assert_eq!(game_window_min(Some((1920, 1080))), (640, 360));
        assert_eq!(game_window_min(Some((640, 400))), (320, 200));
        assert_eq!(game_window_min(Some((0, 0))), (1, 1));
    }

    #[test]
    fn an_unquoted_command_line_is_read_as_windows_reads_it() {
        let game = r"C:\Program Files\Some Game\Game.exe";
        let exists = |c: &str| c == game;
        assert_eq!(
            program_of(r"C:\Program Files\Some Game\Game.exe -windowed", &exists).as_deref(),
            Some(game)
        );
        assert_eq!(
            program_of(r#""C:\Program Files\Some Game\Game.exe" -x"#, &|_| false).as_deref(),
            Some(game)
        );
        assert_eq!(
            program_of("  Game -x", &|_| false).as_deref(),
            Some("Game.exe"),
            "the first word, with .exe"
        );
        assert_eq!(
            program_of("Game.exe\t-x", &|_| false).as_deref(),
            Some("Game.exe")
        );
        assert_eq!(program_of("", &|_| false), None);
    }

    #[test]
    fn a_child_left_alone_gets_no_peerparty_variables() {
        let block: Vec<u16> = "A=1\0peerparty_room=PP1-x\0PEERPARTY_PIPE=p\0B=2\0\0"
            .encode_utf16()
            .collect();
        let out = unsafe { filter_block(block.as_ptr()) }.expect("ours were in it");
        assert_eq!(String::from_utf16(&out).unwrap(), "A=1\0B=2\0\0");
        let ansi = b"A=1\0B=2\0\0";
        assert!(
            unsafe { filter_block(ansi.as_ptr()) }.is_none(),
            "nothing to take out"
        );
        let only = b"PEERPARTY_ROOM=x\0\0";
        assert_eq!(unsafe { filter_block(only.as_ptr()) }.unwrap(), b"\0\0");
    }

    #[test]
    fn never_follows_peerparty_itself() {
        let exe = norm_path(r"C:\Tools\PeerParty\peerparty.exe");
        assert!(is_peerparty(&exe, Some(&exe)));
        assert!(is_peerparty(&norm_path(r"C:\Games\X\PeerParty.exe"), None));
        assert!(is_peerparty(
            &norm_path(r"C:\Tools\pp-renamed.exe"),
            Some(&norm_path(r"c:\tools\PP-renamed.exe"))
        ));
        assert!(!is_peerparty(
            &norm_path(r"C:\Games\X\game.exe"),
            Some(&exe)
        ));
    }

    #[test]
    fn follows_the_games_own_programs_only() {
        let root = r"D:\Games\Some Game";
        assert!(follows(
            r"D:\Games\Some Game\Binaries\Win64\Game-Win64-Shipping.exe",
            root,
            false
        ));
        assert!(follows(r"d:/games/some game/Game.exe", root, false));
        assert!(follows(r"\\?\D:\Games\Some Game\Game.exe", root, false));
        // Outside the folder, or a folder that only starts the same.
        assert!(!follows(r"D:\Games\Some Game 2\Game.exe", root, false));
        assert!(!follows(r"C:\Windows\System32\cmd.exe", root, false));
        // Once this process is the game, non-server tools aren't followed, while
        // companion servers (by exe name or same-exe server flags) are.
        assert!(!follows(r"D:\Games\Some Game\Tool.exe", root, true));
        assert_eq!(
            verdict(
                &norm_path(r"D:\Games\Some Game\TerrariaServer.exe"),
                "",
                None,
                false,
                &[],
                norm_dir(root).as_deref(),
                &[],
                true
            ),
            Ok(Follow::CompanionServer)
        );
        assert_eq!(
            verdict(
                &norm_path(r"D:\Games\Some Game\Server.exe"),
                "",
                None,
                false,
                &[],
                norm_dir(root).as_deref(),
                &[],
                true
            ),
            Ok(Follow::CompanionServer)
        );
        let me = norm_path(r"D:\Games\Some Game\Game.exe");
        assert_eq!(
            verdict(
                &me,
                r#""D:\Games\Some Game\Game.exe" -server -port 7777"#,
                Some(&me),
                false,
                &[],
                norm_dir(root).as_deref(),
                &[],
                true
            ),
            Ok(Follow::CompanionServer)
        );
        assert!(
            verdict(
                &me,
                r#""D:\Games\Some Game\Game.exe" --help"#,
                Some(&me),
                false,
                &[],
                norm_dir(root).as_deref(),
                &[],
                true
            )
            .is_err()
        );
        // No folder: nothing.
        assert!(
            verdict(
                &norm_path(r"D:\Games\Some Game\Game.exe"),
                "",
                None,
                false,
                &[],
                None,
                &[],
                false
            )
            .is_err()
        );
    }

    #[test]
    fn follows_self_extracting_children_in_temp_before_sdk() {
        let root = norm_dir(r"D:\Games\Some Game");
        let temps = vec![norm_dir(r"C:\Users\player\AppData\Local\Temp").unwrap()];
        // Self-extracting wrapper (e.g. IExpress, 7-Zip SFX, single-file bundle)
        // unpacking the real game into %TEMP% before any SDK loads.
        assert_eq!(
            verdict(
                &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
                "",
                None,
                false,
                &[],
                root.as_deref(),
                &temps,
                false
            ),
            Ok(Follow::HandOver)
        );
        assert_eq!(
            verdict(
                &norm_path(r"C:\Users\player\AppData\Local\Temp\unpacked.exe"),
                "",
                None,
                false,
                &[],
                root.as_deref(),
                &temps,
                false
            ),
            Ok(Follow::HandOver)
        );
        // Once this process is already the game (SDK loaded), temp children are left alone.
        assert!(
            verdict(
                &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
                "",
                None,
                false,
                &[],
                root.as_deref(),
                &temps,
                true
            )
            .is_err()
        );
        // Installers, crash reporters, helpers, and anti-cheat in %TEMP% are still never followed.
        for blocked in [
            r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\setup.exe",
            r"C:\Users\player\AppData\Local\Temp\vcredist_x64.exe",
            r"C:\Users\player\AppData\Local\Temp\CrashHandler.exe",
            r"C:\Users\player\AppData\Local\Temp\start_protected_game.exe",
        ] {
            assert!(
                verdict(
                    &norm_path(blocked),
                    "",
                    None,
                    false,
                    &[],
                    root.as_deref(),
                    &temps,
                    false
                )
                .is_err(),
                "{blocked}"
            );
        }
        // Prefix boundary: a sibling folder starting with the temp path is not temp.
        assert!(
            verdict(
                &norm_path(r"C:\Users\player\AppData\Local\Temp2\game.exe"),
                "",
                None,
                false,
                &[],
                root.as_deref(),
                &temps,
                false
            )
            .is_err()
        );
        // Packaged games follow temp-unpacked children too, while no-root/no-package doesn't.
        let packages = vec![norm_dir(r"C:\XboxGames\Some Game\Content").unwrap()];
        assert_eq!(
            verdict(
                &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
                "",
                None,
                false,
                &packages,
                None,
                &temps,
                false
            ),
            Ok(Follow::HandOver)
        );
        assert!(
            verdict(
                &norm_path(r"C:\Users\player\AppData\Local\Temp\IXP000.TMP\game.exe"),
                "",
                None,
                false,
                &[],
                None,
                &temps,
                false
            )
            .is_err()
        );

        // Overly broad temp candidates (roots, relative paths, %WINDIR%, %USERPROFILE%) are rejected.
        let win = Some(r"C:\Windows");
        let prof = Some(r"C:\Users\player");
        assert_eq!(
            safe_temp_dir(r"C:\Users\player\AppData\Local\Temp", win, prof).as_deref(),
            Some(r"c:\users\player\appdata\local\temp\")
        );
        assert_eq!(
            safe_temp_dir(r"\\server\share\temp", win, prof).as_deref(),
            Some(r"\\server\share\temp\")
        );
        for bad in [
            r"C:\",
            r"\\server\share",
            "tmp",
            ".",
            r"\temp",
            r"C:\Windows",
            r"C:\Users\player",
        ] {
            assert!(safe_temp_dir(bad, win, prof).is_none(), "{bad}");
        }
    }

    #[test]
    fn never_follows_anti_cheat_installers_or_crash_reporters() {
        let root = r"D:\Games\Some Game";
        for image in [
            r"D:\Games\Some Game\start_protected_game.exe",
            r"D:\Games\Some Game\EasyAntiCheat\EasyAntiCheat_EOS_Setup.exe",
            r"D:\Games\Some Game\Game_BE.exe",
            r"D:\Games\Some Game\BattlEye\BEService_x64.exe",
            r"D:\Games\Some Game\_CommonRedist\vcredist\2019\VC_redist.x64.exe",
            r"D:\Games\Some Game\Redist\something.exe",
            r"D:\Games\Some Game\Engine\Extras\Redist\en-us\UE4PrereqSetup_x64.exe",
            r"D:\Games\Some Game\DXSETUP.exe",
            r"D:\Games\Some Game\unins000.exe",
            r"D:\Games\Some Game\Engine\Binaries\Win64\CrashReportClient.exe",
            r"D:\Games\Some Game\UnityCrashHandler64.exe",
            r"D:\Games\Some Game\BsSndRpt64.exe",
            r"D:\Games\Some Game\CrashSender1403.exe",
            r"D:\Games\Some Game\CefSharp.BrowserSubprocess.exe",
            r"D:\Games\Some Game\QtWebEngineProcess.exe",
            r"D:\Games\Some Game\GameGuard\GameMon.des",
            r"D:\Games\Some Game\xigncode\x3.xem",
        ] {
            assert!(!follows(image, root, false), "{image}");
        }
        assert!(
            follows(r"D:\Games\Some Game\Sentry Tower.exe", root, false),
            "a game's own name"
        );
        assert!(
            follows(r"D:\Games\Some Game\Upcoming.exe", root, false),
            "a game's own name"
        );
        // Even when following everything.
        assert!(
            verdict(
                &norm_path(r"C:\x\start_protected_game.exe"),
                "",
                None,
                true,
                &[],
                None,
                &[],
                false
            )
            .is_err()
        );
        assert!(
            verdict(
                &norm_path(r"C:\x\Game.exe"),
                "",
                None,
                true,
                &[],
                None,
                &[],
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn packaged_games_follow_their_package() {
        let packages = vec![norm_dir(r"C:\XboxGames\Some Game\Content").unwrap()];
        assert_eq!(
            verdict(
                &norm_path(r"C:\XboxGames\Some Game\Content\Game.exe"),
                "",
                None,
                false,
                &packages,
                None,
                &[],
                false
            ),
            Ok(Follow::HandOver)
        );
        assert_eq!(
            verdict(
                &norm_path(r"C:\XboxGames\Some Game\Content\GameServer.exe"),
                "",
                None,
                false,
                &packages,
                None,
                &[],
                true
            ),
            Ok(Follow::CompanionServer)
        );
        assert!(
            verdict(
                &norm_path(r"C:\Windows\GamingServicesUI.exe"),
                "",
                None,
                false,
                &packages,
                None,
                &[],
                false
            )
            .is_err()
        );
    }

    #[test]
    fn companion_env_strips_ui_and_injects_server_vars() {
        let raw = "Z_LAST=1\0PATH=C:\\Win\0PEERPARTY_ACTIVE=1\0peerparty_pipe=\\\\.\\pipe\\x\0PEERPARTY_INSTANCE={}\0PEERPARTY_INPUT_SHM=shm\0PEERPARTY_DMABUF_SOCK=/tmp/s\0PEERPARTY_VK_LAYER=1\0PEERPARTY_SAVE_WATCH=1\0PEERPARTY_COPY_SAVES=1\0PEERPARTY_PUBLIC=1\0PEERPARTY_PLAYER_SLOT=1\0PEERPARTY_GAME=old\0\0";
        let wide: Vec<u16> = raw.encode_utf16().collect();
        let extras = [
            ("PEERPARTY_DEDICATED", "1".to_string()),
            ("PEERPARTY_GAME", "terraria".to_string()),
            ("PEERPARTY_COMPANION_OF", "a1b2c3".to_string()),
        ];
        let out =
            unsafe { companion_block(wide.as_ptr(), &extras, |s, o| o.extend(s.encode_utf16())) };
        let text = String::from_utf16_lossy(&out);
        let entries: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
        assert!(entries.contains(&"PATH=C:\\Win"));
        assert!(entries.contains(&"PEERPARTY_ACTIVE=1"));
        assert!(entries.contains(&"PEERPARTY_PLAYER_SLOT=1"));
        assert!(entries.contains(&"PEERPARTY_DEDICATED=1"));
        assert!(entries.contains(&"PEERPARTY_GAME=terraria"));
        assert!(entries.contains(&"PEERPARTY_COMPANION_OF=a1b2c3"));
        assert!(
            !entries
                .iter()
                .any(|e| e.to_ascii_uppercase().starts_with("PEERPARTY_PIPE="))
        );
        assert!(!entries.iter().any(|e| e.starts_with("PEERPARTY_INSTANCE=")));
        assert!(
            !entries
                .iter()
                .any(|e| e.starts_with("PEERPARTY_INPUT_SHM="))
        );
        assert!(
            !entries
                .iter()
                .any(|e| e.starts_with("PEERPARTY_DMABUF_SOCK="))
        );
        assert!(!entries.iter().any(|e| e.starts_with("PEERPARTY_VK_LAYER=")));
        assert!(
            !entries
                .iter()
                .any(|e| e.starts_with("PEERPARTY_SAVE_WATCH="))
        );
        assert!(
            !entries
                .iter()
                .any(|e| e.starts_with("PEERPARTY_COPY_SAVES="))
        );
        assert!(!entries.iter().any(|e| e.starts_with("PEERPARTY_PUBLIC=")));
        assert!(!entries.contains(&"PEERPARTY_GAME=old"));
        // Sorted case-insensitively by key (PATH < PEERPARTY_* < Z_LAST).
        let pos = |k: &str| entries.iter().position(|e| e.starts_with(k)).unwrap();
        assert!(pos("PATH=") < pos("PEERPARTY_ACTIVE="));
        assert!(pos("PEERPARTY_COMPANION_OF=") < pos("PEERPARTY_DEDICATED="));
        assert!(pos("PEERPARTY_PLAYER_SLOT=") < pos("Z_LAST="));

        // ANSI block + empty-result double-NUL termination.
        let ansi = b"PEERPARTY_PIPE=x\0KEEP=1\0\0";
        let out_ansi = unsafe {
            companion_block(ansi.as_ptr(), &[], |s, o| o.extend_from_slice(s.as_bytes()))
        };
        assert_eq!(out_ansi, b"KEEP=1\0\0");
        let all_stripped = b"PEERPARTY_PIPE=x\0\0";
        let out_empty = unsafe {
            companion_block(all_stripped.as_ptr(), &[], |s, o| {
                o.extend_from_slice(s.as_bytes())
            })
        };
        assert_eq!(out_empty, b"\0\0");

        // Server CLI flag edge cases.
        assert!(has_server_arg(r#""Game.exe" -dedicated"#));
        assert!(has_server_arg(r#""Game.exe" -SERVER"#));
        assert!(has_server_arg(r#""Game.exe" "-headless""#));
        assert!(!has_server_arg(r#""Game.exe" -windowed"#));
        assert!(!has_server_arg(r#""Game.exe" -servername foo"#));
        assert!(!has_server_arg(r#""Game.exe" -server=1"#));

        // Additional verdict edge cases: PEERPARTY_FOLLOW=1 + sdk_seen, and pre-SDK server exe.
        let root = norm_dir(r"D:\Games\Some Game");
        assert_eq!(
            verdict(
                &norm_path(r"D:\Games\Some Game\TerrariaServer.exe"),
                "",
                None,
                false,
                &[],
                root.as_deref(),
                &[],
                false
            ),
            Ok(Follow::HandOver)
        );
        assert_eq!(
            verdict(
                &norm_path(r"C:\Other\TerrariaServer.exe"),
                "",
                None,
                true,
                &[],
                None,
                &[],
                true
            ),
            Ok(Follow::CompanionServer)
        );
        assert_eq!(
            verdict(
                &norm_path(r"C:\Other\Tool.exe"),
                "",
                None,
                true,
                &[],
                None,
                &[],
                true
            ),
            Ok(Follow::HandOver)
        );
        assert!(
            verdict(
                &norm_path(r"C:\Other\TerrariaServer.exe"),
                "",
                None,
                false,
                &[],
                root.as_deref(),
                &[],
                true
            )
            .is_err()
        );
    }

    #[test]
    fn finds_unreal_starter_folders() {
        let base = std::env::temp_dir().join(format!("peerparty-unreal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let game = base.join("Game");
        fs::create_dir_all(game.join("Engine").join("Binaries")).unwrap();
        let bin = game.join("Proj").join("Binaries").join("Win64");
        fs::create_dir_all(&bin).unwrap();
        // No Shipping exe yet: not a starter's folder.
        assert!(!is_unreal_starter_dir(&game));
        fs::write(bin.join("Proj-Win64-Shipping.exe"), b"").unwrap();
        assert!(is_unreal_starter_dir(&game));
        // The game's own folder, and a folder without Engine, aren't.
        assert!(!is_unreal_starter_dir(&bin));
        fs::remove_dir_all(game.join("Engine")).unwrap();
        assert!(!is_unreal_starter_dir(&game));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pe_imports_dll_detects_static_xlive_import() {
        let dir = std::env::temp_dir().join(format!("peerparty-pe-imp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Build a minimal PE32 with one section (.rdata at RVA 0x1000, file offset 0x200)
        // holding an IMAGE_IMPORT_DESCRIPTOR array and DLL name string.
        let make_pe32 = |dll_name: &[u8]| -> Vec<u8> {
            let mut buf = vec![0u8; 0x400];
            buf[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes()); // MZ
            let lfanew: usize = 0x80;
            buf[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
            buf[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
            buf[lfanew + 6..lfanew + 8].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections = 1
            let opt_size: u16 = 224;
            buf[lfanew + 20..lfanew + 22].copy_from_slice(&opt_size.to_le_bytes());
            let opt = lfanew + 24;
            buf[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes()); // PE32 magic
            buf[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
            buf[opt + 104..opt + 108].copy_from_slice(&0x1000u32.to_le_bytes()); // Import RVA
            buf[opt + 108..opt + 112].copy_from_slice(&40u32.to_le_bytes()); // Import Size
            let sec = opt + opt_size as usize;
            buf[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // VirtualSize
            buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
            buf[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfRawData
            buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData
            // Import descriptor 0 at file offset 0x200: Name RVA = 0x1040 (file offset 0x240)
            buf[0x200 + 12..0x200 + 16].copy_from_slice(&0x1040u32.to_le_bytes());
            buf[0x240..0x240 + dll_name.len()].copy_from_slice(dll_name);
            buf
        };

        let with_xlive = dir.join("with.exe");
        fs::write(&with_xlive, make_pe32(b"XLIVE.DLL\0")).unwrap();
        assert!(super::pe_imports_dll(&with_xlive, "xlive.dll"));

        let without_xlive = dir.join("without.exe");
        fs::write(&without_xlive, make_pe32(b"kernel32.dll\0")).unwrap();
        assert!(!super::pe_imports_dll(&without_xlive, "xlive.dll"));

        let empty = dir.join("empty.exe");
        fs::write(&empty, b"not a pe").unwrap();
        assert!(!super::pe_imports_dll(&empty, "xlive.dll"));

        let _ = fs::remove_dir_all(&dir);
    }
}
