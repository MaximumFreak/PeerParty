use std::fmt::Write as _;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use super::types::Config;
use crate::id::PeerId;

/// The same-PC peer board (see the module docs).
pub(super) struct Board {
    dir: PathBuf,
    path: PathBuf,
    file: Option<std::fs::File>,
}

impl Board {
    fn dir() -> PathBuf {
        crate::sys::data_dir_or_temp().join("peers")
    }

    pub(super) fn open(cfg: &Config, tcp: u16) -> Option<Board> {
        let dir = Self::dir();
        std::fs::create_dir_all(&dir).ok()?;
        // Per game too: one player can be in two games at once.
        let path = dir.join(format!(
            "{}.{}.peer",
            cfg.me.hex(),
            crate::id::game_tag(&cfg.game)
        ));
        // Others may read it; nobody may delete it while we run.
        let mut file = crate::sys::open_board(&path).ok()?;
        writeln!(
            file,
            "{}
{}
{}",
            cfg.game, cfg.discovery_port, tcp
        )
        .ok()?;
        file.flush().ok()?;
        Some(Board {
            dir,
            path,
            file: Some(file),
        })
    }

    fn heard_path(&self, id: PeerId) -> PathBuf {
        let tag = self
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once('.'))
            .map(|(_, t)| t.to_string())
            .unwrap_or_default();
        self.dir.join(format!("{}.{tag}.heard", id.hex()))
    }

    /// Writes this copy's list of peers heard from other PCs (`<id>.heard`: one
    /// "id ip port" line each), for the other copies on this PC.
    pub(super) fn share_heard(&mut self, heard: &[(PeerId, IpAddr, u16)]) {
        let path = self.heard_path(self.me());
        if heard.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else {
            let _ = std::fs::write(&path, format_heard(heard));
        }
    }

    /// Our own id (the board file's name).
    fn me(&self) -> PeerId {
        self.path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| PeerId::from_hex(s.split('.').next()?))
            .unwrap_or(PeerId([0; 16]))
    }

    /// What the copies `others` (live ones, from `others`) heard from other PCs.
    pub(super) fn heard_by(&self, others: &[(PeerId, u16)]) -> Vec<(PeerId, IpAddr, u16)> {
        let mut out = Vec::new();
        for (other, _) in others {
            let Ok(text) = std::fs::read_to_string(self.heard_path(*other)) else {
                continue;
            };
            for line in text.lines().take(256) {
                let mut f = line.split(' ');
                let (Some(id), Some(ip), Some(port)) = (f.next(), f.next(), f.next()) else {
                    continue;
                };
                if let (Some(id), Ok(ip), Ok(port)) = (
                    PeerId::from_hex(id),
                    ip.parse::<IpAddr>(),
                    port.parse::<u16>(),
                ) && port != 0
                    && !ip.is_loopback()
                    && !ip.is_unspecified()
                {
                    out.push((id, ip, port));
                }
            }
        }
        out
    }

    /// (id, TCP port) of every other live copy of our game on this PC.
    pub(super) fn others(&self, cfg: &Config) -> Vec<(PeerId, u16)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let path = e.path();
            if path == self.path || path.extension().is_none_or(|x| x != "peer") {
                continue;
            }
            // `<id>.<game tag>.peer`.
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| PeerId::from_hex(s.split('.').next()?))
            else {
                continue;
            };
            // Deletable means its copy is gone.
            if crate::sys::remove_if_unheld(&path) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut lines = text.lines();
            let (game, disc, tcp) = (lines.next(), lines.next(), lines.next());
            if game != Some(cfg.game.as_str())
                || disc.and_then(|d| d.parse::<u16>().ok()) != Some(cfg.discovery_port)
            {
                continue;
            }
            if let Some(tcp) = tcp.and_then(|t| t.parse::<u16>().ok()).filter(|&p| p != 0) {
                out.push((id, tcp));
            }
        }
        out
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.heard_path(self.me()));
    }
}

/// The broadcast address of each IPv4 network this PC is on (not loopback, not a
/// single-address one), from its address and mask.
pub(crate) fn subnet_broadcasts() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = crate::sys::ipv4_networks()
        .into_iter()
        .filter_map(|(a, m)| directed_broadcast(a, m))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A network's broadcast address from one of its addresses and its mask (as the bytes
/// are on the wire); None for loopback, an unset address or a one-address network.
pub(super) fn directed_broadcast(addr: [u8; 4], mask: [u8; 4]) -> Option<Ipv4Addr> {
    let (a, m) = (Ipv4Addr::from(addr), u32::from_be_bytes(mask));
    if a.is_loopback() || a.is_unspecified() || m == u32::MAX || m == 0 {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(a) | !m))
}

fn format_heard(heard: &[(PeerId, IpAddr, u16)]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(heard.len() * 54);
    for (id, ip, port) in heard {
        for &byte in &id.0 {
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 0x0f) as usize] as char);
        }
        let _ = writeln!(text, " {ip} {port}");
    }
    text
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    fn reference_format_heard(heard: &[(PeerId, IpAddr, u16)]) -> String {
        let mut out = String::new();
        for (id, ip, port) in heard {
            let _ = writeln!(out, "{} {ip} {port}", id.hex());
        }
        out
    }

    #[test]
    fn format_heard_empty() {
        assert_eq!(format_heard(&[]), "");
        assert_eq!(format_heard(&[]), reference_format_heard(&[]));
    }

    #[test]
    fn format_heard_single_ipv4() {
        let id = PeerId([
            0x00, 0x01, 0x0a, 0x0f, 0x10, 0x2a, 0x7f, 0x80, 0xab, 0xcd, 0xef, 0x12, 0x34, 0x56,
            0x78, 0xff,
        ]);
        let heard = [(id, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)), 7777)];
        let got = format_heard(&heard);
        assert_eq!(got, "00010a0f102a7f80abcdef12345678ff 192.168.1.42 7777\n");
        assert_eq!(got, reference_format_heard(&heard));
    }

    #[test]
    fn format_heard_multi_ipv4_and_ipv6() {
        let heard = [
            (
                PeerId([0x00; 16]),
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
                1234,
            ),
            (
                PeerId([
                    0xde, 0xad, 0xbe, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe,
                    0xdc, 0xba, 0x98,
                ]),
                IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
                65535,
            ),
            (
                PeerId([0xff; 16]),
                IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2)),
                1,
            ),
        ];
        assert_eq!(format_heard(&heard), reference_format_heard(&heard));
    }
}
