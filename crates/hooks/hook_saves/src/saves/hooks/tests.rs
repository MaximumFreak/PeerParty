use super::*;
use crate::saves::{BUSY, vfs};

/// `f` as player 1 sees the disk: this thread's file calls aren't routed.
fn unrouted<T>(f: impl FnOnce() -> T) -> T {
    BUSY.with(|b| b.set(true));
    let r = f();
    BUSY.with(|b| b.set(false));
    r
}

#[test]
fn open_intents_follow_access_and_disposition() {
    const READ: u32 = 0x8000_0000;
    const WRITE: u32 = 0x4000_0000;
    assert_eq!(open_intent(READ, 3, 0), Intent::Read);
    assert_eq!(
        open_intent(READ, 4, 0),
        Intent::Write,
        "OPEN_ALWAYS makes the file"
    );
    assert_eq!(open_intent(READ | WRITE, 3, 0), Intent::WriteExisting);
    assert_eq!(open_intent(0x4, 3, 0), Intent::WriteExisting, "append");
    assert_eq!(
        open_intent(0x1_0000, 3, 0),
        Intent::WriteExisting,
        "delete access"
    );
    assert_eq!(
        open_intent(READ, 3, 0x0400_0000),
        Intent::WriteExisting,
        "delete on close"
    );
    assert_eq!(open_intent(WRITE, 2, 0), Intent::Create, "CREATE_ALWAYS");
    for d in [1, 4] {
        assert_eq!(
            open_intent(WRITE, d, 0),
            Intent::Write,
            "disposition {d} can create a missing file"
        );
    }
    assert_eq!(
        open_intent(WRITE, 5, 0),
        Intent::WriteExisting,
        "TRUNCATE_EXISTING requires existing file"
    );
    assert_eq!(open_intent(0x80, 3, 0), Intent::Read, "attributes only");
}

#[test]
fn a_rename_infos_full_target_is_found() {
    let name: Vec<u16> = r"\??\C:\x\save.dat".encode_utf16().collect();
    let ptr = std::mem::size_of::<usize>();
    let name_at = 2 * ptr + 4;
    let mut buf = vec![0u8; name_at + name.len() * 2];
    buf[ptr + ptr..ptr + ptr + 4].copy_from_slice(&((name.len() * 2) as u32).to_le_bytes());
    for (i, c) in name.iter().enumerate() {
        buf[name_at + i * 2..name_at + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
    }
    let (at, len, target) = rename_target(buf.as_ptr(), buf.len() as u32).unwrap();
    assert_eq!(
        (at, len, target.as_str()),
        (name_at, name.len() * 2, r"C:\x\save.dat")
    );
    // Relative to a folder handle: left alone.
    buf[ptr..2 * ptr].copy_from_slice(&1usize.to_le_bytes()[..ptr]);
    assert!(rename_target(buf.as_ptr(), buf.len() as u32).is_none());
    assert!(rename_target(buf.as_ptr(), 4).is_none(), "too short");
}

/// The real calls: a later player's CopyFile2 (.NET's `File.Copy`), CreateFileW, a
/// handle rename and a listing go to its own folder; player 1's files stay.
#[test]
fn the_file_calls_go_to_the_players_folder() {
    use windows_sys::Win32::Storage::FileSystem::{
        CopyFile2, CreateFileW, FILE_RENAME_INFO, FindClose, FindFirstFileW,
        SetFileInformationByHandle, WIN32_FIND_DATAW,
    };
    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let base = std::env::temp_dir().join(format!("peerparty-hooks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let real = base.join(r"real\LocalLow\PeerPartyTest\Game");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("data_full_-99.data"), "player 1").unwrap();
    let kb = {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let n: Vec<u16> = "kernelbase.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `n` is a live NUL-terminated UTF-16 DLL name and its module handle is loaded.
        unsafe { crate::sys::pe::exports(GetModuleHandleW(n.as_ptr()).cast()) }
            .unwrap()
            .code
    };
    attach_kernelbase(&kb);
    let w = |p: &std::path::Path| {
        p.to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<u16>>()
    };
    vfs::tests::install(vfs::tests::test_state(&base, 1, false));
    let mine = base.join(r"data\saves\test-game-00000000\player-2\fs\LocalLow\PeerPartyTest\Game");
    // Player 2 has none: a copy of the backup onto it fails as player 1's isn't read.
    let (src, dst) = (
        w(&real.join("data_full_-99.data")),
        w(&real.join("data_full_-99.data.bak")),
    );
    // SAFETY: `src` and `dst` are live NUL-terminated UTF-16 paths.
    let hr = unsafe { CopyFile2(src.as_ptr(), dst.as_ptr(), std::ptr::null()) };
    assert!(hr < 0, "player 1's file isn't player 2's");
    assert!(
        !unrouted(|| real.join("data_full_-99.data.bak").exists()),
        "a failed copy made nothing beside player 1's"
    );
    // Its own save, written through CreateFileW, then copied with CopyFile2.
    // SAFETY: `src` is a live NUL-terminated UTF-16 path.
    let h = unsafe {
        CreateFileW(
            src.as_ptr(),
            0x4000_0000,
            0,
            std::ptr::null(),
            2,
            0x80,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(h as isize, -1);
    // SAFETY: `h` was just opened by `CreateFileW` above and is closed once here.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    assert!(
        unrouted(|| mine.join("data_full_-99.data").exists()),
        "made in player 2's folder"
    );
    assert!(
        !unrouted(|| real.join("data_full_-99.data.bak").exists()),
        "CreateFileW made nothing beside player 1's"
    );
    // SAFETY: `src` and `dst` are live NUL-terminated UTF-16 paths.
    let hr = unsafe { CopyFile2(src.as_ptr(), dst.as_ptr(), std::ptr::null()) };
    assert!(hr >= 0, "{hr:x}");
    assert!(unrouted(|| mine.join("data_full_-99.data.bak").exists()));
    assert!(
        !unrouted(|| real.join("data_full_-99.data.bak").exists()),
        "nothing beside player 1's"
    );
    assert_eq!(
        unrouted(|| std::fs::read_to_string(real.join("data_full_-99.data")).unwrap()),
        "player 1"
    );
    // A temporary file renamed onto the save through its handle stays in its folder.
    let tmp = base.join("shared-tmp.dat");
    unrouted(|| std::fs::write(&tmp, "player 2 new").unwrap());
    // SAFETY: `w(&tmp)` is a live NUL-terminated UTF-16 path.
    let ht = unsafe {
        CreateFileW(
            w(&tmp).as_ptr(),
            0x8000_0000 | 0x1_0000,
            7,
            std::ptr::null(),
            3,
            0x80,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ht as isize, -1);
    let target: Vec<u16> = real
        .join("data_full_0.data")
        .to_string_lossy()
        .encode_utf16()
        .collect();
    let head = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let mut info = vec![0u8; head + target.len() * 2 + 2];
    let fi = info.as_mut_ptr() as *mut FILE_RENAME_INFO;
    // SAFETY: `info` is sized for `FILE_RENAME_INFO` header plus `target.len() + 1` UTF-16 units.
    unsafe {
        (*fi).FileNameLength = (target.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            target.as_ptr(),
            std::ptr::addr_of_mut!((*fi).FileName) as *mut u16,
            target.len(),
        );
    }
    // SAFETY: `ht` is open and `info` holds a valid `FILE_RENAME_INFO` of length `info.len()`.
    let ok = unsafe { SetFileInformationByHandle(ht, 3, info.as_ptr().cast(), info.len() as u32) };
    // SAFETY: `ht` was opened by `CreateFileW` above and is closed once here.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(ht) };
    assert_ne!(ok, 0, "rename");
    assert_eq!(
        unrouted(|| std::fs::read_to_string(mine.join("data_full_0.data")).unwrap()),
        "player 2 new"
    );
    assert!(!unrouted(|| real.join("data_full_0.data").exists()));
    // A listing of the game's folder of saves is player 2's.
    // SAFETY: `WIN32_FIND_DATAW` is a plain C struct where zero-initialization is valid.
    let mut fd: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let pat = w(&real.join("*.data"));
    // SAFETY: `pat` is NUL-terminated UTF-16 and `fd` is a valid writable output struct.
    let hf = unsafe { FindFirstFileW(pat.as_ptr(), &mut fd) };
    assert_ne!(hf as isize, -1);
    let mut names = vec![String::from_utf16_lossy(
        &fd.cFileName[..fd.cFileName.iter().position(|c| *c == 0).unwrap()],
    )];
    // SAFETY: `hf` is an active find handle and `fd` is a valid writable output struct.
    while unsafe { windows_sys::Win32::Storage::FileSystem::FindNextFileW(hf, &mut fd) } != 0 {
        names.push(String::from_utf16_lossy(
            &fd.cFileName[..fd.cFileName.iter().position(|c| *c == 0).unwrap()],
        ));
    }
    // SAFETY: `hf` was returned by `FindFirstFileW` above and is closed once here.
    unsafe { FindClose(hf) };
    names.sort();
    assert_eq!(names, ["data_full_-99.data", "data_full_0.data"]);
    vfs::tests::uninstall();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn rename_target_handles_extended_and_forward_slash_paths() {
    fn build_info(root: usize, path: &str) -> Vec<u8> {
        let ptr = std::mem::size_of::<usize>();
        let root_at = ptr.max(4);
        let len_at = root_at + ptr;
        let name_at = len_at + 4;
        let wide: Vec<u16> = path.encode_utf16().collect();
        let mut buf = vec![0u8; name_at + wide.len() * 2 + 2];
        buf[root_at..root_at + ptr].copy_from_slice(&root.to_ne_bytes());
        buf[len_at..name_at].copy_from_slice(&((wide.len() * 2) as u32).to_le_bytes());
        for (i, c) in wide.iter().enumerate() {
            buf[name_at + i * 2..name_at + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
        }
        buf
    }

    for (raw, want) in [
        (r"C:\Users\p\save.dat", r"C:\Users\p\save.dat"),
        (r"\??\C:\Users\p\save.dat", r"C:\Users\p\save.dat"),
        (r"\\?\C:\Users\p\save.dat", r"C:\Users\p\save.dat"),
        ("C:/Users/p/save.dat", "C:/Users/p/save.dat"),
    ] {
        let buf = build_info(0, raw);
        let (_, _, got) = rename_target(buf.as_ptr(), buf.len() as u32)
            .unwrap_or_else(|| panic!("expected match for {raw}"));
        assert_eq!(got, want);
    }

    // Relative paths without RootDirectory must not be rewritten.
    let rel = build_info(0, "save.dat");
    assert!(rename_target(rel.as_ptr(), rel.len() as u32).is_none());
    // Non-zero RootDirectory with a full path or unresolved handle must not be rewritten.
    let with_root_full = build_info(0x1234, r"C:\Users\p\save.dat");
    assert!(rename_target(with_root_full.as_ptr(), with_root_full.len() as u32).is_none());
    let with_root_rel = build_info(0x1234, r"\sub\save.dat");
    assert!(rename_target(with_root_rel.as_ptr(), with_root_rel.len() as u32).is_none());
    // When RootDirectory resolves to a directory path, relative FileName joins onto it.
    let (_, _, joined) =
        rename_target_with(with_root_rel.as_ptr(), with_root_rel.len() as u32, |h| {
            assert_eq!(h, 0x1234);
            Some(r"C:\Users\p\Saves\".to_string())
        })
        .unwrap();
    assert_eq!(joined, r"C:\Users\p\Saves\sub\save.dat");
}

#[test]
fn might_be_screen_ini_w_handles_low_pointers_and_extensions() {
    // SAFETY: `might_be_screen_ini_w` rejects null and low guard-page addresses before reading.
    assert!(!unsafe { might_be_screen_ini_w(std::ptr::null()) });
    // SAFETY: Low address is rejected before dereferencing.
    assert!(!unsafe { might_be_screen_ini_w(0x100 as *const u16) });
    // SAFETY: Low address is rejected before dereferencing.
    assert!(!unsafe { might_be_screen_ini_w(0xFFFF as *const u16) });

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    for yes in [
        r"C:\Game\Saved\Config\Windows\GameUserSettings.ini",
        r"C:\Game\Settings\options.TXT",
        r"C:\Game\config.json",
        r"C:\Game\settings",
    ] {
        let w = wide(yes);
        // SAFETY: `w` is a live NUL-terminated UTF-16 buffer.
        assert!(unsafe { might_be_screen_ini_w(w.as_ptr()) }, "{yes}");
    }
    for no in [
        r"C:\Game\Content\Paks\pakchunk0.pak",
        r"C:\Game\Binaries\game.dll",
        r"C:\Game\Textures\hero.dds",
        r"C:\Game\Folder\",
    ] {
        let w = wide(no);
        // SAFETY: `w` is a live NUL-terminated UTF-16 buffer.
        assert!(!unsafe { might_be_screen_ini_w(w.as_ptr()) }, "{no}");
    }
    // Long paths (>= 512 code units) pass through conservatively.
    let long = wide(&format!(r"C:\{}\file.pak", "a".repeat(520)));
    // SAFETY: `long` is a live NUL-terminated UTF-16 buffer.
    assert!(unsafe { might_be_screen_ini_w(long.as_ptr()) });
}

#[test]
fn move_flags_omits_copy_allowed_when_delay_until_reboot() {
    const REPLACE_EXISTING: u32 = 0x1;
    assert_eq!(move_flags(REPLACE_EXISTING, false), REPLACE_EXISTING);
    assert_eq!(
        move_flags(REPLACE_EXISTING, true),
        REPLACE_EXISTING | COPY_ALLOWED
    );
    assert_eq!(move_flags(DELAY_UNTIL_REBOOT, true), DELAY_UNTIL_REBOOT);
    assert_eq!(
        move_flags(REPLACE_EXISTING | DELAY_UNTIL_REBOOT, true),
        REPLACE_EXISTING | DELAY_UNTIL_REBOOT
    );
}

struct MultiInstanceGuard(Option<bool>);

impl MultiInstanceGuard {
    fn set(val: bool) -> Self {
        Self(TEST_MULTI_INSTANCE.with(|c| c.replace(Some(val))))
    }
}

impl Drop for MultiInstanceGuard {
    fn drop(&mut self) {
        let prev = self.0;
        TEST_MULTI_INSTANCE.with(|c| c.set(prev));
    }
}

#[test]
fn effective_share_widens_only_multi_instance_reads() {
    const FILE_SHARE_WRITE: u32 = 0x2;
    assert_eq!(effective_share(0, Intent::Read, true), FILE_SHARE_READ);
    assert_eq!(
        effective_share(FILE_SHARE_WRITE, Intent::Read, true),
        FILE_SHARE_READ | FILE_SHARE_WRITE
    );
    assert_eq!(effective_share(0, Intent::Read, false), 0);
    for intent in [
        Intent::Write,
        Intent::WriteExisting,
        Intent::Create,
        Intent::Delete,
        Intent::MoveFrom,
    ] {
        assert_eq!(effective_share(0, intent, true), 0, "{intent:?}");
        assert_eq!(effective_share(0, intent, false), 0, "{intent:?}");
    }
}

#[test]
fn concurrent_read_only_opens_with_zero_share_succeed_in_multi_instance_mode() {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SHARING_VIOLATION, GetLastError};
    use windows_sys::Win32::Storage::FileSystem::CreateFileW;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

    let _g = crate::sys::lock(&vfs::tests::TEST_LOCK);
    let base = std::env::temp_dir().join(format!("peerparty-share-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let asset = base.join("asset.bin");
    std::fs::write(&asset, b"asset-data").unwrap();
    let wide: Vec<u16> = asset
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();

    let kb = {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let n: Vec<u16> = "kernelbase.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `n` is a live NUL-terminated UTF-16 DLL name and its module handle is loaded.
        unsafe { crate::sys::pe::exports(GetModuleHandleW(n.as_ptr()).cast()) }
            .unwrap()
            .code
    };
    attach_kernelbase(&kb);

    let open = |access: u32, share: u32| {
        // SAFETY: `wide` is a live NUL-terminated UTF-16 path.
        unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                share,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        }
    };

    // Multi-instance: two concurrent read-only opens with share == 0 both succeed.
    {
        let _mi = MultiInstanceGuard::set(true);
        let h1 = open(GENERIC_READ, 0);
        assert_ne!(h1 as isize, -1, "first read open failed");
        let h2 = open(GENERIC_READ, 0);
        let err = if h2 as isize == -1 {
            // SAFETY: Reads this thread's last-error slot immediately after failed CreateFileW.
            unsafe { GetLastError() }
        } else {
            0
        };
        if h2 as isize != -1 {
            // SAFETY: `h2` was returned by `CreateFileW` above and is closed once here.
            unsafe { CloseHandle(h2) };
        }
        // SAFETY: `h1` was returned by `CreateFileW` above and is closed once here.
        unsafe { CloseHandle(h1) };
        assert_ne!(
            h2 as isize, -1,
            "second concurrent read open failed (err={err})"
        );

        // Write opens keep exclusive share == 0 semantics.
        let w1 = open(GENERIC_WRITE, 0);
        assert_ne!(w1 as isize, -1, "first write open failed");
        let w2 = open(GENERIC_WRITE, 0);
        // SAFETY: Reads this thread's last-error slot immediately after failed CreateFileW.
        let werr = unsafe { GetLastError() };
        // SAFETY: `w1` was returned by `CreateFileW` above and is closed once here.
        unsafe { CloseHandle(w1) };
        assert_eq!(w2 as isize, -1, "second concurrent write open must fail");
        assert_eq!(werr, ERROR_SHARING_VIOLATION);
    }

    // Single-instance: read-only open with share == 0 keeps exclusive semantics.
    {
        let _mi = MultiInstanceGuard::set(false);
        let h1 = open(GENERIC_READ, 0);
        assert_ne!(h1 as isize, -1, "single-instance first read open failed");
        let h2 = open(GENERIC_READ, 0);
        // SAFETY: Reads this thread's last-error slot immediately after failed CreateFileW.
        let err = unsafe { GetLastError() };
        // SAFETY: `h1` was returned by `CreateFileW` above and is closed once here.
        unsafe { CloseHandle(h1) };
        assert_eq!(h2 as isize, -1, "single-instance second read must fail");
        assert_eq!(err, ERROR_SHARING_VIOLATION);
    }

    let _ = std::fs::remove_dir_all(&base);
}
