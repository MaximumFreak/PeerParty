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

mod commands;
pub use commands::{CliError, SaveOp};
use commands::{block_list, net_test, relay_server, save_command};

pub const USAGE: &str = "\
usage: peerparty [-h|--help] [--room CODE] [--public] [--relay HOST:PORT]
         [--set key=value]... [--log-dir DIR] [--multi-instance] [--copy-saves]
         [--player N] [--why] [--hosted]
         [--split-screen
           [--instances N]
           [--layout horizontal|vertical|top2|bottom2|grid|monitors|slots:...]
           [--inputs auto|kbm|pad|xinput:N|wgi:ID|hid:ID,...] [--no-kbm]
           [--stagger smart|0..60] [--no-sync]
           [--fps 0|display|1/2|half|1/3|third|15..240]
           [--render-scale auto|33..100] [--no-upscale]
           [--no-vram-budget] [--no-cpu-balance]
           [--audio-per-display] [--audio-outputs AUTO|SINK,...]
           [--companion] [--names A,B,...] [--monitor 1..=16]]
         [--] <game.exe> [args...]
         plays the game through peerparty: the local network, plus the internet with
           --room or --public
         a simple .bat or .cmd that starts the game works too: peerparty starts the
           program it runs
         --set changes one setting for this run: name=Alex, voice=off, internet=off,
           overlay=off, auto_accept=on, ... (docs/usage/cli.md)
         --player N plays alone as player N (1-16): that player's saves, name and
           identity
         --instances N sets the instance count (1..=16; 1 is allowed for solo/testing,
           split-screen uses 2-16; --layout has no effect with --instances 1)
         --why prints structured exit reason lines to stderr
         --hosted marks the split-screen launch as hosted inside the unified shell
         -- ends option parsing before a <game.exe> path starting with '-'
         long options that take a value also accept --flag=value
       peerparty --saves <game.exe>
         (each player's saves for the game, and their backups)
       peerparty --copy-save FROM TO <game.exe> | --swap-saves A B <game.exe>
         | --reset-save N <game.exe> | --restore-save N BACKUP <game.exe>
         (players 1-16; the one replaced is backed up first)
       peerparty --invite
         (invites every other player to the game in front)
       peerparty --new-room
         (makes a room code for internet play)
       peerparty --net-test
         (checks this PC's internet path: STUN, NAT type, the DHT)
       peerparty --relay-server [BIND_ADDR]
         (runs a zero-knowledge UDP relay for symmetric NAT / CGNAT peers,
          default 0.0.0.0:3479)
       peerparty --upload-logs
         (uploads recent redacted logs as a secret GitHub Gist via Device Flow)
       peerparty --pads
         (lists the controllers the overlay reads, and their buttons)
       peerparty --firewall <game.exe>
         (whether Windows Firewall lets other players connect to it)
       peerparty --fix-firewall <game.exe> [--public]
         (as administrator: lets them, on private and domain networks, and public ones
          with --public)
       peerparty --remove-firewall
         (as administrator: removes every firewall rule peerparty added)
       peerparty --blocked | --block FINGERPRINT | --unblock FINGERPRINT|all
         (public players you blocked)
       peerparty --friends | --friend FINGERPRINT | --unfriend FINGERPRINT|all
         (friends for PEERPARTY_PUBLIC_FRIENDS_ONLY=1)";

/// Layout names accepted by `--layout` (single source of truth for errors and tests).
pub(crate) const SUPPORTED_LAYOUTS: &[&str] = &[
    "horizontal",
    "vertical",
    "top2",
    "bottom2",
    "grid",
    "monitors",
    "slots:...",
];

/// Declarative metadata for every flag handled by `parse` / `parse_split_flag`.
/// Each entry is `(flag, documented_in_usage)`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "verified against USAGE in unit tests")
)]
pub(crate) const KNOWN_FLAGS: &[(&str, bool)] = &[
    ("-h", true),
    ("--help", true),
    ("--hosted", true),
    ("--split-screen", true),
    ("--instances", true),
    ("--layout", true),
    ("--monitor", true),
    ("--inputs", true),
    ("--no-kbm", true),
    ("--stagger", true),
    ("--no-sync", true),
    ("--render-scale", true),
    ("--no-upscale", true),
    ("--fps", true),
    ("--no-vram-budget", true),
    ("--no-cpu-balance", true),
    ("--audio-per-display", true),
    ("--audio-outputs", true),
    ("--companion", true),
    ("--names", true),
    ("--set", true),
    ("--log-dir", true),
    ("--multi-instance", true),
    ("--copy-saves", true),
    ("--player", true),
    ("--saves", true),
    ("--copy-save", true),
    ("--swap-saves", true),
    ("--reset-save", true),
    ("--restore-save", true),
    ("--why", true),
    ("--room", true),
    ("--relay", true),
    ("--new-room", true),
    ("--net-test", true),
    ("--relay-server", true),
    ("--public", true),
    ("--blocked", true),
    ("--block", true),
    ("--unblock", true),
    ("--friends", true),
    ("--friend", true),
    ("--unfriend", true),
    ("--invite", true),
    ("--firewall", true),
    ("--fix-firewall", true),
    ("--remove-firewall", true),
    ("--upload-logs", true),
    ("--pads", true),
    // Internal / host-only flags intentionally omitted from user-facing USAGE.
    ("--attach", false),
    ("--resume-handoff", false),
    ("--report", false),
];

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

/// Splits a long `--flag=value` argument on the first `=`.
/// Returns `(arg, None)` for flags without `=` or non-`--` tokens.
fn split_flag(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some((name, val)) = arg.split_once('=')
    {
        (name, Some(val))
    } else {
        (arg, None)
    }
}

/// Rejects an unexpected `=value` suffix on a flag that takes no value.
fn reject_inline_value(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(CliError(format!("{flag} does not take a value")));
    }
    Ok(())
}

/// Returns `true` when the next unconsumed CLI argument is a help flag (`-h`, `--help`, `/?`).
fn is_help_next(args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>) -> bool {
    matches!(
        args.peek().and_then(|a| a.to_str()),
        Some("-h" | "--help" | "/?")
    )
}

/// Returns an error if any unexpected trailing argument remains after a standalone command.
fn reject_extra_arg(
    flag: &str,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<(), CliError> {
    if let Some(extra) = args.next() {
        let s = extra.to_string_lossy();
        return Err(CliError(format!(
            "unexpected extra argument {s:?} after {flag}"
        )));
    }
    Ok(())
}

/// Consumes a required `<game.exe>` path after a standalone utility flag, supporting `--` before
/// paths starting with `-` and rejecting bare flag-like values.
fn take_game_path(
    flag: &str,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<PathBuf, CliError> {
    let next = args
        .next()
        .ok_or_else(|| CliError(format!("missing <game.exe> for {flag}")))?;
    if next == "--" {
        return args
            .next()
            .map(PathBuf::from)
            .ok_or_else(|| CliError(format!("missing <game.exe> for {flag}")));
    }
    let s = next.to_string_lossy();
    if s.starts_with('-') {
        return Err(CliError(format!(
            "unexpected option {s:?} for {flag} (use -- before a game path starting with '-')"
        )));
    }
    Ok(PathBuf::from(next))
}

/// A player number on the command line (1 to 16), from 0.
fn player_arg(flag: &str, a: Option<OsString>) -> Result<u32, CliError> {
    let max = peerparty_protocol::saves::MAX_PLAYERS;
    let raw = a
        .ok_or_else(|| {
            CliError(format!(
                "missing player number for {flag} (expected 1..={max})"
            ))
        })?
        .to_string_lossy()
        .into_owned();
    parse_player_str(flag, &raw)
}

/// Parses `--saves`, `--copy-save`, `--swap-saves`, `--reset-save`, and `--restore-save`.
fn parse_saves_command(
    w: &str,
    inline: Option<&str>,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, CliError> {
    reject_inline_value(w, inline)?;
    args.next();
    if is_help_next(args) {
        return Ok(Command::Help);
    }
    let op = match w {
        "--saves" => SaveOp::List,
        "--copy-save" => SaveOp::Copy(player_arg(w, args.next())?, player_arg(w, args.next())?),
        "--swap-saves" => SaveOp::Swap(player_arg(w, args.next())?, player_arg(w, args.next())?),
        "--reset-save" => SaveOp::Reset(player_arg(w, args.next())?),
        _ => SaveOp::Restore(
            player_arg(w, args.next())?,
            args.next()
                .ok_or_else(|| {
                    CliError(
                        "missing backup name for --restore-save (expected --restore-save N BACKUP <game.exe>)"
                            .into(),
                    )
                })?
                .to_string_lossy()
                .into_owned(),
        ),
    };
    let game = take_game_path(w, args)?;
    reject_extra_arg(w, args)?;
    Ok(Command::Saves { op, game })
}

/// Parses `--fix-firewall <game.exe> [--public] [--report PIPE]`.
fn parse_fix_firewall(
    inline: Option<&str>,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, CliError> {
    reject_inline_value("--fix-firewall", inline)?;
    args.next();
    if is_help_next(args) {
        return Ok(Command::Help);
    }
    let exe = take_game_path("--fix-firewall", args)?;
    let mut public = false;
    let mut report = None;
    while let Some(arg) = args.next() {
        let s = arg.to_string_lossy();
        let (opt, opt_val) = split_flag(&s);
        match opt {
            "--public" => {
                reject_inline_value("--public", opt_val)?;
                public = true;
            }
            "--report" => {
                let val = take_value("--report", opt_val, args)?;
                report = Some(val);
            }
            other => {
                return Err(CliError(format!(
                    "unexpected argument {other:?} after --fix-firewall (expected --public or --report PIPE)"
                )));
            }
        }
    }
    Ok(Command::FixFirewall {
        exe,
        public,
        report,
    })
}

fn parse_player_str(flag: &str, raw: &str) -> Result<u32, CliError> {
    let max = peerparty_protocol::saves::MAX_PLAYERS;
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=max).contains(n))
        .map(|n| n - 1)
        .ok_or_else(|| {
            CliError(format!(
                "invalid player {raw:?} for {flag} (expected 1 to {max})"
            ))
        })
}

/// Consumes a required flag value from an inline `--flag=value` suffix or the next CLI arg.
/// Returns a flag-specific error when missing or empty.
fn take_value(
    flag: &str,
    inline: Option<&str>,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<String, CliError> {
    if let Some(val) = inline {
        if val.is_empty() {
            return Err(CliError(format!("missing value for {flag}")));
        }
        return Ok(val.to_string());
    }
    let raw = args
        .next()
        .ok_or_else(|| CliError(format!("missing value for {flag}")))?
        .to_string_lossy()
        .into_owned();
    if raw.is_empty() {
        return Err(CliError(format!("missing value for {flag}")));
    }
    Ok(raw)
}

/// Parses split-screen timing, rendering, audio, and naming flags.
/// Returns `Ok(true)` if handled, `Ok(false)` otherwise.
fn parse_split_tuning_flag(
    flag: &str,
    inline: Option<&str>,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
    launch: &mut Launch,
) -> Result<bool, CliError> {
    match flag {
        "--stagger" => {
            args.next();
            let raw = take_value(flag, inline, args)?;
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
            reject_inline_value(flag, inline)?;
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_sync = true;
        }
        "--render-scale" => {
            args.next();
            let raw = take_value(flag, inline, args)?;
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
            reject_inline_value(flag, inline)?;
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_upscale = true;
        }
        "--fps" => {
            args.next();
            let raw = take_value(flag, inline, args)?;
            let fps = launch::FpsCap::parse(&raw).ok_or_else(|| {
                CliError(format!(
                    "bad --fps {raw:?} (expected 0, display, 1/2, half, 1/3, third, or 15..=240)"
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).fps = fps;
        }
        "--no-vram-budget" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_vram_budget = true;
        }
        "--no-cpu-balance" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .no_cpu_balance = true;
        }
        "--audio-per-display" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .audio_per_display = true;
        }
        "--companion" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .companion = true;
        }
        "--audio-outputs" => {
            args.next();
            let list = take_value(flag, inline, args)?;
            let outputs: Vec<String> = list.split(',').map(|s| s.trim().to_string()).collect();
            if outputs.len() > SplitScreen::MAX_INSTANCES as usize
                || outputs.iter().any(String::is_empty)
            {
                return Err(CliError(format!(
                    "bad --audio-outputs {list:?} (expected up to {} entries, comma-separated)",
                    SplitScreen::MAX_INSTANCES
                )));
            }
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .audio_outputs = outputs;
        }
        "--names" => {
            args.next();
            let list = take_value(flag, inline, args)?;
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

/// Parses one split-screen flag starting at `flag`, consuming its value argument if any.
/// Returns `Ok(true)` if handled, `Ok(false)` if `flag` is not a split-screen flag.
fn parse_split_flag(
    flag: &str,
    inline: Option<&str>,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
    launch: &mut Launch,
    layout_name: &mut Option<String>,
) -> Result<bool, CliError> {
    match flag {
        "--hosted" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch.hosted = true;
        }
        "--split-screen" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch.split.get_or_insert_with(SplitScreen::default);
        }
        "--instances" => {
            args.next();
            let raw_n = take_value(flag, inline, args)?;
            let n: u32 = raw_n.parse().map_err(|_| {
                CliError(format!(
                    "invalid --instances count {raw_n:?} (expected 1..={}; 1 for solo/testing, 2-{} for split-screen)",
                    SplitScreen::MAX_INSTANCES,
                    SplitScreen::MAX_INSTANCES
                ))
            })?;
            if n == 0 || n > SplitScreen::MAX_INSTANCES {
                return Err(CliError(format!(
                    "--instances must be in 1..={} (1 for solo/testing, 2-{} for split-screen)",
                    SplitScreen::MAX_INSTANCES,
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
            let name = take_value(flag, inline, args)?;
            let layout = SplitScreen::layout_named(&name).ok_or_else(|| {
                CliError(format!(
                    "unknown layout {name:?} (expected {})",
                    SUPPORTED_LAYOUTS.join(", ")
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).layout = layout;
            *layout_name = Some(name);
        }
        "--monitor" => {
            args.next();
            let raw_n = take_value(flag, inline, args)?;
            let n: u32 = raw_n
                .parse()
                .ok()
                .filter(|n| (1..=16).contains(n))
                .ok_or_else(|| {
                    CliError(format!(
                        "invalid --monitor {raw_n:?} (expected 1..=16: 1 for the main monitor, 2..=16 for the others, left to right)"
                    ))
                })?;
            launch
                .split
                .get_or_insert_with(SplitScreen::default)
                .monitor = Some(n);
        }
        "--inputs" => {
            args.next();
            let list = take_value(flag, inline, args)?;
            let inputs = SplitScreen::inputs_named(&list).ok_or_else(|| {
                CliError(format!(
                    "bad --inputs {list:?} (expected up to {} of auto, kbm, pad, or device pin like xinput:0, comma-separated)",
                    SplitScreen::MAX_INSTANCES
                ))
            })?;
            launch.split.get_or_insert_with(SplitScreen::default).inputs = inputs;
        }
        "--no-kbm" => {
            reject_inline_value(flag, inline)?;
            args.next();
            launch.split.get_or_insert_with(SplitScreen::default).no_kbm = true;
        }
        _ => return parse_split_tuning_flag(flag, inline, args, launch),
    }
    Ok(true)
}

/// Parses command-line arguments (without `argv[0]`).
pub fn parse(raw: impl IntoIterator<Item = OsString>) -> Result<Command, CliError> {
    let usage = || CliError(USAGE.into());
    let mut args = raw.into_iter().peekable();
    let mut launch = Launch::default();
    let mut why_lines = false;
    let mut layout_name: Option<String> = None;
    while let Some(a) = args.peek() {
        let raw_flag = a.to_str().map(str::to_owned);
        let (flag, inline) = match raw_flag.as_deref() {
            Some(s) => {
                let (name, val) = split_flag(s);
                (Some(name), val)
            }
            None => (None, None),
        };
        if let Some(flag) = flag
            && parse_split_flag(flag, inline, &mut args, &mut launch, &mut layout_name)?
        {
            continue;
        }
        match flag {
            Some("--set") => {
                args.next();
                let kv = take_value("--set", inline, &mut args)
                    .map_err(|_| CliError("missing value for --set (expected key=value)".into()))?;
                let (k, v) = kv
                    .split_once('=')
                    .ok_or_else(|| CliError(format!("bad --set {kv:?} (expected key=value)")))?;
                let k = k.trim();
                if k.is_empty() {
                    return Err(CliError(format!("bad --set {kv:?} (expected key=value)")));
                }
                launch.sets.push((k.to_string(), v.trim().to_string()));
            }
            Some("--log-dir") => {
                args.next();
                let dir = take_value("--log-dir", inline, &mut args).map_err(|_| {
                    CliError("missing value for --log-dir (expected a directory path)".into())
                })?;
                launch.log_dir = Some(PathBuf::from(dir));
            }
            Some("--multi-instance") => {
                reject_inline_value("--multi-instance", inline)?;
                args.next();
                launch.multi_instance = true;
            }
            Some("--copy-saves") => {
                reject_inline_value("--copy-saves", inline)?;
                args.next();
                launch.copy_saves = true;
            }
            Some("--player") => {
                args.next();
                let player = if let Some(val) = inline {
                    if val.is_empty() {
                        return Err(CliError(format!(
                            "missing player number for --player (expected 1..={})",
                            peerparty_protocol::saves::MAX_PLAYERS
                        )));
                    }
                    parse_player_str("--player", val)?
                } else {
                    player_arg("--player", args.next())?
                };
                launch.player = Some(player);
            }
            Some(
                w
                @ ("--saves" | "--copy-save" | "--swap-saves" | "--reset-save" | "--restore-save"),
            ) => return parse_saves_command(w, inline, &mut args),
            Some("--why") => {
                reject_inline_value("--why", inline)?;
                args.next();
                why_lines = true;
            }
            Some("--room") => {
                args.next();
                let code = take_value("--room", inline, &mut args).map_err(|_| {
                    CliError("missing value for --room (expected a room code)".into())
                })?;
                launch.sets.push(("room".into(), code));
            }
            Some("--relay") => {
                args.next();
                let addr = take_value("--relay", inline, &mut args).map_err(|_| {
                    CliError("missing value for --relay (expected HOST:PORT)".into())
                })?;
                launch.sets.push(("relay".into(), addr));
            }
            Some(
                w @ ("--new-room" | "--net-test" | "--invite" | "--remove-firewall"
                | "--upload-logs" | "--pads"),
            ) => {
                reject_inline_value(w, inline)?;
                let w = w.to_string();
                args.next();
                if is_help_next(&mut args) {
                    return Ok(Command::Help);
                }
                reject_extra_arg(&w, &mut args)?;
                return Ok(match w.as_str() {
                    "--new-room" => Command::NewRoom,
                    "--net-test" => Command::NetTest,
                    "--invite" => Command::Invite,
                    "--remove-firewall" => Command::RemoveFirewall,
                    "--upload-logs" => Command::UploadLogs,
                    _ => Command::Pads,
                });
            }
            Some("--relay-server") => {
                args.next();
                let bind = if let Some(val) = inline {
                    if val.is_empty() {
                        return Err(CliError(
                            "missing value for --relay-server (expected HOST:PORT)".into(),
                        ));
                    }
                    val.to_string()
                } else {
                    if is_help_next(&mut args) {
                        return Ok(Command::Help);
                    }
                    args.next_if(|a| !a.to_string_lossy().starts_with('-'))
                        .map(|a| a.to_string_lossy().into_owned())
                        .unwrap_or_else(|| {
                            format!("0.0.0.0:{}", peerparty_core::inet::relay::DEFAULT_PORT)
                        })
                };
                reject_extra_arg("--relay-server", &mut args)?;
                return Ok(Command::RelayServer(bind));
            }
            Some("--public") => {
                reject_inline_value("--public", inline)?;
                args.next();
                launch.sets.push(("public".into(), "on".into()));
            }
            Some(
                w @ ("--blocked" | "--block" | "--unblock" | "--friends" | "--friend"
                | "--unfriend"),
            ) => {
                let what = w.to_string();
                args.next();
                if is_help_next(&mut args) {
                    return Ok(Command::Help);
                }
                let arg = if what == "--blocked" || what == "--friends" {
                    reject_inline_value(&what, inline)?;
                    None
                } else {
                    Some(
                        take_value(&what, inline, &mut args)
                            .map_err(|_| CliError(format!("missing fingerprint for {what}")))?,
                    )
                };
                reject_extra_arg(&what, &mut args)?;
                return Ok(Command::BlockList { what, arg });
            }
            Some("--firewall") => {
                reject_inline_value("--firewall", inline)?;
                args.next();
                if is_help_next(&mut args) {
                    return Ok(Command::Help);
                }
                let exe = take_game_path("--firewall", &mut args)?;
                reject_extra_arg("--firewall", &mut args)?;
                return Ok(Command::Firewall(exe));
            }
            Some("--fix-firewall") => return parse_fix_firewall(inline, &mut args),
            Some("--attach") => {
                let rest: Vec<String> = args
                    .skip(1)
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                return Ok(Command::Attach(rest));
            }
            Some("--resume-handoff") => return Ok(Command::ResumeHandoff),
            // `/?` is accepted as a Windows help alias (intentionally omitted from USAGE).
            Some("-h" | "--help" | "/?") => return Ok(Command::Help),
            Some("--") => {
                args.next();
                break;
            }
            Some(opt) if opt.starts_with('-') => {
                return Err(CliError(format!(
                    "unknown option {opt:?} (use --help for usage, or -- before a game path starting with '-')"
                )));
            }
            _ => break,
        }
    }
    // Three players get 2 + 1 (two on top, one wide below) and four get a 2x2 grid unless
    // a layout was asked for, matching the launcher's game page.
    if let Some(split) = launch
        .split
        .as_mut()
        .filter(|s| layout_name.is_none() && s.instances >= 3)
    {
        split.layout = if split.instances == 3 {
            LayoutPreset::TopTwo
        } else {
            LayoutPreset::Grid2x2
        };
    }
    if let Some(split) = launch.split.as_ref()
        && let Some(name) = layout_name.as_deref()
        && split.instances == 1
    {
        eprintln!("peerparty: note: --layout {name} has no effect with --instances 1");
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

fn process_exit_code(code: u32) -> i32 {
    #[cfg(unix)]
    if code != 0 && (code & 0xff) == 0 {
        return 1;
    }
    code as i32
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
                std::process::exit(process_exit_code(exited.code()));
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
            Ok(code) => std::process::exit(process_exit_code(code)),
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
        Command::Launch { .. } | Command::ResumeHandoff => Err(LaunchError::Other(
            "command must be handled directly in cli::execute".into(),
        )),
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

#[cfg(test)]
mod tests;
