//! The check before a game starts: PeerParty isn't for games with anti-cheat (LEGAL.md).
//! The hook stops a game once an anti-cheat module loads in it (hook/src/watch.rs), but by
//! then PeerParty is in the process the anti-cheat watches. So the launcher looks first
//! and doesn't start, or inject into, a program that is an anti-cheat starter, or one
//! with an anti-cheat module beside it to load at start-up. An anti-cheat installer in a
//! subfolder (often shipped and never run offline) isn't enough: the hook's check stays
//! the backstop for the rest.

use std::path::Path;

use peerparty_protocol::catalog::is_anticheat_name;

fn is_dll_name(name: &str) -> bool {
    name.as_bytes()
        .last_chunk::<4>()
        .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"))
}

/// Why `exe` won't be started, when it's anti-cheat's own starter or has an anti-cheat
/// module (a .dll) in its folder.
fn check_one(exe: &Path) -> Option<String> {
    let name = exe.file_name()?.to_string_lossy();
    if is_anticheat_name(&name) {
        return Some(name.into_owned());
    }
    let dir = match exe.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let entries = std::fs::read_dir(dir).ok()?;
    entries.flatten().find_map(|e| {
        let fname = e.file_name();
        let n = fname.to_string_lossy();
        let module = is_dll_name(&n);
        (module && is_anticheat_name(&n) && e.path().is_file()).then(|| n.into_owned())
    })
}

fn strip_verbatim(p: &Path) -> &Path {
    #[cfg(windows)]
    {
        if let Some(s) = p.to_str()
            && let Some(rest) = s.strip_prefix(r"\\?\")
        {
            return Path::new(rest);
        }
    }
    p
}

/// `check_one` for `exe`, and for where it really is when it's a link to another folder.
pub fn refuse(exe: &Path) -> Option<String> {
    if let Some(found) = check_one(exe) {
        return Some(found);
    }
    let canon = std::fs::canonicalize(exe).ok()?;
    let same_dir = canon.parent().map(strip_verbatim) == exe.parent().map(strip_verbatim);
    let same_name = canon.file_name() == exe.file_name();
    if !(same_dir && same_name) {
        return check_one(&canon);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_cheat_starters_and_modules_beside_the_game_are_refused() {
        let dir = std::env::temp_dir().join(format!("peerparty-anticheat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("EasyAntiCheat")).unwrap();
        std::fs::write(dir.join("Game.exe"), b"MZ").unwrap();
        // An installer in a subfolder alone: the game may run without it.
        std::fs::write(
            dir.join("EasyAntiCheat")
                .join("EasyAntiCheat_EOS_Setup.exe"),
            b"MZ",
        )
        .unwrap();
        assert_eq!(refuse(&dir.join("Game.exe")), None);
        assert_eq!(
            refuse(&dir.join("start_protected_game.exe")).as_deref(),
            Some("start_protected_game.exe")
        );
        assert_eq!(
            refuse(&dir.join("EAC_Launcher.exe")).as_deref(),
            Some("EAC_Launcher.exe")
        );
        std::fs::write(dir.join("BEClient_x64.dll"), b"MZ").unwrap();
        assert_eq!(
            refuse(&dir.join("Game.exe")).as_deref(),
            Some("BEClient_x64.dll")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_dll_name_handles_mixed_case_short_and_utf8() {
        assert!(is_dll_name(".dll"));
        assert!(is_dll_name("mod.DlL"));
        assert!(is_dll_name("café.DLL"));
        assert!(!is_dll_name(""));
        assert!(!is_dll_name(".dl"));
        assert!(!is_dll_name("café.dlß"));
        assert!(!is_dll_name("mod.dll.bak"));
    }
}
