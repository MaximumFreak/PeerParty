use super::*;

pub(super) const WM_DEVICECHANGE: u32 = 0x0219;
pub(super) const DBT_DEVNODES_CHANGED: usize = 0x0007;
pub(super) const DBT_DEVICEARRIVAL: usize = 0x8000;
pub(super) const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
pub(super) const DBT_DEVTYP_DEVICEINTERFACE: u32 = 5;
// GUID_DEVINTERFACE_HID {4D1E55B2-F16F-11CF-88CB-001111000030}.
pub(super) const GUID_DEVINTERFACE_HID: [u8; 16] = [
    0xB2, 0x55, 0x1E, 0x4D, 0x6F, 0xF1, 0xCF, 0x11, 0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30,
];

/// Fallback HID interface path when the seated controller's real path isn't cached yet:
/// valid `\\?\HID#...#{GUID_DEVINTERFACE_HID}` format so handlers that require a non-empty
/// `dbcc_name` (or inspect its prefix/GUID) accept the notification.
pub(super) const SYNTHETIC_HID_PATH: &str =
    r"\\?\HID#VID_045E&PID_028E&IG_00#0&0&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";

/// Builds a 4-byte-aligned `DEV_BROADCAST_DEVICEINTERFACE_W` buffer for `path` (falling
/// back to `SYNTHETIC_HID_PATH` when absent or empty). Returns `(buffer, used_real_path)`.
pub(super) fn build_dev_broadcast_w(path: Option<&[u16]>) -> (Box<[u32]>, bool) {
    let real = path.and_then(|raw| {
        let trimmed = match raw.iter().position(|&c| c == 0) {
            Some(n) => raw.get(..n).unwrap_or(raw),
            None => raw,
        };
        (!trimmed.is_empty()).then_some(trimmed)
    });
    let synth: Vec<u16>;
    let (units, is_real) = match real {
        Some(u) => (u, true),
        None => {
            synth = SYNTHETIC_HID_PATH.encode_utf16().collect();
            (synth.as_slice(), false)
        }
    };
    let Some(name_bytes) = units.len().checked_add(1).and_then(|n| n.checked_mul(2)) else {
        return (Box::new([]), false);
    };
    let Some(total_bytes) = 28usize
        .checked_add(name_bytes)
        .and_then(|n| n.checked_add(3))
        .map(|n| n & !3)
    else {
        return (Box::new([]), false);
    };
    let Ok(total_len) = u32::try_from(total_bytes) else {
        return (Box::new([]), false);
    };
    let mut bytes = vec![0u8; total_bytes];
    if let Some(dst) = bytes.get_mut(0..4) {
        dst.copy_from_slice(&total_len.to_le_bytes());
    }
    if let Some(dst) = bytes.get_mut(4..8) {
        dst.copy_from_slice(&DBT_DEVTYP_DEVICEINTERFACE.to_le_bytes());
    }
    if let Some(dst) = bytes.get_mut(12..28) {
        dst.copy_from_slice(&GUID_DEVINTERFACE_HID);
    }
    for (i, &ch) in units.iter().enumerate() {
        let off = 28 + i * 2;
        if let Some(dst) = bytes.get_mut(off..off + 2) {
            dst.copy_from_slice(&ch.to_le_bytes());
        }
    }
    let words = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_ne_bytes(c))
        .collect::<Vec<u32>>()
        .into_boxed_slice();
    (words, is_real)
}

/// Timeout per `SendMessageTimeoutW` delivery of a pointer-carrying `WM_DEVICECHANGE`.
pub(super) const DEVICE_CHANGE_TIMEOUT_MS: u32 = 200;

pub(super) const WM_INPUT_DEVICE_CHANGE: u32 = 0x00FE;
pub(super) const GIDC_ARRIVAL: usize = 1;
pub(super) const GIDC_REMOVAL: usize = 2;
pub(super) const RIDEV_REMOVE_FLAG: u32 = 0x0000_0001;
pub(super) const RIDEV_PAGEONLY_FLAG: u32 = 0x0000_0020;
pub(super) const RIDEV_DEVNOTIFY_FLAG: u32 = 0x0000_2000;

pub(super) fn is_controller_raw_devnotify(d: &RawInputDevice) -> bool {
    if d.flags & RIDEV_DEVNOTIFY_FLAG == 0 {
        return false;
    }
    (d.usage_page == 1
        && (matches!(d.usage, 4 | 5 | 8) || (d.usage == 0 && d.flags & RIDEV_PAGEONLY_FLAG != 0)))
        || d.usage_page == 2
}

pub(super) fn record_raw_devnotify(slice: &[RawInputDevice], fallback: isize) {
    let mut hwnds = lock_ordered(
        &STATE.raw_devnotify_hwnds,
        LockLevel::Window,
        "window.raw_devnotify_hwnds",
    );
    for d in slice {
        let target = if d.hwnd_target != 0 {
            d.hwnd_target as usize
        } else {
            fallback as usize
        };
        if target == 0 {
            continue;
        }
        let controller_usage =
            (d.usage_page == 1 && matches!(d.usage, 0 | 4 | 5 | 8)) || d.usage_page == 2;
        if d.flags & RIDEV_REMOVE_FLAG != 0 && controller_usage {
            hwnds.retain(|&h| h != target);
        } else if is_controller_raw_devnotify(d) && !hwnds.contains(&target) {
            if hwnds.len() >= 32 {
                hwnds.remove(0);
            }
            hwnds.push(target);
        }
    }
}

pub(super) struct DeviceNotifyJob {
    pub(super) hwnds: Vec<usize>,
    pub(super) message_only: usize,
    pub(super) arrival: Option<(Box<[u32]>, bool)>,
    pub(super) removal: Option<(Box<[u32]>, bool)>,
    pub(super) raw_notify_hwnds: Vec<usize>,
    pub(super) arrival_raw_handle: Option<isize>,
    pub(super) removal_raw_handle: Option<isize>,
}

/// Sends `WM_DEVICECHANGE` synchronously via `SendMessageTimeoutW` for pointer-carrying
/// `DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE` events: Windows rejects `PostMessage`,
/// `SendNotifyMessage`, and `SendMessageCallback` for `wParam & 0x8000 != 0` with
/// `ERROR_MESSAGE_SYNC_ONLY` (1159), while `SendMessageTimeoutW` delivers `_W` to Unicode
/// windows and converts to `_A` for ANSI windows automatically.
pub(super) fn deliver_device_change(job: &DeviceNotifyJob) -> (usize, usize, u32) {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW,
    };
    let mut delivered = 0usize;
    let mut failed = 0usize;
    let mut last_err = 0u32;
    for &h in &job.hwnds {
        let hwnd = h as HWND;
        // SAFETY: PostMessageW validates the HWND and DBT_DEVNODES_CHANGED carries no pointers.
        let mut ok = unsafe { PostMessageW(hwnd, WM_DEVICECHANGE, DBT_DEVNODES_CHANGED, 0) } != 0;
        let send_iface = |w: usize, buf: &[u32]| -> Result<(), u32> {
            let mut result = 0usize;
            // SAFETY: buf is a live 4-byte-aligned DEV_BROADCAST_DEVICEINTERFACE_W for the duration
            // of the synchronous SendMessageTimeoutW call; result is a valid local output pointer.
            let sent = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_DEVICECHANGE,
                    w,
                    buf.as_ptr() as isize,
                    SMTO_ABORTIFHUNG | SMTO_NORMAL,
                    DEVICE_CHANGE_TIMEOUT_MS,
                    &mut result,
                )
            };
            if sent != 0 {
                Ok(())
            } else {
                // SAFETY: GetLastError reads the calling thread's last-error slot immediately.
                Err(unsafe { GetLastError() })
            }
        };
        let mut iface_ok = false;
        let mut iface_err = None;
        if let Some((buf, _)) = &job.removal
            && !buf.is_empty()
        {
            match send_iface(DBT_DEVICEREMOVECOMPLETE, buf) {
                Ok(()) => iface_ok = true,
                Err(e) => iface_err = Some(e),
            }
        }
        if let Some((buf, _)) = &job.arrival
            && !buf.is_empty()
        {
            match send_iface(DBT_DEVICEARRIVAL, buf) {
                Ok(()) => iface_ok = true,
                Err(e) => iface_err = Some(e),
            }
        }
        ok |= iface_ok;
        if iface_ok {
            delivered += 1;
        } else if let Some(e) = iface_err {
            failed += 1;
            last_err = e;
        } else if ok {
            delivered += 1;
        }
    }
    for &h in &job.raw_notify_hwnds {
        let hwnd = h as HWND;
        if let Some(dev) = job.removal_raw_handle
            && dev != 0
        {
            // SAFETY: PostMessageW validates the HWND; dev is an opaque raw-input handle value.
            let _ = unsafe { PostMessageW(hwnd, WM_INPUT_DEVICE_CHANGE, GIDC_REMOVAL, dev) };
        }
        if let Some(dev) = job.arrival_raw_handle
            && dev != 0
        {
            // SAFETY: PostMessageW validates the HWND; dev is an opaque raw-input handle value.
            let _ = unsafe { PostMessageW(hwnd, WM_INPUT_DEVICE_CHANGE, GIDC_ARRIVAL, dev) };
        }
    }
    (delivered, failed, last_err)
}

pub(super) fn device_notify_sender()
-> Option<&'static traced::Mutex<std::sync::mpsc::Sender<DeviceNotifyJob>>> {
    STATE.devnotify_tx.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<DeviceNotifyJob>();
        std::thread::Builder::new()
            .name("peerparty-devchg".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let what = match (job.removal.is_some(), job.arrival.is_some()) {
                        (true, true) => "devices changed, a HID device removed and one arrived",
                        (false, true) => "devices changed and a HID device arrived",
                        (true, false) => "devices changed and a HID device removed",
                        (false, false) => "devices changed",
                    };
                    let path_kind = if job.arrival.as_ref().is_some_and(|(_, r)| *r) || job.removal.as_ref().is_some_and(|(_, r)| *r) {
                        "real HID path"
                    } else {
                        "synthetic HID path"
                    };
                    let (delivered, failed, last_err) = deliver_device_change(&job);
                    let list: Vec<String> = job.hwnds.iter().map(|h| format!("0x{h:x}")).collect();
                    let note = if failed > 0 {
                        format!(", {failed} timed out/failed (last err={last_err})")
                    } else {
                        String::new()
                    };
                    log!(
                        "window: told {delivered}/{} game window(s) [{}] that controllers changed (WM_DEVICECHANGE, {what}, {path_kind}; {} message-only{note})",
                        job.hwnds.len(),
                        list.join(", "),
                        job.message_only
                    );
                }
            })
            .ok()?;
        Some(traced::Mutex::new("window.devnotify_tx", tx))
    })
    .as_ref()
}

/// Tells this process's windows that its controllers changed (`WM_DEVICECHANGE`), posting
/// `DBT_DEVNODES_CHANGED` and synchronously sending `DBT_DEVICEARRIVAL` /
/// `DBT_DEVICEREMOVECOMPLETE` with a non-empty `DEV_BROADCAST_DEVICEINTERFACE_W` on a
/// worker thread so the IPC loop never blocks.
pub fn notify_devices_changed(change: &crate::input::DeviceChange) {
    struct Collect {
        pid: u32,
        hwnds: Vec<usize>,
    }
    crate::sys::ffi::ffi_fn! {
        unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
            // SAFETY: EnumWindows passes &mut c from notify_devices_changed synchronously on this thread.
            let c = unsafe { &mut *(l as *mut Collect) };
            let mut pid = 0u32;
            // SAFETY: pid is a valid local output pointer; Win32 validates the HWND.
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            if pid == c.pid {
                c.hwnds.push(h as usize);
            }
            1
        }
    }
    let mut c = Collect {
        // SAFETY: GetCurrentProcessId takes no arguments and always succeeds.
        pid: unsafe { GetCurrentProcessId() },
        hwnds: Vec::new(),
    };
    // SAFETY: each is an extern "system" callback matching WNDENUMPROC; c stays alive for the call.
    unsafe { EnumWindows(Some(each), &mut c as *mut Collect as isize) };
    // Message-only windows (SDL's and Unity's device watchers) aren't top-level ones:
    // EnumWindows doesn't list them.
    let mut msg_only = Vec::new();
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, HWND_MESSAGE};
        let mut after: HWND = std::ptr::null_mut();
        for _ in 0..4096 {
            // SAFETY: null class and window names enumerate all message-only child windows.
            let h =
                unsafe { FindWindowExW(HWND_MESSAGE, after, std::ptr::null(), std::ptr::null()) };
            if h.is_null() {
                break;
            }
            let mut pid = 0u32;
            // SAFETY: pid is a valid local output pointer; h is a non-null HWND returned by FindWindowExW.
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            if pid == c.pid && !c.hwnds.contains(&(h as usize)) && !msg_only.contains(&(h as usize))
            {
                msg_only.push(h as usize);
            }
            after = h;
        }
    }
    let message_only = msg_only.len();
    // Order: primary game window first, then message-only device watchers, then other
    // top-level windows so an unpumped helper/IME window never delays the game window.
    let primary = live_primary() as usize;
    let mut hwnds = Vec::with_capacity(c.hwnds.len() + msg_only.len() + 1);
    if primary != 0 {
        hwnds.push(primary);
    }
    for h in msg_only {
        if !hwnds.contains(&h) {
            hwnds.push(h);
        }
    }
    for h in c.hwnds {
        if !hwnds.contains(&h) {
            hwnds.push(h);
        }
    }
    let raw_notify_hwnds = {
        let mut reg = lock_ordered(
            &STATE.raw_devnotify_hwnds,
            LockLevel::Window,
            "window.raw_devnotify_hwnds",
        );
        reg.retain(|&h| {
            // SAFETY: IsWindow safely validates whether an integer HWND still refers to a live window.
            (unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(h as HWND) }) != 0
        });
        reg.clone()
    };
    let job = DeviceNotifyJob {
        hwnds,
        message_only,
        arrival: change
            .arrived
            .then(|| build_dev_broadcast_w(change.arrival_path.as_deref())),
        removal: change
            .removed
            .then(|| build_dev_broadcast_w(change.removal_path.as_deref())),
        raw_notify_hwnds,
        arrival_raw_handle: change
            .arrived
            .then_some(change.arrival_raw_handle)
            .flatten(),
        removal_raw_handle: change
            .removed
            .then_some(change.removal_raw_handle)
            .flatten(),
    };
    if let Some(tx) = device_notify_sender() {
        if let Err(err) = tx.lock().send(job) {
            let _ = deliver_device_change(&err.0);
        }
    } else {
        let _ = deliver_device_change(&job);
    }
}
