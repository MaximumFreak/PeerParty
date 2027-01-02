use peerparty_base::sync::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::Hid;
#[cfg(windows)]
use super::IgHid;
use super::hid;

#[derive(Default)]
struct ScanState {
    pending: bool,
    running: bool,
    stop: bool,
    exited: bool,
}

/// Single reusable background scan worker thread (`peerparty-pad-scan`) that parks on a
/// `Condvar` between scans instead of spawning a new OS thread every scan interval.
pub(super) struct ScanWorker {
    state: Arc<(Mutex<ScanState>, Condvar)>,
    busy: Arc<AtomicBool>,
    pub(super) worker: Option<JoinHandle<()>>,
}

impl ScanWorker {
    pub(super) fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(ScanState::default()), Condvar::new())),
            busy: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }

    pub(super) fn is_idle(&self) -> bool {
        self.worker.is_none() || !self.busy.load(Ordering::Acquire)
    }

    pub(super) fn trigger(
        &mut self,
        hid: &Arc<Mutex<Vec<Hid>>>,
        #[cfg(windows)] x_ig: &Arc<Mutex<Vec<IgHid>>>,
        scanned: &Arc<AtomicBool>,
        hid_gen: &Arc<AtomicU64>,
        threads: &Arc<Threads>,
    ) {
        if self.worker.is_none() {
            {
                let mut st = self.state.0.lock();
                st.pending = true;
                st.stop = false;
                st.exited = false;
                self.busy.store(true, Ordering::Release);
            }
            let state = Arc::clone(&self.state);
            let busy = Arc::clone(&self.busy);
            let hid = Arc::clone(hid);
            #[cfg(windows)]
            let x_ig = Arc::clone(x_ig);
            let scanned = Arc::clone(scanned);
            let hid_gen = Arc::clone(hid_gen);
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
                                st.pending = false;
                                st.running = false;
                                st.exited = true;
                                busy.store(false, Ordering::Release);
                                cv.notify_all();
                                break;
                            }
                            st.pending = false;
                            st.running = true;
                        }
                        #[cfg(windows)]
                        hid::scan_hid(&hid, &x_ig, &threads);
                        #[cfg(not(windows))]
                        hid::scan_hid(&hid, &threads);
                        hid_gen.fetch_add(1, Ordering::Release);
                        scanned.store(true, Ordering::Release);
                        {
                            let (lock, cv) = &*state;
                            let mut st = lock.lock();
                            st.running = false;
                            if !st.pending {
                                busy.store(false, Ordering::Release);
                            }
                            cv.notify_all();
                        }
                    }
                }) {
                Ok(handle) => {
                    self.worker = Some(handle);
                }
                Err(_) => {
                    let (lock, cv) = &*self.state;
                    let mut st = lock.lock();
                    st.pending = false;
                    st.running = false;
                    st.exited = true;
                    self.busy.store(false, Ordering::Release);
                    cv.notify_all();
                }
            }
            return;
        }
        let (lock, cv) = &*self.state;
        let mut st = lock.lock();
        st.pending = true;
        self.busy.store(true, Ordering::Release);
        cv.notify_one();
    }

    pub(super) fn wait_scanned(&self, scanned: &AtomicBool, timeout: Duration) {
        if scanned.load(Ordering::Acquire) || self.worker.is_none() {
            return;
        }
        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*self.state;
        let mut st = lock.lock();
        while !scanned.load(Ordering::Acquire) && !st.stop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            let (guard, res) = cv.wait_timeout(st, remaining);
            st = guard;
            if res.timed_out() {
                break;
            }
        }
    }

    pub(super) fn stop(&mut self, wait: Duration) {
        // Rotate to a fresh state Arc so a detached worker still inside `hid::scan_hid`
        // can never have its `stop` flag cleared by a subsequent `trigger()`.
        let old_state = std::mem::replace(
            &mut self.state,
            Arc::new((Mutex::new(ScanState::default()), Condvar::new())),
        );
        let old_busy = std::mem::replace(&mut self.busy, Arc::new(AtomicBool::new(false)));
        let (lock, cv) = &*old_state;
        let mut st = lock.lock();
        st.stop = true;
        st.pending = false;
        if !st.running {
            old_busy.store(false, Ordering::Release);
        }
        cv.notify_all();
        if let Some(t) = self.worker.take() {
            let until = Instant::now() + wait;
            let mut exited = st.exited;
            while !exited {
                let Some(remaining) = until.checked_duration_since(Instant::now()) else {
                    break;
                };
                if remaining.is_zero() {
                    break;
                }
                let (guard, res) = cv.wait_timeout(st, remaining);
                st = guard;
                exited = st.exited;
                if res.timed_out() {
                    break;
                }
            }
            drop(st);
            if exited {
                let _ = t.join();
            }
        } else {
            drop(st);
        }
    }
}

#[cfg(test)]
pub(crate) use crate::pad_common::TEST_WAKE_LOCK;
pub(crate) use crate::pad_common::Threads;
#[cfg(any(windows, test))]
pub(crate) use crate::pad_common::publish_hid_state;
pub use crate::pad_common::{home_seq, input_seq, set_input_wake};
