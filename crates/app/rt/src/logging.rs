//! Session/shell logging, crash handlers, log pruning, and exit-code reporting.

use std::cell::Cell;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use peerparty_protocol::env as penv;

use crate::exit_status::Exited;
use crate::os as platform;

/// Maximum number of `.log` files retained in the default `%TEMP%\peerparty\logs` folder.
pub const MAX_KEPT_LOGS: usize = 30;

fn json_log_enabled() -> bool {
    static JSON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *JSON.get_or_init(|| penv::env_bool(penv::LOG_JSON).unwrap_or(false))
}

fn push_json_escaped(out: &mut String, s: &str) {
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0C => "\\f",
            0x00..=0x1F => {
                out.push_str(&s[start..i]);
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{b:04x}");
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        out.push_str(&s[start..i]);
        out.push_str(esc);
        start = i + 1;
    }
    out.push_str(&s[start..]);
}

fn current_tid() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: `GetCurrentThreadId` has no preconditions and cannot fail.
        unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
    }
    #[cfg(not(windows))]
    {
        use std::hash::{Hash, Hasher};
        let mut h = peerparty_base::hash::Fnv1a64::new();
        std::thread::current().id().hash(&mut h);
        let id = h.finish() as u32;
        if id == 0 { 1 } else { id }
    }
}

fn has_exit_code_zero(s: &str) -> bool {
    const NEEDLE: &str = "with exit code 0";
    let mut rest = s;
    while let Some(pos) = rest.find(NEEDLE) {
        let after = &rest[pos + NEEDLE.len()..];
        if after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
        {
            return true;
        }
        rest = after;
    }
    false
}

fn infer_level(body: &str) -> &'static str {
    let trimmed = body.trim_start();
    if trimmed.starts_with("panic ")
        || trimmed.starts_with("crash details ")
        || trimmed.contains(", crash:")
        || trimmed.contains("fatal signal ")
        || (trimmed.starts_with("game exited")
            && trimmed.contains("with exit code ")
            && !has_exit_code_zero(trimmed))
    {
        "error"
    } else if trimmed.starts_with("gap: ")
        || trimmed.starts_with("peerparty didn't answer ")
        || (trimmed.starts_with("game exited") && trimmed.contains("exit code couldn't be read"))
    {
        "warn"
    } else {
        "info"
    }
}

fn format_log_line(source: &str, clock: &str, msg: &str, json: bool) -> String {
    let redacted = peerparty_base::redact::log_line(msg);
    if json {
        use std::fmt::Write as _;
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let tid = current_tid();
        let level = infer_level(&redacted);
        let mut out = String::with_capacity(redacted.len() + 96);
        let _ = write!(
            out,
            "{{\"ts_ms\":{ts_ms},\"tid\":{tid},\"source\":\"{source}\",\"level\":\"{level}\",\"msg\":\""
        );
        push_json_escaped(&mut out, &redacted);
        out.push_str("\"}\n");
        out
    } else {
        format!("[{source} {clock}] {redacted}\r\n")
    }
}

/// Keeps the newest `keep` `.log` files in `dir` and removes older ones. Non-`.log` files,
/// subdirectories, and files currently held open by a running game are left untouched.
pub fn prune_logs(dir: &Path, keep: usize) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut logs: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        let path = entry.path();
        if !path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("log"))
        {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        logs.push((path, modified));
    }
    if logs.len() <= keep {
        return 0;
    }
    // Newest first; break timestamp ties deterministically by filename (which embeds YYYYMMDD-HHMMSS).
    logs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let mut removed = 0;
    for (path, _) in logs.into_iter().skip(keep) {
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// What an exit code usually means: the NTSTATUS of a crash, or a runtime's
/// unhandled-exception code. `None` for an ordinary code the game chose itself.
pub fn exit_meaning(code: u32) -> Option<&'static str> {
    Some(match code {
        0 => "normal exit",
        0xC000_0005 => "crash: access violation",
        0xC000_0409 => "crash: fail fast / stack buffer overrun (__fastfail)",
        0xC000_0374 => "crash: heap corruption",
        0xC000_00FD => "crash: stack overflow",
        0xC000_001D => "crash: illegal instruction",
        0xC000_0094 => "crash: integer divide by zero",
        0xC000_0135 => "a DLL it needs wasn't found",
        0xC000_0142 => "a DLL failed to initialize",
        0xC000_013A => "stopped with Ctrl+C or its console closed",
        0x4001_0004 => "ended by a debugger or another program",
        0x8000_0003 => "crash: breakpoint",
        0xE043_4352 => "crash: unhandled .NET exception",
        0xE06D_7363 => "crash: unhandled C++ exception",
        _ => return None,
    })
}

/// The line PeerParty logs when the game exits.
pub fn exit_line(code: Option<u32>, ran: Option<std::time::Duration>) -> String {
    let ran = ran
        .map(|d| format!(" after {:.1} s", d.as_secs_f64()))
        .unwrap_or_default();
    match code {
        None => format!("game exited{ran}; its exit code couldn't be read"),
        Some(c) => {
            let what = exit_meaning(c)
                .map(|m| format!(", {m}"))
                .unwrap_or_default();
            format!("game exited{ran} with exit code {c} ({c:#010X}){what}")
        }
    }
}

/// Says how the game ended (`exit_line`) on the command line and in the hook's log for
/// its process, and hands back that end. On a Windows crash exit (such as `__fastfail` /
/// `0xC0000409`, which bypasses in-process exception handlers), also appends the matching
/// `Application Error` (Event ID 1000) faulting module and offset when available.
pub fn report_exit(
    log_dir: &Path,
    exe: &Path,
    pid: u32,
    code: Option<u32>,
    ran: Option<std::time::Duration>,
) -> Exited {
    report_exit_for_slot(log_dir, exe, pid, None, code, ran)
}

/// Slot-aware variant of [`report_exit`] so split-screen slots sharing a Wine/Proton PID
/// record their exit line in the matching `-s<slot>-<pid>.log` file.
pub fn report_exit_for_slot(
    log_dir: &Path,
    exe: &Path,
    pid: u32,
    slot: Option<u32>,
    code: Option<u32>,
    ran: Option<std::time::Duration>,
) -> Exited {
    let line = exit_line(code, ran);
    eprintln!("peerparty: {line}");
    let detail = code.and_then(|c| crate::crash_report::lookup_crash_detail(exe, pid, c));
    if let Some(detail) = detail.as_deref() {
        let redacted = peerparty_base::redact::log_line(detail);
        eprintln!("peerparty: {redacted}");
        log_exit_lines(log_dir, exe, pid, slot, &[&line, detail]);
    } else {
        log_exit_lines(log_dir, exe, pid, slot, &[&line]);
    }
    Exited(code)
}

/// Appends `line` to the hook's log for that process (`<exe>-<date>-<time>-<pid>.log` in
/// the log folder). If the hook never opened one (the game died before it loaded),
/// a log of that name is started for the line alone.
pub fn log_exit(log_dir: &Path, exe: &Path, pid: u32, line: &str) {
    log_exit_lines(log_dir, exe, pid, None, &[line]);
}

/// Slot-aware variant of [`log_exit`].
pub fn log_exit_for_slot(log_dir: &Path, exe: &Path, pid: u32, slot: Option<u32>, line: &str) {
    log_exit_lines(log_dir, exe, pid, slot, &[line]);
}

fn extract_gap_from_line(line: &str) -> Option<String> {
    if let Some((_, g)) = line.split_once("] gap: ") {
        return Some(g.to_string());
    }
    if line.starts_with('{') {
        let val: serde_json::Value = serde_json::from_str(line).ok()?;
        let msg = val.get("msg").and_then(serde_json::Value::as_str)?;
        if let Some(g) = msg.strip_prefix("gap: ") {
            return Some(g.to_string());
        }
    }
    None
}

fn log_exit_lines(log_dir: &Path, exe: &Path, pid: u32, slot: Option<u32>, lines: &[&str]) {
    log_exit_lines_with_mode(log_dir, exe, pid, slot, lines, json_log_enabled());
}

fn log_exit_lines_with_mode(
    log_dir: &Path,
    exe: &Path,
    pid: u32,
    slot: Option<u32>,
    lines: &[&str],
    json: bool,
) {
    use std::io::Write;
    let [year, month, day, hour, minute, second] = platform::local_time();
    let path = find_log_for_slot(log_dir, pid, slot).unwrap_or_else(|| {
        let stem = exe
            .file_stem()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        match slot {
            Some(s) => log_dir.join(format!(
                "{stem}-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-s{s}-{pid}.log"
            )),
            None => log_dir.join(format!(
                "{stem}-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{pid}.log"
            )),
        }
    });
    let clock = format!("{hour:02}:{minute:02}:{second:02}");
    // What PeerParty didn't answer this run (the hook's `gap:` lines), in one place.
    const MAX_GAP_SCAN_BYTES: u64 = 16 * 1024 * 1024;
    let gaps: Vec<String> = fs::File::open(&path)
        .map(|f| {
            use std::io::{BufRead, BufReader, Read};
            let mut br = BufReader::new(f.take(MAX_GAP_SCAN_BYTES));
            let mut buf = String::new();
            let mut out = Vec::new();
            while br.read_line(&mut buf).is_ok_and(|n| n > 0) {
                let mut line = buf.as_str();
                if let Some(s) = line.strip_suffix('\n') {
                    line = s;
                }
                if let Some(s) = line.strip_suffix('\r') {
                    line = s;
                }
                if let Some(g) = extract_gap_from_line(line) {
                    out.push(g);
                }
                buf.clear();
            }
            out
        })
        .unwrap_or_default();
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        for line in lines {
            let _ = f.write_all(format_log_line("peerparty", &clock, line, json).as_bytes());
        }
        if !gaps.is_empty() {
            let summary = format!(
                "peerparty didn't answer {} kind(s) of call this run:",
                gaps.len()
            );
            let _ = f.write_all(format_log_line("peerparty", &clock, &summary, json).as_bytes());
            for g in &gaps {
                let gap_line = format!("  gap: {g}");
                let _ =
                    f.write_all(format_log_line("peerparty", &clock, &gap_line, json).as_bytes());
            }
        }
    }
}

/// The folder the hooks write their logs in, once a launch said (`set_log_dir`).
pub(super) static LOG_DIR: peerparty_base::sync::RwLock<Option<PathBuf>> =
    peerparty_base::sync::RwLock::new(None);

type SlotLogKey = (PathBuf, u32, Option<u32>);

static SLOT_LOG_CACHE: peerparty_base::sync::Mutex<
    Option<std::collections::HashMap<SlotLogKey, PathBuf>>,
> = peerparty_base::sync::Mutex::new(None);

pub(super) struct ShellLog {
    path: PathBuf,
    file: peerparty_base::sync::Mutex<Option<fs::File>>,
}

/// Process-wide launcher/shell log file (`peerparty-shell-<date>-<time>-<pid>.log`),
/// created lazily on first `shell_note()` call so non-game issues (window sizing, GPU
/// shell lifecycle, focus/Game Bar, input routing) always leave a clear diagnostic trail.
pub(super) static SHELL_LOG: std::sync::OnceLock<Option<ShellLog>> = std::sync::OnceLock::new();

#[cfg(unix)]
#[path = "logging_crash.rs"]
pub(super) mod crash_log;

thread_local! {
    /// Set while this thread is inside the launcher panic hook so a nested panic during
    /// logging cannot recurse endlessly.
    static IN_PANIC: Cell<bool> = const { Cell::new(false) };
    /// Set while this thread is inside `shell_note` (including `SHELL_LOG.get_or_init`),
    /// so a panic during shell log initialization or writing skips re-entering `shell_note`
    /// and avoids `OnceLock` self-deadlock or double-panic abort.
    static IN_SHELL_NOTE: Cell<bool> = const { Cell::new(false) };
}

struct ClearPanic;
impl Drop for ClearPanic {
    fn drop(&mut self) {
        let _ = IN_PANIC.try_with(|p| p.set(false));
    }
}

struct ClearShellNote;
impl Drop for ClearShellNote {
    fn drop(&mut self) {
        let _ = IN_SHELL_NOTE.try_with(|w| w.set(false));
    }
}

fn log_panic_with(emit: impl FnOnce()) -> bool {
    if !IN_PANIC.try_with(|p| !p.replace(true)).unwrap_or(false) {
        return false;
    }
    let _guard = ClearPanic;
    if IN_SHELL_NOTE.try_with(Cell::get).unwrap_or(true) {
        return false;
    }
    emit();
    true
}

/// Installs a process-wide panic hook (and Unix async-signal-safe fatal signal handler) so
/// unexpected crashes in headless/Gaming Mode handoff sessions leave a diagnostic line in
/// `peerparty-shell-*.log` before terminating.
pub fn install_crash_handlers() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log_panic_with(|| {
                let thread = std::thread::current();
                let tname = thread.name().unwrap_or("<unnamed>");
                let loc = info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                    .unwrap_or_else(|| "<unknown>".into());
                let msg = info
                    .payload()
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("<non-string panic>");
                shell_note(&format!("panic on thread {tname} at {loc}: {msg}"));
            });
            prev(info);
        }));
        #[cfg(unix)]
        crash_log::install_signal_handlers();
    });
}

/// Where the hooks' logs go, for `note`.
pub fn set_log_dir(dir: &Path) {
    *LOG_DIR.write() = Some(dir.to_path_buf());
    if let Some(cache) = SLOT_LOG_CACHE.lock().as_mut() {
        cache.clear();
    }
}

fn cached_log_for_slot(dir: &Path, pid: u32, slot: Option<u32>) -> Option<PathBuf> {
    let key = (dir.to_path_buf(), pid, slot);
    if let Some(hit) = SLOT_LOG_CACHE
        .lock()
        .as_ref()
        .and_then(|c| c.get(&key).cloned())
    {
        return Some(hit);
    }
    let found = find_log_for_slot(dir, pid, slot)?;
    SLOT_LOG_CACHE
        .lock()
        .get_or_insert_with(std::collections::HashMap::new)
        .insert(key, found.clone());
    Some(found)
}

fn invalidate_slot_log(dir: &Path, pid: u32, slot: Option<u32>) {
    if let Some(cache) = SLOT_LOG_CACHE.lock().as_mut() {
        cache.remove(&(dir.to_path_buf(), pid, slot));
    }
}

/// Appends a timestamped diagnostic line to the launcher/shell log in `%TEMP%\peerparty\logs`
/// (or `PEERPARTY_LOG_DIR`). Skipped during loopback unit tests unless `PEERPARTY_LOG_DIR`
/// is explicitly set.
pub fn shell_note(line: &str) {
    use std::io::Write;
    if !IN_SHELL_NOTE
        .try_with(|w| !w.replace(true))
        .unwrap_or(false)
    {
        return;
    }
    let _guard = ClearShellNote;
    let shell_log = SHELL_LOG.get_or_init(|| {
        let explicit = env::var_os(penv::LOG_DIR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        if explicit.is_none() && peerparty_base::loopback_only() {
            return None;
        }
        let dir = explicit.unwrap_or_else(platform::logs_dir);
        let _ = fs::create_dir_all(&dir);
        let [year, month, day, hour, minute, second] = platform::local_time();
        let pid = std::process::id();
        let p = dir.join(format!(
            "peerparty-shell-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{pid}.log"
        ));
        #[cfg(unix)]
        crash_log::publish_path(&p);
        let _ = std::thread::Builder::new()
            .name("peerparty-log-prune".into())
            .spawn(move || {
                let _ = prune_logs(&dir, MAX_KEPT_LOGS);
            });
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .ok();
        Some(ShellLog {
            path: p,
            file: peerparty_base::sync::Mutex::new(file),
        })
    });
    let Some(shell_log) = shell_log.as_ref() else {
        return;
    };
    let [_, _, _, hour, minute, second] = platform::local_time();
    let clock = format!("{hour:02}:{minute:02}:{second:02}");
    let out = format_log_line("shell", &clock, line, json_log_enabled());
    let mut guard = shell_log.file.lock();
    if guard.is_none() {
        *guard = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&shell_log.path)
            .ok();
    }
    if let Some(f) = guard.as_mut() {
        let _ = f.write_all(out.as_bytes());
    }
}

/// A line from the launcher (the session's view of a copy: its panes, its frames) into
/// copy `pid`'s hook log, beside the hook's own: one place to read what happened. Left
/// out when that log isn't there yet.
pub fn note(pid: u32, line: &str) {
    note_for_slot(pid, None, line);
}

/// Slot-aware variant of [`note`] so split-screen slots sharing a Wine/Proton PID write
/// diagnostics into the matching `-s<slot>-<pid>.log` file instead of another slot's log.
pub fn note_for_slot(pid: u32, slot: Option<u32>, line: &str) {
    use std::io::Write;
    let Some(dir) = LOG_DIR.read().clone() else {
        return;
    };
    let Some(path) = cached_log_for_slot(&dir, pid, slot) else {
        return;
    };
    let [_, _, _, hour, minute, second] = platform::local_time();
    let clock = format!("{hour:02}:{minute:02}:{second:02}");
    let out = format_log_line("peerparty", &clock, line, json_log_enabled());
    match fs::OpenOptions::new().append(true).open(&path) {
        Ok(mut f) => {
            let _ = f.write_all(out.as_bytes());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            invalidate_slot_log(&dir, pid, slot);
            if let Some(fresh) = cached_log_for_slot(&dir, pid, slot)
                && let Ok(mut f) = fs::OpenOptions::new().append(true).open(&fresh)
            {
                let _ = f.write_all(out.as_bytes());
            }
        }
        Err(_) => {}
    }
}

/// Returns `true` when `prefix` (the filename before `-<pid>.log`) ends with a
/// split-screen slot tag `-s<digits>` as emitted by `hook_rt::log::format_log_name`.
fn has_slot_tag(prefix: &str) -> bool {
    prefix.rsplit_once('-').is_some_and(|(_, tag)| {
        tag.strip_prefix('s')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The newest log in `dir` written by process `pid` (the hook names its log after the
/// exe and ends it with `-<pid>.log`, or `-s<slot>-<pid>.log` for split-screen slots).
pub fn find_log(dir: &Path, pid: u32) -> Option<PathBuf> {
    find_log_for_slot(dir, pid, None)
}

/// Slot-aware variant of [`find_log`]. When `slot` is `Some(s)`, prefers the newest
/// `-s<s>-<pid>.log` file and falls back to the newest legacy unslotted `-<pid>.log`
/// file, without silently returning a log belonging to a different `-s<other>-<pid>.log`
/// slot (which can collide across separate Wine/Proton PID namespaces).
pub fn find_log_for_slot(dir: &Path, pid: u32, slot: Option<u32>) -> Option<PathBuf> {
    let pid_suffix = format!("-{pid}.log");
    let slot_suffix = slot.map(|s| format!("-s{s}-{pid}.log"));
    let mut best_slot: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut best_legacy: Option<(std::time::SystemTime, PathBuf)> = None;

    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Some(prefix) = name_str.strip_suffix(&pid_suffix) else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let candidate = (modified, entry.path());
        if let Some(target) = slot_suffix.as_deref() {
            if name_str.ends_with(target) && best_slot.as_ref().is_none_or(|b| candidate > *b) {
                best_slot = Some(candidate);
            } else if !name_str.ends_with(target)
                && !has_slot_tag(prefix)
                && best_legacy.as_ref().is_none_or(|b| candidate > *b)
            {
                best_legacy = Some(candidate);
            }
        } else if best_legacy.as_ref().is_none_or(|b| candidate > *b) {
            best_legacy = Some(candidate);
        }
    }

    best_slot.or(best_legacy).map(|(_, path)| path)
}

/// Notes the game in `recent.tsv` in PeerParty's folder (`platform::data_dir`: time,
/// exe), the launcher window's Recent list. A test run (`PEERPARTY_LOOPBACK=1`) isn't
/// noted.
///
/// Copies start at the same moment (two players on this PC, the tests), so the line is
/// appended in one write and the file is only ever replaced whole (a new file renamed
/// over it), never emptied and refilled: a launch that read it mid-rewrite used to write
/// back only its own line, and the rest of the list was gone.
pub fn remember(exe: &Path) {
    if peerparty_base::loopback_only() {
        return;
    }
    let dir = platform::data_dir();
    let _ = fs::create_dir_all(&dir);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    note_recent(
        &dir.join("recent.tsv"),
        &format!("{now}\t{}", exe.display()),
        RECENT_KEEP,
    );
}

/// How many launches recent.tsv keeps (trimmed back to that once it has twice as many).
pub const RECENT_KEEP: usize = 200;

fn recent_lock_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    file.with_file_name(name)
}

const MAX_RECENT_READ_BYTES: u64 = 2 * 1024 * 1024;

fn read_tail_lines(file: &Path, max_bytes: u64) -> std::io::Result<(String, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(file)?;
    let len = f.metadata()?.len();
    let truncated = len > max_bytes;
    if truncated {
        f.seek(SeekFrom::End(-(max_bytes as i64)))?;
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    f.take(max_bytes).read_to_end(&mut buf)?;
    let slice = if truncated {
        // Drop the partial first line (and any split UTF-8 prefix).
        let start = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        buf.get(start..).unwrap_or_default()
    } else {
        buf.as_slice()
    };
    Ok((String::from_utf8_lossy(slice).into_owned(), truncated))
}

/// Appends `line` to `file` in one write, then, once the file has `2 * keep` lines, cuts
/// it to its last `keep` through a new file renamed over it: a reader sees the old file
/// or the new one, whole. An advisory lock file (`<file>.lock`) serializes concurrent
/// PeerParty processes across the append, read, and trim-rename sequence.
pub fn note_recent(file: &Path, line: &str, keep: usize) {
    note_recent_bounded(file, line, keep, MAX_RECENT_READ_BYTES);
}

fn note_recent_bounded(file: &Path, line: &str, keep: usize, max_bytes: u64) {
    static TRIM_LOCK: peerparty_base::sync::Mutex<()> = peerparty_base::sync::Mutex::new(());
    let _guard = TRIM_LOCK.lock();
    let lock_path = recent_lock_path(file);
    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .ok()
        .filter(|lf| lf.lock().is_ok());
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file) {
        use std::io::Write;
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
    if lock_file.is_some()
        && let Ok((text, truncated)) = read_tail_lines(file, max_bytes)
    {
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        if !lines.is_empty() && (truncated || lines.len() >= keep * 2) {
            static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut tmp_name = file.file_name().unwrap_or_default().to_os_string();
            tmp_name.push(format!(".{}.{seq}.tmp", std::process::id()));
            let tmp = file.with_file_name(tmp_name);
            let tail = lines
                .get(lines.len().saturating_sub(keep)..)
                .unwrap_or(&lines);
            let mut out = String::with_capacity(tail.iter().map(|l| l.len() + 1).sum());
            for l in tail {
                out.push_str(l);
                out.push('\n');
            }
            if fs::write(&tmp, out).is_err() || fs::rename(&tmp, file).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
    if let Some(lf) = lock_file {
        let _ = lf.unlock();
    }
}

#[cfg(test)]
#[path = "logging_tests.rs"]
mod tests;

#[cfg(test)]
mod bounded_recent_tests {
    use super::*;

    #[test]
    fn note_recent_bounded_drops_partial_first_line_and_trims() -> std::io::Result<()> {
        let dir = env::temp_dir().join(format!(
            "peerparty-rt-recent-bounded-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let file = dir.join("recent.tsv");

        let seed = concat!(
            "1000\t/very/long/path/with/utf8/\u{00e9}\u{00e9}\u{00e9}/app0.exe\n",
            "1001\tapp1.exe\n",
            "1002\tapp2.exe\n",
        );
        fs::write(&file, seed)?;

        let (tail_text, truncated) = read_tail_lines(&file, 45)?;
        assert!(truncated);
        let tail_lines: Vec<&str> = tail_text.lines().collect();
        assert_eq!(tail_lines, vec!["1001\tapp1.exe", "1002\tapp2.exe"]);

        note_recent_bounded(&file, "1003\tapp3.exe", 2, 45);
        let after = fs::read_to_string(&file)?;
        let after_lines: Vec<&str> = after.lines().collect();
        assert_eq!(after_lines, vec!["1002\tapp2.exe", "1003\tapp3.exe"]);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
