//! Ports for tests: blocks of consecutive ones on 127.0.0.1 that no other test process on
//! this PC is using, however many run at once (two `cargo test`s, the 32-bit run beside
//! the 64-bit one, the suite's SDK pairs).
//!
//! The range is 10000..32768, cut into blocks of `BLOCK` ports. Blocks outside the range
//! the OS hands out ephemeral ports from (to sockets bound to port 0) go first, so a port
//! inside a claimed block isn't handed to another test's socket after `binds` checked it.
//! That range is a setting (`net.ipv4.ip_local_port_range` on Linux, by default
//! 32768..60999; `netsh int ipv4 show dynamicport` on Windows, by default 49152..65535,
//! and some installs widen it to 1024..65535): it is read (`ephemeral`), and blocks inside
//! it are only taken once no other is left. A process claims a block with a lock file in the
//! temp folder (`peerparty-test-ports\<block>.lock`), held until it exits (or crashes: the
//! OS lets go), and only once each of its ports binds for TCP and UDP right now: Windows
//! keeps ranges of ports out of use (`netsh int ipv4 show excludedportrange protocol=tcp`),
//! and another program may hold one. A block that's taken or won't bind is passed over.
//!
//! Scripts can claim blocks too (tests/run_all.ps1 does for its two-copy jobs): a file
//! held open with no sharing reads as taken here.
//!
//! `turn` caps how many of the heavy tests (engines meeting over loopback) run at once
//! on this PC, across every test process: with 48 at once (three runs side by side) a
//! few lost their timing races, a goodbye or a path switch arriving after a test's
//! deadline, though the CPU was mostly idle.

use crate::sync::Mutex;
use std::fs::{File, OpenOptions};
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::sync::OnceLock;

/// Ports in a block.
pub const BLOCK: u16 = 64;
const FIRST: u16 = 10_000;
const END: u16 = 32_768;

/// This process's claimed blocks' lock files, kept open until it exits.
static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

/// The first of `n` (1..=`BLOCK`) consecutive ports that bind on 127.0.0.1 for TCP and
/// UDP, kept from every other test on this PC for as long as this process runs. Each call
/// claims a block of its own.
#[expect(
    clippy::panic,
    reason = "test-only port allocator fails fast when exhausted"
)]
pub fn claim(n: u16) -> u16 {
    assert!(
        (1..=BLOCK).contains(&n),
        "a test claims 1..={BLOCK} ports at a time, not {n}"
    );
    let blocks = (END - FIRST) / BLOCK;
    let dir = std::env::temp_dir().join("peerparty-test-ports");
    let _ = std::fs::create_dir_all(&dir);
    // Somewhere random to start, so processes started together don't all try the same
    // blocks first.
    let start = u16::from_le_bytes(crate::crypto::random_array::<2>()) % blocks;
    let mut held = HELD.lock();
    let ephemeral = ephemeral();
    // Blocks clear of the ephemeral range first, then the others.
    let order = (0..blocks).map(|i| (start + i) % blocks);
    let (clear, inside): (Vec<u16>, Vec<u16>) =
        order.partition(|b| !overlaps(ephemeral, FIRST + b * BLOCK));
    for block in clear.into_iter().chain(inside) {
        let base = FIRST + block * BLOCK;
        let Ok(file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{block}.lock")))
        else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        if (base..base + n).all(binds) {
            held.push(file);
            return base;
        }
    }
    panic!("no block of {n} free ports in {FIRST}..{END} on 127.0.0.1");
}

/// Whether the block starting at `base` has a port in one of `ranges` (start, end
/// exclusive).
fn overlaps(ranges: &[(u32, u32)], base: u16) -> bool {
    let (lo, hi) = (u32::from(base), u32::from(base) + u32::from(BLOCK));
    ranges.iter().any(|&(a, b)| lo < b && a < hi)
}

/// The ranges (start, end exclusive) this PC hands ephemeral ports out of, for TCP and
/// UDP; the OS's default where the setting can't be read.
fn ephemeral() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        #[cfg(windows)]
        {
            let netsh = std::env::var_os("SystemRoot").map_or_else(
                || "netsh.exe".into(),
                |r| std::path::Path::new(&r).join("System32").join("netsh.exe"),
            );
            ["tcp", "udp"]
                .iter()
                .map(|proto| {
                    std::process::Command::new(&netsh)
                        .args(["int", "ipv4", "show", "dynamicport", proto])
                        .output()
                        .ok()
                        .and_then(|o| parse_netsh(&String::from_utf8_lossy(&o.stdout)))
                        .unwrap_or((49152, 65536))
                })
                .collect()
        }
        #[cfg(not(windows))]
        {
            let read = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok();
            vec![
                read.as_deref()
                    .and_then(parse_linux)
                    .unwrap_or((32768, 61000)),
            ]
        }
    })
}

/// `netsh int ipv4 show dynamicport`'s answer: the start port, then the number of ports,
/// each after a colon.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "used only on Windows targets")
)]
fn parse_netsh(text: &str) -> Option<(u32, u32)> {
    let mut nums = text
        .lines()
        .filter_map(|l| l.rsplit_once(':'))
        .filter_map(|(_, v)| v.trim().parse::<u32>().ok());
    let (start, count) = (nums.next()?, nums.next()?);
    (start <= 65535 && count >= 1).then(|| (start, (start + count).min(65536)))
}

/// `ip_local_port_range`: the first and last port, inclusive.
#[cfg_attr(
    all(windows, not(test)),
    expect(dead_code, reason = "used only on non-Windows targets")
)]
fn parse_linux(text: &str) -> Option<(u32, u32)> {
    let mut nums = text.split_whitespace().map(|v| v.parse::<u32>().ok());
    let (first, last) = (nums.next()??, nums.next()??);
    (first <= last && last <= 65535).then_some((first, last + 1))
}

/// One of this PC's turns for a heavy test (`turn`), held until dropped or the process
/// exits.
pub struct Turn {
    _file: File,
    index: usize,
}

/// How many heavy tests run at once on this PC: half its logical processors, at least 4
/// (overridable via `PEERPARTY_TEST_TURNS` for I/O-bound CI runs).
/// Every process works out the same number.
fn turns() -> usize {
    if let Some(n) = std::env::var(crate::env::TEST_TURNS)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return n.clamp(1, 32);
    }
    std::thread::available_parallelism()
        .map_or(8, |n| n.get() / 2)
        .max(4)
}

/// Waits for a turn: a lock file of `turns()` in the temp folder
/// (`peerparty-test-turns\<n>.lock`) that no other test process holds. Says so on stderr
/// when the wait is long (shown with a failing test's output).
pub fn turn() -> Turn {
    let n = turns();
    let dir = std::env::temp_dir().join("peerparty-test-turns");
    let _ = std::fs::create_dir_all(&dir);
    let start = usize::from(u16::from_le_bytes(crate::crypto::random_array::<2>())) % n;
    let t0 = std::time::Instant::now();
    let mut said = false;
    loop {
        for i in 0..n {
            let index = (start + i) % n;
            let path = dir.join(format!("{index}.lock"));
            let Ok(file) = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
            else {
                continue;
            };
            if file.try_lock().is_ok() {
                let turn = Turn { _file: file, index };
                if said {
                    eprintln!(
                        "test_ports: got test turn {} after {:?}",
                        turn.index,
                        t0.elapsed()
                    );
                }
                return turn;
            }
        }
        if !said && t0.elapsed() > std::time::Duration::from_secs(2) {
            eprintln!(
                "test_ports: waiting for one of {n} test turns (other tests on this PC hold them)"
            );
            said = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Whether `port` binds on 127.0.0.1, TCP and UDP, now (the sockets close again).
fn binds(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        && UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn claims_are_apart_and_bind() {
        let a = super::claim(super::BLOCK);
        let b = super::claim(3);
        assert!(a.abs_diff(b) >= super::BLOCK, "{a} and {b} overlap");
        for p in [a, a + super::BLOCK - 1, b, b + 2] {
            assert!(super::binds(p), "{p}");
        }
    }

    /// netsh's labels are in the system's language; only the numbers count.
    #[test]
    fn the_ephemeral_range_is_read_in_any_language_and_blocks_in_it_are_known() {
        // Any labels: only the two numbers after the colons are read.
        let other = "Title tcp\r\n------\r\nLabel one   : 1024\r\nLabel two     : 64511\r\n";
        assert_eq!(super::parse_netsh(other), Some((1024, 65535)));
        let en = "Protocol udp Dynamic Port Range\n---------\nStart Port      : 49152\nNumber of Ports : 16384\n";
        assert_eq!(super::parse_netsh(en), Some((49152, 65536)));
        assert_eq!(
            super::parse_netsh("The requested operation requires elevation."),
            None
        );
        assert_eq!(super::parse_linux("32768\t60999\n"), Some((32768, 61000)));
        assert_eq!(super::parse_linux("60999 32768"), None);
        let r = [(32768, 61000)];
        assert!(!super::overlaps(&r, 32768 - super::BLOCK));
        assert!(super::overlaps(&r, 32768 - super::BLOCK + 1));
        assert!(super::overlaps(&[(1024, 65535)], 10_000));
    }

    /// A turn held is no one else's, this process's next one included. (Two at most:
    /// taking them all could wait forever on another run doing the same.)
    #[test]
    fn turns_are_held_apart() {
        let a = super::turn();
        let b = super::turn();
        assert_ne!(a.index, b.index);
    }
}
