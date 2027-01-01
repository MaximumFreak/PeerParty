/// An environment block, as CreateProcess takes it.
pub(super) enum Block {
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
    peerparty_protocol::env::SHARE_OVERLAY,
    peerparty_protocol::env::DEDICATED,
    peerparty_protocol::env::GAME,
    peerparty_protocol::env::COMPANION_OF,
    peerparty_protocol::env::COMPANION_SLOT,
];

/// Whether an environment entry ("NAME=value") has a name in `COMPANION_STRIP`.
fn is_companion_strip<T: Copy + Into<u32>>(entry: &[T]) -> bool {
    COMPANION_STRIP
        .iter()
        .any(|&strip| entry_matches_key(entry, strip))
}

/// Case-insensitive ASCII/Unicode key comparison for Win32 environment blocks (`CreateProcessW`
/// expects entries sorted alphabetically by variable name).
fn cmp_env_key<T: Copy + Into<u32>>(a: &[T], b: &[T]) -> std::cmp::Ordering {
    fn key_iter<T: Copy + Into<u32>>(entry: &[T]) -> impl Iterator<Item = u32> + '_ {
        entry
            .iter()
            .take_while(|&&c| c.into() != u32::from(b'='))
            .map(|&c| {
                let u = c.into();
                if u < 128 {
                    (u as u8).to_ascii_uppercase() as u32
                } else {
                    u
                }
            })
    }
    key_iter(a).cmp(key_iter(b))
}

/// Copies an environment block, dropping entries for which `drop_entry` returns `true`,
/// appending `extras` encoded via `push`, and sorting by uppercase key.
///
/// # Safety
/// `block` points at a whole environment block ending in an empty entry.
unsafe fn rewrite_env_block<T: Copy + Into<u32> + From<u8>>(
    block: *const T,
    drop_entry: impl Fn(&[T]) -> bool,
    extras: &[(&str, String)],
    push: impl Fn(&str, &mut Vec<T>),
) -> Vec<T> {
    let mut entries: Vec<Vec<T>> = Vec::new();
    let mut at = block;
    loop {
        let len = (0..)
            // SAFETY: Caller guarantees `block` is a valid double-NUL-terminated environment block.
            .take_while(|&i| unsafe { *at.add(i) }.into() != 0)
            .count();
        if len == 0 {
            break;
        }
        // SAFETY: We scanned `len` initialized elements before the NUL terminator.
        let entry = unsafe { std::slice::from_raw_parts(at, len) };
        if !drop_entry(entry) {
            entries.push(entry.to_vec());
        }
        // SAFETY: Advances past the entry and its NUL terminator inside the double-NUL-terminated block.
        at = unsafe { at.add(len + 1) };
    }
    for (k, v) in extras {
        let mut line = Vec::new();
        push(k, &mut line);
        line.push(T::from(b'='));
        push(v, &mut line);
        entries.push(line);
    }
    entries.sort_by(|a, b| cmp_env_key(a, b));
    let total: usize = entries.iter().map(|e| e.len() + 1).sum();
    let mut out = Vec::with_capacity(if total == 0 { 2 } else { total + 1 });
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

/// Copies an environment block without `COMPANION_STRIP` entries and appends `extras`,
/// encoding each `KEY=VALUE` pair via `push`.
///
/// # Safety
/// `block` points at a whole environment block ending in an empty entry.
pub(super) unsafe fn companion_block<T: Copy + Into<u32> + From<u8>>(
    block: *const T,
    extras: &[(&str, String)],
    push: impl Fn(&str, &mut Vec<T>),
) -> Vec<T> {
    // SAFETY: Caller guarantees `block` is a valid double-NUL-terminated environment block.
    unsafe { rewrite_env_block(block, is_companion_strip, extras, push) }
}

fn map_env_block(
    env: usize,
    unicode: bool,
    on_wide: impl FnOnce(*const u16) -> Option<Vec<u16>>,
    on_ansi: impl FnOnce(*const u8) -> Option<Vec<u8>>,
) -> Option<Block> {
    use windows_sys::Win32::System::Environment::{
        FreeEnvironmentStringsW, GetEnvironmentStringsW,
    };
    if env != 0 {
        return if unicode {
            on_wide(env as *const u16).map(Block::Wide)
        } else {
            on_ansi(env as *const u8).map(Block::Ansi)
        };
    }
    // SAFETY: `GetEnvironmentStringsW` has no preconditions and returns null on failure.
    let own = unsafe { GetEnvironmentStringsW() };
    if own.is_null() {
        return None;
    }
    // SAFETY: `own` is a valid non-null double-NUL-terminated UTF-16 block owned until `FreeEnvironmentStringsW`.
    let block = on_wide(own as *const u16);
    // SAFETY: `own` was returned by `GetEnvironmentStringsW` and is freed once here.
    unsafe { FreeEnvironmentStringsW(own) };
    block.map(Block::Wide)
}

/// Whether an environment entry ("NAME=value") has a name matching `key` (ASCII case-insensitive).
fn entry_matches_key<T: Copy + Into<u32>>(entry: &[T], key: &str) -> bool {
    let eq = entry
        .iter()
        .position(|&c| c.into() == b'=' as u32)
        .unwrap_or(entry.len());
    let name = entry.get(..eq).unwrap_or(entry);
    name.len() == key.len()
        && name
            .iter()
            .zip(key.bytes())
            .all(|(&c, s)| c.into() < 128 && (c.into() as u8).eq_ignore_ascii_case(&s))
}

/// Copies an environment block while replacing any existing keys listed in `overrides`,
/// encoding each `KEY=VALUE` pair via `push`.
///
/// # Safety
/// `block` points at a whole environment block ending in an empty entry.
pub(super) unsafe fn override_block<T: Copy + Into<u32> + From<u8>>(
    block: *const T,
    overrides: &[(&str, String)],
    push: impl Fn(&str, &mut Vec<T>),
) -> Vec<T> {
    // SAFETY: Caller guarantees `block` is a valid double-NUL-terminated environment block.
    unsafe {
        rewrite_env_block(
            block,
            |entry| overrides.iter().any(|(k, _)| entry_matches_key(entry, k)),
            overrides,
            push,
        )
    }
}

/// Environment overrides applied to a `Follow::Share` child so it runs strictly in
/// overlay-only mode while updating `PEERPARTY_GAME_ROOT` when inside a library folder.
pub(super) fn share_overrides(image: &str) -> Vec<(&'static str, String)> {
    let mut overrides = vec![(peerparty_protocol::env::SHARE_OVERLAY, "1".to_string())];
    let norm = super::path::norm_path(image);
    if let Some(lib) = super::filter::game_library_root(&norm) {
        overrides.push((
            peerparty_protocol::env::GAME_ROOT,
            lib.trim_end_matches('\\').to_string(),
        ));
    }
    overrides
}

/// The environment a shared-overlay child gets: preserves all PeerParty variables
/// (including IPC/overlay/input/frame handles) and applies `overrides`.
pub(super) fn with_env_overrides(
    env: usize,
    unicode: bool,
    overrides: &[(&str, String)],
) -> Option<Block> {
    let push_wide = |s: &str, out: &mut Vec<u16>| out.extend(s.encode_utf16());
    let push_ansi = |s: &str, out: &mut Vec<u8>| out.extend_from_slice(s.as_bytes());
    map_env_block(
        env,
        unicode,
        // SAFETY: Valid non-null double-NUL-terminated UTF-16 environment block.
        |p| Some(unsafe { override_block(p, overrides, push_wide) }),
        // SAFETY: Valid non-null double-NUL-terminated ANSI environment block.
        |p| Some(unsafe { override_block(p, overrides, push_ansi) }),
    )
}

/// The environment a companion server child gets: the caller's (or this process's)
/// environment without split-screen/IPC vars, plus `extras`.
pub(super) fn companion_env(env: usize, unicode: bool, extras: &[(&str, String)]) -> Option<Block> {
    let push_wide = |s: &str, out: &mut Vec<u16>| out.extend(s.encode_utf16());
    let push_ansi = |s: &str, out: &mut Vec<u8>| out.extend_from_slice(s.as_bytes());
    map_env_block(
        env,
        unicode,
        // SAFETY: Valid non-null double-NUL-terminated UTF-16 environment block.
        |p| Some(unsafe { companion_block(p, extras, push_wide) }),
        // SAFETY: Valid non-null double-NUL-terminated ANSI environment block.
        |p| Some(unsafe { companion_block(p, extras, push_ansi) }),
    )
}

/// The entries of a block that ends in an empty one, without PeerParty's; None when it
/// has none of PeerParty's (it can go as it is).
///
/// # Safety
/// `block` points at a whole environment block.
pub(super) unsafe fn filter_block<T: Copy + Into<u32>>(block: *const T) -> Option<Vec<T>> {
    let mut out = Vec::new();
    let mut dropped = false;
    let mut at = block;
    loop {
        let len = (0..)
            // SAFETY: Caller guarantees `block` is a valid double-NUL-terminated environment block.
            .take_while(|&i| unsafe { *at.add(i) }.into() != 0)
            .count();
        if len == 0 {
            break;
        }
        // SAFETY: We scanned `len` initialized elements before the NUL terminator.
        let entry = unsafe { std::slice::from_raw_parts(at, len) };
        if is_ours(entry) {
            dropped = true;
        } else {
            out.extend_from_slice(entry);
            // SAFETY: Element at offset `len` is the entry's NUL terminator within the block.
            out.push(unsafe { *at.add(len) });
        }
        // SAFETY: Advances past the entry and its NUL terminator inside the double-NUL-terminated block.
        at = unsafe { at.add(len + 1) };
    }
    // The block's end: an empty entry (two NULs for an empty block).
    // SAFETY: `at` points to the terminating NUL entry of the environment block.
    let nul = unsafe { *at };
    if out.is_empty() {
        out.push(nul);
    }
    out.push(nul);
    dropped.then_some(out)
}

/// The environment a child left alone gets: the one it was given (wide or ANSI), else
/// this process's, without PeerParty's variables. None: nothing to take out.
pub(super) fn scrubbed_env(env: usize, unicode: bool) -> Option<Block> {
    map_env_block(
        env,
        unicode,
        // SAFETY: Valid non-null double-NUL-terminated UTF-16 environment block.
        |p| unsafe { filter_block(p) },
        // SAFETY: Valid non-null double-NUL-terminated ANSI environment block.
        |p| unsafe { filter_block(p) },
    )
}
