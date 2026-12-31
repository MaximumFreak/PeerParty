//! Controllers for the window, read on a thread of their own so the window can sleep:
//! the thread reads them only while the window is in front (`set_front`), about 60
//! times a second, and wakes the window only when a button changes (or a direction is
//! held, for its repeat). With the window behind a game it only checks a flag.

use peerparty_base::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar};
use std::time::Duration;

use peerparty_input::pad::{self, DeviceInfo, Haptic, Style};

/// Tracks kernel suspend/resume cycles on Linux/Steam Deck so Bluetooth controllers are
/// rescanned immediately on wake and again 1.5s later once they finish reconnecting.
#[cfg(target_os = "linux")]
struct WakeRescan {
    last_suspend_secs: u64,
    post_wake_rescan: Option<std::time::Instant>,
}

#[cfg(target_os = "linux")]
impl WakeRescan {
    fn new() -> Self {
        Self {
            last_suspend_secs: peerparty_input::linux_pads::suspend_secs(),
            post_wake_rescan: None,
        }
    }

    fn poll_wake(&mut self) -> bool {
        let cur = peerparty_input::linux_pads::suspend_secs();
        let woke = cur > self.last_suspend_secs;
        self.last_suspend_secs = cur;
        woke
    }

    fn schedule_follow_up(&mut self, woke: bool) {
        if woke {
            // Bluetooth controllers often reconnect 1–2s after Steam Deck wake.
            self.post_wake_rescan = Some(std::time::Instant::now() + Duration::from_millis(1500));
        }
    }

    fn take_due_follow_up(&mut self) -> bool {
        if self
            .post_wake_rescan
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.post_wake_rescan = None;
            true
        } else {
            false
        }
    }

    fn next_follow_up_wait(&self) -> Option<Duration> {
        self.post_wake_rescan
            .map(|at| at.saturating_duration_since(std::time::Instant::now()))
    }
}

#[cfg(not(target_os = "linux"))]
struct WakeRescan;

#[cfg(not(target_os = "linux"))]
impl WakeRescan {
    fn new() -> Self {
        Self
    }

    fn poll_wake(&mut self) -> bool {
        false
    }

    fn schedule_follow_up(&mut self, _woke: bool) {}

    fn take_due_follow_up(&mut self) -> bool {
        false
    }

    fn next_follow_up_wait(&self) -> Option<Duration> {
        None
    }
}

#[derive(Default)]
struct WakeState {
    front: bool,
    stop: bool,
}

/// Condvar-backed idle park/unpark state shared between [`PadThread`] and its worker.
struct PadWake {
    state: std::sync::Mutex<WakeState>,
    cv: Condvar,
}

impl PadWake {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(WakeState::default()),
            cv: Condvar::new(),
        }
    }

    fn set_front(&self, front: bool) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let changed = g.front != front;
        g.front = front;
        if front && changed {
            self.cv.notify_all();
        }
    }

    fn request_stop(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.stop = true;
        self.cv.notify_all();
    }

    /// Parks while `!front && !stop`, waking after `timeout` when provided (e.g., for a
    /// scheduled Linux post-wake Bluetooth rescan). Returns `true` if stopping.
    fn wait_while_idle(&self, timeout: Option<Duration>) -> bool {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dur) = timeout {
            let (next, _) = self
                .cv
                .wait_timeout_while(g, dur, |s| !s.front && !s.stop)
                .unwrap_or_else(|e| e.into_inner());
            return next.stop;
        }
        while !g.front && !g.stop {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.stop
    }
}

/// Background controller polling thread that feeds button, stick, trigger, and device updates
/// into the UI while the window is in front.
pub struct PadThread {
    rx: Receiver<(u32, Style, f32, u8)>,
    front: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake: Arc<PadWake>,
    haptic: Arc<AtomicU8>,
    devices: Arc<Mutex<Vec<DeviceInfo>>>,
    devices_gen: Arc<AtomicU64>,
    device_count: Arc<AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
    held: u32,
    right_stick_y: f32,
    triggers: u8,
    triggers_seen: u8,
    /// Glyph style of the most recently active controller.
    pub style: Style,
}

impl Drop for PadThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.request_stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl PadThread {
    /// Spawns the background controller polling thread wired to repaint `ctx`.
    pub fn start(ctx: egui::Context) -> PadThread {
        let (tx, rx) = channel();
        let front = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(PadWake::new());
        let haptic = Arc::new(AtomicU8::new(0));
        let devices = Arc::new(Mutex::new(Vec::<DeviceInfo>::new()));
        let devices_gen = Arc::new(AtomicU64::new(0));
        let device_count = Arc::new(AtomicUsize::new(0));
        let f = front.clone();
        let stop_flag = stop.clone();
        let wake_worker = wake.clone();
        let haptic_tx = haptic.clone();
        let devs_shared = devices.clone();
        let devs_gen = devices_gen.clone();
        let devs_count = device_count.clone();
        let thread = match std::thread::Builder::new()
            .name("pads".into())
            .spawn(move || {
                let mut pads = pad::Pads::new();
                let mut last = 0u32;
                let mut last_ry = 0.0f32;
                let mut last_trig = 0u8;
                let mut last_devs: Vec<DeviceInfo> = Vec::new();
                let mut last_devs_sig: Option<u64> = None;
                let mut was_front = false;
                let mut wake_rescan = WakeRescan::new();
                loop {
                    if stop_flag.load(Ordering::Acquire) {
                        pads.stop_rumble();
                        return;
                    }
                    let woke_from_sleep = wake_rescan.poll_wake();
                    if !f.load(Ordering::Acquire) {
                        was_front = false;
                        haptic_tx.store(0, Ordering::Relaxed);
                        pads.stop_rumble();
                        if last_devs.iter().any(|d| d.active) {
                            for d in &mut last_devs {
                                d.active = false;
                            }
                            last_devs_sig = None;
                            *devs_shared.lock() = last_devs.clone();
                        }
                        if last != 0 || last_ry != 0.0 || last_trig != 0 {
                            last = 0;
                            last_ry = 0.0;
                            last_trig = 0;
                            if tx.send((0, pads.style, 0.0, 0)).is_err() {
                                return;
                            }
                        }
                        if wake_worker.wait_while_idle(wake_rescan.next_follow_up_wait()) {
                            pads.stop_rumble();
                            return;
                        }
                        continue;
                    }
                    if !was_front || woke_from_sleep {
                        was_front = true;
                        pads.request_rescan();
                        wake_rescan.schedule_follow_up(woke_from_sleep);
                    }
                    if wake_rescan.take_due_follow_up() {
                        pads.request_rescan();
                    }
                    if let Some(h) = Haptic::from_u8(haptic_tx.swap(0, Ordering::AcqRel)) {
                        pads.rumble(h);
                    }
                    let b = pads.poll();
                    let ry = pads.right_stick_y;
                    let trig = pads.triggers;
                    let devs_changed = pads.sync_device_list(&mut last_devs_sig, &mut last_devs);
                    if devs_changed {
                        let count = last_devs.len();
                        *devs_shared.lock() = last_devs.clone();
                        devs_count.store(count, Ordering::Release);
                        devs_gen.fetch_add(1, Ordering::Release);
                    }
                    let dirs = b & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
                    let scrolling = ry.abs() > 0.25;
                    if b != last || scrolling || last_ry != 0.0 || trig != last_trig {
                        last = b;
                        last_ry = if scrolling { ry } else { 0.0 };
                        last_trig = trig;
                        if tx.send((b, pads.style, last_ry, trig)).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    } else if devs_changed {
                        ctx.request_repaint();
                    } else if dirs != 0 || trig != 0 {
                        // A held direction or trigger repeats in the window: keep it ticking.
                        ctx.request_repaint_after(Duration::from_millis(40));
                    }
                    std::thread::sleep(Duration::from_millis(16));
                }
            }) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("peerparty: pads thread failed to spawn: {e}");
                None
            }
        };
        PadThread {
            rx,
            front,
            stop,
            wake,
            haptic,
            devices,
            devices_gen,
            device_count,
            thread,
            held: 0,
            right_stick_y: 0.0,
            triggers: 0,
            triggers_seen: 0,
            style: Style::Xbox,
        }
    }

    /// Whether the window is in front (the thread reads controllers only then).
    pub fn set_front(&self, front: bool) {
        self.front.store(front, Ordering::Release);
        self.wake.set_front(front);
    }

    /// Queues a non-blocking micro-haptic pulse on the active controller (Linux / Steam Deck).
    /// Uses `fetch_max` so a firmer `Launch` pulse is never overwritten by a queued `Tick`.
    pub fn pulse(&self, h: Haptic) {
        self.haptic.fetch_max(h as u8, Ordering::Release);
    }

    /// Connected controllers, wheels, and sticks as last polled.
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.devices.lock().clone()
    }

    /// Number of currently connected controllers, wheels, and sticks (lock-free, zero allocation).
    pub fn device_count(&self) -> usize {
        self.device_count.load(Ordering::Acquire)
    }

    /// Monotonic counter incremented whenever the connected device list changes.
    pub fn devices_gen(&self) -> u64 {
        self.devices_gen.load(Ordering::Acquire)
    }

    /// First currently active connected device (button down, stick/wheel moved, or pedal pressed).
    pub fn active_device(&self) -> Option<DeviceInfo> {
        self.devices.lock().iter().find(|d| d.active).cloned()
    }

    /// The buttons held now, and any that went down and up again since the last look:
    /// a quick tap while the window was busy (both changes waiting) still counts as a
    /// press, held for this one look.
    pub fn held(&mut self) -> u32 {
        let mut seen = self.held;
        let mut seen_trig = self.triggers;
        while let Ok((b, style, ry, trig)) = self.rx.try_recv() {
            seen |= b;
            seen_trig |= trig;
            self.held = b;
            self.style = style;
            self.right_stick_y = ry;
            self.triggers = trig;
        }
        self.triggers_seen = seen_trig;
        seen
    }

    /// Deflected right-stick Y (`-1.0..=1.0`, up positive, `0.0` at rest) as last polled.
    pub fn right_stick_y(&self) -> f32 {
        self.right_stick_y
    }

    /// Digital LT/RT trigger bits (`pad::TRIG_LT | pad::TRIG_RT`) seen since the last poll.
    #[expect(
        clippy::misnamed_getters,
        reason = "returns latched triggers_seen bitmask accumulated since last poll"
    )]
    pub fn triggers(&self) -> u8 {
        self.triggers_seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn pad_wake_unparks_immediately_on_front() {
        let wake = Arc::new(PadWake::new());
        let w = Arc::clone(&wake);
        let waiter = std::thread::spawn(move || w.wait_while_idle(None));

        std::thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        wake.set_front(true);
        let stopped = waiter.join().unwrap_or(true);
        assert!(!stopped);
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "expected immediate unpark on set_front(true)"
        );
    }

    #[test]
    fn pad_wake_unparks_immediately_on_stop() {
        let wake = Arc::new(PadWake::new());
        let w = Arc::clone(&wake);
        let waiter = std::thread::spawn(move || w.wait_while_idle(None));

        std::thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        wake.request_stop();
        let stopped = waiter.join().unwrap_or(false);
        assert!(stopped);
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "expected immediate unpark on request_stop()"
        );
    }

    #[test]
    fn pad_wake_respects_timeout_for_scheduled_rescan() {
        let wake = PadWake::new();
        let start = Instant::now();
        let stopped = wake.wait_while_idle(Some(Duration::from_millis(25)));
        let elapsed = start.elapsed();
        assert!(!stopped);
        assert!(
            elapsed >= Duration::from_millis(15),
            "expected timeout wait, returned early in {elapsed:?}"
        );
    }
}
