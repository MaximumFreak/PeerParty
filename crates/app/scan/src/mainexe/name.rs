//! Helper functions for Unity `_Data` tracking and zero-alloc word normalization.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Words of a program's name that say how it was built, not what it is.
pub(super) const BUILD_WORDS: &[&str] = &[
    "win64", "win32", "x64", "x86", "64", "32", "shipping", "release", "final",
];

pub(super) fn record_data_dir(
    data_dirs: &mut HashSet<(PathBuf, String)>,
    parent: &Path,
    name: &OsStr,
) {
    let bytes = name.as_encoded_bytes();
    if let Some(stem_len) = bytes.len().checked_sub(5)
        && bytes
            .get(stem_len..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(b"_data"))
        && let Some(stem) = name.to_str().and_then(|s| s.get(..stem_len))
    {
        data_dirs.insert((parent.to_path_buf(), stem.to_ascii_lowercase()));
    }
}

/// Streams a name's normalized words into `out` (lower case, letters and digits only,
/// roman numerals as numbers, optionally skipping `BUILD_WORDS`) without per-word allocs.
pub(super) fn push_words_into(
    name: &str,
    skip_build: bool,
    out: &mut String,
    word_buf: &mut String,
) {
    const ROMAN: &[&str] = &["ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x"];
    out.clear();
    for w in name.split(|c: char| !c.is_alphanumeric()) {
        if w.is_empty() {
            continue;
        }
        word_buf.clear();
        for c in w.chars() {
            for lc in c.to_lowercase() {
                word_buf.push(lc);
            }
        }
        if let Some(i) = ROMAN.iter().position(|r| *r == word_buf.as_str()) {
            let n = i + 2;
            if n >= 10 {
                out.push('1');
                out.push(char::from(b'0' + (n - 10) as u8));
            } else {
                out.push(char::from(b'0' + n as u8));
            }
        } else if !skip_build || !BUILD_WORDS.contains(&word_buf.as_str()) {
            out.push_str(word_buf);
        }
    }
}

pub(super) fn names_folder_key(
    stem: &str,
    folder: &str,
    stem_buf: &mut String,
    word_buf: &mut String,
) -> bool {
    push_words_into(stem, true, stem_buf, word_buf);
    if stem_buf.chars().count() < 2 || folder.is_empty() {
        return false;
    }
    if stem_buf.starts_with(folder) {
        return true;
    }
    if stem_buf.chars().next() != folder.chars().next() {
        return false;
    }
    let mut rest = folder.chars();
    stem_buf.chars().all(|c| rest.any(|f| f == c))
}
