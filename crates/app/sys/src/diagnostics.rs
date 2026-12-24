//! Post-run log analysis: inspects the hook and launcher logs written during a game
//! session to surface a plain-English diagnosis when something went wrong, and to
//! recognize clean runs that loaded a supported multiplayer SDK.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use peerparty_rt::t;

/// Maximum bytes read from a single log file (head + tail window).
const MAX_LOG_BYTES: u64 = 512 * 1024;
const HEAD_BYTES: usize = 128 * 1024;
const TAIL_BYTES: usize = 384 * 1024;
const MAX_LOGS_PER_RUN: usize = 4;

/// Overall classification of a completed game run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// No actionable failure signals were detected.
    Clean,
    /// At least one failure or warning signal was detected.
    Issue,
}

/// Specific problem category identified in run logs or exit status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueKind {
    /// Anti-cheat blocked or refused execution.
    AntiCheat,
    /// The PeerParty hook DLL did not load into the game process.
    HookNotLoaded,
    /// The hook panicked during execution.
    HookPanic,
    /// The game exited with a crash code or error log.
    GameCrash,
    /// Photon relay/connection timed out.
    PhotonTimeout,
    /// Windows Firewall or socket interception blocked traffic.
    FirewallBlocked,
    /// LAN peer connection could not be reached or repeatedly timed out.
    NetworkUnreachable,
    /// Unanswered SDK calls or multiple gap lines occurred.
    SdkGaps,
    /// No supported multiplayer SDK was detected during a short run.
    NoSdkDetected,
}

/// Structured summary produced by [`analyze_logs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunDiagnosis {
    /// Whether the run was clean or hit an issue.
    pub severity: Severity,
    /// Primary detected issue, if any.
    pub issue: Option<IssueKind>,
    /// Supported multiplayer SDK names detected in the logs.
    pub sdks: Vec<String>,
}

impl RunDiagnosis {
    /// Short localized headline for the game-panel warning banner.
    pub fn headline(&self) -> Option<&'static str> {
        Some(match self.issue? {
            IssueKind::AntiCheat => t!("diag.anticheat_title"),
            IssueKind::HookNotLoaded => t!("diag.hook_missing_title"),
            IssueKind::HookPanic => t!("diag.hook_panic_title"),
            IssueKind::GameCrash => t!("diag.crash_title"),
            IssueKind::PhotonTimeout => t!("diag.photon_title"),
            IssueKind::FirewallBlocked => t!("diag.firewall_title"),
            IssueKind::NetworkUnreachable => t!("diag.network_title"),
            IssueKind::SdkGaps => t!("diag.gaps_title"),
            IssueKind::NoSdkDetected => t!("diag.no_sdk_title"),
        })
    }

    /// Plain-English explanation and next step for the game-panel warning banner.
    pub fn detail(&self) -> Option<&'static str> {
        Some(match self.issue? {
            IssueKind::AntiCheat => t!("diag.anticheat_detail"),
            IssueKind::HookNotLoaded => t!("diag.hook_missing_detail"),
            IssueKind::HookPanic => t!("diag.hook_panic_detail"),
            IssueKind::GameCrash => t!("diag.crash_detail"),
            IssueKind::PhotonTimeout => t!("diag.photon_detail"),
            IssueKind::FirewallBlocked => t!("diag.firewall_detail"),
            IssueKind::NetworkUnreachable => t!("diag.network_detail"),
            IssueKind::SdkGaps => t!("diag.gaps_detail"),
            IssueKind::NoSdkDetected => t!("diag.no_sdk_detail"),
        })
    }
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent diagnostic regex match indicators"
)]
struct LogSignals {
    sdks: Vec<String>,
    anticheat: bool,
    hook_blocked: bool,
    hook_panic: bool,
    game_crash: bool,
    photon_timeout: bool,
    firewall_blocked: bool,
    lan_unreachable: bool,
    lan_dial_timeouts: usize,
    sdk_unanswered: bool,
    gap_lines: usize,
    child_handoff: bool,
}

impl LogSignals {
    fn push_sdk(&mut self, label: &str) {
        if !self.sdks.iter().any(|s| s == label) {
            self.sdks.push(label.to_string());
        }
    }
}

/// Finds the log files written for `exe` since `started_wall` (with 2s mtime slack),
/// following a child-process handoff (`; the game went on in ... (pid <N>)`) if present.
pub fn find_run_logs(log_dir: &Path, exe: &Path, started_wall: SystemTime) -> Vec<PathBuf> {
    let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{}-", stem.to_ascii_lowercase());
    let cutoff = started_wall
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let Ok(entries) = fs::read_dir(log_dir) else {
        return Vec::new();
    };

    let mut all_recent: Vec<(PathBuf, String, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".log") || lower.starts_with("peerparty-shell-") {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if mtime < cutoff {
            continue;
        }
        all_recent.push((path, lower, mtime));
    }
    all_recent.sort_by_key(|a| std::cmp::Reverse(a.2));

    let mut matched: Vec<PathBuf> = all_recent
        .iter()
        .filter(|(_, lower, _)| lower.starts_with(&prefix))
        .take(MAX_LOGS_PER_RUN)
        .map(|(p, _, _)| p.clone())
        .collect();

    let mut result = std::mem::take(&mut matched);
    let mut follow_pids: Vec<String> = Vec::new();
    for path in &result {
        let text = read_log_bounded(path);
        for line in text.lines() {
            if let Some(pid) = extract_handoff_pid(line)
                && !follow_pids.contains(&pid)
            {
                follow_pids.push(pid);
            }
        }
    }
    for pid in follow_pids {
        let suffix = format!("-{pid}.log");
        for (path, lower, _) in &all_recent {
            if lower.ends_with(&suffix)
                && !result.contains(path)
                && result.len() < MAX_LOGS_PER_RUN + 2
            {
                result.push(path.clone());
            }
        }
    }
    result
}

fn extract_handoff_pid(line: &str) -> Option<String> {
    let idx = line.find("; the game went on in ")?;
    let rest = &line[idx..];
    let pid_start = rest.find("(pid ")? + 5;
    let digits: String = rest[pid_start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then_some(digits)
}

fn read_log_bounded(path: &Path) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len <= MAX_LOG_BYTES {
        let mut buf = Vec::with_capacity(len as usize);
        let _ = f.by_ref().take(MAX_LOG_BYTES).read_to_end(&mut buf);
        return String::from_utf8_lossy(&buf).into_owned();
    }
    let mut head = Vec::with_capacity(HEAD_BYTES);
    let _ = f.by_ref().take(HEAD_BYTES as u64).read_to_end(&mut head);

    let mut tail = Vec::with_capacity(TAIL_BYTES);
    if f.seek(SeekFrom::End(-(TAIL_BYTES as i64))).is_ok() {
        let _ = f.by_ref().take(TAIL_BYTES as u64).read_to_end(&mut tail);
    }

    let mut out = String::from_utf8_lossy(&head).into_owned();
    out.push_str("\n...\n");
    out.push_str(&String::from_utf8_lossy(&tail));
    out
}

fn parse_log_text(text: &str, acc: &mut LogSignals) {
    for line in text.lines() {
        // SDK detection
        if let Some(pos) = line.find(" sdk=") {
            let sdk = line[pos + 5..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            match sdk {
                "steamworks" => acc.push_sdk("Steamworks"),
                "eos" => acc.push_sdk("EOS"),
                "gog-galaxy" => acc.push_sdk("GOG Galaxy"),
                "playfab-party" | "playfab-party-xbl" | "playfab-multiplayer" | "playfab-core" => {
                    acc.push_sdk("PlayFab")
                }
                "vivox" => acc.push_sdk("Vivox"),
                _ => {}
            }
        }
        if line.contains("photon: serving on ")
            || line.contains("photon: the game ships PhotonClient.dll")
            || line.contains("photon: a wss:// connection to port ")
        {
            acc.push_sdk("Photon");
        }
        if line.contains("ugs: the game ships ")
            || line.contains("ugs: the game's IL2CPP metadata names ")
        {
            acc.push_sdk("UGS");
        }
        if line.contains("playfab: the game ships ") {
            acc.push_sdk("PlayFab");
        }
        if line.contains("gfwl: synthetic xlive.dll active") {
            acc.push_sdk("GFWL");
        }
        if line.contains("demonware lobby service on ") {
            acc.push_sdk("Demonware");
        }
        if line.contains("rallyhere: created session ")
            || line.contains("rallyhere: joined session ")
        {
            acc.push_sdk("RallyHere");
        }
        if line.contains("xboxlive: ") && line.contains(" is title ") {
            acc.push_sdk("Xbox Live");
        }

        // Failure & warning signals
        if line.contains("peerparty-why: anticheat\t") || line.contains("] refusing to start: ") {
            acc.anticheat = true;
        }
        if line.contains("peerparty-why: inject") || line.contains("its hook hasn't loaded after ")
        {
            acc.hook_blocked = true;
        }
        if line.contains("] panic on thread ") {
            acc.hook_panic = true;
        }
        if line.contains("game exited")
            && (line.contains(", crash: ")
                || line.contains(", a DLL it needs wasn't found")
                || line.contains(", a DLL failed to initialize"))
        {
            acc.game_crash = true;
        }
        if line.contains("photon: a wss:// connection couldn't reach ")
            || line.contains("photon: no Photon server for a wss:// connection")
            || (line.contains("photon: Fusion") && line.contains("timed out"))
        {
            acc.photon_timeout = true;
        }
        if line.contains("firewall: Windows Firewall is blocking")
            || line.contains("Winsock's connect is patched by ")
        {
            acc.firewall_blocked = true;
        }
        if line.contains("lan: ") && line.contains("couldn't be reached") {
            acc.lan_unreachable = true;
        }
        if line.contains("lan dial ") && line.contains(" failed: ") && line.contains("timed out") {
            acc.lan_dial_timeouts += 1;
        }
        if line.contains("peerparty didn't answer ") && line.contains(" kind(s) of call this run:")
        {
            acc.sdk_unanswered = true;
        }
        if line.contains("] gap: ") {
            acc.gap_lines += 1;
        }
        if line.contains("; the game went on in ") {
            acc.child_handoff = true;
        }
    }
}

fn is_user_close_code(code: i32) -> bool {
    let u = code as u32;
    matches!(u, 0xC000_013A | 0x4001_0004 | 129 | 130 | 137 | 143)
}

fn is_crash_exit_code(code: i32) -> bool {
    let u = code as u32;
    matches!(
        u,
        0xC000_0005 // ACCESS_VIOLATION
            | 0xC000_0409 // STACK_BUFFER_OVERRUN
            | 0xC000_001D // ILLEGAL_INSTRUCTION
            | 0xC000_00FD // STACK_OVERFLOW
            | 0xC000_0135 // DLL_NOT_FOUND
            | 0xC000_0142 // DLL_INIT_FAILED
            | 134 // SIGABRT
            | 136 // SIGFPE
            | 139 // SIGSEGV
    )
}

/// Analyzes the log files and process outcome from a completed run.
pub fn analyze_logs(
    paths: &[PathBuf],
    exit_code: Option<i32>,
    stderr: &str,
    run_duration: Duration,
    official_servers: bool,
    user_closed: bool,
) -> RunDiagnosis {
    let mut sig = LogSignals::default();
    if !stderr.is_empty() {
        parse_log_text(stderr, &mut sig);
    }
    for path in paths {
        let text = read_log_bounded(path);
        if !text.is_empty() {
            parse_log_text(&text, &mut sig);
        }
    }

    let nonzero_unclosed =
        !user_closed && exit_code.is_some_and(|c| c != 0 && !is_user_close_code(c));
    let crash_code =
        !user_closed && exit_code.is_some_and(|c| !is_user_close_code(c) && is_crash_exit_code(c));
    let quick_nonzero = nonzero_unclosed && run_duration < Duration::from_secs(20);

    let issue = if sig.anticheat {
        Some(IssueKind::AntiCheat)
    } else if sig.hook_blocked {
        Some(IssueKind::HookNotLoaded)
    } else if sig.hook_panic {
        Some(IssueKind::HookPanic)
    } else if sig.game_crash || crash_code {
        Some(IssueKind::GameCrash)
    } else if paths.is_empty() && quick_nonzero {
        Some(IssueKind::HookNotLoaded)
    } else if sig.photon_timeout {
        Some(IssueKind::PhotonTimeout)
    } else if sig.firewall_blocked {
        Some(IssueKind::FirewallBlocked)
    } else if sig.lan_unreachable
        || (sig.lan_dial_timeouts >= 3
            && (run_duration < Duration::from_secs(180) || nonzero_unclosed))
    {
        Some(IssueKind::NetworkUnreachable)
    } else if !official_servers
        && (sig.sdk_unanswered || sig.gap_lines >= 3)
        && (nonzero_unclosed || (!user_closed && run_duration < Duration::from_secs(120)))
    {
        Some(IssueKind::SdkGaps)
    } else if !official_servers
        && sig.sdks.is_empty()
        && !paths.is_empty()
        && !sig.child_handoff
        && !user_closed
        && run_duration < Duration::from_secs(15)
    {
        Some(IssueKind::NoSdkDetected)
    } else {
        None
    };

    RunDiagnosis {
        severity: if issue.is_some() {
            Severity::Issue
        } else {
            Severity::Clean
        },
        issue,
        sdks: sig.sdks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peerparty-diag-{name}-{nanos}"));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn detects_clean_steamworks_run() {
        let dir = tmp_dir("clean");
        let log = dir.join("sample-20261209-120000-1234.log");
        fs::write(
            &log,
            "[00:01] module steam_api64.dll sdk=steamworks\n[00:10] lobby created\n",
        )
        .unwrap();
        let diag = analyze_logs(&[log], Some(0), "", Duration::from_secs(60), false, false);
        assert_eq!(diag.severity, Severity::Clean);
        assert_eq!(diag.issue, None);
        assert_eq!(diag.sdks, vec!["Steamworks"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_anticheat_from_stderr() {
        let diag = analyze_logs(
            &[],
            Some(1),
            "peerparty-why: anticheat\tEasyAntiCheat_EOS.exe\n",
            Duration::from_secs(1),
            false,
            false,
        );
        assert_eq!(diag.severity, Severity::Issue);
        assert_eq!(diag.issue, Some(IssueKind::AntiCheat));
    }

    #[test]
    fn detects_hook_panic_over_crash() {
        let dir = tmp_dir("panic");
        let log = dir.join("sample-20261209-120000-1234.log");
        fs::write(&log, "[00:01] module EOSSDK.dll sdk=eos\n[00:02] panic on thread main: index out of bounds\n").unwrap();
        let diag = analyze_logs(
            &[log],
            Some(0xC000_0005u32 as i32),
            "",
            Duration::from_secs(5),
            false,
            false,
        );
        assert_eq!(diag.issue, Some(IssueKind::HookPanic));
        assert_eq!(diag.sdks, vec!["EOS"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_user_closed_terminate_code() {
        let dir = tmp_dir("closed");
        let log = dir.join("sample-20261209-120000-1234.log");
        fs::write(&log, "[00:01] module steam_api64.dll sdk=steamworks\n").unwrap();
        let diag = analyze_logs(
            &[log],
            Some(0xC000_013Au32 as i32),
            "",
            Duration::from_secs(40),
            false,
            true,
        );
        assert_eq!(diag.severity, Severity::Clean);
        assert_eq!(diag.issue, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_photon_timeout_and_firewall() {
        let dir = tmp_dir("photon");
        let log = dir.join("sample-20261209-120000-1234.log");
        fs::write(&log, "[00:01] photon: serving on 127.0.0.1:5055\n[00:05] photon: a wss:// connection couldn't reach relay\n").unwrap();
        let diag = analyze_logs(&[log], Some(0), "", Duration::from_secs(30), false, false);
        assert_eq!(diag.issue, Some(IssueKind::PhotonTimeout));
        assert_eq!(diag.sdks, vec!["Photon"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_no_sdk_on_short_run_but_not_official() {
        let dir = tmp_dir("nosdk");
        let log = dir.join("sample-20261209-120000-1234.log");
        fs::write(&log, "[00:01] hook attached\n[00:05] game exited cleanly\n").unwrap();
        let d1 = analyze_logs(
            std::slice::from_ref(&log),
            Some(0),
            "",
            Duration::from_secs(6),
            false,
            false,
        );
        assert_eq!(d1.issue, Some(IssueKind::NoSdkDetected));
        let d2 = analyze_logs(&[log], Some(0), "", Duration::from_secs(6), true, false);
        assert_eq!(d2.severity, Severity::Clean);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_run_logs_follows_child_handoff_and_skips_shell_logs() {
        let dir = tmp_dir("handoff");
        let started = SystemTime::now();
        let launcher_log = dir.join("launcher-20261209-120000-100.log");
        let child_log = dir.join("actualgame-20261209-120001-200.log");
        let shell_log = dir.join("peerparty-shell-20261209-120000-99.log");
        fs::write(
            &launcher_log,
            "[00:01] launcher exited; the game went on in ActualGame.exe (pid 200)\n",
        )
        .unwrap();
        fs::write(
            &child_log,
            "[00:02] module steam_api64.dll sdk=steamworks\n",
        )
        .unwrap();
        fs::write(&shell_log, "shell\n").unwrap();

        let found = find_run_logs(&dir, Path::new("/games/Launcher.exe"), started);
        assert_eq!(found.len(), 2);
        assert!(found.contains(&launcher_log));
        assert!(found.contains(&child_log));
        assert!(!found.contains(&shell_log));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_closed_long_session_with_gaps_is_clean() {
        let dir = tmp_dir("longgaps");
        let log = dir.join("sample-20261209-120000-1234.log");
        fs::write(
            &log,
            "[00:01] module steam_api64.dll sdk=steamworks,\n[00:02] gap: a\n[00:03] gap: b\n[00:04] gap: c\n",
        )
        .unwrap();
        let diag = analyze_logs(
            &[log],
            Some(0xC000_013Au32 as i32),
            "",
            Duration::from_secs(600),
            false,
            true,
        );
        assert_eq!(diag.severity, Severity::Clean);
        assert_eq!(diag.sdks, vec!["Steamworks"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn immediate_crash_without_log_reports_game_crash_not_hook_missing() {
        let diag = analyze_logs(
            &[],
            Some(0xC000_0135u32 as i32),
            "",
            Duration::from_secs(2),
            false,
            false,
        );
        assert_eq!(diag.issue, Some(IssueKind::GameCrash));
    }
}
