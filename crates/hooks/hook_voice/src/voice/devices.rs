//! waveIn / waveOut on the chosen devices, each on its own thread.

#[cfg(windows)]
mod loops;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod winmm;

use super::opus::{stereo_len, to_stereo_with};
use super::*;

#[cfg(all(windows, test))]
pub(super) use winmm::{SPEAKERS_OPEN, wave_index};

static WANT_IN: AtomicBool = AtomicBool::new(false);
static WANT_OUT: AtomicBool = AtomicBool::new(false);

/// Monotonic generation counter paired with a `Condvar` so device loops can wait
/// with bounded timeouts while waking immediately on state changes with no lost
/// wakeups.
pub(super) struct WakeSignal {
    gen_atomic: std::sync::atomic::AtomicU64,
    gen_lock: Mutex<u64>,
    cv: peerparty_core::sync::Condvar,
}

impl WakeSignal {
    pub(super) const fn new(name: &'static str) -> Self {
        Self {
            gen_atomic: std::sync::atomic::AtomicU64::new(0),
            gen_lock: Mutex::new(name, 0),
            cv: peerparty_core::sync::Condvar::new(),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn generation(&self) -> u64 {
        self.gen_atomic.load(Ordering::Acquire)
    }

    pub(super) fn notify(&self) -> u64 {
        let mut g = self.gen_lock.lock();
        *g = g.wrapping_add(1);
        let next = *g;
        self.gen_atomic.store(next, Ordering::Release);
        self.cv.notify_all();
        next
    }

    /// Waits until the generation differs from `seen` or `timeout` elapses.
    /// Returns `(current_generation, timed_out)`.
    #[cfg(any(windows, test))]
    pub(super) fn wait_timeout(&self, seen: u64, timeout: Duration) -> (u64, bool) {
        let cur = self.gen_atomic.load(Ordering::Acquire);
        if cur != seen {
            return (cur, false);
        }
        let guard = self.gen_lock.lock();
        if *guard != seen {
            return (*guard, false);
        }
        let (guard, res) = guard.wait_timeout_while(&self.cv, timeout, |g| *g == seen);
        (*guard, res.timed_out())
    }
}

static CAPTURE_WAKE: WakeSignal = WakeSignal::new("voice.capture_wake");

/// Wakes device loops after a device selection or endpoint snapshot change.
pub(super) fn wake_devices() {
    CAPTURE_WAKE.notify();
}

/// Waits up to `timeout` for `wake` to advance and satisfy `on_wake()`.
/// Checks `quick_exit()` before sleeping and runs `on_wake()` only when `wake`
/// advances, avoiding lock/clone work on normal timeout ticks.
/// Unrelated notifications resume waiting for the remaining deadline without busy-spinning.
#[cfg(any(windows, test))]
fn wait_until_exit(
    wake: &WakeSignal,
    timeout: Duration,
    mut quick_exit: impl FnMut() -> bool,
    mut on_wake: impl FnMut() -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let seen = wake.generation();
        if quick_exit() {
            return true;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (next, timed_out) = wake.wait_timeout(seen, remaining);
        if next != seen && on_wake() {
            return true;
        }
        if timed_out {
            return quick_exit();
        }
    }
}

#[cfg(windows)]
static STARTED: std::sync::Once = std::sync::Once::new();
type SpeakerQueues = Mutex<HashMap<String, HashMap<PeerId, VecDeque<[i16; 2]>>>>;

/// Per (room, speaker) queues of 16 kHz stereo samples waiting to be played.
static QUEUES: LazyLock<SpeakerQueues> =
    LazyLock::new(|| Mutex::new("voice.queues", Default::default()));
/// Fast-path flag indicating whether any queue in `QUEUES` holds buffered audio.
static QUEUES_ANY: AtomicBool = AtomicBool::new(false);
/// At most this much audio waits per speaker (the rest is late and dropped).
const MAX_QUEUE: usize = DEVICE_RATE as usize * 3 / 10;

/// Opens or closes the devices to match what the rooms want.
pub(super) fn update() {
    let (want_in, want_out) = {
        let s = crate::sys::lock(&S);
        (
            s.rooms.values().any(|r| r.device_in && r.sending),
            s.rooms.values().any(|r| r.device_out),
        )
    };
    let prev_in = WANT_IN.swap(want_in, Ordering::Relaxed);
    let prev_out = WANT_OUT.swap(want_out, Ordering::Relaxed);
    if prev_in != want_in || prev_out != want_out {
        CAPTURE_WAKE.notify();
    }
    let active = want_in || want_out;
    endpoints::set_active(active);
    if active {
        endpoints::start();
        #[cfg(windows)]
        STARTED.call_once(|| {
            std::thread::spawn(loops::capture_loop);
            std::thread::spawn(loops::playback_loop);
        });
    }
}

/// Queues a frame for the speakers at `gain` [left, right].
pub(super) fn play(room: &str, peer: PeerId, f: &Frame, gain: [f32; 2]) {
    if !WANT_OUT.load(Ordering::Relaxed) {
        return;
    }
    let n = stereo_len(f);
    if n == 0 {
        return;
    }
    let sanitize = |g: f32| if g.is_finite() { g } else { 1.0 };
    let [g0, g1] = gain;
    let (gl, gr) = (sanitize(g0), sanitize(g1));
    let scale = |s: i16, g: f32| (s as f32 * g).clamp(-32768.0, 32767.0) as i16;
    let enqueue = |samples: &[[i16; 2]]| {
        let mut q = crate::sys::lock(&QUEUES);
        let peers = match q.get_mut(room) {
            Some(peers) => peers,
            None => q.entry(room.to_string()).or_default(),
        };
        let queue = peers.entry(peer).or_default();
        queue.extend(samples.iter().copied());
        if queue.len() > MAX_QUEUE {
            let excess = queue.len() - MAX_QUEUE;
            queue.drain(..excess);
        }
        if !queue.is_empty() {
            QUEUES_ANY.store(true, Ordering::Release);
        }
    };
    if n <= super::FRAME {
        let mut stack = [[0i16; 2]; super::FRAME];
        let mut count = 0usize;
        to_stereo_with(f, |[l, r]| {
            if let Some(slot) = stack.get_mut(count) {
                *slot = [scale(l, gl), scale(r, gr)];
                count += 1;
            }
        });
        if let Some(samples) = stack.get(..count) {
            enqueue(samples);
        }
    } else {
        std::thread_local! {
            static PLAY_SCRATCH: std::cell::RefCell<Vec<[i16; 2]>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        PLAY_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.clear();
            buf.reserve(n);
            to_stereo_with(f, |[l, r]| {
                buf.push([scale(l, gl), scale(r, gr)]);
            });
            enqueue(&buf);
        });
    }
}

fn sync_queues_any(q: &HashMap<String, HashMap<PeerId, VecDeque<[i16; 2]>>>) {
    let any = q
        .values()
        .any(|peers| peers.values().any(|queue| !queue.is_empty()));
    QUEUES_ANY.store(any, Ordering::Release);
}

pub(super) fn drop_room(room: &str) {
    let mut q = crate::sys::lock(&QUEUES);
    q.remove(room);
    sync_queues_any(&q);
}

pub(super) fn drop_peer(peer: PeerId) {
    let mut q = crate::sys::lock(&QUEUES);
    for peers in q.values_mut() {
        peers.remove(&peer);
    }
    q.retain(|_, peers| !peers.is_empty());
    sync_queues_any(&q);
}

pub(super) fn drop_room_peer(room: &str, peer: PeerId) {
    let mut q = crate::sys::lock(&QUEUES);
    if let Some(peers) = q.get_mut(room) {
        peers.remove(&peer);
        if peers.is_empty() {
            q.remove(room);
        }
    }
    sync_queues_any(&q);
}

#[cfg(test)]
pub(super) fn seed_queue_for_test(room: &str, peer: PeerId) {
    crate::sys::lock(&QUEUES)
        .entry(room.to_string())
        .or_default()
        .entry(peer)
        .or_default()
        .push_back([100, 100]);
    QUEUES_ANY.store(true, Ordering::Release);
}

#[cfg(test)]
pub(super) fn has_queued_for_test(room: &str, peer: PeerId) -> bool {
    crate::sys::lock(&QUEUES)
        .get(room)
        .and_then(|peers| peers.get(&peer))
        .is_some_and(|queue| !queue.is_empty())
}

/// Upper bounds for keeping drained queues/rooms warm so short pauses between words
/// do not free and reallocate `VecDeque` buffers every 20 ms frame.
#[cfg(any(windows, test))]
const MAX_IDLE_QUEUES: usize = 64;
#[cfg(any(windows, test))]
const MAX_IDLE_ROOMS: usize = 16;

/// One frame of everyone's voices, added together (interleaved stereo) into `dst`.
#[cfg(any(windows, test))]
pub(super) fn mix_into(dst: &mut [i16; FRAME * 2]) {
    if !QUEUES_ANY.load(Ordering::Acquire) {
        dst.fill(0);
        return;
    }
    let mut q = crate::sys::lock(&QUEUES);
    if q.is_empty() {
        QUEUES_ANY.store(false, Ordering::Release);
        dst.fill(0);
        return;
    }
    let mut acc = [0i32; FRAME * 2];
    let mut any = false;
    let mut remaining = false;
    for peers in q.values_mut() {
        for queue in peers.values_mut() {
            let take = queue.len().min(FRAME);
            if take == 0 {
                continue;
            }
            any = true;
            let (first, second) = queue.as_slices();
            let mut out_iter = acc.as_chunks_mut::<2>().0.iter_mut();
            for (&[l, r], [ol, or]) in first
                .iter()
                .chain(second.iter())
                .take(take)
                .zip(&mut out_iter)
            {
                *ol += l as i32;
                *or += r as i32;
            }
            queue.drain(..take);
            if !queue.is_empty() {
                remaining = true;
            }
        }
        if peers.len() > MAX_IDLE_QUEUES {
            peers.retain(|_, v| !v.is_empty());
        }
    }
    if q.len() > MAX_IDLE_ROOMS {
        q.retain(|_, peers| !peers.is_empty());
    }
    QUEUES_ANY.store(remaining, Ordering::Release);
    if !any {
        dst.fill(0);
        return;
    }
    for (d, s) in dst.iter_mut().zip(acc.iter()) {
        *d = (*s).clamp(-32768, 32767) as i16;
    }
}

/// Whether the waveIn fallback loop should reopen to follow a mic change or retry AEC
/// after a speaker/mic change.
#[cfg(any(windows, test))]
pub(super) fn should_reopen_wave_in(
    aec: bool,
    aec_failed_for: Option<&[Option<Endpoint>; 2]>,
    opened_for: &[Option<Endpoint>; 2],
    now: &[Option<Endpoint>; 2],
) -> bool {
    now[0] != opened_for[0] || (aec && now[0].is_some() && aec_failed_for != Some(now))
}

/// Parks while `want` stays false, invoking `on_enter_idle` once on entry and waking
/// immediately when `wake` is notified after `want` becomes true.
#[cfg(any(windows, test))]
pub(super) fn park_while_unwanted(
    want: &AtomicBool,
    wake: &WakeSignal,
    on_enter_idle: impl FnOnce(),
) {
    on_enter_idle();
    loop {
        let seen = wake.generation();
        if want.load(Ordering::Relaxed) {
            return;
        }
        // Long fallback timeout avoids waking every 100ms to lock an empty queue.
        wake.wait_timeout(seen, Duration::from_secs(60));
    }
}
