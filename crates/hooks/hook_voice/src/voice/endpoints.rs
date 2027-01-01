//! Windows' sound devices (MMDevice API endpoints), and which ones voice uses.
//!
//! A thread keeps a snapshot of the active microphones and speakers, their names and
//! the two defaults (Sound settings' default device and default communications
//! device), looked at again every `REFRESH`; its `version` goes up whenever any of it
//! changes, so the SDKs can tell the game its device list changed. The game's choice
//! (`Choice`) is one for the whole process each way, as the SDKs' own are, and
//! resolves against the snapshot: a chosen device that went away falls back to the
//! communications default until it comes back.

use peerparty_core::sync::Condvar;
use peerparty_core::sync::traced::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Once};
use std::time::{Duration, Instant};

#[cfg(windows)]
use super::com::{self, CAPTURE, COMMUNICATIONS, CONSOLE, RENDER, release};
use crate::log;

const ACTIVE_REFRESH: Duration = Duration::from_secs(2);
const IDLE_REFRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
struct WakeState {
    active: bool,
    wake_seq: u64,
}

static WAKE: LazyLock<(Mutex<WakeState>, Condvar)> = LazyLock::new(|| {
    (
        Mutex::new("voice.endpoints.wake", WakeState::default()),
        Condvar::new(),
    )
});

/// Tells the endpoint watcher whether voice capture or playback is currently active.
/// While inactive, COM `IMMDeviceEnumerator` polling backs off to `IDLE_REFRESH`; when
/// voice activates, the watcher wakes immediately.
pub(super) fn set_active(active: bool) {
    let (lock, cv) = &*WAKE;
    let mut st = lock.lock();
    let became_active = active && !st.active;
    st.active = active;
    if became_active {
        st.wake_seq = st.wake_seq.wrapping_add(1);
        cv.notify_one();
    }
}

/// Audio input or output device reported by the OS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// The endpoint id (IMMDevice::GetId), what the SDKs hand back to choose it.
    pub id: String,
    /// Human-readable device name.
    pub name: String,
}

const WINEPULSE_DEFAULT_RENDER: &str = "PulseAudio Output";

/// Pure helper: whether voice output should prefer Wine's default `"PulseAudio Output"`
/// endpoint so `winepulse.drv` leaves `pulse_name` empty (honoring `PULSE_SINK` /
/// `PIPEWIRE_NODE` and omitting `PA_STREAM_DONT_MOVE` for runtime sink moves).
#[cfg(any(windows, test))]
fn prefer_wine_pulse_default(
    output: bool,
    is_wine: bool,
    pulse_sink: Option<&str>,
    pipewire_node: Option<&str>,
    pulse_prop: Option<&str>,
) -> bool {
    output
        && is_wine
        && (pulse_sink.is_some_and(|v| !v.trim().is_empty())
            || pipewire_node.is_some_and(|v| !v.trim().is_empty())
            || pulse_prop.is_some_and(|v| v.contains("peerparty.slot=")))
}

#[cfg(windows)]
fn prefer_wine_pulse_default_now(output: bool) -> bool {
    if !output || !crate::sys::wine::is_wine() {
        return false;
    }
    let pulse_sink = std::env::var("PULSE_SINK").ok();
    let pipewire_node = std::env::var("PIPEWIRE_NODE").ok();
    let pulse_prop = std::env::var("PULSE_PROP").ok();
    prefer_wine_pulse_default(
        output,
        true,
        pulse_sink.as_deref(),
        pipewire_node.as_deref(),
        pulse_prop.as_deref(),
    )
}

/// Snapshot of audio endpoints for one direction (input or output).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Side {
    /// Available audio endpoints in enumeration order.
    pub list: Vec<Endpoint>,
    /// Sound settings' default device's id.
    pub system: Option<String>,
    /// The default communications device's id.
    pub communications: Option<String>,
}

impl Side {
    /// Looks up an endpoint by its OS device identifier.
    pub fn get(&self, id: &str) -> Option<&Endpoint> {
        self.list.iter().find(|e| e.id == id)
    }

    /// The endpoint a choice comes to now, if Windows has it.
    pub fn resolve(&self, c: &Choice) -> Option<&Endpoint> {
        match c {
            Choice::Communications => self.communications.as_deref().and_then(|id| self.get(id)),
            Choice::System => self.system.as_deref().and_then(|id| self.get(id)),
            Choice::Device(id) => self.get(id),
        }
    }

    /// The endpoint used for a choice: the chosen one, or the communications default
    /// when it's gone (then the system default, then any).
    pub fn effective(&self, c: &Choice) -> Option<&Endpoint> {
        self.resolve(c)
            .or_else(|| self.resolve(&Choice::Communications))
            .or_else(|| self.resolve(&Choice::System))
            .or_else(|| self.list.first())
    }

    /// Like [`Self::effective`], but when `prefer_pulse_default` is set and the caller
    /// did not pin a specific `Choice::Device`, prefers Wine's `"PulseAudio Output"`
    /// endpoint if present so `PULSE_SINK`/`PIPEWIRE_NODE` and runtime sink moves work.
    pub fn effective_with_wine_routing(
        &self,
        c: &Choice,
        prefer_pulse_default: bool,
    ) -> Option<&Endpoint> {
        if prefer_pulse_default
            && !matches!(c, Choice::Device(_))
            && let Some(ep) = self
                .list
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(WINEPULSE_DEFAULT_RENDER))
        {
            return Some(ep);
        }
        self.effective(c)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub input: Side,
    pub output: Side,
    /// Goes up when anything above changes.
    pub version: u64,
}

impl Snapshot {
    pub fn side(&self, output: bool) -> &Side {
        if output { &self.output } else { &self.input }
    }
}

/// Which device the game asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The default communications device (PeerParty's choice when the game makes none).
    Communications,
    /// Sound settings' default device.
    System,
    /// One endpoint, by id.
    Device(String),
}

const FIRST_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

struct ReadySignal {
    lock: Mutex<bool>,
    cv: Condvar,
}

impl ReadySignal {
    fn new(name: &'static str) -> Self {
        Self {
            lock: Mutex::new(name, false),
            cv: Condvar::new(),
        }
    }

    fn mark_ready(&self) {
        let mut ready = self.lock.lock();
        if !*ready {
            *ready = true;
            self.cv.notify_all();
        }
    }

    fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.lock.lock();
        while !*guard {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = guard.wait_timeout_while(&self.cv, remaining, |ready| !*ready);
            guard = next;
            if *guard {
                return true;
            }
            if result.timed_out() {
                return false;
            }
        }
        true
    }
}

static SNAP: LazyLock<Mutex<Arc<Snapshot>>> =
    LazyLock::new(|| Mutex::new("voice.endpoints.snap", Default::default()));
/// Lock-free mirror of `SNAP.version` (0 before the first change).
static SNAP_VERSION: AtomicU64 = AtomicU64::new(0);
/// Bumped whenever `CHOICE` changes via `choose()`.
static CHOICE_VERSION: AtomicU64 = AtomicU64::new(0);
static STARTED: Once = Once::new();
/// Snapshots taken so far (0: none yet).
static TAKEN: AtomicU64 = AtomicU64::new(0);
static FIRST_SNAPSHOT: LazyLock<ReadySignal> =
    LazyLock::new(|| ReadySignal::new("voice.endpoints.first_snapshot"));
/// [input, output].
static CHOICE: LazyLock<Mutex<[Choice; 2]>> = LazyLock::new(|| {
    Mutex::new(
        "voice.endpoints.choice",
        [Choice::Communications, Choice::Communications],
    )
});

#[cfg(windows)]
fn side(enumerator: usize, flow: u32) -> Side {
    let mut list = Vec::new();
    for dev in com::active_devices(enumerator, flow) {
        if let Some(id) = com::device_id(dev) {
            let name = com::device_name(dev).unwrap_or_else(|| id.clone());
            list.push(Endpoint { id, name });
        }
        // SAFETY: `dev` is a live `IMMDevice` returned by `com::active_devices`.
        unsafe { release(dev) };
    }
    let default = |role| {
        com::default_device(enumerator, flow, role).and_then(|d| {
            let id = com::device_id(d);
            // SAFETY: `d` is a live `IMMDevice` returned by `com::default_device`.
            unsafe { release(d) };
            id
        })
    };
    Side {
        list,
        system: default(CONSOLE),
        communications: default(COMMUNICATIONS),
    }
}

fn refresh() {
    #[cfg(not(windows))]
    {
        TAKEN.fetch_add(1, Ordering::Release);
        FIRST_SNAPSHOT.mark_ready();
    }
    #[cfg(windows)]
    {
        let Some(e) = com::enumerator() else {
            // No device list to be had (an audio stack without MMDevice, as under some
            // Wine setups): that's the look, so nobody waits for one that never comes.
            if TAKEN.fetch_add(1, Ordering::Release) == 0 {
                log!(
                    "voice: Windows won't list its sound devices{}; voice uses the default devices",
                    crate::sys::wine::tag()
                );
            }
            FIRST_SNAPSHOT.mark_ready();
            return;
        };
        let (input, output) = (side(e, CAPTURE), side(e, RENDER));
        // SAFETY: `e` is a live `IMMDeviceEnumerator` returned by `com::enumerator`.
        unsafe { release(e) };
        let changed = {
            let mut s = crate::sys::lock(&SNAP);
            if TAKEN.load(Ordering::Relaxed) == 0 || s.input != input || s.output != output {
                let version = s.version + 1;
                if TAKEN.load(Ordering::Relaxed) > 0 {
                    log!(
                        "voice: Windows' sound devices changed ({} microphones, {} speakers)",
                        input.list.len(),
                        output.list.len()
                    );
                }
                *s = Arc::new(Snapshot {
                    input,
                    output,
                    version,
                });
                SNAP_VERSION.store(version, Ordering::Release);
                true
            } else {
                false
            }
        };
        TAKEN.fetch_add(1, Ordering::Release);
        FIRST_SNAPSHOT.mark_ready();
        if changed {
            super::devices::wake_devices();
        }
    }
}

/// Starts watching Windows' devices (the first look takes a moment).
pub fn start() {
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            let mut seen_wake = {
                let (lock, _) = &*WAKE;
                lock.lock().wake_seq
            };
            loop {
                refresh();
                let (lock, cv) = &*WAKE;
                let st = lock.lock();
                if st.wake_seq != seen_wake {
                    seen_wake = st.wake_seq;
                    continue;
                }
                let interval = if st.active {
                    ACTIVE_REFRESH
                } else {
                    IDLE_REFRESH
                };
                let (st, _) = st.wait_timeout_while(cv, interval, |s| s.wake_seq == seen_wake);
                seen_wake = st.wake_seq;
            }
        });
    });
}

/// The snapshot's version (0 before the first look), without locking.
pub fn version() -> u64 {
    SNAP_VERSION.load(Ordering::Acquire)
}

/// Returns `(snapshot_version, choice_version)` without locking so audio loops can
/// skip calling `targets()` whenever neither endpoints nor device choices changed.
#[cfg(any(windows, test))]
pub fn routing_version() -> (u64, u64) {
    (
        SNAP_VERSION.load(Ordering::Acquire),
        CHOICE_VERSION.load(Ordering::Acquire),
    )
}

/// The devices as last seen (waits briefly for the first look).
pub fn snapshot() -> Arc<Snapshot> {
    start();
    if TAKEN.load(Ordering::Acquire) == 0 {
        FIRST_SNAPSHOT.wait(FIRST_SNAPSHOT_TIMEOUT);
    }
    crate::sys::lock(&SNAP).clone()
}

pub fn choose(output: bool, c: Choice) {
    let changed = {
        let mut ch = crate::sys::lock(&CHOICE);
        let [inp, out] = &mut *ch;
        let slot = if output { out } else { inp };
        if *slot != c {
            log!(
                "voice: {} set to {c:?}",
                if output { "speakers" } else { "microphone" }
            );
            *slot = c;
            CHOICE_VERSION.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    };
    if changed {
        super::devices::wake_devices();
    }
}

/// Returns the currently selected input or output device choice.
pub fn chosen(output: bool) -> Choice {
    let ch = crate::sys::lock(&CHOICE);
    let [inp, out] = &*ch;
    if output { out.clone() } else { inp.clone() }
}

/// The endpoint voice uses now each way, by the game's choice.
#[cfg(windows)]
pub fn effective(output: bool) -> Option<Endpoint> {
    let c = chosen(output);
    snapshot()
        .side(output)
        .effective_with_wine_routing(&c, prefer_wine_pulse_default_now(output))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: format!("{id} name"),
        }
    }

    #[test]
    fn wine_routing_prefers_pulseaudio_output_unless_device_is_explicitly_pinned() {
        let pulse = Endpoint {
            id: "{0.0.0.00000000}.{pulse-default}".into(),
            name: "PulseAudio Output".into(),
        };
        let hdmi = Endpoint {
            id: "{0.0.0.00000000}.{hdmi-sink}".into(),
            name: "HDMI / DisplayPort".into(),
        };
        let s = Side {
            list: vec![hdmi.clone(), pulse.clone()],
            system: Some(hdmi.id.clone()),
            communications: Some(hdmi.id.clone()),
        };

        assert!(prefer_wine_pulse_default(
            true,
            true,
            Some("alsa_output.hdmi"),
            None,
            None
        ));
        assert!(prefer_wine_pulse_default(
            true,
            true,
            None,
            Some("alsa_output.usb"),
            None
        ));
        assert!(prefer_wine_pulse_default(
            true,
            true,
            None,
            None,
            Some("peerparty.session=1 peerparty.slot=0")
        ));
        assert!(!prefer_wine_pulse_default(
            false,
            true,
            Some("alsa_output.hdmi"),
            None,
            None
        ));
        assert!(!prefer_wine_pulse_default(
            true,
            false,
            Some("alsa_output.hdmi"),
            None,
            None
        ));

        // When Wine routing is active, default/communications choices steer to PulseAudio Output.
        assert_eq!(
            s.effective_with_wine_routing(&Choice::Communications, true),
            Some(&pulse)
        );
        assert_eq!(
            s.effective_with_wine_routing(&Choice::System, true),
            Some(&pulse)
        );
        // Explicit user/game-pinned device is respected.
        assert_eq!(
            s.effective_with_wine_routing(&Choice::Device(hdmi.id.clone()), true),
            Some(&hdmi)
        );
        // When Wine routing is inactive, normal defaults apply.
        assert_eq!(
            s.effective_with_wine_routing(&Choice::Communications, false),
            Some(&hdmi)
        );
    }

    #[test]
    fn a_choice_resolves_and_falls_back_when_its_device_is_gone() {
        let s = Side {
            list: vec![ep("a"), ep("b"), ep("c")],
            system: Some("a".into()),
            communications: Some("b".into()),
        };
        assert_eq!(s.effective(&Choice::Communications), Some(&ep("b")));
        assert_eq!(s.effective(&Choice::System), Some(&ep("a")));
        assert_eq!(s.effective(&Choice::Device("c".into())), Some(&ep("c")));
        assert_eq!(s.resolve(&Choice::Device("gone".into())), None);
        assert_eq!(s.effective(&Choice::Device("gone".into())), Some(&ep("b")));
        let none = Side {
            list: vec![ep("x")],
            system: None,
            communications: None,
        };
        assert_eq!(none.effective(&Choice::Communications), Some(&ep("x")));
        assert_eq!(Side::default().effective(&Choice::System), None);
    }

    /// This PC's devices: every default is one of the listed endpoints, and each has a
    /// name (skipped without sound devices).
    #[test]
    fn windows_devices_are_listed_with_names_and_defaults() {
        let s = snapshot();
        for side in [&s.input, &s.output] {
            for id in side.system.iter().chain(side.communications.iter()) {
                assert!(
                    side.get(id).is_some(),
                    "default {id} isn't listed: {side:?}"
                );
            }
            assert!(
                side.list
                    .iter()
                    .all(|e| !e.name.is_empty() && !e.id.is_empty())
            );
        }
        eprintln!(
            "{} microphones, {} speakers",
            s.input.list.len(),
            s.output.list.len()
        );
    }

    #[test]
    fn ready_signal_wakes_immediately_when_marked() {
        let signal = Arc::new(ReadySignal::new("voice.endpoints.test_wake"));
        let producer = Arc::clone(&signal);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1));
            producer.mark_ready();
        });
        let start = Instant::now();
        assert!(signal.wait(Duration::from_secs(2)));
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "expected fast wakeup, took {elapsed:?}"
        );
        assert!(handle.join().is_ok());
        // Already ready: subsequent waits return immediately.
        assert!(signal.wait(Duration::from_millis(1)));
    }

    #[test]
    fn ready_signal_times_out_when_unmarked() {
        let signal = ReadySignal::new("voice.endpoints.test_timeout");
        let start = Instant::now();
        assert!(!signal.wait(Duration::from_millis(25)));
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "expected bounded timeout, took {elapsed:?}"
        );
    }
}
