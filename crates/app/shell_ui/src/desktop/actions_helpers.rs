use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Rect};

use super::*;
use crate::backend::{AppBackend, GameSource, ScanEvent as Found};
use peerparty_rt::t;
use peerparty_ui_kit::shared;

pub(super) fn bat_text(s: &str) -> String {
    s.replace('%', "%%")
}

/// One argument on a .bat file's command line, read twice: by cmd, which acts on
/// `& | < > ^ ( )` outside quotes (a folder named `Rock & Stone` would end the command
/// at its `&` and run the rest as another), then by peerparty.exe, which splits the
/// line by the C runtime's rules (`main::quote`): there `\"` is a quote inside the
/// argument, so backslashes before a quote are doubled (`-dir=C:\My Saves\` would
/// otherwise run into the next argument). Quoted when it's empty or holds a space or
/// a character cmd acts on.
///
/// An argument with a `"` in it can't simply be quoted: each `"` turns cmd's own
/// quoting on or off, so `a"&x&"b` would run `x`. Then every character cmd acts on,
/// the quotes included, gets cmd's escape `^`: cmd never sees a quote, acts on
/// nothing and drops the carets. A line break can't be in a .bat line at all; control
/// characters other than a tab are left out.
pub(super) fn bat_arg(a: &str, crt_quote: &dyn Fn(&str) -> String) -> String {
    let a: String = bat_text(a)
        .chars()
        .filter(|c| *c == '\t' || !c.is_control())
        .collect();
    if a.contains('"') {
        let q = crt_quote(&a);
        let mut out = String::with_capacity(q.len());
        for c in q.chars() {
            if "\"&|<>^()".contains(c) {
                out.push('^');
            }
            out.push(c);
        }
        out
    } else if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "&|<>^()!,;=".contains(c)) {
        crt_quote(&a)
    } else {
        a
    }
}

/// What Play starts, from the game's command (`App::command`).
#[derive(Debug, PartialEq)]
pub(super) struct Plan {
    /// The copy started now.
    pub(super) now: Vec<String>,
    /// Two players on this PC: the second copy, started after the wait.
    pub(super) later: Option<Vec<String>>,
}

/// Drops leading `--split-screen` and its companion split-screen flags from a command
/// line so adding one more copy alongside a running session starts a single
/// `--multi-instance` copy rather than a second split-screen session.
pub(super) fn strip_split_flags(args: &[String]) -> Vec<String> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "--split-screen"
            | "--no-kbm"
            | "--no-sync"
            | "--no-upscale"
            | "--no-vram-budget"
            | "--no-cpu-balance"
            | "--audio-per-display"
            | "--companion" => i += 1,
            "--instances" | "--layout" | "--inputs" | "--names" | "--stagger"
            | "--render-scale" | "--fps" | "--monitor" | "--audio-outputs" => i += 2,
            _ => break,
        }
    }
    args.get(i.min(args.len())..).unwrap_or(&[]).to_vec()
}

/// With a copy running, Play starts exactly one more, with --multi-instance (else the
/// game's single-instance check hands focus to the running copy and quits). With
/// nothing running and split screen on, one peerparty.exe starts every copy in a shared
/// window; with split screen off and two players on this PC, the second copy follows
/// later. (Which player each copy is, and its saves, the launch decides: launch.rs
/// `players_saves`.)
pub(super) fn plan(
    command: Vec<String>,
    players: u8,
    split_screen: bool,
    running: bool,
    xbox: bool,
) -> Plan {
    let split = split_screen && players >= 2 && !xbox;
    if running {
        let now = if command.first().is_some_and(|a| a == "--split-screen") {
            let mut rest = strip_split_flags(&command);
            rest.insert(0, "--multi-instance".into());
            rest
        } else {
            let mut cmd = command;
            if !xbox && cmd.first().is_none_or(|a| a != "--multi-instance") {
                cmd.insert(0, "--multi-instance".into());
            }
            cmd
        };
        return Plan { now, later: None };
    }
    if split {
        return Plan {
            now: command,
            later: None,
        };
    }
    let later = (players >= 2 && !xbox).then(|| command.clone());
    Plan {
        now: command,
        later,
    }
}

/// The .bat that starts a game through peerparty (`pp`, as the file names it) with
/// `args`; with `second_after`, twice, that many seconds apart, for two players on this
/// PC (`start /b`: peerparty.exe is a windowed program, so it changes nothing for it,
/// and a console program in its place gets no window of its own). Names beyond ASCII
/// are written as UTF-8, which cmd reads once told to (it reads
/// the file in the console's own code page otherwise, and wouldn't find the game).
pub(super) fn bat_file(
    name: &str,
    pp: &str,
    args: &[String],
    second_after: Option<u32>,
    crt_quote: impl Fn(&str) -> String,
) -> String {
    let line = args
        .iter()
        .map(|a| bat_arg(a, &crt_quote))
        .collect::<Vec<_>>()
        .join(" ");
    // A comment, on one line.
    let name: String = bat_text(name).chars().filter(|c| !c.is_control()).collect();
    let body = match second_after {
        Some(delay) => format!(
            "rem Two instances of {name} on this PC through peerparty, for two players.\r\nstart \"\" /b \"{pp}\" {line}\r\ntimeout /t {delay} /nobreak >nul\r\nstart \"\" /b \"{pp}\" {line}\r\n"
        ),
        None => format!(
            "rem {name} through peerparty.\r\n\"{pp}\" {line} %*\r\nif errorlevel 1 pause\r\n"
        ),
    };
    let utf8 = if body.is_ascii() {
        ""
    } else {
        "chcp 65001 >nul\r\n"
    };
    format!("@echo off\r\nsetlocal\r\n{utf8}{body}")
}

/// The name of a game's source.
pub(crate) fn source_name(s: GameSource) -> &'static str {
    match s {
        GameSource::Steam => "Steam",
        GameSource::Epic => "Epic",
        GameSource::Gog => "GOG",
        GameSource::Xbox => "Xbox",
        GameSource::Folder => t!("source.folder"),
        GameSource::Added => t!("source.added"),
    }
}

/// PeerParty's mark: delegates to the shared 3-node brand mark (`ui/shared.rs`).
pub(crate) fn brand_mark(p: &egui::Painter, r: Rect) {
    shared::brand_mark(p, r);
}

/// egui's file loader wants `file:///C:/...` on Windows, `file://server/share/...` for
/// UNC paths, and `file:///path/...` on POSIX.
pub(crate) fn file_uri(p: &Path) -> String {
    let raw = p.display().to_string().replace('\\', "/");
    let (prefix, rest) = if let Some(unc) = raw.strip_prefix("//") {
        ("file://", unc)
    } else {
        ("file:///", raw.trim_start_matches('/'))
    };
    let mut out = String::with_capacity(prefix.len() + rest.len());
    out.push_str(prefix);
    for ch in rest.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            _ => out.push(ch),
        }
    }
    out
}

/// Why a game didn't start, from what peerparty.exe wrote: its `peerparty-why:` line in
/// the player's language, else its last line as it is (English), else None.
pub(super) fn why_text(stderr: &str) -> Option<String> {
    let reason = stderr
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("peerparty-why: "))
        .map(|r| {
            let (key, value) = r.split_once('\t').unwrap_or((r, ""));
            (key.trim(), value.trim())
        });
    let said = match reason {
        Some(("missing", v)) => Some(t!("why.missing", path = v)),
        Some(("not_program", v)) => Some(t!("why.not_program", path = v)),
        Some(("machine", _)) => Some(t!("why.machine").to_string()),
        Some(("elevation", _)) => Some(t!("why.elevation").to_string()),
        Some(("os", v)) => Some(t!("why.os", error = v)),
        Some(("room", _)) => Some(t!("why.room").to_string()),
        Some(("inject", _)) => Some(t!("why.inject").to_string()),
        Some(("exit", v)) => Some(t!("why.exit", code = v)),
        Some(("exit_dll", _)) => Some(t!("why.exit_dll").to_string()),
        Some(("anticheat", v)) => Some(t!("why.anticheat", file = v)),
        _ => None,
    };
    said.or_else(|| {
        let last = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.starts_with("peerparty-why: "))?;
        Some(last.trim_start_matches("peerparty: ").to_string())
    })
}

pub(crate) fn start_scan(
    ctx: &egui::Context,
    folders: &[PathBuf],
    backend: &Arc<dyn AppBackend>,
) -> Receiver<Found> {
    let ctx = ctx.clone();
    backend.scan_library(folders, Box::new(move || ctx.request_repaint()))
}

pub(crate) fn icon_worker(
    ctx: egui::Context,
    backend: Arc<dyn AppBackend>,
) -> (Sender<IconJob>, Receiver<IconDone>) {
    let (req_tx, req_rx) = channel::<IconJob>();
    let (res_tx, res_rx) = channel();
    std::thread::spawn(move || {
        for job in req_rx {
            let icon = backend.load_icon_rgba(&job.exe, job.png.as_deref(), 128);
            let glow = match job
                .picture
                .as_deref()
                .and_then(|p| backend.load_image_thumbnail(p, 24))
            {
                Some(img) => theme::glow_of(&img.rgba),
                None => icon.as_ref().and_then(|img| theme::glow_of(&img.rgba)),
            };
            if res_tx
                .send(IconDone {
                    key: job.key,
                    icon,
                    glow,
                })
                .is_err()
            {
                return;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

pub(crate) fn compat_worker(
    ctx: egui::Context,
    backend: Arc<dyn AppBackend>,
) -> (Sender<CompatJob>, Receiver<CompatDone>) {
    let (req_tx, req_rx) = channel::<CompatJob>();
    let (res_tx, res_rx) = channel();
    std::thread::spawn(move || {
        for job in req_rx {
            let info = backend.inspect_compat(&job.exe, &job.dir);
            if res_tx
                .send(CompatDone {
                    key: job.key,
                    exe: job.exe,
                    info,
                })
                .is_err()
            {
                return;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

#[cfg(test)]
mod tests {
    use super::file_uri;
    use std::path::Path;

    #[test]
    fn file_uri_normalizes_and_encodes() {
        assert_eq!(
            file_uri(Path::new("/home/user/art.png")),
            "file:///home/user/art.png"
        );
        assert_eq!(
            file_uri(Path::new("//home/user/art.png")),
            "file://home/user/art.png"
        );
        assert_eq!(
            file_uri(Path::new(r"\\server\share\art#1?v=100%.png")),
            "file://server/share/art%231%3Fv=100%25.png"
        );
        assert_eq!(
            file_uri(Path::new("///home/user/art.png")),
            "file:///home/user/art.png"
        );
        assert_eq!(
            file_uri(Path::new(r"C:\Games\art#1?v=100%.png")),
            "file:///C:/Games/art%231%3Fv=100%25.png"
        );
    }
}
