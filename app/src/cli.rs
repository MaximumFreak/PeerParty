//! Command-line parsing and dispatch for PeerParty.
//!
//! No arguments (or `--updated`) opens the launcher window (`ui::run`). Every other
//! invocation parses into a typed `Command` and runs without mutating this process's
//! environment (`launch.rs`).

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::backend;
use crate::launch::{self, Launch, LaunchError, SplitScreen};
use peerparty_host as host;
use peerparty_protocol::session::LayoutPreset;
use peerparty_sys::firewall;

/// Error returned by CLI argument parsing or utility commands.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CliError(pub String);

pub const USAGE: &str = "usage: peerparty [--room CODE] [--public] [--relay HOST:PORT] [--set key=value] [--log-dir DIR] [--multi-instance] [--copy-saves] [--player N] [--split-screen [--instances N] [--layout horizontal|vertical|top2|bottom2|grid|monitors|slots:...] [--inputs auto|kbm|pad|xinput:N|wgi:ID|hid:ID,...] [--no-kbm] [--stagger smart|0..60] [--no-sync] [--fps 0|1/2|1/3|15..240] [--render-scale auto|33..100] [--no-upscale] [--no-vram-budget] [--no-cpu-balance] [--names A,B,...] [--monitor N]] <game.exe> [args...]\n         plays the game through peerparty: the local network, plus the internet with --room or --public\n         a simple .bat or .cmd that starts the game works too: peerparty starts the program it runs\n         --set changes one setting for this run: name=Alex, voice=off, internet=off, overlay=off, auto_accept=on, ... (docs/usage.md)\n         --player N plays alone as player N (1-16): that player's saves, name and identity\n       peerparty --saves <game.exe>   (each player's saves for the game, and their backups)\n       peerparty --copy-save FROM TO <game.exe> | --swap-saves A B <game.exe> | --reset-save N <game.exe> | --restore-save N BACKUP <game.exe>   (players 1-16; the one replaced is backed up first)\n       peerparty --invite   (invites every other player to the game in front)\n       peerparty --new-room   (makes a room code for internet play)\n       peerparty --net-test   (checks this PC's internet path: STUN, NAT type, the DHT)\n       peerparty --relay-server [BIND_ADDR]   (runs a zero-knowledge UDP relay for symmetric NAT / CGNAT peers, default 0.0.0.0:3479)\n       peerparty --upload-logs   (uploads recent redacted logs as a secret GitHub Gist via Device Flow)\n       peerparty --pads   (lists the controllers the overlay reads, and their buttons)\n       peerparty --firewall <game.exe>   (whether Windows Firewall lets other players connect to it)\n       peerparty --fix-firewall <game.exe> [--public]   (as administrator: lets them, on private and domain networks, and public ones with --public)\n       peerparty --remove-firewall   (as administrator: removes every firewall rule peerparty added)\n       peerparty --blocked | --block FINGERPRINT | --unblock FINGERPRINT|all   (public players you blocked)\n       peerparty --friends | --friend FINGERPRINT | --unfriend FINGERPRINT|all   (friends for PEERPARTY_PUBLIC_FRIENDS_ONLY=1)";

/// A parsed command-line invocation.
#[cfg_attr(
    windows,
    expect(clippy::large_enum_variant, reason = "parsed once per process startup")
)]
pub enum Command {
    Help,
    NewRoom,
    NetTest,
    RelayServer(String),
    UploadLogs,
    BlockList {
        what: String,
        arg: Option<String>,
    },
    Invite,
    Firewall(PathBuf),
    FixFirewall {
        exe: PathBuf,
        public: bool,
        report: Option<String>,
    },
    RemoveFirewall,
    Pads,
    Attach(Vec<String>),
    ResumeHandoff,
    Saves {
        op: SaveOp,
        game: PathBuf,
    },
    Launch {
        launch: Launch,
        why_lines: bool,
    },
}

/// A save manager command (saves.rs); players from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOp {
    List,
    Copy(u32, u32),
    Swap(u32, u32),
    Reset(u32),
    Restore(u32, String),
}

/// A player number on the command line (1 to 4), from 0.
fn player_arg(a: Option<OsString>) -> Result<u32, CliError> {
    let raw = a
        .ok_or_else(|| CliError(USAGE.into()))?
        .to_string_lossy()
        .into_owned();
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=peerparty_protocol::saves::MAX_PLAYERS).contains(n))
        .map(|n| n - 1)
        .ok_or_else(|| {
            CliError(format!(
                "invalid player {raw:?} (expected 1 to {})",
                peerparty_protocol::saves::MAX_PLAYERS
            ))
        })
}

/// Parses one split-screen flag starting at `flag`, consuming its value argument if any.
/// Returns `Ok(true)` if handled, `Ok(false)` if `flag` is not a split-screen flag.
fn parse_split_flag(
    flag: &str,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
    launch: &mut Launch,
    layout_given: &mut bool,
) -> Result<bool, CliError> {
    let usage = || CliError(USAGE.into());
    match flag {
        "--hosted" => {
            args.next();
            launch.hosted = true;
        }
        "--split-screen" => {
            args.next();
            launch.split.get_or_insert_with(SplitScreen::default);
        }
        "--instances" => {
            args.next();
            let raw_n = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let n: u32 = raw_n.parse().map_err(|_| {
                CliError(format!(
                    "invalid --instances count {raw_n:?} (expected 1..={})",
                    SplitScreen::MAX_INSTANCES
                ))
            })?;
            if n == 0 || n > SplitScreen::MAX_INSTANCES {
                return Err(CliError(format!(
                    "--instances must be between 1 and {}",
                    SplitScreen::MAX_INSTANCES
                )));
            }
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .instances = n;
        }
        "--layout" => {
            args.next();
            let name = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let layout = SplitScreen::layout_named(&name).ok_or_else(|| {
                CliError(format!(
                    "unknown layout {name:?} (expected horizontal, vertical, top2, bottom2, or grid)"
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).layout = layout;
            *layout_given = true;
        }
        "--monitor" => {
            args.next();
            let raw_n = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let n: u32 = raw_n
                .parse()
                .ok()
                .filter(|n| (1..=16).contains(n))
                .ok_or_else(|| {
                    CliError(format!(
                        "invalid --monitor {raw_n:?} (expected 1 for the main monitor, or 2.. for the others, left to right)"
                    ))
                })?;
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .monitor = Some(n);
        }
        "--inputs" => {
            args.next();
            let list = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let inputs = SplitScreen::inputs_named(&list).ok_or_else(|| {
                CliError(format!(
                    "bad --inputs {list:?} (expected up to {} of auto, kbm, pad, or device pin like xinput:0, comma-separated)",
                    SplitScreen::MAX_INSTANCES
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).inputs = inputs;
        }
        "--no-kbm" => {
            args.next();
            launch.split.get_or_insert_with(SplitScreen::default).no_kbm = true;
        }
        "--stagger" => {
            args.next();
            let raw = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let mode = launch::StaggerMode::parse(&raw).ok_or_else(|| {
                CliError(format!(
                    "bad --stagger {raw:?} (expected smart, or 0..=60 seconds)"
                ))
            })?;
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .stagger = mode;
        }
        "--no-sync" => {
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_sync = true;
        }
        "--render-scale" => {
            args.next();
            let raw = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let trimmed = raw.trim();
            let pct: u8 = if trimmed.eq_ignore_ascii_case("auto") {
                peerparty_protocol::session::RENDER_SCALE_AUTO
            } else {
                trimmed
                    .trim_end_matches('%')
                    .parse()
                    .ok()
                    .filter(|n| (peerparty_protocol::session::MIN_RENDER_SCALE..=100).contains(n))
                    .ok_or_else(|| {
                        CliError(format!(
                            "bad --render-scale {raw:?} (expected auto or 33..=100)"
                        ))
                    })?
            };
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .render_scale = pct;
        }
        "--no-upscale" => {
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_upscale = true;
        }
        "--fps" => {
            args.next();
            let raw = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let fps = launch::FpsCap::parse(&raw).ok_or_else(|| {
                CliError(format!(
                    "bad --fps {raw:?} (expected 0, 1/2, 1/3, or 15..=240)"
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).fps = fps;
        }
        "--no-vram-budget" => {
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_vram_budget = true;
        }
        "--no-cpu-balance" => {
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_cpu_balance = true;
        }
        "--audio-per-display" => {
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .audio_per_display = true;
        }
        "--audio-outputs" => {
            args.next();
            let list = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let outputs: Vec<String> = list
                .split(',')
                .take(SplitScreen::MAX_INSTANCES as usize)
                .map(|s| s.trim().to_string())
                .collect();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .audio_outputs = outputs;
        }
        "--names" => {
            args.next();
            let list = args
                .next()
                .ok_or_else(usage)?
                .to_string_lossy()
                .into_owned();
            let names = SplitScreen::names_listed(&list).ok_or_else(|| {
                CliError(format!(
                    "bad --names {list:?} (expected up to {} names, comma-separated)",
                    SplitScreen::MAX_INSTANCES
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).names = names;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Parses command-line arguments (without `argv[0]`).
pub fn parse(raw: impl IntoIterator<Item = OsString>) -> Result<Command, CliError> {
    let usage = || CliError(USAGE.into());
    let mut args = raw.into_iter().peekable();
    let mut launch = Launch::default();
    let mut why_lines = false;
    let mut layout_given = false;
    while let Some(a) = args.peek() {
        let flag = a.to_str().map(str::to_owned);
        if let Some(flag) = flag.as_deref()
            && parse_split_flag(flag, &mut args, &mut launch, &mut layout_given)?
        {
            continue;
        }
        match flag.as_deref() {
            Some("--set") => {
                args.next();
                let kv = args
                    .next()
                    .ok_or_else(usage)?
                    .to_string_lossy()
                    .into_owned();
                let (k, v) = kv.split_once('=').ok_or_else(usage)?;
                launch
                    .sets
                    .push((k.trim().to_string(), v.trim().to_string()));
            }
            Some("--log-dir") => {
                args.next();
                launch.log_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            Some("--multi-instance") => {
                args.next();
                launch.multi_instance = true;
            }
            Some("--copy-saves") => {
                args.next();
                launch.copy_saves = true;
            }
            Some("--player") => {
                args.next();
                launch.player = Some(player_arg(args.next())?);
            }
            Some(
                w
                @ ("--saves" | "--copy-save" | "--swap-saves" | "--reset-save" | "--restore-save"),
            ) => {
                let w = w.to_string();
                args.next();
                let op = match w.as_str() {
                    "--saves" => SaveOp::List,
                    "--copy-save" => {
                        SaveOp::Copy(player_arg(args.next())?, player_arg(args.next())?)
                    }
                    "--swap-saves" => {
                        SaveOp::Swap(player_arg(args.next())?, player_arg(args.next())?)
                    }
                    "--reset-save" => SaveOp::Reset(player_arg(args.next())?),
                    _ => SaveOp::Restore(
                        player_arg(args.next())?,
                        args.next()
                            .ok_or_else(usage)?
                            .to_string_lossy()
                            .into_owned(),
                    ),
                };
                let game = PathBuf::from(args.next().ok_or_else(usage)?);
                return Ok(Command::Saves { op, game });
            }
            Some("--why") => {
                args.next();
                why_lines = true;
            }
            Some("--room") => {
                args.next();
                let code = args
                    .next()
                    .ok_or_else(usage)?
                    .to_string_lossy()
                    .into_owned();
                launch.sets.push(("room".into(), code));
            }
            Some("--relay") => {
                args.next();
                let addr = args
                    .next()
                    .ok_or_else(usage)?
                    .to_string_lossy()
                    .into_owned();
                launch.sets.push(("relay".into(), addr));
            }
            Some("--new-room") => return Ok(Command::NewRoom),
            Some("--net-test") => return Ok(Command::NetTest),
            Some("--relay-server") => {
                args.next();
                let bind = args
                    .next()
                    .map(|a| a.to_string_lossy().into_owned())
                    .unwrap_or_else(|| {
                        format!("0.0.0.0:{}", peerparty_core::inet::relay::DEFAULT_PORT)
                    });
                return Ok(Command::RelayServer(bind));
            }
            Some("--public") => {
                args.next();
                launch.sets.push(("public".into(), "on".into()));
            }
            Some(
                w @ ("--blocked" | "--block" | "--unblock" | "--friends" | "--friend"
                | "--unfriend"),
            ) => {
                let what = w.to_string();
                args.next();
                let arg = if what == "--blocked" || what == "--friends" {
                    None
                } else {
                    Some(
                        args.next()
                            .ok_or_else(usage)?
                            .to_string_lossy()
                            .into_owned(),
                    )
                };
                return Ok(Command::BlockList { what, arg });
            }
            Some("--invite") => return Ok(Command::Invite),
            Some("--firewall") => {
                args.next();
                let exe = PathBuf::from(args.next().ok_or_else(usage)?);
                return Ok(Command::Firewall(exe));
            }
            Some("--fix-firewall") => {
                args.next();
                let exe = PathBuf::from(args.next().ok_or_else(usage)?);
                let rest: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
                let public = rest.iter().any(|a| a == "--public");
                let report = rest
                    .iter()
                    .position(|a| a == "--report")
                    .and_then(|i| rest.get(i + 1))
                    .cloned();
                return Ok(Command::FixFirewall {
                    exe,
                    public,
                    report,
                });
            }
            Some("--remove-firewall") => return Ok(Command::RemoveFirewall),
            Some("--upload-logs") => return Ok(Command::UploadLogs),
            Some("--pads") => return Ok(Command::Pads),
            Some("--attach") => {
                let rest: Vec<String> = args
                    .skip(1)
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                return Ok(Command::Attach(rest));
            }
            Some("--resume-handoff") => return Ok(Command::ResumeHandoff),
            Some("-h" | "--help" | "/?") => return Ok(Command::Help),
            _ => break,
        }
    }
    // Three players get 2 + 1 (two on top, one wide below) and four get a 2x2 grid unless
    // a layout was asked for, matching the launcher's game page.
    if let Some(split) = launch
        .split
        .as_mut()
        .filter(|s| !layout_given && s.instances >= 3)
    {
        split.layout = if split.instances == 3 {
            LayoutPreset::TopTwo
        } else {
            LayoutPreset::Grid2x2
        };
    }
    if launch.player.is_some() && launch.split.is_some() {
        return Err(CliError(
            "--player is for one copy; a split-screen session gives each copy its player".into(),
        ));
    }
    launch.first = PathBuf::from(args.next().ok_or_else(usage)?);
    launch.args = args.collect();
    Ok(Command::Launch { launch, why_lines })
}

/// Executes a parsed command and exits with the game's full exit code (or 1 on error).
pub fn execute(args: Vec<OsString>) -> ExitCode {
    let cmd = match parse(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("peerparty: {e}");
            return ExitCode::from(1);
        }
    };
    match cmd {
        Command::Launch { launch, why_lines } => match launch::start(launch) {
            Ok(exited) => {
                if why_lines && let Some((reason, value)) = exited.why() {
                    eprintln!("{}", launch::why_line(reason, &value));
                }
                std::process::exit(exited.code() as i32);
            }
            Err(e) => {
                eprintln!("peerparty: {e}");
                if why_lines && let Some((reason, value)) = e.why() {
                    eprintln!("{}", launch::why_line(reason, &value));
                }
                ExitCode::from(1)
            }
        },
        Command::ResumeHandoff => {
            #[cfg(unix)]
            {
                crate::backend::linux::handoff::run_resume_handoff()
            }
            #[cfg(not(unix))]
            {
                eprintln!("peerparty: --resume-handoff is only supported on Linux/SteamOS");
                ExitCode::from(1)
            }
        }
        other => match run_utility(other) {
            Ok(code) => std::process::exit(code as i32),
            Err(e) => {
                eprintln!("peerparty: {e}");
                ExitCode::from(1)
            }
        },
    }
}

/// Runs a game or split-screen launch in-process (used by the Unified GPU Shell so
/// split-screen sessions share one process and return smoothly to the Library on exit).
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "used only on Windows targets")
)]
pub fn run_launch_in_process(args: &[String]) -> Result<u32, CliError> {
    let os: Vec<OsString> = args.iter().map(OsString::from).collect();
    match parse(os)? {
        Command::Launch { launch, .. } => match launch::start(launch) {
            Ok(exited) => Ok(exited.code()),
            Err(e) => Err(CliError(e.to_string())),
        },
        _ => Err(CliError("expected a game launch command".into())),
    }
}

fn run_utility(cmd: Command) -> Result<u32, LaunchError> {
    match cmd {
        Command::Help => {
            println!("{USAGE}");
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
            if backend::signal_invite(false).map_err(|e| LaunchError::Other(e.to_string()))? {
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
                    "peerparty: {w} ({} rule(s): peerparty --fix-firewall to fix)",
                    v.blocks.len()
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
                        firewall::report(&pipe, &e);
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
        Command::Launch { .. } | Command::ResumeHandoff => unreachable!(),
    }
}

/// `--saves` and the save manager's commands, for the game `game` names as the launcher
/// knows it (its folder found as a start would).
fn save_command(op: SaveOp, game: &std::path::Path) -> Result<u32, CliError> {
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
        )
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
fn block_list(what: &str, arg: Option<String>) -> Result<u32, CliError> {
    use peerparty_core::inet::public::{Blocklist, normalize_fingerprint};
    let friends = what.contains("friend");
    let list = if friends {
        Blocklist::friends(Blocklist::friends_path())
    } else {
        Blocklist::open(Blocklist::default_path())
    };
    let what = match what {
        "--friends" => "--blocked",
        "--friend" => "--block",
        "--unfriend" => "--unblock",
        w => w,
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
        "--blocked" => {
            for (fp, note) in list.list() {
                println!("{fp}  {note}");
            }
            eprintln!("peerparty: {} {noun}", list.len());
        }
        "--block" => {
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
fn net_test() -> Result<u32, CliError> {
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
fn relay_server(bind: &str) -> Result<u32, CliError> {
    let addr: std::net::SocketAddr = bind.parse().map_err(|_| {
        CliError(format!(
            "invalid bind address {bind:?} (expected host:port, e.g. 0.0.0.0:3479)"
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

#[cfg(test)]
mod tests;
