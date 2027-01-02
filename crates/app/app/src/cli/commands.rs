//! Utility CLI command handlers (`--saves`, `--blocked`/`--friends`, `--net-test`,
//! and `--relay-server`).

/// Error returned by CLI argument parsing or utility commands.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CliError(pub String);

/// A save manager command (saves.rs); players from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOp {
    List,
    Copy(u32, u32),
    Swap(u32, u32),
    Reset(u32),
    Restore(u32, String),
}

/// `--saves` and the save manager's commands, for the game `game` names as the launcher
/// knows it (its folder found as a start would).
pub(super) fn save_command(op: SaveOp, game: &std::path::Path) -> Result<u32, CliError> {
    let exe = std::path::absolute(game).unwrap_or_else(|_| game.to_path_buf());
    let settings = crate::ui::store::Settings::load();
    let root = peerparty_sys::gameroot::find(&exe, &settings.folders).map(|(r, _)| r);
    let saves = peerparty_scan::saves::GameSaves::for_game(
        &crate::ui::store::key_of(&exe),
        Some(&exe),
        root.as_deref(),
    );
    let say = |what: &str, r: peerparty_scan::saves::Report| {
        eprintln!(
            "peerparty: {what} ({} files, {} registry keys){}{}",
            r.files,
            r.keys,
            r.backup
                .map(|b| format!("; what was replaced is backup {b}"))
                .unwrap_or_default(),
            if r.notes.is_empty() {
                String::new()
            } else {
                format!("; {}", r.notes.join("; "))
            }
        );
    };
    match op {
        SaveOp::List => {
            println!("{} ({})", exe.display(), saves.id);
            for p in saves.inspect() {
                let state = if p.running { ", playing now" } else { "" };
                let kinds: Vec<&str> = p.kinds.iter().map(|k| k.label()).collect();
                if p.has_saves() {
                    println!(
                        "player {}: {} files, {} KB [{}]{state}",
                        p.slot + 1,
                        p.files,
                        p.bytes.div_ceil(1024),
                        kinds.join(", ")
                    );
                } else {
                    println!("player {}: no saves yet{state}", p.slot + 1);
                }
                if let Some(f) = &p.folder {
                    println!("  {}", f.display());
                }
                for b in &p.backups {
                    println!("  backup {}", b.id);
                }
            }
            if saves.discovered().is_empty() {
                eprintln!(
                    "peerparty: where player 1's saves are isn't known yet: start the game through peerparty with 2 players (or --player 2) once"
                );
            }
        }
        SaveOp::Copy(from, to) => say(
            &format!("player {}'s saves copied to player {}", from + 1, to + 1),
            saves.copy(from, to).map_err(|e| CliError(e.to_string()))?,
        ),
        SaveOp::Swap(a, b) => say(
            &format!("players {} and {} swapped saves", a + 1, b + 1),
            saves.swap(a, b).map_err(|e| CliError(e.to_string()))?,
        ),
        SaveOp::Reset(n) => say(
            &format!("player {} starts fresh", n + 1),
            saves.reset(n).map_err(|e| CliError(e.to_string()))?,
        ),
        SaveOp::Restore(n, id) => say(
            &format!("player {}'s saves are backup {id} again", n + 1),
            saves.restore(n, &id).map_err(|e| CliError(e.to_string()))?,
        ),
    }
    Ok(0)
}

/// `--blocked`, `--block FP`, `--unblock FP|all`: the public-sessions block list.
/// `--friends`, `--friend FP`, `--unfriend FP|all`: the same for the friends list.
pub(super) fn block_list(what: &str, arg: Option<String>) -> Result<u32, CliError> {
    use peerparty_core::inet::public::{Blocklist, normalize_fingerprint};
    let friends = what.contains("friend");
    let list = if friends {
        Blocklist::friends(Blocklist::friends_path())
    } else {
        Blocklist::open(Blocklist::default_path())
    };
    let (noun, did) = if friends {
        ("friend(s)", "added")
    } else {
        ("blocked public player(s)", "blocked")
    };
    let fp = |a: &Option<String>| {
        a.as_deref().and_then(normalize_fingerprint).ok_or_else(|| {
            CliError("that isn't a key fingerprint (like abcd-ef01-2345-6789)".into())
        })
    };
    match what {
        "--blocked" | "--friends" => {
            for (fp, note) in list.list() {
                println!("{fp}  {note}");
            }
            eprintln!("peerparty: {} {noun}", list.len());
        }
        "--block" | "--friend" => {
            let f = fp(&arg)?;
            list.add(&f, "from the command line")
                .map_err(|e| CliError(e.to_string()))?;
            if friends {
                eprintln!("peerparty: {did} {f} to your friends");
            } else {
                eprintln!("peerparty: {did} {f}; running games drop them within seconds");
            }
        }
        _ => {
            if arg
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case("all"))
            {
                for (f, _) in list.list() {
                    list.remove(&f).map_err(|e| CliError(e.to_string()))?;
                }
                eprintln!(
                    "peerparty: {} cleared",
                    if friends {
                        "friends list"
                    } else {
                        "block list"
                    }
                );
            } else {
                let f = fp(&arg)?;
                let was = list.remove(&f).map_err(|e| CliError(e.to_string()))?;
                let (yes, no) = if friends {
                    ("removed", "wasn't a friend")
                } else {
                    ("unblocked", "wasn't blocked")
                };
                eprintln!("peerparty: {f} {}", if was { yes } else { no });
            }
        }
    }
    Ok(0)
}

/// `--net-test`: what internet play would see from this PC.
pub(super) fn net_test() -> Result<u32, CliError> {
    use peerparty_core::inet::{self, Nat};
    eprintln!("peerparty: checking this PC's internet path (about 30 seconds)...");
    let stun: Vec<String> = inet::stun::SERVERS.iter().map(|s| s.to_string()).collect();
    let boot: Vec<String> = inet::dht::BOOTSTRAP.iter().map(|s| s.to_string()).collect();
    let p = inet::probe(&stun, &boot).map_err(|e| CliError(format!("net test: {e}")))?;
    for l in &p.lines {
        println!("{l}");
    }
    let verdict = match p.nat {
        _ if p.port_mapped && p.dht_replies > 0 => {
            "internet play should work from here: the router forwards PeerParty's port"
        }
        Nat::Open | Nat::Friendly if p.dht_replies > 0 => {
            "internet play should work from here (the other side needs this too)"
        }
        Nat::Open | Nat::Friendly => {
            "STUN works but the DHT didn't answer: use PEERPARTY_INET_PEERS (each other's address) instead"
        }
        Nat::Symmetric if p.nat_stride.is_some() => {
            "symmetric NAT with a predictable port stride: port prediction may punch through; if not, forward a UDP port (PEERPARTY_INET_PORT) or use --relay HOST:PORT"
        }
        Nat::Symmetric => {
            "this router changes ports per destination (symmetric NAT): hole punching may fail; forward a UDP port (PEERPARTY_INET_PORT) or use --relay HOST:PORT"
        }
        Nat::Unknown => "no STUN server answered: UDP may be blocked here",
    };
    println!("verdict: {verdict}");
    Ok(0)
}

/// `--relay-server [BIND_ADDR]`: runs a zero-knowledge UDP relay for symmetric NAT / CGNAT peers.
pub(super) fn relay_server(bind: &str) -> Result<u32, CliError> {
    let addr: std::net::SocketAddr = bind.parse().map_err(|_| {
        CliError(format!(
            "invalid bind address {bind:?} (expected IP:PORT, e.g. 0.0.0.0:3479)"
        ))
    })?;
    let mut srv = peerparty_core::inet::RelayServer::bind(addr)
        .map_err(|e| CliError(format!("relay bind {addr}: {e}")))?;
    let bound = srv
        .local_addr()
        .map_err(|e| CliError(format!("relay local_addr: {e}")))?;
    eprintln!("peerparty: zero-knowledge UDP relay listening on {bound} (Ctrl+C to stop)");
    let stop = std::sync::atomic::AtomicBool::new(false);
    srv.run(&stop);
    Ok(0)
}

/// Formatted version string printed by `-V` / `--version`.
pub(crate) fn format_version(pkg_ver: &str, sha: &str) -> String {
    let sha = sha.trim();
    if let Some(short) = sha.get(..7) {
        format!("peerparty {pkg_ver} ({short})")
    } else if !sha.is_empty() {
        format!("peerparty {pkg_ver} ({sha})")
    } else {
        format!("peerparty {pkg_ver}")
    }
}

pub(super) fn run_utility(cmd: super::Command) -> Result<u32, crate::launch::LaunchError> {
    use super::{Command, USAGE, backend};
    use crate::launch::LaunchError;
    use peerparty_host as host;
    use peerparty_sys::firewall;
    match cmd {
        Command::Launch { .. } | Command::ResumeHandoff => Err(LaunchError::Other(
            "command must be handled directly in cli::execute".into(),
        )),
        Command::Help => {
            println!("{USAGE}");
            Ok(0)
        }
        Command::Version => {
            println!(
                "{}",
                format_version(env!("CARGO_PKG_VERSION"), env!("PEERPARTY_BUILD_SHA"))
            );
            Ok(0)
        }
        Command::NewRoom => {
            let code = peerparty_core::inet::RoomCode::generate();
            println!("{code}");
            eprintln!(
                "peerparty: a new room code. Give it to the friends you play with (privately: anyone with it can join), and start the game with --room {code}, or put it in the launcher's Settings."
            );
            Ok(0)
        }
        Command::NetTest => net_test().map_err(|e| LaunchError::Other(e.0)),
        Command::RelayServer(bind) => relay_server(&bind).map_err(|e| LaunchError::Other(e.0)),
        Command::UploadLogs => crate::log_upload::run_cli().map_err(|e| LaunchError::Other(e.0)),
        Command::BlockList { what, arg } => {
            block_list(&what, arg).map_err(|e| LaunchError::Other(e.0))
        }
        Command::Invite => {
            #[cfg(unix)]
            let Ok(taken) = backend::signal_invite(false);
            #[cfg(windows)]
            let taken =
                backend::signal_invite(false).map_err(|e| LaunchError::Other(e.to_string()))?;
            if taken {
                eprintln!("peerparty: the game in front is inviting every player on your network");
                Ok(0)
            } else {
                Err(LaunchError::Other("no game took the invite: it goes to a game started through peerparty whose window is in front".into()))
            }
        }
        Command::Firewall(exe) => {
            let exe = std::path::absolute(&exe).unwrap_or(exe);
            let v = firewall::Checker::default().verdict(&exe);
            match (v.warning(), v.note()) {
                (Some(w), _) => eprintln!(
                    "peerparty: {w} ({} rule(s): peerparty --fix-firewall \"{}\" to fix)",
                    v.blocks.len(),
                    v.exe
                ),
                (None, Some(n)) => eprintln!("peerparty: {n}"),
                (None, None) => eprintln!(
                    "peerparty: Windows Firewall lets other players connect to {}",
                    v.exe
                ),
            }
            Ok(if v.blocked() { 1 } else { 0 })
        }
        Command::FixFirewall {
            exe,
            public,
            report,
        } => {
            let exe = std::path::absolute(&exe).unwrap_or(exe);
            match firewall::fix(&exe, public) {
                Ok(msg) => {
                    eprintln!("peerparty: {msg}");
                    Ok(0)
                }
                Err(e) => {
                    if let Some(pipe) = report {
                        firewall::report(&pipe, &e.to_string());
                    }
                    Err(LaunchError::Other(format!(
                        "the firewall change failed: {e}"
                    )))
                }
            }
        }
        Command::RemoveFirewall => match firewall::remove_all() {
            Ok(msg) => {
                eprintln!("peerparty: {msg}");
                Ok(0)
            }
            Err(e) => Err(LaunchError::Other(format!(
                "removing the firewall rules failed (run it as administrator): {e}"
            ))),
        },
        Command::Pads => {
            host::print_pads(30);
            Ok(0)
        }
        Command::Attach(rest) => backend::attach(&rest),
        Command::Saves { op, game } => save_command(op, &game).map_err(|e| LaunchError::Other(e.0)),
    }
}
