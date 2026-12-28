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
