//! One log file per game run: `<exe>-<yyyymmdd-hhmmss>-<pid>.log` in PEERPARTY_LOG_DIR
//! (set by the launcher), else a `logs` folder next to the DLL.

use peerparty_core::sync::Mutex;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{LazyLock, Once, OnceLock};
use std::time::Instant;

#[cfg(windows)]
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};

fn current_tid() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: `GetCurrentThreadId` has no preconditions and cannot fail.
        unsafe { GetCurrentThreadId() }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

fn json_mode() -> bool {
    static JSON: OnceLock<bool> = OnceLock::new();
    *JSON.get_or_init(|| {
        peerparty_protocol::env::env_bool(peerparty_protocol::env::LOG_JSON).unwrap_or(false)
    })
}

fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

fn infer_level(body: &str) -> &'static str {
    if body.starts_with("panic ") {
        "error"
    } else if body.starts_with("gap: ") {
        "warn"
    } else {
        "info"
    }
}

struct RawEntry {
    ms: u128,
    tid: u32,
    body: String,
}

trait LogSink {
    fn write_bytes(&mut self, bytes: &[u8]);
    fn flush_sink(&mut self);
    fn rotate(&mut self) -> bool;
    fn prev_label(&self) -> String;
}

struct FileSink {
    file: Option<File>,
    path: PathBuf,
    prev_path: PathBuf,
}

impl FileSink {
    fn new(file: File, path: PathBuf) -> Self {
        let prev_path = path.with_extension("prev.log");
        Self {
            file: Some(file),
            path,
            prev_path,
        }
    }
}

impl LogSink for FileSink {
    fn write_bytes(&mut self, bytes: &[u8]) {
        if let Some(f) = self.file.as_mut() {
            let _ = f.write_all(bytes);
        }
    }

    fn flush_sink(&mut self) {
        if let Some(f) = self.file.as_mut() {
            let _ = f.flush();
        }
    }

    fn rotate(&mut self) -> bool {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        // Let `std::fs::rename` replace `prev_path` atomically so a failed rename
        // (e.g. Windows sharing violation) does not destroy the previous segment.
        let renamed = std::fs::rename(&self.path, &self.prev_path).is_ok();
        if !renamed {
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path);
        }
        self.file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .ok();
        renamed
    }

    fn prev_label(&self) -> String {
        self.prev_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "prev.log".into())
    }
}

struct Log {
    file: Mutex<FileSink>,
    start: Instant,
    /// Bytes written to the active segment (rotates at `MAX_SEGMENT_BYTES`).
    written: AtomicU64,
    /// Bounded channel to the background log writer once `enable_async()` has started it.
    tx: OnceLock<SyncSender<RawEntry>>,
    /// Lines dropped when `tx` was full so game threads never block on disk I/O.
    dropped: AtomicU64,
    /// True when `PEERPARTY_LOG_JSON=1` emits structured JSONL lines.
    json: bool,
}

/// Bounded queue depth for the background log writer: absorbs bursts without blocking
/// game threads or growing unbounded if disk I/O stalls.
const ASYNC_QUEUE_CAP: usize = 2048;

/// Total disk budget across the active log and its rotated `.prev.log` segment.
/// Rotating at half this cap preserves the most recent tail lines (including final
/// crash lines) in runaway-log scenarios without filling the disk.
const MAX_BYTES: u64 = 256 << 20;
const MAX_SEGMENT_BYTES: u64 = MAX_BYTES / 2;

/// Number of mutex shards for dynamic throttle/gap tables so unrelated hooked threads
/// don't contend on a single lock. Must be a power of two.
const SHARDS: usize = 16;

/// Consolidated process-global logging state: file sink, panic-hook guard, and sharded
/// throttle / gap deduplication tables.
///
/// Lock discipline:
/// - `calls` and `seen` shards are independent leaf mutexes; never hold more than one
///   shard at a time, and never hold a shard while calling `line()` (which locks `Log::file`).
struct LogState {
    log: OnceLock<Log>,
    panic_hook: Once,
    calls: LazyLock<[Mutex<HashMap<u64, u64>>; SHARDS]>,
    seen_gaps: LazyLock<[Mutex<HashSet<u64>>; SHARDS]>,
}

impl LogState {
    const fn new() -> Self {
        Self {
            log: OnceLock::new(),
            panic_hook: Once::new(),
            calls: LazyLock::new(|| std::array::from_fn(|_| Mutex::new(HashMap::new()))),
            seen_gaps: LazyLock::new(|| std::array::from_fn(|_| Mutex::new(HashSet::new()))),
        }
    }

    #[cfg(test)]
    fn reset_throttle_for_test(&self) {
        for shard in self.calls.iter() {
            shard.lock().clear();
        }
        for shard in self.seen_gaps.iter() {
            shard.lock().clear();
        }
    }
}

static STATE: LogState = LogState::new();

/// Clears sharded throttle and gap deduplication tables for isolated unit tests.
#[cfg(test)]
pub fn reset_throttle_for_test() {
    STATE.reset_throttle_for_test();
}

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

/// Opens the per-run hook log file in `PEERPARTY_LOG_DIR`, or `<dll_dir>/logs` when unset.
pub fn open(dll_dir: PathBuf, exe_name: &str) -> Option<PathBuf> {
    let dir = crate::config::HookConfig::global()
        .log
        .log_dir
        .clone()
        .unwrap_or_else(|| dll_dir.join("logs"));
    open_in(dir, exe_name)
}

pub(crate) fn open_in(dir: PathBuf, exe_name: &str) -> Option<PathBuf> {
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(windows)]
    let name = {
        // SAFETY: `SYSTEMTIME` is plain-old-data and `GetLocalTime` initializes `t`.
        let t = unsafe {
            let mut t = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        // SAFETY: `GetCurrentProcessId` has no preconditions and cannot fail.
        let pid = unsafe { GetCurrentProcessId() };
        format!(
            "{exe_name}-{:04}{:02}{:02}-{:02}{:02}{:02}-{pid}.log",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond,
        )
    };
    #[cfg(not(windows))]
    let name = {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let pid = std::process::id();
        format!("{exe_name}-{secs}-{pid}.log")
    };
    let path = dir.join(name);
    // Appending: the session writes its own lines into this log while the game runs
    // (the launcher's `launch::note`), and writes at a position of the hook's own would
    // land over them.
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    let json = json_mode();
    STATE
        .log
        .set(Log {
            file: Mutex::new(FileSink::new(file, path.clone())),
            start: Instant::now(),
            written: AtomicU64::new(0),
            tx: OnceLock::new(),
            dropped: AtomicU64::new(0),
            json,
        })
        .ok()?;
    Some(path)
}

/// Starts the background log writer thread so game threads do not run redaction or
/// synchronous `WriteFile` syscalls. Must be called outside `DllMain` (never under
/// the Windows loader lock).
pub fn enable_async() {
    let Some(log) = STATE.log.get() else { return };
    if log.tx.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::sync_channel::<RawEntry>(ASYNC_QUEUE_CAP);
    if log.tx.set(tx).is_err() {
        return;
    }
    let json = log.json;
    let _ = std::thread::Builder::new()
        .name("peerparty-log".into())
        .spawn(move || {
            run_writer(
                &log.file,
                rx,
                &log.written,
                &log.dropped,
                MAX_SEGMENT_BYTES,
                json,
            );
        });
}

fn format_entry_with_mode(entry: &RawEntry, json: bool) -> String {
    let body = peerparty_core::redact::log_line(&entry.body);
    if json {
        use std::fmt::Write as _;
        let level = infer_level(&body);
        let mut out = String::with_capacity(body.len() + 80);
        let _ = write!(
            out,
            "{{\"ts_ms\":{},\"tid\":{},\"level\":\"{level}\",\"msg\":\"",
            entry.ms, entry.tid,
        );
        push_json_escaped(&mut out, &body);
        out.push_str("\"}\n");
        out
    } else {
        format!(
            "[{:>4}.{:03} t{:<5}] {body}\r\n",
            entry.ms / 1000,
            entry.ms % 1000,
            entry.tid,
        )
    }
}

fn format_meta_with_mode(ms: u128, level: &str, msg: &str, json: bool) -> String {
    if json {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(msg.len() + 72);
        let _ = write!(
            out,
            "{{\"ts_ms\":{ms},\"tid\":0,\"level\":\"{level}\",\"msg\":\""
        );
        push_json_escaped(&mut out, msg);
        out.push_str("\"}\n");
        out
    } else {
        format!("{msg}\r\n")
    }
}

fn format_rotation_marker(
    ms: u128,
    prev_label: &str,
    max_segment_bytes: u64,
    renamed: bool,
    json: bool,
) -> String {
    let msg = if renamed {
        format!(
            "[log] rotated log segment at {max_segment_bytes} bytes (previous segment saved to {prev_label})"
        )
    } else {
        format!(
            "[log] rotated log segment at {max_segment_bytes} bytes (truncated active log; rename to {prev_label} failed)"
        )
    };
    format_meta_with_mode(ms, "info", &msg, json)
}

fn write_batch_rotating<S: LogSink>(
    out: &Mutex<S>,
    buf: &[u8],
    written: &AtomicU64,
    max_segment_bytes: u64,
    ms: u128,
    json: bool,
) {
    if buf.is_empty() {
        return;
    }
    let mut sink = out.lock();
    let _ = WRITING.try_with(|w| w.set(true));
    let _writing = ClearWriting;
    let cur = written.load(Ordering::Relaxed);
    if cur > 0 && cur.saturating_add(buf.len() as u64) > max_segment_bytes {
        let renamed = sink.rotate();
        let prev = sink.prev_label();
        let marker = format_rotation_marker(ms, &prev, max_segment_bytes, renamed, json);
        sink.write_bytes(marker.as_bytes());
        written.store(marker.len() as u64, Ordering::Relaxed);
    }
    sink.write_bytes(buf);
    sink.flush_sink();
    written.fetch_add(buf.len() as u64, Ordering::Relaxed);
}

fn run_writer<S: LogSink>(
    out: &Mutex<S>,
    rx: mpsc::Receiver<RawEntry>,
    written: &AtomicU64,
    dropped: &AtomicU64,
    max_segment_bytes: u64,
    json: bool,
) {
    let mut batch = Vec::with_capacity(8192);
    while let Ok(first) = rx.recv() {
        batch.clear();
        let mut last_ms = first.ms;
        batch.extend_from_slice(format_entry_with_mode(&first, json).as_bytes());
        // Drain a bounded batch before flushing so bursts coalesce into one write
        // without starving drop reporting or disk flushes under sustained spam.
        for _ in 1..ASYNC_QUEUE_CAP {
            let Ok(next) = rx.try_recv() else { break };
            last_ms = next.ms;
            batch.extend_from_slice(format_entry_with_mode(&next, json).as_bytes());
        }
        let lost = dropped.swap(0, Ordering::AcqRel);
        if lost > 0 {
            let msg = format!("[log] dropped {lost} lines while the log writer was busy");
            batch.extend_from_slice(format_meta_with_mode(last_ms, "warn", &msg, json).as_bytes());
        }
        write_batch_rotating(out, &batch, written, max_segment_bytes, last_ms, json);
    }
}

fn line_sync(log: &Log, entry: RawEntry) {
    let ms = entry.ms;
    let formatted = format_entry_with_mode(&entry, log.json);
    // A startup or panic log is only useful if a crash still leaves it on disk.
    write_batch_rotating(
        &log.file,
        formatted.as_bytes(),
        &log.written,
        MAX_SEGMENT_BYTES,
        ms,
        log.json,
    );
}

/// Writes a formatted line to the hook log, queuing asynchronously once [`enable_async`] runs.
#[inline(never)]
pub fn line(args: fmt::Arguments) {
    let Some(log) = STATE.log.get() else { return };
    let tid = current_tid();
    let entry = RawEntry {
        ms: log.start.elapsed().as_millis(),
        tid,
        body: format!("{args}"),
    };
    if let Some(tx) = log.tx.get() {
        match tx.try_send(entry) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                log.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(entry)) => {
                line_sync(log, entry);
            }
        }
        return;
    }
    line_sync(log, entry);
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
    STATE.panic_hook.call_once(|| {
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
        Some((file, line, col)) => {
            format!("panic on thread {tname} (tid {tid}) at {file}:{line}:{col}: {msg}")
        }
        None => format!("panic on thread {tname} (tid {tid}) at <unknown>: {msg}"),
    }
}

fn format_panic(info: &std::panic::PanicHookInfo<'_>) -> String {
    let thread = std::thread::current();
    let tname = thread.name().unwrap_or("<unnamed>");
    let tid = current_tid();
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
        let Some(log) = STATE.log.get() else { return };
        // Always write panics synchronously so they reach disk even if the process aborts immediately.
        let tid = current_tid();
        line_sync(
            log,
            RawEntry {
                ms: log.start.elapsed().as_millis(),
                tid,
                body: format_panic(info),
            },
        );
    });
}

struct ClearBusy;
impl Drop for ClearBusy {
    fn drop(&mut self) {
        let _ = BUSY.try_with(|b| b.set(false));
    }
}

#[inline]
fn hash_key<K: Hash>(key: &K) -> u64 {
    let mut h = peerparty_core::hash::Fnv1a64::new();
    key.hash(&mut h);
    h.finish()
}

/// Logs `body` for the first `first` hits of `key`, then at powers of two.
/// Skipped when this thread is already inside PeerParty (a log write re-entered a hook).
/// Prefer `crate::log_throttled!` for static keys (lock-free atomic counter) and
/// `throttled_key` for dynamic keys (no `format!()` allocation before checking).
#[inline]
pub fn throttled(key: &str, first: u64, body: impl FnOnce(u64)) {
    let Some((n, _inside)) = due_hash(peerparty_core::hash::fnv1a64(key.as_bytes()), first) else {
        return;
    };
    body(n);
}

/// Like [`throttled`], but hashes any `Hash` key directly without formatting a temporary
/// `String` on every call.
#[inline]
pub fn throttled_key<K: Hash>(key: K, first: u64, body: impl FnOnce(u64)) {
    let Some((n, _inside)) = due_hash(hash_key(&key), first) else {
        return;
    };
    body(n);
}

/// Lock-free fast path used by `crate::log_throttled!`: increments a per-callsite
/// `AtomicU64` and only touches TLS or runs `body` when the hit is actually due.
#[inline]
pub fn throttled_static(counter: &'static AtomicU64, first: u64, body: impl FnOnce(u64)) {
    let n = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if n <= first || n.is_power_of_two() {
        let Some(_inside) = enter_busy() else { return };
        body(n);
    }
}

#[inline(never)]
fn enter_busy() -> Option<ClearBusy> {
    if !BUSY.try_with(|b| !b.replace(true)).unwrap_or(false) {
        return None;
    }
    Some(ClearBusy)
}

/// `throttled`'s count: Some (with this thread marked inside PeerParty until the guard
/// drops, also on a panic, so a later call on this thread is logged again) when this hit
/// of `hash` is logged, None when the thread is already inside PeerParty code.
#[inline(never)]
fn due_hash(hash: u64, first: u64) -> Option<(u64, ClearBusy)> {
    let inside = enter_busy()?;
    let shard = &STATE.calls[(hash as usize) & (SHARDS - 1)];
    let n = throttle_hash(shard, hash, first, MAX_SHARD_KEYS)?;
    Some((n, inside))
}

/// Lock-free fast path used by `crate::log_gap!`: one relaxed atomic load after the first hit.
#[inline]
pub fn gap_static(seen: &'static AtomicBool, layer: &str, what: &str) {
    if !seen.load(Ordering::Relaxed) && !seen.swap(true, Ordering::Relaxed) {
        crate::log!("gap: {layer} {what}");
    }
}

/// A call PeerParty doesn't answer itself (it reports unsupported, fails, answers with
/// an empty success, or the real service answers without its servers): logged once per
/// `what` as `gap: <layer> <what>`. The launcher sums these up when the game exits, so
/// a game's first run names what it needs that PeerParty lacks.
pub fn gap(layer: &str, what: &str) {
    // By a sharded FNV-1a hash of the two, so a gap a game hits every frame builds no
    // text once logged and doesn't contend across unrelated subsystems.
    let hash = hash_key(&(layer, what));
    let shard = &STATE.seen_gaps[(hash as usize) & (SHARDS - 1)];
    if record_gap_hash(shard, hash, MAX_SHARD_KEYS) {
        crate::log!("gap: {layer} {what}");
    }
}

fn record_gap_hash(set: &Mutex<HashSet<u64>>, hash: u64, max_keys: usize) -> bool {
    let mut s = set.lock();
    s.len() < max_keys && s.insert(hash)
}

/// The most distinct keys `throttle` counts at once (split evenly across `SHARDS`).
const MAX_KEYS: usize = 4096;
const MAX_SHARD_KEYS: usize = MAX_KEYS / SHARDS;

/// Counts occurrences of `key` and says whether this one should be logged: the first
/// `first` times, then at every power of two, so hot calls show their rate without
/// flooding the log.
#[cfg(test)]
pub fn throttle(map: &Mutex<HashMap<u64, u64>>, key: &str, first: u64) -> Option<u64> {
    throttle_hash(
        map,
        peerparty_core::hash::fnv1a64(key.as_bytes()),
        first,
        MAX_KEYS,
    )
}

fn throttle_hash(
    map: &Mutex<HashMap<u64, u64>>,
    hash: u64,
    first: u64,
    max_keys: usize,
) -> Option<u64> {
    let mut m = map.lock();
    // Keys carry what varies (a host name, an id): a game that looks up thousands of
    // names mustn't grow this without end. Evict one-shot keys first so active hot
    // throttles aren't reset into a fresh burst of log writes; if the table is still
    // near capacity (all slots hot), clear it so new keys are never permanently starved
    // or stuck scanning on every call.
    if m.len() >= max_keys && !m.contains_key(&hash) {
        m.retain(|_, count| *count > 1);
        if m.len() >= max_keys * 3 / 4 {
            m.clear();
        }
    }
    let n = m.entry(hash).and_modify(|c| *c += 1).or_insert(1);
    let count = *n;
    (count <= first || count.is_power_of_two()).then_some(count)
}

/// Formats and writes a single line to the PeerParty hook log.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::line(format_args!($($t)*)) };
}

/// Lock-free throttled logging for static call sites: logs the first `$first` hits and
/// then powers of two without touching any global mutex or hashing a key string.
#[macro_export]
macro_rules! log_throttled {
    ($first:expr, $body:expr) => {{
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        $crate::log::throttled_static(&COUNT, $first, $body);
    }};
}

/// Lock-free one-shot gap logging for static `(layer, what)` pairs.
#[macro_export]
macro_rules! log_gap {
    ($layer:expr, $what:expr) => {{
        static SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        $crate::log::gap_static(&SEEN, $layer, $what);
    }};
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
            format_panic_line(
                "peerparty-ipc",
                1234,
                Some(("hook/src/ipc.rs", 42, 9)),
                "boom"
            ),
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

    struct VecSink {
        bytes: Vec<u8>,
        rotations: usize,
    }

    impl LogSink for VecSink {
        fn write_bytes(&mut self, bytes: &[u8]) {
            self.bytes.extend_from_slice(bytes);
        }

        fn flush_sink(&mut self) {}

        fn rotate(&mut self) -> bool {
            self.rotations += 1;
            self.bytes.clear();
            true
        }

        fn prev_label(&self) -> String {
            "test.prev.log".into()
        }
    }

    #[test]
    fn async_writer_formats_drains_and_reports_dropped_lines() {
        let (tx, rx) = mpsc::sync_channel(8);
        let written = AtomicU64::new(0);
        let dropped = AtomicU64::new(5);
        tx.send(RawEntry {
            ms: 1234,
            tid: 42,
            body: "first line".into(),
        })
        .unwrap();
        tx.send(RawEntry {
            ms: 2005,
            tid: 42,
            body: "second line".into(),
        })
        .unwrap();
        drop(tx);

        let out = Mutex::new(VecSink {
            bytes: Vec::new(),
            rotations: 0,
        });
        run_writer(&out, rx, &written, &dropped, MAX_SEGMENT_BYTES, false);
        let sink = out.into_inner();
        let text = String::from_utf8(sink.bytes).unwrap();
        assert_eq!(sink.rotations, 0);
        assert!(text.contains("[   1.234 t42   ] first line\r\n"), "{text}");
        assert!(text.contains("[   2.005 t42   ] second line\r\n"), "{text}");
        assert!(
            text.contains("[log] dropped 5 lines while the log writer was busy\r\n"),
            "{text}"
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        assert_eq!(written.load(Ordering::Relaxed), text.len() as u64);
    }

    #[test]
    fn file_sink_rotates_and_preserves_tail_lines() {
        let dir = std::env::temp_dir().join(format!("peerparty-hook-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("game-123.log");
        let prev = path.with_extension("prev.log");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let sink = Mutex::new(FileSink::new(file, path.clone()));
        let written = AtomicU64::new(0);
        let cap = 120;

        for (ms, msg) in [
            (100, "segment-1 first line padding text"),
            (200, "segment-1 second line padding text"),
            (300, "segment-2 third line padding text"),
            (400, "final-crash-tail-line"),
        ] {
            let entry = format_entry_with_mode(
                &RawEntry {
                    ms,
                    tid: 7,
                    body: msg.into(),
                },
                false,
            );
            write_batch_rotating(&sink, entry.as_bytes(), &written, cap, ms, false);
        }

        assert!(prev.is_file());
        let active_text = std::fs::read_to_string(&path).unwrap();
        assert!(
            active_text.contains("[log] rotated log segment"),
            "{active_text}"
        );
        assert!(
            active_text.contains("final-crash-tail-line"),
            "{active_text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_format_escapes_and_redacts_ips() {
        let peer =
            peerparty_core::redact::RedactedIp::from(std::net::Ipv4Addr::new(203, 0, 113, 42));
        let entry = RawEntry {
            ms: 1500,
            tid: 99,
            body: format!("gap: peer \"{peer}\" C:\\Users\\Alice\\game.exe\nnext\\tab\t\u{01}"),
        };
        let line = format_entry_with_mode(&entry, true);
        assert!(
            line.starts_with(r#"{"ts_ms":1500,"tid":99,"level":"warn","msg":""#),
            "{line}"
        );
        assert!(line.ends_with("\"}\n"), "{line}");
        assert!(!line.contains("203.0.113.42"), "{line}");
        assert!(!line.contains("Alice"), "{line}");
        assert!(line.contains("\\\"peer-"), "{line}");
        assert!(line.contains("\\nnext\\\\tab\\t\\u0001"), "{line}");

        let err = format_entry_with_mode(
            &RawEntry {
                ms: 2000,
                tid: 1,
                body: "panic on thread main: boom".into(),
            },
            true,
        );
        assert!(err.contains(r#""level":"error""#), "{err}");
    }

    #[test]
    fn throttle_evicts_one_shots_without_resetting_hot_keys() {
        let map: Mutex<HashMap<u64, u64>> = Mutex::new(HashMap::new());
        // Make one hot key with count = 3 (next power of two is 4).
        assert_eq!(throttle(&map, "hot-key", 2), Some(1));
        assert_eq!(throttle(&map, "hot-key", 2), Some(2));
        assert_eq!(throttle(&map, "hot-key", 2), None);
        // Fill remaining slots with one-shot keys.
        for i in 1..MAX_KEYS {
            let k = format!("oneshot-{i}");
            assert_eq!(throttle(&map, &k, 1), Some(1));
        }
        assert_eq!(map.lock().len(), MAX_KEYS);
        // A new key evicts one-shots, leaving hot-key intact at count 3 -> next hit is 4.
        assert_eq!(throttle(&map, "after-cap", 1), Some(1));
        assert_eq!(throttle(&map, "hot-key", 2), Some(4));
    }

    #[test]
    fn throttle_clears_when_all_slots_are_hot_without_starving_new_keys() {
        let map: Mutex<HashMap<u64, u64>> = Mutex::new(HashMap::new());
        for i in 0..MAX_KEYS {
            let k = format!("hot-{i}");
            assert_eq!(throttle(&map, &k, 1), Some(1));
            assert_eq!(throttle(&map, &k, 1), Some(2));
        }
        assert_eq!(map.lock().len(), MAX_KEYS);
        // All slots are hot: table clears so new keys are still logged instead of starving.
        assert_eq!(throttle(&map, "overflow-key", 1), Some(1));
        assert_eq!(map.lock().len(), 1);
    }

    #[test]
    fn throttled_static_logs_first_n_and_powers_of_two_and_respects_busy() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut seen = Vec::new();
        for _ in 0..9 {
            throttled_static(&COUNTER, 3, |n| seen.push(n));
        }
        assert_eq!(seen, vec![1, 2, 3, 4, 8]);

        // Re-entrant call while BUSY is set must be skipped.
        static REENTRANT: AtomicU64 = AtomicU64::new(0);
        let mut inner = 0;
        throttled_static(&REENTRANT, 4, |_| {
            throttled_static(&REENTRANT, 4, |_| inner += 1);
        });
        assert_eq!(inner, 0);
    }

    #[test]
    fn throttled_key_hashes_tuples_without_formatting() {
        let mut seen = Vec::new();
        for _ in 0..5 {
            throttled_key(("test-throttled-key", 42u32, "alpha"), 2, |n| seen.push(n));
        }
        assert_eq!(seen, vec![1, 2, 4]);
    }

    #[test]
    fn gap_hash_deduplicates_and_caps_at_limit() {
        let seen: Mutex<HashSet<u64>> = Mutex::new(HashSet::new());
        assert!(record_gap_hash(&seen, 1, 2));
        assert!(!record_gap_hash(&seen, 1, 2));
        assert!(record_gap_hash(&seen, 2, 2));
        assert!(!record_gap_hash(&seen, 3, 2));
        assert_eq!(seen.lock().len(), 2);
    }

    #[test]
    fn reset_throttle_for_test_clears_sharded_tables() {
        let local = LogState::new();
        let hash = hash_key(&("reset-isolation-key", 99u32));
        let call_shard = &local.calls[(hash as usize) & (SHARDS - 1)];
        let gap_shard = &local.seen_gaps[(hash as usize) & (SHARDS - 1)];
        assert_eq!(throttle_hash(call_shard, hash, 1, MAX_SHARD_KEYS), Some(1));
        assert_eq!(throttle_hash(call_shard, hash, 1, MAX_SHARD_KEYS), Some(2));
        assert!(record_gap_hash(gap_shard, hash, MAX_SHARD_KEYS));
        assert!(!record_gap_hash(gap_shard, hash, MAX_SHARD_KEYS));

        local.reset_throttle_for_test();

        assert_eq!(throttle_hash(call_shard, hash, 1, MAX_SHARD_KEYS), Some(1));
        assert!(record_gap_hash(gap_shard, hash, MAX_SHARD_KEYS));
    }
}
