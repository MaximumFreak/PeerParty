//! Seeding build screen defaults and read-through checks for `saves::registry`.

use peerparty_protocol::saves as layout;

use super::super::vfs;
use super::state::{BUSY, HKCU, STATE};
use crate::log;

/// A later player's game keys start with the engine's record of the build's screen
/// defaults that player 1's hold (Unity's `Screenmanager … Default_h…`). Unity compares it
/// with the build's at start: with none, it takes any saved screen size as stale and
/// starts at the build's, never asking for the saved one, which a copy in a pane answers
/// with its pane's (screen_prefs.rs). The values are the build's, the same for every
/// player: none of player 1's settings or progress come with them.
pub fn seed_build_defaults() {
    let Some(st) = vfs::state().filter(|s| s.slot != 0) else {
        return;
    };
    BUSY.with(|b| b.set(true));
    let r = std::panic::catch_unwind(|| {
        for k in vfs::noted_registry().iter().take(16) {
            let Some(rest) = layout::game_registry_key(k) else {
                continue;
            };
            let mine = format!("{}\\{}", layout::registry_key(&st.game, st.slot), rest);
            seed_key(k, &mine, st.slot);
        }
    });
    BUSY.with(|b| b.set(false));
    if r.is_err() {
        log!(
            "saves: copying the engine's screen defaults to player {}'s keys failed",
            st.slot + 1
        );
    }
}

/// `seed_build_defaults` for one key: player 1's `real`, the player's own `mine`.
pub(super) fn seed_key(real: &str, mine: &str, slot: u32) {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RegCloseKey, RegCreateKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: `w(real)` is a live NUL-terminated UTF-16 string and `h` is a valid out-pointer.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(real).as_ptr(), 0, KEY_READ, &mut h) } != 0 {
        return;
    }
    let (mut defaults, mut screen) = (Vec::new(), false);
    for i in 0..4096 {
        let mut name = [0u16; 256];
        let (mut name_len, mut kind, mut v, mut len) = (name.len() as u32, 0u32, 0u32, 4u32);
        // SAFETY: `h` is an open registry key handle; `name`, `name_len`, `kind`, `v`, and `len`
        // are valid writable stack buffers matching the passed capacities.
        let rc = unsafe {
            RegEnumValueW(
                h,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                (&mut v as *mut u32).cast(),
                &mut len,
            )
        };
        const ERROR_MORE_DATA: u32 = 234;
        if rc == ERROR_MORE_DATA {
            continue;
        }
        if rc != 0 {
            break;
        }
        let n = String::from_utf16_lossy(name.get(..name_len as usize).unwrap_or(&name));
        match crate::screen_prefs::is_default(&n) {
            Some(true) if kind == REG_DWORD && len == 4 => defaults.push((n, v)),
            Some(_) => screen = true,
            None => {}
        }
    }
    // SAFETY: `h` was opened by `RegOpenKeyExW` above and is closed once here.
    unsafe { RegCloseKey(h) };
    if defaults.is_empty() {
        if screen {
            log!(
                "saves: player 1's HKCU\\{real} has the engine's saved screen size but not its record of the build's defaults: player {} starts at the build's size until its copy has run once",
                slot + 1
            );
        }
        return;
    }
    let mut mh: HKEY = std::ptr::null_mut();
    // SAFETY: `w(mine)` is a live NUL-terminated UTF-16 string and `mh` is a valid out-pointer.
    if unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w(mine).as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            std::ptr::null(),
            &mut mh,
            std::ptr::null_mut(),
        )
    } != 0
    {
        log!(
            "saves: player {}'s HKCU\\{mine} couldn't be made for the engine's screen defaults",
            slot + 1
        );
        return;
    }
    let mut copied = Vec::new();
    for (n, v) in &defaults {
        let name = w(n);
        let mut len = 0u32;
        // SAFETY: `mh` is an open key handle, `name` is NUL-terminated UTF-16, and `len` is valid.
        if unsafe {
            RegQueryValueExW(
                mh,
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut len,
            )
        } == 0
        {
            continue;
        }
        // SAFETY: `mh` is an open writable key handle, `name` is NUL-terminated UTF-16, and `v`
        // points to a live 4-byte `REG_DWORD`.
        if unsafe { RegSetValueExW(mh, name.as_ptr(), 0, REG_DWORD, (v as *const u32).cast(), 4) }
            == 0
        {
            copied.push(format!(
                "{}={v}",
                n.split("_h")
                    .next()
                    .unwrap_or(n)
                    .trim_start_matches("Screenmanager ")
            ));
        }
    }
    // SAFETY: `mh` was opened by `RegCreateKeyExW` above and is closed once here.
    unsafe { RegCloseKey(mh) };
    if copied.is_empty() {
        log!(
            "saves: player {} has the engine's record of the build's screen defaults already ({} values)",
            slot + 1,
            defaults.len()
        );
    } else {
        log!(
            "saves: player {}'s keys get the engine's record of the build's screen defaults from player 1's ({}): the engine then reads the saved screen size, which a pane answers with its own",
            slot + 1,
            copied.join(", ")
        );
    }
}

/// A read-only open of a key the later player has none of, and that player 1's game was
/// never seen writing (an installer's: the game's folder, its version): the real key is
/// read. A key the game writes (its settings, PlayerPrefs, progress) is the player's own
/// or nothing, and a handle opened to write is always the player's.
pub(super) fn read_through(key: isize, sub: &str, rc: i32) -> bool {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    if rc != ERROR_FILE_NOT_FOUND {
        return false;
    }
    let path = if key == HKCU {
        sub.to_string()
    } else {
        format!("Software\\{}", sub.trim_start_matches('\\'))
    };
    let Some(rest) = layout::game_registry_key(&path) else {
        return false;
    };
    if vfs::written_by_first(&path) {
        return false;
    }
    let root: Vec<&str> = rest.split('\\').filter(|c| !c.is_empty()).take(2).collect();
    let root = root.join("\\");
    let mut told = crate::saves::lock_sdk(&STATE.told_passthrough, "saves.registry.told");
    if told.len() < 32 && told.insert(root.to_lowercase()) {
        log!(
            "saves: HKCU\\Software\\{root} is read as it is (only read, none of the player's own, and player 1's game was never seen writing it)"
        );
    }
    true
}
