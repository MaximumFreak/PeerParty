//! Finding a function in a module by its bytes: a pattern of hex bytes with `?` / `??`
//! wildcards ("40 53 48 83 EC 20 ?? 8B D9"), as the player writes them in the hooks file
//! (config/hooks.rs). Only a module's executable sections are searched, and a pattern
//! counts only when it matches exactly one place: one that matches several would hook
//! whichever came first, maybe not the function meant.

use crate::sys::pe;

/// Maximum byte length allowed in a scan pattern.
pub const MAX_LEN: usize = 256;
/// Minimum number of non-wildcard fixed bytes required in a scan pattern.
pub const MIN_FIXED: usize = 6;

/// Compiled byte signature with optional wildcard positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    /// Each byte, None for a wildcard.
    bytes: Vec<Option<u8>>,
    /// Where the first fixed byte is: the search looks for it, then compares the rest.
    anchor: usize,
}

/// Where a pattern matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// No match was found.
    Nowhere,
    /// Exactly one match was found at this address.
    At(usize),
    /// In this many places (counting stops at a few).
    Many(usize),
}

/// Error returned when parsing a hex byte scan pattern fails.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PatternParseError {
    /// Pattern exceeds [`MAX_LEN`] bytes.
    #[error("longer than {MAX_LEN} bytes")]
    TooLong,
    /// Token is neither a two-digit hex byte nor `?`/`??`.
    #[error("{0:?} is not a hex byte or ??")]
    InvalidToken(String),
    /// Pattern has fewer than [`MIN_FIXED`] non-wildcard bytes.
    #[error("only {0} fixed bytes, at least {MIN_FIXED} needed")]
    TooFewFixedBytes(usize),
}

/// Finds the first occurrence of `needle` in `haystack` using a safe `u64` SWAR zero-byte scan.
fn find_byte_swar(haystack: &[u8], needle: u8) -> Option<usize> {
    let mask = u64::from_le_bytes([needle; 8]);
    let (chunks, rem) = haystack.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let x = u64::from_le_bytes(*chunk) ^ mask;
        let has_zero = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        if has_zero != 0 {
            return Some(ci * 8 + (has_zero.trailing_zeros() / 8) as usize);
        }
    }
    rem.iter()
        .position(|&b| b == needle)
        .map(|i| chunks.len() * 8 + i)
}

/// Static rarity heuristic for choosing a scan anchor byte (higher = rarer, preferred).
const fn anchor_score(b: u8) -> u8 {
    match b {
        0x00 => 0,
        0xCC | 0x90 => 1,
        0x48 | 0x8B | 0x89 | 0xFF => 2,
        0x40 | 0x83 | 0x55 | 0x53 | 0x57 | 0x56 => 3,
        _ => 4,
    }
}

impl Pattern {
    /// Parses a whitespace-separated hex pattern with `?` / `??` wildcards.
    pub fn parse(text: &str) -> Result<Pattern, PatternParseError> {
        let mut bytes = Vec::new();
        for token in text.split_whitespace() {
            if bytes.len() == MAX_LEN {
                return Err(PatternParseError::TooLong);
            }
            if token.chars().all(|c| c == '?') && token.len() <= 2 {
                bytes.push(None);
                continue;
            }
            match u8::from_str_radix(token, 16) {
                Ok(b) if token.len() == 2 => bytes.push(Some(b)),
                _ => return Err(PatternParseError::InvalidToken(token.to_string())),
            }
        }
        let fixed = bytes.iter().filter(|b| b.is_some()).count();
        if fixed < MIN_FIXED {
            return Err(PatternParseError::TooFewFixedBytes(fixed));
        }
        let anchor = bytes
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (*b).map(|v| (anchor_score(v), i)))
            .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
            .map_or(0, |(_, i)| i);
        Ok(Pattern { bytes, anchor })
    }

    /// Where it matches in `hay` (offsets), at most `max` of them.
    pub fn matches(&self, hay: &[u8], max: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let Some(&Some(first)) = self.bytes.get(self.anchor) else {
            return out;
        };
        if hay.len() < self.bytes.len() {
            return out;
        }
        let last_start = hay.len() - self.bytes.len();
        let mut from = 0;
        while from <= last_start && out.len() < max {
            // The anchor byte's next place, then the whole pattern there.
            let Some(window) = hay.get(from + self.anchor..=last_start + self.anchor) else {
                break;
            };
            let Some(i) = find_byte_swar(window, first) else {
                break;
            };
            let start = from + i;
            if let Some(tail) = hay.get(start..)
                && self
                    .bytes
                    .iter()
                    .zip(tail)
                    .all(|(p, h)| p.is_none_or(|p| p == *h))
            {
                out.push(start);
            }
            from = start + 1;
        }
        out
    }
}

/// Keeps a loaded module pinned for the duration of a background scan so FreeLibrary
/// on another thread cannot unmap it mid-read.
#[cfg(windows)]
struct Pinned(windows_sys::Win32::Foundation::HMODULE);

#[cfg(windows)]
impl Drop for Pinned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was pinned via `GetModuleHandleExW` and is released once on drop.
            unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
        }
    }
}

#[cfg(windows)]
fn pin_module(base: usize) -> Option<Pinned> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW,
    };
    let mut h = std::ptr::null_mut();
    // SAFETY: `GetModuleHandleExW` with `FROM_ADDRESS` pins the module owning `base` if valid.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            base as *const u16,
            &mut h,
        )
    };
    if ok == 0 {
        return None;
    }
    let guard = Pinned(h);
    (h as usize == base).then_some(guard)
}

/// Where `pattern` is in the executable sections of the module loaded at `base`. A
/// section the process can't read (a packer's, still locked) is skipped.
pub fn find(base: usize, pattern: &Pattern) -> Found {
    if base < 0x1_0000 {
        return Found::Nowhere;
    }
    // Outside the loader lock (retry scans), pin the module so an unload can't unmap it
    // under us; under the loader lock the module can't unload, and FreeLibrary mustn't run.
    #[cfg(windows)]
    let _pinned = if crate::sys::watch_in_loader() {
        if !crate::sys::read::readable(base, 64) {
            return Found::Nowhere;
        }
        None
    } else {
        let Some(p) = pin_module(base) else {
            return Found::Nowhere;
        };
        Some(p)
    };
    #[cfg(not(windows))]
    if !crate::sys::read::readable(base, 64) {
        return Found::Nowhere;
    }
    // SAFETY: `base` is either pinned by `_pinned` or protected by the OS loader lock.
    let Ok(ranges) = (unsafe { pe::code_ranges(base as *const u8) }) else {
        return Found::Nowhere;
    };
    let mut found = Vec::with_capacity(3);
    for (at, len) in ranges {
        if !crate::sys::read::readable(at, len) {
            continue;
        }
        // SAFETY: the whole range is mapped and readable, checked just above; the module
        // is either pinned or held by the loader lock for the duration of this scan.
        let hay = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
        found.extend(
            pattern
                .matches(hay, 3 - found.len())
                .into_iter()
                .map(|o| at + o),
        );
        if found.len() >= 2 {
            break;
        }
    }
    match found.as_slice() {
        [] => Found::Nowhere,
        [one] => Found::At(*one),
        many => Found::Many(many.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_parse() {
        let p = Pattern::parse("40 53 48 83 ec 20 ?? 8B D9 ? 85").unwrap();
        assert_eq!(p.bytes.len(), 11);
        assert_eq!(p.bytes[6], None);
        assert_eq!(p.bytes[9], None);
        assert_eq!(p.bytes[4], Some(0xEC));
        let p = Pattern::parse("?? ?? 01 02 03 04 05 06").unwrap();
        assert_eq!(p.anchor, 2);
        let p = Pattern::parse("48 8B 00 CC 90 A7 55 83").unwrap();
        assert_eq!(p.bytes.get(p.anchor), Some(&Some(0xA7)));
        assert!(Pattern::parse("").is_err());
        assert!(
            Pattern::parse("01 02 03 04 05").is_err(),
            "too few fixed bytes"
        );
        assert!(
            Pattern::parse("01 02 03 ?? ?? ?? 04 05").is_err(),
            "wildcards don't count"
        );
        assert!(Pattern::parse("01 02 03 04 05 0G").is_err());
        assert!(Pattern::parse("01 02 03 04 05 123").is_err());
        assert!(Pattern::parse("01 02 03 04 05 06 ???").is_err());
        assert!(Pattern::parse(&"AA ".repeat(MAX_LEN)).is_ok());
        assert!(Pattern::parse(&"AA ".repeat(MAX_LEN + 1)).is_err());
    }

    #[test]
    fn patterns_match_with_wildcards() {
        let p = Pattern::parse("?? 10 11 12 ?? 14 15 16").unwrap();
        let mut hay = vec![0u8; 64];
        hay[20..28].copy_from_slice(&[0xFF, 0x10, 0x11, 0x12, 0x77, 0x14, 0x15, 0x16]);
        assert_eq!(p.matches(&hay, 3), vec![20]);
        hay[50..58].copy_from_slice(&[0x00, 0x10, 0x11, 0x12, 0x00, 0x14, 0x15, 0x16]);
        assert_eq!(p.matches(&hay, 3), vec![20, 50]);
        assert_eq!(p.matches(&hay, 1), vec![20]);
        // At the very end, and not past it.
        let end = [0u8, 0x10, 0x11, 0x12, 0, 0x14, 0x15, 0x16];
        assert_eq!(p.matches(&end, 3), vec![0]);
        assert_eq!(p.matches(&end[..7], 3), Vec::<usize>::new());
        // Near misses.
        assert_eq!(
            p.matches(&[0, 0x10, 0x11, 0x12, 0, 0x14, 0x15, 0x17], 3),
            Vec::<usize>::new()
        );
    }

    /// A function of this test's own image, found by its first bytes and only there.
    #[cfg(windows)]
    #[test]
    fn finds_a_function_in_a_loaded_module() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: Passing null returns the current process's mapped image base.
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        // SAFETY: `base` is this test process's mapped executable image.
        let ranges = unsafe { pe::code_ranges(base as *const u8).unwrap() };
        let (at, len) = ranges[0];
        // SAFETY: `(at, len)` is an executable section range within the mapped process image.
        let code = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
        // Some 32-byte run in the code that occurs once: its pattern finds it.
        let unique = (0..len.saturating_sub(32)).step_by(997).find_map(|o| {
            let text: Vec<String> = code[o..o + 32].iter().map(|b| format!("{b:02X}")).collect();
            let p = Pattern::parse(&text.join(" ")).ok()?;
            (find(base, &p) == Found::At(at + o)).then_some(o)
        });
        assert!(unique.is_some(), "no unique 32-byte run found");
        // A run of one repeated byte isn't unique.
        let p = Pattern::parse(&"CC ".repeat(8)).unwrap();
        assert!(matches!(find(base, &p), Found::Many(_) | Found::Nowhere));
        assert_eq!(find(0, &p), Found::Nowhere);
        assert_eq!(find(0x1000, &p), Found::Nowhere, "below minimum base");
        // Reserve (uncommitted, unreadable) memory >= 0x1_0000 so the test doesn't
        // collide with a low-mapped module on 32-bit x86 Windows.
        {
            use windows_sys::Win32::System::Memory::{
                MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
            };
            // SAFETY: Reserving a standalone 64 KiB `PAGE_NOACCESS` region takes a null hint.
            let unmapped =
                unsafe { VirtualAlloc(std::ptr::null(), 0x1_0000, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!unmapped.is_null(), "VirtualAlloc reserve failed");
            assert_eq!(
                find(unmapped as usize, &p),
                Found::Nowhere,
                "unmapped address"
            );
            // SAFETY: `unmapped` was just returned by `VirtualAlloc(..., MEM_RESERVE, ...)`.
            unsafe { VirtualFree(unmapped, 0, MEM_RELEASE) };
        }
        assert_eq!(find(base + 0x1000, &p), Found::Nowhere, "not a module base");
    }

    #[test]
    fn find_byte_swar_edges_and_offsets() {
        assert_eq!(find_byte_swar(&[], 0x00), None);
        assert_eq!(find_byte_swar(&[], 0xFF), None);

        for len in 1..8 {
            let mut buf = vec![0xAA; len];
            assert_eq!(find_byte_swar(&buf, 0x55), None);
            for pos in 0..len {
                buf[pos] = 0x55;
                assert_eq!(find_byte_swar(&buf, 0x55), Some(pos));
                buf[pos] = 0xAA;
            }
        }

        let needles = [0x00u8, 0x01, 0x7F, 0x80, 0xFF];
        for &needle in &needles {
            let filler = needle.wrapping_add(1);
            let mut buf = vec![filler; 24];
            assert_eq!(find_byte_swar(&buf, needle), None);

            // Verify adjacent and high-bit-flipped bytes produce no SWAR false positives.
            let near = [
                needle.wrapping_add(1),
                needle.wrapping_sub(1),
                needle ^ 0x80,
                needle.wrapping_add(1),
                needle.wrapping_sub(1),
                needle ^ 0x80,
                needle.wrapping_add(1),
                needle.wrapping_sub(1),
            ];
            let mut near_buf = Vec::with_capacity(24);
            for _ in 0..3 {
                near_buf.extend_from_slice(&near);
            }
            assert_eq!(find_byte_swar(&near_buf, needle), None);

            for pos in 0..24 {
                buf[pos] = needle;
                assert_eq!(find_byte_swar(&buf, needle), Some(pos));
                buf[pos] = filler;
            }
        }

        // Multiple matches in the same 8-byte word return the earliest offset.
        let multi = [0x11, 0x22, 0x33, 0x55, 0x44, 0x55, 0x66, 0x55];
        assert_eq!(find_byte_swar(&multi, 0x55), Some(3));
    }

    #[test]
    fn pattern_matches_repeated_false_anchors_and_parity() {
        let Ok(p) = Pattern::parse("?? 48 83 EC 20 8B ?? D9") else {
            panic!("valid pattern failed to parse");
        };
        let mut hay = vec![0x48u8; 257];
        // Non-overlapping 8-byte placements spanning mod-8 boundaries (0, 7, 0, 1, 6, 7, 0, 1).
        let expected = [0usize, 15, 24, 33, 46, 63, 128, 249];
        for &off in &expected {
            hay[off..off + 8].copy_from_slice(&[0x90, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x00, 0xD9]);
        }

        let got = p.matches(&hay, expected.len() + 1);
        assert_eq!(got, expected);
        assert_eq!(p.matches(&hay, 3), &expected[..3]);
        assert_eq!(p.matches(&hay, 0), Vec::<usize>::new());

        // Verify exact parity with a naive byte-by-byte anchor scan.
        let Some(first) = p.bytes[p.anchor] else {
            panic!("pattern missing anchor byte");
        };
        let mut naive = Vec::new();
        let last_start = hay.len() - p.bytes.len();
        let mut from = 0;
        while from <= last_start {
            let window = &hay[from + p.anchor..=last_start + p.anchor];
            let Some(i) = window.iter().position(|&b| b == first) else {
                break;
            };
            let start = from + i;
            if p.bytes
                .iter()
                .zip(&hay[start..])
                .all(|(pat, h)| pat.is_none_or(|b| b == *h))
            {
                naive.push(start);
            }
            from = start + 1;
        }
        assert_eq!(got, naive);
    }
}
