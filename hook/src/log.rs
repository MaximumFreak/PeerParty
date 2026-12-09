//! One log file per game run: `<exe>-<yyyymmdd-hhmmss>-<pid>.log` in PEERPARTY_LOG_DIR
//! (set by the launcher), else a `logs` folder next to the DLL.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, Once, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};

struct Log {
    file: Mutex<File>,
    start: Instant,
    /// Bytes written so far (see MAX_BYTES).
    written: std::sync::atomic::AtomicU64,
}

/// A run's log stops here. Lines are thinned out where they repeat, so a real run stays
/// far below this; it is for whatever isn't (another player's copy sending something
/// that is logged every time, say), which must not fill the disk.
const MAX_BYTES: u64 = 256 << 20;

static LOG: OnceLock<Log> = OnceLock::new();
static CALLS: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    /// Set while this thread is inside PeerParty code, so hooked calls made by our own
    /// logging (file writes, name lookups) aren't logged again.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Set while this thread is inside the panic hook, so a panic during logging
    /// cannot recurse endlessly.
    static IN_PANIC: Cell<bool> = const { Cell::new(false) };
    /// Set while this thread holds `Log::file`, so a panic from inside `line` skips
    /// re-locking the non-reentrant mutex.
    static WRITING: Cell<bool> = const { Cell::new(false) };
}

pub fn open(dll_dir: PathBuf, exe_name: &str) -> Option<PathBuf> {
    let dir = crate::config::HookConfig::global().log_dir.clone().unwrap_or_else(|| dll_dir.join("logs"));
    let _ = std::fs::create_dir_all(&dir);
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    let name = format!(
        "{exe_name}-{:04}{:02}{:02}-{:02}{:02}{:02}-{}.log",
        t.wYear,
        t.wMonth,
        t.wDay,
        t.wHour,
        t.wMinute,
        t.wSecond,
        unsafe { GetCurrentProcessId() }
    );
    let path = dir.join(name);
    // Appending: the session writes its own lines into this log while the game runs
    // (the launcher's `launch::note`), and writes at a position of the hook's own would
    // land over them.
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()?;
    LOG.set(Log {
        file: Mutex::new(file),
        start: Instant::now(),
        written: std::sync::atomic::AtomicU64::new(0),
    })
    .ok()?;
    Some(path)
}

#[inline(never)]
pub fn line(args: fmt::Arguments) {
    let Some(log) = LOG.get() else { return };
    if log.written.load(std::sync::atomic::Ordering::Relaxed) >= MAX_BYTES {
        return;
    }
    let ms = log.start.elapsed().as_millis();
    let body = format!("{args}");
    let body = peerparty_core::redact::log_line(&body);
    let mut text = format!(
        "[{:>4}.{:03} t{:<5}] {body}\r\n",
        ms / 1000,
        ms % 1000,
        unsafe { GetCurrentThreadId() }
    );
    if let Ok(mut f) = log.file.lock() {
        let _ = WRITING.try_with(|w| w.set(true));
        let _writing = ClearWriting;
        let before = log.written.fetch_add(text.len() as u64, std::sync::atomic::Ordering::Relaxed);
        if before >= MAX_BYTES {
            return;
        }
        if before + text.len() as u64 >= MAX_BYTES {
            text.push_str(&format!("[log] this log reached {} MiB: nothing more is written to it this run\r\n", MAX_BYTES >> 20));
        }
        let _ = f.write_all(text.as_bytes());
        // A spike log is only useful if a crash still leaves it on disk.
        let _ = f.flush();
    }
}

struct ClearWriting;
impl Drop for ClearWriting {
    fn drop(&mut self) {
        let _ = WRITING.try_with(|w| w.set(false));
    }
}

struct ClearPanic;
impl Drop for ClearPanic {
    fn drop(&mut self) {
        let _ = IN_PANIC.try_with(|p| p.set(false));
    }
}

/// Installs a panic hook once so both caught (`catch_unwind`) and uncaught panics
/// inside the injected DLL are written to the hook log rather than disappearing into
/// a GUI game's absent stderr. Chains to the previous hook afterwards.
pub fn install_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log_panic(info);
            prev(info);
        }));
    });
}

fn panic_payload(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic>")
}

fn format_panic_line(tname: &str, tid: u32, loc: Option<(&str, u32, u32)>, msg: &str) -> String {
    match loc {
        Some((file, line, col)) => format!("panic on thread {tname} (tid {tid}) at {file}:{line}:{col}: {msg}"),
        None => format!("panic on thread {tname} (tid {tid}) at <unknown>: {msg}"),
    }
}

fn format_panic(info: &std::panic::PanicHookInfo<'_>) -> String {
    let thread = std::thread::current();
    let tname = thread.name().unwrap_or("<unnamed>");
    let tid = unsafe { GetCurrentThreadId() };
    let loc = info.location().map(|l| (l.file(), l.line(), l.column()));
    format_panic_line(tname, tid, loc, panic_payload(info.payload()))
}

fn log_panic_with(emit: impl FnOnce()) -> bool {
    if !IN_PANIC.try_with(|p| !p.replace(true)).unwrap_or(false) {
        return false;
    }
    let _guard = ClearPanic;
    if WRITING.try_with(Cell::get).unwrap_or(true) {
        return false;
    }
    emit();
    true
}

fn log_panic(info: &std::panic::PanicHookInfo<'_>) {
    log_panic_with(|| {
        line(format_args!("{}", format_panic(info)));
    });
}

struct ClearBusy;
impl Drop for ClearBusy {
    fn drop(&mut self) {
        let _ = BUSY.try_with(|b| b.set(false));
    }
}

/// Logs `body` for the first `first` hits of `key`, then at powers of two.
/// Skipped when this thread is already inside PeerParty (a log write re-entered a hook).
/// (Only the call of `body` is generic: hundreds of call sites each had a copy of the
/// counting too.)
#[inline]
pub fn throttled(key: &str, first: u64, body: impl FnOnce(u64)) {
    let Some((n, _inside)) = due(key, first) else { return };
    body(n);
}

/// `throttled`'s count: Some (with this thread marked inside PeerParty until the guard
/// drops, also on a panic, so a later call on this thread is logged again) when this hit
/// of `key` is logged, None when the thread is already inside PeerParty code.
#[inline(never)]
fn due(key: &str, first: u64) -> Option<(u64, ClearBusy)> {
    if !BUSY.try_with(|b| !b.replace(true)).unwrap_or(false) {
        return None;
    }
    let inside = ClearBusy;
    let n = throttle(&CALLS, key, first)?;
    Some((n, inside))
}

/// A call PeerParty doesn't answer itself (it reports unsupported, fails, answers with
/// an empty success, or the real service answers without its servers): logged once per
/// `what` as `gap: <layer> <what>`. The launcher sums these up when the game exits, so
/// a game's first run names what it needs that PeerParty lacks.
pub fn gap(layer: &str, what: &str) {
    // By a hash of the two, so a gap a game hits every frame builds no text once logged.
    static SEEN: LazyLock<Mutex<std::collections::HashSet<u64>>> = LazyLock::new(Mutex::default);
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (layer, what).hash(&mut h);
    if SEEN.lock().is_ok_and(|mut s| s.insert(h.finish())) {
        crate::log!("gap: {layer} {what}");
    }
}

/// The most distinct keys `throttle` counts at once.
const MAX_KEYS: usize = 4096;

/// Counts occurrences of `key` and says whether this one should be logged: the first
/// `first` times, then at every power of two, so hot calls show their rate without
/// flooding the log.
pub fn throttle(map: &Mutex<HashMap<String, u64>>, key: &str, first: u64) -> Option<u64> {
    let mut m = map.lock().ok()?;
    // Keys carry what varies (a host name, an id): a game that looks up thousands of
    // names mustn't grow this without end. Full, the counts start over.
    if m.len() >= MAX_KEYS && !m.contains_key(key) {
        m.clear();
    }
    let n = match m.get_mut(key) {
        Some(n) => {
            *n += 1;
            *n
        }
        None => {
            m.insert(key.to_owned(), 1);
            1
        }
    };
    (n <= first || n.is_power_of_two()).then_some(n)
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::line(format_args!($($t)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_payload_extracts_str_string_and_other() {
        let s: &str = "static boom";
        assert_eq!(panic_payload(&s), "static boom");
        let owned = String::from("owned boom");
        assert_eq!(panic_payload(&owned), "owned boom");
        let other = 42u32;
        assert_eq!(panic_payload(&other), "<non-string panic>");
    }

    #[test]
    fn format_panic_line_includes_thread_location_and_message() {
        assert_eq!(
            format_panic_line("peerparty-ipc", 1234, Some(("hook/src/ipc.rs", 42, 9)), "boom"),
            "panic on thread peerparty-ipc (tid 1234) at hook/src/ipc.rs:42:9: boom"
        );
        assert_eq!(
            format_panic_line("<unnamed>", 7, None, "<non-string panic>"),
            "panic on thread <unnamed> (tid 7) at <unknown>: <non-string panic>"
        );
    }

    #[test]
    fn panic_log_guards_reentrancy_and_file_write() {
        let mut calls = 0;
        assert!(log_panic_with(|| {
            calls += 1;
            // Re-entering while already logging a panic must be skipped.
            assert!(!log_panic_with(|| {
                calls += 100;
            }));
        }));
        assert_eq!(calls, 1);

        // A panic inside the logger must still clear IN_PANIC on unwind.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = log_panic_with(|| panic!("logger failed"));
        }));
        assert!(log_panic_with(|| {
            calls += 1;
        }));
        assert_eq!(calls, 2);

        // Holding `Log::file` on the current thread must skip logging to avoid self-deadlock.
        {
            let _ = WRITING.try_with(|w| w.set(true));
            let _writing = ClearWriting;
            assert!(!log_panic_with(|| {
                calls += 100;
            }));
        }
        assert_eq!(calls, 2);
        assert!(log_panic_with(|| {
            calls += 1;
        }));
        assert_eq!(calls, 3);
    }
}
