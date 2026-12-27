//! waveIn / waveOut on the chosen devices, each on its own thread.
#[cfg(windows)]
use super::opus::from_microphone;
use super::*;

/// Windows `WAVEFORMATEX` (`mmreg.h` under `pshpack1.h`): 18 bytes with no tail padding.
#[cfg(windows)]
#[repr(C, packed(2))]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    samples_per_sec: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    cb_size: u16,
}

#[cfg(windows)]
const _: () =
    assert!(size_of::<WaveFormatEx>() == 18 && std::mem::offset_of!(WaveFormatEx, cb_size) == 16);

#[cfg(windows)]
#[repr(C)]
struct WaveHdr {
    data: *mut u8,
    buffer_length: u32,
    bytes_recorded: u32,
    user: usize,
    flags: u32,
    loops: u32,
    next: usize,
    reserved: usize,
}

#[cfg(windows)]
#[link(name = "winmm")]
unsafe extern "system" {
    fn waveInOpen(
        h: *mut usize,
        dev: u32,
        fmt: *const WaveFormatEx,
        cb: usize,
        inst: usize,
        flags: u32,
    ) -> u32;
    fn waveInPrepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInUnprepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInAddBuffer(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInStart(h: usize) -> u32;
    fn waveInReset(h: usize) -> u32;
    fn waveInClose(h: usize) -> u32;
    fn waveOutOpen(
        h: *mut usize,
        dev: u32,
        fmt: *const WaveFormatEx,
        cb: usize,
        inst: usize,
        flags: u32,
    ) -> u32;
    fn waveOutPrepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveOutUnprepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveOutWrite(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveOutReset(h: usize) -> u32;
    fn waveOutClose(h: usize) -> u32;
    fn waveInGetNumDevs() -> u32;
    fn waveInMessage(h: usize, msg: u32, a: usize, b: usize) -> u32;
    fn waveOutMessage(h: usize, msg: u32, a: usize, b: usize) -> u32;
    fn waveOutGetNumDevs() -> u32;
}

/// The waveIn / waveOut number of endpoint `id` (DRV_QUERYFUNCTIONINSTANCEID gives
/// each wave device's endpoint id).
#[cfg(windows)]
pub(super) fn wave_index(output: bool, id: &str) -> Option<u32> {
    const QUERY_ID: u32 = 0x0800 + 17;
    const QUERY_ID_SIZE: u32 = 0x0800 + 18;
    let message = |dev: u32, msg: u32, a: usize, b: usize| {
        // SAFETY: `waveInMessage`/`waveOutMessage` are called with a valid device index and caller-owned buffer/size pointers.
        unsafe {
            if output {
                waveOutMessage(dev as usize, msg, a, b)
            } else {
                waveInMessage(dev as usize, msg, a, b)
            }
        }
    };
    let count = if output {
        output_count()
    } else {
        input_count()
    };
    (0..count).find(|&dev| {
        let mut size = 0u32;
        if message(dev, QUERY_ID_SIZE, &mut size as *mut u32 as usize, 0) != 0
            || !(2..=4096).contains(&size)
        {
            return false;
        }
        // Rounded up: an odd byte count mustn't let the driver write past the end.
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        if message(dev, QUERY_ID, buf.as_mut_ptr() as usize, size as usize) != 0 {
            return false;
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n]).eq_ignore_ascii_case(id)
    })
}

/// The wave device to open for an endpoint (the communications default when Windows
/// can't say which one it is).
#[cfg(windows)]
fn wave_device(output: bool, ep: Option<&Endpoint>) -> u32 {
    ep.and_then(|e| wave_index(output, &e.id))
        .unwrap_or_else(|| communications(output))
}

#[cfg(windows)]
fn label(ep: Option<&Endpoint>) -> String {
    ep.map_or_else(
        || "the communications default".to_string(),
        |e| format!("'{}'", e.name),
    )
}

/// The endpoints the devices should be on now: [microphone, speakers].
#[cfg(windows)]
fn targets() -> [Option<Endpoint>; 2] {
    [endpoints::effective(false), endpoints::effective(true)]
}

/// How often an open device checks whether it should move.
#[cfg(windows)]
const RECHECK: Duration = Duration::from_millis(250);

/// The speakers open now: Some(endpoint id, or None for the communications
/// default by number), None while closed.
#[cfg(windows)]
pub(super) static SPEAKERS_OPEN: Mutex<Option<Option<String>>> =
    Mutex::new("voice.speakers_open", None);

/// The communications default device (Sound settings), where voice chat belongs and
/// where the echo canceller listens; the default device if Windows won't say.
#[cfg(windows)]
fn communications(output: bool) -> u32 {
    const DRVM_MAPPER_CONSOLEVOICECOM_GET: u32 = 0x2000 + 23;
    let (mut id, mut status) = (WAVE_MAPPER, 0u32);
    let (a, b) = (
        &mut id as *mut u32 as usize,
        &mut status as *mut u32 as usize,
    );
    let r = if output {
        // SAFETY: `a` and `b` point to valid local `u32` variables for `DRVM_MAPPER_CONSOLEVOICECOM_GET`.
        unsafe { waveOutMessage(WAVE_MAPPER as usize, DRVM_MAPPER_CONSOLEVOICECOM_GET, a, b) }
    } else {
        // SAFETY: `a` and `b` point to valid local `u32` variables for `DRVM_MAPPER_CONSOLEVOICECOM_GET`.
        unsafe { waveInMessage(WAVE_MAPPER as usize, DRVM_MAPPER_CONSOLEVOICECOM_GET, a, b) }
    };
    if r == 0 { id } else { WAVE_MAPPER }
}

#[cfg(windows)]
pub(super) fn input_count() -> u32 {
    // SAFETY: `waveInGetNumDevs` takes no arguments and is safe to call on Windows.
    unsafe { waveInGetNumDevs() }
}

#[cfg(windows)]
pub(super) fn output_count() -> u32 {
    // SAFETY: `waveOutGetNumDevs` takes no arguments and is safe to call on Windows.
    unsafe { waveOutGetNumDevs() }
}

#[cfg(windows)]
const WAVE_MAPPER: u32 = u32::MAX;
#[cfg(windows)]
const CALLBACK_EVENT: u32 = 0x0005_0000;
#[cfg(windows)]
const WHDR_DONE: u32 = 1;
#[cfg(windows)]
const BUFFERS: usize = 4;
#[cfg(windows)]
const HDR: u32 = std::mem::size_of::<WaveHdr>() as u32;

/// Auto-reset Win32 event passed to `waveInOpen`/`waveOutOpen` (`CALLBACK_EVENT`),
/// automatically closed on drop (always after `waveInClose`/`waveOutClose`).
#[cfg(windows)]
struct EventHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl EventHandle {
    fn new() -> Option<Self> {
        // SAFETY: Creates an unnamed auto-reset event with default security attributes.
        let h = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            )
        };
        (!h.is_null()).then_some(Self(h))
    }

    fn raw(&self) -> usize {
        self.0 as usize
    }

    fn wait(&self, timeout: Duration) {
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: `self.0` is a valid live Win32 event handle owned by `self`.
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(self.0, ms);
        }
    }
}

#[cfg(windows)]
impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid Win32 handle owned exclusively by `self` and closed once on drop.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// 16 kHz 16-bit PCM: mono for the microphone, stereo for the speakers.
#[cfg(windows)]
fn format(channels: u16) -> WaveFormatEx {
    WaveFormatEx {
        format_tag: 1, // WAVE_FORMAT_PCM
        channels,
        samples_per_sec: DEVICE_RATE,
        avg_bytes_per_sec: DEVICE_RATE * 2 * channels as u32,
        block_align: 2 * channels,
        bits_per_sample: 16,
        cb_size: 0,
    }
}

static WANT_IN: AtomicBool = AtomicBool::new(false);
static WANT_OUT: AtomicBool = AtomicBool::new(false);

/// Monotonic generation counter paired with a `Condvar` so device loops can wait
/// with bounded timeouts while waking immediately on state changes with no lost
/// wakeups.
pub(super) struct WakeSignal {
    gen_lock: Mutex<u64>,
    cv: peerparty_core::sync::Condvar,
}

impl WakeSignal {
    pub(super) const fn new(name: &'static str) -> Self {
        Self {
            gen_lock: Mutex::new(name, 0),
            cv: peerparty_core::sync::Condvar::new(),
        }
    }

    #[cfg(any(windows, test))]
    fn generation(&self) -> u64 {
        *self.gen_lock.lock()
    }

    pub(super) fn notify(&self) -> u64 {
        let mut g = self.gen_lock.lock();
        *g = g.wrapping_add(1);
        let next = *g;
        self.cv.notify_all();
        next
    }

    /// Waits until the generation differs from `seen` or `timeout` elapses.
    /// Returns `(current_generation, timed_out)`.
    #[cfg(any(windows, test))]
    fn wait_timeout(&self, seen: u64, timeout: Duration) -> (u64, bool) {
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
type SpeakerQueues = Mutex<HashMap<(String, PeerId), VecDeque<[i16; 2]>>>;

/// Per (room, speaker) queues of 16 kHz stereo samples waiting to be played.
static QUEUES: LazyLock<SpeakerQueues> =
    LazyLock::new(|| Mutex::new("voice.queues", Default::default()));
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
            std::thread::spawn(capture_loop);
            std::thread::spawn(playback_loop);
        });
    }
}

/// Queues a frame for the speakers at `gain` [left, right].
pub(super) fn play(room: &str, peer: PeerId, f: &Frame, gain: [f32; 2]) {
    if !WANT_OUT.load(Ordering::Relaxed) {
        return;
    }
    let samples = to_stereo(f);
    let sanitize = |g: f32| if g.is_finite() { g } else { 1.0 };
    let (gl, gr) = (sanitize(gain[0]), sanitize(gain[1]));
    let scale = |s: i16, g: f32| (s as f32 * g).clamp(-32768.0, 32767.0) as i16;
    let mut q = crate::sys::lock(&QUEUES);
    let queue = q.entry((room.to_string(), peer)).or_default();
    queue.extend(samples.iter().map(|[l, r]| [scale(*l, gl), scale(*r, gr)]));
    while queue.len() > MAX_QUEUE {
        queue.pop_front();
    }
}

pub(super) fn drop_room(room: &str) {
    crate::sys::lock(&QUEUES).retain(|(r, _), _| r != room);
}

pub(super) fn drop_peer(peer: PeerId) {
    crate::sys::lock(&QUEUES).retain(|(_, p), _| *p != peer);
}

pub(super) fn drop_room_peer(room: &str, peer: PeerId) {
    crate::sys::lock(&QUEUES).remove(&(room.to_string(), peer));
}

#[cfg(test)]
pub(super) fn seed_queue_for_test(room: &str, peer: PeerId) {
    crate::sys::lock(&QUEUES)
        .entry((room.to_string(), peer))
        .or_default()
        .push_back([100, 100]);
}

#[cfg(test)]
pub(super) fn has_queued_for_test(room: &str, peer: PeerId) -> bool {
    crate::sys::lock(&QUEUES).contains_key(&(room.to_string(), peer))
}

/// One frame of everyone's voices, added together (interleaved stereo) into `dst`.
#[cfg(any(windows, test))]
pub(super) fn mix_into(dst: &mut [i16; FRAME * 2]) {
    let mut q = crate::sys::lock(&QUEUES);
    if q.is_empty() {
        dst.fill(0);
        return;
    }
    let mut acc = [0i32; FRAME * 2];
    for queue in q.values_mut() {
        for o in acc.as_chunks_mut::<2>().0 {
            match queue.pop_front() {
                Some([l, r]) => {
                    o[0] += l as i32;
                    o[1] += r as i32;
                }
                None => break,
            }
        }
    }
    q.retain(|_, v| !v.is_empty());
    for (d, s) in dst.iter_mut().zip(acc.iter()) {
        *d = (*s).clamp(-32768, 32767) as i16;
    }
}

#[cfg(windows)]
struct Buffers {
    hdrs: Box<[WaveHdr; BUFFERS]>,
    _data: Vec<Vec<i16>>,
}

/// Buffers of `samples` 16-bit samples each.
#[cfg(windows)]
fn buffers(samples: usize) -> Buffers {
    let mut data: Vec<Vec<i16>> = (0..BUFFERS).map(|_| vec![0i16; samples]).collect();
    let hdrs = Box::new(std::array::from_fn(|i| WaveHdr {
        data: data[i].as_mut_ptr() as *mut u8,
        buffer_length: (samples * 2) as u32,
        bytes_recorded: 0,
        user: 0,
        flags: 0,
        loops: 0,
        next: 0,
        reserved: 0,
    }));
    Buffers { hdrs, _data: data }
}

/// Whether to try Windows' echo cancellation first (`PEERPARTY_VOICE_AEC=0` doesn't).
/// Not under Wine, which has no Voice Capture DSP: waveIn from the start.
#[cfg(windows)]
fn aec_wanted() -> bool {
    if crate::sys::wine::is_wine() {
        log!(
            "voice: no Voice Capture DSP{}; the microphone opens without echo cancellation",
            crate::sys::wine::tag()
        );
        return false;
    }
    crate::config::HookConfig::global().net.voice_aec != Some(false)
}

/// The microphone through the Voice Capture DSP, while a room wants it and the
/// devices stay `target`. False if the DSP couldn't start (waveIn takes over).
#[cfg(windows)]
fn capture_with_aec(gate: &mut Gate, target: &[Option<Endpoint>; 2]) -> bool {
    let Some(mic) = &target[0] else { return false };
    let Some(mut cap) = aec::Capture::open(&mic.id, target[1].as_ref().map(|e| e.id.as_str()))
    else {
        return false;
    };
    log!(
        "voice: microphone {} open, through Windows' echo cancellation and noise suppression (speakers {} as its reference)",
        label(Some(mic)),
        label(target[1].as_ref())
    );
    let mut pending: Vec<i16> = Vec::with_capacity(FRAME * 4);
    let mut checked = Instant::now();
    while WANT_IN.load(Ordering::Relaxed) {
        if checked.elapsed() >= RECHECK {
            checked = Instant::now();
            if targets() != *target {
                break;
            }
        }
        if !cap.read(&mut pending) {
            // A DSP that opens but can't read would otherwise be reopened at once,
            // over and over.
            std::thread::sleep(Duration::from_secs(1));
            break;
        }
        let mut at = 0;
        while pending.len() - at >= FRAME {
            let frame = &pending[at..at + FRAME];
            if gate.open(frame) {
                from_microphone(frame);
            }
            at += FRAME;
        }
        pending.drain(..at);
        if wait_until_exit(
            &CAPTURE_WAKE,
            Duration::from_millis(10),
            || !WANT_IN.load(Ordering::Relaxed),
            || !WANT_IN.load(Ordering::Relaxed) || targets() != *target,
        ) {
            break;
        }
    }
    drop(cap);
    log!("voice: microphone closed");
    true
}

/// Waits while a room wants the device and the targets stay as they are.
#[cfg(windows)]
fn wait_while_unchanged(want: &AtomicBool, target: &[Option<Endpoint>; 2]) {
    while want.load(Ordering::Relaxed) && targets() == *target {
        let seen = CAPTURE_WAKE.generation();
        if !want.load(Ordering::Relaxed) || targets() != *target {
            break;
        }
        CAPTURE_WAKE.wait_timeout(seen, Duration::from_millis(500));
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

#[cfg(windows)]
fn capture_loop() {
    let mut gate = Gate { hold: 0 };
    let aec = aec_wanted();
    let mut aec_failed_for: Option<[Option<Endpoint>; 2]> = None;
    loop {
        if !WANT_IN.load(Ordering::Relaxed) {
            let seen = CAPTURE_WAKE.generation();
            if !WANT_IN.load(Ordering::Relaxed) {
                CAPTURE_WAKE.wait_timeout(seen, Duration::from_millis(100));
            }
            continue;
        }
        let target = targets();
        if target[0].is_none() && input_count() == 0 {
            log!("voice: Windows has no microphone; sending nothing until one appears");
            wait_while_unchanged(&WANT_IN, &target);
            continue;
        }
        // Without an endpoint (Windows wouldn't list them) waveIn's default is tried.
        if aec && target[0].is_some() && aec_failed_for.as_ref() != Some(&target) {
            if capture_with_aec(&mut gate, &target) {
                aec_failed_for = None;
                continue;
            }
            aec_failed_for = Some(target.clone());
        }
        let ev = EventHandle::new();
        let (cb, cb_flags) = ev.as_ref().map_or((0, 0), |e| (e.raw(), CALLBACK_EVENT));
        let mut h = 0usize;
        // SAFETY: Opens the waveIn device with a valid output handle pointer, static-layout PCM format, and live event handle (or null).
        let r = unsafe {
            waveInOpen(
                &mut h,
                wave_device(false, target[0].as_ref()),
                &format(1),
                cb,
                0,
                cb_flags,
            )
        };
        if r != 0 {
            log!("voice: no microphone (waveInOpen {r}); sending nothing");
            wait_while_unchanged(&WANT_IN, &target);
            continue;
        }
        log!(
            "voice: microphone {} open (16 kHz mono, no echo cancellation)",
            label(target[0].as_ref())
        );
        let mut b = buffers(FRAME);
        let mut prepared = 0usize;
        let mut setup_err = 0u32;
        for hdr in b.hdrs.iter_mut() {
            // SAFETY: `h` is an open waveIn handle and `hdr` points to a live pinned-by-Box `WaveHdr` of size `HDR`.
            let pr = unsafe { waveInPrepareHeader(h, hdr, HDR) };
            if pr != 0 {
                setup_err = pr;
                break;
            }
            prepared += 1;
            // SAFETY: `hdr` was just prepared on open handle `h`.
            let ar = unsafe { waveInAddBuffer(h, hdr, HDR) };
            if ar != 0 {
                setup_err = ar;
                break;
            }
        }
        if setup_err == 0 {
            // SAFETY: `h` is an open waveIn handle with all buffers queued.
            setup_err = unsafe { waveInStart(h) };
        }
        if setup_err != 0 {
            log!("voice: microphone failed to start ({setup_err}); sending nothing");
            // SAFETY: Resets `h`, unprepares only the `prepared` headers, and closes `h` while `b` is still live.
            unsafe {
                waveInReset(h);
                for hdr in b.hdrs[..prepared].iter_mut() {
                    waveInUnprepareHeader(h, hdr, HDR);
                }
                waveInClose(h);
            }
            wait_while_unchanged(&WANT_IN, &target);
            continue;
        }
        let mut checked = Instant::now();
        let mut failed = false;
        let mut samples = [0i16; FRAME];
        while WANT_IN.load(Ordering::Relaxed) {
            if checked.elapsed() >= RECHECK {
                checked = Instant::now();
                let now = targets();
                if should_reopen_wave_in(aec, aec_failed_for.as_ref(), &target, &now) {
                    break;
                }
            }
            for hdr in b.hdrs.iter_mut() {
                // SAFETY: `hdr.flags` is written asynchronously by the multimedia driver; volatile read observes `WHDR_DONE`.
                let flags = unsafe { std::ptr::read_volatile(&hdr.flags) };
                if flags & WHDR_DONE != 0 {
                    // Never past the buffer, whatever the driver says it recorded.
                    // SAFETY: `hdr.bytes_recorded` is written by the driver before setting `WHDR_DONE`.
                    let recorded = unsafe { std::ptr::read_volatile(&hdr.bytes_recorded) };
                    let n = (recorded.min(hdr.buffer_length) as usize / 2).min(FRAME);
                    // SAFETY: `hdr.data` owns `FRAME` `i16` elements and `n <= FRAME`; `samples` is a distinct stack array.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            hdr.data as *const i16,
                            samples.as_mut_ptr(),
                            n,
                        );
                    }
                    // SAFETY: `hdr` is prepared and completed (`WHDR_DONE`), ready to be re-queued on open handle `h`.
                    let ar = unsafe { waveInAddBuffer(h, hdr, HDR) };
                    if ar != 0 {
                        log!("voice: microphone read stopped (waveInAddBuffer {ar})");
                        failed = true;
                        break;
                    }
                    if n > 0 && gate.open(&samples[..n]) {
                        from_microphone(&samples[..n]);
                    }
                }
            }
            if failed {
                break;
            }
            if let Some(ev) = &ev {
                ev.wait(RECHECK);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // SAFETY: Resets `h`, unprepares all prepared headers while `b` is live, and closes `h` before dropping `ev`.
        unsafe {
            waveInReset(h);
            for hdr in b.hdrs.iter_mut() {
                waveInUnprepareHeader(h, hdr, HDR);
            }
            waveInClose(h);
        }
        log!("voice: microphone closed");
        if failed {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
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

#[cfg(windows)]
fn playback_loop() {
    let mut cleared = false;
    loop {
        if !WANT_OUT.load(Ordering::Relaxed) {
            park_while_unwanted(&WANT_OUT, &CAPTURE_WAKE, || {
                if !cleared {
                    crate::sys::lock(&QUEUES).clear();
                    cleared = true;
                }
            });
            continue;
        }
        cleared = false;
        let target = targets();
        let ev = EventHandle::new();
        let (cb, cb_flags) = ev.as_ref().map_or((0, 0), |e| (e.raw(), CALLBACK_EVENT));
        let mut h = 0usize;
        // SAFETY: Opens the waveOut device with a valid output handle pointer, static-layout PCM format, and live event handle (or null).
        let r = unsafe {
            waveOutOpen(
                &mut h,
                wave_device(true, target[1].as_ref()),
                &format(2),
                cb,
                0,
                cb_flags,
            )
        };
        if r != 0 {
            log!("voice: no speakers (waveOutOpen {r}); voices aren't played");
            wait_while_unchanged(&WANT_OUT, &target);
            continue;
        }
        log!(
            "voice: speakers {} open (16 kHz stereo)",
            label(target[1].as_ref())
        );
        *crate::sys::lock(&SPEAKERS_OPEN) = Some(target[1].as_ref().map(|e| e.id.clone()));
        let mut b = buffers(FRAME * 2);
        let mut prepared = 0usize;
        let mut setup_err = 0u32;
        for hdr in b.hdrs.iter_mut() {
            // SAFETY: `h` is an open waveOut handle and `hdr` points to a live boxed `WaveHdr` of size `HDR`.
            let pr = unsafe { waveOutPrepareHeader(h, hdr, HDR) };
            if pr != 0 {
                setup_err = pr;
                break;
            }
            prepared += 1;
            hdr.flags |= WHDR_DONE;
        }
        if setup_err != 0 {
            log!("voice: speakers failed to prepare ({setup_err}); voices aren't played");
            // SAFETY: Resets `h`, unprepares only the `prepared` headers while `b` is live, and closes `h`.
            unsafe {
                waveOutReset(h);
                for hdr in b.hdrs[..prepared].iter_mut() {
                    waveOutUnprepareHeader(h, hdr, HDR);
                }
                waveOutClose(h);
            }
            *crate::sys::lock(&SPEAKERS_OPEN) = None;
            wait_while_unchanged(&WANT_OUT, &target);
            continue;
        }
        let mut checked = Instant::now();
        let mut failed = false;
        let mut frame = [0i16; FRAME * 2];
        while WANT_OUT.load(Ordering::Relaxed) {
            if checked.elapsed() >= RECHECK {
                checked = Instant::now();
                if targets()[1] != target[1] {
                    break;
                }
            }
            for hdr in b.hdrs.iter_mut() {
                // SAFETY: `hdr.flags` is written asynchronously by the multimedia driver; volatile read observes `WHDR_DONE`.
                let flags = unsafe { std::ptr::read_volatile(&hdr.flags) };
                if flags & WHDR_DONE != 0 {
                    mix_into(&mut frame);
                    // SAFETY: `hdr.data` owns `FRAME * 2` `i16` elements, `hdr` is prepared and idle (`WHDR_DONE`), and `h` is open.
                    let wr = unsafe {
                        std::ptr::copy_nonoverlapping(
                            frame.as_ptr(),
                            hdr.data as *mut i16,
                            FRAME * 2,
                        );
                        std::ptr::write_volatile(&mut hdr.flags, flags & !WHDR_DONE);
                        waveOutWrite(h, hdr, HDR)
                    };
                    if wr != 0 {
                        log!("voice: speakers write stopped (waveOutWrite {wr})");
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                break;
            }
            if let Some(ev) = &ev {
                ev.wait(RECHECK);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // SAFETY: Resets `h`, unprepares all prepared headers while `b` is live, and closes `h` before dropping `ev`.
        unsafe {
            waveOutReset(h);
            for hdr in b.hdrs.iter_mut() {
                waveOutUnprepareHeader(h, hdr, HDR);
            }
            waveOutClose(h);
        }
        *crate::sys::lock(&SPEAKERS_OPEN) = None;
        if failed {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn wake_signal_wakes_immediately_before_long_timeout() {
        let wake = Arc::new(WakeSignal::new("test.wake_immediate"));
        let seen = wake.generation();
        let w = Arc::clone(&wake);
        let notifier = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            w.notify();
        });
        let start = Instant::now();
        let (next, timed_out) = wake.wait_timeout(seen, Duration::from_millis(500));
        let elapsed = start.elapsed();
        let _ = notifier.join();

        assert!(!timed_out);
        assert_ne!(next, seen);
        assert!(
            elapsed < Duration::from_millis(100),
            "expected immediate wakeup, took {elapsed:?}"
        );
    }

    #[test]
    fn wake_signal_prevents_lost_wakeup_when_notified_before_wait() {
        let wake = WakeSignal::new("test.wake_no_lost");
        let seen = wake.generation();
        // Notify fires after reading `seen` but before `wait_timeout` acquires the lock.
        let notified = wake.notify();
        let start = Instant::now();
        let (next, timed_out) = wake.wait_timeout(seen, Duration::from_millis(500));
        let elapsed = start.elapsed();

        assert!(!timed_out);
        assert_eq!(next, notified);
        assert!(
            elapsed < Duration::from_millis(50),
            "expected instant return on stale generation, took {elapsed:?}"
        );
    }

    #[test]
    fn wake_signal_times_out_when_no_state_change_occurs() {
        let wake = WakeSignal::new("test.wake_timeout");
        let seen = wake.generation();
        let start = Instant::now();
        let (next, timed_out) = wake.wait_timeout(seen, Duration::from_millis(30));
        let elapsed = start.elapsed();

        assert!(timed_out);
        assert_eq!(next, seen);
        assert!(
            elapsed >= Duration::from_millis(20),
            "expected timeout wait, returned early in {elapsed:?}"
        );
    }

    #[test]
    fn wait_until_exit_skips_on_wake_on_timeout_and_ignores_unrelated_notifies() {
        let wake = Arc::new(WakeSignal::new("test.wait_until_exit"));
        let exit = Arc::new(AtomicBool::new(false));
        let wake_checks = AtomicUsize::new(0);

        // Normal timeout with no notification must not call `on_wake`.
        let exited = wait_until_exit(
            &wake,
            Duration::from_millis(20),
            || exit.load(Ordering::Relaxed),
            || {
                wake_checks.fetch_add(1, Ordering::Relaxed);
                exit.load(Ordering::Relaxed)
            },
        );
        assert!(!exited);
        assert_eq!(wake_checks.load(Ordering::Relaxed), 0);

        // Unrelated notifications must not cause early exit or busy-spin before deadline.
        let w = Arc::clone(&wake);
        let noise = std::thread::spawn(move || {
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(5));
                w.notify();
            }
        });
        let start = Instant::now();
        let exited = wait_until_exit(
            &wake,
            Duration::from_millis(40),
            || exit.load(Ordering::Relaxed),
            || {
                wake_checks.fetch_add(1, Ordering::Relaxed);
                exit.load(Ordering::Relaxed)
            },
        );
        let noise_elapsed = start.elapsed();
        let _ = noise.join();
        assert!(!exited);
        assert!(wake_checks.load(Ordering::Relaxed) >= 1);
        assert!(
            noise_elapsed >= Duration::from_millis(30),
            "unrelated notifies should wait out remaining deadline, took {noise_elapsed:?}"
        );

        // State change with notify wakes immediately well under timeout.
        let w = Arc::clone(&wake);
        let e = Arc::clone(&exit);
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            e.store(true, Ordering::Relaxed);
            w.notify();
        });
        let start = Instant::now();
        let exited = wait_until_exit(
            &wake,
            Duration::from_millis(500),
            || exit.load(Ordering::Relaxed),
            || exit.load(Ordering::Relaxed),
        );
        let wake_elapsed = start.elapsed();
        let _ = trigger.join();
        assert!(exited);
        assert!(
            wake_elapsed < Duration::from_millis(100),
            "expected immediate exit wakeup, took {wake_elapsed:?}"
        );
    }

    #[test]
    fn wake_signal_rapid_toggling_completes_without_deadlock() {
        let wake = Arc::new(WakeSignal::new("test.wake_rapid"));
        let done = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(std::sync::Barrier::new(2));
        let w = Arc::clone(&wake);
        let d = Arc::clone(&done);
        let r = Arc::clone(&ready);
        let waiter = std::thread::spawn(move || {
            let mut seen = w.generation();
            let mut wakes = 0u32;
            r.wait();
            loop {
                let is_done = d.load(Ordering::Relaxed);
                let (next, _) = w.wait_timeout(seen, Duration::from_millis(50));
                if next != seen {
                    seen = next;
                    wakes = wakes.saturating_add(1);
                } else if is_done {
                    break;
                }
            }
            wakes
        });
        ready.wait();
        for _ in 0..50 {
            wake.notify();
            std::thread::yield_now();
        }
        done.store(true, Ordering::Relaxed);
        wake.notify();
        let wakes = waiter.join().unwrap_or(0);
        assert!(wakes >= 1);
    }
}
