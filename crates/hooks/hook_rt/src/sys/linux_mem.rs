//! Streaming Linux `/proc/self/maps` memory region probing.

use std::fs::File;
use std::io::{BufRead, BufReader};

/// Parses a single `/proc/self/maps` line, returning `(base, size, perms)` if `p`
/// lies within the mapping's `[start, end)` range.
pub(crate) fn parse_maps_line(line: &str, p: usize) -> Option<(usize, usize, [u8; 4])> {
    let mut parts = line.split_whitespace();
    let range = parts.next()?;
    let perms = parts.next()?;
    let (start_s, end_s) = range.split_once('-')?;
    let start = usize::from_str_radix(start_s, 16).ok()?;
    let end = usize::from_str_radix(end_s, 16).ok()?;
    if p >= start
        && p < end
        && let Some(&b) = perms.as_bytes().first_chunk::<4>()
    {
        return Some((start, end.saturating_sub(start), b));
    }
    None
}

/// Streams `/proc/self/maps` using a single reused buffer and returns `(base, size, perms)`
/// for the first mapping containing `p` (or `None` below 64 KiB / if unmapped).
pub(crate) fn region(p: usize) -> Option<(usize, usize, [u8; 4])> {
    if p < 0x1_0000 {
        return None;
    }
    let file = File::open("/proc/self/maps").ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Some(found) = parse_maps_line(&line, p) {
            return Some(found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_maps_line_matches_in_range_address() {
        let line = "55a1b2c00000-55a1b2c04000 r-xp 00001000 fd:01 12345 /usr/bin/app\n";
        assert_eq!(
            parse_maps_line(line, 0x55a1_b2c0_1234),
            Some((0x55a1_b2c0_0000, 0x4000, *b"r-xp"))
        );
        assert_eq!(parse_maps_line(line, 0x55a1_b2c0_4000), None);
        assert_eq!(parse_maps_line(line, 0x55a1_b2bf_ffff), None);
        assert_eq!(parse_maps_line("malformed", 0x1000), None);
    }

    #[test]
    fn parse_maps_line_edge_cases() {
        let anon = "7f0000000000-7f0000010000 rw-p 00000000 00:00 0\n";
        assert_eq!(
            parse_maps_line(anon, 0x7f00_0000_0000),
            Some((0x7f00_0000_0000, 0x10000, *b"rw-p"))
        );
        assert_eq!(
            parse_maps_line(anon, 0x7f00_0000_ffff),
            Some((0x7f00_0000_0000, 0x10000, *b"rw-p"))
        );
        assert_eq!(parse_maps_line(anon, 0x7f00_0001_0000), None);

        // Inverted or empty ranges never match.
        assert_eq!(parse_maps_line("2000-2000 rw-p 0 0:0 0", 0x2000), None);
        assert_eq!(parse_maps_line("3000-2000 rw-p 0 0:0 0", 0x2500), None);

        // Short permissions, missing fields, and invalid hex fail cleanly.
        assert_eq!(parse_maps_line("1000-2000 rw", 0x1500), None);
        assert_eq!(parse_maps_line("1000-2000", 0x1500), None);
        assert_eq!(parse_maps_line("zzzz-2000 r--p", 0x1500), None);
        assert_eq!(parse_maps_line("1000-zzzz r--p", 0x1500), None);
        assert_eq!(parse_maps_line("1000 r--p", 0x1500), None);
        assert_eq!(parse_maps_line("", 0x1500), None);
    }

    #[test]
    fn region_reports_live_heap_and_rejects_low_addresses() {
        let buf = vec![0u8; 4096];
        let p = buf.as_ptr().addr();
        let (_, size, perms) = region(p).expect("live heap allocation should be mapped");
        assert!(size >= buf.len());
        assert_eq!(perms[0], b'r');
        assert_eq!(perms[1], b'w');
        assert_eq!(region(0), None);
        assert_eq!(region(0x1000), None);
    }
}
