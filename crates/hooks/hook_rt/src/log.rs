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

struct RawEntry {
    ms: u128,
    tid: u32,
    body: String,
}

struct Log {
    file: Mutex<File>,
    start: Instant,
    /// Bytes written so far (see MAX_BYTES).
    written: AtomicU64,
    /// Bounded channel to the background log writer once `enable_async()` has started it.
    tx: OnceLock<SyncSender<RawEntry>>,
    /// Lines dropped when `tx` was full so game threads never block on disk I/O.
    dropped: AtomicU64,
}

/// Bounded queue depth for the background log writer: absorbs bursts without blocking
/// game threads or growing unbounded if disk I/O stalls.
const ASYNC_QUEUE_CAP: usize = 2048;

/// A run's log stops here. Lines are thinned out where they repeat, so a real run stays
/// far below this; it is for whatever isn't (another player's copy sending something
/// that is logged every time, say), which must not fill the disk.
const MAX_BYTES: u64 = 256 << 20;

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
    STATE
        .log
        .set(Log {
            file: Mutex::new(file),
            start: Instant::now(),
            written: AtomicU64::new(0),
            tx: OnceLock::new(),
            dropped: AtomicU64::new(0),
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
    let _ = std::thread::Builder::new()
        .name("peerparty-log".into())
        .spawn(move || run_writer(&log.file, rx, &log.written, &log.dropped));
}

fn format_entry(entry: &RawEntry) -> String {
    let body = peerparty_core::redact::log_line(&entry.body);
    format!(
        "[{:>4}.{:03} t{:<5}] {body}\r\n",
        entry.ms / 1000,
        entry.ms % 1000,
        entry.tid,
    )
}

fn append_capped(buf: &mut Vec<u8>, written: &AtomicU64, mut text: String) {
    let before = written.fetch_add(text.len() as u64, Ordering::Relaxed);
    if before >= MAX_BYTES {
        return;
    }
    if before + text.len() as u64 >= MAX_BYTES {
        text.push_str(&format!(
            "[log] this log reached {} MiB: nothing more is written to it this run\r\n",
            MAX_BYTES >> 20
        ));
    }
    buf.extend_from_slice(text.as_bytes());
}

fn write_batch<W: Write>(out: &Mutex<W>, buf: &[u8]) {
    if buf.is_empty() {
        return;
    }
    let mut f = out.lock();
    let _ = WRITING.try_with(|w| w.set(true));
    let _writing = ClearWriting;
    let _ = f.write_all(buf);
    let _ = f.flush();
}

fn run_writer<W: Write>(
    out: &Mutex<W>,
    rx: mpsc::Receiver<RawEntry>,
    written: &AtomicU64,
    dropped: &AtomicU64,
) {
    let mut batch = Vec::with_capacity(8192);
    while let Ok(first) = rx.recv() {
        batch.clear();
        if written.load(Ordering::Relaxed) < MAX_BYTES {
            append_capped(&mut batch, written, format_entry(&first));
        }
        // Drain a bounded batch before flushing so bursts coalesce into one write
        // without starving drop reporting or disk flushes under sustained spam.
        for _ in 1..ASYNC_QUEUE_CAP {
            let Ok(next) = rx.try_recv() else { break };
            if written.load(Ordering::Relaxed) < MAX_BYTES {
                append_capped(&mut batch, written, format_entry(&next));
            }
        }
        let lost = dropped.swap(0, Ordering::AcqRel);
        if lost > 0 && written.load(Ordering::Relaxed) < MAX_BYTES {
            append_capped(
                &mut batch,
                written,
                format!("[log] dropped {lost} lines while the log writer was busy\r\n"),
            );
        }
        write_batch(out, &batch);
    }
}

fn line_sync(log: &Log, entry: RawEntry) {
    let mut batch = Vec::new();
    append_capped(&mut batch, &log.written, format_entry(&entry));
    // A startup or panic log is only useful if a crash still leaves it on disk.
    write_batch(&log.file, &batch);
}

/// Writes a formatted line to the hook log, queuing asynchronously once [`enable_async`] runs.
#[inline(never)]
pub fn line(args: fmt::Arguments) {
    let Some(log) = STATE.log.get() else { return };
    if log.written.load(Ordering::Relaxed) >= MAX_BYTES {
        return;
    }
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

        let out = Mutex::new(Vec::new());
        run_writer(&out, rx, &written, &dropped);
        let text = String::from_utf8(out.into_inner()).unwrap();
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
    fn gap_static_fires_once() {
        static SEEN_TEST: AtomicBool = AtomicBool::new(false);
        assert!(!SEEN_TEST.load(Ordering::Relaxed));
        gap_static(&SEEN_TEST, "test-layer", "test-gap");
        assert!(SEEN_TEST.load(Ordering::Relaxed));
        gap_static(&SEEN_TEST, "test-layer", "test-gap");
        assert!(SEEN_TEST.load(Ordering::Relaxed));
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
