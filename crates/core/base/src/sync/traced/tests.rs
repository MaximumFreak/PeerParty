use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

static CAPTURED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn capture(line: &str) {
    CAPTURED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(line.to_owned());
}

/// Every test installs the same capturing reporter and reads back only the lines naming its own
/// locks, so tests running side by side don't see each other's reports.
fn install() {
    set_reporter(capture);
}

fn reports_of(lock: &str) -> Vec<String> {
    let quoted = format!("\"{lock}\"");
    let all = CAPTURED.lock().unwrap_or_else(|e| e.into_inner());
    let lines: Vec<String> = all
        .iter()
        .filter(|l| l.contains(&quoted))
        .cloned()
        .collect();
    for l in &lines {
        assert!(!l.contains("0x"), "an address in a report: {l}");
        assert!(!l.contains('\n'), "a report is one line: {l}");
    }
    lines
}

const FAST: Thresholds = Thresholds {
    report_after: Duration::from_millis(50),
    repeat: Duration::from_millis(150),
};

#[test]
fn two_threads_in_a_cycle_are_described() {
    install();
    let one = Arc::new(Mutex::with_thresholds("cyc.one", 0u32, FAST));
    let two = Arc::new(Mutex::with_thresholds("cyc.two", 0u32, FAST));
    let both_hold = Arc::new(Barrier::new(2));
    let spawn = |name: &str, first: Arc<Mutex<u32>>, second: Arc<Mutex<u32>>| {
        let both_hold = both_hold.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _a = first.lock();
                both_hold.wait();
                // Until the deadline: whoever gives up first frees its lock for the other, so either
                // may or may not get through, and the test ends.
                let _ = second.lock_within(Duration::from_millis(800));
            })
            .unwrap()
    };
    let a = spawn("cyc-a", one.clone(), two.clone());
    let b = spawn("cyc-b", two.clone(), one.clone());
    a.join().unwrap();
    b.join().unwrap();
    let lines = reports_of("cyc.one");
    let cycle: Vec<_> = lines
        .iter()
        .filter(|l| l.starts_with("deadlock:"))
        .collect();
    assert!(!cycle.is_empty(), "no cycle reported: {lines:?}");
    let l = cycle[0];
    for want in ["\"cyc.one\"", "\"cyc.two\"", "\"cyc-a\"", "\"cyc-b\""] {
        assert!(l.contains(want), "{want} missing from {l}");
    }
    // Each of the two threads: where it holds, where it waits.
    assert!(
        l.matches("tests.rs:").count() >= 4,
        "places missing from {l}"
    );
    // The locks are free again.
    assert!(one.lock_within(Duration::from_millis(200)).is_some());
    assert!(two.lock_within(Duration::from_millis(200)).is_some());
}

#[test]
fn locking_twice_on_one_thread_is_reported() {
    install();
    let m = Arc::new(Mutex::with_thresholds("self.dl", 0u32, FAST));
    let m2 = m.clone();
    std::thread::Builder::new()
        .name("self-deadlocker".into())
        .spawn(move || {
            let _g = m2.lock();
            assert!(m2.lock_within(Duration::from_millis(100)).is_none());
        })
        .unwrap()
        .join()
        .unwrap();
    let lines = reports_of("self.dl");
    let l = lines
        .iter()
        .find(|l| l.starts_with("deadlock:"))
        .unwrap_or_else(|| panic!("not reported: {lines:?}"));
    assert!(l.contains("\"self-deadlocker\""), "{l}");
    assert!(
        l.matches("tests.rs:").count() >= 2,
        "places missing from {l}"
    );
    // Reported once, not at each turn of the wait.
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn a_holder_that_exited_is_detected() {
    install();
    let m = Arc::new(Mutex::with_thresholds("dead.holder", 0u32, FAST));
    let m2 = m.clone();
    std::thread::Builder::new()
        .name("leaker".into())
        .spawn(move || std::mem::forget(m2.lock()))
        .unwrap()
        .join()
        .unwrap();
    assert!(m.lock_within(Duration::from_millis(400)).is_none());
    let lines = reports_of("dead.holder");
    let l = lines
        .iter()
        .find(|l| l.starts_with("lock:"))
        .unwrap_or_else(|| panic!("not reported: {lines:?}"));
    assert!(l.contains("no longer exists"), "{l}");
    assert!(l.contains("\"leaker\""), "{l}");
    // Confirmed at the second poll, then again at each interval: never one per poll.
    assert!(
        (1..=3).contains(
            &lines
                .iter()
                .filter(|l| l.contains("no longer exists"))
                .count()
        ),
        "{lines:?}"
    );
}

#[test]
fn a_long_wait_is_reported_once_per_interval() {
    install();
    let m = Arc::new(Mutex::with_thresholds("long.wait", 0u32, FAST));
    let held = Arc::new(Barrier::new(2));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = {
        let (m, held) = (m.clone(), held.clone());
        std::thread::Builder::new()
            .name("long-holder".into())
            .spawn(move || {
                let _g = m.lock();
                held.wait();
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            })
            .unwrap()
    };
    held.wait();
    assert!(m.lock_within(Duration::from_millis(600)).is_none());
    let _ = release_tx.send(());
    let lines = reports_of("long.wait");
    // After 50 ms, then every 150 ms: about four in 600 ms, never one per turn of the wait loop.
    assert!((2..=5).contains(&lines.len()), "{lines:?}");
    for l in &lines {
        assert!(l.starts_with("lock:"), "{l}");
        assert!(l.contains("\"long-holder\""), "{l}");
        assert!(l.contains("tests.rs:"), "{l}");
    }
    holder.join().unwrap();
    // Once released it is taken as a normal mutex.
    assert!(m.lock_within(Duration::from_millis(200)).is_some());
}

#[test]
fn the_uncontended_path_leaves_no_trace() {
    install();
    let m = Mutex::with_thresholds("quiet", 0u32, FAST);
    assert!(m.holder().is_none());
    for _ in 0..1000 {
        let mut g = m.lock();
        *g += 1;
        let (thread, site) = m.holder().expect("holder recorded");
        assert_eq!(thread, current_thread_id());
        assert!(site.file().ends_with("tests.rs"), "{}", site.file());
    }
    assert!(m.holder().is_none(), "cleared by the guard's drop");
    assert_eq!(m.contended(), 0, "the registry was never entered");
    assert!(reports_of("quiet").is_empty());
    assert!(m.try_lock().is_some());
}

#[test]
fn it_is_taken_after_release_and_the_holder_follows() {
    install();
    let m = Arc::new(Mutex::with_thresholds("handover", 0u32, FAST));
    let mine = current_thread_id();
    let g = m.lock();
    assert_eq!(m.holder().map(|h| h.0), Some(mine));
    let other = {
        let m = m.clone();
        std::thread::spawn(move || {
            let g = m.lock();
            let who = m.holder().map(|h| h.0);
            drop(g);
            who
        })
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while m.sleepers.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        m.sleepers.load(Ordering::Acquire) >= 1,
        "waiter should block on the held mutex"
    );
    assert!(!other.is_finished());
    drop(g);
    let who = other.join().unwrap().expect("taken by the waiter");
    assert_ne!(who, mine);
    assert!(m.holder().is_none());
    assert!(m.contended() >= 1);
}

#[test]
fn reports_name_things_without_addresses() {
    install();
    let m = Arc::new(Mutex::with_thresholds("no.address", 0u32, FAST));
    let m2 = m.clone();
    std::thread::spawn(move || {
        let _g = m2.lock();
        let _ = m2.lock_within(Duration::from_millis(150));
    })
    .join()
    .unwrap();
    // `reports_of` fails on a `0x` or a line break.
    assert!(!reports_of("no.address").is_empty());
}

#[test]
fn threads_incrementing_a_counter_lose_nothing() {
    let m = Arc::new(Mutex::new("counter", 0u64));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let m = m.clone();
            std::thread::spawn(move || {
                for _ in 0..20_000 {
                    *m.lock() += 1;
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(*m.lock(), 160_000);
}

#[test]
fn waiting_on_a_condvar_releases_the_lock() {
    install();
    let pair = Arc::new((
        Mutex::with_thresholds("cv.state", false, FAST),
        crate::sync::Condvar::new(),
    ));
    let entered = Arc::new(AtomicBool::new(false));
    let waiter = {
        let pair = pair.clone();
        let entered = entered.clone();
        std::thread::spawn(move || {
            let mut g = pair.0.lock();
            entered.store(true, Ordering::Release);
            let mut turns = 0;
            while !*g && turns < 100 {
                g = g.wait_timeout(&pair.1, Duration::from_millis(500));
                turns += 1;
            }
            (
                *g,
                pair.0.holder().map(|h| h.0) == Some(current_thread_id()),
            )
        })
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while (!entered.load(Ordering::Acquire) || pair.0.holder().is_some())
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        entered.load(Ordering::Acquire),
        "waiter should acquire the lock before waiting on the condvar"
    );
    assert!(
        pair.0.holder().is_none(),
        "no holder while the waiter sleeps in the condvar"
    );
    *pair.0.lock() = true;
    pair.1.notify_all();
    let (seen, holder_back) = waiter.join().unwrap();
    assert!(seen);
    assert!(holder_back, "the holder is set again after the wait");
    assert!(reports_of("cv.state").is_empty());
}

#[test]
fn a_poisoned_lock_is_taken_as_it_is() {
    let m = Arc::new(Mutex::new("poisoned", 7u32));
    let m2 = m.clone();
    let died = AtomicBool::new(false);
    let _ = std::thread::spawn(move || {
        let _g = m2.lock();
        panic!("poisons it");
    })
    .join()
    .map_err(|_| died.store(true, Ordering::Relaxed));
    assert!(died.load(Ordering::Relaxed));
    let before = crate::sync::poison_recovery_count();
    assert_eq!(*m.lock(), 7);
    assert!(crate::sync::poison_recovery_count() > before);
    assert!(m.lock_within(Duration::from_millis(100)).is_some());
}

#[test]
fn poisoned_traced_into_inner_increments_recovery_count() {
    let m = Arc::new(Mutex::new("poisoned.into_inner", 42u32));
    let m2 = m.clone();
    assert!(
        std::thread::spawn(move || {
            let _g = m2.lock();
            panic!("poisons it");
        })
        .join()
        .is_err()
    );
    let owned = Arc::try_unwrap(m).unwrap_or_else(|_| panic!("sole owner"));
    let before = crate::sync::poison_recovery_count();
    assert_eq!(owned.into_inner(), 42);
    assert!(crate::sync::poison_recovery_count() > before);
}

#[test]
fn a_condvar_wait_on_a_poisoned_lock_goes_on() {
    let m = Arc::new(Mutex::new("poisoned.cv", 7u32));
    let m2 = m.clone();
    assert!(
        std::thread::spawn(move || {
            let _g = m2.lock();
            panic!("poisons it");
        })
        .join()
        .is_err()
    );
    let cv = crate::sync::Condvar::new();
    let g = m.lock().wait_timeout(&cv, Duration::from_millis(10));
    assert_eq!(*g, 7);
    assert_eq!(m.holder().map(|h| h.0), Some(current_thread_id()));
    drop(g);
    assert!(m.holder().is_none());
}

#[test]
fn a_sleeping_waiter_is_woken_by_the_unlock() {
    let m = Arc::new(Mutex::new("wake", 0u32));
    let once = || {
        let g = m.lock();
        let waiter = {
            let m = m.clone();
            std::thread::spawn(move || {
                drop(m.lock());
                Instant::now()
            })
        };
        // Past the spinning, asleep on the lock's condvar.
        let asleep = Instant::now();
        while m.sleepers.load(Ordering::Relaxed) == 0 {
            assert!(
                asleep.elapsed() < Duration::from_secs(5),
                "the waiter never went to sleep"
            );
            std::thread::yield_now();
        }
        let released = Instant::now();
        drop(g);
        waiter.join().unwrap().duration_since(released)
    };
    // Its own look comes every MAX_SLEEP, which a sleep rounds up to the OS timer tick (up
    // to 15.6 ms on Windows); woken by the unlock, it waits for neither. The best of three,
    // so a busy machine that is slow to schedule it once doesn't fail the test.
    let best = (0..3).map(|_| once()).min().unwrap();
    assert!(best < MAX_SLEEP, "taken {best:?} after the unlock");
}

#[test]
fn holder_masks_out_has_sleepers_bit_while_waiter_sleeps() {
    let m = Arc::new(Mutex::new("mask.sleepers", 0u32));
    let mine = current_thread_id();
    let g = m.lock();
    let waiter = {
        let m = m.clone();
        std::thread::spawn(move || {
            let mut g = m.lock();
            *g += 1;
        })
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while m.sleepers.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < deadline, "waiter never entered sleep");
        std::thread::yield_now();
    }
    // Raw owner carries HAS_SLEEPERS, but holder() must report only the clean thread id.
    assert_ne!(m.owner.load(Ordering::Acquire) & HAS_SLEEPERS, 0);
    assert_eq!(m.holder().map(|h| h.0), Some(mine));
    drop(g);
    waiter.join().unwrap();
    assert_eq!(*m.lock(), 1);
    assert_eq!(m.owner.load(Ordering::Acquire), 0);
}

#[test]
fn contended_sleep_and_barge_wakeups_complete_without_lost_wakes() {
    let m = Arc::new(Mutex::new("stress.wake", 0u64));
    let threads: Vec<_> = (0..6)
        .map(|id| {
            let m = m.clone();
            std::thread::spawn(move || {
                for i in 0..200 {
                    let mut g = m.lock();
                    *g += 1;
                    // Hold briefly on some iterations so other threads enter `sleep()`
                    // while barging threads concurrently race on `mark`/`unmark`.
                    if (id + i) % 17 == 0 {
                        std::thread::sleep(Duration::from_micros(150));
                    }
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(*m.lock(), 1200);
    assert_eq!(m.sleepers.load(Ordering::Relaxed), 0);
    assert_eq!(m.owner.load(Ordering::Acquire), 0);
}

/// A rough cost of a lock/unlock pair against `std::sync::Mutex`, no threshold:
/// `cargo test -p peerparty_base --release sync::traced::tests::cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn cost_of_the_uncontended_path() {
    const N: u32 = 5_000_000;
    let std_m = std::sync::Mutex::new(0u64);
    let ours = Mutex::new("cost", 0u64);
    for round in 0..3 {
        let t = std::time::Instant::now();
        for _ in 0..N {
            *std::hint::black_box(&std_m).lock().unwrap() += 1;
        }
        let a = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..N {
            *std::hint::black_box(&ours).lock() += 1;
        }
        let b = t.elapsed();
        println!(
            "round {round}: std {:.1} ns, checked {:.1} ns per lock+unlock",
            a.as_nanos() as f64 / N as f64,
            b.as_nanos() as f64 / N as f64
        );
    }
}
