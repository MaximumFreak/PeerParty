use peerparty_base::sync::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(windows)]
use super::IgHid;
use super::hid;
use super::{HOME, Hid, QUICK_ACCESS, State};

#[derive(Default)]
struct ScanState {
    pending: bool,
    running: bool,
    stop: bool,
}

/// Single reusable background scan worker thread (`peerparty-pad-scan`) that parks on a
/// `Condvar` between scans instead of spawning a new OS thread every scan interval.
pub(super) struct ScanWorker {
    state: Arc<(Mutex<ScanState>, Condvar)>,
    pub(super) worker: Option<JoinHandle<()>>,
}

impl ScanWorker {
    pub(super) fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(ScanState::default()), Condvar::new())),
            worker: None,
        }
    }

    pub(super) fn is_idle(&self) -> bool {
        if self.worker.is_none() {
            return true;
        }
        let st = self.state.0.lock();
        !st.running && !st.pending
    }

    pub(super) fn trigger(
        &mut self,
        hid: &Arc<Mutex<Vec<Hid>>>,
        #[cfg(windows)] x_ig: &Arc<Mutex<Vec<IgHid>>>,
        scanned: &Arc<AtomicBool>,
        threads: &Arc<Threads>,
    ) {
        if self.worker.is_none() {
            {
                let mut st = self.state.0.lock();
                st.pending = true;
                st.stop = false;
            }
            let state = Arc::clone(&self.state);
            let hid = Arc::clone(hid);
            #[cfg(windows)]
            let x_ig = Arc::clone(x_ig);
            let scanned = Arc::clone(scanned);
            let threads = Arc::clone(threads);
            match std::thread::Builder::new()
                .name("peerparty-pad-scan".into())
                .spawn(move || {
                    loop {
                        {
                            let (lock, cv) = &*state;
                            let mut st = lock.lock();
                            while !st.pending && !st.stop {
                                st = cv.wait(st);
                            }
                            if st.stop {
                                break;
                            }
                            st.pending = false;
                            st.running = true;
                        }
                        #[cfg(windows)]
                        hid::scan_hid(&hid, &x_ig, &threads);
                        #[cfg(not(windows))]
                        hid::scan_hid(&hid, &threads);
                        scanned.store(true, Ordering::Release);
                        {
                            let (lock, _) = &*state;
                            let mut st = lock.lock();
                            st.running = false;
                        }
                    }
                }) {
                Ok(handle) => {
                    self.worker = Some(handle);
                }
                Err(_) => {
                    let mut st = self.state.0.lock();
                    st.pending = false;
                }
            }
            return;
        }
        let (lock, cv) = &*self.state;
        let mut st = lock.lock();
        st.pending = true;
        cv.notify_one();
    }

    pub(super) fn stop(&mut self, wait: Duration) {
        {
            let (lock, cv) = &*self.state;
            let mut st = lock.lock();
            st.stop = true;
            cv.notify_one();
        }
        if let Some(t) = self.worker.take() {
            let until = Instant::now() + wait;
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

static PAD_INPUT_SEQ: AtomicU64 = AtomicU64::new(0);
static PAD_HOME_SEQ: AtomicU64 = AtomicU64::new(0);
static INPUT_WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
#[cfg(test)]
pub(crate) static TEST_WAKE_LOCK: Mutex<()> = Mutex::new(());

/// Registers a callback invoked immediately whenever an event-driven HID/evdev gamepad
/// reader publishes a meaningfully changed `State` (e.g. waking `desktop::wait`).
pub fn set_input_wake(wake: Option<Arc<dyn Fn() + Send + Sync>>) {
    *INPUT_WAKE.lock() = wake;
}

/// Monotonic counter incremented whenever any event-driven HID/evdev gamepad state changes.
pub fn input_seq() -> u64 {
    PAD_INPUT_SEQ.load(Ordering::Acquire)
}

/// Monotonic counter incremented whenever any event-driven HID/evdev gamepad transitions
/// `HOME` or `QUICK_ACCESS` (forces a full host tick so overlay/shell opens immediately).
pub fn home_seq() -> u64 {
    PAD_HOME_SEQ.load(Ordering::Acquire)
}

/// Quantizes `State` to wire precision (`buttons` exact, `u8` triggers, 12-bit sticks
/// truncated toward zero) so sub-0.05% analog ADC jitter around center on continuous
/// 250-1000 Hz Windows HID reports does not spuriously wake the session host loop.
fn quantized_state(s: State) -> (u32, u8, u8, i16, i16, i16, i16) {
    let trig = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let axis = |v: f32| ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16) / 16;
    (
        s.buttons,
        trig(s.lt),
        trig(s.rt),
        axis(s.lx),
        axis(s.ly),
        axis(s.rx),
        axis(s.ry),
    )
}

/// Writes `next` into `state` and, when the quantized state actually changed, bumps
/// `PAD_INPUT_SEQ` (plus `PAD_HOME_SEQ` on `HOME`/`QUICK_ACCESS` transitions) and invokes
/// the registered host wake callback so the session loop publishes `MultiPadsBlock`
/// without waiting for a periodic 60 Hz tick.
pub(crate) fn publish_hid_state(state: &Mutex<State>, next: State) -> bool {
    let mut guard = state.lock();
    let prev = *guard;
    if quantized_state(prev) == quantized_state(next) {
        return false;
    }
    *guard = next;
    drop(guard);
    PAD_INPUT_SEQ.fetch_add(1, Ordering::AcqRel);
    if (prev.buttons ^ next.buttons) & (HOME | QUICK_ACCESS) != 0 {
        PAD_HOME_SEQ.fetch_add(1, Ordering::AcqRel);
    }
    let cb = INPUT_WAKE.lock().clone();
    if let Some(wake) = cb {
        wake();
    }
    true
}

/// The threads reading controllers: a flag that asks them to end, and their handles,
/// joined by `stop_all` (which `Pads` calls when it's dropped).
pub(crate) struct Threads {
    pub(super) stop: AtomicBool,
    pub(super) handles: Mutex<Vec<JoinHandle<()>>>,
}

impl Threads {
    pub(crate) fn new() -> Arc<Threads> {
        Arc::new(Threads {
            stop: AtomicBool::new(false),
            handles: Mutex::new(Vec::new()),
        })
    }

    /// Whether the threads have been asked to end.
    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Runs `f` on a thread of its own, kept to be joined; false (nothing started) once
    /// stopping, or when the thread can't start.
    pub(crate) fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) -> bool {
        let mut handles = self.handles.lock();
        if self.stopping() {
            return false;
        }
        let Ok(t) = std::thread::Builder::new().name(name.into()).spawn(f) else {
            return false;
        };
        // The ones that ended (their device went) are joined as new ones start.
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *handles)
            .into_iter()
            .partition(|t| t.is_finished());
        *handles = running;
        handles.push(t);
        drop(handles);
        for t in done {
            let _ = t.join();
        }
        true
    }

    /// Asks every thread to end, wakes the ones blocked reading a quiet device, and
    /// waits for them (at most `wait`). Whether all of them ended.
    pub(crate) fn stop_all(&self, wait: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        let until = Instant::now() + wait;
        let mut handles = std::mem::take(&mut *self.handles.lock());
        loop {
            let (done, running): (Vec<_>, Vec<_>) =
                handles.into_iter().partition(|t| t.is_finished());
            for t in done {
                let _ = t.join();
            }
            handles = running;
            if handles.is_empty() {
                return true;
            }
            if Instant::now() >= until {
                // Left to end by themselves at their next read.
                return false;
            }
            for t in &handles {
                wake(t);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Ends a reader's blocked `ReadFile` (it then sees `stop`). One between reads isn't
/// blocked: it sees `stop` itself, and this is tried again until it has ended.
#[cfg(windows)]
fn wake(t: &JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: `t` is an unjoined `JoinHandle` whose underlying Win32 thread handle is valid.
    unsafe { windows_sys::Win32::System::IO::CancelSynchronousIo(t.as_raw_handle() as _) };
}

/// Linux's readers wait in `poll` with a timeout, and see `stop` by themselves.
#[cfg(not(windows))]
fn wake(_t: &JoinHandle<()>) {}
