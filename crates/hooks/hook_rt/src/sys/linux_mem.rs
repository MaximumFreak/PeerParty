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
    if p >= start && p < end {
        let b = perms.as_bytes();
        if b.len() >= 4 {
            return Some((start, end.saturating_sub(start), [b[0], b[1], b[2], b[3]]));
        }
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
