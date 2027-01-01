//! Windows microphone capture (AEC / waveIn fallback) and speaker playback threads.

use super::super::opus::from_microphone;
use super::super::*;
use super::winmm::{
    CALLBACK_EVENT, EventHandle, HDR, RECHECK, SPEAKERS_OPEN, WHDR_DONE, buffers, format,
    input_count, label, targets, wave_device, waveInAddBuffer, waveInClose, waveInOpen,
    waveInPrepareHeader, waveInReset, waveInStart, waveInUnprepareHeader, waveOutClose,
    waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
};
use super::{
    CAPTURE_WAKE, QUEUES, WANT_IN, WANT_OUT, mix_into, park_while_unwanted, should_reopen_wave_in,
    wait_until_exit,
};

/// Whether to try Windows' echo cancellation first (`PEERPARTY_VOICE_AEC=0` doesn't).
/// Not under Wine, which has no Voice Capture DSP: waveIn from the start.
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
fn capture_with_aec(
    gate: &mut Gate,
    target: &[Option<Endpoint>; 2],
    mut routing_ver: (u64, u64),
) -> bool {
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
            let cur = endpoints::routing_version();
            if cur != routing_ver {
                routing_ver = cur;
                if targets() != *target {
                    break;
                }
            }
        }
        if !cap.read(&mut pending) {
            // A DSP that opens but can't read would otherwise be reopened at once,
            // over and over.
            std::thread::sleep(Duration::from_secs(1));
            break;
        }
        let mut at = 0;
        while let Some(frame) = pending.get(at..at + FRAME) {
            if gate.open(frame) {
                from_microphone(frame);
            }
            at += FRAME;
        }
        pending.drain(..at);
        let wait_ms = if pending.is_empty() { 20 } else { 10 };
        if wait_until_exit(
            &CAPTURE_WAKE,
            Duration::from_millis(wait_ms),
            || !WANT_IN.load(Ordering::Relaxed),
            || {
                if !WANT_IN.load(Ordering::Relaxed) {
                    return true;
                }
                let cur = endpoints::routing_version();
                if cur != routing_ver {
                    routing_ver = cur;
                    return targets() != *target;
                }
                false
            },
        ) {
            break;
        }
    }
    drop(cap);
    log!("voice: microphone closed");
    true
}

/// Waits while a room wants the device and the targets stay as they are.
fn wait_while_unchanged(want: &AtomicBool, target: &[Option<Endpoint>; 2]) {
    while want.load(Ordering::Relaxed) && targets() == *target {
        let seen = CAPTURE_WAKE.generation();
        if !want.load(Ordering::Relaxed) || targets() != *target {
            break;
        }
        CAPTURE_WAKE.wait_timeout(seen, Duration::from_millis(500));
    }
}

pub(super) fn capture_loop() {
    let mut gate = Gate { hold: 0 };
    let aec = aec_wanted();
    let mut aec_failed_for: Option<[Option<Endpoint>; 2]> = None;
    loop {
        if !WANT_IN.load(Ordering::Relaxed) {
            park_while_unwanted(&WANT_IN, &CAPTURE_WAKE, || {});
            continue;
        }
        let mut routing_ver = endpoints::routing_version();
        let target = targets();
        if target[0].is_none() && input_count() == 0 {
            log!("voice: Windows has no microphone; sending nothing until one appears");
            wait_while_unchanged(&WANT_IN, &target);
            continue;
        }
        // Without an endpoint (Windows wouldn't list them) waveIn's default is tried.
        if aec && target[0].is_some() && aec_failed_for.as_ref() != Some(&target) {
            if capture_with_aec(&mut gate, &target, routing_ver) {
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
                for hdr in b.hdrs.iter_mut().take(prepared) {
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
                let cur = endpoints::routing_version();
                if cur != routing_ver {
                    routing_ver = cur;
                    let now = targets();
                    if should_reopen_wave_in(aec, aec_failed_for.as_ref(), &target, &now) {
                        break;
                    }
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
                    if n > 0
                        && let Some(s) = samples.get(..n)
                        && gate.open(s)
                    {
                        from_microphone(s);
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

pub(super) fn playback_loop() {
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
        let mut routing_ver = endpoints::routing_version();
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
                for hdr in b.hdrs.iter_mut().take(prepared) {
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
                let cur = endpoints::routing_version();
                if cur != routing_ver {
                    routing_ver = cur;
                    if targets().get(1) != target.get(1) {
                        break;
                    }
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
