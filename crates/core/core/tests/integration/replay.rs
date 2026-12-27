//! Deterministic offline trace-replay harness for wire frames, discovery beacons,
//! and redacted JSONL trace envelopes.
//!
//! Runs completely offline with zero sockets, timers, or live game processes, verifying
//! that recorded JSONL fixtures decode, redact, and hash identically across replays.

use std::net::Ipv4Addr;

use peerparty_core::hash::fnv1a64;
use peerparty_core::redact::{self, RedactedIp};
use peerparty_core::{PeerId, fuzz_wire_beacon, fuzz_wire_msg, hex, test_beacon};

fn decode_hex_vec(s: &str) -> Option<Vec<u8>> {
    let bytes = s.trim().as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = match pair[0] {
            b'0'..=b'9' => pair[0] - b'0',
            b'a'..=b'f' => pair[0] - b'a' + 10,
            b'A'..=b'F' => pair[0] - b'A' + 10,
            _ => return None,
        };
        let lo = match pair[1] {
            b'0'..=b'9' => pair[1] - b'0',
            b'a'..=b'f' => pair[1] - b'a' + 10,
            b'A'..=b'F' => pair[1] - b'A' + 10,
            _ => return None,
        };
        out.push((hi << 4) | lo);
    }
    Some(out)
}

/// Maximum accepted JSONL trace line length for replay fixtures.
const MAX_FIXTURE_LINE: usize = 4096;

/// Recorded JSONL trace fixture covering:
/// - discovery beacon bytes (`kind="beacon"`)
/// - valid and malformed LAN wire frames (`kind="wire"`)
/// - redacted diagnostic/log lines (`kind="log"`)
const FIXTURE_JSONL: &str = concat!(
    r#"{"seq":1,"kind":"beacon","game":"example-game","port":42424}"#,
    "\n",
    // Msg::Moved (tag 17)
    r#"{"seq":2,"kind":"wire","hex":"11"}"#,
    "\n",
    // Msg::Ack { recv: 42 } (tag 20 + little-endian u64)
    r#"{"seq":3,"kind":"wire","hex":"142a00000000000000"}"#,
    "\n",
    // Msg::Bye (tag 21)
    r#"{"seq":4,"kind":"wire","hex":"15"}"#,
    "\n",
    // Msg::Leave { lobby: "lobby-1" } (tag 7 + u32 len + utf8)
    r#"{"seq":5,"kind":"wire","hex":"07070000006c6f6262792d31"}"#,
    "\n",
    // Msg::Resend { from: 9 } (tag 26 + little-endian u64)
    r#"{"seq":6,"kind":"wire","hex":"1a0900000000000000"}"#,
    "\n",
    // Msg::Numbered { n: 3, msg: Msg::Leave { lobby: "ab" } }
    r#"{"seq":7,"kind":"wire","hex":"19030000000000000007020000006162"}"#,
    "\n",
    // Malformed / hostile frames: truncated header, nested Numbered, unknown tag
    r#"{"seq":8,"kind":"wire","hex":"19"}"#,
    "\n",
    r#"{"seq":9,"kind":"wire","hex":"19010000000000000019020000000000000015"}"#,
    "\n",
    r#"{"seq":10,"kind":"wire","hex":"ffdeadbeef"}"#,
    "\n",
    // Redacted log lines carrying synthetic TEST-NET-3 IP and user path
    r#"{"seq":11,"kind":"log","msg":"peer 203.0.113.42:7777 connected from C:\\Users\\Alice\\game.exe"}"#,
    "\n",
    r#"{"seq":12,"kind":"log","msg":"gap: example/call missing for /home/bob/games/sample"}"#,
    "\n",
);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplaySummary {
    frames: usize,
    beacons: usize,
    wire_frames: usize,
    log_lines: usize,
    transcript_hash: u64,
    redacted_lines: Vec<String>,
}

/// Minimal deterministic field extractor for flat JSONL fixture objects.
fn json_str<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = i.saturating_add(2),
            b'"' => return line.get(start..i),
            _ => i += 1,
        }
    }
    None
}

fn json_u64(line: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = line.get(start..)?;
    let end = rest
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(rest.len());
    rest.get(..end)?.parse::<u64>().ok()
}

fn replay_fixture(jsonl: &str, peer_id: PeerId) -> ReplaySummary {
    let mut transcript = Vec::new();
    let mut redacted_lines = Vec::new();
    let mut frames = 0usize;
    let mut beacons = 0usize;
    let mut wire_frames = 0usize;
    let mut log_lines = 0usize;
    let mut prev_seq = 0u64;

    for raw in jsonl.lines() {
        assert!(
            raw.len() <= MAX_FIXTURE_LINE,
            "fixture line exceeded cap: {}",
            raw.len()
        );
        let seq = json_u64(raw, "seq").expect("fixture seq");
        assert!(seq > prev_seq, "fixture seq must strictly increase");
        prev_seq = seq;

        let kind = json_str(raw, "kind").expect("fixture kind");
        match kind {
            "beacon" => {
                let game = json_str(raw, "game").expect("beacon game");
                let port = json_u64(raw, "port").expect("beacon port") as u16;
                let encoded = test_beacon(game, peer_id, port);
                fuzz_wire_beacon(&encoded);
                // Re-encoding the same beacon with a truncated tail must stay panic-free.
                if encoded.len() > 2 {
                    fuzz_wire_beacon(&encoded[..encoded.len() - 2]);
                }
                let digest = fnv1a64(&encoded);
                transcript.extend_from_slice(&seq.to_le_bytes());
                transcript.extend_from_slice(&digest.to_le_bytes());
                beacons += 1;
            }
            "wire" => {
                let payload_hex = json_str(raw, "hex").expect("wire hex");
                let bytes = decode_hex_vec(payload_hex).expect("valid fixture hex");
                assert_eq!(hex(&bytes), payload_hex.to_ascii_lowercase());
                fuzz_wire_msg(&bytes);
                let digest = fnv1a64(&bytes);
                transcript.extend_from_slice(&seq.to_le_bytes());
                transcript.extend_from_slice(&digest.to_le_bytes());
                wire_frames += 1;
            }
            "log" => {
                let raw_msg = json_str(raw, "msg").expect("log msg");
                let unescaped = raw_msg.replace("\\\\", "\\");
                let scrubbed = redact::scrub("peer", &unescaped, redact::stand_in(&peer_id.0));
                let after_ip = scrubbed.as_deref().unwrap_or(&unescaped);
                let cleaned = redact::log_line(after_ip);
                transcript.extend_from_slice(&seq.to_le_bytes());
                transcript.extend_from_slice(cleaned.as_bytes());
                redacted_lines.push(cleaned.into_owned());
                log_lines += 1;
            }
            other => panic!("unexpected fixture kind: {other}"),
        }
        frames += 1;
    }

    ReplaySummary {
        frames,
        beacons,
        wire_frames,
        log_lines,
        transcript_hash: fnv1a64(&transcript),
        redacted_lines,
    }
}

#[test]
fn offline_trace_replay_is_deterministic_and_redacts_pii() {
    let peer_id = PeerId([
        0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xa9, 0xba, 0xcb, 0xdc, 0xed, 0xfe,
        0x0f,
    ]);

    let first = replay_fixture(FIXTURE_JSONL, peer_id);
    let second = replay_fixture(FIXTURE_JSONL, peer_id);

    assert_eq!(first, second, "replay must be strictly deterministic");
    assert_eq!(first.frames, 12);
    assert_eq!(first.beacons, 1);
    assert_eq!(first.wire_frames, 9);
    assert_eq!(first.log_lines, 2);

    assert!(!first.redacted_lines[0].contains("203.0.113.42"));
    assert!(!first.redacted_lines[0].contains("Alice"));
    assert!(!first.redacted_lines[1].contains("bob"));

    // Confirm RedactedIp formatting is stable across repeated calls.
    let ip_a = RedactedIp::from(Ipv4Addr::new(203, 0, 113, 42)).to_string();
    let ip_b = RedactedIp::from(Ipv4Addr::new(203, 0, 113, 42)).to_string();
    assert_eq!(ip_a, ip_b);
    assert!(ip_a.starts_with("peer-"));
}
