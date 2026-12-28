//! Session/shell logging, crash handlers, log pruning, and exit-code reporting.

use std::cell::Cell;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use peerparty_protocol::env as penv;

use crate::launch_types::Exited;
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
    let line = exit_line(code, ran);
    eprintln!("peerparty: {line}");
    let detail = code.and_then(|c| crate::crash_report::lookup_crash_detail(exe, pid, c));
    if let Some(detail) = detail.as_deref() {
        let redacted = peerparty_base::redact::log_line(detail);
        eprintln!("peerparty: {redacted}");
        log_exit_lines(log_dir, exe, pid, &[&line, detail]);
    } else {
        log_exit_lines(log_dir, exe, pid, &[&line]);
    }
    Exited(code)
}

/// Appends `line` to the hook's log for that process (`<exe>-<date>-<time>-<pid>.log` in
/// the log folder). If the hook never opened one (the game died before it loaded),
/// a log of that name is started for the line alone.
pub fn log_exit(log_dir: &Path, exe: &Path, pid: u32, line: &str) {
    log_exit_lines(log_dir, exe, pid, &[line]);
}

fn log_exit_lines(log_dir: &Path, exe: &Path, pid: u32, lines: &[&str]) {
    use std::io::Write;
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let [year, month, day, hour, minute, second] = platform::local_time();
    let path = find_log(log_dir, pid).unwrap_or_else(|| {
        log_dir.join(format!(
            "{stem}-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{pid}.log"
        ))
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
                if let Some((_, g)) = line.split_once("] gap: ") {
                    out.push(g.to_string());
                }
                buf.clear();
            }
            out
        })
        .unwrap_or_default();
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let json = json_log_enabled();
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

/// Process-wide launcher/shell log file (`peerparty-shell-<date>-<time>-<pid>.log`),
/// created lazily on first `shell_note()` call so non-game issues (window sizing, GPU
/// shell lifecycle, focus/Game Bar, input routing) always leave a clear diagnostic trail.
pub(super) static SHELL_LOG: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

#[cfg(unix)]
pub(super) mod crash_log {
    use std::cell::UnsafeCell;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicU8, Ordering};

    const MAX_PATH: usize = 512;
    const STATE_EMPTY: u8 = 0;
    const STATE_WRITING: u8 = 1;
    const STATE_READY: u8 = 2;

    struct LogPathBuf(UnsafeCell<[u8; MAX_PATH]>);

    // SAFETY: `LOG_PATH_STATE` enforces a single-writer `EMPTY -> WRITING -> READY`
    // transition before any signal handler reads the buffer with Acquire ordering.
    unsafe impl Sync for LogPathBuf {}

    static LOG_PATH_BUF: LogPathBuf = LogPathBuf(UnsafeCell::new([0; MAX_PATH]));
    static LOG_PATH_STATE: AtomicU8 = AtomicU8::new(STATE_EMPTY);

    /// Records the resolved shell log path in a lock-free NUL-terminated buffer so the
    /// async-signal-safe fatal signal handler can append a crash line without allocating.
    pub(super) fn publish_path(path: &Path) {
        let bytes = OsStr::as_bytes(path.as_os_str());
        if bytes.is_empty() || bytes.len() >= MAX_PATH || bytes.contains(&0) {
            return;
        }
        if LOG_PATH_STATE
            .compare_exchange(
                STATE_EMPTY,
                STATE_WRITING,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            // SAFETY: Winning the `EMPTY -> WRITING` CAS guarantees exclusive write access;
            // `bytes.len() < MAX_PATH` ensures space for `bytes` and the trailing NUL byte.
            unsafe {
                let dst = LOG_PATH_BUF.0.get() as *mut u8;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                *dst.add(bytes.len()) = 0;
            }
            LOG_PATH_STATE.store(STATE_READY, Ordering::Release);
        }
    }

    fn signal_name(sig: libc::c_int) -> &'static [u8] {
        match sig {
            libc::SIGSEGV => b"SIGSEGV",
            libc::SIGBUS => b"SIGBUS",
            libc::SIGABRT => b"SIGABRT",
            libc::SIGILL => b"SIGILL",
            libc::SIGFPE => b"SIGFPE",
            libc::SIGTERM => b"SIGTERM",
            _ => b"SIGNAL",
        }
    }

    fn push_bytes(buf: &mut [u8], len: &mut usize, src: &[u8]) {
        let take = src.len().min(buf.len().saturating_sub(*len));
        buf[*len..*len + take].copy_from_slice(&src[..take]);
        *len += take;
    }

    fn push_u32(buf: &mut [u8], len: &mut usize, mut v: u32) {
        let mut tmp = [0u8; 10];
        let mut n = 0usize;
        if v == 0 {
            tmp[0] = b'0';
            n = 1;
        } else {
            while v > 0 && n < tmp.len() {
                tmp[n] = b'0' + (v % 10) as u8;
                v /= 10;
                n += 1;
            }
        }
        while n > 0 {
            n -= 1;
            if *len < buf.len() {
                buf[*len] = tmp[n];
                *len += 1;
            }
        }
    }

    extern "C" fn handle_fatal_signal(sig: libc::c_int) {
        if LOG_PATH_STATE.load(Ordering::Acquire) == STATE_READY {
            // SAFETY: Observing `STATE_READY` with Acquire ordering synchronizes with
            // `publish_path`'s Release store; the buffer is immutable and NUL-terminated.
            // `open`/`getpid`/`write`/`close` are async-signal-safe POSIX calls.
            unsafe {
                let path = LOG_PATH_BUF.0.get() as *const libc::c_char;
                let fd = libc::open(
                    path,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                    0o644 as libc::c_uint,
                );
                if fd >= 0 {
                    let mut line = [0u8; 128];
                    let mut n = 0usize;
                    push_bytes(&mut line, &mut n, b"[shell] fatal signal ");
                    push_bytes(&mut line, &mut n, signal_name(sig));
                    push_bytes(&mut line, &mut n, b" (");
                    push_u32(&mut line, &mut n, sig.max(0) as u32);
                    push_bytes(&mut line, &mut n, b") pid=");
                    push_u32(&mut line, &mut n, libc::getpid().max(0) as u32);
                    push_bytes(&mut line, &mut n, b"\r\n");
                    let _ = libc::write(fd, line.as_ptr().cast(), n);
                    let _ = libc::close(fd);
                }
            }
        }
        // SAFETY: SA_RESETHAND restored SIG_DFL before entry, so re-raising delivers the
        // exact OS signal and exit status without recursing.
        unsafe { libc::raise(sig) };
    }

    pub(super) fn install_signal_handlers() {
        for sig in [
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGABRT,
            libc::SIGILL,
            libc::SIGFPE,
            libc::SIGTERM,
        ] {
            // SAFETY: `sa` is fully initialized (`zeroed` + `sigemptyset` + handler/flags)
            // and `handle_fatal_signal` uses only async-signal-safe operations.
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = handle_fatal_signal as *const () as usize;
                sa.sa_flags = libc::SA_RESETHAND | libc::SA_NODEFER;
                libc::sigemptyset(&mut sa.sa_mask);
                libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    }
}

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
    let path = SHELL_LOG.get_or_init(|| {
        let explicit = env::var_os(penv::LOG_DIR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        if explicit.is_none() && peerparty_base::loopback_only() {
            return None;
        }
        let dir = explicit.unwrap_or_else(platform::logs_dir);
        let _ = fs::create_dir_all(&dir);
        let _ = prune_logs(&dir, MAX_KEPT_LOGS);
        let [year, month, day, hour, minute, second] = platform::local_time();
        let pid = std::process::id();
        let p = dir.join(format!(
            "peerparty-shell-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{pid}.log"
        ));
        #[cfg(unix)]
        crash_log::publish_path(&p);
        Some(p)
    });
    let Some(path) = path.as_ref() else { return };
    let [_, _, _, hour, minute, second] = platform::local_time();
    let clock = format!("{hour:02}:{minute:02}:{second:02}");
    let out = format_log_line("shell", &clock, line, json_log_enabled());
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(out.as_bytes());
    }
}

/// A line from the launcher (the session's view of a copy: its panes, its frames) into
/// copy `pid`'s hook log, beside the hook's own: one place to read what happened. Left
/// out when that log isn't there yet.
pub fn note(pid: u32, line: &str) {
    use std::io::Write;
    let dir = LOG_DIR.read().clone();
    let Some(path) = dir.and_then(|d| find_log(&d, pid)) else {
        return;
    };
    let [_, _, _, hour, minute, second] = platform::local_time();
    let clock = format!("{hour:02}:{minute:02}:{second:02}");
    let out = format_log_line("peerparty", &clock, line, json_log_enabled());
    if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&path) {
        let _ = f.write_all(out.as_bytes());
    }
}

/// The newest log in `dir` written by process `pid` (the hook names its log after the
/// exe and ends it with `-<pid>.log`).
pub fn find_log(dir: &Path, pid: u32) -> Option<PathBuf> {
    let suffix = format!("-{pid}.log");
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(&suffix))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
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

/// Appends `line` to `file` in one write, then, once the file has `2 * keep` lines, cuts
/// it to its last `keep` through a new file renamed over it: a reader sees the old file
/// or the new one, whole. An advisory lock file (`<file>.lock`) serializes concurrent
/// PeerParty processes across the append, read, and trim-rename sequence.
pub fn note_recent(file: &Path, line: &str, keep: usize) {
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
    if let Ok(text) = fs::read_to_string(file) {
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        if lines.len() >= keep * 2 {
            static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = file.with_extension(format!("tsv.{}.{seq}.tmp", std::process::id()));
            if fs::write(&tmp, lines[lines.len() - keep..].join("\n") + "\n").is_err()
                || fs::rename(&tmp, file).is_err()
            {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
    if let Some(lf) = lock_file {
        let _ = lf.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_exit_lines_writes_crash_detail_and_single_gap_summary() {
        let dir = env::temp_dir().join(format!("peerparty-log-exit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let pid = 42424;
        let existing = dir.join(format!("Example-20261214-010203-{pid}.log"));
        fs::write(&existing, "[0.100s t1] gap: example/call\r\n").expect("seed hook log");

        let exe = Path::new("Example.exe");
        let lines = [
            "game exited after 6.0 s with exit code 3221226505 (0xC0000409), crash: fail fast / stack buffer overrun (__fastfail)",
            r"crash details (Windows Event Log): module=ExampleLib.dll+0x1234 (path=C:\Users\Alice\Games\ExampleLib.dll)",
        ];
        log_exit_lines(&dir, exe, pid, &lines);

        let text = fs::read_to_string(&existing).expect("read log");
        assert!(text.contains("0xC0000409"));
        assert!(text.contains("module=ExampleLib.dll+0x1234"));
        assert!(!text.contains("Alice"));
        assert_eq!(text.matches("peerparty didn't answer 1 kind(s)").count(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_hook_guard_blocks_reentrancy_and_clears_on_unwind() {
        let mut outer_ran = false;
        let mut inner_ran = false;
        assert!(log_panic_with(|| {
            outer_ran = true;
            assert!(!log_panic_with(|| {
                inner_ran = true;
            }));
        }));
        assert!(outer_ran);
        assert!(!inner_ran);

        let res = std::panic::catch_unwind(|| {
            let _ = log_panic_with(|| panic!("simulated panic inside crash logger"));
        });
        assert!(res.is_err());

        let mut after_unwind = false;
        assert!(log_panic_with(|| {
            after_unwind = true;
        }));
        assert!(after_unwind);
    }

    #[test]
    fn panic_hook_guard_skips_while_inside_shell_note() {
        let mut ran = false;
        {
            let _ = IN_SHELL_NOTE.try_with(|w| w.set(true));
            let _guard = ClearShellNote;
            assert!(!log_panic_with(|| {
                ran = true;
            }));
        }
        assert!(!ran);

        assert!(log_panic_with(|| {
            ran = true;
        }));
        assert!(ran);
    }

    fn temp_test_dir(tag: &str) -> std::io::Result<PathBuf> {
        let dir = env::temp_dir().join(format!("peerparty-rt-log-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn prune_logs_keeps_newest_and_preserves_other_entries() -> std::io::Result<()> {
        let dir = temp_test_dir("prune")?;
        for name in [
            "app-20260101-000001-1.log",
            "app-20260101-000002-2.log",
            "app-20260101-000003-3.log",
            "app-20260101-000004-4.log",
            "app-20260101-000005-5.LOG",
        ] {
            fs::write(dir.join(name), "log\n")?;
        }
        let non_log = dir.join("notes.txt");
        let sub_dir = dir.join("nested.log");
        fs::write(&non_log, "keep")?;
        fs::create_dir_all(&sub_dir)?;

        assert_eq!(prune_logs(&dir, 2), 3);
        assert!(non_log.is_file());
        assert!(sub_dir.is_dir());
        assert!(dir.join("app-20260101-000005-5.LOG").is_file());
        assert!(dir.join("app-20260101-000004-4.log").is_file());
        assert!(!dir.join("app-20260101-000001-1.log").exists());
        assert_eq!(prune_logs(&dir, 2), 0);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn prune_logs_returns_zero_for_missing_dir() {
        let missing =
            env::temp_dir().join(format!("peerparty-rt-log-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&missing);
        assert_eq!(prune_logs(&missing, 5), 0);
    }

    #[test]
    fn exit_meaning_and_exit_line_format_known_and_unknown_codes() {
        assert_eq!(exit_meaning(0), Some("normal exit"));
        assert_eq!(exit_meaning(0xC000_0005), Some("crash: access violation"));
        assert_eq!(
            exit_meaning(0xC000_0409),
            Some("crash: fail fast / stack buffer overrun (__fastfail)")
        );
        assert_eq!(exit_meaning(0xC000_0374), Some("crash: heap corruption"));
        assert_eq!(exit_meaning(0xC000_00FD), Some("crash: stack overflow"));
        assert_eq!(
            exit_meaning(0xE06D_7363),
            Some("crash: unhandled C++ exception")
        );
        assert_eq!(exit_meaning(42), None);

        assert_eq!(
            exit_line(None, None),
            "game exited; its exit code couldn't be read"
        );
        assert_eq!(
            exit_line(Some(0), Some(std::time::Duration::from_millis(2500))),
            "game exited after 2.5 s with exit code 0 (0x00000000), normal exit"
        );
        assert_eq!(
            exit_line(Some(0xC000_0005), None),
            "game exited with exit code 3221225477 (0xC0000005), crash: access violation"
        );
        assert_eq!(
            exit_line(Some(7), None),
            "game exited with exit code 7 (0x00000007)"
        );
    }

    #[test]
    fn find_log_matches_exact_pid_suffix() -> std::io::Result<()> {
        let dir = temp_test_dir("find")?;
        let target = dir.join("game-20260101-120000-1234.log");
        let other = dir.join("game-20260101-120001-12345.log");
        fs::write(&target, "target")?;
        fs::write(&other, "other")?;

        assert_eq!(find_log(&dir, 1234), Some(target));
        assert_eq!(find_log(&dir, 123), None);
        assert_eq!(find_log(&dir, 12345), Some(other));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn note_recent_appends_and_trims_at_double_keep() -> std::io::Result<()> {
        let dir = temp_test_dir("recent")?;
        let file = dir.join("recent.tsv");
        let keep = 3usize;
        for i in 0..(keep * 2 - 1) {
            note_recent(&file, &format!("100{i}\tgame-{i}.exe"), keep);
        }
        let before = fs::read_to_string(&file)?;
        assert_eq!(before.lines().count(), keep * 2 - 1);

        note_recent(&file, "1005\tgame-5.exe", keep);
        let after = fs::read_to_string(&file)?;
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(
            lines,
            vec!["1003\tgame-3.exe", "1004\tgame-4.exe", "1005\tgame-5.exe"]
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)?
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
            .collect();
        assert!(leftovers.is_empty(), "unexpected temp files: {leftovers:?}");
        assert!(dir.join("recent.tsv.lock").is_file());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn note_recent_concurrent_trims_leave_no_temp_files() -> std::io::Result<()> {
        let dir = temp_test_dir("recent-concurrent")?;
        let file = dir.join("recent.tsv");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let f = file.clone();
                std::thread::spawn(move || {
                    for i in 0..20 {
                        note_recent(&f, &format!("{t}{i:02}\tgame-{t}-{i}.exe"), 3);
                    }
                })
            })
            .collect();
        for handle in threads {
            assert!(handle.join().is_ok());
        }
        let leftovers: Vec<_> = fs::read_dir(&dir)?
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
            .collect();
        assert!(leftovers.is_empty(), "unexpected temp files: {leftovers:?}");
        let text = fs::read_to_string(&file)?;
        assert!(!text.is_empty());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn log_exit_creates_new_log_and_redacts_user_path() -> std::io::Result<()> {
        let dir = temp_test_dir("create")?;
        let pid = 51515;
        log_exit(
            &dir,
            Path::new("SampleGame.exe"),
            pid,
            r"launched from C:\Users\Bob\Games\SampleGame.exe",
        );
        let path = match find_log(&dir, pid) {
            Some(p) => p,
            None => panic!("expected log_exit to create a log file for pid {pid}"),
        };
        let text = fs::read_to_string(&path)?;
        assert!(text.contains("SampleGame.exe"));
        assert!(!text.contains("Bob"));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn format_log_line_jsonl_escapes_and_redacts() {
        let peer =
            peerparty_base::redact::RedactedIp::from(std::net::Ipv4Addr::new(203, 0, 113, 9));
        let body = format!("peer \"{peer}\" C:\\Users\\Alice\\game.exe\npath\\to\t\u{07}");
        let line = format_log_line("shell", "12:34:56", &body, true);
        assert!(line.ends_with("\"}\n"), "{line}");
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid jsonl");
        assert_eq!(parsed["source"], "shell");
        assert_eq!(parsed["level"], "info");
        let tid = parsed["tid"].as_u64().expect("numeric tid");
        assert!(tid > 0, "expected non-zero tid, got {tid}");
        let msg = parsed["msg"].as_str().expect("msg string");
        assert!(!msg.contains("203.0.113.9"), "{msg}");
        assert!(!msg.contains("Alice"), "{msg}");
        assert!(msg.contains("peer-"), "{msg}");
        assert!(msg.contains("path\\to\t\u{07}"), "{msg}");

        for (sample, expected_level) in [
            ("panic on thread ui: boom", "error"),
            (
                "crash details (Windows Event Log): module=ExampleLib.dll+0x1234",
                "error",
            ),
            (
                "game exited after 6.0 s with exit code 3221226505 (0xC0000409), crash: fail fast / stack buffer overrun (__fastfail)",
                "error",
            ),
            ("game exited with exit code 7 (0x00000007)", "error"),
            ("[shell] fatal signal SIGSEGV (11) pid=123", "error"),
            ("gap: example/call", "warn"),
            ("  gap: example/call", "warn"),
            (
                "peerparty didn't answer 1 kind(s) of call this run:",
                "warn",
            ),
            ("game exited; its exit code couldn't be read", "warn"),
            (
                "game exited after 2.5 s with exit code 0 (0x00000000), normal exit",
                "info",
            ),
            ("game exited with exit code 0", "info"),
            ("game exited with exit code 0.", "info"),
            ("game exited with exit code 0, clean shutdown", "info"),
            ("game exited with exit code 01", "error"),
            ("game exited with exit code 0x1", "error"),
        ] {
            let formatted = format_log_line("peerparty", "12:34:57", sample, true);
            let value: serde_json::Value = serde_json::from_str(&formatted).expect("valid jsonl");
            assert_eq!(
                value["level"], expected_level,
                "unexpected level for {sample:?}: {formatted}"
            );
            assert_eq!(value["source"], "peerparty");
            assert_eq!(value["tid"].as_u64(), Some(tid));
        }
    }
}
