use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::adopt::steam_names;
use super::copy::{
    copy_fresh, copy_newer, is_empty_dir, remove_any, set_aside_unreadable, worth_copying,
};
use super::state::{Pair, add_pair};
use super::touch::{might_match_a, might_match_w, sources_of};
use super::write_whole;

fn pair(ours: &str, from: &str, once: bool, fallback: bool) -> Pair {
    Pair {
        ours: ours.into(),
        ours_lower: ours.to_ascii_lowercase(),
        from: from.into(),
        once,
        fallback,
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peerparty-saves-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn sources_of_handles_forward_slashes_and_trailing_separators() {
    let pairs = vec![pair("2147483714", "4660", true, false)];
    let got = sources_of(
        "C:/Steam/userdata/2147483714/123450/remote/save.dat",
        &pairs,
    );
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "C:/Steam/userdata/2147483714/123450");
    assert_eq!(got[0].1, "C:/Steam/userdata/4660/123450");

    let mixed = sources_of(r"C:/Saves\2147483714/slot/", &pairs);
    assert_eq!(mixed[0].0, r"C:/Saves\2147483714");
    assert_eq!(mixed[0].1, r"C:/Saves\4660");
}

#[test]
fn sources_of_matches_punctuation_delimited_ids_and_stops_at_first_component() {
    let pairs = vec![pair("76561202255233024", "76561198000000001", false, false)];
    for path in [
        r"D:\Saves\user_76561202255233024.sav",
        r"D:\Saves\user-76561202255233024.sav",
        r"D:\Saves\76561202255233024 save.dat",
        r"D:\Saves\76561202255233024\nested\76561202255233024\file.sav",
    ] {
        let got = sources_of(path, &pairs);
        assert_eq!(got.len(), 1, "expected single match for {path}");
        assert!(got[0].1.contains("76561198000000001"), "{got:?}");
    }
    assert!(sources_of(r"D:\Saves\a76561202255233024\save.dat", &pairs).is_empty());
    assert!(sources_of(r"D:\Saves\76561202255233024z\save.dat", &pairs).is_empty());
    assert!(sources_of(r"D:\Saves\076561202255233024\save.dat", &pairs).is_empty());
}

#[test]
fn add_pair_rejects_empty_and_self_referencing_entries() {
    assert!(!add_pair("", "1234", true, false));
    assert!(!add_pair("abc123", "ABC123", false, false));
    assert!(!add_pair("abc123", "abc123", true, true));
    assert!(!add_pair("abc123", "", false, false));
    assert!(!add_pair("abc123", "", true, false));
    assert!(!add_pair("abc123", "", false, true));
}

#[test]
fn sources_of_preserves_order_once_and_fallback_flags() {
    let pairs = vec![
        pair("999", "888", true, false),
        pair("999", "777", false, false),
        pair("999", "666", true, true),
    ];
    let got = sources_of(r"C:\Game\999\slot.bin", &pairs);
    assert_eq!(
        got,
        vec![
            (r"C:\Game\999".into(), r"C:\Game\888".into(), true, false),
            (r"C:\Game\999".into(), r"C:\Game\777".into(), false, false),
            (r"C:\Game\999".into(), r"C:\Game\666".into(), true, true),
        ]
    );
    assert!(sources_of(r"C:\Game\999\slot.bin", &[]).is_empty());
}

#[test]
fn worth_copying_filters_unc_devices_userdata_and_peerparty_internals() {
    let temp = Some("C:/Users/x/Temp/");
    for blocked in [
        r"\\?\UNC\.\pipe\4660",
        r"\\.\COM1",
        r"\\?\GlobalRoot\Device\Harddisk0\4660",
        r"C:\Steam\USERDATA\4660",
        r"C:\Users\x\AppData\Local\peerparty\peers\abc123",
        r"C:\Users\x\AppData\Local\PeerParty\IDENTITY\abc123",
        r"C:\Users\x\Temp\game\4660",
        "c:/users/x/temp/4660",
    ] {
        assert!(!worth_copying(blocked, temp), "should reject {blocked}");
    }
    for allowed in [
        r"C:\Users\x\TempBackup\4660",
        r"C:\Users\x\AppData\Local\peerparty\other\abc123",
        r"D:\Saves\4660",
    ] {
        assert!(worth_copying(allowed, temp), "should allow {allowed}");
    }
}

#[test]
fn steam_names_deduplicates_when_low_account_ids_match() {
    let own = 0x0110_0001_8000_0042u64;
    let same_low = 0x0110_0002_8000_0042u64;
    let names = steam_names(own, same_low);
    assert_eq!(names.len(), 3, "expected no duplicate u32 account pair");
    assert!(!names.contains(&(String::from("2147483714"), String::from("2147483714"))));

    let diff_low = 0x0110_0001_0000_1234u64;
    assert_eq!(steam_names(own, diff_low).len(), 4);
}

#[test]
fn copy_newer_skips_same_mtime_overwrites_older_and_errors_on_missing() {
    let base = temp_dir("copy-newer-edge");
    let src = base.join("src.sav");
    let dst = base.join("dst.sav");
    assert!(copy_newer(&base.join("missing.sav"), &dst).is_err());

    let t = SystemTime::now() - Duration::from_secs(60);
    std::fs::write(&src, b"v1").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_modified(t)
        .unwrap();
    assert_eq!(copy_newer(&src, &dst).unwrap(), 1);
    std::fs::File::options()
        .write(true)
        .open(&dst)
        .unwrap()
        .set_modified(t)
        .unwrap();
    assert_eq!(copy_newer(&src, &dst).unwrap(), 0);

    std::fs::write(&src, b"v2").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_modified(t + Duration::from_secs(10))
        .unwrap();
    assert_eq!(copy_newer(&src, &dst).unwrap(), 1);
    assert_eq!(std::fs::read(&dst).unwrap(), b"v2");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn copy_fresh_clears_stale_staged_file_and_cleans_up_on_error() {
    let base = temp_dir("copy-fresh-edge");
    let old = base.join("old.sav");
    let new = base.join("new.sav");
    let staged = base.join("new.sav.peerparty-copy");
    std::fs::write(&old, b"good").unwrap();
    std::fs::write(&staged, b"partial").unwrap();

    assert_eq!(copy_fresh(&old, &new).unwrap(), 1);
    assert!(!staged.exists());
    assert_eq!(std::fs::read(&new).unwrap(), b"good");

    let dst2 = base.join("dst2.sav");
    let staged2 = base.join("dst2.sav.peerparty-copy");
    assert!(copy_fresh(&base.join("missing.sav"), &dst2).is_err());
    assert!(!dst2.exists());
    assert!(!staged2.exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn is_empty_dir_and_remove_any_handle_files_dirs_and_missing_paths() {
    let base = temp_dir("empty-remove");
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(is_empty_dir(&empty));

    let file = empty.join("a.bin");
    std::fs::write(&file, b"data").unwrap();
    assert!(!is_empty_dir(&empty));
    assert!(!is_empty_dir(&file));
    assert!(!is_empty_dir(&base.join("missing")));

    remove_any(&file).unwrap();
    assert!(!file.exists());
    assert!(is_empty_dir(&empty));
    remove_any(&empty).unwrap();
    assert!(!empty.exists());
    remove_any(&base.join("missing")).unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn set_aside_unreadable_renames_file_and_ignores_missing() {
    let base = temp_dir("set-aside");
    let bad = base.join("store.json");
    std::fs::write(&bad, b"{corrupt").unwrap();
    set_aside_unreadable(&bad, "test");
    assert!(!bad.exists());
    let names: Vec<String> = std::fs::read_dir(&base)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1);
    assert!(names[0].starts_with("store.json.unreadable-"), "{names:?}");
    // Missing path must not panic or create files.
    set_aside_unreadable(&base.join("absent.json"), "test");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn might_match_prefilters_reject_null_and_low_pointers_and_allow_relative() {
    // SAFETY: Null and low (< 0x10000) pointers are rejected before any dereference.
    unsafe {
        assert!(!might_match_w(std::ptr::null()));
        assert!(!might_match_w(0x1000 as *const u16));
        assert!(!might_match_a(std::ptr::null()));
        assert!(!might_match_a(0x1000 as *const u8));
    }
    let rel_w: Vec<u16> = "saves\\slot1.dat\0".encode_utf16().collect();
    // SAFETY: `rel_w` and the C string literal are live NUL-terminated buffers.
    unsafe {
        assert!(might_match_w(rel_w.as_ptr()));
        assert!(might_match_a(c"saves\\slot1.dat".as_ptr().cast()));
    }
    // Exercise the heap-spill path beyond the 512-element stack buffer.
    let long_rel_a = format!("{}\0", "a".repeat(700));
    let long_rel_w: Vec<u16> = long_rel_a.encode_utf16().collect();
    // SAFETY: `long_rel_w` and `long_rel_a` are live NUL-terminated buffers.
    unsafe {
        assert!(might_match_w(long_rel_w.as_ptr()));
        assert!(might_match_a(long_rel_a.as_ptr()));
    }
}

#[test]
fn sources_of_handles_non_ascii_paths_without_panicking() {
    let pairs = vec![pair("76561202255233024", "76561198000000001", false, false)];
    let got = sources_of(r"C:\Users\José\日本語\76561202255233024\slot.sav", &pairs);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, r"C:\Users\José\日本語\76561202255233024");
    assert_eq!(got[0].1, r"C:\Users\José\日本語\76561198000000001");
    // Empty needle must terminate cleanly instead of looping forever.
    let empty_needle = vec![pair("", "abc", false, false)];
    let _ = sources_of(r"C:\Users\José\save.dat", &empty_needle);
}

#[test]
fn write_whole_rejects_paths_without_filename() {
    assert!(write_whole(Path::new(""), b"x").is_err());
    assert!(write_whole(Path::new(r"C:\"), b"x").is_err());
}
